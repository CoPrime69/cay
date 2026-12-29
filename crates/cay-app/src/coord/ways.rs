//! What Cay learns from how a goal went, and what the next command may lean on (ADR-0029). A way that
//! worked is taken again; one that failed, was undone or was put right is not.

use std::time::{Duration, Instant};

use cay_core::know::secret::{looks_secret, may_hold_code};
use cay_core::planner::Earlier;
use cay_core::planner::way::{corrects, fit, follows, same_goal};
use cay_skill_api::memory::{Learn, MemoryId, Way};

use super::worker::{Job, Known};
use super::{By, Coord, Running};
use crate::strings::{self, s};

/// How long after a command the next one may be about it.
const RECENT: Duration = Duration::from_secs(10 * 60);
/// How many of them are kept for that.
const MAX_LAST: usize = 3;

/// One of the user's last commands. It holds their words, so it has no `Debug`.
#[derive(Clone)]
pub(super) struct Last {
    said: String,
    /// What it was about: itself, or the command it put right.
    about: String,
    did: Vec<String>,
    end: String,
    failed: bool,
    /// A planner had it, so another question to one may hold it.
    planned: bool,
    at: Instant,
}

const DAYS_AND_MONTHS: &[&str] = &[
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// Whether the commands say no number, day or month the user didn't: one worked out once is wrong later.
fn holds_later(way: &Way) -> bool {
    let numbers = |s: &str| -> Vec<String> {
        let all = s.split(|c: char| !c.is_numeric()).filter(|n| !n.is_empty());
        let s = s.to_lowercase();
        let days = s.split(|c: char| !c.is_alphabetic()).filter_map(|w| {
            let day = DAYS_AND_MONTHS.iter().find(|d| w == **d || w == &d[..3]);
            day.map(|d| (*d).to_owned())
        });
        all.map(str::to_owned).chain(days).collect()
    };
    let said: Vec<String> = [&way.goal]
        .into_iter()
        .chain(&way.also)
        .flat_map(|s| numbers(s))
        .collect();
    way.commands
        .iter()
        .flat_map(|c| numbers(c))
        .all(|n| said.contains(&n))
}

fn words_of(job: Option<&Job>) -> Option<String> {
    let Some(Job::Goal(plan, ..)) = job else {
        return None;
    };
    let words: Vec<&str> = plan.transcript.words.iter().map(|w| w.w.as_str()).collect();
    Some(words.join(" "))
}

impl Coord {
    fn ways(&self) -> impl Iterator<Item = (MemoryId, Way)> {
        let rows = self.memory.rows().into_iter();
        rows.filter_map(|r| match r.what {
            Learn::Way(way) => Some((r.id, way)),
            _ => None,
        })
    }

    /// Adds what is known of this goal from before. Only the user's own command leans on their last ones. The
    /// planner tells whether it does; a command it never had is told only if the words point back at it.
    pub(super) fn recall(&mut self, text: &str, by: &By, known: &mut Known, now: Instant) {
        if let By::User(_) = by {
            let lately = |l: &&Last| now.saturating_duration_since(l.at) < RECENT;
            let last = self.lasts.back().filter(lately);
            let points = last.is_some_and(|l| follows(text, &l.said, l.failed));
            let n = self.lasts.len();
            let told = self.lasts.iter().enumerate();
            let told = told.filter(|(i, l)| lately(l) && (l.planned || points && i + 1 == n));
            known.earlier = told
                .map(|(_, l)| Earlier {
                    said: l.said.clone(),
                    did: l.did.clone(),
                    end: l.end.clone(),
                    failed: l.failed,
                })
                .collect();
            if let Some(last) = last.filter(|_| corrects(text)) {
                let about = last.about.clone();
                // Someone else may have said it. The way is replaced once this goal is met.
                if !known.overheard {
                    self.way_failed(&about);
                }
                known.fixes = Some(about);
            }
        }
        let mut fits: Vec<(Way, bool)> = self.ways().filter_map(|(_, w)| fit(&w, text)).collect();
        fits.sort_by_key(|(_, same)| !same);
        known.way = fits.into_iter().next();
    }

    /// Keeps a way that worked. Returns whether it did.
    pub(super) fn learn_way(&mut self, way: Way) -> bool {
        let kept = holds_later(&way) && self.memory.learn(&Learn::Way(way), false).is_ok();
        if kept {
            self.show_settings(None);
        }
        kept
    }

    /// The way for this goal is not to be taken again. What the user added to the goal still holds.
    pub(super) fn way_failed(&mut self, goal: &str) {
        let all: Vec<(MemoryId, Way)> = self
            .ways()
            .filter(|(_, w)| fit(w, goal).is_some())
            .collect();
        for (id, way) in all {
            // One the user added to is for its own words alone.
            if !way.also.is_empty() && !same_goal(&way.goal, goal) {
                continue;
            }
            self.memory.forget(&id);
            if !way.also.is_empty() {
                let bare = Way {
                    goal: way.goal,
                    also: way.also,
                    ..Way::default()
                };
                let _ = self.memory.learn(&Learn::Way(bare), false);
            }
        }
        self.show_settings(None);
    }

    /// The last command turned out wrong.
    pub(super) fn last_undone(&mut self) {
        if let Some(about) = self.lasts.back().map(|l| l.about.clone()) {
            self.way_failed(&about);
        }
    }

    /// What a goal that was met teaches. Returns whether the user's own correction or answer is part of
    /// it, which they are told.
    pub(super) fn learn_goal(&mut self, t: &mut Running) -> bool {
        let Some(Job::Goal(_, _, known)) = &t.job else {
            return false;
        };
        let (fixes, before) = (known.fixes.clone(), known.way.clone());
        let way = t.way.take();
        let Some(about) = fixes else {
            let had = before
                .filter(|(_, same)| *same)
                .map_or(0, |(w, _)| w.also.len());
            let Some(way) = way else {
                return false;
            };
            let more = way.also.len() > had;
            return self.learn_way(way) && more;
        };
        // The next time, the first words mean what the correction said.
        let mut also: Vec<String> = words_of(t.job.as_ref()).into_iter().collect();
        let way = way.unwrap_or_default();
        also.extend(way.also);
        self.learn_way(Way {
            goal: about,
            also,
            ..way
        })
    }

    /// The commands a goal comes down to, as a way that is kept once they have all worked.
    pub(super) fn way_of(t: &Running, commands: &[String]) -> Option<Way> {
        let Some(Job::Goal(_, _, known)) = &t.job else {
            return None;
        };
        let said = words_of(t.job.as_ref())?;
        let (goal, also) = match &known.fixes {
            Some(about) => (about.clone(), vec![said]),
            None => (said, Vec::new()),
        };
        Some(Way {
            goal,
            also,
            commands: commands.to_vec(),
            ..Way::default()
        })
    }

    /// Keeps what the user's next command may lean on. A planner may be told of it, so a goal's steps and
    /// end count, which a planner had anyway, and of a command Cay did itself only the user's words: never
    /// what it found or said. Commands about what Cay remembers leave nothing, nor do words that may hold a
    /// password or a code.
    pub(super) fn note_last(&mut self, t: &Running, end: &str, failed: bool, now: Instant) {
        if failed && let Some(goal) = words_of(t.job.as_ref()) {
            self.way_failed(&goal);
        }
        let last = match (&t.job, &t.by) {
            // Of a joined command, each part that was a goal of its own.
            (Some(Job::Goal(_, _, known)), By::User(_) | By::Chain { alone: false, .. }) => {
                words_of(t.job.as_ref()).map(|said| Last {
                    about: known.fixes.clone().unwrap_or_else(|| said.clone()),
                    said,
                    did: t.did.clone(),
                    end: end.to_owned(),
                    failed,
                    planned: true,
                    at: now,
                })
            }
            (Some(Job::Plan(plan)), By::User(_))
                if plan.lines.iter().any(|l| l.skill.0.starts_with("memory.")) =>
            {
                None
            }
            (_, By::User(line)) => line
                .clone()
                .filter(|l| !looks_secret(l) && !may_hold_code(l))
                .map(|said| Last {
                    about: said.clone(),
                    said,
                    did: Vec::new(),
                    end: String::new(),
                    failed,
                    planned: false,
                    at: now,
                }),
            _ => return,
        };
        self.keep_last(last);
    }

    /// `None` is a command nothing is kept of, so what came before it is no longer what was said last.
    fn keep_last(&mut self, last: Option<Last>) {
        let Some(last) = last else {
            return self.lasts.clear();
        };
        // Said once more, or handed back as commands.
        self.lasts.retain(|l| l.said != last.said);
        self.lasts.push_back(last);
        while self.lasts.len() > MAX_LAST {
            self.lasts.pop_front();
        }
    }

    /// The rest of a joined command, which its last goal took down with it.
    pub(super) fn left_undone(&mut self, lines: &[String]) {
        if let Some(last) = self.lasts.back_mut().filter(|l| l.planned && l.failed) {
            for line in lines {
                last.said.push_str(", then ");
                last.said.push_str(line);
            }
        }
    }

    /// The commands of a goal have all run, or one of them failed.
    pub(super) fn commands_ended(&mut self, way: Way, failed: bool, now: Instant) {
        self.keep_last(Some(Last {
            said: way.also.first().unwrap_or(&way.goal).clone(),
            about: way.goal.clone(),
            did: way.commands.clone(),
            end: String::new(),
            failed,
            planned: true,
            at: now,
        }));
        if failed {
            self.way_failed(&way.goal);
        } else {
            self.learn_way(way);
        }
        if self.tasks.is_empty() {
            self.memory.rest();
        }
    }

    /// Takes what the user wrote in Settings about a goal. The steps that did not know it go.
    pub(super) fn change_way(&mut self, id: &MemoryId, text: &str) {
        let Some((_, way)) = self.ways().find(|(i, _)| i == id) else {
            return;
        };
        let text = text.trim();
        if way.also.join("; ") == text {
            return;
        }
        let also: Vec<String> = [text]
            .into_iter()
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect();
        let new = Way {
            goal: way.goal,
            also,
            ..Way::default()
        };
        if new.also.is_empty() {
            self.memory.forget(id);
        } else if self.memory.learn(&Learn::Way(new), true).is_err() {
            return self.say(s(strings::NOT_DONE, &[]));
        }
        self.show_settings(None);
    }
}
