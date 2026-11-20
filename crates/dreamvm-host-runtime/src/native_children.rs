//! `dreamvm:spawn_native/2,3`: BEAM code starts Rust children by type atom.
//!
//! `dreamvm_native::register_service!` links a [`CompiledNativeChildRegistration`]
//! into the executable. A VM runtime can also provide its own Rust children
//! through [`VmNativeChildren`], such as the command-line engine's native
//! `os_mon` workers. Every VM that runs BEAM code registers one
//! [`NativeChildHost`], keyed by its atom table, so the BIF reaches the `Node`
//! of the VM that is executing it.
//!
//! The call links the child to the caller and returns once the child is
//! initialized:
//!
//! - `{ok, Pid}` on success;
//! - `{error, {already_started, Pid}}` when `Name` is registered;
//! - `{error, badarg}` when the registration rejects the arguments;
//! - `{error, {rust_panic, Message}}` when the registration panics;
//! - `{error, Reason}` for other initialization or admission failures;
//! - `{error, notsup}` on a VM without a native child host.
//!
//! An unknown type raises `error:{unknown_native_type, Type, KnownTypes}`.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, LazyLock, PoisonError, RwLock, Weak};

use dreamvm_core_actor::{
    PendingSpawn, PidSlotDirectory, ServiceHomeObj, SignalEnvelope, SpawnMemOpts, SpawnTarget,
};
use dreamvm_core_bif::compat_v1_shim::{ExcClass, raise_cold_raw};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BifErr, BifRet, BifVal};
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_word::{ATOM_ERROR, ATOM_OK, AtomTable, NodeIdentityTable, RawWord};
use dreamvm_nif::core_codec::{BeamDecode, CoreDecodeError, TurnByteScratch, TurnDecoder};
use dreamvm_resources::native_panic::{CaughtDispatch, truncate_panic_message};
use erly_symbols::Atom;

use crate::core_host::{AttachedVm, CoreBootError, CoreVm, CoreVmConfig};
use crate::sdk::{Node, ServiceSpec, SpawnError};

/// Function pointer signature decoding initialization terms for [`CompiledNativeChildRegistration`].
pub type PrepareRegisteredServiceFn = fn(
    &DetachedTermSlab,
    &AtomTable,
    &SharedColdResourceTable,
    &NodeIdentityTable,
    &Atom,
    u32,
) -> Result<ServiceSpec, CoreDecodeError>;

/// Link-time registration entry created by `dreamvm_native::register_service!`.
pub struct CompiledNativeChildRegistration {
    /// Exact type atom name passed to `dreamvm:spawn_native/2,3`.
    pub name: &'static str,
    /// Decodes the init term and builds a [`ServiceSpec`].
    pub prepare: PrepareRegisteredServiceFn,
}

inventory::collect!(CompiledNativeChildRegistration);

/// Helper invoked by `dreamvm_native::register_service!` to decode initialization
/// arguments through [`BeamDecode`] and produce a [`ServiceSpec`].
///
/// # Errors
///
/// Returns [`CoreDecodeError`] if the argument term does not match `Init`.
pub fn prepare_registered_service<Init, F>(
    slab: &DetachedTermSlab,
    atoms: &AtomTable,
    resources: &SharedColdResourceTable,
    nodes: &NodeIdentityTable,
    local_node: &Atom,
    creation: u32,
    constructor: F,
) -> Result<ServiceSpec, CoreDecodeError>
where
    Init: for<'a> BeamDecode<'a>,
    F: Fn(&Init) -> ServiceSpec,
{
    let scratch = TurnByteScratch::new();
    let init_val = slab.with_turn_read(&[], |read, root| {
        let dec = TurnDecoder::new(read, atoms, &scratch)
            .with_local_node(local_node, creation)
            .with_shared_cold_table(resources)
            .with_node_table(nodes);
        Init::decode_beam(&dec, root)
    })?;
    Ok(constructor(&init_val))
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

/// Builds the service home for a VM-provided type, or `None` for another type.
pub type VmNativeChildStart = fn(&str, &Arc<AtomTable>) -> Option<Box<dyn ServiceHomeObj>>;

/// Rust children that a VM runtime itself provides to `dreamvm:spawn_native/2,3`.
#[derive(Clone, Copy)]
pub struct VmNativeChildren {
    /// Type atom names this runtime provides.
    pub types: &'static [&'static str],
    /// Builds the service home for one of `types`.
    pub start: VmNativeChildStart,
}

/// The `Node` that `dreamvm:spawn_native/2,3` starts children on for one VM.
pub(crate) struct NativeChildHost {
    key: usize,
    node: Node,
    vm_children: Option<VmNativeChildren>,
}

