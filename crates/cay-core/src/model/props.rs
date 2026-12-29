//! Invariants over arbitrary event sequences: no GPU child in Dormant or game mode, each state's
//! RAM cap (corrected metric) holds whenever it has settled, and the tier only steps down between
//! warmings.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::time::{Duration, Instant};

use cay_platform::fakes::{self, Fakes};
use cay_platform::{Adapter, LaunchSpec, MemInfo, VramInfo};
use cay_skill_api::ids::TaskId;
use proptest::prelude::*;

use super::*;

const CHILDREN: [Child; 5] = [
    Child::Router,
    Child::SmallRouter,
    Child::Srota,
    Child::Vision,
    Child::Stt,
];
const COMPONENTS: [Component; 5] = [
    Component::Router,
    Component::SmallRouter,
    Component::Srota,
    Component::Vision,
    Component::Moonshine,
];

fn child() -> impl Strategy<Value = Child> {
    proptest::sample::select(&CHILDREN[..])
}

fn component() -> impl Strategy<Value = Component> {
    proptest::sample::select(&COMPONENTS[..])
}

/// Every event but the two readings, which the driver answers itself.
fn platform_event() -> impl Strategy<Value = Event> {
    let wake = proptest::sample::select(
        &[
            WakeReason::HotkeyDown,
            WakeReason::Tap,
            WakeReason::SavedCardModelStep,
            WakeReason::TriggerModelStep,
        ][..],
    );
    let reset = proptest::sample::select(
        &[
            ResetWhy::Suspend,
            ResetWhy::EndSession,
            ResetWhy::DriverReset,
        ][..],
    );
    prop_oneof![
        3 => wake.prop_map(Event::Wake),
        3 => Just(Event::CommandDone),
        1 => any::<bool>().prop_map(|pending| Event::Cards { pending }),
        4 => Just(Event::Tick),
        1 => (1u32..3).prop_map(|pid| Event::GameStarted { pid }),
        1 => (1u32..3).prop_map(|pid| Event::GameEnded { pid }),
        8 => (child(), proptest::bool::weighted(0.9))
            .prop_map(|(child, full_offload)| Event::LoadFinished { child, full_offload }),
        1 => child().prop_map(Event::LoadFailed),
        1 => child().prop_map(Event::LoadStuck),
        1 => child().prop_map(Event::Spill),
        1 => child().prop_map(Event::ChildExited),
        1 => child().prop_map(Event::ChildHung),
        1 => (component(), any::<bool>())
            .prop_map(|(component, installed)| Event::Installed { component, installed }),
        1 => (0u32..2).prop_map(|t| Event::VisionRequested(TaskId(t))),
        1 => (0u32..2).prop_map(|t| Event::VisionFinished(TaskId(t))),
        1 => reset.prop_map(Event::Reset),
    ]
}

fn reading() -> impl Strategy<Value = Option<VramReading>> {
    proptest::option::weighted(
        0.8,
        (0u32..7000, 0u32..7000).prop_map(|(budget_mib, usage_mib)| VramReading {
            budget_mib,
            usage_mib,
        }),
    )
}

fn event() -> impl Strategy<Value = Event> {
    prop_oneof![
        10 => platform_event(),
        2 => reading().prop_map(Event::Vram),
        2 => (1000u32..2600).prop_map(|commit_mib| Event::Memory { commit_mib }),
    ]
}

/// Seconds to wait before each event, mostly short, sometimes past every timer.
fn wait() -> impl Strategy<Value = u64> {
    prop_oneof![4 => 0u64..5, 2 => 25u64..70, 1 => 280u64..400, 1 => 1700u64..1900]
}

fn installed() -> impl Strategy<Value = Vec<Component>> {
    proptest::sample::subsequence(&COMPONENTS[..], 0..=COMPONENTS.len())
}

fn cfg() -> impl Strategy<Value = ModelCfg> {
    (any::<bool>(), 300u32..2600, 300u32..2600, 300u32..2600).prop_map(
        |(srota_on_cpu, active, game_mode, vision)| ModelCfg {
            srota_on_cpu,
            caps: RamCaps {
                active,
                game_mode,
                vision,
            },
            ..ModelCfg::default()
        },
    )
}

/// Checks the machine's own invariants after an event, given that event's commands.
fn check_machine(m: &Machine, out: &[Command], live: &mut BTreeSet<Child>) {
    // The commands alone tell a driver which children run.
    for c in out {
        match c {
            Command::Spawn(s) => assert!(live.insert(s.kind), "{:?} spawned twice", s.kind),
            Command::Kill(k) => {
                live.remove(k);
            }
            _ => {}
        }
    }
    let kinds: BTreeSet<Child> = m.children().map(|s| s.kind).collect();
    assert_eq!(*live, kinds);

    match m.state() {
        Lifecycle::Dormant => {
            assert_eq!(m.children().count(), 0, "a child alive in Dormant");
            assert!(!m.needs_tick(), "a timer while Dormant");
        }
        Lifecycle::GameMode { .. } => {
            assert!(
                m.children().all(|s| s.on == Placement::Cpu),
                "a GPU child alive in game mode"
            );
            let gpu_spawn = out
                .iter()
                .any(|c| matches!(c, Command::Spawn(s) if s.on == Placement::Gpu));
            assert!(!gpu_spawn, "a GPU child spawned on the way to game mode");
        }
        Lifecycle::Vision { prev, .. } => assert_eq!(prev, Tier::Gpu1),
        _ => {}
    }
    let vision_child = m.children().any(|s| s.kind == Child::Vision);
    assert_eq!(
        vision_child,
        matches!(m.state(), Lifecycle::Vision { .. }),
        "the vision child exists only in Vision"
    );
}

