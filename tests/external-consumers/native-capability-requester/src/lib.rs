//! One-dependency consumer for DREAM's native process capability.

// Async bodies retain the canonical term and runtime effect graph across
// await points. Match the documented consumer compiler recursion budget.
#![recursion_limit = "256"]

use sdk::process::ServiceContext as SvcCtx;

#[cfg(test)]
use sdk::process::raw::Context as Ctx;

use sdk::embed::BootError;
use sdk::prelude::*;
use sdk::process::{
    AsyncProcessSpec, AtomInternError, CallError, Child, EvalError, FiberProcessSpec, NodeDest,
    ProcessHome, ResolveError, SendError, ServiceStart, ThreadProcessSpec,
};

/// Classify atom interning failures without depending on implementation crates.
pub fn classify_atom_intern_error(error: &AtomInternError) -> &'static str {
    match error {
        AtomInternError::VmStopped => "vm_stopped",
        AtomInternError::Rejected { .. } => "rejected",
    }
}

/// Build a native-only configuration through the renamed public facade.
pub fn config() -> VmConfig {
    VmConfig::new()
        .atom_limit(AtomLimit::new(65_536).expect("valid SDK atom limit"))
        .pending_work_limits(
            PendingWorkLimits::new()
                .try_with_pending_messages(1_024)
                .expect("valid SDK limit"),
        )
}

/// Classify every call failure without depending on which additive SDK
/// features another package enables.
pub fn classify_call_error(error: &CallError) -> &'static str {
    match error {
        CallError::VmStopped => "vm_stopped",
        CallError::CodecUnavailable => "codec_unavailable",
        CallError::Timeout => "timeout",
        CallError::ServerDown(_) => "server_down",
        CallError::Decode(_) => "decode",
        CallError::InvalidReply(_) => "invalid_reply",
        CallError::Resolve(_) => "resolve",
        CallError::Destination(_) => "destination",
        CallError::Apply(_) => "apply",
    }
}

/// Classify every send failure against the same feature-invariant contract.
pub fn classify_send_error(error: &SendError) -> &'static str {
    match error {
        SendError::VmStopped => "vm_stopped",
        SendError::Resolve(_) => "resolve",
        SendError::Destination(_) => "destination",
        SendError::Transfer => "transfer",
    }
}

/// Retain the concrete eval source behind a destination-resolution failure.
pub fn resolve_eval_source(error: &ResolveError) -> Option<&EvalError> {
    match error {
        ResolveError::Eval { source, .. } => Some(source),
        _ => None,
    }
}

/// Inspect the native destination forms without matching a feature-dependent
/// representation.
pub fn inspect_native_destination(
    destination: &NodeDest,
) -> (Option<&ProcessHandle>, Option<&Atom>) {
    (destination.as_process(), destination.as_local_name())
}

/// Feature-independent startup categories used by this native-only consumer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BootFailureKind {
    /// The configured panic strategy prevents startup.
    PanicStrategy,
    /// VM construction panics before startup completes.
    ConstructionPanic,
    /// The asynchronous host startup task is cancelled.
    HostTaskCancelled,
    /// The asynchronous host startup task panics.
    HostTaskPanicked,
    /// The native runtime fails to start.
    Runtime,
    /// A BEAM-capable startup fails.
    Beam,
}

/// Prove Cargo feature unification cannot change `BootError`'s matchable shape.
pub fn classify_boot_error(error: &BootError) -> BootFailureKind {
    match error {
        BootError::PanicAbort => BootFailureKind::PanicStrategy,
        BootError::BootPanicked => BootFailureKind::ConstructionPanic,
        BootError::HostTaskCancelled { .. } => BootFailureKind::HostTaskCancelled,
        BootError::HostTaskPanicked { .. } => BootFailureKind::HostTaskPanicked,
        BootError::Runtime { .. } => BootFailureKind::Runtime,
        BootError::Beam(_) => BootFailureKind::Beam,
    }
}

#[derive(Clone, Debug, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Pong)]
/// Typed request sent to the echo service.
pub struct Ping {
    /// Sequence copied into the reply.
    pub sequence: u64,
}

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
/// Typed reply returned by the echo service.
pub struct Pong {
    /// Sequence copied from the request.
    pub sequence: u64,
}

/// Typed service that echoes each [`Ping`] sequence in a [`Pong`].
pub struct Echo;