static HOSTS: LazyLock<RwLock<HashMap<usize, Weak<NativeChildHost>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn host_key(atoms: &AtomTable) -> usize {
    core::ptr::from_ref(atoms) as usize
}

impl NativeChildHost {
    /// Makes `node` the target of `dreamvm:spawn_native/2,3` calls on its VM.
    ///
    /// # Panics
    ///
    /// Panics when a linked registration claims one of `vm_children`'s types:
    /// which child BEAM code starts under that atom would otherwise be ambiguous.
    pub(crate) fn register(node: Node, vm_children: Option<VmNativeChildren>) -> Arc<Self> {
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
        });
        HOSTS
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, Arc::downgrade(&host));
        host
    }

    fn for_vm(atoms: &AtomTable) -> Option<Arc<Self>> {
        HOSTS
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&host_key(atoms))
            .and_then(Weak::upgrade)
    }

    fn known_types(&self) -> Vec<&'static str> {
        let mut known: Vec<&'static str> = registrations().keys().copied().collect();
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
/// gives that VM's `dreamvm:spawn_native/2,3` calls the services linked in
/// through `dreamvm_native::register_service!` plus the engine's own
/// `vm_children`. Keep the attachment alive for as long as the VM runs BEAM
/// code; dropping it stops the attached Rust host.
pub struct NativeChildAttachment {
    _host: Arc<NativeChildHost>,
    _vm: CoreVm,
}

impl NativeChildAttachment {
    /// Attaches a native child host to `vm`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreBootError::InvalidNodeName`] if `vm.node_name` is not a valid node name.
    pub fn attach(vm: AttachedVm, vm_children: VmNativeChildren) -> Result<Self, CoreBootError> {
        let attached = CoreVm::attach(vm)?;
        let config = CoreVmConfig::new();
        let node = Node::from_core(
            attached.node().clone(),
            config.max_threads_limit(),
            config.drain_timeout_limit(),
        );
        Ok(Self {
            _host: NativeChildHost::register(node, Some(vm_children)),
            _vm: attached,
        })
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
    let reason = env.ctx.brand_raw(RawWord::atom(env.atoms.intern(reason)));
    error_tuple(env, reason)
}

fn already_started<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, owner: RawWord) -> BifRet<'call> {
    let tag = env
        .ctx
        .brand_raw(RawWord::atom(env.atoms.intern("already_started")));
    let owner = env.ctx.brand_raw(owner);
    let reason = env.ctx.tuple2(tag, owner);
    error_tuple(env, reason)
}

fn rust_panic<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    incident: &(dyn std::any::Any + Send),
) -> BifRet<'call> {
    let message = incident
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| incident.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload");
    let tag = env
        .ctx
        .brand_raw(RawWord::atom(env.atoms.intern("rust_panic")));
    let message = env.ctx.binary(truncate_panic_message(message).as_bytes());
    let reason = env.ctx.tuple2(tag, message);
    error_tuple(env, reason)
}

fn unknown_native_type<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    type_raw: RawWord,
    host: &NativeChildHost,
) -> BifRet<'call> {
    let mut known = env.ctx.brand_raw(RawWord::nil());
    for name in host.known_types().into_iter().rev() {
        let name = env.ctx.brand_raw(RawWord::atom(env.atoms.intern(name)));
        known = env.ctx.cons(name, known);
    }
    let tag = env
        .ctx
        .brand_raw(RawWord::atom(env.atoms.intern("unknown_native_type")));
    let ty = env.ctx.brand_raw(type_raw);
    let reason = env.ctx.tuple(&[tag, ty, known]);
    raise_cold_raw(ExcClass::Error, reason.raw())
}

/// Links `child` back to the BEAM caller; the child side links through its spawn request.
fn link_caller(dir: &PidSlotDirectory, caller: Option<RawWord>, child: RawWord) {
    if let Some(caller) = caller {
        let _ = dir.send_signal(caller, SignalEnvelope::Link { from: child });
    }
}

