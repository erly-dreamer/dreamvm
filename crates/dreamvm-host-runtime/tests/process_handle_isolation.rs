//! Off-VM process handles keep colliding local pid values attached to one VM.

use dreamvm_host_runtime::ServiceContext as SvcCtx;

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    CallError, Child, DetachedReplyError, HandleCall, IntoNodeDest, NoMessage, NodeDest,
    NodeDestError, ProcessSpec, RestartType, SchedulerRuntime, ServiceSpec, SpawnError, SpecError,
    SupervisorChildStartError, SupervisorOperationError, SupervisorSpec, SupervisorStartError,
    TypedCallReply, TypedGenServer, calls,
};
use dreamvm_messaging::{Delivery, ProcessEffectError, ReplyScopeError, Request};
use dreamvm_nif::{Decode, Encode};
use dreamvm_sched::Scheduler;
use erly_symbols::{Atom, Pid};

const CALL_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Add(i64);

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Get;

struct Counter(i64);

fn counter_spec() -> ServiceSpec {
    ServiceSpec::typed(|| Counter(0)).registered(atom("counter"))
}

impl TypedGenServer for Counter {
    type Calls = calls![Add, Get];
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Add> for Counter {
    fn handle_call(&mut self, request: Add, _: &mut SvcCtx<'_>) -> TypedCallReply<i64> {
        self.0 += request.0;
        TypedCallReply::Reply(self.0)
    }
}

impl HandleCall<Get> for Counter {
    fn handle_call(&mut self, _request: Get, _: &mut SvcCtx<'_>) -> TypedCallReply<i64> {
        TypedCallReply::Reply(self.0)
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid atom")
}

fn runtime() -> SchedulerRuntime {
    #[cfg(feature = "beam")]
    let scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    #[cfg(not(feature = "beam"))]
    let scheduler = Scheduler::new();
    SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts")
}

fn colliding_counters() -> (
    SchedulerRuntime,
    SchedulerRuntime,
    dreamvm_host_runtime::ProcessHandle,
    dreamvm_host_runtime::ProcessHandle,
) {
    let vm_a = runtime();
    let vm_b = runtime();
    let process_a = vm_a
        .node()
        .spawn_service_blocking(counter_spec())
        .expect("spawn A counter");
    let process_b = vm_b
        .node()
        .spawn_service_blocking(counter_spec())
        .expect("spawn B counter");
    assert_eq!(
        process_a.erly_pid(),
        process_b.erly_pid(),
        "independent VMs must exercise an equal raw-pid collision"
    );
    assert_eq!(
        process_a.pid(),
        process_b.pid(),
        "pid equality follows the BEAM value even when local authority differs"
    );
    assert!(
        process_a.pid().exact_local_identity_key() != process_b.pid().exact_local_identity_key(),
        "colliding BEAM values must retain distinct VM-local authority"
    );
    (vm_a, vm_b, process_a, process_b)
}

fn assert_foreign_parent(error: SpawnError, expected: &Pid) {
    match error {
        SpawnError::ForeignProcessHandle { pid } => assert_eq!(&pid, expected),
        other => panic!("expected ForeignProcessHandle, got {other:?}"),
    }
}

fn idle_async_spec(
    parent: dreamvm_host_runtime::ProcessHandle,
) -> ProcessSpec<dreamvm_host_runtime::home::AsyncTask> {
    ProcessSpec::async_task(|mut ctx| async move {
        ctx.ready();
        while ctx.recv::<NoMessage>().await.is_some() {}
        Ok(())
    })
    .link_to_parent(parent)
}

#[test]
fn colliding_pids_never_cross_vm_process_handles() {
    let vm_a = runtime();
    let vm_b = runtime();
    let node_a = vm_a.node().clone();
    let node_a_clone = node_a.clone();
    let node_b = vm_b.node().clone();

    assert_eq!(node_a, node_a_clone);
    assert_ne!(node_a, node_b);
    assert_eq!(node_a.name().as_str(), "nonode@nohost");
    assert_eq!(
        format!("{node_a:?}"),
        "Node { name: \"nonode@nohost\", .. }"
    );

    // Node owns mutable routing machinery, but its Eq and Hash implementations
    // observe only the opaque identity of its shared VM domain.
    #[allow(clippy::mutable_key_type)]
    let nodes = HashSet::from([node_a, node_a_clone, node_b]);
    assert_eq!(nodes.len(), 2);

    let process_a = vm_a
        .node()
        .spawn_service_blocking(counter_spec())
        .expect("spawn A counter");
    let process_b = vm_b
        .node()
        .spawn_service_blocking(counter_spec())
        .expect("spawn B counter");

    assert_eq!(
        process_a.erly_pid(),
        process_b.erly_pid(),
        "independent nonode pid spaces must exercise the canonical collision"
    );
    assert_eq!(
        process_a.pid(),
        process_b.pid(),
        "pid equality follows the BEAM value even when local authority differs"
    );
    assert!(
        process_a.pid().exact_local_identity_key() != process_b.pid().exact_local_identity_key(),
        "colliding BEAM values must retain distinct VM-local authority"
    );
    let process_a_clone = process_a.clone();
    assert_eq!(process_a, process_a_clone);
    assert_ne!(process_a, process_b);

    // ProcessHandle owns mutable routing machinery, but its Eq and Hash
    // implementations observe only its immutable pid and VM-scope identity.
    #[allow(clippy::mutable_key_type)]
    let mut handles = HashSet::new();
    assert!(handles.insert(process_a.clone()));
    assert!(!handles.insert(process_a_clone));
    assert!(handles.insert(process_b.clone()));
    assert_eq!(handles.len(), 2);

    let destination_a = NodeDest::process(process_a.clone());
    let destination_a_clone = destination_a.clone();
    let destination_b = NodeDest::process(process_b.clone());
    assert_eq!(destination_a, destination_a_clone);
    assert_ne!(destination_a, destination_b);
    #[allow(clippy::mutable_key_type)]
    let destinations = HashSet::from([destination_a, destination_a_clone, destination_b]);
    assert_eq!(destinations.len(), 2);

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        let encoded = dreamvm_nif::encode_to_term(&process_a);
        assert_eq!(
            encoded.as_pid().expect("handle encodes as pid"),
            process_a.pid()
        );
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        let recipe = dreamvm_nif::SelectedEncodeRecipe::try_from_borrowed(&process_a)
            .unwrap_or_else(|_| panic!("a process handle must encode through its pid"));
        let (roles, _plan) = recipe.into_parts();
        assert!(
            roles.is_empty(),
            "a pid identity must not introduce an owned graph role"
        );
    }
    assert_eq!(
        process_a
            .call_blocking(Add(7), CALL_TIMEOUT)
            .expect("call A"),
        7
    );
    let explicitly_bound = vm_a
        .node()
        .try_assume_pid_scope(process_a.erly_pid())
        .expect("the projected PID came from this VM");
    assert_eq!(
        explicitly_bound
            .call_blocking(Get, CALL_TIMEOUT)
            .expect("bound A"),
        7
    );

