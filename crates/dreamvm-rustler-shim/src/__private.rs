//! Hidden macro-expansion runtime glue for `#[rustler::nif]`, `#[rustler::resource_impl]`,
//! and `rustler::init!`.

use std::collections::{HashMap, HashSet};
use std::panic::RefUnwindSafe;
use std::sync::{Arc, LazyLock, Mutex, Weak};

use dreamvm_core_bif::compat_v1_shim::{ExcClass, await_dirty_bif_ret, raise_cold_raw};
use dreamvm_core_bif::nif_rustler_bridge::{
    ActiveExportFn, CoreRustlerRuntimeAdapter, CoreVmRustlerCallbacks, CoreVmRustlerLease,
    DetachedTermSlab, MakeExportStubFn,
};
use dreamvm_core_bif::{BifErr, BifRet, BifVal, CoreBifEnv, RegionOwnerBifExt as _};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_word::{ATOM_ERROR, RawWord};

use crate::core_rustler::runtime::{
    CoreModuleNifLoader, CoreProcessHost, CoreResourceDomain, DirtyCallOpts, DirtyCoreNifOutcome,
    DirtyResumeStatus, resume_dirty_core_nif_on_caller, run_core_nif_with_exception,
    run_dirty_core_nif, spawn_dirty_core_nif,
};
use crate::{Encoder, Env, Error, NifResult, OwnedBinary, Resource, Return, SchedulerFlags, Term};

/// Intern one validated Latin-1 atom name (`<= 255` codepoints) for [`crate::atoms!`].
#[doc(hidden)]
pub fn atom_from_name(name: &str) -> crate::Atom {
    crate::Atom::__from_macro_name(name)
}

/// Exact `dreamvm-core-bif` registration types emitted by `#[rustler::nif]`.
#[doc(hidden)]
pub mod core_bif {
    pub use dreamvm_core_bif::{BifDeclaration, BifRet, BifVal, CoreBifEnv, CoreBifRegistration};
}

/// Exact `dreamvm-core-code` interception metadata emitted by `rustler::init!`.
#[doc(hidden)]
pub mod core_code {
    pub use dreamvm_core_code::nif_interception::{ModuleNifInterception, VerifiedAgainst};
}

/// Exact resource-declaration metadata emitted by `#[rustler::resource_impl]`.
#[doc(hidden)]
pub mod resources {
    pub use dreamvm_resources::NativeResourceDeclaration;
}

/// Inventory submission macro re-export for generated items.
#[doc(hidden)]
pub mod inventory {
    pub use inventory::submit;
}

/// Build static resource-registration metadata for `#[rustler::resource_impl]`.
#[doc(hidden)]
#[must_use]
pub const fn resource_registration<T: Resource>() -> dreamvm_resources::NativeResourceRegistration {
    dreamvm_resources::NativeResourceRegistration::new::<T>()
        .with_custom_destructor(T::IMPLEMENTS_DESTRUCTOR)
        .with_down_callback_flag(T::IMPLEMENTS_DOWN)
}

/// Pre-stage automatic resource type `T` inside a [`CoreModuleNifLoader`] transaction.
#[doc(hidden)]
pub fn stage_resource_in_tx<T: Resource>(loader: &mut CoreModuleNifLoader) {
    loader.push_resource_type::<T>();
}

/// Link-time automatic resource declaration paired with its `CoreModuleNifLoader` pre-stager.
#[doc(hidden)]
pub struct CoreRustlerResourceInit {
    pub module: &'static str,
    pub native_impl: &'static str,
    pub registration: dreamvm_resources::NativeResourceRegistration,
    pub register_fn: fn(&mut CoreModuleNifLoader),
}

::inventory::collect!(CoreRustlerResourceInit);

/// Signature of an `init!(..., load = callback)` thunk.
#[doc(hidden)]
pub type CoreModuleLoadFn = for<'a> fn(Env<'a>, Term<'a>) -> bool;

/// Link-time descriptor emitted by `rustler::init!`.
#[doc(hidden)]
pub struct CoreRustlerModuleInit {
    /// BEAM module name bound by `rustler::init!`.
    pub module: &'static str,
    /// Declaring Cargo package name.
    pub native_impl: &'static str,
    /// Optional `load = callback` thunk.
    pub load: Option<CoreModuleLoadFn>,
}

