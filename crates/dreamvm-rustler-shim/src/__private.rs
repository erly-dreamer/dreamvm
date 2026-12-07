//! Hidden macro-expansion runtime glue for `#[rustler::nif]`, `#[rustler::resource_impl]`,
//! and `rustler::init!`.

use core::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::panic::RefUnwindSafe;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use dreamvm_core_bif::nif_rustler_bridge::{
    ActiveExportFn, CoreRustlerRuntimeAdapter, CoreVmRustlerCallbacks, CoreVmRustlerLease,
    DetachedTermSlab, MakeExportStubFn,
};
use dreamvm_core_bif::yielding::{ExcClass, await_dirty_bif_ret, raise_cold_raw};
use dreamvm_core_bif::{BifErr, BifRet, BifVal, CoreBifEnv, RegionOwnerBifExt as _};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_word::{ATOM_ERROR, RawWord};

use crate::core_rustler::runtime::{
    CoreHostOps, CoreModuleNifLoader, CoreProcessHost, CoreResourceDomain, DirtyCallOpts,
    DirtyCoreNifOutcome, DirtyResumeStatus, NifCallCtx, resume_dirty_core_nif_on_caller,
    run_core_nif_on_ctx_with_host_ops, run_dirty_core_nif, spawn_dirty_core_nif,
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
    pub use dreamvm_core_heap::cold_resources::ResourceLayoutMeta;
    pub use dreamvm_resources::{
        LayoutHasher, NativeModuleInitDeclaration, NativeNifScheduleDeclaration,
        NativeResourceDeclaration,
    };
}

/// Dev-reload cross-`cdylib` reborrow helper re-exported for `#[rustler::resource_impl]`.
#[doc(hidden)]
pub use dreamvm_host_runtime::dev_reload;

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

#[derive(Clone, Copy)]
struct DevRustlerModuleEntry {
    module: &'static str,
    native_impl: &'static str,
    load: Option<CoreModuleLoadFn>,
    dylib_gen: u32,
}

#[derive(Clone)]
struct DevRustlerResourceEntry {
    module: &'static str,
    native_impl: &'static str,
    name: &'static str,
    register_fn: fn(&mut CoreModuleNifLoader),
}

/// Published rows of every accepted `cdylib` load.
#[derive(Default)]
struct DevRustlerRegistry {
    modules: HashMap<&'static str, DevRustlerModuleEntry>,
    /// Resources of each published module row.
    resources: Vec<DevRustlerResourceEntry>,
}

/// Declarations of the `cdylib` load in progress on this thread.
#[derive(Default)]
struct DevLoadStage {
    modules: Vec<DevRustlerModuleEntry>,
    resources: Vec<DevRustlerResourceEntry>,
}

thread_local! {
    static DEV_LOAD_STAGE: core::cell::RefCell<DevLoadStage> =
        core::cell::RefCell::new(DevLoadStage::default());
}

static HAS_DEV_RUSTLER_INITS: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static DEV_RUSTLER_REGISTRY: LazyLock<std::sync::RwLock<DevRustlerRegistry>> =
    LazyLock::new(|| std::sync::RwLock::new(DevRustlerRegistry::default()));

/// Boxed NIF execution closure forwarded across `cdylib` -> host boundaries (`ADR 0066`).
#[doc(hidden)]
pub type BoxedCoreNifFn =
    Box<dyn for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>> + Send + 'static>;

/// Host NIF dispatch function pointer bridging a leaf `cdylib`'s `invoke_core_nif_on_env`
/// into the host process's `ATTACHED_VM_HOSTS` and `BIF_CALL_META` TLS (`ADR 0066`).
#[doc(hidden)]
pub type HostNifDispatchFn = for<'ctx, 'call, 'vm> fn(
    &mut CoreBifEnv<'ctx, 'call, 'vm>,
    &[BifVal<'call>],
    SchedulerFlags,
    &'static str,
    &'static str,
    BoxedCoreNifFn,
) -> BifRet<'call>;

static HAS_HOST_NIF_DISPATCH_PROXY: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static HOST_NIF_DISPATCH_PROXY: std::sync::OnceLock<HostNifDispatchFn> = std::sync::OnceLock::new();

/// Installs the host's NIF dispatch proxy inside a `dlopen`ed leaf `cdylib` (`ADR 0066`).
#[doc(hidden)]
pub fn install_host_nif_dispatch_proxy(proxy: HostNifDispatchFn) {
    let _ = HOST_NIF_DISPATCH_PROXY.set(proxy);
    HAS_HOST_NIF_DISPATCH_PROXY.store(true, Ordering::Release);
}

/// Host-side entrypoint passed in `DreamDevHostVtable` for leaf `cdylib` NIF dispatch.
#[doc(hidden)]
pub fn host_dispatch_boxed_core_nif<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    schedule: SchedulerFlags,
    module: &'static str,
    native_impl: &'static str,
    nif_fn: BoxedCoreNifFn,
) -> BifRet<'call> {
    invoke_core_nif_on_env_local(env, args, schedule, module, native_impl, nif_fn)
}

/// Host proxy resolving the active thread-local `Arc<CoreResourceDomain>` across a leaf `cdylib`.
#[doc(hidden)]
pub type HostCurrentDomainFn = fn() -> Option<Arc<CoreResourceDomain>>;

/// Host proxy constructing a `CoreErasedResource` with the host's `TypeId` inside `domain.table`.
#[doc(hidden)]
pub type HostAllocErasedFn = fn(
    &Arc<CoreResourceDomain>,
    core::any::TypeId,
    u64,
    dreamvm_core_heap::cold_resources::ResourceLayoutMeta,
    Arc<dyn core::any::Any + Send + Sync>,
    Arc<dyn core::any::Any + Send + Sync>,
    usize,
) -> dreamvm_core_heap::cold_resources::ResourceArc<
    crate::core_rustler::runtime::CoreErasedResource,
>;

static HAS_HOST_RESOURCE_PROXIES: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static HOST_CURRENT_DOMAIN_PROXY: std::sync::OnceLock<HostCurrentDomainFn> =
    std::sync::OnceLock::new();
static HOST_ALLOC_ERASED_PROXY: std::sync::OnceLock<HostAllocErasedFn> = std::sync::OnceLock::new();

/// Installs the host's `CoreResourceDomain` lookup and `CoreErasedResource` allocator inside a leaf `cdylib`.
#[doc(hidden)]
pub fn install_host_resource_proxies(
    current_domain_fn: HostCurrentDomainFn,
    alloc_erased_fn: HostAllocErasedFn,
) {
    let _ = HOST_CURRENT_DOMAIN_PROXY.set(current_domain_fn);
    let _ = HOST_ALLOC_ERASED_PROXY.set(alloc_erased_fn);
    HAS_HOST_RESOURCE_PROXIES.store(true, Ordering::Release);
}

pub(crate) fn try_host_current_domain() -> Option<Arc<CoreResourceDomain>> {
    if !HAS_HOST_RESOURCE_PROXIES.load(Ordering::Acquire) {
        return None;
    }
    HOST_CURRENT_DOMAIN_PROXY.get().and_then(|f| f())
}

pub(crate) fn try_host_alloc_erased(
    domain: &Arc<CoreResourceDomain>,
    type_id: core::any::TypeId,
    type_instance: u64,
    layout: dreamvm_core_heap::cold_resources::ResourceLayoutMeta,
    payload: Arc<dyn core::any::Any + Send + Sync>,
    holder: Arc<dyn core::any::Any + Send + Sync>,
    backing_bytes: usize,
) -> Option<
    dreamvm_core_heap::cold_resources::ResourceArc<
        crate::core_rustler::runtime::CoreErasedResource,
    >,
> {
    if !HAS_HOST_RESOURCE_PROXIES.load(Ordering::Acquire) {
        return None;
    }
    HOST_ALLOC_ERASED_PROXY.get().map(|f| {
        f(
            domain,
            type_id,
            type_instance,
            layout,
            payload,
            holder,
            backing_bytes,
        )
    })
}

/// Host-side entrypoint passed in `DreamDevHostVtable::host_rustler_current_domain_fn`.
#[doc(hidden)]
#[must_use]
pub fn host_current_core_resource_domain() -> Option<Arc<CoreResourceDomain>> {
    crate::core_rustler::runtime::current_core_resource_domain_local()
}

/// Host-side entrypoint passed in `DreamDevHostVtable::host_rustler_alloc_erased_fn`.
#[doc(hidden)]
#[must_use]
pub fn host_alloc_erased_resource(
    domain: &Arc<CoreResourceDomain>,
    type_id: core::any::TypeId,
    type_instance: u64,
    layout: dreamvm_core_heap::cold_resources::ResourceLayoutMeta,
    payload: Arc<dyn core::any::Any + Send + Sync>,
    holder: Arc<dyn core::any::Any + Send + Sync>,
    backing_bytes: usize,
) -> dreamvm_core_heap::cold_resources::ResourceArc<crate::core_rustler::runtime::CoreErasedResource>
{
    crate::core_rustler::runtime::alloc_erased_resource_local(
        domain,
        type_id,
        type_instance,
        layout,
        payload,
        holder,
        backing_bytes,
    )
}

