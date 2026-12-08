//! Execution, resource-lifecycle, module-load staging, and dirty-worker runtime
//! for [`crate::core_rustler`].

use core::any::{Any, TypeId};
use core::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering as AtomicOrd};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock, RwLock, Weak};

use dreamvm_core_bif::nif_rustler_bridge::{
    ActiveExportFn, DetachedArena, DetachedTermSlab, MakeExportStubFn, NifError, ResourceTableRef,
    with_nif_env,
};
use dreamvm_core_bif::{BIF_RAW, BifCtx, BifErr, BifRet, BifVal, CoreBifEnv, CoreBifRegistration};
use dreamvm_core_heap::cold_resources::{
    ResourceArc as ColdResourceArc, ResourceLayoutMeta, ResourceMonitor, SharedColdResourceTable,
};
use dreamvm_core_heap::etf_wire::SharedLocalFunResolver;
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_ERROR, AtomTable, NodeIdentityTable, RawWord, SMALL_MAX,
};
use dreamvm_resources::CaughtDispatch;

use super::{
    BridgeHolder, CoreArcPinArena, CoreEnvFrame, Decoder, DirectNifCallBridge, Encoder, Env,
    ErasedBridge, Error, LocalPid, Monitor, NifResult, Resource, ResourceArc, ResourceInitError,
    SchedulerFlags, Term,
};

static NEXT_CORE_DOMAIN_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_CORE_MONITOR_ID: AtomicU64 = AtomicU64::new(1);

/// Takes the next monitor id, or `None` once every id a small-word reference can
/// carry is spent. The resource table identifies a monitor by that small word, so
/// an id beyond it would name a different monitor there than in the shim's map.
fn next_monitor_id(counter: &AtomicU64) -> Option<u64> {
    counter
        .try_update(AtomicOrd::Relaxed, AtomicOrd::Relaxed, |id| {
            (id <= SMALL_MAX.unsigned_abs()).then_some(id + 1)
        })
        .ok()
}
static PROBE_DOMAIN: LazyLock<Arc<CoreResourceDomain>> =
    LazyLock::new(CoreResourceDomain::with_bootstrap_atoms);

const TYPE_CACHE_SLOTS: usize = 4;

#[derive(Clone, Copy)]
struct TypeInstanceCacheEntry {
    domain_id: u64,
    type_epoch: u64,
    type_id: Option<TypeId>,
    type_instance: u64,
    /// The reload generation of the registration an allocation lookup selected,
    /// cached with its instance; `None` for an entry only the current-instance
    /// check wrote.
    allocation_gen: Option<u32>,
}

impl TypeInstanceCacheEntry {
    const EMPTY: Self = Self {
        domain_id: 0,
        type_epoch: 0,
        type_id: None,
        type_instance: 0,
        allocation_gen: None,
    };
}

