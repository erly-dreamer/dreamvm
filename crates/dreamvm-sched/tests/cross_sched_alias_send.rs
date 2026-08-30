//! Cross-scheduler process-ALIAS send routing (multi-scheduler K-A chunk 5e).
//!
//! # The bug this guards
//!
//! A process alias (`erlang:alias/0,1`, the OTP 24+ alias-ref send target, the
//! `gen` `[alias|Ref]` reply tag) resolves to a single owning process for the
//! whole node. Before this fix the alias-to-owner registry lived per scheduler,
//! and the resolved owner was delivered through a bare owner-local send. Both
//! halves break at N>1:
//!
//! - **Per-scheduler registry:** an alias created by a process homed on
//!   scheduler A landed only in scheduler A's registry. A `send(Alias, Msg)`
//!   running on scheduler B resolved against scheduler B's empty registry and
//!   silently dropped the message.
//! - **Bare send:** even with the alias resolved, the owner pid is delivered to
//!   with a per-scheduler `send_with_token`, which misses a sibling-owned owner
//!   and drops the message.
//!
//! This is the SAME class as the chunk-5c per-scheduler registered-name registry
//! and the chunk-5d bare-lookup registered-name send: an identity with no
//! home-scheduler encoding must resolve against one node-global registry, and the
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
//! scheduler 1 through Q's exact resident callback context;
//! the cross-scheduler arm enqueues onto scheduler 0's inbox; scheduler 0's
//! `run_one` drains it into P's Store-owned mailbox. Every step is explicit, with no thread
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

/// A module whose single 0-arity function parks forever in `receive`, leaving a
/// live resident with a mailbox that never self-consumes.
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let module_atom: erly_symbols::Atom = format!("xalias_recv_{suffix}")
        .parse()
        .expect("module atom");
    let function_atom: erly_symbols::Atom = "loop".parse().expect("function atom");
    let atom_image =
        dreamvm_ir::PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
            .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let func_locus = atom_image.locus_of(&function_atom).expect("function locus");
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
            name: func_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, atoms.intern("loop").expect("entry atom"))
}

/// Spawn a parked receiver on `sched` and drive until it parks (Waiting).
fn spawn_parked_receiver(sched: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, func) = recv_loop_module(sched.atom_table(), suffix);
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate parked receiver module");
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

    assert!(scheds[SCHED_P].test_contains_resident(&p));
    assert!(!scheds[SCHED_P].test_contains_resident(&q));
    assert!(scheds[SCHED_Q].test_contains_resident(&q));
    assert!(!scheds[SCHED_Q].test_contains_resident(&p));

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
// the shared node-global alias registry
// ---------------------------------------------------------------------------

/// An alias registered for P (homed on scheduler 0) must resolve from scheduler
/// 1's registry. Before the fix, the per-scheduler split made scheduler 1
/// return `None`.
#[test]
fn alias_registered_on_sched0_resolves_on_sched1() {
    let (mut scheds, p, _q) = two_scheds_with_pinned_pair();

    // P creates an alias for itself through scheduler 0's shared registry
    // handle.
    let alias = scheds[SCHED_P]
        .vm_identity_domain()
        .mint_ref([77, 0, 0])
        .expect("valid local alias");
    scheds[SCHED_P]
        .test_with_resident_ops(|residents| residents.insert_alias(alias.clone(), p.clone()));

    // Resolve from the sibling scheduler's registry. It must see P.
    let owner = scheds[SCHED_Q].test_with_resident_ops(|residents| residents.resolve_alias(&alias));
    assert_eq!(
        owner,
        Some(p.clone()),
        "an alias registered on scheduler 0 must resolve to its owner from \
         scheduler 1 (the node-global alias registry must be shared, not \
         per-scheduler)"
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
/// `send(Alias, {reply, Value})`. The send runs through scheduler 1's resident
/// operations, resolves the alias to P via the node-global registry, and routes
/// the message to P's home scheduler (0) via the chunk-5d seam. After scheduler
/// 0 drains its inbox the reply is in P's mailbox.
///
/// Before the fix, the per-scheduler alias-registry miss or bare sibling send
/// dropped the reply. P's mailbox stayed empty and `Task.await` observed only
/// the `(EXIT) normal` crash.
#[test]
fn alias_send_from_sibling_reaches_owner_mailbox() {
    let (mut scheds, p, q) = two_scheds_with_pinned_pair();

    // P registers an alias for itself.
    let alias = scheds[SCHED_P]
        .vm_identity_domain()
        .mint_ref([91, 0, 0])
        .expect("valid local alias");
    scheds[SCHED_P]
        .test_with_resident_ops(|residents| residents.insert_alias(alias.clone(), p.clone()));

    // Q (on scheduler 1) sends `{reply, ok}` to P's alias. P is not resident in
    // scheduler 1's Store.
    let alias_term = Term::reference(alias.clone());
    let reply = Term::tuple(vec![
        Term::atom_indexed(scheds[SCHED_Q].atom_table().intern("reply").unwrap()),
        Term::atom_indexed(scheds[SCHED_Q].atom_table().intern("ok").unwrap()),
    ]);
    let delivered = scheds[SCHED_Q]
        .test_with_resident_ops(|residents| residents.deliver_send(&q, &alias_term, &reply, true))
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
            .test_with_resident(&p, |process| process.inbox.message_len())
            .expect("P on sched 0"),
        0,
        "the routed alias send is on scheduler 0's inbox, not P's mailbox yet"
    );

    // Drain scheduler 0's inbox: the reply lands in P's mailbox.
    settle(&mut scheds[SCHED_P]);

    scheds[SCHED_P]
        .test_with_resident(&p, |p_proc| {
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
        })
        .expect("P still on sched 0");
}
