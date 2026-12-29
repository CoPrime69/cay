//! Running commands joined by conditions (`crate::chains`), the questions a command can ask, and
//! noticing that a game is being played. All of it waits on the OS's own signals or one timer: an app
//! is looked for only while the user waits for it to open.

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use cay_core::router::l0::{Context, L0Result, route};
use cay_core::sched::SchedCmd;
use cay_platform::{Icon, NotifState, Platform, WindowId};
use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args, PICKED};
use cay_skill_api::card::{Card, CardBody, CardKind, Fingerprint, Reply};
use cay_skill_api::ids::{CardId, SkillId};
use cay_skill_api::manifest::SideEffect;
use cay_skill_api::memory::Way;
use cay_skill_api::plan::{Plan, PlanLine, PlanSource};
use cay_skill_api::skill::{Choice, ChoiceOption, RadioKind};
use cay_skill_api::text::{Transcript, UserText};
use cay_skills::apps::{Catalogue, Found, inside};
use cay_skills::close::{self, Close};
use cay_skills::{names, radio, windows};
use crossbeam_channel::{Receiver, Sender, bounded, select, unbounded};

use super::front::file_name;
use super::models::ToModels;
use super::{By, Coord, transcript};
use crate::agents::Stand;
use crate::chains::{Step, When, after_parts, apart, joined, one, parse, plainly, same_words};
use crate::island::UiEvent;
use crate::strings::{self, s};

/// How long an app the user waits for gets to show a window. Big games take minutes (est.).
const OPENS: Duration = Duration::from_secs(5 * 60);
const LOOK_EVERY: Duration = Duration::from_millis(500);
/// Some apps hand over to another process of theirs: gone means gone for this long (est.).
const GONE_FOR: Duration = Duration::from_secs(8);
/// How old the list of game folders may be when a window comes to the front.
const FOLDERS_KEPT: Duration = Duration::from_secs(10 * 60);
const APP_LAUNCH: &str = "app.launch";
const WEB_SEARCH: &str = "web.search";
/// The most words in an app's name said alone (est.).
const MAX_APP_WORDS: usize = 5;

/// What the helper threads report.
pub(super) enum Signal {
    /// The app a chain waits for did what it waits for; `false` if it was never seen.
    App {
        chain: u32,
        seen: bool,
    },
    GameEnded(u32),
    /// What a planner would open first for a goal still being said. It holds the user's words.
    First {
        utt: u64,
        what: String,
        account: Option<String>,
    },
    /// Whose words heard while a goal runs are, by the number they were asked about with.
    Meant(u64, cay_core::planner::Meant),
    /// An app's icon has been looked for.
    Icon(super::icons::About, Option<Icon>),
}

/// What is left of one line of joined commands. It can hold the user's words, so it has no `Debug`.
struct Chain {
    id: u32,
    left: VecDeque<Step>,
    /// The step that runs now.
    now: String,
    /// The steps that failed while others went on.
    failed: Vec<String>,
    /// The app its last launch opened, by the name it was given.
    app: Option<String>,
    /// The app it last saw open, so that one gone by the next look counts as closed.
    seen: Option<String>,
    /// It has waited for something, so the user may not be looking any more.
    alone: bool,
    /// A planner wrote its steps.
    planned: bool,
    /// The goal its steps are for, kept as a way to reach it once they have all worked.
    way: Option<Way>,
    /// The user is still saying it, so more may come.
    open: bool,
    /// It has run all it has and waits for more.
    idle: bool,
    /// What it opened while the user was speaking.
    before: Vec<String>,
    /// The whole command, for a model, when its first part has run.
    whole: Option<String>,
    /// When its next step's time comes.
    at: Option<Instant>,
    /// Dropping this ends the thread that watches an app for it.
    _watch: Option<Sender<()>>,
}

/// What an answer completes.
enum Then {
    /// An argument of this line of the plan.
    Arg {
        plan: Plan,
        line: usize,
        arg: &'static str,
        target: Option<WindowId>,
        by: By,
    },
    /// When the steps said for "later" run.
    Later(Vec<Step>),
}

struct Asking {
    card: CardId,
    options: Vec<ChoiceOption>,
    then: Then,
}

pub(super) struct Chains {
    all: Vec<Chain>,
    pub(super) next: u32,
    asking: Option<Asking>,
    pub(super) apps: Arc<Catalogue>,
    /// Where launchers keep their titles, and when that was read.
    folders: Option<(Instant, Vec<PathBuf>)>,
    /// The games running now, by process.
    playing: HashSet<u32>,
    pub(super) tx: Sender<Signal>,
    pub(super) signals: Receiver<Signal>,
}

