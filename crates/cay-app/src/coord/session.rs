//! A voice session: the microphone stays open after the first command, and whatever is said next is a new
//! command, an answer, more about the goal under way, or nothing to do with Cay (docs/architecture.md,
//! "Voice session"). What the rules know runs at once. For the rest a planner says whose words they are.
//! Nobody's words send, delete or buy anything here that a card would not have asked about.

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use cay_core::exec::gate::{ARM_DELAY, Answer};
use cay_core::exec::step::WorkerCmd;
use cay_core::input::Input;
use cay_core::planner::{Meant, meant_for};
use cay_core::router::l0::L0Result;
use cay_core::router::l0::reply::Reply as Heard;
use cay_skill_api::card::CardKind;
use cay_skill_api::ids::TaskId;
use cay_skill_api::skill::CancelToken;
use cay_skill_api::text::UserText;
use cay_skills::names;

use super::chains::{Signal, own_plan};
use super::models::ToModels;
use super::worker::Job;
use super::{By, Coord, Held, UiEvent, chain_said, routine_said, small_talk};
use crate::strings::{self, s};

/// With nothing asked of Cay for this long, the microphone closes (est.).
const IDLE: Duration = Duration::from_secs(5 * 60);
/// How soon it looks again when that time comes in the middle of a task or a sentence.
const LOOK_AGAIN: Duration = Duration::from_secs(10);
/// The next words after a question are its answer, whoever they sound like, for this long (est.).
const ANSWER_SOON: Duration = Duration::from_secs(20);
/// The most Cay says aloud of one line.
const ALOUD_CHARS: usize = 160;
/// How fast it speaks, in characters a second, and how long a room keeps the end of it (both est.).
const CHARS_A_SECOND: usize = 12;
const DIES_AWAY: Duration = Duration::from_secs(1);

/// Words that stop the work itself, whatever card shows.
const STOPS: &[&str] = &["stop", "stop it", "stop that", "ruko", "ruk jao"];
/// Words that say no to a question, and nothing to a task.
const REFUSES: &[&str] = &["no", "nahi", "nope"];

/// Words a planner is asked about. They are the user's, or somebody's, so it has no `Debug`.
pub(super) struct Judged {
    text: String,
    press: Held,
    task: TaskId,
    /// Ends the question when nobody waits for its answer.
    cancel: CancelToken,
}

impl Drop for Judged {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub(super) struct Session {
    idle_at: Instant,
    /// Someone is speaking.
    speaking: bool,
    /// The utterance already acted on, at a pause in it.
    acted: Option<u64>,
}

/// The last line said aloud, and when the room is quiet again.
pub(super) struct Aloud {
    words: Vec<String>,
    until: Instant,
}

fn words(text: &str) -> Vec<String> {
    let bare = |w: &str| {
        let w: String = w.chars().filter(|c| c.is_alphanumeric()).collect();
        w.to_lowercase()
    };
    let words = text.split_whitespace().map(bare);
    words.filter(|w| !w.is_empty()).collect()
}

/// Whether most of what was heard is in the line being said.
fn echoes(said: &[String], heard: &[String]) -> bool {
    let same = heard.iter().filter(|w| said.contains(w)).count();
    !heard.is_empty() && same * 5 >= heard.len() * 3
}

/// What of a line to say: its first sentence.
fn aloud(line: &str) -> String {
    let line = line.trim();
    let end = line
        .char_indices()
        .find(|(i, c)| {
            let next = line[i + c.len_utf8()..].chars().next();
            matches!(c, '.' | '!' | '?' | '।' | '\n') && next.is_none_or(char::is_whitespace)
        })
        .map_or(line.len(), |(i, c)| i + c.len_utf8());
    let first = &line[..end];
    if first.chars().count() <= ALOUD_CHARS {
        return first.to_owned();
    }
    let cut: String = first.chars().take(ALOUD_CHARS).collect();
    cut.rsplit_once(' ')
        .map_or(cut.clone(), |(whole, _)| whole.to_owned())
}

fn plain(text: &str) -> String {
    words(text).join(" ")
}

impl Coord {
    pub(super) fn session_began(&mut self, now: Instant) {
        self.session = Some(Session {
            idle_at: now + IDLE,
            speaking: false,
            acted: None,
        });
    }

