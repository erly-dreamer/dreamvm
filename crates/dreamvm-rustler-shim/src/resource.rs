//! Rustler resource values backed by DREAM's immutable native allocations.

use std::ops::Deref;
use std::sync::Arc;

use dreamvm_resources::{
    ErasedNativeResource, LoadedResourceCallCapability, NativeResourceArc,
    current_loaded_resource_call,
};
#[cfg(test)]
use dreamvm_term::MagicPayload;
use dreamvm_term::Term as RawTerm;

use crate::{Decoder, Encoder, Env, Error, LocalPid, Monitor, NifResult, Resource, Term};

thread_local! {
    static RESOURCE_CALLBACK_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn with_resource_callback_context<R>(body: impl FnOnce() -> R) -> R {
    struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            RESOURCE_CALLBACK_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
        }
    }

    RESOURCE_CALLBACK_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
    let guard = Guard;
    let result = body();
    drop(guard);
    result
}

fn in_resource_callback_context() -> bool {
    RESOURCE_CALLBACK_DEPTH.with(|depth| depth.get() != 0)
}

/// A shared Rust resource that can also be owned by BEAM terms.
///
/// `ResourceArc<T>` behaves like an immutable [`std::sync::Arc`]: cloning the handle does
/// not clone `T`, and [`Deref`] lends `&T`. Put a `Mutex`, `RwLock`, or atomic
/// inside `T` when the resource needs mutation.
///
/// Construction is available while a normal or admitted dirty NIF call from
/// the resource's registered module generation is running. A resource
/// destructor or process-down callback may also construct a resource while its
/// retained exact generation remains searchable and the VM is running. ERTS
/// defines no supported resource allocation behavior in its load/upgrade
/// contexts; DREAM vetoes an attempted allocation in its Rustler load callback.
/// On the default legacy backend,
/// encoding may occur from any later loaded-resource call in the same DREAM VM.
/// Decoding is stricter: the current module generation must own the exact
/// registered resource type. Selected resource callbacks do not encode or
/// decode the opaque resource-reference term. They may still construct a
/// registered resource and expose its bytes through
/// [`make_binary`](Self::make_binary).
///
/// After the final Rust or BEAM owner releases the allocation, DREAM queues a
/// custom destructor or non-trivial ordinary Rust `Drop` as scheduler
/// auxiliary work. A custom destructor receives a fresh no-caller [`Env`]
/// immediately before ordinary `Drop`.
///
/// # Panics
///
/// [`new`](Self::new) panics outside a scoped loaded-resource NIF call,
/// destructor, or process-down callback (including during DREAM's Rustler
/// module-load callback), or when `T` was not registered by that exact module
/// generation. Callback-time construction also panics after that callback's
/// generation is unlinked. It panics when the VM is stopping or its finalizer
/// admission/storage bound is exhausted. Encoding panics outside such a scoped
/// call or when the destination belongs to another DREAM VM.
pub struct ResourceArc<T>
where
    T: Resource,
{
    allocation: NativeResourceArc<T>,
}

// Upstream Rustler's raw resource pointer is `RefUnwindSafe`, which lets a
// `ResourceArc` use the ordinary blanket NIF return conversion even when `T`
// contains a mutex or atomics. DREAM's handle is an immutable Arc owner: an
// unwind cannot invalidate the allocation or its exact type lease, and any
// interior-mutability poison semantics remain owned by `T` itself.
impl<T> std::panic::RefUnwindSafe for ResourceArc<T> where T: Resource {}

