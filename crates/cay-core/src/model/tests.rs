//! One test per lifecycle transition, against the machine alone; the driver's tests are at the end.

use std::time::{Duration, Instant};

use cay_platform::ProcPriority;
use cay_skill_api::ids::TaskId;

use super::*;

const ALL: [Component; 5] = [
    Component::Router,
    Component::SmallRouter,
    Component::Srota,
    Component::Vision,
    Component::Moonshine,
];

/// Tier 1 fits with room to spare.
const ROOMY: VramReading = VramReading {
    budget_mib: 5400,
    usage_mib: 200,
};
/// Fits tier 2 but not tier 1.
const TIGHT: VramReading = VramReading {
    budget_mib: 4000,
    usage_mib: 150,
};
/// A usable GPU with too little free for tier 2.
const BUSY: VramReading = VramReading {
    budget_mib: 5400,
    usage_mib: 2000,
};
/// A discrete adapter too small ever to hold tier 2: not a usable GPU.
const SMALL: VramReading = VramReading {
    budget_mib: 3000,
    usage_mib: 0,
};

const OK_MIB: u32 = 1500;
const OVER_MIB: u32 = 2100;

type Spawned = (Child, Placement, bool);

struct T {
    m: Machine,
    now: Instant,
}

impl T {
    fn new(installed: &[Component]) -> Self {
        Self::with(ModelCfg::default(), installed)
    }

    fn with(cfg: ModelCfg, installed: &[Component]) -> Self {
        let now = Instant::now();
        Self {
            m: Machine::new(cfg, installed.iter().copied(), now),
            now,
        }
    }

    fn ev(&mut self, e: Event) -> Vec<Command> {
        self.m.handle(self.now, e)
    }

    fn after(&mut self, secs: u64, e: Event) -> Vec<Command> {
        self.now += Duration::from_secs(secs);
        self.ev(e)
    }

    /// Hotkey-down from Dormant, answered with `r`.
    fn warm(&mut self, r: Option<VramReading>) -> Vec<Command> {
        assert_eq!(
            self.ev(Event::Wake(WakeReason::HotkeyDown)),
            [Command::ReadVram]
        );
        self.ev(Event::Vram(r))
    }

    /// Finishes every load and answers the cap check with `mib`.
    fn load(&mut self, mib: u32) -> Vec<Command> {
        let kinds: Vec<Child> = self.m.children().map(|s| s.kind).collect();
        let mut out = Vec::new();
        for child in kinds {
            out.extend(self.ev(Event::LoadFinished {
                child,
                full_offload: true,
            }));
        }
        assert!(out.contains(&Command::CheckMemory), "{out:?}");
        out.extend(self.ev(Event::Memory { commit_mib: mib }));
        out
    }

    /// Active after a hotkey and a command that finished.
    fn active(installed: &[Component], r: Option<VramReading>) -> Self {
        let mut t = Self::new(installed);
        t.warm(r);
        t.load(OK_MIB);
        t.ev(Event::CommandDone);
        t
    }

    fn running(&self) -> Vec<Spawned> {
        let mut v: Vec<Spawned> = self
            .m
            .children()
            .map(|s| (s.kind, s.on, s.english_only))
            .collect();
        v.sort_by_key(|s| s.0);
        v
    }
}

fn spawned(out: &[Command]) -> Vec<Spawned> {
    let mut v: Vec<Spawned> = out
        .iter()
        .filter_map(|c| match c {
            Command::Spawn(s) => Some((s.kind, s.on, s.english_only)),
            _ => None,
        })
        .collect();
    v.sort_by_key(|s| s.0);
    v
}

fn killed(out: &[Command]) -> Vec<Child> {
    let mut v: Vec<Child> = out
        .iter()
        .filter_map(|c| match c {
            Command::Kill(k) => Some(*k),
            _ => None,
        })
        .collect();
    v.sort();
    v
}

fn lines(out: &[Command]) -> Vec<Line> {
    out.iter()
        .filter_map(|c| match c {
            Command::Show(l) => Some(*l),
            _ => None,
        })
        .collect()
}

fn changed_to(out: &[Command]) -> Vec<(Lifecycle, Reason)> {
    out.iter()
        .filter_map(|c| match c {
            Command::Changed { to, reason, .. } => Some((*to, *reason)),
            _ => None,
        })
        .collect()
}

use Child::*;
use Placement::{Cpu as C, Gpu as G};

const TIER1: [Spawned; 3] = [(Router, G, false), (Srota, G, false), (Stt, C, false)];
const TIER2: [Spawned; 3] = [(SmallRouter, G, false), (Srota, G, false), (Stt, C, false)];
const CPU_PAIR: [Spawned; 2] = [(SmallRouter, C, false), (Stt, C, true)];

fn active(tier: Tier) -> Lifecycle {
    Lifecycle::Active { tier }
}

fn game(pair: PairState) -> Lifecycle {
    Lifecycle::GameMode { pair }
}

// Dormant

#[test]
fn dormant_wake_reads_vram_first_and_spawns_nothing_before_it() {
    let mut t = T::new(&ALL);
    assert_eq!(t.ev(Event::Wake(WakeReason::Tap)), [Command::ReadVram]);
    assert_eq!(t.m.state(), Lifecycle::Dormant);
    assert_eq!(t.m.children().count(), 0);
    // A second key-down while the reading is out asks for nothing more.
    assert_eq!(t.ev(Event::Wake(WakeReason::HotkeyDown)), []);
}

#[test]
fn dormant_wake_warms_tier_1_spawning_router_srota_and_stt() {
    let mut t = T::new(&ALL);
    let out = t.warm(Some(ROOMY));
    assert_eq!(spawned(&out), TIER1);
    assert_eq!(
        changed_to(&out),
        [(
            Lifecycle::Warming { tier: Tier::Gpu1 },
            Reason::Wake(WakeReason::HotkeyDown)
        )]
    );
    assert_eq!(lines(&out), []);
    let priorities: Vec<ProcPriority> = t.m.children().map(|s| s.priority).collect();
    assert!(priorities.iter().all(|p| *p == ProcPriority::Normal));
}

#[test]
fn dormant_game_started_enters_game_mode_with_nothing_to_kill() {
    let mut t = T::new(&ALL);
    let out = t.ev(Event::GameStarted { pid: 7 });
    assert_eq!(killed(&out), []);
    assert_eq!(t.m.state(), game(PairState::Unloaded));
}

#[test]
fn a_game_starting_while_the_reading_is_out_wins() {
    let mut t = T::new(&ALL);
    t.ev(Event::Wake(WakeReason::HotkeyDown));
    t.ev(Event::GameStarted { pid: 7 });
    assert_eq!(t.ev(Event::Vram(Some(ROOMY))), []);
    assert_eq!(t.m.state(), game(PairState::Unloaded));
}

#[test]
fn no_tick_is_needed_while_dormant() {
    let mut t = T::active(&ALL, Some(ROOMY));
    assert!(t.m.needs_tick());
    t.after(300, Event::Tick);
    assert_eq!(t.m.state(), Lifecycle::Dormant);
    assert!(!t.m.needs_tick());
}

// Tier choice