/// The tier only steps down until the next Dormant or game mode.
fn check_tier(m: &Machine, last: &mut Option<Tier>) {
    match m.state().tier() {
        None => *last = None,
        Some(t) => {
            if let Some(prev) = *last {
                assert!(t <= prev, "the tier rose from {prev:?} to {t:?}");
            }
            *last = Some(t);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn machine_invariants_hold_for_any_event_sequence(
        cfg in cfg(),
        installed in installed(),
        steps in proptest::collection::vec((wait(), event()), 0..80),
    ) {
        let mut now = Instant::now();
        let mut m = Machine::new(cfg, installed, now);
        let mut live = BTreeSet::new();
        let mut tier = None;
        for (secs, e) in steps {
            now += Duration::from_secs(secs);
            let out = m.handle(now, e);
            check_machine(&m, &out, &mut live);
            check_tier(&m, &mut tier);
        }
    }
}

// The cap, through the driver and the fakes.

const OWN_PID: u32 = 900;
const MIB: u64 = 1 << 20;

/// What Windows would report for one kind of child: its host-side commit, and the VRAM it also
/// charges to its commit when it runs on the GPU.
type Footprint = HashMap<(Child, Placement, bool), (u64, u64)>;

fn footprint() -> impl Strategy<Value = Footprint> {
    let kinds = [
        (Child::Router, Placement::Gpu, false),
        (Child::SmallRouter, Placement::Gpu, false),
        (Child::SmallRouter, Placement::Cpu, false),
        (Child::Srota, Placement::Gpu, false),
        (Child::Srota, Placement::Cpu, false),
        (Child::Vision, Placement::Gpu, false),
        (Child::Stt, Placement::Cpu, false),
        (Child::Stt, Placement::Cpu, true),
    ];
    proptest::collection::vec((50u64..2100, 900u64..2600), kinds.len()).prop_map(move |v| {
        kinds
            .iter()
            .zip(v)
            .map(|(&k, (host, vram))| (k, (host, if k.1 == Placement::Gpu { vram } else { 0 })))
            .collect()
    })
}

fn gpu_platform(budget_mib: u64, usage_mib: u64) -> (cay_platform::Platform, Fakes) {
    let (p, f) = fakes::platform();
    f.gpu.state().adapters = vec![Adapter {
        luid: 2,
        name: "GPU".into(),
        vram: 6 << 30,
        discrete: true,
    }];
    f.gpu.state().budgets.insert(
        2,
        VramInfo {
            budget: budget_mib * MIB,
            usage: usage_mib.min(budget_mib) * MIB,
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

/// Scripts the memory of every child launched since the last call; returns the corrected sum.
fn script(d: &Driver<'_>, f: &Fakes, fp: &Footprint) -> u64 {
    let mut host_total = 80;
    for spec in d.machine().children() {
        let Some(pid) = d.pid(spec.kind) else {
            continue;
        };
        let (host, vram) = fp[&(spec.kind, spec.on, spec.english_only)];
        f.processes.state().memory.insert(
            pid,
            MemInfo {
                private_commit: (host + vram) * MIB,
                working_set: 0,
                gpu_dedicated: vram * MIB,
                gpu_shared: 0,
            },
        );
        host_total += host;
    }
    host_total
}

fn settled(m: &Machine) -> bool {
    !m.loading()
        && matches!(
            m.state(),
            Lifecycle::Active { .. }
                | Lifecycle::Trim { .. }
                | Lifecycle::Vision { .. }
                | Lifecycle::GameMode {
                    pair: PairState::Loaded
                }
        )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn no_settled_state_is_over_the_cap(
        cfg in cfg(),
        installed in installed(),
        fp in footprint(),
        budget in 2000u64..7000,
        usage in 0u64..3000,
        steps in proptest::collection::vec((wait(), platform_event()), 0..80),
    ) {
        let caps = cfg.caps;
        let (p, f) = gpu_platform(budget, usage);
        let mut now = Instant::now();
        let line = |s: &ChildSpec| LaunchSpec {
            args: vec![OsString::from(format!("{:?}", s.kind))],
            ..LaunchSpec::default()
        };
        let mut d = Driver::new(Machine::new(cfg, installed, now), &p, OWN_PID, line);
        let mut tier = None;
        for (secs, e) in steps {
            now += Duration::from_secs(secs);
            d.handle(now, e);
            let host = script(&d, &f, &fp);
            if settled(d.machine()) {
                let state = d.machine().state();
                let cap = u64::from(caps.of(state));
                prop_assert!(host <= cap, "{host} MiB over {cap} in {state:?}");
            }
            // The driver holds a handle for exactly the children the machine runs.
            let running = d.machine().children().filter(|s| d.pid(s.kind).is_some()).count();
            prop_assert_eq!(running, d.machine().children().count());
            prop_assert_eq!(d.exit_signals().len(), running);
            check_tier(d.machine(), &mut tier);
            if matches!(d.machine().state(), Lifecycle::Dormant | Lifecycle::GameMode { .. }) {
                prop_assert!(d.machine().children().all(|s| s.on == Placement::Cpu));
            }
        }
    }
}