impl TypedGenServer for Echo {
    type Calls = calls![Ping];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Ping> for Echo {
    fn handle_call(&mut self, request: Ping, _: &mut SvcCtx<'_>) -> TypedCallReply<Pong, Self> {
        TypedCallReply::Reply(Pong {
            sequence: request.sequence,
        })
    }
}

/// Name an async process specification without an implementation-crate path.
pub fn async_process_spec() -> AsyncProcessSpec {
    AsyncProcessSpec::async_task(|_ctx| async { Ok(()) })
}

/// Name a thread process specification without its internal home marker.
pub fn thread_process_spec() -> ThreadProcessSpec {
    ThreadProcessSpec::thread(|_ctx| Ok(()))
}

/// Name a fiber process specification without its internal home marker.
pub fn fiber_process_spec() -> FiberProcessSpec {
    FiberProcessSpec::fiber(|_fiber| Ok(()))
}

/// Use a named spec return type as a restart-safe supervisor factory.
pub fn reusable_process_child() -> Child {
    Child::process(atom("reusable_async"), async_process_spec)
}

/// Spawn any process-home spec from an async helper using only facade types.
pub async fn spawn_process<H: ProcessHome>(
    node: &Node,
    spec: ProcessSpec<H>,
) -> Result<ProcessHandle, sdk::process::SpawnError> {
    node.spawn_process(spec).await
}

/// Blocking twin of [`spawn_process`] using the same facade-only bound.
pub fn spawn_process_blocking<H: ProcessHome>(
    node: &Node,
    spec: ProcessSpec<H>,
) -> Result<ProcessHandle, sdk::process::SpawnError> {
    node.spawn_process_blocking(spec)
}

/// Build a restart-safe child from any process-home factory.
pub fn process_child<H, F>(id: Atom, make_spec: F) -> Child
where
    H: ProcessHome,
    F: Fn() -> ProcessSpec<H> + Send + Sync + 'static,
{
    Child::process(id, make_spec)
}

/// Construct every native receive-loop home through the facade.
pub fn process_specs() {
    let _async = ProcessSpec::async_task(|ctx| async move {
        let _owner_pid = ctx.resource_owner().pid();
        Ok(())
    });
    let _thread = ProcessSpec::thread(|ctx| {
        let _owner_pid = ctx.resource_owner().pid();
        Ok(())
    });
    let _fiber = ProcessSpec::fiber(|fiber| {
        let _owner_pid = fiber.resource_owner().pid();
        Ok(())
    });
    let _named = ProcessSpec::async_task(|_ctx| async { Ok(()) })
        .registered(atom("native_async"))
        .pending_work_limits(
            PendingWorkLimits::new()
                .try_with_pending_signals(64)
                .expect("valid SDK limit"),
        );
    let _reusable_specs = (
        async_process_spec(),
        thread_process_spec(),
        fiber_process_spec(),
    );
    let _reusable_child = reusable_process_child();
    let service = ServiceSpec::typed(|| Echo)
        .registered(atom("native_echo"))
        .pending_work_limits(
            PendingWorkLimits::new()
                .try_with_pending_messages(128)
                .expect("valid SDK limit"),
        );
    let _child = sdk::process::Child::service(atom("echo_slot"), service);
    let _one_shot = ServiceStart::typed(Echo).registered(atom("one_shot_echo"));
}

#[cfg(test)]
#[sdk::imports::beam_module("erlang")]
mod process_imports {
    #[import(process)]
    pub(super) fn length(values: Vec<u64>) -> u64;
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::thread;
    use std::time::Duration;

    use sdk::process::raw::{Action, Call, CallReply, EtfTerm, GenServer, Hibernate};
    use sdk::process::{
        AtomTableError, CallError, Child, HibernateAfter, NodeDestError, RegisteredNameOwner,
        SpawnError, SpecError, SupervisorChildStartError, SupervisorChildStatus, SupervisorHandle,
        SupervisorSpec, SupervisorStartError, TypedHibernate,
    };

    use super::*;

    #[test]
    fn native_only_node_exposes_its_canonical_name() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start native VM");

        assert_eq!(vm.node().name().as_str(), "nonode@nohost");
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn one_public_bound_composes_every_process_home() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start native VM");
        let node = vm.node();

        spawn_process_blocking(node, ProcessSpec::async_task(|_ctx| async { Ok(()) }))
            .expect("spawn async process through generic helper");
        spawn_process_blocking(node, ProcessSpec::thread(|_ctx| Ok(())))
            .expect("spawn thread process through generic helper");
        spawn_process_blocking(
            node,
            ProcessSpec::fiber(|_fiber| Ok(())).stack_size(64 * 1024),
        )
        .expect("spawn fiber process through generic helper");

