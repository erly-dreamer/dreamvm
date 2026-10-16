//! Whole-command native callback result qualification, ordinary libraries only.
use super::*;
use erly_etf::Term;
use std::sync::mpsc::{self, TryRecvError};

const CALLS: usize = 8;
const COMPANION: i32 = 1_048_576;
fn integer(n: i32) -> Term {
    Term::Integer(n)
}
fn graph(n: usize) -> Term {
    Term::List {
        elements: (0..n)
            .map(|i| {
                let x = integer(10_000 + i as i32);
                Term::Tuple(vec![x.clone(), x])
            })
            .collect(),
        tail: Box::new(Term::Nil),
    }
}
fn validate(value: &Term, size: usize) {
    let mut rest = value;
    let mut index = 0;
    loop {
        match rest {
            Term::List { elements, tail } => {
                for pair in elements {
                    assert!(index < size);
                    let x = integer(10_000 + index as i32);
                    assert_eq!(pair, &Term::Tuple(vec![x.clone(), x]));
                    index += 1;
                }
                rest = tail;
            }
            Term::Nil => break,
            _ => panic!("callback returned an improper list"),
        }
    }
    assert_eq!(index, size);
}
fn queues_empty(s: &Scheduler) -> bool {
    s.io.apply_result_routes.is_empty()
        && s.io.pending_selected_native_apply_result_head.is_none()
        && s.io.pending_selected_native_apply_result_tail.is_none()
        && s.io.pending_selected_apply_mfa.is_none()
        && s.io.pending_selected_native_apply_fun.is_none()
        && s.io.native_apply_pending.lock().unwrap().is_empty()
        && s.kernel.pending_owner_exit_retry_len() == 0
        && s.kernel.pending_resident_service_len() == 0
        && s.kernel.pending_resident_action_len() == 0
}
fn no_originals(s: &Scheduler, originals: &[DreamPid]) -> bool {
    let live = s.kernel.state().live_set_handle();
    let mut found = false;
    s.kernel
        .residents
        .visit_residents(|p| found |= originals.contains(&p.pid));
    !found
        && originals
            .iter()
            .all(|p| !live.contains(p) && !s.has_task(p))
}
fn step(
    s: &mut Scheduler,
    companion: Option<&DreamPid>,
    originals: &mut Vec<DreamPid>,
    callback_exits: &mut usize,
    companion_done: &mut bool,
) -> bool {
    match s.run_one() {
        RunResult::Exited(pid, SchedulerExitReason::Normal, value) => {
            assert!(pid.local_parts(s.vm_identity_domain()).is_some());
            assert!(
                !originals.contains(&pid),
                "an original completion occurs once"
            );
            if companion == Some(&pid) {
                assert!(!*companion_done);
                let value = dreamvm_etf::owned_to_etf(value).unwrap();
                assert_eq!(value, integer(COMPANION));
                *companion_done = true;
            } else {
                // The only other admitted user is the genuine native transient.
                *callback_exits += 1;
            }
            originals.push(pid);
        }
        RunResult::Yielded(_) | RunResult::Waiting(_) => {}
        RunResult::ResidentActionWait(_) => return true,
        RunResult::Drained => return true,
        _ => panic!("unexpected callback consumer runtime outcome"),
    }
    false
}
fn until(deadline: Instant) {
    assert!(Instant::now() < deadline, "absolute phase deadline");
}

