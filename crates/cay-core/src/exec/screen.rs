//! The screen loop for an app with no adapter: read, choose one action, gate and act through the same
//! step as every other skill, read back, repeat. It stops at 25 steps or 4 minutes, after two steps in a row
//! that changed nothing, or when an element it was told to use is gone after one more read
//! (docs/architecture.md, "Screen path"). Who chooses is behind [`StepChooser`]; a chooser only ever
//! gets the list, and the gate decides what a choice may do, whatever the page says.

use std::collections::BTreeMap;
use std::fmt;
use std::thread::sleep;
use std::time::{Duration, Instant};

use cay_platform::ElemState;
use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::ids::{ElemId, SkillId, WindowId};
use cay_skill_api::lock::HeldLocks;
use cay_skill_api::memory::Way;
use cay_skill_api::plan::PlanLine;
use cay_skill_api::skill::{Ctx, SkillError};
use cay_skill_api::text::UserText;
use cay_skill_api::{trail, web};

use super::TaskProvenance;
use super::composite::Step;
use super::step::{Executor, REFUSED, Stop, TaskEvent, TaskRun};
use crate::perception::{ScreenRead, clean, clean_to};
use crate::planner::{BROWSE, LAUNCH};
use crate::sched::{LOOP_STEP_LIMIT, LOOP_TIME_LIMIT, SchedCmd};
use crate::screen::{SCREEN_LIST, Screens};

const STEP_SKILL: &str = "t16.step";
/// The skill that presses a player's own button.
pub(super) const MEDIA: &str = "page.media";
pub(super) const KEYS: &str = "app.keys";
/// Steps in a row that may change nothing before the loop asks.
const STUCK_AFTER: u32 = 2;
/// How long a chooser's read may be planned for: only the first look uses it.
const READ_LIMIT: Duration = Duration::from_secs(8);

/// How often, and how far apart, to look for the page before this one once "back" was pressed.
const BACK_LOOKS: u32 = 10;
const BACK_POLL: Duration = Duration::from_millis(100);
/// How long "wait" waits at most, and how far apart it looks for what it waits for.
const WAIT: Duration = Duration::from_secs(1);
const WAIT_POLL: Duration = Duration::from_millis(100);
/// How much of a window's text a planner can get, a part at a time, in characters (est.).
const MAX_TEXT: usize = 24_000;
const TOO_LONG: &str = "\n(the rest is too long to show)";
/// How much of an address with its profile, or of why a step failed, the planner is told: cut short, it
/// can't tell which profile a page is in.
const NOTE_CHARS: usize = 200;
/// How many questions a planner may ask with no step between them.
const ROUNDS: u32 = 2;
/// How many of a planner's steps may fail in a row before its goal ends.
const MISSES: u32 = 3;

/// What a chooser gets: the goal, the last three steps, and the list as text. All of it is data, and
/// what came from the screen has had control characters and the grammar's symbols taken out.
pub struct Seen<'a> {
    pub goal: &'a str,
    pub recent: &'a [UserText],
    /// Every step so far.
    pub did: &'a [UserText],
    /// Steps in a row that changed nothing.
    pub unchanged: u32,
    pub title: String,
    pub list: String,
    /// The ids on the list.
    pub ids: Vec<ElemId>,
    /// What the window says, for a chooser that asked for a wide read; empty otherwise.
    pub text: String,
}

// All of it is what the user said or the screen showed.
impl fmt::Debug for Seen<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Seen")
            .field("recent", &self.recent.len())
            .finish_non_exhaustive()
    }
}

/// One action on the list a chooser was given.
#[derive(Clone, Debug)]
pub enum Action {
    Click(ElemId),
    /// `text` carries where it came from: the user's words or, for a draft, a page.
    Type(ElemId, Arg),
    /// The same, in place of what the box holds.
    Retype(ElemId, Arg),
    Enter,
    ScrollUp,
    ScrollDown,
    /// Opens an app or a page with its own skill, and works there from then on. With the name to say.
    Open(PlanLine, UserText),
    /// Fills the screen with the player in the window, or leaves that, with the skill for it.
    FullScreen(bool),
    /// The browser's page before this one.
    Back,
    /// Gives the screen a moment.
    Wait,
}

