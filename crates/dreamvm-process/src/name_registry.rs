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
//! DREAM runs N scheduler threads, each owning its own ResidentStore for the
//! pids homed there. The name registry must not be split that way: a name
//! registered by a process homed on scheduler A must be visible to a `whereis`
//! running on scheduler B. Pids resolve through their resident directory;
//! names have no home encoding, so the registry itself must be shared.
//!
//! This type holds the two maps (`name_to_id` forward + `id_to_name` reverse)
//! and the BEAM invariants over them. Sibling ProcessState service handles share
//! one instance behind an `Arc<RwLock<_>>` ([`SharedNameRegistry`]) installed at
//! sibling construction. The whole check-then-insert of `register` runs under a
//! single write lock, so the read-modify-write is atomic across scheduler
//! threads, the consistency the kernel/mnesia startup burst needs. Standalone
//! `ProcessTable` reference backends use the same shared handle type.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use dreamvm_term::{AtomIndex, Pid, Port};

use crate::table::NameRegError;

/// Proven-local registry identity admitted only after the resident owner, or a
/// standalone ProcessTable reference backend, validates the wrapper against
/// its VM identity domain.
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

/// The shared handle every sibling ProcessState service owns. Cloning it is a
/// cheap `Arc::clone`; all clones observe one another's writes under the lock.
pub type SharedNameRegistry = Arc<RwLock<NameRegistry>>;

/// Create a fresh, empty shared registry.
///
/// Standalone `ProcessTable` constructors call this for their reference
/// backend. Scheduler assembly creates one for the primary ProcessState and
/// clones that handle into every sibling.
pub fn new_shared() -> SharedNameRegistry {
    Arc::new(RwLock::new(NameRegistry::default()))
}

/// One selected name operation, carrying only canonical identity metadata.
#[doc(hidden)]
pub enum SelectedNameRegistryOperation {
    Register {
        name: AtomIndex,
        target: crate::RegName,
    },
    Unregister {
        name: AtomIndex,
    },
}

