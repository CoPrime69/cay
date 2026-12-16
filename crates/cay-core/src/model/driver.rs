//! Runs the machine's commands against the platform and feeds the readings back.

use std::collections::{BTreeMap, VecDeque};
use std::iter;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use cay_platform::{ChildHandle, LaunchSpec, MemPriority, Platform, PlatformError, Receiver};

use super::flags::API_KEY_VAR;
use super::*;
use crate::llm::{ApiKey, ChildClient};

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
    /// The client of each running `llama-server`, holding that launch's port and key.
    clients: BTreeMap<Child, ChildClient>,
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
            clients: BTreeMap::new(),
        }
    }

    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    /// The pid of a running child.
    pub fn pid(&self, c: Child) -> Option<u32> {
        self.children.get(&c).map(|(h, _)| h.pid)
    }

    /// The client for a running `llama-server`; it reaches the child once its health check passes.
    pub fn client(&self, c: Child) -> Option<&ChildClient> {
        self.clients.get(&c)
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
        for _ in 0..MAX_STEPS {
            let Some(ev) = queue.pop_front() else {
                return notices;
            };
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
                    Command::Kill(c) => {
                        self.clients.remove(&c);
                        drop(self.children.remove(&c));
                    }
                    Command::Trim => self.trim(true),
                    Command::Untrim => self.trim(false),
                    other => notices.push(other),
                }
            }
        }
        debug_assert!(queue.is_empty(), "the machine ran past the step budget");
        notices
    }

    fn spawn(&mut self, spec: &ChildSpec) -> bool {
        let mut line = LaunchSpec {
            priority: spec.priority,
            ..(self.launch_line)(spec)
        };
        // No line: this PC can't start it, or its files failed their hash. A failed load, never a launch.
        if line.exe.as_os_str().is_empty() {
            return false;
        }
        let client = if spec.kind == Child::Stt {
            None
        } else {
            let Some(client) = self.add_port_and_key(&mut line) else {
                return false;
            };
            Some(client)
        };
        match self.platform.processes.launch(&line) {
            Ok(h) => {
                let rx = self.platform.processes.watch_exit(h.pid);
                self.children.insert(spec.kind, (h, rx));
                self.clients.remove(&spec.kind);
                self.clients.extend(client.map(|c| (spec.kind, c)));
                true
            }
            Err(_) => false,
        }
    }

    /// Gives a launch a free loopback port and a new 32-byte key, the key in its environment only,
    /// and returns the client that matches. The port is free now, not reserved: if something takes
    /// it first the child fails to start, which counts as a failed load.
    fn add_port_and_key(&self, line: &mut LaunchSpec) -> Option<ChildClient> {
        let port = free_port()?;
        let mut bytes = [0u8; 32];
        self.platform.crypto.random(&mut bytes);
        let key = BASE64.encode(bytes);
        line.args.extend(["--port".into(), port.to_string().into()]);
        line.env.push((API_KEY_VAR.into(), key.clone().into()));
        ChildClient::new(&format!("http://127.0.0.1:{port}"), ApiKey::new(key)).ok()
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
    /// `cay.exe` and its children (docs/architecture.md, "Windows backend", says why). A process
    /// that is gone counts 0; one whose memory cannot be read otherwise counts as over the cap,
    /// so an unknown figure steps down instead of passing.
    fn commit_mib(&self) -> u32 {
        let pids = iter::once(self.own_pid).chain(self.children.values().map(|(h, _)| h.pid));
        let bytes = pids
            .map(|pid| match self.platform.processes.memory(pid) {
                Ok(m) => m
                    .private_commit
                    .saturating_sub(m.gpu_dedicated.saturating_add(m.gpu_shared)),
                Err(PlatformError::NotFound) => 0,
                Err(_) => u64::MAX,
            })
            .fold(0u64, u64::saturating_add);
        mib_ceil(bytes)
    }
}

/// Events one input may take, readings and failed launches included. Each reading over the cap
/// and each failed launch lowers the tier, gives up a child or ends the run, so the longest real
/// cascade is far shorter (`the_longest_cascade_fits_the_step_budget`); a longer one is a bug,
/// and stopping leaves the machine waiting for a reading rather than hanging Cay.
const MAX_STEPS: usize = 64;

const MIB: u64 = 1 << 20;

/// A free loopback port, and none of the last ones given out: those children may not have taken theirs yet.
fn free_port() -> Option<u16> {
    const KEPT: usize = 256;
    static GIVEN: Mutex<VecDeque<u16>> = Mutex::new(VecDeque::new());
    let mut given = GIVEN.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        let port = listener.local_addr().ok()?.port();
        if !given.contains(&port) {
            given.push_back(port);
            if given.len() > KEPT {
                given.pop_front();
            }
            return Some(port);
        }
    }
}

fn mib_ceil(bytes: u64) -> u32 {
    u32::try_from(bytes.div_ceil(MIB)).unwrap_or(u32::MAX)
}

fn mib_floor(bytes: u64) -> u32 {
    u32::try_from(bytes / MIB).unwrap_or(u32::MAX)
}
