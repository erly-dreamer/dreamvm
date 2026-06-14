//! Multi-threaded concurrency safety for the cross-module dispatch registry.
//!
//! ADR 0014 (multi-scheduler runtime) runs N scheduler threads over one shared
//! `Arc<Environment>`. The cross-module dispatch table lives there as
//! `RwLock<ModuleRegistry>` and is read on the hot path -- a slot snapshots it
//! with a read-lock-then-`Arc::clone` and runs lock-free against that
//! `Arc<HashMap<AtomIndex, Arc<DreamModule>>>` for the rest of the slot
//! (`run_loop/mod.rs`'s `ProcessBifCtx { module_table: ... }`). A load (and a
//! hot-reload swap) takes the write lock only across the copy-on-write
//! `Arc<HashMap>` replacement (`ModuleRegistry::register`).
//!
//! `module_registry_snapshot.rs` proves the reader-snapshot invariant
//! single-threaded (an `Arc::clone` taken before a `register` keeps the old
//! map). This file proves the same invariant holds under *real* concurrent
//! threads -- the multi-scheduler reality -- and that the property that makes it
//! sound is exactly the same one the two-version code-server model relies on:
//! a reader that snapshots an `Arc<DreamModule>` keeps that module alive and
//! immutable for the reader's entire lifetime, even while a concurrent writer
//! swaps the registry to a new generation. There is no torn read and no
//! use-after-free of a module a thread is still executing.
//!
//! This is the dispatch-layer analogue of the code server's "retain the old
//! `Arc<DreamModule>` until the last live frame exits" contract: in both cases
//! the executing thread holds its own `Arc`, so the registry swap can never
//! free code under a running reader. The `RwLock<ModuleRegistry>` shared across
//! threads is `Send + Sync` (it wraps only an `Arc<HashMap<.., Arc<DreamModule>>>`
//! plus an `Arc<ExportRegistry>`, all `Send + Sync`), so this test can drive it
//! from real OS threads without involving the non-`Sync` `Scheduler`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::ExportRegistry;
use dreamvm_ir::{DreamModule, FunctionIr, Label, LabelOffsets};
use dreamvm_sched::ModuleRegistry;
use dreamvm_term::AtomIndex;

/// Build a minimal one-function `DreamModule` named `name` interned in `at`.
///
/// The single function `f/0` lets a reader resolve a real `(name, arity)` entry
/// through the module's own O(1) function index, so the read side exercises the
/// genuine hot-path resolution, not just a map probe.
fn make_module(at: &AtomTable, name: &str) -> Arc<DreamModule> {
    let idx = at.intern(name).expect("atom table cap");
    let f_idx = at.intern("f").expect("atom table cap");
    Arc::new(DreamModule::with_defaults(
        idx.clone(),
        vec![FunctionIr {
            name: f_idx,
            arity: 0,
            entry: Label(1),
        }],
        vec![],
        LabelOffsets::new(),
    ))
}

/// A `RwLock<ModuleRegistry>` shared across threads, mirroring exactly how
/// `Environment::modules` holds it.
fn shared_registry() -> Arc<RwLock<ModuleRegistry>> {
    let empty: std::collections::HashMap<AtomIndex, Arc<DreamModule>> =
        std::collections::HashMap::new();
    let registry = ModuleRegistry::new(Arc::new(empty), Arc::new(ExportRegistry::new()));
    Arc::new(RwLock::new(registry))
}

