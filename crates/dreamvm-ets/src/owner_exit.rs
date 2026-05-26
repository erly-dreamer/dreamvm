//! Owner-exit hook for ETS table cleanup.
//!
//! When a DREAM process exits, any ETS tables it owns must be either
//! destroyed or transferred to their heir. The `EtsOwnerExitHook` struct
//! records the owner's PID so that `EtsRegistry::handle_owner_exit` can
//! be called with it.
//!
//! # Integration pattern
//!
//! `dreamvm-ets` is at layer 7; `dreamvm-process` is at layer 6. To avoid
//! a circular dependency, the hook is defined here as a plain struct with the
//! owner PID. The scheduler (layer 7, `dreamvm-sched`) holds both an
//! `EtsRegistry` and a `ProcessTable` and is responsible for calling
//! `EtsRegistry::handle_owner_exit` when a process exits, then delivering
//! the heir transfer messages via `ProcessTable::send`.
//!
//! This is the same pattern used by `dreamvm-process`'s signal queue: the
//! process crate defines the data structure; the scheduler drives the
//! integration.
//!
//! # OTP citation
//!
//! `erts/emulator/beam/erl_db.c::db_proc_dead` (lines 1550-1650) is called
//! from the process exit path in `erts/emulator/beam/erl_process.c`. In DREAM,
//! the equivalent call site is the scheduler's process-exit handler.

use erly_symbols::Pid as ErlPid;

/// Carries the PID of the ETS-table owner that just exited.
///
/// The scheduler holds this per-process and calls
/// `EtsRegistry::handle_owner_exit(&hook.owner)` when the process exits,
/// delivering any heir-transfer messages via the mailbox API.
///
/// # Why not a trait object?
///
/// A `dyn EtsExitHook` trait would require `dreamvm-ets` to be visible to
/// `dreamvm-process` at layer 6, creating a circular dependency. Using a
/// plain struct with the PID and having the scheduler drive the call keeps
/// the dependency graph clean: `dreamvm-process` (layer 6) does not need to
/// know anything about `dreamvm-ets` (layer 7).
///
/// OTP analogy: `erl_process.c` calls `erts_db_process_exiting` with the
/// process pointer; DREAM calls `EtsRegistry::handle_owner_exit` with the
/// PID -- same pattern, no circular dep.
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
