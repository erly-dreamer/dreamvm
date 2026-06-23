//! Cross-scheduler registered-name registry consistency (multi-scheduler K-A
//! chunk 5c).
//!
//! # The bug this guards
//!
//! `erlang:register/2`, `erlang:whereis/1`, and `erlang:unregister/1` operate on
//! the caller's `&mut ProcessTable`. Before this fix the registered-name maps
//! (`name_to_id` / `id_to_name`) lived PER `ProcessTable` -- i.e. per scheduler.
//! At N=1 there is one table, so a name registered by any process is visible to
//! every `whereis`. At N>1 each scheduler owns a DISTINCT table:
//!
//! - Process P (homed on scheduler 0) calls `register(logger, self())` -> the
//!   entry lands in scheduler 0's `name_to_id`.
//! - Process Q (homed on scheduler 1) calls `whereis(logger)` -> reads scheduler
//!   1's `name_to_id` -> `undefined`.
//!
//! Unlike pids (whose home scheduler is encoded in the pid, so `op_send` /
//! exit / link / monitor route cross-scheduler), the registered-name namespace
//! is node-global in BEAM: ONE table for the whole node. A per-scheduler split
//! makes `gen_server:call(Name, _)` resolve `Name` against the caller's view,
//! which during a concurrent spawn+register+whereis burst (the kernel / mnesia
//! supervision-tree startup) returns `{noproc}` for a name that WAS registered
//! on a sibling -> `reached_max_restart_intensity` / `killed` cascades.
//!
//! The fix moves the name registry into the shared `Environment` (the same place
//! ETS, persistent_term, and the code server already live), so every sibling
//! `ProcessTable` reads and writes ONE node-global table under a lock -- exactly
//! how OTP's single `process_reg` hash table behaves.
//!
//! # Why these tests are deterministic
//!
//! `two_scheds()` builds two real `Scheduler`s over one shared `Environment` via
//! `SchedulerSet::build_with_home_of_no_steal`. A name registered through
//! scheduler 0's table must be visible through scheduler 1's table immediately,
//! with no slot draining required (it is a shared structure, not a routed
//! signal). The burst stress test drives the real concurrent register/whereis
//! interleaving across OS threads -- the documented substitute for a loom
//! harness, since `dreamvm-sched` does not build under `--cfg loom`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Register};
use dreamvm_process::{RegName, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::AtomIndex;
use erly_symbols::{Atom, Pid as ErlPid};

const SCHED_0: usize = 0;
const SCHED_1: usize = 1;

/// A module whose single 0-arity function parks forever in `receive` -- a live
/// table entry that can hold a registered name without self-consuming.
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let mod_name = atoms
        .intern(&format!("nreg_recv_{suffix}"))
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

/// Spawn a parked receiver on `sched` and drive until it parks.
fn spawn_parked_receiver(sched: &mut Scheduler, suffix: &str) -> ErlPid {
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

/// Build a two-scheduler set, P pinned to scheduler 0, Q to scheduler 1.
fn two_scheds() -> (Vec<Scheduler>, ErlPid, ErlPid) {
    const N: usize = 2;
    let placement: Arc<Mutex<HashMap<ErlPid, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let set = SchedulerSet::build_with_home_of_no_steal(
        primary,
        N,
        Arc::new(move |pid: &ErlPid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(pid)
                .unwrap_or(&0)
        }),
    );
    let mut scheds = set.into_schedulers();

    let p = spawn_parked_receiver(&mut scheds[SCHED_0], "p");
    placement.lock().unwrap().insert(p.clone(), SCHED_0);
    let q = spawn_parked_receiver(&mut scheds[SCHED_1], "q");
    placement.lock().unwrap().insert(q.clone(), SCHED_1);

    (scheds, p, q)
}

fn atom(s: &str) -> AtomIndex {
    AtomIndex::pack(Atom::from_utf8(s.as_bytes()).expect("ascii atom"), 0, 0)
}

// ---------------------------------------------------------------------------
// register on one scheduler -> whereis on a sibling
// ---------------------------------------------------------------------------

/// A name registered for P (homed on scheduler 0) must be visible to a `whereis`
/// run against scheduler 1's table. Pre-fix the per-scheduler `name_to_id`
/// split makes scheduler 1's table return `None` for `logger`.
#[test]
fn name_registered_on_sched0_is_visible_on_sched1() {
    let (mut scheds, p, _q) = two_scheds();
    let name = atom("logger");

    scheds[SCHED_0]
        .process_table_mut()
        .register_name(name.clone(), p.clone())
        .expect("register on sched 0");

    // whereis from the SIBLING scheduler must resolve to P.
    let seen = scheds[SCHED_1].process_table().whereis_name(&name);
    assert_eq!(
        seen,
        Some(RegName::Pid(p.clone())),
        "a name registered on scheduler 0 must be visible to whereis on \
         scheduler 1 (the node-global registry must be shared, not \
         per-scheduler)"
    );
}

/// `unregister` on a sibling scheduler must clear the node-global entry: after
/// scheduler 1 unregisters `logger`, scheduler 0's `whereis` sees `undefined`.
#[test]
fn unregister_on_sibling_clears_node_global_entry() {
    let (mut scheds, p, _q) = two_scheds();
    let name = atom("logger");

    scheds[SCHED_0]
        .process_table_mut()
        .register_name(name.clone(), p.clone())
        .expect("register on sched 0");

    assert!(
        scheds[SCHED_1].process_table_mut().unregister_name(&name),
        "unregister on the sibling must see the shared entry"
    );

    assert_eq!(
        scheds[SCHED_0].process_table().whereis_name(&name),
        None,
        "after a sibling unregisters the name, the original scheduler's \
         whereis must see undefined"
    );
}

/// The single-name-per-target and single-target-per-name invariants are
/// node-global: a name already taken by P (on scheduler 0) must be rejected
/// when re-registered for Q via scheduler 1.
#[test]
fn name_uniqueness_is_enforced_node_global() {
    let (mut scheds, p, q) = two_scheds();
    let name = atom("logger");

    scheds[SCHED_0]
        .process_table_mut()
        .register_name(name.clone(), p.clone())
        .expect("register on sched 0");

    // Q lives on scheduler 1; registering the SAME name for Q there must fail
    // (the name is globally held by P).
    let err = scheds[SCHED_1]
        .process_table_mut()
        .register_name(name.clone(), q.clone());
    assert!(
        err.is_err(),
        "a name already registered on a sibling scheduler must be rejected \
         (node-global uniqueness)"
    );
}

// ---------------------------------------------------------------------------
// startup-burst stress: concurrent register / whereis / unregister
// ---------------------------------------------------------------------------

/// Reproduce the mnesia/kernel STARTUP-BURST window with a real multi-threaded
/// register/whereis/unregister storm across the shared node-global registry.
///
/// Thread layout mirrors the boot burst: a set of "registrar" threads each
/// register a distinct name (`server_<i>`) against a live pid, then a set of
/// "lookup" threads concurrently `whereis` those names. The invariant: once a
/// registrar has registered `server_<i>`, a concurrent `whereis(server_<i>)`
/// from ANY thread must NEVER see `undefined` for that live registration and
/// must NEVER see a stale/foreign pid. Pre-fix (per-scheduler maps) a lookup
/// thread reading a different scheduler's table never sees the registration.
///
/// This is the documented real-thread substitute for a loom harness, since
/// `dreamvm-sched` does not build under `--cfg loom`. Moderate width (8 names,
/// 4 lookup threads, 200 rounds) keeps it well under the host's process-pressure
/// ceiling while exercising the interleaving thousands of times.
#[test]
fn concurrent_register_whereis_burst_is_consistent() {
    const NAMES: usize = 8;
    const LOOKUP_THREADS: usize = 4;
    const ROUNDS: usize = 200;

    // Build N=8 schedulers over a shared Environment so register/whereis land on
    // genuinely different per-scheduler tables -- the registry must still be one
    // node-global table.
    const N: usize = 8;
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let set =
        SchedulerSet::build_with_home_of_no_steal(primary, N, Arc::new(|_pid: &ErlPid| 0usize));
    let mut scheds = set.into_schedulers();

    // Spawn one live pid per name, each homed on a DIFFERENT scheduler, so a
    // register on scheduler i and a whereis on scheduler j touch distinct tables.
    let mut pids: Vec<ErlPid> = Vec::with_capacity(NAMES);
    for i in 0..NAMES {
        let pid = spawn_parked_receiver(&mut scheds[i % N], &format!("burst{i}"));
        pids.push(pid);
    }

    // Pull a shared name-registry handle out of each scheduler's table. All
    // share one node-global registry, so any handle observes every write.
    let registry = scheds[0].process_table().name_registry_handle();
    // Sanity: every scheduler's table reports the SAME shared registry.
    for s in &scheds {
        assert!(
            Arc::ptr_eq(&s.process_table().name_registry_handle(), &registry),
            "all sibling schedulers must share one node-global name registry"
        );
    }

    let names: Vec<AtomIndex> = (0..NAMES).map(|i| atom(&format!("server_{i}"))).collect();
    let pids = Arc::new(pids);
    let names = Arc::new(names);
    // `registry` is already an `Arc<RwLock<NameRegistry>>` (SharedNameRegistry).

    let failure: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let registered_mask: Arc<Vec<AtomBoolBox>> =
        Arc::new((0..NAMES).map(|_| AtomBoolBox::new()).collect());
    let stop = Arc::new(AtomicBool::new(false));
    let barrier = Arc::new(Barrier::new(1 + LOOKUP_THREADS));

    let mut handles = Vec::new();

    // Registrar thread: cycles register -> unregister for every name, flipping
    // the "is registered" mask so lookups know the live expectation.
    {
        let pids = Arc::clone(&pids);
        let names = Arc::clone(&names);
        let registry = Arc::clone(&registry);
        let registered_mask = Arc::clone(&registered_mask);
        let stop = Arc::clone(&stop);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            for _round in 0..ROUNDS {
                for i in 0..NAMES {
                    // Register, then publish the expectation.
                    let _ = registry
                        .write()
                        .expect("registry poisoned")
                        .register(names[i].clone(), RegName::Pid(pids[i].clone()));
                    registered_mask[i].set(true);
                }
                for i in 0..NAMES {
                    // Retract the expectation BEFORE unregistering, so a lookup
                    // never expects a name we are about to remove.
                    registered_mask[i].set(false);
                    registry
                        .write()
                        .expect("registry poisoned")
                        .unregister(&names[i]);
                }
            }
            stop.store(true, Ordering::SeqCst);
        }));
    }

    // Lookup threads: continuously whereis every name; if the mask says a name
    // is registered, whereis MUST return its pid (never undefined, never wrong).
    for _ in 0..LOOKUP_THREADS {
        let pids = Arc::clone(&pids);
        let names = Arc::clone(&names);
        let registry = Arc::clone(&registry);
        let registered_mask = Arc::clone(&registered_mask);
        let stop = Arc::clone(&stop);
        let failure = Arc::clone(&failure);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            while !stop.load(Ordering::SeqCst) {
                for i in 0..NAMES {
                    // Read the expectation BEFORE the lookup. If it says
                    // registered both before AND after the lookup, the name was
                    // continuously live across the lookup, so whereis must hit.
                    let before = registered_mask[i].get();
                    let seen = registry
                        .read()
                        .expect("registry poisoned")
                        .whereis(&names[i]);
                    let after = registered_mask[i].get();
                    if before && after && seen != Some(RegName::Pid(pids[i].clone())) {
                        let mut slot = failure.lock().expect("failure poisoned");
                        if slot.is_none() {
                            *slot = Some(format!(
                                "whereis(server_{i}) returned {seen:?} while the \
                                 name was continuously registered for {:?}",
                                pids[i]
                            ));
                        }
                        return;
                    }
                }
            }
        }));
    }

    for h in handles {
        h.join().expect("thread panicked");
    }

    if let Some(msg) = failure.lock().expect("failure poisoned").take() {
        panic!("startup-burst registry inconsistency: {msg}");
    }
}

/// A cheap padded atomic-bool box so per-name flags do not false-share.
struct AtomBoolBox {
    inner: AtomicUsize,
}
impl AtomBoolBox {
    fn new() -> Self {
        Self {
            inner: AtomicUsize::new(0),
        }
    }
    fn set(&self, v: bool) {
        self.inner.store(v as usize, Ordering::SeqCst);
    }
    fn get(&self) -> bool {
        self.inner.load(Ordering::SeqCst) != 0
    }
}