impl Chains {
    pub(super) fn new() -> Chains {
        let (tx, signals) = unbounded();
        Chains {
            all: Vec::new(),
            next: 0,
            asking: None,
            apps: Arc::default(),
            folders: None,
            playing: HashSet::new(),
            tx,
            signals,
        }
    }

    /// A folder launchers keep titles in, as if just read.
    #[cfg(test)]
    pub(super) fn seen_folder(&mut self, folder: PathBuf, now: Instant) {
        self.folders = Some((now, vec![folder]));
    }

    #[cfg(test)]
    pub(super) fn playing(&self) -> bool {
        !self.playing.is_empty()
    }

    /// The app a question on this card is about, as it was asked for.
    pub(super) fn asked_app(&self, card: CardId) -> Option<&str> {
        let asking = self.asking.as_ref().filter(|a| a.card == card)?;
        let Then::Arg { plan, line, .. } = &asking.then else {
            return None;
        };
        plan.lines.get(*line)?.args.text("app")
    }

    pub(super) fn next_wake(&self) -> Option<Instant> {
        self.all.iter().filter_map(|c| c.at).min()
    }

    pub(super) fn planned(&self, id: u32) -> bool {
        self.all.iter().any(|c| c.id == id && c.planned)
    }

    pub(super) fn is_asking(&self) -> bool {
        self.asking.is_some()
    }

    /// Whether something has yet to run.
    pub(super) fn is_waiting(&self) -> bool {
        !self.all.is_empty()
    }

    pub(super) fn signal_sender(&self) -> Sender<Signal> {
        self.tx.clone()
    }

    pub(super) fn find(&self, name: &str, p: &Platform) -> Vec<Found> {
        self.apps.find(name, p).unwrap_or_default()
    }

    /// Whether the chain is there and waits for the rest of what the user is saying.
    pub(super) fn is_open(&self, id: u32) -> bool {
        self.all.iter().any(|c| c.id == id && c.open)
    }

    /// What has begun runs to its end, and nothing follows it.
    pub(super) fn close(&mut self, id: u32) {
        self.all.retain(|c| c.id != id);
    }

    /// What a chain opened before the user had finished speaking.
    pub(super) fn before(&self, id: u32) -> Vec<String> {
        let chain = self.all.iter().find(|c| c.id == id);
        chain.map(|c| c.before.clone()).unwrap_or_default()
    }

    /// Ends everything still waiting, and returns the commands that will not run.
    pub(super) fn stop(&mut self) -> Vec<String> {
        self.asking = None;
        let all = std::mem::take(&mut self.all);
        all.into_iter()
            .flat_map(|c| c.left)
            .map(|s| s.line)
            .collect()
    }
}

/// The plan for a line read by Cay's own parsers: a layout, a launch, or a radio on or off.
pub(super) fn own_plan(text: &str) -> Option<Plan> {
    let t = transcript(text);
    let words: Vec<&str> = text.split_whitespace().collect();
    let said = |from: usize| {
        let said = words[from..].join(" ");
        ArgValue::Text(said.trim_matches(['.', ',', '!', '?', '"']).to_owned())
    };
    let (skill, arg, value, from, to) = if windows::parse(text).is_some() {
        (windows::ARRANGE, "how", said(0), 0, words.len())
    } else if let Some((kind, on, at)) = radio::parse(text) {
        let skill = match kind {
            RadioKind::Wifi => "net.wifi",
            RadioKind::Bluetooth => "net.bluetooth",
        };
        let state = if on { "on" } else { "off" };
        (skill, "state", ArgValue::Enum(state.into()), at, at + 1)
    } else {
        let from = launch_at(&words)?;
        (APP_LAUNCH, "app", said(from), from, words.len())
    };
    one_line(t, skill, arg, value, from, to)
}

fn launch_plan(t: Transcript, name: String, from: usize, to: usize) -> Option<Plan> {
    one_line(t, APP_LAUNCH, "app", ArgValue::Text(name), from, to)
}

/// A plan of one skill with one argument, which the words from `from` to `to` gave.
fn one_line(
    t: Transcript,
    skill: &str,
    arg: &str,
    value: ArgValue,
    from: usize,
    to: usize,
) -> Option<Plan> {
    let span = t.span(u16::try_from(from + 1).ok()?, u16::try_from(to).ok()?)?;
    let arg_value = Arg::new(value, ArgProvenance::Transcript(span))?;
    let mut args = Args::default();
    args.0.insert(arg.into(), arg_value);
    Some(Plan {
        source: PlanSource::L0,
        lines: vec![PlanLine {
            skill: SkillId(skill.into()),
            args,
            refs: Vec::new(),
        }],
        transcript: t,
        list_version: None,
        wants_draft: false,
    })
}