impl<T> ResourceArc<T>
where
    T: Resource,
{
    /// Store `data` in a new resource allocation owned by the current module
    /// generation.
    ///
    /// Types with a custom destructor or ordinary Rust drop glue reserve one
    /// of this VM's 1,048,576 finalizer permits. Exhaustion or VM shutdown panics,
    /// matching this high-level constructor's existing fail-loud contract.
    ///
    /// # Panics
    ///
    /// Panics when called during DREAM's Rustler module-load callback
    /// (resource allocation is not permitted there); when `T` was not
    /// registered as a resource type by the current module generation; when
    /// minting the magic reference fails; or when the underlying allocation
    /// fails because the VM is stopping or its finalizer admission bound
    /// (1,048,576 permits) is exhausted. See the type-level `# Panics`
    /// section above for the full scoping contract.
    pub fn new(data: T) -> Self {
        if crate::init_resource_allocation::mark_attempt() {
            panic!("rustler::ResourceArc::new is not allowed during a NIF load callback");
        }
        let capability = current_capability("rustler::ResourceArc::new");
        let lease = capability.resources().lease_for::<T>().unwrap_or_else(|| {
            panic!(
                "rustler::ResourceArc::new requires its Rust type to be registered in the current module generation"
            )
        });
        let counter = dreamvm_term::next_ref_counter();
        let words = dreamvm_term::magic_ref_counter_words(counter);
        let reference = capability
            .mint_magic_ref(words)
            .unwrap_or_else(|error| panic!("rustler::ResourceArc allocation failed: {error}"));
        let allocation = if let Some(callback_gate) = capability.callback_allocation_gate() {
            NativeResourceArc::new_from_callback(data, lease, callback_gate, reference)
        } else {
            NativeResourceArc::new(data, lease, reference)
        }
        .unwrap_or_else(|error| panic!("rustler::ResourceArc allocation failed: {error}"));
        Self { allocation }
    }

    /// Expose bytes owned by this resource as a BEAM binary without copying.
    ///
    /// The selector may return a field, an interior range, an empty range, or
    /// static bytes. Its higher-ranked lifetime requires the returned slice to
    /// be borrowed from every possible borrow of `T`, which prevents a closure
    /// from smuggling unrelated captured storage into the binary.
    ///
    /// The returned binary keeps this exact resource allocation alive even
    /// after every Rust handle and resource-reference term is dropped. Checked
    /// sub-binaries through 64 bytes are copied by the VM and therefore stop
    /// owning the resource; larger views keep the same owner. A later
    /// `ResourceArc<T>` or `&T` decoder accepts a retained
    /// resource binary just as it accepts the opaque resource reference.
    ///
    /// Under `term-heap-kernel-migration`, a resource callback records the
    /// selector's exact native-resource binary lease in its immutable semantic
    /// document. It neither copies the bytes nor constructs a raw term. Sending
    /// that binary builds the resource-backed binary under the destination
    /// process owner, while the lease retains the allocation and generation.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # struct Packet { bytes: Vec<u8> }
    /// # impl rustler::Resource for Packet {}
    /// # fn view<'a>(
    /// #     env: rustler::Env<'a>,
    /// #     packet: rustler::ResourceArc<Packet>,
    /// # ) -> rustler::Binary<'a> {
    /// packet.make_binary(env, |packet| &packet.bytes[1..])
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics before invoking `selector` unless `env` belongs to the same VM.
    /// Normal, admitted dirty, and resource-callback calls additionally require
    /// this resource's exact registered type and module generation. A module
    /// load callback may expose an already-owned same-VM resource, but it still
    /// cannot allocate or generally decode resources. A selector panic is
    /// contained by the resource substrate and re-raised once at the NIF
    /// boundary as `nif_panicked`.
    pub fn make_binary<'env, F>(&self, env: Env<'env>, selector: F) -> crate::Binary<'env>
    where
        F: for<'a> FnOnce(&'a T) -> &'a [u8],
    {
        assert!(
            env.scope.is_some(),
            "rustler::ResourceArc::make_binary requires a NIF call environment"
        );
        if let Some(domain) = env.resource_binary_domain {
            assert!(
                self.allocation.belongs_to_domain(domain),
                "rustler::ResourceArc::make_binary cannot expose a resource from another DREAM VM"
            );
        } else {
            let capability = current_capability("rustler::ResourceArc::make_binary");
            let expected = capability.resources().lease_for::<T>().unwrap_or_else(|| {
                panic!(
                    "rustler::ResourceArc::make_binary requires its Rust type to be registered in the current module generation"
                )
            });
            assert!(
                expected.same_type(self.allocation.lease()),
                "rustler::ResourceArc::make_binary requires the resource's exact VM, type, and module generation"
            );
        }

        let term = match env.term_backend {
            crate::CallTermBackend::Legacy => {
                let raw = self
                    .allocation
                    .compat_binary_from_selector(selector)
                    .unwrap_or_else(|_| {
                        std::panic::resume_unwind(Box::new(
                            "rustler::ResourceArc::make_binary selector panicked",
                        ))
                    });
                Term::from_raw(env, raw)
            }
            crate::CallTermBackend::Selected => {
                let lease = self
                    .allocation
                    .compat_binary_lease_from_selector(selector)
                    .unwrap_or_else(|_| {
                        std::panic::resume_unwind(Box::new(
                            "rustler::ResourceArc::make_binary selector panicked",
                        ))
                    });
                Term::from_selected(
                    env,
                    std::sync::Arc::new(crate::SelectedCallTerm::NativeResourceBinary(lease)),
                )
            }
        };
        crate::Binary::from_term(term)
            .expect("a resource-owned byte selector must produce a complete binary")
    }

    fn from_term(term: Term<'_>) -> NifResult<Self> {
        owned_matching_resource::<T>(term)
            .and_then(|allocation| allocation.downcast::<T>().ok())
            .map(|allocation| Self { allocation })
            .ok_or(Error::BadArg)
    }

    fn as_term<'call>(&self, env: Env<'call>) -> Term<'call> {
        let capability = current_capability("rustler::ResourceArc encoding");
        assert!(
            self.allocation
                .lease()
                .belongs_to_domain(capability.resources()),
            "rustler::ResourceArc cannot be encoded into another DREAM VM"
        );
        let resource = self.allocation.erase();
        match env.term_backend {
            crate::CallTermBackend::Legacy => Term::from_raw(
                env,
                RawTerm::magic_reference(
                    self.allocation.reference().clone(),
                    resource.magic_payload(),
                ),
            ),
            crate::CallTermBackend::Selected => Term::from_selected(
                env,
                Arc::new(crate::SelectedCallTerm::MagicReference {
                    identity: self.allocation.reference().clone(),
                    payload: resource.magic_payload(),
                }),
            ),
        }
    }

    /// Monitor one live local process on behalf of this resource.
    ///
    /// Process NIF calls pass `Some(env)`. A destructor/down callback may call
    /// [`Env::monitor`] with its no-caller environment or call this method
    /// directly with `None`; the explicit resource-callback context makes that
    /// `None` valid even though callbacks install the scheduler-thread marker.
    /// Off-scheduler host code also passes `None`. A dead target, foreign-VM
    /// pid, missing `Resource::down` callback, stopping VM, or exhausted monitor
    /// admission returns `None`.
    ///
    /// # Panics
    ///
    /// Panics when `caller_env` is `None` in a scheduler context that is not an
    /// admitted resource callback, or when it is `Some(_)` off a scheduler
    /// thread. A callback `Env` carries no process caller, so it grants no
    /// caller-domain filter; resource, VM, and target identity checks still
    /// apply.
    pub fn monitor(&self, caller_env: Option<Env<'_>>, pid: &LocalPid) -> Option<Monitor> {
        if !T::IMPLEMENTS_DOWN {
            return None;
        }
        if dreamvm_bif_traits::scheduler_thread::is_scheduler_thread() {
            if let Some(env) = caller_env {
                if env.has_process_caller() && !env.pid().belongs_to(&pid.1) {
                    return None;
                }
            } else {
                assert!(
                    in_resource_callback_context(),
                    "rustler::ResourceArc::monitor requires Some(env) in a process NIF call",
                );
            }
        } else {
            assert!(
                caller_env.is_none(),
                "rustler::ResourceArc::monitor requires None off scheduler threads"
            );
        }
        self.allocation
            .monitor_process(&pid.0)
            .map(Monitor::from_native)
    }

    /// Remove one exact monitor created by this resource.
    ///
    /// Returns `true` only once. Tokens from another resource or VM, tokens
    /// already claimed by process exit, and repeated demonitor calls return
    /// `false`. Process NIF calls pass `Some(env)`. A destructor/down callback
    /// may use [`Env::demonitor`] or call this method directly with `None`, and
    /// off-scheduler host code also passes `None`.
    ///
    /// # Panics
    ///
    /// Panics when `caller_env` is `None` in a scheduler context that is not an
    /// admitted resource callback, or when it is `Some(_)` off a scheduler
    /// thread. Same caller-domain contract as [`Self::monitor`].
    pub fn demonitor(&self, caller_env: Option<Env<'_>>, monitor: &Monitor) -> bool {
        if !T::IMPLEMENTS_DOWN {
            return false;
        }
        let caller_domain = if dreamvm_bif_traits::scheduler_thread::is_scheduler_thread() {
            if let Some(env) = caller_env {
                if env.has_process_caller() {
                    Some(env.pid().1)
                } else {
                    None
                }
            } else {
                assert!(
                    in_resource_callback_context(),
                    "rustler::ResourceArc::demonitor requires Some(env) in a process NIF call",
                );
                None
            }
        } else {
            assert!(
                caller_env.is_none(),
                "rustler::ResourceArc::demonitor requires None off scheduler threads"
            );
            None
        };
        self.allocation
            .demonitor_process(monitor.inner, caller_domain.as_ref())
    }
}

impl<T> Deref for ResourceArc<T>
where
    T: Resource,
{
    type Target = T;

    fn deref(&self) -> &T {
        &self.allocation
    }
}

impl<T> Clone for ResourceArc<T>
where
    T: Resource,
{
    fn clone(&self) -> Self {
        Self {
            allocation: self.allocation.clone(),
        }
    }
}

impl<T> From<T> for ResourceArc<T>
where
    T: Resource,
{
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T> Encoder for ResourceArc<T>
where
    T: Resource,
{
    fn encode<'call>(&self, env: Env<'call>) -> Term<'call> {
        self.as_term(env)
    }
}

impl<'call, T> Decoder<'call> for ResourceArc<T>
where
    T: Resource + 'call,
{
    fn decode(term: Term<'call>) -> NifResult<Self> {
        Self::from_term(term)
    }
}

impl<'call, T> Decoder<'call> for &'call T
where
    T: Resource + 'call,
{
    fn decode(term: Term<'call>) -> NifResult<Self> {
        term.try_get_resource::<T>().ok_or(Error::BadArg)
    }
}

pub(crate) fn borrow_resource<'call, T>(term: Term<'call>) -> Option<&'call T>
where
    T: Resource + 'call,
{
    let expected = expected_resource_lease::<T>()?;
    if let Some(allocation) = magic_resource(term) {
        return expected
            .same_type(allocation.lease())
            .then(|| allocation.downcast_ref::<T>().ok())
            .flatten();
    }

    if let Some(document) = term.selected() {
        let crate::SelectedCallTerm::NativeResourceBinary(binary) = document.as_ref() else {
            return None;
        };
        let (lease, value) = ErasedNativeResource::borrow_selected_binary::<T>(binary)?;
        return expected.same_type(lease).then_some(value);
    }
    let lease = ErasedNativeResource::binary_type_lease(term.raw())?;
    if !expected.same_type(lease) {
        return None;
    }
    ErasedNativeResource::binary_downcast_ref::<T>(term.raw())?.ok()
}