::inventory::collect!(CoreRustlerModuleInit);

// ============================================================================
// `NifReturnable`: Disjoint Return Conversion Directly Into `NifResult<Term<'call>>`
// ============================================================================

#[doc(hidden)]
pub trait NifReturnable {
    fn into_returned<'call>(self, env: Env<'call>) -> NifResult<Term<'call>>;
}

impl<T> NifReturnable for T
where
    T: Encoder + RefUnwindSafe,
{
    #[inline]
    fn into_returned<'call>(self, env: Env<'call>) -> NifResult<Term<'call>> {
        Ok(self.encode(env))
    }
}

impl<T> NifReturnable for Result<T, Error>
where
    T: NifReturnable,
{
    #[inline]
    fn into_returned<'call>(self, env: Env<'call>) -> NifResult<Term<'call>> {
        match self {
            Ok(value) => value.into_returned(env),
            Err(error) => Err(error),
        }
    }
}

impl NifReturnable for OwnedBinary {
    #[inline]
    fn into_returned<'call>(self, env: Env<'call>) -> NifResult<Term<'call>> {
        Ok(self.release(env).to_term(env))
    }
}

impl NifReturnable for Error {
    #[inline]
    fn into_returned<'call>(self, _env: Env<'call>) -> NifResult<Term<'call>> {
        Err(self)
    }
}

impl NifReturnable for Return<'_> {
    #[inline]
    fn into_returned<'call>(self, env: Env<'call>) -> NifResult<Term<'call>> {
        match self {
            Return::Term(term) => Ok(term.in_env(env)),
            Return::Error(error) => Err(error),
        }
    }
}

// ============================================================================
// Per-VM Registry & Direct `CoreBifEnv` NIF Execution (`0` `TermDocument`s)
// ============================================================================

struct AttachedCoreVmState {
    domain: Arc<CoreResourceDomain>,
    callbacks: CoreVmRustlerCallbacks,
    /// The dirty job of each caller parked on one, keyed by its pid word.
    dirty_calls: Mutex<HashMap<RawWord, DirtyCall>>,
}

/// A caller's dirty NIF job: still running off the scheduler, or finished with
/// an outcome its re-run call takes.
enum DirtyCall {
    Running,
    Finished(DirtyCoreNifOutcome),
}

impl AttachedCoreVmState {
    /// Records a finished job and wakes its parked caller. A caller that exited
    /// meanwhile has no entry, and its outcome is dropped here with the
    /// resource and binary references it held.
    fn finish_dirty_call(&self, caller: RawWord, outcome: DirtyCoreNifOutcome) {
        let discarded = {
            let mut calls = self.dirty_calls.lock().unwrap_or_else(|e| e.into_inner());
            match calls.get_mut(&caller) {
                Some(call @ DirtyCall::Running) => {
                    *call = DirtyCall::Finished(outcome);
                    None
                }
                _ => Some(outcome),
            }
        };
        if discarded.is_none() {
            let _ = (self.callbacks.dirty_done)(caller);
        }
    }
}

static ATTACHED_VM_HOSTS: LazyLock<Mutex<HashMap<usize, Weak<AttachedCoreVmState>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static STANDALONE_DOMAINS: LazyLock<Mutex<HashMap<usize, Arc<CoreResourceDomain>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lookup_attached_vm_state(resources_key: usize) -> Option<Arc<AttachedCoreVmState>> {
    ATTACHED_VM_HOSTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&resources_key)
        .and_then(Weak::upgrade)
}

/// The export-table callbacks of the VM `domain` serves, when it serves one: its
/// active-entry check and its stub maker.
pub(crate) fn vm_export_entries(
    domain: &CoreResourceDomain,
) -> Option<(ActiveExportFn, MakeExportStubFn)> {
    lookup_attached_vm_state(domain.table.table_id()).map(|state| {
        (
            Arc::clone(&state.callbacks.active_export),
            Arc::clone(&state.callbacks.make_export_stub),
        )
    })
}

/// The node table of the VM `domain` serves, when it serves one; it records that
/// node's own name and creation beside the remote nodes its terms name.
pub(crate) fn vm_node_table(
    domain: &CoreResourceDomain,
) -> Option<Arc<dreamvm_core_word::NodeIdentityTable>> {
    lookup_attached_vm_state(domain.table.table_id())
        .map(|state| Arc::clone(&state.callbacks.nodes))
}