/// Where the name starts in "launch <name>", or in "open <name> on my other account".
fn launch_at(words: &[&str]) -> Option<usize> {
    let lower: Vec<String> = words
        .iter()
        .map(|w| {
            w.to_lowercase()
                .trim_matches([',', '.', '!', '?'])
                .to_owned()
        })
        .collect();
    let account = lower.iter().any(|w| w == "account");
    let verb = match lower.first()?.as_str() {
        "launch" => true,
        "open" | "start" | "play" => account,
        _ => false,
    };
    // Several apps in one line are the model's to take apart.
    let several = lower.iter().any(|w| matches!(w.as_str(), "and" | "then")) || {
        let inner = &words[..words.len() - 1];
        inner.iter().any(|w| w.ends_with(','))
    };
    if !verb || several {
        return None;
    }
    let skip = |w: &String| matches!(w.as_str(), "the" | "my" | "game" | "app");
    let from = 1 + lower[1..].iter().take_while(|w| skip(w)).count();
    (from < words.len()).then_some(from)
}

impl Coord {
    /// The plan of "play <name>" or "start <name>" for a game that is installed. Music and videos are played
    /// too, so any other name is no game's.
    fn game_plan(&self, text: &str) -> Option<Plan> {
        let words: Vec<&str> = text.split_whitespace().collect();
        let verb = words.first()?.to_lowercase();
        if !matches!(verb.as_str(), "play" | "start" | "run") || words.len() < 2 {
            return None;
        }
        let name = words[1..].join(" ");
        let hits = self.chains.apps.find(&name, &self.platform).ok()?;
        let all_games = hits.iter().all(|f| matches!(f, Found::Title(_)));
        (all_games && !hits.is_empty())
            .then(|| launch_plan(transcript(text), name, 1, words.len()))
            .flatten()
    }

    /// The plan of "close <name>" for an app that is installed or open. Tabs, pages and dialogs are closed
    /// too, so any other name is no app's.
    fn close_plan(&self, text: &str) -> Option<Plan> {
        let (name, from, to) = close::parse(text)?;
        let apps = &self.chains.apps;
        let known = apps
            .find(&name, &self.platform)
            .is_ok_and(|f| !f.is_empty())
            || Close::windows(apps, &name, &self.platform).is_ok_and(|w| !w.is_empty());
        known
            .then(|| {
                one_line(
                    transcript(text),
                    close::CLOSE,
                    "app",
                    ArgValue::Text(name),
                    from,
                    to,
                )
            })
            .flatten()
    }

    /// The plan of a line that names an app or game of this PC, which no rule can tell from its words.
    pub(super) fn named_plan(&self, text: &str) -> Option<Plan> {
        self.game_plan(text).or_else(|| self.close_plan(text))
    }

    /// The plan of a line that is an app's name and nothing else: "Google Chrome" is the app and no search
    /// for "Chrome". A verb lost as the microphone opened leaves such a line too.
    pub(super) fn bare_app(&self, text: &str, found: &L0Result) -> Option<Plan> {
        let free = match found {
            L0Result::Miss => true,
            L0Result::Plan(p) => matches!(&p.lines[..], [l] if *l.skill.0 == *WEB_SEARCH),
            _ => false,
        };
        let words = text.split_whitespace().count();
        if !free || words > MAX_APP_WORDS {
            return None;
        }
        let name = text.trim().trim_matches(['.', ',', '!', '?', '"']);
        let hits = self.chains.apps.find(name, &self.platform).ok()?;
        let whole = |f: &Found| names::whole(f.name(), name);
        (!hits.is_empty() && hits.iter().all(whole))
            .then(|| launch_plan(transcript(text), name.to_owned(), 0, words))
            .flatten()
    }

    /// Whether the rules missed a line, or took all of it for the name of one app that isn't there:
    /// "open Word and Excel".
    pub(super) fn opens_nothing(&self, found: &L0Result) -> bool {
        match found {
            L0Result::Miss => true,
            L0Result::Plan(p) => !self.all_there(p),
            _ => false,
        }
    }

    /// Whether every app a plan opens is on this PC.
    pub(super) fn all_there(&self, p: &Plan) -> bool {
        p.lines.iter().all(|l| self.is_there(l))
    }

    /// A launch of nothing installed may mean a site, which a model can tell.
    fn is_there(&self, l: &PlanLine) -> bool {
        let name = l.args.text("app").filter(|_| *l.skill.0 == *APP_LAUNCH);
        name.is_none_or(|n| self.chains.apps.opened(n, &self.platform).is_some())
    }

