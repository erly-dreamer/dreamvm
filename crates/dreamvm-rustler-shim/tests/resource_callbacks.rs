//! Runtime contracts for Rustler resource registration and finalization.

use std::cell::Cell;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, Weak};

use dreamvm_resources::{
    NativeLoadTimeslice, NativeResourceDeclaration, NativeResourceTransaction,
};

mod callback_atoms {
    rustler::atoms! {
        resource_callback_receiver,
    }
}

struct AutomaticDestructor(Arc<Mutex<Vec<&'static str>>>);

#[rustler::resource_impl(name = "automatic-destructor")]
impl rustler::Resource for AutomaticDestructor {
    fn destructor(self, env: rustler::Env<'_>) {
        assert!(rustler::thread::is_scheduler_thread());
        let _ = env.make_ref();
        let _ = rustler::Atom::from_str(env, "resource_finalized").unwrap();
        let target = env
            .whereis_pid(callback_atoms::resource_callback_receiver())
            .expect("the callback test environment publishes its receiver");
        env.send(&target, "finalized").unwrap();
        self.0.lock().unwrap().push("callback");
    }
}

struct SemanticDestructor(Arc<Mutex<Vec<&'static str>>>);

#[rustler::resource_impl(register = false)]
impl rustler::Resource for SemanticDestructor {
    #[allow(unsafe_code)]
    fn destructor(self, env: rustler::Env<'_>) {
        assert!(rustler::thread::is_scheduler_thread());
        let reference = env.make_ref();
        let marker = rustler::Atom::from_str(env, "resource_finalized").unwrap();
        let target = env
            .whereis_pid(callback_atoms::resource_callback_receiver())
            .expect("the callback test environment publishes its receiver");
        assert!(target.is_alive(env));
        let (decoded, consumed) = env
            .binary_to_term(&[131, 104, 2, 97, 7, 109, 0, 0, 0, 3, b'e', b't', b'f'])
            .expect("the callback accepts one complete safe ETF tuple");
        assert_eq!(consumed, 13);
        assert!(decoded.is_tuple());
        let (number, binary): (u8, String) = decoded.decode().unwrap();
        assert_eq!((number, binary.as_str()), (7, "etf"));
        let (trusted, trusted_consumed) = unsafe {
            env.binary_to_term_trusted(&[
                131, 119, 16, b't', b'r', b'u', b's', b't', b'e', b'd', b'_', b'c', b'a', b'l',
                b'l', b'b', b'a', b'c', b'k',
            ])
        }
        .expect("the callback admits atoms during trusted ETF decode");
        assert_eq!(trusted_consumed, 19);
        assert!(trusted.is_atom());
        let external = decoded.to_binary();
        assert_eq!(
            external.as_slice(),
            &[131, 104, 2, 97, 7, 109, 0, 0, 0, 3, b'e', b't', b'f']
        );
        let (roundtrip, used) = env.binary_to_term(external.as_slice()).unwrap();
        assert_eq!(used, external.as_slice().len());
        assert_eq!(roundtrip, decoded);
        // Pinned OTP 29.0.5 erlang:phash2({7, <<"etf">>}).
        assert_eq!(decoded.hash_phash2(), 31_421_698);
        let (_, binary): (u8, rustler::Binary<'_>) = decoded.decode().unwrap();
        let subbinary = binary.make_subbinary(1, 1).unwrap();
        assert_eq!(subbinary.as_slice(), b"t");
        env.send(
            &target,
            (
                marker,
                7_u8,
                "finalized",
                target.clone(),
                reference,
                decoded,
                (trusted, true),
            ),
        )
        .unwrap();
        self.0.lock().unwrap().push("semantic-callback");
    }
}

impl Drop for AutomaticDestructor {
    fn drop(&mut self) {
        self.0.lock().unwrap().push("drop");
    }
}

struct AutomaticDown(Arc<Mutex<Vec<&'static str>>>);

struct CallbackBinary(Vec<u8>);

#[rustler::resource_impl(register = false)]
impl rustler::Resource for CallbackBinary {}

struct CallbackMonitor(Arc<Mutex<Vec<&'static str>>>);

impl Drop for CallbackMonitor {
    fn drop(&mut self) {
        self.0.lock().unwrap().push("monitor_drop");
    }
}

#[rustler::resource_impl(register = false)]
impl rustler::Resource for CallbackMonitor {
    fn down<'a>(
        &'a self,
        _env: rustler::Env<'a>,
        _pid: rustler::LocalPid,
        _monitor: rustler::Monitor,
    ) {
    }
}

#[rustler::resource_impl(name = "automatic-down")]
impl rustler::Resource for AutomaticDown {
    fn down<'a>(
        &'a self,
        env: rustler::Env<'a>,
        pid: rustler::LocalPid,
        _monitor: rustler::Monitor,
    ) {
        assert!(rustler::thread::is_scheduler_thread());
        assert!(
            !pid.is_alive(env),
            "the resource-down target already exited"
        );
        let reference = env.make_ref();
        let marker = rustler::Atom::from_str(env, "resource_down").unwrap();
        let receiver = env
            .whereis_pid(callback_atoms::resource_callback_receiver())
            .expect("the callback test environment publishes its receiver");
        let resource_binary =
            rustler::ResourceArc::new(CallbackBinary(b"callback-binary".to_vec()))
                .make_binary(env, |value| &value.0[9..]);
        let monitor_resource = rustler::ResourceArc::new(CallbackMonitor(Arc::clone(&self.0)));
        let callback_monitor = monitor_resource
            .monitor(None, &receiver)
            .expect("a no-caller callback may monitor a live local process");
        assert!(monitor_resource.demonitor(None, &callback_monitor));
        env.send(
            &receiver,
            (
                marker,
                pid,
                reference,
                "down",
                receiver.clone(),
                11_u8,
                resource_binary,
            ),
        )
        .unwrap();
        self.0.lock().unwrap().push("down");
    }
}

struct PanickingDestructor(Arc<std::sync::atomic::AtomicUsize>);

#[rustler::resource_impl(name = "panicking-destructor")]
impl rustler::Resource for PanickingDestructor {
    fn destructor(self, _env: rustler::Env<'_>) {
        panic!("resource destructor panic");
    }
}

impl Drop for PanickingDestructor {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

struct CallbackChild;

#[rustler::resource_impl(register = false)]
impl rustler::Resource for CallbackChild {}

struct AllocatingDestructor(Arc<std::sync::atomic::AtomicUsize>);

#[rustler::resource_impl(name = "allocating-destructor")]
impl rustler::Resource for AllocatingDestructor {
    fn destructor(self, _env: rustler::Env<'_>) {
        let outcome = std::panic::catch_unwind(|| rustler::ResourceArc::new(CallbackChild));
        self.0.store(
            if outcome.is_ok() { 1 } else { 2 },
            std::sync::atomic::Ordering::Relaxed,
        );
    }
}

struct RacingAllocatingDestructor {
    checkpoint: Arc<std::sync::Barrier>,
    outcomes: Arc<std::sync::atomic::AtomicUsize>,
}

#[rustler::resource_impl(name = "racing-allocating-destructor")]
impl rustler::Resource for RacingAllocatingDestructor {
    fn destructor(self, _env: rustler::Env<'_>) {
        if std::panic::catch_unwind(|| rustler::ResourceArc::new(CallbackChild)).is_ok() {
            self.outcomes
                .fetch_or(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.checkpoint.wait();
        self.checkpoint.wait();
        if std::panic::catch_unwind(|| rustler::ResourceArc::new(CallbackChild)).is_err() {
            self.outcomes
                .fetch_or(4, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

struct ExplicitlyDisabled;

#[rustler::resource_impl(name = "explicitly-disabled")]
impl rustler::Resource for ExplicitlyDisabled {
    const IMPLEMENTS_DESTRUCTOR: bool = false;
    const IMPLEMENTS_DOWN: bool = false;

    fn destructor(self, _env: rustler::Env<'_>) {}

    fn down<'a>(
        &'a self,
        _env: rustler::Env<'a>,
        _pid: rustler::LocalPid,
        _monitor: rustler::Monitor,
    ) {
    }
}

struct ManualDestructor;

#[rustler::resource_impl(register = false)]
impl rustler::Resource for ManualDestructor {
    fn destructor(self, _env: rustler::Env<'_>) {}
}

struct ManualDown;

#[rustler::resource_impl(register = false)]
impl rustler::Resource for ManualDown {
    fn down<'a>(
        &'a self,
        _env: rustler::Env<'a>,
        _pid: rustler::LocalPid,
        _monitor: rustler::Monitor,
    ) {
    }
}

struct ManualPlain {
    _owned: Box<()>,
}

#[rustler::resource_impl(register = false)]
impl rustler::Resource for ManualPlain {}

struct DropOnly(Arc<std::sync::atomic::AtomicUsize>);

#[rustler::resource_impl(register = false)]
impl rustler::Resource for DropOnly {}

impl Drop for DropOnly {
    fn drop(&mut self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

rustler::init!("Elixir.Resource.CallbackMetadata");

fn automatic_registration(name: &str) -> dreamvm_resources::NativeResourceRegistration {
    inventory::iter::<NativeResourceDeclaration>
        .into_iter()
        .find(|declaration| {
            declaration.module == __DREAM_RUSTLER_MODULE
                && declaration.native_impl == env!("CARGO_PKG_NAME")
                && declaration.registration.name() == name
        })
        .unwrap_or_else(|| panic!("missing automatic registration {name:?}"))
        .registration
}

struct TestCallbackEnv {
    atoms: dreamvm_atom_table::AtomTable,
    identity_domain: dreamvm_term::VmIdentityDomain,
    domain: dreamvm_bif_traits::LocalPidDomain,
    local_node: erly_symbols::Atom,
    sends: usize,
    selected_sends: Vec<Arc<dreamvm_bif_traits::NifCallTermDocument>>,
}

impl Default for TestCallbackEnv {
    fn default() -> Self {
        Self::in_identity(dreamvm_term::VmIdentityDomain::new())
    }
}

impl TestCallbackEnv {
    fn in_identity(identity_domain: dreamvm_term::VmIdentityDomain) -> Self {
        let local_node = identity_domain.wire_identity().atom().clone();
        Self {
            atoms: dreamvm_atom_table::AtomTable::new(64),
            domain: dreamvm_bif_traits::LocalPidDomain::from_vm_domain(identity_domain.clone()),
            identity_domain,
            local_node,
            sends: 0,
            selected_sends: Vec::new(),
        }
    }
}

#[derive(Default)]
struct TestResourceLiveness {
    live: Mutex<HashSet<dreamvm_term::Pid>>,
    domain: Mutex<Option<Weak<dreamvm_resources::NativeResourceDomain>>>,
}

impl TestResourceLiveness {
    fn insert(&self, pid: dreamvm_term::Pid) {
        self.live.lock().unwrap().insert(pid);
    }

    fn exit(&self, pid: &dreamvm_term::Pid) {
        assert!(self.live.lock().unwrap().remove(pid));
        if let Some(domain) = self.domain.lock().unwrap().as_ref().and_then(Weak::upgrade) {
            domain.process_exited(pid);
        }
    }
}

impl dreamvm_resources::NativeResourceProcessLiveness for TestResourceLiveness {
    fn is_process_alive(&self, pid: &dreamvm_term::Pid) -> bool {
        self.live.lock().unwrap().contains(pid)
    }

    fn bind_native_resource_domain(&self, domain: Weak<dreamvm_resources::NativeResourceDomain>) {
        *self.domain.lock().unwrap() = Some(domain);
    }
}

impl dreamvm_bif_traits::NifResourceCallbackEnv for TestCallbackEnv {
    fn make_ref(&mut self) -> dreamvm_term::Ref {
        self.identity_domain.mint_ref([9, 0, 0]).unwrap()
    }

    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<dreamvm_bif_traits::NifCallTermDocument>, usize)> {
        dreamvm_bif_erlang::decode_nif_external_term_selected(
            data,
            safe,
            &self.atoms,
            None,
            &self.identity_domain,
        )
    }

    fn local_node(&self) -> erly_symbols::Atom {
        self.local_node.clone()
    }

    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        self.domain.clone()
    }

    fn resource_identity_domain(&mut self) -> dreamvm_term::VmIdentityDomain {
        self.identity_domain.clone()
    }

    fn intern_atom_utf8(
        &mut self,
        name: &str,
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        self.atoms
            .intern(name)
            .map(|atom| atom.atom().clone())
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
    }

    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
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
        pid.local_parts(&self.identity_domain)?;
        Some(pid.clone())
    }

    fn is_process_alive(&mut self, pid: &dreamvm_term::Pid) -> bool {
        pid.local_parts(&self.identity_domain) == Some((42, 0))
    }

    fn whereis(&mut self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        (name.as_str() == "resource_callback_receiver")
            .then(|| self.identity_domain.mint_pid(42, 0).unwrap())
    }

    fn nif_send_selected(
        &mut self,
        target: &dreamvm_term::Pid,
        msg: Arc<dreamvm_bif_traits::NifCallTermDocument>,
    ) -> bool {
        if target.local_parts(&self.identity_domain).is_none() {
            return false;
        }
        self.sends += 1;
        self.selected_sends.push(msg);
        true
    }
}

#[test]
fn final_owner_queues_callback_then_runs_ordinary_drop_once() {
    let domain = Arc::new(dreamvm_resources::NativeResourceDomain::new());
    let notify = Arc::new(tokio::sync::Notify::new());
    let _scheduler = domain.attach_scheduler(true, notify);
    let mut transaction = NativeResourceTransaction::new("module", "owner");
    transaction
        .register(automatic_registration("automatic-destructor"))
        .unwrap();
    let set = Arc::new(
        transaction
            .finish()
            .bind_to_domain(Arc::clone(&domain), "module"),
    );
    set.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
        .unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let reference = erly_symbols::Ref::new(
        erly_symbols::Atom::known("resource-callbacks@localhost"),
        0,
        &[1, 0, 0],
    )
    .unwrap();
    let resource = dreamvm_resources::NativeResourceArc::new(
        AutomaticDestructor(Arc::clone(&events)),
        set.lease_for::<AutomaticDestructor>().unwrap(),
        dreamvm_term::Ref::external(reference),
    )
    .unwrap();

    std::thread::spawn(move || drop(resource))
        .join()
        .expect("host-thread final owner release must not panic");
    assert!(events.lock().unwrap().is_empty());
    let mut callback_env = TestCallbackEnv::default();
    assert_eq!(domain.drain_finalizers(&mut callback_env, 64), 1);
    assert_eq!(&*events.lock().unwrap(), &["callback", "drop"]);
    assert_eq!(callback_env.sends, 1);
    {
        let message = &callback_env.selected_sends[0];
        assert_eq!(message.binary_bytes(), Some(b"finalized".as_slice()));
    }
    assert!(!domain.has_pending_finalizers());
}

#[test]
fn destructor_uses_one_selected_document_arena_for_the_callback_profile() {
    let domain = Arc::new(dreamvm_resources::NativeResourceDomain::new());
    let _scheduler = domain.attach_scheduler(true, Arc::new(tokio::sync::Notify::new()));
    let mut transaction = NativeResourceTransaction::new("module", "owner");
    transaction
        .register(rustler::__private::resource_registration::<
            SemanticDestructor,
        >())
        .unwrap();
    let set = Arc::new(
        transaction
            .finish()
            .bind_to_domain(Arc::clone(&domain), "module"),
    );
    set.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
        .unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let resource = dreamvm_resources::NativeResourceArc::new(
        SemanticDestructor(Arc::clone(&events)),
        set.lease_for::<SemanticDestructor>().unwrap(),
        dreamvm_term::VmIdentityDomain::new()
            .mint_ref([44, 0, 0])
            .unwrap(),
    )
    .unwrap();
    drop(resource);

    let mut callback_env = TestCallbackEnv::default();
    assert_eq!(domain.drain_finalizers(&mut callback_env, 64), 1);
    assert_eq!(&*events.lock().unwrap(), &["semantic-callback"]);
    assert_eq!(callback_env.sends, 1);
    {
        let message = &callback_env.selected_sends[0];
        assert_eq!(message.tuple_arity(), Some(7));
        assert_eq!(
            message
                .tuple_field(0)
                .and_then(|field| field.atom().cloned()),
            Some(erly_symbols::Atom::known("resource_finalized"))
        );
        assert_eq!(
            message
                .tuple_field(1)
                .and_then(|field| field.integer_value()),
            Some(7_u8.into())
        );
        assert_eq!(
            message
                .tuple_field(2)
                .and_then(|field| field.binary_bytes().map(<[u8]>::to_vec)),
            Some(b"finalized".to_vec())
        );
        assert_eq!(
            message
                .tuple_field(3)
                .and_then(|field| field.pid().cloned()),
            Some(callback_env.identity_domain.mint_pid(42, 0).unwrap())
        );
        assert!(
            message
                .tuple_field(4)
                .and_then(|field| field.reference().cloned())
                .is_some()
        );
        assert_eq!(message.tuple_field(5).unwrap().tuple_arity(), Some(2));
        let trusted_and_boolean = message.tuple_field(6).unwrap();
        assert_eq!(trusted_and_boolean.tuple_arity(), Some(2));
        assert_eq!(
            trusted_and_boolean
                .tuple_field(0)
                .and_then(|field| field.atom().cloned()),
            Some(erly_symbols::Atom::known("trusted_callback"))
        );
        assert_eq!(
            trusted_and_boolean
                .tuple_field(1)
                .and_then(|field| field.atom().cloned()),
            Some(erly_symbols::Atom::known("true"))
        );
    }
}

#[test]
fn resource_down_runs_in_the_same_selected_document_arena_without_a_caller() {
    let identity_domain = dreamvm_term::VmIdentityDomain::new();
    let pid_domain = dreamvm_bif_traits::LocalPidDomain::from_vm_domain(identity_domain.clone());
    let domain = Arc::new(dreamvm_resources::NativeResourceDomain::new());
    let _scheduler = domain.attach_scheduler(true, Arc::new(tokio::sync::Notify::new()));
    let liveness = Arc::new(TestResourceLiveness::default());
    domain.bind_process_liveness(pid_domain, Arc::clone(&liveness));

    let mut transaction = NativeResourceTransaction::new("module", "owner");
    transaction
        .register(rustler::__private::resource_registration::<AutomaticDown>())
        .unwrap();
    transaction
        .register(rustler::__private::resource_registration::<CallbackBinary>())
        .unwrap();
    transaction
        .register(rustler::__private::resource_registration::<CallbackMonitor>())
        .unwrap();
    let set = Arc::new(
        transaction
            .finish()
            .bind_to_domain(Arc::clone(&domain), "module"),
    );
    set.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
        .unwrap();

    let events = Arc::new(Mutex::new(Vec::new()));
    let receiver = identity_domain.mint_pid(42, 0).unwrap();
    let target = identity_domain.mint_pid(43, 0).unwrap();
    liveness.insert(receiver);
    liveness.insert(target.clone());
    let resource = dreamvm_resources::NativeResourceArc::new(
        AutomaticDown(Arc::clone(&events)),
        set.lease_for::<AutomaticDown>().unwrap(),
        identity_domain.mint_ref([43, 0, 0]).unwrap(),
    )
    .unwrap();
    let _monitor = resource
        .monitor_process(&target)
        .expect("the selected resource owns one live target monitor");

    liveness.exit(&target);
    let mut callback_env = TestCallbackEnv::in_identity(identity_domain.clone());
    assert_eq!(
        domain.drain_finalizers(&mut callback_env, 64),
        2,
        "the down callback and its no-caller monitor resource retire in one batch"
    );
    assert_eq!(&*events.lock().unwrap(), &["down", "monitor_drop"]);
    assert_eq!(callback_env.sends, 1);
    {
        let message = &callback_env.selected_sends[0];
        assert_eq!(message.tuple_arity(), Some(7));
        assert_eq!(
            message
                .tuple_field(0)
                .and_then(|field| field.atom().cloned()),
            Some(erly_symbols::Atom::known("resource_down"))
        );
        assert_eq!(
            message
                .tuple_field(1)
                .and_then(|field| field.pid().cloned()),
            Some(target)
        );
        assert!(
            message
                .tuple_field(2)
                .and_then(|field| field.reference().cloned())
                .is_some()
        );
        assert_eq!(
            message
                .tuple_field(6)
                .and_then(|field| field.binary_bytes().map(<[u8]>::to_vec)),
            Some(b"binary".to_vec())
        );
    }
}

#[test]
fn callback_panic_is_contained_and_ordinary_drop_still_runs_once() {
    let domain = Arc::new(dreamvm_resources::NativeResourceDomain::new());
    let _scheduler = domain.attach_scheduler(true, Arc::new(tokio::sync::Notify::new()));
    let mut transaction = NativeResourceTransaction::new("module", "owner");
    transaction
        .register(automatic_registration("panicking-destructor"))
        .unwrap();
    let set = Arc::new(
        transaction
            .finish()
            .bind_to_domain(Arc::clone(&domain), "module"),
    );
    set.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
        .unwrap();
    let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reference = erly_symbols::Ref::new(
        erly_symbols::Atom::known("resource-callbacks@localhost"),
        0,
        &[2, 0, 0],
    )
    .unwrap();
    let resource = dreamvm_resources::NativeResourceArc::new(
        PanickingDestructor(Arc::clone(&drops)),
        set.lease_for::<PanickingDestructor>().unwrap(),
        dreamvm_term::Ref::external(reference),
    )
    .unwrap();
    drop(resource);

    let mut callback_env = TestCallbackEnv::default();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        domain.drain_finalizers(&mut callback_env, 64)
    }));
    assert_eq!(outcome.unwrap(), 1);
    assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[test]
fn drop_only_payload_uses_the_same_scheduler_owned_finalizer_path() {
    let domain = Arc::new(dreamvm_resources::NativeResourceDomain::new());
    let _scheduler = domain.attach_scheduler(true, Arc::new(tokio::sync::Notify::new()));
    let mut transaction = NativeResourceTransaction::new("module", "owner");
    transaction
        .register(rustler::__private::resource_registration::<DropOnly>())
        .unwrap();
    let set = Arc::new(
        transaction
            .finish()
            .bind_to_domain(Arc::clone(&domain), "module"),
    );
    set.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
        .unwrap();
    let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reference = erly_symbols::Ref::new(
        erly_symbols::Atom::known("resource-callbacks@localhost"),
        0,
        &[20, 0, 0],
    )
    .unwrap();
    let resource = dreamvm_resources::NativeResourceArc::new(
        DropOnly(Arc::clone(&drops)),
        set.lease_for::<DropOnly>().unwrap(),
        dreamvm_term::Ref::external(reference),
    )
    .unwrap();

    std::thread::spawn(move || drop(resource)).join().unwrap();
    assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert!(domain.has_pending_finalizers());
    assert_eq!(
        domain.drain_finalizers(&mut TestCallbackEnv::default(), 64),
        1
    );
    assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[test]
fn callback_allocation_requires_its_retained_generation_to_remain_searchable() {
    let domain = Arc::new(dreamvm_resources::NativeResourceDomain::new());
    let _scheduler = domain.attach_scheduler(true, Arc::new(tokio::sync::Notify::new()));
    let mut transaction = NativeResourceTransaction::new("module", "owner");
    transaction
        .register(automatic_registration("allocating-destructor"))
        .unwrap();
    transaction
        .register(rustler::__private::resource_registration::<CallbackChild>())
        .unwrap();
    let set = Arc::new(
        transaction
            .finish()
            .bind_to_domain(Arc::clone(&domain), "module"),
    );
    set.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
        .unwrap();
    let reference = |id| {
        dreamvm_term::Ref::external(
            erly_symbols::Ref::new(
                erly_symbols::Atom::known("resource-callbacks@localhost"),
                0,
                &[id, 0, 0],
            )
            .unwrap(),
        )
    };
    let searchable = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let purged = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let first = dreamvm_resources::NativeResourceArc::new(
        AllocatingDestructor(Arc::clone(&searchable)),
        set.lease_for::<AllocatingDestructor>().unwrap(),
        reference(3),
    )
    .unwrap();
    let second = dreamvm_resources::NativeResourceArc::new(
        AllocatingDestructor(Arc::clone(&purged)),
        set.lease_for::<AllocatingDestructor>().unwrap(),
        reference(4),
    )
    .unwrap();
    let mut callback_env = TestCallbackEnv::default();

    drop(first);
    assert_eq!(domain.drain_finalizers(&mut callback_env, 64), 1);
    assert_eq!(searchable.load(std::sync::atomic::Ordering::Relaxed), 1);

    set.unlink_resource_types();
    drop(second);
    assert_eq!(domain.drain_finalizers(&mut callback_env, 64), 1);
    assert_eq!(purged.load(std::sync::atomic::Ordering::Relaxed), 2);
}

fn callback_allocation_race(
    action: impl FnOnce(
        &Arc<dreamvm_resources::NativeResourceSet>,
        &Arc<dreamvm_resources::NativeResourceDomain>,
    ),
) {
    let domain = Arc::new(dreamvm_resources::NativeResourceDomain::new());
    let _scheduler = domain.attach_scheduler(true, Arc::new(tokio::sync::Notify::new()));
    let mut transaction = NativeResourceTransaction::new("module", "owner");
    transaction
        .register(automatic_registration("racing-allocating-destructor"))
        .unwrap();
    transaction
        .register(rustler::__private::resource_registration::<CallbackChild>())
        .unwrap();
    let set = Arc::new(
        transaction
            .finish()
            .bind_to_domain(Arc::clone(&domain), "module"),
    );
    set.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
        .unwrap();
    let checkpoint = Arc::new(std::sync::Barrier::new(2));
    let outcomes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reference = erly_symbols::Ref::new(
        erly_symbols::Atom::known("resource-callbacks@localhost"),
        0,
        &[23, 0, 0],
    )
    .unwrap();
    let resource = dreamvm_resources::NativeResourceArc::new(
        RacingAllocatingDestructor {
            checkpoint: Arc::clone(&checkpoint),
            outcomes: Arc::clone(&outcomes),
        },
        set.lease_for::<RacingAllocatingDestructor>().unwrap(),
        dreamvm_term::Ref::external(reference),
    )
    .unwrap();
    drop(resource);

    let drain_domain = Arc::clone(&domain);
    let drain = std::thread::spawn(move || {
        drain_domain.drain_finalizers(&mut TestCallbackEnv::default(), 64)
    });
    checkpoint.wait();
    action(&set, &domain);
    checkpoint.wait();

    assert_eq!(drain.join().unwrap(), 1);
    assert_eq!(
        outcomes.load(std::sync::atomic::Ordering::Relaxed),
        5,
        "the first callback allocation succeeds and every later allocation revalidates"
    );
}

#[test]
fn callback_allocation_rechecks_generation_during_the_callback() {
    callback_allocation_race(|set, _domain| set.unlink_resource_types());
}

#[test]
fn callback_allocation_rechecks_shutdown_during_the_callback() {
    callback_allocation_race(|_set, domain| domain.begin_stopping());
}

#[test]
fn stopping_rejects_new_admission_but_drains_already_admitted_callbacks() {
    let domain = Arc::new(dreamvm_resources::NativeResourceDomain::new());
    let _scheduler = domain.attach_scheduler(true, Arc::new(tokio::sync::Notify::new()));
    let mut transaction = NativeResourceTransaction::new("module", "owner");
    transaction
        .register(automatic_registration("automatic-destructor"))
        .unwrap();
    let set = Arc::new(
        transaction
            .finish()
            .bind_to_domain(Arc::clone(&domain), "module"),
    );
    set.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
        .unwrap();
    let reference = |id| {
        dreamvm_term::Ref::external(
            erly_symbols::Ref::new(
                erly_symbols::Atom::known("resource-callbacks@localhost"),
                0,
                &[id, 0, 0],
            )
            .unwrap(),
        )
    };
    let admitted_events = Arc::new(Mutex::new(Vec::new()));
    let admitted = dreamvm_resources::NativeResourceArc::new(
        AutomaticDestructor(Arc::clone(&admitted_events)),
        set.lease_for::<AutomaticDestructor>().unwrap(),
        reference(21),
    )
    .unwrap();

    domain.begin_stopping();
    let rejected_events = Arc::new(Mutex::new(Vec::new()));
    let rejected = dreamvm_resources::NativeResourceArc::new(
        AutomaticDestructor(Arc::clone(&rejected_events)),
        set.lease_for::<AutomaticDestructor>().unwrap(),
        reference(22),
    );
    assert!(matches!(
        rejected,
        Err(dreamvm_resources::NativeResourceAllocationError::FinalizerDomainNotRunning)
    ));
    assert_eq!(&*rejected_events.lock().unwrap(), &["drop"]);

    drop(admitted);
    assert!(admitted_events.lock().unwrap().is_empty());
    assert_eq!(
        domain.drain_finalizers(&mut TestCallbackEnv::default(), 64),
        1
    );
    assert_eq!(&*admitted_events.lock().unwrap(), &["callback", "drop"]);
}

#[test]
fn final_scheduler_detach_uses_drop_only_fallback_and_stops_admission() {
    let domain = Arc::new(dreamvm_resources::NativeResourceDomain::new());
    let scheduler = domain.attach_scheduler(true, Arc::new(tokio::sync::Notify::new()));
    let mut transaction = NativeResourceTransaction::new("module", "owner");
    transaction
        .register(automatic_registration("automatic-destructor"))
        .unwrap();
    let set = Arc::new(
        transaction
            .finish()
            .bind_to_domain(Arc::clone(&domain), "module"),
    );
    set.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
        .unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let reference = |id| {
        dreamvm_term::Ref::external(
            erly_symbols::Ref::new(
                erly_symbols::Atom::known("resource-callbacks@localhost"),
                0,
                &[id, 0, 0],
            )
            .unwrap(),
        )
    };
    let resource = dreamvm_resources::NativeResourceArc::new(
        AutomaticDestructor(Arc::clone(&events)),
        set.lease_for::<AutomaticDestructor>().unwrap(),
        reference(5),
    )
    .unwrap();
    drop(resource);
    assert!(domain.has_pending_finalizers());

    drop(scheduler);
    assert_eq!(&*events.lock().unwrap(), &["drop"]);
    assert!(!domain.has_pending_finalizers());

    let later_events = Arc::new(Mutex::new(Vec::new()));
    let result = dreamvm_resources::NativeResourceArc::new(
        AutomaticDestructor(Arc::clone(&later_events)),
        set.lease_for::<AutomaticDestructor>().unwrap(),
        reference(6),
    );
    assert!(matches!(
        result,
        Err(dreamvm_resources::NativeResourceAllocationError::FinalizerDomainNotRunning)
    ));
    assert_eq!(&*later_events.lock().unwrap(), &["drop"]);
}

#[test]
fn bounded_batch_keeps_pending_state_until_the_backlog_is_empty() {
    let domain = Arc::new(dreamvm_resources::NativeResourceDomain::new());
    let _scheduler = domain.attach_scheduler(true, Arc::new(tokio::sync::Notify::new()));
    let mut transaction = NativeResourceTransaction::new("module", "owner");
    transaction
        .register(automatic_registration("automatic-destructor"))
        .unwrap();
    let set = Arc::new(
        transaction
            .finish()
            .bind_to_domain(Arc::clone(&domain), "module"),
    );
    set.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
        .unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));

    for id in 10..75 {
        let reference = erly_symbols::Ref::new(
            erly_symbols::Atom::known("resource-callbacks@localhost"),
            0,
            &[id, 0, 0],
        )
        .unwrap();
        let resource = dreamvm_resources::NativeResourceArc::new(
            AutomaticDestructor(Arc::clone(&events)),
            set.lease_for::<AutomaticDestructor>().unwrap(),
            dreamvm_term::Ref::external(reference),
        )
        .unwrap();
        drop(resource);
    }

    let mut callback_env = TestCallbackEnv::default();
    assert_eq!(domain.drain_finalizers(&mut callback_env, 64), 64);
    assert!(domain.has_pending_finalizers());
    assert_eq!(domain.drain_finalizers(&mut callback_env, 64), 1);
    assert!(!domain.has_pending_finalizers());
    assert_eq!(events.lock().unwrap().len(), 130);
    assert_eq!(callback_env.sends, 65);
}

#[test]
fn finalizer_queues_are_isolated_between_vms() {
    fn vm(
        module: &'static str,
    ) -> (
        Arc<dreamvm_resources::NativeResourceDomain>,
        dreamvm_resources::NativeResourceSchedulerLease,
        Arc<dreamvm_resources::NativeResourceSet>,
    ) {
        let domain = Arc::new(dreamvm_resources::NativeResourceDomain::new());
        let scheduler = domain.attach_scheduler(true, Arc::new(tokio::sync::Notify::new()));
        let mut transaction = NativeResourceTransaction::new(module, "owner");
        transaction
            .register(automatic_registration("automatic-destructor"))
            .unwrap();
        let set = Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(&domain), module),
        );
        set.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
            .unwrap();
        (domain, scheduler, set)
    }

    let (first_domain, _first_scheduler, first_set) = vm("first_module");
    let (second_domain, _second_scheduler, second_set) = vm("second_module");
    let first_events = Arc::new(Mutex::new(Vec::new()));
    let second_events = Arc::new(Mutex::new(Vec::new()));
    let reference = |node: &'static str, id| {
        dreamvm_term::Ref::external(
            erly_symbols::Ref::new(erly_symbols::Atom::known(node), 0, &[id, 0, 0]).unwrap(),
        )
    };
    let first = dreamvm_resources::NativeResourceArc::new(
        AutomaticDestructor(Arc::clone(&first_events)),
        first_set.lease_for::<AutomaticDestructor>().unwrap(),
        reference("first@localhost", 80),
    )
    .unwrap();
    let second = dreamvm_resources::NativeResourceArc::new(
        AutomaticDestructor(Arc::clone(&second_events)),
        second_set.lease_for::<AutomaticDestructor>().unwrap(),
        reference("second@localhost", 81),
    )
    .unwrap();
    drop(first);
    drop(second);
    let mut callback_env = TestCallbackEnv::default();

    assert_eq!(first_domain.drain_finalizers(&mut callback_env, 64), 1);
    assert_eq!(first_events.lock().unwrap().len(), 2);
    assert!(second_events.lock().unwrap().is_empty());
    assert!(second_domain.has_pending_finalizers());

    assert_eq!(second_domain.drain_finalizers(&mut callback_env, 64), 1);
    assert_eq!(second_events.lock().unwrap().len(), 2);
}

#[test]
fn automatic_registration_propagates_callbacks_and_explicit_false_wins() {
    let destructor = automatic_registration("automatic-destructor");
    assert!(destructor.has_custom_destructor());
    assert!(!destructor.has_down_callback());

    let down = automatic_registration("automatic-down");
    assert!(!down.has_custom_destructor());
    assert!(down.has_down_callback());

    let disabled = automatic_registration("explicitly-disabled");
    assert!(!disabled.has_custom_destructor());
    assert!(!disabled.has_down_callback());

    let mut transaction = NativeResourceTransaction::new("module", "owner");
    transaction
        .register(destructor)
        .expect("custom destructors use scheduler-owned finalization");
    transaction
        .register(down)
        .expect("process-down callbacks use scheduler-owned auxiliary work");
    transaction
        .register(disabled)
        .expect("explicit false callback constants must permit registration");

    // `register_collected` is the exact automatic-registration seam used by
    // runtime code loading. The callback-bearing row must commit alongside
    // callback-free types in the same generation.
    let mut collected =
        NativeResourceTransaction::new(__DREAM_RUSTLER_MODULE, env!("CARGO_PKG_NAME"));
    collected
        .register_collected()
        .expect("automatic down registration must commit");
    let collected = collected.finish();
    assert!(collected.contains_name("automatic-down"));
    assert!(collected.contains_name("automatic-destructor"));
}

#[derive(Default)]
struct TestTimeslice;

impl NativeLoadTimeslice for TestTimeslice {
    fn consume_timeslice(&mut self, _percent: i32) -> bool {
        false
    }
}

struct TestLoadProcess {
    identity_domain: dreamvm_term::VmIdentityDomain,
    domain: dreamvm_bif_traits::LocalPidDomain,
    caller: dreamvm_term::Pid,
}

impl Default for TestLoadProcess {
    fn default() -> Self {
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        Self {
            domain: dreamvm_bif_traits::LocalPidDomain::from_vm_domain(identity_domain.clone()),
            caller: identity_domain.mint_pid(1, 0).unwrap(),
            identity_domain,
        }
    }
}

impl rustler::__private::bif_traits::NifLoadProcessEnv for TestLoadProcess {
    fn make_ref(&mut self) -> dreamvm_term::Ref {
        self.identity_domain
            .mint_ref([1, 0, 0])
            .expect("test initialization reference")
    }

    fn decode_nif_external_term_selected(
        &mut self,
        _data: &[u8],
        _safe: bool,
    ) -> Option<(Arc<dreamvm_bif_traits::NifCallTermDocument>, usize)> {
        None
    }

    fn self_pid(&self) -> Option<dreamvm_term::Pid> {
        Some(self.caller.clone())
    }

    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        self.domain.clone()
    }

    fn intern_atom_utf8(
        &mut self,
        name: &str,
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        erly_symbols::Atom::from_utf8(name.as_bytes())
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
    }

    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        erly_symbols::Atom::from_latin1(bytes)
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
    }

    fn existing_atom_latin1(&mut self, _bytes: &[u8]) -> Option<erly_symbols::Atom> {
        None
    }

    fn canonical_local_pid(&mut self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        pid.local_parts(&self.identity_domain)?;
        Some(pid.clone())
    }

    fn is_process_alive(&mut self, pid: &dreamvm_term::Pid) -> bool {
        pid == &self.caller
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

fn nil_load_info() -> dreamvm_bif_traits::NifLoadTermDocument {
    use dreamvm_bif_traits::{
        NifLoadTermDocumentCapacityRequest, NifLoadTermDocumentProgress, NifLoadTermDocumentSession,
    };

    let mut session = NifLoadTermDocumentSession::new(dreamvm_term::OwnedTerm::portable_nil());
    loop {
        match session.resume(8) {
            NifLoadTermDocumentProgress::Pending {
                session: pending, ..
            } => session = pending,
            NifLoadTermDocumentProgress::NeedCapacity {
                session: pending,
                request: NifLoadTermDocumentCapacityRequest::CursorWork(required),
                ..
            } => {
                session = pending
                    .reserve_cursor_capacity(required)
                    .unwrap_or_else(|_| panic!("nil document cursor capacity admission failed"));
            }
            NifLoadTermDocumentProgress::NeedCapacity {
                request: NifLoadTermDocumentCapacityRequest::DocumentWork(required),
                ..
            } => panic!("nil document storage admission failed for {required} work units"),
            NifLoadTermDocumentProgress::Ready { document, .. } => return document,
            NifLoadTermDocumentProgress::Failed { rejection, .. } => {
                panic!("nil document rejected: {rejection:?}")
            }
        }
    }
}

#[test]
fn manual_registration_accepts_destructor_down_and_drop_only_types() {
    assert!(std::mem::needs_drop::<ManualPlain>());
    let callback_errors_seen = Cell::new(0);
    let mut transaction = NativeResourceTransaction::new("module", "owner");
    let mut timeslice = TestTimeslice;
    let mut process = TestLoadProcess::default();
    let loaded = rustler::__private::run_selected_init_callback(
        &mut transaction,
        &std::sync::Arc::new(dreamvm_resources::NativeResourceDomain::new()),
        &mut timeslice,
        &mut process,
        nil_load_info(),
        |env, _load_info| {
            callback_errors_seen.set(
                usize::from(env.register::<ManualDestructor>().is_err())
                    + usize::from(env.register::<ManualDown>().is_err()),
            );
            env.register::<ManualPlain>().is_ok()
        },
    );

    assert_eq!(callback_errors_seen.get(), 0);
    assert!(loaded);
    let registered = transaction.finish();
    assert!(registered.contains_name(std::any::type_name::<ManualDestructor>()));
    assert!(registered.contains_name(std::any::type_name::<ManualDown>()));
    assert!(registered.contains_name(std::any::type_name::<ManualPlain>()));
}
