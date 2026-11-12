//! Cross-scheduler `process_info/2` replies use the ordinary BEAM receive path.
//!
//! Explicit placement keeps the requester and target on separate schedulers in
//! one shared VM. The target owner answers the query, then the requester uses
//! `erts_internal:await_result` to receive it. General Service constructs the
//! typed reply before the receive opcode resumes. The first executable slice
//! after construction must complete the tail call without a direct IO trap.
//!
//! Bounded scheduler turns make the request, construction and exact reply
//! publication observable without thread races.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage,
    Register,
};
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid as DreamPid, VmIdentityDomain};
use erly_etf::Term;
use erly_symbols::Atom;

const SCHED_P: usize = 0;
const SCHED_Q: usize = 1;
const DRIVE_BUDGET: usize = 400;

type Placement = Arc<Mutex<HashMap<(u32, u32), usize>>>;

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> (u32, u32) {
    pid.local_parts(domain)
        .expect("placement only tracks pids owned by this VM")
}

/// A module whose single 0-arity `loop/0` parks forever in `receive`, a live
/// target with a mailbox + signal queue, never self-consuming. (The
/// `cross_sched_signal_routing.rs` `recv_loop` shape.)
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let module_atom: Atom = format!("xpi_recv_{suffix}").parse().expect("module atom");
    let function_atom: Atom = "loop".parse().expect("function atom");
    let atom_image =
        PortableModuleAtomImage::deduplicated([module_atom.clone(), function_atom.clone()])
            .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let func_name = atoms.intern("loop").expect("intern function name");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::Wait { start: Label(2) },
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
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
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func_name)
}

/// A caller module whose `probe/2` does a tail `erlang:process_info(X0, X1)`:
/// X0 (the target pid) and X1 (the key) are placed by the spawn args. The tail
/// call's return value becomes the process's exit value.
fn probe_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let module_atom: Atom = format!("xpi_probe_{suffix}").parse().expect("module atom");
    let function_atom: Atom = "probe".parse().expect("function atom");
    let erlang_atom: Atom = "erlang".parse().expect("erlang atom");
    let process_info_atom: Atom = "process_info".parse().expect("process_info atom");
    let atom_image = PortableModuleAtomImage::deduplicated([
        module_atom.clone(),
        function_atom.clone(),
        erlang_atom.clone(),
        process_info_atom.clone(),
    ])
    .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let erlang = atom_image.locus_of(&erlang_atom).expect("erlang locus");
    let process_info = atom_image
        .locus_of(&process_info_atom)
        .expect("process_info locus");
    let func_name = atoms.intern("probe").expect("intern probe");
    let instructions = vec![
        Instruction::Label { n: 1 },
        // Tail external call: erlang:process_info/2 with X0, X1 already loaded.
        Instruction::CallExtOnly {
            arity: 2,
            dest: ExtFunc {
                module: erlang,
                function: process_info,
                arity: 2,
                bif_slot: None,
                import_index: None,
            },
        },
    ];
    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: function_locus,
            arity: 2,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func_name)
}

/// Build an N-scheduler set with explicit fixed placement. The caller P is
/// pinned to scheduler 0 and the target to a sibling. Defaults to N=2.
fn two_scheds() -> (Vec<Scheduler>, Placement) {
    n_scheds(2)
}

fn n_scheds(n: usize) -> (Vec<Scheduler>, Placement) {
    let placement: Placement = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);

    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let resolver_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        n,
        Arc::new(move |pid: &dreamvm_term::Pid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &resolver_domain))
                .unwrap_or(&0)
        }),
    );
    (set.into_schedulers(), placement)
}

/// Spawn the parked `loop/0` receiver on scheduler 1 (the target Q) and drive
/// until it parks.
fn spawn_target_q(scheds: &mut [Scheduler], placement: &Placement) -> DreamPid {
    spawn_target_on(scheds, placement, SCHED_Q)
}

/// Spawn the parked `loop/0` receiver on `target_sched` and drive until it parks.
fn spawn_target_on(
    scheds: &mut [Scheduler],
    placement: &Placement,
    target_sched: usize,
) -> DreamPid {
    let (module, func) = recv_loop_module(scheds[target_sched].atom_table(), "q");
    let module = scheds[target_sched]
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate process-info target module");
    let q = scheds[target_sched].spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let q = q;
    placement.lock().unwrap().insert(
        local_pid_key(&q, scheds[target_sched].vm_identity_domain()),
        target_sched,
    );
    for _ in 0..16 {
        if let RunResult::Drained = scheds[target_sched].run_one() {
            break;
        }
    }
    q
}