/// A dev-reload registry wired to this executable's Rustler host entry points,
/// staging `cdylib` generations in `generations_dir`.
#[doc(hidden)]
#[must_use]
pub fn dev_reload_registry(
    generations_dir: impl Into<std::path::PathBuf>,
) -> dev_reload::DevReloadRegistry {
    let registry = dev_reload::DevReloadRegistry::new(generations_dir);
    // SAFETY: these are this executable's host entry points, in the order and
    // with the signatures `set_rustler_host_hooks` documents.
    #[allow(unsafe_code)]
    unsafe {
        registry.set_rustler_host_hooks(
            host_dispatch_boxed_core_nif as *const () as usize,
            register_dev_rustler_module_init as *const () as usize,
            register_dev_rustler_resource_init as *const () as usize,
            Some(finish_dev_rustler_load),
            host_current_core_resource_domain as *const () as usize,
            host_alloc_erased_resource as *const () as usize,
        );
    }
    registry
}

/// Stages a `rustler::init!` module entry declared by the `dreamvm dev` `cdylib`
/// load running on this thread. Nothing is visible to a VM load until
/// [`finish_dev_rustler_load`] accepts the load.
#[doc(hidden)]
pub fn register_dev_rustler_module_init(
    module: &'static str,
    native_impl: &'static str,
    load: Option<CoreModuleLoadFn>,
    dylib_gen: u32,
) {
    DEV_LOAD_STAGE.with_borrow_mut(|stage| {
        stage.modules.retain(|m| m.module != module);
        stage.modules.push(DevRustlerModuleEntry {
            module,
            native_impl,
            load,
            dylib_gen,
        });
    });
}

/// Stages a `#[rustler::resource_impl]` entry declared by the `dreamvm dev` `cdylib`
/// load running on this thread; it publishes with the module row of the same load.
/// The trailing generation is ignored; a leaf built against an earlier shim under
/// the same ABI stamp still passes it.
#[doc(hidden)]
pub fn register_dev_rustler_resource_init(
    module: &'static str,
    native_impl: &'static str,
    name: &'static str,
    register_fn: fn(&mut CoreModuleNifLoader),
    _dylib_gen: u32,
) {
    DEV_LOAD_STAGE.with_borrow_mut(|stage| {
        stage
            .resources
            .retain(|r| !(r.module == module && r.native_impl == native_impl && r.name == name));
        stage.resources.push(DevRustlerResourceEntry {
            module,
            native_impl,
            name,
            register_fn,
        });
    });
}

/// Ends the `dreamvm dev` `cdylib` load running on this thread, once per load.
///
/// A rejected load discards its declarations, so a retry of the same generation
/// starts from nothing. An accepted load publishes every module row it declared
/// together with that load's complete resource list, under one write guard. Each
/// row replaces its module as a whole, including the resources of the previous
/// owner, which may be another library with its own generation counter: loads
/// are accepted one at a time, and the latest acceptance is current.
#[doc(hidden)]
pub fn finish_dev_rustler_load(accepted: bool) {
    let stage = DEV_LOAD_STAGE.with_borrow_mut(core::mem::take);
    if !accepted || stage.modules.is_empty() {
        return;
    }
    let mut reg = DEV_RUSTLER_REGISTRY
        .write()
        .unwrap_or_else(|e| e.into_inner());
    for row in stage.modules {
        reg.resources.retain(|r| r.module != row.module);
        reg.resources.extend(
            stage
                .resources
                .iter()
                .filter(|r| r.module == row.module && r.native_impl == row.native_impl)
                .cloned(),
        );
        reg.modules.insert(row.module, row);
    }
    HAS_DEV_RUSTLER_INITS.store(true, Ordering::Release);
}

/// Returns all BEAM module names registered via `rustler::init!` by `crate_name` in `dreamvm dev`.
#[doc(hidden)]
#[must_use]
pub fn dev_rustler_modules_for_crate(crate_name: &str) -> Vec<&'static str> {
    if !HAS_DEV_RUSTLER_INITS.load(Ordering::Acquire) {
        return Vec::new();
    }
    let norm = crate_name.replace('-', "_");
    let reg = DEV_RUSTLER_REGISTRY
        .read()
        .unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    for entry in reg.modules.values() {
        if entry.native_impl == crate_name || entry.native_impl.replace('-', "_") == norm {
            out.push(entry.module);
        }
    }
    out.sort_unstable();
    out
}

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

static ATTACH_GENERATION: AtomicU64 = AtomicU64::new(1);

static ATTACHED_VM_HOSTS: LazyLock<Mutex<HashMap<usize, Weak<AttachedCoreVmState>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Per-thread callsite cache holding only a [`Weak`] reference to the last attached VM,
/// so thread-local storage never keeps a dropped VM's state alive. In-flight dirty work
/// and other owners hold their own strong references under their own lifecycles.
struct NifCallCache {
    attach_gen: u64,
    resources_key: usize,
    weak_state: Weak<AttachedCoreVmState>,
    verified_mod_ptr: usize,
    verified_mod_len: usize,
    verified_mod_epoch: u64,
}

impl NifCallCache {
    const fn empty() -> Self {
        Self {
            attach_gen: 0,
            resources_key: 0,
            weak_state: Weak::new(),
            verified_mod_ptr: 0,
            verified_mod_len: 0,
            verified_mod_epoch: 0,
        }
    }
}

std::thread_local! {
    static NIF_CALL_CACHE: RefCell<NifCallCache> = const { RefCell::new(NifCallCache::empty()) };
}

enum CallVmAdmission {
    Admitted(Arc<AttachedCoreVmState>),
    NotLoaded,
}

#[inline]
fn lookup_attached_vm_for_call(resources_key: usize, module: &'static str) -> CallVmAdmission {
    let cur_attach_gen = ATTACH_GENERATION.load(Ordering::Acquire);
    let mod_ptr = module.as_ptr() as usize;
    let mod_len = module.len();

    let fast = NIF_CALL_CACHE.with(|cell| {
        let cache = cell.borrow();
        if cache.attach_gen == cur_attach_gen
            && cache.resources_key == resources_key
            && let Some(state) = cache.weak_state.upgrade()
        {
            let verified = cache.verified_mod_ptr == mod_ptr
                && cache.verified_mod_len == mod_len
                && cache.verified_mod_epoch == state.domain.module_epoch();
            return Some((state, verified));
        }
        None
    });

    if let Some((state, true)) = fast {
        return CallVmAdmission::Admitted(state);
    }

    lookup_attached_vm_for_call_slow(
        resources_key,
        module,
        mod_ptr,
        mod_len,
        cur_attach_gen,
        fast.map(|(state, _)| state),
    )
}

#[cold]
#[inline(never)]
fn lookup_attached_vm_for_call_slow(
    resources_key: usize,
    module: &'static str,
    mod_ptr: usize,
    mod_len: usize,
    fast_gen: u64,
    upgraded: Option<Arc<AttachedCoreVmState>>,
) -> CallVmAdmission {
    let (state, gen_snap, had_cached_weak) = if let Some(state) = upgraded {
        (state, fast_gen, true)
    } else {
        let map = ATTACHED_VM_HOSTS.lock().unwrap_or_else(|e| e.into_inner());
        let snap = ATTACH_GENERATION.load(Ordering::Acquire);
        let Some(state) = map.get(&resources_key).and_then(Weak::upgrade) else {
            return CallVmAdmission::NotLoaded;
        };
        drop(map);
        (state, snap, false)
    };

    // Read `module_epoch` BEFORE checking `committed_module_generation` so a concurrent
    // unload or replacement cannot land between the map probe and the cached epoch stamp.
    let epoch_before = state.domain.module_epoch();
    if state.domain.committed_module_generation(module).is_none() {
        NIF_CALL_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            if !had_cached_weak
                || cache.attach_gen != gen_snap
                || cache.resources_key != resources_key
            {
                cache.attach_gen = gen_snap;
                cache.resources_key = resources_key;
                cache.weak_state = Arc::downgrade(&state);
            }
            cache.verified_mod_ptr = 0;
            cache.verified_mod_len = 0;
            cache.verified_mod_epoch = 0;
        });
        return CallVmAdmission::NotLoaded;
    }

    NIF_CALL_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if !had_cached_weak || cache.attach_gen != gen_snap || cache.resources_key != resources_key
        {
            cache.attach_gen = gen_snap;
            cache.resources_key = resources_key;
            cache.weak_state = Arc::downgrade(&state);
        }
        cache.verified_mod_ptr = mod_ptr;
        cache.verified_mod_len = mod_len;
        cache.verified_mod_epoch = epoch_before;
    });
    CallVmAdmission::Admitted(state)
}