    /// What a line the rules missed still says with no model: a game to play, an app to close, or several
    /// plain commands. Every one of those must be one Cay knows that stays on this PC, or none runs and the
    /// whole line goes to a model. Returns whether it took the line.
    pub(super) fn plain_commands(&mut self, text: &str, now: Instant) -> bool {
        if let Some(plan) = self.named_plan(text) {
            let by = By::User(Some(text.to_owned()));
            self.submit_for(plan, self.target, by, now);
            return true;
        }
        let Some(steps) = self.plain_steps(text) else {
            return false;
        };
        self.start_chain(steps, now);
        true
    }

    /// The commands of a line that joins only ones Cay knows.
    fn plain_steps(&self, text: &str) -> Option<Vec<Step>> {
        let lines = joined(text).filter(|l| l.iter().all(|l| self.is_plain(l)))?;
        let step = |(line, apart)| Step {
            line,
            when: When::Next,
            apart,
        };
        Some(lines.into_iter().zip(apart(text)).map(step).collect())
    }

    /// The plan the rules make of a line said on its own.
    pub(super) fn rule_plan(&self, line: &str) -> Option<Plan> {
        let ctx = Context::default();
        let found = route(&transcript(line), &self.rules, &self.aliases, &ctx);
        match self.without_model(line, found, false) {
            L0Result::Plan(plan) => Some(plan),
            _ => None,
        }
    }

    fn is_plain(&self, line: &str) -> bool {
        let plan = own_plan(line)
            .or_else(|| self.named_plan(line))
            .or_else(|| self.rule_plan(line));
        plan.is_some_and(|p| {
            p.lines.iter().all(|l| {
                let m = self.registry.manifests().get(&l.skill.0);
                let stays =
                    m.is_some_and(|m| m.side_effect.is_some_and(|s| s <= SideEffect::LocalWrite));
                stays && self.is_there(l)
            })
        })
    }

    /// Begins a line of joined commands, after asking about a "later" that says no more.
    pub(super) fn start_chain(&mut self, steps: Vec<Step>, now: Instant) {
        let Some(i) = steps.iter().position(|s| s.when == When::Later) else {
            let id = self.chains.next;
            self.chains.next += 1;
            self.chains.all.push(Chain {
                id,
                left: steps.into(),
                now: String::new(),
                failed: Vec::new(),
                app: None,
                seen: None,
                alone: false,
                planned: false,
                way: None,
                open: false,
                idle: false,
                before: Vec::new(),
                whole: None,
                at: None,
                _watch: None,
            });
            return self.next_in_chain(id, now);
        };
        let opens = own_plan(&steps[0].line).is_some_and(|p| *p.lines[0].skill.0 == *APP_LAUNCH)
            || steps[..i].iter().any(|s| {
                matches!(s.when, When::Opens(_)) || s.line.to_lowercase().starts_with("open")
            });
        let option = |key: &str, value: &str| ChoiceOption {
            shown: s(key, &[]),
            names: vec![s(key, &[])],
            value: value.into(),
        };
        let mut options = vec![
            option(strings::LATER_HALF_HOUR, "1800"),
            option(strings::LATER_HOUR, "3600"),
            option(strings::LATER_TWO_HOURS, "7200"),
        ];
        if opens {
            options.insert(0, option(strings::LATER_CLOSES, "closes"));
        }
        let question = s(strings::LATER_ASK, &[("line", &steps[i].line)]);
        self.ask(question, options, Then::Later(steps), now);
    }

    /// Runs a command the user has said in a line they are still saying, and returns the line's chain.
    pub(super) fn begin_in_chain(&mut self, id: Option<u32>, line: String, now: Instant) -> u32 {
        let id = id.unwrap_or_else(|| {
            self.chains.next += 1;
            self.chains.next - 1
        });
        let at = self.chains.all.iter().position(|c| c.id == id);
        let at = at.unwrap_or_else(|| {
            self.chains.all.push(Chain {
                id,
                left: VecDeque::new(),
                now: String::new(),
                failed: Vec::new(),
                app: None,
                seen: None,
                alone: false,
                planned: false,
                way: None,
                open: true,
                idle: true,
                before: Vec::new(),
                whole: None,
                at: None,
                _watch: None,
            });
            self.chains.all.len() - 1
        });
        let c = &mut self.chains.all[at];
        c.before.push(line.clone());
        c.left.push_back(Step {
            line,
            when: When::Next,
            apart: false,
        });
        if std::mem::take(&mut c.idle) {
            self.next_in_chain(id, now);
        }
        id
    }

