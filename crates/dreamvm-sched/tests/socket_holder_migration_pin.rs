//! Socket-holder migration -- the R6 serving scaler (2026-07-01).
//!
//! Connection-handler processes hold a live socket resource, so for
//! per-connection serving work to scale off the acceptor scheduler they must be
//! able to migrate. The earlier v0.6 pin (`holds_scheduler_bound_io` declined a
//! socket owner) was over-conservative: it assumed the socket's reader task and
//! `prim_inet:async_accept/2` completion routing were bound to the origin
//! scheduler. They are not -- there is ONE shared multi-thread tokio runtime,
//! scheduler threads only `Handle::enter()` it, and active-mode delivery +
//! async-accept completion are drained per-scheduler FILTERED on actual
//! residency (`drain_where`), so they FOLLOW the process across a re-home. The
//! socket arms of `holds_scheduler_bound_io` were removed; the port arm stays
//! (OTP `ERTS_RUNQ_BOUND_FLAG`), and the one genuinely scheduler-bound case (an
//! in-flight trap) stays pinned by `Process::is_migratable` (`!= TrapWaiting`),
//! which `grant_migration` ANDs in.
//!
//! These tests drive the M1 handoff directly (the way `migration_handoff.rs`
//! does) rather than waiting for steal-on-idle to probe:
//!
//! - A process P that OWNS a real listener resource (registered in the live
//!   `LISTENER_TABLE` via the inet test seam) and is parked in `receive` (NOT
//!   mid-trap) is the target of a `MigrateRequest`. The victim must now GRANT it
//!   -- P moves to the thief. Delivery follows via the residency-filtered drain
//!   (proven end-to-end by the `cluster` / `liveview_deep_wire` serving
//!   acceptance). This is RED before the relax (the old pin declined P).
//! - A control process Q that owns NO socket is the target of the same request.
//!   The victim GRANTS it too -- the relax did not change ordinary migration.
//!
//! The residual pins (a `TrapWaiting` process, a port owner) are covered by
//! `Process::is_migratable`'s own unit test and the port arm respectively.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Register};
use dreamvm_sched::{CrossSchedSignal, EntryPoint, RunResult, Scheduler, SchedulerSet, SpawnOpts};
use dreamvm_term::Pid as DreamPid;
use erly_symbols::Pid as ErlPid;

/// The inet `LISTENER_TABLE` is a process-global static shared by every test in
/// this binary. The two tests below register/scan it, so they must not run
/// concurrently: a leaked listener from one would corrupt the other's owner
/// scan (and the two tests mint pids from independent generators that can
/// collide on `(id, serial)`). Serialize them through this mutex.
static TABLE_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A module whose single 0-arity function parks forever in `receive` -- a live
/// table entry with a mailbox, never consuming. (Same shape as the
/// `migration_handoff.rs` fixture.)
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    let mod_name = atoms
        .intern(&format!("pin_recv_{suffix}"))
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

