//! Live wiring for the `busy_dist_port` system_monitor trigger (busy_port
//! chunks 4-5, the distribution-send leg).
//!
//! The distribution-send analogue of the local-port `busy_port` drain: a local
//! process that drives a peer's outbound distribution queue over `+zdbbl`
//! (recorded on the dist side by
//! `dreamvm_distribution::PeerConnection::take_busy_dist_suspends`, routed to
//! the scheduler as a [`DistEvent::BusyDistPort`]) gets a
//! `{monitor, SusPid, busy_dist_port, DistPort}` delivered to the
//! `system_monitor` process, but only when the monitor has the
//! `busy_dist_port` flag set.
//!
//! OTP: `erts/emulator/beam/dist.c:3746` (`monitor_busy_dist_port(ctx->c_p,
//! cid)` on the busy up-crossing, gated on
//! `erts_system_monitor_busy_dist_port_cnt`) ->
//! `erl_trace.c:1942-1948` (`monitor_generic(p, am_busy_dist_port, spec)` ->
//! `TUPLE4(am_monitor, p->common.id, am_busy_dist_port, cid)`).
//!
//! These tests enqueue the scheduler's selected distribution ingress (not through a
//! real 2-node link, which is headless-hard) so the queue/watermark/suspend
//! model at the dist chokepoint, proven in
//! `dreamvm_distribution::dist_out_queue`'s unit tests, meets the scheduler's
//! monitor-delivery leg deterministically. Together they cover the full path:
//! oversized send -> busy edge -> recorded suspend -> `BusyDistPort` event ->
//! OTP-shaped monitor message.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::lower;
use dreamvm_process::SpawnOpts;
use dreamvm_resources::DistEvent;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{
    OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid as DreamPid, Port as DreamPort,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use std::sync::Arc;

fn make_scheduler() -> Scheduler {
    {
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock")
    }
}

fn owned_pid(sched: &mut Scheduler, identity: DreamPid) -> OwnedTerm {
    let coroutine = dreamvm_fiber::TestCoroutine::new(move |_yielder, ()| {
        dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(move |builder| {
            let value = builder.pid(identity)?;
            builder.select_result(value)
        }))
    });
    let pid = dreamvm_sched::fiber::spawn_fiber(
        sched,
        dreamvm_fiber::FiberFuture::new(coroutine, "route-pid-input".to_owned()),
    );
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(exited, dreamvm_sched::SchedulerExitReason::Normal, value)
                if exited == pid =>
            {
                return value;
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("PID producer raised: {error:?}")
            }
            _ => {}
        }
    }
    panic!("PID producer exceeded 2000 slots")
}
fn route_call(sched: &mut Scheduler, name: &str, args: Vec<OwnedTerm>) -> OwnedTerm {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "runtime_authority_routes",
    ))
    .unwrap();
    let module = dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = sched.activate_portable_module(Arc::new(module)).unwrap();
    let function = sched.atom_table().intern(name).unwrap();
    let pid =
        sched.spawn_activated_module(module, EntryPoint { function, args }, SpawnOpts::default());
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(exited, dreamvm_sched::SchedulerExitReason::Normal, value)
                if exited == pid =>
            {
                return value;
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("{name} raised: {error:?}")
            }
            _ => {}
        }
    }
    panic!("route producer {name} exceeded 2000 slots")
}
fn take_messages(sched: &mut Scheduler, pid: &DreamPid) -> Vec<OwnedTerm> {
    assert!(sched.test_with_resident_ops(|ops| ops.reset_receive_save(pid)));
    let mut messages = Vec::new();
    for _ in 0..50_000 {
        match sched.test_take_mailbox_message(pid) {
            Ok(Some(message)) => messages.push(message),
            Ok(None) => return messages,
            Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(failure) => panic!("mailbox detach failed: {failure:?}"),
        }
    }
    panic!("mailbox detach exceeded 50000 steps")
}
fn load_erlang(sched: &mut Scheduler) {
    let repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang")).unwrap();
    let module = dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).unwrap();
    sched.activate_portable_module(Arc::new(module)).unwrap();
}

