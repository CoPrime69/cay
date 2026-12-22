//! Where the coordinator meets Cay's memory: the names the rules match against, what is learned from a
//! finished task, and the undo log that outlives the app.

use std::time::Instant;

use cay_core::router::alias::Alias;
use cay_core::router::{files, memory as told};
use cay_platform::KnownFolder;
use cay_skill_api::card::{Card, CardBody};
use cay_skill_api::ids::{AliasId, TaskId};
use cay_skill_api::memory::{Learn, NAME};

use super::worker::{Job, Undo};
use super::*;

/// Skills whose own summary is the line to end on: what they did is out of sight, so "Done" says too
/// little.
const SAYS: &[&str] = &["fs.", "file.", "memory."];

fn says(skill: &SkillId) -> bool {
    SAYS.iter().any(|s| skill.0.starts_with(s))
}

/// What can be undone long after, by what is on the disk alone.
fn lasts(record: &UndoRecord) -> bool {
    match record {
        UndoRecord::RecycledItems { .. }
        | UndoRecord::CreatedPath(_)
        | UndoRecord::Moved { .. } => true,
        UndoRecord::Many(all) => !all.is_empty() && all.iter().all(lasts),
        _ => false,
    }
}

/// "Undo your last change", "restore what you deleted": Cay's own last change, however long ago.
fn asks_for_last_change(text: &str) -> bool {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
        .collect();
    let rest = match words.as_slice() {
        ["undo" | "restore" | "revert", rest @ ..] => rest,
        ["bring" | "put", "back", rest @ ..] => rest,
        ["bring" | "put", rest @ .., "back"] => rest,
        [rest @ .., "wapas", "lao" | "karo"] => rest,
        _ => return false,
    };
    matches!(
        rest,
        ["what", "you", _, ..]
            | ["your" | "the", "last", ..]
            | ["the", "delete" | "move" | "rename" | "copy" | "zip"]
            | ["jo", ..]
    )
}

impl Coord {
    /// The rules' table of names, as the store has them now.
    pub(super) fn refresh_names(&mut self) {
        let name = |r: cay_skill_api::memory::MemoryRow| match (r.id, r.what) {
            (
                MemoryId::Name(id),
                Learn::Name {
                    kind, spoken, not, ..
                },
            ) => Some(Alias {
                id: AliasId(id),
                kind,
                display: spoken.clone(),
                spoken,
                negative: not,
            }),
            _ => None,
        };
        let names = self.memory.rows().into_iter().filter_map(name).collect();
        self.aliases = Aliases::new(names, self.rules.lexicon());
        self.show_settings(None);
    }

    /// The user's own names that these words use, and what each means. Only these leave for a planner.
    pub(super) fn names_in(&self, text: &str) -> Vec<(String, String)> {
        let words = |s: &str| -> Vec<String> {
            let s = s.to_lowercase().replace("'s", "").replace("’s", "");
            let split = s.split(|c: char| !c.is_alphanumeric());
            split.filter(|w| !w.is_empty()).map(str::to_owned).collect()
        };
        let said = words(text);
        let used = |spoken: &str| {
            let name = words(spoken);
            !name.is_empty() && said.windows(name.len()).any(|w| w == name)
        };
        let rows = self.memory.rows().into_iter();
        rows.filter_map(|r| match r.what {
            Learn::Name {
                kind,
                spoken,
                target,
                not: false,
            } if kind == NAME && used(&spoken) => Some((spoken, target)),
            _ => None,
        })
        .collect()
    }

    /// Keeps what the user wrote in Settings, in the place of `instead` if they changed that one. It runs
    /// as "remember that ..." does, so the island says what was kept or why not.
    pub(super) fn remember(&mut self, text: &str, instead: Option<MemoryId>, now: Instant) {
        if let Some(id @ MemoryId::Way(_)) = &instead {
            return self.change_way(id, text);
        }
        let Some(plan) = told::save(&transcript(text)) else {
            return;
        };
        let task = TaskId(self.next_task);
        self.changing = instead.map(|old| (task, old));
        self.submit_for(plan, None, By::User(None), now);
    }

    /// Once the changed memory is kept, the old one goes; undoing brings it back.
    pub(super) fn take_place(&mut self, task: TaskId, undo: &mut Vec<Undo>) {
        let Some((_, old)) = self.changing.take_if(|(t, _)| *t == task) else {
            return;
        };
        let Some(new) = undo.iter().find_map(|u| match &u.record {
            UndoRecord::Many(all) => all.iter().find_map(|r| match r {
                UndoRecord::Learned(id) => Some(id.clone()),
                _ => None,
            }),
            _ => None,
        }) else {
            return;
        };
        let was = self.memory.rows().into_iter().find(|r| r.id == old);
        if let Some(was) = was.filter(|_| new != old)
            && self.memory.forget(&old)
        {
            let skill = SkillId("memory.save".into());
            undo.insert(0, Undo::now(skill, UndoRecord::Forgot(vec![was])));
        }
    }

    /// Commands the rules missed that need no model: about files, and, when the user says them, about
    /// memory.
    pub(super) fn without_model(&self, text: &str, found: L0Result, by_user: bool) -> L0Result {
        let t = transcript(text);
        if by_user
            && found == L0Result::Miss
            && let Some(plan) = told::plan(&t)
        {
            return L0Result::Plan(plan);
        }
        let set = self.registry.manifests();
        match files::plan(&t, &found, &self.rules, &self.aliases, set) {
            Some(plan) => L0Result::Plan(plan),
            None => found,
        }
    }

