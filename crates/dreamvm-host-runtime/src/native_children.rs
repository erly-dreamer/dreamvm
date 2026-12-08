#![forbid(unsafe_code)]

//! `dreamvm_native:spawn_link/2,3`: BEAM code starts Rust children by type atom.
//!
//! `dreamvm::register_service!` links a [`CompiledNativeChildRegistration`]
//! into the executable. A VM runtime can also provide its own Rust children
//! through [`VmNativeChildren`], such as the command-line engine's native
//! `os_mon` workers. Every VM that runs BEAM code registers one
//! [`NativeChildHost`], keyed by its atom table, so the BIF reaches the `Node`
//! of the VM that is executing it.
//!
//! `dreamvm_native:spawn_link/2,3` is Erlang code in the [`DREAMVM_NATIVE_MODULE_BEAM`](crate::DREAMVM_NATIVE_MODULE_BEAM)
//! support module (`sources/dreamvm_native.erl`). It calls the internal
//! `'__dreamvm_host':start_native_child/6` BIF, which answers at once when no
//! Rust code has to run. Otherwise the BIF hands the registration's `prepare`
//! and the service initializer to a host thread and returns `pending`; the
//! caller waits in `receive` for `{Ref, Result}`, so no scheduler blocks on Rust
//! initialization. The child links to the caller and starts as a
//! `proc_lib:start_link/3` child does, with the caller's group leader and its
//! `'$ancestors'` and `'$initial_call'`. The call returns once the child is
//! initialized:
//!
//! - `{ok, Pid}` on success;
//! - `{error, {already_started, Pid}}` when `Name` is registered;
//! - `{error, badarg}` when the registration rejects the arguments;
//! - `{error, {rust_panic, Message}}` when the registration panics;
//! - `{error, Reason}` for other initialization or admission failures;
//! - `{error, notsup}` on a VM without a native child host.
//!
//! An unknown type raises `error:{unknown_native_type, Type, KnownTypes}` from
//! `dreamvm_native:spawn_link/2,3`.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, PoisonError, RwLock, Weak};

use dreamvm_core_actor::{
    PendingSpawn, PidReservationGuard, PidSlotDirectory, ServiceHomeObj, SignalEnvelope,
    SpawnCustody, SpawnMemOpts, SpawnTarget,
};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_word::{ATOM_ERROR, ATOM_OK, AtomTable, NodeIdentityTable, RawWord};
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, OwnedTerm, TermSink, TurnByteScratch,
    TurnDecoder,
};
use dreamvm_resources::native_panic::CaughtDispatch;
use erly_symbols::Atom;

use crate::core_host::homes::CoreNodeInner;
use crate::core_host::{AttachedVm, CoreBootError, CoreVm, CoreVmConfig};
use crate::errors::SendError;
use crate::sdk::{
    NATIVE_SERVICE_MODULE, Node, Parentage, Placement, ServiceSpec, SpawnError, panic_message,
};

/// Function pointer signature decoding initialization terms for [`CompiledNativeChildRegistration`].
pub type PrepareRegisteredServiceFn = fn(
    &DetachedTermSlab,
    &AtomTable,
    &SharedColdResourceTable,
    &NodeIdentityTable,
    &Atom,
    u32,
) -> Result<ServiceSpec, PrepareServiceError>;

/// Why a registered service's start arguments did not produce a [`ServiceSpec`].
#[derive(Debug)]
pub enum PrepareServiceError {
    /// The start arguments do not decode as the constructor's `Init` type.
    Decode(CoreDecodeError),
    /// The constructor panicked; carries the panic message.
    Panicked(String),
}

/// Link-time registration entry created by `dreamvm::register_service!`.
pub struct CompiledNativeChildRegistration {
    /// Exact type atom name passed to `dreamvm_native:spawn_link/2,3`.
    pub name: &'static str,
    /// Decodes the init term and builds a [`ServiceSpec`].
    pub prepare: PrepareRegisteredServiceFn,
}

inventory::collect!(CompiledNativeChildRegistration);