        let _child = process_child(atom("generic_child"), || {
            ProcessSpec::async_task(|_ctx| async { Ok(()) })
        });
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn native_only_fiber_arms_reads_and_cancels_bare_and_wrapped_timers() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start native VM");
        let (completed_tx, completed_rx) = std::sync::mpsc::channel();
        vm.node()
            .spawn_process_blocking(
                ProcessSpec::fiber(move |fiber| {
                    let own = fiber.self_pid();
                    let bare = fiber
                        .send_after(own.clone(), Duration::from_secs(60), 17_i64)
                        .expect("the local bare timer arms");
                    assert!(
                        fiber
                            .read_timer(&bare)
                            .expect("timer read completes")
                            .is_some()
                    );
                    assert!(
                        fiber
                            .cancel_timer(&bare)
                            .expect("timer cancellation completes")
                            .is_some()
                    );
                    assert!(
                        fiber
                            .read_timer(&bare)
                            .expect("cancelled timer read completes")
                            .is_none()
                    );

                    let wrapped = fiber
                        .start_timer(own, Duration::from_secs(60), 29_i64)
                        .expect("the local wrapped timer arms");
                    assert!(
                        fiber
                            .read_timer(&wrapped)
                            .expect("wrapped timer read completes")
                            .is_some()
                    );
                    assert!(
                        fiber
                            .cancel_timer(&wrapped)
                            .expect("wrapped timer cancellation completes")
                            .is_some()
                    );
                    completed_tx
                        .send(())
                        .expect("report fiber timer completion");
                    Ok(())
                })
                .stack_size(64 * 1024),
            )
            .expect("spawn native fiber timer fixture");
        completed_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("native fiber timer protocol completes");
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[derive(Clone, Debug, Decode, Encode, Request)]
    #[term(tuple)]
    #[reply(u64)]
    struct Generation;

    #[derive(Clone, Debug, Decode, Encode, Request)]
    #[term(tuple)]
    #[reply(bool)]
    struct Restart;

    struct RestartingEcho {
        generation: u64,
    }

    impl TypedGenServer for RestartingEcho {
        type Calls = calls![Generation, Restart];
        type Cast = NoMessage;
        type Info = NoMessage;
    }

    impl HandleCall<Generation> for RestartingEcho {
        fn handle_call(
            &mut self,
            _call: Generation,
            _: &mut SvcCtx<'_>,
        ) -> TypedCallReply<u64, Self> {
            TypedCallReply::Reply(self.generation)
        }
    }

    impl HandleCall<Restart> for RestartingEcho {
        fn handle_call(
            &mut self,
            _call: Restart,
            _: &mut SvcCtx<'_>,
        ) -> TypedCallReply<bool, Self> {
            TypedCallReply::stop(true, OwnedTerm::portable_atom(atom("restart_requested")))
        }
    }

    struct HibernatingEcho {
        hibernations: Arc<AtomicUsize>,
        resumes: Arc<AtomicUsize>,
    }

    struct DormantEcho {
        hibernations: Arc<AtomicUsize>,
        resumes: Arc<AtomicUsize>,
    }

    impl TypedGenServer for HibernatingEcho {
        type Calls = Ping;
        type Cast = NoMessage;
        type Info = NoMessage;
    }

    impl HandleCall<Ping> for HibernatingEcho {
        fn handle_call(&mut self, request: Ping, _: &mut SvcCtx<'_>) -> TypedCallReply<Pong, Self> {
            TypedCallReply::Reply(Pong {
                sequence: request.sequence,
            })
        }
    }

    impl TypedHibernate for HibernatingEcho {
        type Dormant = DormantEcho;

        fn hibernate(self) -> Self::Dormant {
            self.hibernations.fetch_add(1, Ordering::SeqCst);
            DormantEcho {
                hibernations: self.hibernations,
                resumes: self.resumes,
            }
        }

        fn resume(dormant: Self::Dormant) -> Result<Self, OwnedTerm> {
            dormant.resumes.fetch_add(1, Ordering::SeqCst);
            Ok(Self {
                hibernations: dormant.hibernations,
                resumes: dormant.resumes,
            })
        }
    }

    static RAW_HIBERNATIONS: AtomicUsize = AtomicUsize::new(0);
    static RAW_RESUMES: AtomicUsize = AtomicUsize::new(0);

    struct RawHibernatingCounter;

    impl GenServer for RawHibernatingCounter {
        type State = i64;

        fn init(args: EtfTerm) -> Result<Self::State, EtfTerm> {
            match args {
                EtfTerm::SmallInteger(value) => Ok(i64::from(value)),
                EtfTerm::Integer(value) => Ok(i64::from(value)),
                other => Err(other),
            }
        }

