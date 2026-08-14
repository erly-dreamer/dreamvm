//! Cross-scheduler process-ALIAS send routing (multi-scheduler K-A chunk 5e).
//!
//! # The bug this guards
//!
//! A process alias (`erlang:alias/0,1`, the OTP 24+ alias-ref send target, the
//! `gen` `[alias|Ref]` reply tag) resolves to a single owning process for the
//! whole node. Before this fix the alias->owner map (`alias_table`) lived PER
//! `ProcessTable` -- i.e. per scheduler -- AND the resolved owner was delivered
//! to via a BARE per-scheduler `send_with_token`. Both halves break at N>1:
//!
//! - **Per-scheduler table:** an alias created by a process homed on scheduler A
//!   landed only in scheduler A's `alias_table`. A `send(Alias, Msg)` running on
//!   scheduler B resolved against scheduler B's EMPTY table -> `undefined` -> the
//!   message was silently dropped.
//! - **Bare send:** even with the alias resolved, the owner pid is delivered to
//!   with a per-scheduler `send_with_token`, which misses a sibling-owned owner
//!   and drops the message.
//!
//! This is the SAME class as the chunk-5c per-scheduler registered-name registry
//! and the chunk-5d bare-lookup registered-name send: an identity with no
//! home-scheduler encoding must resolve against ONE node-global table, and the
//! resolved owner must be reached through the cross-scheduler send seam
//! (`deliver_to_local_pid_routed`).
//!
//! It is the concrete N>1 blocker the keystone names as 5e: Elixir's `Task.async`
//! replies to the task's ALIAS (`Task.ref = :erlang.alias(pid)`). Under the
//! retired movement implementation, a task stolen onto a sibling scheduler
//! sent its reply to the owner's alias, the resolve missed the per-scheduler
//! split, and the bare send missed the sibling-owned owner. The reply was
//! dropped, and `Task.await` saw only the monitor `DOWN` -> `(EXIT) normal`,
//! crashing `mix compile`'s parallel protocol consolidation
//! (`Task.async_stream` over all protocols) at N>1.
//!
//! # Why these tests are deterministic
//!
//! Two real `Scheduler`s built by `SchedulerSet::build_with_home_of`
//! over one shared `Environment`, P pinned to scheduler 0 and Q to scheduler 1
//! by the explicit resolver. Fixed residency keeps both processes on those
//! owners. The alias is created for P (owner on scheduler 0); the send runs on
//! scheduler 1's `&mut ProcessTable` (Q's home);
//! the cross-scheduler arm enqueues onto scheduler 0's inbox; scheduler 0's
//! `run_one` drains it into P's mailbox. Every step is explicit -- no thread
//! races. At N=1 the same primitives take the local fast path (covered by the
//! existing `dreamvm-process` alias tests).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Register};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid as DreamPid, ReprView, Term};

type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}

const SCHED_P: usize = 0;
const SCHED_Q: usize = 1;

/// A module whose single 0-arity function parks forever in `receive` -- a live
/// table entry with a mailbox, never self-consuming.
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let mod_name = atoms
        .intern(&format!("xalias_recv_{suffix}"))
        .expect("intern module name");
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
        mod_name,
        vec![FunctionIr {
            name: func_name.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func_name)
}