fn standalone_domain_for_env(env: &CoreBifEnv<'_, '_, '_>) -> Arc<CoreResourceDomain> {
    let key = env.resources.table_id();
    let mut map = STANDALONE_DOMAINS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = map.get(&key) {
        return Arc::clone(existing);
    }
    let shared_atoms = Arc::new(dreamvm_core_word::AtomTable::with_bootstrap());
    env.atoms.with_read_slice(|slice| {
        for s in slice.iter().skip(1) {
            let _ = shared_atoms.intern(s);
        }
    });
    let dom = CoreResourceDomain::new(shared_atoms, Arc::new(env.resources.clone()));
    map.insert(key, Arc::clone(&dom));
    dom
}

struct VmProcessHost<'a> {
    state: &'a AttachedCoreVmState,
    caller_pid: Option<RawWord>,
    reductions_remaining: u32,
}

impl<'a> VmProcessHost<'a> {
    fn new(state: &'a AttachedCoreVmState, caller_pid: RawWord) -> Self {
        Self {
            state,
            caller_pid: caller_pid.as_pid().map(|_| caller_pid),
            reductions_remaining: 4_000,
        }
    }
}

impl CoreProcessHost for VmProcessHost<'_> {
    #[inline]
    fn self_pid(&self) -> Option<RawWord> {
        self.caller_pid
    }

    #[inline]
    fn is_process_alive(&self, pid: RawWord) -> bool {
        (self.state.callbacks.is_alive)(pid)
    }

    #[inline]
    fn whereis_name(&self, name: &str) -> Option<RawWord> {
        (self.state.callbacks.whereis)(name)
    }

    #[inline]
    fn send_slab(&mut self, target_pid: RawWord, slab: DetachedTermSlab) -> bool {
        if let Some(caller) = self.caller_pid
            && !(self.state.callbacks.is_alive)(caller)
        {
            return false;
        }
        if !(self.state.callbacks.is_alive)(target_pid) {
            return false;
        }
        // The send is the calling process's signal, so it keeps order with the
        // signals its turn has already queued.
        let send_slab = Arc::clone(&self.state.callbacks.send_slab);
        dreamvm_core_bif::turn_signals::send_in_order(move || send_slab(target_pid, slab))
    }

    #[inline]
    fn consume_timeslice_percent(&mut self, percent_1_to_100: u32) -> bool {
        let charge = percent_1_to_100.saturating_mul(40);
        self.reductions_remaining = self.reductions_remaining.saturating_sub(charge);
        self.reductions_remaining == 0
    }
}

