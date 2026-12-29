//! The `Skill` trait, the context a skill runs in, and the shapes its methods return.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use cay_platform::{Platform, PlatformError};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::args::Args;
use crate::card::Fingerprint;
use crate::class::ActionClass;
use crate::ids::{ElemId, ListVersion, ProfileId, TabId, TaskId, WindowId};
use crate::lock::{HeldLocks, Lock};
use crate::manifest::Manifest;
pub use crate::memory::MemoryView;
use crate::memory::{MemoryId, MemoryRow};
use crate::text::{Redacted, UserText, redacted};

/// One skill. The executor calls `check`, then `preview`, shows the gate the manifest's class needs, then
/// calls `run` with the manifest's locks granted, then `verify`. Every method is synchronous and runs on
/// the task's worker thread.
pub trait Skill: Send + Sync {
    fn manifest(&self) -> &Manifest;
    /// Reads the world, never changes it: preconditions, sizes, warnings and the locks `run` needs.
    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError>;
    /// Reads the world, never changes it: what the island shows before the gate.
    fn preview(&self, args: &Args, ctx: &Ctx) -> Result<Preview, SkillError>;
    /// The action. Never retried by the executor when it has a side effect.
    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError>;
    /// Checks in the real world that `run` did what it said.
    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError>;
    fn undo(&self, rec: &UndoRecord, ctx: &Ctx) -> Result<(), SkillError>;
    /// Where on the screen `run` would act, in pixels, to outline it in a preview. Called after `preview`.
    fn place(&self, _: &Args, _: &Ctx) -> Option<cay_platform::Rect> {
        None
    }
}

/// What a skill may use while it runs.
pub struct Ctx<'a> {
    pub task: TaskId,
    pub platform: &'a Platform,
    pub memory: &'a dyn MemoryView,
    /// `None` when Chrome's bridge for the task's profile is not connected.
    pub ext: Option<&'a dyn ExtensionApi>,
    /// Checked between sub-steps; a cancelled skill returns [`SkillError::Cancelled`].
    pub cancel: CancelToken,
    /// The manifest's `timeout_ms` from the start of `run`.
    pub deadline: Instant,
    /// The locks the scheduler granted for this step.
    pub locks: &'a HeldLocks,
    /// Set only by the bench runner; never true in a release build.
    pub bench: bool,
    pub profile: Option<ProfileId>,
    /// The window the command was given in.
    pub target: Option<WindowId>,
    /// While `run` holds `input`, how it gives `input` up and gets it back. `None` otherwise.
    pub turns: Option<&'a dyn InputTurns>,
}

/// `input` is held for one batch of at most 40 ms, never across a read or a wait, so a step that
/// drives input gives it up between batches. `Ctx::locks` still names `input` after that, so a step
/// calls [`InputTurns::ensure`] just before every `Input` call and uses it as `type_text`'s `between`.
/// `ensure` can wait as long as the user types, so a step looks at its target after it, not before.
pub trait InputTurns {
    /// Gives `input` back, for a read or a wait.
    fn give_back(&self);
    /// Comes back holding `input`, waiting for it if it was given or taken back, with the target
    /// window still in front if the step needs that: `Denied` if it is not, `Cancelled` on a stop.
    fn ensure(&self) -> Result<(), PlatformError>;
    /// Brings the target window back in front when another came over it, once the user isn't using the PC.
    /// Only for a goal, which goes on by itself: `Denied` for any other step.
    fn bring_back(&self, _: &HeldLocks) -> Result<(), PlatformError> {
        Err(PlatformError::Denied)
    }
}

