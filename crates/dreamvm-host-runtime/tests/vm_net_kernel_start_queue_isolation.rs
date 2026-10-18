//! Original admitted distribution children retain VM-qualified transport queues.
#![cfg(feature = "beam")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifTable, NetKernelStartReq};
use dreamvm_host_runtime::install_compiled_native_child_factories;
use dreamvm_node_substrate::ResidentHostEffects;
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{RunResult, Scheduler, SchedulerId, SchedulerSet};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid as DreamPid};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(5);

fn atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("atom"))
}

fn bare_scheduler(runtime: &tokio::runtime::Runtime) -> Scheduler {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let scheduler = Scheduler::new(AtomTable::default(), bifs).expect("qualified VM");
    install_compiled_native_child_factories(&scheduler, runtime.handle());
    scheduler
}

fn scheduler(runtime: &tokio::runtime::Runtime) -> Scheduler {
    let mut scheduler = bare_scheduler(runtime);
    load_cookie_sync_stand_in(&mut scheduler);
    scheduler
}

/// The admitted child synchronizes the cookie through `auth:sync_cookie/0`
/// before it reports readiness. This bare VM runs no kernel auth server, so
/// load the one-function stand-in; the test still drives the real child
/// factory, transport queue and original requester.
fn load_cookie_sync_stand_in(scheduler: &mut Scheduler) {
    let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("auth"))
        .expect("auth stand-in parses");
    let module = dreamvm_ir::lower(&parsed, &BifTable::new()).expect("auth stand-in lowers");
    let activated = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("auth stand-in activates");
    scheduler.register_module(activated);
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("original child executor")
}

fn spawn_start_caller(scheduler: &mut Scheduler, name: &str) -> DreamPid {
    // Run the committed ordinary-apply bridge, not a hand-authored BIF call.
    // The built-in factory owns actual seating, parent linkage and init ack.
    let module_name = scheduler
        .atom_table()
        .intern("dreamvm_native_apply")
        .unwrap();
    let module = scheduler
        .acquire_current_dispatch_module(&module_name)
        .expect("embedded BEAM apply module");
    let function = scheduler.atom_table().intern("apply").unwrap();
    let init = EtfTerm::Tuple(vec![
        atom(name),
        atom("shortnames"),
        EtfTerm::Integer(60_000),
        EtfTerm::Integer(4),
        atom("true"),
        atom("false"),
        atom("erl_epmd"),
    ]);
    let arguments = EtfTerm::List {
        elements: vec![atom("dreamvm_net_kernel"), init, atom("net_kernel")],
        tail: Box::new(EtfTerm::Nil),
    };
    let entry = scheduler
        .prepare_selected_direct_entry(
            function,
            &[atom("dreamvm"), atom("spawn_native"), arguments],
        )
        .expect("original caller arguments");
    scheduler.spawn_activated_module(module, entry, SpawnOpts::default())
}

fn drive_until_request(
    scheduler: &mut Scheduler,
    runtime: &tokio::runtime::Runtime,
    caller: &DreamPid,
) -> NetKernelStartReq {
    let queue = scheduler.net_kernel_start_queue();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        runtime.block_on(tokio::task::yield_now());
        let result = scheduler.run_one();
        assert!(
            !matches!(result, RunResult::Exited(ref pid, _, _) if pid == caller),
            "original requester exited before actual child transport admission: {result:?}"
        );
        let mut requests = dreamvm_bif_erlang::drain_net_kernel_start_requests(&queue);
        if !requests.is_empty() {
            assert_eq!(requests.len(), 1, "one original child requests once");
            let request = requests.pop().unwrap();
            assert!(
                request
                    .child
                    .local_parts(scheduler.vm_identity_domain())
                    .is_some()
            );
            let effects = ResidentHostEffects::try_bind_current(
                scheduler.host_op_sender(),
                request.child.clone(),
            )
            .expect("exact admitted child generation");
            assert_eq!(effects.generation(), request.generation);
            assert!(!request.lifecycle.is_stopping());
            // Without the original reply, no successful startup terminal exists.
            assert_eq!(
                scheduler.test_with_resident(caller, |process| process.status.clone()),
                Some(ProcessStatus::TrapWaiting),
                "actual child initialization suspends its original requester",
            );
            return request;
        }
        assert!(
            Instant::now() < deadline,
            "original child did not request transport"
        );
    }
}

fn drive_until_exit(
    scheduler: &mut Scheduler,
    runtime: &tokio::runtime::Runtime,
    caller: &DreamPid,
) -> OwnedTerm {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        runtime.block_on(tokio::task::yield_now());
        if let RunResult::Exited(pid, _, value) = scheduler.run_one()
            && &pid == caller
        {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "original requester did not resume"
        );
    }
}

fn assert_ok_pid(result: &OwnedTerm, expected: &DreamPid) {
    struct OkPid<'a> {
        expected: &'a DreamPid,
        next: usize,
    }
    impl OwnedTermVisitor for OkPid<'_> {
        type Error = ();
        fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), ()> {
            let valid = match (self.next, event) {
                (0, OwnedTermVisitEvent::BeginTuple { arity: 2 }) => true,
                (1, OwnedTermVisitEvent::Atom(atom)) => atom.as_str() == "ok",
                (2, OwnedTermVisitEvent::Pid(pid)) => &pid == self.expected,
                (3, OwnedTermVisitEvent::End) => true,
                _ => false,
            };
            if !valid {
                return Err(());
            }
            self.next += 1;
            Ok(())
        }
    }
    let mut visitor = OkPid { expected, next: 0 };
    result
        .clone()
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("expected exact {{ok, Pid}} result"));
    assert_eq!(visitor.next, 4);
}