#[test]
fn tier_choice_keeps_the_margin_exactly() {
    let v = ModelCfg::default().vram;
    let need1 = v.router + v.srota + ModelCfg::default().margin_mib;
    let at = |free: u32| VramReading {
        budget_mib: 6000,
        usage_mib: 6000 - free,
    };
    let mut t = T::new(&ALL);
    t.warm(Some(at(need1)));
    assert_eq!(t.m.state(), Lifecycle::Warming { tier: Tier::Gpu1 });
    let mut t = T::new(&ALL);
    let out = t.warm(Some(at(need1 - 1)));
    assert_eq!(t.m.state(), Lifecycle::Warming { tier: Tier::Gpu2 });
    assert_eq!(spawned(&out), TIER2);
    assert_eq!(lines(&out), [Line::GpuBusy]);
}

#[test]
fn a_busy_gpu_runs_cpu_mode_english_only() {
    let mut t = T::new(&ALL);
    let out = t.warm(Some(BUSY));
    assert_eq!(t.m.state(), Lifecycle::Warming { tier: Tier::Cpu });
    assert_eq!(spawned(&out), CPU_PAIR);
    assert_eq!(lines(&out), [Line::SlowerMode]);
}

#[test]
fn without_a_usable_gpu_srota_runs_on_the_cpu_unless_disallowed() {
    for r in [None, Some(SMALL)] {
        // Hinglish is the default, so Srota runs on the CPU unless the user turns it off.
        let mut t = T::new(&ALL);
        let out = t.warm(r);
        assert_eq!(t.m.state(), Lifecycle::Warming { tier: Tier::Cpu });
        assert_eq!(
            spawned(&out),
            [(SmallRouter, C, false), (Srota, C, false), (Stt, C, false)]
        );
        assert_eq!(lines(&out), [], "no GPU is not a busy GPU");

        let cfg = ModelCfg {
            srota_on_cpu: false,
            ..ModelCfg::default()
        };
        let mut t = T::with(cfg, &ALL);
        let out = t.warm(r);
        assert_eq!(spawned(&out), CPU_PAIR);
    }
}

#[test]
fn a_failed_srota_on_the_cpu_falls_back_to_english_only() {
    let mut t = T::new(&ALL);
    t.warm(None);
    let out = t.ev(Event::LoadFailed(Srota));
    assert_eq!(killed(&out), [Srota, Stt]);
    assert_eq!(spawned(&out), [(Stt, C, true)]);
    t.load(OK_MIB);
    t.ev(Event::CommandDone);
    assert_eq!(t.m.state(), active(Tier::Cpu));
    // The next command does not retry Srota; the next warming does.
    assert_eq!(spawned(&t.ev(Event::Wake(WakeReason::HotkeyDown))), []);
    t.ev(Event::CommandDone);
    t.after(300, Event::Tick);
    let out = t.warm(None);
    assert!(spawned(&out).contains(&(Srota, C, false)));
}

#[test]
fn a_missing_router_falls_to_tier_2_and_a_missing_srota_is_english_only() {
    let mut t = T::new(&[
        Component::SmallRouter,
        Component::Srota,
        Component::Moonshine,
    ]);
    t.warm(Some(ROOMY));
    assert_eq!(t.m.state(), Lifecycle::Warming { tier: Tier::Gpu2 });

    let mut t = T::new(&[Component::Router, Component::Moonshine]);
    let out = t.warm(Some(ROOMY));
    assert_eq!(t.m.state(), Lifecycle::Warming { tier: Tier::Gpu1 });
    assert_eq!(spawned(&out), [(Router, G, false), (Stt, C, true)]);
}

#[test]
fn nothing_installed_leaves_only_the_speech_worker_and_says_why() {
    let mut t = T::new(&[]);
    let out = t.warm(Some(ROOMY));
    // Cloud speech needs it to write Hindi in Latin letters.
    assert_eq!(spawned(&out), [(Stt, C, false)]);
    assert_eq!(
        lines(&out),
        [
            Line::SlowerMode,
            Line::NotInstalled(Component::SmallRouter),
            Line::NotInstalled(Component::Moonshine)
        ]
    );
    t.ev(Event::LoadFailed(Stt));
    assert_eq!(t.m.state(), active(Tier::Cpu));
    // The next command tries it again.
    let out = t.ev(Event::Wake(WakeReason::HotkeyDown));
    assert_eq!(spawned(&out), [(Stt, C, false)]);
}

#[test]
fn without_moonshine_a_busy_gpu_leaves_srota_on_the_cpu() {
    let installed = [Component::Router, Component::SmallRouter, Component::Srota];
    let on_cpu = [(SmallRouter, C, false), (Srota, C, false), (Stt, C, false)];
    let mut t = T::new(&installed);
    let out = t.warm(Some(BUSY));
    assert_eq!(spawned(&out), on_cpu);
    assert_eq!(lines(&out), [Line::SlowerMode]);

    let cfg = ModelCfg {
        srota_on_cpu: false,
        ..ModelCfg::default()
    };
    let mut t = T::with(cfg, &installed);
    let out = t.warm(Some(BUSY));
    assert_eq!(spawned(&out), CPU_PAIR.map(|(c, on, _)| (c, on, false)));
}

// Warming

#[test]
fn warming_becomes_active_once_every_load_finishes_and_the_cap_holds() {
    let mut t = T::new(&ALL);
    t.warm(Some(ROOMY));
    let out = t.ev(Event::LoadFinished {
        child: Router,
        full_offload: true,
    });
    assert_eq!(out, [], "Srota and cay-stt are still loading");
    t.ev(Event::LoadFinished {
        child: Srota,
        full_offload: true,
    });
    let out = t.ev(Event::LoadFinished {
        child: Stt,
        full_offload: true,
    });
    assert_eq!(out, [Command::CheckMemory]);
    assert_eq!(t.m.state(), Lifecycle::Warming { tier: Tier::Gpu1 });
    let out = t.ev(Event::Memory { commit_mib: 2048 });
    assert_eq!(changed_to(&out), [(active(Tier::Gpu1), Reason::Loaded)]);
}

#[test]
fn warming_steps_down_on_a_failed_load_a_partial_offload_or_a_spill() {
    let events = [
        (Event::LoadFailed(Router), Reason::LoadFailed),
        (
            Event::LoadFinished {
                child: Router,
                full_offload: false,
            },
            Reason::PartialOffload,
        ),
        (Event::Spill(Router), Reason::Spill),
        (Event::ChildExited(Router), Reason::LoadFailed),
    ];
    let line = |why| match why {
        Reason::LoadFailed => Line::CardFailed,
        _ => Line::GpuBusy,
    };
    for (e, why) in events {
        let mut t = T::new(&ALL);
        t.warm(Some(ROOMY));
        let out = t.ev(e);
        assert_eq!(killed(&out), [Router]);
        assert_eq!(spawned(&out), [(SmallRouter, G, false)]);
        assert_eq!(
            changed_to(&out),
            [(Lifecycle::Warming { tier: Tier::Gpu2 }, why)]
        );
        assert_eq!(lines(&out), [line(why)]);
        t.load(OK_MIB);
        assert_eq!(t.m.state(), active(Tier::Gpu2));
        assert_eq!(t.running(), TIER2);
    }
}

#[test]
fn a_card_that_hangs_is_given_up_on_at_once() {
    let mut t = T::new(&ALL);
    t.warm(Some(ROOMY));
    let out = t.ev(Event::LoadStuck(Router));
    assert_eq!(t.m.state(), Lifecycle::Warming { tier: Tier::Cpu });
    assert_eq!(spawned(&out), CPU_PAIR);
    assert_eq!(lines(&out), [Line::CardFailed]);
}

