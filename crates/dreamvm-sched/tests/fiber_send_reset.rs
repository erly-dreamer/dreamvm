//! A global sequential trace reset races a retained native Fiber send.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_error::TrapCompletion;
use dreamvm_fiber::{DEFAULT_STACK_BYTES, FiberBuild, FiberFuture};
use dreamvm_messaging::Delivery;
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{
    EntryPoint, RunResult, Scheduler, SchedulerExitReason, SchedulerSet, fiber::spawn_fiber,
};
use erly_etf::Term;

#[test]
fn reset_before_fiber_send_lookup_discards_compound_label() {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fiber_send_reset"))
        .expect("parse committed reset fixture");
    let module = dreamvm_ir::lower(&repr, &bifs).expect("lower reset fixture");
    let mut primary = Scheduler::new(AtomTable::default(), bifs).expect("qualified VM clock");
    let module = primary
        .activate_portable_module(Arc::new(module))
        .expect("activate fixture");
    let placement = Arc::new(Mutex::new(HashMap::new()));
    let resolver = Arc::clone(&placement);
    let domain = primary.vm_identity_domain().clone();
    let mut schedulers = SchedulerSet::build_with_home_of(
        primary,
        2,
        Arc::new(move |pid| {
            *resolver
                .lock()
                .unwrap()
                .get(&pid.local_parts(&domain).unwrap())
                .unwrap_or(&0)
        }),
    )
    .into_schedulers();
    let receiver_function = schedulers[1]
        .atom_table()
        .intern("receive_message")
        .unwrap();
    let receiver = schedulers[1].spawn_activated_module(
        Arc::clone(&module),
        EntryPoint {
            function: receiver_function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    placement.lock().unwrap().insert(
        receiver
            .local_parts(schedulers[1].vm_identity_domain())
            .unwrap(),
        1,
    );
    for _ in 0..256 {
        let _ = schedulers[1].run_one();
        if schedulers[1].test_with_resident(&receiver, |p| p.status == ProcessStatus::Waiting)
            == Some(true)
        {
            break;
        }
    }
    assert_eq!(
        schedulers[1].test_with_resident(&receiver, |p| p.status == ProcessStatus::Waiting),
        Some(true)
    );

    let resumed = Arc::new(AtomicBool::new(false));
    let witness = Arc::clone(&resumed);
    let target = receiver.clone();
    let fiber = spawn_fiber(
        &mut schedulers[0],
        FiberFuture::from_body(
            FiberBuild {
                label: "reset-send".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                let sender = fiber.self_pid();
                let seed: i64 = fiber
                    .eval(
                        "fiber_send_reset",
                        "seed",
                        &[sender],
                        Duration::from_secs(5),
                    )
                    .expect("real BEAM eval seeds the Fiber token");
                assert_eq!(seed, 42);
                assert!(matches!(fiber.recv::<u32>(), Delivery::Info(7)));
                fiber
                    .send(target, 42_u32)
                    .expect("the original send completes");
                witness.store(true, Ordering::SeqCst);
                TrapCompletion::Resume(dreamvm_error::resume::return_owned(
                    dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
                ))
            },
        )
        .expect("allocate Fiber"),
    );
    let _ = dreamvm_sched::effect_counters::take();
    dreamvm_sched::effect_counters::pause_next_native_send_before_lookup();
    let mut paused = false;
    for _ in 0..20_000 {
        if let RunResult::Exception(pid, error) = schedulers[0].run_one() {
            panic!("process {pid:?} raised before lookup: {error:?}");
        }
        if dreamvm_sched::effect_counters::take().native_lookup_pauses == 1 {
            paused = true;
            break;
        }
    }
    assert!(paused, "the actual Fiber send reaches its lookup boundary");
    assert_eq!(
        schedulers[0].test_with_resident(&fiber, |p| p.has_selected_seq_trace_token()),
        Some(true)
    );
    assert!(!resumed.load(Ordering::SeqCst));

    let reset_function = schedulers[1].atom_table().intern("reset").unwrap();
    let resetter = schedulers[1].spawn_activated_module(
        module,
        EntryPoint {
            function: reset_function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let mut reset = false;
    for _ in 0..20_000 {
        if let RunResult::Exception(pid, error) = schedulers[1].run_one() {
            panic!("process {pid:?} raised during reset: {error:?}");
        }
        if schedulers[0].test_with_resident(&fiber, |p| !p.has_selected_seq_trace_token())
            == Some(true)
        {
            reset = true;
            break;
        }
    }
    assert!(reset, "the real BEAM reset invalidates the captured token");
    let mut receipts = 0;
    let mut reductions = 0;
    let mut result = None;
    let mut fiber_exited = false;
    let mut reset_exited = false;
    for _ in 0..20_000 {
        for scheduler in &mut schedulers {
            match scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == receiver => {
                    result =
                        Some(dreamvm_etf::owned_to_etf(value).expect("project receiver result"));
                }
                RunResult::Exited(pid, SchedulerExitReason::Normal, _) if pid == fiber => {
                    fiber_exited = true
                }
                RunResult::Exited(pid, SchedulerExitReason::Normal, _) if pid == resetter => {
                    reset_exited = true
                }
                RunResult::Exception(pid, error) => panic!("process {pid:?} raised: {error:?}"),
                _ => {}
            }
        }
        let counts = dreamvm_sched::effect_counters::take();
        receipts += counts.native_copy_receipts;
        reductions += counts.native_copy_reductions;
        if result.is_some() && fiber_exited && reset_exited {
            break;
        }
    }
    assert!(
        fiber_exited && resumed.load(Ordering::SeqCst),
        "the original Fiber resumes and exits"
    );
    assert!(reset_exited, "the global reset barrier completes");
    assert_eq!(receipts, 1, "the original send settles exactly once");
    assert_eq!(reductions, 0, "the stale compound label is not charged");
    assert_eq!(
        result,
        Some(Term::Tuple(vec![Term::SmallInteger(42), Term::Nil]))
    );
}
