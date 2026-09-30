//! Exact-VM operations for an admitted dirty Rustler NIF.
//!
//! This module is compatibility plumbing, not a second native API. The
//! dispatch table mints a borrowed admission token only after the selected
//! registration is known to be a Rustler dirty NIF. The admitted runner then
//! owns the sole VM-state clone and worker launch. Generated code receives
//! only a call-bounded view with the narrow atom, reference, ETF, caller,
//! process-query, and process-effect verbs Rustler exposes from a dirty
//! environment. Read and effect authority remain structurally separate.
//!
//! This public-but-hidden module is a trusted cross-crate ABI between DREAM's
//! proc macros, Rustler shim, BIF table, and scheduler. It is not a hostile
//! native-code boundary: Rust cannot authenticate that an inventory row came
//! from a proc macro, so a crate which deliberately depends on implementation
//! components can reproduce generated registration data. The supported
//! Rustler and `dreamvm-native` facades expose no VM binder or authority
//! constructor. Even at this ABI, the actual VM `Arc` and admission-token
//! constructors remain private and the higher-ranked worker borrow cannot be
//! retained by safe code.

use std::sync::Arc;

use dreamvm_atom_table::{AtomTable, AtomTableError};
use dreamvm_bif_traits::{ExportLookup, LocalPidDomain};

use dreamvm_term::{Pid, Ref, Term, VmIdentityDomain};
use erly_symbols::Atom;

pub(crate) struct DirtyRustlerVm {
    atom_table: Arc<AtomTable>,
    export_lookup: Arc<dyn ExportLookup>,
    identity_domain: VmIdentityDomain,
    process: Option<DirtyRustlerProcess>,
}

struct DirtyRustlerProcess {
    queries: Arc<dyn RustlerDirtyProcessQueries>,
    effects: Option<Arc<dyn RustlerDirtyProcessEffects>>,
}

/// The scheduler query route closed before a dirty worker received its reply.
///
/// The field is private because callers may observe route closure but must not
/// fabricate scheduler-specific failure details.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub struct RustlerDirtyProcessQueryError(());

impl RustlerDirtyProcessQueryError {
    /// Construct the opaque route-closure error at the scheduler adapter.
    #[doc(hidden)]
    pub const fn route_closed() -> Self {
        Self(())
    }
}

/// Scheduler-owned reads available to one admitted dirty Rustler call.
///
/// This is a runtime assembly seam, not an application capability. The
/// scheduler implements it with its authoritative query channel, so a dirty
/// worker never borrows ProcessState, the resident Store, or a process `Env`.
#[doc(hidden)]
pub trait RustlerDirtyProcessQueries: Send + Sync {
    /// Convert a pid naming this VM to its canonical local identity.
    fn canonical_local_pid(&self, pid: &Pid) -> Result<Option<Pid>, RustlerDirtyProcessQueryError>;

    /// Read liveness from the pid's authoritative scheduler.
    fn is_process_alive(&self, pid: &Pid) -> Result<bool, RustlerDirtyProcessQueryError>;

    /// Resolve a registered process name.
    fn whereis_pid(&self, name: &Atom) -> Result<Option<Pid>, RustlerDirtyProcessQueryError>;
}

/// The scheduler effect route closed before a dirty worker received its reply.
///
/// The field is private because callers may observe route closure but must not
/// fabricate scheduler-specific failure details.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub struct RustlerDirtyProcessEffectError(());

impl RustlerDirtyProcessEffectError {
    /// Construct the opaque route-closure error at the scheduler adapter.
    #[doc(hidden)]
    pub const fn route_closed() -> Self {
        Self(())
    }
}

/// Scheduler-owned effects available to one admitted dirty Rustler call.
///
/// This capability is deliberately distinct from
/// [`RustlerDirtyProcessQueries`]. It submits only Rustler's synchronous local
/// NIF-send operation; a dirty worker never receives a process environment,
/// resident authority, or general host-operation sender.
#[doc(hidden)]
pub trait RustlerDirtyProcessEffects: Send + Sync {
    /// Send one detached message through the caller's authoritative scheduler.
    fn nif_send(
        &self,
        caller: &Pid,
        target: &Pid,
        msg: Term,
    ) -> Result<bool, RustlerDirtyProcessEffectError>;