/// Helper invoked by `dreamvm::register_service!` to decode initialization
/// arguments through [`BeamDecode`] and produce a [`ServiceSpec`].
///
/// A panic in the constructor is caught here, in the crate that registered
/// the service, so it never unwinds into a host that loaded that crate.
///
/// # Errors
///
/// Returns [`PrepareServiceError::Decode`] if the argument term does not match
/// `Init`, and [`PrepareServiceError::Panicked`] if the constructor panics.
pub fn prepare_registered_service<Init, F>(
    slab: &DetachedTermSlab,
    atoms: &AtomTable,
    resources: &SharedColdResourceTable,
    nodes: &NodeIdentityTable,
    local_node: &Atom,
    creation: u32,
    constructor: F,
) -> Result<ServiceSpec, PrepareServiceError>
where
    Init: for<'a> BeamDecode<'a>,
    F: Fn(&Init) -> ServiceSpec,
{
    let scratch = TurnByteScratch::new();
    let init_val = slab
        .with_turn_read(&[], |read, root| {
            let dec = TurnDecoder::new(read, atoms, &scratch)
                .with_local_node(local_node, creation)
                .with_shared_cold_table(resources)
                .with_node_table(nodes);
            Init::decode_beam(&dec, root)
        })
        .map_err(PrepareServiceError::Decode)?;
    let _caught = CaughtDispatch::new();
    catch_unwind(AssertUnwindSafe(|| constructor(&init_val)))
        .map_err(|incident| PrepareServiceError::Panicked(panic_message(incident)))
}

/// Linked registrations indexed by type name, so link order never picks between two.
fn registrations() -> &'static HashMap<&'static str, &'static CompiledNativeChildRegistration> {
    static INDEX: LazyLock<HashMap<&'static str, &'static CompiledNativeChildRegistration>> =
        LazyLock::new(|| {
            let mut index = HashMap::new();
            for registration in inventory::iter::<CompiledNativeChildRegistration> {
                assert!(
                    index.insert(registration.name, registration).is_none(),
                    "native service type `{}` is registered more than once in this executable",
                    registration.name
                );
            }
            index
        });
    &INDEX
}

/// Service types registered by `[rust]` leaf crates loaded at run time.
static LOADED_REGISTRATIONS: LazyLock<
    RwLock<HashMap<&'static str, &'static CompiledNativeChildRegistration>>,
> = LazyLock::new(|| RwLock::new(HashMap::new()));

/// Make a service type from a loaded leaf crate startable through
/// `dreamvm_native:spawn_link/2,3`. A later generation of the same crate
/// replaces it; a type this executable links itself keeps its own constructor.
#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
pub(crate) fn register_loaded_native_child(registration: &'static CompiledNativeChildRegistration) {
    if registrations().contains_key(registration.name) {
        return;
    }
    LOADED_REGISTRATIONS
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(registration.name, registration);
}

/// The registration for `name`, linked or loaded.
fn registration(name: &str) -> Option<&'static CompiledNativeChildRegistration> {
    registrations().get(name).copied().or_else(|| {
        LOADED_REGISTRATIONS
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .copied()
    })
}

/// Builds the service home for a VM-provided type, or `None` for another type.
///
/// It receives the type name, the VM's atom table, and its process directory.
/// It runs inline in the `dreamvm_native:spawn_link/2,3` caller's turn, so it
/// should only construct the home; the service does its work once it runs.
pub type VmNativeChildStart =
    fn(&str, &Arc<AtomTable>, &Arc<PidSlotDirectory>) -> Option<Box<dyn ServiceHomeObj>>;

/// Rust children that a VM runtime itself provides to `dreamvm_native:spawn_link/2,3`.
#[derive(Clone, Copy)]
pub struct VmNativeChildren {
    /// Type atom names this runtime provides.
    pub types: &'static [&'static str],
    /// Builds the service home for one of `types`.
    pub start: VmNativeChildStart,
}

/// The `Node` that `dreamvm_native:spawn_link/2,3` starts children on for one VM.
pub(crate) struct NativeChildHost {
    key: usize,
    pub(crate) node: Node,
    vm_children: Option<VmNativeChildren>,
    /// Registered starts whose host thread has not finished.
    pending_starts: AtomicUsize,
}

/// One admitted registered start, counted until its host thread finishes or
/// fails to start.
struct PendingStart(Arc<NativeChildHost>);

impl PendingStart {
    /// Admits a start while fewer than the node's thread ceiling are running.
    fn admit(host: &Arc<NativeChildHost>) -> Option<Self> {
        let ceiling = host.node.max_threads.max(1);
        host.pending_starts
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < ceiling).then_some(n + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(host)))
    }
}

