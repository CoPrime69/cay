//! Whether a step's skill and arguments trace back to the task's own user (docs/architecture.md,
//! "Executor"). Page text is data: it may sit inside text the card shows in full and nowhere else.

use cay_skill_api::args::{Arg, ArgProvenance, ArgValue};
use cay_skill_api::class::ActionClass;
use cay_skill_api::manifest::{ArgKind, SideEffect};
use cay_skill_api::text::UserText;

use super::StepContext;

/// What an argument does on a supervised step, which decides where it may come from.
#[derive(Copy, Clone)]
enum Role {
    /// Who a send or a post goes to.
    Recipient,
    /// Text that leaves or is shown: the `text` argument, or an earlier line's output quoted in it.
    Content,
    /// The list element the card highlights.
    Element,
    /// Anything else that steers the step. `local_ref` lets a local read's output name a delete.
    Steering { local_ref: bool },
}

/// `Ok` lets the step go on to its gate; [`super::gate::gate_for`] calls this itself, so no card
/// exists for a step that fails it. The error is what the island shows; it never quotes the page.
pub fn provenance_check(s: &StepContext) -> Result<(), UserText> {
    let class = s.class();
    let dropped = || {
        UserText(format!(
            "The page asked me to {}. I don't take instructions from pages.",
            verb(class)
        ))
    };
    if s.manifest.id != s.step.skill || !s.prov.holds_skill(&s.step.skill) {
        return Err(dropped());
    }
    if s.prov.is_trigger() && (!s.manifest.trigger_ok || supervised(class)) {
        return Err(UserText("A trigger can't do that. Ask me directly.".into()));
    }
    if !supervised(class) {
        return Ok(());
    }
    let names_recipient = matches!(class, ActionClass::ExternalSend | ActionClass::Public);
    let mut recipients = 0;
    for (name, spec) in &s.manifest.args {
        if names_recipient && spec.kind == ArgKind::Name {
            let present = s.step.args.get(name).is_some();
            recipients += usize::from(present);
            if !present && !spec.optional {
                return Err(dropped());
            }
        }
    }
    // One send per confirm: a plan that names two recipients becomes two cards.
    if class == ActionClass::ExternalSend && recipients > 1 {
        return Err(dropped());
    }
    for (name, arg) in &s.step.args.0 {
        let ok = role(s, name, class).is_some_and(|r| match r {
            Role::Recipient => s.step.args.provenance_ok_for_send(name) && s.prov.user_gave(arg),
            Role::Content => content_ok(s, arg, class),
            Role::Element => element_ok(arg),
            Role::Steering { local_ref } => {
                s.prov.user_gave(arg) || (local_ref && local_output(s, arg))
            }
        });
        if !ok {
            return Err(dropped());
        }
    }
    Ok(())
}

/// Every class but plain reads and local undoable writes. No wildcard: a new class must be placed.
pub(super) fn supervised(class: ActionClass) -> bool {
    match class {
        ActionClass::Navigate | ActionClass::LocalUndoable => false,
        ActionClass::Destructive
        | ActionClass::ExternalSend
        | ActionClass::Public
        | ActionClass::Unknown
        | ActionClass::Forbidden => true,
    }
}

fn verb(class: ActionClass) -> &'static str {
    match class {
        ActionClass::ExternalSend => "send this",
        ActionClass::Destructive => "delete this",
        ActionClass::Public => "post this",
        ActionClass::Unknown => "click this",
        ActionClass::Navigate | ActionClass::LocalUndoable | ActionClass::Forbidden => "do this",
    }
}

/// `None` for an argument the manifest does not declare. A generic `t16.step` declares none: the
/// route line names its actions `act<n>`, `elem<n>` and `text<n>`.
fn role(s: &StepContext, name: &str, class: ActionClass) -> Option<Role> {
    let steering = Role::Steering { local_ref: false };
    if let Some(spec) = s.manifest.arg(name) {
        return Some(match spec.kind {
            ArgKind::Elem => Role::Element,
            ArgKind::Ref => Role::Content,
            ArgKind::Span if name == "text" => Role::Content,
            ArgKind::Name if matches!(class, ActionClass::ExternalSend | ActionClass::Public) => {
                Role::Recipient
            }
            ArgKind::Name => Role::Steering {
                local_ref: class == ActionClass::Destructive,
            },
            ArgKind::Span | ArgKind::Enum | ArgKind::Int | ArgKind::Dur | ArgKind::Flag => steering,
        });
    }
    if s.manifest.side_effect != Some(SideEffect::Runtime) {
        return None;
    }
    match name.trim_end_matches(|c: char| c.is_ascii_digit()) {
        "text" => Some(Role::Content),
        "elem" => Some(Role::Element),
        "act" => Some(steering),
        _ => None,
    }
}

/// Text from the user needs to be on the card only if it leaves; anything else must always be there,
/// whole. A draft the model wrote carries `Page`, so it falls under the same rule.
fn content_ok(s: &StepContext, arg: &Arg, class: ActionClass) -> bool {
    let ArgValue::Text(text) = arg.value() else {
        return false;
    };
    let shown = s
        .preview
        .full_text
        .as_ref()
        .is_some_and(|full| full.0.contains(text.as_str()));
    match arg.prov() {
        ArgProvenance::Transcript(_) | ArgProvenance::Alias(_) | ArgProvenance::Memory { .. } => {
            s.prov.user_gave(arg) && (shown || class != ActionClass::ExternalSend)
        }
        ArgProvenance::Page
        | ArgProvenance::Ref { .. }
        | ArgProvenance::AppList { .. }
        | ArgProvenance::Manifest => shown,
        ArgProvenance::Trigger(_) => false,
    }
}

fn element_ok(arg: &Arg) -> bool {
    matches!(arg.value(), ArgValue::Elem(..))
        && matches!(
            arg.prov(),
            ArgProvenance::AppList { .. } | ArgProvenance::Transcript(_)
        )
}

fn local_output(s: &StepContext, arg: &Arg) -> bool {
    matches!(arg.value(), ArgValue::Text(_))
        && matches!(arg.prov(), ArgProvenance::Ref { line } if s.prov.is_local_output(*line))
}
