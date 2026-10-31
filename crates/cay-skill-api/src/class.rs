//! Action classes: what supervision a step gets (docs/skills.md, "Pick the class").

use crate::manifest::SideEffect;

/// What supervision a step gets. Generic clicks get theirs from the runtime classifier; a manifest skill gets
/// its class from its side effect.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ActionClass {
    Navigate,
    LocalUndoable,
    Destructive,
    ExternalSend,
    Public,
    Unknown,
    /// Pay, buy, login: never done.
    Forbidden,
}

impl From<SideEffect> for ActionClass {
    fn from(s: SideEffect) -> Self {
        match s {
            SideEffect::Read => ActionClass::Navigate,
            SideEffect::LocalWrite => ActionClass::LocalUndoable,
            SideEffect::Destructive => ActionClass::Destructive,
            SideEffect::ExternalSend => ActionClass::ExternalSend,
            SideEffect::Public => ActionClass::Public,
            // Until the classifier has looked at the element.
            SideEffect::Runtime => ActionClass::Unknown,
            SideEffect::Purchase => ActionClass::Forbidden,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_effects_map_to_their_classes() {
        let pairs = [
            (SideEffect::Read, ActionClass::Navigate),
            (SideEffect::LocalWrite, ActionClass::LocalUndoable),
            (SideEffect::Destructive, ActionClass::Destructive),
            (SideEffect::ExternalSend, ActionClass::ExternalSend),
            (SideEffect::Public, ActionClass::Public),
            (SideEffect::Runtime, ActionClass::Unknown),
            (SideEffect::Purchase, ActionClass::Forbidden),
        ];
        for (s, c) in pairs {
            assert_eq!(ActionClass::from(s), c, "{s:?}");
        }
    }
}