    let cross: Result<i64, CallError> =
        vm_b.node()
            .call_blocking(&process_a, Add(100), CALL_TIMEOUT);
    assert!(matches!(
        cross,
        Err(CallError::Destination(
            NodeDestError::ForeignProcessHandle { .. }
        ))
    ));
    assert_eq!(
        process_b.call_blocking(Get, CALL_TIMEOUT).expect("read B"),
        0,
        "rejecting A's handle must happen before B's colliding process receives"
    );
    let outcomes = vm_b.node().multi_call_blocking::<Add>(
        vec![process_a.clone().into_node_dest()],
        Add(100),
        std::time::Duration::from_millis(20),
    );
    assert_eq!(outcomes.len(), 1);
    assert!(matches!(
        outcomes[0].result(),
        Err(CallError::Destination(
            NodeDestError::ForeignProcessHandle { .. }
        ))
    ));
    assert_eq!(
        process_b
            .call_blocking(Get, CALL_TIMEOUT)
            .expect("read B again"),
        0
    );

    drop(vm_a);
    let vm_c = runtime();
    let process_c = vm_c
        .node()
        .spawn_service_blocking(counter_spec())
        .expect("spawn recreated counter");
    assert_eq!(process_a.erly_pid(), process_c.erly_pid());
    assert_eq!(
        process_a.pid(),
        process_c.pid(),
        "recreated non-distributed VMs can mint the same BEAM pid value"
    );
    assert!(
        process_a.pid().exact_local_identity_key() != process_c.pid().exact_local_identity_key(),
        "a recreated VM must never inherit the old VM's local authority"
    );