std::thread_local! {
    static ACTIVE_DOMAIN_ID: Cell<u64> = const { Cell::new(0) };
    static CACHED_DOMAIN_ID: Cell<u64> = const { Cell::new(0) };
    static CACHED_DOMAIN_WEAK: RefCell<Weak<CoreResourceDomain>> = const { RefCell::new(Weak::new()) };
    static TYPE_INSTANCE_CACHE: [Cell<TypeInstanceCacheEntry>; TYPE_CACHE_SLOTS] = const {
        [
            Cell::new(TypeInstanceCacheEntry::EMPTY),
            Cell::new(TypeInstanceCacheEntry::EMPTY),
            Cell::new(TypeInstanceCacheEntry::EMPTY),
            Cell::new(TypeInstanceCacheEntry::EMPTY),
        ]
    };
    static RESOURCE_CALLBACK_DEPTH: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn current_core_resource_domain_local() -> Option<Arc<CoreResourceDomain>> {
    let active_id = ACTIVE_DOMAIN_ID.with(Cell::get);
    if active_id == 0 || CACHED_DOMAIN_ID.with(Cell::get) != active_id {
        return None;
    }
    CACHED_DOMAIN_WEAK.with(|slot| slot.borrow().upgrade())
}

pub(crate) fn current_core_resource_domain() -> Option<Arc<CoreResourceDomain>> {
    current_core_resource_domain_local().or_else(crate::__private::try_host_current_domain)
}

pub(crate) fn in_core_resource_callback() -> bool {
    RESOURCE_CALLBACK_DEPTH.with(|d| d.get() != 0)
}

struct DomainScopeGuard {
    prev_active: u64,
    restore_cached: Option<(u64, Weak<CoreResourceDomain>)>,
}

impl Drop for DomainScopeGuard {
    #[inline]
    fn drop(&mut self) {
        ACTIVE_DOMAIN_ID.with(|cell| cell.set(self.prev_active));
        if let Some((prev_id, prev_weak)) = self.restore_cached.take() {
            CACHED_DOMAIN_ID.with(|cell| cell.set(prev_id));
            CACHED_DOMAIN_WEAK.with(|slot| {
                *slot.borrow_mut() = prev_weak;
            });
        }
    }
}

#[cold]
#[inline(never)]
fn install_cached_domain_weak(
    id: u64,
    domain: &Arc<CoreResourceDomain>,
    prev_active: u64,
) -> Option<(u64, Weak<CoreResourceDomain>)> {
    let prev_cached_id = CACHED_DOMAIN_ID.with(|cell| cell.replace(id));
    let prev_weak = CACHED_DOMAIN_WEAK
        .with(|slot| core::mem::replace(&mut *slot.borrow_mut(), Arc::downgrade(domain)));
    if prev_active != 0 {
        Some((prev_cached_id, prev_weak))
    } else {
        None
    }
}

/// Install `domain` as the active [`CoreResourceDomain`] on the current thread for `body`.
#[inline]
pub fn with_core_resource_domain<R>(
    domain: &Arc<CoreResourceDomain>,
    body: impl FnOnce() -> R,
) -> R {
    let id = domain.domain_id;
    let prev_active = ACTIVE_DOMAIN_ID.with(|cell| cell.replace(id));
    let restore_cached = if CACHED_DOMAIN_ID.with(Cell::get) == id {
        None
    } else {
        install_cached_domain_weak(id, domain, prev_active)
    };
    let _guard = DomainScopeGuard {
        prev_active,
        restore_cached,
    };
    body()
}

struct CallbackDepthGuard;

impl Drop for CallbackDepthGuard {
    fn drop(&mut self) {
        RESOURCE_CALLBACK_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

fn with_core_resource_callback<R>(body: impl FnOnce() -> R) -> R {
    RESOURCE_CALLBACK_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
    let _guard = CallbackDepthGuard;
    body()
}

// ============================================================================
// Erased & Typed Resource Holders (`0` locks on `Deref`, `destructor(self, env)` on final drop)
// ============================================================================

/// Type-erased cold resource wrapper stored inside `SharedColdResourceTable`.
///
/// Field declaration order is significant under RFC 1857: `payload` (`Arc<T>`) drops
/// before `holder` (`Arc<CoreResHolder<T>>`), ensuring `Arc::try_unwrap` inside
/// `CoreResHolder<T>::drop` observes `strong_count == 1` in safe Rust on final retirement.
pub struct CoreErasedResource {
    pub(crate) domain_id: u64,
    pub(crate) domain: Weak<CoreResourceDomain>,
    pub(crate) type_id: TypeId,
    /// The registration of `type_id` that created this resource.
    pub(crate) type_instance: u64,
    pub(crate) layout: ResourceLayoutMeta,
    pub(crate) payload: Arc<dyn Any + Send + Sync>,
    pub(crate) holder: Arc<dyn Any + Send + Sync>,
}

type DestructorRunnerFn = Box<dyn FnOnce(Env<'_>) -> bool + Send>;

fn run_detached_destructor(
    domain_id: u64,
    atoms: &Arc<AtomTable>,
    table: &Weak<SharedColdResourceTable>,
    dtor: DestructorRunnerFn,
) {
    let resolved_table = table
        .upgrade()
        .unwrap_or_else(|| Arc::new(SharedColdResourceTable::new()));
    let _caught = CaughtDispatch::new();
    dreamvm_core_bif::scheduler_thread::with_scheduler_thread(|| {
        with_core_resource_callback(|| {
            let mut arena =
                DetachedArena::with_atoms_and_resources(Arc::clone(atoms), resolved_table);
            let _ = catch_unwind(AssertUnwindSafe(|| {
                arena.run(|bridge_env| {
                    let holder = BridgeHolder { bridge: bridge_env };
                    let frame = CoreEnvFrame {
                        bridge: &holder,
                        atoms,
                        arc_pins: CoreArcPinArena::new(),
                        ctx: CoreCallContext {
                            domain_id,
                            caller_pid: None,
                            is_dirty: false,
                            domain: None,
                            host: None,
                            staging: None,
                        },
                        system_limit_refused: Cell::new(false),
                        _brand: core::marker::PhantomData,
                    };
                    let env = Env(&frame);
                    let _ = dtor(env);
                });
            }));
        });
    });
}

pub(crate) struct CoreResHolder<T: Resource> {
    value: Option<Arc<T>>,
    pub(crate) domain: Weak<CoreResourceDomain>,
    domain_id: u64,
    atoms: Arc<AtomTable>,
    table: Weak<SharedColdResourceTable>,
}

impl<T: Resource> Drop for CoreResHolder<T> {
    fn drop(&mut self) {
        if !T::IMPLEMENTS_DESTRUCTOR {
            return;
        }
        let Some(arc_val) = self.value.take() else {
            return;
        };
        let Ok(val) = Arc::try_unwrap(arc_val) else {
            return;
        };
        let dtor: DestructorRunnerFn = Box::new(move |env| {
            catch_unwind(AssertUnwindSafe(move || {
                val.destructor(env);
            }))
            .is_ok()
        });
        if let Some(domain) = self.domain.upgrade() {
            match domain.try_enqueue_destructor(dtor) {
                Ok(()) => return,
                Err(dtor) => {
                    run_detached_destructor(self.domain_id, &self.atoms, &self.table, dtor);
                    return;
                }
            }
        }
        run_detached_destructor(self.domain_id, &self.atoms, &self.table, dtor);
    }
}

pub(crate) fn alloc_erased_resource_local(
    domain: &Arc<CoreResourceDomain>,
    type_id: TypeId,
    type_instance: u64,
    layout: ResourceLayoutMeta,
    payload: Arc<dyn Any + Send + Sync>,
    holder: Arc<dyn Any + Send + Sync>,
    backing_bytes: usize,
) -> ColdResourceArc<CoreErasedResource> {
    let erased = Arc::new(CoreErasedResource {
        domain_id: domain.domain_id,
        domain: Arc::downgrade(domain),
        type_id,
        type_instance,
        layout,
        payload,
        holder,
    });
    let (_id, cold) =
        domain
            .table
            .alloc_resource_arc_sized_with_layout(erased, None, backing_bytes, layout);
    cold
}

type DownRunnerFn = for<'a> fn(
    payload: &'a (dyn Any + Send + Sync),
    stored_layout: &ResourceLayoutMeta,
    env: Env<'a>,
    pid: LocalPid,
    monitor: Monitor,
) -> CallbackOutcome;

/// Run `T::down` when the payload still reborrows as `T`; otherwise the callback is
/// skipped rather than reported as run.
fn run_typed_down<'a, T: Resource>(
    payload: &'a (dyn Any + Send + Sync),
    stored_layout: &ResourceLayoutMeta,
    env: Env<'a>,
    pid: LocalPid,
    monitor: Monitor,
) -> CallbackOutcome {
    let ran = catch_unwind(AssertUnwindSafe(|| {
        T::dev_reborrow_verified(payload, stored_layout).map(|val| val.down(env, pid, monitor))
    }));
    match ran {
        Ok(Some(())) => CallbackOutcome::DownOk,
        Ok(None) => CallbackOutcome::DownSkipped,
        Err(_) => CallbackOutcome::Panicked,
    }
}

/// Each registration of a resource type is a type of its own, as each
/// `enif_open_resource_type(..., ERL_NIF_RT_CREATE)` is in OTP: a library loaded
/// again after its predecessor was purged opens new types, and a resource made
/// by the purged library's type is not one of them.
static NEXT_TYPE_INSTANCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
struct RegisteredTypeMeta {
    type_id: TypeId,
    instance: u64,
    /// The BEAM module whose load registered the type. OTP keys a resource type by
    /// `(module, name)`, so a reload retires only its own module's rows. A type
    /// registered outside a module load belongs to the unnamed module `""`.
    module: &'static str,
    type_name: &'static str,
    layout_hash: u64,
    size: usize,
    align: usize,
    dylib_gen: u32,
    from_cdylib: bool,
}

impl RegisteredTypeMeta {
    /// Whether a type with this logical identity and shape can use the type instance
    /// this row registered: the same non-zero layout hash, size and alignment.
    fn layout_matches(&self, layout_hash: u64, size: usize, align: usize) -> bool {
        layout_hash != 0
            && self.layout_hash == layout_hash
            && self.size == size
            && self.align == align
    }

    fn of<T: Resource>() -> Self {
        Self::of_with_gen::<T>(0)
    }

    /// Whether this row is `module`'s type named `type_name`.
    fn is_named(&self, module: &str, type_name: &str) -> bool {
        self.module == module && self.type_name == type_name
    }

    fn of_with_gen<T: Resource>(dylib_gen: u32) -> Self {
        let type_name = if T::TYPE_NAME.is_empty() {
            core::any::type_name::<T>()
        } else {
            T::TYPE_NAME
        };
        Self {
            type_id: TypeId::of::<T>(),
            instance: NEXT_TYPE_INSTANCE.fetch_add(1, AtomicOrd::Relaxed),
            module: "",
            type_name,
            layout_hash: T::LAYOUT_HASH,
            size: core::mem::size_of::<T>(),
            align: core::mem::align_of::<T>(),
            dylib_gen,
            from_cdylib: false,
        }
    }
}

struct ActiveProcessMonitor {
    monitor: Monitor,
    target_pid: RawWord,
    stored_layout: ResourceLayoutMeta,
    weak_payload: Weak<dyn Any + Send + Sync>,
    weak_holder: Weak<dyn Any + Send + Sync>,
    down_runner: DownRunnerFn,
}

enum PendingCoreResourceCallback {
    Down {
        holder: Arc<dyn Any + Send + Sync>,
        weak_payload: Weak<dyn Any + Send + Sync>,
        stored_layout: ResourceLayoutMeta,
        down_runner: DownRunnerFn,
        pid: LocalPid,
        monitor: Monitor,
    },
    Destructor(DestructorRunnerFn),
}

/// Summary returned by [`CoreResourceDomain::drain_callbacks`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CoreCallbackDrainReport {
    /// Number of `Resource::down` callbacks executed without panicking.
    pub down_callbacks_ran: usize,
    /// Number of `Resource::down` callbacks not run because the resource was already
    /// gone or no longer reborrows as its type.
    pub down_callbacks_skipped: usize,
    /// Number of `Resource::destructor` callbacks executed without panicking.
    pub destructors_ran: usize,
    /// Number of callbacks isolated by `catch_unwind`.
    pub panicked_callbacks: usize,
}

type CallbackSendHook = Arc<dyn Fn(RawWord, DetachedTermSlab) -> bool + Send + Sync>;
type VmIsAliveHook = Arc<dyn Fn(RawWord) -> bool + Send + Sync>;
type VmWhereisHook = Arc<dyn Fn(&str) -> Option<RawWord> + Send + Sync>;

/// What a VM's own term codec uses beyond its atom table.
pub(crate) struct VmTermCodec {
    /// Records the VM's own node name and creation beside the remote nodes its terms name.
    pub(crate) nodes: Arc<NodeIdentityTable>,
    /// `None` without a code server.
    pub(crate) local_funs: Option<SharedLocalFunResolver>,
    pub(crate) active_export: ActiveExportFn,
    pub(crate) make_export_stub: MakeExportStubFn,
}

/// Per-VM cold-resource, process-liveness, and callback-drain domain backed by
/// [`SharedColdResourceTable`].
///
/// A hot-reloaded leaf reads the host's instance directly, so any change to these
/// fields, or to those of a shim type they hold, bumps
/// [`RUSTLER_DOMAIN_LAYOUT_REVISION`](dreamvm_host_runtime::dev_reload::RUSTLER_DOMAIN_LAYOUT_REVISION).
pub struct CoreResourceDomain {
    domain_id: u64,
    /// Canonical `AtomTable` for this VM domain.
    pub atoms: Arc<AtomTable>,
    /// Underlying generational `SharedColdResourceTable` (`HDR_COLD_HANDLE`).
    pub table: Arc<SharedColdResourceTable>,
    module_epoch: AtomicU64,
    type_epoch: AtomicU64,
    closed: core::sync::atomic::AtomicBool,
    pending_callback_count: AtomicUsize,
    /// One row per `(module, Rust type)`: two modules that register one shared Rust
    /// type each keep their own row, and a reload retires only its module's.
    registered_types: RwLock<HashMap<(&'static str, TypeId), RegisteredTypeMeta>>,
    /// The modules each Rust type was committed under, oldest commit first. A row a
    /// reload retires leaves its owner here, so the type's own handles still
    /// resolve their module's rows.
    type_owners: RwLock<HashMap<TypeId, Vec<&'static str>>>,
    activated_modules: RwLock<HashMap<String, u64>>,
    live_pids: RwLock<HashSet<RawWord>>,
    registered_names: RwLock<HashMap<String, RawWord>>,
    monitors: Mutex<HashMap<u64, ActiveProcessMonitor>>,
    pending_callbacks: Mutex<VecDeque<PendingCoreResourceCallback>>,
    callback_outbox: Mutex<Vec<(RawWord, DetachedTermSlab)>>,
    callback_send_hook: Mutex<Option<CallbackSendHook>>,
    vm_is_alive_hook: RwLock<Option<VmIsAliveHook>>,
    vm_whereis_hook: RwLock<Option<VmWhereisHook>>,
    /// Unset outside a VM. It lives here because a hot-reloaded leaf gets its
    /// VM's domain with each call, while the shim's statics there are its own.
    pub(crate) vm_codec: OnceLock<VmTermCodec>,
}

impl CoreResourceDomain {
    /// Create a fresh `CoreResourceDomain` sharing `atoms` and `table`.
    pub fn new(atoms: Arc<AtomTable>, table: Arc<SharedColdResourceTable>) -> Arc<Self> {
        Arc::new(Self {
            domain_id: NEXT_CORE_DOMAIN_ID.fetch_add(1, AtomicOrd::Relaxed),
            atoms,
            table,
            module_epoch: AtomicU64::new(1),
            type_epoch: AtomicU64::new(1),
            closed: core::sync::atomic::AtomicBool::new(false),
            pending_callback_count: AtomicUsize::new(0),
            registered_types: RwLock::new(HashMap::new()),
            type_owners: RwLock::new(HashMap::new()),
            activated_modules: RwLock::new(HashMap::new()),
            live_pids: RwLock::new(HashSet::new()),
            registered_names: RwLock::new(HashMap::new()),
            monitors: Mutex::new(HashMap::new()),
            pending_callbacks: Mutex::new(VecDeque::new()),
            callback_outbox: Mutex::new(Vec::new()),
            callback_send_hook: Mutex::new(None),
            vm_is_alive_hook: RwLock::new(None),
            vm_whereis_hook: RwLock::new(None),
            vm_codec: OnceLock::new(),
        })
    }

    /// Create a standalone `CoreResourceDomain` with bootstrap atoms and a fresh `SharedColdResourceTable`.
    pub fn with_bootstrap_atoms() -> Arc<Self> {
        Self::new(
            Arc::new(AtomTable::with_bootstrap()),
            Arc::new(SharedColdResourceTable::new()),
        )
    }

    /// Unique domain identifier for VM-membership checks.
    #[inline(always)]
    pub const fn domain_id(&self) -> u64 {
        self.domain_id
    }

    /// Monotonic epoch incremented whenever committed module activations change.
    #[inline(always)]
    pub fn module_epoch(&self) -> u64 {
        self.module_epoch.load(AtomicOrd::Acquire)
    }

    #[inline(always)]
    fn type_epoch(&self) -> u64 {
        self.type_epoch.load(AtomicOrd::Acquire)
    }

    /// Directly commit resource type `T` (convenience helper for tests without `init!`).
    pub fn register_resource_type<T: Resource>(&self) {
        let meta = RegisteredTypeMeta::of::<T>();
        let mut reg = self
            .registered_types
            .write()
            .unwrap_or_else(|e| e.into_inner());
        reg.insert((meta.module, meta.type_id), meta);
        self.type_epoch.fetch_add(1, AtomicOrd::AcqRel);
    }

    /// Directly commit or dev-reload resource type `T` at `dylib_gen`, preserving the
    /// active `type_instance` iff `T::LAYOUT_HASH != 0`, `size`, and `align` match the
    /// prior registration (`ADR 0066`).
    pub fn reload_dev_resource_type<T: Resource>(&self, dylib_gen: u32) {
        let mut meta = RegisteredTypeMeta::of_with_gen::<T>(dylib_gen);
        meta.module = self.type_owner(meta.type_id);
        let mut reg = self
            .registered_types
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let prior = reg.get(&(meta.module, meta.type_id)).copied().or_else(|| {
            if dylib_gen == 0 || meta.type_name.is_empty() {
                return None;
            }
            reg.values()
                .filter(|m| m.is_named(meta.module, meta.type_name))
                .max_by_key(|m| m.dylib_gen)
                .copied()
        });
        if let Some(prev) = prior
            && prev.layout_matches(meta.layout_hash, meta.size, meta.align)
            && (prev.type_id == meta.type_id || dylib_gen > 0)
        {
            meta.instance = prev.instance;
        }
        if dylib_gen > 0 && !meta.type_name.is_empty() {
            reg.retain(|_, m| !(m.is_named(meta.module, meta.type_name) && m.dylib_gen > 0));
        }
        reg.insert((meta.module, meta.type_id), meta);
        self.type_epoch.fetch_add(1, AtomicOrd::AcqRel);
    }

    /// The modules `tid` was committed under, latest commit first, ending with the
    /// unnamed module `""` that directly registered types belong to.
    fn modules_of(&self, tid: TypeId) -> Vec<&'static str> {
        let owners = self.type_owners.read().unwrap_or_else(|e| e.into_inner());
        owners
            .get(&tid)
            .into_iter()
            .flat_map(|modules| modules.iter().rev().copied())
            .chain(core::iter::once(""))
            .collect()
    }

    /// The module `tid` was most recently committed under. An allocation names only
    /// its Rust type, so a type two modules share allocates under the later one.
    fn type_owner(&self, tid: TypeId) -> &'static str {
        self.modules_of(tid).first().copied().unwrap_or("")
    }

    /// The module whose registration `resource` was allocated under: the module of
    /// the row of its type instance, else the type's latest owner once a reload
    /// retired the row.
    fn handle_module(
        &self,
        reg: &HashMap<(&'static str, TypeId), RegisteredTypeMeta>,
        resource: &CoreErasedResource,
    ) -> &'static str {
        reg.values()
            .find(|m| m.type_id == resource.type_id && m.instance == resource.type_instance)
            .map_or_else(|| self.type_owner(resource.type_id), |m| m.module)
    }

    /// Checks whether `resource` is a stale handle from an earlier `dreamvm dev` `dylib_gen`
    /// whose `layout_hash`, `size`, or `align` changed in `T`.
    /// Returns `Some((type_name, old_gen, new_gen))` if stale.
    #[inline]
    pub(crate) fn check_stale_dev_resource<T: Resource>(
        &self,
        resource: &CoreErasedResource,
    ) -> Option<(&'static str, u32, u32)> {
        let expected_name = if T::TYPE_NAME.is_empty() {
            core::any::type_name::<T>()
        } else {
            T::TYPE_NAME
        };
        let reg = self
            .registered_types
            .read()
            .unwrap_or_else(|e| e.into_inner());
        // A resource type is named within its module: another module's type of
        // the same name is a different type.
        let module = self.handle_module(&reg, resource);
        let same_logical_type = resource.type_id == TypeId::of::<T>()
            || (!resource.layout.type_name.is_empty()
                && resource.layout.type_name == expected_name
                && self.modules_of(TypeId::of::<T>()).contains(&module));
        if !same_logical_type {
            return None;
        }
        let reg_entry = reg.get(&(module, TypeId::of::<T>())).copied().or_else(|| {
            if expected_name.is_empty() {
                return None;
            }
            reg.values()
                .filter(|m| m.is_named(module, expected_name) && m.dylib_gen > 0)
                .max_by_key(|m| m.dylib_gen)
                .copied()
        });
        drop(reg);
        let expected_hash = match reg_entry {
            Some(m) if m.layout_hash != 0 => m.layout_hash,
            _ => T::LAYOUT_HASH,
        };
        let shape_changed = (resource.layout.size != 0
            && resource.layout.size != core::mem::size_of::<T>())
            || (resource.layout.align != 0 && resource.layout.align != core::mem::align_of::<T>());
        let hash_changed = resource.layout.layout_hash != 0
            && expected_hash != 0
            && resource.layout.layout_hash != expected_hash;
        let gen_type_changed =
            resource.layout.dylib_gen > 0 && resource.type_id != TypeId::of::<T>();
        let cdylib_gen_changed =
            reg_entry.is_some_and(|m| m.from_cdylib && m.dylib_gen != resource.layout.dylib_gen);
        if hash_changed
            || gen_type_changed
            || cdylib_gen_changed
            || (resource.layout.dylib_gen > 0 && shape_changed)
        {
            // The generation the registry holds now; `0` when the type has no row.
            let cur_gen = reg_entry.map_or(0, |m| m.dylib_gen);
            let report_name = if !resource.layout.type_name.is_empty() {
                resource.layout.type_name
            } else {
                expected_name
            };
            return Some((report_name, resource.layout.dylib_gen, cur_gen));
        }
        None
    }

    /// Whether `resource` was made by the registration of its type that is current
    /// in this domain.
    #[inline]
    pub(crate) fn is_current_type_instance(&self, resource: &CoreErasedResource) -> bool {
        let epoch = self.type_epoch();
        let slot_idx = (resource.type_instance as usize) & (TYPE_CACHE_SLOTS - 1);
        let hit = TYPE_INSTANCE_CACHE.with(|slots| {
            let entry = slots[slot_idx].get();
            entry.domain_id == self.domain_id
                && entry.type_epoch == epoch
                && entry.type_instance == resource.type_instance
                && entry.type_id == Some(resource.type_id)
        });
        if hit {
            return true;
        }
        self.is_current_type_instance_slow(resource, epoch, slot_idx)
    }

    #[cold]
    #[inline(never)]
    fn is_current_type_instance_slow(
        &self,
        resource: &CoreErasedResource,
        epoch_before: u64,
        slot_idx: usize,
    ) -> bool {
        let modules = self.modules_of(resource.type_id);
        let reg = self
            .registered_types
            .read()
            .unwrap_or_else(|e| e.into_inner());
        // Any module's row of the handle's Rust type may be the one it was made
        // under. A module that reloaded to a layout-compatible replacement type
        // keeps its instance under the replacement's row, which only its name
        // finds, even while another module still holds a row of the original type.
        let current = reg
            .values()
            .any(|m| m.type_id == resource.type_id && m.instance == resource.type_instance)
            || (resource.layout.dylib_gen != 0
                && !resource.layout.type_name.is_empty()
                && modules.iter().any(|&module| {
                    reg.values()
                        .filter(|m| m.is_named(module, resource.layout.type_name))
                        .max_by_key(|m| m.dylib_gen)
                        .is_some_and(|meta| meta.instance == resource.type_instance)
                }));
        drop(reg);
        if current {
            TYPE_INSTANCE_CACHE.with(|slots| {
                slots[slot_idx].set(TypeInstanceCacheEntry {
                    domain_id: self.domain_id,
                    type_epoch: epoch_before,
                    type_id: Some(resource.type_id),
                    type_instance: resource.type_instance,
                    allocation_gen: None,
                });
            });
        }
        current
    }

    /// The registration `T` allocates under: the type instance a new resource
    /// records and the reload generation of the same registered row, selected
    /// together so a reload between two reads cannot pair one row's instance
    /// with another's generation.
    #[inline]
    fn lookup_registration<T: Resource>(&self) -> Option<(u64, u32)> {
        let epoch = self.type_epoch();
        let tid = TypeId::of::<T>();
        let cached = TYPE_INSTANCE_CACHE.with(|slots| {
            for slot in slots {
                let entry = slot.get();
                if entry.domain_id == self.domain_id
                    && entry.type_epoch == epoch
                    && entry.type_id == Some(tid)
                    && let Some(dylib_gen) = entry.allocation_gen
                {
                    return Some((entry.type_instance, dylib_gen));
                }
            }
            None
        });
        if cached.is_some() {
            return cached;
        }
        let type_name = if T::TYPE_NAME.is_empty() {
            core::any::type_name::<T>()
        } else {
            T::TYPE_NAME
        };
        self.lookup_registration_slow(
            tid,
            type_name,
            T::LAYOUT_HASH,
            core::mem::size_of::<T>(),
            core::mem::align_of::<T>(),
            epoch,
        )
    }

    #[cold]
    #[inline(never)]
    fn lookup_registration_slow(
        &self,
        tid: TypeId,
        type_name: &'static str,
        layout_hash: u64,
        size: usize,
        align: usize,
        epoch_before: u64,
    ) -> Option<(u64, u32)> {
        let modules = self.modules_of(tid);
        let reg = self
            .registered_types
            .read()
            .unwrap_or_else(|e| e.into_inner());
        // The latest module that still holds a row of this type serves the allocation.
        let (instance, dylib_gen) = modules.iter().find_map(|&module| {
            reg.get(&(module, tid))
                .or_else(|| {
                    if layout_hash == 0 || type_name.is_empty() {
                        return None;
                    }
                    reg.values()
                        .filter(|m| {
                            m.dylib_gen > 0
                                && m.is_named(module, type_name)
                                && m.layout_matches(layout_hash, size, align)
                        })
                        .max_by_key(|m| m.dylib_gen)
                })
                .map(|meta| (meta.instance, meta.dylib_gen))
        })?;
        drop(reg);
        let slot_idx = (instance as usize) & (TYPE_CACHE_SLOTS - 1);
        TYPE_INSTANCE_CACHE.with(|slots| {
            slots[slot_idx].set(TypeInstanceCacheEntry {
                domain_id: self.domain_id,
                type_epoch: epoch_before,
                type_id: Some(tid),
                type_instance: instance,
                allocation_gen: Some(dylib_gen),
            });
        });
        Some((instance, dylib_gen))
    }

    /// Return `true` when resource type `T` has been committed in this domain.
    pub fn is_resource_type_registered<T: Resource>(&self) -> bool {
        let modules = self.modules_of(TypeId::of::<T>());
        let reg = self
            .registered_types
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if modules
            .iter()
            .any(|&module| reg.contains_key(&(module, TypeId::of::<T>())))
        {
            return true;
        }
        let type_name = if T::TYPE_NAME.is_empty() {
            core::any::type_name::<T>()
        } else {
            T::TYPE_NAME
        };
        !type_name.is_empty()
            && modules.iter().any(|&module| {
                reg.values().any(|m| {
                    m.dylib_gen > 0
                        && m.is_named(module, type_name)
                        && m.layout_matches(
                            T::LAYOUT_HASH,
                            core::mem::size_of::<T>(),
                            core::mem::align_of::<T>(),
                        )
                })
            })
    }

    /// Return the committed module load generation for `module`, if activated.
    pub fn committed_module_generation(&self, module: &str) -> Option<u64> {
        self.activated_modules
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(module)
            .copied()
    }

    /// Remove `module` from the committed module table and bump [`Self::module_epoch`].
    ///
    /// Returns `true` when `module` was previously committed.
    pub fn deactivate_module(&self, module: &str) -> bool {
        let mut mods = self
            .activated_modules
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if mods.remove(module).is_some() {
            self.module_epoch.fetch_add(1, AtomicOrd::AcqRel);
            true
        } else {
            false
        }
    }

    /// Mark `pid_raw` as a live process in this domain and return its [`LocalPid`].
    ///
    /// # Panics
    ///
    /// Panics if `pid_raw` is not an immediate local pid word.
    pub fn register_live_pid(&self, pid_raw: RawWord) -> LocalPid {
        let pid = LocalPid::from_raw_in_domain(pid_raw, self.domain_id);
        self.live_pids
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(pid_raw);
        pid
    }

    /// Bind `name` to a live `pid_raw` for `Env::whereis_pid`.
    pub fn register_process_name(&self, name: impl Into<String>, pid_raw: RawWord) {
        let _ = self.register_live_pid(pid_raw);
        self.registered_names
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.into(), pid_raw);
    }

    /// Install an optional custom delivery sink for `Env::send` inside resource callbacks.
    ///
    /// The sink runs with no domain lock held, so it may call back into this
    /// domain, and several threads may run it at once. A send that already
    /// picked up the previous sink still finishes there. The sink decides
    /// whether the target is alive to receive the message.
    pub fn set_callback_send_hook(&self, hook: Option<CallbackSendHook>) {
        let prev = {
            let mut guard = self
                .callback_send_hook
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            core::mem::replace(&mut *guard, hook)
        };
        drop(prev);
    }

    /// Install VM-wide liveness and registered-name lookup hooks for dirty NIFs and callbacks.
    ///
    /// Both hooks run with no domain lock held, so they may call back into this domain.
    pub fn set_vm_process_hooks(
        &self,
        is_alive: Option<VmIsAliveHook>,
        whereis: Option<VmWhereisHook>,
    ) {
        let prev_is_alive = {
            let mut guard = self
                .vm_is_alive_hook
                .write()
                .unwrap_or_else(|e| e.into_inner());
            core::mem::replace(&mut *guard, is_alive)
        };
        let prev_whereis = {
            let mut guard = self
                .vm_whereis_hook
                .write()
                .unwrap_or_else(|e| e.into_inner());
            core::mem::replace(&mut *guard, whereis)
        };
        drop(prev_is_alive);
        drop(prev_whereis);
    }

    /// Return `true` when any resource callbacks or table finalizers are queued.
    #[inline(always)]
    pub fn has_pending_callbacks(&self) -> bool {
        self.table.pending_count() > 0 || self.pending_callback_count.load(AtomicOrd::Acquire) > 0
    }

    /// Take all messages sent from resource callbacks when using the default outbox.
    pub fn take_callback_outbox(&self) -> Vec<(RawWord, DetachedTermSlab)> {
        core::mem::take(
            &mut *self
                .callback_outbox
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
    }

    /// Check whether `pid_raw` is currently registered as alive in this domain.
    pub fn is_pid_alive(&self, pid_raw: RawWord) -> bool {
        if self
            .live_pids
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&pid_raw)
        {
            return true;
        }
        let hook = self
            .vm_is_alive_hook
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        hook.is_some_and(|hook| hook(pid_raw))
    }

    pub(crate) fn whereis_name(&self, name: &str) -> Option<RawWord> {
        if let Some(pid) = self
            .registered_names
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .copied()
        {
            return Some(pid);
        }
        let hook = self
            .vm_whereis_hook
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        hook.and_then(|hook| hook(name))
    }

    pub(crate) fn send_from_callback(&self, target_pid: RawWord, slab: DetachedTermSlab) -> bool {
        if !self.is_pid_alive(target_pid) {
            return false;
        }
        let hook = self
            .callback_send_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match hook {
            Some(hook) => hook(target_pid, slab),
            None => self.push_callback_outbox(target_pid, slab),
        }
    }

    /// Queue `slab` in the default outbox, or drop it once the domain closed.
    fn push_callback_outbox(&self, target_pid: RawWord, slab: DetachedTermSlab) -> bool {
        let mut outbox = self
            .callback_outbox
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // `close_and_drain` empties the outbox under this lock after it sets
        // `closed`, so a message pushed here is never stranded by the close.
        if self.closed.load(AtomicOrd::Acquire) {
            drop(outbox);
            drop(slab);
            return false;
        }
        outbox.push((target_pid, slab));
        true
    }

    /// Notify this domain that `pid_raw` has exited, queueing `Resource::down` callbacks
    /// for all still-live resources monitoring `pid_raw`. A closed domain queues none.
    pub fn notify_process_exit(&self, pid_raw: RawWord) {
        self.live_pids
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&pid_raw);
        self.registered_names
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, v| *v != pid_raw);

        let fired: Vec<ActiveProcessMonitor> = {
            let mut map = self.monitors.lock().unwrap_or_else(|e| e.into_inner());
            let ids: Vec<u64> = map
                .iter()
                .filter_map(|(&id, m)| (m.target_pid == pid_raw).then_some(id))
                .collect();
            ids.into_iter().filter_map(|id| map.remove(&id)).collect()
        };

        let dead_pid = LocalPid {
            raw: pid_raw,
            domain_id: self.domain_id,
        };
        let mut downs = Vec::new();
        for entry in fired {
            let _ = self.table.remove_monitor(
                entry.monitor.handle.slot_idx,
                entry.monitor.handle.generation,
                RawWord::small(entry.monitor.id as i64),
            );
            // OTP's `erts_fire_nif_monitor` (`erl_nif.c`) runs `down` only while the resource's
            // reference count is above zero; a resource whose last term and holder are gone is
            // dying, and its destructor deletes the monitor instead.
            if !self.table.is_live(entry.monitor.handle) {
                continue;
            }
            if let Some(holder) = entry.weak_holder.upgrade() {
                downs.push(PendingCoreResourceCallback::Down {
                    holder,
                    weak_payload: entry.weak_payload,
                    stored_layout: entry.stored_layout,
                    down_runner: entry.down_runner,
                    pid: dead_pid.clone(),
                    monitor: entry.monitor,
                });
            }
        }
        #[cfg(test)]
        runtime_hook_tests::run_before_down_admission();
        self.enqueue_downs(downs);
    }

    /// Queue `downs`, or drop them once the domain closed.
    fn enqueue_downs(&self, downs: Vec<PendingCoreResourceCallback>) {
        if downs.is_empty() {
            return;
        }
        let mut queue = self
            .pending_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.closed.load(AtomicOrd::Acquire) {
            // A rejected callback may hold the last reference to its resource,
            // whose destructor takes this lock again.
            drop(queue);
            drop(downs);
            return;
        }
        self.pending_callback_count
            .fetch_add(downs.len(), AtomicOrd::Release);
        queue.extend(downs);
    }

    pub(crate) fn alloc_resource_arc<T: Resource>(self: &Arc<Self>, data: T) -> ResourceArc<T> {
        let (type_instance, dylib_gen) = self.lookup_registration::<T>().unwrap_or_else(|| {
            panic!(
                "ResourceArc::new requires `{}` to be registered in CoreResourceDomain",
                core::any::type_name::<T>()
            )
        });
        let type_name = if T::TYPE_NAME.is_empty() {
            core::any::type_name::<T>()
        } else {
            T::TYPE_NAME
        };
        let layout_hash = T::LAYOUT_HASH;
        let layout = ResourceLayoutMeta::with_shape(
            type_name,
            layout_hash,
            dylib_gen,
            core::mem::size_of::<T>(),
            core::mem::align_of::<T>(),
        );
        let arc_val = Arc::new(data);
        let dyn_payload: Arc<dyn Any + Send + Sync> = Arc::clone(&arc_val) as _;
        let dyn_holder: Arc<dyn Any + Send + Sync> = Arc::new(CoreResHolder {
            value: Some(arc_val),
            domain: Arc::downgrade(self),
            domain_id: self.domain_id,
            atoms: Arc::clone(&self.atoms),
            table: Arc::downgrade(&self.table),
        });
        let backing_bytes = 6 * core::mem::size_of::<usize>()
            + core::mem::size_of::<T>()
            + core::mem::size_of::<CoreResHolder<T>>()
            + core::mem::size_of::<CoreErasedResource>();
        let tid = TypeId::of::<T>();
        let cold = crate::__private::try_host_alloc_erased(
            self,
            tid,
            type_instance,
            layout,
            Arc::clone(&dyn_payload),
            Arc::clone(&dyn_holder),
            backing_bytes,
        )
        .unwrap_or_else(|| {
            alloc_erased_resource_local(
                self,
                tid,
                type_instance,
                layout,
                dyn_payload,
                dyn_holder,
                backing_bytes,
            )
        });
        ResourceArc {
            cold,
            _marker: core::marker::PhantomData,
        }
    }

    /// Updates the registered `layout_hash` and `dylib_gen` for `T` during a `dreamvm dev`
    /// reload (`ADR 0066`). When `new_layout_hash == prev.layout_hash`, `type_instance` is
    /// preserved so live `ResourceArc<T>` handles survive; when `new_layout_hash` differs,
    /// `type_instance` advances so stale handles raise `{stale_dev_resource, TypeName, OldGen, NewGen}`.
    pub fn rebind_dev_resource_layout<T: Resource>(
        &self,
        new_layout_hash: u64,
        new_dylib_gen: u32,
    ) {
        let tid = TypeId::of::<T>();
        let module = self.type_owner(tid);
        let mut reg = self
            .registered_types
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let type_name = if T::TYPE_NAME.is_empty() {
            core::any::type_name::<T>()
        } else {
            T::TYPE_NAME
        };
        let size = core::mem::size_of::<T>();
        let align = core::mem::align_of::<T>();
        let prior = reg.get(&(module, tid)).copied().or_else(|| {
            if new_dylib_gen == 0 || type_name.is_empty() {
                return None;
            }
            reg.values()
                .filter(|m| m.is_named(module, type_name))
                .max_by_key(|m| m.dylib_gen)
                .copied()
        });
        let next_instance = match prior {
            Some(prev)
                if prev.layout_hash == new_layout_hash
                    && prev.size == size
                    && prev.align == align =>
            {
                prev.instance
            }
            _ => NEXT_TYPE_INSTANCE.fetch_add(1, AtomicOrd::Relaxed),
        };
        if new_dylib_gen > 0 && !type_name.is_empty() {
            reg.retain(|_, m| !(m.is_named(module, type_name) && m.dylib_gen > 0));
        }
        reg.insert(
            (module, tid),
            RegisteredTypeMeta {
                type_id: tid,
                instance: next_instance,
                module,
                type_name,
                layout_hash: new_layout_hash,
                size,
                align,
                dylib_gen: new_dylib_gen,
                from_cdylib: false,
            },
        );
        self.type_epoch.fetch_add(1, AtomicOrd::AcqRel);
    }

    pub(crate) fn monitor_process<T: Resource>(
        &self,
        cold: &ColdResourceArc<CoreErasedResource>,
        pid: &LocalPid,
    ) -> Option<Monitor> {
        if !T::IMPLEMENTS_DOWN || pid.domain_id != self.domain_id || !self.is_pid_alive(pid.raw) {
            return None;
        }
        self.monitor_process_checked::<T>(cold, pid)
    }

    pub(crate) fn monitor_process_checked<T: Resource>(
        &self,
        cold: &ColdResourceArc<CoreErasedResource>,
        pid: &LocalPid,
    ) -> Option<Monitor> {
        let handle = cold.handle()?;
        let mon_id = next_monitor_id(&NEXT_CORE_MONITOR_ID)?;
        // Within the small-word domain by `next_monitor_id`.
        let ref_raw = RawWord::small(mon_id as i64);
        if !self.table.add_monitor(
            handle.slot_idx,
            handle.generation,
            ResourceMonitor {
                pid_raw: pid.raw,
                ref_raw,
            },
        ) {
            return None;
        }
        let monitor = Monitor { id: mon_id, handle };
        let weak_payload = Arc::downgrade(&cold.payload);
        let weak_holder = Arc::downgrade(&cold.holder);
        self.monitors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                mon_id,
                ActiveProcessMonitor {
                    monitor,
                    target_pid: pid.raw,
                    stored_layout: cold.layout,
                    weak_payload,
                    weak_holder,
                    down_runner: run_typed_down::<T>,
                },
            );
        // Re-check liveness after insertion so concurrent exit cannot miss `down`.
        if !self.is_pid_alive(pid.raw) {
            self.notify_process_exit(pid.raw);
        }
        Some(monitor)
    }

    pub(crate) fn demonitor_process(
        &self,
        cold: &ColdResourceArc<CoreErasedResource>,
        monitor: &Monitor,
    ) -> bool {
        let Some(handle) = cold.handle() else {
            return false;
        };
        if handle != monitor.handle {
            return false;
        }
        let removed = self
            .monitors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&monitor.id)
            .is_some();
        if removed {
            let _ = self.table.remove_monitor(
                handle.slot_idx,
                handle.generation,
                RawWord::small(monitor.id as i64),
            );
        }
        removed
    }

    fn try_enqueue_destructor(&self, dtor: DestructorRunnerFn) -> Result<(), DestructorRunnerFn> {
        let mut queue = self
            .pending_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.closed.load(AtomicOrd::Acquire) {
            return Err(dtor);
        }
        queue.push_back(PendingCoreResourceCallback::Destructor(dtor));
        self.pending_callback_count.fetch_add(1, AtomicOrd::Release);
        Ok(())
    }

    fn pop_pending_callback(&self) -> Option<PendingCoreResourceCallback> {
        let mut queue = self
            .pending_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let cb = queue.pop_front()?;
        self.pending_callback_count.fetch_sub(1, AtomicOrd::AcqRel);
        Some(cb)
    }

    /// Mark this domain closed and drain all pending cold-table finalizers and queued
    /// callbacks. Any resource whose final drop happens afterwards runs its destructor
    /// synchronously on a standalone detached `Env`, and a process exit reported
    /// afterwards runs no `Resource::down`.
    ///
    /// Messages still in the default outbox are discarded, and later sends to it fail,
    /// including those from queued callbacks this drain runs.
    pub(crate) fn close_and_drain(&self) {
        {
            let _queue = self
                .pending_callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.closed.store(true, AtomicOrd::Release);
        }
        // Dropped before the drain, so resources that only these messages held
        // are finalized by it.
        drop(self.take_callback_outbox());
        let _ = self.drain_callbacks_without_arc(usize::MAX);
    }

    fn run_one_pending_callback(&self, cb: PendingCoreResourceCallback) -> CallbackOutcome {
        let res = dreamvm_core_bif::scheduler_thread::with_scheduler_thread(|| {
            with_core_resource_callback(|| {
                let mut arena = DetachedArena::with_atoms_and_resources(
                    Arc::clone(&self.atoms),
                    Arc::clone(&self.table),
                );
                catch_unwind(AssertUnwindSafe(|| {
                    arena.run(|bridge_env| {
                        let _holder_keep = match &cb {
                            PendingCoreResourceCallback::Down { holder, .. } => {
                                Some(Arc::clone(holder))
                            }
                            PendingCoreResourceCallback::Destructor(_) => None,
                        };
                        let holder = BridgeHolder { bridge: bridge_env };
                        let frame = CoreEnvFrame {
                            bridge: &holder,
                            atoms: &self.atoms,
                            arc_pins: CoreArcPinArena::new(),
                            ctx: CoreCallContext {
                                domain_id: self.domain_id,
                                caller_pid: None,
                                is_dirty: false,
                                domain: Some(self),
                                host: None,
                                staging: None,
                            },
                            system_limit_refused: Cell::new(false),
                            _brand: core::marker::PhantomData,
                        };
                        let env = Env(&frame);
                        match cb {
                            PendingCoreResourceCallback::Down {
                                holder,
                                weak_payload,
                                stored_layout,
                                down_runner,
                                pid,
                                monitor,
                            } => {
                                drop(holder);
                                if let Some(payload_arc) = weak_payload.upgrade() {
                                    let pinned = frame.arc_pins.pin_any(payload_arc);
                                    down_runner(pinned, &stored_layout, env, pid, monitor)
                                } else {
                                    CallbackOutcome::DownSkipped
                                }
                            }
                            PendingCoreResourceCallback::Destructor(dtor) => {
                                if dtor(env) {
                                    CallbackOutcome::DestructorOk
                                } else {
                                    CallbackOutcome::Panicked
                                }
                            }
                        }
                    })
                }))
            })
        });
        res.unwrap_or(CallbackOutcome::Panicked)
    }

    fn drain_callbacks_without_arc(&self, limit: usize) -> CoreCallbackDrainReport {
        let mut report = CoreCallbackDrainReport::default();
        let _caught = CaughtDispatch::new();
        let mut ran = 0;

        loop {
            let table_stats = self.table.drain_finalizers_up_to(limit - ran);
            ran += table_stats.drained_resources
                + table_stats.drained_magic_refs
                + table_stats.panicked_destructors;
            report.panicked_callbacks += table_stats.panicked_destructors;
            if !table_stats.demonitored.is_empty() {
                let mut map = self.monitors.lock().unwrap_or_else(|e| e.into_inner());
                for fired in &table_stats.demonitored {
                    if let Some(id) = fired.ref_raw.as_small() {
                        map.remove(&(id as u64));
                    }
                }
            }

            if ran == limit {
                break;
            }
            let Some(cb) = self.pop_pending_callback() else {
                if self.table.pending_count() == 0 {
                    break;
                }
                continue;
            };
            ran += 1;

            match self.run_one_pending_callback(cb) {
                CallbackOutcome::DownOk => report.down_callbacks_ran += 1,
                CallbackOutcome::DownSkipped => report.down_callbacks_skipped += 1,
                CallbackOutcome::DestructorOk => report.destructors_ran += 1,
                CallbackOutcome::Panicked => report.panicked_callbacks += 1,
            }
        }

        report
    }

    /// Iteratively drain all retired resources in `SharedColdResourceTable` and execute
    /// queued `Resource::down` and `Resource::destructor` callbacks inside `CaughtDispatch`,
    /// `with_scheduler_thread`, and `catch_unwind` using a fresh process-independent `Env<'_>`.
    pub fn drain_callbacks(self: &Arc<Self>) -> CoreCallbackDrainReport {
        self.drain_callbacks_up_to(usize::MAX)
    }

    /// [`Self::drain_callbacks`] that runs at most `limit` cold-table finalizers
    /// and queued callbacks together, leaving the rest queued for a later drain.
    pub(crate) fn drain_callbacks_up_to(self: &Arc<Self>, limit: usize) -> CoreCallbackDrainReport {
        let mut report = CoreCallbackDrainReport::default();
        let _caught = CaughtDispatch::new();
        let mut ran = 0;

        loop {
            // Cold-table finalizers and queued callbacks share the budget.
            let table_stats = self.table.drain_finalizers_up_to(limit - ran);
            ran += table_stats.drained_resources
                + table_stats.drained_magic_refs
                + table_stats.panicked_destructors;
            report.panicked_callbacks += table_stats.panicked_destructors;
            if !table_stats.demonitored.is_empty() {
                let mut map = self.monitors.lock().unwrap_or_else(|e| e.into_inner());
                for fired in &table_stats.demonitored {
                    if let Some(id) = fired.ref_raw.as_small() {
                        map.remove(&(id as u64));
                    }
                }
            }

            if ran == limit {
                break;
            }
            let Some(cb) = self.pop_pending_callback() else {
                if self.table.pending_count() == 0 {
                    break;
                }
                continue;
            };
            ran += 1;

            let outcome = with_core_resource_domain(self, || self.run_one_pending_callback(cb));
            match outcome {
                CallbackOutcome::DownOk => report.down_callbacks_ran += 1,
                CallbackOutcome::DownSkipped => report.down_callbacks_skipped += 1,
                CallbackOutcome::DestructorOk => report.destructors_ran += 1,
                CallbackOutcome::Panicked => report.panicked_callbacks += 1,
            }
        }

        report
    }
}

