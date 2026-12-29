//! The lifecycle state machine. See the module docs in `mod.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use cay_platform::ProcPriority;
use cay_skill_api::ids::TaskId;

use super::*;

/// Idle time before the children are trimmed.
const TRIM_AFTER: Duration = Duration::from_secs(60);
/// A pending card holds off idleness for at most this long.
const CARD_HOLD: Duration = Duration::from_secs(30 * 60);
/// The GPU models stay unloaded this long after the last game ends.
const GAME_HOLD: Duration = Duration::from_secs(30);
/// The game-mode pair unloads this long after the last game-mode command.
const PAIR_IDLE: Duration = Duration::from_secs(60);

/// Where speech recognition runs, chosen at each warming.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Speech {
    /// Hinglish.
    Srota(Placement),
    /// English only, inside `cay-stt`.
    Moonshine,
}

/// A reading the machine asked for and has not had yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Awaiting {
    Nothing,
    TierVram(WakeReason),
    VisionVram(TaskId),
    Memory,
}

#[derive(Clone, Copy, Debug)]
struct Live {
    spec: ChildSpec,
    loaded: bool,
}

/// The ModelManager's state machine: events in, commands out, no I/O.
pub struct Machine {
    cfg: ModelCfg,
    life: Lifecycle,
    children: BTreeMap<Child, Live>,
    /// Children that exited or hung; respawned on the next use.
    gone: BTreeSet<Child>,
    installed: BTreeSet<Component>,
    speech: Speech,
    /// Whether the last warming found a discrete adapter whose budget can hold tier 2.
    gpu_usable: bool,
    awaiting: Awaiting,
    /// Whether the cap check passed since the last spawn; kills only lower the commit.
    checked: bool,
    in_flight: u32,
    last_activity: Instant,
    card_since: Option<Instant>,
    games: BTreeSet<u32>,
    game_ended_at: Option<Instant>,
    out: Vec<Command>,
}

impl Machine {
    /// A Dormant machine with the components installed now.
    pub fn new(
        cfg: ModelCfg,
        installed: impl IntoIterator<Item = Component>,
        now: Instant,
    ) -> Self {
        Self {
            cfg,
            life: Lifecycle::Dormant,
            children: BTreeMap::new(),
            gone: BTreeSet::new(),
            installed: installed.into_iter().collect(),
            speech: Speech::Moonshine,
            gpu_usable: false,
            awaiting: Awaiting::Nothing,
            checked: true,
            in_flight: 0,
            last_activity: now,
            card_since: None,
            games: BTreeSet::new(),
            game_ended_at: None,
            out: Vec::new(),
        }
    }

    pub fn state(&self) -> Lifecycle {
        self.life
    }

    /// The children that should be running, loaded or not.
    pub fn children(&self) -> impl Iterator<Item = &ChildSpec> {
        self.children.values().map(|l| &l.spec)
    }

    /// Whether a child is still loading.
    pub fn loading(&self) -> bool {
        self.children.values().any(|l| !l.loaded)
    }

    /// Whether the coordinator should send [`Event::Tick`] every second. False while Dormant, so
    /// Cay has no idle wakeups then.
    pub fn needs_tick(&self) -> bool {
        match self.life {
            Lifecycle::Active { .. } | Lifecycle::Trim { .. } => true,
            Lifecycle::GameMode { pair } => {
                pair == PairState::Loaded || self.game_ended_at.is_some()
            }
            Lifecycle::Dormant | Lifecycle::Warming { .. } | Lifecycle::Vision { .. } => false,
        }
    }

