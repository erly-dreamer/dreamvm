//! Narrow VM services that do not require resident-process authority.
//!
//! [`ProcessServices`] is a capability view over the canonical VM identity
//! domain and node-global registered-name table. It deliberately carries no
//! process table, PID directory, resident map, route, run-state, wake, queue,
//! close, or movement authority. In particular, accepting a PID here proves
//! only that its opaque identity belongs to this VM. It does not prove that the
//! PID is live, admitted, resident, or routable.

use dreamvm_bif_traits::LocalPidDomain;
use dreamvm_term::{AtomIndex, Pid, Port, Ref as DreamRef, VmIdentityDomain};

use crate::name_registry::{RegisteredId, SharedNameRegistry};
use crate::table::{NameRegError, RegName};

/// Identity and registered-name services shared by every scheduler in one VM.
///
/// Runtime assembly creates this handle once from the canonical handles held
/// by a [`crate::ProcessTable`] and roots it beside that table. Scheduler hot
/// paths borrow the rooted handle; constructing a BIF context does not clone
/// either underlying `Arc`.
///
/// This type is intentionally unable to answer process-liveness, placement,
/// route, wake, or mailbox questions. Those remain operations on their
/// authoritative owners.
#[derive(Clone)]
pub struct ProcessServices {
    identity_domain: VmIdentityDomain,
    name_registry: SharedNameRegistry,
}

impl ProcessServices {
    pub(crate) fn new(
        identity_domain: VmIdentityDomain,
        name_registry: SharedNameRegistry,
    ) -> Self {
        Self {
            identity_domain,
            name_registry,
        }
    }

    /// Return this VM's canonical identity domain.
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    /// Mint an ordinary reference in this VM's identity domain.
    #[must_use]
    pub fn mint_ref(&self) -> DreamRef {
        mint_ref(&self.identity_domain)
    }

    /// Mint a magic-marked reference in this VM's identity domain.
    #[must_use]
    pub fn mint_magic_ref(&self) -> DreamRef {
        mint_magic_ref(&self.identity_domain)
    }

    /// Return the identity retained by Rustler local-PID handles.
    #[must_use]
    pub fn local_pid_domain(&self) -> LocalPidDomain {
        local_pid_domain(&self.identity_domain)
    }

    /// Return the VM domain's current wire-visible node atom.
    #[must_use]
    pub fn local_node(&self) -> erly_symbols::Atom {
        local_node(&self.identity_domain)
    }

    /// Whether `node` is this VM domain's current wire-visible identity.
    #[must_use]
    pub fn is_local_node(&self, node: &erly_symbols::Atom) -> bool {
        is_local_node(&self.identity_domain, node)
    }

    /// Retain a PID only when its opaque identity belongs to this VM.
    ///
    /// This is an identity check only. A returned PID may be dead, not yet
    /// admitted, migrating, or resident on another scheduler.
    #[must_use]
    pub fn canonical_local_pid(&self, pid: &Pid) -> Option<Pid> {
        canonical_local_pid(&self.identity_domain, pid)
    }

    /// Remove the target registered under `name`.
    #[must_use]
    pub fn unregister_name(&self, name: &AtomIndex) -> bool {
        unregister_name(&self.name_registry, name)
    }

    /// Look up the process or port registered under `name`.
    #[must_use]
    pub fn whereis_name(&self, name: &AtomIndex) -> Option<RegName> {
        whereis_name(&self.name_registry, name)
    }

    /// Look up the name registered by `pid`.
    #[must_use]
    pub fn name_of_pid(&self, pid: &Pid) -> Option<AtomIndex> {
        name_of_pid(&self.identity_domain, &self.name_registry, pid)
    }

    /// Look up the name registered by `port`.
    #[must_use]
    pub fn name_of_port(&self, port: &Port) -> Option<AtomIndex> {
        name_of_port(&self.identity_domain, &self.name_registry, port)
    }

    /// Remove the name held by `port`, returning it when present.
    #[must_use]
    pub fn unregister_port(&self, port: &Port) -> Option<AtomIndex> {
        unregister_port(&self.identity_domain, &self.name_registry, port)
    }

    /// Return all currently registered canonical atoms.
    #[must_use]
    pub fn registered_atoms(&self) -> Vec<erly_symbols::Atom> {
        registered_atoms(&self.name_registry)
    }
}

pub(crate) fn mint_ref(identity_domain: &VmIdentityDomain) -> DreamRef {
    let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
    identity_domain
        .mint_ref(words)
        .expect("reference counter words satisfy OTP bounds")
}

pub(crate) fn mint_magic_ref(identity_domain: &VmIdentityDomain) -> DreamRef {
    let words = dreamvm_term::magic_ref_counter_words(dreamvm_term::next_ref_counter());
    identity_domain
        .mint_magic_ref(words)
        .expect("magic-reference counter words satisfy OTP bounds")
}