pub(crate) fn run_from_env() {
    let homes: usize = std::env::var("DREAM_NATIVE_RESULT_HOMES")
        .unwrap()
        .parse()
        .unwrap();
    let size: usize = std::env::var("DREAM_NATIVE_RESULT_SIZE")
        .unwrap()
        .parse()
        .unwrap();
    let populated: bool = match std::env::var("DREAM_NATIVE_RESULT_POPULATED")
        .unwrap()
        .as_str()
    {
        "0" => false,
        "1" => true,
        _ => panic!("fixed population mode"),
    };
    assert!(matches!(homes, 1 | 4) && matches!(size, 1 | 1024));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_stack_size(BEAM_INTERP_STACK_SIZE)
        .enable_all()
        .build()
        .unwrap();
    let mut primary = Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
    for bytes in [
        include_bytes!("../../dreamvm-test-fixtures/fixtures/nif_convert_fixture.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/jit_tailchain.beam").as_slice(),
    ] {
        let module = dreamvm_loader::parse_beam(bytes).unwrap();
        let module = dreamvm_ir::lower(&module, &BifTable::new()).unwrap();
        primary.activate_portable_module(Arc::new(module)).unwrap();
    }
    let domain = primary.vm_identity_domain().clone();
    let env = primary.arc_environment();
    let live = primary.kernel.state().live_set_handle();
    let directory = primary.kernel.state().pid_directory_handle();
    let schedulers = SchedulerSet::build(primary, homes).into_schedulers();
    let prep = Instant::now() + Duration::from_secs(600);
    std::thread::scope(|scope| {
        let (events, receive) = mpsc::channel();
        let mut controls = Vec::new();
        let mut workers = Vec::new();
        for (home, mut scheduler) in schedulers.into_iter().enumerate() {
            let (control, commands) = mpsc::channel::<(u8, Instant)>();
            controls.push(control);
            let events = events.clone();
            let domain = &domain;
            let env = &env;
            let live = &live;
            let directory = &directory;
            let runtime = &runtime;
            workers.push(std::thread::Builder::new().stack_size(BEAM_INTERP_STACK_SIZE)
                .spawn_scoped(scope, move || {
                    assert!(core_affinity::set_for_current(core_affinity::CoreId { id: 2 + home }));
                    let _entered = runtime.handle().enter();
                    scheduler.kernel.claim_resident_home().unwrap();
                    assert_eq!(scheduler.kernel.residents.home(), home);
                    assert!(scheduler.vm_identity_domain().same_vm(domain));
                    assert!(Arc::ptr_eq(&scheduler.arc_environment(), env));
                    assert!(Arc::ptr_eq(&scheduler.kernel.state().live_set_handle(), live));
                    assert!(Arc::ptr_eq(&scheduler.kernel.state().pid_directory_handle(), directory));
                    let callback = scheduler.native_callback_handle();
                    let retained = graph(size);
                    validate(&retained, size);
                    events.send((home, 0_u8)).unwrap();
                    let (phase, deadline) = commands.recv_timeout(prep.saturating_duration_since(Instant::now())).unwrap();
                    assert_eq!(phase, 1);
                    let started = Instant::now();
                    let mut originals = Vec::new();
                    let mut callback_exits = 0;
                    let mut parks = 0;
                    for call in 0..CALLS / homes {
                        let companion = if populated {
                            let module = scheduler.atom_table().intern("jit_tailchain").unwrap();
                            let owner = scheduler.acquire_current_dispatch_module(&module).unwrap();
                            let function = scheduler.atom_table().intern("run").unwrap();
                            let entry = scheduler.prepare_selected_direct_entry(function, &[integer(COMPANION)]).unwrap();
                            Some(scheduler.try_spawn_activated_module(owner, entry, SpawnOpts::default()).unwrap())
                        } else { None };
                        let mut companion_done = !populated;
                        let expected_exits = callback_exits + 1;
                        let mut receiver = callback.request(erly_symbols::Atom::known("nif_convert_fixture"),
                            erly_symbols::Atom::known("echo"), vec![retained.clone()]).unwrap();
                        let mut got = false;
                        while !got || !companion_done || callback_exits < expected_exits {
                            until(deadline);
                            let idle = step(&mut scheduler, companion.as_ref(), &mut originals,
                                &mut callback_exits, &mut companion_done);
                            if !got {
                                match receiver.try_recv() {
                                    Ok(value) => { validate(&value, size); got = true; }
                                    Err(NativeCallbackTryRecvError::Empty) => {}
                                    _ => panic!("native callback failed or closed before full result"),
                                }
                            }
                            if idle && (!got || !companion_done || callback_exits < expected_exits) {
                                parks += 1; scheduler.park_for_io_public(1000);
                            }
                        }
                        assert!(matches!(receiver.try_recv(), Err(NativeCallbackTryRecvError::Closed)));
                        assert_eq!(callback_exits, call + 1);
                    }
                    let elapsed = started.elapsed().as_nanos();
                    events.send((home, 2)).unwrap();
                    let teardown = loop {
                        until(deadline);
                        match commands.try_recv() {
                            Ok((3, teardown)) => break teardown,
                            Ok(_) => panic!("teardown phase"),
                            Err(TryRecvError::Empty) => {
                                let mut no_companion = true;
                                if step(&mut scheduler, None, &mut originals, &mut callback_exits, &mut no_companion) {
                                    parks += 1;
                                    scheduler.park_for_io_public(1000);
                                }
                            }
                            Err(TryRecvError::Disconnected) => panic!("controller disappeared"),
                        }
                    };
                    while !queues_empty(&scheduler) || !no_originals(&scheduler, &originals) {
                        until(teardown);
                        let mut no_companion = true;
                        if step(&mut scheduler, None, &mut originals, &mut callback_exits, &mut no_companion) {
                            parks += 1; scheduler.park_for_io_public(1000);
                        }
                    }
                    assert_eq!(originals.len(), CALLS / homes * if populated {2} else {1});
                    events.send((home, 4)).unwrap();
                    loop {
                        until(teardown);
                        match commands.try_recv() {
                            Ok((5, _)) => break,
                            Ok(_) => panic!("release phase"),
                            Err(TryRecvError::Empty) => {
                                let mut no_companion = true;
                                if step(&mut scheduler, None, &mut originals, &mut callback_exits, &mut no_companion) {
                            parks += 1; scheduler.park_for_io_public(1000);
                        }
                            }
                            Err(TryRecvError::Disconnected) => panic!("controller disappeared"),
                        }
                    }
                    assert!(queues_empty(&scheduler) && no_originals(&scheduler, &originals));
                    println!("home={home} calls={} callback_normal={} full_graphs=true originals_retired=true parks={parks} batch_ns={elapsed}", CALLS/homes, callback_exits);
                    drop(callback);
                    drop(scheduler); // original final home retires its runtime helper too
                    originals
                }).unwrap());
        }
        let mut deadline = prep;
        for phase in [0, 2, 4] {
            let mut seen = vec![false; homes];
            for _ in 0..homes {
                let (home, received) = receive
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap();
                assert_eq!(received, phase);
                assert!(home < homes && !seen[home]);
                seen[home] = true;
            }
            let next = if phase == 0 {
                1
            } else if phase == 2 {
                3
            } else {
                5
            };
            let next_deadline =
                Instant::now() + Duration::from_secs(if next == 1 { 180 } else { 600 });
            for sender in &controls {
                sender.send((next, next_deadline)).unwrap();
            }
            deadline = next_deadline;
        }
        let mut all = Vec::new();
        for worker in workers {
            for pid in worker.join().unwrap() {
                assert!(!all.contains(&pid));
                all.push(pid);
            }
        }
        assert_eq!(all.len(), CALLS * if populated { 2 } else { 1 });
        assert!(all.iter().all(|pid| !live.contains(pid)));
    });
    assert_eq!(live.len(), 0);
    println!(
        "ordinary_library=true observers=false same_vm=true full_calls={CALLS} size={size} homes={homes} populated={populated} joined_store_drop=true work_digest={size}:{homes}:{populated}:{CALLS}"
    );
}
