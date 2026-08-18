//! Node-global registered-name registry (`erlang:register/2` /
//! `erlang:whereis/1` / `erlang:unregister/1` / `erlang:registered/0`).
//!
//! # Why this is node-global, not per-scheduler
//!
//! In BEAM the registered-name namespace is one `process_reg` hash table for
//! the whole node. A name registered by any process is immediately visible to
//! a `whereis` from any other process, regardless of which scheduler thread
//! either runs on.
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
//! threads, the consistency the kernel/mnesia startup burst needs.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use dreamvm_term::{AtomIndex, Pid, Port};

use crate::table::NameRegError;

/// Proven-local registry identity admitted only after the owning process table
/// validates the wrapper against its VM identity domain.
///
/// Retaining the wrapper is deliberate: a registration can outlive a node
/// naming transition, and reclassifying source-erased visible fields later
/// would lose the already-proven local provenance. Registered-name operations
/// are cold, so the wrapper clone is the pragmatic representation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum RegisteredId {
    Pid(Pid),
    Port(Port),
}

impl RegisteredId {
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Pid(pid) => {
                let _: &Pid = pid;
            }
            Self::Port(port) => {
                let _: &Port = port;
            }
        }
    }
}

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
    name_to_id: HashMap<AtomIndex, RegisteredId>,
    /// Reverse map: target -> registered name.
    ///
    /// Enforces the single-name-per-target invariant and lets process-exit
    /// cleanup find a dying pid's name without scanning `name_to_id`.
    id_to_name: HashMap<RegisteredId, AtomIndex>,
}

impl NameRegistry {
    /// Register one process target while the caller retains the registry write
    /// lock used to serialize its liveness observation with exact-PID exit.
    ///
    /// This narrow layer-crossing operation exposes no generic registry target
    /// and cannot register ports. The scheduler's scoped resident backend uses
    /// it only after observing the concrete process under the same lock.
    #[doc(hidden)]
    pub fn register_process(&mut self, name: AtomIndex, pid: Pid) -> Result<(), NameRegError> {
        self.register(name, RegisteredId::Pid(pid))
    }

    /// Compile-time ownership contract for registered-name storage.
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self {
            name_to_id,
            id_to_name,
        } = self;
        let _: &HashMap<AtomIndex, RegisteredId> = name_to_id;
        let _: &HashMap<RegisteredId, AtomIndex> = id_to_name;
        let _: fn(&RegisteredId) = RegisteredId::assert_gc_field_contract;
    }

    /// Register `name` -> `id`, enforcing the two BEAM invariants:
    /// a name is held by at most one target, and a target holds at most one
    /// name. The check-then-insert runs under the caller's write lock, so it is
    /// atomic across scheduler threads.
    ///
    /// OTP: `erts_register_name` (`hash_put` returns the existing entry when
    /// the name is taken).
    pub(crate) fn register(
        &mut self,
        name: AtomIndex,
        id: RegisteredId,
    ) -> Result<(), NameRegError> {
        self.register_capturing_owner(name, id)
            .map_err(|(reason, _)| reason)
    }

    /// Register while retaining the exact owner observed under the same write
    /// lock when the requested name is already occupied.
    pub(crate) fn register_capturing_owner(
        &mut self,
        name: AtomIndex,
        id: RegisteredId,
    ) -> Result<(), (NameRegError, Option<RegisteredId>)> {
        if let Some(existing) = self.name_to_id.get(&name) {
            return Err((NameRegError::NameAlreadyRegistered, Some(existing.clone())));
        }
        if self.id_to_name.contains_key(&id) {
            return Err((NameRegError::PidAlreadyNamed, None));
        }
        self.name_to_id.insert(name.clone(), id.clone());
        self.id_to_name.insert(id, name);
        Ok(())
    }

    /// Remove the registration for `name`. Returns `true` if it was present.
    ///
    /// OTP: `erts_unregister_name`.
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
    pub(crate) fn unregister_id(&mut self, id: &RegisteredId) -> Option<AtomIndex> {
        if let Some(name) = self.id_to_name.remove(id) {
            self.name_to_id.remove(&name);
            Some(name)
        } else {
            None
        }
    }

    /// Look up the target registered under `name`.
    ///
    /// OTP: `erts_whereis_name_to_id` (returns `am_undefined` when not found).
    pub(crate) fn whereis(&self, name: &AtomIndex) -> Option<RegisteredId> {
        self.name_to_id.get(name).cloned()
    }

    /// The name `id` is registered under, if any (reverse lookup).
    pub(crate) fn name_of(&self, id: &RegisteredId) -> Option<AtomIndex> {
        self.id_to_name.get(id).cloned()
    }

    /// All currently-registered names, order unspecified.
    ///
    /// OTP: `registered_0`.
    pub fn names(&self) -> Vec<AtomIndex> {
        self.name_to_id.keys().cloned().collect()
    }

    /// Snapshot the process-only reverse index under one registry read lock.
    ///
    /// The pairs are returned as a `Vec` rather than a map: `Pid` carries the
    /// VM identity domain, which has interior mutability and is therefore not
    /// a sound hash key. Callers that want an index build one over their own
    /// packed local key.
    pub(crate) fn process_names(&self) -> Vec<(Pid, AtomIndex)> {
        self.id_to_name
            .iter()
            .filter_map(|(id, name)| match id {
                RegisteredId::Pid(pid) => Some((pid.clone(), name.clone())),
                RegisteredId::Port(_) => None,
            })
            .collect()
    }
}
