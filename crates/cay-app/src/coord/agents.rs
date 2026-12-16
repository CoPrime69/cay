//! What the coordinator does for coding agents (`crate::agents`).

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::Ordering;
use std::time::Instant;

use cay_core::sched::SchedCmd;
use cay_core::speech::Spoken;
use cay_skill_api::ids::TaskId;

use super::models::ToModels;
use super::{By, Coord};
use crate::agents::{Answer, Ask, Asked, Stand, serve};
use crate::install::own_folder;
use crate::island::{Switches, tray_menu};
use crate::strings::{self, s};

/// How many tasks are remembered; an older one is forgotten.
const KEPT: usize = 32;

/// The latest tasks agents asked for, and how each stands.
#[derive(Default)]
pub(super) struct Tasks {
    last: u32,
    stands: VecDeque<(u32, Stand)>,
}

impl Tasks {
    fn start(&mut self) -> u32 {
        self.last += 1;
        if self.stands.len() >= KEPT {
            self.stands.pop_front();
        }
        self.stands.push_back((self.last, Stand::Running));
        self.last
    }

    pub(super) fn end(&mut self, id: u32, how: Stand) {
        if let Some((_, stand)) = self.stands.iter_mut().find(|(n, _)| *n == id) {
            *stand = how;
        }
    }

    pub(super) fn end_all(&mut self, why: &str) {
        for (_, stand) in &mut self.stands {
            if *stand == Stand::Running {
                *stand = Stand::Failed(why.to_owned());
            }
        }
    }
}

/// A title that says an agent asked, so the user knows it wasn't them.
pub(super) fn titled(title: String, by: &By) -> String {
    match by {
        By::Agent(_) => s(strings::AGENT_ASKS, &[("title", &title)]),
        _ => title,
    }
}

impl Coord {
    pub(super) fn show_switches(&self) {
        self.platform.tray.menu(&tray_menu(Switches {
            preview: self.preview.load(Ordering::SeqCst),
            agents: self.agents.is_some(),
            english: self.spoken == Spoken::English,
            cloud: self.cloud,
            ..Switches::default()
        }));
    }

    pub(super) fn toggle_agents(&mut self) {
        if self.agents.take().is_some() {
            return;
        }
        self.agents = serve(self.platform.clone(), own_folder(), self.asked_tx.clone());
        if self.agents.is_none() {
            self.say(s(strings::AGENTS_BUSY, &[]));
        }
    }

    pub(super) fn on_asked(&mut self, a: Asked, now: Instant) {
        let answer = if self.agents.is_none() {
            // A call already under way when the user turned it off.
            Answer::No("The user turned coding agents off in Cay.")
        } else {
            match a.ask {
                Ask::Run(text) => self.run_for_agent(&text, now),
                Ask::Status(id) => self.stand(id),
                Ask::Stop => self.stop_agents(now),
                Ask::Observe => self.observe(),
                Ask::Preview => {
                    self.preview.store(true, Ordering::SeqCst);
                    self.show_switches();
                    Answer::PreviewOn
                }
            }
        };
        let _ = a.reply.send(answer);
    }

    fn run_for_agent(&mut self, text: &str, now: Instant) -> Answer {
        const NOT_YOURS: &str = "That answers Cay, and only the user can do that.";
        let id = self.agent_tasks.start();
        if self.route_quietly(text, By::Agent(id), now) {
            self.stand(id)
        } else {
            self.agent_tasks.end(id, Stand::Failed(NOT_YOURS.into()));
            Answer::No(NOT_YOURS)
        }
    }

    fn stand(&self, id: u32) -> Answer {
        let Some((_, stand)) = self.agent_tasks.stands.iter().find(|(n, _)| *n == id) else {
            return Answer::No("I don't know that task.");
        };
        let asks = self.cards.iter().any(|c| {
            self.tasks
                .get(&c.task)
                .is_some_and(|t| matches!(t.by, By::Agent(n) if n == id))
        });
        Answer::Task(id, if asks { Stand::AsksUser } else { stand.clone() })
    }

    fn stop_agents(&mut self, now: Instant) -> Answer {
        let tasks: Vec<TaskId> = self
            .tasks
            .iter()
            .filter(|(_, t)| matches!(t.by, By::Agent(_)))
            .map(|(id, _)| *id)
            .collect();
        let routes: Vec<(u64, u32)> = self
            .routing
            .iter()
            .filter_map(|(id, p)| match p.by {
                By::Agent(n) => Some((*id, n)),
                _ => None,
            })
            .collect();
        for task in &tasks {
            if let Some(t) = self.tasks.get_mut(task) {
                // The line that takes its progress off the island.
                t.declined = Some(s(strings::STOPPED, &[]));
            }
            self.sched_do(SchedCmd::Cancel(*task), now);
        }
        for (id, agent) in &routes {
            self.routing.remove(id);
            self.to_models(ToModels::Cancel(*id));
            let stopped = Stand::Failed(s(strings::STOPPED, &[]));
            self.agent_tasks.end(*agent, stopped);
        }
        Answer::Stopped(tasks.len() + routes.len())
    }

    /// Program names only: an agent may pass on what it gets to a service elsewhere.
    fn observe(&self) -> Answer {
        let open = self.platform.windows.list().unwrap_or_default();
        let front = self.platform.windows.foreground().and_then(|f| {
            let w = open.iter().find(|w| w.window == f)?;
            Some(w.program.clone())
        });
        let programs: BTreeSet<String> = open
            .into_iter()
            .map(|w| w.program)
            .filter(|p| !p.is_empty())
            .collect();
        Answer::Seen {
            front,
            programs: programs.into_iter().collect(),
            card_waiting: !self.cards.is_empty(),
            preview: self.preview.load(Ordering::SeqCst),
        }
    }
}