/// Requests to the Chrome extension for one profile.
pub trait ExtensionApi: Send + Sync {
    /// Titles are sent only when `want_titles` is true.
    fn tabs_list(&self, site: Option<&str>, want_titles: bool) -> Result<Vec<TabInfo>, ExtError>;
    fn tabs_open(&self, url: &str, background: bool) -> Result<TabId, ExtError>;
    fn tabs_focus(&self, tab: TabId) -> Result<(), ExtError>;
    fn tabs_close(&self, tab: TabId) -> Result<(), ExtError>;
    fn page_read(&self, tab: TabId, req: &ReadReq) -> Result<ElementList, ExtError>;
    /// Refused with `StaleVersion` if the list changed since `version`.
    fn page_act(
        &self,
        tab: TabId,
        version: ListVersion,
        actions: &[PageAction],
    ) -> Result<ListVersion, ExtError>;
    fn page_type(
        &self,
        tab: TabId,
        version: ListVersion,
        id: ElemId,
        text: &str,
        mode: TypeMode,
    ) -> Result<ListVersion, ExtError>;
    /// Whether the condition matched before the timeout, and the list version then.
    fn page_wait(
        &self,
        tab: TabId,
        until: &WaitCond,
        timeout: Duration,
    ) -> Result<(bool, ListVersion), ExtError>;
    /// Whether the check passed, and the length of its detail.
    fn page_verify(&self, tab: TabId, check: &VerifyCheck) -> Result<(bool, usize), ExtError>;
    /// Runs a site adapter's named function. Arguments and result are JSON text.
    fn adapter_run(
        &self,
        tab: TabId,
        site: &str,
        func: &str,
        args: &str,
    ) -> Result<(String, ListVersion), ExtError>;
    /// Asks the user to grant the extension access to an origin.
    fn perm_request(&self, origin: &str) -> Result<(), ExtError>;
}

/// A tab. Like the other request and reply types, its `Debug` hides page text and URLs.
#[derive(Clone, PartialEq, Eq)]
pub struct TabInfo {
    pub tab: TabId,
    pub url: String,
    pub title: Option<String>,
    pub active: bool,
}

impl fmt::Debug for TabInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TabInfo")
            .field("tab", &self.tab)
            .field("url", &Redacted)
            .field("title", &redacted(&self.title))
            .field("active", &self.active)
            .finish()
    }
}

/// How much of a page to read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ReadReq {
    pub max_elems: u32,
    pub max_tokens: u32,
}

/// A page's interactive elements at one version.
#[derive(Clone, PartialEq, Eq)]
pub struct ElementList {
    pub version: ListVersion,
    pub url: String,
    pub elems: Vec<Element>,
}

impl fmt::Debug for ElementList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ElementList")
            .field("version", &self.version)
            .field("url", &Redacted)
            .field("elems", &self.elems)
            .finish()
    }
}

/// One element; the extension lists password, one-time-code and payment fields with no name.
#[derive(Clone, PartialEq, Eq)]
pub struct Element {
    pub id: ElemId,
    pub role: String,
    pub name: String,
}

impl fmt::Debug for Element {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Element")
            .field("id", &self.id)
            .field("role", &self.role)
            .field("name", &Redacted)
            .finish()
    }
}

/// One action on an element. Never a submit or Enter: those are real input from Cay.
#[derive(Clone, PartialEq, Eq)]
pub struct PageAction {
    pub op: PageOp,
    pub id: ElemId,
    /// The option for `Select`.
    pub arg: Option<String>,
}

impl fmt::Debug for PageAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PageAction")
            .field("op", &self.op)
            .field("id", &self.id)
            .field("arg", &redacted(&self.arg))
            .finish()
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum PageOp {
    Click,
    Focus,
    Scroll,
    Select,
}

/// How `page_type` puts text into a field.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TypeMode {
    /// As if typed at the caret.
    Insert,
    /// Replaces the field's value.
    Value,
}

/// What `page_wait` waits for; every condition given must match. Its `Debug` hides all three, since a
/// selector can name a chat or a contact.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct WaitCond {
    pub selector: Option<String>,
    pub url_prefix: Option<String>,
    pub text: Option<String>,
}

impl fmt::Debug for WaitCond {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitCond")
            .field("selector", &redacted(&self.selector))
            .field("url_prefix", &redacted(&self.url_prefix))
            .field("text", &redacted(&self.text))
            .finish()
    }
}

/// One of a site adapter's verify kinds, and its argument.
#[derive(Clone, PartialEq, Eq)]
pub struct VerifyCheck {
    pub kind: String,
    pub arg: Option<String>,
}