#[derive(Clone, Debug)]
pub enum Choice {
    Act(Action),
    /// The goal is met.
    Done,
    /// The same, with what to tell the user.
    Finished(UserText),
    /// The goal is these commands, for Cay to run in order. Only ever an opening.
    Hand(Vec<UserText>),
    /// It can't go on, and says why.
    Ask(UserText),
    /// The goal was overheard, and is not for Cay. Only ever an opening.
    NotMine,
    /// Only the user can say. With answers to pick from, the likeliest first; their own words do too.
    Question {
        question: UserText,
        options: Vec<UserText>,
    },
}

/// Picks the next step. The router path fills this with the model; tests script it. It runs with no
/// lock held.
pub trait StepChooser {
    fn choose(&mut self, seen: &Seen) -> Choice;

    /// A first step chosen before any screen is read. `None`: start with the window in front.
    fn opening(&mut self) -> Option<Choice> {
        None
    }

    /// What the user said to its question.
    fn answered(&mut self, _answer: &UserText) {}

    /// What the user said while it worked, which the goal has at its end from now on.
    fn added(&mut self, _text: &UserText) {}

    /// The step it chose last did not happen.
    fn missed(&mut self) {}

    /// Once its goal is met: how, to go that way again.
    fn learned(&mut self) -> Option<Way> {
        None
    }

    /// Whether it can use a longer list, with numbers for ids, and the window's text.
    fn wide(&self) -> bool {
        false
    }
}

/// How a loop ended, once its events are out.
enum End {
    Done,
    Asked(UserText),
    Quiet,
}