    /// The microphone is closed, or about to be.
    pub(super) fn session_over(&mut self) {
        if self.session.take().is_some() {
            self.hush();
        }
    }

    /// Someone began to speak. Until now nothing had said that a command may be coming.
    pub(super) fn on_started(&mut self, utt: u64, at: Instant) {
        let Some((held, _)) = self.capture.as_mut().filter(|(p, _)| p.utt == utt) else {
            return;
        };
        (held.at, held.target) = (at, self.target);
        if let Some(session) = &mut self.session {
            session.speaking = true;
        }
        self.hush();
        self.to_models(ToModels::Press);
        self.ready_planner();
    }

    pub(super) fn on_mic_lost(&mut self, utt: u64, now: Instant) {
        // An older session's, or one that has ended meanwhile.
        if self.capture.as_ref().is_none_or(|(p, _)| p.utt != utt) {
            return;
        }
        self.troubles.no_mic = true;
        self.machine_step(Input::EndSession, now);
        self.say(s(strings::MIC_UNAVAILABLE, &[]));
    }

    pub(super) fn spoke_up(&mut self) {
        if let Some(session) = &mut self.session {
            session.speaking = false;
        }
    }

    pub(super) fn next_idle(&self) -> Option<Instant> {
        self.session.as_ref().map(|s| s.idle_at)
    }

    pub(super) fn end_if_idle(&mut self, now: Instant) {
        let busy = !self.tasks.is_empty() || !self.cards.is_empty();
        let Some(session) = self.session.as_mut().filter(|s| now >= s.idle_at) else {
            return;
        };
        if busy || session.speaking {
            session.idle_at = now + LOOK_AGAIN;
        } else {
            self.machine_step(Input::EndSession, now);
        }
    }

    /// Cay was asked for something.
    pub(super) fn still_wanted(&mut self, now: Instant) {
        if let Some(session) = &mut self.session {
            session.idle_at = now + IDLE;
        }
    }

    /// Says a line aloud, in a session, unless the user is speaking or wants none said.
    pub(super) fn say_aloud(&self, line: &str) {
        let quiet = self.silent || self.front.withheld;
        if quiet || self.session.as_ref().is_none_or(|s| s.speaking) {
            return;
        }
        let line = aloud(line);
        let takes = Duration::from_secs((line.chars().count() / CHARS_A_SECOND) as u64);
        *self.aloud.borrow_mut() = Some(Aloud {
            words: words(&line),
            until: Instant::now() + takes + DIES_AWAY,
        });
        self.platform.audio.speak(&line);
    }

    fn hush(&self) {
        // Asking costs a message to another thread, so only when something may be playing.
        let mut aloud = self.aloud.borrow_mut();
        if let Some(a) = aloud.as_mut()
            && a.until > Instant::now()
        {
            a.until = Instant::now() + DIES_AWAY;
            self.platform.audio.hush();
        }
    }

    /// Whether words that began at `at` are Cay's own, come back through the microphone.
    fn own_voice(&self, text: &str, at: Instant) -> bool {
        let aloud = self.aloud.borrow();
        let aloud = aloud.as_ref().filter(|a| at < a.until);
        aloud.is_some_and(|a| echoes(&a.words, &words(text)))
    }

    fn working(&self) -> bool {
        !self.tasks.is_empty() || self.chains.is_waiting()
    }

    /// Words at a pause. Only a stop doesn't wait to see whether more come.
    pub(super) fn hear_stop(&mut self, utt: u64, text: &str, now: Instant) {
        let Some((press, _)) = self.capture.as_ref().filter(|(p, _)| p.utt == utt) else {
            return;
        };
        let at = press.at;
        if STOPS.contains(&plain(text).as_str()) && self.working() && !self.own_voice(text, at) {
            self.stop_by_voice(text, now);
            if let Some(session) = &mut self.session {
                session.acted = Some(utt);
            }
        }
    }

