//! Saving and running the user's routines (`crate::routines`).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Instant;

use cay_core::know::secret::looks_secret;
use cay_core::router::l0::reply::Reply as Heard;
use cay_core::router::l0::{Context, L0Result, route};
use cay_platform::WindowId;

use super::chains::own_plan;
use super::{By, Coord, transcript};
use crate::agents::Stand;
use crate::island::UiEvent;
use crate::routines::{Said, add, load, remove};
use crate::strings::{self, s};

/// How many finished commands can still be saved. They are kept in memory only.
const RECENT: usize = 20;

#[derive(Default)]
pub(super) struct Routines {
    /// `None` without a data folder.
    file: Option<PathBuf>,
    /// The user's latest commands that ended well, oldest first.
    recent: VecDeque<String>,
    /// What is left of the routine that is running.
    running: Option<VecDeque<String>>,
}

impl Routines {
    pub(super) fn new(data: Option<&Path>) -> Self {
        Routines {
            file: data.map(|d| d.join("routines.toml")),
            ..Default::default()
        }
    }

    pub(super) fn stop(&mut self) {
        self.running = None;
    }
}

impl Coord {
    pub(super) fn on_routine(&mut self, said: Said, now: Instant) {
        let Some(file) = self.routines.file.clone() else {
            return self.say(s(strings::ROUTINE_FILE, &[]));
        };
        let Ok(saved) = load(&file) else {
            return self.say(s(strings::ROUTINE_FILE, &[]));
        };
        let lines = |name: &str| saved.iter().find(|(n, _)| n == name).map(|(_, l)| l);
        let said = match said {
            Said::List if saved.is_empty() => Err(s(strings::ROUTINE_NONE_SAVED, &[])),
            Said::List => {
                let names: Vec<&str> = saved.iter().map(|(n, _)| n.as_str()).collect();
                Ok(s(strings::ROUTINE_LIST, &[("names", &names.join(", "))]))
            }
            Said::Save { name, .. } if lines(&name).is_some() => {
                Err(s(strings::ROUTINE_EXISTS, &[("name", &name)]))
            }
            Said::Save { name, count } => self.save_routine(&file, &name, count),
            Said::Run(name) | Said::Forget(name) if lines(&name).is_none() => {
                Err(s(strings::ROUTINE_UNKNOWN, &[("name", &name)]))
            }
            Said::Run(_) if self.routines.running.is_some() => Err(s(strings::ROUTINE_BUSY, &[])),
            Said::Run(name) => {
                self.routines.running = lines(&name).map(|l| l.iter().cloned().collect());
                return self.next_in_routine(now);
            }
            Said::Forget(name) => remove(&file, &name)
                .map(|()| s(strings::ROUTINE_FORGOT, &[("name", &name)]))
                .map_err(|_| s(strings::ROUTINE_FILE, &[])),
        };
        match said {
            Ok(line) => {
                let task = self.new_task();
                self.tell(UiEvent::Done {
                    task,
                    line,
                    undo: false,
                });
            }
            Err(line) => self.say(line),
        }
    }

    fn save_routine(&self, file: &Path, name: &str, count: usize) -> Result<String, String> {
        let recent = &self.routines.recent;
        let from = recent.len().checked_sub(count).ok_or_else(|| {
            let left = recent.len().to_string();
            s(strings::ROUTINE_TOO_FEW, &[("count", &left)])
        })?;
        let keep: Vec<String> = recent.iter().skip(from).cloned().collect();
        if keep.iter().any(|l| looks_secret(l)) {
            return Err(s(strings::ROUTINE_SECRET, &[]));
        }
        add(file, name, &keep).map_err(|_| s(strings::ROUTINE_FILE, &[]))?;
        let steps = keep.join("; ");
        Ok(s(
            strings::ROUTINE_SAVED,
            &[("name", name), ("steps", &steps)],
        ))
    }

    fn next_in_routine(&mut self, now: Instant) {
        let next = self.routines.running.as_mut().and_then(VecDeque::pop_front);
        let Some(line) = next else {
            return self.routines.stop();
        };
        if !self.route_quietly(&line, By::Routine, now) {
            self.routines.stop();
            self.say(s(strings::ROUTINE_BAD_LINE, &[("line", &line)]));
        }
    }

    /// How a command ended, for whoever asked for it. A routine goes on only after a step that worked.
    pub(super) fn ended(&mut self, by: By, how: Stand, now: Instant) {
        match by {
            By::User(None) => {}
            By::User(Some(line)) => {
                if matches!(how, Stand::Done(_)) {
                    if self.routines.recent.len() >= RECENT {
                        self.routines.recent.pop_front();
                    }
                    self.routines.recent.push_back(line);
                }
            }
            By::Agent(id) => self.agent_tasks.end(id, how),
            By::Routine if matches!(how, Stand::Done(_)) => self.next_in_routine(now),
            By::Routine => self.routines.stop(),
            By::Chain { id, .. } => self.chain_step_ended(id, &how, now),
        }
    }

    /// The rules, then the model, for words the user isn't saying now. They never answer a card, pick from
    /// a list or repeat the user's last step: those come back `false`, with nothing done.
    pub(super) fn route_quietly(&mut self, text: &str, by: By, now: Instant) -> bool {
        let found = route(
            &transcript(text),
            &self.rules,
            &self.aliases,
            &Context::default(),
        );
        // "Close Cay" names no app. Another program can't send Cay away.
        if matches!(found, L0Result::Reply(Heard::EndSession)) && !matches!(by, By::Agent(_)) {
            self.go_away(now);
            self.ended(by, Stand::Done(String::new()), now);
            return true;
        }
        if let Some(plan) = own_plan(text).or_else(|| self.named_plan(text)) {
            let target = self.window_now();
            self.submit_for(plan, target, by, now);
            return true;
        }
        let found = self.without_model(text, found, false);
        match found {
            L0Result::Plan(plan) => {
                let target = self.window_now();
                self.submit_for(plan, target, by, now);
            }
            L0Result::Miss => {
                let target = self.window_now();
                self.route_model(text, target, by, now);
            }
            L0Result::Reply(_)
            | L0Result::ListPick(_)
            | L0Result::Badge(_)
            | L0Result::Repeat(_) => return false,
        }
        true
    }

    /// The window in front now, which the step before may just have opened.
    pub(super) fn window_now(&self) -> Option<WindowId> {
        self.platform
            .windows
            .foreground()
            .filter(|w| !self.own_windows.contains(w))
            .or(self.target)
    }
}