/// Spawn `probe/2` on scheduler 0 with `[target_pid, key]` and drive BOTH
/// schedulers until P exits; return P's exit value (the `process_info` reply).
fn run_probe(
    scheds: &mut [Scheduler],
    placement: &Placement,
    suffix: &str,
    target: &DreamPid,
    key: Term,
) -> Term {
    let (module, func) = probe_module(scheds[SCHED_P].atom_table(), suffix);
    let target = target.clone();
    let module = scheds[SCHED_P]
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate process-info probe module");
    let entry = scheds[SCHED_P]
        .prepare_selected_direct_entry(func, &[Term::Pid(target.to_erly()), key])
        .expect("prepare process-info probe arguments in the shared VM");
    let p = scheds[SCHED_P].spawn_activated_module(module, entry, SpawnOpts::default());
    placement.lock().unwrap().insert(
        local_pid_key(&p, scheds[SCHED_P].vm_identity_domain()),
        SCHED_P,
    );

    // Drive EVERY scheduler: P traps (request routes to the target's home), the
    // target's scheduler serves it (off-slot for a parked receiver) + routes the
    // reply back, P resumes. Round-robin a bounded number of slots so the test
    // works at any N (the target may live on any sibling).
    for _ in 0..DRIVE_BUDGET {
        if let RunResult::Exited(pid, _, value) = scheds[SCHED_P].run_one()
            && pid == p
        {
            return dreamvm_etf::owned_to_etf(value).expect("project process-info reply");
        }
        for sched in scheds.iter_mut().skip(1) {
            let _ = sched.run_one();
        }
    }
    panic!("probe {suffix}: P did not exit within 400 slots (trap never resumed)");
}

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).expect("ascii atom"))
}

fn is_atom_named(t: &Term, name: &str) -> bool {
    matches!(t, Term::Atom(a) if a.as_str() == name)
}

