//! Owner-exit hook for ETS table cleanup.
//!
//! When a DREAM process exits, any ETS tables it owns must be either destroyed
//! or transferred to their heir. [`EtsOwnerExitHook`] records the owner's PID
//! so that [`EtsRegistry::handle_owner_exit`] can be called with it.
//!
//! The scheduler holds both an [`EtsRegistry`] and a process table, so it is
//! responsible for calling `handle_owner_exit` when a process exits and then
//! delivering the heir-transfer messages via the mailbox API. The hook is a
//! plain struct carrying the PID rather than a trait object, which keeps this
//! crate from depending on the process layer.

use erly_symbols::Pid as ErlPid;

/// Carries the PID of the ETS-table owner that just exited.
///
/// The scheduler holds this per-process and calls
/// `EtsRegistry::handle_owner_exit(&hook.owner)` when the process exits,
/// delivering any heir-transfer messages via the mailbox API.
#[derive(Debug, Clone)]
pub struct EtsOwnerExitHook {
    /// The PID of the process that is exiting.
    ///
    /// `EtsRegistry::handle_owner_exit` uses this to find and clean up all
    /// tables owned by this process.
    pub owner: ErlPid,
}

impl EtsOwnerExitHook {
    /// Construct a hook for the given owner PID.
    pub fn new(owner: ErlPid) -> Self {
        Self { owner }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_pid(id: u32) -> ErlPid {
        let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
        ErlPid::new(node, id, 0, 0)
    }

    #[test]
    fn hook_stores_owner_pid() {
        let pid = make_pid(42);
        let hook = EtsOwnerExitHook::new(pid.clone());
        assert_eq!(hook.owner, pid);
    }

    #[test]
    fn hook_is_clone() {
        let pid = make_pid(1);
        let hook = EtsOwnerExitHook::new(pid);
        let _ = hook.clone();
    }

    #[test]
    fn hook_is_debug() {
        let pid = make_pid(1);
        let hook = EtsOwnerExitHook::new(pid);
        let _ = format!("{:?}", hook);
    }
}
