//! Cross-scheduler `erlang:cancel_timer/1,2` + `read_timer/1,2` of a timer armed
//! on a SIBLING scheduler (#126, the cancel/read routing leg).
//!
//! # The gap this guards
//!
//! The timer wheel is per-scheduler: a timer armed by `erlang:start_timer` /
//! `send_after` lives in the wheel of whatever scheduler ran the arming process.
//! Another process on a sibling scheduler may receive the timer ref and call
//! `cancel_timer(Ref)` / `read_timer(Ref)`. The pre-#126 code consulted that
//! sibling's wheel, missed the ref, and returned `false`, so the timer still
//! fired. C BEAM finds the timer wherever it lives because the ref encodes the
//! arming scheduler. This was a semantic BEAM-compat divergence, not a data
//! race.
//!
//! Fire-time DELIVERY was already routed cross-scheduler (the sibling
//! `cross_sched_timer_delivery` harness); this guards the cancel/read ROUTING.
//!
//! # The primitive
//!
//! The wheel stamps the arming scheduler's home into every minted ref (its third
//! id word), so the BIF recovers the arming scheduler from the ref alone
//! (`dreamvm_timer::arming_home_of_ref`) and routes a
//! `CrossSchedSignal::AccessTimer` to that home through the by-home control
//! router. The owner consults its wheel under `&mut` using the same
//! `TimerWheel::cancel` / `read` operations as the local path and replies via the
//! shared `IntrospectReply` leg (the `suspend_process` reply primitive). This is
//! OTP's `esdp->no`-in-the-ref discipline (`erl_hl_timer.c` `access_bif_timer`).
//!
//! # Determinism
//!
//! Two real `Scheduler`s over one shared `Environment`, with the caller A fixed
//! on scheduler 0 and the timer armed directly into scheduler 1's wheel
//! (encoding arming-home 1 into the ref). A calls `cancel_timer` / `read_timer`;
//! driving both schedulers a bounded number of slots settles the
//! request -> consult-wheel -> ack -> resume round-trip. No thread races.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets, Register};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::Pid as DreamPid;

type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}
use dreamvm_term::{AtomIndex, OffHeapTerm, Ref as DreamRef, ReprView, Term};

const SCHED_A: usize = 0; // the caller's fixed admission home
const SCHED_B: usize = 1; // the arming scheduler (its wheel holds the timer)

/// A module `do_op/1` that tail-calls `erlang:<op>(X0)` where X0 is a timer ref;
/// the BIF result (remaining-ms integer or `false`) becomes the process's exit
/// value, so the cross-scheduler round-trip's answer is directly observable.
fn access_module(atoms: &AtomTable, suffix: &str, op: &str) -> (DreamModule, AtomIndex) {
    let canonical = [
        format!("xta_{suffix}"),
        "do_op".into(),
        "erlang".into(),
        op.into(),
    ]
    .map(|name| name.parse::<erly_symbols::Atom>().expect("canonical atom"));
    let atom_image = dreamvm_ir::PortableModuleAtomImage::deduplicated(canonical.clone())
        .expect("portable atom image");
    let [module_atom, function_atom, erlang_atom, op_atom] = &canonical;
    let mod_name = atom_image.locus_of(module_atom).expect("module locus");
    let func_locus = atom_image.locus_of(function_atom).expect("function locus");
    let erlang = atom_image.locus_of(erlang_atom).expect("erlang locus");
    let op_locus = atom_image.locus_of(op_atom).expect("operation locus");

    let instructions = vec![
        Instruction::Label { n: 1 },
        // tail-call erlang:<op>(X0) -- X0 already holds the ref arg at entry.
        Instruction::CallExtOnly {
            arity: 1,
            dest: ExtFunc {
                module: erlang,
                function: op_locus,
                arity: 1,
                bif_slot: None,
            },
        },
    ];
    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: func_locus,
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, atoms.intern("do_op").expect("entry atom"))
}

