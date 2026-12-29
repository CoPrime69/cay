//! Skill manifests: the TOML schema docs/skills.md describes, its validation, and the loader that reads
//! `skills/` into a [`ManifestSet`].

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, Visitor};
use thiserror::Error;

use crate::ids::{ShortId, SkillId};

pub type ArgName = Arc<str>;

/// The alias tables an argument may `snap` to.
pub const ALIAS_KINDS: &[&str] = &[
    "whatsapp_chat",
    "instagram_thread",
    "email",
    "phone",
    "steam_account",
    "audio_device",
    "folder",
    "app",
    "notion_page",
];

fn yes() -> bool {
    true
}

fn default_timeout_ms() -> u32 {
    8000
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub id: SkillId,
    pub short: char,
    pub summary: String,
    pub examples: Vec<String>,
    #[serde(default)]
    pub phrases: Vec<String>,
    #[serde(default)]
    pub patterns: Vec<String>,
    /// `false` for a skill only the rules reach: the model router was never trained on it, so its
    /// `short` names nothing and need not be its own.
    #[serde(default = "yes")]
    pub taught: bool,
    pub route: Route,
    pub site: Option<String>,
    /// Declared by plain skills; never by a composite, whose class is computed from its steps.
    pub side_effect: Option<SideEffect>,
    #[serde(default)]
    pub undo: UndoKind,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u32,
    #[serde(default)]
    pub locks: Vec<LockTemplate>,
    /// Plain skills: `run()` needs the foreground (the typing rule applies).
    #[serde(default)]
    pub needs_foreground: bool,
    /// `run()` only opens something or brings it forward, and presses nothing: the user's own typing doesn't
    /// hold it up when they just asked for it, and it is never given `input` to press with.
    #[serde(default)]
    pub only_opens: bool,
    /// Composites only: the steps that need the foreground.
    #[serde(default)]
    pub foreground: Vec<SkillId>,
    #[serde(default)]
    pub trigger_ok: bool,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub drafts: bool,
    /// `None` means the default: true for read and local_write, false otherwise.
    pub chainable: Option<bool>,
    /// In manifest order, which is the order the route line carries them in.
    #[serde(default, deserialize_with = "ordered_args")]
    pub args: Vec<(ArgName, ArgSpec)>,
    /// Required for plain skills; a composite's steps verify themselves.
    pub verify: Option<VerifySpec>,
    #[serde(default)]
    pub steps: Vec<CompositeStep>,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    Skill,
    Extension,
    Uia,
    Vision,
    Composite,
}

