//! Cross-scheduler registered-name registry consistency (multi-scheduler K-A
//! chunk 5c).
//!
//! # The bug this guards
//!
//! `erlang:register/2`, `erlang:whereis/1`, and `erlang:unregister/1` enter
//! through the caller's resident callback context. Before the shared registry,
//! the registered-name maps (`name_to_id` / `id_to_name`) lived per scheduler.
//! At N=1 a name registered by any process was visible to every `whereis`; at
//! N>1 each scheduler saw a distinct map:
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
//! ProcessState reads and writes one node-global table under a lock, exactly
//! how OTP's single `process_reg` hash table behaves.
//!
//! # Why these tests are deterministic
//!
//! `two_scheds()` builds two real `Scheduler`s over one shared `Environment` via
//! `SchedulerSet::build_with_home_of`. A name registered through
//! scheduler 0's resident operations must be visible through scheduler 1 immediately,
//! with no slot draining required (it is a shared structure, not a routed
//! signal). The burst stress test drives the real concurrent register/whereis
//! interleaving across OS threads. That is the documented substitute for a loom
//! harness, since `dreamvm-sched` does not build under `--cfg loom`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage, Register,
};
use dreamvm_process::{RegName, SpawnOpts};
use dreamvm_resources::{DistEvent, DistInboxNodeDownCause};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid as DreamPid, Ref as DreamRef};
use erly_symbols::{Atom, NodeName, Pid as ErlPid, Ref as ErlRef};

type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}

const SCHED_0: usize = 0;
const SCHED_1: usize = 1;

/// A module whose single 0-arity function parks forever in `receive`, leaving a
/// live resident that can hold a registered name without self-consuming.
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let module_atom: Atom = format!("nreg_recv_{suffix}").parse().expect("module atom");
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

/// Spawn a parked receiver on `sched` and drive until it parks.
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

/// Build a two-scheduler set, P pinned to scheduler 0, Q to scheduler 1.
fn two_scheds() -> (Vec<Scheduler>, DreamPid, DreamPid) {
    const N: usize = 2;
    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);

    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let identity_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        N,
        Arc::new(move |pid: &DreamPid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &identity_domain))
                .unwrap_or(&0)
        }),
    );
    let mut scheds = set.into_schedulers();

    let p = spawn_parked_receiver(&mut scheds[SCHED_0], "p");
    placement.lock().unwrap().insert(
        local_pid_key(&p, scheds[SCHED_0].vm_identity_domain()),
        SCHED_0,
    );
    let q = spawn_parked_receiver(&mut scheds[SCHED_1], "q");
    placement.lock().unwrap().insert(
        local_pid_key(&q, scheds[SCHED_1].vm_identity_domain()),
        SCHED_1,
    );

    (scheds, p, q)
}

/// A peer can disappear after the coordinator resolves a registered name but
/// before the daemon binds that monitor into the connection table. The
/// scheduler-side VM-wide binding must still cancel the worker-owned setup,
/// with monitor-before-demonitor FIFO preserved on the target.
#[test]
fn inbound_name_monitor_disconnect_before_bind_cancels_worker_target() {
    let (mut scheds, _p, q) = two_scheds();
    let name = atom("dist_worker_target");
    scheds[SCHED_1]
        .test_with_resident_ops(|residents| residents.register_name(name, q.clone()))
        .expect("test name starts unregistered");

    let peer = NodeName::parse("name_monitor_peer@host").unwrap();
    let peer_atom = Atom::from_utf8(peer.as_str().as_bytes()).unwrap();
    let watcher = ErlPid::new(peer_atom.clone(), 17, 0, 1);
    let ref_ = ErlRef::new(peer_atom, 1, &[91]).unwrap();
    let monitor_ref = DreamRef::external(ref_.clone());
    let ingress = scheds[SCHED_0].dist_inbox_sender();
    ingress.push(DistEvent::MonitorPName {
        name: "dist_worker_target".to_owned(),
        ref_: monitor_ref.clone(),
        by: DreamPid::external(watcher),
        peer_node: peer.clone(),
    });
    ingress.push(DistEvent::NodeDown {
        connection_epoch: None,
        connection_replaced: false,
        node: peer,
        cause: DistInboxNodeDownCause::ConnectionClosed,
        is_hidden: false,
        notify_node_observers: false,
        link_pairs: vec![],
        local_monitors: vec![],
    });
    // Fold both coordinator events before the worker can bind the monitor.
    // The ordinary inbox consumes one ordered event at each slot entry.
    let _ = scheds[SCHED_0].run_one();
    let _ = scheds[SCHED_0].run_one();

    assert!(
        scheds[SCHED_0]
            .dist_outbox()
            .take_name_monitor_binds()
            .is_empty(),
        "node-down retires the not-yet-published connection bind"
    );
    for _ in 0..16 {
        scheds[SCHED_1].run_one();
        if scheds[SCHED_1]
            .test_with_resident(&q, |process| process.inbox.signal_len() == 0)
            .unwrap_or(false)
        {
            break;
        }
    }
    scheds[SCHED_1]
        .test_with_resident(&q, |target| {
            assert!(
                !target
                    .rare_opt()
                    .is_some_and(|rare| rare.monitors_in.contains_key(&monitor_ref)),
                "ordered node-down cancellation leaves no remote watcher behind"
            );
        })
        .expect("worker target remains alive");
}

