//! Node-global registered-name registry (`erlang:register/2` /
//! `erlang:whereis/1` / `erlang:unregister/1` / `erlang:registered/0`).
//!
//! # Why this is node-global, not per-scheduler
//!
//! In BEAM the registered-name namespace is a SINGLE `process_reg` hash table
//! for the whole node (`erts/emulator/beam/register.c`). A name registered by
//! any process is immediately visible to a `whereis` from any other process,
//! regardless of which scheduler thread either runs on.
//!
//! DREAM runs N scheduler threads, each owning its own [`crate::ProcessTable`]
//! (the lifecycle record for the pids homed on that scheduler). The name
//! registry must NOT be split that way: a name registered by a process homed on
//! scheduler A must be visible to a `whereis` running on scheduler B. Pids
//! resolve cross-scheduler because the home scheduler is encoded in the pid;
//! names have no such encoding, so the table itself must be shared.
//!
//! This type holds the two maps (`name_to_id` forward + `id_to_name` reverse)
//! and the BEAM invariants over them. The sibling `ProcessTable`s share ONE
//! instance behind an `Arc<RwLock<_>>` ([`SharedNameRegistry`]) installed at
//! sibling construction, exactly as they already share the `Arc<PidGenerator>`
//! and `Arc<AtomTable>`. The whole check-then-insert of `register` runs under a
//! single write lock, so the read-modify-write is atomic across scheduler
//! threads -- the consistency the kernel/mnesia startup burst needs.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use dreamvm_term::AtomIndex;

use crate::table::{NameRegError, RegName};

/// The shared handle every sibling `ProcessTable` holds. Cloning it is a cheap
/// `Arc::clone`; all clones observe one another's writes under the lock.
pub type SharedNameRegistry = Arc<RwLock<NameRegistry>>;

/// Create a fresh, empty shared registry.
///
/// `ProcessTable::new` / `with_arc_pid_gen` each call this for a standalone
/// table; `Scheduler::new_sibling` instead clones the primary's handle so all
/// N tables share one node-global registry.
pub fn new_shared() -> SharedNameRegistry {
    Arc::new(RwLock::new(NameRegistry::default()))
}

/// The node-global registered-name table.
#[derive(Debug, Default)]
pub struct NameRegistry {
    /// Forward map: registered name -> target (pid or port).
    ///
    /// OTP: the `process_reg` hash keyed by atom name.
    name_to_id: HashMap<AtomIndex, RegName>,
    /// Reverse map: target -> registered name.
    ///
    /// Enforces the single-name-per-target invariant and lets process-exit
    /// cleanup find a dying pid's name without scanning `name_to_id`.
    id_to_name: HashMap<RegName, AtomIndex>,
}

impl NameRegistry {
    /// Register `name` -> `id`, enforcing the two BEAM invariants:
    /// a name is held by at most one target, and a target holds at most one
    /// name. The check-then-insert runs under the caller's write lock, so it is
    /// atomic across scheduler threads.
    ///
    /// OTP citation: `register.c::erts_register_name` (`hash_put` returns the
    /// existing entry when the name is taken).
    pub fn register(&mut self, name: AtomIndex, id: RegName) -> Result<(), NameRegError> {
        if self.name_to_id.contains_key(&name) {
            return Err(NameRegError::NameAlreadyRegistered);
        }
        if self.id_to_name.contains_key(&id) {
            return Err(NameRegError::PidAlreadyNamed);
        }
        self.name_to_id.insert(name.clone(), id.clone());
        self.id_to_name.insert(id, name);
        Ok(())
    }

    /// Remove the registration for `name`. Returns `true` if it was present.
    ///
    /// OTP citation: `register.c::erts_unregister_name`.
    pub fn unregister(&mut self, name: &AtomIndex) -> bool {
        if let Some(id) = self.name_to_id.remove(name) {
            self.id_to_name.remove(&id);
            true
        } else {
            false
        }
    }

    /// Remove the registration held by `id` (a dying pid/port), returning the
    /// freed name if any. Used by process-exit / halt cleanup.
    pub fn unregister_id(&mut self, id: &RegName) -> Option<AtomIndex> {
        if let Some(name) = self.id_to_name.remove(id) {
            self.name_to_id.remove(&name);
            Some(name)
        } else {
            None
        }
    }

    /// Look up the target registered under `name`.
    ///
    /// OTP citation: `register.c::erts_whereis_name_to_id` (returns
    /// `am_undefined` when not found).
    pub fn whereis(&self, name: &AtomIndex) -> Option<RegName> {
        self.name_to_id.get(name).cloned()
    }

    /// The name `id` is registered under, if any (reverse lookup).
    pub fn name_of(&self, id: &RegName) -> Option<AtomIndex> {
        self.id_to_name.get(id).cloned()
    }

    /// All currently-registered names, order unspecified.
    ///
    /// OTP citation: `register.c::registered_0`.
    pub fn names(&self) -> Vec<AtomIndex> {
        self.name_to_id.keys().cloned().collect()
    }
}
