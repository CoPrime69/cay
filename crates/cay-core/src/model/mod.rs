//! The ModelManager's lifecycle: which model children run, on which tier, and when they load,
//! trim, unload and step down (docs/architecture.md, "Model lifecycle").
//!
//! [`Machine`] is the state machine. It takes [`Event`]s and returns [`Command`]s and does no I/O,
//! so every transition is tested without a process. [`Driver`] runs its commands against the
//! platform's `Processes`, `Gpu` and `Memory` and feeds the readings back as events.

mod driver;
mod flags;
mod machine;
#[cfg(test)]
mod props;
#[cfg(test)]
mod tests;

pub use driver::Driver;
pub use flags::{API_KEY_VAR, ServerFiles, flags_for, server_line};
pub use machine::Machine;

use std::time::Duration;

use cay_platform::ProcPriority;
use cay_skill_api::ids::TaskId;

/// Which router and speech model run where. Ordered lowest first, so a step down makes it smaller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tier {
    /// The small router on the CPU ("GPU busy: slower mode"; every PC without a usable GPU).
    Cpu,
    /// The small router and Srota on the GPU ("GPU busy").
    Gpu2,
    /// The router and Srota on the GPU, the baseline.
    Gpu1,
}

/// The game-mode pair (the small router on the CPU and English-only speech).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairState {
    Unloaded,
    Loading,
    Loaded,
}

/// The ModelManager's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    /// No model children; no timer runs.
    Dormant,
    /// The tier's children are loading.
    Warming {
        tier: Tier,
    },
    Active {
        tier: Tier,
    },
    /// Idle: the children's working sets are trimmed; nothing is unloaded.
    Trim {
        tier: Tier,
    },
    /// A game runs: no GPU child exists.
    GameMode {
        pair: PairState,
    },
    /// The vision model stands in for the router; only from [`Tier::Gpu1`].
    Vision {
        task: TaskId,
        prev: Tier,
    },
}

impl Lifecycle {
    /// The tier of a state that has one.
    pub fn tier(&self) -> Option<Tier> {
        match *self {
            Self::Warming { tier } | Self::Active { tier } | Self::Trim { tier } => Some(tier),
            Self::Vision { prev, .. } => Some(prev),
            Self::Dormant | Self::GameMode { .. } => None,
        }
    }
}

/// A model child process. Moonshine runs inside `cay-stt`, so it is an [`Child::Stt`] spawned
/// with [`ChildSpec::english_only`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Child {
    /// Qwen3-1.7B.
    Router,
    /// Qwen3-0.6B, on the GPU in tier 2, on the CPU in CPU mode and game mode.
    SmallRouter,
    /// Hinglish speech recognition.
    Srota,
    /// Qwen3-VL-2B.
    Vision,
    /// The speech worker: voice activity, turn detection and, when English-only, Moonshine.
    Stt,
}

/// A downloadable model. Each is optional on the user's PC; a missing one is skipped and said so.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Component {
    Router,
    SmallRouter,
    Srota,
    Vision,
    Moonshine,
}

/// Where a child runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Placement {
    Gpu,
    Cpu,
}

/// What to start; the driver turns it into a launch line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildSpec {
    pub kind: Child,
    pub on: Placement,
    /// Only for [`Child::Stt`]: load Moonshine (English only) instead of leaving speech to Srota.
    pub english_only: bool,
    pub priority: ProcPriority,
}

impl ChildSpec {
    /// The component this child loads; `None` for `cay-stt` without Moonshine.
    pub fn component(&self) -> Option<Component> {
        match self.kind {
            Child::Router => Some(Component::Router),
            Child::SmallRouter => Some(Component::SmallRouter),
            Child::Srota => Some(Component::Srota),
            Child::Vision => Some(Component::Vision),
            Child::Stt => self.english_only.then_some(Component::Moonshine),
        }
    }
}

/// Why the models are needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeReason {
    HotkeyDown,
    Tap,
    SavedCardModelStep,
    TriggerModelStep,
}

/// The discrete adapter's VRAM budget and use, in MiB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VramReading {
    pub budget_mib: u32,
    pub usage_mib: u32,
}

/// Why the machine drops every child at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetWhy {
    Suspend,
    EndSession,
    /// The GPU driver reset or was updated, which ends every GPU context.
    DriverReset,
}