/// Spawn a parked receiver on `sched` and drive until it parks (Waiting).
fn spawn_parked_receiver(sched: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, func) = recv_loop_module(sched.atom_table(), suffix);
    let pid = sched.spawn(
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

/// Build a two-scheduler set with P fixed on scheduler 0 and Q fixed on
/// scheduler 1. Returns the schedulers plus P and Q.
fn two_scheds_with_pinned_pair() -> (Vec<Scheduler>, DreamPid, DreamPid) {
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

    assert!(scheds[SCHED_P].process_table().get(&p).is_some());
    assert!(scheds[SCHED_P].process_table().get(&q).is_none());
    assert!(scheds[SCHED_Q].process_table().get(&q).is_some());
    assert!(scheds[SCHED_Q].process_table().get(&p).is_none());

    (scheds, p, q)
}

/// Drive a scheduler a few slots so a freshly-enqueued cross-sched inbox signal
/// is drained + applied.
fn settle(sched: &mut Scheduler) {
    for _ in 0..8 {
        let _ = sched.run_one();
    }
}

/// Whether `msg` is the `{tag, payload}` 2-tuple this test sends as a reply.
fn is_reply_tuple(msg: &Term, tag: &str) -> bool {
    let ReprView::Tuple(t) = msg.view() else {
        return false;
    };
    if t.len() != 2 {
        return false;
    }
    matches!(t.first().map(|e| e.view()), Some(ReprView::Atom(a)) if a.atom().as_str() == tag)
}

// ---------------------------------------------------------------------------
// the shared node-global alias table
// ---------------------------------------------------------------------------

/// An alias registered for P (homed on scheduler 0) must resolve from scheduler
/// 1's table. Pre-fix the per-scheduler `alias_table` split makes scheduler 1's
/// table return `None`.
#[test]
fn alias_registered_on_sched0_resolves_on_sched1() {
    let (mut scheds, p, _q) = two_scheds_with_pinned_pair();

    // P creates an alias for itself (the entry lands in the shared registry via
    // scheduler 0's table handle).
    let alias = scheds[SCHED_P]
        .process_table()
        .identity_domain()
        .mint_ref([77, 0, 0])
        .expect("valid local alias");
    scheds[SCHED_P]
        .process_table_mut()
        .insert_alias(alias.clone(), p.clone());

    // Resolve from the SIBLING scheduler's table -- must see P.
    let owner = scheds[SCHED_Q].process_table().resolve_alias(&alias);
    assert_eq!(
        owner,
        Some(p.clone()),
        "an alias registered on scheduler 0 must resolve to its owner from \
         scheduler 1 (the node-global alias table must be shared, not \
         per-scheduler)"
    );
}

/// All sibling schedulers must share ONE node-global alias table (the Arc-share
/// the fix installs at sibling construction).
#[test]
fn sibling_schedulers_share_one_alias_table() {
    let (scheds, _p, _q) = two_scheds_with_pinned_pair();
    let handle0 = scheds[SCHED_P].process_table().alias_registry_handle();
    let handle1 = scheds[SCHED_Q].process_table().alias_registry_handle();
    assert!(
        Arc::ptr_eq(&handle0, &handle1),
        "sibling schedulers must share one node-global alias table"
    );
}

// ---------------------------------------------------------------------------
// cross-scheduler alias send routing (the Task.async reply)
// ---------------------------------------------------------------------------

/// The end-to-end 5e reproducer: a message sent to P's ALIAS from a process on a
/// DIFFERENT scheduler must reach P's mailbox.
///
/// This is exactly the Elixir `Task.async`/`Task.await` reply shape: the owner P
/// (on scheduler 0) holds an alias; a worker Q (on scheduler 1) replies with
/// `send(Alias, {reply, Value})`. The send runs on scheduler 1's table (Q's
/// home), resolves the alias to P via the node-global registry, and routes the
/// message to P's home scheduler (0) via the chunk-5d seam. After scheduler 0
/// drains its inbox the reply is in P's mailbox.
///
/// Pre-fix: the per-scheduler alias table miss (or the bare sibling send) drops
/// the reply -- P's mailbox stays empty (the `Task.await` `(EXIT) normal` crash).
#[test]
fn alias_send_from_sibling_reaches_owner_mailbox() {
    let (mut scheds, p, q) = two_scheds_with_pinned_pair();

    // P registers an alias for itself.
    let alias = scheds[SCHED_P]
        .process_table()
        .identity_domain()
        .mint_ref([91, 0, 0])
        .expect("valid local alias");
    scheds[SCHED_P]
        .process_table_mut()
        .insert_alias(alias.clone(), p.clone());

    // Q (on scheduler 1) sends `{reply, ok}` to P's alias. The send runs on
    // scheduler 1's table -- P is NOT resident there.
    let alias_term = Term::reference(alias.clone());
    let reply = Term::tuple(vec![
        Term::atom_indexed(scheds[SCHED_Q].atom_table().intern("reply").unwrap()),
        Term::atom_indexed(scheds[SCHED_Q].atom_table().intern("ok").unwrap()),
    ]);
    let delivered = scheds[SCHED_Q]
        .process_table_mut()
        .deliver_send(&q, &alias_term, &reply, true)
        .expect("alias send must not be a shape error");
    assert_eq!(
        delivered,
        Some(p.clone()),
        "the alias send must resolve to P and route to its home (not drop, not \
         badarg) -- the alias is node-global and the owner is sibling-owned"
    );

    // P's mailbox is still empty: the message is on scheduler 0's cross-sched
    // inbox, not yet drained.
    assert_eq!(
        scheds[SCHED_P]
            .process_table()
            .get(&p)
            .expect("P on sched 0")
            .inbox
            .message_len(),
        0,
        "the routed alias send is on scheduler 0's inbox, not P's mailbox yet"
    );

    // Drain scheduler 0's inbox: the reply lands in P's mailbox.
    settle(&mut scheds[SCHED_P]);

    let p_proc = scheds[SCHED_P]
        .process_table()
        .get(&p)
        .expect("P still on sched 0");
    assert_eq!(
        p_proc.inbox.message_len(),
        1,
        "P must have received exactly the routed alias reply"
    );
    assert!(
        p_proc
            .inbox
            .message_iter()
            .any(|m| is_reply_tuple(m, "reply")),
        "P's mailbox must hold the {{reply, ok}} message routed from the sibling \
         scheduler via P's alias (the 5e Task.async reply that was dropped)"
    );
}