        fn handle_call(
            state: Self::State,
            call: Call,
            context: &mut Ctx<'_>,
        ) -> CallReply<Self::State> {
            if let EtfTerm::Tuple(fields) = &call.request
                && fields.first() == Some(&EtfTerm::Atom(atom("import_capability")))
            {
                let beam = match fields.as_slice() {
                    [_, EtfTerm::Atom(value)] if value == &atom("true") => true,
                    [_, EtfTerm::Atom(value)] if value == &atom("false") => false,
                    request => panic!("exact capability request: {request:?}"),
                };
                return match process_imports::length_prepare(context, vec![1, 2, 3]) {
                    Ok(prepared) => {
                        assert!(beam, "native-only raw preparation must refuse BEAM");
                        CallReply::import(state, prepared, move |state, result, context| {
                            assert_generated_length(result, true);
                            call.reply(EtfTerm::Pid(context.self_pid()), state)
                        })
                    }
                    Err(error) => {
                        assert_generated_length(Err(error), beam);
                        call.reply(EtfTerm::Pid(context.self_pid()), state)
                    }
                };
            }
            let next = state + 1;
            call.reply(
                EtfTerm::Integer(i32::try_from(next).expect("test value fits in ETF")),
                next,
            )
        }

        fn handle_cast(
            state: Self::State,
            _message: EtfTerm,
            _: &mut Ctx<'_>,
        ) -> Action<Self::State> {
            Action::Continue { state }
        }

        fn handle_info(
            state: Self::State,
            _message: EtfTerm,
            _: &mut Ctx<'_>,
        ) -> Action<Self::State> {
            Action::Continue { state }
        }
    }

    impl Hibernate for RawHibernatingCounter {
        type Dormant = i64;

        fn hibernate(state: Self::State) -> Self::Dormant {
            RAW_HIBERNATIONS.fetch_add(1, Ordering::SeqCst);
            state
        }

        fn resume(dormant: Self::Dormant) -> Result<Self::State, EtfTerm> {
            RAW_RESUMES.fetch_add(1, Ordering::SeqCst);
            Ok(dormant)
        }
    }

    #[derive(Encode)]
    enum RawIncrement {
        Increment,
    }

    impl Request for RawIncrement {
        type Reply = i64;
    }

    fn running_child(supervisor: &SupervisorHandle, id: &Atom) -> ProcessHandle {
        find_running_child(supervisor, id).expect("child is running")
    }

    fn find_running_child(supervisor: &SupervisorHandle, id: &Atom) -> Option<ProcessHandle> {
        supervisor
            .children_blocking()
            .expect("read supervisor children")
            .into_iter()
            .find_map(|child| match child {
                sdk::process::SupervisorChild {
                    id: child_id,
                    status: SupervisorChildStatus::Running(process),
                    ..
                } if &child_id == id => Some(process),
                _ => None,
            })
    }

