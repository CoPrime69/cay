//! Runs the machine's commands against the platform and feeds the readings back.

use std::collections::{BTreeMap, VecDeque};
use std::iter;
use std::time::Instant;

use cay_platform::{ChildHandle, LaunchSpec, MemPriority, Platform, Receiver};

use super::*;

/// The [`Machine`] wired to `Processes`, `Gpu` and `Memory`. It owns every child's handle, so a
/// child lives exactly as long as the machine wants it.
pub struct Driver<'p> {
    machine: Machine,
    platform: &'p Platform,
    /// The launch line of each child: its executable, model files and flags.
    launch_line: Box<dyn Fn(&ChildSpec) -> LaunchSpec + 'p>,
    /// `cay.exe`'s own pid, counted in the RAM cap.
    own_pid: u32,
    children: BTreeMap<Child, (ChildHandle, Receiver<()>)>,
}

impl<'p> Driver<'p> {
    pub fn new(
        machine: Machine,
        platform: &'p Platform,
        own_pid: u32,
        launch_line: impl Fn(&ChildSpec) -> LaunchSpec + 'p,
    ) -> Self {
        Self {
            machine,
            platform,
            launch_line: Box::new(launch_line),
            own_pid,
            children: BTreeMap::new(),
        }
    }

    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    /// The pid of a running child.
    pub fn pid(&self, c: Child) -> Option<u32> {
        self.children.get(&c).map(|(h, _)| h.pid)
    }

    /// One receiver per running child that fires when its process ends; pass the pid that fired
    /// to [`Driver::process_exited`].
    pub fn exit_signals(&self) -> Vec<(u32, Receiver<()>)> {
        self.children
            .values()
            .map(|(h, rx)| (h.pid, rx.clone()))
            .collect()
    }

    /// A child's process ended. A pid that is no longer a running child (one the driver killed,
    /// or an earlier process of a respawned child) is ignored.
    pub fn process_exited(&mut self, now: Instant, pid: u32) -> Vec<Command> {
        match self.children.iter().find(|(_, (h, _))| h.pid == pid) {
            Some((&c, _)) => self.handle(now, Event::ChildExited(c)),
            None => Vec::new(),
        }
    }

    /// Feeds an event and runs the resulting commands, answering the machine's reads at once.
    /// Returns the commands for the rest of Cay: lines, state changes and vision refusals.
    pub fn handle(&mut self, now: Instant, ev: Event) -> Vec<Command> {
        let mut queue = VecDeque::from([ev]);
        let mut notices = Vec::new();
        while let Some(ev) = queue.pop_front() {
            for cmd in self.machine.handle(now, ev) {
                match cmd {
                    Command::ReadVram => queue.push_back(Event::Vram(self.read_vram())),
                    Command::CheckMemory => queue.push_back(Event::Memory {
                        commit_mib: self.commit_mib(),
                    }),
                    Command::Spawn(spec) => {
                        if !self.spawn(&spec) {
                            queue.push_back(Event::LoadFailed(spec.kind));
                        }
                    }
                    // Dropping the handle closes the child's job, which ends it.
                    Command::Kill(c) => drop(self.children.remove(&c)),
                    Command::Trim => self.trim(true),
                    Command::Untrim => self.trim(false),
                    other => notices.push(other),
                }
            }
        }
        notices
    }

    fn spawn(&mut self, spec: &ChildSpec) -> bool {
        let line = LaunchSpec {
            suspended_job: true,
            priority: spec.priority,
            ..(self.launch_line)(spec)
        };
        match self.platform.processes.launch(&line) {
            Ok(h) => {
                let rx = self.platform.processes.watch_exit(h.pid);
                self.children.insert(spec.kind, (h, rx));
                true
            }
            Err(_) => false,
        }
    }

    /// Trimming is best effort: a child that refuses keeps its working set and nothing else
    /// changes, so errors are dropped.
    fn trim(&self, on: bool) {
        let m = &self.platform.memory;
        for (h, _) in self.children.values() {
            if on {
                let _ = m.trim(h.pid);
                let _ = m.set_priority(h.pid, MemPriority::VeryLow);
            } else {
                let _ = m.set_priority(h.pid, MemPriority::Normal);
            }
        }
    }

    /// The discrete adapter with the most VRAM; `None` when there is none or it cannot be read.
    fn read_vram(&self) -> Option<VramReading> {
        let gpu = &self.platform.gpu;
        let a = gpu
            .adapters()
            .ok()?
            .into_iter()
            .filter(|a| a.discrete)
            .max_by_key(|a| a.vram)?;
        let b = gpu.budget(&a).ok()?;
        Some(VramReading {
            budget_mib: mib_floor(b.budget),
            usage_mib: mib_ceil(b.usage),
        })
    }

    /// The RAM cap's metric: private commit minus dedicated and shared GPU memory, summed over
    /// `cay.exe` and its children. Windows charges a process's VRAM to its private commit, so the
    /// raw sum would count VRAM. A process whose commit cannot be read has exited and counts 0;
    /// GPU memory that cannot be read is not subtracted, which errs high.
    fn commit_mib(&self) -> u32 {
        let pids = iter::once(self.own_pid).chain(self.children.values().map(|(h, _)| h.pid));
        let bytes = pids
            .map(|pid| {
                let commit = self
                    .platform
                    .processes
                    .memory(pid)
                    .map_or(0, |m| m.private_commit);
                let gpu = self
                    .platform
                    .gpu
                    .process_memory(pid)
                    .map_or(0, |g| g.dedicated.saturating_add(g.shared));
                commit.saturating_sub(gpu)
            })
            .fold(0u64, u64::saturating_add);
        mib_ceil(bytes)
    }
}

const MIB: u64 = 1 << 20;

fn mib_ceil(bytes: u64) -> u32 {
    u32::try_from(bytes.div_ceil(MIB)).unwrap_or(u32::MAX)
}

fn mib_floor(bytes: u64) -> u32 {
    u32::try_from(bytes / MIB).unwrap_or(u32::MAX)
}