impl Executor<'_> {
    /// Runs a goal a planner works out as it goes, which may open apps and pages on the way.
    pub fn run_goal(&self, run: &TaskRun, screens: &Screens, chooser: &mut dyn StepChooser) {
        let mut prov = TaskProvenance::for_goal(run.plan);
        self.run_screen_task(run, &mut prov, screens, chooser);
    }

    /// Runs a screen task: the plan's one `t16.step` line with its goal in the transcript. Every action
    /// is its own step of the executor, so its gate, re-check and locks are the same as any skill's.
    pub fn run_screen_task(
        &self,
        run: &TaskRun,
        prov: &mut TaskProvenance,
        screens: &Screens,
        chooser: &mut dyn StepChooser,
    ) {
        let mut did = Vec::new();
        let none = HeldLocks::none();
        let start = Instant::now();
        let waited_before = self.waited.get();
        let mut steps = 0;
        let mut still = 0;
        let mut looked_again = false;
        // What was clicked last, and which of `did` says so.
        let mut clicked = None;
        // How many steps did nothing since one last did.
        let mut missed = 0;
        let goal = run.plan.transcript.words.iter().map(|w| w.w.as_str());
        let goal = goal.collect::<Vec<_>>().join(" ");
        let spent = || {
            start
                .elapsed()
                .saturating_sub(self.waited.get() - waited_before)
        };
        let far_enough = || End::Asked(UserText("I got this far, then stopped.".into()));
        // How many questions in a row, with no step between them.
        let mut rounds = 0;
        // An "open" moves the task to the window that comes up.
        let mut target = run.target;
        let wide = chooser.wide();
        if wide {
            screens.moved(run.id, wide);
        }
        // What was opened last could not be seen, and no step was taken since.
        let mut unsure = false;
        let mut opening = chooser.opening();
        let end = loop {
            // It may have come up since, over the window that was in front instead.
            if unsure && let Some(w) = self.other_in_front(target) {
                target = Some(w);
                screens.opened(run.id, wide);
            }
            let run = &at(run, target);
            // No lock is held here, so one taken back means nothing.
            if run.cancel.is_cancelled() || self.taken_back().is_err() {
                break End::Quiet;
            }
            for text in self.added.take() {
                prov.answered(&text);
                chooser.added(&text);
                did.push(UserText(format!(
                    "The user just said: {}",
                    clean_to(&text.0, NOTE_CHARS)
                )));
                // What the first place was picked for may have changed.
                (opening, rounds, missed, still) = (None, 0, 0, 0);
            }
            match opening.take() {
                Some(Choice::Act(Action::Open(line, name))) => {
                    self.doing(run, format!("Opening {}", clean(&name.0)));
                    let opened = match self.open(run, prov, steps as usize, line) {
                        Ok(_) if self.previewing() => break End::Done,
                        Ok(opened) => opened,
                        // A planner may know another way, or another name.
                        Err(Stop::Failed(why, _)) if wide && missed < MISSES => {
                            missed += 1;
                            self.send(TaskEvent::Sched(SchedCmd::StepEnded { task: run.id }));
                            steps += 1;
                            did.push(UserText(format!(
                                "Could not open {}: {}",
                                clean_to(&name.0, NOTE_CHARS),
                                clean_to(&why.0, NOTE_CHARS)
                            )));
                            chooser.missed();
                            continue;
                        }
                        Err(stop) => break end_of(stop),
                    };
                    (target, unsure) = (opened.window, !opened.seen);
                    steps += 1;
                    rounds = 0;
                    still = 0;
                    screens.opened(run.id, wide);
                    let name = clean_to(&name.0, NOTE_CHARS);
                    did.push(UserText(if wide && opened.no_app && !web::is_address(&name) {
                        format!(
                            "No app is called {name}, so opened it or a search for it on the web"
                        )
                    } else {
                        format!("Opened {name}")
                    }));
                    continue;
                }
                Some(Choice::Ask(why)) => break End::Asked(why),
                Some(Choice::NotMine) => {
                    self.send(TaskEvent::NotMine(run.id));
                    break End::Done;
                }
                Some(Choice::Question { question, options }) => {
                    if rounds == ROUNDS {
                        break End::Asked(UserText("I'll leave this one with you.".into()));
                    }
                    rounds += 1;
                    let answer = match self.ask_user(run, &question, &options) {
                        Ok(Some(answer)) => answer,
                        Ok(None) | Err(_) => break End::Quiet,
                    };
                    prov.answered(&answer);
                    chooser.answered(&answer);
                    steps += 1;
                    did.push(UserText(format!(
                        "Asked the user: {} Their answer: {}",
                        clean_to(&question.0, NOTE_CHARS),
                        clean_to(&answer.0, NOTE_CHARS)
                    )));
                    // They may have used the window meanwhile.
                    screens.moved(run.id, wide);
                    still = 0;
                    continue;
                }
                Some(Choice::Hand(commands)) => {
                    self.send(TaskEvent::Commands {
                        task: run.id,
                        commands,
                    });
                    break End::Done;
                }
                _ => {}
            }
            let ctx = self.ctx(run, &none, Instant::now() + READ_LIMIT);
            if over_limit(steps, spent()) {
                break far_enough();
            }
            let looked = Instant::now();
            let read = match screens.seen(&ctx) {
                Ok(r) => r,
                Err(e) => break end_of(e.into()),
            };
            if wide && read.secret_on_screen() {
                // Nothing of a screen with a password box goes to a planner.
                break End::Asked(UserText(
                    "There's a password box here. Sign in yourself, then ask me again.".into(),
                ));
            }
            if read.list.is_empty() && !wide {
                break End::Asked(UserText("I can't see anything clickable here.".into()));
            }
            // Without it a planner that turned something on may go on to turn it off.
            if let Some((n, e)) = clicked.take() {
                let UserText(said) = &mut did[n];
                match read.same_as(&e).and_then(|now| now.state) {
                    Some(ElemState::On) => said.push_str(", which is now on"),
                    Some(ElemState::Off) => said.push_str(", which is now off"),
                    _ => {}
                }
            }
            let recent = &did[did.len().saturating_sub(3)..];
            let seen = Seen {
                goal: &goal,
                recent,
                did: &did,
                unchanged: still,
                title: clean(read.title.as_str()),
                list: if wide {
                    read.render_wide()
                } else {
                    read.render()
                },
                ids: read.list.iter().map(|e| e.id).collect(),
                text: if wide {
                    text_of(&ctx, &read)
                } else {
                    String::new()
                },
            };
            trail::note("screen.look", || {
                let (things, text) = (seen.ids.len(), seen.text.len());
                let ms = looked.elapsed().as_millis();
                format!("{ms} ms: {things} things, {text} bytes of text, unchanged {still}")
            });
            let choice = chooser.choose(&seen);
            // What the user said meanwhile comes before what was chosen without it.
            if wide && (self.taken_back().is_err() || !self.added.borrow().is_empty()) {
                continue;
            }
            let action = match choice {
                Choice::Done | Choice::Hand(_) | Choice::NotMine => break End::Done,
                Choice::Finished(line) => {
                    self.send(TaskEvent::Told { task: run.id, line });
                    break End::Done;
                }
                Choice::Ask(why) => break End::Asked(why),
                // A chooser that used up the time does not get to act on what it read back then.
                Choice::Act(_) if over_limit(steps, spent()) => break far_enough(),
                next @ (Choice::Act(Action::Open(..)) | Choice::Question { .. }) => {
                    opening = Some(next);
                    continue;
                }
                Choice::Act(Action::Wait) => {
                    steps += 1;
                    did.push(UserText("Waited".into()));
                    if let Err(e) = self.wait(&ctx, screens, &read, unsure) {
                        break end_of(e.into());
                    }
                    continue;
                }
                Choice::Act(a) => a,
            };
            let Some(line) = line_for(run, &action, &read) else {
                // Its list went out of date while it chose, or it named no such element.
                if std::mem::replace(&mut looked_again, true) {
                    break End::Asked(UserText("I can't find that on the screen.".into()));
                }
                if let Err(e) = screens.reread(&ctx) {
                    break end_of(e.into());
                }
                continue;
            };
            looked_again = false;
            let own = matches!(action, Action::FullScreen(_));
            let target = chosen(&action, &read);
            // It sets out now, so it is there by the time of the press, which looks at the screen first.
            if let Some(r) = target.as_ref().and_then(|t| t.rect) {
                let _ = self.platform.overlay.point(r.centre());
            }
            screens.choose(run.id, target);
            if wide {
                self.doing(run, doing(&action, &read));
            }
            let step = Step {
                line,
                fields: BTreeMap::new(),
            };
            match self.run_line(run, prov, steps as usize, &step, &[]) {
                // It did nothing, so the next look would see the same screen and choose the same step.
                Ok(_) if self.previewing() => break End::Done,
                Ok(_) => {}
                // The page moved on under it, or something was in the way: the planner looks again and may
                // see another way. Never after a send, which may have gone, unless the gate held it back.
                Err(Stop::Failed(why, code))
                    if wide
                        && missed < MISSES
                        && (own || code == REFUSED || !screens.sending(run.id)) =>
                {
                    missed += 1;
                    trail::note("screen.missed", || format!("{missed} in a row: {}", why.0));
                    self.send(TaskEvent::Sched(SchedCmd::StepEnded { task: run.id }));
                    steps += 1;
                    let what = if own {
                        "Pressed nothing".into()
                    } else {
                        format!("This did not work: {}", doing(&action, &read))
                    };
                    did.push(UserText(format!(
                        "{what}. {}",
                        clean_to(&why.0, NOTE_CHARS)
                    )));
                    screens.moved(run.id, wide);
                    chooser.missed();
                    continue;
                }
                Err(Stop::Changed) => {
                    self.send(TaskEvent::Sched(SchedCmd::StepEnded { task: run.id }));
                    steps += 1;
                    did.push(UserText(format!(
                        "Did not do this, as the user had more to say: {}",
                        doing(&action, &read)
                    )));
                    screens.moved(run.id, wide);
                    chooser.missed();
                    continue;
                }
                Err(stop) => break end_of(stop),
            }
            steps += 1;
            rounds = 0;
            missed = 0;
            unsure = false;
            did.push(UserText(summary(&action, &read)));
            if let (true, Action::Click(id)) = (wide, &action) {
                clicked = read.find(*id).map(|e| (did.len() - 1, e.clone()));
            }
            if own {
                // That skill ended this task's look at the screen.
                screens.moved(run.id, wide);
                still = 0;
                continue;
            }
            let changed = if matches!(action, Action::Back) {
                // The key press read nothing back, so what was read before is a page that has gone.
                let before = read.render_wide();
                let mut looks = 0..BACK_LOOKS;
                loop {
                    match screens.reread(&ctx) {
                        Ok(now) if now.render_wide() != before => break true,
                        _ if looks.next().is_none() => break false,
                        _ => sleep(BACK_POLL),
                    }
                }
            } else {
                screens.changed(run.id)
            };
            still = if changed { 0 } else { still + 1 };
            // A planner is told that a step changed nothing, and gets to say that what it looked for is
            // not there.
            if still >= if wide { 2 * STUCK_AFTER } else { STUCK_AFTER } {
                break End::Asked(UserText("The screen isn't changing, so I stopped.".into()));
            }
        };
        let ctx = self.ctx(run, &none, Instant::now());
        screens.end(&ctx);
        if wide && !self.previewing() {
            self.send(TaskEvent::Went {
                task: run.id,
                did: did.clone(),
                way: chooser.learned().map(Box::new),
            });
        }
        match end {
            End::Done => self.send(TaskEvent::Sched(SchedCmd::TaskDone { task: run.id })),
            End::Quiet => {}
            End::Asked(why) => {
                self.send(TaskEvent::Asked {
                    task: run.id,
                    why,
                    did,
                });
                self.send(TaskEvent::Sched(SchedCmd::TaskFailed { task: run.id }));
            }
        }
    }
}