fn owned_matching_resource<T>(term: Term<'_>) -> Option<ErasedNativeResource>
where
    T: Resource,
{
    let expected = expected_resource_lease::<T>()?;
    let allocation = magic_resource(term)
        .cloned()
        .or_else(|| match term.selected() {
            Some(document) => match document.as_ref() {
                crate::SelectedCallTerm::NativeResourceBinary(binary) => {
                    ErasedNativeResource::from_selected_binary_lease(binary)
                }
                _ => None,
            },
            None => ErasedNativeResource::from_binary(term.raw()),
        })?;
    expected.same_type(allocation.lease()).then_some(allocation)
}

fn expected_resource_lease<T: Resource>() -> Option<dreamvm_resources::NativeResourceTypeLease> {
    current_loaded_resource_call()?.resources().lease_for::<T>()
}

fn magic_resource(term: Term<'_>) -> Option<&ErasedNativeResource> {
    match term.selected() {
        Some(document) => match document.as_ref() {
            crate::SelectedCallTerm::MagicReference { payload, .. } => {
                payload.downcast_ref::<ErasedNativeResource>()
            }
            _ => None,
        },
        None => term
            .raw()
            .magic_payload()?
            .downcast_ref::<ErasedNativeResource>(),
    }
}

fn current_capability(operation: &str) -> LoadedResourceCallCapability {
    current_loaded_resource_call()
        .unwrap_or_else(|| panic!("{operation} requires a scoped loaded-resource NIF call"))
}

#[cfg(test)]
mod tests {
    use std::any::Any;
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Mutex, Weak};

    use dreamvm_resources::{
        NativeResourceDomain, NativeResourceProcessLiveness, NativeResourceRegistration,
        NativeResourceSet, NativeResourceTransaction, with_loaded_resource_call,
    };

    use super::*;
    use crate::{TermType, TimesliceCapability, with_term_call};

    struct TestTimeslice;

    impl TimesliceCapability for TestTimeslice {
        fn consume_timeslice(&self, _percent: i32) -> bool {
            false
        }
    }

    #[derive(Debug)]
    struct Counter {
        value: AtomicUsize,
    }

    impl Resource for Counter {}

    struct Other;

    impl Resource for Other {}

    struct BinaryResource {
        prefix: [u8; 2],
        bytes: Vec<u8>,
        suffix: [u8; 2],
    }

    impl Resource for BinaryResource {}

    struct BinaryDropProbe {
        bytes: Vec<u8>,
        drops: Arc<AtomicUsize>,
    }

    impl Resource for BinaryDropProbe {}

    impl Drop for BinaryDropProbe {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct DropProbe {
        drops: Arc<AtomicUsize>,
    }

    impl Resource for DropProbe {}

    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct DownProbe {
        calls: Arc<Mutex<Vec<(LocalPid, Monitor)>>>,
        value: AtomicUsize,
        panic: bool,
    }

    impl Resource for DownProbe {
        const IMPLEMENTS_DOWN: bool = true;

        fn down<'a>(&'a self, env: Env<'a>, pid: LocalPid, monitor: Monitor) {
            assert!(dreamvm_bif_traits::scheduler_thread::is_scheduler_thread());
            let _ = env.make_ref();
            assert!(!pid.is_alive(env), "down target must already be dead");
            self.value.fetch_add(1, Ordering::SeqCst);
            self.calls.lock().unwrap().push((pid, monitor));
            assert!(!self.panic, "down callback panic");
        }
    }

    struct MonitorLiveness {
        live: Mutex<HashSet<dreamvm_term::Pid>>,
        domain: Mutex<Option<Weak<NativeResourceDomain>>>,
    }

    impl MonitorLiveness {
        fn new() -> Self {
            Self {
                live: Mutex::new(HashSet::new()),
                domain: Mutex::new(None),
            }
        }

        fn insert(&self, pid: dreamvm_term::Pid) {
            self.live.lock().unwrap().insert(pid);
        }

        fn exit(&self, pid: &dreamvm_term::Pid) {
            if !self.live.lock().unwrap().remove(pid) {
                return;
            }
            let domain = self.domain.lock().unwrap().as_ref().and_then(Weak::upgrade);
            if let Some(domain) = domain {
                domain.process_exited(pid);
            }
        }
    }

    impl dreamvm_resources::NativeResourceProcessLiveness for MonitorLiveness {
        fn is_process_alive(&self, pid: &dreamvm_term::Pid) -> bool {
            self.live.lock().unwrap().contains(pid)
        }

        fn bind_native_resource_domain(&self, domain: Weak<NativeResourceDomain>) {
            *self.domain.lock().unwrap() = Some(domain);
        }
    }

    struct MonitorCallbackEnv {
        atoms: dreamvm_atom_table::AtomTable,
        identity_domain: dreamvm_term::VmIdentityDomain,
        pid_domain: dreamvm_bif_traits::LocalPidDomain,
        node: erly_symbols::Atom,
        liveness: Arc<MonitorLiveness>,
    }

    impl dreamvm_bif_traits::NifResourceCallbackEnv for MonitorCallbackEnv {
        fn make_ref(&mut self) -> dreamvm_term::Ref {
            self.identity_domain
                .mint_ref([91, 0, 0])
                .expect("callback test reference")
        }

        fn decode_nif_external_term_selected(
            &mut self,
            _data: &[u8],
            _safe: bool,
        ) -> Option<(Arc<dreamvm_bif_traits::NifCallTermDocument>, usize)> {
            None
        }

        fn local_node(&self) -> erly_symbols::Atom {
            self.node.clone()
        }

        fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
            self.pid_domain.clone()
        }

        fn resource_identity_domain(&mut self) -> dreamvm_term::VmIdentityDomain {
            self.identity_domain.clone()
        }

        fn intern_atom_utf8(
            &mut self,
            name: &str,
        ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure>
        {
            self.atoms
                .intern(name)
                .map(|atom| atom.atom().clone())
                .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
        }

        fn intern_atom_latin1(
            &mut self,
            bytes: &[u8],
        ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure>
        {
            self.atoms
                .intern_latin1(bytes)
                .map(|atom| atom.atom().clone())
                .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
        }

        fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
            self.atoms
                .existing_latin1(bytes)
                .map(|atom| atom.atom().clone())
        }

        fn canonical_local_pid(&mut self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
            self.pid_domain.contains(pid).then(|| pid.clone())
        }

        fn is_process_alive(&mut self, pid: &dreamvm_term::Pid) -> bool {
            self.liveness.is_process_alive(pid)
        }

        fn whereis(&mut self, _name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
            None
        }

        fn nif_send_selected(
            &mut self,
            _target: &dreamvm_term::Pid,
            _msg: Arc<dreamvm_bif_traits::NifCallTermDocument>,
        ) -> bool {
            false
        }
    }

    struct MonitorHarness {
        domain: Arc<NativeResourceDomain>,
        _scheduler: dreamvm_resources::NativeResourceSchedulerLease,
        liveness: Arc<MonitorLiveness>,
        identity_domain: dreamvm_term::VmIdentityDomain,
        pid_domain: dreamvm_bif_traits::LocalPidDomain,
        node: erly_symbols::Atom,
        set: Arc<NativeResourceSet>,
        call: LoadedResourceCallCapability,
    }

    impl MonitorHarness {
        fn new(module: &'static str) -> Self {
            Self::new_in_identity(module, dreamvm_term::VmIdentityDomain::new())
        }

        fn new_in_identity(
            module: &'static str,
            identity_domain: dreamvm_term::VmIdentityDomain,
        ) -> Self {
            let pid_domain =
                dreamvm_bif_traits::LocalPidDomain::from_vm_domain(identity_domain.clone());
            let domain = Arc::new(NativeResourceDomain::new());
            let liveness = Arc::new(MonitorLiveness::new());
            let node = identity_domain.wire_identity().atom().clone();
            domain.bind_process_liveness(pid_domain.clone(), Arc::clone(&liveness));
            let scheduler = domain.attach_scheduler(true, Arc::new(tokio::sync::Notify::new()));
            let mut transaction = NativeResourceTransaction::new(module, "resource-tests");
            transaction
                .register(
                    crate::__private::resource_registration::<DownProbe>().with_name("down-probe"),
                )
                .unwrap();
            let set = Arc::new(
                transaction
                    .finish()
                    .bind_to_domain(Arc::clone(&domain), module),
            );
            set.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
                .unwrap();
            let call = LoadedResourceCallCapability::new(
                module,
                Arc::clone(&set),
                identity_domain.clone(),
            );
            Self {
                domain,
                _scheduler: scheduler,
                liveness,
                identity_domain,
                pid_domain,
                node,
                set,
                call,
            }
        }

        fn pid(&self, id: u32) -> LocalPid {
            LocalPid::bound(
                self.identity_domain
                    .mint_pid(id, 0)
                    .expect("resource monitor target id is in range"),
                self.pid_domain.clone(),
            )
        }

        fn spawn(&self, pid: &LocalPid) {
            self.liveness.insert(pid.0.clone());
        }

        fn resource(
            &self,
            calls: Arc<Mutex<Vec<(LocalPid, Monitor)>>>,
            panic: bool,
        ) -> ResourceArc<DownProbe> {
            with_loaded_resource_call(Some(self.call.clone()), || {
                ResourceArc::new(DownProbe {
                    calls,
                    value: AtomicUsize::new(0),
                    panic,
                })
            })
        }

        fn drain(&self) -> usize {
            self.domain.drain_finalizers(
                &mut MonitorCallbackEnv {
                    atoms: dreamvm_atom_table::AtomTable::new(64),
                    identity_domain: self.identity_domain.clone(),
                    pid_domain: self.pid_domain.clone(),
                    node: self.node.clone(),
                    liveness: Arc::clone(&self.liveness),
                },
                64,
            )
        }
    }

    fn bound_set<T: Resource>(
        domain: &Arc<NativeResourceDomain>,
        module: &'static str,
        name: &'static str,
    ) -> Arc<NativeResourceSet> {
        let mut transaction = NativeResourceTransaction::new(module, "resource-tests");
        transaction
            .register(NativeResourceRegistration::new::<T>().with_name(name))
            .unwrap();
        Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(domain), module),
        )
    }

    fn bound_pair(
        domain: &Arc<NativeResourceDomain>,
        module: &'static str,
    ) -> Arc<NativeResourceSet> {
        let mut transaction = NativeResourceTransaction::new(module, "resource-tests");
        transaction
            .register(NativeResourceRegistration::new::<Counter>().with_name("counter"))
            .unwrap();
        transaction
            .register(NativeResourceRegistration::new::<Other>().with_name("other"))
            .unwrap();
        Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(domain), module),
        )
    }

    fn capability(
        module: &'static str,
        resources: Arc<NativeResourceSet>,
    ) -> LoadedResourceCallCapability {
        capability_in_identity(module, resources, dreamvm_term::VmIdentityDomain::new())
    }

    fn capability_in_identity(
        module: &'static str,
        resources: Arc<NativeResourceSet>,
        identity_domain: dreamvm_term::VmIdentityDomain,
    ) -> LoadedResourceCallCapability {
        LoadedResourceCallCapability::new(module, resources, identity_domain)
    }

    fn encode<T: Resource>(
        capability: &LoadedResourceCallCapability,
        resource: &ResourceArc<T>,
    ) -> RawTerm {
        with_loaded_resource_call(Some(capability.clone()), || {
            with_term_call(&TestTimeslice, |env| resource.encode(env))
        })
    }

    fn encode_selected<T: Resource>(
        capability: &LoadedResourceCallCapability,
        resource: &ResourceArc<T>,
        body: impl for<'call> FnOnce(crate::Env<'call>) -> Term<'call>,
    ) -> Arc<crate::SelectedCallTerm> {
        with_loaded_resource_call(Some(capability.clone()), || {
            let timeslice = &TestTimeslice as &dyn TimesliceCapability;
            let outcome = crate::call_arena::with_call_scope_and::<_, crate::CallTerm, _>(
                timeslice,
                |timeslice, scope, completion| {
                    let env = crate::Env {
                        timeslice,
                        registration: None,
                        reference: None,
                        vm: None,
                        process: None,
                        send: None,
                        resource_binary_domain: None,
                        scope: Some(scope),
                        term_backend: crate::CallTermBackend::Selected,
                        process_caller: false,
                        call_id: std::marker::PhantomData,
                    };
                    let term = body(env);
                    assert_eq!(
                        term.try_get_resource::<T>().map(std::ptr::from_ref),
                        Some(std::ptr::from_ref(&**resource)),
                    );
                    let decoded = ResourceArc::<T>::decode(term).expect("same resource type");
                    assert!(decoded.allocation.same_allocation(&resource.allocation));
                    completion
                        .promote(term.root)
                        .expect("one selected return root");
                },
            );
            match outcome.promoted.expect("selected resource return") {
                crate::CallTerm::Selected(document) => document,
                crate::CallTerm::Legacy(_) => panic!("resource encoded through old term owner"),
            }
        })
    }

    fn make_binary<T: Resource, F>(
        capability: &LoadedResourceCallCapability,
        resource: &ResourceArc<T>,
        selector: F,
    ) -> RawTerm
    where
        F: for<'a> FnOnce(&'a T) -> &'a [u8],
    {
        with_loaded_resource_call(Some(capability.clone()), || {
            with_term_call(&TestTimeslice, |env| {
                resource.make_binary(env, selector).into()
            })
        })
    }

    fn inspect(
        capability: &LoadedResourceCallCapability,
        raw: RawTerm,
        body: impl for<'call> FnOnce(Term<'call>),
    ) {
        with_loaded_resource_call(Some(capability.clone()), || inspect_current(raw, body));
    }

    fn inspect_current(raw: RawTerm, body: impl for<'call> FnOnce(Term<'call>)) {
        with_term_call(&TestTimeslice, |env| {
            let term = Term::from_raw(env, raw);
            body(term);
            term
        });
    }

    #[test]
    fn new_from_clone_and_deref_share_one_allocation() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_mod",
            bound_set::<Counter>(&domain, "resource_mod", "counter"),
        );

        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::from(Counter {
                value: AtomicUsize::new(7),
            })
        });
        let cloned = resource.clone();

        assert_eq!(resource.value.load(Ordering::SeqCst), 7);
        assert!(resource.allocation.same_allocation(&cloned.allocation));
        assert_eq!(
            resource.allocation.reference(),
            cloned.allocation.reference()
        );
    }

    #[test]
    fn resource_terms_keep_stable_reference_identity_and_safe_classification() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_mod",
            bound_set::<Counter>(&domain, "resource_mod", "counter"),
        );
        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(Counter {
                value: AtomicUsize::new(11),
            })
        });
        let distinct = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(Counter {
                value: AtomicUsize::new(11),
            })
        });
        let resource_ids = resource.allocation.reference().ids();
        assert_eq!(resource_ids.len(), 3);
        assert_ne!(
            resource_ids[1] & (1 << 17),
            0,
            "Rustler resources use OTP's magic-reference marker"
        );

        let first = encode(&call, &resource);
        let second = encode(&call, &resource.clone());
        let distinct_term = encode(&call, &distinct);
        assert_eq!(first, second);
        assert_ne!(first, distinct_term);
        let mut first_hash = DefaultHasher::new();
        first.hash(&mut first_hash);
        let mut second_hash = DefaultHasher::new();
        second.hash(&mut second_hash);
        assert_eq!(first_hash.finish(), second_hash.finish());
        let mut keys = std::collections::HashMap::new();
        keys.insert(first.clone(), "shared");
        assert_eq!(keys.get(&second), Some(&"shared"));
        assert!(!keys.contains_key(&distinct_term));

        inspect(&call, first, |term| {
            assert!(term.is_ref());
            assert_eq!(term.get_type(), TermType::Ref);
            assert_eq!(
                term.try_get_resource::<Counter>()
                    .unwrap()
                    .value
                    .load(Ordering::SeqCst),
                11
            );
        });
    }

    #[test]
    fn selected_resource_term_retains_exact_allocation_and_reference_identity() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_mod",
            bound_set::<Counter>(&domain, "resource_mod", "counter"),
        );
        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(Counter {
                value: AtomicUsize::new(17),
            })
        });
        let document = encode_selected(&call, &resource, |env| resource.as_term(env));
        assert_eq!(document.reference(), Some(resource.allocation.reference()));
        let crate::SelectedCallTerm::MagicReference { payload, .. } = document.as_ref() else {
            panic!("selected resource term must retain one magic payload")
        };
        let retained = payload
            .downcast_ref::<ErasedNativeResource>()
            .expect("selected payload retains the allocation");
        assert!(retained.same_allocation(&resource.allocation.erase()));
    }

    #[test]
    fn selected_resource_binary_decodes_through_its_retained_allocation() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_mod",
            bound_set::<BinaryResource>(&domain, "resource_mod", "binary_resource"),
        );
        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(BinaryResource {
                prefix: [1, 2],
                bytes: vec![3, 4, 5],
                suffix: [6, 7],
            })
        });
        let document = encode_selected(&call, &resource, |env| {
            resource.make_binary(env, |value| &value.bytes).into()
        });
        let crate::SelectedCallTerm::NativeResourceBinary(binary) = document.as_ref() else {
            panic!("selected resource binary must keep its native allocation")
        };
        assert_eq!(binary.as_slice(), [3, 4, 5]);
        let retained = ErasedNativeResource::from_selected_binary_lease(binary)
            .expect("selected binary has the registered allocation manifest");
        assert!(retained.same_allocation(&resource.allocation.erase()));
    }

    #[test]
    fn direct_etf_round_trip_recovers_only_a_live_same_vm_resource() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_mod",
            bound_set::<Counter>(&domain, "resource_mod", "counter"),
        );
        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(Counter {
                value: AtomicUsize::new(17),
            })
        });
        let raw = encode(&call, &resource);
        let local_bytes = dreamvm_etf::term_to_binary_local_in_domain(
            &raw,
            dreamvm_etf::MinorVersion::default(),
            call.identity_domain(),
        )
        .unwrap();
        let recovered_local =
            dreamvm_etf::binary_to_term_in_domain(&local_bytes, call.identity_domain(), None)
                .unwrap();
        assert!(
            recovered_local.magic_payload().is_some(),
            "LOCAL_EXT NIL-node references use the same weak recovery hook"
        );
        let bytes = dreamvm_etf::term_to_binary(&raw).unwrap();
        drop(raw);

        let recovered =
            dreamvm_etf::binary_to_term_in_domain(&bytes, call.identity_domain(), None).unwrap();
        let recovered_resource = RefCell::new(None);
        inspect(&call, recovered.clone(), |term| {
            recovered_resource.replace(Some(ResourceArc::<Counter>::decode(term).unwrap()));
        });
        let recovered_resource = recovered_resource.into_inner().unwrap();
        assert!(
            resource
                .allocation
                .same_allocation(&recovered_resource.allocation)
        );
        assert_eq!(recovered_resource.value.load(Ordering::SeqCst), 17);

        let foreign_identity = dreamvm_term::VmIdentityDomain::new();
        let foreign =
            dreamvm_etf::binary_to_term_in_domain(&bytes, &foreign_identity, None).unwrap();
        assert!(
            foreign.magic_payload().is_none(),
            "an independently constructed VM cannot recover the allocation"
        );

        drop(recovered_resource);
        drop(recovered);
        drop(recovered_local);
        drop(resource);

        let expired =
            dreamvm_etf::binary_to_term_in_domain(&bytes, call.identity_domain(), None).unwrap();
        assert!(
            expired.magic_payload().is_none(),
            "ETF bytes retain identity but must not retain or resurrect the allocation"
        );

        let unsaved = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(Counter {
                value: AtomicUsize::new(23),
            })
        });
        let unsaved_raw = encode(&call, &unsaved);
        let plain_identity = RawTerm::reference(unsaved.allocation.reference().clone());
        let unsaved_bytes = dreamvm_etf::term_to_binary(&plain_identity).unwrap();
        let unsaved_local_bytes = dreamvm_etf::term_to_binary_local_in_domain(
            &plain_identity,
            dreamvm_etf::MinorVersion::default(),
            call.identity_domain(),
        )
        .unwrap();
        let measured =
            dreamvm_etf::external_size_opts(&unsaved_raw, dreamvm_etf::MinorVersion::default())
                .unwrap();
        assert_eq!(measured, unsaved_bytes.len());
        let measured_local = dreamvm_etf::external_size_local_in_domain(
            &unsaved_raw,
            dreamvm_etf::MinorVersion::default(),
            call.identity_domain(),
        )
        .unwrap();
        assert_eq!(measured_local, unsaved_local_bytes.len());
        drop(unsaved_raw);
        drop(unsaved);
        let after_sizing =
            dreamvm_etf::binary_to_term_in_domain(&unsaved_bytes, call.identity_domain(), None)
                .unwrap();
        assert!(
            after_sizing.magic_payload().is_none(),
            "external_size must not publish a recovery association"
        );
        let after_local_sizing = dreamvm_etf::binary_to_term_in_domain(
            &unsaved_local_bytes,
            call.identity_domain(),
            None,
        )
        .unwrap();
        assert!(
            after_local_sizing.magic_payload().is_none(),
            "local external_size must not publish a recovery association"
        );
    }

    #[test]
    fn owned_and_borrowed_decoders_enforce_the_exact_registered_type() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability("resource_mod", bound_pair(&domain, "resource_mod"));
        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(Counter {
                value: AtomicUsize::new(3),
            })
        });
        let raw = encode(&call, &resource);
        let decoded = RefCell::new(None);

        inspect(&call, raw, |term| {
            let borrowed = <&Counter>::decode(term).unwrap();
            borrowed.value.fetch_add(4, Ordering::SeqCst);
            assert!(term.try_get_resource::<Other>().is_none());
            assert!(matches!(
                ResourceArc::<Other>::decode(term),
                Err(Error::BadArg)
            ));
            decoded.replace(Some(ResourceArc::<Counter>::decode(term).unwrap()));
        });

        let decoded = decoded.into_inner().unwrap();
        assert_eq!(decoded.value.load(Ordering::SeqCst), 7);
        assert!(resource.allocation.same_allocation(&decoded.allocation));
    }

    #[test]
    fn decoding_rejects_ordinary_magic_and_legacy_resource_terms() {
        struct Unrelated;

        struct Legacy {
            closed: AtomicBool,
        }

        impl dreamvm_term::ErasedResource for Legacy {
            fn is_closed(&self) -> bool {
                self.closed.load(Ordering::Relaxed)
            }

            fn force_close(&self) {
                self.closed.store(true, Ordering::Relaxed);
            }

            fn as_any(&self) -> &dyn Any {
                self
            }
        }

        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_mod",
            bound_set::<Counter>(&domain, "resource_mod", "counter"),
        );
        let node = erly_symbols::Atom::known("resource-tests@localhost");
        let reference = dreamvm_term::Ref::external(
            erly_symbols::Ref::new(node.clone(), 0, &[1, 2, 3]).unwrap(),
        );
        let ordinary = RawTerm::reference(reference.clone());
        let unrelated = RawTerm::magic_reference(reference, MagicPayload::new(Arc::new(Unrelated)));
        let legacy = RawTerm::resource(dreamvm_term::ResourceRef::from_erased(
            Arc::new(Legacy {
                closed: AtomicBool::new(false),
            }),
            "legacy",
        ));

        for raw in [ordinary, unrelated] {
            inspect(&call, raw, |term| {
                assert!(term.try_get_resource::<Counter>().is_none());
                assert!(matches!(
                    ResourceArc::<Counter>::decode(term),
                    Err(Error::BadArg)
                ));
            });
        }

        inspect(&call, legacy, |term| {
            assert!(term.is_ref());
            assert_eq!(term.get_type(), TermType::Ref);
            assert!(term.try_get_resource::<Counter>().is_none());
            assert!(matches!(
                ResourceArc::<Counter>::decode(term),
                Err(Error::BadArg)
            ));
        });
    }

    #[test]
    fn generation_and_vm_rules_match_allocation_encode_and_decode_contracts() {
        let first_domain = Arc::new(NativeResourceDomain::new());
        let second_domain = Arc::new(NativeResourceDomain::new());
        let old = capability(
            "resource_mod",
            bound_set::<Counter>(&first_domain, "resource_mod", "counter"),
        );
        let replacement = capability(
            "resource_mod",
            bound_set::<Counter>(&first_domain, "resource_mod", "counter"),
        );
        let foreign = capability(
            "resource_mod",
            bound_set::<Counter>(&second_domain, "resource_mod", "counter"),
        );
        let resource = with_loaded_resource_call(Some(old.clone()), || {
            ResourceArc::new(Counter {
                value: AtomicUsize::new(5),
            })
        });
        let raw = encode(&old, &resource);

        inspect(&old, raw.clone(), |term| {
            assert!(ResourceArc::<Counter>::decode(term).is_ok());
        });
        let reencoded = encode(&replacement, &resource);
        inspect(&replacement, reencoded, |term| {
            assert!(ResourceArc::<Counter>::decode(term).is_err());
        });
        inspect(&foreign, raw, |term| {
            assert!(ResourceArc::<Counter>::decode(term).is_err());
        });
        let foreign_encode =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| encode(&foreign, &resource)));
        assert!(foreign_encode.is_err());
    }

    #[test]
    fn colliding_reference_coordinates_do_not_cross_vm_resource_authority() {
        let first_native_domain = Arc::new(NativeResourceDomain::new());
        let second_native_domain = Arc::new(NativeResourceDomain::new());
        let first_identity_domain = dreamvm_term::VmIdentityDomain::new();
        let second_identity_domain = dreamvm_term::VmIdentityDomain::new();
        let first = capability_in_identity(
            "resource_collision_mod",
            bound_set::<Counter>(&first_native_domain, "resource_collision_mod", "counter"),
            first_identity_domain,
        );
        let second = capability_in_identity(
            "resource_collision_mod",
            bound_set::<Counter>(&second_native_domain, "resource_collision_mod", "counter"),
            second_identity_domain,
        );
        let words = dreamvm_term::magic_ref_counter_words(17);
        let first_resource = ResourceArc {
            allocation: NativeResourceArc::new(
                Counter {
                    value: AtomicUsize::new(1),
                },
                first.resources().lease_for::<Counter>().unwrap(),
                first.mint_magic_ref(words).unwrap(),
            )
            .unwrap(),
        };
        let second_resource = ResourceArc {
            allocation: NativeResourceArc::new(
                Counter {
                    value: AtomicUsize::new(2),
                },
                second.resources().lease_for::<Counter>().unwrap(),
                second.mint_magic_ref(words).unwrap(),
            )
            .unwrap(),
        };
        let first_raw = encode(&first, &first_resource);
        let second_raw = encode(&second, &second_resource);

        assert_eq!(first_raw, second_raw);
        inspect(&first, first_raw.clone(), |term| {
            assert_eq!(
                ResourceArc::<Counter>::decode(term)
                    .unwrap()
                    .value
                    .load(Ordering::SeqCst),
                1
            );
        });
        inspect(&second, second_raw, |term| {
            assert_eq!(
                ResourceArc::<Counter>::decode(term)
                    .unwrap()
                    .value
                    .load(Ordering::SeqCst),
                2
            );
        });
        inspect(&second, first_raw, |term| {
            assert!(matches!(
                ResourceArc::<Counter>::decode(term),
                Err(Error::BadArg)
            ));
        });
    }

    #[test]
    fn make_binary_supports_selected_windows_and_byte_semantics() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_binary_mod",
            bound_set::<BinaryResource>(&domain, "resource_binary_mod", "bytes"),
        );
        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(BinaryResource {
                prefix: [1, 2],
                bytes: vec![10, 20, 30, 40, 50],
                suffix: [8, 9],
            })
        });

        let field = make_binary(&call, &resource, |value| &value.prefix);
        let interior = make_binary(&call, &resource, |value| &value.bytes[1..4]);
        let static_bytes = make_binary(&call, &resource, |_| b"static");
        let empty = make_binary(&call, &resource, |value| &value.suffix[..0]);

        for (term, expected, retained) in [
            (&field, &[1, 2][..], 2),
            (&interior, &[20, 30, 40][..], 3),
            (&static_bytes, &b"static"[..], 6),
            (&empty, &[][..], 0),
        ] {
            assert_eq!(term.as_binary(), Some(expected));
            assert_eq!(term.binary_referenced_byte_size(), Some(retained));
            inspect(&call, term.clone(), |term| {
                let decoded = ResourceArc::<BinaryResource>::decode(term).unwrap();
                assert!(resource.allocation.same_allocation(&decoded.allocation));
                assert!(term.try_get_resource::<BinaryResource>().is_some());
            });

            let ordinary = RawTerm::binary(expected.to_vec());
            assert_eq!(term, &ordinary);
            assert_eq!(term.cmp(&ordinary), std::cmp::Ordering::Equal);
            let hash = |value: &RawTerm| {
                let mut hasher = DefaultHasher::new();
                value.hash(&mut hasher);
                hasher.finish()
            };
            assert_eq!(hash(term), hash(&ordinary));
        }
    }

    #[test]
    fn derived_resource_binaries_follow_the_512_bit_owner_threshold() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_binary_threshold",
            bound_set::<BinaryResource>(&domain, "resource_binary_threshold", "bytes"),
        );
        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(BinaryResource {
                prefix: [0; 2],
                bytes: (0..=255).cycle().take(1_024).collect(),
                suffix: [0; 2],
            })
        });
        let source = make_binary(&call, &resource, |value| value.bytes.as_slice());
        let bytes64 = source.binary_subrange(9, 64).unwrap();
        let bytes65 = source.binary_subrange(9, 65).unwrap();
        let bits512 = source.bitstring_subrange(5, 512).unwrap();
        let bits513 = source.bitstring_subrange(5, 513).unwrap();
        let nested_large = bytes65.binary_subrange(0, 65).unwrap();
        let nested_small = bytes65.binary_subrange(0, 64).unwrap();

        for copied in [bytes64, bits512, nested_small] {
            inspect(&call, copied, |term| {
                assert!(term.try_get_resource::<BinaryResource>().is_none());
                assert!(matches!(
                    ResourceArc::<BinaryResource>::decode(term),
                    Err(Error::BadArg)
                ));
            });
        }
        for retained in [source, bytes65, bits513, nested_large] {
            inspect(&call, retained, |term| {
                let decoded = ResourceArc::<BinaryResource>::decode(term).unwrap();
                assert!(resource.allocation.same_allocation(&decoded.allocation));
            });
        }
    }

    #[test]
    fn make_binary_checks_exact_authority_before_selector_side_effects() {
        let first_domain = Arc::new(NativeResourceDomain::new());
        let second_domain = Arc::new(NativeResourceDomain::new());
        let old = capability(
            "resource_binary_authority",
            bound_set::<BinaryResource>(&first_domain, "resource_binary_authority", "bytes"),
        );
        let replacement = capability(
            "resource_binary_authority",
            bound_set::<BinaryResource>(&first_domain, "resource_binary_authority", "bytes"),
        );
        let foreign = capability(
            "resource_binary_authority",
            bound_set::<BinaryResource>(&second_domain, "resource_binary_authority", "bytes"),
        );
        let resource = with_loaded_resource_call(Some(old.clone()), || {
            ResourceArc::new(BinaryResource {
                prefix: [0; 2],
                bytes: vec![1, 2, 3],
                suffix: [0; 2],
            })
        });
        let calls = AtomicUsize::new(0);

        let exact = make_binary(&old, &resource, |value| {
            calls.fetch_add(1, Ordering::SeqCst);
            value.bytes.as_slice()
        });
        assert_eq!(exact.as_binary(), Some(&[1, 2, 3][..]));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        for denied in [Some(replacement.clone()), Some(foreign), None] {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                with_loaded_resource_call(denied, || {
                    with_term_call(&TestTimeslice, |env| {
                        resource
                            .make_binary(env, |value| {
                                calls.fetch_add(1, Ordering::SeqCst);
                                value.bytes.as_slice()
                            })
                            .into()
                    })
                })
            }));
            assert!(outcome.is_err());
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn materialized_and_etf_roundtrip_binaries_lose_resource_identity() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_binary_materialize",
            bound_set::<BinaryResource>(&domain, "resource_binary_materialize", "bytes"),
        );
        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(BinaryResource {
                prefix: [0; 2],
                bytes: vec![1; 128],
                suffix: [0; 2],
            })
        });
        let source = make_binary(&call, &resource, |value| value.bytes.as_slice());
        let copied = RawTerm::binary(source.as_binary().unwrap().to_vec());
        let external = dreamvm_etf::term_to_binary(&source).unwrap();
        let decoded_external = dreamvm_etf::binary_to_term(&external).unwrap();

        for materialized in [copied, decoded_external] {
            assert_eq!(materialized, source);
            inspect(&call, materialized, |term| {
                assert!(term.try_get_resource::<BinaryResource>().is_none());
                assert!(ResourceArc::<BinaryResource>::decode(term).is_err());
            });
        }
    }

    #[test]
    fn selector_panic_is_contained_and_binary_is_the_final_owner() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_binary_drop",
            bound_set::<BinaryDropProbe>(&domain, "resource_binary_drop", "bytes"),
        );
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(BinaryDropProbe {
                bytes: vec![1; 128],
                drops: Arc::clone(&drops),
            })
        });

        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            make_binary(&call, &resource, |_| panic!("selector panic"))
        }));
        assert!(panic.is_err());
        assert_eq!(drops.load(Ordering::SeqCst), 0);

        let binary = make_binary(&call, &resource, |value| value.bytes.as_slice());
        drop(resource);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(binary);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn nested_resource_call_scopes_mask_and_restore_exact_authority() {
        let first_domain = Arc::new(NativeResourceDomain::new());
        let second_domain = Arc::new(NativeResourceDomain::new());
        let old = capability(
            "resource_mod",
            bound_set::<Counter>(&first_domain, "resource_mod", "counter"),
        );
        let replacement = capability(
            "resource_mod",
            bound_set::<Counter>(&first_domain, "resource_mod", "counter"),
        );
        let foreign = capability(
            "other_mod",
            bound_set::<Counter>(&second_domain, "other_mod", "counter"),
        );
        let resource = with_loaded_resource_call(Some(old.clone()), || {
            ResourceArc::new(Counter {
                value: AtomicUsize::new(9),
            })
        });
        let raw = encode(&old, &resource);

        with_loaded_resource_call(Some(old.clone()), || {
            inspect_current(raw.clone(), |term| {
                assert!(term.try_get_resource::<Counter>().is_some())
            });
            with_loaded_resource_call(Some(foreign.clone()), || {
                inspect_current(raw.clone(), |term| {
                    assert!(term.try_get_resource::<Counter>().is_none())
                });
            });
            with_loaded_resource_call(Some(replacement.clone()), || {
                inspect_current(raw.clone(), |term| {
                    assert!(term.try_get_resource::<Counter>().is_none())
                });
            });
            with_loaded_resource_call(None, || {
                inspect_current(raw.clone(), |term| {
                    assert!(term.try_get_resource::<Counter>().is_none())
                });
            });
            inspect_current(raw, |term| {
                assert!(term.try_get_resource::<Counter>().is_some())
            });
        });
    }

    #[test]
    fn final_typed_or_term_owner_drops_the_payload_exactly_once() {
        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_mod",
            bound_set::<DropProbe>(&domain, "resource_mod", "drop-probe"),
        );
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = with_loaded_resource_call(Some(call.clone()), || {
            ResourceArc::new(DropProbe {
                drops: Arc::clone(&drops),
            })
        });
        let raw = encode(&call, &resource);
        let decoded = RefCell::new(None);
        inspect(&call, raw.clone(), |term| {
            decoded.replace(Some(ResourceArc::<DropProbe>::decode(term).unwrap()));
        });
        let decoded = decoded.into_inner().unwrap();

        drop(resource);
        drop(raw);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(decoded);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn construction_requires_exact_scoped_registration() {
        assert!(std::panic::catch_unwind(|| ResourceArc::new(Other)).is_err());

        let domain = Arc::new(NativeResourceDomain::new());
        let call = capability(
            "resource_mod",
            bound_set::<Counter>(&domain, "resource_mod", "counter"),
        );
        assert!(
            std::panic::catch_unwind(|| {
                with_loaded_resource_call(Some(call), || ResourceArc::new(Other))
            })
            .is_err()
        );
    }

    #[test]
    fn same_target_monitors_are_independent_and_down_receives_exact_identity() {
        let harness = MonitorHarness::new("monitor_identity");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let target = harness.pid(41);
        harness.spawn(&target);
        let resource = harness.resource(Arc::clone(&calls), false);

        let first = resource.monitor(None, &target).unwrap();
        let second = resource.monitor(None, &target).unwrap();
        assert!(first != second);
        assert!(resource.demonitor(None, &first));
        assert!(!resource.demonitor(None, &first));

        harness.liveness.exit(&target.0);
        assert!(harness.domain.has_pending_finalizers());
        assert_eq!(harness.drain(), 1);
        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, target);
        assert!(recorded[0].1 == second);
        assert_eq!(resource.value.load(Ordering::SeqCst), 1);
        assert!(!resource.demonitor(None, &second));
    }

    #[test]
    fn one_resource_monitors_multiple_targets_independently() {
        let harness = MonitorHarness::new("monitor_multiple_targets");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let first_target = harness.pid(40);
        let second_target = harness.pid(41);
        harness.spawn(&first_target);
        harness.spawn(&second_target);
        let resource = harness.resource(Arc::clone(&calls), false);

        let first = resource.monitor(None, &first_target).unwrap();
        let second = resource.monitor(None, &second_target).unwrap();
        harness.liveness.exit(&second_target.0);
        assert_eq!(harness.drain(), 1);
        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, second_target);
        assert!(recorded[0].1 == second);
        drop(recorded);
        assert!(resource.demonitor(None, &first));
    }

    #[test]
    fn dead_and_foreign_targets_are_rejected_without_callbacks() {
        let first = MonitorHarness::new("monitor_first_vm");
        let second = MonitorHarness::new("monitor_second_vm");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let resource = first.resource(Arc::clone(&calls), false);
        let dead = first.pid(42);
        let foreign = second.pid(42);
        second.spawn(&foreign);

        assert!(resource.monitor(None, &dead).is_none());
        assert!(resource.monitor(None, &foreign).is_none());
        assert_eq!(first.drain(), 0);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[test]
    fn monitor_tokens_reject_another_resource_and_vm() {
        let first = MonitorHarness::new("monitor_token_first");
        let second = MonitorHarness::new("monitor_token_second");
        let target = first.pid(43);
        first.spawn(&target);
        let first_resource = first.resource(Arc::new(Mutex::new(Vec::new())), false);
        let same_vm_other = first.resource(Arc::new(Mutex::new(Vec::new())), false);
        let foreign_resource = second.resource(Arc::new(Mutex::new(Vec::new())), false);
        let monitor = first_resource.monitor(None, &target).unwrap();

        assert!(!same_vm_other.demonitor(None, &monitor));
        assert!(!foreign_resource.demonitor(None, &monitor));
        assert!(first_resource.demonitor(None, &monitor));
    }

    #[test]
    fn independent_resource_domains_in_one_vm_cannot_collide_monitor_tokens() {
        let identity = dreamvm_term::VmIdentityDomain::new();
        let first = MonitorHarness::new_in_identity("monitor_domain_first", identity.clone());
        let second = MonitorHarness::new_in_identity("monitor_domain_second", identity);
        let first_target = first.pid(49);
        let second_target = second.pid(49);
        first.spawn(&first_target);
        second.spawn(&second_target);
        let first_resource = first.resource(Arc::new(Mutex::new(Vec::new())), false);
        let second_resource = second.resource(Arc::new(Mutex::new(Vec::new())), false);
        let first_monitor = first_resource.monitor(None, &first_target).unwrap();
        let second_monitor = second_resource.monitor(None, &second_target).unwrap();

        assert!(first_monitor != second_monitor);
        assert!(!second_resource.demonitor(None, &first_monitor));
        assert!(!first_resource.demonitor(None, &second_monitor));
        assert!(first_resource.demonitor(None, &first_monitor));
        assert!(second_resource.demonitor(None, &second_monitor));
    }

    #[test]
    fn resource_destruction_silently_removes_active_monitors() {
        let harness = MonitorHarness::new("monitor_resource_drop");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let target = harness.pid(44);
        harness.spawn(&target);
        let resource = harness.resource(Arc::clone(&calls), false);
        let _monitor = resource.monitor(None, &target).unwrap();

        drop(resource);
        harness.liveness.exit(&target.0);
        // DownProbe has ordinary drop glue, so only its scheduler-owned final
        // drop remains after destruction canceled the monitor.
        assert_eq!(harness.drain(), 1);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[test]
    fn queued_down_survives_purge_and_vm_stopping() {
        let harness = MonitorHarness::new("monitor_purge");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let target = harness.pid(45);
        harness.spawn(&target);
        let resource = harness.resource(Arc::clone(&calls), false);
        let monitor = resource.monitor(None, &target).unwrap();

        harness.set.unlink_resource_types();
        harness.liveness.exit(&target.0);
        harness.domain.begin_stopping();
        assert_eq!(harness.drain(), 1);
        assert!(calls.lock().unwrap()[0].1 == monitor);
        assert_eq!(resource.value.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn stopping_silently_cancels_monitors_not_claimed_by_exit() {
        let harness = MonitorHarness::new("monitor_shutdown");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let target = harness.pid(46);
        harness.spawn(&target);
        let resource = harness.resource(Arc::clone(&calls), false);
        let monitor = resource.monitor(None, &target).unwrap();

        harness.domain.begin_stopping();
        harness.liveness.exit(&target.0);
        assert_eq!(harness.drain(), 0);
        assert!(!resource.demonitor(None, &monitor));
        assert!(calls.lock().unwrap().is_empty());
    }

    #[test]
    fn down_callback_panic_is_contained_and_resource_stays_usable() {
        let harness = MonitorHarness::new("monitor_panic");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let target = harness.pid(47);
        harness.spawn(&target);
        let resource = harness.resource(Arc::clone(&calls), true);
        let _monitor = resource.monitor(None, &target).unwrap();

        harness.liveness.exit(&target.0);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| harness.drain()));
        assert_eq!(outcome.unwrap(), 1);
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert_eq!(resource.value.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn exit_claim_keeps_self_held_resource_alive_through_down() {
        let harness = MonitorHarness::new("monitor_self_release");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let target = harness.pid(48);
        harness.spawn(&target);
        let resource = harness.resource(Arc::clone(&calls), false);
        let _monitor = resource.monitor(None, &target).unwrap();

        // Target exit claims the monitor's strong callback job before the
        // process releases its final resource owner. Dropping that owner cannot
        // overtake the borrowed callback.
        harness.liveness.exit(&target.0);
        drop(resource);
        assert_eq!(harness.drain(), 2);
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn demonitor_vs_exit_race_has_one_winner() {
        for id in 100..164 {
            let harness = MonitorHarness::new("monitor_demonitor_race");
            let calls = Arc::new(Mutex::new(Vec::new()));
            let target = harness.pid(id);
            harness.spawn(&target);
            let resource = harness.resource(Arc::clone(&calls), false);
            let monitor = resource.monitor(None, &target).unwrap();
            let barrier = Arc::new(std::sync::Barrier::new(3));

            let exit_liveness = Arc::clone(&harness.liveness);
            let exit_target = target.0.clone();
            let exit_barrier = Arc::clone(&barrier);
            let exit = std::thread::spawn(move || {
                exit_barrier.wait();
                exit_liveness.exit(&exit_target);
            });
            let demonitor_resource = resource.clone();
            let demonitor_barrier = Arc::clone(&barrier);
            let demonitor = std::thread::spawn(move || {
                demonitor_barrier.wait();
                demonitor_resource.demonitor(None, &monitor)
            });
            barrier.wait();
            exit.join().unwrap();
            let demonitor_won = demonitor.join().unwrap();
            let drained = harness.drain();
            assert_eq!(drained, usize::from(!demonitor_won));
            assert_eq!(calls.lock().unwrap().len(), usize::from(!demonitor_won));
            assert_eq!(
                resource.value.load(Ordering::SeqCst),
                usize::from(!demonitor_won)
            );
        }
    }

    #[test]
    fn final_release_vs_exit_race_never_runs_down_after_drop() {
        for id in 200..264 {
            let harness = MonitorHarness::new("monitor_drop_race");
            let calls = Arc::new(Mutex::new(Vec::new()));
            let target = harness.pid(id);
            harness.spawn(&target);
            let resource = harness.resource(Arc::clone(&calls), false);
            let _monitor = resource.monitor(None, &target).unwrap();
            let barrier = Arc::new(std::sync::Barrier::new(3));

            let exit_liveness = Arc::clone(&harness.liveness);
            let exit_target = target.0.clone();
            let exit_barrier = Arc::clone(&barrier);
            let exit = std::thread::spawn(move || {
                exit_barrier.wait();
                exit_liveness.exit(&exit_target);
            });
            let drop_barrier = Arc::clone(&barrier);
            let release = std::thread::spawn(move || {
                drop_barrier.wait();
                drop(resource);
            });
            barrier.wait();
            exit.join().unwrap();
            release.join().unwrap();

            let drained = harness.drain();
            let down_calls = calls.lock().unwrap().len();
            assert!(down_calls <= 1);
            assert_eq!(drained, 1 + down_calls);
        }
    }
}