    pub fn handle(&mut self, now: Instant, ev: Event) -> Vec<Command> {
        match ev {
            Event::Wake(r) => self.wake(now, r),
            Event::CommandDone => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.last_activity = now;
            }
            Event::Cards { pending } => {
                self.last_activity = now;
                self.card_since = match (pending, self.card_since) {
                    (true, None) => Some(now),
                    (true, since) => since,
                    (false, _) => None,
                };
            }
            Event::Tick => self.tick(now),
            Event::GameStarted { pid } => self.game_started(pid),
            Event::GameEnded { pid } => {
                if self.games.remove(&pid)
                    && self.games.is_empty()
                    && matches!(self.life, Lifecycle::GameMode { .. })
                {
                    self.game_ended_at = Some(now);
                }
            }
            Event::LoadFinished {
                child,
                full_offload,
            } => self.load_finished(child, full_offload),
            Event::LoadFailed(c) => self.failed(c, Reason::LoadFailed),
            Event::LoadStuck(c) => self.failed(c, Reason::LoadStuck),
            Event::Spill(c) => {
                if self.on(c) == Some(Placement::Gpu) {
                    self.failed(c, Reason::Spill);
                }
            }
            Event::ChildExited(c) | Event::ChildHung(c) => self.lost(c),
            Event::Vram(r) => self.vram(r),
            Event::Memory { commit_mib } => self.memory(commit_mib),
            Event::Installed {
                component,
                installed,
            } => self.installed(component, installed),
            Event::VisionRequested(task) => self.vision_requested(now, task),
            Event::VisionFinished(task) => {
                if let Lifecycle::Vision { task: t, .. } = self.life
                    && t == task
                {
                    self.leave_vision(Reason::VisionOut);
                    self.reconcile(false);
                }
            }
            Event::Reset(why) => {
                // A game still runs after a resume, so the GPU models stay off until it ends.
                let to = if self.games.is_empty() {
                    Lifecycle::Dormant
                } else {
                    Lifecycle::GameMode {
                        pair: PairState::Unloaded,
                    }
                };
                self.go(to, Reason::Reset(why));
            }
        }
        self.progress();
        std::mem::take(&mut self.out)
    }

    fn wake(&mut self, now: Instant, r: WakeReason) {
        self.in_flight = self.in_flight.saturating_add(1);
        self.last_activity = now;
        self.untrim(Reason::Wake(r));
        match self.life {
            Lifecycle::Dormant => {
                if self.awaiting == Awaiting::Nothing {
                    self.awaiting = Awaiting::TierVram(r);
                    self.out.push(Command::ReadVram);
                }
            }
            Lifecycle::GameMode {
                pair: PairState::Unloaded,
            } => {
                let loading = Lifecycle::GameMode {
                    pair: PairState::Loading,
                };
                let (want, missing) = self.wanted(loading);
                self.show_missing(&missing);
                if !want.is_empty() {
                    self.set(loading, Reason::Wake(r));
                    self.reconcile(true);
                }
            }
            Lifecycle::Warming { .. } => {}
            // The next use respawns a child that exited or hung.
            Lifecycle::Active { .. }
            | Lifecycle::Trim { .. }
            | Lifecycle::Vision { .. }
            | Lifecycle::GameMode { .. } => self.reconcile(true),
        }
    }

    /// Activity in Trim restores the children's memory priority.
    fn untrim(&mut self, why: Reason) {
        if let Lifecycle::Trim { tier } = self.life {
            self.out.push(Command::Untrim);
            self.set(Lifecycle::Active { tier }, why);
        }
    }

    /// Back to the tier the vision task came from; without the router that tier cannot run.
    fn leave_vision(&mut self, why: Reason) {
        if let Lifecycle::Vision { prev, .. } = self.life {
            self.set(Lifecycle::Active { tier: prev }, why);
            if !self.installed.contains(&Component::Router) {
                self.step_down(Reason::NotInstalled);
            }
        }
    }

    fn tick(&mut self, now: Instant) {
        let idle = self.idle_since().map(|s| now.saturating_duration_since(s));
        match self.life {
            Lifecycle::Active { .. } | Lifecycle::Trim { .. }
                if idle.is_some_and(|d| d >= self.cfg.dormant_after) =>
            {
                self.go(Lifecycle::Dormant, Reason::IdleDormant)
            }
            Lifecycle::Active { tier } if idle.is_some_and(|d| d >= TRIM_AFTER) => {
                self.out.push(Command::Trim);
                self.set(Lifecycle::Trim { tier }, Reason::Idle60s);
            }
            Lifecycle::GameMode { pair } => {
                if self
                    .game_ended_at
                    .is_some_and(|t| now.saturating_duration_since(t) >= GAME_HOLD)
                {
                    self.game_ended_at = None;
                    self.go(Lifecycle::Dormant, Reason::GameEnded);
                } else if pair == PairState::Loaded
                    && self.in_flight == 0
                    && now.saturating_duration_since(self.last_activity) >= PAIR_IDLE
                {
                    self.go(
                        Lifecycle::GameMode {
                            pair: PairState::Unloaded,
                        },
                        Reason::PairIdle,
                    );
                }
            }
            _ => {}
        }
    }

    /// When idleness began: never while a command runs, and a pending card holds it off for at
    /// most [`CARD_HOLD`].
    fn idle_since(&self) -> Option<Instant> {
        if self.in_flight > 0 {
            return None;
        }
        let card_end = self.card_since.map(|c| c + CARD_HOLD);
        Some(card_end.map_or(self.last_activity, |e| e.max(self.last_activity)))
    }

    fn game_started(&mut self, pid: u32) {
        self.games.insert(pid);
        self.game_ended_at = None;
        if !matches!(self.life, Lifecycle::GameMode { .. }) {
            self.go(
                Lifecycle::GameMode {
                    pair: PairState::Unloaded,
                },
                Reason::GameStarted,
            );
        }
    }

    /// Moves to a state that loads nothing new, killing what it does not want.
    fn go(&mut self, to: Lifecycle, reason: Reason) {
        self.set(to, reason);
        self.reconcile(false);
    }

    fn load_finished(&mut self, c: Child, full_offload: bool) {
        let Some(live) = self.children.get_mut(&c) else {
            return;
        };
        if live.loaded {
            return;
        }
        if live.spec.on == Placement::Gpu && !full_offload {
            self.failed(c, Reason::PartialOffload);
            return;
        }
        live.loaded = true;
    }

    /// A child failed to load, lost its offload or spilled: a GPU child steps the tier down,
    /// Srota on the CPU gives way to Moonshine until the next warming, and any other CPU child is
    /// respawned on the next use.
    fn failed(&mut self, c: Child, why: Reason) {
        let Some(on) = self.on(c) else {
            return;
        };
        self.kill(c);
        match (self.life, on) {
            (_, Placement::Cpu) if c == Child::Srota => self.speech = Speech::Moonshine,
            (Lifecycle::Vision { .. }, Placement::Gpu) if c == Child::Vision => {
                self.leave_vision(why)
            }
            (Lifecycle::Vision { .. }, Placement::Gpu) => {
                self.leave_vision(why);
                self.step_down(why);
            }
            (
                Lifecycle::Warming { .. } | Lifecycle::Active { .. } | Lifecycle::Trim { .. },
                Placement::Gpu,
            ) => self.step_down(why),
            _ => {
                self.gone.insert(c);
            }
        }
        self.reconcile(false);
    }

    /// A child exited or hung after loading; one still loading counts as a failed load.
    fn lost(&mut self, c: Child) {
        let Some(live) = self.children.get(&c) else {
            return;
        };
        if !live.loaded {
            self.failed(c, Reason::LoadFailed);
            return;
        }
        self.kill(c);
        self.gone.insert(c);
        if self.children.is_empty() {
            let to = match self.life {
                Lifecycle::GameMode { .. } => Lifecycle::GameMode {
                    pair: PairState::Unloaded,
                },
                _ => Lifecycle::Dormant,
            };
            self.go(to, Reason::ChildrenGone);
        }
    }

    /// One tier lower; in CPU mode the over-cap rule makes speech English-only, and below that
    /// every child is unloaded.
    fn step_down(&mut self, why: Reason) {
        let Some(tier) = self.life.tier() else {
            return;
        };
        self.untrim(why);
        let lower = match tier {
            // A card that hangs would hang on the smaller model too, after another long wait.
            Tier::Gpu1 | Tier::Gpu2 if why == Reason::LoadStuck => Some(Tier::Cpu),
            Tier::Gpu1 if self.installed.contains(&Component::SmallRouter) => Some(Tier::Gpu2),
            Tier::Gpu1 | Tier::Gpu2 => Some(Tier::Cpu),
            Tier::Cpu => None,
        };
        let cap = why == Reason::CapCheck;
        match lower {
            Some(t) => {
                if t == Tier::Cpu {
                    self.speech = self.cpu_speech();
                }
                let to = match self.life {
                    Lifecycle::Warming { .. } => Lifecycle::Warming { tier: t },
                    _ => Lifecycle::Active { tier: t },
                };
                self.set(to, why);
                self.out.push(Command::Show(match t {
                    _ if cap => Line::MemoryLimit,
                    _ if matches!(why, Reason::LoadFailed | Reason::LoadStuck) => Line::CardFailed,
                    Tier::Gpu2 => Line::GpuBusy,
                    _ => Line::SlowerMode,
                }));
                let (_, missing) = self.wanted(to);
                self.show_missing(&missing);
            }
            None if cap && matches!(self.speech, Speech::Srota(_)) => {
                self.speech = Speech::Moonshine;
                self.out.push(Command::Show(Line::MemoryLimit));
            }
            None if cap => {
                self.out.push(Command::Show(Line::MemoryLimit));
                self.go(Lifecycle::Dormant, why);
            }
            None => {}
        }
    }

    fn vram(&mut self, r: Option<VramReading>) {
        match (self.awaiting, self.life) {
            (Awaiting::TierVram(reason), Lifecycle::Dormant) => {
                self.awaiting = Awaiting::Nothing;
                self.warm(r, reason);
            }
            (Awaiting::VisionVram(task), life) => {
                self.awaiting = Awaiting::Nothing;
                let v = self.cfg.vram;
                // The router's VRAM is freed before the vision model loads.
                let fits = r.is_some_and(|r| free(r) + v.router >= v.vision + self.cfg.margin_mib);
                if fits && life == (Lifecycle::Active { tier: Tier::Gpu1 }) {
                    self.set(
                        Lifecycle::Vision {
                            task,
                            prev: Tier::Gpu1,
                        },
                        Reason::VisionIn,
                    );
                    self.reconcile(false);
                } else {
                    self.out.push(Command::VisionRefused(task));
                }
            }
            _ => {}
        }
    }

    fn warm(&mut self, r: Option<VramReading>, reason: WakeReason) {
        let v = self.cfg.vram;
        let m = self.cfg.margin_mib;
        let srota = |s: &Self| {
            if s.installed.contains(&Component::Srota) {
                v.srota
            } else {
                0
            }
        };
        // A usable GPU is a discrete adapter whose budget holds tier 2 with the margin.
        let usable = r.filter(|r| r.budget_mib >= v.small_router + v.srota + m);
        self.gpu_usable = usable.is_some();
        let fits = |s: &Self, c: Component, router: u32| {
            s.installed.contains(&c) && usable.is_some_and(|r| free(r) >= router + srota(s) + m)
        };
        let tier = if fits(self, Component::Router, v.router) {
            Tier::Gpu1
        } else if fits(self, Component::SmallRouter, v.small_router) {
            Tier::Gpu2
        } else {
            Tier::Cpu
        };
        self.speech = match tier {
            Tier::Cpu => self.cpu_speech(),
            _ if self.installed.contains(&Component::Srota) => Speech::Srota(Placement::Gpu),
            _ => Speech::Moonshine,
        };
        let to = Lifecycle::Warming { tier };
        self.set(to, Reason::Wake(reason));
        match tier {
            Tier::Gpu2 => self.out.push(Command::Show(Line::GpuBusy)),
            Tier::Cpu if self.gpu_usable => self.out.push(Command::Show(Line::SlowerMode)),
            _ => {}
        }
        let (_, missing) = self.wanted(to);
        self.show_missing(&missing);
        self.reconcile(true);
    }

    /// Speech in CPU mode: English-only where a usable GPU is busy; on a PC without one, or without
    /// Moonshine, Srota on the CPU when allowed.
    fn cpu_speech(&self) -> Speech {
        let english = self.gpu_usable && self.installed.contains(&Component::Moonshine);
        if !english && self.cfg.srota_on_cpu && self.installed.contains(&Component::Srota) {
            Speech::Srota(Placement::Cpu)
        } else {
            Speech::Moonshine
        }
    }

    fn memory(&mut self, commit_mib: u32) {
        if self.awaiting != Awaiting::Memory {
            return;
        }
        self.awaiting = Awaiting::Nothing;
        // `u32::MAX` is the driver's figure for memory it could not read: over any cap.
        if commit_mib < u32::MAX && commit_mib <= self.cfg.caps.of(self.life) {
            self.checked = true;
            return;
        }
        match self.life {
            Lifecycle::Warming { .. } | Lifecycle::Active { .. } | Lifecycle::Trim { .. } => {
                self.step_down(Reason::CapCheck)
            }
            Lifecycle::Vision { .. } => {
                self.out.push(Command::Show(Line::MemoryLimit));
                self.leave_vision(Reason::CapCheck);
            }
            Lifecycle::GameMode { .. } => {
                // The pair is already English-only: nothing smaller is left to load.
                self.out.push(Command::Show(Line::MemoryLimit));
                self.set(
                    Lifecycle::GameMode {
                        pair: PairState::Unloaded,
                    },
                    Reason::CapCheck,
                );
            }
            Lifecycle::Dormant => {}
        }
        self.reconcile(false);
    }

    fn installed(&mut self, c: Component, installed: bool) {
        if installed {
            // Used from the next warming or game-mode load on.
            self.installed.insert(c);
            return;
        }
        if !self.installed.remove(&c) {
            return;
        }
        if self.children().any(|s| s.component() == Some(c)) {
            self.out.push(Command::Show(Line::NotInstalled(c)));
        }
        match (c, self.life) {
            (Component::Vision, Lifecycle::Vision { .. }) => {
                self.leave_vision(Reason::NotInstalled)
            }
            (Component::Router, Lifecycle::Vision { .. }) => {}
            (Component::Router, _) if self.life.tier() == Some(Tier::Gpu1) => {
                self.step_down(Reason::NotInstalled)
            }
            (Component::SmallRouter, _) if self.life.tier() == Some(Tier::Gpu2) => {
                self.step_down(Reason::NotInstalled)
            }
            (Component::Srota, _) if matches!(self.speech, Speech::Srota(_)) => {
                self.speech = Speech::Moonshine
            }
            _ => {}
        }
        self.reconcile(false);
    }

    fn vision_requested(&mut self, now: Instant, task: TaskId) {
        if matches!(self.life, Lifecycle::Trim { .. }) {
            self.last_activity = now;
            self.untrim(Reason::VisionIn);
        }
        let ready = self.life == (Lifecycle::Active { tier: Tier::Gpu1 })
            && self.awaiting == Awaiting::Nothing
            && !self.loading();
        if !self.installed.contains(&Component::Vision) {
            self.out
                .push(Command::Show(Line::NotInstalled(Component::Vision)));
            self.out.push(Command::VisionRefused(task));
        } else if ready {
            self.awaiting = Awaiting::VisionVram(task);
            self.out.push(Command::ReadVram);
        } else {
            self.out.push(Command::VisionRefused(task));
        }
    }

    /// Once nothing is loading, the cap check runs on what loaded; when it passes, Warming and a
    /// loading pair become ready.
    fn progress(&mut self) {
        if self.loading() || self.awaiting != Awaiting::Nothing {
            return;
        }
        if !self.checked && !self.children.is_empty() {
            self.awaiting = Awaiting::Memory;
            self.out.push(Command::CheckMemory);
            return;
        }
        match self.life {
            Lifecycle::Warming { tier } => self.set(Lifecycle::Active { tier }, Reason::Loaded),
            Lifecycle::GameMode {
                pair: PairState::Loading,
            } => {
                let pair = if self.children.is_empty() {
                    PairState::Unloaded
                } else {
                    PairState::Loaded
                };
                self.set(Lifecycle::GameMode { pair }, Reason::Loaded)
            }
            _ => {}
        }
    }

    /// The children a state runs, and the components it would run that are not installed.
    fn wanted(&self, life: Lifecycle) -> (Vec<ChildSpec>, Vec<Component>) {
        let spec = |kind, on, english_only, priority| ChildSpec {
            kind,
            on,
            english_only,
            priority,
        };
        let (gpu, cpu, normal) = (Placement::Gpu, Placement::Cpu, ProcPriority::Normal);
        let router = match life {
            Lifecycle::Dormant | Lifecycle::GameMode { .. } => None,
            Lifecycle::Vision { .. } => Some(spec(Child::Vision, gpu, false, normal)),
            Lifecycle::Warming { tier } | Lifecycle::Active { tier } | Lifecycle::Trim { tier } => {
                Some(match tier {
                    Tier::Gpu1 => spec(Child::Router, gpu, false, normal),
                    Tier::Gpu2 => spec(Child::SmallRouter, gpu, false, normal),
                    Tier::Cpu => spec(Child::SmallRouter, cpu, false, normal),
                })
            }
        };
        // Without Moonshine the speech worker still runs, to write cloud speech's Hindi in Latin letters.
        let english = self.installed.contains(&Component::Moonshine);
        let mut specs = match (life, router) {
            (Lifecycle::GameMode { pair }, _) if pair != PairState::Unloaded => {
                let low = ProcPriority::BelowNormal;
                vec![
                    spec(Child::SmallRouter, cpu, false, low),
                    spec(Child::Stt, cpu, english, low),
                ]
            }
            (_, None) => Vec::new(),
            (_, Some(router)) => match self.speech {
                Speech::Srota(on) => vec![
                    router,
                    spec(Child::Srota, on, false, normal),
                    spec(Child::Stt, cpu, false, normal),
                ],
                Speech::Moonshine => vec![router, spec(Child::Stt, cpu, english, normal)],
            },
        };
        let stt = specs.iter().any(|s| s.kind == Child::Stt);
        let srota = specs.iter().any(|s| s.kind == Child::Srota);
        let missing = specs
            .iter()
            .filter_map(ChildSpec::component)
            .chain((stt && !srota).then_some(Component::Moonshine))
            .filter(|c| !self.installed.contains(c))
            .collect();
        specs.retain(|s| s.component().is_none_or(|c| self.installed.contains(&c)));
        (specs, missing)
    }

    /// Kills the children the state does not want, then spawns the missing ones; a gone child is
    /// respawned only on `respawn`, the next use.
    fn reconcile(&mut self, respawn: bool) {
        let (want, _) = self.wanted(self.life);
        let stale: Vec<Child> = self
            .children
            .values()
            .filter(|l| !want.contains(&l.spec))
            .map(|l| l.spec.kind)
            .collect();
        for c in stale {
            self.kill(c);
        }
        if respawn {
            self.gone.clear();
        }
        self.gone.retain(|g| want.iter().any(|w| w.kind == *g));
        for spec in want {
            if !self.children.contains_key(&spec.kind) && !self.gone.contains(&spec.kind) {
                self.children.insert(
                    spec.kind,
                    Live {
                        spec,
                        loaded: false,
                    },
                );
                self.checked = false;
                self.out.push(Command::Spawn(spec));
            }
        }
    }

    fn kill(&mut self, c: Child) {
        if self.children.remove(&c).is_some() {
            self.out.push(Command::Kill(c));
        }
    }

    fn on(&self, c: Child) -> Option<Placement> {
        self.children.get(&c).map(|l| l.spec.on)
    }

    fn show_missing(&mut self, missing: &[Component]) {
        for &c in missing {
            self.out.push(Command::Show(Line::NotInstalled(c)));
        }
    }

    fn set(&mut self, to: Lifecycle, reason: Reason) {
        if self.life == to {
            return;
        }
        let from = std::mem::replace(&mut self.life, to);
        self.out.push(Command::Changed { from, to, reason });
        // A reading asked for in the old state no longer applies.
        if let Awaiting::VisionVram(task) = self.awaiting {
            self.out.push(Command::VisionRefused(task));
        }
        self.awaiting = Awaiting::Nothing;
    }
}

fn free(r: VramReading) -> u32 {
    r.budget_mib.saturating_sub(r.usage_mib)
}
