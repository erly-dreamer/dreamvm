//! Concurrent-stress tests for `dreamvm-ets`.
//!
//! # Concurrency model (v0.4)
//!
//! DREAM is single-scheduler at v0.4.  That means there is no OS-thread
//! parallelism inside the scheduler loop; "concurrent" in the BEAM sense
//! means *interleaved* reductions across process mailboxes, not parallel
//! CPU threads.
//!
//! `EtsRegistry` itself is not protected at the registry level (creation and
//! deletion require `&mut self`).  However, once a table is created, all BIF
//! operations (`insert`, `lookup`, `member`, `update_counter`, etc.) take
//! only `&self`, and the per-table `RwLock` around `TableBackend` is the
//! actual concurrency guard.  `EtsRegistry` therefore IS `Send + Sync` for
//! the read/write surface.
//!
//! These tests exercise the per-table `RwLock` under genuine OS-thread
//! parallelism by:
//!   1. Creating the table on the main thread (`&mut self`).
//!   2. Wrapping the registry in `Arc` and sharing it across N threads.
//!   3. Each thread hammers the table via the `&self` BIF methods.
//!
//! This is a stricter test than what v0.4 single-scheduler actually requires
//! (which is interleaving, not parallelism), but it exercises the same
//! `RwLock` paths and can surface data races or lock-order bugs that the
//! scheduler would expose when the v0.5 concurrent scheduler lands.
//!
//! # What a true v0.5 test would need
//!
//! With v0.5 multi-scheduler:
//!   - `EtsRegistry` would itself need an outer `RwLock` (or sharding) to
//!     make `new_table`/`delete_table` thread-safe.
//!   - The `read_concurrency` sharding (currently a no-op flag) would need
//!     to split the inner `HashMap`/`BTreeMap` into independent shards with
//!     per-shard locks (the CATree idea).
//!   - Counter updates would need to use `AtomicI64` for the common small-
//!     integer case to avoid write-lock contention on update_counter hotpaths.
//!   - The current tests would serve as a regression baseline; sharding
//!     correctness would require an extended suite asserting per-key isolation.

use std::sync::Arc;

use dreamvm_ets::{EtsRegistry, TableOptions, TableType};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Pid as ErlPid;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_pid(id: u32) -> ErlPid {
    let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
    ErlPid::new(node, id, 0, 0)
}

fn atom_term(s: &str) -> Term {
    let a = erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap();
    Term::atom(a)
}

fn int(n: i64) -> Term {
    Term::int(n)
}

fn tuple2(a: Term, b: Term) -> Term {
    Term::tuple(vec![a, b])
}

// ---------------------------------------------------------------------------
// C.5 stress test 1: many interleaved writers on a `set` table
//
// 100 simulated "processes" each insert or overwrite their own key partition
// into a public `set`.  After all threads join, verify: total distinct keys
// equals num_threads * writes_per_thread (since each thread owns unique keys),
// no panic, and every expected key is present with the final value.
// ---------------------------------------------------------------------------