impl Drop for PendingStart {
    fn drop(&mut self) {
        self.0.pending_starts.fetch_sub(1, Ordering::AcqRel);
    }
}

static HOSTS: LazyLock<RwLock<HashMap<usize, Weak<NativeChildHost>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn host_key(atoms: &AtomTable) -> usize {
    core::ptr::from_ref(atoms) as usize
}

impl NativeChildHost {
    /// Makes `node` the target of `dreamvm_native:spawn_link/2,3` calls on its VM.
    ///
    /// # Errors
    ///
    /// Returns [`CoreBootError::NativeChildHostAlreadyAttached`] when a live
    /// host already serves this VM: a VM has one host, and replacing it would
    /// strand the first owner's registration.
    ///
    /// # Panics
    ///
    /// Panics when a linked registration claims one of `vm_children`'s types:
    /// which child BEAM code starts under that atom would otherwise be ambiguous.
    pub(crate) fn register(
        node: Node,
        vm_children: Option<VmNativeChildren>,
    ) -> Result<Arc<Self>, CoreBootError> {
        if let Some(vm_children) = vm_children {
            for name in vm_children.types {
                assert!(
                    !registrations().contains_key(name),
                    "native service type `{name}` is registered more than once in this executable"
                );
            }
        }
        let key = host_key(node.core().atoms());
        let host = Arc::new(Self {
            key,
            node,
            vm_children,
            pending_starts: AtomicUsize::new(0),
        });
        let mut hosts = HOSTS.write().unwrap_or_else(PoisonError::into_inner);
        if hosts.get(&key).is_some_and(|live| live.strong_count() > 0) {
            return Err(CoreBootError::NativeChildHostAlreadyAttached);
        }
        hosts.insert(key, Arc::downgrade(&host));
        drop(hosts);
        Ok(host)
    }

    pub(crate) fn for_vm(atoms: &AtomTable) -> Option<Arc<Self>> {
        HOSTS
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&host_key(atoms))
            .and_then(Weak::upgrade)
    }

    fn known_types(&self) -> Vec<&'static str> {
        let mut known: Vec<&'static str> = registrations().keys().copied().collect();
        known.extend(
            LOADED_REGISTRATIONS
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .keys()
                .copied(),
        );
        if let Some(vm_children) = self.vm_children {
            known.extend_from_slice(vm_children.types);
        }
        known.sort_unstable();
        known
    }
}

impl Drop for NativeChildHost {
    fn drop(&mut self) {
        let mut hosts = HOSTS.write().unwrap_or_else(PoisonError::into_inner);
        if hosts
            .get(&self.key)
            .is_some_and(|host| host.strong_count() == 0)
        {
            hosts.remove(&self.key);
        }
    }
}

/// Starts registered Rust children for a BEAM VM that another runtime owns.
///
/// The `dreamvm` command-line engine runs BEAM code on its own VM. Attaching
/// gives that VM's `dreamvm_native:spawn_link/2,3` calls the services linked in
/// through `dreamvm::register_service!` plus the engine's own
/// `vm_children`. Keep the attachment alive for as long as the VM runs BEAM
/// code; dropping it stops the attached Rust host.
pub struct NativeChildAttachment {
    host: Arc<NativeChildHost>,
    _vm: CoreVm,
}

impl NativeChildAttachment {
    /// Attaches a native child host to `vm`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreBootError::InvalidNodeName`] if `vm.node_name` is not a valid node name,
    /// or [`CoreBootError::NativeChildHostAlreadyAttached`] when another
    /// attachment still serves the same VM.
    ///
    /// # Panics
    ///
    /// Panics when a linked registration claims one of `vm_children`'s types.
    pub fn attach(vm: AttachedVm, vm_children: VmNativeChildren) -> Result<Self, CoreBootError> {
        let attached = CoreVm::attach(vm)?;
        let config = CoreVmConfig::new();
        let node = Node::from_core(
            attached.node().clone(),
            config.max_threads_limit(),
            config.drain_timeout_limit(),
        );
        Ok(Self {
            host: NativeChildHost::register(node, Some(vm_children))?,
            _vm: attached,
        })
    }

    /// Returns the attached [`Node`] handle capable of `eval_blocking` and `load_beam_bytes`.
    #[must_use]
    pub fn node(&self) -> &Node {
        &self.host.node
    }
}