#[test]
fn admitted_starts_and_replies_stay_with_their_exact_vm() {
    let runtime = runtime();
    let mut a = scheduler(&runtime);
    let mut b = scheduler(&runtime);
    let caller_a = spawn_start_caller(&mut a, "queue_a");
    let caller_b = spawn_start_caller(&mut b, "queue_b");
    assert_eq!(caller_a.to_erly(), caller_b.to_erly());
    let queue_a = a.net_kernel_start_queue();
    let queue_b = b.net_kernel_start_queue();
    assert!(!Arc::ptr_eq(&queue_a, &queue_b));
    let request_a = drive_until_request(&mut a, &runtime, &caller_a);
    let request_b = drive_until_request(&mut b, &runtime, &caller_b);
    assert_eq!(request_a.name, "queue_a");
    assert_eq!(request_b.name, "queue_b");
    assert_eq!(request_a.child.to_erly(), request_b.child.to_erly());
    assert!(
        ResidentHostEffects::try_bind_current(b.host_op_sender(), request_a.child.clone()).is_err()
    );
    assert!(
        ResidentHostEffects::try_bind_current(a.host_op_sender(), request_b.child.clone()).is_err()
    );
    let child_a = request_a.child.clone();
    let child_b = request_b.child.clone();
    request_a
        .reply
        .send(Ok(child_a.clone()))
        .expect("original A readiness");
    assert_ok_pid(&drive_until_exit(&mut a, &runtime, &caller_a), &child_a);
    let pending_b = b.run_one();
    assert!(!matches!(pending_b, RunResult::Exited(ref pid, _, _) if pid == &caller_b));
    assert_eq!(
        b.test_with_resident(&caller_b, |process| process.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "A readiness must not resume B behind its original pending reply",
    );
    request_b
        .reply
        .send(Ok(child_b.clone()))
        .expect("original B readiness");
    assert_ok_pid(&drive_until_exit(&mut b, &runtime, &caller_b), &child_b);
    queue_a.close();
    queue_b.close();
    a.net_kernel_stop_queue().close();
    b.net_kernel_stop_queue().close();
}

#[test]
fn siblings_share_the_queue_and_recreated_vms_do_not() {
    let runtime = runtime();
    let a = scheduler(&runtime);
    let queue = a.net_kernel_start_queue();
    let sibling = a.new_sibling(SchedulerId(2));
    assert!(Arc::ptr_eq(&queue, &sibling.net_kernel_start_queue()));
    drop(sibling);
    drop(a);
    let recreated = scheduler(&runtime);
    assert!(!Arc::ptr_eq(&queue, &recreated.net_kernel_start_queue()));
}

#[test]
fn sibling_child_suspends_and_resumes_through_the_shared_queue() {
    let runtime = runtime();
    let primary = scheduler(&runtime);
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| 1));
    let mut schedulers = set.into_schedulers();
    let caller = spawn_start_caller(&mut schedulers[1], "queue_sibling");
    assert!(schedulers[1].test_contains_resident(&caller));
    assert!(!schedulers[0].test_contains_resident(&caller));
    assert!(Arc::ptr_eq(
        &schedulers[0].net_kernel_start_queue(),
        &schedulers[1].net_kernel_start_queue()
    ));
    let request = drive_until_request(&mut schedulers[1], &runtime, &caller);
    assert_eq!(request.name, "queue_sibling");
    assert!(schedulers[1].test_contains_resident(&request.child));
    assert!(!schedulers[0].test_contains_resident(&request.child));
    let effects = ResidentHostEffects::try_bind_current(
        schedulers[0].host_op_sender(),
        request.child.clone(),
    )
    .expect("primary transport owner binds same VM child");
    assert_eq!(effects.generation(), request.generation);
    let child = request.child.clone();
    request
        .reply
        .send(Ok(child.clone()))
        .expect("original sibling readiness");
    assert_ok_pid(
        &drive_until_exit(&mut schedulers[1], &runtime, &caller),
        &child,
    );
    schedulers[0].net_kernel_start_queue().close();
    schedulers[0].net_kernel_stop_queue().close();
}

/// OTP's `start_protos` synchronizes the cookie through `auth:sync_cookie/0`.
/// When that call cannot be resolved the call raises `undef`, `net_kernel`
/// fails to start and the original requester receives an error. It must not
/// wait forever on a child that already died of the exception.
#[test]
fn an_unresolvable_cookie_sync_fails_the_admitted_start_instead_of_hanging() {
    let runtime = runtime();
    let mut scheduler = bare_scheduler(&runtime);
    let caller = spawn_start_caller(&mut scheduler, "queue_missing_auth");
    let request = drive_until_request(&mut scheduler, &runtime, &caller);
    let child = request.child.clone();
    request
        .reply
        .send(Ok(child))
        .expect("original readiness reaches the admitted child");

    let result = drive_until_exit(&mut scheduler, &runtime, &caller);

    assert!(
        starts_with_error_tuple(&result),
        "a start whose cookie sync is undefined must answer {{error, _}}, got {result:?}"
    );
}

fn starts_with_error_tuple(result: &OwnedTerm) -> bool {
    struct Head {
        seen: usize,
        is_error: bool,
    }
    impl OwnedTermVisitor for Head {
        type Error = ();
        fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), ()> {
            match (self.seen, event) {
                (0, OwnedTermVisitEvent::BeginTuple { arity: 2 }) => {}
                (1, OwnedTermVisitEvent::Atom(atom)) => self.is_error = atom.as_str() == "error",
                (1, _) | (0, _) => return Err(()),
                _ => {}
            }
            self.seen += 1;
            Ok(())
        }
    }
    let mut head = Head {
        seen: 0,
        is_error: false,
    };
    let _ = result.clone().visit_consuming(&mut head);
    head.is_error
}