#[test]
fn warming_over_the_cap_steps_down_with_the_memory_line() {
    let mut t = T::new(&ALL);
    t.warm(Some(ROOMY));
    let out = t.load(OVER_MIB);
    assert_eq!(t.m.state(), Lifecycle::Warming { tier: Tier::Gpu2 });
    assert_eq!(lines(&out), [Line::MemoryLimit]);
    t.load(OK_MIB);
    assert_eq!(t.m.state(), active(Tier::Gpu2));
}

#[test]
fn a_failed_cpu_child_is_left_for_the_next_use() {
    let mut t = T::new(&ALL);
    t.warm(Some(ROOMY));
    let out = t.ev(Event::LoadFailed(Stt));
    assert_eq!(killed(&out), [Stt]);
    assert_eq!(spawned(&out), []);
    assert_eq!(t.m.state(), Lifecycle::Warming { tier: Tier::Gpu1 });
    t.load(OK_MIB);
    assert_eq!(t.m.state(), active(Tier::Gpu1));
    let out = t.ev(Event::Wake(WakeReason::HotkeyDown));
    assert_eq!(spawned(&out), [(Stt, C, false)]);
}

// Idle: Trim and Dormant

#[test]
fn active_trims_after_60s_idle_and_a_command_restores_it() {
    let mut t = T::active(&ALL, Some(ROOMY));
    assert_eq!(t.after(59, Event::Tick), []);
    let out = t.after(1, Event::Tick);
    assert_eq!(out[0], Command::Trim);
    assert_eq!(t.m.state(), Lifecycle::Trim { tier: Tier::Gpu1 });
    assert_eq!(killed(&out), [], "nothing is unloaded");

    let out = t.after(10, Event::Wake(WakeReason::HotkeyDown));
    assert_eq!(out[0], Command::Untrim);
    assert_eq!(t.m.state(), active(Tier::Gpu1));
    assert_eq!(spawned(&out), []);
}

#[test]
fn a_running_command_keeps_the_models_up() {
    let mut t = T::active(&ALL, Some(ROOMY));
    t.ev(Event::Wake(WakeReason::HotkeyDown));
    t.after(600, Event::Tick);
    assert_eq!(t.m.state(), active(Tier::Gpu1));
    t.ev(Event::CommandDone);
    t.after(60, Event::Tick);
    assert_eq!(t.m.state(), Lifecycle::Trim { tier: Tier::Gpu1 });
}

#[test]
fn a_pending_card_holds_off_idleness_for_30_min_only() {
    let mut t = T::active(&ALL, Some(ROOMY));
    t.ev(Event::Cards { pending: true });
    t.after(29 * 60 + 59, Event::Tick);
    assert_eq!(t.m.state(), active(Tier::Gpu1));
    t.after(61, Event::Tick);
    assert_eq!(t.m.state(), Lifecycle::Trim { tier: Tier::Gpu1 });
    t.after(4 * 60, Event::Tick);
    assert_eq!(t.m.state(), Lifecycle::Dormant);
}

#[test]
fn active_and_trim_go_dormant_after_5_min_killing_every_child() {
    let mut t = T::active(&ALL, Some(ROOMY));
    let out = t.after(300, Event::Tick);
    assert_eq!(killed(&out), [Router, Srota, Stt]);
    assert_eq!(
        changed_to(&out),
        [(Lifecycle::Dormant, Reason::IdleDormant)]
    );

    let mut t = T::active(&ALL, Some(ROOMY));
    t.after(60, Event::Tick);
    let out = t.after(240, Event::Tick);
    assert_eq!(killed(&out), [Router, Srota, Stt]);
    assert_eq!(t.m.state(), Lifecycle::Dormant);
}

#[test]
fn the_dormant_delay_is_a_setting() {
    let cfg = ModelCfg {
        dormant_after: Duration::from_secs(120),
        ..ModelCfg::default()
    };
    let mut t = T::with(cfg, &ALL);
    t.warm(Some(ROOMY));
    t.load(OK_MIB);
    t.ev(Event::CommandDone);
    t.after(120, Event::Tick);
    assert_eq!(t.m.state(), Lifecycle::Dormant);
}

// Step-down while Active

#[test]
fn active_steps_down_one_tier_at_a_time_and_never_up() {
    let mut t = T::active(&ALL, Some(ROOMY));
    let out = t.ev(Event::Spill(Srota));
    assert_eq!(t.m.state(), active(Tier::Gpu2));
    assert_eq!(killed(&out), [Router, Srota]);
    assert_eq!(spawned(&out), [(SmallRouter, G, false), (Srota, G, false)]);
    assert_eq!(lines(&out), [Line::GpuBusy]);
    t.load(OK_MIB);

    let out = t.ev(Event::LoadFailed(SmallRouter));
    assert_eq!(t.m.state(), active(Tier::Cpu));
    assert_eq!(killed(&out), [SmallRouter, Srota, Stt]);
    assert_eq!(spawned(&out), CPU_PAIR);
    assert_eq!(lines(&out), [Line::CardFailed]);
    t.load(OK_MIB);
    assert_eq!(t.running(), CPU_PAIR);

    // Nothing is lower than CPU mode for a failed CPU child.
    t.ev(Event::LoadFailed(SmallRouter));
    assert_eq!(t.m.state(), active(Tier::Cpu));
}

#[test]
fn the_cap_check_after_a_step_down_load_steps_down_again() {
    let mut t = T::active(&ALL, Some(ROOMY));
    t.ev(Event::Spill(Router));
    let out = t.load(OVER_MIB);
    assert_eq!(t.m.state(), active(Tier::Cpu));
    assert_eq!(lines(&out), [Line::MemoryLimit]);
}

#[test]
fn tier_1_without_the_small_router_steps_straight_to_cpu_mode() {
    let mut t = T::active(
        &[Component::Router, Component::Srota, Component::Moonshine],
        Some(ROOMY),
    );
    let out = t.ev(Event::LoadFailed(Router));
    assert_eq!(t.m.state(), active(Tier::Cpu));
    assert_eq!(spawned(&out), [(Stt, C, true)]);
    assert_eq!(
        lines(&out),
        [Line::CardFailed, Line::NotInstalled(Component::SmallRouter)]
    );
}

#[test]
fn cpu_mode_over_the_cap_drops_srota_for_moonshine_then_unloads_everything() {
    let mut t = T::new(&ALL);
    t.warm(None);
    let out = t.load(OVER_MIB);
    assert_eq!(t.m.state(), Lifecycle::Warming { tier: Tier::Cpu });
    assert_eq!(killed(&out), [Srota, Stt]);
    assert_eq!(spawned(&out), [(Stt, C, true)]);
    assert_eq!(lines(&out), [Line::MemoryLimit]);

    let out = t.load(OVER_MIB);
    assert_eq!(t.m.state(), Lifecycle::Dormant);
    assert_eq!(killed(&out), [SmallRouter, Stt]);
    assert_eq!(lines(&out), [Line::MemoryLimit]);
}

