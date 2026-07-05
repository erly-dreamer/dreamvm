//! Serving-flip HOP 13: does a REAL caller parked in a *selective* `receive`
//! keep its resume frame -- the continuation IP plus the Y-register holding the
//! awaited reference -- bit-identically across a cross-scheduler migration MOVE?
//!
//! # The seam HOP 8 never exercised
//!
//! The serving core-scale flip (`serving_steal_enabled()`) has been blocked
//! twelve hops by a ~1/36k migration-gated `gen_server:call` orphan. HOP 11-12's
//! real-daemon capture localized it precisely: the owner mints a `{alias,
//! demonitor}` alias, PARKS in a selective gen:call receive, and after a
//! migration RESUMES at a COHERENT-BUT-WRONG receive frame -- awaiting a DIFFERENT
//! ref than the one whose reply arrived. The reply is peeked (`held=true`) but
//! re-parked, orphaning to the main loop's `handle_info`; the alias leaks.
//!
//! HOP 8's 320k-migration real-thread rig used a SYNTHETIC receiver -- a
//! match-ANY `receive Msg -> ok` (`serving_realthread_stress.rs`). It never
//! exercised a REAL selective receive whose match is gated on a reference bound in
//! a Y-register (the `Mref` the gen:call awaits). So the one link HOP 11-12 named
//! -- the parked selective-receive caller's `resume_ip` + its Y-frame Mref, ACROSS
//! a migration -- was never asserted. This test closes exactly that seam.
//!
//! # What it drives
//!
//! A real interp process parked in a genuine selective receive:
//! ```text
//!   await(Ref) ->
//!     receive Ref -> Ref end.          % matches ONLY the Ref bound in Y(0)
//! ```
//! built from real `Allocate` / `LoopRec` / `IsEqExact`(X0, Y0) / `LoopRecEnd` /
//! `Wait` opcodes, so the match GATES on `Ref =:= Y(0)` -- the discriminator HOP
//! 8's match-any receiver lacked. It is driven through real `Scheduler`s (steal
//! ON, `build_with_home_of`) and migrated by the REAL machinery
//! (`MigrateRequest` -> `grant_migration` -> `pack_for_migration` + `pack_task`
//! -> route `Migrate` -> `install_migration`).
//!
//! Two independent oracles bracket the migration:
//!
//!   1. **Raw frame snapshot** (`Scheduler::debug_resume_frame`): the continuation
//!      IP, the Y-frame shape, and the Y(0) reference are snapshotted on the victim
//!      just before the steal and on the thief just after it, and asserted
//!      byte-identical. A migration that shifted the `resume_ip`, the Y-window, or
//!      the awaited Mref would diverge here.
//!   2. **Behavioural resume** (the orphan symptom itself): after migration the
//!      reply for THAT ref is delivered and the thief driven to quiescence. A
//!      faithful resume matches the awaited Mref and EXITS with it; a corrupted
//!      resume frame would await a different/garbage ref and leave the reply
//!      stranded (the orphan). A teeth control delivers a DIFFERENT ref and asserts
//!      it does NOT match (stays parked), proving the receive genuinely gates on
//!      the Y(0) reference so the GREEN above is not vacuous.
//!
//! OTP contract: a migrated/suspended process resumes at EXACTLY its saved
//! continuation with its full stack + Y-registers intact.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Operand, Register};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{
    CrossSchedSignal, EntryPoint, ResumeFrameSnapshot, RunResult, Scheduler, SchedulerSet,
};
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef, ReprView, Term};
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};

const VICTIM: usize = 0;
const THIEF: usize = 1;

/// A caller parked in a SELECTIVE receive that matches only the reference bound in
/// `Y(0)`: `await(Ref) -> receive Ref -> Ref end`. `arity` 1, `Ref` arriving in
/// `X0` at entry. The match is a real `IsEqExact(X0, Y0)`, so a non-matching
/// message is scanned past (`LoopRecEnd` advances the save pointer) and only the
/// awaited reference is consumed. On a match the process returns the matched ref,
/// so a faithful resume EXITS with the awaited `Ref`.
///
/// ```text
///   Label 1 (entry):
///     Allocate {stack_need: 1, live: 1}
///     Move X0 -> Y0                 % stash the awaited Ref in a Y-register
///   Label 10 (recv_head):
///     LoopRec {fail: Label 11, dst: X0}     % peek next message into X0
///     IsEqExact {fail: Label 12, a: X0, b: Y0}   % match ONLY the awaited ref
///     RemoveMessage
///     Move Y0 -> X0                 % return the matched ref
///     Deallocate {n: 1}
///     Return
///   Label 12 (looprecend):
///     LoopRecEnd {start: Label 10}  % non-match: advance save_ptr, re-peek
///   Label 11 (wait):
///     Wait {start: Label 10}        % empty: park; on a wake retry recv_head
/// ```
fn selective_ref_receiver(
    atoms: &AtomTable,
    suffix: &str,
) -> (DreamModule, dreamvm_term::AtomIndex) {
    let mod_name = atoms
        .intern(&format!("srf_await_{suffix}"))
        .expect("intern module name");
    let func_name = atoms.intern("await").expect("intern await");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Allocate {
            stack_need: 1,
            live: 1,
        },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(0),
        },
        Instruction::Label { n: 10 },
        Instruction::LoopRec {
            fail: Label(11),
            dst: Register::X(0),
        },
        Instruction::IsEqExact {
            fail: Label(12),
            a: Operand::Register(Register::X(0)),
            b: Operand::Register(Register::Y(0)),
        },
        Instruction::RemoveMessage,
        Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(0),
        },
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
        Instruction::Label { n: 12 },
        Instruction::LoopRecEnd { start: Label(10) },
        Instruction::Label { n: 11 },
        Instruction::Wait { start: Label(10) },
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
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func_name)
}

