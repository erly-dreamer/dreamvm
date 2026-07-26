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
use dreamvm_bif_traits::LocalPidDomain;
use dreamvm_error::{Exception, NativeOutcome, OffHeapException};
use dreamvm_term::{OffHeapTerm, Term};
use erly_symbols::{Atom, Pid, Ref};

use crate::ExportRegistry;

pub(crate) struct DirtyRustlerVm {
    atom_table: Arc<AtomTable>,
    export_registry: Arc<ExportRegistry>,
    /// Interim allocator identity matching every current DREAM reference
    /// source. ADR 0040 replaces this snapshot with `VmIdentityDomain`; do not
    /// treat it as the final per-VM provenance model.
    local_allocator_node: Atom,
    process: Option<DirtyRustlerProcess>,
}

struct DirtyRustlerProcess {
    queries: Arc<dyn RustlerDirtyProcessQueries>,
    effects: Option<Arc<dyn RustlerDirtyProcessEffects>>,
    local_pid_domain: LocalPidDomain,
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
/// worker never borrows a `ProcessTable` or a process `Env`.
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
/// process table, or general host-operation sender.
#[doc(hidden)]
pub trait RustlerDirtyProcessEffects: Send + Sync {
    /// Send one detached message through the caller's authoritative scheduler.
    fn nif_send(
        &self,
        caller: &Pid,
        target: &Pid,
        msg: Term,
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
/// is introduced by [`run_admitted`]'s higher-ranked callback, so safe
/// generated or application code cannot retain this value after the worker
/// call returns.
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
        let (lo, hi) = dreamvm_term::ref_counter_words(counter);
        Ref::new(self.vm.local_allocator_node.clone(), 0, &[lo, hi, 0])
            .expect("fresh dirty Rustler ref uses valid allocator fields")
    }

    /// Decode one portable ETF prefix against this exact VM.
    #[doc(hidden)]
    pub fn decode_external_term(self, data: &[u8], safe: bool) -> Option<(Term, usize)> {
        crate::decode_nif_external_term(
            data,
            safe,
            &self.vm.atom_table,
            Some(self.vm.export_registry.as_ref()),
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
        self.process().local_pid_domain.clone()
    }

    /// Convert a pid naming this VM to its canonical local identity.
    #[doc(hidden)]
    pub fn canonical_local_pid(self, pid: &Pid) -> Option<Pid> {
        self.process()
            .queries
            .canonical_local_pid(pid)
            .expect("dirty Rustler local-pid query route stopped")
    }

    /// Read local-process liveness from the scheduler-owned process table.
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
}

/// Higher-ranked companion called only for a marked Rustler dirty registration.
#[doc(hidden)]
pub type RustlerDirtyBifFn =
    for<'dispatch> fn(RustlerDirtyDispatch<'dispatch>, &[Term]) -> NativeOutcome;

/// Link-time companion for one generated Rustler dirty registration.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct RustlerDirtyRegistration {
    /// BEAM module.
    pub module: &'static str,
    /// BEAM function.
    pub function: &'static str,
    /// BEAM arity.
    pub arity: u32,
    /// Base BIF function emitted by the same macro expansion.
    pub base_func: dreamvm_error::BifFn,
    /// Cargo package that emitted both registrations.
    pub native_impl: &'static str,
    /// Rust module that emitted both registrations.
    pub origin: &'static str,
    /// Admission-aware generated companion.
    pub func: RustlerDirtyBifFn,
}

inventory::collect!(RustlerDirtyRegistration);

pub(crate) fn bind(
    atom_table: Arc<AtomTable>,
    export_registry: Arc<ExportRegistry>,
    local_allocator_node: Atom,
) -> Arc<DirtyRustlerVm> {
    Arc::new(DirtyRustlerVm {
        atom_table,
        export_registry,
        local_allocator_node,
        process: None,
    })
}