/// Ordered from least to most supervised; a composite takes the highest of its steps.
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SideEffect {
    Read,
    LocalWrite,
    Destructive,
    ExternalSend,
    Public,
    /// Generic clicks and keystrokes: no fixed class; the runtime classifier decides per action. Treated as
    /// possibly a send, so never chainable, never trigger_ok and never a composite step.
    Runtime,
    Purchase,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UndoKind {
    #[default]
    None,
    Log,
    Custom,
}

/// A lock a step takes; `{…}` parts are filled by `check()`.
#[derive(Clone, PartialEq, Eq, Debug, Deserialize)]
#[serde(try_from = "String")]
pub enum LockTemplate {
    Input,
    Console,
    Model,
    Tab { profile: String, tab: String },
    Window { hwnd: String },
}

impl TryFrom<String> for LockTemplate {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        let part = |p: &str| (!p.is_empty()).then(|| p.to_string());
        let lock = match s.as_str() {
            "input" => Some(LockTemplate::Input),
            "console" => Some(LockTemplate::Console),
            "model" => Some(LockTemplate::Model),
            _ => match s.split_once(':') {
                Some(("tab", rest)) => rest.split_once('/').and_then(|(p, t)| {
                    Some(LockTemplate::Tab {
                        profile: part(p)?,
                        tab: part(t)?,
                    })
                }),
                Some(("window", h)) => part(h).map(|hwnd| LockTemplate::Window { hwnd }),
                _ => None,
            },
        };
        lock.ok_or_else(|| {
            format!("lock {s:?} is not input, console, model, tab:<profile>/<tab> or window:<hwnd>")
        })
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArgSpec {
    pub kind: ArgKind,
    #[serde(default)]
    pub description: String,
    pub snap: Option<String>,
    pub values: Option<Vec<String>>,
    #[serde(default)]
    pub optional: bool,
    pub min: Option<i64>,
    pub max: Option<i64>,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArgKind {
    Span,
    Name,
    Enum,
    Elem,
    Int,
    Dur,
    Ref,
    Flag,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifySpec {
    pub kind: VerifyKind,
    pub arg: Option<ArgName>,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyKind {
    DomContains,
    DomAttr,
    PathExists,
    PathGone,
    ProcessRunning,
    ApiReturns,
    Topology,
    DeviceDefault,
    Custom,
}

/// One step of a composite. Values are `$arg` (the composite's own argument), `$n` or `$n.field` (the output of
/// earlier step `n`, counted from 0), `alias:<name>`, or a literal.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompositeStep {
    pub skill: SkillId,
    #[serde(default)]
    pub args: BTreeMap<ArgName, String>,
}

fn ordered_args<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(ArgName, ArgSpec)>, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Vec<(ArgName, ArgSpec)>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a table of argument specs")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(entry) = map.next_entry()? {
                out.push(entry);
            }
            Ok(out)
        }
    }
    d.deserialize_map(V)
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ManifestError {
    #[error("{path}: {msg}")]
    Read { path: PathBuf, msg: String },
    #[error("{path}: {msg}")]
    Parse { path: PathBuf, msg: String },
    #[error("{path}: the file must be named after its id, {id}.toml")]
    FileName { path: PathBuf, id: String },
    #[error("{0}: an id is dot-separated parts of a-z, 0-9 and _, each starting with a letter")]
    BadId(String),
    #[error("{id}: short {short:?} is not in the 62-symbol alphabet")]
    BadShort { id: String, short: char },
    #[error("{0}: two manifests have this id")]
    DuplicateId(String),
    #[error("{id}: short {short:?} is already {other}'s")]
    DuplicateShort {
        id: String,
        short: char,
        other: String,
    },
    #[error("{0}: the summary is empty")]
    EmptySummary(String),
    #[error("{0}: a skill needs at least one example")]
    NoExamples(String),
    #[error("{0}: timeout_ms must be above 0")]
    ZeroTimeout(String),
    #[error("{0}: site is required for route = \"extension\" and allowed only there")]
    SiteMismatch(String),
    #[error("{0}: a plain skill must declare side_effect")]
    SideEffectMissing(String),
    #[error("{0}: a composite's side_effect is computed from its steps, never declared")]
    SideEffectDeclared(String),
    #[error("{0}: no purchase skill ships; purchase exists only for the classifier")]
    PurchaseShips(String),
    #[error("{0}: trigger_ok = true is allowed only with read or local_write")]
    TriggerNotAllowed(String),
    #[error(
        "{0}: a send, or a runtime-classified action that may be one, is always the last plan line, so it cannot be chainable"
    )]
    ChainableSend(String),
    #[error("{0}: drafts = true needs a span argument named text")]
    DraftsWithoutText(String),
    #[error(
        "{0}: drafts = true is allowed only with external_send, so Cay's text waits for \"send it\""
    )]
    DraftsNotSend(String),
    #[error("{0}: phrases are for skills with no required arguments")]
    PhrasesWithRequiredArgs(String),
    #[error("{id}: {field} has a blank entry")]
    BlankEntry { id: String, field: &'static str },
    #[error("{id}: pattern slot {{{slot}}} is not an argument")]
    PatternSlotUnknown { id: String, slot: String },
    #[error("{id}: pattern {pattern:?} leaves out required argument {arg}")]
    PatternArgMissing {
        id: String,
        pattern: String,
        arg: String,
    },
    #[error("{id}: pattern {pattern:?} has slot {slot} twice")]
    PatternSlotRepeated {
        id: String,
        pattern: String,
        slot: String,
    },
    #[error("{id}: pattern {pattern:?} has slot {slot}, whose kind the rules router cannot fill")]
    PatternSlotKind {
        id: String,
        pattern: String,
        slot: String,
    },
    #[error("{id}: pattern {pattern:?} has a brace that opens or closes no slot")]
    PatternBrace { id: String, pattern: String },
    #[error("{id}: argument name {arg:?} is not a-z, 0-9 and _ starting with a letter")]
    BadArgName { id: String, arg: String },
    #[error("{id}: enum argument {arg} needs a non-empty values list")]
    EnumWithoutValues { id: String, arg: String },
    #[error(
        "{id}: enum argument {arg} has value {value:?}, which is empty or holds |, a newline or a final >"
    )]
    BadEnumValue {
        id: String,
        arg: String,
        value: String,
    },
    #[error("{id}: argument {arg} has values but is not an enum")]
    ValuesOnNonEnum { id: String, arg: String },
    #[error("{id}: int argument {arg} has min above max")]
    IntBounds { id: String, arg: String },
    #[error("{id}: argument {arg} has min or max but is not an int")]
    BoundsOnNonInt { id: String, arg: String },
    #[error("{id}: argument {arg} has snap but is not a name")]
    SnapOnNonName { id: String, arg: String },
    #[error("{id}: argument {arg} snaps to {snap:?}, which is not an alias table")]
    UnknownSnap {
        id: String,
        arg: String,
        snap: String,
    },
    #[error("{0}: a plain skill must have a [verify] table")]
    VerifyMissing(String),
    #[error("{0}: a composite's steps verify themselves, so it has no [verify] table")]
    VerifyOnComposite(String),
    #[error("{id}: verify.arg {arg} is not an argument")]
    VerifyArgUnknown { id: String, arg: String },
    #[error("{0}: steps are only for route = \"composite\"")]
    StepsOnPlainSkill(String),
    #[error("{0}: a composite needs at least one step")]
    NoSteps(String),
    #[error("{0}: foreground is only for composites; plain skills use needs_foreground")]
    ForegroundOnPlainSkill(String),
    #[error(
        "{0}: needs_foreground = true needs the input lock, which guards the foreground window"
    )]
    ForegroundWithoutInput(String),
    #[error("{0}: only_opens is for a plain skill that reads and needs the foreground")]
    OpensMore(String),
    #[error(
        "{0}: the model lock cannot come with another lock; a step holds no other lock while its model call runs"
    )]
    ModelWithOtherLocks(String),
    #[error(
        "{0}: a composite lists its foreground steps in foreground instead of needs_foreground"
    )]
    NeedsForegroundOnComposite(String),
    #[error(
        "{id}: step {step}: {value:?} is not $arg, $n, $n.field, alias:<name> or a non-empty literal"
    )]
    BadStepValue {
        id: String,
        step: usize,
        value: String,
    },
    #[error("{id}: step {step}: {value:?} must refer to an earlier step")]
    RefNotEarlier {
        id: String,
        step: usize,
        value: String,
    },
    #[error("{id}: step {step}: {value:?} is not one of the composite's arguments")]
    UnknownArgRef {
        id: String,
        step: usize,
        value: String,
    },
    #[error("{id}: step {step} runs {skill}, which does not exist")]
    UnknownStepSkill {
        id: String,
        step: usize,
        skill: String,
    },
    #[error("{id}: step {step} runs {skill}, which is itself a composite")]
    NestedComposite {
        id: String,
        step: usize,
        skill: String,
    },
    #[error(
        "{id}: step {step} runs {skill}, whose class is decided at runtime, so the composite's cannot be"
    )]
    RuntimeStep {
        id: String,
        step: usize,
        skill: String,
    },
    #[error("{id}: step {step} gives {skill} an argument {arg} it does not have")]
    StepArgUnknown {
        id: String,
        step: usize,
        skill: String,
        arg: String,
    },
    #[error(
        "{id}: step {step} gives {skill}'s enum argument {arg} {value:?}, which is not one of its values"
    )]
    StepEnumValue {
        id: String,
        step: usize,
        skill: String,
        arg: String,
        value: String,
    },
    #[error("{id}: step {step} does not give {skill} its required argument {arg}")]
    StepArgMissing {
        id: String,
        step: usize,
        skill: String,
        arg: String,
    },
    #[error("{id}: foreground lists {skill}, which is not one of its steps")]
    ForegroundNotStep { id: String, skill: String },
    #[error("{id}: step {skill} needs the foreground but is not listed in foreground")]
    ForegroundMissing { id: String, skill: String },
}

impl SkillId {
    /// Dot-separated parts of a-z, 0-9 and `_`, each starting with a letter.
    pub fn is_well_formed(&self) -> bool {
        self.0.split('.').all(is_ident)
    }
}

impl Manifest {
    /// One manifest from its TOML text, validated. A built-in skill loads its own file with this.
    pub fn from_toml(text: &str) -> Result<Manifest, ManifestError> {
        let m: Manifest = toml::from_str(text).map_err(|e| ManifestError::Parse {
            path: PathBuf::new(),
            msg: e.to_string(),
        })?;
        m.validate()?;
        Ok(m)
    }

    pub fn is_composite(&self) -> bool {
        self.route == Route::Composite
    }

    pub fn arg(&self, name: &str) -> Option<&ArgSpec> {
        self.args.iter().find(|(n, _)| &**n == name).map(|(_, a)| a)
    }

    /// The rules that need only this manifest. [`ManifestSet::new`] checks the ones that need the others.
    pub fn validate(&self) -> Result<(), ManifestError> {
        use ManifestError as E;
        let id = || self.id.0.to_string();
        if !self.id.is_well_formed() {
            return Err(E::BadId(id()));
        }
        if ShortId::parse(self.short).is_none() {
            return Err(E::BadShort {
                id: id(),
                short: self.short,
            });
        }
        if self.summary.trim().is_empty() {
            return Err(E::EmptySummary(id()));
        }
        if self.examples.is_empty() {
            return Err(E::NoExamples(id()));
        }
        for (field, list) in [
            ("examples", &self.examples),
            ("phrases", &self.phrases),
            ("patterns", &self.patterns),
        ] {
            if list.iter().any(|s| s.trim().is_empty()) {
                return Err(E::BlankEntry { id: id(), field });
            }
        }
        if self.timeout_ms == 0 {
            return Err(E::ZeroTimeout(id()));
        }
        if self.locks.contains(&LockTemplate::Model) && self.locks.len() > 1 {
            return Err(E::ModelWithOtherLocks(id()));
        }
        if self.site.is_some() != (self.route == Route::Extension) {
            return Err(E::SiteMismatch(id()));
        }
        for (name, spec) in &self.args {
            self.validate_arg(name, spec)?;
        }
        if self.drafts && self.arg("text").is_none_or(|a| a.kind != ArgKind::Span) {
            return Err(E::DraftsWithoutText(id()));
        }
        if !self.phrases.is_empty() && self.args.iter().any(|(_, a)| !a.optional) {
            return Err(E::PhrasesWithRequiredArgs(id()));
        }
        for p in &self.patterns {
            self.validate_pattern(p)?;
        }
        if let Some(arg) = self.verify.as_ref().and_then(|v| v.arg.as_ref())
            && self.arg(arg).is_none()
        {
            return Err(E::VerifyArgUnknown {
                id: id(),
                arg: arg.to_string(),
            });
        }
        if self.is_composite() {
            self.validate_composite()
        } else {
            self.validate_plain()
        }
    }