fn spawn_and_arm_monitor(sched: &mut Scheduler, flag: &str) -> DreamPid {
    load_erlang(sched);
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("waiting_suspend"))
        .unwrap();
    let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = sched.activate_portable_module(Arc::new(module)).unwrap();
    let function = sched.atom_table().intern("watched").unwrap();
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if matches!(sched.run_one(), RunResult::Drained) {
            break;
        }
    }
    let target = owned_pid(sched, pid.clone());
    drop(route_call(
        sched,
        "monitor",
        vec![
            target,
            OwnedTerm::portable_atom(Atom::from_utf8(flag.as_bytes()).unwrap()),
        ],
    ));
    pid
}
#[derive(Default)]
struct MonitorIdentities {
    pid: Option<DreamPid>,
    port: Option<DreamPort>,
}
impl OwnedTermVisitor for MonitorIdentities {
    type Error = core::convert::Infallible;
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::Pid(pid) => self.pid = Some(pid),
            OwnedTermVisitEvent::Port(port) => self.port = Some(port),
            _ => {}
        }
        Ok(())
    }
}

/// With `busy_dist_port` armed, a `BusyDistPort` event delivers
/// `{monitor, SusPid, busy_dist_port, DistPort}` (TUPLE4) into the monitor's
/// mailbox.
#[test]
fn busy_dist_port_event_delivers_otp_shaped_monitor_message() {
    let mut sched = make_scheduler();
    dreamvm_bif_erlang::vm_registries::set_current_vm(sched.vm_registries());
    let mon_pid = spawn_and_arm_monitor(&mut sched, "busy_dist_port");
    let sender = mon_pid.clone();
    let controller = sched.vm_identity_domain().mint_port(7).unwrap();

    sched.dist_inbox_sender().push(DistEvent::BusyDistPort {
        sus_pid: sender.clone(),
        dist_port: controller.clone(),
    });
    for _ in 0..8 {
        let _ = sched.run_one();
    }

    let messages = take_messages(&mut sched, &mon_pid);
    assert_eq!(messages.len(), 1, "one armed monitor event");
    let message = messages.into_iter().next().unwrap();
    let mut identities = MonitorIdentities::default();
    message
        .clone()
        .visit_consuming(&mut identities)
        .unwrap_or_else(|_| panic!("monitor identities project exactly"));
    assert_eq!(identities.pid, Some(sender));
    assert_eq!(identities.port, Some(controller));
    let msg = dreamvm_etf::owned_to_etf(message).unwrap();
    let EtfTerm::Tuple(elems) = &msg else {
        panic!("monitor message must be a tuple: {msg:?}")
    };
    assert_eq!(elems.len(), 4);
    assert!(matches!(&elems[0],EtfTerm::Atom(a) if a.as_str()=="monitor"));
    assert!(matches!(&elems[1], EtfTerm::Pid(_)));
    assert!(matches!(&elems[2], EtfTerm::Atom(a) if a.as_str()=="busy_dist_port"));
    assert!(matches!(&elems[3], EtfTerm::Port(_)));

    drop(route_call(&mut sched, "clear_monitor", vec![]));
    dreamvm_bif_erlang::vm_registries::clear_current_vm();
}

/// Without the `busy_dist_port` flag (only `busy_port` armed, or no monitor),
/// a `BusyDistPort` event is discarded -- OTP's
/// `erts_system_monitor_busy_dist_port_cnt` guard.
#[test]
fn busy_dist_port_without_flag_is_discarded() {
    let mut sched = make_scheduler();
    dreamvm_bif_erlang::vm_registries::set_current_vm(sched.vm_registries());
    // Arm only `busy_port` (the local-port flag), NOT `busy_dist_port`.
    let mon_pid = spawn_and_arm_monitor(&mut sched, "busy_port");
    let sender = mon_pid.clone();
    let controller = sched.vm_identity_domain().mint_port(7).unwrap();

    sched.dist_inbox_sender().push(DistEvent::BusyDistPort {
        sus_pid: sender,
        dist_port: controller.clone(),
    });
    for _ in 0..8 {
        let _ = sched.run_one();
    }

    sched
        .test_with_resident(&mon_pid, |proc| {
            assert_eq!(
                proc.inbox.message_len(),
                0,
                "a busy_dist_port event must be discarded when only busy_port is armed"
            );
        })
        .expect("monitor process present");

    drop(route_call(&mut sched, "clear_monitor", vec![]));
    dreamvm_bif_erlang::vm_registries::clear_current_vm();
}