    fn stop_by_voice(&mut self, text: &str, now: Instant) {
        self.stop_work(now);
        self.heard(text, false, now);
    }

    pub(super) fn heard(&mut self, text: &str, ignored: bool, now: Instant) {
        if !ignored {
            self.still_wanted(now);
        }
        self.tell(UiEvent::Heard {
            said: text.to_owned(),
            ignored,
        });
    }

    /// One utterance's words, in a session.
    pub(super) fn route_in_session(&mut self, text: &str, press: Held, now: Instant) {
        let acted = self.session.as_ref().and_then(|s| s.acted);
        if acted == Some(press.utt) || self.own_voice(text, press.at) {
            return;
        }
        let said = plain(text);
        let reply = match self.by_rules(text, true, now) {
            L0Result::Reply(r) => Some(r),
            L0Result::ListPick(n) => Some(Heard::Number(n)),
            _ => None,
        };
        if STOPS.contains(&said.as_str()) && self.working() {
            return self.stop_by_voice(text, now);
        }
        let to_cards = !self.cards.is_empty() && self.can_answer_cards(press.at);
        if reply == Some(Heard::EndSession) && !(to_cards && self.is_asked()) {
            self.heard(text, false, now);
            return self.machine_step(Input::EndSession, now);
        }
        if to_cards && self.answer_in_session(text, reply, press, now) {
            return;
        }
        match reply {
            Some(Heard::No) if self.working() && !REFUSES.contains(&said.as_str()) => {
                return self.stop_by_voice(text, now);
            }
            // An answer to nothing: someone else's, or too late.
            Some(_) => return self.heard(text, true, now),
            None => {}
        }
        if self.is_command(text, now) {
            self.heard(text, false, now);
            return self.route_line(text, press.at, false, now);
        }
        match self.goal_under_way() {
            Some(task) => self.judge(text, press, task),
            None => {
                self.heard(text, false, now);
                self.route_line(text, press.at, false, now);
            }
        }
    }

    /// A planner's question waits, which any words may answer.
    fn is_asked(&self) -> bool {
        self.planners().is_some()
    }

    /// Whether the words answered what shows.
    fn answer_in_session(
        &mut self,
        text: &str,
        reply: Option<Heard>,
        press: Held,
        now: Instant,
    ) -> bool {
        if let Some(card) = self.planners() {
            let (id, task, armed) = (card.id, card.task, card.armed_at);
            let named = self.named_option(id, text);
            let ready = press.at >= armed + ARM_DELAY;
            if let Some(n) = named.filter(|_| ready) {
                self.heard(text, false, now);
                self.pick_for_planner(id, n);
                self.sync_card_state(now);
                return true;
            }
            let soon = press.at < armed + ANSWER_SOON;
            if soon || reply.is_some() {
                if self.answer_question(text, press.at, now) {
                    self.heard(text, false, now);
                    return true;
                }
            } else if !self.is_command(text, now) {
                self.judge(text, press, task);
                return true;
            }
        }
        if self.pick_by_words(text, now) {
            self.heard(text, false, now);
            return true;
        }
        let Some(reply) = reply else { return false };
        self.heard(text, false, now);
        let answer = Answer::Said {
            reply,
            in_session: true,
        };
        self.answer(answer, press.at, now);
        true
    }

    /// Whether Cay's own rules know what to do with the words.
    fn is_command(&self, text: &str, now: Instant) -> bool {
        let found = self.by_rules(text, false, now);
        matches!(found, L0Result::Plan(_) | L0Result::Repeat(_))
            || routine_said(text).is_some()
            || chain_said(text).is_some()
            || own_plan(text).is_some()
            || small_talk::answer(text).is_some()
            || self.bare_app(text, &found).is_some()
    }