#[test]
fn the_cap_is_checked_again_after_a_step_that_loads_nothing() {
    let mut t = T::new(&[Component::SmallRouter, Component::Srota]);
    t.warm(None);
    let out = t.load(OVER_MIB);
    // Srota gives way and Moonshine is not installed, so nothing loads: what is left is checked.
    assert_eq!(killed(&out), [Srota]);
    assert_eq!(spawned(&out), []);
    assert_eq!(out.last(), Some(&Command::CheckMemory));
    t.ev(Event::Memory {
        commit_mib: OVER_MIB,
    });
    assert_eq!(t.m.state(), Lifecycle::Dormant);
}

#[test]
fn a_reading_nobody_asked_for_is_ignored() {
    let mut t = T::active(&ALL, Some(ROOMY));
    assert_eq!(t.ev(Event::Memory { commit_mib: 9999 }), []);
    assert_eq!(t.ev(Event::Vram(None)), []);
    assert_eq!(t.m.state(), active(Tier::Gpu1));
}

// Vision

#[test]
fn vision_swaps_in_for_the_router_when_it_fits() {
    let mut t = T::active(&ALL, Some(ROOMY));
    let task = TaskId(3);
    assert_eq!(t.ev(Event::VisionRequested(task)), [Command::ReadVram]);
    let out = t.ev(Event::Vram(Some(ROOMY)));
    let vision = Lifecycle::Vision {
        task,
        prev: Tier::Gpu1,
    };
    assert_eq!(changed_to(&out), [(vision, Reason::VisionIn)]);
    assert_eq!(killed(&out), [Router]);
    assert_eq!(spawned(&out), [(Vision, G, false)]);
    let out = t.load(OK_MIB);
    assert_eq!(changed_to(&out), []);
    assert!(!t.m.needs_tick(), "a vision task is never idle");

    let out = t.ev(Event::VisionFinished(task));
    assert_eq!(changed_to(&out), [(active(Tier::Gpu1), Reason::VisionOut)]);
    assert_eq!(killed(&out), [Vision]);
    assert_eq!(spawned(&out), [(Router, G, false)]);
}

#[test]
fn vision_counts_the_router_it_replaces_and_keeps_the_margin_exactly() {
    let c = ModelCfg::default();
    // Read while tier 1 runs, so the router's VRAM is in use and comes back when it is killed.
    let need = c.vram.vision + c.margin_mib - c.vram.router;
    let at = |free: u32| VramReading {
        budget_mib: 6000,
        usage_mib: 6000 - free,
    };
    let task = TaskId(3);
    let mut t = T::active(&ALL, Some(ROOMY));
    t.ev(Event::VisionRequested(task));
    t.ev(Event::Vram(Some(at(need))));
    assert!(matches!(t.m.state(), Lifecycle::Vision { .. }));

    let mut t = T::active(&ALL, Some(ROOMY));
    t.ev(Event::VisionRequested(task));
    assert_eq!(
        t.ev(Event::Vram(Some(at(need - 1)))),
        [Command::VisionRefused(task)]
    );
}

#[test]
fn vision_is_refused_without_room_tier_1_or_the_model() {
    let task = TaskId(3);
    let short = VramReading {
        budget_mib: 5400,
        usage_mib: 4000,
    };
    let mut t = T::active(&ALL, Some(ROOMY));
    t.ev(Event::VisionRequested(task));
    assert_eq!(
        t.ev(Event::Vram(Some(short))),
        [Command::VisionRefused(task)]
    );
    assert_eq!(t.m.state(), active(Tier::Gpu1));

    let mut t = T::active(&ALL, Some(TIGHT));
    assert_eq!(
        t.ev(Event::VisionRequested(task)),
        [Command::VisionRefused(task)]
    );

    let mut t = T::active(&[Component::Router, Component::Srota], Some(ROOMY));
    assert_eq!(
        t.ev(Event::VisionRequested(task)),
        [
            Command::Show(Line::NotInstalled(Component::Vision)),
            Command::VisionRefused(task)
        ]
    );
}

#[test]
fn vision_from_trim_restores_priority_first() {
    let mut t = T::active(&ALL, Some(ROOMY));
    t.after(60, Event::Tick);
    let out = t.ev(Event::VisionRequested(TaskId(1)));
    assert_eq!(out[0], Command::Untrim);
    assert_eq!(out.last(), Some(&Command::ReadVram));
}

#[test]
fn a_failed_vision_load_or_the_cap_restores_the_router() {
    let task = TaskId(3);
    let vision_up = || {
        let mut t = T::active(&ALL, Some(ROOMY));
        t.ev(Event::VisionRequested(task));
        t.ev(Event::Vram(Some(ROOMY)));
        t
    };
    let mut t = vision_up();
    let out = t.ev(Event::LoadFailed(Vision));
    assert_eq!(t.m.state(), active(Tier::Gpu1));
    assert_eq!(spawned(&out), [(Router, G, false)]);

    let mut t = vision_up();
    let out = t.load(OVER_MIB);
    assert_eq!(t.m.state(), active(Tier::Gpu1));
    assert_eq!(killed(&out), [Vision]);
    assert_eq!(lines(&out), [Line::MemoryLimit]);
}

// Games

#[test]
fn a_game_kills_every_gpu_child_at_once_from_every_state() {
    let warming = || {
        let mut t = T::new(&ALL);
        t.warm(Some(ROOMY));
        t
    };
    let active = || T::active(&ALL, Some(ROOMY));
    let trim = || {
        let mut t = T::active(&ALL, Some(ROOMY));
        t.after(60, Event::Tick);
        t
    };
    let vision = || {
        let mut t = T::active(&ALL, Some(ROOMY));
        t.ev(Event::VisionRequested(TaskId(1)));
        t.ev(Event::Vram(Some(ROOMY)));
        t
    };
    let starts: [&dyn Fn() -> T; 4] = [&warming, &active, &trim, &vision];
    for start in starts {
        let mut t = start();
        let had = t.m.children().count();
        let out = t.ev(Event::GameStarted { pid: 7 });
        assert_eq!(killed(&out).len(), had);
        assert_eq!(
            out.iter().position(|c| matches!(c, Command::Kill(_))),
            Some(1)
        );
        assert_eq!(
            changed_to(&out),
            [(game(PairState::Unloaded), Reason::GameStarted)]
        );
        assert_eq!(t.m.children().count(), 0);
    }
}

#[test]
fn a_command_in_game_mode_loads_the_english_cpu_pair_below_normal() {
    let mut t = T::new(&ALL);
    t.ev(Event::GameStarted { pid: 7 });
    let out = t.ev(Event::Wake(WakeReason::HotkeyDown));
    assert_eq!(spawned(&out), CPU_PAIR);
    assert!(
        t.m.children()
            .all(|s| s.priority == ProcPriority::BelowNormal)
    );
    assert_eq!(t.m.state(), game(PairState::Loading));
    t.load(OK_MIB);
    assert_eq!(t.m.state(), game(PairState::Loaded));
}

#[test]
fn game_mode_without_the_pack_has_only_the_speech_worker_and_says_so() {
    let mut t = T::new(&[Component::Router, Component::Srota]);
    t.ev(Event::GameStarted { pid: 7 });
    let out = t.ev(Event::Wake(WakeReason::HotkeyDown));
    assert_eq!(spawned(&out), [(Stt, C, false)]);
    assert_eq!(
        lines(&out),
        [
            Line::NotInstalled(Component::SmallRouter),
            Line::NotInstalled(Component::Moonshine)
        ]
    );
    t.ev(Event::LoadFailed(Stt));
    assert_eq!(t.m.state(), game(PairState::Unloaded));
}

