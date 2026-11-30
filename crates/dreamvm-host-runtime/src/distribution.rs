#![forbid(unsafe_code)]

//! The VM-side pieces a distribution layer needs to run a VM as a node.
//!
//! A distribution node (`dreamvm-cluster`) routes remote signals through the VM's
//! process directory, names its pids with the VM's identity, and sends local
//! funs and `system_logger` reports the way the VM's code server describes
//! them. [`CoreVm::distribution_parts`](crate::CoreVm::distribution_parts)
//! gathers those pieces; [`local_fun_resolver`] and [`system_logger`] build the
//! code-server lookups for any VM that has a `CodeServerView`.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};

use dreamvm_core_actor::PidSlotDirectory;
#[cfg(feature = "beam-core")]
use dreamvm_core_code::{CLOSURE_FLAG_HAS_MOD_ID, FunCode};
#[cfg(feature = "beam-core")]
use dreamvm_core_exec::cluster::CodeServerView;
use dreamvm_core_heap::etf_wire::{
    LocalFunEncoder, LocalFunWireMeta, SharedExportStubMaker, SharedLocalFunResolver, VmIdentity,
};
use dreamvm_core_heap::literal_pool::LiteralSnapshot;
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
use dreamvm_resources::core_resource::CoreResourceOwnerRegistry;

/// Finds the process emulator reports go to (`erlang:system_flag(system_logger, _)`).
pub type SystemLoggerLookup = Arc<dyn Fn() -> Option<RawWord> + Send + Sync>;

/// Returns the VM's current global literal-pool snapshot (`SPACE_LITERAL`).
pub type SharedLiteralResolver = Arc<dyn Fn() -> LiteralSnapshot + Send + Sync>;

/// What a distribution layer attaches to on one VM.
pub struct DistributionParts {
    /// The VM's process directory.
    pub dir: Arc<PidSlotDirectory>,
    /// The VM's atom table.
    pub atoms: Arc<AtomTable>,
    /// The VM's table of remote node identities.
    pub nodes: Arc<NodeIdentityTable>,
    /// The node name and creation the VM runs under.
    pub identity: VmIdentityCell,
    /// Describes a local fun for `NEW_FUN_EXT` on the wire.
    pub local_fun_resolver: SharedLocalFunResolver,
    /// Snapshots the VM's global `SPACE_LITERAL` pool for temporary owners.
    pub literal_resolver: SharedLiteralResolver,
    /// Records a received external fun in the VM's export table.
    pub export_stub_maker: SharedExportStubMaker,
    /// Finds the process emulator reports go to (`erlang:system_flag(system_logger, _)`).
    pub system_logger: SystemLoggerLookup,
    /// The Tokio runtime the VM's network work runs on.
    pub tokio: tokio::runtime::Handle,
}

#[derive(Clone)]
enum IdentityStore {
    #[cfg(feature = "beam-core")]
    Beam(CodeServerView),
    Native(Arc<RwLock<VmIdentity>>),
}

/// The name and creation a VM runs under, shared without holding the VM.
#[derive(Clone)]
pub struct VmIdentityCell {
    dir: Arc<PidSlotDirectory>,
    nodes: Arc<NodeIdentityTable>,
    store: IdentityStore,
    creation: Arc<AtomicU32>,
    owners: Arc<CoreResourceOwnerRegistry>,
}

impl VmIdentityCell {
    #[cfg(feature = "beam-core")]
    pub(crate) const fn new(
        dir: Arc<PidSlotDirectory>,
        nodes: Arc<NodeIdentityTable>,
        code: CodeServerView,
        creation: Arc<AtomicU32>,
        owners: Arc<CoreResourceOwnerRegistry>,
    ) -> Self {
        Self {
            dir,
            nodes,
            store: IdentityStore::Beam(code),
            creation,
            owners,
        }
    }

    pub(crate) fn new_native(
        dir: Arc<PidSlotDirectory>,
        nodes: Arc<NodeIdentityTable>,
        initial: VmIdentity,
        creation: Arc<AtomicU32>,
        owners: Arc<CoreResourceOwnerRegistry>,
    ) -> Self {
        Self {
            dir,
            nodes,
            store: IdentityStore::Native(Arc::new(RwLock::new(initial))),
            creation,
            owners,
        }
    }

    /// The identity processes see now.
    #[must_use]
    pub fn current(&self) -> VmIdentity {
        match &self.store {
            #[cfg(feature = "beam-core")]
            IdentityStore::Beam(code) => code.current().local_vm_identity(),
            IdentityStore::Native(cell) => cell
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        }
    }