fn ok_tuple<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, value: BifVal<'call>) -> BifRet<'call> {
    let ok = env.ctx.brand_raw(RawWord::atom(ATOM_OK));
    BifRet::ok(env.ctx.tuple2(ok, value))
}

fn error_tuple<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, reason: BifVal<'call>) -> BifRet<'call> {
    let error = env.ctx.brand_raw(RawWord::atom(ATOM_ERROR));
    BifRet::ok(env.ctx.tuple2(error, reason))
}

fn error_atom<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, reason: &str) -> BifRet<'call> {
    let reason = env
        .ctx
        .brand_raw(RawWord::atom(env.meta.atoms.intern(reason)));
    error_tuple(env, reason)
}

fn already_started<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, owner: RawWord) -> BifRet<'call> {
    let tag = env
        .ctx
        .brand_raw(RawWord::atom(env.meta.atoms.intern("already_started")));
    let owner = env.ctx.brand_raw(owner);
    let reason = env.ctx.tuple2(tag, owner);
    error_tuple(env, reason)
}

/// `{raise, {unknown_native_type, Type, KnownTypes}}`; the Erlang caller raises it.
fn unknown_native_type<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    type_raw: RawWord,
    host: &NativeChildHost,
) -> BifRet<'call> {
    let mut known = env.ctx.brand_raw(RawWord::nil());
    for name in host.known_types().into_iter().rev() {
        let name = env
            .ctx
            .brand_raw(RawWord::atom(env.meta.atoms.intern(name)));
        known = env.ctx.cons(name, known);
    }
    let tag = env
        .ctx
        .brand_raw(RawWord::atom(env.meta.atoms.intern("unknown_native_type")));
    let ty = env.ctx.brand_raw(type_raw);
    let reason = env.ctx.tuple(&[tag, ty, known]);
    let raise = env
        .ctx
        .brand_raw(RawWord::atom(env.meta.atoms.intern("raise")));
    BifRet::ok(env.ctx.tuple2(raise, reason))
}

/// Why a registered child did not start, as the `Reason` of `{error, Reason}`.
enum StartFailure {
    Atom(&'static str),
    AlreadyStarted(RawWord),
    RustPanic(String),
    Reason(OwnedTerm),
}

impl BeamEncode for StartFailure {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        match self {
            Self::Atom(name) => Atom::known(name).encode_beam(sink),
            Self::AlreadyStarted(owner) => {
                (Atom::known("already_started"), *owner).encode_beam(sink)
            }
            Self::RustPanic(message) => {
                (Atom::known("rust_panic"), message.as_bytes()).encode_beam(sink)
            }
            Self::Reason(reason) => reason.encode_beam(sink),
        }
    }
}

/// One registered child start, run on its own host thread.
struct RegisteredStart {
    host: Arc<NativeChildHost>,
    registration: &'static CompiledNativeChildRegistration,
    arguments: DetachedTermSlab,
    name: String,
    name_atom: u32,
    type_atom: u32,
    caller: RawWord,
    parentage: Parentage,
}