impl fmt::Debug for VerifyCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerifyCheck")
            .field("kind", &self.kind)
            .field("arg", &redacted(&self.arg))
            .finish()
    }
}

/// Why an extension request failed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ExtError {
    /// The bridge or the extension went away; pending requests of that session fail with this.
    Disconnected,
    Timeout,
    Code(ExtErrorCode),
    /// The extension is older than this Cay supports.
    VersionMismatch {
        min_ext: String,
    },
}

/// The extension's error codes.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ExtErrorCode {
    /// The page changed since the list the request names.
    StaleVersion,
    /// The field is a password, one-time-code or payment field.
    Redacted,
    NoPermission,
    NoTab,
    UnknownType,
    AdapterMissing,
    AdapterFailed,
    TooLarge,
    CayDown,
}

/// The result of `check`.
#[derive(Clone, Debug)]
pub struct Precheck {
    pub ok: bool,
    pub warnings: Vec<UserText>,
    /// The locks `run` needs, with the manifest's templates filled in.
    pub locks: Vec<Lock>,
    pub sizes: Option<Sizes>,
    pub needs_foreground: bool,
    /// What the target looks like now, read live: for a chat its header and account (each the sha256
    /// of its text) and whether the compose box is empty. Re-verify compares it, and a send without
    /// one is refused; a skill declared as a send reports a chat.
    pub target: Option<Fingerprint>,
    /// For a `runtime` skill: the element it would act on, read live. The executor classifies it; with
    /// none the step stays `Unknown`. Any other skill leaves this `None`.
    pub looked_at: Option<LookedAt>,
}

/// What the runtime classifier reads about the element a step would act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LookedAt {
    pub element: Element,
    pub form: Option<FormInfo>,
}

/// The form an element belongs to, as far as it decides a class.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FormInfo {
    /// Acting on the element submits the form.
    pub submits: bool,
    /// The form holds a password or one-time-code field.
    pub secret_field: bool,
    /// The box a press of Enter would land in, for an Enter step, or the one a step only clicks or fills.
    pub enter_lands_in: Option<EnterBox>,
}

/// An adapter's mark on a text box: Enter in `Compose` sends, in `Search` navigates. The other two press
/// no Enter, so whatever the box is for, nothing leaves it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EnterBox {
    Compose,
    Search,
    /// The step puts the cursor in the box, or the user's own words.
    Entered,
    /// The step puts in words that are not the user's own, which are shown first.
    Drafted,
}

/// How much a step touches, for the preview and the Recycle Bin size check.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Sizes {
    pub items: u64,
    pub bytes: u64,
}

/// What the island shows before the gate.
#[derive(Clone, Debug)]
pub struct Preview {
    pub title: UserText,
    pub lines: Vec<PreviewLine>,
    /// The whole text that will leave as the user, for a send.
    pub full_text: Option<UserText>,
    pub target: Option<TargetDesc>,
    pub class: ActionClass,
}

/// One line of a preview. Its `Debug` keeps only a `Kv` label and a path's size.
#[derive(Clone, PartialEq, Eq)]
pub enum PreviewLine {
    Kv(String, String),
    /// A path and its size in bytes.
    Path(PathBuf, u64),
    Warning(String),
    Diff {
        before: String,
        after: String,
    },
}

impl fmt::Debug for PreviewLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kv(label, _) => f.debug_tuple("Kv").field(label).field(&Redacted).finish(),
            Self::Path(_, size) => f.debug_tuple("Path").field(&Redacted).field(size).finish(),
            Self::Warning(_) => f.debug_tuple("Warning").field(&Redacted).finish(),
            Self::Diff { .. } => f.debug_struct("Diff").finish_non_exhaustive(),
        }
    }
}

/// Where a send goes: "WhatsApp", "Mom ❤", "college profile". Its `Debug` keeps only the channel.
#[derive(Clone, PartialEq, Eq)]
pub struct TargetDesc {
    pub channel: String,
    pub recipient: String,
    pub account: String,
}

impl fmt::Debug for TargetDesc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TargetDesc")
            .field("channel", &self.channel)
            .field("recipient", &Redacted)
            .field("account", &Redacted)
            .finish()
    }
}