/// A forced foreign query parks in OTP's await_result receive. Reply ingress
/// may retain typed construction work before the answer is ready. The first
/// executable requester slice completes its tail return without an IO trap.
#[test]
fn constructed_sibling_reply_returns_in_its_first_slice() {
    let (mut scheds, placement) = two_scheds();
    let q = spawn_target_q(&mut scheds, &placement);
    let (module, function) = probe_module(scheds[SCHED_P].atom_table(), "same_slot");
    let module = scheds[SCHED_P]
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate same-slot process-info probe");
    let entry = scheds[SCHED_P]
        .prepare_selected_direct_entry(function, &[Term::Pid(q.to_erly()), atom_term("messages")])
        .expect("prepare same-slot probe arguments in the shared VM");
    let p = scheds[SCHED_P].spawn_activated_module(module, entry, SpawnOpts::default());
    placement.lock().unwrap().insert(
        local_pid_key(&p, scheds[SCHED_P].vm_identity_domain()),
        SCHED_P,
    );

    // `messages` forces OTP's signal path. Drive only the caller until the
    // real helper has scanned its mailbox and parked at the receive boundary.
    for _ in 0..DRIVE_BUDGET {
        if scheds[SCHED_P].test_at_process_info_receive_boundary(&p) {
            break;
        }
        let step = scheds[SCHED_P].run_one();
        assert!(
            !matches!(
                step,
                RunResult::Exception(_, _)
                    | RunResult::Exited(_, _, _)
                    | RunResult::NodeTerminated(_)
                    | RunResult::HaltRequested(_)
            ),
            "the requester must reach its BEAM receive: {step:?}"
        );
        assert!(
            !scheds[SCHED_P].test_has_parked_direct_process_bif_trap(&p),
            "the request must not park a direct IO trap"
        );
    }
    assert!(
        scheds[SCHED_P].test_at_process_info_receive_boundary(&p),
        "the original await_result receive must park before the sibling replies"
    );
    assert!(
        !scheds[SCHED_P].test_has_parked_direct_process_bif_trap(&p),
        "the accepted request retains its BEAM await continuation, not an IO trap"
    );

    assert_eq!(
        scheds[SCHED_P].test_with_resident(&p, |process| process.pending_message_len()),
        Some(0),
        "the implicit receive marker is a signal, not the owner's reply"
    );
    // One owner turn may only admit the selected introspection Service.
    // Drive that owner alone until its original reply has actually published.
    // The transferable reply first queues an arrival notice on this scheduler.
    // Its resident claim is installed when the requester next drains that notice.
    assert!(
        scheds[SCHED_P].cross_sched_inbox_is_empty(),
        "the sibling's reply must be the first queued requester notice"
    );
    let mut reply_queued = false;
    for _ in 0..DRIVE_BUDGET {
        let step = scheds[SCHED_Q].run_one();
        assert!(
            !scheds[SCHED_P].test_has_parked_direct_process_bif_trap(&p),
            "the sibling reply must not park a direct IO trap"
        );
        assert!(
            !matches!(
                step,
                RunResult::Exception(_, _)
                    | RunResult::NodeTerminated(_)
                    | RunResult::HaltRequested(_)
            ),
            "the sibling owner must publish its reply: {step:?}"
        );
        if !scheds[SCHED_P].cross_sched_inbox_is_empty() {
            reply_queued = true;
            break;
        }
    }
    assert!(
        reply_queued,
        "the sibling must queue its original reply arrival notice"
    );

    // A published arrival notice precedes construction of its resident reply.
    // Only that typed owner may delay the first executable await_result slice.
    let mut tail_return_completed = false;
    for _ in 0..DRIVE_BUDGET {
        let resumed = scheds[SCHED_P].run_one();
        assert!(
            !scheds[SCHED_P].test_has_parked_direct_process_bif_trap(&p),
            "the answered BEAM await must not leave a parked direct trap"
        );
        match resumed {
            RunResult::Waiting(ref pid) if pid == &p => {
                assert_eq!(
                    scheds[SCHED_P].test_with_resident(&p, |process| (
                        process.status.clone(),
                        process.synchronous_port_call,
                        process.pending_trap.is_some(),
                    )),
                    Some((dreamvm_process::ProcessStatus::Waiting, true, false)),
                    "only the retained reply-construction owner may delay execution"
                );
                assert!(
                    !scheds[SCHED_P].test_has_completed_return(&p),
                    "a construction wait must precede the completed tail return"
                );
            }
            RunResult::Yielded(ref pid) if pid == &p => {
                assert!(
                    scheds[SCHED_P].test_has_completed_return(&p),
                    "the first executable slice must retain its completed tail return"
                );
                tail_return_completed = true;
                break;
            }
            other => panic!("reply construction or the first tail-return slice failed: {other:?}"),
        }
    }
    assert!(
        tail_return_completed,
        "the original reply must finish construction and its first executable slice within the driver budget"
    );

    // Exit publication detaches the completed resident result through its
    // existing inventory transaction after execution has already returned.
    for _ in 0..DRIVE_BUDGET {
        let step = scheds[SCHED_P].run_one();
        assert!(
            !scheds[SCHED_P].test_has_parked_direct_process_bif_trap(&p),
            "tail return publication must not park a direct IO trap"
        );
        match step {
            RunResult::Exited(pid, _, value) if pid == p => {
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).expect("project same-slot reply"),
                    Term::Tuple(vec![atom_term("messages"), Term::Nil])
                );
                return;
            }
            RunResult::Exception(pid, error) if pid == p => {
                panic!("same-slot reply publication raised {error:?}");
            }
            _ => {}
        }
    }
    panic!("same-slot reply did not publish its completed return within the driver budget");
}

/// `process_info(SiblingPid, status)` from sched 0 for a live receiver on sched 1
/// returns `{status, waiting}` (a LAYER-6 key resolved at the owner while the
/// target is parked). Pre-5f the sibling-owned record missed locally -> the
/// generic BIF returned `undefined`. This is the headline correctness fix.
#[test]
fn process_info_status_of_sibling_returns_waiting() {
    let (mut scheds, placement) = two_scheds();
    let q = spawn_target_q(&mut scheds, &placement);

    let result = run_probe(&mut scheds, &placement, "status", &q, atom_term("status"));

    // `{status, waiting}` -- the parked receiver's scheduling state, NOT a
    // transient `running` (the request-for-other correction) and NOT `undefined`.
    match &result {
        Term::Tuple(t) if t.len() == 2 => {
            assert!(
                is_atom_named(&t[0], "status"),
                "key must be `status`, got {:?}",
                t[0]
            );
            assert!(
                is_atom_named(&t[1], "waiting"),
                "sibling receiver status must be `waiting`, got {:?} (pre-5f bug: `undefined`)",
                t[1]
            );
        }
        other => panic!("expected {{status, waiting}}, got {other:?}"),
    }
}