fn make_ref(seed: u32) -> ErlRef {
    let node: Atom = "nonode@nohost".parse().expect("valid atom");
    ErlRef::new(node, 0, &[seed]).expect("valid ref")
}

fn ref_term(erl_ref: &ErlRef) -> Term {
    Term::reference(DreamRef::new(erl_ref.clone()))
}

/// Two schedulers with steal ENABLED (real migration machinery) and an explicit
/// placement resolver homing every fresh pid on the victim (0). The M1 override
/// wrapper takes over once a pid migrates.
fn two_scheds() -> (Vec<Scheduler>, Arc<Mutex<HashMap<ErlPid, usize>>>) {
    let placement: Arc<Mutex<HashMap<ErlPid, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let set = SchedulerSet::build_with_home_of(
        primary,
        2,
        Arc::new(move |pid: &ErlPid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(pid)
                .unwrap_or(&VICTIM)
        }),
    );
    (set.into_schedulers(), placement)
}

/// Spawn the selective-ref receiver on the victim awaiting `erl_ref`, and drive
/// the victim until it PARKS (`Waiting`) at its `Wait` -- so its `resume_ip` is
/// the `LoopRec` offset and `Y(0)` holds the awaited reference.
fn spawn_parked_awaiter(
    scheds: &mut [Scheduler],
    placement: &Arc<Mutex<HashMap<ErlPid, usize>>>,
    suffix: &str,
    erl_ref: &ErlRef,
) -> ErlPid {
    let (module, func) = selective_ref_receiver(scheds[VICTIM].atom_table(), suffix);
    let pid = scheds[VICTIM].spawn(
        module,
        EntryPoint {
            function: func,
            args: vec![ref_term(erl_ref)],
        },
        SpawnOpts::default(),
    );
    placement.lock().unwrap().insert(pid.clone(), VICTIM);
    for _ in 0..64 {
        let _ = scheds[VICTIM].run_one();
        if scheds[VICTIM]
            .process_table()
            .get(&pid)
            .map(|p| p.status == ProcessStatus::Waiting)
            .unwrap_or(false)
        {
            return pid;
        }
    }
    panic!("awaiter never parked (Waiting) on the victim within 64 slots");
}

/// Migrate `pid` from the victim to the thief through the REAL machinery: the
/// thief posts a `MigrateRequest` onto the victim's inbox; the victim grants +
/// packs (`pack_for_migration` + `pack_task`) + routes the `Migrate`; the thief
/// installs it. Drives both a bounded number of slots until `pid` leaves the
/// victim's table and appears on the thief's.
fn migrate_victim_to_thief(scheds: &mut [Scheduler], pid: &ErlPid) {
    scheds[THIEF].process_table().route_migration_to(
        VICTIM,
        CrossSchedSignal::MigrateRequest {
            pid: DreamPid::new(pid.clone()),
            requester_home: THIEF,
        },
    );
    for _ in 0..200 {
        let _ = scheds[VICTIM].run_one();
        let _ = scheds[THIEF].run_one();
        let on_victim = scheds[VICTIM].process_table().get(pid).is_some();
        let on_thief = scheds[THIEF].process_table().get(pid).is_some();
        if !on_victim && on_thief {
            return;
        }
    }
    panic!("pid never migrated victim -> thief within 200 slots");
}

fn is_ref_named(t: &Term, expected: &ErlRef) -> bool {
    matches!(t.view(), ReprView::Ref(r) if r.inner() == expected)
}

/// Drive the thief until `pid` exits; return the exit value, or `None` if it
/// never exits (stays parked -- the orphan) within the bounded budget.
fn drive_thief_to_exit(scheds: &mut [Scheduler], pid: &ErlPid) -> Option<Term> {
    for _ in 0..200 {
        if let RunResult::Exited(p, _, value) = scheds[THIEF].run_one()
            && &p == pid
        {
            return Some(value);
        }
        let _ = scheds[VICTIM].run_one();
    }
    None
}