/// An outbound sender with `process_flag(async_dist, true)` suppresses the
/// `busy_dist_port` system_monitor delivery (`erts/emulator/beam/dist.c:3755`).
#[test]
fn busy_dist_port_with_async_dist_is_suppressed() {
    let mut sched = make_scheduler();
    dreamvm_bif_erlang::vm_registries::set_current_vm(sched.vm_registries());
    let mon_pid = spawn_and_arm_monitor(&mut sched, "busy_dist_port");
    let sender = mon_pid.clone();
    let controller = sched.vm_identity_domain().mint_port(7).unwrap();

    // Mark sender as having async_dist enabled.
    sched
        .test_with_resident_mut_preserving_membership(&sender, |proc| {
            proc.flags.async_dist = true;
        })
        .expect("sender present");

    sched.dist_inbox_sender().push(DistEvent::BusyDistPort {
        sus_pid: sender,
        dist_port: controller.clone(),
    });
    for _ in 0..8 {
        let _ = sched.run_one();
    }

    let messages = take_messages(&mut sched, &mon_pid);
    assert_eq!(
        messages.len(),
        0,
        "busy_dist_port must be suppressed when sender has async_dist enabled"
    );

    drop(route_call(&mut sched, "clear_monitor", vec![]));
    dreamvm_bif_erlang::vm_registries::clear_current_vm();
}

/// A custom trace session with `busy_dist_port` enabled receives the
/// `{monitor, SusPid, busy_dist_port, DistPort}` monitor message.
#[test]
fn busy_dist_port_delivers_to_custom_trace_session() {
    let mut sched = make_scheduler();
    dreamvm_bif_erlang::vm_registries::set_current_vm(sched.vm_registries());
    let custom_mon_pid = spawn_and_arm_monitor(&mut sched, "busy_dist_port");
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("waiting_suspend"))
        .unwrap();
    let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = sched.activate_portable_module(Arc::new(module)).unwrap();
    let watched_fn = sched.atom_table().intern("watched").unwrap();
    let default_mon_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: watched_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let sender = default_mon_pid.clone();
    let controller = sched.vm_identity_domain().mint_port(7).unwrap();

    // Configure session 0 with only `busy_port` and custom trace session 42
    // with `busy_dist_port` enabled.
    {
        let registries = sched.vm_registries();
        let mut sessions = registries.trace.write().expect("trace registry");
        let default_session = sessions.get_or_default_mut(0);
        default_session.system_monitor.pid = Some(default_mon_pid.clone());
        default_session.system_monitor.busy_port = true;
        default_session.system_monitor.busy_dist_port = false;
        let custom = sessions.get_or_default_mut(42);
        custom.system_monitor.pid = Some(custom_mon_pid.clone());
        custom.system_monitor.busy_dist_port = true;
    }

    sched.dist_inbox_sender().push(DistEvent::BusyDistPort {
        sus_pid: sender.clone(),
        dist_port: controller.clone(),
    });
    for _ in 0..8 {
        let _ = sched.run_one();
    }

    // Default monitor (only busy_port) receives nothing.
    let default_messages = take_messages(&mut sched, &default_mon_pid);
    assert_eq!(
        default_messages.len(),
        0,
        "default session without busy_dist_port receives nothing"
    );

    // Custom session monitor receives the message.
    let custom_messages = take_messages(&mut sched, &custom_mon_pid);
    assert_eq!(
        custom_messages.len(),
        1,
        "custom session with busy_dist_port receives the event"
    );
    let message = custom_messages.into_iter().next().unwrap();
    let mut identities = MonitorIdentities::default();
    message
        .clone()
        .visit_consuming(&mut identities)
        .unwrap_or_else(|_| panic!("monitor identities project exactly"));
    assert_eq!(identities.pid, Some(sender));
    assert_eq!(identities.port, Some(controller));
    let msg = dreamvm_etf::owned_to_etf(message).unwrap();
    let EtfTerm::Tuple(elems) = &msg else {
        panic!("monitor message must be a tuple: {msg:?}")
    };
    assert_eq!(elems.len(), 4);
    assert!(matches!(&elems[0], EtfTerm::Atom(a) if a.as_str()=="monitor"));
    assert!(matches!(&elems[1], EtfTerm::Pid(_)));
    assert!(matches!(&elems[2], EtfTerm::Atom(a) if a.as_str()=="busy_dist_port"));
    assert!(matches!(&elems[3], EtfTerm::Port(_)));

    drop(route_call(&mut sched, "clear_monitor", vec![]));
    dreamvm_bif_erlang::vm_registries::clear_current_vm();
}