impl RegisteredStart {
    fn start(self) -> Result<RawWord, StartFailure> {
        let inner = &self.host.node.core().inner;
        let prepared = (self.registration.prepare)(
            &self.arguments,
            &inner.atoms,
            &inner.resources,
            &inner.nodes,
            &inner.node_atom,
            inner.creation(),
        );
        let spec = match prepared {
            Ok(spec) => spec,
            Err(PrepareServiceError::Decode(_)) => return Err(StartFailure::Atom("badarg")),
            Err(PrepareServiceError::Panicked(message)) => {
                return Err(StartFailure::RustPanic(message));
            }
        };
        let started = {
            let _caught = CaughtDispatch::new();
            catch_unwind(AssertUnwindSafe(|| {
                spec.spawn_placed(
                    self.host.node.clone(),
                    Placement {
                        name: Some(self.name),
                        link: Some(self.caller),
                        initial_monitor: None,
                        native_type: Some(self.type_atom),
                        parentage: Some(self.parentage),
                    },
                    &mut crate::sdk::ReadyWait::Thread,
                )
            }))
        };
        match started {
            Ok(Ok(handle)) => {
                let child = handle.raw_pid();
                // The child already links to the caller; a caller that died
                // meanwhile gets OTP's link-to-dead-process `noproc`.
                if inner
                    .dir
                    .send_signal(self.caller, SignalEnvelope::Link { from: child })
                {
                    Ok(child)
                } else {
                    let _ = self.host.node.core().exit_raw(child, "noproc");
                    Err(StartFailure::Atom("noproc"))
                }
            }
            Ok(Err(SpawnError::AlreadyStarted { .. })) => {
                match inner.dir.whereis_name(self.name_atom) {
                    Some(owner) => Err(StartFailure::AlreadyStarted(owner)),
                    None => Err(StartFailure::Atom("badarg")),
                }
            }
            Ok(Err(SpawnError::InvalidName { .. })) => Err(StartFailure::Atom("badarg")),
            Ok(Err(SpawnError::VmStopped)) => Err(StartFailure::Atom("shutdown")),
            Ok(Err(
                SpawnError::ThreadPoolSaturated { .. }
                | SpawnError::ThreadSpawnFailed { .. }
                | SpawnError::ProcessLimitReached,
            )) => Err(StartFailure::Atom("system_limit")),
            Ok(Err(SpawnError::InitTimeout { .. })) => Err(StartFailure::Atom("timeout")),
            Ok(Err(SpawnError::InitFailed { reason })) => Err(StartFailure::Reason(reason)),
            Ok(Err(SpawnError::FactoryPanicked { message })) => {
                Err(StartFailure::RustPanic(message))
            }
            Err(incident) => Err(StartFailure::RustPanic(panic_message(incident))),
        }
    }
}

/// The group leader and `proc_lib` dictionary entries of a child the caller
/// starts, from the caller's `group_leader()` and `'$ancestors'`
/// (`sources/dreamvm.erl`), or `None` when they cannot be copied.
fn parentage(
    env: &CoreBifEnv<'_, '_, '_>,
    inner: &CoreNodeInner,
    group_leader: RawWord,
    ancestors: RawWord,
) -> Option<Parentage> {
    let detach = |word| {
        let slab = DetachedTermSlab::from_heap(&env.ctx.heap, word).ok()?;
        let term = OwnedTerm::from_vm_slab(
            slab,
            Arc::clone(&inner.atoms),
            Some(Arc::clone(&inner.resources)),
            Some(Arc::clone(&inner.nodes)),
            inner.node_atom.clone(),
            inner.creation(),
        );
        inner.encode_detached(&term).ok()
    };
    // `gen` records `{Module, init, 1}`; a Rust service's module is this name.
    let initial_call = (
        Atom::known(NATIVE_SERVICE_MODULE),
        Atom::known("init"),
        1_i64,
    );
    Some(Parentage {
        group_leader: detach(group_leader)?,
        dictionary: vec![
            (
                RawWord::atom(inner.atoms.intern("$ancestors")),
                detach(ancestors)?,
            ),
            (
                RawWord::atom(inner.atoms.intern("$initial_call")),
                inner.encode_detached(&initial_call).ok()?,
            ),
        ],
    })
}