    fn wait_until(timeout: Duration, mut ready: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + timeout;
        while !ready() {
            assert!(
                std::time::Instant::now() < deadline,
                "condition did not become true before {timeout:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn dynamic_atom_admission_obeys_the_vm_lifecycle() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start native VM");
        let node = vm.node().clone();

        let rejection = node
            .intern_atom(&"a".repeat(256))
            .expect_err("an overlong dynamic atom is rejected");
        assert!(matches!(
            &rejection,
            AtomInternError::Rejected {
                source: AtomTableError::NameTooLong { len: 256, max: 255 }
            }
        ));
        assert!(
            rejection
                .source()
                .is_some_and(|source| source.is::<AtomTableError>()),
            "the host error retains AtomTableError as its typed source"
        );

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        assert!(matches!(
            node.intern_atom("after_vm_stop"),
            Err(AtomInternError::VmStopped)
        ));
    }

    #[test]
    fn supervised_anonymous_typed_children_are_addressed_by_their_handles() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start native VM");
        let plain_id = atom("plain_echo_slot");
        let sleeping_id = atom("anonymous_sleeping_echo_slot");
        let hibernations = Arc::new(AtomicUsize::new(0));
        let resumes = Arc::new(AtomicUsize::new(0));
        let factory_hibernations = Arc::clone(&hibernations);
        let factory_resumes = Arc::clone(&resumes);
        let supervisor = vm
            .node()
            .spawn_supervisor_blocking(SupervisorSpec::new().children([
                Child::service(plain_id.clone(), ServiceSpec::typed(|| Echo)),
                Child::service(
                    sleeping_id.clone(),
                    ServiceSpec::hibernating_typed(
                        move || HibernatingEcho {
                            hibernations: Arc::clone(&factory_hibernations),
                            resumes: Arc::clone(&factory_resumes),
                        },
                        HibernateAfter::Never,
                    ),
                ),
            ]))
            .expect("start anonymous typed children");

        assert_eq!(
            running_child(&supervisor, &plain_id)
                .call_blocking(Ping { sequence: 3 }, Duration::from_secs(1))
                .expect("call the ordinary typed child by handle"),
            Pong { sequence: 3 }
        );
        assert_eq!(
            running_child(&supervisor, &sleeping_id)
                .call_blocking(Ping { sequence: 4 }, Duration::from_secs(1))
                .expect("call the hibernation-capable child by handle"),
            Pong { sequence: 4 }
        );
        assert_eq!(hibernations.load(Ordering::SeqCst), 0);
        assert_eq!(resumes.load(Ordering::SeqCst), 0);

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn supervised_typed_service_restarts_with_fresh_state_and_the_same_name() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start native VM");
        let node = vm.node().clone();
        let child_id = atom("echo_slot");
        let service_name = atom("supervised_echo");
        let generations = Arc::new(AtomicUsize::new(0));
        let factory_generations = Arc::clone(&generations);

        let child = Child::service(
            child_id.clone(),
            ServiceSpec::typed(move || {
                let generation = factory_generations.fetch_add(1, Ordering::SeqCst) + 1;
                RestartingEcho {
                    generation: generation as u64,
                }
            })
            .registered(service_name.clone()),
        );
        let supervisor = node
            .spawn_supervisor_blocking(
                SupervisorSpec::new()
                    .intensity(5, Duration::from_secs(60))
                    .child(child),
            )
            .expect("start typed service under Rust supervision");

        let first = running_child(&supervisor, &child_id);
        assert_eq!(
            node.call_blocking(service_name.clone(), Generation, Duration::from_secs(1))
                .expect("call the initial service by its registered name"),
            1
        );
        assert!(
            node.call_blocking(service_name.clone(), Restart, Duration::from_secs(1))
                .expect("the stopping call still replies")
        );

        wait_until(Duration::from_secs(2), || {
            find_running_child(&supervisor, &child_id).is_some_and(|process| process != first)
        });
        let replacement = running_child(&supervisor, &child_id);
        assert_ne!(replacement, first);
        assert_eq!(generations.load(Ordering::SeqCst), 2);
        assert_eq!(
            node.call_blocking(service_name, Generation, Duration::from_secs(1))
                .expect("the registered name routes to the replacement"),
            2
        );

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn supervised_typed_name_collision_keeps_child_id_and_name_distinct() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start native VM");
        let node = vm.node().clone();
        let service_name = atom("occupied_typed_name");
        let child_id = atom("typed_child_slot");
        let factory_runs = Arc::new(AtomicUsize::new(0));
        let existing = node
            .spawn_service_blocking(ServiceSpec::typed(|| Echo).registered(service_name.clone()))
            .expect("occupy the registered name");

        let child_factory_runs = Arc::clone(&factory_runs);
        let error = node
            .spawn_supervisor_blocking(
                SupervisorSpec::new().child(Child::service(
                    child_id.clone(),
                    ServiceSpec::typed(move || {
                        child_factory_runs.fetch_add(1, Ordering::SeqCst);
                        Echo
                    })
                    .registered(service_name.clone()),
                )),
            )
            .expect_err("the supervised child cannot take an occupied name");
        assert!(matches!(
            error,
            SpecError::StartFailed {
                source: SupervisorStartError::InitialChild {
                    id,
                    source: SupervisorChildStartError::Spawn {
                        source: SpawnError::AlreadyStarted {
                            name,
                            existing: RegisteredNameOwner::Pid(pid),
                        },
                    },
                },
            } if id == child_id && name == service_name && pid == *existing.pid()
        ));
        assert_eq!(
            factory_runs.load(Ordering::SeqCst),
            0,
            "a collision is reported before constructing service state"
        );

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn supervised_hibernating_typed_service_resumes_after_its_idle_deadline() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start native VM");
        let node = vm.node().clone();
        let service_name = atom("sleeping_echo");
        let hibernations = Arc::new(AtomicUsize::new(0));
        let resumes = Arc::new(AtomicUsize::new(0));
        let factory_hibernations = Arc::clone(&hibernations);
        let factory_resumes = Arc::clone(&resumes);

        let child = Child::service(
            atom("sleeping_echo_slot"),
            ServiceSpec::hibernating_typed(
                move || HibernatingEcho {
                    hibernations: Arc::clone(&factory_hibernations),
                    resumes: Arc::clone(&factory_resumes),
                },
                HibernateAfter::After(Duration::from_millis(10)),
            )
            .registered(service_name.clone()),
        );
        let _supervisor = node
            .spawn_supervisor_blocking(SupervisorSpec::new().child(child))
            .expect("start hibernating typed child");

        wait_until(Duration::from_secs(1), || {
            hibernations.load(Ordering::SeqCst) >= 1
        });
        assert_eq!(
            node.call_blocking(service_name, Ping { sequence: 9 }, Duration::from_secs(1))
                .expect("the idle child resumes before dispatch"),
            Pong { sequence: 9 }
        );
        assert_eq!(resumes.load(Ordering::SeqCst), 1);

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn supervised_raw_services_keep_their_hibernation_policy() {
        RAW_HIBERNATIONS.store(0, Ordering::SeqCst);
        RAW_RESUMES.store(0, Ordering::SeqCst);

        let vm = Vm::start_blocking(VmConfig::new()).expect("start native VM");
        let node = vm.node().clone();
        let anonymous_id = atom("raw_sleeping_counter_slot");
        let named = atom("raw_named_counter");
        let supervisor = node
            .spawn_supervisor_blocking(
                SupervisorSpec::new().children([
                    Child::service(
                        anonymous_id.clone(),
                        ServiceSpec::hibernating_gen_server::<RawHibernatingCounter>(
                            EtfTerm::SmallInteger(0),
                            HibernateAfter::After(Duration::from_millis(10)),
                        ),
                    ),
                    Child::service(
                        named.clone(),
                        ServiceSpec::hibernating_gen_server::<RawHibernatingCounter>(
                            EtfTerm::SmallInteger(40),
                            HibernateAfter::Never,
                        )
                        .registered(named.clone()),
                    ),
                ]),
            )
            .expect("start raw hibernating children");

        wait_until(Duration::from_secs(1), || {
            RAW_HIBERNATIONS.load(Ordering::SeqCst) == 1
        });
        assert_eq!(
            running_child(&supervisor, &anonymous_id)
                .call_blocking(RawIncrement::Increment, Duration::from_secs(1))
                .expect("wake and call the anonymous child"),
            1
        );
        assert_eq!(RAW_RESUMES.load(Ordering::SeqCst), 1);
        assert_eq!(
            node.call_blocking(named, RawIncrement::Increment, Duration::from_secs(1))
                .expect("call the named child through the registry"),
            41
        );

        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn native_only_vms_keep_equal_pids_in_separate_scopes() {
        let first = Vm::start_blocking(VmConfig::new()).expect("start first native VM");
        let second = Vm::start_blocking(VmConfig::new()).expect("start second native VM");
        let first_echo = first
            .node()
            .spawn_service_blocking(ServiceSpec::typed(|| Echo))
            .expect("start first echo service");
        let second_echo = second
            .node()
            .spawn_service_blocking(ServiceSpec::typed(|| Echo).registered(atom("echo")))
            .expect("start second echo service");
        let duplicate = second
            .node()
            .spawn_service_blocking(ServiceSpec::typed(|| Echo).registered(atom("echo")))
            .expect_err("typed services expose registered-name collisions");
        assert!(matches!(
            duplicate,
            SpawnError::AlreadyStarted {
                name,
                existing: RegisteredNameOwner::Pid(pid),
            } if name == atom("echo") && pid == *second_echo.pid()
        ));

        let process_destination = NodeDest::process(first_echo.clone());
        let (process, local_name) = inspect_native_destination(&process_destination);
        assert_eq!(process, Some(&first_echo));
        assert_eq!(local_name, None);

        let echo_name = atom("echo");
        let local_destination = NodeDest::local_name(echo_name.clone());
        let (process, local_name) = inspect_native_destination(&local_destination);
        assert_eq!(process, None);
        assert_eq!(local_name, Some(&echo_name));

        assert_eq!(first_echo.pid(), second_echo.pid());
        assert_eq!(
            first_echo
                .call_blocking(Ping { sequence: 1 }, Duration::from_secs(2))
                .expect("call first service"),
            Pong { sequence: 1 }
        );
        assert_eq!(
            second_echo
                .call_blocking(Ping { sequence: 2 }, Duration::from_secs(2))
                .expect("call second service"),
            Pong { sequence: 2 }
        );

        let cross_vm: Result<Pong, CallError> =
            second
                .node()
                .call_blocking(&first_echo, Ping { sequence: 3 }, Duration::from_secs(2));
        assert!(matches!(
            cross_vm,
            Err(CallError::Destination(
                NodeDestError::ForeignProcessHandle { .. }
            ))
        ));

        assert_eq!(first.stop_blocking(), ShutdownOutcome::Drained);
        assert_eq!(
            second_echo
                .call_blocking(Ping { sequence: 4 }, Duration::from_secs(2))
                .expect("second VM remains live"),
            Pong { sequence: 4 }
        );
        assert_eq!(second.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn named_process_collisions_expose_the_existing_owner() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start native VM");
        let name = atom("one_owner");
        let first = vm
            .node()
            .spawn_process_blocking(
                ProcessSpec::async_task(|mut ctx| async move {
                    let _ = ctx.recv::<Ping>().await;
                    Ok(())
                })
                .registered(name.clone()),
            )
            .expect("start first named process");

        let error = vm
            .node()
            .spawn_process_blocking(
                ProcessSpec::async_task(|_ctx| async { Ok(()) }).registered(name.clone()),
            )
            .expect_err("the same registered name cannot be started twice");

        assert!(matches!(
            error,
            SpawnError::AlreadyStarted {
                name: conflicting,
                existing: RegisteredNameOwner::Pid(pid),
            } if conflicting == name && pid == *first.pid()
        ));
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    #[test]
    fn native_process_unlink_is_idempotent() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("start native VM");
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let target = vm
            .node()
            .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                release_rx.recv().expect("release target");
                Ok(())
            }))
            .expect("start live target");

        let target_pid = target.pid().clone();
        let departed = vm
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(|_ctx| async { Ok(()) }))
            .expect("start a process that exits immediately");
        wait_until(Duration::from_secs(1), || {
            departed
                .summary_blocking()
                .expect("query departed process")
                .is_none()
        });
        let absent = departed.pid().clone();
        vm.node()
            .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
                ctx.unlink(absent)
                    .await
                    .expect("unlinking an absent peer succeeds");
                ctx.unlink(target_pid.clone())
                    .await
                    .expect("unlinking a never-linked live peer succeeds");