/// Concurrent readers snapshotting the dispatch table while a writer swaps in
/// new generations of a module must never observe a torn or stale-then-freed
/// `Arc<DreamModule>`: every snapshot the reader holds resolves to a live,
/// well-formed module for the snapshot's entire lifetime.
///
/// This is the multi-scheduler hot-path read (N slots snapshotting `modules`)
/// racing a hot reload (`register` swapping the `Arc<HashMap>`). The reader-
/// snapshot invariant must hold across real threads, not just structurally.
#[test]
fn concurrent_reads_during_register_never_tear_or_free() {
    let at = Arc::new(AtomTable::default());
    let registry = shared_registry();
    let mod_name = at.intern("hotmod").expect("atom table cap");

    // Seed an initial generation so readers always find *some* module.
    registry
        .write()
        .unwrap()
        .register(make_module(&at, "hotmod"));

    let stop = Arc::new(AtomicBool::new(false));

    // Writer: hot-reload the same module name over and over (copy-on-write
    // Arc-swap of the dispatch table), exactly as a `code:load_file/1` loop on a
    // sibling scheduler would.
    let writer = {
        let registry = Arc::clone(&registry);
        let at = Arc::clone(&at);
        let stop = Arc::clone(&stop);
        thread::spawn(move || {
            let mut swaps: u64 = 0;
            while !stop.load(Ordering::Relaxed) {
                let dm = make_module(&at, "hotmod");
                registry.write().unwrap().register(dm);
                swaps += 1;
            }
            swaps
        })
    };

    // Readers: snapshot the table (read-lock + Arc::clone, then drop the lock),
    // then -- crucially -- keep using the snapshot AFTER releasing the lock,
    // resolving the module's function through its own index. If a concurrent
    // swap could free the module out from under a reader, this would be a UAF;
    // because the reader holds its own `Arc<DreamModule>`, it cannot.
    let mut readers = Vec::new();
    for _ in 0..4 {
        let registry = Arc::clone(&registry);
        let mod_name = mod_name.clone();
        let stop = Arc::clone(&stop);
        readers.push(thread::spawn(move || {
            let mut reads: u64 = 0;
            while !stop.load(Ordering::Relaxed) {
                // Hot-path snapshot: lock only for the Arc::clone.
                let snapshot = Arc::clone(registry.read().unwrap().dispatch_table());
                // Lock released; run lock-free against the private snapshot.
                let module = snapshot
                    .get(&mod_name)
                    .expect("the seeded module is always present in every generation");
                // Touch the snapshotted module so a freed/torn Arc would fault
                // here (Miri/ASan would flag a UAF; a logic tear shows as a bad
                // resolution). The function index is the real dispatch lookup.
                let entry = module.resolve_function(&module.functions[0].name, 0);
                assert!(
                    module.functions.len() == 1,
                    "snapshotted module must stay well-formed for the reader's lifetime"
                );
                // `entry` may be None (no label_offsets in this minimal module);
                // the point is the call resolves without faulting on freed code.
                let _ = entry;
                reads += 1;
            }
            reads
        }));
    }

    // Let the race run briefly, then stop.
    thread::sleep(std::time::Duration::from_millis(200));
    stop.store(true, Ordering::Relaxed);

    let swaps = writer.join().expect("writer thread");
    let total_reads: u64 = readers
        .into_iter()
        .map(|h| h.join().expect("reader thread"))
        .sum();

    // The race actually happened: both sides made meaningful progress.
    assert!(swaps > 0, "writer must have performed at least one swap");
    assert!(
        total_reads > 0,
        "readers must have performed at least one snapshot read"
    );
}

/// A snapshot taken before a swap must keep resolving the OLD generation for the
/// snapshot's whole lifetime, while a fresh snapshot taken after the swap sees
/// the NEW generation -- the two-generation reader-snapshot contract, proven
/// with a live concurrent writer rather than a single-threaded interleaving.
///
/// This is the dispatch-table analogue of the code server keeping the old
/// `Arc<DreamModule>` alive until the last live frame exits: a thread that
/// snapshotted generation N holds N until it drops its `Arc`, regardless of how
/// many newer generations the writer installs in the meantime.
#[test]
fn held_snapshot_pins_its_generation_across_concurrent_swaps() {
    let at = Arc::new(AtomTable::default());
    let registry = shared_registry();
    let mod_name = at.intern("genmod").expect("atom table cap");

    // Install generation 1 and snapshot it.
    let gen1 = make_module(&at, "genmod");
    let gen1_ptr = Arc::clone(&gen1);
    registry.write().unwrap().register(gen1);
    let pinned = Arc::clone(registry.read().unwrap().dispatch_table());
    let pinned_module = Arc::clone(
        pinned
            .get(&mod_name)
            .expect("generation 1 present in the pinned snapshot"),
    );
    assert!(
        Arc::ptr_eq(&pinned_module, &gen1_ptr),
        "the pinned snapshot must hold exactly generation 1"
    );

    // A concurrent writer installs many newer generations.
    let writer = {
        let registry = Arc::clone(&registry);
        let at = Arc::clone(&at);
        thread::spawn(move || {
            for _ in 0..256 {
                registry
                    .write()
                    .unwrap()
                    .register(make_module(&at, "genmod"));
            }
        })
    };
    writer.join().expect("writer thread");

    // The pinned snapshot STILL resolves to generation 1 -- the swaps never
    // mutated the map the reader is holding; they replaced the registry's Arc.
    assert!(
        Arc::ptr_eq(&pinned_module, &gen1_ptr),
        "a held snapshot must keep pinning its own generation across concurrent swaps \
         (the old-version-retention property the two-version model relies on)"
    );
    let still = pinned
        .get(&mod_name)
        .expect("generation 1 still resolvable through the pinned snapshot");
    assert!(
        Arc::ptr_eq(still, &gen1_ptr),
        "the pinned snapshot's map entry must remain generation 1"
    );

    // A FRESH snapshot, by contrast, sees the latest generation (not gen 1).
    let fresh = Arc::clone(registry.read().unwrap().dispatch_table());
    let fresh_module = fresh
        .get(&mod_name)
        .expect("latest generation present in a fresh snapshot");
    assert!(
        !Arc::ptr_eq(fresh_module, &gen1_ptr),
        "a fresh snapshot must see the newest generation, not the pinned old one"
    );
}