/// `'__dreamvm_host':start_native_child(Ref, Type, Arguments, Name,
/// GroupLeader, Ancestors)`.
///
/// Returns the final `dreamvm_native:spawn_link` result, `{raise, Reason}`, or
/// `pending` when a host thread will send `{Ref, Result}` to the caller.
fn start_native_child<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    ref_raw: RawWord,
    type_raw: RawWord,
    args_raw: RawWord,
    name_raw: RawWord,
    group_leader_raw: RawWord,
    ancestors_raw: RawWord,
) -> BifRet<'call> {
    let (Some(type_atom), Some(name_atom)) = (type_raw.as_atom(), name_raw.as_atom()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (Some(type_name), Some(name)) = (
        env.meta.atoms.resolve(type_atom),
        env.meta.atoms.resolve(name_atom),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(caller) = env
        .meta
        .self_pid
        .as_pid()
        .is_some()
        .then_some(env.meta.self_pid)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(host) = NativeChildHost::for_vm(env.meta.atoms) else {
        return error_atom(env, "notsup");
    };
    let inner = &host.node.core().inner;
    if let Some(owner) = inner.dir.whereis_name(name_atom) {
        return already_started(env, owner);
    }
    let Some(parentage) = parentage(env, inner, group_leader_raw, ancestors_raw) else {
        return error_atom(env, "system_limit");
    };

    if let Some(home) = host
        .vm_children
        .and_then(|vm_children| (vm_children.start)(&type_name, &inner.atoms, &inner.dir))
    {
        // The process limit is reported like every other native-child limit.
        let Some((sched_id, child, slot_idx)) = inner.reserve_pid() else {
            return error_atom(env, "system_limit");
        };
        let custody = SpawnCustody::new(PidReservationGuard::new(&inner.dir, child));
        // The prepared home cannot hold a per-process account lease, so the
        // child uses its type's VM-held account.
        inner.publish_cohort_account(child, type_atom);
        inner.dir.set_native_type_name(child, type_atom);
        if let Some(slot) = inner.dir.slot_for_pid(child) {
            slot.set_initial_call(inner.atoms.intern("dreamvm_native"), type_atom, 1);
        }
        if !inner.dir.register_name(name_atom, child) {
            drop(custody);
            return match inner.dir.whereis_name(name_atom) {
                Some(owner) => already_started(env, owner),
                None => BifRet::err(BifErr::BadArg),
            };
        }
        let _ = inner
            .dir
            .send_signal(caller, SignalEnvelope::Link { from: child });
        let spawn = PendingSpawn {
            pid: child,
            slot_idx,
            target: SpawnTarget::RustService(home),
            initial_link: Some(caller),
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 256,
            old_cap: 256,
            mem_opts: SpawnMemOpts::default(),
            group_leader: Some(parentage.group_leader),
            dictionary: parentage.dictionary,
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        };
        inner.dir.shards[sched_id as usize].enqueue_spawn_with_custody(spawn, custody);
        let child = env.ctx.brand_raw(child);
        return ok_tuple(env, child);
    }

    let Some(registration) = registration(type_name.as_str()) else {
        return unknown_native_type(env, type_raw, &host);
    };
    let (Ok(arguments), Ok(reply_ref)) = (
        DetachedTermSlab::from_heap(&env.ctx.heap, args_raw),
        DetachedTermSlab::from_heap(&env.ctx.heap, ref_raw),
    ) else {
        return error_atom(env, "system_limit");
    };
    // Each start runs its constructor on a host thread; at most the node's
    // thread ceiling of them run at once.
    let Some(admitted) = PendingStart::admit(&host) else {
        return error_atom(env, "system_limit");
    };
    // Interned now, so a reply that cannot be encoded can still be answered.
    let system_limit = env.meta.atoms.intern("system_limit");
    let start = RegisteredStart {
        host: Arc::clone(&host),
        registration,
        arguments,
        name,
        name_atom,
        type_atom,
        caller,
        parentage,
    };
    let spawned = std::thread::Builder::new()
        .name("dream-spawn-native".to_owned())
        .spawn(move || {
            let _admitted = admitted;
            let host = Arc::clone(&start.host);
            let result = start.start();
            let core = host.node.core();
            let inner = &core.inner;
            let reply_ref = OwnedTerm::from_vm_slab(
                reply_ref,
                Arc::clone(&inner.atoms),
                Some(Arc::clone(&inner.resources)),
                Some(Arc::clone(&inner.nodes)),
                inner.node_atom.clone(),
                inner.creation(),
            );
            // A send to an exited caller is dropped like any message to a dead
            // process, and a stopping VM leaves no caller waiting. A result that
            // cannot be encoded, such as an initializer's reason naming an atom
            // the VM cannot add, still ends the caller's wait.
            let reply = (reply_ref, result);
            if let Err(SendError::Encode(_)) = core.send(caller, &reply) {
                let (reply_ref, _) = reply;
                let failed = (RawWord::atom(ATOM_ERROR), RawWord::atom(system_limit));
                let _ = core.send(caller, &(reply_ref, failed));
            }
        });
    if spawned.is_err() {
        return error_atom(env, "system_limit");
    }
    let pending = env
        .ctx
        .brand_raw(RawWord::atom(env.meta.atoms.intern("pending")));
    BifRet::ok(pending)
}

fn cbif_start_native_child_6<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ref_v, type_v, args_v, name_v, group_leader_v, ancestors_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    start_native_child(
        env,
        ref_v.raw(BIF_RAW),
        type_v.raw(BIF_RAW),
        args_v.raw(BIF_RAW),
        name_v.raw(BIF_RAW),
        group_leader_v.raw(BIF_RAW),
        ancestors_v.raw(BIF_RAW),
    )
}

