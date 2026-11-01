//! Locks a step holds while it runs, and the proof that the scheduler granted them. They live here
//! because `Input` checks the proof; `cay-skill-api` re-exports them.

use crate::types::{ProfileId, TabId, WindowId};

/// One lock, with its template's parts filled in by `check()`.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Lock {
    /// The real keyboard, mouse and foreground.
    Input,
    /// Writing into another process's console.
    Console,
    Tab {
        profile: ProfileId,
        id: TabId,
    },
    Window {
        hwnd: WindowId,
    },
    /// A slot of a model call; held alone, never beside another lock.
    Model,
}

impl Lock {
    /// Whether only one task may hold it at a time. Model slots are shared.
    pub fn exclusive(&self) -> bool {
        !matches!(self, Lock::Model)
    }
}

/// The locks the scheduler granted for this step. Only the scheduler builds one, so holding a `&HeldLocks` in
/// its `Ctx` shows the grant happened.
///
/// ```compile_fail,E0423
/// let locks = cay_platform::HeldLocks(vec![]);
/// ```
#[derive(Debug)]
pub struct HeldLocks(Vec<Lock>);

impl HeldLocks {
    /// For `cay-core`'s scheduler only, which calls it when it grants a step's locks. Rust cannot limit a
    /// public function to one crate, so it is hidden from the docs and `cay-skill-api`'s `grant_callers` test fails on
    /// any other caller; a skill that calls it forges the proof this type stands for.
    #[doc(hidden)]
    pub fn scheduler_grant(locks: Vec<Lock>) -> HeldLocks {
        HeldLocks(locks)
    }

    /// No locks, which proves nothing: what `check` and `preview` run with.
    pub fn none() -> HeldLocks {
        HeldLocks(Vec::new())
    }

    /// The part of this grant still held after the step released the rest.
    pub fn only(&self, keep: impl Fn(&Lock) -> bool) -> HeldLocks {
        HeldLocks(self.0.iter().filter(|l| keep(l)).cloned().collect())
    }

    pub fn holds(&self, lock: &Lock) -> bool {
        self.0.contains(lock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_narrows_a_grant() {
        let window = Lock::Window { hwnd: WindowId(9) };
        let held = HeldLocks::scheduler_grant(vec![Lock::Input, window.clone()]);
        let kept = held.only(|l| *l == window);
        assert!(kept.holds(&window));
        assert!(!kept.holds(&Lock::Input));
        assert!(!HeldLocks::none().only(|_| true).holds(&Lock::Input));
    }

    #[test]
    fn no_locks_hold_nothing() {
        assert!(!HeldLocks::none().holds(&Lock::Input));
    }

    #[test]
    fn only_model_locks_are_shared() {
        let locks = [
            (Lock::Input, true),
            (Lock::Console, true),
            (
                Lock::Tab {
                    profile: ProfileId("Profile 2".into()),
                    id: TabId(4),
                },
                true,
            ),
            (Lock::Window { hwnd: WindowId(9) }, true),
            (Lock::Model, false),
        ];
        for (l, exclusive) in locks {
            assert_eq!(l.exclusive(), exclusive, "{l:?}");
        }
    }

    #[test]
    fn holds_only_the_granted_locks() {
        let held =
            HeldLocks::scheduler_grant(vec![Lock::Input, Lock::Window { hwnd: WindowId(9) }]);
        assert!(held.holds(&Lock::Input));
        assert!(held.holds(&Lock::Window { hwnd: WindowId(9) }));
        assert!(!held.holds(&Lock::Window { hwnd: WindowId(8) }));
        assert!(!held.holds(&Lock::Console));
    }
}