    /// The user has finished a line whose first `done` commands have begun: the rest follows them, as the
    /// whole line would have run. Returns whether it does.
    pub(super) fn go_on(&mut self, id: u32, text: &str, done: usize, now: Instant) -> bool {
        let steps = parse(text).or_else(|| self.plain_steps(text));
        let begun = self.chains.before(id);
        let rest = match steps {
            Some(steps) => {
                let same = steps.len() > done
                    && steps[..done]
                        .iter()
                        .zip(&begun)
                        .all(|(s, b)| s.when == When::Next && same_words(&s.line, b));
                let later = steps.iter().any(|s| s.when == When::Later);
                if done == 0 || !same || later {
                    self.chains.close(id);
                    return false;
                }
                Some(steps)
            }
            None => None,
        };
        let Some(c) = self.chains.all.iter_mut().find(|c| c.id == id) else {
            return false;
        };
        c.open = false;
        match rest {
            Some(steps) => c.left.extend(steps.into_iter().skip(done)),
            // A planner is told what is done; the router is given only the rest.
            None if self.planner.is_some() => c.whole = Some(text.to_owned()),
            None => c.whole = Some(after_parts(text, done)),
        }
        if std::mem::take(&mut c.idle) {
            self.next_in_chain(id, now);
        }
        true
    }

    /// Runs what a planner made of a goal: in the goal's place, when it was a step of a line.
    pub(super) fn run_planned(
        &mut self,
        commands: Vec<String>,
        by: By,
        way: Option<Way>,
        now: Instant,
    ) {
        let mut steps: Vec<Step> = commands.iter().map(|c| one(c)).collect();
        // The planner's words say nothing of how the user joined them, so theirs do. One that also leans on
        // what they said before is in more than these words.
        let said = way.as_ref().filter(|w| w.also.is_empty());
        let free = said.map(|w| apart(&plainly(&w.goal))).unwrap_or_default();
        if free.len() == steps.len() && free.iter().skip(1).all(|f| *f) {
            for s in steps.iter_mut().skip(1) {
                s.apart = s.when == When::Next;
            }
        }
        let id = match by {
            By::Chain { id, .. } => id,
            _ => {
                self.chains.next += 1;
                self.chains.next - 1
            }
        };
        match self.chains.all.iter_mut().find(|c| c.id == id) {
            Some(c) => {
                c.planned = true;
                for step in steps.into_iter().rev() {
                    c.left.push_front(step);
                }
            }
            None => self.chains.all.push(Chain {
                id,
                left: steps.into(),
                now: String::new(),
                failed: Vec::new(),
                app: None,
                seen: None,
                alone: false,
                planned: true,
                way,
                open: false,
                idle: false,
                before: Vec::new(),
                whole: None,
                at: None,
                _watch: None,
            }),
        }
        self.next_in_chain(id, now);
    }

    fn next_in_chain(&mut self, id: u32, now: Instant) {
        let preview = self.preview.load(std::sync::atomic::Ordering::SeqCst);
        let Some(i) = self.chains.all.iter().position(|c| c.id == id) else {
            return;
        };
        let c = &mut self.chains.all[i];
        let Some(step) = c.left.front() else {
            if let Some(whole) = c.whole.take() {
                let target = self.window_now();
                let by = By::Chain { id, alone: false };
                return self.route_model(&whole, target, by, now);
            }
            c.idle = true;
            if !c.open {
                let Chain { way, failed, .. } = self.chains.all.remove(i);
                self.say_failed(&failed);
                if let Some(way) = way.filter(|_| !preview) {
                    self.commands_ended(way, false, now);
                }
            }
            return;
        };
        let line = step.line.clone();
        let (name, closes) = match &step.when {
            // Preview only arms nothing: each step says what it would do, one after another.
            _ if preview => return self.run_step(id, now),
            When::Next | When::Later => return self.run_step(id, now),
            When::In(long) => {
                c.at = Some(now + *long);
                return self.say_waiting(&line);
            }
            When::At(minute) => {
                let day = self.platform.shell.time_of_day();
                let wait = (minute * 60 + 24 * 3600 - day % (24 * 3600)) % (24 * 3600);
                c.at = Some(now + Duration::from_secs(wait.into()));
                return self.say_waiting(&line);
            }
            When::Opens(name) => (name.clone(), false),
            When::Closes(name) => (name.clone(), true),
        };
        let Some(name) = name.or_else(|| c.app.clone()) else {
            self.chains.all.remove(i);
            return self.say(s(strings::CHAIN_NO_APP, &[("line", &line)]));
        };
        let (stop, stopped) = bounded(0);
        c._watch = Some(stop);
        let seen = closes && c.seen.as_ref() == Some(&name);
        c.seen = Some(name.clone());
        let watch = Watch {
            seen,
            platform: self.platform.clone(),
            apps: self.chains.apps.clone(),
            name,
            closes,
            stopped,
        };
        let tx = self.chains.tx.clone();
        let _ = thread::Builder::new()
            .name("chain-watch".into())
            .spawn(move || {
                if let Some(seen) = watch.run() {
                    let _ = tx.send(Signal::App { chain: id, seen });
                }
            });
        self.say_waiting(&line);
    }