#[derive(Clone, Copy)]
enum CallbackOutcome {
    DownOk,
    DownSkipped,
    DestructorOk,
    Panicked,
}

impl Drop for CoreResourceDomain {
    fn drop(&mut self) {
        self.close_and_drain();
    }
}

// ============================================================================
// Process Host Capability & `CoreCallContext<'a>`
// ============================================================================

/// Process-bound runtime operations exposed to `Env<'a>` during normal, dirty, or load calls.
pub trait CoreProcessHost {
    /// Return the calling process's immediate `RawWord` pid, if any.
    fn pid(&self) -> Option<RawWord>;
    /// Return `true` when `pid` is currently alive in this VM.
    fn is_process_alive(&self, pid: RawWord) -> bool;
    /// Resolve a registered process name to its `RawWord` pid.
    fn whereis_name(&self, name: &str) -> Option<RawWord>;
    /// Deliver `slab` (`SPACE_DETACHED`) to `target_pid`, returning `false` if dead/rejected.
    fn send_slab(&mut self, target_pid: RawWord, slab: DetachedTermSlab) -> bool;
    /// Charge `percent_1_to_100` (`40` reductions per percent) and report budget exhaustion.
    fn consume_timeslice_percent(&mut self, percent_1_to_100: u32) -> bool;
}