fn lookup_attached_vm_state(resources_key: usize) -> Option<Arc<AttachedCoreVmState>> {
    let cur_attach_gen = ATTACH_GENERATION.load(Ordering::Acquire);
    let cached = NIF_CALL_CACHE.with(|cell| {
        let cache = cell.borrow();
        if cache.attach_gen == cur_attach_gen && cache.resources_key == resources_key {
            cache.weak_state.upgrade()
        } else {
            None
        }
    });
    if cached.is_some() {
        return cached;
    }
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

/// The local-fun resolver of the VM `domain` serves, when it serves one.
pub(crate) fn vm_local_funs(
    domain: &CoreResourceDomain,
) -> Option<dreamvm_core_heap::etf_wire::SharedLocalFunResolver> {
    lookup_attached_vm_state(domain.table.table_id())?
        .callbacks
        .local_funs
        .clone()
}

struct VmProcessHost<'a> {
    state: &'a AttachedCoreVmState,
    caller_pid: Option<RawWord>,
    reductions_remaining: Cell<u32>,
    charged_reductions: Cell<u32>,
}

impl<'a> VmProcessHost<'a> {
    #[inline(always)]
    fn new(state: &'a AttachedCoreVmState, caller_pid: RawWord, reductions_remaining: u32) -> Self {
        Self {
            state,
            caller_pid: caller_pid.as_pid().map(|_| caller_pid),
            reductions_remaining: Cell::new(reductions_remaining),
            charged_reductions: Cell::new(0),
        }
    }

    #[inline]
    fn send_slab_shared(&self, target_pid: RawWord, slab: DetachedTermSlab) -> bool {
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
    fn consume_timeslice_shared(&self, percent_1_to_100: u32) -> bool {
        let charge = percent_1_to_100.saturating_mul(40);
        self.charged_reductions
            .set(self.charged_reductions.get().saturating_add(charge));
        let rem = self.reductions_remaining.get().saturating_sub(charge);
        self.reductions_remaining.set(rem);
        rem == 0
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
        self.send_slab_shared(target_pid, slab)
    }

    #[inline]
    fn consume_timeslice_percent(&mut self, percent_1_to_100: u32) -> bool {
        self.consume_timeslice_shared(percent_1_to_100)
    }
}

impl CoreHostOps for VmProcessHost<'_> {
    #[inline]
    fn is_process_alive(&self, pid: RawWord) -> bool {
        (self.state.callbacks.is_alive)(pid)
    }

    #[inline]
    fn whereis_name(&self, name: &str) -> Option<RawWord> {
        (self.state.callbacks.whereis)(name)
    }

    #[inline]
    fn send_slab(&self, target_pid: RawWord, slab: DetachedTermSlab) -> bool {
        self.send_slab_shared(target_pid, slab)
    }

    #[inline]
    fn consume_timeslice_percent(&self, percent_1_to_100: u32) -> bool {
        self.consume_timeslice_shared(percent_1_to_100)
    }
}

/// Execute a `#[rustler::nif]` body directly on `CoreBifEnv` (`run_core_nif_with_host_ops`
/// for `Normal`, `run_dirty_core_nif` for `DirtyCpu`/`DirtyIo`).
#[doc(hidden)]
pub fn invoke_core_nif_on_env<'ctx, 'call, 'vm, F>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    schedule: SchedulerFlags,
    module: &'static str,
    native_impl: &'static str,
    nif_fn: F,
) -> BifRet<'call>
where
    F: for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>> + Send + 'static,
{
    if HAS_HOST_NIF_DISPATCH_PROXY.load(Ordering::Acquire)
        && let Some(&proxy) = HOST_NIF_DISPATCH_PROXY.get()
    {
        // A loaded leaf has its own panic runtime: its panic must stop here,
        // not unwind into the host, and becomes the same `nif_panicked`
        // error a linked NIF raises.
        let guarded: BoxedCoreNifFn = Box::new(move |env, terms| {
            let _caught = dreamvm_resources::CaughtDispatch::new();
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| nif_fn(env, terms)))
                .unwrap_or(Err(Error::RaiseAtom("nif_panicked")))
        });
        return proxy(env, args, schedule, module, native_impl, guarded);
    }
    invoke_core_nif_on_env_local(env, args, schedule, module, native_impl, nif_fn)
}