/// A module `do_async/2` that calls `erlang:cancel_timer(X0, X1)` NON-tail (X1 is
/// the opts list, e.g. `[{async, true}]`), discards the synchronous `ok`, then
/// parks in a receive loop so the process stays ALIVE to receive the async
/// `{cancel_timer, Ref, Result}` info message the owner later delivers.
fn async_cancel_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let canonical = [
        format!("xtaa_{suffix}"),
        "do_async".into(),
        "erlang".into(),
        "cancel_timer".into(),
    ]
    .map(|name| name.parse::<erly_symbols::Atom>().expect("canonical atom"));
    let atom_image =
        dreamvm_ir::PortableModuleAtomImage::new(canonical.to_vec()).expect("portable atom image");
    let [module_atom, function_atom, erlang_atom, cancel_atom] = &canonical;
    let mod_name = atom_image.locus_of(module_atom).expect("module locus");
    let func_locus = atom_image.locus_of(function_atom).expect("function locus");
    let erlang = atom_image.locus_of(erlang_atom).expect("erlang locus");
    let cancel = atom_image
        .locus_of(cancel_atom)
        .expect("cancel_timer locus");

    let instructions = vec![
        Instruction::Label { n: 1 },
        // call erlang:cancel_timer(X0=ref, X1=opts); returns `ok`, ignored.
        Instruction::CallExt {
            arity: 2,
            dest: ExtFunc {
                module: erlang,
                function: cancel,
                arity: 2,
                bif_slot: None,
            },
        },
        // Park: keep the process alive so the async info message can arrive.
        Instruction::Label { n: 2 },
        Instruction::LoopRec {
            fail: Label(3),
            dst: Register::X(0),
        },
        Instruction::Wait { start: Label(3) },
        Instruction::Label { n: 3 },
        Instruction::Wait { start: Label(2) },
    ];
    let mut label_offsets = LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }
    let module = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: func_locus,
            arity: 2,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, atoms.intern("do_async").expect("entry atom"))
}

fn two_scheds() -> (Vec<Scheduler>, Arc<Mutex<HashMap<LocalPidKey, usize>>>) {
    const N: usize = 2;
    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let identity_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        N,
        Arc::new(move |pid: &dreamvm_term::Pid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &identity_domain))
                .unwrap_or(&0)
        }),
    );
    (set.into_schedulers(), placement)
}

/// Arm a timer (large delay so it never fires during the test) directly into
/// scheduler B's wheel and return the minted ref. The ref carries arming-home B
/// (OTP's word-one thread-id field) once B's outbox is installed.
fn arm_on_b(scheds: &mut [Scheduler], delay_ms: u64) -> DreamRef {
    let now = dreamvm_timer::now_ms();
    // A self-addressed timer is fine: we only exercise cancel/read routing, not
    // fire-time delivery. The dest/msg content is irrelevant to the access path.
    let dest = OffHeapTerm::detach(&Term::from(0i64));
    let payload = OffHeapTerm::detach(&Term::from(0i64));
    scheds[SCHED_B].test_with_resident_ops(|residents| {
        residents.start_timer(
            now,
            delay_ms,
            dest,
            payload,
            dreamvm_timer::DeliveryKind::Wrapped,
        )
    })
}

/// Spawn `do_op/1` on scheduler A with the ref arg; drive both schedulers until A
/// exits, returning its exit value (the BIF result).
fn run_access(scheds: &mut [Scheduler], op: &str, suffix: &str, timer_ref: &DreamRef) -> Term {
    let (module, func) = access_module(scheds[SCHED_A].atom_table(), suffix, op);
    let ref_arg = Term::reference(timer_ref.clone());
    let module = scheds[SCHED_A]
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate timer access module");
    let a = scheds[SCHED_A].spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![ref_arg],
        },
        SpawnOpts::default(),
    );

    for _ in 0..400 {
        if let RunResult::Exited(pid, _, value) = scheds[SCHED_A].run_one()
            && pid == a
        {
            return value;
        }
        // Drive B so it drains the AccessTimer request + routes the reply back.
        let _ = scheds[SCHED_B].run_one();
    }
    panic!("caller A never exited within 400 slots");
}

/// `read_timer/1` on a sibling-armed timer returns the remaining ms (NOT `false`),
/// and the timer stays live in the sibling's wheel (read is non-destructive).
#[test]
fn read_timer_finds_sibling_armed_timer() {
    let (mut scheds, _placement) = two_scheds();
    let delay = 60_000;
    let timer_ref = arm_on_b(&mut scheds, delay);

    // Sanity: the ref carries arming-home B (scheduler 1), so it will route.
    assert_eq!(
        dreamvm_timer::arming_home_of_ref(&timer_ref),
        Some(SCHED_B),
        "the timer ref must encode its arming scheduler for cross-sched routing"
    );

    let value = run_access(&mut scheds, "read_timer", "read", &timer_ref);
    match value.view() {
        ReprView::Int(ms) => assert!(
            ms > 0 && ms <= delay as i64,
            "read_timer must return the remaining ms ({delay}), got {ms}"
        ),
        other => panic!(
            "read_timer on a sibling-armed timer must return remaining ms, not {other:?} \
             (pre-#126 this MISSED the sibling wheel and returned false)"
        ),
    }

    // Non-destructive: the timer is still live in B's wheel.
    assert!(
        scheds[SCHED_B].test_with_resident_ops(|residents| {
            residents
                .access_local_timer(&timer_ref, dreamvm_timer::now_ms(), false)
                .is_some()
        }),
        "read_timer must not remove the sibling-armed timer"
    );
}