/// Spawn a parked receiver on `sched` and drive it until it parks (Waiting). A
/// parked receiver is a migratable candidate (`Process::is_migratable` allows
/// any non-system, non-trap, non-introspecting process regardless of Runnable
/// vs Waiting) -- exactly as `migration_handoff.rs` migrates one. So the grant
/// predicate's only reason to DECLINE is the socket-holder pin under test.
fn spawn_migration_candidate(sched: &mut Scheduler, suffix: &str) -> ErlPid {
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

fn build_two_schedulers() -> (
    Vec<Scheduler>,
    Arc<std::sync::Mutex<std::collections::HashMap<ErlPid, usize>>>,
) {
    let placement: Arc<std::sync::Mutex<std::collections::HashMap<ErlPid, usize>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let placement_for_resolver = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let set = SchedulerSet::build_with_home_of(
        primary,
        2,
        Arc::new(move |pid: &ErlPid| {
            *placement_for_resolver
                .lock()
                .expect("placement poisoned")
                .get(pid)
                .unwrap_or(&0)
        }),
    );
    (set.into_schedulers(), placement)
}

/// A socket-holder that is parked in `receive` (not mid-trap) NOW migrates: the
/// victim grants the `MigrateRequest` and the process moves to the thief. The
/// serving-path delivery follows via the residency-filtered drain (end-to-end
/// coverage is the `cluster` / `liveview_deep_wire` acceptance). RED before the
/// R6 relax, when the socket pin declined the handoff.
#[test]
fn socket_holder_now_migrates() {
    let _serial = TABLE_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    const VICTIM: usize = 0;
    const THIEF: usize = 1;
    let (mut scheds, placement) = build_two_schedulers();
    let tcp_registry = scheds[VICTIM].tcp_registry();

    let p = spawn_migration_candidate(&mut scheds[VICTIM], "holder");
    placement
        .lock()
        .expect("placement poisoned")
        .insert(p.clone(), VICTIM);

    // Register a REAL listener resource in the live LISTENER_TABLE owned by P.
    // The handle term is kept alive for the duration of the test so the resource
    // is not collected; the table holds its own clone regardless.
    let listener =
        dreamvm_bif_inet::test_register_listener_owned(&tcp_registry, DreamPid::new(p.clone()));
    assert!(
        dreamvm_bif_inet::any_socket_owned_by(&tcp_registry, &DreamPid::new(p.clone())),
        "sanity: P must own the listener we just registered"
    );

    // The thief requests P. (Steal-on-idle would issue this; we drive it.)
    scheds[VICTIM]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: DreamPid::new(p.clone()),
            requester_home: THIEF,
        });

    // Victim drains -> evaluates the grant -> must GRANT (the socket no longer
    // pins; P is a parked receiver, so `is_migratable` allows it).
    let _ = scheds[VICTIM].run_one();
    for _ in 0..4 {
        let _ = scheds[THIEF].run_one();
    }

    assert!(
        scheds[VICTIM].process_table().get(&p).is_none(),
        "a socket-holding (non-trap) process MUST now migrate off its home -- \
         the serving scaler relaxed the over-conservative socket pin"
    );
    assert!(
        scheds[THIEF].process_table().get(&p).is_some(),
        "the migrated socket-holder must arrive on the thief"
    );
    assert_eq!(
        scheds[VICTIM].migration_override().get(&p),
        Some(THIEF),
        "a granted migration publishes the override naming the thief as P's home"
    );

    // Tear down the listener: the LISTENER_TABLE is a process-global static, so
    // a leaked entry would pollute the owner scan of sibling tests in this
    // binary.
    dreamvm_bif_inet::test_close_listener(&tcp_registry, &listener);
    assert!(
        !dreamvm_bif_inet::any_socket_owned_by(&tcp_registry, &DreamPid::new(p.clone())),
        "the listener must be gone from the table after close"
    );
}

/// A process that owns NO socket IS migrated by the same request: the pin does
/// not make everything non-stealable, so pure-compute work still redistributes
/// (the parallel-compute win is preserved).
#[test]
fn non_socket_holder_is_still_stolen() {
    let _serial = TABLE_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    const VICTIM: usize = 0;
    const THIEF: usize = 1;
    let (mut scheds, placement) = build_two_schedulers();
    let tcp_registry = scheds[VICTIM].tcp_registry();

    let q = spawn_migration_candidate(&mut scheds[VICTIM], "compute");
    placement
        .lock()
        .expect("placement poisoned")
        .insert(q.clone(), VICTIM);

    // Q owns NO socket.
    assert!(
        !dreamvm_bif_inet::any_socket_owned_by(&tcp_registry, &DreamPid::new(q.clone())),
        "sanity: the control process owns no socket"
    );

    scheds[VICTIM]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: DreamPid::new(q.clone()),
            requester_home: THIEF,
        });

    // Victim grants: packs Q and routes the handoff; thief installs it.
    let _ = scheds[VICTIM].run_one();
    for _ in 0..4 {
        let _ = scheds[THIEF].run_one();
    }

    assert!(
        scheds[VICTIM].process_table().get(&q).is_none(),
        "a non-socket (pure-compute) process MUST still migrate -- the pin must \
         not freeze ordinary stealable work"
    );
    assert!(
        scheds[THIEF].process_table().get(&q).is_some(),
        "the pure-compute process must arrive on the thief (compute stays \
         stealable; the parallelism win is preserved)"
    );
    assert_eq!(
        scheds[VICTIM].migration_override().get(&q),
        Some(THIEF),
        "a granted migration publishes the override naming the thief as Q's home"
    );
}