#[test]
fn the_pair_unloads_60s_after_the_last_game_mode_command() {
    let mut t = T::new(&ALL);
    t.ev(Event::GameStarted { pid: 7 });
    t.ev(Event::Wake(WakeReason::HotkeyDown));
    t.load(OK_MIB);
    t.ev(Event::CommandDone);
    assert!(t.m.needs_tick());
    t.after(59, Event::Tick);
    assert_eq!(t.m.state(), game(PairState::Loaded));
    let out = t.after(1, Event::Tick);
    assert_eq!(killed(&out), [SmallRouter, Stt]);
    assert_eq!(t.m.state(), game(PairState::Unloaded));
    assert!(!t.m.needs_tick(), "nothing to time until the game ends");
}

#[test]
fn game_mode_holds_until_the_last_game_ends_plus_30s() {
    let mut t = T::new(&ALL);
    t.ev(Event::GameStarted { pid: 7 });
    t.ev(Event::GameStarted { pid: 8 });
    t.ev(Event::GameEnded { pid: 7 });
    assert!(!t.m.needs_tick());
    t.ev(Event::GameEnded { pid: 8 });
    t.after(29, Event::Tick);
    assert_eq!(t.m.state(), game(PairState::Unloaded));
    // Another game inside the hold restarts it.
    t.ev(Event::GameStarted { pid: 9 });
    t.after(60, Event::Tick);
    assert_eq!(t.m.state(), game(PairState::Unloaded));
    t.ev(Event::GameEnded { pid: 9 });
    t.after(29, Event::Tick);
    let out = t.after(1, Event::Tick);
    assert_eq!(changed_to(&out), [(Lifecycle::Dormant, Reason::GameEnded)]);
}

#[test]
fn the_hold_ends_with_the_pair_killed() {
    let mut t = T::new(&ALL);
    t.ev(Event::GameStarted { pid: 7 });
    t.ev(Event::Wake(WakeReason::HotkeyDown));
    t.load(OK_MIB);
    t.ev(Event::GameEnded { pid: 7 });
    let out = t.after(30, Event::Tick);
    assert_eq!(killed(&out), [SmallRouter, Stt]);
    assert_eq!(t.m.state(), Lifecycle::Dormant);
}

#[test]
fn a_command_during_a_game_never_warms_the_gpu() {
    let mut t = T::active(&ALL, Some(ROOMY));
    t.ev(Event::GameStarted { pid: 7 });
    let out = t.ev(Event::Wake(WakeReason::HotkeyDown));
    assert!(!out.contains(&Command::ReadVram));
    assert!(t.m.children().all(|s| s.on == C));
}

#[test]
fn game_mode_over_the_cap_unloads_the_pair() {
    let mut t = T::new(&ALL);
    t.ev(Event::GameStarted { pid: 7 });
    t.ev(Event::Wake(WakeReason::HotkeyDown));
    let out = t.load(OVER_MIB);
    assert_eq!(t.m.state(), game(PairState::Unloaded));
    assert_eq!(killed(&out), [SmallRouter, Stt]);
    assert_eq!(lines(&out), [Line::MemoryLimit]);
}

// The cap per state

/// Every state's cap at `open` except the one set by `f`.
fn caps_with(open: u32, f: impl FnOnce(&mut RamCaps)) -> ModelCfg {
    let mut caps = RamCaps::all(open);
    f(&mut caps);
    ModelCfg {
        caps,
        ..ModelCfg::default()
    }
}

#[test]
fn every_state_is_capped_at_2_gb_in_v1() {
    let caps = ModelCfg::default().caps;
    let tier = Tier::Gpu1;
    for life in [
        Lifecycle::Dormant,
        Lifecycle::Warming { tier },
        Lifecycle::Active { tier },
        Lifecycle::Trim { tier },
        Lifecycle::GameMode {
            pair: PairState::Loaded,
        },
        Lifecycle::Vision {
            task: TaskId(1),
            prev: tier,
        },
    ] {
        assert_eq!(caps.of(life), 2048, "{life:?}");
    }
}

#[test]
fn each_state_reads_its_own_cap() {
    let caps = RamCaps {
        active: 1,
        game_mode: 2,
        vision: 3,
    };
    let tier = Tier::Cpu;
    assert_eq!(caps.of(Lifecycle::Warming { tier }), 1);
    assert_eq!(caps.of(Lifecycle::Active { tier }), 1);
    assert_eq!(caps.of(Lifecycle::Trim { tier }), 1);
    assert_eq!(caps.of(Lifecycle::Dormant), 1);
    let pair = PairState::Loading;
    assert_eq!(caps.of(Lifecycle::GameMode { pair }), 2);
    let task = TaskId(1);
    assert_eq!(caps.of(Lifecycle::Vision { task, prev: tier }), 3);
}

#[test]
fn the_vision_state_is_held_to_its_own_cap() {
    let vision_up = |cfg| {
        let mut t = T::with(cfg, &ALL);
        t.warm(Some(ROOMY));
        t.load(OK_MIB);
        t.ev(Event::VisionRequested(TaskId(1)));
        t.ev(Event::Vram(Some(ROOMY)));
        t
    };
    let mut t = vision_up(caps_with(9000, |c| c.vision = 1500));
    t.load(1501);
    assert_eq!(t.m.state(), active(Tier::Gpu1));

    let mut t = vision_up(caps_with(1500, |c| c.vision = 1800));
    // Over Active's cap, under its own: the router's cap must not apply here.
    t.load(1800);
    assert!(matches!(t.m.state(), Lifecycle::Vision { .. }));
}

#[test]
fn game_mode_is_held_to_its_own_cap() {
    let pair_up = |cfg| {
        let mut t = T::with(cfg, &ALL);
        t.ev(Event::GameStarted { pid: 7 });
        t.ev(Event::Wake(WakeReason::HotkeyDown));
        t
    };
    let mut t = pair_up(caps_with(9000, |c| c.game_mode = 1200));
    t.load(1201);
    assert_eq!(t.m.state(), game(PairState::Unloaded));

    let mut t = pair_up(caps_with(1000, |c| c.game_mode = 1200));
    t.load(1200);
    assert_eq!(t.m.state(), game(PairState::Loaded));
}

#[test]
fn a_reading_that_cannot_be_trusted_never_passes_any_cap() {
    let mut t = T::with(caps_with(u32::MAX, |_| ()), &ALL);
    t.warm(Some(ROOMY));
    let out = t.load(u32::MAX);
    assert_eq!(lines(&out)[0], Line::MemoryLimit);
    assert_ne!(t.m.state(), active(Tier::Gpu1));
}

// Resets, crashes and hangs

#[test]
fn suspend_end_of_session_and_driver_reset_go_dormant() {
    for why in [
        ResetWhy::Suspend,
        ResetWhy::EndSession,
        ResetWhy::DriverReset,
    ] {
        let mut t = T::active(&ALL, Some(ROOMY));
        let out = t.ev(Event::Reset(why));
        assert_eq!(killed(&out), [Router, Srota, Stt]);
        assert_eq!(changed_to(&out), [(Lifecycle::Dormant, Reason::Reset(why))]);
    }
}