/// `cancel_timer/1` on a sibling-armed timer returns the remaining ms (NOT
/// `false`), REMOVES it from the sibling's wheel, and the timer does NOT fire.
#[test]
fn cancel_timer_removes_sibling_armed_timer() {
    let (mut scheds, _placement) = two_scheds();
    let delay = 60_000;
    let timer_ref = arm_on_b(&mut scheds, delay);

    assert!(
        scheds[SCHED_B].test_with_resident_ops(|residents| {
            residents
                .access_local_timer(&timer_ref, dreamvm_timer::now_ms(), false)
                .is_some()
        }),
        "the timer is armed in B's wheel before the cancel"
    );

    let value = run_access(&mut scheds, "cancel_timer", "cancel", &timer_ref);
    match value.view() {
        ReprView::Int(ms) => assert!(
            ms > 0 && ms <= delay as i64,
            "cancel_timer must return the remaining ms ({delay}), got {ms}"
        ),
        other => panic!(
            "cancel_timer on a sibling-armed timer must return remaining ms, not {other:?} \
             (pre-#126 this MISSED the sibling wheel and returned false; the timer still fired)"
        ),
    }

    // The timer was removed from B's wheel -> it will NOT fire. Firing the wheel
    // past the (now-cancelled) deadline yields zero deliveries.
    assert!(
        scheds[SCHED_B].test_with_resident_ops(|residents| {
            residents
                .access_local_timer(&timer_ref, dreamvm_timer::now_ms(), false)
                .is_none()
        }),
        "cancel_timer must remove the sibling-armed timer from its wheel"
    );
    let fired = scheds[SCHED_B].test_expire_timers(dreamvm_timer::now_ms() + delay + 1);
    assert_eq!(
        fired, 0,
        "a cancelled sibling-armed timer must NOT fire (it was removed cross-scheduler)"
    );
}

/// The LOCAL path is unaffected: a timer armed on the SAME scheduler as the caller
/// still reads via the byte-identical fast path (no cross-scheduler round-trip).
#[test]
fn read_timer_local_same_scheduler_fast_path() {
    let (mut scheds, _placement) = two_scheds();
    let now = dreamvm_timer::now_ms();
    let delay = 60_000;
    // Arm on scheduler A (the caller's own scheduler).
    let dest = OffHeapTerm::detach(&Term::from(0i64));
    let payload = OffHeapTerm::detach(&Term::from(0i64));
    let timer_ref = scheds[SCHED_A].test_with_resident_ops(|residents| {
        residents.start_timer(
            now,
            delay,
            dest,
            payload,
            dreamvm_timer::DeliveryKind::Wrapped,
        )
    });
    // The ref encodes arming-home A (scheduler 0) == the caller's home -> local.
    assert_eq!(dreamvm_timer::arming_home_of_ref(&timer_ref), Some(SCHED_A));

    let value = run_access(&mut scheds, "read_timer", "local", &timer_ref);
    match value.view() {
        ReprView::Int(ms) => assert!(ms > 0 && ms <= delay as i64),
        other => panic!("local read_timer must return remaining ms, got {other:?}"),
    }
}

/// `cancel_timer/2` with `[{async, true}]` on a sibling-armed timer returns `ok`
/// immediately, removes the timer from the sibling's wheel, and delivers a
/// `{cancel_timer, Ref, RemainingMs}` info message to the (still-alive) caller --
/// matching OTP `access_bif_timer`'s async remote arm.
#[test]
fn async_cancel_timer_of_sibling_delivers_info_message() {
    let (mut scheds, _placement) = two_scheds();
    let delay = 60_000;
    let timer_ref = arm_on_b(&mut scheds, delay);
    assert_eq!(dreamvm_timer::arming_home_of_ref(&timer_ref), Some(SCHED_B));

    // Build `[{async, true}]` as the opts arg.
    let atoms = scheds[SCHED_A].atom_table();
    let async_atom = Term::atom_indexed(atoms.intern("async").expect("intern async"));
    let true_atom = Term::atom_indexed(atoms.intern("true").expect("intern true"));
    let opts = Term::cons(Term::tuple(vec![async_atom, true_atom]), Term::nil());
    let ref_arg = Term::reference(timer_ref.clone());

    let (module, func) = async_cancel_module(scheds[SCHED_A].atom_table(), "async");
    let module = scheds[SCHED_A]
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate async timer module");
    let a = scheds[SCHED_A].spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![ref_arg, opts],
        },
        SpawnOpts::default(),
    );

    // Drive: A calls cancel_timer async (returns ok, parks in receive); B drains
    // the AccessTimer request, cancels its wheel entry, and sends the info message
    // back cross-scheduler; A ingests it.
    for _ in 0..400 {
        let _ = scheds[SCHED_A].run_one();
        let _ = scheds[SCHED_B].run_one();
    }

    // The timer was cancelled on B's wheel.
    assert!(
        scheds[SCHED_B].test_with_resident_ops(|residents| {
            residents
                .access_local_timer(&timer_ref, dreamvm_timer::now_ms(), false)
                .is_none()
        }),
        "async cancel_timer must remove the sibling-armed timer"
    );

    // A received `{cancel_timer, Ref, RemainingMs}` (RemainingMs a positive int).
    let got = scheds[SCHED_A]
        .test_with_resident(&a, |a_proc| {
            a_proc.inbox.message_iter().any(|m| {
                let ReprView::Tuple(t) = m.view() else {
                    return false;
                };
                t.len() == 3
                    && matches!(t.first().map(|e| e.view()), Some(ReprView::Atom(x)) if x.atom().as_str() == "cancel_timer")
                    && matches!(t.get(1).map(|e| e.view()), Some(ReprView::Ref(rr)) if rr == &timer_ref)
                    && matches!(t.get(2).map(|e| e.view()), Some(ReprView::Int(ms)) if ms > 0)
            })
        })
        .expect("caller A still alive (parked in receive)");
    assert!(
        got,
        "async cancel_timer/2 must deliver {{cancel_timer, Ref, RemainingMs}} to the \
         caller across schedulers"
    );
}