/// The result of `run`. Its `Debug` hides the output and the hint.
#[derive(Clone)]
pub struct Outcome {
    pub summary: UserText,
    /// What a later plan line may use through a `Ref` argument.
    pub output: Option<String>,
    pub undo: Option<UndoRecord>,
    /// What `verify` should look for.
    pub verify_hint: Option<String>,
}

impl fmt::Debug for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Outcome")
            .field("summary", &self.summary)
            .field("output", &redacted(&self.output))
            .field("undo", &self.undo)
            .field("verify_hint", &redacted(&self.verify_hint))
            .finish()
    }
}

/// The result of `verify`. `No` fails the step; `Unknown` is reported as done but not verified.
#[derive(Clone, Debug)]
pub enum Verified {
    Yes,
    No(UserText),
    Unknown(UserText),
}

/// Why a skill method failed. `Display` never includes the user's text; the island reads that from the
/// variant.
#[derive(Clone, Debug, Error)]
pub enum SkillError {
    #[error("precondition failed")]
    Precondition(UserText),
    #[error("cancelled")]
    Cancelled,
    #[error("timed out")]
    Timeout,
    #[error("platform: {0}")]
    Platform(PlatformError),
    #[error("extension: {0:?}")]
    Extension(ExtError),
    /// A skill's own web API answered with an error; only the status and the body's length are kept.
    #[error("api status {status} ({body_len} bytes)")]
    Api { status: u16, body_len: usize },
    #[error("verify failed")]
    Verify(UserText),
    /// More than one thing fits and only the user can say which. Nothing has been done: the command
    /// runs again from the start with their pick.
    #[error("needs a choice")]
    Choose(Box<Choice>),
}

impl SkillError {
    /// What went wrong in fixed words and numbers, for "Show details": never a sentence, which may
    /// quote a name or a path, nor anything another program sent.
    pub fn code(&self) -> String {
        match self {
            SkillError::Extension(ExtError::VersionMismatch { .. }) => {
                "extension: too old".to_string()
            }
            e => e.to_string(),
        }
    }
}

/// A question whose answer becomes one argument of the step that asked it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub question: UserText,
    /// The argument the answer fills, with [`crate::args::PICKED`] as where it came from.
    pub arg: &'static str,
    /// At most nine.
    pub options: Vec<ChoiceOption>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ChoiceOption {
    pub shown: String,
    /// The names a person may answer with.
    pub names: Vec<String>,
    /// What the argument becomes.
    pub value: String,
}

impl fmt::Debug for ChoiceOption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ChoiceOption")
    }
}

impl From<PlatformError> for SkillError {
    fn from(e: PlatformError) -> Self {
        SkillError::Platform(e)
    }
}

impl From<ExtError> for SkillError {
    fn from(e: ExtError) -> Self {
        SkillError::Extension(e)
    }
}

/// What it takes to undo a step, kept in the undo log. Its `Debug` hides paths, the stash name and the
/// topology bytes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UndoRecord {
    /// Restored from the Recycle Bin by original path and deletion time.
    RecycledItems {
        items: Vec<(PathBuf, SystemTime)>,
        size: u64,
    },
    /// Undo recycles it.
    CreatedPath(PathBuf),
    /// Several of these from one step, undone from the last.
    Many(Vec<UndoRecord>),
    /// Something kept in memory. Undo forgets it.
    Learned(MemoryId),
    /// What was forgotten. Undo keeps it again.
    Forgot(Vec<MemoryRow>),
    /// A file or folder moved or renamed.
    Moved {
        from: PathBuf,
        to: PathBuf,
    },
    /// The previous display topology, as the platform returned it.
    Topology(Vec<u8>),
    /// The previous default device for each role.
    AudioDefault {
        console: String,
        multimedia: String,
        communications: String,
    },
    Radio {
        kind: RadioKind,
        was_on: bool,
    },
    GitStash {
        repo: PathBuf,
        name: String,
    },
    /// Where windows were: each one's handle and the platform's own record of its place.
    Windows(Vec<(u64, Vec<u8>)>),
    /// Text typed into a window; Ctrl+Z that many times is offered, never run on its own.
    Typed {
        hwnd_hint: u64,
        chars: usize,
    },
    None,
}