pub(crate) trait CoreHostOps {
    fn is_process_alive(&self, pid: RawWord) -> bool;
    fn whereis_name(&self, name: &str) -> Option<RawWord>;
    fn send_slab(&self, target_pid: RawWord, slab: DetachedTermSlab) -> bool;
    fn consume_timeslice_percent(&self, percent_1_to_100: u32) -> bool;
}

struct HostRefAdapter<'h>(RefCell<&'h mut dyn CoreProcessHost>);

impl CoreHostOps for HostRefAdapter<'_> {
    #[inline]
    fn is_process_alive(&self, pid: RawWord) -> bool {
        self.0.borrow().is_process_alive(pid)
    }

    #[inline]
    fn whereis_name(&self, name: &str) -> Option<RawWord> {
        self.0.borrow().whereis_name(name)
    }

    #[inline]
    fn send_slab(&self, target_pid: RawWord, slab: DetachedTermSlab) -> bool {
        self.0.borrow_mut().send_slab(target_pid, slab)
    }

    #[inline]
    fn consume_timeslice_percent(&self, percent_1_to_100: u32) -> bool {
        self.0
            .borrow_mut()
            .consume_timeslice_percent(percent_1_to_100)
    }
}

/// Standalone [`CoreProcessHost`] backed by a [`CoreResourceDomain`] for direct tests and actors.
pub struct SimpleCoreProcessHost {
    domain: Arc<CoreResourceDomain>,
    caller_pid: Option<RawWord>,
    reductions_remaining: u32,
    delivered: Vec<(RawWord, DetachedTermSlab)>,
}

impl SimpleCoreProcessHost {
    /// Construct a host for `caller_pid` with `reductions_budget` (`4_000` = 100% timeslice).
    pub fn new(
        domain: Arc<CoreResourceDomain>,
        caller_pid: Option<RawWord>,
        reductions_budget: u32,
    ) -> Self {
        if let Some(pid) = caller_pid {
            let _ = domain.register_live_pid(pid);
        }
        Self {
            domain,
            caller_pid,
            reductions_remaining: reductions_budget,
            delivered: Vec::new(),
        }
    }

    /// Remaining reduction budget after NIF execution.
    #[inline(always)]
    pub const fn reductions_remaining(&self) -> u32 {
        self.reductions_remaining
    }

    /// Take all messages delivered via `Env::send` during the call.
    pub fn take_delivered(&mut self) -> Vec<(RawWord, DetachedTermSlab)> {
        core::mem::take(&mut self.delivered)
    }
}

impl CoreProcessHost for SimpleCoreProcessHost {
    #[inline]
    fn pid(&self) -> Option<RawWord> {
        self.caller_pid
    }

    #[inline]
    fn is_process_alive(&self, pid: RawWord) -> bool {
        self.domain.is_pid_alive(pid)
    }

    #[inline]
    fn whereis_name(&self, name: &str) -> Option<RawWord> {
        self.domain.whereis_name(name)
    }

    fn send_slab(&mut self, target_pid: RawWord, slab: DetachedTermSlab) -> bool {
        if let Some(caller) = self.caller_pid
            && !self.domain.is_pid_alive(caller)
        {
            return false;
        }
        if !self.domain.is_pid_alive(target_pid) {
            return false;
        }
        self.delivered.push((target_pid, slab));
        true
    }

    fn consume_timeslice_percent(&mut self, percent_1_to_100: u32) -> bool {
        let charge = percent_1_to_100.saturating_mul(40);
        self.reductions_remaining = self.reductions_remaining.saturating_sub(charge);
        self.reductions_remaining == 0
    }
}

/// The types one load opened, in opening order.
#[derive(Default)]
pub(crate) struct CoreResourceStagingTx {
    staged: Vec<RegisteredTypeMeta>,
}

impl CoreResourceStagingTx {
    fn new() -> Self {
        Self::default()
    }

    /// Opens a type for the loading library. OTP's `enif_open_resource_type` with
    /// `ERL_NIF_RT_CREATE` looks only among committed types, so opening a name
    /// again during one load succeeds and each opening is a type the load commits.
    /// Stock Rustler likewise keeps a handle per Rust type. Only a second opening
    /// of the same Rust type replaces its earlier one.
    fn stage(&mut self, meta: RegisteredTypeMeta) {
        self.staged.retain(|m| m.type_id != meta.type_id);
        self.staged.push(meta);
    }

    /// Opens `T` for the loading library.
    pub(crate) fn register_type<T: Resource>(&mut self) -> Result<(), ResourceInitError> {
        self.stage(RegisteredTypeMeta::of::<T>());
        Ok(())
    }
}

/// The module name a load stamps on the types it commits. A module name outlives
/// every row that carries it, and the set of module names is as small as the set
/// of loadable modules.
fn module_owner(module: &str) -> &'static str {
    static MODULES: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    let mut modules = MODULES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&owner) = modules.get(module) {
        return owner;
    }
    let owner: &'static str = Box::leak(module.to_owned().into_boxed_str());
    modules.insert(owner);
    owner
}

pub(crate) struct CoreCallContext<'a> {
    pub(crate) domain_id: u64,
    pub(crate) caller_pid: Option<RawWord>,
    pub(crate) is_dirty: bool,
    pub(crate) domain: Option<&'a CoreResourceDomain>,
    pub(crate) host: Option<&'a dyn CoreHostOps>,
    pub(crate) staging: Option<RefCell<CoreResourceStagingTx>>,
}

// ============================================================================
// `init!` `on_load` Staging & Rollback (`CoreModuleNifLoader`)
// ============================================================================

/// Reason why a module's `init!` `on_load` transaction rolled back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreOnLoadRejection {
    /// The `load` callback returned `false`.
    ReturnedFalse,
    /// The `load` callback panicked.
    Panicked,
    /// `ResourceArc::new` was attempted inside `load` (even if caught!).
    ResourceAllocationVetoed,
    /// Duplicate pre-staged resource type registration failed.
    DuplicateResourceRegistration,
    /// The `load` callback used a value the VM refused to admit (a full atom table,
    /// the binary ceiling), even if it then returned `true`.
    AdmissionRefused,
}

/// Transactional `init!` `on_load` runner staging resource registrations and rolling
/// back cleanly on `false`, panic, or `ResourceArc::new` allocation veto.
pub struct CoreModuleNifLoader {
    module: String,
    prestaged: Vec<RegisteredTypeMeta>,
    dev_reload: bool,
    dylib_gen: u32,
    from_cdylib: bool,
}

impl CoreModuleNifLoader {
    /// Begin configuring an `on_load` transaction for `module`.
    pub fn new(module: impl Into<String>) -> Self {
        Self {
            module: module.into(),
            prestaged: Vec::new(),
            dev_reload: false,
            dylib_gen: 0,
            from_cdylib: false,
        }
    }

    /// Marks this transaction as a `dreamvm dev` hot reload (`ADR 0066`), preserving
    /// `type_instance` across in-process reloads whenever `layout_hash` is unchanged.
    #[must_use]
    pub fn with_dev_reload(mut self, dev_reload: bool, dylib_gen: u32) -> Self {
        self.dev_reload = dev_reload;
        self.dylib_gen = dylib_gen;
        self
    }

    #[must_use]
    pub(crate) fn with_cdylib_reload(mut self, from_cdylib: bool) -> Self {
        self.from_cdylib = from_cdylib;
        self
    }

    /// Pre-stage an automatic `#[resource_impl]` type `T` into this module's load transaction.
    #[must_use]
    pub fn with_resource_type<T: Resource>(mut self) -> Self {
        self.prestaged.push(RegisteredTypeMeta::of::<T>());
        self
    }

    pub(crate) fn push_resource_type<T: Resource>(&mut self) {
        self.prestaged.push(RegisteredTypeMeta::of::<T>());
    }