    pub(super) fn step_left(&mut self, task: TaskId, line: usize, record: UndoRecord, offer: bool) {
        let Some(t) = self.tasks.get_mut(&task) else {
            return;
        };
        let Some(Job::Plan(plan)) = &t.job else {
            return;
        };
        let Some(skill) = plan.lines.get(line).map(|l| l.skill.clone()) else {
            return;
        };
        // A confirmed step offers no undo, except that what went to the Recycle Bin can come back.
        if !offer && !lasts(&record) {
            return;
        }
        let log = lasts(&record)
            .then(|| self.memory.log_step(task, &skill, &record))
            .flatten();
        t.undo.push(Undo { skill, record, log });
    }

    pub(super) fn step_said(&mut self, task: TaskId, line: usize, said: UserText) {
        if let Some(t) = self.tasks.get_mut(&task)
            && let Some(Job::Plan(plan)) = &t.job
            && plan.lines.get(line).is_some_and(|l| says(&l.skill))
        {
            t.said.push(said.0);
        }
    }

    /// The card of one step of several says what comes after it, so a yes is to the whole plan.
    pub(super) fn add_what_follows(&self, card: &mut Card) {
        let Some(t) = self.tasks.get(&card.task) else {
            return;
        };
        let (Some(Job::Plan(plan)), CardBody::Preview(lines)) = (&t.job, &mut card.body) else {
            return;
        };
        // Cards are for steps in order, and a step that has run has said so.
        for l in plan.lines.iter().skip(t.step + 1) {
            let Some(m) = self.registry.manifests().get(&l.skill.0) else {
                continue;
            };
            let what = ["what", "name", "app"]
                .iter()
                .find_map(|a| l.args.text(a))
                .map(|w| format!(": {w}"));
            lines.push(PreviewLine::Kv(
                s(strings::CARD_THEN, &[]),
                format!("{}{}", m.summary, what.unwrap_or_default()),
            ));
        }
    }

    /// What a finished plan teaches. Returns a line that says what was learned, so it never happens
    /// unseen.
    pub(super) fn learn_from(
        &mut self,
        job: Option<&Job>,
        undo: &[Undo],
        by_user: bool,
    ) -> Option<String> {
        let touched = |id: &SkillId| id.0.starts_with("memory.");
        match job? {
            Job::Goal(..) => None,
            Job::Undo(all) => {
                if all.iter().any(|u| touched(&u.skill)) {
                    self.refresh_names();
                }
                None
            }
            Job::Plan(plan) => {
                if plan.lines.iter().any(|l| touched(&l.skill)) {
                    self.refresh_names();
                }
                // A coding agent's choice of folder says nothing about the user's.
                by_user
                    .then(|| self.learn_projects_folder(plan, undo))
                    .flatten()
            }
        }
    }

    /// The first project the user puts somewhere of their own choosing says where projects go.
    fn learn_projects_folder(&mut self, plan: &Plan, undo: &[Undo]) -> Option<String> {
        let project = |w: &Word| w.w.to_lowercase().starts_with("project");
        let [line] = &plan.lines[..] else {
            return None;
        };
        if &*line.skill.0 != "fs.mkdir" || !plan.transcript.words.iter().any(project) {
            return None;
        }
        let UndoRecord::CreatedPath(made) = &undo.first()?.record else {
            return None;
        };
        let parent = made.parent()?;
        let desktop = self
            .platform
            .shell
            .known_folder(KnownFolder::Desktop)
            .ok()?;
        let default = [desktop.clone(), desktop.join("Projects")];
        if default.iter().any(|d| d == parent) || self.memory.place("projects", None).is_some() {
            return None;
        }
        let place = parent.display().to_string();
        let name = Learn::Name {
            kind: "folder".into(),
            spoken: "projects".into(),
            target: place.clone(),
            not: false,
        };
        self.memory.learn(&name, false).ok()?;
        self.refresh_names();
        Some(s(strings::LEARNED_PROJECTS, &[("place", &place)]))
    }

    /// Whether the words asked for Cay's last change to be undone; it is, or the line says why not.
    pub(super) fn undo_last_change(&mut self, text: &str, now: Instant) -> bool {
        if !asks_for_last_change(text) {
            return false;
        }
        if self.preview.load(Ordering::SeqCst) {
            self.say(s(strings::PREVIEW_NO_UNDO, &[]));
            return true;
        }
        let mut steps: Vec<Undo> = self
            .memory
            .past_steps()
            .into_iter()
            .map(|p| Undo {
                skill: p.skill,
                record: p.record,
                log: Some(p.id),
            })
            .collect();
        steps.reverse();
        if steps.is_empty() {
            self.say(s(strings::NOTHING_TO_UNDO, &[]));
        } else {
            self.undoable = None;
            self.run_undo(steps, now);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::asks_for_last_change;

    #[test]
    fn only_words_about_what_cay_did_reach_the_log() {
        for (text, want) in [
            ("undo your last change", true),
            ("restore what you deleted", true),
            ("bring back what you deleted", true),
            ("undo the delete", true),
            ("jo delete kiya wapas lao", true),
            ("undo", false),
            ("undo that", false),
            ("restore the window", false),
            ("put it back", false),
        ] {
            assert_eq!(asks_for_last_change(text), want, "{text}");
        }
    }
}