fn atom(s: &str) -> AtomIndex {
    AtomIndex::pack(Atom::from_utf8(s.as_bytes()).expect("ascii atom"), 0, 0)
}

// ---------------------------------------------------------------------------
// register on one scheduler -> whereis on a sibling
// ---------------------------------------------------------------------------

/// A name registered for P (homed on scheduler 0) must be visible to a `whereis`
/// run through scheduler 1's resident operations. Before the fix, the
/// per-scheduler `name_to_id` split made scheduler 1 return `None` for `logger`.
#[test]
fn name_registered_on_sched0_is_visible_on_sched1() {
    let (mut scheds, p, _q) = two_scheds();
    let name = atom("logger");

    scheds[SCHED_0]
        .test_with_resident_ops(|residents| residents.register_name(name.clone(), p.clone()))
        .expect("register on sched 0");

    // whereis from the SIBLING scheduler must resolve to P.
    let seen = scheds[SCHED_1].test_with_resident_ops(|residents| residents.whereis_name(&name));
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
        .test_with_resident_ops(|residents| residents.register_name(name.clone(), p.clone()))
        .expect("register on sched 0");

    assert!(
        scheds[SCHED_1].test_with_resident_ops(|residents| residents.unregister_name(&name)),
        "unregister on the sibling must see the shared entry"
    );

    assert_eq!(
        scheds[SCHED_0].test_with_resident_ops(|residents| residents.whereis_name(&name)),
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
        .test_with_resident_ops(|residents| residents.register_name(name.clone(), p.clone()))
        .expect("register on sched 0");

    // Q lives on scheduler 1; registering the SAME name for Q there must fail
    // (the name is globally held by P).
    let err = scheds[SCHED_1]
        .test_with_resident_ops(|residents| residents.register_name(name.clone(), q.clone()));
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
/// thread reading a different scheduler's registry never sees the registration.
///
/// Invariant validation uses a SeqLock-style write-generation counter per name
/// (not just a boolean "is registered" flag). The registrar bumps the counter
/// before and after every register/unregister; the lookup reads the counter
/// before and after `whereis` and skips the invariant check when the counter
/// changed. A plain boolean flag is unsound here: the registrar can flip the
/// flag `true -> false -> true` (clear-before-unregister, set-after-register)
/// between the lookup's `before` and `after` reads while the name is
/// momentarily unregistered in the registry, and the lookup would see
/// `before=true, after=true` with `whereis=None`, a false-positive flake that
/// intermittently fired under full-workspace parallel load. The generation
/// counter is the standard SeqLock fix; the underlying `Arc<RwLock<NameRegistry>>`
/// was always correct.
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

    // Give the registrar and every lookup thread its own resident owner. The
    // semantic operations must still observe one node-global registry.
    const N: usize = 1 + LOOKUP_THREADS;
    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let set = SchedulerSet::build_with_home_of(primary, N, Arc::new(|_pid: &DreamPid| 0usize));
    let scheds = set.into_schedulers();

    let mut scheds = scheds.into_iter();
    let mut registrar = scheds.next().expect("registrar scheduler");
    let lookup_schedulers: Vec<Scheduler> = scheds.collect();
    assert_eq!(lookup_schedulers.len(), LOOKUP_THREADS);

    let names: Vec<AtomIndex> = (0..NAMES).map(|i| atom(&format!("server_{i}"))).collect();
    let names = Arc::new(names);
    let failure: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    // Per-name write generation counter (SeqLock-style). The registrar bumps
    // this BEFORE and AFTER every register/unregister write; the lookup reads
    // it before and after its `whereis` and skips the invariant check when the
    // value changed (a write raced the lookup, so the "continuously
    // registered" precondition does not hold). A plain boolean flag cannot
    // detect the clear-and-reset race: the registrar can flip the flag
    // `true -> false -> true` (clear-before-unregister, set-after-register)
    // between the lookup's `before` and `after` reads while the name is
    // momentarily unregistered in the registry, and the lookup sees
    // `before=true, after=true` with `whereis=None` -- a false positive that
    // intermittently fails this test under parallel load. The generation
    // counter is the standard fix.
    let write_gen: Arc<Vec<AtomGenBox>> = Arc::new((0..NAMES).map(|_| AtomGenBox::new()).collect());
    let registered_mask: Arc<Vec<AtomBoolBox>> =
        Arc::new((0..NAMES).map(|_| AtomBoolBox::new()).collect());
    let stop = Arc::new(AtomicBool::new(false));
    let barrier = Arc::new(Barrier::new(1 + LOOKUP_THREADS));
    let (pids_tx, pids_rx) = std::sync::mpsc::sync_channel(1);

    let mut handles = Vec::new();

    // Registrar thread: cycles register -> unregister for every name, flipping
    // the "is registered" mask so lookups know the live expectation.
    {
        let names = Arc::clone(&names);
        let registered_mask = Arc::clone(&registered_mask);
        let write_gen = Arc::clone(&write_gen);
        let stop = Arc::clone(&stop);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            // This thread performs the first Store operation. The complete
            // scheduler graph moves before its home is claimed and remains on
            // this thread through resident destruction.
            let pids: Arc<Vec<DreamPid>> = Arc::new(
                (0..NAMES)
                    .map(|i| spawn_parked_receiver(&mut registrar, &format!("burst{i}")))
                    .collect(),
            );
            pids_tx
                .send(Arc::clone(&pids))
                .expect("the lookup setup receives registrar residents");
            barrier.wait();
            for _round in 0..ROUNDS {
                for i in 0..NAMES {
                    // Bump the write generation before and after the write so a
                    // concurrent lookup can detect that a write happened and
                    // skip its "continuously registered" invariant check.
                    write_gen[i].bump();
                    registrar
                        .test_with_resident_ops(|residents| {
                            residents.register_name(names[i].clone(), pids[i].clone())
                        })
                        .expect("name starts unregistered");
                    registered_mask[i].set(true);
                    write_gen[i].bump();
                }
                for i in 0..NAMES {
                    // Retract the expectation BEFORE unregistering, so a lookup
                    // never expects a name we are about to remove.
                    write_gen[i].bump();
                    registered_mask[i].set(false);
                    assert!(
                        registrar.test_with_resident_ops(|residents| {
                            residents.unregister_name(&names[i])
                        }),
                        "registered name must be removable"
                    );
                    write_gen[i].bump();
                }
            }
            stop.store(true, Ordering::SeqCst);
        }));
    }

    let pids = pids_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("the registrar publishes its resident identities");

    // Lookup threads: continuously whereis every name; if the mask says a name
    // is registered, whereis MUST return its pid (never undefined, never wrong).
    for mut lookup_scheduler in lookup_schedulers {
        let pids = Arc::clone(&pids);
        let names = Arc::clone(&names);
        let registered_mask = Arc::clone(&registered_mask);
        let write_gen = Arc::clone(&write_gen);
        let stop = Arc::clone(&stop);
        let failure = Arc::clone(&failure);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            while !stop.load(Ordering::SeqCst) {
                for i in 0..NAMES {
                    // SeqLock-style validation: read the write generation
                    // before and after the lookup. If it changed, a registrar
                    // write (register or unregister) raced this lookup, so the
                    // "name was continuously registered" precondition cannot
                    // be asserted -- skip.
                    let gen_before = write_gen[i].get();
                    let before = registered_mask[i].get();
                    let seen = lookup_scheduler
                        .test_with_resident_ops(|residents| residents.whereis_name(&names[i]));
                    let after = registered_mask[i].get();
                    let gen_after = write_gen[i].get();
                    if gen_before != gen_after {
                        continue;
                    }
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

/// A cheap padded atomic generation counter (SeqLock write-version) so per-name
/// generations do not false-share. The registrar bumps this around every
/// registry write; the lookup reads it before and after `whereis` and skips the
/// invariant check when it changed (a write raced the lookup).
struct AtomGenBox {
    inner: AtomicUsize,
}
impl AtomGenBox {
    fn new() -> Self {
        Self {
            inner: AtomicUsize::new(0),
        }
    }
    fn bump(&self) {
        self.inner.fetch_add(1, Ordering::SeqCst);
    }
    fn get(&self) -> usize {
        self.inner.load(Ordering::SeqCst)
    }
}