    /// Execute `load(env, load_info)` against `domain` and `host`.
    ///
    /// On `Ok(generation)`, all pre-staged and `env.register::<T>()` resource types
    /// are committed atomically to `domain`. On `Err(reason)`, all staged resource
    /// types are discarded while messages already sent via `env.send` remain intact.
    ///
    /// # Errors
    ///
    /// Returns [`CoreOnLoadRejection`] when `load` returns `false`, panics,
    /// attempts `ResourceArc::new`, or registers a duplicate resource type.
    pub fn run_on_load(
        self,
        domain: &Arc<CoreResourceDomain>,
        host: &mut dyn CoreProcessHost,
        load_info_builder: impl for<'a> FnOnce(Env<'a>) -> Term<'a>,
        load: impl for<'a> FnOnce(Env<'a>, Term<'a>) -> bool,
    ) -> Result<u64, CoreOnLoadRejection> {
        let mut tx = CoreResourceStagingTx::new();
        for meta in self.prestaged {
            if tx.staged.iter().any(|m| m.type_id == meta.type_id) {
                return Err(CoreOnLoadRejection::DuplicateResourceRegistration);
            }
            tx.stage(meta);
        }

        let caller_pid = host.pid();
        let host_adapter = HostRefAdapter(RefCell::new(host));
        let host_ops: &dyn CoreHostOps = &host_adapter;
        let mut arena = DetachedArena::with_atoms_and_resources(
            Arc::clone(&domain.atoms),
            Arc::clone(&domain.table),
        );

        let mut committed_tx: Option<CoreResourceStagingTx> = None;
        let mut admission_refused = false;
        // A panicking load callback is contained, so the daemon must not treat it as a crash.
        let _caught = CaughtDispatch::new();
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            crate::init_resource_allocation::with_scope(|| {
                dreamvm_core_bif::scheduler_thread::with_scheduler_thread(|| {
                    arena.run(|bridge_env| {
                        let holder = BridgeHolder { bridge: bridge_env };
                        let frame = CoreEnvFrame {
                            bridge: &holder,
                            atoms: &domain.atoms,
                            arc_pins: CoreArcPinArena::new(),
                            ctx: CoreCallContext {
                                domain_id: domain.domain_id,
                                caller_pid,
                                is_dirty: false,
                                domain: Some(domain.as_ref()),
                                host: Some(host_ops),
                                staging: Some(RefCell::new(tx)),
                            },
                            system_limit_refused: Cell::new(false),
                            _brand: core::marker::PhantomData,
                        };
                        let env = Env(&frame);
                        let info = load_info_builder(env);
                        let accepted = load(env, info);
                        admission_refused = frame.system_limit_refused.get();
                        committed_tx = frame
                            .ctx
                            .staging
                            .as_ref()
                            .map(|s| core::mem::take(&mut *s.borrow_mut()));
                        accepted
                    })
                })
            })
        }));

        let Ok((accepted, allocation_violated)) = outcome else {
            return Err(CoreOnLoadRejection::Panicked);
        };
        if allocation_violated {
            return Err(CoreOnLoadRejection::ResourceAllocationVetoed);
        }
        if !accepted {
            return Err(CoreOnLoadRejection::ReturnedFalse);
        }
        // The callback consumed a value the VM refused: the library is not loaded
        // whatever the callback went on to return.
        if admission_refused {
            return Err(CoreOnLoadRejection::AdmissionRefused);
        }

        let owner = module_owner(&self.module);
        if let Some(final_tx) = committed_tx
            && !final_tx.staged.is_empty()
        {
            let mut reg = domain
                .registered_types
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let mut owners = domain
                .type_owners
                .write()
                .unwrap_or_else(|e| e.into_inner());
            // Carry-over and retirement read the registry as it stood before this
            // load, so one load's openings never see one another's rows.
            let staged = final_tx.staged;
            let mut committed = Vec::with_capacity(staged.len());
            for &(mut meta) in &staged {
                // The transaction's final configuration owns the generation, so the
                // order of `with_dev_reload` and the staging calls is immaterial.
                meta.dylib_gen = self.dylib_gen;
                meta.module = owner;
                if self.dev_reload {
                    meta.from_cdylib = self.from_cdylib;
                    // A module's reload carries over only that module's rows:
                    // another module may use the same logical name. A name this
                    // load opened for two Rust types does not pick between them.
                    let name_is_shared = staged
                        .iter()
                        .filter(|m| m.type_name == meta.type_name)
                        .count()
                        > 1;
                    let carries = |prev: &RegisteredTypeMeta| {
                        (!self.from_cdylib || prev.dylib_gen == meta.dylib_gen)
                            && if meta.layout_hash == 0 {
                                meta.type_id == prev.type_id
                                    && meta.size == prev.size
                                    && meta.align == prev.align
                            } else {
                                prev.layout_matches(meta.layout_hash, meta.size, meta.align)
                            }
                    };
                    // The row of the same Rust type, else the newest same-named row
                    // this type can take over, ordered by generation then instance
                    // so the choice never rests on map order.
                    let prior = reg
                        .get(&(owner, meta.type_id))
                        .filter(|prev| carries(prev))
                        .or_else(|| {
                            if meta.type_name.is_empty() || name_is_shared {
                                return None;
                            }
                            reg.values()
                                .filter(|m| m.is_named(owner, meta.type_name) && carries(m))
                                .max_by_key(|m| (m.dylib_gen, m.instance))
                        });
                    if let Some(prev) = prior {
                        meta.instance = prev.instance;
                    }
                }
                committed.push(meta);
            }
            if self.dev_reload && self.dylib_gen > 0 {
                reg.retain(|_, m| {
                    !(m.module == owner
                        && m.dylib_gen > 0
                        && !m.type_name.is_empty()
                        && committed.iter().any(|c| c.type_name == m.type_name))
                });
            }
            for meta in committed {
                let modules = owners.entry(meta.type_id).or_default();
                modules.retain(|&m| m != owner);
                modules.push(owner);
                reg.insert((owner, meta.type_id), meta);
            }
            domain.type_epoch.fetch_add(1, AtomicOrd::AcqRel);
        }
        let mut mods = domain
            .activated_modules
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let next_gen = mods.get(&self.module).copied().unwrap_or(0) + 1;
        mods.insert(self.module, next_gen);
        domain.module_epoch.fetch_add(1, AtomicOrd::AcqRel);
        Ok(next_gen)
    }
}

// ============================================================================
// Normal Synchronous NIF Execution (`NifCallCtx<'call>` -> `BifRet<'call>` in `%rax`)
// ============================================================================

/// Direct-word normal-scheduler NIF call context borrowing `BifCtx<'call>`,
/// `AtomTable`, `SharedColdResourceTable`, and optional `EtsRegistry` without
/// intermediate `DetachedTermSlab` staging.
pub struct NifCallCtx<'ctx, 'call, 'vm> {
    /// Active BIF turn heap context (`HeapMut<'call>`).
    pub ctx: &'ctx mut BifCtx<'call>,
    /// Shared VM atom table.
    pub atoms: &'vm AtomTable,
    /// Shared VM cold resource table.
    pub resources: &'vm SharedColdResourceTable,
    /// Optional per-VM ETS registry.
    pub ets: Option<&'vm EtsRegistry>,
    /// Calling actor PID word when executing on a BEAM process turn.
    pub caller_pid: Option<RawWord>,
}

impl<'ctx, 'call, 'vm> NifCallCtx<'ctx, 'call, 'vm> {
    /// Construct a direct-word [`NifCallCtx`] from explicit turn and VM references.
    #[inline(always)]
    #[must_use]
    pub const fn new(
        ctx: &'ctx mut BifCtx<'call>,
        atoms: &'vm AtomTable,
        resources: &'vm SharedColdResourceTable,
        ets: Option<&'vm EtsRegistry>,
        caller_pid: Option<RawWord>,
    ) -> Self {
        Self {
            ctx,
            atoms,
            resources,
            ets,
            caller_pid,
        }
    }

    /// Construct a direct-word [`NifCallCtx`] from an active [`CoreBifEnv`].
    #[inline(always)]
    #[must_use]
    pub fn from_core_bif_env(env: &'ctx mut CoreBifEnv<'_, 'call, 'vm>) -> Self {
        let caller_pid = env.meta.self_pid.as_pid().map(|_| env.meta.self_pid);
        Self {
            ctx: env.ctx,
            atoms: env.meta.atoms,
            resources: env.meta.resources,
            ets: Some(env.meta.ets),
            caller_pid,
        }
    }
}

#[inline]
const fn map_raise_atom_to_bif_err(name: &str) -> BifErr {
    match name.as_bytes() {
        b"badarg" => BifErr::BadArg,
        b"badarity" => BifErr::BadArity,
        b"badmap" => BifErr::BadMap,
        b"badkey" => BifErr::BadKey,
        b"system_limit" => BifErr::SystemLimit,
        b"badarith" => BifErr::BadArith,
        _ => BifErr::BadArg,
    }
}

/// Run a synchronous `core_rustler` NIF directly on [`NifCallCtx`], returning
/// single-register `BifRet<'call>` in `%rax` (`0` `DetachedTermSlab` staging).
pub fn run_core_nif_on_ctx<'ctx, 'call, 'vm>(
    call_ctx: NifCallCtx<'ctx, 'call, 'vm>,
    domain: &Arc<CoreResourceDomain>,
    host: Option<&mut dyn CoreProcessHost>,
    args: &[BifVal<'call>],
    nif_fn: impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>>,
) -> BifRet<'call> {
    let mut unused_exc = None;
    run_core_nif_on_ctx_with_exception(call_ctx, domain, host, args, &mut unused_exc, nif_fn)
}

/// Extended synchronous `core_rustler` NIF runner on [`NifCallCtx`] also recording custom
/// raised atoms/terms (`RaiseAtom`, `RaiseTerm`, or `nif_panicked`) in `raised_out`.
pub fn run_core_nif_on_ctx_with_exception<'ctx, 'call, 'vm>(
    mut call_ctx: NifCallCtx<'ctx, 'call, 'vm>,
    domain: &Arc<CoreResourceDomain>,
    host: Option<&mut dyn CoreProcessHost>,
    args: &[BifVal<'call>],
    raised_out: &mut Option<RawWord>,
    nif_fn: impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>>,
) -> BifRet<'call> {
    if call_ctx.caller_pid.is_none() {
        call_ctx.caller_pid = host.as_ref().and_then(|h| h.pid());
    }
    let host_adapter = host.map(|h| HostRefAdapter(RefCell::new(h)));
    let host_ops: Option<&dyn CoreHostOps> = host_adapter
        .as_ref()
        .map(|adapter| adapter as &dyn CoreHostOps);
    run_core_nif_on_ctx_with_host_ops(call_ctx, domain, host_ops, args, raised_out, nif_fn)
}

/// Run a synchronous `core_rustler` NIF directly on `BifCtx<'call>`, returning
/// single-register `BifRet<'call>` in `%rax` (`0` `sret` spills, `0` `TermDocument`s).
pub fn run_core_nif<'call>(
    ctx: &mut BifCtx<'call>,
    domain: &Arc<CoreResourceDomain>,
    host: Option<&mut dyn CoreProcessHost>,
    args: &[BifVal<'call>],
    nif_fn: impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>>,
) -> BifRet<'call> {
    let mut unused_exc = None;
    run_core_nif_with_exception(ctx, domain, host, args, &mut unused_exc, nif_fn)
}

/// Extended synchronous `core_rustler` NIF runner also recording custom raised
/// atoms/terms (`RaiseAtom`, `RaiseTerm`, or `nif_panicked`) in `raised_out`.
pub fn run_core_nif_with_exception<'call>(
    ctx: &mut BifCtx<'call>,
    domain: &Arc<CoreResourceDomain>,
    host: Option<&mut dyn CoreProcessHost>,
    args: &[BifVal<'call>],
    raised_out: &mut Option<RawWord>,
    nif_fn: impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>>,
) -> BifRet<'call> {
    let caller_pid = host.as_ref().and_then(|h| h.pid());
    let host_adapter = host.map(|h| HostRefAdapter(RefCell::new(h)));
    let host_ops: Option<&dyn CoreHostOps> = host_adapter
        .as_ref()
        .map(|adapter| adapter as &dyn CoreHostOps);
    run_core_nif_with_host_ops(ctx, domain, caller_pid, host_ops, args, raised_out, nif_fn)
}

#[inline]
pub(crate) fn run_core_nif_with_host_ops<'call>(
    ctx: &mut BifCtx<'call>,
    domain: &Arc<CoreResourceDomain>,
    caller_pid: Option<RawWord>,
    host_ops: Option<&dyn CoreHostOps>,
    args: &[BifVal<'call>],
    raised_out: &mut Option<RawWord>,
    nif_fn: impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>>,
) -> BifRet<'call> {
    let call_ctx = NifCallCtx::new(ctx, &domain.atoms, &domain.table, None, caller_pid);
    run_core_nif_on_ctx_with_host_ops(call_ctx, domain, host_ops, args, raised_out, nif_fn)
}

#[inline]
pub(crate) fn run_core_nif_on_ctx_with_host_ops<'ctx, 'call, 'vm>(
    call_ctx: NifCallCtx<'ctx, 'call, 'vm>,
    domain: &Arc<CoreResourceDomain>,
    host_ops: Option<&dyn CoreHostOps>,
    args: &[BifVal<'call>],
    raised_out: &mut Option<RawWord>,
    nif_fn: impl for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>>,
) -> BifRet<'call> {
    *raised_out = None;
    let caller_pid = call_ctx.caller_pid;

    with_core_resource_domain(domain, || {
        dreamvm_core_bif::scheduler_thread::with_scheduler_thread(|| {
            let direct = DirectNifCallBridge::new(call_ctx);
            let frame = CoreEnvFrame {
                bridge: &direct,
                atoms: &domain.atoms,
                arc_pins: CoreArcPinArena::new(),
                ctx: CoreCallContext {
                    domain_id: domain.domain_id,
                    caller_pid,
                    is_dirty: false,
                    domain: Some(domain.as_ref()),
                    host: host_ops,
                    staging: None,
                },
                system_limit_refused: Cell::new(false),
                _brand: core::marker::PhantomData,
            };
            let env = Env(&frame);
            // A NIF panic becomes `nif_panicked`; OTP writes no crash dump for it.
            let _caught = CaughtDispatch::new();
            let res = catch_unwind(AssertUnwindSafe(|| match args {
                [] => nif_fn(env, &[]),
                [a0] => nif_fn(
                    env,
                    &[Term {
                        env,
                        raw: a0.raw(dreamvm_core_bif::BIF_RAW),
                    }],
                ),
                [a0, a1] => nif_fn(
                    env,
                    &[
                        Term {
                            env,
                            raw: a0.raw(dreamvm_core_bif::BIF_RAW),
                        },
                        Term {
                            env,
                            raw: a1.raw(dreamvm_core_bif::BIF_RAW),
                        },
                    ],
                ),
                [a0, a1, a2] => nif_fn(
                    env,
                    &[
                        Term {
                            env,
                            raw: a0.raw(dreamvm_core_bif::BIF_RAW),
                        },
                        Term {
                            env,
                            raw: a1.raw(dreamvm_core_bif::BIF_RAW),
                        },
                        Term {
                            env,
                            raw: a2.raw(dreamvm_core_bif::BIF_RAW),
                        },
                    ],
                ),
                [a0, a1, a2, a3] => nif_fn(
                    env,
                    &[
                        Term {
                            env,
                            raw: a0.raw(dreamvm_core_bif::BIF_RAW),
                        },
                        Term {
                            env,
                            raw: a1.raw(dreamvm_core_bif::BIF_RAW),
                        },
                        Term {
                            env,
                            raw: a2.raw(dreamvm_core_bif::BIF_RAW),
                        },
                        Term {
                            env,
                            raw: a3.raw(dreamvm_core_bif::BIF_RAW),
                        },
                    ],
                ),
                _ if args.len() <= 8 => {
                    let mut stack = [Term {
                        env,
                        raw: RawWord::nil(),
                    }; 8];
                    for (dst, src) in stack.iter_mut().zip(args.iter()) {
                        dst.raw = src.raw(dreamvm_core_bif::BIF_RAW);
                    }
                    let slice = stack.get(..args.len()).unwrap_or(&[]);
                    nif_fn(env, slice)
                }
                _ => {
                    let vec_args: Vec<Term<'_>> = args
                        .iter()
                        .map(|a| Term {
                            env,
                            raw: a.raw(dreamvm_core_bif::BIF_RAW),
                        })
                        .collect();
                    nif_fn(env, &vec_args)
                }
            }));

            match res {
                Ok(Ok(term)) => {
                    if direct.is_badarg_marked() {
                        lower_marked_refusal(env)
                    } else {
                        BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, term.raw))
                    }
                }
                Ok(Err(Error::BadArg)) => BifRet::err(BifErr::BadArg),
                Ok(Err(err)) => lower_core_nif_err(env, &direct, &domain.atoms, raised_out, err),
                Err(payload) => {
                    dispose_panic_payload(payload);
                    // An encoder that unwrapped its own admission refusal panics
                    // after recording it; the refusal is the reason, not the panic.
                    if env.0.system_limit_refused.get() {
                        BifRet::err(BifErr::SystemLimit)
                    } else {
                        lower_core_nif_panic(&domain.atoms, raised_out)
                    }
                }
            }
        })
    })
}