/// HEADLINE: a real parked selective-receive caller's resume frame is preserved
/// bit-identically across a real cross-scheduler migration MOVE -- AND on resume
/// it matches the awaited Mref and exits with it (no orphan). This is the seam
/// HOP 8's synthetic match-any receiver never exercised.
#[test]
fn parked_selective_receive_caller_resume_frame_survives_migration_move() {
    let (mut scheds, placement) = two_scheds();
    let mref = make_ref(3207); // the HOP 12 orphaned alias, by number, for the story
    let pid = spawn_parked_awaiter(&mut scheds, &placement, "survive", &mref);

    // Snapshot the resume frame on the victim, just before the steal.
    let before: ResumeFrameSnapshot = scheds[VICTIM]
        .debug_resume_frame(&pid)
        .expect("parked awaiter has a resident task on the victim");
    // Sanity: it really parked holding the awaited Mref in Y(0).
    assert_eq!(
        before.y0_ref.as_ref(),
        Some(&mref),
        "the awaiter must hold the awaited Mref in Y(0) before migration"
    );
    assert!(
        before.y_top >= 1 && before.y_len >= 1,
        "the awaiter must have a live Y-frame before migration"
    );

    // MIGRATE through the real machinery.
    migrate_victim_to_thief(&mut scheds, &pid);

    // Snapshot again on the thief, just after the install.
    let after: ResumeFrameSnapshot = scheds[THIEF]
        .debug_resume_frame(&pid)
        .expect("migrated awaiter has a resident task on the thief");

    // ORACLE 1: the resume frame is bit-identical. A shifted resume_ip, a moved
    // Y-window, or a re-stamped Mref would diverge here.
    assert_eq!(
        before, after,
        "the parked caller's resume frame (continuation IP + Y-frame + awaited \
         Mref) must survive the migration MOVE bit-identically (OTP: a migrated \
         process resumes at exactly its saved continuation with its stack intact)"
    );

    // ORACLE 2: deliver the reply for THAT ref post-migration; a faithful resume
    // matches the awaited Mref and exits with it (the orphan symptom inverted).
    scheds[THIEF]
        .process_table_mut()
        .deliver_external(&pid, ref_term(&mref));
    let exit = drive_thief_to_exit(&mut scheds, &pid)
        .expect("the migrated awaiter must wake, match its Mref, and EXIT (not orphan)");
    assert!(
        is_ref_named(&exit, &mref),
        "the resumed selective receive must match the awaited Mref and return it, \
         got {exit:?} (a mismatch would mean the resume frame awaited a different ref)"
    );
}

/// TEETH: a migrated awaiter delivered a DIFFERENT reference does NOT match --
/// it stays parked (the reply is stranded), proving the receive genuinely gates on
/// the Y(0) reference. Without this control the headline's GREEN could be vacuous
/// (matching on shape regardless of the ref). This is the exact orphan shape: a
/// reply whose ref is not the one the parked frame awaits.
#[test]
fn migrated_awaiter_does_not_match_a_different_ref_proving_the_gate() {
    let (mut scheds, placement) = two_scheds();
    let awaited = make_ref(4100);
    let other = make_ref(4200);
    let pid = spawn_parked_awaiter(&mut scheds, &placement, "teeth", &awaited);

    migrate_victim_to_thief(&mut scheds, &pid);

    // Deliver the WRONG ref: the selective receive must scan past it and re-park.
    scheds[THIEF]
        .process_table_mut()
        .deliver_external(&pid, ref_term(&other));
    let exit = drive_thief_to_exit(&mut scheds, &pid);
    assert!(
        exit.is_none(),
        "a non-matching ref must NOT satisfy the selective receive; the awaiter \
         must stay parked (got an exit {exit:?} => the receive did not gate on Y(0))"
    );
    // The awaiter is still resident + Waiting on the thief with the unmatched
    // reply stranded -- and its resume frame still holds the ORIGINAL awaited ref.
    let frame = scheds[THIEF]
        .debug_resume_frame(&pid)
        .expect("the unmatched awaiter is still resident on the thief");
    assert_eq!(
        frame.y0_ref.as_ref(),
        Some(&awaited),
        "the still-parked awaiter must retain the ORIGINAL awaited Mref in Y(0)"
    );

    // Now deliver the CORRECT ref: it must match and exit -- proving the awaiter
    // was genuinely still awaiting `awaited` (a live, correct resume frame), not
    // wedged.
    scheds[THIEF]
        .process_table_mut()
        .deliver_external(&pid, ref_term(&awaited));
    let exit = drive_thief_to_exit(&mut scheds, &pid)
        .expect("the awaiter must match the CORRECT ref after the decoy and exit");
    assert!(
        is_ref_named(&exit, &awaited),
        "after the decoy, the correct ref must match and be returned, got {exit:?}"
    );
}