pub(crate) fn bind_process(
    vm: &mut Arc<DirtyRustlerVm>,
    queries: Arc<dyn RustlerDirtyProcessQueries>,
    local_pid_domain: LocalPidDomain,
) {
    let vm = Arc::get_mut(vm)
        .expect("dirty Rustler process queries must bind before the BIF table is shared");
    vm.process = Some(DirtyRustlerProcess {
        queries,
        effects: None,
        local_pid_domain,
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

/// Run one admitted Rustler dirty body to completion.
///
/// This is the only function that clones the exact VM state and starts a
/// worker. The work callback is higher-ranked over the VM borrow, preventing
/// retention. There is deliberately no cancellation guard: after dirty
/// admission Rustler/ERTS semantics require the body to run even if its caller
/// exits and discards the completion.
#[doc(hidden)]
pub fn run_admitted<F>(dispatch: RustlerDirtyDispatch<'_>, work: F) -> NativeOutcome
where
    F: for<'call> FnOnce(RustlerDirtyVm<'call>) -> Result<Term, Exception> + Send + 'static,
{
    type WorkerCompletion = Result<Result<OffHeapTerm, OffHeapException>, ()>;
    type WorkerFuture =
        std::pin::Pin<Box<dyn std::future::Future<Output = WorkerCompletion> + Send + 'static>>;

    let vm = Arc::clone(dispatch.vm);
    let caller = dispatch.caller.cloned();
    let loaded_resource_call = dispatch.loaded_resource_call;
    let blocking_pool = dreamvm_resources::blocking_pool::current();
    let worker = move || {
        let _caught_dispatch = dreamvm_resources::CaughtDispatch::new();
        let call_vm = RustlerDirtyVm {
            vm: &vm,
            caller: caller.as_ref(),
        };
        dreamvm_resources::with_loaded_resource_call(loaded_resource_call, || {
            dreamvm_bif_traits::scheduler_thread::with_scheduler_thread(|| work(call_vm))
                .map(|term| OffHeapTerm::detach(&term))
                .map_err(OffHeapException::detach)
        })
    };

    let completion: WorkerFuture = match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            let admission =
                match dreamvm_resources::blocking_pool::admit_tokio(blocking_pool.clone()) {
                    Ok(admission) => admission,
                    Err(_) => return NativeOutcome::Except(Exception::system_limit()),
                };
            let join = handle.spawn_blocking(move || {
                // The reservation belongs to the submitted work, not its
                // completion future. Rustler dirty bodies are non-cancellable,
                // so dropping a dead caller must not free queue capacity while
                // this closure is still queued or running.
                let _admission = admission;
                dreamvm_resources::blocking_pool::run_tracked(blocking_pool.as_deref(), worker)
            });
            Box::pin(async move { tokio::task::unconstrained(join).await.map_err(|_| ()) })
        }
        Err(_) => {
            let task = match dreamvm_resources::blocking_pool::spawn_fallback(
                blocking_pool.as_deref(),
                dreamvm_resources::cancel::CancelToken::never(),
                worker,
            ) {
                Ok(task) => task,
                Err(_) => return NativeOutcome::Except(Exception::system_limit()),
            };
            Box::pin(async move { task.await.map_err(|_| ()) })
        }
    };

    NativeOutcome::Trap(Box::pin(async move {
        match completion.await {
            Ok(Ok(term)) => Ok(term.into_term()),
            Ok(Err(exception)) => Err(exception.into_exception()),
            Err(()) => Err(rust_panic_exception()),
        }
    }))
}

/// Execute a direct/off-slot generated shim without VM authority.
///
/// Unit tests and direct Rust calls have no scheduler to retain a trap and no
/// exact VM selected. D1 work therefore remains synchronous while any D2 verb
/// fails loudly through the Rustler NIF panic boundary.
#[doc(hidden)]
pub fn run_unbound(work: impl FnOnce() -> Result<Term, Exception>) -> NativeOutcome {
    match work() {
        Ok(term) => NativeOutcome::Return(term),
        Err(exception) => NativeOutcome::Except(exception),
    }
}

fn rust_panic_exception() -> Exception {
    let atom = Atom::from_utf8(b"rust_panic").expect("rust_panic is a valid ASCII atom");
    Exception::error(Term::atom(atom))
}