fn dispose_panic_payload(payload: Box<dyn std::any::Any + Send>) {
    if let Err(secondary) = catch_unwind(AssertUnwindSafe(move || drop(payload)))
        && let Err(tertiary) = catch_unwind(AssertUnwindSafe(move || drop(secondary)))
    {
        std::mem::forget(tertiary);
    }
}

fn encode_error_term_contained(env: Env<'_>, enc: Box<dyn Encoder>) -> Result<RawWord, ()> {
    let encoded = catch_unwind(AssertUnwindSafe(|| enc.encode(env).raw));
    let dropped = catch_unwind(AssertUnwindSafe(move || drop(enc)));
    match (encoded, dropped) {
        (Ok(raw), Ok(())) => Ok(raw),
        (encoded_res, dropped_res) => {
            if let Err(payload) = encoded_res {
                dispose_panic_payload(payload);
            }
            if let Err(payload) = dropped_res {
                dispose_panic_payload(payload);
            }
            Err(())
        }
    }
}

#[cold]
#[inline(never)]
fn lower_core_nif_err<'call>(
    env: Env<'_>,
    bridge: &dyn ErasedBridge,
    atoms: &AtomTable,
    raised_out: &mut Option<RawWord>,
    err: Error,
) -> BifRet<'call> {
    match err {
        Error::BadArg => BifRet::err(BifErr::BadArg),
        Error::Atom(name) => {
            if bridge.is_badarg_marked() {
                lower_marked_refusal(env)
            } else {
                match bridge.intern_atom(name) {
                    Ok(id) => BifRet::ok(BifVal::atom(BIF_RAW, id)),
                    Err(refusal) => lower_atom_refusal(&refusal),
                }
            }
        }
        Error::Term(enc) => match encode_error_term_contained(env, enc) {
            Ok(payload_raw) => {
                if bridge.is_badarg_marked() {
                    lower_marked_refusal(env)
                } else {
                    let tup = bridge.tuple2_raw(RawWord::atom(ATOM_ERROR), payload_raw);
                    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup))
                }
            }
            Err(()) => lower_core_nif_panic(atoms, raised_out),
        },
        Error::RaiseAtom(name) => match bridge.intern_atom(name) {
            Ok(id) => {
                *raised_out = Some(RawWord::atom(id));
                BifRet::err(map_raise_atom_to_bif_err(name))
            }
            Err(refusal) => lower_atom_refusal(&refusal),
        },
        Error::RaiseTerm(enc) => match encode_error_term_contained(env, enc) {
            Ok(payload_raw) => {
                if bridge.is_badarg_marked() {
                    lower_marked_refusal(env)
                } else {
                    *raised_out = Some(payload_raw);
                    BifRet::err(BifErr::BadArg)
                }
            }
            Err(()) => lower_core_nif_panic(atoms, raised_out),
        },
    }
}

/// Lower a call whose infallible encoder was refused: `system_limit` when an
/// admission limit refused it, `badarg` otherwise.
#[cold]
fn lower_marked_refusal<'call>(env: Env<'_>) -> BifRet<'call> {
    if env.0.system_limit_refused.get() {
        BifRet::err(BifErr::SystemLimit)
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

/// Lower a refused atom intern: a full atom table raises `system_limit`, any other
/// refusal is `badarg`. The typed error carries the reason, so it does not depend
/// on `system_limit` being interned in the table that just refused an atom; the
/// VM's error path names it.
#[cold]
fn lower_atom_refusal<'call>(refusal: &Error) -> BifRet<'call> {
    match refusal {
        Error::RaiseAtom(name) => BifRet::err(map_raise_atom_to_bif_err(name)),
        _ => BifRet::err(BifErr::BadArg),
    }
}

#[cold]
#[inline(never)]
fn lower_core_nif_panic<'call>(
    atoms: &AtomTable,
    raised_out: &mut Option<RawWord>,
) -> BifRet<'call> {
    let id = atoms.intern("nif_panicked");
    *raised_out = Some(RawWord::atom(id));
    BifRet::err(BifErr::BadArg)
}

// ============================================================================
// `DirtyCpu` / `DirtyIo` Off-Scheduler Execution & Caller-Death Safety
// ============================================================================

/// Detached completion value produced on an off-scheduler dirty worker thread.
pub enum DirtyCoreNifOutcome {
    /// Normal value returned in a self-contained `SPACE_DETACHED` slab.
    Return(DetachedTermSlab),
    /// Explicit `Error::BadArg`.
    BadArg,
    /// Explicit `Error::RaiseAtom(name)` interned in `AtomTable`.
    RaiseAtom {
        /// Interned atom index.
        atom_id: u32,
        /// Mapped fast `BifErr` code.
        err: BifErr,
    },
    /// A value the VM refused to admit (a full atom table, the binary ceiling):
    /// resumed as `BifErr::SystemLimit`, which the VM's error path names without
    /// needing `system_limit` interned in the table that refused.
    SystemLimit,
    /// Explicit `Error::RaiseTerm` frozen into a `SPACE_DETACHED` slab.
    RaiseTerm(DetachedTermSlab),
    /// Caught Rust panic (`error:nif_panicked`).
    Panicked,
}

/// Result of resuming a completed [`DirtyCoreNifOutcome`] on the caller scheduler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirtyResumeStatus<'call> {
    /// Caller was alive and received the `BifRet<'call>` outcome on its heap.
    Delivered(BifRet<'call>),
    /// Caller died (`exit(Pid, kill)` / exited before completion); detached slab
    /// and any retained `RefcBin` / `ResourceArc` handles were dropped safely inside
    /// [`CaughtDispatch`].
    CallerDeadDiscarded,
}

type DirtyJob = Box<dyn FnOnce() + Send + 'static>;

struct DirtyPoolQueue {
    jobs: VecDeque<DirtyJob>,
    /// Places held by calls still preparing a job, which count against the limit.
    reserved: usize,
    /// Set while the pool is being torn down after a failed start; idle workers exit.
    stopping: bool,
}

struct DirtyPoolState {
    queue: Mutex<DirtyPoolQueue>,
    ready: Condvar,
    /// Most jobs that may wait for a worker, queued or reserved. Running jobs
    /// are bounded by the worker count, so together they bound the pool's
    /// outstanding work.
    queue_limit: usize,
}

/// A queue place held while a call prepares its job, released when dropped
/// unless [`DirtySlot::submit`] fills it.
struct DirtySlot<'p> {
    state: &'p DirtyPoolState,
}

impl DirtySlot<'_> {
    /// Queue `job` in the reserved place for a worker.
    fn submit(self, job: DirtyJob) {
        let state = self.state;
        core::mem::forget(self);
        let mut q = state
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.reserved -= 1;
        q.jobs.push_back(job);
        drop(q);
        state.ready.notify_one();
    }
}

impl Drop for DirtySlot<'_> {
    fn drop(&mut self) {
        self.state
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reserved -= 1;
    }
}

impl DirtyPoolState {
    /// Run queued jobs until the pool is stopped while idle.
    fn run_worker(&self) {
        loop {
            let job = {
                let mut q = self
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                while q.jobs.is_empty() {
                    if q.stopping {
                        return;
                    }
                    q = self
                        .ready
                        .wait(q)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                q.jobs.pop_front()
            };
            if let Some(job) = job {
                let _ = catch_unwind(AssertUnwindSafe(job));
            }
        }
    }
}

/// Persistent bounded worker thread pool for `DirtyCpu` and `DirtyIo` Rustler NIFs.
/// Spawned lazily on first dirty NIF call so pure-BEAM workloads spawn `0` extra threads.
struct DirtyWorkerPool {
    state: Arc<DirtyPoolState>,
}

impl DirtyWorkerPool {
    fn new(name_prefix: &'static str, workers: usize) -> std::io::Result<Self> {
        Self::start(workers, MAX_QUEUED_DIRTY_JOBS, |idx, body| {
            std::thread::Builder::new()
                .name(format!("{name_prefix}-{idx}"))
                .spawn(body)
        })
    }

    /// Start `workers` threads through `spawn`. When one fails to start, the workers
    /// already running are stopped and joined before the error returns, so none
    /// outlives a pool that was never published.
    fn start(
        workers: usize,
        queue_limit: usize,
        mut spawn: impl FnMut(
            usize,
            Box<dyn FnOnce() + Send>,
        ) -> std::io::Result<std::thread::JoinHandle<()>>,
    ) -> std::io::Result<Self> {
        let state = Arc::new(DirtyPoolState {
            queue: Mutex::new(DirtyPoolQueue {
                jobs: VecDeque::new(),
                reserved: 0,
                stopping: false,
            }),
            ready: Condvar::new(),
            queue_limit,
        });
        let mut started = Vec::with_capacity(workers);
        for idx in 0..workers {
            let state_c = Arc::clone(&state);
            match spawn(idx, Box::new(move || state_c.run_worker())) {
                Ok(handle) => started.push(handle),
                Err(err) => {
                    state
                        .queue
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .stopping = true;
                    state.ready.notify_all();
                    for handle in started {
                        let _ = handle.join();
                    }
                    return Err(err);
                }
            }
        }
        Ok(Self { state })
    }

    /// Hold a queue place for a job that is not built yet.
    ///
    /// # Errors
    ///
    /// Refuses with `WouldBlock` when the pool's queue limit of jobs is already
    /// waiting or reserved: the caller fails as `system_limit` before it detaches
    /// its arguments, rather than growing the queue, and the argument slabs it
    /// holds, without bound.
    fn reserve(&self) -> std::io::Result<DirtySlot<'_>> {
        let mut q = self
            .state
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if q.jobs.len() + q.reserved >= self.state.queue_limit {
            drop(q);
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "dirty NIF queue is full",
            ));
        }
        q.reserved += 1;
        drop(q);
        Ok(DirtySlot { state: &self.state })
    }
}

/// Most dirty NIF jobs a pool queues for a worker before it refuses more. Each
/// holds its detached arguments, so the bound caps what a flood of callers can
/// stage; it is far above what the pool's workers ever leave waiting in
/// ordinary use.
const MAX_QUEUED_DIRTY_JOBS: usize = 1 << 16;

static DIRTY_CPU_POOL: OnceLock<DirtyWorkerPool> = OnceLock::new();
static DIRTY_IO_POOL: OnceLock<DirtyWorkerPool> = OnceLock::new();
/// Serializes pool startup, so one racing first call starts the workers and the
/// others find them.
static DIRTY_POOL_START: Mutex<()> = Mutex::new(());

// Makes the next cold pool start on this thread fail as a thread that cannot
// start does; a pool that already runs is unaffected. Thread-local, so parallel
// tests do not trip one another.
#[cfg(test)]
thread_local! {
    pub(crate) static FAIL_NEXT_DIRTY_POOL_START: Cell<bool> = const { Cell::new(false) };
}

// The `DirtyCpu` pool cell the calling test thread uses instead of the process-wide
// one, so tests in one shared process neither collide nor leak a pool into each other.
#[cfg(test)]
thread_local! {
    static TEST_DIRTY_CPU_POOL: Cell<Option<&'static OnceLock<DirtyWorkerPool>>> =
        const { Cell::new(None) };
}

/// Gives the calling test thread its own `DirtyCpu` pool cell: running with
/// `limits` as (workers, queue limit), or cold when `None`. The pool and its
/// workers live until the process ends.
#[cfg(test)]
pub(crate) fn use_private_dirty_cpu_pool(limits: Option<(usize, usize)>) {
    let cell: &'static OnceLock<DirtyWorkerPool> = Box::leak(Box::new(OnceLock::new()));
    if let Some((workers, queue_limit)) = limits {
        let pool =
            DirtyWorkerPool::start(workers, queue_limit, |_, body| Ok(std::thread::spawn(body)))
                .expect("test workers start");
        assert!(cell.set(pool).is_ok());
    }
    TEST_DIRTY_CPU_POOL.set(Some(cell));
}

fn pool_cell(flags: SchedulerFlags) -> (&'static OnceLock<DirtyWorkerPool>, &'static str) {
    match flags {
        #[cfg(test)]
        SchedulerFlags::DirtyCpu if TEST_DIRTY_CPU_POOL.get().is_some() => (
            TEST_DIRTY_CPU_POOL.get().expect("checked by the guard"),
            "dream-dirty-cpu",
        ),
        SchedulerFlags::DirtyCpu => (&DIRTY_CPU_POOL, "dream-dirty-cpu"),
        SchedulerFlags::DirtyIo => (&DIRTY_IO_POOL, "dream-dirty-io"),
        SchedulerFlags::Normal => panic!("spawn_dirty_core_nif requires DirtyCpu or DirtyIo"),
    }
}

/// The pool for `flags`, started on first use.
///
/// # Errors
///
/// Returns the spawn error when a worker thread cannot start. Nothing is
/// published then, and the next call tries again.
fn start_dirty_worker_pool(flags: SchedulerFlags) -> std::io::Result<&'static DirtyWorkerPool> {
    let (cell, prefix) = pool_cell(flags);
    let _starting = DIRTY_POOL_START
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(pool) = cell.get() {
        return Ok(pool);
    }
    #[cfg(test)]
    if FAIL_NEXT_DIRTY_POOL_START.replace(false) {
        return Err(std::io::Error::other("injected dirty pool start failure"));
    }
    // Only the first call sizes the pool, so steady-state submissions never ask the OS.
    let workers = match flags {
        SchedulerFlags::DirtyCpu => std::thread::available_parallelism()
            .map(core::num::NonZeroUsize::get)
            .unwrap_or(4)
            .clamp(1, 64),
        _ => 16,
    };
    let pool = DirtyWorkerPool::new(prefix, workers)?;
    Ok(cell.get_or_init(|| pool))
}