    /// Send one source-free selected call-arena root through the caller's
    /// authoritative scheduler.
    fn nif_send_selected(
        &self,
        caller: &Pid,
        target: &Pid,
        msg: Arc<dreamvm_bif_traits::NifCallTermDocument>,
    ) -> Result<bool, RustlerDirtyProcessEffectError>;
}

/// Borrowed proof that one marked dispatch was admitted by its exact VM.
///
/// The fields are private and the type is intentionally neither `Clone` nor
/// `Copy`. Only [`crate::BifTable`] can construct it.
#[doc(hidden)]
pub struct RustlerDirtyDispatch<'dispatch> {
    vm: &'dispatch Arc<DirtyRustlerVm>,
    caller: Option<&'dispatch Pid>,
    loaded_resource_call: Option<dreamvm_resources::LoadedResourceCallCapability>,
}

impl<'dispatch> RustlerDirtyDispatch<'dispatch> {
    pub(crate) fn new(
        vm: &'dispatch Arc<DirtyRustlerVm>,
        caller: Option<&'dispatch Pid>,
        loaded_resource_call: Option<dreamvm_resources::LoadedResourceCallCapability>,
    ) -> Self {
        Self {
            vm,
            caller,
            loaded_resource_call,
        }
    }
}

/// Call-bounded exact-VM verbs available inside one admitted worker.
///
/// The private field prevents construction outside this module. The lifetime
/// is introduced by the default provider's `run_admitted` higher-ranked
/// callback, so safe generated or application code cannot retain this value
/// after the worker call returns.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct RustlerDirtyVm<'call> {
    vm: &'call DirtyRustlerVm,
    caller: Option<&'call Pid>,
}

impl<'call> RustlerDirtyVm<'call> {
    /// Admit a UTF-8 atom name into this exact VM.
    #[doc(hidden)]
    pub fn intern_atom(self, name: &str) -> Result<Term, AtomTableError> {
        self.vm.atom_table.intern(name).map(Term::atom_indexed)
    }

    /// Admit a Latin-1 atom name into this exact VM.
    #[doc(hidden)]
    pub fn intern_atom_latin1(self, bytes: &[u8]) -> Result<Atom, AtomTableError> {
        self.vm
            .atom_table
            .intern_latin1(bytes)
            .map(|atom| atom.atom().clone())
    }

    /// Look up a Latin-1 atom without admission in this exact VM.
    #[doc(hidden)]
    pub fn existing_atom_latin1(self, bytes: &[u8]) -> Option<Atom> {
        self.vm
            .atom_table
            .existing_latin1(bytes)
            .map(|atom| atom.atom().clone())
    }

    /// Mint a reference in DREAM's current VM allocator space.
    #[doc(hidden)]
    pub fn make_ref(self) -> Ref {
        let counter = dreamvm_term::next_ref_counter();
        let words = dreamvm_term::ref_counter_words(counter);
        self.vm
            .identity_domain
            .mint_ref(words)
            .expect("fresh dirty Rustler ref uses valid allocator fields")
    }

    /// Decode one portable ETF prefix against this exact VM.
    #[doc(hidden)]
    pub fn decode_external_term(self, data: &[u8], safe: bool) -> Option<(Term, usize)> {
        crate::decode_nif_external_term(
            data,
            safe,
            &self.vm.atom_table,
            Some(self.vm.export_lookup.as_ref()),
            &self.vm.identity_domain,
        )
    }