/// `process_info(SiblingPid, current_function)` -- a LAYER-7 key served at the
/// target's own slot via the shared snapshot builder. The parked `loop/0`
/// receiver reports `{current_function, {Mod, loop, 0}}`.
#[test]
fn process_info_current_function_of_sibling_resolves() {
    let (mut scheds, placement) = two_scheds();
    let q = spawn_target_q(&mut scheds, &placement);

    let result = run_probe(
        &mut scheds,
        &placement,
        "curfun",
        &q,
        atom_term("current_function"),
    );

    match &result {
        Term::Tuple(t) if t.len() == 2 => {
            assert!(is_atom_named(&t[0], "current_function"));
            match &t[1] {
                // {Mod, loop, 0} -- the receiver's running function.
                Term::Tuple(mfa) if mfa.len() == 3 => {
                    assert!(
                        is_atom_named(&mfa[1], "loop"),
                        "fn must be `loop`, got {:?}",
                        mfa[1]
                    );
                    assert!(
                        matches!(&mfa[2], Term::SmallInteger(0) | Term::Integer(0)),
                        "arity 0"
                    );
                }
                other => panic!("expected {{Mod, loop, 0}}, got {other:?} (pre-5f: undefined)"),
            }
        }
        other => panic!("expected {{current_function, MFA}}, got {other:?}"),
    }
}

/// `process_info(SiblingPid, message_queue_len)` -- a LAYER-6 numeric key. A
/// freshly-parked receiver has an empty mailbox -> `{message_queue_len, 0}`.
#[test]
fn process_info_message_queue_len_of_sibling_resolves() {
    let (mut scheds, placement) = two_scheds();
    let q = spawn_target_q(&mut scheds, &placement);

    let result = run_probe(
        &mut scheds,
        &placement,
        "mqlen",
        &q,
        atom_term("message_queue_len"),
    );

    match &result {
        Term::Tuple(t) if t.len() == 2 => {
            assert!(is_atom_named(&t[0], "message_queue_len"));
            assert!(
                matches!(&t[1], Term::SmallInteger(0) | Term::Integer(0)),
                "empty mailbox -> 0, got {:?} (pre-5f: undefined)",
                t[1]
            );
        }
        other => panic!("expected {{message_queue_len, 0}}, got {other:?}"),
    }
}

/// The LIST form `process_info(SiblingPid, [status, current_function,
/// message_queue_len])` returns the ALWAYS_WRAP `[{Key, Value}, ...]` in request
/// order, mixing owner-resolved layer-6 keys and target-served layer-7 keys.
#[test]
fn process_info_list_form_of_sibling_resolves() {
    let (mut scheds, placement) = two_scheds();
    let q = spawn_target_q(&mut scheds, &placement);

    let key_list = Term::List {
        elements: vec![
            atom_term("status"),
            atom_term("current_function"),
            atom_term("message_queue_len"),
        ],
        tail: Box::new(Term::Nil),
    };
    let result = run_probe(&mut scheds, &placement, "list", &q, key_list);

    let entries = match &result {
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements,
        other => panic!("expected proper list, got {other:?}"),
    };
    assert_eq!(
        entries.len(),
        3,
        "three entries in request order, got {entries:?}"
    );

    // entry 0: {status, waiting}
    match &entries[0] {
        Term::Tuple(t) if t.len() == 2 => {
            assert!(is_atom_named(&t[0], "status"));
            assert!(is_atom_named(&t[1], "waiting"), "status: {:?}", t[1]);
        }
        other => panic!("entry 0 must be {{status, waiting}}, got {other:?}"),
    }
    // entry 1: {current_function, {Mod, loop, 0}}
    match &entries[1] {
        Term::Tuple(t) if t.len() == 2 => {
            assert!(is_atom_named(&t[0], "current_function"));
            assert!(matches!(&t[1], Term::Tuple(m) if m.len() == 3));
        }
        other => panic!("entry 1 must be {{current_function, MFA}}, got {other:?}"),
    }
    // entry 2: {message_queue_len, 0}
    match &entries[2] {
        Term::Tuple(t) if t.len() == 2 => {
            assert!(is_atom_named(&t[0], "message_queue_len"));
            assert!(matches!(&t[1], Term::SmallInteger(0) | Term::Integer(0)));
        }
        other => panic!("entry 2 must be {{message_queue_len, 0}}, got {other:?}"),
    }
}