#[test]
fn a_reset_during_a_game_keeps_the_gpu_models_off() {
    let mut t = T::new(&ALL);
    t.ev(Event::GameStarted { pid: 7 });
    t.ev(Event::Wake(WakeReason::HotkeyDown));
    let out = t.ev(Event::Reset(ResetWhy::DriverReset));
    assert_eq!(killed(&out), [SmallRouter, Stt]);
    assert_eq!(t.m.state(), game(PairState::Unloaded));
}

#[test]
fn a_crashed_child_is_respawned_on_the_next_use_not_before() {
    let mut t = T::active(&ALL, Some(ROOMY));
    let out = t.ev(Event::ChildExited(Srota));
    assert_eq!(killed(&out), [Srota], "the handle is dropped");
    assert_eq!(spawned(&out), []);
    assert_eq!(t.after(5, Event::Tick), []);
    let out = t.ev(Event::Wake(WakeReason::HotkeyDown));
    assert_eq!(spawned(&out), [(Srota, G, false)]);
    assert_eq!(t.m.state(), active(Tier::Gpu1));
}

#[test]
fn a_hung_child_is_killed_and_respawned_on_the_next_use() {
    let mut t = T::active(&ALL, Some(ROOMY));
    let out = t.ev(Event::ChildHung(Router));
    assert_eq!(killed(&out), [Router]);
    assert_eq!(t.m.state(), active(Tier::Gpu1), "a hang is not a step down");
    let out = t.ev(Event::Wake(WakeReason::HotkeyDown));
    assert_eq!(spawned(&out), [(Router, G, false)]);
}

#[test]
fn the_crash_of_every_child_goes_dormant() {
    let mut t = T::active(&ALL, Some(ROOMY));
    t.ev(Event::ChildExited(Router));
    t.ev(Event::ChildExited(Srota));
    let out = t.ev(Event::ChildExited(Stt));
    assert_eq!(
        changed_to(&out),
        [(Lifecycle::Dormant, Reason::ChildrenGone)]
    );
    let out = t.warm(Some(ROOMY));
    assert_eq!(spawned(&out), TIER1);
}

#[test]
fn a_crashed_pair_child_is_respawned_on_the_next_game_mode_command() {
    let mut t = T::new(&ALL);
    t.ev(Event::GameStarted { pid: 7 });
    t.ev(Event::Wake(WakeReason::HotkeyDown));
    t.load(OK_MIB);
    t.ev(Event::ChildExited(Stt));
    let out = t.ev(Event::Wake(WakeReason::HotkeyDown));
    assert_eq!(spawned(&out), [(Stt, C, true)]);
}

// Components removed while running

#[test]
fn removing_srota_while_active_switches_to_english_only() {
    let mut t = T::active(&ALL, Some(ROOMY));
    let out = t.ev(Event::Installed {
        component: Component::Srota,
        installed: false,
    });
    assert_eq!(lines(&out), [Line::NotInstalled(Component::Srota)]);
    assert_eq!(killed(&out), [Srota, Stt]);
    assert_eq!(spawned(&out), [(Stt, C, true)]);
    assert_eq!(t.m.state(), active(Tier::Gpu1));
}

#[test]
fn removing_the_router_while_active_steps_down() {
    let mut t = T::active(&ALL, Some(ROOMY));
    let out = t.ev(Event::Installed {
        component: Component::Router,
        installed: false,
    });
    assert_eq!(t.m.state(), active(Tier::Gpu2));
    assert_eq!(killed(&out), [Router]);
    assert_eq!(spawned(&out), [(SmallRouter, G, false)]);
}

#[test]
fn an_installed_component_waits_for_the_next_warming() {
    let mut t = T::active(&[Component::SmallRouter, Component::Moonshine], Some(ROOMY));
    assert_eq!(t.m.state(), active(Tier::Gpu2));
    let out = t.ev(Event::Installed {
        component: Component::Router,
        installed: true,
    });
    assert_eq!(out, []);
    t.after(300, Event::Tick);
    t.warm(Some(ROOMY));
    assert_eq!(t.m.state(), Lifecycle::Warming { tier: Tier::Gpu1 });
}

// The driver, against the platform fakes

mod driver {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use cay_platform::fakes::{self, Fakes};
    use cay_platform::{Adapter, LaunchSpec, MemInfo, Platform, PlatformError, VramInfo};

    use super::*;

    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    const OWN_PID: u32 = 900;

    fn line(spec: &ChildSpec) -> LaunchSpec {
        LaunchSpec {
            exe: PathBuf::from(format!("{:?}.exe", spec.kind)),
            args: vec![OsString::from(format!("{:?}", spec.on))],
            ..LaunchSpec::default()
        }
    }

    fn setup(free: u64) -> (Platform, Fakes) {
        let (p, f) = fakes::platform();
        let dgpu = Adapter {
            luid: 2,
            name: "GPU".into(),
            vram: 6 * GIB,
            discrete: true,
        };
        let igpu = Adapter {
            luid: 1,
            name: "iGPU".into(),
            vram: 0,
            discrete: false,
        };
        f.gpu.state().adapters = vec![igpu, dgpu];
        f.gpu.state().budgets.insert(
            2,
            VramInfo {
                budget: 5400 * MIB,
                usage: 5400 * MIB - free,
            },
        );
        f.processes.state().memory.insert(
            OWN_PID,
            MemInfo {
                private_commit: 80 * MIB,
                ..MemInfo::default()
            },
        );
        (p, f)
    }

    /// Scripts a child the way Windows reports it: its VRAM is charged to its commit, and the
    /// GPU counters read `counted` of it (0 when they are missing).
    fn charge(f: &Fakes, pid: u32, host_mib: u64, vram_mib: u64, counted: u64) {
        f.processes.state().memory.insert(
            pid,
            MemInfo {
                private_commit: (host_mib + vram_mib) * MIB,
                working_set: 0,
                gpu_dedicated: counted * MIB,
                gpu_shared: 0,
            },
        );
    }

    fn loaded(d: &mut Driver<'_>, now: Instant) -> Vec<Command> {
        let kinds: Vec<Child> = d.machine().children().map(|s| s.kind).collect();
        kinds
            .into_iter()
            .flat_map(|child| {
                d.handle(
                    now,
                    Event::LoadFinished {
                        child,
                        full_offload: true,
                    },
                )
            })
            .collect()
    }

    fn launches(f: &Fakes) -> Vec<String> {
        f.processes
            .log
            .calls()
            .into_iter()
            .filter(|c| c.starts_with("launch("))
            .collect()
    }

    #[test]
    fn a_wake_reads_the_discrete_budget_and_launches_job_bound_children() {
        let (p, f) = setup(5 * GIB);
        let now = Instant::now();
        let mut d = Driver::new(
            Machine::new(ModelCfg::default(), ALL, now),
            &p,
            OWN_PID,
            line,
        );
        let out = d.handle(now, Event::Wake(WakeReason::HotkeyDown));
        assert_eq!(
            changed_to(&out),
            [(
                Lifecycle::Warming { tier: Tier::Gpu1 },
                Reason::Wake(WakeReason::HotkeyDown)
            )]
        );
        let calls = launches(&f);
        assert_eq!(calls.len(), 3);
        // Bound to Cay, the launch default: dropping a handle ends its child.
        assert!(
            calls.iter().all(|c| c.contains("unbound: false")),
            "{calls:?}"
        );
        assert!(calls[0].contains("Router.exe") && calls[0].contains("Gpu"));
        assert!(d.pid(Child::Router).is_some());
    }