    fn say_waiting(&mut self, line: &str) {
        let task = self.new_task();
        self.tell(UiEvent::Done {
            task,
            line: s(strings::CHAIN_WAITING, &[("line", line)]),
            undo: false,
        });
    }

    fn run_step(&mut self, id: u32, now: Instant) {
        let Some(c) = self.chains.all.iter_mut().find(|c| c.id == id) else {
            return;
        };
        (c.at, c._watch) = (None, None);
        let Some(step) = c.left.pop_front() else {
            return;
        };
        c.alone |= step.when != When::Next;
        c.now.clone_from(&step.line);
        let alone = c.alone;
        if !self.route_quietly(&step.line, By::Chain { id, alone }, now) {
            self.chains.all.retain(|c| c.id != id);
            self.say(s(strings::CHAIN_BAD_LINE, &[("line", &step.line)]));
        }
    }

    pub(super) fn chain_timers(&mut self, now: Instant) {
        let due: Vec<u32> = self
            .chains
            .all
            .iter()
            .filter(|c| c.at.is_some_and(|at| now >= at))
            .map(|c| c.id)
            .collect();
        for id in due {
            self.run_step(id, now);
        }
    }

    /// How a chain's step ended. After one that failed only those run that stand apart from it, are read by
    /// Cay's own rules and stay on this PC. A "no" from the user ends them all.
    pub(super) fn chain_step_ended(&mut self, id: u32, how: &Stand, now: Instant) {
        if matches!(how, Stand::Done(_)) {
            return self.next_in_chain(id, now);
        }
        if let Some(i) = self.chains.all.iter().position(|c| c.id == id) {
            let mut chain = self.chains.all.remove(i);
            let (left, way) = (std::mem::take(&mut chain.left), chain.way.take());
            let whole = way.is_some();
            if let (Some(way), Stand::Failed(_)) = (way, how) {
                self.commands_ended(way, true, now);
            }
            let no = [strings::NOT_DONE, strings::STOPPED].map(|k| s(k, &[]));
            let goes_on = matches!(how, Stand::Failed(why) if !no.contains(why));
            let (go, left): (VecDeque<Step>, VecDeque<Step>) = left
                .into_iter()
                .partition(|s| goes_on && s.apart && self.is_plain(&s.line));
            if !left.is_empty() {
                let lines: Vec<String> = left.into_iter().map(|s| s.line).collect();
                // A goal that came down to commands is kept in its own words.
                if !whole {
                    self.left_undone(id, &lines);
                }
                self.say_dropped(&lines);
            }
            // What went on before this one hid the line of the one that failed first.
            let more = !chain.failed.is_empty();
            chain.failed.push(std::mem::take(&mut chain.now));
            if !go.is_empty() {
                chain.left = go;
                self.chains.all.push(chain);
                self.next_in_chain(id, now);
            } else if more {
                self.say_failed(&chain.failed);
            }
        }
    }

    /// Names the parts that failed once the others are done, whose lines came over theirs.
    fn say_failed(&self, lines: &[String]) {
        if !lines.is_empty() {
            let lines = lines.join("; ");
            self.say(s(strings::CHAIN_FAILED, &[("lines", &lines)]));
        }
    }

    pub(super) fn say_dropped(&self, lines: &[String]) {
        let lines = lines.join("; ");
        self.tell(UiEvent::Note(s(
            strings::CHAIN_DROPPED,
            &[("lines", &lines)],
        )));
    }

    /// Whether a chain may run this plan when nobody may be looking, and which app it opens.
    pub(super) fn chain_allows(&mut self, plan: &Plan, id: u32, alone: bool) -> bool {
        let safe = |l: &PlanLine| {
            let m = self.registry.manifests().get(&l.skill.0);
            m.is_some_and(|m| m.trigger_ok)
        };
        if alone && !plan.lines.iter().all(safe) {
            return false;
        }
        let opened = plan.lines.iter().rev().find(|l| *l.skill.0 == *APP_LAUNCH);
        if let Some(name) = opened.and_then(|l| l.args.text("app"))
            && let Some(c) = self.chains.all.iter_mut().find(|c| c.id == id)
        {
            c.app = Some(name.to_owned());
        }
        true
    }