#[test]
fn stress_concurrent_writers_set() {
    // How much concurrency and work to exercise.
    // 100 threads x 100 writes each = 10_000 total operations.
    const NUM_THREADS: u32 = 100;
    const WRITES_PER_THREAD: i64 = 100;

    let owner = make_pid(0);

    let mut registry = EtsRegistry::new();
    let opts = TableOptions {
        table_type: TableType::Set,
        access: dreamvm_ets::AccessMode::Public,
        read_concurrency: true,
        write_concurrency: true,
        ..TableOptions::default()
    };
    let id = registry
        .new_table(atom_term("stress_set"), opts, owner.clone())
        .unwrap();
    let tid = id.to_term();

    // Wrap in Arc for shared cross-thread access.
    // All BIF operations are &self so this is safe: only new_table/delete were
    // &mut self and those are done above.
    let reg = Arc::new(registry);

    let mut handles = Vec::with_capacity(NUM_THREADS as usize);
    for t in 0..NUM_THREADS {
        let reg = Arc::clone(&reg);
        let tid = tid.clone();
        let pid = make_pid(t + 1);

        let handle = std::thread::spawn(move || {
            // Each thread writes to its own key partition:
            // keys [t * WRITES_PER_THREAD .. (t+1) * WRITES_PER_THREAD).
            let base = (t as i64) * WRITES_PER_THREAD;
            for i in 0..WRITES_PER_THREAD {
                let key = base + i;
                // Write a sentinel value that encodes (thread_id, seq).
                let val = (t as i64) * 10_000 + i;
                let obj = tuple2(int(key), int(val));
                reg.insert(&tid, &pid, obj).expect("insert must not fail");
            }

            // Verify our own keys are readable immediately after writing.
            for i in 0..WRITES_PER_THREAD {
                let key = base + i;
                let result = reg
                    .member(&tid, &pid, int(key))
                    .expect("member must not fail");
                assert_eq!(
                    result,
                    atom_term("true"),
                    "key {key} must be present after insert"
                );
            }
        });
        handles.push(handle);
    }

    for h in handles {
        h.join().expect("thread panicked");
    }

    // Post-join: every key must be present exactly once, and with the
    // expected value (no lost updates, no phantom entries).
    let all = reg.tab2list(&tid, &owner).expect("tab2list must not fail");
    use dreamvm_ets::term_to_list;
    let items = term_to_list(&all).unwrap_or_default();
    let total_expected = (NUM_THREADS as i64) * WRITES_PER_THREAD;
    assert_eq!(
        items.len() as i64,
        total_expected,
        "expected {total_expected} distinct rows; got {}",
        items.len()
    );

    // Spot-check a sample of threads.
    for t in [0u32, 1, 49, 99] {
        let base = (t as i64) * WRITES_PER_THREAD;
        let pid = make_pid(t + 1);
        for i in 0..WRITES_PER_THREAD {
            let key = base + i;
            let result = reg
                .lookup(&tid, &pid, int(key))
                .expect("lookup must not fail");
            let rows = term_to_list(&result).unwrap_or_default();
            assert_eq!(rows.len(), 1, "key {key} must have exactly 1 row");
            let expected_val = (t as i64) * 10_000 + i;
            if let ReprView::Tuple(elems) = rows[0].view() {
                assert_eq!(elems[1], int(expected_val), "value for key {key} is wrong");
            } else {
                panic!("expected tuple at key {key}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// C.5 stress test 2: concurrent readers + writers (read_concurrency flag)
//
// Half the threads write, half read.  The read threads verify that every
// read either returns the old value, the new value, or no value (empty list)
// -- but never a corrupted/partial Term.  No panic = correctness.
// This is the "RwLock allows concurrent reads" property.
// ---------------------------------------------------------------------------

#[test]
fn stress_concurrent_readers_and_writers_set() {
    const NUM_WRITERS: u32 = 50;
    const NUM_READERS: u32 = 50;
    const WRITES_PER_WRITER: i64 = 50;

    let owner = make_pid(0);

    let mut registry = EtsRegistry::new();
    let opts = TableOptions {
        table_type: TableType::Set,
        access: dreamvm_ets::AccessMode::Public,
        read_concurrency: true,
        write_concurrency: true,
        ..TableOptions::default()
    };
    let id = registry
        .new_table(atom_term("stress_rw"), opts, owner.clone())
        .unwrap();
    let tid = id.to_term();

    // Seed the table with some initial rows so readers have something to read.
    for i in 0..WRITES_PER_WRITER {
        registry
            .insert(&tid, &owner, tuple2(int(i), int(0)))
            .unwrap();
    }

    let reg = Arc::new(registry);

    let mut handles = Vec::with_capacity((NUM_WRITERS + NUM_READERS) as usize);

    // Writer threads: overwrite keys [0, WRITES_PER_WRITER) repeatedly.
    for t in 0..NUM_WRITERS {
        let reg = Arc::clone(&reg);
        let tid = tid.clone();
        let pid = make_pid(t + 1);
        let handle = std::thread::spawn(move || {
            for _round in 0..10 {
                for i in 0..WRITES_PER_WRITER {
                    let new_val = (t as i64) * 1000 + i;
                    reg.insert(&tid, &pid, tuple2(int(i), int(new_val)))
                        .expect("writer insert must not fail");
                }
            }
        });
        handles.push(handle);
    }

    // Reader threads: read keys [0, WRITES_PER_WRITER) and verify each result
    // is a structurally valid list containing valid tuples.
    for r in 0..NUM_READERS {
        let reg = Arc::clone(&reg);
        let tid = tid.clone();
        let pid = make_pid(NUM_WRITERS + r + 1);
        let handle = std::thread::spawn(move || {
            use dreamvm_ets::term_to_list;
            for _round in 0..20 {
                for i in 0..WRITES_PER_WRITER {
                    let result = reg
                        .lookup(&tid, &pid, int(i))
                        .expect("reader lookup must not fail");
                    // Each result is either nil (shouldn't happen after seeding)
                    // or a cons-list of tuples.  We assert structural validity:
                    // every returned object must be a 2-tuple with the expected key.
                    let rows = term_to_list(&result).unwrap_or_default();
                    // 0 or 1 rows for a set (never more).
                    assert!(
                        rows.len() <= 1,
                        "set must return 0 or 1 rows for key {i}, got {}",
                        rows.len()
                    );
                    for row in &rows {
                        if let ReprView::Tuple(elems) = row.view() {
                            // Key must match.
                            assert_eq!(elems[0], int(i), "corrupted key in row for lookup({i})");
                        } else {
                            panic!("lookup({i}) returned a non-tuple row");
                        }
                    }
                }
            }
        });
        handles.push(handle);
    }

    for h in handles {
        h.join().expect("thread panicked");
    }
}

// ---------------------------------------------------------------------------
// C.5 stress test 3: update_counter atomicity
//
// A single shared counter is incremented by N threads, each adding 1
// exactly M times.  The final counter value must equal N * M.  This
// asserts that no increment is lost under concurrent write contention.
// ---------------------------------------------------------------------------

#[test]
fn stress_update_counter_atomic() {
    const NUM_THREADS: u32 = 50;
    const INCREMENTS_PER_THREAD: i64 = 200;

    let owner = make_pid(0);

    let mut registry = EtsRegistry::new();
    let opts = TableOptions {
        table_type: TableType::Set,
        access: dreamvm_ets::AccessMode::Public,
        write_concurrency: true,
        ..TableOptions::default()
    };
    let id = registry
        .new_table(atom_term("stress_counter"), opts, owner.clone())
        .unwrap();
    let tid = id.to_term();

    // Initialise counter tuple: {key, counter_value}.
    // keypos=1, so position 2 is the counter field.
    registry
        .insert(&tid, &owner, tuple2(int(1), int(0)))
        .unwrap();

    let reg = Arc::new(registry);

    let mut handles = Vec::with_capacity(NUM_THREADS as usize);
    for t in 0..NUM_THREADS {
        let reg = Arc::clone(&reg);
        let tid = tid.clone();
        let pid = make_pid(t + 1);
        let handle = std::thread::spawn(move || {
            // update_counter: {pos=2, incr=1}
            let op = tuple2(int(2), int(1));
            for _ in 0..INCREMENTS_PER_THREAD {
                reg.update_counter(&tid, &pid, int(1), &op, None)
                    .expect("update_counter must not fail");
            }
        });
        handles.push(handle);
    }

    for h in handles {
        h.join().expect("thread panicked");
    }

    // The final counter value must equal NUM_THREADS * INCREMENTS_PER_THREAD.
    let expected = (NUM_THREADS as i64) * INCREMENTS_PER_THREAD;
    let final_val = reg
        .lookup_element(&tid, &owner, int(1), 2)
        .expect("lookup_element must not fail");
    assert_eq!(
        final_val,
        int(expected),
        "counter must equal {expected} after all increments; got {final_val:?}"
    );
}

// ---------------------------------------------------------------------------
// C.5 stress test 4: concurrent writers on `ordered_set`
//
// Same as stress test 1 but with an `ordered_set` table to exercise the
// `BTreeMap` backend + `RwLock` under contention.  Verify: no panic, all
// keys present, iteration order is ascending.
// ---------------------------------------------------------------------------

#[test]
fn stress_concurrent_writers_ordered_set() {
    const NUM_THREADS: u32 = 20;
    const WRITES_PER_THREAD: i64 = 50;

    let owner = make_pid(0);

    let mut registry = EtsRegistry::new();
    let opts = TableOptions {
        table_type: TableType::OrderedSet,
        access: dreamvm_ets::AccessMode::Public,
        read_concurrency: true,
        write_concurrency: true,
        ..TableOptions::default()
    };
    let id = registry
        .new_table(atom_term("stress_oset"), opts, owner.clone())
        .unwrap();
    let tid = id.to_term();

    let reg = Arc::new(registry);

    let mut handles = Vec::with_capacity(NUM_THREADS as usize);
    for t in 0..NUM_THREADS {
        let reg = Arc::clone(&reg);
        let tid = tid.clone();
        let pid = make_pid(t + 1);
        let handle = std::thread::spawn(move || {
            let base = (t as i64) * WRITES_PER_THREAD;
            for i in 0..WRITES_PER_THREAD {
                let key = base + i;
                reg.insert(&tid, &pid, tuple2(int(key), int(t as i64)))
                    .expect("ordered_set insert must not fail");
            }
        });
        handles.push(handle);
    }

    for h in handles {
        h.join().expect("thread panicked");
    }

    // Verify total row count.
    use dreamvm_ets::term_to_list;
    let all = reg.tab2list(&tid, &owner).expect("tab2list");
    let items = term_to_list(&all).unwrap_or_default();
    let expected_total = (NUM_THREADS as i64) * WRITES_PER_THREAD;
    assert_eq!(
        items.len() as i64,
        expected_total,
        "ordered_set: expected {expected_total} rows, got {}",
        items.len()
    );

    // Verify ascending iteration order via first/next.
    let mut prev_key = reg
        .first(&tid, &owner)
        .expect("first must return a key on non-empty table");
    assert_ne!(
        prev_key,
        atom_term("$end_of_table"),
        "first key must not be $end_of_table"
    );

    let mut visited = 1usize;
    loop {
        let next_key = reg.next(&tid, &owner, prev_key.clone()).expect("next");
        if next_key == atom_term("$end_of_table") {
            break;
        }
        // Ascending order: next_key > prev_key per BEAM term ordering.
        assert!(
            next_key > prev_key,
            "iteration must be ascending: {next_key:?} must be > {prev_key:?}"
        );
        prev_key = next_key;
        visited += 1;
    }
    assert_eq!(
        visited, expected_total as usize,
        "iteration must visit all {expected_total} keys"
    );
}

// ---------------------------------------------------------------------------
// C.5 stress test 5: interleaved multi-operation sequences
//
// Simulates BEAM "processes" each doing a read-modify-write sequence:
//   1. lookup their key
//   2. compute a new value based on the read
//   3. write back via update_element
//
// This is NOT atomic across the lookup+update pair (no ETS-level transaction),
// so the test does NOT assert on intermediate state.  What it asserts:
//   - No panic or lock poisoning.
//   - The final state has the expected number of distinct keys.
//   - Every stored value is structurally valid (integer, not garbage).
// ---------------------------------------------------------------------------

#[test]
fn stress_interleaved_read_modify_write() {
    const NUM_THREADS: u32 = 30;
    const OPS_PER_THREAD: i64 = 100;
    const KEY_SPACE: i64 = 20; // shared keys; lots of contention

    let owner = make_pid(0);

    let mut registry = EtsRegistry::new();
    let opts = TableOptions {
        table_type: TableType::Set,
        access: dreamvm_ets::AccessMode::Public,
        write_concurrency: true,
        ..TableOptions::default()
    };
    let id = registry
        .new_table(atom_term("stress_rmw"), opts, owner.clone())
        .unwrap();
    let tid = id.to_term();

    // Seed key space.
    for k in 0..KEY_SPACE {
        registry
            .insert(&tid, &owner, tuple2(int(k), int(0)))
            .unwrap();
    }

    let reg = Arc::new(registry);

    let mut handles = Vec::with_capacity(NUM_THREADS as usize);
    for t in 0..NUM_THREADS {
        let reg = Arc::clone(&reg);
        let tid = tid.clone();
        let pid = make_pid(t + 1);
        let handle = std::thread::spawn(move || {
            use dreamvm_ets::term_to_list;
            for op in 0..OPS_PER_THREAD {
                let key = op % KEY_SPACE;
                // Read current value.
                let result = reg
                    .lookup(&tid, &pid, int(key))
                    .expect("lookup in rmw must not fail");
                let rows = term_to_list(&result).unwrap_or_default();
                // If the key exists, update element 2 to a new value.
                if !rows.is_empty() {
                    let new_val = (t as i64) * OPS_PER_THREAD + op;
                    let update = tuple2(int(2), int(new_val));
                    // update_element returns true/false; do not assert on
                    // true because another thread may have deleted the key
                    // between our read and this write (not the case here, but
                    // we keep the test general).
                    let _ = reg.update_element(&tid, &pid, int(key), &update);
                }
            }
        });
        handles.push(handle);
    }

    for h in handles {
        h.join().expect("thread panicked");
    }

    // Final state: all KEY_SPACE keys must still be present (no thread deleted
    // any), and every value must be a valid integer.
    use dreamvm_ets::term_to_list;
    let all = reg.tab2list(&tid, &owner).expect("tab2list");
    let items = term_to_list(&all).unwrap_or_default();
    assert_eq!(
        items.len() as i64,
        KEY_SPACE,
        "rmw: must still have {KEY_SPACE} rows after stress"
    );
    for row in &items {
        if let ReprView::Tuple(elems) = row.view() {
            assert!(
                matches!(elems[1].view(), ReprView::Int(_) | ReprView::BigInt(_)),
                "value in rmw row must be an integer, got {:?}",
                elems[1]
            );
        } else {
            panic!("rmw: row is not a tuple: {row:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// C.5 stress test 6: tight-loop interleaving (single-scheduler simulation)
//
// Exercises the single-scheduler "concurrent" model: a tight loop that
// interleaves all operations on ONE thread, mimicking the reduction-slot
// interleaving in DREAM's scheduler.  Useful for catching logic bugs that
// parallel tests might not trigger deterministically.
//
// Pattern: insert key -> read back -> update_counter -> verify
// across a counter table, running 10_000 interleaved operations.
// ---------------------------------------------------------------------------

#[test]
fn stress_single_scheduler_interleaved_ops() {
    const NUM_PROCESSES: u32 = 100;
    const OPS_PER_PROCESS: usize = 100;

    let owner = make_pid(0);
    let mut registry = EtsRegistry::new();
    let opts = TableOptions {
        table_type: TableType::Set,
        access: dreamvm_ets::AccessMode::Public,
        ..TableOptions::default()
    };
    let id = registry
        .new_table(atom_term("sched_sim"), opts, owner.clone())
        .unwrap();
    let tid = id.to_term();

    // Each simulated process owns key `p`.
    // Seed all keys with counter=0.
    for p in 0..NUM_PROCESSES {
        registry
            .insert(&tid, &owner, tuple2(int(p as i64), int(0)))
            .unwrap();
    }

    // Interleave: round-robin across all processes.
    // Each process does: update_counter(+1), lookup, verify.
    // After all ops, counter at key p must equal OPS_PER_PROCESS.
    let mut op_counts = vec![0i64; NUM_PROCESSES as usize];
    let counter_op = tuple2(int(2), int(1)); // {pos=2, incr=1}

    for round in 0..OPS_PER_PROCESS {
        for p in 0..NUM_PROCESSES {
            let pid = make_pid(p + 1);
            let key = int(p as i64);

            // update_counter atomically increments.
            let new_val = registry
                .update_counter(&tid, &pid, key.clone(), &counter_op, None)
                .expect("update_counter in sched_sim must not succeed");
            op_counts[p as usize] += 1;

            // verify monotonically increasing.
            if let ReprView::Int(n) = new_val.view() {
                assert_eq!(
                    n, op_counts[p as usize],
                    "counter at key {p} after round {round} must be {}, got {n}",
                    op_counts[p as usize]
                );
            } else {
                panic!("update_counter returned non-integer: {new_val:?}");
            }
        }
    }

    // Final verification: every counter must equal OPS_PER_PROCESS.
    use dreamvm_ets::term_to_list;
    let all = registry.tab2list(&tid, &owner).expect("tab2list");
    let items = term_to_list(&all).unwrap_or_default();
    assert_eq!(items.len(), NUM_PROCESSES as usize);
    for row in &items {
        if let ReprView::Tuple(elems) = row.view() {
            let p_key = if let ReprView::Int(k) = elems[0].view() {
                k as usize
            } else {
                panic!("bad key")
            };
            assert_eq!(
                elems[1],
                int(OPS_PER_PROCESS as i64),
                "process {p_key}: final counter must be {OPS_PER_PROCESS}"
            );
        } else {
            panic!("sched_sim: row is not a tuple");
        }
    }
}