    /// Makes BEAM and Rust code run under `identity`: pids, ports, and
    /// references created afterwards carry its creation, and the node table
    /// records it as the local node.
    pub fn adopt(&self, identity: VmIdentity) {
        self.dir.set_local_node_atom(identity.node_atom_id);
        self.nodes.set_local(&identity.node_name, identity.creation);
        self.creation.store(identity.creation, Ordering::Release);
        if let Ok(node_atom) = erly_symbols::Atom::from_utf8(identity.node_name.as_bytes()) {
            self.owners.set_node_identity(node_atom, identity.creation);
        } else {
            self.owners.set_creation(identity.creation);
        }
        match &self.store {
            #[cfg(feature = "beam-core")]
            IdentityStore::Beam(code) => code.current().set_local_vm_identity(identity),
            IdentityStore::Native(cell) => {
                *cell
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = identity;
            }
        }
    }
}

struct NoopLocalFuns;

impl LocalFunEncoder for NoopLocalFuns {
    fn lambda(&self, _flags: u8, _packed: u64) -> Option<LocalFunWireMeta> {
        None
    }

    fn creator(&self) -> Option<RawWord> {
        Some(RawWord::pid(0, 0))
    }
}

/// No-op local-fun wire encoder for pure-Rust native actor VMs without a `CodeServer`.
#[must_use]
pub fn native_local_fun_resolver() -> SharedLocalFunResolver {
    Arc::new(NoopLocalFuns)
}

/// Empty literal-pool snapshot resolver for pure-Rust native actor VMs.
#[must_use]
pub fn native_literal_resolver() -> SharedLiteralResolver {
    Arc::new(LiteralSnapshot::empty)
}

/// No-op export stub maker for pure-Rust native actor VMs.
#[must_use]
pub fn native_export_stub_maker() -> SharedExportStubMaker {
    Arc::new(|_, _, _| {})
}

/// Registered `logger` process lookup for pure-Rust native actor VMs.
#[must_use]
pub fn native_system_logger(dir: Arc<PidSlotDirectory>, atoms: &AtomTable) -> SystemLoggerLookup {
    let logger_atom = atoms.intern("logger");
    Arc::new(move || dir.whereis_name(logger_atom))
}

/// Local funs travel as `NEW_FUN_EXT` with their defining module's lambda
/// metadata and, since OTP 27, the sending node's `init` process as creator.
#[cfg(feature = "beam-core")]
#[must_use]
pub fn local_fun_resolver(code: CodeServerView) -> SharedLocalFunResolver {
    Arc::new(VmLocalFuns(code))
}

#[cfg(feature = "beam-core")]
struct VmLocalFuns(CodeServerView);

#[cfg(feature = "beam-core")]
impl LocalFunEncoder for VmLocalFuns {
    fn lambda(&self, flags: u8, packed: u64) -> Option<LocalFunWireMeta> {
        let code_server = self.0.current();
        let lam_idx = (packed >> 32) as usize;
        let code = if (flags & CLOSURE_FLAG_HAS_MOD_ID) != 0 {
            code_server.fun_code(packed as u32)?
        } else {
            FunCode::Loaded(code_server.get_by_id(code_server.active_id_of(packed as u32)?)?)
        };
        let lam = code.lambdas().get(lam_idx).copied()?;
        Some(LocalFunWireMeta {
            mod_atom: code.module(),
            arity: lam.arity,
            uniq: code.md5(),
            index: lam.index,
            old_index: lam.old_index as i32,
            old_uniq: lam.old_uniq as i32,
        })
    }

    fn creator(&self) -> Option<RawWord> {
        self.0
            .current()
            .boot_init
            .get()
            .copied()
            .or_else(|| Some(RawWord::pid(0, 0)))
    }
}

/// Snapshots the VM's current global literal pool (`CodeServer::global_literals`).
#[cfg(feature = "beam-core")]
#[must_use]
pub fn literal_resolver(code: CodeServerView) -> SharedLiteralResolver {
    Arc::new(move || code.current().global_literals())
}

/// The process emulator reports go to, as the VM's own reports choose it
/// ([`dreamvm_core_exec::system_logger_target`]).
#[cfg(feature = "beam-core")]
#[must_use]
pub fn system_logger(
    code: CodeServerView,
    dir: Arc<PidSlotDirectory>,
    atoms: &AtomTable,
) -> SystemLoggerLookup {
    let logger_atom = atoms.intern("logger");
    Arc::new(move || {
        dreamvm_core_exec::system_logger_target(&code.current(), &dir, logger_atom, None)
    })
}

/// Stages an export stub in `code`'s export table for `m:f/arity` (atom indices) that no
/// loaded module exports and no public BIF provides (`erts_export_get_or_make_stub`).
#[cfg(feature = "beam-core")]
#[must_use]
pub fn export_stub_maker(code: CodeServerView, atoms: Arc<AtomTable>) -> SharedExportStubMaker {
    Arc::new(move |m, f, arity| {
        if let Ok(arity) = u8::try_from(arity)
            && dreamvm_core_bif::registry::CoreBifRegistry::resolve_atoms(&atoms, m, f, arity)
                .is_none()
        {
            code.current().make_export_stub(m, f, arity);
        }
    })
}