/// `process_info(SiblingPid, links)` -- a LAYER-6 list key. A freshly-parked
/// receiver with no links reports `{links, []}` (OTP 29.0.5: `{links,[]}`).
#[test]
fn process_info_links_of_sibling_resolves() {
    let (mut scheds, placement) = two_scheds();
    let q = spawn_target_q(&mut scheds, &placement);

    let result = run_probe(&mut scheds, &placement, "links", &q, atom_term("links"));
    match &result {
        Term::Tuple(t) if t.len() == 2 => {
            assert!(is_atom_named(&t[0], "links"));
            assert!(matches!(&t[1], Term::Nil), "no links -> [], got {:?}", t[1]);
        }
        other => panic!("expected {{links, []}}, got {other:?} (pre-5f: undefined)"),
    }
}

/// `process_info(SiblingPid, registered_name)` for an UNREGISTERED process is the
/// BARE empty list `[]` (the single-key absence sentinel), NOT `{registered_name,
/// []}` -- OTP 29.0.5 returns `[]`. Proves the single-key shape (no ALWAYS_WRAP)
/// survives the cross-scheduler round-trip.
#[test]
fn process_info_registered_name_of_unregistered_sibling_is_bare_nil() {
    let (mut scheds, placement) = two_scheds();
    let q = spawn_target_q(&mut scheds, &placement);

    let result = run_probe(
        &mut scheds,
        &placement,
        "regname",
        &q,
        atom_term("registered_name"),
    );
    assert!(
        matches!(&result, Term::Nil),
        "unregistered registered_name is bare [], got {result:?} (pre-5f: undefined)"
    );
}

/// `process_info(DeadSiblingPid, status)` returns `undefined` (OTP semantics):
/// the owner's drain sees no record and replies `undefined` straight back -- it
/// must NOT hang waiting for a serve slot that never comes (the exit-between-
/// request-and-reply race).
#[test]
fn process_info_of_dead_sibling_returns_undefined() {
    let (mut scheds, placement) = two_scheds();
    let q = spawn_target_q(&mut scheds, &placement);

    // Kill Q and drain its scheduler so it is fully gone before P asks.
    scheds[SCHED_Q].terminate_process(&q, ExitReason::Normal);
    for _ in 0..16 {
        let _ = scheds[SCHED_Q].run_one();
    }
    assert!(
        !scheds[SCHED_Q].test_contains_resident(&q),
        "Q must be reaped before the probe"
    );

    let result = run_probe(&mut scheds, &placement, "dead", &q, atom_term("status"));
    assert!(
        is_atom_named(&result, "undefined"),
        "process_info of a dead sibling must be `undefined`, got {result:?}"
    );
}

/// The primitive is N-agnostic: at N=4, with P on scheduler 0 and the target on
/// scheduler 3, `process_info(SiblingPid, status)` still routes -> serves ->
/// replies -> resumes. Drives the routing across a larger set (the request goes
/// to the resolved home index 3, the reply back to 0) to prove the home-index
/// routing is not hardwired to a two-scheduler pair.
#[test]
fn process_info_of_sibling_resolves_at_n4() {
    let (mut scheds, placement) = n_scheds(4);
    let q = spawn_target_on(&mut scheds, &placement, 3);

    // status (layer-6, owner-resolved while parked).
    let status = run_probe(&mut scheds, &placement, "n4status", &q, atom_term("status"));
    match &status {
        Term::Tuple(t) if t.len() == 2 => {
            assert!(is_atom_named(&t[0], "status"));
            assert!(is_atom_named(&t[1], "waiting"), "status: {:?}", t[1]);
        }
        other => panic!("N=4 expected {{status, waiting}}, got {other:?}"),
    }

    // current_function (layer-7, served at the target's own slot on scheduler 3).
    let curfun = run_probe(
        &mut scheds,
        &placement,
        "n4curfun",
        &q,
        atom_term("current_function"),
    );
    match &curfun {
        Term::Tuple(t) if t.len() == 2 => {
            assert!(is_atom_named(&t[0], "current_function"));
            assert!(matches!(&t[1], Term::Tuple(m) if m.len() == 3));
        }
        other => panic!("N=4 expected {{current_function, MFA}}, got {other:?}"),
    }
}
