//! Cross-scheduler seq_trace token fidelity (#96b).
//!
//! # The residual this guards
//!
//! A tokenless USER send (`Pid ! Msg` / `erlang:send`) attaches OTP's `NIL`
//! message token, so a token-holding receiver RESETS its active seq_trace token
//! to `[]` on receive; a send under an active token INSTALLS it. The resident
//! `N = 1` path already does this (#90). At `N > 1`, when the target lives on a
//! SIBLING scheduler, the delivery crosses the scheduler seam as a
//! `CrossSchedSignal::Send`. That envelope carried NO token, so a cross-scheduler
//! user send DROPPED the sender's token entirely -- the receiver PRESERVED
//! (kept its stale token) instead of resetting, and an active token was lost
//! rather than installed. This is the cross-scheduler half of the send-reset
//! residual.
//!
//! The fix carries the sender's three-state token across the seam in the layer-4
//! `StagedToken` transport shape (converted `MsgToken` <-> `StagedToken` at the
//! `dreamvm-process` boundary), so a tokenless cross-scheduler user send RESETS
//! and an active one INSTALLS -- exactly as the resident path does.
//!
//! # Why this is deterministic
//!
//! Two real `Scheduler`s built by `SchedulerSet::build_with_home_of`
//! with explicit fixed placement: P is pinned to scheduler zero and Q to
//! scheduler one. The send runs under P's exact scheduler-zero lease; Q is
//! sibling-owned, so the message is staged into Q's producer via
//! the ADR-0022 decoupled-delivery path; `ingest` folds it into Q's inbox, and we
//! read the seq_trace token ATTACHED to the delivered message (the state the
//! interpreter's `remove_message` reads to reset / install on receive). The OTP
//! observable is the same reset/install regardless of scheduler placement, pinned
//! by the `dreamvm escript` `dream_seq_trace_send_reset_diff` differential.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage, Register,
};
use dreamvm_process::{MsgToken, SeqTraceToken, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid as DreamPid, Term, VmIdentityDomain};

const SCHED_P: usize = 0;
const SCHED_Q: usize = 1;

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> (u32, u32) {
    pid.local_parts(domain)
        .expect("placement only tracks pids owned by this VM")
}

/// A module whose single 0-arity function parks forever in `receive` (never
/// self-consuming), so a delivered message stays in the inbox for inspection.
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let module_atom: erly_symbols::Atom =
        format!("xseq_recv_{suffix}").parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "loop".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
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

fn spawn_parked_receiver(sched: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, func) = recv_loop_module(sched.atom_table(), suffix);
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact receive owner");
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if let RunResult::Drained = sched.run_one() {
            break;
        }
    }
    pid
}

/// Two schedulers with P fixed on 0 and Q fixed on 1. Returns schedulers plus P
/// and Q. The `InboxDirectory` is installed at N>1, so a sibling-owned send
/// takes the production ADR-0022 decoupled-delivery (producer) path.
fn two_scheds_with_pinned_pair() -> (Vec<Scheduler>, DreamPid, DreamPid) {
    const N: usize = 2;
    let placement: Arc<Mutex<HashMap<(u32, u32), usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let resolver_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        N,
        Arc::new(move |pid: &dreamvm_term::Pid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &resolver_domain))
                .unwrap_or(&0)
        }),
    );
    let mut scheds = set.into_schedulers();

    let p = spawn_parked_receiver(&mut scheds[SCHED_P], "p");
    placement.lock().unwrap().insert(
        local_pid_key(&p, scheds[SCHED_P].vm_identity_domain()),
        SCHED_P,
    );
    let q = spawn_parked_receiver(&mut scheds[SCHED_Q], "q");
    placement.lock().unwrap().insert(
        local_pid_key(&q, scheds[SCHED_Q].vm_identity_domain()),
        SCHED_Q,
    );

    assert!(!scheds[SCHED_P].test_contains_resident(&q));
    assert!(scheds[SCHED_Q].test_contains_resident(&q));
    (scheds, p, q)
}

/// Fold Q's staged producer entries into its inbox and consume the head
/// message's seq_trace token. Uses `ingest` directly (rather than running Q's
/// slot) so the assertion is on the delivered token, independent of Q's own
/// receive progress.
fn delivered_token_on_q(sched: &mut Scheduler, q: &DreamPid) -> Option<MsgToken> {
    sched.test_with_resident_ops(|residents| residents.ingest(q));
    sched
        .test_with_resident_mut_preserving_membership(q, |process| {
            process.inbox.consume_current_message()
        })
        .expect("Q resident")
}

fn set_token(sched: &mut Scheduler, pid: &DreamPid, label: i64) {
    let tok = SeqTraceToken {
        label: Term::int(label),
        ..Default::default()
    };
    sched
        .test_with_resident_mut_preserving_membership(pid, |process| {
            process.flags.seq_trace_token = Some(tok);
        })
        .expect("pid resident");
}

// ---------------------------------------------------------------------------
// Tokenless cross-scheduler user send RESETS
// ---------------------------------------------------------------------------

/// P (scheduler 0, TOKENLESS) sends a plain message to Q (scheduler 1), which
/// holds an active token. The message must cross the seam carrying `MsgToken::Nil`
/// (RESET) so Q resets its active token on receive -- pre-fix the envelope dropped
/// the token and Q PRESERVED.
#[test]
fn tokenless_cross_sched_send_resets_the_sibling_receiver() {
    let (mut scheds, p, q) = two_scheds_with_pinned_pair();
    // Q holds a token so the reset is meaningful; P is tokenless (fresh spawn).
    set_token(&mut scheds[SCHED_Q], &q, 55);

    let to_q = Term::pid(q.clone());
    let routed = scheds[SCHED_P].test_with_resident_ops(|residents| {
        residents.deliver_send(&p, &to_q, &Term::int(1), false)
    });
    assert!(
        matches!(routed, Ok(Some(_))),
        "a send to a sibling-owned pid must route (Ok(Some)); got {routed:?}"
    );

    assert_eq!(
        delivered_token_on_q(&mut scheds[SCHED_Q], &q),
        Some(MsgToken::Nil),
        "a TOKENLESS cross-scheduler user send must carry MsgToken::Nil (RESET) \
         across the seam, not collapse to PRESERVE -- the #96b residual"
    );
}

// ---------------------------------------------------------------------------
// Active-token cross-scheduler user send INSTALLS
// ---------------------------------------------------------------------------

/// P (scheduler 0) sends UNDER an active token (label 88) to Q (scheduler 1). The
/// token must survive the seam and INSTALL on Q -- pre-fix it was dropped and Q
/// saw PRESERVE.
#[test]
fn active_token_cross_sched_send_installs_on_the_sibling_receiver() {
    let (mut scheds, p, q) = two_scheds_with_pinned_pair();
    set_token(&mut scheds[SCHED_P], &p, 88);

    let to_q = Term::pid(q.clone());
    let routed = scheds[SCHED_P].test_with_resident_ops(|residents| {
        residents.deliver_send(&p, &to_q, &Term::int(2), false)
    });
    assert!(
        matches!(routed, Ok(Some(_))),
        "send must route; got {routed:?}"
    );

    match delivered_token_on_q(&mut scheds[SCHED_Q], &q) {
        Some(MsgToken::Token(t)) => assert_eq!(
            t.label,
            Term::int(88),
            "the installed token must be the sender's token (label 88)"
        ),
        other => panic!(
            "an active-token cross-scheduler user send must INSTALL the token \
             across the seam; got {other:?}"
        ),
    }
}