                ctx.link(target_pid.clone()).await.expect("link live peer");
                ctx.unlink(target_pid.clone())
                    .await
                    .expect("unlink live peer");
                ctx.unlink(target_pid)
                    .await
                    .expect("repeating unlink succeeds");
                Ok(())
            }))
            .expect("run unlink assertions");

        release_tx.send(()).expect("release target");
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }

    fn driver_has_beam(node: &Node) -> bool {
        let (done, received) = std::sync::mpsc::channel();
        let _reference = node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            // Eval is an independent public isolated driver, available in
            // both feature compositions. Do not infer dependency features.
            let beam = match fiber.eval::<u64, _>(
                "erlang", "length", &[vec![1_u64, 2, 3]], Duration::from_secs(5),
            ) {
                Ok(3) => true,
                Err(sdk::process::FiberEvalError::Unavailable) => false,
                result => panic!("builtin reference driver must return length 3 or typed Unavailable: {result:?}"),
            };
            done.send(beam).unwrap();
            Ok(())
        })).expect("reference Fiber completes its actual driver call");
        received
            .recv_timeout(Duration::from_secs(5))
            .expect("reference driver reports its capability")
    }

    fn assert_generated_length(result: Result<u64, sdk::imports::ImportError>, beam: bool) {
        match (beam, result) {
            (true, Ok(3)) | (false, Err(sdk::imports::ImportError::Unavailable)) => {}
            (beam, result) => {
                panic!("generated import must match reference driver (beam={beam}): {result:?}")
            }
        }
    }

    #[test]
    fn generated_process_import_matches_driver_without_closing_native_homes() {
        let vm = Vm::start_blocking(config()).unwrap();
        let beam = driver_has_beam(vm.node());
        let (done, received) = std::sync::mpsc::channel();
        let asynchronous_done = done.clone();
        let asynchronous = vm
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
                let values = vec![1_u64, 2, 3];
                assert_generated_length(process_imports::length(&mut context, values).await, beam);
                context.send(context.self_pid(), 17_u64).unwrap();
                assert!(matches!(
                    context.recv::<u64>().await,
                    Some(Delivery::Info(17))
                ));
                asynchronous_done.send(context.self_pid()).unwrap();
                Ok(())
            }))
            .unwrap();
        let thread_done = done.clone();
        let threaded = vm
            .node()
            .spawn_process_blocking(ProcessSpec::thread(move |mut context| {
                let thread = std::thread::current().id();
                assert_generated_length(
                    process_imports::length_blocking(&mut context, vec![1, 2, 3]),
                    beam,
                );
                context.send(context.self_pid(), 23_u64).unwrap();
                assert!(matches!(context.recv::<u64>(), Some(Delivery::Info(23))));
                assert_eq!(std::thread::current().id(), thread);
                thread_done.send(context.self_pid()).unwrap();
                Ok(())
            }))
            .unwrap();
        let cooperative_done = done.clone();
        let cooperative = vm
            .node()
            .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                let thread = std::thread::current().id();
                let original = fiber.self_pid();
                assert_generated_length(process_imports::length_fiber(fiber, vec![1, 2, 3]), beam);
                fiber.send(original.clone(), 29_u64).unwrap();
                assert!(matches!(fiber.recv::<u64>(), Delivery::Info(29)));
                assert_eq!(std::thread::current().id(), thread);
                cooperative_done.send(original).unwrap();
                Ok(())
            }))
            .unwrap();
        let completed = [
            received.recv_timeout(Duration::from_secs(5)).unwrap(),
            received.recv_timeout(Duration::from_secs(5)).unwrap(),
            received.recv_timeout(Duration::from_secs(5)).unwrap(),
        ];
        assert_ne!(asynchronous.pid(), threaded.pid());
        assert!(completed.contains(asynchronous.pid()));
        assert!(completed.contains(threaded.pid()));
        assert!(completed.contains(cooperative.pid()));
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
    struct FaultyImportSource(Arc<AtomicUsize>);
    impl Encode for FaultyImportSource {
        fn encode_selected<'build>(
            &self,
            context: &mut sdk::codec::SelectedEncodeContext<'build, '_>,
        ) -> Result<sdk::codec::BuiltTerm<'build>, sdk::codec::RegionSetTermBuildRejection>
        {
            Encode::encode_selected(&7_u64, context)
        }
    }
    impl Drop for FaultyImportSource {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
            panic!("native Fiber import source retirement");
        }
    }
    #[sdk::imports::beam_module("erlang")]
    mod faulty_imports {
        #[import(process)]
        pub(super) fn max(a: FaultyImportSource, b: FaultyImportSource) -> u64;
    }

    #[test]
    fn native_fiber_import_source_fault_keeps_original_system_limit() {
        let vm = Vm::start_blocking(config()).unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let sources = drops.clone();
        let process = vm
            .node()
            .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                assert!(matches!(fiber.recv::<()>(), Delivery::Info(())));
                let _ = faulty_imports::max_fiber(
                    fiber,
                    FaultyImportSource(sources.clone()),
                    FaultyImportSource(sources),
                );
                panic!("original terminal must not resume a failed import");
            }))
            .unwrap();
        let target = process.pid().clone();
        let (armed, armed_rx) = std::sync::mpsc::channel();
        let (reason, reason_rx) = std::sync::mpsc::channel();
        let observer=vm.node().spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            let _monitor=context.monitor(target).await.unwrap();
            context.ready();
            armed.send(()).unwrap();
            while let Some(delivery)=context.recv::<()>().await {
                if let Delivery::Down {reason:source,..}=delivery {
                    let mut session=sdk::codec::OwnedDecodeSession::<Atom>::new(source);
                    let value=loop {match session.resume(64) {
                        sdk::codec::OwnedDecodeProgress::Pending {session:pending,..}=>session=pending,
                        sdk::codec::OwnedDecodeProgress::NeedCapacity {session:pending,request:sdk::codec::OwnedDecodeCapacityRequest::CursorWork(required),..}=>session=pending.reserve_cursor_capacity(required).unwrap_or_else(|_|panic!("scalar reason cursor capacity")),
                        sdk::codec::OwnedDecodeProgress::Ready {value,..}=>break value,
                        _=>panic!("the original terminal reason is one atom"),
                    }};
                    reason.send(value).unwrap();
                    break;
                }
            }
            Ok(())
        })).unwrap();
        armed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        process.send_blocking(()).unwrap();
        assert_eq!(
            reason_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            atom("system_limit")
        );
        assert_eq!(drops.load(Ordering::Relaxed), 2);
        drop((process, observer));
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
    #[derive(Encode, Decode)]
    #[term(tuple)]
    struct ImportCapability {
        beam: bool,
    }
    impl Request for ImportCapability {
        type Reply = Pid;
    }
    struct ImportCapabilityService;
    impl TypedGenServer for ImportCapabilityService {
        type Calls = ImportCapability;
        type Cast = NoMessage;
        type Info = NoMessage;
    }
    impl HandleCall<ImportCapability> for ImportCapabilityService {
        fn handle_call(
            &mut self,
            request: ImportCapability,
            context: &mut SvcCtx<'_>,
        ) -> TypedCallReply<Pid, Self> {
            match process_imports::length_prepare(context, vec![1, 2, 3]) {
                Ok(prepared) => {
                    assert!(request.beam, "native-only preparation must refuse BEAM");
                    TypedCallReply::<_, Self>::import(prepared, |_, result, context| {
                        assert_generated_length(result, true);
                        TypedCallReply::Reply(context.self_pid().clone())
                    })
                }
                Err(error) => {
                    assert_generated_length(Err(error), request.beam);
                    TypedCallReply::Reply(context.self_pid().clone())
                }
            }
        }
    }
    #[test]
    fn generated_service_import_preparation_matches_driver_and_preserves_callback_homes() {
        let vm = Vm::start_blocking(config()).unwrap();
        let beam = driver_has_beam(vm.node());
        let typed = vm
            .node()
            .spawn_service_blocking(ServiceSpec::typed(|| ImportCapabilityService))
            .unwrap();
        let raw = vm
            .node()
            .spawn_service_blocking(ServiceSpec::gen_server::<RawHibernatingCounter>(
                EtfTerm::SmallInteger(0),
            ))
            .unwrap();
        for _ in 0..2 {
            assert_eq!(
                typed
                    .call_blocking(ImportCapability { beam }, Duration::from_secs(5))
                    .unwrap(),
                *typed.pid()
            );
            assert_eq!(
                raw.call_blocking(ImportCapability { beam }, Duration::from_secs(5))
                    .unwrap(),
                *raw.pid()
            );
        }
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
}