/// An input to the machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A command or model step starts; the models load if they are not up.
    Wake(WakeReason),
    /// A command or model step ended.
    CommandDone,
    /// Whether any card waits for the user.
    Cards {
        pending: bool,
    },
    /// The coordinator's 1 s timer, sent only while [`Machine::needs_tick`].
    Tick,
    GameStarted {
        pid: u32,
    },
    GameEnded {
        pid: u32,
    },
    /// A child answers its health check; `full_offload` is false when a GPU child left a layer on
    /// the CPU.
    LoadFinished {
        child: Child,
        full_offload: bool,
    },
    /// A child failed to start or load.
    LoadFailed(Child),
    /// A child was given up on while it loaded.
    LoadStuck(Child),
    /// A GPU child spilled into shared GPU memory.
    Spill(Child),
    /// A child's process ended.
    ChildExited(Child),
    /// A child missed a request deadline and its health probes.
    ChildHung(Child),
    /// The answer to [`Command::ReadVram`]; `None` when there is no discrete adapter.
    Vram(Option<VramReading>),
    /// The answer to [`Command::CheckMemory`]: the private commit of Cay's processes minus their
    /// GPU memory, in MiB.
    Memory {
        commit_mib: u32,
    },
    /// A component was downloaded, or removed or found corrupt.
    Installed {
        component: Component,
        installed: bool,
    },
    /// A vision step asks for the vision model.
    VisionRequested(TaskId),
    /// The vision task ended or was stopped.
    VisionFinished(TaskId),
    Reset(ResetWhy),
}

/// A status line for the island.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    /// "GPU busy": tier 2.
    GpuBusy,
    /// "GPU busy: slower mode": CPU mode on a PC with a usable GPU.
    SlowerMode,
    /// "graphics card trouble": a model could not start on it.
    CardFailed,
    /// "memory limit: slower mode": the RAM cap stepped down.
    MemoryLimit,
    /// The component is not installed, so what needs it does not run.
    NotInstalled(Component),
}

/// Why the state changed, for the state history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Wake(WakeReason),
    Loaded,
    Idle60s,
    IdleDormant,
    PairIdle,
    GameStarted,
    GameEnded,
    VisionIn,
    VisionOut,
    CapCheck,
    LoadFailed,
    LoadStuck,
    PartialOffload,
    Spill,
    NotInstalled,
    ChildrenGone,
    Reset(ResetWhy),
}

/// An output of the machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Read the discrete adapter's budget and answer with [`Event::Vram`].
    ReadVram,
    /// Sum the corrected commit and answer with [`Event::Memory`].
    CheckMemory,
    Spawn(ChildSpec),
    /// End the child; also sent for a child that already exited, to drop its handle.
    Kill(Child),
    /// Trim every child's working set and lower its memory priority.
    Trim,
    /// Restore every child's memory priority.
    Untrim,
    Show(Line),
    Changed {
        from: Lifecycle,
        to: Lifecycle,
        reason: Reason,
    },
    /// The vision model cannot run now; the task goes on without it.
    VisionRefused(TaskId),
}

/// Each GPU child's VRAM, in MiB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VramNeeds {
    pub router: u32,
    pub small_router: u32,
    pub srota: u32,
    pub vision: u32,
}

/// The RAM cap in each state, in MiB. Warming and Trim hold Active's children, so they share its
/// value: a lower cap on either alone would never be checked again when they become Active.
/// Dormant has no children and no check (its own much lower bar is a bench gate), so it reads
/// Active's value too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RamCaps {
    pub active: u32,
    pub game_mode: u32,
    pub vision: u32,
}

impl RamCaps {
    /// The same cap in every state.
    pub const fn all(mib: u32) -> Self {
        Self {
            active: mib,
            game_mode: mib,
            vision: mib,
        }
    }

    /// The cap that holds in `life`.
    pub fn of(&self, life: Lifecycle) -> u32 {
        match life {
            Lifecycle::Dormant
            | Lifecycle::Warming { .. }
            | Lifecycle::Active { .. }
            | Lifecycle::Trim { .. } => self.active,
            Lifecycle::GameMode { .. } => self.game_mode,
            Lifecycle::Vision { .. } => self.vision,
        }
    }
}

/// The machine's settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelCfg {
    pub vram: VramNeeds,
    /// VRAM kept free beside the children, in MiB.
    pub margin_mib: u32,
    /// The RAM cap for Cay and its models, per state.
    pub caps: RamCaps,
    pub dormant_after: Duration,
    /// Whether Srota may run on the CPU on a PC without a usable GPU; otherwise speech there is
    /// English-only. On by default, since Hinglish is the default; the user can turn it off.
    pub srota_on_cpu: bool,
}

impl Default for ModelCfg {
    fn default() -> Self {
        Self {
            vram: VramNeeds {
                // Measured on CUDA after use, CUDA context included.
                router: 1579,
                // (est.)
                small_router: 1526,
                // Measured on CUDA after use, CUDA context included.
                srota: 1781,
                // With its projector and an image encode (est.).
                vision: 2957,
            },
            margin_mib: 512,
            caps: RamCaps::all(2048),
            dormant_after: Duration::from_secs(5 * 60),
            srota_on_cpu: true,
        }
    }
}