/// Execute a `#[rustler::nif]` body directly on `CoreBifEnv` (`run_core_nif_with_exception`
/// for `Normal`, `run_dirty_core_nif` for `DirtyCpu`/`DirtyIo`).
#[doc(hidden)]
pub fn invoke_core_nif_on_env<'ctx, 'call, 'vm, F>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    schedule: SchedulerFlags,
    module: &'static str,
    _native_impl: &'static str,
    nif_fn: F,
) -> BifRet<'call>
where
    F: for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>> + Send + 'static,
{
    let res_key = env.resources.table_id();
    let vm_opt = lookup_attached_vm_state(res_key);

    if let Some(ref vm_state) = vm_opt
        && vm_state
            .domain
            .committed_module_generation(module)
            .is_none()
    {
        let not_loaded = RawWord::atom(env.atoms.intern("nif_not_loaded"));
        return raise_cold_raw(ExcClass::Error, not_loaded);
    }

    let domain = match &vm_opt {
        Some(vm_state) => Arc::clone(&vm_state.domain),
        None => standalone_domain_for_env(env),
    };

    let mut raised_out = None;
    let ret = match schedule {
        SchedulerFlags::Normal => match &vm_opt {
            Some(vm_state) => {
                let mut host = VmProcessHost::new(vm_state, env.self_pid);
                run_core_nif_with_exception(
                    env.ctx,
                    &domain,
                    Some(&mut host),
                    args,
                    &mut raised_out,
                    nif_fn,
                )
            }
            None => {
                run_core_nif_with_exception(env.ctx, &domain, None, args, &mut raised_out, nif_fn)
            }
        },
        SchedulerFlags::DirtyCpu | SchedulerFlags::DirtyIo => match &vm_opt {
            // The caller parks while its job runs off the scheduler, and the stub
            // re-runs on completion to take the result.
            Some(vm_state) if env.self_pid.as_pid().is_some() => {
                let caller = env.self_pid;
                let finished = {
                    let mut calls = vm_state
                        .dirty_calls
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    match calls.remove(&caller) {
                        Some(DirtyCall::Finished(outcome)) => Some(outcome),
                        Some(DirtyCall::Running) => {
                            calls.insert(caller, DirtyCall::Running);
                            return await_dirty_bif_ret();
                        }
                        None => {
                            calls.insert(caller, DirtyCall::Running);
                            None
                        }
                    }
                };
                let Some(outcome) = finished else {
                    let state = Arc::clone(vm_state);
                    let _ = spawn_dirty_core_nif(
                        schedule,
                        env.ctx,
                        &domain,
                        Some(caller),
                        args,
                        nif_fn,
                        move |outcome| state.finish_dirty_call(caller, outcome),
                    );
                    return await_dirty_bif_ret();
                };
                match resume_dirty_core_nif_on_caller(
                    env.ctx,
                    &domain,
                    true,
                    outcome,
                    &mut raised_out,
                ) {
                    DirtyResumeStatus::Delivered(r) => r,
                    DirtyResumeStatus::CallerDeadDiscarded => {
                        unreachable!("a re-run call has a live caller")
                    }
                }
            }
            // A host without BEAM schedulers runs the job to completion here.
            _ => {
                let caller_pid = env.self_pid.as_pid().map(|_| env.self_pid);
                let status = run_dirty_core_nif(
                    DirtyCallOpts {
                        flags: schedule,
                        caller_pid,
                        caller_alive_on_resume: true,
                    },
                    env.ctx,
                    &domain,
                    args,
                    &mut raised_out,
                    nif_fn,
                );
                match status {
                    DirtyResumeStatus::Delivered(r) => r,
                    DirtyResumeStatus::CallerDeadDiscarded => BifRet::err(BifErr::BadArg),
                }
            }
        },
    };

    if domain.has_pending_callbacks() {
        let _ = domain.drain_callbacks();
    }

    if let Some(reason_raw) = raised_out {
        if let Some(atom_id) = reason_raw.as_atom()
            && let Some(name) = domain.atoms.resolve(atom_id)
        {
            match name.as_str() {
                "badarg" => return BifRet::err(BifErr::BadArg),
                "badarity" => return BifRet::err(BifErr::BadArity),
                "badmap" => return BifRet::err(BifErr::BadMap),
                "badkey" => return BifRet::err(BifErr::BadKey),
                "system_limit" => return BifRet::err(BifErr::SystemLimit),
                "badarith" => return BifRet::err(BifErr::BadArith),
                _ => {}
            }
        }
        return raise_cold_raw(ExcClass::Error, reason_raw);
    }

    ret
}

// ============================================================================
// `CoreVmRustlerLease` & `CoreRustlerRuntimeAdapter`
// ============================================================================

struct AttachedCoreRustlerVm {
    resources_key: usize,
    state: Arc<AttachedCoreVmState>,
}

impl Drop for AttachedCoreRustlerVm {
    fn drop(&mut self) {
        ATTACHED_VM_HOSTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.resources_key);
    }
}

fn build_load_nif_error_tuple(
    owner: &mut RegionOwner,
    atoms: &dreamvm_core_word::AtomTable,
    reason: &str,
    text: &str,
) -> RawWord {
    let reason_atom = RawWord::atom(atoms.intern(reason));
    let Some((err_tup, ov)) = owner.with_heap_mut(|hm| {
        let mut list = RawWord::nil();
        for &b in text.as_bytes().iter().rev() {
            list = hm.alloc_cons(RawWord::small(i64::from(b)), list);
        }
        let inner = hm.alloc_tuple2(reason_atom, list);
        hm.alloc_tuple2(RawWord::atom(ATOM_ERROR), inner)
    }) else {
        return RawWord::atom(atoms.intern("load_failed"));
    };
    let mut root = err_tup;
    if let Some(scratch) = ov {
        owner.collect_minor(core::slice::from_mut(&mut root), Some(&scratch));
    }
    root
}