    fn process(self) -> &'call DirtyRustlerProcess {
        self.vm
            .process
            .as_ref()
            .expect("dirty Rustler process operation requires a scheduler query binding")
    }

    /// Return the pid whose invocation admitted this dirty call.
    #[doc(hidden)]
    pub fn caller_pid(self) -> Pid {
        self.caller
            .expect("dirty Rustler process operation requires a scheduled process caller")
            .clone()
    }

    /// Return the exact VM domain carried by local pid handles.
    #[doc(hidden)]
    pub fn local_pid_domain(self) -> LocalPidDomain {
        LocalPidDomain::from_vm_domain(self.vm.identity_domain.clone())
    }

    /// Convert a pid naming this VM to its canonical local identity.
    #[doc(hidden)]
    pub fn canonical_local_pid(self, pid: &Pid) -> Option<Pid> {
        self.process()
            .queries
            .canonical_local_pid(pid)
            .expect("dirty Rustler local-pid query route stopped")
    }

    /// Read local-process liveness from the scheduler-owned resident authority.
    #[doc(hidden)]
    pub fn is_process_alive(self, pid: &Pid) -> bool {
        self.process()
            .queries
            .is_process_alive(pid)
            .expect("dirty Rustler liveness query route stopped")
    }

    /// Resolve a process-only registered name.
    #[doc(hidden)]
    pub fn whereis_pid(self, name: &Atom) -> Option<Pid> {
        self.process()
            .queries
            .whereis_pid(name)
            .expect("dirty Rustler name query route stopped")
    }

    /// Whether this admitted process call carries the NIF-send effect.
    ///
    /// Generated compatibility code uses this to reject unsupported dirty
    /// sends before running the application message encoder.
    #[doc(hidden)]
    pub fn supports_nif_send(self) -> bool {
        self.caller.is_some() && self.process().effects.is_some()
    }

    /// Submit one Rustler NIF send to the caller's scheduler.
    #[doc(hidden)]
    pub fn nif_send(self, target: &Pid, msg: Term) -> bool {
        let process = self.process();
        process
            .effects
            .as_ref()
            .expect("dirty Rustler NIF send requires scheduler effect authority")
            .nif_send(
                self.caller
                    .expect("dirty Rustler NIF send requires a scheduled process caller"),
                target,
                msg,
            )
            .expect("dirty Rustler NIF-send effect route stopped")
    }

    /// Submit one selected call-arena root without materializing an owning
    /// DREAM term on the dirty worker.
    #[doc(hidden)]
    pub fn nif_send_selected(
        self,
        target: &Pid,
        msg: Arc<dreamvm_bif_traits::NifCallTermDocument>,
    ) -> bool {
        let process = self.process();
        process
            .effects
            .as_ref()
            .expect("dirty Rustler NIF send requires scheduler effect authority")
            .nif_send_selected(
                self.caller
                    .expect("dirty Rustler NIF send requires a scheduled process caller"),
                target,
                msg,
            )
            .expect("dirty Rustler NIF-send effect route stopped")
    }
}

pub(crate) fn bind(
    atom_table: Arc<AtomTable>,
    export_lookup: Arc<dyn ExportLookup>,
    identity_domain: VmIdentityDomain,
) -> Arc<DirtyRustlerVm> {
    Arc::new(DirtyRustlerVm {
        atom_table,
        export_lookup,
        identity_domain,
        process: None,
    })
}

pub(crate) fn bind_process(
    vm: &mut Arc<DirtyRustlerVm>,
    queries: Arc<dyn RustlerDirtyProcessQueries>,
) {
    let vm = Arc::get_mut(vm)
        .expect("dirty Rustler process queries must bind before the BIF table is shared");
    vm.process = Some(DirtyRustlerProcess {
        queries,
        effects: None,
    });
}

pub(crate) fn bind_process_effects(
    vm: &mut Arc<DirtyRustlerVm>,
    effects: Arc<dyn RustlerDirtyProcessEffects>,
) {
    let vm = Arc::get_mut(vm)
        .expect("dirty Rustler process effects must bind before the BIF table is shared");
    let process = vm
        .process
        .as_mut()
        .expect("dirty Rustler process queries must bind before process effects");
    process.effects = Some(effects);
}