impl Executor<'_> {
    fn doing(&self, run: &TaskRun, title: String) {
        self.send(TaskEvent::Doing {
            task: run.id,
            title: UserText(title),
        });
    }

    /// Waits a moment, or until there is something to use or a search box where `seen` had none. `unsure`:
    /// or until another window comes to the front, which the loop then moves to.
    fn wait(
        &self,
        ctx: &Ctx,
        screens: &Screens,
        seen: &ScreenRead,
        unsure: bool,
    ) -> Result<(), SkillError> {
        let search = |r: &ScreenRead| r.list.iter().any(|e| e.hints.search);
        let until = Instant::now() + WAIT;
        loop {
            sleep(WAIT_POLL);
            if ctx.cancel.is_cancelled() || unsure && self.other_in_front(ctx.target).is_some() {
                return Ok(());
            }
            let over = Instant::now() >= until;
            let now = match screens.reread(ctx) {
                // A window still coming up may not answer for a moment.
                Err(_) if !over => continue,
                now => now?,
            };
            if seen.list.is_empty() && !now.list.is_empty() || !search(seen) && search(&now) {
                // The rest of the page comes right behind it.
                return screens.filled(ctx).map(drop);
            }
            if over {
                return Ok(());
            }
        }
    }

    /// The window in front, if it is not `than` and not one of Cay's own.
    fn other_in_front(&self, than: Option<WindowId>) -> Option<WindowId> {
        let windows = &self.platform.windows;
        let own = |w| {
            windows
                .process(w)
                .is_ok_and(|p| p.pid == std::process::id())
        };
        let front = windows.foreground().filter(|w| Some(*w) != than)?;
        (!own(front)).then_some(front)
    }

    /// Runs one opening step.
    fn open(
        &self,
        run: &TaskRun,
        prov: &mut TaskProvenance,
        i: usize,
        mut line: PlanLine,
    ) -> Result<Opened, Stop> {
        let before = run.target;
        // It needs no window of its own, and the one worked in may have closed.
        let run = &at(run, None);
        let mut no_app = false;
        // A name no app here has is a site's.
        if &*line.skill.0 == LAUNCH {
            let none = HeldLocks::none();
            let ctx = self.ctx(run, &none, Instant::now() + READ_LIMIT);
            let app = self.reg.get(&line.skill);
            no_app = app.is_none_or(|a| {
                matches!(a.check(&line.args, &ctx), Err(SkillError::Precondition(_)))
            });
            // One the user never said is the planner's guess, such as "Paint" for "Painter".
            if no_app
                && let Some(ArgValue::Text(name)) = line.args.0.get("app").map(Arg::value)
                && !prov.said(name)
            {
                let why = "no app has that name. Use the name in the goal, or a website's address";
                return Err(Stop::Failed(UserText(why.into()), "precondition".into()));
            }
            if no_app && let Some(name) = line.args.0.remove("app") {
                line.args.0.insert("site".into(), name);
                line.skill = SkillId(BROWSE.into());
            }
        }
        let step = Step {
            line,
            fields: BTreeMap::new(),
        };
        let (_, seen) = self.run_line(run, prov, i, &step, &[])?;
        let front = self.other_in_front(None);
        Ok(Opened {
            window: front.or(before),
            no_app,
            seen: seen && front.is_some(),
        })
    }
}