inventory::submit! {
    CoreBifRegistration {
        module: "__dreamvm_host",
        function: "start_native_child",
        arity: 6,
        base_cost: 5,
        capability: None,
        is_public: true,
        wants_process: true,
        func: cbif_start_native_child_6,
        reentrant: None,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_start_native_child_6"),
    }
}

/// `'__dreamvm_host':halt_vm(Status)`: the embedded `init` surrogate's
/// `halt(Status)`. A host thread stops the VM, since a scheduler cannot join
/// itself; the caller is stopped with every other process.
fn cbif_halt_vm_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [status] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(status) = status
        .raw(BIF_RAW)
        .as_small()
        .and_then(|s| i32::try_from(s).ok())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let halt_fn: Box<dyn FnOnce() + Send> =
        if let Some(cb) = dreamvm_resources::vm_settings::current_halt_callback() {
            Box::new(move || cb(status))
        } else if let Some(host) = NativeChildHost::for_vm(env.meta.atoms) {
            let inner = Arc::clone(&host.node.core().inner);
            Box::new(move || inner.halt(status))
        } else {
            return error_atom(env, "notsup");
        };
    if std::thread::Builder::new()
        .name("dream-halt".to_owned())
        .spawn(halt_fn)
        .is_err()
    {
        return error_atom(env, "system_limit");
    }
    BifRet::ok(
        env.ctx
            .brand_raw(RawWord::atom(env.meta.atoms.intern("ok"))),
    )
}

inventory::submit! {
    CoreBifRegistration {
        module: "__dreamvm_host",
        function: "halt_vm",
        arity: 1,
        base_cost: 5,
        capability: None,
        is_public: true,
        wants_process: true,
        func: cbif_halt_vm_1,
        reentrant: None,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_halt_vm_1"),
    }
}

/// Keeps the `'__dreamvm_host'` registrations linked into every VM that uses this crate.
pub(crate) fn native_child_bif_link_anchor() -> usize {
    #[allow(unused_mut)]
    let mut total = core::hint::black_box([
        cbif_start_native_child_6 as *const (),
        cbif_halt_vm_1 as *const (),
    ])
    .len()
        + crate::blocking_pool_info::link_anchor()
        + crate::code_info::link_anchor()
        + crate::snapshot_bifs::link_anchor();
    #[cfg(feature = "grains")]
    {
        total += crate::grain_beam::link_anchor();
    }
    total
}

#[cfg(all(test, feature = "beam-core"))]
mod tests {
    use super::*;

    fn no_children(
        _: &str,
        _: &Arc<AtomTable>,
        _: &Arc<PidSlotDirectory>,
    ) -> Option<Box<dyn ServiceHomeObj>> {
        None
    }

    fn attach_to(owner: &CoreVm) -> Result<NativeChildAttachment, CoreBootError> {
        let inner = &owner.node().inner;
        NativeChildAttachment::attach(
            AttachedVm {
                node_name: inner.node_atom.as_str().to_owned(),
                creation: inner.creation(),
                dir: Arc::clone(&inner.dir),
                atoms: Arc::clone(&inner.atoms),
                nodes: Arc::clone(&inner.nodes),
                resources: (*inner.resources).clone(),
                code_server_view: None,
            },
            VmNativeChildren {
                types: &[],
                start: no_children,
            },
        )
    }

    /// A VM has one native child host: a second attachment is refused with a
    /// typed error rather than replacing the first, which would leave the first
    /// owner's VM without the registration it still holds.
    #[test]
    fn second_attachment_leaves_the_live_host_registered() {
        let owner = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let first = attach_to(&owner).unwrap();
        let atoms = Arc::clone(&owner.node().inner.atoms);

        assert!(
            matches!(
                attach_to(&owner),
                Err(CoreBootError::NativeChildHostAlreadyAttached)
            ),
            "a live host must not be replaced"
        );

        let served = NativeChildHost::for_vm(&atoms).expect("the first host stays registered");
        assert!(Arc::ptr_eq(&served, &first.host));
        drop(served);
        drop(first);
        assert!(
            NativeChildHost::for_vm(&atoms).is_none(),
            "dropping the attachment retires its registration"
        );
        let _ = owner.stop();
    }
}