/// A selected registration adjudication before any visible mutation.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedNameRegistryRejection {
    Cause(dreamvm_bif_traits::RegisterCause),
    MissingName,
    Resource,
    PortAuthorityUnavailable,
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

    /// Prepare the terminal under the sole registry write lock, then publish.
    ///
    /// `alive` is observed under that same lock by the resident backend. The
    /// callback receives no registry borrow and cannot retain the guard. Both
    /// map allocations precede the callback; refusal or unwind leaves the
    /// visible registration unchanged.
    #[doc(hidden)]
    pub fn selected_register(
        &mut self,
        name: AtomIndex,
        target: crate::RegName,
        alive: bool,
        terminal: &mut dyn FnMut(Result<crate::RegName, SelectedNameRegistryRejection>) -> bool,
    ) -> bool {
        use dreamvm_bif_traits::RegisterCause;
        let id = match &target {
            crate::RegName::Pid(pid) => RegisteredId::Pid(pid.clone()),
            crate::RegName::Port(port) => RegisteredId::Port(port.clone()),
        };
        let rejection = if !alive {
            Some(SelectedNameRegistryRejection::Cause(match &target {
                crate::RegName::Pid(_) => RegisterCause::NotAlive,
                crate::RegName::Port(_) => RegisterCause::None,
            }))
        } else if self.id_to_name.contains_key(&id) {
            Some(SelectedNameRegistryRejection::Cause(
                RegisterCause::RegisteredName,
            ))
        } else if self.name_to_id.contains_key(&name) {
            Some(SelectedNameRegistryRejection::Cause(RegisterCause::None))
        } else if self.name_to_id.try_reserve(1).is_err() || self.id_to_name.try_reserve(1).is_err()
        {
            Some(SelectedNameRegistryRejection::Resource)
        } else {
            None
        };
        if let Some(rejection) = rejection {
            terminal(Err(rejection));
            return false;
        }
        if !terminal(Ok(target)) {
            return false;
        }
        self.name_to_id.insert(name.clone(), id.clone());
        self.id_to_name.insert(id, name);
        true
    }

    /// Remove exactly the owner adjudicated under the sole write lock.
    #[doc(hidden)]
    pub fn selected_unregister(
        &mut self,
        name: &AtomIndex,
        terminal: &mut dyn FnMut(Result<crate::RegName, SelectedNameRegistryRejection>) -> bool,
    ) -> bool {
        let Some(id) = self.name_to_id.get(name) else {
            terminal(Err(SelectedNameRegistryRejection::MissingName));
            return false;
        };
        let target = match id {
            RegisteredId::Pid(pid) => crate::RegName::Pid(pid.clone()),
            RegisteredId::Port(port) => crate::RegName::Port(port.clone()),
        };
        if !terminal(Ok(target)) {
            return false;
        }
        self.unregister(name)
    }

    /// Snapshot canonical atoms without exposing registry storage.
    #[doc(hidden)]
    pub fn selected_atoms(&self) -> Result<Vec<erly_symbols::Atom>, SelectedNameRegistryRejection> {
        let mut names = Vec::new();
        names
            .try_reserve_exact(self.name_to_id.len())
            .map_err(|_| SelectedNameRegistryRejection::Resource)?;
        names.extend(self.name_to_id.keys().map(|name| name.atom().clone()));
        Ok(names)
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
    pub(crate) fn whereis<Q>(&self, name: &Q) -> Option<RegisteredId>
    where
        AtomIndex: Borrow<Q>,
        Q: Eq + std::hash::Hash + ?Sized,
    {
        self.name_to_id.get(name).cloned()
    }

    /// The name `id` is registered under, if any (reverse lookup).
    pub(crate) fn name_of(&self, id: &RegisteredId) -> Option<AtomIndex> {
        self.id_to_name.get(id).cloned()
    }

    /// Borrow the original canonical reverse name for an exact Port.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_port_name(&self, port: &Port) -> Option<AtomIndex> {
        self.name_of(&RegisteredId::Port(port.clone()))
    }

    /// All currently-registered names, order unspecified.
    ///
    /// OTP: `registered_0`.
    pub fn names(&self) -> Vec<AtomIndex> {
        self.name_to_id.keys().cloned().collect()
    }

    /// Snapshot all registered canonical atoms in unspecified order.
    pub(crate) fn atoms(&self) -> Vec<erly_symbols::Atom> {
        self.name_to_id
            .keys()
            .map(|name| name.atom().clone())
            .collect()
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

#[cfg(test)]
mod selected_tests {
    use super::*;
    use dreamvm_bif_traits::RegisterCause;
    use dreamvm_term::VmIdentityDomain;
    use erly_symbols::Atom;

    #[test]
    fn selected_name_transaction_refusal_and_unwind_preserve_both_indexes() {
        let domain = VmIdentityDomain::new();
        let pid = domain.mint_pid(23, 0).expect("local identity");
        let target = crate::RegName::Pid(pid.clone());
        let name = AtomIndex::pack(Atom::known("selected_transaction_name"), 0, 0);
        let mut registry = NameRegistry::default();
        assert!(
            !registry.selected_register(name.clone(), target.clone(), true, &mut |decision| {
                assert_eq!(decision, Ok(target.clone()));
                false
            })
        );
        assert!(registry.whereis(&name).is_none());
        assert!(registry.name_of(&RegisteredId::Pid(pid.clone())).is_none());
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                registry.selected_register(name.clone(), target.clone(), true, &mut |_| {
                    panic!("terminal preparation unwinds")
                });
            }))
            .is_err()
        );
        assert!(registry.whereis(&name).is_none());
        assert!(registry.name_of(&RegisteredId::Pid(pid.clone())).is_none());
        assert!(registry.selected_register(name.clone(), target.clone(), true, &mut |_| true));
        assert!(!registry.selected_unregister(&name, &mut |decision| {
            assert_eq!(decision, Ok(target.clone()));
            false
        }));
        assert_eq!(
            registry.whereis(&name),
            Some(RegisteredId::Pid(pid.clone()))
        );
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                registry
                    .selected_unregister(&name, &mut |_| panic!("terminal preparation unwinds"));
            }))
            .is_err()
        );
        assert_eq!(
            registry.name_of(&RegisteredId::Pid(pid.clone())),
            Some(name.clone())
        );
        assert!(registry.selected_unregister(&name, &mut |_| true));
        assert!(registry.whereis(&name).is_none());
        assert!(registry.name_of(&RegisteredId::Pid(pid)).is_none());
    }

    #[test]
    fn selected_registration_cause_checks_liveness_then_target_then_name() {
        let domain = VmIdentityDomain::new();
        let first = domain.mint_pid(24, 0).expect("first local identity");
        let second = domain.mint_pid(25, 0).expect("second local identity");
        let first_name = AtomIndex::pack(Atom::known("selected_first_name"), 0, 0);
        let second_name = AtomIndex::pack(Atom::known("selected_second_name"), 0, 0);
        let mut registry = NameRegistry::default();
        assert!(registry.selected_register(
            first_name.clone(),
            crate::RegName::Pid(first.clone()),
            true,
            &mut |_| true
        ));
        assert!(registry.selected_register(
            second_name,
            crate::RegName::Pid(second.clone()),
            true,
            &mut |_| true
        ));
        let mut observations = Vec::new();
        assert!(!registry.selected_register(
            first_name.clone(),
            crate::RegName::Pid(second.clone()),
            true,
            &mut |decision| {
                observations.push(decision);
                true
            }
        ));
        assert_eq!(
            observations,
            [Err(SelectedNameRegistryRejection::Cause(
                RegisterCause::RegisteredName
            ))]
        );
        observations.clear();
        assert!(!registry.selected_register(
            first_name.clone(),
            crate::RegName::Pid(second),
            false,
            &mut |decision| {
                observations.push(decision);
                true
            }
        ));
        assert_eq!(
            observations,
            [Err(SelectedNameRegistryRejection::Cause(
                RegisterCause::NotAlive
            ))]
        );
        assert_eq!(
            registry.whereis(&first_name),
            Some(RegisteredId::Pid(first))
        );
    }

    #[test]
    fn registered_name_lookup_borrows_the_canonical_atom() {
        let domain = VmIdentityDomain::new();
        let pid = domain.mint_pid(26, 0).expect("local identity");
        let atom = Atom::known("borrowed_name_lookup");
        let packed = AtomIndex::pack(atom.clone(), 17, 9);
        let mut registry = NameRegistry::default();
        registry
            .register(packed, RegisteredId::Pid(pid.clone()))
            .expect("unique registration");

        assert_eq!(registry.whereis(&atom), Some(RegisteredId::Pid(pid)));
    }
}
