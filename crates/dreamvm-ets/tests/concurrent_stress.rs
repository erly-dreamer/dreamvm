//! Concurrent correctness tests for `dreamvm-ets`.
//!
//! Table creation and deletion require exclusive registry access. Once a table
//! exists, data operations take `&self`, so these tests share an `EtsRegistry`
//! through `Arc` and drive the same storage locks used by scheduler threads.
//! They cover the single-lock and `read_concurrency` sharded backends, including
//! cross-shard ordering, atomic batches, and contended counter updates.

use std::sync::{Arc, Barrier};

use dreamvm_ets::{EtsRegistry, TableOptions, TableType, WriteConcurrency};
use dreamvm_term::{OffHeapTerm, Pid as ErlPid, ReprView, Term, VmIdentityDomain};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_pid(id: u32) -> ErlPid {
    test_domain().mint_pid(id, 0).expect("test pid")
}

fn test_domain() -> &'static VmIdentityDomain {
    static DOMAIN: std::sync::OnceLock<VmIdentityDomain> = std::sync::OnceLock::new();
    DOMAIN.get_or_init(VmIdentityDomain::new)
}

fn new_registry() -> EtsRegistry {
    EtsRegistry::new(test_domain().clone())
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

#[test]
fn concurrent_insert_new_has_exactly_one_winner_for_every_backend() {
    const WRITERS: u32 = 12;
    const BATCH_LEN: i64 = 256;

    for table_type in [
        TableType::Set,
        TableType::OrderedSet,
        TableType::Bag,
        TableType::DuplicateBag,
    ] {
        for read_concurrency in [false, true] {
            let owner = make_pid(0);
            let mut registry = new_registry();
            let id = registry
                .new_table(
                    atom_term("insert_new_race"),
                    TableOptions {
                        table_type,
                        access: dreamvm_ets::AccessMode::Public,
                        read_concurrency,
                        ..TableOptions::default()
                    },
                    owner.clone(),
                )
                .unwrap();
            let tid = id.to_term();
            let registry = Arc::new(registry);
            let start = Arc::new(Barrier::new(WRITERS as usize));

            let handles: Vec<_> = (0..WRITERS)
                .map(|writer| {
                    let registry = Arc::clone(&registry);
                    let start = Arc::clone(&start);
                    let tid = OffHeapTerm::detach(&tid);
                    std::thread::spawn(move || {
                        let batch = dreamvm_ets::vec_to_list(
                            (0..BATCH_LEN)
                                .map(|key| tuple2(int(key), int(writer as i64)))
                                .collect(),
                        );
                        start.wait();
                        registry
                            .insert_new(&tid, &make_pid(writer + 1), batch)
                            .unwrap()
                    })
                })
                .collect();

            let winners = handles
                .into_iter()
                .map(|handle| handle.join().expect("insert_new writer panicked"))
                .filter(|inserted| *inserted)
                .count();
            assert_eq!(
                winners, 1,
                "{table_type:?}, read_concurrency={read_concurrency}: \
                 one atomic insert_new batch must win"
            );
        }
    }
}

#[test]
fn concurrent_insert_batches_never_leave_a_torn_set() {
    const WRITERS: u32 = 12;
    const BATCH_LEN: i64 = 256;

    for table_type in [TableType::Set, TableType::OrderedSet] {
        for read_concurrency in [false, true] {
            let owner = make_pid(0);
            let mut registry = new_registry();
            let id = registry
                .new_table(
                    atom_term("insert_batch_race"),
                    TableOptions {
                        table_type,
                        access: dreamvm_ets::AccessMode::Public,
                        read_concurrency,
                        ..TableOptions::default()
                    },
                    owner.clone(),
                )
                .unwrap();
            let tid = id.to_term();
            let registry = Arc::new(registry);
            let start = Arc::new(Barrier::new(WRITERS as usize));

            let handles: Vec<_> = (0..WRITERS)
                .map(|writer| {
                    let registry = Arc::clone(&registry);
                    let start = Arc::clone(&start);
                    let tid = OffHeapTerm::detach(&tid);
                    std::thread::spawn(move || {
                        let mut keys: Vec<_> = (0..BATCH_LEN).collect();
                        if writer % 2 != 0 {
                            keys.reverse();
                        }
                        let batch = dreamvm_ets::vec_to_list(
                            keys.into_iter()
                                .map(|key| tuple2(int(key), int(writer as i64)))
                                .collect(),
                        );
                        start.wait();
                        registry.insert(&tid, &make_pid(writer + 1), batch).unwrap();
                    })
                })
                .collect();

            for handle in handles {
                handle.join().expect("insert writer panicked");
            }

            let rows = dreamvm_ets::term_to_list(&registry.tab2list(&tid, &owner).unwrap())
                .expect("tab2list returns a proper list");
            assert_eq!(rows.len(), BATCH_LEN as usize);
            let writers: std::collections::HashSet<i64> = rows
                .iter()
                .map(|row| match row.view() {
                    ReprView::Tuple(elements) => match elements[1].view() {
                        ReprView::Int(writer) => writer,
                        other => panic!("insert batch writer value is not an integer: {other:?}"),
                    },
                    other => panic!("insert batch stored a non-tuple: {other:?}"),
                })
                .collect();
            assert_eq!(
                writers.len(),
                1,
                "{table_type:?}, read_concurrency={read_concurrency}: the final set must come \
                 entirely from one atomic batch, got writers {writers:?}"
            );
        }
    }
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

    let mut registry = new_registry();
    let opts = TableOptions {
        table_type: TableType::Set,
        access: dreamvm_ets::AccessMode::Public,
        read_concurrency: true,
        write_concurrency: WriteConcurrency::On,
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
        let tid = OffHeapTerm::detach(&tid);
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

    let mut registry = new_registry();
    let opts = TableOptions {
        table_type: TableType::Set,
        access: dreamvm_ets::AccessMode::Public,
        read_concurrency: true,
        write_concurrency: WriteConcurrency::On,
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
        let tid = OffHeapTerm::detach(&tid);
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
        let tid = OffHeapTerm::detach(&tid);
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

    let mut registry = new_registry();
    let opts = TableOptions {
        table_type: TableType::Set,
        access: dreamvm_ets::AccessMode::Public,
        write_concurrency: WriteConcurrency::On,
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
        let tid = OffHeapTerm::detach(&tid);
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

#[test]
fn concurrent_update_counter_defaults_create_one_row_without_lost_updates() {
    const WRITERS: u32 = 24;

    for table_type in [TableType::Set, TableType::OrderedSet] {
        for read_concurrency in [false, true] {
            let owner = make_pid(0);
            let mut registry = new_registry();
            let id = registry
                .new_table(
                    atom_term("default_counter_race"),
                    TableOptions {
                        table_type,
                        access: dreamvm_ets::AccessMode::Public,
                        read_concurrency,
                        ..TableOptions::default()
                    },
                    owner.clone(),
                )
                .unwrap();
            let tid = id.to_term();
            let registry = Arc::new(registry);
            let start = Arc::new(Barrier::new(WRITERS as usize));

            let handles: Vec<_> = (0..WRITERS)
                .map(|writer| {
                    let registry = Arc::clone(&registry);
                    let start = Arc::clone(&start);
                    let tid = OffHeapTerm::detach(&tid);
                    std::thread::spawn(move || {
                        start.wait();
                        registry
                            .update_counter(
                                &tid,
                                &make_pid(writer + 1),
                                int(1),
                                &tuple2(int(2), int(1)),
                                Some(tuple2(int(1), int(0))),
                            )
                            .expect("default counter update");
                    })
                })
                .collect();

            for handle in handles {
                handle.join().expect("default counter writer panicked");
            }

            assert_eq!(
                registry
                    .lookup_element(&tid, &owner, int(1), 2)
                    .expect("one shared counter row"),
                int(WRITERS as i64),
                "{table_type:?}, read_concurrency={read_concurrency}: every default-backed update must land"
            );
        }
    }
}

#[test]
fn concurrent_update_element_defaults_merge_on_one_row() {
    for table_type in [TableType::Set, TableType::OrderedSet] {
        for read_concurrency in [false, true] {
            let owner = make_pid(0);
            let mut registry = new_registry();
            let id = registry
                .new_table(
                    atom_term("default_element_race"),
                    TableOptions {
                        table_type,
                        access: dreamvm_ets::AccessMode::Public,
                        read_concurrency,
                        ..TableOptions::default()
                    },
                    owner.clone(),
                )
                .unwrap();
            let tid = id.to_term();
            let registry = Arc::new(registry);
            let start = Arc::new(Barrier::new(2));

            let handles: Vec<_> = [(2, 10), (3, 20)]
                .into_iter()
                .enumerate()
                .map(|(writer, (position, value))| {
                    let registry = Arc::clone(&registry);
                    let start = Arc::clone(&start);
                    let tid = OffHeapTerm::detach(&tid);
                    std::thread::spawn(move || {
                        start.wait();
                        registry
                            .update_element_default(
                                &tid,
                                &make_pid(writer as u32 + 1),
                                int(1),
                                &tuple2(int(position), int(value)),
                                Term::tuple(vec![int(1), int(0), int(0)]),
                            )
                            .expect("default element update");
                    })
                })
                .collect();

            for handle in handles {
                handle.join().expect("default element writer panicked");
            }

            let rows = dreamvm_ets::term_to_list(
                &registry.lookup(&tid, &owner, int(1)).expect("shared row"),
            )
            .expect("lookup list");
            assert_eq!(
                rows,
                vec![Term::tuple(vec![int(1), int(10), int(20)])],
                "{table_type:?}, read_concurrency={read_concurrency}: both first updates must land"
            );
        }
    }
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

    let mut registry = new_registry();
    let opts = TableOptions {
        table_type: TableType::OrderedSet,
        access: dreamvm_ets::AccessMode::Public,
        read_concurrency: true,
        write_concurrency: WriteConcurrency::On,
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
        let tid = OffHeapTerm::detach(&tid);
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

    let mut registry = new_registry();
    let opts = TableOptions {
        table_type: TableType::Set,
        access: dreamvm_ets::AccessMode::Public,
        write_concurrency: WriteConcurrency::On,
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
        let tid = OffHeapTerm::detach(&tid);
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
    let mut registry = new_registry();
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

// ---------------------------------------------------------------------------
// wave-2 stress: multi-scheduler readers on an `ordered_set` +
// `read_concurrency` table (the ShardedBTree backend).
//
// Same shape as stress test 2 (concurrent readers + writers), but on an
// `ordered_set` table created with `{read_concurrency, true}`, which selects
// the hash-routed `ShardedBTree` backend (16 `RwLock<BTreeMap>` shards). The
// point is to drive the sharded ordered backend under genuine OS-thread
// parallelism and verify:
//   - no panic / no data race;
//   - every keyed read returns a structurally valid row whose key matches;
//   - a `first`/`next` walk observed mid-stress never goes backwards (a torn
//     cross-shard merge would surface as a descending step);
//   - the `1` / `1.0` numeric-tie aliases to ONE row (the routing hazard the
//     ShardedBTree must handle: both keys must land in the same shard);
//   - after the stress, `tab2list` is ascending and `item_count` is exact.
//
// DREAM is single-scheduler at v0.6, but the per-shard `RwLock`s are real, so
// this is a stricter test than the scheduler asks today and guards the
// sharding correctness the multi-scheduler substrate will rely on.
// ---------------------------------------------------------------------------

#[test]
fn stress_ordered_set_read_concurrency_multi_reader() {
    const NUM_READERS: u32 = 16;
    const NUM_WRITERS: u32 = 4;
    const KEY_SPACE: i64 = 500;
    const READS_PER_READER: i64 = 2_000;
    const WRITES_PER_WRITER: i64 = 2_000;

    let owner = make_pid(0);
    let mut registry = new_registry();
    let opts = TableOptions {
        table_type: TableType::OrderedSet,
        access: dreamvm_ets::AccessMode::Public,
        read_concurrency: true,
        ..TableOptions::default()
    };
    let id = registry
        .new_table(atom_term("oset_rwc_stress"), opts, owner.clone())
        .unwrap();
    let tid = id.to_term();

    // Prefill 0..KEY_SPACE so readers always find a row.
    for k in 0..KEY_SPACE {
        registry
            .insert(&tid, &owner, tuple2(int(k), int(0)))
            .unwrap();
    }
    // Numeric-tie sentinel: {5, a} then {5.0, b} must collapse to ONE row
    // (key 5, value b). Under ShardedBTree both keys must route to the same
    // shard; if they split, item_count would be KEY_SPACE+1 and lookup(5)
    // would be ambiguous.
    registry
        .insert(&tid, &owner, tuple2(int(5), int(100)))
        .unwrap();
    registry
        .insert(&tid, &owner, tuple2(Term::float(5.0), int(200)))
        .unwrap();

    let reg = Arc::new(registry);
    let mut handles = Vec::with_capacity((NUM_READERS + NUM_WRITERS) as usize);

    // Writers: overwrite existing keys (no key-count change) so readers see a
    // churned but consistently-shaped table. Key 5 is hammered too.
    for w in 0..NUM_WRITERS {
        let reg = Arc::clone(&reg);
        let tid = OffHeapTerm::detach(&tid);
        let pid = make_pid(w + 1);
        handles.push(std::thread::spawn(move || {
            for i in 0..WRITES_PER_WRITER {
                let key = int(i % KEY_SPACE);
                let val = (w as i64) * 10_000 + i;
                reg.insert(&tid, &pid, tuple2(key, int(val)))
                    .expect("oset rwc writer insert");
            }
        }));
    }

    // Readers: keyed lookup (verify key aliases under ETS ordered_set
    // comparison) + a first/next walk (verify ascending) on every iteration.
    // Both paths cross every shard under ShardedBTree, so a torn merge or a
    // routing bug surfaces as a panic or an assertion failure.
    for r in 0..NUM_READERS {
        let reg = Arc::clone(&reg);
        let tid = OffHeapTerm::detach(&tid);
        let pid = make_pid(NUM_WRITERS + r + 1);
        handles.push(std::thread::spawn(move || {
            use dreamvm_ets::term_to_list;
            for i in 0..READS_PER_READER {
                let key = int(i % KEY_SPACE);
                let result = reg
                    .lookup(&tid, &pid, key.clone())
                    .expect("oset rwc reader lookup");
                let rows = term_to_list(&result).unwrap_or_default();
                assert_eq!(
                    rows.len(),
                    1,
                    "ordered_set keyed lookup must return exactly 1 row for key {key:?}"
                );
                if let ReprView::Tuple(elems) = rows[0].view() {
                    assert!(
                        elems[0].cmp_equiv_eq(&key),
                        "oset rwc: returned row key must alias the lookup key under ETS comparison, \
                         got {:?} for {:?}",
                        elems[0],
                        key
                    );
                } else {
                    panic!("oset rwc: lookup returned a non-tuple row");
                }

                // Periodically walk first/next and assert ascending. A torn
                // cross-shard merge would produce a non-monotonic step.
                if i % 500 == 0 {
                    let mut prev = reg
                        .first(&tid, &pid)
                        .expect("oset rwc: first must succeed on a non-empty table");
                    assert_ne!(
                        prev,
                        atom_term("$end_of_table"),
                        "oset rwc: first must not be '$end_of_table'"
                    );
                    let mut steps = 1usize;
                    loop {
                        let nxt = reg
                            .next(&tid, &pid, prev.clone())
                            .expect("oset rwc: next must succeed");
                        if nxt == atom_term("$end_of_table") {
                            break;
                        }
                        assert!(
                            nxt.cmp_arith(&prev) == std::cmp::Ordering::Greater,
                            "oset rwc: first/next walk must be ascending, got {nxt:?} after {prev:?}"
                        );
                        prev = nxt;
                        steps += 1;
                    }
                    // KEY_SPACE distinct keys (5 and 5.0 alias to one slot).
                    assert_eq!(
                        steps, KEY_SPACE as usize,
                        "oset rwc: first/next walk must visit every key once"
                    );
                }
            }
        }));
    }

    for h in handles {
        h.join().expect("oset rwc stress thread panicked");
    }

    // Post-stress invariants.
    use dreamvm_ets::term_to_list;
    // 1. item_count: KEY_SPACE keys (5 and 5.0 collapsed to one).
    let info_size = reg
        .info_item(&tid, &owner, "size")
        .expect("oset rwc: info size");
    assert_eq!(
        info_size,
        int(KEY_SPACE),
        "oset rwc: size must be {KEY_SPACE} (5 and 5.0 alias to one row)"
    );

    // 2. Numeric tie: lookup(5) and lookup(5.0) both return the same single
    //    row even when concurrent writers replace its key representation.
    let lookup_int = term_to_list(
        &reg.lookup(&tid, &owner, int(5))
            .expect("oset rwc: lookup(5)"),
    )
    .unwrap_or_default();
    let lookup_float = term_to_list(
        &reg.lookup(&tid, &owner, Term::float(5.0))
            .expect("oset rwc: lookup(5.0)"),
    )
    .unwrap_or_default();
    assert_eq!(lookup_int.len(), 1, "oset rwc: lookup(5) must be one row");
    assert_eq!(
        lookup_float.len(),
        1,
        "oset rwc: lookup(5.0) must be one row"
    );
    assert_eq!(
        lookup_int[0], lookup_float[0],
        "oset rwc: lookup(5) and lookup(5.0) must return the identical row (numeric tie aliases)"
    );

    // 3. tab2list is strictly ascending by key (the cross-shard merge order).
    let all = reg.tab2list(&tid, &owner).expect("oset rwc: tab2list");
    let items = term_to_list(&all).unwrap_or_default();
    assert_eq!(
        items.len(),
        KEY_SPACE as usize,
        "oset rwc: tab2list must contain every key once"
    );
    let mut prev_key: Option<Term> = None;
    for row in &items {
        let ReprView::Tuple(elems) = row.view() else {
            panic!("oset rwc: tab2list row is not a tuple");
        };
        if let Some(pk) = &prev_key {
            assert!(
                elems[0].cmp_arith(pk) == std::cmp::Ordering::Greater,
                "oset rwc: tab2list must be ascending, got {:?} after {:?}",
                elems[0],
                pk
            );
        }
        prev_key = Some(elems[0].clone());
    }
}