    #[test]
    fn the_cap_uses_commit_minus_gpu_memory() {
        // Measured shape: the router's raw commit is over the cap on its own.
        let (p, f) = setup(5 * GIB);
        let now = Instant::now();
        let mut d = Driver::new(
            Machine::new(ModelCfg::default(), ALL, now),
            &p,
            OWN_PID,
            line,
        );
        d.handle(now, Event::Wake(WakeReason::HotkeyDown));
        // The GPU figures reach the driver through `Processes::memory`, split as dedicated and
        // shared; both come off. 80 + 672 + 898 + 380 = 2030 MiB fits only with the shared part
        // subtracted too.
        f.processes.state().memory.insert(
            d.pid(Child::Router).unwrap(),
            MemInfo {
                private_commit: (672 + 1571) * MIB,
                working_set: 0,
                gpu_dedicated: 1271 * MIB,
                gpu_shared: 300 * MIB,
            },
        );
        charge(&f, d.pid(Child::Srota).unwrap(), 898, 1727, 1727);
        charge(&f, d.pid(Child::Stt).unwrap(), 380, 0, 0);
        let out = loaded(&mut d, now);
        assert_eq!(lines(&out), []);
        assert_eq!(d.machine().state(), active(Tier::Gpu1));
    }

    #[test]
    fn over_the_cap_the_driver_kills_and_launches_the_lower_tier() {
        let (p, f) = setup(5 * GIB);
        let now = Instant::now();
        let mut d = Driver::new(
            Machine::new(ModelCfg::default(), ALL, now),
            &p,
            OWN_PID,
            line,
        );
        d.handle(now, Event::Wake(WakeReason::HotkeyDown));
        let router = d.pid(Child::Router).unwrap();
        charge(&f, router, 1200, 1571, 1571);
        charge(&f, d.pid(Child::Srota).unwrap(), 898, 1727, 1727);
        let out = loaded(&mut d, now);
        assert_eq!(lines(&out), [Line::MemoryLimit]);
        assert_eq!(f.processes.state().killed, [router]);
        assert!(d.pid(Child::SmallRouter).is_some());
        assert_eq!(d.machine().state(), Lifecycle::Warming { tier: Tier::Gpu2 });
    }

    #[test]
    fn gpu_memory_the_counters_miss_is_not_subtracted() {
        let (p, f) = setup(5 * GIB);
        let now = Instant::now();
        let mut d = Driver::new(
            Machine::new(ModelCfg::default(), ALL, now),
            &p,
            OWN_PID,
            line,
        );
        d.handle(now, Event::Wake(WakeReason::HotkeyDown));
        charge(&f, d.pid(Child::Router).unwrap(), 672, 1571, 0);
        let out = loaded(&mut d, now);
        assert_eq!(lines(&out), [Line::MemoryLimit]);
    }

    #[test]
    fn an_exited_child_counts_0_and_an_unreadable_one_counts_over_the_cap() {
        fn start<'p>(f: &Fakes, p: &'p Platform) -> (Driver<'p>, Instant) {
            let now = Instant::now();
            let mut d = Driver::new(
                Machine::new(ModelCfg::default(), ALL, now),
                p,
                OWN_PID,
                line,
            );
            d.handle(now, Event::Wake(WakeReason::HotkeyDown));
            charge(f, d.pid(Child::Router).unwrap(), 672, 1571, 1571);
            (d, now)
        }
        // Srota and cay-stt have no memory scripted: the fake says NotFound, as for an exited
        // process.
        let (p, f) = setup(5 * GIB);
        let (mut d, now) = start(&f, &p);
        assert_eq!(lines(&loaded(&mut d, now)), []);
        assert_eq!(d.machine().state(), active(Tier::Gpu1));

        // Any other error leaves the commit unknown, so it counts against the cap.
        let (p, f) = setup(5 * GIB);
        let (mut d, now) = start(&f, &p);
        f.processes.log.fail_next("memory", PlatformError::Denied);
        assert_eq!(lines(&loaded(&mut d, now)), [Line::MemoryLimit]);
        assert_eq!(d.machine().state(), Lifecycle::Warming { tier: Tier::Gpu2 });
    }

    #[test]
    fn the_longest_cascade_fits_the_step_budget() {
        // Every launch fails: each failure steps down or gives up a child, all inside one call.
        // The driver's step budget is a debug assertion, so a cascade that ran past it, or never
        // ended, fails here instead of hanging.
        let (p, f) = setup(5 * GIB);
        for _ in 0..16 {
            f.processes.log.fail_next("launch", PlatformError::Os(2));
        }
        let now = Instant::now();
        let mut d = Driver::new(
            Machine::new(ModelCfg::default(), ALL, now),
            &p,
            OWN_PID,
            line,
        );
        let out = d.handle(now, Event::Wake(WakeReason::HotkeyDown));
        assert_eq!(d.machine().state(), active(Tier::Cpu));
        assert_eq!(d.machine().children().count(), 0);
        assert!(lines(&out).contains(&Line::CardFailed));
    }

    #[test]
    fn no_discrete_adapter_runs_cpu_mode() {
        let (p, f) = setup(5 * GIB);
        f.gpu.state().adapters.retain(|a| !a.discrete);
        let now = Instant::now();
        let mut d = Driver::new(
            Machine::new(ModelCfg::default(), ALL, now),
            &p,
            OWN_PID,
            line,
        );
        d.handle(now, Event::Wake(WakeReason::HotkeyDown));
        assert_eq!(d.machine().state(), Lifecycle::Warming { tier: Tier::Cpu });
        assert!(launches(&f).iter().all(|c| c.contains("Cpu")));
    }

    #[test]
    fn a_launch_error_counts_as_a_failed_load() {
        let (p, f) = setup(5 * GIB);
        f.processes.log.fail_next("launch", PlatformError::Os(2));
        let now = Instant::now();
        let mut d = Driver::new(
            Machine::new(ModelCfg::default(), ALL, now),
            &p,
            OWN_PID,
            line,
        );
        d.handle(now, Event::Wake(WakeReason::HotkeyDown));
        assert_eq!(d.machine().state(), Lifecycle::Warming { tier: Tier::Gpu2 });
        assert!(d.pid(Child::Router).is_none());
        assert!(d.pid(Child::SmallRouter).is_some());
    }

    #[test]
    fn trim_and_untrim_reach_every_child() {
        let (p, f) = setup(5 * GIB);
        let now = Instant::now();
        let mut d = Driver::new(
            Machine::new(ModelCfg::default(), ALL, now),
            &p,
            OWN_PID,
            line,
        );
        d.handle(now, Event::Wake(WakeReason::HotkeyDown));
        loaded(&mut d, now);
        d.handle(now, Event::CommandDone);
        d.handle(now + Duration::from_secs(60), Event::Tick);
        let router = d.pid(Child::Router).unwrap();
        let calls = f.memory.log.calls();
        assert_eq!(calls.len(), 6);
        assert!(calls.contains(&format!("trim({router})")));
        assert!(calls.contains(&format!("set_priority({router}, VeryLow)")));
        d.handle(now + Duration::from_secs(61), Event::Wake(WakeReason::Tap));
        assert!(
            f.memory
                .log
                .calls()
                .contains(&format!("set_priority({router}, Normal)"))
        );
    }

    #[test]
    fn a_game_drops_every_gpu_child_handle() {
        let (p, f) = setup(5 * GIB);
        let now = Instant::now();
        let mut d = Driver::new(
            Machine::new(ModelCfg::default(), ALL, now),
            &p,
            OWN_PID,
            line,
        );
        d.handle(now, Event::Wake(WakeReason::HotkeyDown));
        loaded(&mut d, now);
        d.handle(now, Event::GameStarted { pid: 7 });
        assert_eq!(f.processes.state().killed.len(), 3);
        assert!(d.exit_signals().is_empty());
    }

    #[test]
    fn an_exit_signal_maps_back_to_its_child_and_respawns_on_next_use() {
        let (p, f) = setup(5 * GIB);
        let now = Instant::now();
        let mut d = Driver::new(
            Machine::new(ModelCfg::default(), ALL, now),
            &p,
            OWN_PID,
            line,
        );
        d.handle(now, Event::Wake(WakeReason::HotkeyDown));
        loaded(&mut d, now);
        let srota = d.pid(Child::Srota).unwrap();
        f.processes.exit(srota);
        let (pid, rx) = d
            .exit_signals()
            .into_iter()
            .find(|(pid, _)| *pid == srota)
            .unwrap();
        assert!(rx.try_recv().is_ok());
        d.process_exited(now, pid);
        assert!(d.pid(Child::Srota).is_none());
        assert!(
            f.processes.state().killed.is_empty(),
            "it had already exited"
        );
        // An old pid of a child that is gone does nothing.
        assert_eq!(d.process_exited(now, pid), []);
        d.handle(now, Event::Wake(WakeReason::HotkeyDown));
        assert!(d.pid(Child::Srota).is_some_and(|p| p != srota));
    }
}