    /// Asks what only the user can say. A newer question takes the place of one still open.
    pub(super) fn ask_choice(
        &mut self,
        choice: Choice,
        line: usize,
        plan: Plan,
        target: Option<WindowId>,
        by: By,
        now: Instant,
    ) {
        let then = Then::Arg {
            plan,
            line,
            arg: choice.arg,
            target,
            by,
        };
        self.ask(choice.question.0, choice.options, then, now);
    }

    fn ask(&mut self, title: String, options: Vec<ChoiceOption>, then: Then, now: Instant) {
        if let Some(old) = self.chains.asking.take() {
            self.cards.retain(|c| c.id != old.card);
            self.later.retain(|c| c.id != old.card);
            if self.folded.iter().any(|c| c.id == old.card) {
                self.folded.retain(|c| c.id != old.card);
                self.say_folded();
            }
            self.tell(UiEvent::CardGone(old.card));
            self.not_answered(old.then, now);
        }
        let task = self.new_task();
        let id = CardId(task.0.wrapping_mul(256).wrapping_add(254));
        let card = Card {
            id,
            task,
            kind: CardKind::Question,
            title: UserText(title),
            body: CardBody::Options(options.iter().map(|o| UserText(o.shown.clone())).collect()),
            accepts: Reply::Number(1..=options.len() as u8),
            number: None,
            armed_at: now,
            target_fingerprint: Fingerprint::None,
            expires: None,
        };
        self.chains.asking = Some(Asking {
            card: id,
            options,
            then,
        });
        self.show_card(card, now);
    }

    /// Takes an answer in words, such as "not the work one". `false` when it is none.
    pub(super) fn pick_by_words(&mut self, text: &str, now: Instant) -> bool {
        let Some(a) = &self.chains.asking else {
            return false;
        };
        let names: Vec<Vec<String>> = a.options.iter().map(|o| o.names.clone()).collect();
        let Some(i) = names::pick(text, &names) else {
            return false;
        };
        let card = a.card;
        self.picked(card, i as u8 + 1, now);
        true
    }

    /// The user picked option `n`, counted from 1.
    pub(super) fn picked(&mut self, card: CardId, n: u8, now: Instant) {
        let Some(a) = self.chains.asking.take_if(|a| a.card == card) else {
            return;
        };
        self.cards.retain(|c| c.id != card);
        self.tell(UiEvent::CardGone(card));
        self.sync_card_state(now);
        let Some(option) = a.options.into_iter().nth(usize::from(n).wrapping_sub(1)) else {
            return self.not_answered(a.then, now);
        };
        match a.then {
            Then::Arg {
                mut plan,
                line,
                arg,
                target,
                by,
            } => {
                let from = ArgProvenance::AppList {
                    list: PICKED.into(),
                };
                let value = Arg::new(ArgValue::Text(option.value), from);
                if let (Some(l), Some(value)) = (plan.lines.get_mut(line), value) {
                    l.args.0.insert(arg.into(), value);
                }
                self.submit_for(plan, target, by, now);
            }
            Then::Later(mut steps) => {
                let when = match option.value.parse() {
                    Ok(seconds) => When::In(Duration::from_secs(seconds)),
                    Err(_) => When::Closes(None),
                };
                if let Some(s) = steps.iter_mut().find(|s| s.when == When::Later) {
                    s.when = when;
                }
                self.start_chain(steps, now);
            }
        }
    }

    /// The question's card went without an answer. Returns whether it was one.
    pub(super) fn question_gone(&mut self, card: CardId, now: Instant) -> bool {
        let Some(a) = self.chains.asking.take_if(|a| a.card == card) else {
            return false;
        };
        self.not_answered(a.then, now);
        let task = self.new_task();
        self.tell(UiEvent::Done {
            task,
            line: s(strings::NOT_DONE, &[]),
            undo: false,
        });
        true
    }

    fn not_answered(&mut self, then: Then, now: Instant) {
        if let Then::Arg { by, .. } = then {
            self.ended(by, Stand::Failed(s(strings::NOT_DONE, &[])), now);
        }
    }

    pub(super) fn on_signal(&mut self, signal: Signal, now: Instant) {
        match signal {
            Signal::App { chain, seen: true } => self.run_step(chain, now),
            Signal::App { chain, seen: false } => {
                let Some(i) = self.chains.all.iter().position(|c| c.id == chain) else {
                    return;
                };
                let left = self.chains.all.remove(i).left;
                let lines: Vec<String> = left.into_iter().map(|s| s.line).collect();
                self.say(s(strings::CHAIN_NOT_SEEN, &[("lines", &lines.join("; "))]));
            }
            Signal::First { utt, what, account } => {
                self.on_first(utt, &what, account.as_deref(), now);
            }
            Signal::Meant(id, meant) => self.on_meant(id, meant, now),
            Signal::Icon(about, icon) => self.icon_read(about, icon),
            Signal::GameEnded(pid) => self.game_over(pid, now),
        }
    }