impl fmt::Debug for UndoRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RecycledItems { items, size } => f
                .debug_struct("RecycledItems")
                .field("items", &items.len())
                .field("size", size)
                .finish(),
            Self::Many(all) => f.debug_tuple("Many").field(all).finish(),
            Self::Learned(_) => f.write_str("Learned(..)"),
            Self::Forgot(rows) => write!(f, "Forgot({} rows)", rows.len()),
            Self::Moved { .. } => f.debug_struct("Moved").finish_non_exhaustive(),
            Self::CreatedPath(_) => f.debug_tuple("CreatedPath").field(&Redacted).finish(),
            Self::Topology(_) => f.debug_tuple("Topology").field(&Redacted).finish(),
            Self::AudioDefault {
                console,
                multimedia,
                communications,
            } => f
                .debug_struct("AudioDefault")
                .field("console", console)
                .field("multimedia", multimedia)
                .field("communications", communications)
                .finish(),
            Self::Radio { kind, was_on } => f
                .debug_struct("Radio")
                .field("kind", kind)
                .field("was_on", was_on)
                .finish(),
            Self::Windows(all) => f.debug_tuple("Windows").field(&all.len()).finish(),
            Self::GitStash { .. } => f.debug_struct("GitStash").finish_non_exhaustive(),
            Self::Typed { hwnd_hint, chars } => f
                .debug_struct("Typed")
                .field("hwnd_hint", hwnd_hint)
                .field("chars", chars)
                .finish(),
            Self::None => f.write_str("None"),
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum RadioKind {
    Wifi,
    Bluetooth,
}

/// Asks a running skill to stop. Clones share one flag.
#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    stopped: Arc<AtomicBool>,
    unheard: Option<Unheard>,
}

/// What the user said about work under way that whoever does it hasn't taken in yet. Clones share one count.
/// It may be taken in before it is counted, so for a moment the count can be below 0.
#[derive(Clone, Debug, Default)]
pub struct Unheard(Arc<AtomicIsize>);

impl Unheard {
    /// The user said more. Called once the words are on their way, so whoever stops for them finds them.
    pub fn more(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }

    /// One of them was taken in.
    pub fn taken(&self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl CancelToken {
    pub fn new() -> CancelToken {
        CancelToken::default()
    }

    pub fn cancel(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    /// The same, for a wait that the user's next words end too: it counts as cancelled until they are taken in.
    pub fn or_unheard(&self, unheard: &Unheard) -> CancelToken {
        CancelToken {
            stopped: Arc::clone(&self.stopped),
            unheard: Some(unheard.clone()),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        let more = |u: &Unheard| u.0.load(Ordering::Acquire) > 0;
        self.stopped.load(Ordering::Acquire) || self.unheard.as_ref().is_some_and(more)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::args::{Arg, ArgProvenance, ArgValue};
    use crate::ids::AliasId;
    use crate::ids::ShortId;

    #[test]
    fn an_error_code_never_quotes_a_sentence_or_another_program() {
        let secret = || UserText("C:/secret plans".into());
        let choose = SkillError::Choose(Box::new(Choice {
            question: secret(),
            arg: "what",
            options: Vec::new(),
        }));
        let old = SkillError::Extension(ExtError::VersionMismatch {
            min_ext: "secret".into(),
        });
        for e in [
            SkillError::Precondition(secret()),
            SkillError::Verify(secret()),
            choose,
            old,
        ] {
            let code = e.code();
            assert!(!code.is_empty() && !code.contains("secret"), "{code}");
        }
        let denied = SkillError::Platform(PlatformError::Os(5));
        assert_eq!(denied.code(), "platform: os error 5");
    }

    #[test]
    fn a_cancel_reaches_every_clone() {
        let a = CancelToken::new();
        let b = a.clone();
        assert!(!b.is_cancelled());
        a.cancel();
        assert!(b.is_cancelled());
        assert!(!CancelToken::new().is_cancelled());
    }

    #[test]
    fn a_wait_ends_for_words_not_taken_in_yet_and_the_work_does_not() {
        let (work, unheard) = (CancelToken::new(), Unheard::default());
        let wait = work.or_unheard(&unheard);
        unheard.more();
        assert!(wait.is_cancelled() && !work.is_cancelled());
        unheard.taken();
        assert!(!wait.is_cancelled());
        // Taken in before they were counted.
        unheard.taken();
        unheard.more();
        assert!(!wait.is_cancelled());
        work.cancel();
        assert!(wait.is_cancelled());
    }

    #[test]
    fn errors_display_without_user_text() {
        let cases = [
            (
                SkillError::Precondition(UserText("Mom".into())),
                "precondition failed",
            ),
            (SkillError::Cancelled, "cancelled"),
            (SkillError::Timeout, "timed out"),
            (
                SkillError::Platform(PlatformError::Denied),
                "platform: denied",
            ),
            (
                SkillError::Extension(ExtError::Code(ExtErrorCode::StaleVersion)),
                "extension: Code(StaleVersion)",
            ),
            (
                SkillError::Api {
                    status: 404,
                    body_len: 12,
                },
                "api status 404 (12 bytes)",
            ),
            (SkillError::Verify(UserText("Mom".into())), "verify failed"),
        ];
        for (e, want) in cases {
            assert_eq!(e.to_string(), want);
            assert!(!format!("{e:?}").contains("Mom"), "{e:?}");
        }
    }

    #[test]
    fn debug_hides_what_the_user_said_read_or_saw() {
        let m = || "Mom".to_string();
        let elem = ElemId(ShortId(1));
        let shown = [
            format!(
                "{:?}",
                TargetDesc {
                    channel: "WhatsApp".into(),
                    recipient: m(),
                    account: m(),
                }
            ),
            format!("{:?}", PreviewLine::Kv("to".into(), m())),
            format!("{:?}", PreviewLine::Path(PathBuf::from("C:/Mom"), 3)),
            format!("{:?}", PreviewLine::Warning(m())),
            format!(
                "{:?}",
                PreviewLine::Diff {
                    before: m(),
                    after: m(),
                }
            ),
            format!(
                "{:?}",
                Outcome {
                    summary: UserText(m()),
                    output: Some(m()),
                    undo: Some(UndoRecord::CreatedPath("C:/Mom".into())),
                    verify_hint: Some(m()),
                }
            ),
            format!(
                "{:?}",
                UndoRecord::RecycledItems {
                    items: vec![("C:/Mom".into(), SystemTime::UNIX_EPOCH)],
                    size: 1,
                }
            ),
            format!(
                "{:?}",
                UndoRecord::GitStash {
                    repo: "C:/Mom".into(),
                    name: m(),
                }
            ),
            format!(
                "{:?}",
                TabInfo {
                    tab: TabId(1),
                    url: m(),
                    title: Some(m()),
                    active: true,
                }
            ),
            format!(
                "{:?}",
                ElementList {
                    version: ListVersion(1),
                    url: m(),
                    elems: vec![Element {
                        id: elem,
                        role: "button".into(),
                        name: m(),
                    }],
                }
            ),
            format!(
                "{:?}",
                PageAction {
                    op: PageOp::Select,
                    id: elem,
                    arg: Some(m()),
                }
            ),
            format!(
                "{:?}",
                WaitCond {
                    selector: Some(format!("span[title='{}']", m())),
                    url_prefix: Some(m()),
                    text: Some(m()),
                }
            ),
            format!(
                "{:?}",
                VerifyCheck {
                    kind: "sent".into(),
                    arg: Some(m()),
                }
            ),
        ];
        for s in shown {
            assert!(!s.contains("Mom"), "{s}");
        }
        assert_eq!(
            format!("{:?}", UndoRecord::Topology(vec![7; 4])),
            "Topology(..)"
        );
    }

    #[test]
    fn platform_and_extension_errors_convert() {
        let p: SkillError = PlatformError::NotFound.into();
        assert!(matches!(p, SkillError::Platform(PlatformError::NotFound)));
        let x: SkillError = ExtError::Timeout.into();
        assert!(matches!(x, SkillError::Extension(ExtError::Timeout)));
    }

    struct NoMemory;

    impl MemoryView for NoMemory {
        fn fact(&self, _: &str) -> Option<String> {
            None
        }
        fn aliases(&self, _: &str) -> Vec<(AliasId, String, String, bool)> {
            Vec::new()
        }
        fn place(&self, _: &str, _: Option<&str>) -> Option<String> {
            None
        }
    }

    /// A skill that sends only to a recipient the user gave, and stops when cancelled: the shape every
    /// real skill follows, here to show the trait is usable as `dyn Skill` with a `Ctx` over the fakes.
    struct Echo(Manifest);

    impl Skill for Echo {
        fn manifest(&self) -> &Manifest {
            &self.0
        }
        fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
            if !args.provenance_ok_for_send("to") {
                return Err(SkillError::Precondition(UserText("who to?".into())));
            }
            Ok(Precheck {
                looked_at: None,
                ok: true,
                warnings: Vec::new(),
                locks: ctx
                    .target
                    .map(|hwnd| Lock::Window { hwnd })
                    .into_iter()
                    .collect(),
                sizes: None,
                target: None,
                needs_foreground: false,
            })
        }
        fn preview(&self, args: &Args, _: &Ctx) -> Result<Preview, SkillError> {
            Ok(Preview {
                title: UserText(args.text("to").unwrap_or_default().into()),
                lines: Vec::new(),
                full_text: None,
                target: None,
                class: ActionClass::ExternalSend,
            })
        }
        fn run(&self, _: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
            if ctx.cancel.is_cancelled() {
                return Err(SkillError::Cancelled);
            }
            Ok(Outcome {
                summary: UserText("sent".into()),
                output: None,
                undo: None,
                verify_hint: None,
            })
        }
        fn verify(&self, _: &Outcome, _: &Ctx) -> Result<Verified, SkillError> {
            Ok(Verified::Yes)
        }
        fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
            Ok(())
        }
    }

    fn manifest() -> Manifest {
        toml::from_str(
            r#"
            id = "test.echo"
            short = "e"
            summary = "Echo"
            examples = ["echo to Mom"]
            route = "skill"
            side_effect = "external_send"
            [args]
            to = { kind = "name" }
            [verify]
            kind = "custom"
            "#,
        )
        .unwrap()
    }

    fn to(prov: ArgProvenance) -> Args {
        let arg = Arg::new(ArgValue::Text("Mom".into()), prov).unwrap();
        Args(BTreeMap::from([("to".into(), arg)]))
    }

    #[test]
    fn a_skill_runs_as_a_trait_object_over_the_fake_platform() {
        let (platform, _fakes) = cay_platform::fakes::platform();
        let locks = HeldLocks::scheduler_grant(vec![Lock::Window { hwnd: WindowId(9) }]);
        let ctx = Ctx {
            task: TaskId(1),
            platform: &platform,
            memory: &NoMemory,
            ext: None,
            cancel: CancelToken::new(),
            deadline: Instant::now() + Duration::from_secs(8),
            locks: &locks,
            bench: false,
            profile: None,
            target: Some(WindowId(9)),
            turns: None,
        };
        let skill: &dyn Skill = &Echo(manifest());
        assert_eq!(&*skill.manifest().id.0, "test.echo");

        let args = to(ArgProvenance::Alias(AliasId(1)));
        let pre = skill.check(&args, &ctx).unwrap();
        assert!(pre.locks.iter().all(|l| ctx.locks.holds(l)));
        assert_eq!(
            skill.preview(&args, &ctx).unwrap().title,
            UserText("Mom".into())
        );
        let out = skill.run(&args, &ctx).unwrap();
        assert!(matches!(skill.verify(&out, &ctx), Ok(Verified::Yes)));

        let from_page = to(ArgProvenance::Page);
        assert!(matches!(
            skill.check(&from_page, &ctx),
            Err(SkillError::Precondition(_))
        ));

        ctx.cancel.cancel();
        assert!(matches!(skill.run(&args, &ctx), Err(SkillError::Cancelled)));
    }
}