/// What an opening step left.
struct Opened {
    /// The window in front after it, or the one before it while that is none to work in.
    window: Option<WindowId>,
    /// The name was no app's.
    no_app: bool,
    /// It was seen to open.
    seen: bool,
}

/// The same task, working in `target`.
fn at<'a>(run: &TaskRun<'a>, target: Option<WindowId>) -> TaskRun<'a> {
    TaskRun {
        id: run.id,
        plan: run.plan,
        profile: run.profile.clone(),
        target,
        cancel: run.cancel.clone(),
        start: run.start,
    }
}

/// What the window says, cut to what a planner needs: a page's own text, or the text on show.
fn text_of(ctx: &Ctx, read: &ScreenRead) -> String {
    let page = read
        .raw
        .iter()
        .filter(|e| e.role == "document")
        .max_by_key(|e| i64::from(e.rect.w) * i64::from(e.rect.h))
        .and_then(|e| ctx.platform.a11y.document_text(e).ok())
        .filter(|t| !t.trim().is_empty());
    let text = page.unwrap_or_else(|| {
        let texts = read.raw.iter().filter(|e| e.role == "text");
        texts
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    });
    let lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let text = lines.collect::<Vec<_>>().join("\n");
    match text.char_indices().nth(MAX_TEXT) {
        Some((end, _)) => format!("{}{TOO_LONG}", &text[..end]),
        None => text,
    }
}