/// A timer armed by a FIBER carries its arming scheduler's home, so the same
/// cross-scheduler cancel/read routing works on a fiber-armed ref.
///
/// A fiber mints nothing itself: it records an `ArmTimer` desire and the owning
/// scheduler's wheel mints the reference, which is the only place the arming
/// home is known. Before that, `Fiber::arm_timer` minted the ref with
/// `ref_counter_words` (thread id 0), so `arming_home_of_ref` read `None`; a
/// `cancel_timer` issued from BEAM code that the fiber had handed the ref to
/// would consult the CALLER's wheel, miss, and report `false` while the timer
/// still fired.
///
/// The timer also has to still work: the assertion that the fiber exits normally
/// is the guard that the `{timeout, Ref, Msg}` message actually arrived, not
/// merely that it would have had the right shape.
#[test]
fn a_fiber_armed_timer_encodes_its_arming_scheduler() {
    use dreamvm_fiber::{DEFAULT_STACK_BYTES, Fiber, FiberBuild, FiberFuture, normal_result_term};
    use dreamvm_messaging::Delivery;

    let (mut scheds, placement) = two_scheds();
    let armed: Arc<Mutex<Option<DreamRef>>> = Arc::new(Mutex::new(None));
    let armed_in_body = Arc::clone(&armed);

    let body = move |fiber: &mut Fiber| -> dreamvm_fiber::FiberOutcome {
        let own = fiber.self_pid();
        let timer = fiber
            .send_after(own, std::time::Duration::from_millis(1), 7_u64)
            .expect("a self-addressed fiber timer is local");
        *armed_in_body.lock().expect("armed slot poisoned") = Some(timer);
        // Block until the timer message lands. A lost timer hangs here and the
        // drive loop below fails on "fiber never exited", which is the point.
        loop {
            if matches!(fiber.recv::<u64>(), Delivery::Info(7)) {
                break;
            }
        }
        Ok(normal_result_term())
    };

    let fiber = dreamvm_sched::fiber::spawn_fiber(
        &mut scheds[SCHED_B],
        FiberFuture::from_body(
            FiberBuild {
                label: "fiber-timer-home".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            body,
        )
        .expect("stack alloc"),
    );
    let identity_domain = scheds[SCHED_B].vm_identity_domain().clone();
    placement
        .lock()
        .expect("placement poisoned")
        .insert(local_pid_key(&fiber, &identity_domain), SCHED_B);

    let mut exited = false;
    for _ in 0..4_000 {
        if let RunResult::Exited(pid, reason, _) = scheds[SCHED_B].run_one()
            && pid == fiber
        {
            assert_eq!(
                reason,
                dreamvm_process::ExitReason::Normal,
                "the fiber must exit normally once its timer message arrives"
            );
            exited = true;
            break;
        }
        let _ = scheds[SCHED_A].run_one();
    }
    assert!(
        exited,
        "the fiber never exited: its own timer message never reached its mailbox"
    );

    let timer_ref = armed
        .lock()
        .expect("armed slot poisoned")
        .clone()
        .expect("the fiber armed a timer");
    assert_eq!(
        dreamvm_timer::arming_home_of_ref(&timer_ref),
        Some(SCHED_B),
        "a fiber-armed timer ref must encode the scheduler whose wheel holds it"
    );
}