    /// The goal words may be about: the latest, as the island shows it.
    fn goal_under_way(&self) -> Option<TaskId> {
        self.planner.as_ref()?;
        let goals = self.tasks.iter();
        let goals = goals.filter(|(_, t)| matches!(t.job, Some(Job::Goal(..))));
        goals.map(|(id, _)| *id).max_by_key(|id| id.0)
    }

    /// Asks a planner whose words these are, while the goal goes on.
    fn judge(&mut self, text: &str, press: Held, task: TaskId) {
        let Some(picked) = &self.planner else {
            return;
        };
        let Some(t) = self.tasks.get(&task) else {
            return;
        };
        let Some(Job::Goal(plan, ..)) = &t.job else {
            return;
        };
        let question = self.cards.iter().find(|c| c.task == task);
        let doing = question.map_or_else(
            || t.doing.clone(),
            |c| format!("waiting for an answer to: {}", c.title.0),
        );
        let id = self.next_route;
        self.next_route += 1;
        let cancel = CancelToken::new();
        let judged = Judged {
            text: text.to_owned(),
            press,
            task,
            cancel: cancel.clone(),
        };
        self.judged.insert(id, judged);
        let (minds, goal) = (Arc::clone(&picked.minds), plan.transcript.clone());
        let text = text.to_owned();
        let tx = self.chains.signal_sender();
        let _ = thread::Builder::new()
            .name("plan-whose".into())
            .spawn(move || {
                let meant = meant_for(&*minds.checker, &goal, &doing, &text, &cancel);
                let _ = tx.send(Signal::Meant(id, meant));
            });
    }

    pub(super) fn on_meant(&mut self, id: u64, meant: Meant, now: Instant) {
        let Some(j) = self.judged.remove(&id) else {
            return;
        };
        self.heard(&j.text, meant == Meant::Ignore, now);
        match meant {
            Meant::Ignore => {}
            Meant::Same if self.tasks.contains_key(&j.task) => self.add_to_goal(&j, now),
            // It ended meanwhile, so what was to be part of it is a goal of its own.
            Meant::Same | Meant::New => {
                let focus = std::mem::replace(&mut self.target, j.press.target);
                self.route_line(&j.text, j.press.at, false, now);
                self.target = focus;
            }
        }
    }

    fn add_to_goal(&mut self, j: &Judged, now: Instant) {
        let asked = self.planners().filter(|c| c.task == j.task);
        if let Some(id) = asked.map(|c| c.id) {
            self.say_to_question(id, j.text.clone());
            return self.sync_card_state(now);
        }
        let task = self.tasks.get(&j.task);
        if let Some(w) = task.and_then(|t| t.to_worker.as_ref()) {
            let _ = w.send(WorkerCmd::Added(UserText(j.text.clone())));
        }
    }

    /// A card whose step waits no longer: the user had more to say.
    pub(super) fn card_withdrawn(&mut self, task: TaskId, now: Instant) {
        let gone = |c: &cay_skill_api::card::Card| c.task == task && c.kind != CardKind::Question;
        if let Some(i) = self.cards.iter().position(gone) {
            let card = self.cards.remove(i);
            self.tell(UiEvent::CardGone(card.id));
        }
        let folded = self.folded.len();
        self.folded.retain(|c| !gone(c));
        if self.folded.len() != folded {
            self.say_folded();
        }
        self.sync_card_state(now);
    }

    /// The planner says a goal's words were nobody's.
    pub(super) fn not_mine(&mut self, task: TaskId, by: &By, now: Instant) {
        self.tell(UiEvent::Quiet(task));
        if let By::User(Some(text)) = by {
            self.heard(text, true, now);
        }
    }

    /// Which of a planner's options these words name.
    fn named_option(&self, id: cay_skill_api::ids::CardId, text: &str) -> Option<u8> {
        let options: Vec<Vec<String>> = (1..=9)
            .map_while(|n| self.option(id, n).map(|o| vec![o]))
            .collect();
        Some(names::pick(text, &options)? as u8 + 1)
    }
}