/// Detach `args` from `ctx` on the scheduler thread and submit `nif_fn` to the
/// persistent bounded `DirtyCpu` or `DirtyIo` worker pool over a worker-local
/// `DetachedArena`. The worker hands its outcome to `complete`; the scheduler
/// thread does not wait for it.
///
/// # Errors
///
/// Returns a `WouldBlock` error when the pool already queues its limit of jobs,
/// before any argument is detached, and the spawn error when the pool's first
/// call cannot start its worker threads. Nothing was submitted and `complete`
/// never runs, so the caller must unwind whatever it recorded for the job; the
/// next call tries again.
///
/// A call that finds the pool cold detaches before it reserves, so a racing
/// first call can be refused after detaching; the refusal is the same error and
/// the caller unwinds it the same way.
///
/// An argument that cannot be detached is the caller's error, known here: the
/// call completes as [`DirtyCoreNifOutcome::BadArg`] without taking a worker,
/// and without starting a pool that is not yet running.
///
/// # Panics
///
/// Panics if `flags` is `SchedulerFlags::Normal`.
pub fn spawn_dirty_core_nif<'call, F, C>(
    flags: SchedulerFlags,
    ctx: &mut BifCtx<'call>,
    domain: &Arc<CoreResourceDomain>,
    caller_pid: Option<RawWord>,
    args: &[BifVal<'call>],
    nif_fn: F,
    complete: C,
) -> std::io::Result<()>
where
    F: for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>> + Send + 'static,
    C: FnOnce(DirtyCoreNifOutcome) + Send + 'static,
{
    // A running pool refuses a call it has no room for before the call's arguments
    // are copied; a cold pool is empty, and starts only for arguments worth running.
    let reserved = pool_cell(flags)
        .0
        .get()
        .map(DirtyWorkerPool::reserve)
        .transpose()?;

    let detached_args: Result<Vec<DetachedTermSlab>, ()> = with_nif_env(
        ctx,
        &domain.atoms,
        ResourceTableRef::Shared(&domain.table),
        caller_pid,
        |bridge_env| {
            let mut slabs = Vec::with_capacity(args.len());
            for arg in args {
                let mut staging = DetachedArena::with_atoms_and_resources(
                    Arc::clone(&domain.atoms),
                    Arc::clone(&domain.table),
                );
                let saved = staging
                    .save(bridge_env.brand_raw(arg.raw(dreamvm_core_bif::BIF_RAW)))
                    .map_err(|_| ())?;
                let slab = staging.extract_detached(&saved).map_err(|_| ())?;
                slabs.push(slab);
            }
            Ok(slabs)
        },
    );

    let Ok(arg_slabs) = detached_args else {
        // Known before submission, so it needs no worker turn. The caller has
        // recorded the running call already, as it has for a worker that
        // finishes before the call returns.
        // The reservation goes back first, so it is never held across `complete`.
        drop(reserved);
        complete(DirtyCoreNifOutcome::BadArg);
        return Ok(());
    };

    let slot = match reserved {
        Some(slot) => slot,
        None => start_dirty_worker_pool(flags)?.reserve()?,
    };
    let domain = Arc::clone(domain);
    slot.submit(Box::new(move || {
        struct CompleteOnUnwind<F: FnOnce(DirtyCoreNifOutcome)>(Option<F>);
        impl<F: FnOnce(DirtyCoreNifOutcome)> CompleteOnUnwind<F> {
            fn finish(mut self, outcome: DirtyCoreNifOutcome) {
                if let Some(f) = self.0.take() {
                    f(outcome);
                }
            }
        }
        impl<F: FnOnce(DirtyCoreNifOutcome)> Drop for CompleteOnUnwind<F> {
            fn drop(&mut self) {
                if let Some(f) = self.0.take() {
                    f(DirtyCoreNifOutcome::Panicked);
                }
            }
        }
        let complete_guard = CompleteOnUnwind(Some(complete));
        let _caught = CaughtDispatch::new();
        let outcome = with_core_resource_domain(&domain, || {
            dreamvm_core_bif::scheduler_thread::with_scheduler_thread(|| {
                let mut worker_arena = DetachedArena::with_atoms_and_resources(
                    Arc::clone(&domain.atoms),
                    Arc::clone(&domain.table),
                );
                enum StagedDirtyResult {
                    Return(dreamvm_core_bif::nif_rustler_bridge::SavedTerm),
                    BadArg,
                    RaiseAtom(u32, BifErr),
                    SystemLimit,
                    RaiseTerm(dreamvm_core_bif::nif_rustler_bridge::SavedTerm),
                    Panicked,
                }
                let staged = worker_arena.run(|bridge_env| {
                    let holder = BridgeHolder { bridge: bridge_env };
                    let frame = CoreEnvFrame {
                        bridge: &holder,
                        atoms: &domain.atoms,
                        arc_pins: CoreArcPinArena::new(),
                        ctx: CoreCallContext {
                            domain_id: domain.domain_id,
                            caller_pid,
                            is_dirty: true,
                            domain: Some(domain.as_ref()),
                            host: None,
                            staging: None,
                        },
                        system_limit_refused: Cell::new(false),
                        _brand: core::marker::PhantomData,
                    };
                    let env = Env(&frame);
                    let mut terms = Vec::with_capacity(arg_slabs.len());
                    for slab in &arg_slabs {
                        let Ok(nif_t) = slab.copy_into_env(bridge_env) else {
                            return StagedDirtyResult::BadArg;
                        };
                        terms.push(Term {
                            env,
                            raw: nif_t.raw(),
                        });
                    }
                    let res = catch_unwind(AssertUnwindSafe(|| nif_fn(env, &terms)));
                    // An admission refusal (a full atom table, the binary ceiling)
                    // raises `system_limit`; any other refusal is `badarg`.
                    let system_limit = || StagedDirtyResult::SystemLimit;
                    let marked = || {
                        if env.0.system_limit_refused.get() {
                            system_limit()
                        } else {
                            StagedDirtyResult::BadArg
                        }
                    };
                    match res {
                        Ok(Ok(term)) => {
                            if bridge_env.is_badarg_marked() {
                                marked()
                            } else {
                                match bridge_env.save(bridge_env.brand_raw(term.raw)) {
                                    Ok(s) => StagedDirtyResult::Return(s),
                                    Err(_) => StagedDirtyResult::BadArg,
                                }
                            }
                        }
                        Ok(Err(Error::BadArg)) => StagedDirtyResult::BadArg,
                        Ok(Err(Error::Atom(name))) => {
                            if bridge_env.is_badarg_marked() {
                                marked()
                            } else {
                                match bridge_env.intern_atom(name) {
                                    Ok(a) => match bridge_env.save(a.to_term(bridge_env)) {
                                        Ok(s) => StagedDirtyResult::Return(s),
                                        Err(_) => StagedDirtyResult::BadArg,
                                    },
                                    Err(NifError::RaiseAtom(_)) => system_limit(),
                                    Err(_) => StagedDirtyResult::BadArg,
                                }
                            }
                        }
                        Ok(Err(Error::Term(enc))) => match encode_error_term_contained(env, enc) {
                            Ok(payload_raw) => {
                                if bridge_env.is_badarg_marked() {
                                    marked()
                                } else {
                                    let tup =
                                        holder.tuple2_raw(RawWord::atom(ATOM_ERROR), payload_raw);
                                    match bridge_env.save(bridge_env.brand_raw(tup)) {
                                        Ok(s) => StagedDirtyResult::Return(s),
                                        Err(_) => StagedDirtyResult::BadArg,
                                    }
                                }
                            }
                            Err(()) => StagedDirtyResult::Panicked,
                        },
                        Ok(Err(Error::RaiseAtom(name))) => match bridge_env.intern_atom(name) {
                            Ok(a) => StagedDirtyResult::RaiseAtom(
                                a.as_u32(),
                                map_raise_atom_to_bif_err(name),
                            ),
                            Err(NifError::RaiseAtom(_)) => system_limit(),
                            Err(_) => StagedDirtyResult::BadArg,
                        },
                        Ok(Err(Error::RaiseTerm(enc))) => {
                            match encode_error_term_contained(env, enc) {
                                Ok(payload_raw) => {
                                    if bridge_env.is_badarg_marked() {
                                        marked()
                                    } else {
                                        match bridge_env.save(bridge_env.brand_raw(payload_raw)) {
                                            Ok(s) => StagedDirtyResult::RaiseTerm(s),
                                            Err(_) => StagedDirtyResult::BadArg,
                                        }
                                    }
                                }
                                Err(()) => StagedDirtyResult::Panicked,
                            }
                        }
                        Err(payload) => {
                            dispose_panic_payload(payload);
                            // As on the normal path, a recorded admission refusal
                            // outranks the panic that followed it.
                            if env.0.system_limit_refused.get() {
                                system_limit()
                            } else {
                                StagedDirtyResult::Panicked
                            }
                        }
                    }
                });
                drop(arg_slabs);
                let out = match staged {
                    StagedDirtyResult::Return(s) => match worker_arena.extract_detached(&s) {
                        Ok(slab) => DirtyCoreNifOutcome::Return(slab),
                        Err(_) => DirtyCoreNifOutcome::BadArg,
                    },
                    StagedDirtyResult::BadArg => DirtyCoreNifOutcome::BadArg,
                    StagedDirtyResult::RaiseAtom(atom_id, err) => {
                        DirtyCoreNifOutcome::RaiseAtom { atom_id, err }
                    }
                    StagedDirtyResult::SystemLimit => DirtyCoreNifOutcome::SystemLimit,
                    StagedDirtyResult::RaiseTerm(s) => match worker_arena.extract_detached(&s) {
                        Ok(slab) => DirtyCoreNifOutcome::RaiseTerm(slab),
                        Err(_) => DirtyCoreNifOutcome::BadArg,
                    },
                    StagedDirtyResult::Panicked => DirtyCoreNifOutcome::Panicked,
                };
                worker_arena.clear();
                out
            })
        });
        complete_guard.finish(outcome);
    }));
    Ok(())
}

/// Resume a completed [`DirtyCoreNifOutcome`] onto `ctx` if `caller_alive` is `true`,
/// or safely discard the detached slab inside [`CaughtDispatch`] if the caller died.
pub fn resume_dirty_core_nif_on_caller<'call>(
    ctx: &mut BifCtx<'call>,
    domain: &Arc<CoreResourceDomain>,
    caller_alive: bool,
    outcome: DirtyCoreNifOutcome,
    raised_out: &mut Option<RawWord>,
) -> DirtyResumeStatus<'call> {
    *raised_out = None;
    if !caller_alive {
        {
            let _caught = CaughtDispatch::new();
            drop(outcome);
        }
        let _ = domain.drain_callbacks();
        return DirtyResumeStatus::CallerDeadDiscarded;
    }

    let ret = match outcome {
        DirtyCoreNifOutcome::Return(slab) => with_nif_env(
            ctx,
            &domain.atoms,
            ResourceTableRef::Shared(&domain.table),
            None,
            |bridge_env| match slab.copy_into_env(bridge_env) {
                Ok(term) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, term.raw())),
                Err(_) => BifRet::err(BifErr::BadArg),
            },
        ),
        DirtyCoreNifOutcome::BadArg => BifRet::err(BifErr::BadArg),
        DirtyCoreNifOutcome::RaiseAtom { atom_id, err } => {
            *raised_out = Some(RawWord::atom(atom_id));
            BifRet::err(err)
        }
        DirtyCoreNifOutcome::SystemLimit => BifRet::err(BifErr::SystemLimit),
        DirtyCoreNifOutcome::RaiseTerm(slab) => with_nif_env(
            ctx,
            &domain.atoms,
            ResourceTableRef::Shared(&domain.table),
            None,
            |bridge_env| {
                if let Ok(term) = slab.copy_into_env(bridge_env) {
                    *raised_out = Some(term.raw());
                } else {
                    *raised_out = Some(RawWord::atom(ATOM_BADARG));
                }
                BifRet::err(BifErr::BadArg)
            },
        ),
        DirtyCoreNifOutcome::Panicked => {
            let id = domain.atoms.intern("nif_panicked");
            *raised_out = Some(RawWord::atom(id));
            BifRet::err(BifErr::BadArg)
        }
    };
    DirtyResumeStatus::Delivered(ret)
}

/// Scheduling and caller-liveness options for [`run_dirty_core_nif`].
#[derive(Clone, Copy, Debug)]
pub struct DirtyCallOpts {
    /// `DirtyCpu` or `DirtyIo` scheduling class.
    pub flags: SchedulerFlags,
    /// Optional calling process pid word.
    pub caller_pid: Option<RawWord>,
    /// Whether the calling process is still alive when the worker completes.
    pub caller_alive_on_resume: bool,
}

/// Run a dirty NIF on a worker thread and resume it on `ctx`, blocking the calling
/// thread until the worker finishes. Only a host without BEAM schedulers may block
/// this way; an attached VM parks the caller instead.
pub fn run_dirty_core_nif<'call, F>(
    opts: DirtyCallOpts,
    ctx: &mut BifCtx<'call>,
    domain: &Arc<CoreResourceDomain>,
    args: &[BifVal<'call>],
    raised_out: &mut Option<RawWord>,
    nif_fn: F,
) -> DirtyResumeStatus<'call>
where
    F: for<'a> FnOnce(Env<'a>, &[Term<'a>]) -> NifResult<Term<'a>> + Send + 'static,
{
    let (sender, receiver) = std::sync::mpsc::channel();
    let spawned = spawn_dirty_core_nif(
        opts.flags,
        ctx,
        domain,
        opts.caller_pid,
        args,
        nif_fn,
        move |outcome| {
            let _ = sender.send(outcome);
        },
    );
    // A pool that cannot start its workers refuses the call as a system limit.
    let outcome = match spawned {
        Ok(()) => receiver.recv().unwrap_or(DirtyCoreNifOutcome::Panicked),
        Err(_) => DirtyCoreNifOutcome::SystemLimit,
    };
    resume_dirty_core_nif_on_caller(
        ctx,
        domain,
        opts.caller_alive_on_resume,
        outcome,
        raised_out,
    )
}

// ============================================================================
// Dual-Registered `CoreBifRegistration` & `CoreRustlerModuleInit` Lookup
// ============================================================================

/// Look up a `CoreBifRegistration` emitted by `#[rustler::nif]` or `#[bif]` by `(module, function, arity)`.
pub fn lookup_registered_core_bif(
    module: &str,
    function: &str,
    arity: u32,
) -> Option<&'static CoreBifRegistration> {
    inventory::iter::<CoreBifRegistration>
        .into_iter()
        .find(|reg| reg.module == module && reg.function == function && reg.arity == arity)
}

/// Look up a `CoreRustlerModuleInit` emitted by `rustler::init!` by `module`.
pub fn lookup_registered_core_rustler_init(
    module: &str,
) -> Option<&'static crate::__private::CoreRustlerModuleInit> {
    inventory::iter::<crate::__private::CoreRustlerModuleInit>
        .into_iter()
        .find(|entry| entry.module == module)
}

// ============================================================================
// Non-Generic `--emit=asm` Verification Probe (`0` `sret`, `0` `panic_bounds_check`)
// ============================================================================

/// Non-generic `--emit=asm` probe decoding two `i64` terms through `core_rustler::Decoder`,
/// computing `x.checked_add(y)`, encoding through `core_rustler::Encoder`, and returning
/// single-register `BifRet<'call>` in `%rax` (`0` `sret` spills, `0` `panic_bounds_check`).
#[inline(never)]
pub fn core_rustler_add_i64_probe<'call>(
    ctx: &mut BifCtx<'call>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(&[a0, a1]) = args.first_chunk::<2>() else {
        return BifRet::err(BifErr::BadArg);
    };
    if args.len() != 2 {
        return BifRet::err(BifErr::BadArg);
    }
    run_core_nif(ctx, &PROBE_DOMAIN, None, &[a0, a1], |env, nif_args| {
        let Some(&[t0, t1]) = nif_args.first_chunk::<2>() else {
            return Err(Error::BadArg);
        };
        let x = i64::decode(t0)?;
        let y = i64::decode(t1)?;
        let sum = x.checked_add(y).ok_or(Error::BadArg)?;
        Ok(sum.encode(env))
    })
}

