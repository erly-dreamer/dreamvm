//! Runtime contracts for Rustler resource registration and finalization.

use std::cell::Cell;
use std::sync::{Arc, Mutex};

use dreamvm_resources::{
    NativeLoadTimeslice, NativeResourceDeclaration, NativeResourceRegistrationError,
    NativeResourceTransaction,
};

struct AutomaticDestructor(Arc<Mutex<Vec<&'static str>>>);

#[rustler::resource_impl(name = "automatic-destructor")]
impl rustler::Resource for AutomaticDestructor {
    fn destructor(self, env: rustler::Env<'_>) {
        assert!(rustler::thread::is_scheduler_thread());
        let _ = env.make_ref();
        let _ = rustler::Atom::from_str(env, "resource_finalized").unwrap();
        let target = env
            .whereis_pid(rustler::Atom::from_name("resource_callback_receiver").unwrap())
            .expect("the callback test environment publishes its receiver");
        env.send(&target, "finalized").unwrap();
        self.0.lock().unwrap().push("callback");
    }
}

impl Drop for AutomaticDestructor {
    fn drop(&mut self) {
        self.0.lock().unwrap().push("drop");
    }
}

struct AutomaticDown;

#[rustler::resource_impl(name = "automatic-down")]
impl rustler::Resource for AutomaticDown {
    fn down<'a>(
        &'a self,
        _env: rustler::Env<'a>,
        _pid: rustler::LocalPid,
        _monitor: rustler::Monitor,
    ) {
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
    domain: dreamvm_bif_traits::LocalPidDomain,
    local_node: erly_symbols::Atom,
    sends: usize,
}

impl Default for TestCallbackEnv {
    fn default() -> Self {
        Self {
            atoms: dreamvm_atom_table::AtomTable::new(64),
            domain: dreamvm_bif_traits::LocalPidDomain::new(),
            local_node: erly_symbols::Atom::known("resource-callbacks@localhost"),
            sends: 0,
        }
    }
}

impl dreamvm_bif_traits::NifReferenceMint for TestCallbackEnv {
    fn make_ref(&mut self) -> erly_symbols::Ref {
        erly_symbols::Ref::new(self.local_node.clone(), 0, &[9, 0, 0]).unwrap()
    }
}

impl dreamvm_bif_traits::NifExternalTermDecoder for TestCallbackEnv {
    fn decode_nif_external_term(
        &mut self,
        _data: &[u8],
        _safe: bool,
    ) -> Option<(dreamvm_term::Term, usize)> {
        None
    }
}

impl dreamvm_bif_traits::NifResourceCallbackEnv for TestCallbackEnv {
    fn local_node(&self) -> erly_symbols::Atom {
        self.local_node.clone()
    }

    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        self.domain.clone()
    }

    fn intern_atom(&mut self, name: &str) -> Result<dreamvm_term::Term, dreamvm_error::Exception> {
        self.atoms
            .intern(name)
            .map(dreamvm_term::Term::atom_indexed)
            .map_err(|_| dreamvm_error::Exception::system_limit_no_interner())
    }

    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<erly_symbols::Atom, dreamvm_error::Exception> {
        self.atoms
            .intern_latin1(bytes)
            .map(|atom| atom.atom().clone())
            .map_err(|_| dreamvm_error::Exception::system_limit_no_interner())
    }

    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        self.atoms
            .existing_latin1(bytes)
            .map(|atom| atom.atom().clone())
    }

    fn canonical_local_pid(&mut self, pid: &erly_symbols::Pid) -> Option<erly_symbols::Pid> {
        (pid.node() == &self.local_node).then(|| pid.clone())
    }

    fn is_process_alive(&mut self, pid: &erly_symbols::Pid) -> bool {
        pid == &erly_symbols::Pid::new(self.local_node.clone(), 42, 0, 0)
    }

    fn whereis(&mut self, name: &erly_symbols::Atom) -> Option<erly_symbols::Pid> {
        (name.as_str() == "resource_callback_receiver")
            .then(|| erly_symbols::Pid::new(self.local_node.clone(), 42, 0, 0))
    }

    fn nif_send(&mut self, target: &erly_symbols::Pid, _msg: dreamvm_term::Term) -> bool {
        if target.node() != &self.local_node {
            return false;
        }
        self.sends += 1;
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
        dreamvm_term::Ref::new(reference),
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
    assert!(!domain.has_pending_finalizers());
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
        dreamvm_term::Ref::new(reference),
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
        dreamvm_term::Ref::new(reference),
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
        dreamvm_term::Ref::new(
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
        dreamvm_term::Ref::new(reference),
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
        dreamvm_term::Ref::new(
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
        dreamvm_term::Ref::new(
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
            dreamvm_term::Ref::new(reference),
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
        dreamvm_term::Ref::new(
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
    assert_eq!(
        transaction.register(down),
        Err(NativeResourceRegistrationError::UnsupportedDownCallback {
            name: "automatic-down",
        })
    );
    transaction
        .register(disabled)
        .expect("explicit false callback constants must permit registration");

    // `register_collected` is the exact automatic-registration seam used by
    // runtime code loading. That composition branches on this `Err` before it
    // reads or invokes the optional callback, then finalizes the attempt with
    // no resource set. Keep the callback metadata proof here rather than
    // duplicating the interpreter's load_nif harness in the facade crate.
    let mut collected =
        NativeResourceTransaction::new(__DREAM_RUSTLER_MODULE, env!("CARGO_PKG_NAME"));
    assert!(matches!(
        collected.register_collected(),
        Err(NativeResourceRegistrationError::UnsupportedDownCallback {
            name: "automatic-down",
        })
    ));

    let mut retry = NativeResourceTransaction::new("module", "owner");
    retry
        .register(disabled)
        .expect("a failed automatic collection must not poison a fresh callback-free attempt");
}

#[derive(Default)]
struct TestTimeslice;

impl NativeLoadTimeslice for TestTimeslice {
    fn consume_timeslice(&mut self, _percent: i32) -> bool {
        false
    }
}

struct TestLoadProcess {
    domain: dreamvm_bif_traits::LocalPidDomain,
    caller: erly_symbols::Pid,
}

impl Default for TestLoadProcess {
    fn default() -> Self {
        Self {
            domain: dreamvm_bif_traits::LocalPidDomain::new(),
            caller: erly_symbols::Pid::new(
                erly_symbols::Atom::known("resource-callbacks@localhost"),
                1,
                0,
                0,
            ),
        }
    }
}

impl rustler::__private::bif_traits::NifExternalTermDecoder for TestLoadProcess {
    fn decode_nif_external_term(
        &mut self,
        _data: &[u8],
        _safe: bool,
    ) -> Option<(rustler::__private::term::Term, usize)> {
        None
    }
}

impl rustler::__private::bif_traits::NifReferenceMint for TestLoadProcess {
    fn make_ref(&mut self) -> erly_symbols::Ref {
        erly_symbols::Ref::new(
            erly_symbols::Atom::known("resource-callbacks@localhost"),
            0,
            &[1, 0, 0],
        )
        .expect("test initialization reference")
    }
}

impl rustler::__private::bif_traits::NifLoadProcessEnv for TestLoadProcess {
    fn self_pid(&self) -> erly_symbols::Pid {
        self.caller.clone()
    }

    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        self.domain.clone()
    }

    fn intern_atom(&mut self, name: &str) -> Result<dreamvm_term::Term, dreamvm_error::Exception> {
        erly_symbols::Atom::from_utf8(name.as_bytes())
            .map(dreamvm_term::Term::atom)
            .map_err(|_| dreamvm_error::Exception::system_limit_no_interner())
    }

    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<erly_symbols::Atom, dreamvm_error::Exception> {
        erly_symbols::Atom::from_latin1(bytes)
            .map_err(|_| dreamvm_error::Exception::system_limit_no_interner())
    }

    fn existing_atom_latin1(&mut self, _bytes: &[u8]) -> Option<erly_symbols::Atom> {
        None
    }

    fn canonical_local_pid(&mut self, pid: &erly_symbols::Pid) -> Option<erly_symbols::Pid> {
        (pid.node() == self.caller.node()).then(|| pid.clone())
    }

    fn is_process_alive(&mut self, pid: &erly_symbols::Pid) -> bool {
        pid == &self.caller
    }

    fn whereis(&mut self, _name: &erly_symbols::Atom) -> Option<erly_symbols::Pid> {
        None
    }

    fn nif_send(&mut self, _target: &erly_symbols::Pid, _msg: dreamvm_term::Term) -> bool {
        false
    }
}

#[test]
fn manual_registration_accepts_destructor_but_rejects_down_without_poisoning_retry() {
    assert!(std::mem::needs_drop::<ManualPlain>());
    let callback_errors_seen = Cell::new(0);
    let mut transaction = NativeResourceTransaction::new("module", "owner");
    let mut timeslice = TestTimeslice;
    let mut process = TestLoadProcess::default();
    let loaded = rustler::__private::run_init_callback(
        &mut transaction,
        &mut timeslice,
        &mut process,
        rustler::__private::term::Term::nil(),
        |env, _load_info| {
            callback_errors_seen.set(
                usize::from(env.register::<ManualDestructor>().is_err())
                    + usize::from(env.register::<ManualDown>().is_err()),
            );
            env.register::<ManualPlain>().is_ok()
        },
    );

    assert_eq!(callback_errors_seen.get(), 1);
    assert!(loaded);
    let registered = transaction.finish();
    assert!(registered.contains_name(std::any::type_name::<ManualDestructor>()));
    assert!(!registered.contains_name(std::any::type_name::<ManualDown>()));
    assert!(registered.contains_name(std::any::type_name::<ManualPlain>()));
}