    fn validate_arg(&self, name: &str, a: &ArgSpec) -> Result<(), ManifestError> {
        use ManifestError as E;
        let (id, arg) = (self.id.0.to_string(), name.to_string());
        if !is_ident(name) {
            return Err(E::BadArgName { id, arg });
        }
        match a.kind {
            ArgKind::Enum if a.values.as_ref().is_none_or(Vec::is_empty) => {
                return Err(E::EnumWithoutValues { id, arg });
            }
            ArgKind::Enum => {
                // A route line splits at `|` and newlines, and a final `>` asks for a draft.
                let bad =
                    |v: &&String| v.is_empty() || v.contains(['|', '\n', '\r']) || v.ends_with('>');
                if let Some(value) = a.values.iter().flatten().find(bad) {
                    return Err(E::BadEnumValue {
                        id,
                        arg,
                        value: value.clone(),
                    });
                }
            }
            _ if a.values.is_some() => return Err(E::ValuesOnNonEnum { id, arg }),
            _ => {}
        }
        match (a.kind, a.min, a.max) {
            (ArgKind::Int, Some(min), Some(max)) if min > max => {
                return Err(E::IntBounds { id, arg });
            }
            (ArgKind::Int, ..) | (_, None, None) => {}
            _ => return Err(E::BoundsOnNonInt { id, arg }),
        }
        if let Some(snap) = &a.snap {
            if a.kind != ArgKind::Name {
                return Err(E::SnapOnNonName { id, arg });
            }
            if !ALIAS_KINDS.contains(&snap.as_str()) {
                return Err(E::UnknownSnap {
                    id,
                    arg,
                    snap: snap.clone(),
                });
            }
        }
        Ok(())
    }

    /// Every `{slot}` must name an argument, once, of a kind the rules router can fill, every brace
    /// must open or close one, and every required argument must have one: a pattern that left one
    /// out would be a plan the skill cannot run.
    fn validate_pattern(&self, p: &str) -> Result<(), ManifestError> {
        let id = || self.id.0.to_string();
        let brace = || ManifestError::PatternBrace {
            id: id(),
            pattern: p.to_string(),
        };
        let mut slots = Vec::new();
        let mut pieces = p.split('{');
        if pieces.next().is_some_and(|lit| lit.contains('}')) {
            return Err(brace());
        }
        for piece in pieces {
            let Some((slot, lit)) = piece.split_once('}') else {
                return Err(brace());
            };
            if lit.contains('}') {
                return Err(brace());
            }
            let Some(arg) = self.arg(slot) else {
                return Err(ManifestError::PatternSlotUnknown {
                    id: id(),
                    slot: slot.to_string(),
                });
            };
            if slots.contains(&slot) {
                return Err(ManifestError::PatternSlotRepeated {
                    id: id(),
                    pattern: p.to_string(),
                    slot: slot.to_string(),
                });
            }
            if matches!(
                arg.kind,
                ArgKind::Elem | ArgKind::Dur | ArgKind::Ref | ArgKind::Flag
            ) {
                return Err(ManifestError::PatternSlotKind {
                    id: id(),
                    pattern: p.to_string(),
                    slot: slot.to_string(),
                });
            }
            slots.push(slot);
        }
        for (name, arg) in &self.args {
            if !arg.optional && !slots.contains(&&**name) {
                return Err(ManifestError::PatternArgMissing {
                    id: id(),
                    pattern: p.to_string(),
                    arg: name.to_string(),
                });
            }
        }
        Ok(())
    }

    fn validate_plain(&self) -> Result<(), ManifestError> {
        use ManifestError as E;
        let id = || self.id.0.to_string();
        let side_effect = self.side_effect.ok_or_else(|| E::SideEffectMissing(id()))?;
        if side_effect == SideEffect::Purchase {
            return Err(E::PurchaseShips(id()));
        }
        self.validate_class(side_effect)?;
        if self.verify.is_none() {
            return Err(E::VerifyMissing(id()));
        }
        if !self.steps.is_empty() {
            return Err(E::StepsOnPlainSkill(id()));
        }
        if !self.foreground.is_empty() {
            return Err(E::ForegroundOnPlainSkill(id()));
        }
        if self.needs_foreground && !self.locks.contains(&LockTemplate::Input) {
            return Err(E::ForegroundWithoutInput(id()));
        }
        if self.only_opens && !(self.needs_foreground && side_effect == SideEffect::Read) {
            return Err(E::OpensMore(id()));
        }
        Ok(())
    }

    fn validate_composite(&self) -> Result<(), ManifestError> {
        use ManifestError as E;
        let id = || self.id.0.to_string();
        if self.side_effect.is_some() {
            return Err(E::SideEffectDeclared(id()));
        }
        if self.verify.is_some() {
            return Err(E::VerifyOnComposite(id()));
        }
        if self.needs_foreground {
            return Err(E::NeedsForegroundOnComposite(id()));
        }
        if self.only_opens {
            return Err(E::OpensMore(id()));
        }
        if self.steps.is_empty() {
            return Err(E::NoSteps(id()));
        }
        if let Some(f) = self
            .foreground
            .iter()
            .find(|f| !self.steps.iter().any(|s| &s.skill == *f))
        {
            return Err(E::ForegroundNotStep {
                id: id(),
                skill: f.0.to_string(),
            });
        }
        for (i, step) in self.steps.iter().enumerate() {
            for v in step.args.values() {
                self.validate_step_value(i, v)?;
            }
        }
        Ok(())
    }