pub(crate) fn local_pid_domain(identity_domain: &VmIdentityDomain) -> LocalPidDomain {
    LocalPidDomain::from_vm_domain(identity_domain.clone())
}

pub(crate) fn local_node(identity_domain: &VmIdentityDomain) -> erly_symbols::Atom {
    identity_domain.wire_identity().atom().clone()
}

pub(crate) fn is_local_node(identity_domain: &VmIdentityDomain, node: &erly_symbols::Atom) -> bool {
    node == &local_node(identity_domain)
}

pub(crate) fn canonical_local_pid(identity_domain: &VmIdentityDomain, pid: &Pid) -> Option<Pid> {
    pid.local_parts(identity_domain)?;
    Some(pid.clone())
}

pub(crate) fn registered_name(
    identity_domain: &VmIdentityDomain,
    name_registry: &SharedNameRegistry,
    pid: &Pid,
) -> Option<erly_symbols::Atom> {
    name_of_pid(identity_domain, name_registry, pid).map(|name| name.atom().clone())
}

pub(crate) fn register_port(
    identity_domain: &VmIdentityDomain,
    name_registry: &SharedNameRegistry,
    name: AtomIndex,
    port: Port,
) -> Result<(), NameRegError> {
    if port.local_parts(identity_domain).is_none() {
        return Err(NameRegError::ProcessNotAlive);
    }
    name_registry
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .register(name, RegisteredId::Port(port))
}

pub(crate) fn unregister_name(name_registry: &SharedNameRegistry, name: &AtomIndex) -> bool {
    name_registry
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .unregister(name)
}

pub(crate) fn whereis_name(
    name_registry: &SharedNameRegistry,
    name: &AtomIndex,
) -> Option<RegName> {
    match name_registry
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .whereis(name)?
    {
        RegisteredId::Pid(pid) => Some(RegName::Pid(pid)),
        RegisteredId::Port(port) => Some(RegName::Port(port)),
    }
}

pub(crate) fn name_of_pid(
    identity_domain: &VmIdentityDomain,
    name_registry: &SharedNameRegistry,
    pid: &Pid,
) -> Option<AtomIndex> {
    pid.local_parts(identity_domain)?;
    name_registry
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .name_of(&RegisteredId::Pid(pid.clone()))
}

pub(crate) fn name_of_port(
    identity_domain: &VmIdentityDomain,
    name_registry: &SharedNameRegistry,
    port: &Port,
) -> Option<AtomIndex> {
    port.local_parts(identity_domain)?;
    name_registry
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .name_of(&RegisteredId::Port(port.clone()))
}

pub(crate) fn unregister_port(
    identity_domain: &VmIdentityDomain,
    name_registry: &SharedNameRegistry,
    port: &Port,
) -> Option<AtomIndex> {
    port.local_parts(identity_domain)?;
    name_registry
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .unregister_id(&RegisteredId::Port(port.clone()))
}

pub(crate) fn registered_names(name_registry: &SharedNameRegistry) -> Vec<AtomIndex> {
    name_registry
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .names()
}

pub(crate) fn registered_atoms(name_registry: &SharedNameRegistry) -> Vec<erly_symbols::Atom> {
    registered_names(name_registry)
        .iter()
        .map(|name| name.atom().clone())
        .collect()
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;

    use super::*;
    use crate::{ProcessTable, SpawnOpts};

    fn assert_narrow_authority_shape(services: ProcessServices) {
        let ProcessServices {
            identity_domain,
            name_registry,
        } = services;
        let _: VmIdentityDomain = identity_domain;
        let _: SharedNameRegistry = name_registry;
    }

    #[test]
    fn services_share_registry_without_resident_authority() {
        let atoms = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atoms));
        let services = table.process_services();
        let pid = table.spawn(SpawnOpts::default());
        let name = atoms.intern("service_target").unwrap();

        assert_narrow_authority_shape(services.clone());
        table.register_name(name.clone(), pid.clone()).unwrap();

        assert_eq!(
            services.whereis_name(&name),
            Some(RegName::Pid(pid)),
            "the service must view the canonical shared registry"
        );
        assert!(services.unregister_name(&name));
        assert_eq!(table.whereis_name(&name), None);
    }

    #[test]
    fn canonicalization_validates_identity_without_inferring_liveness() {
        let table = ProcessTable::new(Arc::new(AtomTable::default()));
        let services = table.process_services();
        let dead = table
            .identity_domain()
            .mint_pid(9_001, 0)
            .expect("valid same-VM pid");
        let source_erased = Pid::external(dead.to_erly());

        assert!(!table.is_alive_observed(&dead));
        assert_eq!(services.canonical_local_pid(&dead), Some(dead));
        assert_eq!(services.canonical_local_pid(&source_erased), None);
    }
}