/// Whether a loop has used its steps or its own time, which leaves out waits on cards and locks.
pub(crate) fn over_limit(steps: u32, active: Duration) -> bool {
    steps >= LOOP_STEP_LIMIT || active >= LOOP_TIME_LIMIT
}

fn end_of(stop: Stop) -> End {
    match stop {
        Stop::Quiet | Stop::Changed => End::Quiet,
        Stop::Failed(why, _) => End::Asked(why),
    }
}

fn chosen(action: &Action, read: &ScreenRead) -> Option<crate::perception::ListElem> {
    match action {
        Action::Click(id) | Action::Type(id, _) | Action::Retype(id, _) => read.find(*id).cloned(),
        Action::Enter
        | Action::ScrollUp
        | Action::ScrollDown
        | Action::Open(..)
        | Action::FullScreen(_)
        | Action::Back
        | Action::Wait => None,
    }
}

/// What the island shows while a step runs.
fn doing(action: &Action, read: &ScreenRead) -> String {
    let name = |id: &ElemId| {
        read.find(*id)
            .map_or(String::new(), |e| clean(e.name.as_str()))
    };
    match action {
        Action::Click(id) => format!("Clicking {}", name(id)),
        Action::Type(id, _) => format!("Typing into {}", name(id)),
        Action::Retype(id, _) => format!("Changing what is in {}", name(id)),
        Action::Enter => "Pressing Enter".into(),
        Action::ScrollUp | Action::ScrollDown => "Scrolling".into(),
        Action::FullScreen(true) => "Going full screen".into(),
        Action::FullScreen(false) => "Leaving full screen".into(),
        Action::Back => "Going back".into(),
        Action::Open(_, n) => format!("Opening {}", clean(&n.0)),
        Action::Wait => "Waiting".into(),
    }
}