fn spawn_native<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    type_raw: RawWord,
    args_raw: RawWord,
    name_raw: RawWord,
) -> BifRet<'call> {
    let (Some(type_atom), Some(name_atom)) = (type_raw.as_atom(), name_raw.as_atom()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (Some(type_name), Some(name)) =
        (env.atoms.resolve(type_atom), env.atoms.resolve(name_atom))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(host) = NativeChildHost::for_vm(env.atoms) else {
        return error_atom(env, "notsup");
    };
    let inner = &host.node.core().inner;
    if let Some(owner) = inner.dir.whereis_name(name_atom) {
        return already_started(env, owner);
    }
    let caller = env.self_pid.as_pid().is_some().then_some(env.self_pid);

    if let Some(home) = host
        .vm_children
        .and_then(|vm_children| (vm_children.start)(&type_name, &inner.atoms))
    {
        let (sched_id, child, slot_idx) = inner.dir.reserve_pid_round_robin();
        if !inner.dir.register_name(name_atom, child) {
            inner.dir.release_pid(child);
            return match inner.dir.whereis_name(name_atom) {
                Some(owner) => already_started(env, owner),
                None => BifRet::err(BifErr::BadArg),
            };
        }
        link_caller(&inner.dir, caller, child);
        inner.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid: child,
            slot_idx,
            target: SpawnTarget::RustService(home),
            initial_link: caller,
            initial_monitor: None,
            young_cap: 256,
            old_cap: 256,
            mem_opts: SpawnMemOpts::default(),
        });
        let child = env.ctx.brand_raw(child);
        return ok_tuple(env, child);
    }

    let Some(registration) = registrations().get(type_name.as_str()) else {
        return unknown_native_type(env, type_raw, &host);
    };
    let Ok(arguments) = DetachedTermSlab::from_heap(&env.ctx.heap, args_raw) else {
        return error_atom(env, "system_limit");
    };
    let prepared = {
        let _caught = CaughtDispatch::new();
        catch_unwind(AssertUnwindSafe(|| {
            (registration.prepare)(
                &arguments,
                &inner.atoms,
                &inner.resources,
                &inner.nodes,
                &inner.node_atom,
                inner.creation,
            )
        }))
    };
    let spec = match prepared {
        Ok(Ok(spec)) => spec,
        Ok(Err(_)) => return error_atom(env, "badarg"),
        Err(incident) => return rust_panic(env, incident.as_ref()),
    };
    let started = {
        let _caught = CaughtDispatch::new();
        catch_unwind(AssertUnwindSafe(|| {
            spec.spawn_with_link(host.node.clone(), Some(name), caller)
        }))
    };
    match started {
        Ok(Ok(handle)) => {
            let child = handle.raw_pid();
            link_caller(&inner.dir, caller, child);
            let child = env.ctx.brand_raw(child);
            ok_tuple(env, child)
        }
        Ok(Err(SpawnError::NameRegistrationFailed(_))) => match inner.dir.whereis_name(name_atom) {
            Some(owner) => already_started(env, owner),
            None => BifRet::err(BifErr::BadArg),
        },
        Ok(Err(SpawnError::VmStopped)) => error_atom(env, "shutdown"),
        Ok(Err(SpawnError::ThreadPoolSaturated { .. })) => error_atom(env, "system_limit"),
        Ok(Err(SpawnError::InitTimedOut)) => error_atom(env, "timeout"),
        Ok(Err(SpawnError::InitFailed(reason))) => {
            let reason = env.ctx.binary(reason.as_bytes());
            error_tuple(env, reason)
        }
        Err(incident) => rust_panic(env, incident.as_ref()),
    }
}

/// The one BEAM name of this BIF; both arities register under it.
const BIF_MODULE: &str = "dreamvm";
const BIF_FUNCTION: &str = "spawn_native";

fn cbif_dreamvm_spawn_native_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [type_v, args_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    spawn_native(env, type_v.raw(), args_v.raw(), type_v.raw())
}

fn cbif_dreamvm_spawn_native_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [type_v, args_v, name_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    spawn_native(env, type_v.raw(), args_v.raw(), name_v.raw())
}

inventory::submit! {
    CoreBifRegistration {
        module: BIF_MODULE,
        function: BIF_FUNCTION,
        arity: 2,
        base_cost: 5,
        capability: None,
        is_public: true,
        wants_process: true,
        func: cbif_dreamvm_spawn_native_2,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_dreamvm_spawn_native_2"),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: BIF_MODULE,
        function: BIF_FUNCTION,
        arity: 3,
        base_cost: 5,
        capability: None,
        is_public: true,
        wants_process: true,
        func: cbif_dreamvm_spawn_native_3,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_dreamvm_spawn_native_3"),
    }
}

/// Keeps the `dreamvm:spawn_native/2,3` registrations linked into every VM that uses this crate.
pub(crate) fn spawn_native_bif_link_anchor() -> usize {
    let fns = [
        cbif_dreamvm_spawn_native_2 as *const (),
        cbif_dreamvm_spawn_native_3 as *const (),
    ];
    core::hint::black_box(fns).len()
}
