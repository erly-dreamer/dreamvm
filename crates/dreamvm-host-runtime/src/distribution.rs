//! The VM-side pieces a distribution layer needs to run a VM as a node.
//!
//! A distribution node (`dreamvm-node`) routes remote signals through the VM's
//! process directory, names its pids with the VM's identity, and sends local
//! funs and `system_logger` reports the way the VM's code server describes
//! them. [`CoreVm::distribution_parts`](crate::CoreVm::distribution_parts)
//! gathers those pieces; [`local_fun_resolver`] and [`system_logger`] build the
//! code-server lookups for any VM that has a [`CodeServerView`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use dreamvm_core_actor::PidSlotDirectory;
use dreamvm_core_code::{CLOSURE_FLAG_HAS_MOD_ID, FunCode};
use dreamvm_core_exec::cluster::CodeServerView;
use dreamvm_core_heap::etf_wire::{
    LocalFunEncoder, LocalFunWireMeta, SharedExportStubMaker, SharedLocalFunResolver, VmIdentity,
};
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
use dreamvm_resources::core_resource::CoreResourceOwnerRegistry;

/// Finds the process `erlang:system_logger/1` names.
pub type SystemLoggerLookup = Arc<dyn Fn() -> Option<RawWord> + Send + Sync>;

/// Returns the VM's current global literal-pool snapshot (`SPACE_LITERAL`).
pub type SharedLiteralResolver =
    Arc<dyn Fn() -> dreamvm_core_heap::literal_pool::LiteralSnapshot + Send + Sync>;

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
    /// Finds the process `erlang:system_logger/1` names.
    pub system_logger: SystemLoggerLookup,
    /// The Tokio runtime the VM's network work runs on.
    pub tokio: tokio::runtime::Handle,
}

/// The name and creation a VM runs under, shared without holding the VM.
#[derive(Clone)]
pub struct VmIdentityCell {
    dir: Arc<PidSlotDirectory>,
    code: CodeServerView,
    creation: Arc<AtomicU32>,
    owners: Arc<CoreResourceOwnerRegistry>,
}

impl VmIdentityCell {
    pub(crate) const fn new(
        dir: Arc<PidSlotDirectory>,
        code: CodeServerView,
        creation: Arc<AtomicU32>,
        owners: Arc<CoreResourceOwnerRegistry>,
    ) -> Self {
        Self {
            dir,
            code,
            creation,
            owners,
        }
    }

    /// The identity BEAM code sees now.
    #[must_use]
    pub fn current(&self) -> VmIdentity {
        self.code.current().local_vm_identity()
    }

    /// Makes BEAM and Rust code run under `identity`: pids, ports, and
    /// references created afterwards carry its creation.
    ///
    /// The VM keeps the node name it booted with for its Rust-side
    /// [`Node::name`](crate::Node::name); a distribution layer adopts a new
    /// creation for that name, as EPMD registration assigns one.
    pub fn adopt(&self, identity: VmIdentity) {
        self.dir.set_local_node_atom(identity.node_atom_id);
        self.creation.store(identity.creation, Ordering::Release);
        if let Ok(node_atom) = erly_symbols::Atom::from_utf8(identity.node_name.as_bytes()) {
            self.owners.set_node_identity(node_atom, identity.creation);
        } else {
            self.owners.set_creation(identity.creation);
        }
        self.code.current().set_local_vm_identity(identity);
    }
}

/// Local funs travel as `NEW_FUN_EXT` with their defining module's lambda
/// metadata and, since OTP 27, the sending node's `init` process as creator
/// (`erts/emulator/beam/external.c`).
#[must_use]
pub fn local_fun_resolver(code: CodeServerView) -> SharedLocalFunResolver {
    Arc::new(VmLocalFuns(code))
}

struct VmLocalFuns(CodeServerView);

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
#[must_use]
pub fn literal_resolver(code: CodeServerView) -> SharedLiteralResolver {
    Arc::new(move || code.current().global_literals())
}

/// The process `erlang:system_logger/1` names: the registered `logger` unless
/// BEAM code chose another.
#[must_use]
pub fn system_logger(
    code: CodeServerView,
    dir: Arc<PidSlotDirectory>,
    atoms: &AtomTable,
) -> SystemLoggerLookup {
    let logger_atom = atoms.intern("logger");
    Arc::new(move || {
        let configured = code.current().system_logger.load(Ordering::Acquire);
        match RawWord(configured) {
            _ if configured == 0 => dir.whereis_name(logger_atom),
            w if w.as_pid().is_some() => Some(w),
            w => w.as_atom().and_then(|name| dir.whereis_name(name)),
        }
    })
}

/// Stages an export stub in `code`'s export table for `m:f/arity` (atom indices) that no
/// loaded module exports and no public BIF provides (`erts_export_get_or_make_stub`).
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