#[cfg(test)]
mod runtime_hook_tests {
    use super::{CoreResourceDomain, Env, LocalPid, Monitor, Resource, ResourceArc};
    use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
    use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::{AtomTable, RawWord};
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier, Mutex, Weak};

    const TARGET: RawWord = RawWord::pid(10, 1);

    thread_local! {
        static BEFORE_DOWN_ADMISSION: RefCell<Option<Box<dyn FnOnce()>>> =
            const { RefCell::new(None) };
    }

    /// `notify_process_exit` calls this after it detached the monitors and
    /// before it queues their callbacks.
    pub(super) fn run_before_down_admission() {
        if let Some(step) = BEFORE_DOWN_ADMISSION.take() {
            step();
        }
    }

    fn slab() -> DetachedTermSlab {
        RegionOwner::with_capacity(8, 8)
            .with_heap_mut(|heap| DetachedTermSlab::from_heap(heap, RawWord::small(1)))
            .expect("valid heap")
            .0
            .expect("immediate term")
    }

    /// Fails instead of hanging when `f` deadlocks.
    fn bounded<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(f());
        });
        finished
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("the domain call must finish without deadlock")
    }

    fn upgrade(domain: &Weak<CoreResourceDomain>) -> Arc<CoreResourceDomain> {
        domain.upgrade().expect("the test holds the domain")
    }

    #[test]
    fn set_callback_send_hook_drops_previous_hook_outside_lock() {
        struct ReentrantDrop {
            domain: Arc<CoreResourceDomain>,
            ran: Arc<AtomicBool>,
        }

        impl Drop for ReentrantDrop {
            fn drop(&mut self) {
                // Re-acquiring `callback_send_hook` during replacement must not deadlock.
                self.domain.set_callback_send_hook(None);
                self.ran.store(true, Ordering::SeqCst);
            }
        }

        let domain = Arc::new(CoreResourceDomain::new(
            Arc::new(AtomTable::with_bootstrap()),
            Arc::new(SharedColdResourceTable::new()),
        ));
        let ran = Arc::new(AtomicBool::new(false));
        let guard = ReentrantDrop {
            domain: Arc::clone(&domain),
            ran: Arc::clone(&ran),
        };

        domain.set_callback_send_hook(Some(Arc::new(move |_pid, _slab| {
            let _ = &guard;
            true
        })));
        // Replacing the hook drops the previous closure after releasing the mutex.
        domain.set_callback_send_hook(Some(Arc::new(|_pid, _slab| false)));

        assert!(
            ran.load(Ordering::SeqCst),
            "previous callback send hook must drop cleanly outside the mutex"
        );
    }

    /// Each hook replaces itself, which needs the lock its slot lives behind.
    #[test]
    fn hooks_run_unlocked_and_may_replace_themselves() {
        let domain = CoreResourceDomain::with_bootstrap_atoms();
        let (alive, whereis, send) = (
            Arc::downgrade(&domain),
            Arc::downgrade(&domain),
            Arc::downgrade(&domain),
        );
        domain.set_vm_process_hooks(
            Some(Arc::new(move |pid| {
                upgrade(&alive).set_vm_process_hooks(None, None);
                pid == TARGET
            })),
            None,
        );
        domain.set_callback_send_hook(Some(Arc::new(move |pid, slab| {
            let domain = upgrade(&send);
            domain.set_callback_send_hook(None);
            domain.register_live_pid(pid);
            // With the hook gone, the nested send lands in the outbox.
            domain.send_from_callback(pid, slab)
        })));
        bounded({
            let domain = Arc::clone(&domain);
            move || assert!(domain.send_from_callback(TARGET, slab()))
        });
        assert_eq!(domain.take_callback_outbox().len(), 1);

        domain.set_vm_process_hooks(
            None,
            Some(Arc::new(move |_| {
                upgrade(&whereis).set_vm_process_hooks(None, None);
                Some(TARGET)
            })),
        );
        let found = bounded({
            let domain = Arc::clone(&domain);
            move || domain.whereis_name("name")
        });
        assert_eq!(found, Some(TARGET));
    }

    #[test]
    fn the_send_hook_decides_delivery_after_the_liveness_check() {
        let domain = CoreResourceDomain::with_bootstrap_atoms();
        domain.register_live_pid(TARGET);
        // The target died after the domain last heard of it.
        domain.set_callback_send_hook(Some(Arc::new(|_, _| false)));
        assert!(domain.is_pid_alive(TARGET));
        assert!(!domain.send_from_callback(TARGET, slab()));
        assert!(domain.take_callback_outbox().is_empty());
    }

    #[test]
    fn a_domain_closed_after_the_liveness_check_refuses_the_message() {
        let domain = CoreResourceDomain::with_bootstrap_atoms();
        let closing = Arc::downgrade(&domain);
        domain.set_vm_process_hooks(
            Some(Arc::new(move |_| {
                upgrade(&closing).close_and_drain();
                true
            })),
            None,
        );
        let sent = bounded({
            let domain = Arc::clone(&domain);
            move || domain.send_from_callback(TARGET, slab())
        });
        assert!(!sent);
        assert!(domain.take_callback_outbox().is_empty());
    }

    #[test]
    fn sends_racing_a_close_never_strand_a_message() {
        bounded(|| {
            for _ in 0..500 {
                let domain = CoreResourceDomain::with_bootstrap_atoms();
                domain.register_live_pid(TARGET);
                let start = Barrier::new(3);
                std::thread::scope(|scope| {
                    for _ in 0..2 {
                        scope.spawn(|| {
                            let message = slab();
                            start.wait();
                            domain.send_from_callback(TARGET, message);
                        });
                    }
                    start.wait();
                    domain.close_and_drain();
                });
                assert!(domain.take_callback_outbox().is_empty());
                assert!(!domain.send_from_callback(TARGET, slab()));
            }
        });
    }

    /// Its destructor sends `next`, if any, and records whether that worked.
    struct Chained {
        next: Option<ResourceArc<Chained>>,
        target: LocalPid,
        log: Arc<Mutex<Vec<Option<bool>>>>,
    }

    impl Resource for Chained {
        const IMPLEMENTS_DESTRUCTOR: bool = true;

        fn destructor(self, env: Env<'_>) {
            let sent = self
                .next
                .clone()
                .map(|next| env.send(&self.target, next).is_ok());
            self.log.lock().unwrap().push(sent);
        }
    }

    /// Drops a resource whose destructor sends another one, runs `before_close`,
    /// closes the domain, and returns what both destructors recorded.
    fn close_with_chain(before_close: impl FnOnce(&Arc<CoreResourceDomain>)) -> Vec<Option<bool>> {
        let domain = CoreResourceDomain::with_bootstrap_atoms();
        domain.register_resource_type::<Chained>();
        let target = domain.register_live_pid(TARGET);
        let log = Arc::new(Mutex::new(Vec::new()));
        let link = |next| {
            domain.alloc_resource_arc(Chained {
                next,
                target: target.clone(),
                log: Arc::clone(&log),
            })
        };
        drop(link(Some(link(None))));
        before_close(&domain);
        bounded({
            let domain = Arc::clone(&domain);
            move || domain.close_and_drain()
        });
        assert!(domain.take_callback_outbox().is_empty());
        log.lock().unwrap().clone()
    }

    #[test]
    fn close_finalizes_resources_held_only_by_discarded_messages() {
        let log = close_with_chain(|domain| {
            domain.drain_callbacks();
        });
        assert_eq!(log, [Some(true), None]);
    }

    #[test]
    fn a_callback_queued_before_close_still_runs_but_cannot_send() {
        let log = close_with_chain(|domain| {
            // One step: the finalizer queues the destructor without running it.
            domain.drain_callbacks_up_to(1);
        });
        assert_eq!(log, [Some(false), None]);
    }

    /// Logs each callback it gets.
    struct Monitoring(Arc<Mutex<Vec<&'static str>>>);

    impl Resource for Monitoring {
        const IMPLEMENTS_DESTRUCTOR: bool = true;
        const IMPLEMENTS_DOWN: bool = true;

        fn destructor(self, _env: Env<'_>) {
            self.0.lock().unwrap().push("destructor");
        }

        fn down<'a>(&'a self, _env: Env<'a>, _pid: LocalPid, _monitor: Monitor) {
            self.0.lock().unwrap().push("down");
        }
    }

    /// Reports the exit of a monitored process and, after the domain detached
    /// the monitor, drops the last handle and runs `step`. Returns the log.
    fn exit_with(step: fn(&CoreResourceDomain)) -> Vec<&'static str> {
        bounded(move || {
            let domain = CoreResourceDomain::with_bootstrap_atoms();
            domain.register_resource_type::<Monitoring>();
            let target = domain.register_live_pid(TARGET);
            let log = Arc::new(Mutex::new(Vec::new()));
            let resource = domain.alloc_resource_arc(Monitoring(Arc::clone(&log)));
            domain
                .monitor_process::<Monitoring>(&resource.cold, &target)
                .expect("the target is alive");
            BEFORE_DOWN_ADMISSION.set(Some(Box::new({
                let domain = Arc::clone(&domain);
                move || {
                    drop(resource);
                    step(&domain);
                }
            })));
            domain.notify_process_exit(TARGET);
            // Nothing is left for a drain after the close.
            if domain.closed.load(Ordering::SeqCst) {
                assert!(!domain.has_pending_callbacks());
            }
            domain.drain_callbacks();
            log.lock().unwrap().clone()
        })
    }

    #[test]
    fn an_exit_reported_before_close_runs_down_then_the_destructor() {
        assert_eq!(exit_with(|_| ()), ["down", "destructor"]);
    }

    #[test]
    fn a_close_during_an_exit_report_drops_the_down_and_its_holder() {
        assert_eq!(
            exit_with(CoreResourceDomain::close_and_drain),
            ["destructor"]
        );
    }

    #[test]
    fn a_queued_down_whose_payload_is_gone_before_dispatch_is_skipped_not_run() {
        use super::{PendingCoreResourceCallback, run_typed_down};
        use dreamvm_core_heap::cold_resources::{ColdHandleId, ColdKind, ResourceLayoutMeta};
        use std::any::Any;

        let domain = CoreResourceDomain::with_bootstrap_atoms();
        let log = Arc::new(Mutex::new(Vec::new()));
        // The payload's last strong reference is already gone: only its `Weak` is queued.
        let weak_payload: Weak<dyn Any + Send + Sync> = {
            let payload: Arc<dyn Any + Send + Sync> = Arc::new(Monitoring(Arc::clone(&log)));
            Arc::downgrade(&payload)
        };
        domain.enqueue_downs(vec![PendingCoreResourceCallback::Down {
            holder: Arc::new(()),
            weak_payload,
            stored_layout: ResourceLayoutMeta::with_shape("monitoring", 0, 0, 0, 1),
            down_runner: run_typed_down::<Monitoring>,
            pid: domain.register_live_pid(TARGET),
            monitor: Monitor {
                id: 1,
                handle: ColdHandleId {
                    slot_idx: 0,
                    generation: 1,
                    kind: ColdKind::Resource,
                },
            },
        }]);

        let report = domain.drain_callbacks();
        assert_eq!(report.down_callbacks_ran, 0);
        assert_eq!(report.down_callbacks_skipped, 1);
        assert_eq!(report.panicked_callbacks, 0);
        assert!(log.lock().unwrap().is_empty(), "no `down` ran");
    }
}

#[cfg(test)]
mod dirty_pool_start_tests {
    use super::{DirtyWorkerPool, SMALL_MAX, next_monitor_id};
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    #[test]
    fn monitor_ids_stop_at_the_last_small_word_instead_of_wrapping_into_it() {
        let last = SMALL_MAX.unsigned_abs();
        let counter = AtomicU64::new(last - 1);
        assert_eq!(next_monitor_id(&counter), Some(last - 1));
        assert_eq!(next_monitor_id(&counter), Some(last));
        assert_eq!(next_monitor_id(&counter), None, "the domain is spent");
        assert_eq!(
            counter.load(Ordering::Relaxed),
            last + 1,
            "a refusal leaves the counter where it stopped"
        );
        assert_eq!(next_monitor_id(&counter), None, "and it stays spent");
        // Every id handed out is one the resource table's small word recovers.
        assert_eq!(
            super::RawWord::small(last as i64).as_small(),
            Some(last as i64)
        );
    }

    #[test]
    fn a_failed_worker_start_waits_for_the_workers_already_running_to_exit() {
        let exited = Arc::new(AtomicUsize::new(0));
        let left_body = Arc::new(AtomicUsize::new(0));
        let released = Arc::new(AtomicBool::new(false));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));

        // Each started worker finishes its body, then holds its exit at the gate. The
        // gate opens only after both have reached it and a pause: a constructor that
        // returned without joining would return before it opens.
        let releaser = {
            let (left_body, released, gate) = (
                Arc::clone(&left_body),
                Arc::clone(&released),
                Arc::clone(&gate),
            );
            std::thread::spawn(move || {
                while left_body.load(Ordering::SeqCst) < 2 {
                    std::thread::sleep(Duration::from_millis(1));
                }
                std::thread::sleep(Duration::from_millis(100));
                released.store(true, Ordering::SeqCst);
                *gate.0.lock().unwrap() = true;
                gate.1.notify_all();
            })
        };

        let started = DirtyWorkerPool::start(4, 8, |idx, body| {
            if idx == 2 {
                return Err(std::io::Error::other("no more threads"));
            }
            let (exited, left_body, gate) = (
                Arc::clone(&exited),
                Arc::clone(&left_body),
                Arc::clone(&gate),
            );
            Ok(std::thread::spawn(move || {
                body();
                left_body.fetch_add(1, Ordering::SeqCst);
                let mut open = gate.0.lock().unwrap();
                while !*open {
                    open = gate.1.wait(open).unwrap();
                }
                exited.fetch_add(1, Ordering::SeqCst);
            }))
        });

        assert!(started.is_err(), "the third worker failed to start");
        assert!(
            released.load(Ordering::SeqCst),
            "start returned before the started workers were released to exit"
        );
        assert_eq!(
            exited.load(Ordering::SeqCst),
            2,
            "both workers started before the failure have exited when start returns"
        );
        releaser.join().unwrap();
    }

    #[test]
    fn a_full_queue_refuses_before_a_job_exists_and_keeps_the_ones_it_holds() {
        use std::sync::mpsc;

        let pool = DirtyWorkerPool::start(1, 2, |_, body| Ok(std::thread::spawn(body)))
            .expect("one worker starts");
        let (running_tx, running_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel();

        // Occupy the only worker, so what follows can only wait in the queue.
        pool.reserve()
            .expect("an idle pool admits a job")
            .submit(Box::new(move || {
                running_tx.send(()).unwrap();
                let _ = release_rx.recv();
            }));
        running_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        for n in 0..2 {
            let done_tx = done_tx.clone();
            pool.reserve()
                .expect("the queue has room for its limit")
                .submit(Box::new(move || done_tx.send(n).unwrap()));
        }
        let err = pool
            .reserve()
            .err()
            .expect("a full queue refuses the next job");
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);

        release_tx.send(()).unwrap();
        let order: Vec<i32> = (0..2)
            .map(|_| done_rx.recv_timeout(Duration::from_secs(5)).unwrap())
            .collect();
        assert_eq!(order, [0, 1], "the queued jobs still run, in order");

        // Draining the queue makes room again.
        let (again_tx, again_rx) = mpsc::channel();
        pool.reserve()
            .expect("a drained queue admits jobs again")
            .submit(Box::new(move || again_tx.send(()).unwrap()));
        again_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn a_reserved_place_counts_against_the_limit_until_it_is_used_or_dropped() {
        let pool = DirtyWorkerPool::start(1, 2, |_, body| Ok(std::thread::spawn(body)))
            .expect("one worker starts");
        let first = pool.reserve().expect("the first place is free");
        let second = pool.reserve().expect("the second place is free");
        assert!(pool.reserve().is_err(), "two held places fill the limit");

        drop(first);
        let third = pool.reserve().expect("a dropped place is free again");
        assert!(pool.reserve().is_err());

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        second.submit(Box::new(move || done_tx.send(()).unwrap()));
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(third);
        assert!(
            pool.reserve().is_ok(),
            "a used place leaves the queue once its job has run"
        );
    }
}

#[cfg(all(test, target_os = "linux", target_pointer_width = "64"))]
mod domain_layout_tests {
    use super::CoreResourceDomain;
    use dreamvm_host_runtime::dev_reload::RUSTLER_DOMAIN_LAYOUT_REVISION;

    #[test]
    fn a_resized_domain_needs_a_new_layout_revision() {
        assert_eq!(
            (
                RUSTLER_DOMAIN_LAYOUT_REVISION,
                size_of::<CoreResourceDomain>(),
                align_of::<CoreResourceDomain>(),
            ),
            (2, 656, 8),
            "bump RUSTLER_DOMAIN_LAYOUT_REVISION with the domain's layout, then update this row"
        );
    }
}