    let stale: Result<i64, CallError> =
        vm_c.node().call_blocking(process_a, Add(100), CALL_TIMEOUT);
    assert!(matches!(
        stale,
        Err(CallError::Destination(
            NodeDestError::ForeignProcessHandle { .. }
        ))
    ));
    assert_eq!(
        process_c.call_blocking(Get, CALL_TIMEOUT).expect("read C"),
        0
    );
    assert_eq!(
        process_c
            .call_blocking(Add(3), CALL_TIMEOUT)
            .expect("call C"),
        3
    );
}

#[test]
fn checked_pid_scope_rejects_invalid_current_local_identity() {
    let vm = runtime();
    let invalid = Pid::new(atom("nonode@nohost"), 1 << 28, 0, 0);

    assert_eq!(
        vm.node().try_assume_pid_scope(invalid).unwrap_err(),
        dreamvm_term::IdentityClassificationError::PidNumberOutOfRange
    );
}

#[test]
fn checked_pid_scope_preserves_an_ordinary_remote_as_external() {
    let vm = runtime();
    let remote = Pid::new(atom("peer@host"), 7, 0, 3);
    let handle = vm
        .node()
        .try_assume_pid_scope(remote.clone())
        .expect("a well-formed remote PID imports as external");

    assert_eq!(handle.erly_pid(), remote);
    assert!(
        !handle.pid().is_internal(),
        "the remote PID must not gain local VM authority"
    );
}

#[test]
fn same_vm_pid_import_cannot_authorize_a_spawn_link() {
    let vm = runtime();
    let parent = vm
        .node()
        .spawn_service_blocking(counter_spec())
        .expect("the exact parent starts");
    let address_only = vm
        .node()
        .try_assume_pid_scope(parent.erly_pid())
        .expect("the live local PID imports as an address");
    let body_calls = Arc::new(AtomicUsize::new(0));
    let body_calls_by_child = Arc::clone(&body_calls);
    let child_name = atom("unverified_link_child");
    let error = vm
        .node()
        .spawn_process_blocking(
            ProcessSpec::thread(move |_ctx| {
                body_calls_by_child.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .registered(child_name.clone())
            .link_to_parent(address_only),
        )
        .expect_err("a PID-imported handle has no lifecycle-link authority");
    assert!(matches!(
        error,
        SpawnError::UnverifiedProcessHandle { pid } if pid == parent.erly_pid()
    ));
    assert_eq!(
        body_calls.load(Ordering::SeqCst),
        0,
        "rejection happens before child construction"
    );

    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let replacement = vm
        .node()
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                release_rx.recv().expect("the test releases the child");
                Ok(())
            })
            .registered(child_name),
        )
        .expect("rejection leaves the name and child admission available");
    release_tx
        .send(())
        .expect("the replacement child remains live");
    drop(replacement);
}

#[test]
fn foreign_link_parent_is_rejected_before_every_direct_process_home_spawn() {
    let (_vm_a, vm_b, foreign_parent, local_collision) = colliding_counters();
    let expected = foreign_parent.erly_pid();

    let error = vm_b
        .node()
        .spawn_process_blocking(idle_async_spec(foreign_parent.clone()))
        .expect_err("async home must reject a foreign link parent");
    assert_foreign_parent(error, &expected);

    let error = vm_b
        .node()
        .spawn_process_blocking(
            ProcessSpec::thread(|_ctx| Ok(())).link_to_parent(foreign_parent.clone()),
        )
        .expect_err("thread home must reject a foreign link parent");
    assert_foreign_parent(error, &expected);

    let error = vm_b
        .node()
        .spawn_process_blocking(
            ProcessSpec::fiber(|_fiber| Ok(())).link_to_parent(foreign_parent.clone()),
        )
        .expect_err("fiber home must reject a foreign link parent");
    assert_foreign_parent(error, &expected);

    let async_runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let error = async_runtime
        .block_on(vm_b.node().spawn_process(idle_async_spec(foreign_parent)))
        .expect_err("async spawn API must reject a foreign link parent");
    assert_foreign_parent(error, &expected);

    assert_eq!(
        local_collision
            .call_blocking(Get, CALL_TIMEOUT)
            .expect("colliding process remains reachable"),
        0,
        "rejection must not link or otherwise touch the equal pid in VM B"
    );
}