fn summary(action: &Action, read: &ScreenRead) -> String {
    let name = |id: &ElemId| {
        read.find(*id)
            .map_or(String::new(), |e| clean(e.name.as_str()))
    };
    match action {
        Action::Click(id) => format!("Clicked {}", name(id)),
        Action::Type(id, _) => format!("Typed into {}", name(id)),
        Action::Retype(id, _) => format!("Typed in place of what was in {}", name(id)),
        Action::Enter => "Pressed Enter".into(),
        Action::ScrollUp | Action::ScrollDown => "Scrolled".into(),
        Action::FullScreen(true) => {
            "Made it full screen, though its button may look the same".into()
        }
        Action::FullScreen(false) => "Left full screen".into(),
        Action::Back => "Went back a page".into(),
        Action::Open(_, n) => format!("Opened {}", clean(&n.0)),
        Action::Wait => "Waited".into(),
    }
}

/// The step as the route line would name it, `act1`, `elem1` and `text1`. The action word and the
/// element carry the same provenance a parsed route line gives them. `None` for an id not on the list.
fn line_for(run: &TaskRun, action: &Action, read: &ScreenRead) -> Option<PlanLine> {
    let words = u16::try_from(run.plan.transcript.words.len()).ok()?;
    let whole = run.plan.transcript.span(1, words)?;
    let act = |name: &str| {
        Arg::new(
            ArgValue::Enum(name.into()),
            ArgProvenance::Transcript(whole),
        )
    };
    let elem = |id: ElemId| {
        read.find(id)?;
        Arg::new(
            ArgValue::Elem(id, read.version),
            ArgProvenance::AppList {
                list: SCREEN_LIST.into(),
            },
        )
    };
    let mut args = BTreeMap::new();
    let mut skill = STEP_SKILL;
    match action {
        Action::Click(id) => {
            args.insert("act1".into(), act("click")?);
            args.insert("elem1".into(), elem(*id)?);
        }
        Action::Type(id, text) | Action::Retype(id, text) => {
            let over = matches!(action, Action::Retype(..));
            args.insert("act1".into(), act(if over { "retype" } else { "type" })?);
            args.insert("elem1".into(), elem(*id)?);
            args.insert("text1".into(), text.clone());
        }
        Action::Enter => {
            args.insert("act1".into(), act("enter")?);
        }
        Action::ScrollUp => {
            args.insert("act1".into(), act("scroll_up")?);
        }
        Action::ScrollDown => {
            args.insert("act1".into(), act("scroll_down")?);
        }
        Action::FullScreen(on) => {
            skill = MEDIA;
            let what = if *on {
                "full screen"
            } else {
                "exit full screen"
            };
            args.insert("action".into(), act(what)?);
        }
        Action::Back => {
            skill = KEYS;
            args.insert("action".into(), act("go back")?);
        }
        Action::Open(..) | Action::Wait => return None,
    }
    Some(PlanLine {
        skill: SkillId(skill.into()),
        args: Args(args),
        refs: Vec::new(),
    })
}