mod launching {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::thread;
    use std::time::{Duration, Instant};

    use cay_platform::fakes;
    use cay_platform::{Adapter, LaunchSpec, VramInfo};

    use super::super::*;
    use crate::model::{API_KEY_VAR, ServerFiles, server_line};

    const GIB: u64 = 1 << 30;

    /// What one wake launched, and how it looked from outside.
    struct Woken {
        launched: Vec<LaunchSpec>,
        /// Each child's client, as `Debug` prints it.
        clients: Vec<(Child, Option<String>)>,
        /// The `Authorization` header the router's client sent.
        auth: String,
        /// The fake's record of every call.
        calls: String,
    }

    /// A platform with a free GPU, and a driver launching real lines for every child.
    fn wake() -> Woken {
        let (p, f) = fakes::platform();
        let adapter = Adapter {
            luid: 1,
            name: "GPU".into(),
            vram: 6 * GIB,
            discrete: true,
        };
        {
            let mut g = f.gpu.state();
            g.adapters = vec![adapter.clone()];
            g.budgets.insert(
                adapter.luid,
                VramInfo {
                    budget: 5 * GIB,
                    usage: 0,
                },
            );
        }
        let line = |s: &ChildSpec| {
            let files = ServerFiles {
                exe: PathBuf::from("llama-server.exe"),
                model: PathBuf::from("m.gguf"),
                mmproj: Some(PathBuf::from("p.gguf")),
                slot_dir: Some(PathBuf::from("slots")),
                device: Some("CUDA0".into()),
                cores: 16,
            };
            if s.kind == Child::Stt {
                LaunchSpec {
                    exe: PathBuf::from("cay-stt.exe"),
                    ..LaunchSpec::default()
                }
            } else {
                server_line(s, &files).unwrap()
            }
        };
        let installed = [
            Component::Router,
            Component::SmallRouter,
            Component::Srota,
            Component::Vision,
            Component::Moonshine,
        ];
        let now = Instant::now();
        let mut d = Driver::new(
            Machine::new(ModelCfg::default(), installed, now),
            &p,
            1,
            line,
        );
        d.handle(now, Event::Wake(WakeReason::HotkeyDown));
        let clients = [Child::Router, Child::Srota, Child::Stt]
            .map(|c| (c, d.client(c).map(|cl| format!("{cl:?}"))))
            .to_vec();
        // Reach the router's client against a stand-in server on the launched port.
        let launched = f.processes.state().launched.clone();
        let port = port_of(&launched[0]);
        let server = TcpListener::bind(("127.0.0.1", port)).unwrap();
        let client = d.client(Child::Router).unwrap().clone();
        let call = thread::spawn(move || client.health(Duration::from_secs(5)));
        let (mut conn, _) = server.accept().unwrap();
        let mut auth = String::new();
        for line in BufReader::new(conn.try_clone().unwrap()).lines() {
            let line = line.unwrap();
            if line.is_empty() {
                break;
            }
            if let Some(v) = line
                .strip_prefix("authorization: ")
                .or(line.strip_prefix("Authorization: "))
            {
                auth = v.to_string();
            }
        }
        conn.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
            .unwrap();
        call.join().unwrap().unwrap();
        Woken {
            launched,
            clients,
            auth,
            calls: f.processes.log.calls().join(" "),
        }
    }

    fn port_of(l: &LaunchSpec) -> u16 {
        let i = l.args.iter().position(|a| a == "--port").unwrap();
        l.args[i + 1].to_str().unwrap().parse().unwrap()
    }

    fn key_of(l: &LaunchSpec) -> Option<String> {
        l.env
            .iter()
            .find(|(k, _)| k == API_KEY_VAR)
            .map(|(_, v)| v.to_str().unwrap().to_string())
    }

    #[test]
    fn a_launched_server_gets_a_key_its_client_presents_and_nothing_leaks_it() {
        let Woken {
            launched,
            clients,
            auth,
            calls,
        } = wake();
        assert_eq!(launched.len(), 3);
        let key = key_of(&launched[0]).unwrap();
        // 32 bytes in base64.
        assert_eq!(key.len(), 44);
        assert_eq!(auth, format!("Bearer {key}"));
        // Never on a command line, in the fake's record of `Debug`, or in a client's `Debug`.
        for l in &launched {
            assert!(!l.args.iter().any(|a| a == "--api-key"));
            if let Some(k) = key_of(l) {
                assert!(!l.args.iter().any(|a| a.to_str() == Some(k.as_str())));
                assert!(!calls.contains(&k));
                assert!(!format!("{l:?}").contains(&k));
            }
        }
        for (_, debug) in &clients {
            assert!(!debug.as_deref().unwrap_or("").contains(&key));
        }
    }

    #[test]
    fn each_server_has_its_own_key_and_port_and_the_speech_worker_neither() {
        let Woken {
            launched, clients, ..
        } = wake();
        let servers: Vec<_> = launched.iter().filter(|l| key_of(l).is_some()).collect();
        assert_eq!(servers.len(), 2);
        assert_ne!(key_of(servers[0]), key_of(servers[1]));
        assert_ne!(port_of(servers[0]), port_of(servers[1]));
        let stt = clients.iter().find(|(c, _)| *c == Child::Stt).unwrap();
        assert_eq!(stt.1, None);
        let worker = launched.iter().find(|l| key_of(l).is_none()).unwrap();
        assert!(!worker.args.iter().any(|a| a == "--port"));
    }
}