#[test]
fn supervisor_initial_and_nested_children_reject_foreign_link_parents() {
    let (_vm_a, vm_b, foreign_parent, local_collision) = colliding_counters();
    let expected = foreign_parent.erly_pid();

    let direct_parent = foreign_parent.clone();
    let direct = Child::process(atom("foreign_child"), move || {
        idle_async_spec(direct_parent.clone())
    });
    let error = vm_b
        .node()
        .spawn_supervisor_blocking(SupervisorSpec::new().child(direct))
        .expect_err("root supervisor must reject a foreign child parent");
    match error {
        SpecError::StartFailed {
            source:
                SupervisorStartError::InitialChild {
                    id,
                    source:
                        SupervisorChildStartError::Spawn {
                            source: SpawnError::ForeignProcessHandle { pid },
                        },
                },
        } => {
            assert_eq!(id, atom("foreign_child"));
            assert_eq!(pid, expected);
        }
        other => panic!("unexpected root supervisor error: {other:?}"),
    }

    let nested_parent = foreign_parent;
    let nested_child = Child::process(atom("nested_foreign_child"), move || {
        idle_async_spec(nested_parent.clone())
    });
    let nested = Child::supervisor(
        atom("nested_supervisor"),
        SupervisorSpec::new().child(nested_child),
    );
    let error = vm_b
        .node()
        .spawn_supervisor_blocking(SupervisorSpec::new().child(nested))
        .expect_err("nested supervisor must retain the VM scope check");
    match error {
        SpecError::StartFailed {
            source:
                SupervisorStartError::InitialChild {
                    id: outer_id,
                    source:
                        SupervisorChildStartError::NestedSupervisor {
                            source: nested_source,
                        },
                },
        } => {
            assert_eq!(outer_id, atom("nested_supervisor"));
            match *nested_source {
                SupervisorStartError::InitialChild {
                    id,
                    source:
                        SupervisorChildStartError::Spawn {
                            source: SpawnError::ForeignProcessHandle { pid },
                        },
                } => {
                    assert_eq!(id, atom("nested_foreign_child"));
                    assert_eq!(pid, expected);
                }
                other => panic!("unexpected nested startup source: {other:?}"),
            }
        }
        other => panic!("unexpected nested supervisor error: {other:?}"),
    }

    assert_eq!(
        local_collision
            .call_blocking(Get, CALL_TIMEOUT)
            .expect("colliding process remains reachable"),
        0
    );
}

#[test]
fn dynamic_and_restart_factories_validate_each_fresh_process_spec() {
    let (_vm_a, vm_b, foreign_parent, local_collision) = colliding_counters();
    let expected = foreign_parent.erly_pid();
    let local_parent = vm_b
        .node()
        .spawn_process_blocking(
            ProcessSpec::async_task(|mut ctx| async move {
                ctx.ready();
                while ctx.recv::<NoMessage>().await.is_some() {}
                Ok(())
            })
            .trap_exit(true),
        )
        .expect("spawn a local trapping link parent");
    let supervisor = vm_b
        .node()
        .spawn_supervisor_blocking(SupervisorSpec::new())
        .expect("spawn empty supervisor");
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        let recipe = dreamvm_nif::SelectedEncodeRecipe::try_from_borrowed(&supervisor)
            .unwrap_or_else(|_| panic!("a supervisor handle must delegate to its process pid"));
        let (roles, _plan) = recipe.into_parts();
        assert!(
            roles.is_empty(),
            "supervisor control authority must not enter the encoded value"
        );
    }

    let dynamic_parent = foreign_parent.clone();
    let dynamic = Child::process(atom("dynamic_foreign"), move || {
        idle_async_spec(dynamic_parent.clone())
    });
    let error = supervisor
        .start_child_blocking(dynamic)
        .expect_err("dynamic start must reject the foreign parent");
    match error {
        SupervisorOperationError::StartFailed {
            id,
            source:
                SupervisorChildStartError::Spawn {
                    source: SpawnError::ForeignProcessHandle { pid },
                },
        } => {
            assert_eq!(id, atom("dynamic_foreign"));
            assert_eq!(pid, expected);
        }
        other => panic!("unexpected dynamic child error: {other:?}"),
    }

    let starts = Arc::new(AtomicUsize::new(0));
    let restart_starts = Arc::clone(&starts);
    let restart_local = local_parent.clone();
    let restart_foreign = foreign_parent;
    let restart_child = Child::process(atom("restart_scope"), move || {
        let parent = if restart_starts.fetch_add(1, Ordering::SeqCst) == 0 {
            restart_local.clone()
        } else {
            restart_foreign.clone()
        };
        idle_async_spec(parent)
    })
    .restart(RestartType::Permanent);
    let running = supervisor
        .start_child_blocking(restart_child)
        .expect("first factory result uses VM B's local parent");
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    supervisor
        .terminate_child_blocking(atom("restart_scope"))
        .expect("stop the first child");
    let error = supervisor
        .restart_child_blocking(atom("restart_scope"))
        .expect_err("restart must validate the newly built process spec");
    match error {
        SupervisorOperationError::StartFailed {
            id,
            source:
                SupervisorChildStartError::Spawn {
                    source: SpawnError::ForeignProcessHandle { pid },
                },
        } => {
            assert_eq!(id, atom("restart_scope"));
            assert_eq!(pid, expected);
        }
        other => panic!("unexpected restart error: {other:?}"),
    }
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    assert!(
        running
            .summary_blocking()
            .expect("query stopped child")
            .is_none()
    );
    assert_eq!(
        local_collision
            .call_blocking(Get, CALL_TIMEOUT)
            .expect("equal pid in VM B remains alive"),
        0
    );
}