fn invoke_core_nif_on_env_local<'ctx, 'call, 'vm, F>(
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
    // A VM that never attached a Rustler lease never ran this module's load,
    // so its NIFs are not loaded, as in OTP.
    let vm_state = match lookup_attached_vm_for_call(env.resources.table_id(), module) {
        CallVmAdmission::Admitted(vm_state) => vm_state,
        CallVmAdmission::NotLoaded => {
            let not_loaded = RawWord::atom(env.atoms.intern("nif_not_loaded"));
            return raise_cold_raw(ExcClass::Error, not_loaded);
        }
    };
    let vm_state = &vm_state;
    let domain = &vm_state.domain;

    let mut raised_out = None;
    let ret = match schedule {
        SchedulerFlags::Normal => {
            let host = VmProcessHost::new(vm_state, env.self_pid, env.reductions_remaining());
            let call_ctx = NifCallCtx::new(
                env.ctx,
                &domain.atoms,
                &domain.table,
                Some(env.ets),
                host.caller_pid,
            );
            let ret = run_core_nif_on_ctx_with_host_ops(
                call_ctx,
                domain,
                Some(&host),
                args,
                &mut raised_out,
                nif_fn,
            );
            let charged = host.charged_reductions.get();
            if charged > 0 {
                env.ctx.charge_work(charged);
            }
            ret
        }
        SchedulerFlags::DirtyCpu | SchedulerFlags::DirtyIo => match env.self_pid.as_pid() {
            // The caller parks while its job runs off the scheduler, and the stub
            // re-runs on completion to take the result.
            Some(_) => {
                if !env.can_park() {
                    return dreamvm_core_bif::yielding::decline_call();
                }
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
                    let spawned = spawn_dirty_core_nif(
                        schedule,
                        env.ctx,
                        domain,
                        Some(caller),
                        args,
                        nif_fn,
                        move |outcome| state.finish_dirty_call(caller, outcome),
                    );
                    if spawned.is_err() {
                        // No job was submitted, so none will complete this entry; clear
                        // it, or the live caller's next dirty call would wait on it.
                        vm_state
                            .dirty_calls
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&caller);
                        return BifRet::err(BifErr::SystemLimit);
                    }
                    return await_dirty_bif_ret();
                };
                match resume_dirty_core_nif_on_caller(
                    env.ctx,
                    domain,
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
            // A call without a calling process runs the job to completion here.
            None => {
                let status = run_dirty_core_nif(
                    DirtyCallOpts {
                        flags: schedule,
                        caller_pid: None,
                        caller_alive_on_resume: true,
                    },
                    env.ctx,
                    domain,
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
        {
            let mut map = ATTACHED_VM_HOSTS.lock().unwrap_or_else(|e| e.into_inner());
            // A later attachment under the same key replaced this entry; leave it.
            if map
                .get(&self.resources_key)
                .is_some_and(|entry| entry.as_ptr() == Arc::as_ptr(&self.state))
            {
                map.remove(&self.resources_key);
            }
            ATTACH_GENERATION.fetch_add(1, Ordering::AcqRel);
        }
        self.state.domain.close_and_drain();
    }
}

fn build_load_nif_error_tuple(
    owner: &mut RegionOwner,
    atoms: &dreamvm_core_word::AtomTable,
    reason: &str,
    text: &str,
) -> RawWord {
    let reason_atom = RawWord::atom(atoms.intern(reason));
    let heap_start = owner.young_top;
    let Some((mut err_tup, ov)) = owner.with_heap_mut(|hm| {
        let mut list = RawWord::nil();
        for &b in text.as_bytes().iter().rev() {
            list = hm.alloc_cons(RawWord::small(i64::from(b)), list);
        }
        let inner = hm.alloc_tuple2(reason_atom, list);
        hm.alloc_tuple2(RawWord::atom(ATOM_ERROR), inner)
    }) else {
        return RawWord::atom(atoms.intern("load_failed"));
    };
    if let Some(scratch) = ov {
        owner.absorb_overflow(scratch, heap_start, core::slice::from_mut(&mut err_tup));
    }
    err_tup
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
        let dev_reload = (self.state.callbacks.dev_reload_enabled)();
        // Outside dev-reload mode the VM calls the statically linked NIFs, so
        // it loads their rows too. A dev row and its resources are read from
        // one registry snapshot and one `cdylib` generation.
        let dev = if dev_reload && HAS_DEV_RUSTLER_INITS.load(Ordering::Acquire) {
            let reg = DEV_RUSTLER_REGISTRY
                .read()
                .unwrap_or_else(|e| e.into_inner());
            reg.modules.get(module_name).map(|&entry| {
                let resources: Vec<DevRustlerResourceEntry> = reg
                    .resources
                    .iter()
                    .filter(|r| r.module == module_name && r.native_impl == entry.native_impl)
                    .cloned()
                    .collect();
                (entry, resources)
            })
        } else {
            None
        };
        let (native_impl, load_cb, dylib_gen) = if let Some((entry, _)) = &dev {
            (entry.native_impl, entry.load, entry.dylib_gen)
        } else {
            let init_row = ::inventory::iter::<CoreRustlerModuleInit>
                .into_iter()
                .find(|entry| entry.module == module_name)?;
            (init_row.native_impl, init_row.load, 0)
        };

        // Rustler's `init!` declares no `upgrade` callback, so OTP refuses the
        // load (`erl_nif.c` `erts_load_nif`). Interactive reload rebinds instead
        // (`ADR 0066`).
        let rebind = (self.state.callbacks.allow_nif_upgrade_bypass)();
        if predecessor_has_nif && !rebind {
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
        let mut loader = CoreModuleNifLoader::new(module_name)
            .with_dev_reload(rebind, dylib_gen)
            .with_cdylib_reload(dev.is_some());
        if let Some((_, dev_resources)) = dev {
            for res_decl in dev_resources {
                if !seen_names.insert(res_decl.name) {
                    return Some(Err(load_vetoed(owner)));
                }
                (res_decl.register_fn)(&mut loader);
            }
        } else {
            for res_decl in ::inventory::iter::<CoreRustlerResourceInit> {
                if res_decl.module == module_name && res_decl.native_impl == native_impl {
                    if !seen_names.insert(res_decl.registration.name()) {
                        return Some(Err(load_vetoed(owner)));
                    }
                    (res_decl.register_fn)(&mut loader);
                }
            }
        }

        // The callback must see the caller's term. If it cannot be moved into
        // the load `Env`, the load is refused rather than run on a substitute.
        let Some(load_info_slab) = owner
            .with_bif_ctx(|ctx| DetachedTermSlab::from_heap(&ctx.heap, load_info_raw))
            .and_then(|(res, _)| res.ok())
        else {
            return Some(Err(load_vetoed(owner)));
        };

        let import_failed = Cell::new(false);
        let mut host = VmProcessHost::new(&self.state, caller_pid, 4_000);
        let outcome = loader.run_on_load(
            &self.state.domain,
            &mut host,
            |env| match env.0.bridge.import_slab(&load_info_slab) {
                Ok(raw) => Term { env, raw },
                Err(_) => {
                    import_failed.set(true);
                    Term::list_new_empty(env)
                }
            },
            |env, info| match load_cb {
                _ if import_failed.get() => false,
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

    fn drain_finalizers(&self, limit: usize) {
        if self.state.domain.has_pending_callbacks() {
            let _ = self.state.domain.drain_callbacks_up_to(limit);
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
    domain.set_callback_send_hook(Some(Arc::clone(&callbacks.send_slab)));

    let state = Arc::new(AttachedCoreVmState {
        domain,
        callbacks,
        dirty_calls: Mutex::new(HashMap::new()),
    });
    let mut map = ATTACHED_VM_HOSTS.lock().unwrap_or_else(|e| e.into_inner());
    map.insert(resources_key, Arc::downgrade(&state));
    ATTACH_GENERATION.fetch_add(1, Ordering::AcqRel);
    drop(map);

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_rustler::runtime::{
        CoreModuleNifLoader, SimpleCoreProcessHost, with_core_resource_domain,
    };
    use crate::{Resource, ResourceArc};
    use dreamvm_core_bif::yielding::{BifColdOutcome, take_pending_cold_outcome};
    use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_word::{AtomTable, NodeIdentityTable};
    use std::sync::atomic::AtomicBool;

    fn test_callbacks(
        atoms: Arc<AtomTable>,
        resources: SharedColdResourceTable,
    ) -> CoreVmRustlerCallbacks {
        CoreVmRustlerCallbacks {
            atoms,
            nodes: Arc::new(NodeIdentityTable::new()),
            resources,
            is_alive: Arc::new(|_| true),
            whereis: Arc::new(|_| None),
            send_slab: Arc::new(|_, _| true),
            dirty_done: Arc::new(|_| true),
            active_export: Arc::new(|_, _, _| false),
            make_export_stub: Arc::new(|_, _, _| {}),
            local_funs: None,
            local_node: Arc::new(|| "nonode@nohost".to_owned()),
            dev_reload_enabled: Arc::new(|| false),
            allow_nif_upgrade_bypass: Arc::new(|| false),
        }
    }

    fn run_nif_via_private(
        owner: &mut RegionOwner,
        atoms: &AtomTable,
        resources: &SharedColdResourceTable,
        module: &'static str,
        args: &[RawWord],
        body: impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>> + Send + 'static,
    ) -> Result<RawWord, BifErr> {
        run_nif_scheduled(
            owner,
            atoms,
            resources,
            module,
            args,
            SchedulerFlags::Normal,
            body,
        )
    }

    fn run_nif_scheduled(
        owner: &mut RegionOwner,
        atoms: &AtomTable,
        resources: &SharedColdResourceTable,
        module: &'static str,
        args: &[RawWord],
        schedule: SchedulerFlags,
        body: impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>> + Send + 'static,
    ) -> Result<RawWord, BifErr> {
        run_nif_scheduled_as(
            RawWord::pid(1, 0),
            owner,
            atoms,
            resources,
            module,
            args,
            schedule,
            body,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_nif_scheduled_as(
        caller: RawWord,
        owner: &mut RegionOwner,
        atoms: &AtomTable,
        resources: &SharedColdResourceTable,
        module: &'static str,
        args: &[RawWord],
        schedule: SchedulerFlags,
        body: impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>> + Send + 'static,
    ) -> Result<RawWord, BifErr> {
        let ets = EtsRegistry::new();
        let mut out = Err(BifErr::BadArg);
        let _ = owner.with_bif_ctx(|ctx| {
            let mut core_env = CoreBifEnv {
                ctx,
                self_pid: caller,
                atoms,
                ets: &ets,
                resources,
                persistent_terms: None,
                regex_cache: None,
                schedulers: 1,
                sandbox_surface: dreamvm_core_bif::SandboxSurface::TrustedNode,
                bif_visibility: &dreamvm_core_bif::TRUSTED_BIF_VISIBILITY_MASK,
                bad_culprit: RawWord::nil(),
            };
            let bif_args: Vec<BifVal<'_>> = args
                .iter()
                .map(|&w| BifVal::from_raw_unchecked_call(w))
                .collect();
            let ret = invoke_core_nif_on_env(
                &mut core_env,
                &bif_args,
                schedule,
                module,
                "test_native_impl",
                body,
            );
            out = ret.into_result().map(BifVal::raw);
        });
        out
    }

    fn assert_cold_error_atom(atoms: &AtomTable, expected: &str) {
        let pending = take_pending_cold_outcome().expect("pending cold exception");
        match *pending {
            BifColdOutcome::Exception {
                class, reason_raw, ..
            } => {
                assert_eq!(class, ExcClass::Error);
                let atom_id = reason_raw.as_atom().expect("atom reason");
                assert_eq!(atoms.resolve(atom_id).as_deref(), Some(expected));
            }
            _ => panic!("expected raw cold exception `{expected}`"),
        }
    }

    /// A NIF body that records whether admission let it run.
    fn tracked_body(
        ran: &Arc<AtomicBool>,
    ) -> impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>> + Send + 'static {
        let ran = Arc::clone(ran);
        move |env, _| {
            ran.store(true, Ordering::SeqCst);
            Ok(42_i64.encode(env))
        }
    }

    #[test]
    fn tls_call_cache_hits_rejects_unloaded_and_drops_domain_cleanly() {
        static TEST_MOD: &str = "Elixir.TlsCacheTestMod";
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = SharedColdResourceTable::new();
        let res_key = resources.table_id();

        let lease = attach_core_rustler_vm_impl(
            res_key,
            test_callbacks(Arc::clone(&atoms), resources.clone()),
        );
        let vm_state = lookup_attached_vm_state(res_key).expect("attached vm registered");
        let domain_weak = Arc::downgrade(&vm_state.domain);
        let state_weak = Arc::downgrade(&vm_state);

        let mut owner = RegionOwner::with_capacity(2048, 64);

        // Before module load, `invoke_core_nif_on_env` raises `nif_not_loaded`
        // without running the body.
        let ran = Arc::new(AtomicBool::new(false));
        let ret = run_nif_via_private(
            &mut owner,
            &atoms,
            &resources,
            TEST_MOD,
            &[],
            tracked_body(&ran),
        );
        assert!(ret.is_err());
        assert_cold_error_atom(&atoms, "nif_not_loaded");
        assert!(
            !ran.load(Ordering::SeqCst),
            "unloaded NIF body must not run"
        );

        // Commit `TEST_MOD` via `CoreModuleNifLoader`.
        let mut host = SimpleCoreProcessHost::new(Arc::clone(&vm_state.domain), None, 4_000);
        let epoch_before = vm_state.domain.module_epoch();
        let load_gen = CoreModuleNifLoader::new(TEST_MOD)
            .run_on_load(
                &vm_state.domain,
                &mut host,
                #[allow(clippy::redundant_closure)]
                |env| Term::list_new_empty(env),
                |_, _| true,
            )
            .expect("on_load commits");
        assert_eq!(load_gen, 1);
        let epoch_after = vm_state.domain.module_epoch();
        assert!(epoch_after > epoch_before);
        drop(host);

        // Admitted calls return the body's value and leave the TLS cache keyed
        // to this VM, module, and epoch. Lock-path selection is not observed.
        for i in 0..8_i64 {
            let ret = run_nif_via_private(
                &mut owner,
                &atoms,
                &resources,
                TEST_MOD,
                &[RawWord::small(i)],
                |env, args| {
                    let x: i64 = args[0].decode()?;
                    Ok((x + 10).encode(env))
                },
            )
            .expect("admitted call succeeds");
            assert_eq!(ret.as_small(), Some(i + 10));
        }

        NIF_CALL_CACHE.with(|cell| {
            let cache = cell.borrow();
            assert_eq!(cache.resources_key, res_key);
            assert_eq!(cache.verified_mod_ptr, TEST_MOD.as_ptr() as usize);
            assert_eq!(cache.verified_mod_len, TEST_MOD.len());
            assert_eq!(cache.verified_mod_epoch, epoch_after);
        });

        // Deactivating the module bumps `module_epoch` and immediately rejects calls.
        assert!(vm_state.domain.deactivate_module(TEST_MOD));
        assert!(vm_state.domain.module_epoch() > epoch_after);
        let ran = Arc::new(AtomicBool::new(false));
        let ret = run_nif_via_private(
            &mut owner,
            &atoms,
            &resources,
            TEST_MOD,
            &[],
            tracked_body(&ran),
        );
        assert!(ret.is_err());
        assert_cold_error_atom(&atoms, "nif_not_loaded");
        assert!(
            !ran.load(Ordering::SeqCst),
            "deactivated NIF body must not run"
        );

        // Dropping the lease + local `Arc` MUST leave zero strong references in TLS!
        drop(vm_state);
        drop(lease);
        assert_eq!(
            state_weak.strong_count(),
            0,
            "TLS cache must not retain strong Arc<AttachedCoreVmState>"
        );
        assert_eq!(
            domain_weak.strong_count(),
            0,
            "TLS domain slot must not retain strong Arc<CoreResourceDomain>"
        );
    }

    struct NestedRes(u64);
    impl Resource for NestedRes {}

    #[test]
    fn nested_domains_restore_outer_weak_and_release_both_on_drop() {
        let dom_a = CoreResourceDomain::with_bootstrap_atoms();
        let dom_b = CoreResourceDomain::with_bootstrap_atoms();
        dom_a.register_resource_type::<NestedRes>();
        dom_b.register_resource_type::<NestedRes>();

        let weak_a = Arc::downgrade(&dom_a);
        let weak_b = Arc::downgrade(&dom_b);

        with_core_resource_domain(&dom_a, || {
            let r1 = ResourceArc::new(NestedRes(1));
            assert_eq!(*r1, NestedRes(1));
            assert_eq!(r1.cold.domain_id, dom_a.domain_id());

            with_core_resource_domain(&dom_b, || {
                let r2 = ResourceArc::new(NestedRes(2));
                assert_eq!(*r2, NestedRes(2));
                assert_eq!(r2.cold.domain_id, dom_b.domain_id());
            });

            // Outer domain must still be active and resolvable after nested exit.
            let r3 = ResourceArc::new(NestedRes(3));
            assert_eq!(*r3, NestedRes(3));
            assert_eq!(r3.cold.domain_id, dom_a.domain_id());
        });

        drop(dom_a);
        drop(dom_b);
        assert_eq!(weak_a.strong_count(), 0);
        assert_eq!(weak_b.strong_count(), 0);
    }

    #[test]
    fn normal_consume_timeslice_charges_calling_process_extra_reds() {
        static TEST_MOD: &str = "Elixir.TimesliceChargeTestMod";
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = SharedColdResourceTable::new();
        let res_key = resources.table_id();
        let lease = attach_core_rustler_vm_impl(
            res_key,
            test_callbacks(Arc::clone(&atoms), resources.clone()),
        );
        let vm_state = lookup_attached_vm_state(res_key).expect("attached vm");
        let mut host = SimpleCoreProcessHost::new(Arc::clone(&vm_state.domain), None, 4_000);
        CoreModuleNifLoader::new(TEST_MOD)
            .run_on_load(
                &vm_state.domain,
                &mut host,
                #[allow(clippy::redundant_closure)]
                |env| Term::list_new_empty(env),
                |_, _| true,
            )
            .expect("on_load commits");
        drop(host);

        let mut owner = RegionOwner::with_capacity(2048, 64);
        let ets = EtsRegistry::new();
        let mut observed_extra_reds = 0u32;
        let _ = owner.with_bif_ctx(|ctx| {
            let mut core_env = CoreBifEnv {
                ctx,
                self_pid: RawWord::pid(1, 0),
                atoms: &atoms,
                ets: &ets,
                resources: &resources,
                persistent_terms: None,
                regex_cache: None,
                schedulers: 1,
                sandbox_surface: dreamvm_core_bif::SandboxSurface::TrustedNode,
                bif_visibility: &dreamvm_core_bif::TRUSTED_BIF_VISIBILITY_MASK,
                bad_culprit: RawWord::nil(),
            };
            let ret = invoke_core_nif_on_env(
                &mut core_env,
                &[],
                SchedulerFlags::Normal,
                TEST_MOD,
                "test_native_impl",
                |env, _| {
                    assert!(!crate::schedule::consume_timeslice(env, 25));
                    Ok(1_i64.encode(env))
                },
            );
            assert_eq!(ret.into_result().unwrap().as_small(), Some(1));
            observed_extra_reds = core_env.ctx.extra_reds;
        });
        assert_eq!(observed_extra_reds, 1_000);

        let mut partly_spent_extra_reds = 0u32;
        let _ = owner.with_bif_ctx(|ctx| {
            ctx.reductions_remaining = 500;
            let mut core_env = CoreBifEnv {
                ctx,
                self_pid: RawWord::pid(1, 0),
                atoms: &atoms,
                ets: &ets,
                resources: &resources,
                persistent_terms: None,
                regex_cache: None,
                schedulers: 1,
                sandbox_surface: dreamvm_core_bif::SandboxSurface::TrustedNode,
                bif_visibility: &dreamvm_core_bif::TRUSTED_BIF_VISIBILITY_MASK,
                bad_culprit: RawWord::nil(),
            };
            let ret = invoke_core_nif_on_env(
                &mut core_env,
                &[],
                SchedulerFlags::Normal,
                TEST_MOD,
                "test_native_impl",
                |env, _| {
                    assert!(
                        crate::schedule::consume_timeslice(env, 25),
                        "25% (1,000 reds) must exhaust a turn with 500 reductions remaining"
                    );
                    Ok(2_i64.encode(env))
                },
            );
            assert_eq!(ret.into_result().unwrap().as_small(), Some(2));
            partly_spent_extra_reds = core_env.ctx.extra_reds;
        });
        assert_eq!(partly_spent_extra_reds, 1_000);
        drop(vm_state);
        drop(lease);
    }

    #[test]
    fn explicit_raise_badmap_and_badkey_preserve_bare_atom_reason() {
        static TEST_MOD: &str = "Elixir.BadmapBadkeyReasonMod";
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = SharedColdResourceTable::new();
        let res_key = resources.table_id();
        let lease = attach_core_rustler_vm_impl(
            res_key,
            test_callbacks(Arc::clone(&atoms), resources.clone()),
        );
        let vm_state = lookup_attached_vm_state(res_key).expect("attached vm");
        let mut host = SimpleCoreProcessHost::new(Arc::clone(&vm_state.domain), None, 4_000);
        CoreModuleNifLoader::new(TEST_MOD)
            .run_on_load(
                &vm_state.domain,
                &mut host,
                #[allow(clippy::redundant_closure)]
                |env| Term::list_new_empty(env),
                |_, _| true,
            )
            .expect("on_load commits");
        drop(host);

        let mut owner = RegionOwner::with_capacity(2048, 64);
        for name in ["badmap", "badkey"] {
            let ret = run_nif_via_private(
                &mut owner,
                &atoms,
                &resources,
                TEST_MOD,
                &[],
                move |_, _| Err(Error::RaiseAtom(name)),
            );
            assert!(ret.is_err());
            assert_cold_error_atom(&atoms, name);

            let ret_term = run_nif_via_private(
                &mut owner,
                &atoms,
                &resources,
                TEST_MOD,
                &[],
                move |env, _| {
                    let atom = crate::Atom::from_str(env, name)?;
                    Err(Error::RaiseTerm(Box::new(atom)))
                },
            );
            assert!(ret_term.is_err());
            assert_cold_error_atom(&atoms, name);
        }

        drop(vm_state);
        drop(lease);
    }

    #[test]
    fn nif_call_on_a_vm_without_a_lease_is_not_loaded() {
        let atoms = AtomTable::with_bootstrap();
        let resources = SharedColdResourceTable::new();
        let mut owner = RegionOwner::with_capacity(256, 16);
        let ran = Arc::new(AtomicBool::new(false));
        let ret = run_nif_via_private(
            &mut owner,
            &atoms,
            &resources,
            "Elixir.NoLeaseProbe",
            &[],
            tracked_body(&ran),
        );
        assert!(ret.is_err());
        assert_cold_error_atom(&atoms, "nif_not_loaded");
        assert!(
            !ran.load(Ordering::SeqCst),
            "unleased NIF body must not run"
        );
    }

    #[test]
    fn dropping_an_earlier_lease_keeps_a_later_lease_on_the_same_key() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = SharedColdResourceTable::new();
        let key = resources.table_id();
        let first =
            attach_core_rustler_vm_impl(key, test_callbacks(Arc::clone(&atoms), resources.clone()));
        let second =
            attach_core_rustler_vm_impl(key, test_callbacks(Arc::clone(&atoms), resources.clone()));
        let second_domain = Arc::clone(&lookup_attached_vm_state(key).expect("attached").domain);

        drop(first);
        let current = lookup_attached_vm_state(key).expect("later lease stays attached");
        assert!(Arc::ptr_eq(&current.domain, &second_domain));
        drop(current);
        drop(second);
        assert!(lookup_attached_vm_state(key).is_none());
    }

    struct CountedDestructor(Arc<core::sync::atomic::AtomicUsize>);

    impl Resource for CountedDestructor {
        const IMPLEMENTS_DESTRUCTOR: bool = true;

        fn destructor(self, _env: Env<'_>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn lease_drain_runs_at_most_the_requested_callbacks() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = SharedColdResourceTable::new();
        let key = resources.table_id();
        let lease = attach_core_rustler_vm_impl(key, test_callbacks(atoms, resources.clone()));
        let domain = Arc::clone(&lookup_attached_vm_state(key).expect("attached").domain);
        domain.register_resource_type::<CountedDestructor>();

        let destroyed = Arc::new(core::sync::atomic::AtomicUsize::new(0));
        for _ in 0..3 {
            let resource =
                ResourceArc::new_in_domain(&domain, CountedDestructor(Arc::clone(&destroyed)));
            let handle = resource.handle().expect("cold handle");
            assert!(domain.table.retire_handle(handle));
            drop(resource);
        }

        // Each retired resource needs its cold-table finalizer and then its
        // destructor callback, and both count against the budget.
        lease.drain_finalizers(2);
        assert!(destroyed.load(Ordering::SeqCst) < 3);
        assert!(domain.has_pending_callbacks());
        lease.drain_finalizers(usize::MAX);
        assert_eq!(destroyed.load(Ordering::SeqCst), 3);

        // Plain cold-table finalizers are charged one each.
        let finalized = Arc::new(core::sync::atomic::AtomicUsize::new(0));
        for value in 0..2_u8 {
            let finalized = Arc::clone(&finalized);
            drop(resources.alloc_resource_with_dtor(value, move |_| {
                finalized.fetch_add(1, Ordering::SeqCst);
            }));
        }
        lease.drain_finalizers(1);
        assert_eq!(finalized.load(Ordering::SeqCst), 1);
        lease.drain_finalizers(usize::MAX);
        assert_eq!(finalized.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn destructors_run_on_vm_drop_and_when_resource_arc_outlives_vm_stop() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = SharedColdResourceTable::new();
        let key = resources.table_id();
        let lease = attach_core_rustler_vm_impl(key, test_callbacks(atoms, resources.clone()));
        let domain = Arc::clone(&lookup_attached_vm_state(key).expect("attached").domain);
        domain.register_resource_type::<CountedDestructor>();

        let destroyed_on_lease_drop = Arc::new(core::sync::atomic::AtomicUsize::new(0));
        let destroyed_on_table_drop = Arc::new(core::sync::atomic::AtomicUsize::new(0));
        let destroyed_after_stop = Arc::new(core::sync::atomic::AtomicUsize::new(0));

        // Resource 1: retired while VM is alive, left queued when VM lease drops.
        let r1 = ResourceArc::new_in_domain(
            &domain,
            CountedDestructor(Arc::clone(&destroyed_on_lease_drop)),
        );
        let h1 = r1.handle().expect("cold handle");
        assert!(domain.table.retire_handle(h1));
        drop(r1);

        // Resource 2: still live in the table (held by a BEAM heap custody) when VM table drops.
        let r_live = ResourceArc::new_in_domain(
            &domain,
            CountedDestructor(Arc::clone(&destroyed_on_table_drop)),
        );
        let h2 = r_live.handle().expect("cold handle");
        let _beam_custody = resources.custody(h2).expect("live custody");
        drop(r_live);

        // Resource 3: Rust ResourceArc outlives VM lease, domain, and table drop.
        let r_outlived = ResourceArc::new_in_domain(
            &domain,
            CountedDestructor(Arc::clone(&destroyed_after_stop)),
        );
        let h3 = r_outlived.handle().expect("cold handle");
        assert!(domain.table.retire_handle(h3));

        drop(domain);
        drop(lease);
        // Dropping the lease closes and drains pending callbacks for Resource 1.
        assert_eq!(destroyed_on_lease_drop.load(Ordering::SeqCst), 1);
        assert_eq!(destroyed_on_table_drop.load(Ordering::SeqCst), 0);
        assert_eq!(destroyed_after_stop.load(Ordering::SeqCst), 0);

        // Dropping the VM's cold table runs destructors for live unretired resources.
        drop(resources);
        assert_eq!(destroyed_on_table_drop.load(Ordering::SeqCst), 1);
        assert_eq!(destroyed_after_stop.load(Ordering::SeqCst), 0);

        // Dropping Resource 3 after full VM teardown still runs Resource::destructor synchronously.
        drop(r_outlived);
        assert_eq!(destroyed_after_stop.load(Ordering::SeqCst), 1);
    }

    fn attach_for_load(dev_reload: bool) -> Box<dyn CoreVmRustlerLease> {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = SharedColdResourceTable::new();
        let mut callbacks = test_callbacks(atoms, resources.clone());
        callbacks.dev_reload_enabled = Arc::new(move || dev_reload);
        callbacks.allow_nif_upgrade_bypass = Arc::new(move || dev_reload);
        attach_core_rustler_vm_impl(resources.table_id(), callbacks)
    }

    #[test]
    fn vm_outside_dev_reload_mode_ignores_dev_module_rows() {
        fn refuse(_: Env<'_>, _: Term<'_>) -> bool {
            false
        }
        const MODULE: &str = "Elixir.DevRowModeOffProbe";
        register_dev_rustler_module_init(MODULE, "dev_row_mode_off", Some(refuse), 7);
        finish_dev_rustler_load(true);

        let lease = attach_for_load(false);
        let mut owner = RegionOwner::with_capacity(256, 16);
        // Only a dev row names this module; a VM that does not call dev NIFs
        // has no Rustler module to load for it.
        let outcome = lease.on_module_load(
            MODULE,
            RawWord::pid(1, 0),
            &mut owner,
            RawWord::nil(),
            false,
        );
        assert!(outcome.is_none());
    }

    #[test]
    fn dev_load_sees_each_generation_with_its_complete_resources() {
        static GEN1_REGISTERED: core::sync::atomic::AtomicBool =
            core::sync::atomic::AtomicBool::new(false);
        static GEN2_REGISTERED: core::sync::atomic::AtomicBool =
            core::sync::atomic::AtomicBool::new(false);
        fn gen1_register(_: &mut CoreModuleNifLoader) {
            GEN1_REGISTERED.store(true, Ordering::SeqCst);
        }
        fn gen2_register(_: &mut CoreModuleNifLoader) {
            GEN2_REGISTERED.store(true, Ordering::SeqCst);
        }
        const MODULE: &str = "Elixir.DevGenerationProbe";
        const IMPL: &str = "dev_generation_probe";
        let load = |lease: &dyn CoreVmRustlerLease| {
            GEN1_REGISTERED.store(false, Ordering::SeqCst);
            GEN2_REGISTERED.store(false, Ordering::SeqCst);
            let mut owner = RegionOwner::with_capacity(256, 16);
            let outcome = lease.on_module_load(
                MODULE,
                RawWord::pid(1, 0),
                &mut owner,
                RawWord::nil(),
                false,
            );
            assert!(matches!(outcome, Some(Ok(()))));
            (
                GEN1_REGISTERED.load(Ordering::SeqCst),
                GEN2_REGISTERED.load(Ordering::SeqCst),
            )
        };

        register_dev_rustler_resource_init(MODULE, IMPL, "Probe", gen1_register, 0);
        register_dev_rustler_module_init(MODULE, IMPL, None, 1);
        finish_dev_rustler_load(true);
        let lease = attach_for_load(true);
        assert_eq!(load(lease.as_ref()), (true, false));

        // Generation 2 has staged its declarations but its load is not accepted.
        register_dev_rustler_resource_init(MODULE, IMPL, "Probe", gen2_register, 0);
        register_dev_rustler_module_init(MODULE, IMPL, None, 2);
        assert_eq!(load(lease.as_ref()), (true, false));

        finish_dev_rustler_load(true);
        assert_eq!(load(lease.as_ref()), (false, true));
    }

    /// The registry's rows for `module`: its module row, then its resources, each
    /// as `(native_impl, generation)` and, for resources, `(native_impl, name)`.
    #[allow(clippy::type_complexity)]
    fn dev_rows(
        module: &str,
    ) -> (
        Option<(&'static str, u32)>,
        Vec<(&'static str, &'static str)>,
    ) {
        let reg = DEV_RUSTLER_REGISTRY
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            reg.modules
                .get(module)
                .map(|m| (m.native_impl, m.dylib_gen)),
            reg.resources
                .iter()
                .filter(|r| r.module == module)
                .map(|r| (r.native_impl, r.name))
                .collect(),
        )
    }

    fn no_register(_: &mut CoreModuleNifLoader) {}

    #[test]
    fn a_library_taking_over_a_module_at_a_lower_generation_replaces_its_rows() {
        const MODULE: &str = "Elixir.DevOwnerChangeProbe";
        // Generations count per crate, so a library's first load can follow
        // another library's seventh.
        register_dev_rustler_resource_init(MODULE, "owner_a", "Probe", no_register, 0);
        register_dev_rustler_module_init(MODULE, "owner_a", None, 7);
        finish_dev_rustler_load(true);
        assert_eq!(
            dev_rows(MODULE),
            (Some(("owner_a", 7)), vec![("owner_a", "Probe")])
        );

        register_dev_rustler_resource_init(MODULE, "owner_b", "Other", no_register, 0);
        register_dev_rustler_module_init(MODULE, "owner_b", None, 1);
        finish_dev_rustler_load(true);
        assert_eq!(
            dev_rows(MODULE),
            (Some(("owner_b", 1)), vec![("owner_b", "Other")]),
            "the row and its resources belong to one library"
        );
    }

    #[test]
    fn a_rejected_load_publishes_nothing_and_its_retry_starts_clean() {
        const MODULE: &str = "Elixir.DevRejectedLoadProbe";
        const IMPL: &str = "rejected_load";
        register_dev_rustler_resource_init(MODULE, IMPL, "Probe", no_register, 0);
        register_dev_rustler_resource_init(MODULE, IMPL, "Extra", no_register, 0);
        register_dev_rustler_module_init(MODULE, IMPL, None, 2);
        finish_dev_rustler_load(false);
        assert_eq!(dev_rows(MODULE), (None, vec![]));

        // The retry reuses generation 2 and omits `Extra`.
        register_dev_rustler_resource_init(MODULE, IMPL, "Probe", no_register, 0);
        register_dev_rustler_module_init(MODULE, IMPL, None, 2);
        finish_dev_rustler_load(true);
        assert_eq!(dev_rows(MODULE), (Some((IMPL, 2)), vec![(IMPL, "Probe")]));
    }

    #[test]
    fn a_rejected_load_leaves_the_published_generation_serving() {
        const MODULE: &str = "Elixir.DevRejectedKeepsCurrentProbe";
        const IMPL: &str = "rejected_keeps_current";
        register_dev_rustler_resource_init(MODULE, IMPL, "Probe", no_register, 0);
        register_dev_rustler_module_init(MODULE, IMPL, None, 1);
        finish_dev_rustler_load(true);
        let current = dev_rows(MODULE);

        register_dev_rustler_resource_init(MODULE, IMPL, "Other", no_register, 0);
        register_dev_rustler_module_init(MODULE, IMPL, None, 2);
        finish_dev_rustler_load(false);
        assert_eq!(dev_rows(MODULE), current);
    }

    #[test]
    fn a_name_declared_twice_in_one_load_keeps_the_last_declaration() {
        static FIRST: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        static LAST: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        fn first(_: &mut CoreModuleNifLoader) {
            FIRST.store(true, Ordering::SeqCst);
        }
        fn last(_: &mut CoreModuleNifLoader) {
            LAST.store(true, Ordering::SeqCst);
        }
        const MODULE: &str = "Elixir.DevDuplicateNameProbe";
        const IMPL: &str = "duplicate_name";
        register_dev_rustler_resource_init(MODULE, IMPL, "Probe", first, 0);
        register_dev_rustler_resource_init(MODULE, IMPL, "Probe", last, 0);
        register_dev_rustler_module_init(MODULE, IMPL, None, 3);
        finish_dev_rustler_load(true);
        assert_eq!(dev_rows(MODULE), (Some((IMPL, 3)), vec![(IMPL, "Probe")]));

        let lease = attach_for_load(true);
        let mut owner = RegionOwner::with_capacity(256, 16);
        let outcome = lease.on_module_load(
            MODULE,
            RawWord::pid(1, 0),
            &mut owner,
            RawWord::nil(),
            false,
        );
        assert!(matches!(outcome, Some(Ok(()))));
        assert!(LAST.load(Ordering::SeqCst));
        assert!(!FIRST.load(Ordering::SeqCst));
    }

    #[test]
    fn load_info_that_cannot_be_transferred_vetoes_instead_of_substituting() {
        static CALLBACK_RAN: core::sync::atomic::AtomicBool =
            core::sync::atomic::AtomicBool::new(false);
        fn accept(_: Env<'_>, _: Term<'_>) -> bool {
            CALLBACK_RAN.store(true, Ordering::SeqCst);
            true
        }
        const MODULE: &str = "Elixir.LoadInfoTransferProbe";
        register_dev_rustler_module_init(MODULE, "load_info_transfer", Some(accept), 1);
        finish_dev_rustler_load(true);

        let lease = attach_for_load(true);
        let mut owner = RegionOwner::with_capacity(256, 16);
        let (tuple, _) = owner
            .with_heap_mut(|hm| hm.alloc_tuple2(RawWord::small(1), RawWord::small(2)))
            .expect("allocate tuple");
        // A tuple pointer past the end of the heap cannot be detached.
        let dangling = RawWord::direct(tuple.tag(), tuple.ptr_space(), 1 << 40);
        let outcome = lease.on_module_load(MODULE, RawWord::pid(1, 0), &mut owner, dangling, false);
        assert!(matches!(outcome, Some(Err(_))));
        assert!(!CALLBACK_RAN.load(Ordering::SeqCst));
    }

    #[test]
    fn load_nif_error_tuple_overflow_preserves_existing_young_heap_objects() {
        let atoms = AtomTable::with_bootstrap();
        // Tiny nursery so allocating the error charlist + tuples MUST spill to OverflowScratch.
        let mut owner = RegionOwner::with_capacity(16, 8);
        let (existing_tup, ov) = owner
            .with_heap_mut(|hm| hm.alloc_tuple2(RawWord::small(123), RawWord::small(456)))
            .expect("allocate pre-existing young tuple");
        assert!(ov.is_none());
        let pre_gc_count = owner.gc_count;

        let err_tup = build_load_nif_error_tuple(
            &mut owner,
            &atoms,
            "load",
            "Library load-call unsuccessful (1).",
        );
        assert_eq!(
            owner.gc_count, pre_gc_count,
            "overflowing load error must absorb in place instead of running unrooted minor GC"
        );

        // Pre-existing unrooted young object must still be intact at its original coordinate.
        owner
            .with_turn_read(existing_tup, |read, bw| {
                assert_eq!(read.tuple_arity(bw), Some(2));
                assert_eq!(
                    read.tuple_element_1based(bw, 1)
                        .and_then(|w| w.raw().as_small()),
                    Some(123)
                );
                assert_eq!(
                    read.tuple_element_1based(bw, 2)
                        .and_then(|w| w.raw().as_small()),
                    Some(456)
                );
            })
            .expect("existing young tuple remains readable");

        // Returned `{error, {load, "Library load-call unsuccessful (1)."}}` must also be valid.
        owner
            .with_turn_read(err_tup, |read, bw| {
                assert_eq!(read.tuple_arity(bw), Some(2));
                assert_eq!(
                    read.tuple_element_1based(bw, 1)
                        .and_then(|w| w.raw().as_atom()),
                    Some(ATOM_ERROR)
                );
                let inner = read.tuple_element_1based(bw, 2).expect("inner tuple");
                assert_eq!(read.tuple_arity(inner), Some(2));
                let reason_id = read
                    .tuple_element_1based(inner, 1)
                    .and_then(|w| w.raw().as_atom())
                    .expect("reason atom");
                assert_eq!(atoms.resolve(reason_id).as_deref(), Some("load"));
                let mut cur = read.tuple_element_1based(inner, 2).expect("charlist");
                let mut bytes = Vec::new();
                while let Some((h, t)) = read.as_cons(cur) {
                    bytes.push(h.raw().as_small().expect("byte") as u8);
                    cur = t;
                }
                assert!(cur.raw().is_nil());
                assert_eq!(
                    String::from_utf8(bytes).unwrap(),
                    "Library load-call unsuccessful (1)."
                );
            })
            .expect("error tuple remains readable");
    }

    impl PartialEq for NestedRes {
        fn eq(&self, other: &Self) -> bool {
            self.0 == other.0
        }
    }

    impl core::fmt::Debug for NestedRes {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.debug_tuple("NestedRes").field(&self.0).finish()
        }
    }
    /// An attached VM with a loaded module for dirty calls, and the receiver of
    /// the pids its completed jobs wake.
    struct DirtyProbe {
        atoms: Arc<AtomTable>,
        resources: SharedColdResourceTable,
        vm_state: Arc<AttachedCoreVmState>,
        wakeups: std::sync::mpsc::Receiver<RawWord>,
        _lease: Box<dyn CoreVmRustlerLease>,
    }

    impl DirtyProbe {
        const MODULE: &'static str = "Elixir.DirtyProbeMod";

        fn attach() -> Self {
            let atoms = Arc::new(AtomTable::with_bootstrap());
            let resources = SharedColdResourceTable::new();
            let res_key = resources.table_id();
            let (woken, wakeups) = std::sync::mpsc::channel();
            let mut callbacks = test_callbacks(Arc::clone(&atoms), resources.clone());
            callbacks.dirty_done = Arc::new(move |pid| woken.send(pid).is_ok());
            let lease = attach_core_rustler_vm_impl(res_key, callbacks);
            let vm_state = lookup_attached_vm_state(res_key).expect("attached vm registered");

            let mut host = SimpleCoreProcessHost::new(Arc::clone(&vm_state.domain), None, 4_000);
            CoreModuleNifLoader::new(Self::MODULE)
                .run_on_load(
                    &vm_state.domain,
                    &mut host,
                    #[allow(clippy::redundant_closure)]
                    |env| Term::list_new_empty(env),
                    |_, _| true,
                )
                .expect("on_load commits");
            drop(host);
            Self {
                atoms,
                resources,
                vm_state,
                wakeups,
                _lease: lease,
            }
        }

        /// One dirty call by `caller`; a call that parks returns an error and leaves
        /// a pending outcome, which this takes.
        fn call(
            &self,
            caller: RawWord,
            owner: &mut RegionOwner,
            args: &[RawWord],
            body: impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>> + Send + 'static,
        ) -> Result<RawWord, BifErr> {
            let out = run_nif_scheduled_as(
                caller,
                owner,
                &self.atoms,
                &self.resources,
                Self::MODULE,
                args,
                SchedulerFlags::DirtyCpu,
                body,
            );
            let _ = take_pending_cold_outcome();
            out
        }

        fn running_calls(&self) -> Vec<RawWord> {
            let mut pids: Vec<RawWord> = self
                .vm_state
                .dirty_calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .keys()
                .copied()
                .collect();
            pids.sort_by_key(|p| p.0);
            pids
        }

        fn woken(&self) -> RawWord {
            self.wakeups
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("a completed job wakes its caller")
        }
    }

    fn answer<'a>(env: Env<'a>, _: &[Term<'a>]) -> NifResult<Term<'a>> {
        Ok(42_i64.encode(env))
    }

    /// A tuple pointer past the end of the heap, which cannot be detached.
    fn undetachable_arg(owner: &mut RegionOwner) -> RawWord {
        let (tuple, _) = owner
            .with_heap_mut(|hm| hm.alloc_tuple2(RawWord::small(1), RawWord::small(2)))
            .expect("allocate tuple");
        RawWord::direct(tuple.tag(), tuple.ptr_space(), 1 << 40)
    }

    #[test]
    fn a_dirty_pool_that_cannot_start_refuses_the_call_and_the_same_pid_retries() {
        crate::core_rustler::runtime::use_private_dirty_cpu_pool(None);
        let probe = DirtyProbe::attach();
        let mut owner = RegionOwner::with_capacity(2048, 64);
        let caller = RawWord::pid(1, 0);

        // The pool cannot start its workers: the call fails as a system limit and
        // leaves no job recorded for the live caller.
        crate::core_rustler::runtime::FAIL_NEXT_DIRTY_POOL_START.set(true);
        assert_eq!(
            probe.call(caller, &mut owner, &[], answer),
            Err(BifErr::SystemLimit)
        );
        assert!(
            probe.running_calls().is_empty(),
            "the refused call left a `Running` job behind"
        );

        // The same pid calls again: the job is submitted, not mistaken for the one
        // that never was, and its completion wakes the caller.
        assert!(probe.call(caller, &mut owner, &[], answer).is_err());
        assert_eq!(probe.woken(), caller);
        let resumed = probe
            .call(caller, &mut owner, &[], answer)
            .expect("the re-run takes the finished job");
        assert_eq!(resumed.as_small(), Some(42));
    }

    #[test]
    fn an_undetachable_argument_is_a_bad_arg_before_a_cold_pool_starts() {
        crate::core_rustler::runtime::use_private_dirty_cpu_pool(None);
        let probe = DirtyProbe::attach();
        let mut owner = RegionOwner::with_capacity(2048, 64);
        let caller = RawWord::pid(1, 0);
        let bad = undetachable_arg(&mut owner);

        // A start failure waits for the first call that would use a worker.
        crate::core_rustler::runtime::FAIL_NEXT_DIRTY_POOL_START.set(true);
        assert!(
            probe.call(caller, &mut owner, &[bad], answer).is_err(),
            "the caller parks on its finished call"
        );
        assert_eq!(probe.woken(), caller);
        assert_eq!(
            probe.call(caller, &mut owner, &[bad], answer),
            Err(BifErr::BadArg),
            "the malformed call fails as `badarg`, not as a failed pool start"
        );
        assert!(
            crate::core_rustler::runtime::FAIL_NEXT_DIRTY_POOL_START.get(),
            "no pool start was attempted for the malformed call"
        );

        // A well-formed call then meets the start failure.
        assert_eq!(
            probe.call(caller, &mut owner, &[], answer),
            Err(BifErr::SystemLimit)
        );
        assert!(probe.running_calls().is_empty());
    }

    #[test]
    fn a_saturated_dirty_pool_refuses_before_detaching_and_the_same_pid_retries() {
        use std::sync::mpsc;
        use std::time::Duration;

        // One worker and one queued job fill the pool.
        crate::core_rustler::runtime::use_private_dirty_cpu_pool(Some((1, 1)));
        let probe = DirtyProbe::attach();
        let mut owner = RegionOwner::with_capacity(2048, 64);
        let (busy, queued, refused) = (RawWord::pid(1, 0), RawWord::pid(2, 0), RawWord::pid(3, 0));
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();

        assert!(
            probe
                .call(busy, &mut owner, &[], move |env, _| {
                    started_tx.send(()).unwrap();
                    let _ = release_rx.recv();
                    Ok(1_i64.encode(env))
                })
                .is_err(),
            "the first caller parks on the worker"
        );
        started_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            probe
                .call(queued, &mut owner, &[], |env, _| Ok(2_i64.encode(env)))
                .is_err(),
            "the second caller parks on the queue"
        );

        // The refused call's argument cannot be detached; seeing `system_limit`
        // rather than `badarg` shows the queue refused it first.
        let bad = undetachable_arg(&mut owner);
        assert_eq!(
            probe.call(refused, &mut owner, &[bad], |env, _| Ok(3_i64.encode(env))),
            Err(BifErr::SystemLimit)
        );
        let mut held = vec![busy, queued];
        held.sort_by_key(|p| p.0);
        assert_eq!(
            probe.running_calls(),
            held,
            "the refused caller left no `Running` entry"
        );

        // Draining the pool lets the same pid call again.
        release_tx.send(()).unwrap();
        let mut finished = [probe.woken(), probe.woken()];
        finished.sort_by_key(|p| p.0);
        assert_eq!(finished.as_slice(), held.as_slice());
        assert!(probe.call(refused, &mut owner, &[], answer).is_err());
        assert_eq!(probe.woken(), refused);
        let resumed = probe
            .call(refused, &mut owner, &[], answer)
            .expect("the retry's job completed");
        assert_eq!(resumed.as_small(), Some(42));
    }
}