    fn validate_step_value(&self, step: usize, v: &str) -> Result<(), ManifestError> {
        use ManifestError as E;
        let (id, value) = (self.id.0.to_string(), v.to_string());
        let Some(r) = v.strip_prefix('$') else {
            let literal = v.strip_prefix("alias:").unwrap_or(v);
            return if literal.trim().is_empty() {
                Err(E::BadStepValue { id, step, value })
            } else {
                Ok(())
            };
        };
        let digits = r.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return match (is_ident(r), self.arg(r)) {
                (false, _) => Err(E::BadStepValue { id, step, value }),
                (true, None) => Err(E::UnknownArgRef { id, step, value }),
                (true, Some(_)) => Ok(()),
            };
        }
        let (n, field) = r.split_at(digits);
        let field_ok = field.is_empty()
            || field
                .strip_prefix('.')
                .is_some_and(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_lowercase()));
        match n.parse::<usize>() {
            Ok(n) if field_ok && n < step => Ok(()),
            Ok(_) if field_ok => Err(E::RefNotEarlier { id, step, value }),
            _ => Err(E::BadStepValue { id, step, value }),
        }
    }

    /// The rules that depend on the class, which for a composite is known only once its steps are.
    fn validate_class(&self, side_effect: SideEffect) -> Result<(), ManifestError> {
        if self.trigger_ok && !matches!(side_effect, SideEffect::Read | SideEffect::LocalWrite) {
            return Err(ManifestError::TriggerNotAllowed(self.id.0.to_string()));
        }
        if self.chainable == Some(true)
            && matches!(side_effect, SideEffect::ExternalSend | SideEffect::Runtime)
        {
            return Err(ManifestError::ChainableSend(self.id.0.to_string()));
        }
        if self.drafts && side_effect != SideEffect::ExternalSend {
            return Err(ManifestError::DraftsNotSend(self.id.0.to_string()));
        }
        Ok(())
    }

    /// The declared class, or for a composite the highest among its steps. An unresolvable class counts as
    /// `Purchase`, the most supervised.
    pub fn effective_side_effect(&self, set: &ManifestSet) -> SideEffect {
        if !self.is_composite() {
            return self.side_effect.unwrap_or(SideEffect::Purchase);
        }
        let step_class = |s: &CompositeStep| match set.get(&s.skill.0) {
            Some(m) if !m.is_composite() => m.effective_side_effect(set),
            _ => SideEffect::Purchase,
        };
        self.steps
            .iter()
            .map(step_class)
            .max()
            .unwrap_or(SideEffect::Purchase)
    }

    /// May plan lines follow this one? Defaults to true for read and local_write, false otherwise.
    pub fn is_chainable(&self, set: &ManifestSet) -> bool {
        self.chainable.unwrap_or_else(|| {
            matches!(
                self.effective_side_effect(set),
                SideEffect::Read | SideEffect::LocalWrite
            )
        })
    }
}