#[test]
fn detached_reply_capabilities_remain_bound_to_their_vm() {
    let vm_a = runtime();
    let vm_b = runtime();
    let node_a = vm_a.node().clone();
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    let server = node_a
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                while let Some(delivery) = ctx.recv::<Add>().await {
                    if let Delivery::Call { from, .. } = delivery {
                        reply_tx.send(from).expect("hand reply to detached work");
                    }
                }
                Ok(())
            })
            .registered(atom("reply_scope_server")),
        )
        .expect("spawn reply-scope server");

    let foreign_call = {
        let node = node_a.clone();
        let server = server.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("call runtime");
            runtime.block_on(node.call(&server, Add(7), std::time::Duration::from_millis(50)))
        })
    };
    let foreign_reply = reply_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("server exposes first reply capability");
    assert!(matches!(
        vm_b.node().reply_blocking(foreign_reply, 7_i64),
        Err(DetachedReplyError::Scope(ReplyScopeError::ForeignVm))
    ));
    assert!(matches!(
        foreign_call.join().expect("foreign call thread"),
        Err(CallError::Timeout)
    ));

    let (cross_tx, cross_rx) = tokio::sync::oneshot::channel();
    let (cross_result_tx, cross_result_rx) = std::sync::mpsc::channel();
    vm_b.node()
        .spawn_process_blocking(
            ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                let reply = cross_rx.await.expect("receive foreign reply capability");
                cross_result_tx
                    .send(ctx.reply(reply, 8_i64))
                    .expect("report context reply result");
                Ok(())
            })
            .registered(atom("foreign_reply_context")),
        )
        .expect("spawn foreign reply context");
    let context_call = {
        let node = node_a.clone();
        let server = server.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("call runtime");
            runtime.block_on(node.call(&server, Add(8), std::time::Duration::from_millis(50)))
        })
    };
    let context_reply = reply_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("server exposes context reply capability");
    assert!(
        cross_tx.send(context_reply).is_ok(),
        "send capability to foreign process context"
    );
    assert!(matches!(
        cross_result_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("foreign context reports reply result"),
        Err(ProcessEffectError::ReplyScope(ReplyScopeError::ForeignVm))
    ));
    assert!(matches!(
        context_call.join().expect("context call thread"),
        Err(CallError::Timeout)
    ));

    let local_call = {
        let node = node_a.clone();
        let server = server.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("call runtime");
            runtime.block_on(node.call(&server, Add(9), std::time::Duration::from_secs(5)))
        })
    };
    let local_reply = reply_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("server exposes second reply capability");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("detached reply runtime")
        .block_on(node_a.reply(local_reply, 9_i64))
        .expect("originating node accepts detached reply asynchronously");
    assert_eq!(
        local_call
            .join()
            .expect("local call thread")
            .expect("local reply arrives"),
        9
    );

    let late_call = {
        let node = node_a.clone();
        let server = server.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("call runtime");
            runtime.block_on(node.call(&server, Add(10), std::time::Duration::from_millis(50)))
        })
    };
    let late_reply = reply_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("server exposes late reply capability");
    assert!(matches!(
        late_call.join().expect("late call thread"),
        Err(CallError::Timeout)
    ));
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("late reply runtime")
        .block_on(node_a.reply(late_reply, 10_i64))
        .expect("a reply to a spent alias is accepted and dropped");
}