    /// This process is no game any more: it ended, or the user said it never was one.
    pub(super) fn game_over(&mut self, pid: u32, now: Instant) {
        if self.chains.playing.remove(&pid) {
            self.to_models(ToModels::Game { pid, on: false });
            self.game_gone(pid, now);
            if self.chains.playing.is_empty() {
                self.voice.game(false);
                self.sched_do(SchedCmd::GameEnded, now);
            }
        }
    }

    /// Frees the models when the window that came to the front is a game's: one a launcher installed,
    /// or any program that has the screen to itself through Direct3D. Returns the game's process.
    pub(super) fn notice_game(&mut self, w: WindowId, now: Instant) -> Option<u32> {
        let stale = |(at, _): &(Instant, Vec<PathBuf>)| now.duration_since(*at) > FOLDERS_KEPT;
        if self.chains.folders.as_ref().is_none_or(stale) {
            let titles = self.platform.launchers.titles().unwrap_or_default();
            let folders = titles.into_iter().map(|t| t.folder);
            let folders = folders.filter(|f| !f.as_os_str().is_empty()).collect();
            self.chains.folders = Some((now, folders));
        }
        let p = self.platform.windows.process(w).ok()?;
        if self.front.not.contains(&file_name(&p.exe).to_lowercase()) {
            return None;
        }
        let known = self.chains.folders.iter().flat_map(|(_, f)| f);
        let is_game = known.into_iter().any(|f| inside(&p.exe, f))
            || self.platform.shell.notification_state() == Ok(NotifState::FullscreenD3d);
        if !is_game {
            return None;
        }
        if !self.chains.playing.insert(p.pid) {
            return Some(p.pid);
        }
        let ended = self.platform.processes.watch_exit(p.pid);
        let tx = self.chains.tx.clone();
        let _ = thread::Builder::new()
            .name("game-watch".into())
            .spawn(move || {
                let _ = ended.recv();
                let _ = tx.send(Signal::GameEnded(p.pid));
            });
        self.to_models(ToModels::Game {
            pid: p.pid,
            on: true,
        });
        if self.chains.playing.len() == 1 {
            self.voice.game(true);
            self.sched_do(SchedCmd::GameStarted, now);
        }
        Some(p.pid)
    }
}

/// Waits for one app to open or close, on its own thread.
struct Watch {
    platform: Arc<Platform>,
    apps: Arc<Catalogue>,
    name: String,
    closes: bool,
    /// It was open a moment ago.
    seen: bool,
    stopped: Receiver<()>,
}

impl Watch {
    /// Whether it happened; `None` if nobody waits for it any more.
    fn run(&self) -> Option<bool> {
        let Some(found) = self.apps.opened(&self.name, &self.platform) else {
            return Some(false);
        };
        let running = || -> Vec<u32> {
            let all = self.platform.processes.enumerate().unwrap_or_default();
            let its = all.iter().filter(|p| found.runs_as(p));
            its.map(|p| p.pid).collect()
        };
        let shows = |pids: &[u32]| {
            let all = self.platform.windows.list().unwrap_or_default();
            all.iter().any(|w| w.on_screen && pids.contains(&w.app.pid))
        };
        if !self.seen {
            let end = Instant::now() + OPENS;
            loop {
                let pids = running();
                // One already running in the background can still be waited on to close.
                if shows(&pids) || (self.closes && !pids.is_empty()) {
                    break;
                }
                if Instant::now() >= end {
                    return Some(false);
                }
                self.pause(LOOK_EVERY)?;
            }
        }
        if !self.closes {
            return Some(true);
        }
        loop {
            match running().first() {
                Some(pid) => {
                    let gone = self.platform.processes.watch_exit(*pid);
                    select! {
                        recv(gone) -> _ => {}
                        recv(self.stopped) -> _ => return None,
                    }
                }
                None => {
                    self.pause(GONE_FOR)?;
                    if running().is_empty() {
                        return Some(true);
                    }
                }
            }
        }
    }

    /// `None` when the chain was dropped.
    fn pause(&self, long: Duration) -> Option<()> {
        let left = self.stopped.recv_timeout(long);
        (left == Err(crossbeam_channel::RecvTimeoutError::Timeout)).then_some(())
    }
}