/// `[a-z][a-z0-9_]*`: an id part or an argument name.
fn is_ident(s: &str) -> bool {
    let mut b = s.bytes();
    b.next().is_some_and(|c| c.is_ascii_lowercase())
        && b.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

/// Every manifest, validated together: unique ids and shorts, composite steps resolved.
#[derive(Debug)]
pub struct ManifestSet {
    by_id: BTreeMap<Arc<str>, Manifest>,
}

impl ManifestSet {
    pub fn new(manifests: Vec<Manifest>) -> Result<Self, ManifestError> {
        let mut by_id = BTreeMap::new();
        let mut shorts: BTreeMap<char, Arc<str>> = BTreeMap::new();
        for m in manifests {
            m.validate()?;
            let id = m.id.0.clone();
            if by_id.contains_key(&id) {
                return Err(ManifestError::DuplicateId(id.to_string()));
            }
            if m.taught
                && let Some(other) = shorts.insert(m.short, id.clone())
            {
                return Err(ManifestError::DuplicateShort {
                    id: id.to_string(),
                    short: m.short,
                    other: other.to_string(),
                });
            }
            by_id.insert(id, m);
        }
        let set = ManifestSet { by_id };
        for c in set.iter().filter(|m| m.is_composite()) {
            set.validate_steps(c)?;
        }
        Ok(set)
    }

    fn validate_steps(&self, c: &Manifest) -> Result<(), ManifestError> {
        use ManifestError as E;
        let id = || c.id.0.to_string();
        for (step, s) in c.steps.iter().enumerate() {
            let skill = s.skill.0.to_string();
            let Some(m) = self.get(&s.skill.0) else {
                return Err(E::UnknownStepSkill {
                    id: id(),
                    step,
                    skill,
                });
            };
            if m.is_composite() {
                return Err(E::NestedComposite {
                    id: id(),
                    step,
                    skill,
                });
            }
            if m.side_effect == Some(SideEffect::Runtime) {
                return Err(E::RuntimeStep {
                    id: id(),
                    step,
                    skill,
                });
            }
            if let Some(arg) = s.args.keys().find(|a| m.arg(a).is_none()) {
                return Err(E::StepArgUnknown {
                    id: id(),
                    step,
                    skill,
                    arg: arg.to_string(),
                });
            }
            let off_enum = |(a, v): &(&ArgName, &String)| {
                let literal = !v.starts_with('$') && !v.starts_with("alias:");
                let values = m.arg(a).and_then(|spec| spec.values.as_ref());
                literal && values.is_some_and(|vs| !vs.contains(v))
            };
            if let Some((arg, value)) = s.args.iter().find(off_enum) {
                return Err(E::StepEnumValue {
                    id: id(),
                    step,
                    skill,
                    arg: arg.to_string(),
                    value: value.clone(),
                });
            }
            if let Some((arg, _)) = m
                .args
                .iter()
                .find(|(n, a)| !a.optional && !s.args.contains_key(n))
            {
                return Err(E::StepArgMissing {
                    id: id(),
                    step,
                    skill,
                    arg: arg.to_string(),
                });
            }
            if m.needs_foreground && !c.foreground.contains(&s.skill) {
                return Err(E::ForegroundMissing { id: id(), skill });
            }
        }
        c.validate_class(c.effective_side_effect(self))
    }

    /// Reads every `*.toml` under `dir`, recursively, but for the memory vocabulary
    /// `predicates.toml`; each file is named `<id>.toml`.
    pub fn load_dir(dir: &Path) -> Result<Self, ManifestError> {
        let mut files = Vec::new();
        collect_toml(dir, &mut files)?;
        files.sort();
        let mut manifests = Vec::with_capacity(files.len());
        for path in files {
            let text = std::fs::read_to_string(&path).map_err(|e| ManifestError::Read {
                path: path.clone(),
                msg: e.to_string(),
            })?;
            let m: Manifest = toml::from_str(&text).map_err(|e| ManifestError::Parse {
                path: path.clone(),
                msg: e.to_string(),
            })?;
            if path.file_stem().and_then(|s| s.to_str()) != Some(&*m.id.0) {
                return Err(ManifestError::FileName {
                    path,
                    id: m.id.0.to_string(),
                });
            }
            manifests.push(m);
        }
        Self::new(manifests)
    }

    /// The set with one more skill, under the same checks as `new`.
    pub fn with(self, m: Manifest) -> Result<Self, ManifestError> {
        let mut all: Vec<Manifest> = self.by_id.into_values().collect();
        all.push(m);
        Self::new(all)
    }

    pub fn get(&self, id: &str) -> Option<&Manifest> {
        self.by_id.get(id)
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Manifest> {
        self.by_id.values()
    }
}

fn collect_toml(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), ManifestError> {
    let read_err = |e: std::io::Error| ManifestError::Read {
        path: dir.to_path_buf(),
        msg: e.to_string(),
    };
    for entry in std::fs::read_dir(dir).map_err(read_err)? {
        let entry = entry.map_err(read_err)?;
        let path = entry.path();
        // file_type() does not follow links, so a directory link loop cannot recurse forever.
        if entry.file_type().map_err(read_err)?.is_dir() {
            collect_toml(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "toml")
            && path.file_name().is_none_or(|n| n != "predicates.toml")
        {
            out.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEND: &str = r#"
id = "demo.send"
short = "7"
summary = "Send a demo message"
examples = ["demo Manan hi", "Manan ko demo pe bolo hi"]
patterns = ["demo {to} {text}"]
route = "extension"
site = "demo.example"
side_effect = "external_send"
locks = ["tab:{profile}/{tab}", "input"]
needs_foreground = true
drafts = true
[args]
to = { kind = "name", description = "who", snap = "whatsapp_chat" }
text = { kind = "span", description = "the message" }
[verify]
kind = "dom_contains"
arg = "text"
"#;

    const READ: &str = r#"
id = "demo.read"
short = "r"
summary = "Read the latest link in a thread"
examples = ["read my thread"]
route = "extension"
site = "demo.example"
side_effect = "read"
[args]
thread = { kind = "name", snap = "instagram_thread" }
[verify]
kind = "custom"
"#;

    const CHAIN: &str = r#"
id = "demo.chain"
short = "R"
summary = "Send the latest link from my thread to someone"
examples = ["send Manan my latest link"]
route = "composite"
foreground = ["demo.send"]
[args]
to = { kind = "name", snap = "whatsapp_chat" }
[[steps]]
skill = "demo.read"
args = { thread = "alias:me" }
[[steps]]
skill = "demo.send"
args = { to = "$to", text = "$0.url" }
"#;

    fn parse(s: &str) -> Manifest {
        toml::from_str(s).expect("fixture parses")
    }

    fn send() -> Manifest {
        parse(SEND)
    }

    fn chain() -> Manifest {
        parse(CHAIN)
    }

    fn set_with(chain: Manifest) -> Result<ManifestSet, ManifestError> {
        ManifestSet::new(vec![send(), parse(READ), chain])
    }

    fn err(m: &Manifest) -> ManifestError {
        m.validate().expect_err("validate should fail")
    }

    fn id() -> String {
        "demo.send".into()
    }

    fn cid() -> String {
        "demo.chain".into()
    }

    fn arg(kind: ArgKind) -> ArgSpec {
        ArgSpec {
            kind,
            description: String::new(),
            snap: None,
            values: None,
            optional: true,
            min: None,
            max: None,
        }
    }

    fn with_arg(name: &str, spec: ArgSpec) -> Manifest {
        let mut m = send();
        m.args.push((name.into(), spec));
        m
    }

    fn with_pattern(m: &mut Manifest, pattern: &str) {
        m.patterns = vec![pattern.into()];
    }

    #[test]
    fn a_pattern_must_hold_every_required_argument() {
        let mut m = send();
        with_pattern(&mut m, "message {to}");
        assert_eq!(
            err(&m),
            ManifestError::PatternArgMissing {
                id: id(),
                pattern: "message {to}".into(),
                arg: "text".into(),
            }
        );
        // An optional argument may stay out.
        m.args
            .iter_mut()
            .find(|(n, _)| &**n == "text")
            .unwrap()
            .1
            .optional = true;
        m.validate().unwrap();
    }

    #[test]
    fn every_pattern_is_checked_for_required_arguments_not_only_the_first() {
        let mut m = send();
        m.patterns = vec!["message {to} {text}".into(), "message {to}".into()];
        assert!(matches!(err(&m), ManifestError::PatternArgMissing { .. }));
    }

    #[test]
    fn a_slot_may_appear_only_once() {
        let mut m = send();
        with_pattern(&mut m, "{to} {text} and {to}");
        assert_eq!(
            err(&m),
            ManifestError::PatternSlotRepeated {
                id: id(),
                pattern: "{to} {text} and {to}".into(),
                slot: "to".into(),
            }
        );
    }

    #[test]
    fn a_slot_of_a_kind_the_rules_cannot_fill_is_refused() {
        for kind in [ArgKind::Elem, ArgKind::Dur, ArgKind::Ref, ArgKind::Flag] {
            let mut m = with_arg("extra", arg(kind));
            with_pattern(&mut m, "{to} {text} {extra}");
            assert_eq!(
                err(&m),
                ManifestError::PatternSlotKind {
                    id: id(),
                    pattern: "{to} {text} {extra}".into(),
                    slot: "extra".into(),
                },
                "{kind:?}"
            );
        }
        for kind in [ArgKind::Span, ArgKind::Name, ArgKind::Int] {
            let mut m = with_arg("extra", arg(kind));
            with_pattern(&mut m, "{to} {text} {extra}");
            m.validate().unwrap();
        }
    }

    #[test]
    fn fixtures_are_valid() {
        send().validate().unwrap();
        parse(READ).validate().unwrap();
        chain().validate().unwrap();
        let set = set_with(chain()).unwrap();
        assert_eq!(set.len(), 3);
    }

    #[test]
    fn args_keep_manifest_order() {
        let m = parse(&SEND.replace(
            "to = { kind",
            "zeta = { kind = \"span\", optional = true }\nalpha = { kind = \"span\", optional = true }\nto = { kind",
        ));
        let names: Vec<&str> = m.args.iter().map(|(n, _)| &**n).collect();
        assert_eq!(names, ["zeta", "alpha", "to", "text"]);
    }

    #[test]
    fn lock_templates_parse() {
        assert_eq!(
            send().locks,
            [
                LockTemplate::Tab {
                    profile: "{profile}".into(),
                    tab: "{tab}".into()
                },
                LockTemplate::Input
            ]
        );
        for l in [
            "input",
            "console",
            "model",
            "tab:{profile}/{tab}",
            "window:{hwnd}",
        ] {
            assert!(LockTemplate::try_from(l.to_string()).is_ok(), "{l}");
        }
    }

    #[test]
    fn malformed_lock_templates_fail_to_parse() {
        for l in [
            "",
            "keyboard",
            "tab:",
            "tab:{profile}",
            "tab:/{tab}",
            "tab:{profile}/",
            "window:",
            "Input",
        ] {
            assert!(LockTemplate::try_from(l.to_string()).is_err(), "{l:?}");
        }
        assert!(toml::from_str::<Manifest>(&SEND.replace("\"input\"]", "\"mouse\"]")).is_err());
    }

    #[test]
    fn unknown_fields_fail_to_parse() {
        assert!(toml::from_str::<Manifest>(&format!("trigger_okay = true\n{SEND}")).is_err());
        assert!(toml::from_str::<Manifest>(&SEND.replace("snap =", "snapp =")).is_err());
    }

    #[test]
    fn malformed_ids_fail() {
        for bad in [
            "",
            "Demo.send",
            "demo..send",
            "demo.",
            ".send",
            "1demo",
            "demo.1send",
            "demo-send",
            "demo send",
        ] {
            let mut m = send();
            m.id = SkillId(bad.into());
            assert_eq!(err(&m), ManifestError::BadId(bad.into()), "{bad:?}");
        }
        for good in [
            "click",
            "reel_to_whatsapp",
            "t16.step",
            "claude_web.compose",
        ] {
            let mut m = send();
            m.id = SkillId(good.into());
            m.validate().unwrap();
        }
    }

    #[test]
    fn short_outside_the_alphabet_fails() {
        let mut m = send();
        m.short = '-';
        assert_eq!(
            err(&m),
            ManifestError::BadShort {
                id: id(),
                short: '-'
            }
        );
    }

    #[test]
    fn empty_summary_fails() {
        let mut m = send();
        m.summary = " ".into();
        assert_eq!(err(&m), ManifestError::EmptySummary(id()));
    }

    #[test]
    fn no_examples_fails() {
        let mut m = send();
        m.examples.clear();
        assert_eq!(err(&m), ManifestError::NoExamples(id()));
    }

    #[test]
    fn zero_timeout_fails() {
        let mut m = send();
        m.timeout_ms = 0;
        assert_eq!(err(&m), ManifestError::ZeroTimeout(id()));
    }

    #[test]
    fn timeout_defaults_to_8000() {
        assert_eq!(send().timeout_ms, 8000);
    }

    #[test]
    fn extension_route_without_site_fails() {
        let mut m = send();
        m.site = None;
        assert_eq!(err(&m), ManifestError::SiteMismatch(id()));
    }

    #[test]
    fn site_on_another_route_fails() {
        let mut m = send();
        m.route = Route::Skill;
        assert_eq!(err(&m), ManifestError::SiteMismatch(id()));
    }

    #[test]
    fn plain_skill_without_side_effect_fails() {
        let mut m = send();
        m.side_effect = None;
        assert_eq!(err(&m), ManifestError::SideEffectMissing(id()));
    }

    #[test]
    fn composite_declaring_side_effect_fails() {
        let mut m = chain();
        m.side_effect = Some(SideEffect::Read);
        assert_eq!(err(&m), ManifestError::SideEffectDeclared(cid()));
    }

    #[test]
    fn purchase_skill_fails() {
        let mut m = send();
        m.side_effect = Some(SideEffect::Purchase);
        assert_eq!(err(&m), ManifestError::PurchaseShips(id()));
    }

    #[test]
    fn trigger_ok_outside_read_and_local_write_fails() {
        for s in [
            SideEffect::Destructive,
            SideEffect::ExternalSend,
            SideEffect::Public,
            SideEffect::Runtime,
        ] {
            let mut m = send();
            m.side_effect = Some(s);
            m.trigger_ok = true;
            assert_eq!(err(&m), ManifestError::TriggerNotAllowed(id()), "{s:?}");
        }
        for s in [SideEffect::Read, SideEffect::LocalWrite] {
            let mut m = send();
            m.side_effect = Some(s);
            m.trigger_ok = true;
            m.drafts = false;
            m.validate().unwrap();
        }
    }

    #[test]
    fn chainable_send_fails() {
        let mut m = send();
        m.chainable = Some(true);
        assert_eq!(err(&m), ManifestError::ChainableSend(id()));
    }

    /// A generic click may turn out to be a send, so it is treated like one.
    #[test]
    fn runtime_class_parses_and_is_not_chainable() {
        let m = parse(&READ.replace("\"read\"", "\"runtime\""));
        assert_eq!(m.side_effect, Some(SideEffect::Runtime));
        m.validate().unwrap();
        let set = ManifestSet::new(vec![m]).unwrap();
        assert!(!set.get("demo.read").unwrap().is_chainable(&set));

        let mut m = parse(&READ.replace("\"read\"", "\"runtime\""));
        m.chainable = Some(true);
        assert_eq!(err(&m), ManifestError::ChainableSend("demo.read".into()));
    }

    #[test]
    fn drafts_without_a_span_named_text_fails() {
        let mut m = send();
        m.args.retain(|(n, _)| &**n != "text");
        m.verify = Some(VerifySpec {
            kind: VerifyKind::Custom,
            arg: None,
        });
        m.patterns.clear();
        assert_eq!(err(&m), ManifestError::DraftsWithoutText(id()));

        let mut m = send();
        m.args[1].1.kind = ArgKind::Name;
        assert_eq!(err(&m), ManifestError::DraftsWithoutText(id()));
    }

    /// Cay-written text leaves as the user, so it must reach a "send it" card, never a "yes" or no card.
    #[test]
    fn drafts_outside_external_send_fails() {
        for s in [
            SideEffect::Read,
            SideEffect::LocalWrite,
            SideEffect::Destructive,
            SideEffect::Public,
            SideEffect::Runtime,
        ] {
            let mut m = send();
            m.side_effect = Some(s);
            assert_eq!(err(&m), ManifestError::DraftsNotSend(id()), "{s:?}");
        }
        let mut m = chain();
        m.drafts = true;
        m.args.push(("text".into(), arg(ArgKind::Span)));
        m.steps[1].args.insert("text".into(), "$text".into());
        m.validate().unwrap();
        set_with(m).unwrap();
        let mut m = chain();
        m.drafts = true;
        m.args.push(("text".into(), arg(ArgKind::Span)));
        m.steps.pop();
        m.foreground.clear();
        assert_eq!(
            set_with(m).unwrap_err(),
            ManifestError::DraftsNotSend(cid())
        );
    }

    #[test]
    fn phrases_on_a_skill_with_required_args_fail() {
        let mut m = send();
        m.phrases = vec!["demo".into()];
        assert_eq!(err(&m), ManifestError::PhrasesWithRequiredArgs(id()));
        for (_, a) in &mut m.args {
            a.optional = true;
        }
        m.validate().unwrap();
    }

    #[test]
    fn pattern_slot_that_is_not_an_arg_fails() {
        let mut m = send();
        m.patterns = vec!["demo {who} {text}".into()];
        assert_eq!(
            err(&m),
            ManifestError::PatternSlotUnknown {
                id: id(),
                slot: "who".into()
            }
        );
    }

    /// A brace that opens or closes no slot is a typo that would leave the L0 pattern unable to match.
    #[test]
    fn pattern_with_an_unmatched_brace_fails() {
        for p in [
            "demo {to",
            "demo to} {text}",
            "demo {to}} {text}",
            "demo {t{o} {text}",
            "}",
        ] {
            let mut m = send();
            m.patterns = vec![p.into()];
            assert_eq!(
                err(&m),
                ManifestError::PatternBrace {
                    id: id(),
                    pattern: p.into()
                },
                "{p:?}"
            );
        }
    }

    /// A blank phrase or pattern would match an empty transcript.
    #[test]
    fn blank_examples_phrases_and_patterns_fail() {
        for field in ["examples", "phrases", "patterns"] {
            let mut m = send();
            for (_, a) in &mut m.args {
                a.optional = true;
            }
            let list = match field {
                "examples" => &mut m.examples,
                "phrases" => &mut m.phrases,
                _ => &mut m.patterns,
            };
            list.push(" ".into());
            assert_eq!(
                err(&m),
                ManifestError::BlankEntry { id: id(), field },
                "{field}"
            );
        }
    }

    #[test]
    fn malformed_arg_name_fails() {
        let m = with_arg("Bad-Name", arg(ArgKind::Span));
        assert_eq!(
            err(&m),
            ManifestError::BadArgName {
                id: id(),
                arg: "Bad-Name".into()
            }
        );
    }

    #[test]
    fn enum_without_values_fails() {
        let m = with_arg("mode", arg(ArgKind::Enum));
        assert_eq!(
            err(&m),
            ManifestError::EnumWithoutValues {
                id: id(),
                arg: "mode".into()
            }
        );
        let m = with_arg(
            "mode",
            ArgSpec {
                values: Some(vec![]),
                ..arg(ArgKind::Enum)
            },
        );
        assert_eq!(
            err(&m),
            ManifestError::EnumWithoutValues {
                id: id(),
                arg: "mode".into()
            }
        );
    }

    /// A route line splits fields at `|`, lines at newlines and ends a draft with `>`, so an enum
    /// value cannot hold them, or be empty.
    #[test]
    fn enum_values_with_route_line_symbols_fail() {
        for bad in ["", "a|b", "a\nb", "a\rb", "on>"] {
            let m = with_arg(
                "mode",
                ArgSpec {
                    values: Some(vec!["ok".into(), bad.into()]),
                    ..arg(ArgKind::Enum)
                },
            );
            assert_eq!(
                err(&m),
                ManifestError::BadEnumValue {
                    id: id(),
                    arg: "mode".into(),
                    value: bad.into()
                },
                "{bad:?}"
            );
        }
    }

    #[test]
    fn values_on_a_non_enum_fail() {
        let m = with_arg(
            "mode",
            ArgSpec {
                values: Some(vec!["a".into()]),
                ..arg(ArgKind::Span)
            },
        );
        assert_eq!(
            err(&m),
            ManifestError::ValuesOnNonEnum {
                id: id(),
                arg: "mode".into()
            }
        );
    }

    #[test]
    fn int_with_min_above_max_fails() {
        let m = with_arg(
            "level",
            ArgSpec {
                min: Some(5),
                max: Some(4),
                ..arg(ArgKind::Int)
            },
        );
        assert_eq!(
            err(&m),
            ManifestError::IntBounds {
                id: id(),
                arg: "level".into()
            }
        );
        with_arg(
            "level",
            ArgSpec {
                min: Some(4),
                max: Some(4),
                ..arg(ArgKind::Int)
            },
        )
        .validate()
        .unwrap();
    }

    #[test]
    fn bounds_on_a_non_int_fail() {
        let m = with_arg(
            "level",
            ArgSpec {
                max: Some(4),
                ..arg(ArgKind::Span)
            },
        );
        assert_eq!(
            err(&m),
            ManifestError::BoundsOnNonInt {
                id: id(),
                arg: "level".into()
            }
        );
    }

    #[test]
    fn snap_on_a_non_name_fails() {
        let m = with_arg(
            "who",
            ArgSpec {
                snap: Some("email".into()),
                ..arg(ArgKind::Span)
            },
        );
        assert_eq!(
            err(&m),
            ManifestError::SnapOnNonName {
                id: id(),
                arg: "who".into()
            }
        );
    }

    #[test]
    fn snap_to_an_unknown_table_fails() {
        let m = with_arg(
            "who",
            ArgSpec {
                snap: Some("contacts".into()),
                ..arg(ArgKind::Name)
            },
        );
        assert_eq!(
            err(&m),
            ManifestError::UnknownSnap {
                id: id(),
                arg: "who".into(),
                snap: "contacts".into()
            }
        );
    }

    #[test]
    fn plain_skill_without_verify_fails() {
        let mut m = send();
        m.verify = None;
        assert_eq!(err(&m), ManifestError::VerifyMissing(id()));
    }

    #[test]
    fn verify_arg_that_is_not_an_arg_fails() {
        let mut m = send();
        m.verify = Some(VerifySpec {
            kind: VerifyKind::DomContains,
            arg: Some("body".into()),
        });
        assert_eq!(
            err(&m),
            ManifestError::VerifyArgUnknown {
                id: id(),
                arg: "body".into()
            }
        );
    }

    #[test]
    fn steps_on_a_plain_skill_fail() {
        let mut m = send();
        m.steps = chain().steps;
        assert_eq!(err(&m), ManifestError::StepsOnPlainSkill(id()));
    }

    #[test]
    fn composite_without_steps_fails() {
        let mut m = chain();
        m.steps.clear();
        m.foreground.clear();
        assert_eq!(err(&m), ManifestError::NoSteps(cid()));
    }

    #[test]
    fn foreground_on_a_plain_skill_fails() {
        let mut m = send();
        m.foreground = vec![SkillId("demo.send".into())];
        assert_eq!(err(&m), ManifestError::ForegroundOnPlainSkill(id()));
    }

    /// A foreground step changes the foreground window, which the input lock guards.
    #[test]
    fn foreground_without_the_input_lock_fails() {
        let mut m = send();
        m.locks.retain(|l| *l != LockTemplate::Input);
        assert_eq!(err(&m), ManifestError::ForegroundWithoutInput(id()));
    }

    /// It is let through while the user types, so nothing that could press may say so.
    #[test]
    fn only_a_step_that_reads_and_comes_forward_may_say_it_only_opens() {
        let mut m = send();
        m.only_opens = true;
        assert_eq!(err(&m), ManifestError::OpensMore(id()));
        let mut m = chain();
        m.only_opens = true;
        assert_eq!(err(&m), ManifestError::OpensMore(m.id.0.to_string()));
    }

    /// A step holds no other lock while its model call runs, so `input` is never held across one.
    #[test]
    fn model_lock_with_another_lock_fails() {
        for other in [
            LockTemplate::Input,
            LockTemplate::Console,
            LockTemplate::Tab {
                profile: "{profile}".into(),
                tab: "{tab}".into(),
            },
            LockTemplate::Window {
                hwnd: "{hwnd}".into(),
            },
        ] {
            let mut m = parse(READ);
            m.locks = vec![LockTemplate::Model, other.clone()];
            assert_eq!(
                err(&m),
                ManifestError::ModelWithOtherLocks("demo.read".into()),
                "{other:?}"
            );
        }
        let mut m = parse(READ);
        m.locks = vec![LockTemplate::Model];
        m.validate().unwrap();
    }

    #[test]
    fn verify_on_a_composite_fails() {
        let mut m = chain();
        m.verify = Some(VerifySpec {
            kind: VerifyKind::Custom,
            arg: None,
        });
        assert_eq!(err(&m), ManifestError::VerifyOnComposite(cid()));
    }

    #[test]
    fn needs_foreground_on_a_composite_fails() {
        let mut m = chain();
        m.needs_foreground = true;
        assert_eq!(err(&m), ManifestError::NeedsForegroundOnComposite(cid()));
    }

    #[test]
    fn foreground_naming_a_non_step_fails() {
        let mut m = chain();
        m.foreground.push(SkillId("demo.other".into()));
        assert_eq!(
            err(&m),
            ManifestError::ForegroundNotStep {
                id: cid(),
                skill: "demo.other".into()
            }
        );
    }

    fn with_step_value(step: usize, arg: &str, value: &str) -> Manifest {
        let mut m = chain();
        m.steps[step].args.insert(arg.into(), value.into());
        m
    }

    #[test]
    fn malformed_step_values_fail() {
        for v in ["", "$", "$1.", "$1.URL", "$0x", "$-1", "alias:", "$To"] {
            let m = with_step_value(1, "text", v);
            assert_eq!(
                err(&m),
                ManifestError::BadStepValue {
                    id: cid(),
                    step: 1,
                    value: v.into()
                },
                "{v:?}"
            );
        }
        for v in ["$0", "$0.url", "alias:me", "hello there", "$to"] {
            with_step_value(1, "text", v).validate().unwrap();
        }
    }

    #[test]
    fn step_ref_to_a_later_step_fails() {
        for (step, v) in [(0, "$0"), (1, "$1"), (1, "$2.url")] {
            let m = with_step_value(step, "thread", v);
            assert_eq!(
                err(&m),
                ManifestError::RefNotEarlier {
                    id: cid(),
                    step,
                    value: v.into()
                },
                "{v}"
            );
        }
    }

    #[test]
    fn step_arg_ref_to_an_unknown_arg_fails() {
        let m = with_step_value(1, "to", "$who");
        assert_eq!(
            err(&m),
            ManifestError::UnknownArgRef {
                id: cid(),
                step: 1,
                value: "$who".into()
            }
        );
    }

    #[test]
    fn set_rejects_an_invalid_manifest() {
        let mut m = chain();
        m.summary.clear();
        assert_eq!(set_with(m).unwrap_err(), ManifestError::EmptySummary(cid()));
    }

    #[test]
    fn duplicate_ids_fail() {
        let mut m = parse(READ);
        m.short = 'x';
        m.id = SkillId("demo.send".into());
        let e = ManifestSet::new(vec![send(), m]).unwrap_err();
        assert_eq!(e, ManifestError::DuplicateId(id()));
    }

    #[test]
    fn duplicate_shorts_fail() {
        let mut m = parse(READ);
        m.short = '7';
        let e = ManifestSet::new(vec![send(), m]).unwrap_err();
        assert_eq!(
            e,
            ManifestError::DuplicateShort {
                id: "demo.read".into(),
                short: '7',
                other: id()
            }
        );
    }

    #[test]
    fn step_running_an_unknown_skill_fails() {
        let mut m = chain();
        m.steps[0].skill = SkillId("demo.nope".into());
        assert_eq!(
            set_with(m).unwrap_err(),
            ManifestError::UnknownStepSkill {
                id: cid(),
                step: 0,
                skill: "demo.nope".into()
            }
        );
    }

    #[test]
    fn step_running_a_composite_fails() {
        let mut inner = chain();
        inner.id = SkillId("demo.inner".into());
        inner.short = 'i';
        let mut m = chain();
        m.steps[0] = CompositeStep {
            skill: SkillId("demo.inner".into()),
            args: [("to".into(), "$to".into())].into(),
        };
        let e = ManifestSet::new(vec![send(), parse(READ), inner, m]).unwrap_err();
        assert_eq!(
            e,
            ManifestError::NestedComposite {
                id: cid(),
                step: 0,
                skill: "demo.inner".into()
            }
        );
    }

    #[test]
    fn step_running_a_runtime_classified_skill_fails() {
        let read = parse(&READ.replace("\"read\"", "\"runtime\""));
        let e = ManifestSet::new(vec![send(), read, chain()]).unwrap_err();
        assert_eq!(
            e,
            ManifestError::RuntimeStep {
                id: cid(),
                step: 0,
                skill: "demo.read".into()
            }
        );
    }

    #[test]
    fn step_giving_an_unknown_arg_fails() {
        let m = with_step_value(0, "kind", "reel");
        assert_eq!(
            set_with(m).unwrap_err(),
            ManifestError::StepArgUnknown {
                id: cid(),
                step: 0,
                skill: "demo.read".into(),
                arg: "kind".into()
            }
        );
    }

    /// A literal for an enum argument is checked here, since the router never sees it.
    #[test]
    fn step_literal_outside_an_enum_fails() {
        let with_kind = |value: &str| {
            let mut read = parse(READ);
            read.args.push((
                "kind".into(),
                ArgSpec {
                    values: Some(vec!["reel".into()]),
                    ..arg(ArgKind::Enum)
                },
            ));
            let m = with_step_value(0, "kind", value);
            ManifestSet::new(vec![send(), read, m])
        };
        assert_eq!(
            with_kind("post").unwrap_err(),
            ManifestError::StepEnumValue {
                id: cid(),
                step: 0,
                skill: "demo.read".into(),
                arg: "kind".into(),
                value: "post".into()
            }
        );
        with_kind("reel").unwrap();
        with_kind("$to").unwrap();
    }

    #[test]
    fn step_missing_a_required_arg_fails() {
        let mut m = chain();
        m.steps[1].args.remove("text");
        assert_eq!(
            set_with(m).unwrap_err(),
            ManifestError::StepArgMissing {
                id: cid(),
                step: 1,
                skill: "demo.send".into(),
                arg: "text".into()
            }
        );
    }

    #[test]
    fn step_may_omit_an_optional_arg() {
        let mut read = parse(READ);
        read.args.push(("kind".into(), arg(ArgKind::Span)));
        ManifestSet::new(vec![send(), read, chain()]).unwrap();
    }

    /// A class that cannot be resolved counts as the most supervised.
    #[test]
    fn an_unresolvable_class_counts_as_purchase() {
        let set = ManifestSet::new(vec![send()]).unwrap();
        assert_eq!(chain().effective_side_effect(&set), SideEffect::Purchase);
        let mut m = send();
        m.side_effect = None;
        assert_eq!(m.effective_side_effect(&set), SideEffect::Purchase);
    }

    #[test]
    fn foreground_step_not_listed_fails() {
        let mut m = chain();
        m.foreground.clear();
        assert_eq!(
            set_with(m).unwrap_err(),
            ManifestError::ForegroundMissing {
                id: cid(),
                skill: "demo.send".into()
            }
        );
    }

    #[test]
    fn composite_side_effect_is_the_highest_step() {
        let set = set_with(chain()).unwrap();
        let c = set.get("demo.chain").unwrap();
        assert_eq!(c.effective_side_effect(&set), SideEffect::ExternalSend);
        assert_eq!(
            set.get("demo.read").unwrap().effective_side_effect(&set),
            SideEffect::Read
        );
    }

    #[test]
    fn trigger_ok_composite_with_a_send_step_fails() {
        let mut m = chain();
        m.trigger_ok = true;
        m.validate().unwrap();
        assert_eq!(
            set_with(m).unwrap_err(),
            ManifestError::TriggerNotAllowed(cid())
        );
    }

    #[test]
    fn chainable_composite_with_a_send_step_fails() {
        let mut m = chain();
        m.chainable = Some(true);
        assert_eq!(
            set_with(m).unwrap_err(),
            ManifestError::ChainableSend(cid())
        );
    }

    #[test]
    fn chainable_defaults_by_class() {
        let set = set_with(chain()).unwrap();
        assert!(set.get("demo.read").unwrap().is_chainable(&set));
        assert!(!set.get("demo.send").unwrap().is_chainable(&set));
        assert!(!set.get("demo.chain").unwrap().is_chainable(&set));

        let write = parse(&READ.replace("\"read\"", "\"local_write\""));
        let set = ManifestSet::new(vec![write]).unwrap();
        assert!(set.get("demo.read").unwrap().is_chainable(&set));
        for s in [SideEffect::Destructive, SideEffect::Public] {
            let mut m = parse(READ);
            m.side_effect = Some(s);
            let set = ManifestSet::new(vec![m]).unwrap();
            assert!(!set.get("demo.read").unwrap().is_chainable(&set), "{s:?}");
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cay-skill-api-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("chains")).unwrap();
        d
    }

    #[test]
    fn load_dir_reads_subdirectories() {
        let d = temp_dir("ok");
        std::fs::write(d.join("demo.send.toml"), SEND).unwrap();
        std::fs::write(d.join("demo.read.toml"), READ).unwrap();
        std::fs::write(d.join("chains").join("demo.chain.toml"), CHAIN).unwrap();
        std::fs::write(d.join("notes.txt"), "not a manifest").unwrap();
        let set = ManifestSet::load_dir(&d).unwrap();
        assert_eq!(set.len(), 3);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn load_dir_rejects_a_file_not_named_after_its_id() {
        let d = temp_dir("name");
        let p = d.join("send.toml");
        std::fs::write(&p, SEND).unwrap();
        assert_eq!(
            ManifestSet::load_dir(&d).unwrap_err(),
            ManifestError::FileName { path: p, id: id() }
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn load_dir_names_the_file_that_fails_to_parse() {
        let d = temp_dir("parse");
        let p = d.join("demo.send.toml");
        std::fs::write(&p, "id = ").unwrap();
        match ManifestSet::load_dir(&d).unwrap_err() {
            ManifestError::Parse { path, .. } => assert_eq!(path, p),
            e => panic!("{e}"),
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn load_dir_names_the_directory_it_cannot_read() {
        let d = std::env::temp_dir().join(format!("cay-skill-api-missing-{}", std::process::id()));
        match ManifestSet::load_dir(&d).unwrap_err() {
            ManifestError::Read { path, .. } => assert_eq!(path, d),
            e => panic!("{e}"),
        }
    }
}