impl CoreVmRustlerLease for AttachedCoreRustlerVm {
    fn on_module_load(
        &self,
        module_name: &str,
        caller_pid: RawWord,
        owner: &mut RegionOwner,
        load_info_raw: RawWord,
        predecessor_has_nif: bool,
    ) -> Option<Result<(), RawWord>> {
        let init_row = ::inventory::iter::<CoreRustlerModuleInit>
            .into_iter()
            .find(|entry| entry.module == module_name)?;

        // Rustler's `init!` declares no `upgrade` callback (`erl_nif.c` `erts_load_nif`).
        if predecessor_has_nif {
            return Some(Err(build_load_nif_error_tuple(
                owner,
                &self.state.domain.atoms,
                "upgrade",
                "Upgrade not supported by this NIF library.",
            )));
        }

        // Rustler's `nif_load` reports a failed resource registration, a `false`
        // load callback, and a load callback panic as veto 1.
        let load_vetoed = |owner: &mut RegionOwner| {
            build_load_nif_error_tuple(
                owner,
                &self.state.domain.atoms,
                "load",
                "Library load-call unsuccessful (1).",
            )
        };

        let mut seen_names = HashSet::new();
        let mut loader = CoreModuleNifLoader::new(module_name);
        for res_decl in ::inventory::iter::<CoreRustlerResourceInit> {
            if res_decl.module == module_name && res_decl.native_impl == init_row.native_impl {
                if !seen_names.insert(res_decl.registration.name()) {
                    return Some(Err(load_vetoed(owner)));
                }
                (res_decl.register_fn)(&mut loader);
            }
        }

        let load_info_slab = owner
            .with_bif_ctx(|ctx| DetachedTermSlab::from_heap(&ctx.heap, load_info_raw))
            .and_then(|(res, _)| res.ok());

        let mut host = VmProcessHost::new(&self.state, caller_pid);
        let outcome = loader.run_on_load(
            &self.state.domain,
            &mut host,
            |env| match load_info_slab {
                Some(ref slab) => match env.0.bridge.import_slab(slab) {
                    Ok(raw) => Term { env, raw },
                    Err(_) => Term::list_new_empty(env),
                },
                None => Term::list_new_empty(env),
            },
            |env, info| match init_row.load {
                Some(cb) => cb(env, info),
                None => true,
            },
        );

        match outcome {
            Ok(_) => Some(Ok(())),
            Err(_) => Some(Err(load_vetoed(owner))),
        }
    }

    fn on_actor_exit(&self, dead_pid: RawWord) {
        // A running job finds no entry and drops its outcome when it finishes.
        let finished = self
            .state
            .dirty_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&dead_pid);
        drop(finished);
        self.state.domain.notify_process_exit(dead_pid);
        let _ = self.state.domain.drain_callbacks();
    }

    fn drain_finalizers(&self, _limit: usize) {
        if self.state.domain.has_pending_callbacks() {
            let _ = self.state.domain.drain_callbacks();
        }
    }
}

fn attach_core_rustler_vm_impl(
    resources_key: usize,
    callbacks: CoreVmRustlerCallbacks,
) -> Box<dyn CoreVmRustlerLease> {
    let domain = CoreResourceDomain::new(
        Arc::clone(&callbacks.atoms),
        Arc::new(callbacks.resources.clone()),
    );
    domain.set_vm_process_hooks(
        Some(Arc::clone(&callbacks.is_alive)),
        Some(Arc::clone(&callbacks.whereis)),
    );
    let send_cb = Arc::clone(&callbacks.send_slab);
    domain.set_callback_send_hook(Some(Box::new(move |target_pid, slab| {
        send_cb(target_pid, slab)
    })));

    let state = Arc::new(AttachedCoreVmState {
        domain,
        callbacks,
        dirty_calls: Mutex::new(HashMap::new()),
    });
    ATTACHED_VM_HOSTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(resources_key, Arc::downgrade(&state));

    Box::new(AttachedCoreRustlerVm {
        resources_key,
        state,
    })
}

::inventory::submit! {
    CoreRustlerRuntimeAdapter {
        attach_vm: attach_core_rustler_vm_impl,
    }
}

/// Link anchor referenced by `rustler::init!` so static `.rlib` linking retains
/// [`CoreRustlerRuntimeAdapter`] whenever a crate registers a Rustler module.
#[doc(hidden)]
pub fn retain_rustler_runtime_adapter() {
    let _ = core::hint::black_box(attach_core_rustler_vm_impl as *const ());
}
