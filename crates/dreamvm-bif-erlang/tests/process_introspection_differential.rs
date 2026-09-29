//! Constructed-input checks for process flag prior values and named-monitor
//! origin metadata against the pinned OTP contracts quoted beside each test.
//!
//! Process-info key, ordering, dictionary, GC, trace-token, and execution-state
//! behavior is exercised by the real process-edge BEAM differential. These
//! cases retain flag invariants, including a constructed VM binary-heap floor,
//! and the registered-name monitor origin that its selected producer must
//! preserve.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::ProcessBifTable;
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_term::{Pid, ReprOwned, ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom"))
}

fn atom_idx(name: &str) -> dreamvm_term::AtomIndex {
    let tmp = AtomTable::default();
    tmp.intern(name).expect("intern")
}

fn make_table() -> ProcessTable {
    ProcessTable::new(Arc::new(AtomTable::default()))
}

fn spawn_in(table: &mut ProcessTable) -> Pid {
    let pid = table.spawn(SpawnOpts::default());
    table.resident_pid(&pid).expect("spawned pid is resident")
}

/// Drive a `wants_process` BIF through the `ProcessBifTable`.
fn call_proc(
    bif_table: &ProcessBifTable,
    func: &str,
    arity: u32,
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, dreamvm_error::Exception> {
    let idx = bif_table
        .lookup("erlang", func, arity)
        .unwrap_or_else(|| panic!("erlang:{func}/{arity} not in ProcessBifTable"));
    bif_table
        .dispatch(
            idx,
            caller,
            args,
            &mut dreamvm_process::ResidentOps::bind(table, None),
        )
        .into_sync_result()
}

/// Collect a proper list of `{Key, Value}` 2-tuples into a `Vec<(key_name, value)>`.
fn proplist_pairs(term: &Term) -> Vec<(String, Term)> {
    let mut out = Vec::new();
    let mut cur = term.clone();
    while let ReprView::Cons(h, t) = cur.view() {
        match h.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                let key = match elems[0].view() {
                    ReprView::Atom(a) => a.atom().as_str().to_owned(),
                    other => panic!("proplist key must be an atom, got {other:?}"),
                };
                out.push((key, elems[1].clone()));
            }
            other => panic!("proplist element must be a 2-tuple, got {other:?}"),
        }
        cur = t.clone();
    }
    assert!(
        matches!(cur.view(), ReprView::Nil),
        "expected a proper list, got improper tail"
    );
    out
}

fn keys(pairs: &[(String, Term)]) -> Vec<&str> {
    pairs.iter().map(|(k, _)| k.as_str()).collect()
}

// ---------------------------------------------------------------------------
// erlang:process_flag/2 -- PRIOR value return contract
// ---------------------------------------------------------------------------

// OTP 29.0.5 probe:
//   process_flag(trap_exit, true)  -> false   (default)
//   process_flag(trap_exit, false) -> true    (the value just set)
// The BIF returns the PRIOR value, never the new one.
#[test]
fn process_flag_trap_exit_returns_prior() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    let prior1 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("trap_exit"), atom_term("true")],
        &mut pt,
    )
    .expect("process_flag trap_exit true");
    assert_eq!(prior1, atom_term("false"), "default trap_exit is false");

    let prior2 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("trap_exit"), atom_term("false")],
        &mut pt,
    )
    .expect("process_flag trap_exit false");
    assert_eq!(
        prior2,
        atom_term("true"),
        "prior must be the value just set"
    );
}

// OTP 29.0.5 probe:
//   process_flag(priority, high)   -> normal  (default)
//   process_flag(priority, normal) -> high
#[test]
fn process_flag_priority_returns_prior() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    let prior1 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("priority"), atom_term("high")],
        &mut pt,
    )
    .expect("process_flag priority high");
    assert_eq!(prior1, atom_term("normal"), "default priority is normal");

    let prior2 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("priority"), atom_term("normal")],
        &mut pt,
    )
    .expect("process_flag priority normal");
    assert_eq!(prior2, atom_term("high"));
}

// OTP 29.0.5 probe:
//   process_flag(message_queue_data, off_heap) -> on_heap   (default)
//   process_flag(message_queue_data, on_heap)  -> off_heap
#[test]
fn process_flag_message_queue_data_returns_prior() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    let prior1 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("message_queue_data"), atom_term("off_heap")],
        &mut pt,
    )
    .expect("mqd off_heap");
    assert_eq!(
        prior1,
        atom_term("on_heap"),
        "default message_queue_data is on_heap"
    );

    let prior2 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("message_queue_data"), atom_term("on_heap")],
        &mut pt,
    )
    .expect("mqd on_heap");
    assert_eq!(prior2, atom_term("off_heap"));
}

// OTP 29.0.5 probe (async_dist is OTP 26+; a valid flag must STORE + return the
// prior bool, never raise):
//   process_flag(async_dist, true)  -> false   (default)
//   process_flag(async_dist, false) -> true
#[test]
fn process_flag_async_dist_returns_prior() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    let prior1 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("async_dist"), atom_term("true")],
        &mut pt,
    )
    .expect("process_flag async_dist true must not raise");
    assert_eq!(prior1, atom_term("false"), "default async_dist is false");

    let prior2 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("async_dist"), atom_term("false")],
        &mut pt,
    )
    .expect("process_flag async_dist false must not raise");
    assert_eq!(prior2, atom_term("true"));
}

// OTP 29.0.5 probe: process_flag(fullsweep_after, 5) -> 65535 (default MAX_GEN_GCS).
#[test]
fn process_flag_fullsweep_after_default_is_65535() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let prior = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("fullsweep_after"), int(5)],
        &mut pt,
    )
    .expect("fullsweep_after");
    assert_eq!(prior, int(65535), "OTP default fullsweep_after is 65535");
}

// Bad flag values raise badarg (OTP).
//   process_flag(priority, bogus)   -> badarg
//   process_flag(trap_exit, perhaps)-> badarg
//   process_flag(nonexistent, true) -> badarg
//   process_flag(max_heap_size, -1) -> badarg
#[test]
fn process_flag_bad_values_are_badarg() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    for (flag, val) in [
        ("priority", atom_term("bogus")),
        ("trap_exit", atom_term("perhaps")),
        ("message_queue_data", atom_term("sideways")),
    ] {
        let err =
            call_proc(&bt, "process_flag", 2, &p, &[atom_term(flag), val], &mut pt).unwrap_err();
        assert_eq!(
            err.value,
            atom_term("badarg"),
            "process_flag({flag}, bad) must be badarg"
        );
    }

    let err = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("nonexistent"), atom_term("true")],
        &mut pt,
    )
    .unwrap_err();
    assert_eq!(err.value, atom_term("badarg"), "unknown flag is badarg");

    let err = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("max_heap_size"), int(-1)],
        &mut pt,
    )
    .unwrap_err();
    assert_eq!(
        err.value,
        atom_term("badarg"),
        "negative max_heap_size is badarg"
    );
}

// ---------------------------------------------------------------------------
// erlang:process_flag(max_heap_size, _) -- integer + map forms, map prior value
// ---------------------------------------------------------------------------

/// Materialise a `max_heap_size` map term into a sorted Vec<(key, value)>.
fn map_pairs(term: &Term) -> Vec<(String, Term)> {
    match term.view() {
        ReprView::Map(m) => {
            let mut v: Vec<(String, Term)> = m
                .iter()
                .map(|pair| {
                    let (k, val) = pair;
                    match k.view() {
                        ReprView::Atom(a) => (a.atom().as_str().to_owned(), val.clone()),
                        other => panic!("map key must be atom, got {other:?}"),
                    }
                })
                .collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        }
        other => panic!("expected a map, got {other:?}"),
    }
}

// OTP 29.0.5 probe: the PRIOR value of max_heap_size is ALWAYS the 4-key map
//   #{error_logger => true, include_shared_binaries => false,
//     kill => true, size => 0}
// even when the flag was set / is being set via the integer form.
//
//   process_flag(max_heap_size, 0)    -> #{... size => 0}  (default, disabled)
//   process_flag(max_heap_size, 1000) -> #{... size => 0}  (prior was disabled)
#[test]
fn process_flag_max_heap_size_integer_form_prior_is_4key_map() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    let prior0 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("max_heap_size"), int(0)],
        &mut pt,
    )
    .expect("max_heap_size 0");
    let pairs = map_pairs(&prior0);
    assert_eq!(
        keys(&pairs),
        vec!["error_logger", "include_shared_binaries", "kill", "size"],
        "max_heap_size prior must be the OTP 4-key map (include_shared_binaries present)"
    );
    let m: std::collections::HashMap<_, _> = pairs.into_iter().collect();
    assert_eq!(m["size"], int(0), "default max_heap_size is 0 (disabled)");
    assert_eq!(m["kill"], atom_term("true"));
    assert_eq!(m["error_logger"], atom_term("true"));
    assert_eq!(m["include_shared_binaries"], atom_term("false"));

    // Setting a non-zero integer: prior is still the disabled (size=>0) map.
    let prior1 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("max_heap_size"), int(1000)],
        &mut pt,
    )
    .expect("max_heap_size 1000");
    let m1: std::collections::HashMap<_, _> = map_pairs(&prior1).into_iter().collect();
    assert_eq!(
        m1["size"],
        int(0),
        "prior to the 1000 set, the limit was disabled"
    );
}

// OTP 29.0.5 probe (map form round-trip):
//   process_flag(max_heap_size, #{size=>2000, kill=>false, error_logger=>true})
//     -> #{... kill => true, size => 1000}   (the previously-set int form)
//   process_flag(max_heap_size, 0)
//     -> #{... kill => false, size => 2000}  (the map we just set, preserved)
#[test]
fn process_flag_max_heap_size_map_form_round_trips() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    // Seed a known integer limit (kill/error_logger default to true).
    call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("max_heap_size"), int(1000)],
        &mut pt,
    )
    .expect("seed 1000");

    // Set the map form; the prior must reflect the seeded integer (size 1000, kill true).
    let map_arg = Term::map_from_pairs(vec![
        (atom_term("size"), int(2000)),
        (atom_term("kill"), atom_term("false")),
        (atom_term("error_logger"), atom_term("true")),
    ]);
    let prior_map = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("max_heap_size"), map_arg],
        &mut pt,
    )
    .expect("set map form");
    let pm: std::collections::HashMap<_, _> = map_pairs(&prior_map).into_iter().collect();
    assert_eq!(pm["size"], int(1000), "prior size was the seeded integer");
    assert_eq!(
        pm["kill"],
        atom_term("true"),
        "prior kill was the integer-form default"
    );

    // Now disable; the prior must reflect the map we just set (size 2000, kill false).
    let prior_after_map = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("max_heap_size"), int(0)],
        &mut pt,
    )
    .expect("disable");
    let am: std::collections::HashMap<_, _> = map_pairs(&prior_after_map).into_iter().collect();
    assert_eq!(am["size"], int(2000), "the map's size must round-trip");
    assert_eq!(
        am["kill"],
        atom_term("false"),
        "the map's kill=false must round-trip"
    );
    assert_eq!(am["error_logger"], atom_term("true"));
    assert_eq!(am["include_shared_binaries"], atom_term("false"));
}

// ---------------------------------------------------------------------------
// min_bin_vheap_size default + floor clamp (OTP 29.0.5 probe)
// ---------------------------------------------------------------------------

// OTP 29.0.5: the default `min_bin_vheap_size` for a fresh process is 46422
// (`BIN_VH_MIN_SIZE = erts_next_heap_size(VH_DEFAULT_SIZE, 0)` where
// `VH_DEFAULT_SIZE = 32768`, giving 46422 on 64-bit OTP 29).
//
// Verified differentially:
//   process_info(self(), min_bin_vheap_size) -> {min_bin_vheap_size, 46422}
//   process_flag(min_bin_vheap_size, 0) -> 46422   (default prior value)
//   process_flag(min_bin_vheap_size, 100) stores 46422 (below floor is clamped)
//
// OTP source: `bif.c::process_flag_2` `am_min_bin_vheap_size`:
//   if (i < BIN_VH_MIN_SIZE) { BIF_P->min_vheap_size = BIN_VH_MIN_SIZE; }
//   else { BIF_P->min_vheap_size = erts_next_heap_size(i, 0); }
// `erl_init.c`: BIN_VH_MIN_SIZE = erts_next_heap_size(VH_DEFAULT_SIZE=32768, 0) = 46422.

/// `process_flag(min_bin_vheap_size, N)` prior value is the current value (46422 default).
///
/// OTP 29.0.5 probe:
///   process_flag(min_bin_vheap_size, 0) -> 46422   (the default prior)
#[test]
fn process_flag_min_bin_vheap_size_returns_prior_starting_from_default() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    // First call: the prior value must be the OTP default (46422).
    let prior1 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("min_bin_vheap_size"), int(0)],
        &mut pt,
    )
    .expect("process_flag min_bin_vheap_size 0");

    assert_eq!(
        prior1,
        int(dreamvm_gc::BIN_VH_MIN_SIZE as i64),
        "prior min_bin_vheap_size when default must be BIN_VH_MIN_SIZE (46422); \
         OTP probe: process_flag(min_bin_vheap_size, 0) -> 46422"
    );
}

/// Setting `min_bin_vheap_size` below `BIN_VH_MIN_SIZE` clamps to the floor.
///
/// OTP 29.0.5 probe:
///   process_flag(min_bin_vheap_size, 100) -> prior (46422 here)
///   process_info(self(), min_bin_vheap_size) -> {min_bin_vheap_size, 46422}
///
/// OTP source: `bif.c` `am_min_bin_vheap_size`:
///   `if (i < BIN_VH_MIN_SIZE) BIF_P->min_vheap_size = BIN_VH_MIN_SIZE;`
#[test]
fn process_flag_min_bin_vheap_size_below_floor_clamps_to_bin_vh_min_size() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    // Set to a value far below BIN_VH_MIN_SIZE.
    call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("min_bin_vheap_size"), int(100)],
        &mut pt,
    )
    .expect("process_flag min_bin_vheap_size 100");

    // Readback must show the clamped value, not 100.
    let res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term, atom_term("min_bin_vheap_size")],
        &mut pt,
    )
    .expect("process_info min_bin_vheap_size after setting 100");

    match res.into_repr_owned() {
        dreamvm_term::ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(
                elems[1],
                int(dreamvm_gc::BIN_VH_MIN_SIZE as i64),
                "setting min_bin_vheap_size=100 must clamp to BIN_VH_MIN_SIZE (46422); \
                 OTP probe: process_flag(min_bin_vheap_size, 100) stores 46422"
            );
        }
        other => panic!("expected {{min_bin_vheap_size, N}}, got {other:?}"),
    }
}

/// The floor used by `process_flag/2` is the VM-local default, which
/// `system_flag/2` may lower as well as raise.
///
/// OTP 29.0.5 probe: after `system_flag(min_bin_vheap_size, 256)` stores the
/// heap-table ceiling 376, `process_flag(min_bin_vheap_size, 0)` also stores
/// 376 rather than the boot default 46422.
#[test]
fn process_flag_min_bin_vheap_size_uses_the_current_vm_floor() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    pt.spawn_defaults()
        .with_mut(|defaults| defaults.min_bin_vheap_size = 376);
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    let prior = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("min_bin_vheap_size"), int(0)],
        &mut pt,
    )
    .expect("process_flag min_bin_vheap_size uses the VM floor");
    assert_eq!(prior, int(376));

    let current = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term, atom_term("min_bin_vheap_size")],
        &mut pt,
    )
    .expect("process_info min_bin_vheap_size after the VM-floor clamp");
    match current.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => assert_eq!(elems[1], int(376)),
        other => panic!("expected {{min_bin_vheap_size, N}}, got {other:?}"),
    }
}

/// Setting `min_bin_vheap_size` above the floor rounds UP to the next heap-size
/// table entry (OTP's `erts_next_heap_size`), it does NOT store the raw value.
///
/// OTP 29.0.5 probe:
///   process_flag(min_bin_vheap_size, 50000)         (50000 > 46422 floor)
///   process_info(self(), min_bin_vheap_size) -> {min_bin_vheap_size, 75113}
///
/// 50000 falls between the `46422` and `75113` heap-size table entries, so OTP
/// rounds it up to `75113`. OTP source: `bif.c` `am_min_bin_vheap_size` ->
/// `erts_next_heap_size(i, 0)` (`erl_gc.c:310-337`).
#[test]
fn process_flag_min_bin_vheap_size_above_floor_rounds_up_to_next_heap_size() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    let before_gc_info = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term.clone(), atom_term("garbage_collection_info")],
        &mut pt,
    )
    .expect("process_info garbage_collection_info before flag");
    let before_gc_info = match before_gc_info.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => proplist_pairs(&elems[1])
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>(
        ),
        other => panic!("expected {{garbage_collection_info, List}}, got {other:?}"),
    };

    // 50000 is above the 46422 floor but is not itself a heap-size table entry.
    call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("min_bin_vheap_size"), int(50000)],
        &mut pt,
    )
    .expect("process_flag min_bin_vheap_size 50000");

    let res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term.clone(), atom_term("min_bin_vheap_size")],
        &mut pt,
    )
    .expect("process_info min_bin_vheap_size after setting 50000");

    match res.into_repr_owned() {
        dreamvm_term::ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(
                elems[1],
                int(75113),
                "setting min_bin_vheap_size=50000 must round UP to the next heap-size \
                 table entry 75113, not store 50000 raw; OTP probe: \
                 process_flag(min_bin_vheap_size, 50000) stores 75113"
            );
        }
        other => panic!("expected {{min_bin_vheap_size, N}}, got {other:?}"),
    }

    let after_gc_info = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term, atom_term("garbage_collection_info")],
        &mut pt,
    )
    .expect("process_info garbage_collection_info after flag");
    let after_gc_info = match after_gc_info.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => proplist_pairs(&elems[1])
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>(
        ),
        other => panic!("expected {{garbage_collection_info, List}}, got {other:?}"),
    };
    assert_eq!(
        after_gc_info["bin_vheap_block_size"], before_gc_info["bin_vheap_block_size"],
        "process_flag changes the floor, not the current young limit",
    );
    assert_eq!(
        after_gc_info["bin_old_vheap_block_size"], before_gc_info["bin_old_vheap_block_size"],
        "process_flag changes the floor, not the current old limit",
    );
}

// ---------------------------------------------------------------------------
// erlang:process_info(Pid, monitors) -- name-target monitor shape
// ---------------------------------------------------------------------------

// OTP 29.0.5 probe:
//   erlang:monitor(process, init),
//   erlang:process_info(self(), monitors)
//   -> {monitors, [{process, {init, nonode@nohost}}]}
//
// For a name-target monitor the inner term must be `{Name, Node}`, NOT a pid.
// The `ERTS_ML_FLG_NAME` flag in C BEAM drives this for both the DOWN message
// object and the `monitors` introspection list. DREAM must match.
//
// This test drives the full BIF path end-to-end:
//   1. Register a target process under a local name.
//   2. Call `erlang:monitor/2` from the watcher -- the typed outgoing monitor
//      record retains the registered-name object.
//   3. Call `erlang:process_info(Watcher, monitors)` -- introspection reads that
//      same record and emits `{process, {Name, Node}}`.
#[test]
fn process_info_monitors_named_returns_name_node_tuple() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();

    // Target process registered under a local name.
    let target = spawn_in(&mut pt);
    let name_idx = atom_idx("test_reg_proc");
    pt.register_name(name_idx, target.clone())
        .expect("register_name must succeed for a live local process");

    // Watcher calls monitor(process, test_reg_proc).
    let watcher = spawn_in(&mut pt);
    let watcher_term = Term::pid(watcher.clone());
    let ref_term = call_proc(
        &bt,
        "monitor",
        2,
        &watcher,
        &[atom_term("process"), atom_term("test_reg_proc")],
        &mut pt,
    )
    .expect("monitor/2 on a registered name must return a ref");
    assert!(
        matches!(ref_term.view(), ReprView::Ref(_)),
        "monitor/2 must return a ref, got {ref_term:?}"
    );

    // process_info(Watcher, monitors) must return {monitors, [{process, {test_reg_proc, Node}}]}.
    let res = call_proc(
        &bt,
        "process_info",
        2,
        &watcher,
        &[watcher_term, atom_term("monitors")],
        &mut pt,
    )
    .expect("process_info/2 monitors must not raise");

    // Outer shape: {monitors, List}
    let mon_list = match res.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(
                elems[0],
                atom_term("monitors"),
                "outer key must be monitors"
            );
            elems[1].clone()
        }
        other => panic!("expected {{monitors, List}}, got {other:?}"),
    };

    // List must have exactly one element.
    let (head, tail) = match mon_list.view() {
        ReprView::Cons(h, t) => (h.clone(), t.clone()),
        other => panic!("monitors list must be non-empty, got {other:?}"),
    };
    assert!(
        matches!(tail.view(), ReprView::Nil),
        "monitors list must have exactly one element"
    );

    // Element shape: {process, {test_reg_proc, Node}}.
    match head.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(
                elems[0],
                atom_term("process"),
                "monitor entry tag must be `process`"
            );
            // Inner must be {Name, Node}, not a pid.
            match elems[1].clone().into_repr_owned() {
                ReprOwned::Tuple(name_node) if name_node.len() == 2 => {
                    assert_eq!(
                        name_node[0],
                        atom_term("test_reg_proc"),
                        "inner first element must be the registered name atom; \
                         OTP returns {{Name, node()}} not a pid for name-target monitors"
                    );
                    // Node must be an atom (nonode@nohost in an isolated table).
                    assert!(
                        matches!(name_node[1].view(), ReprView::Atom(_)),
                        "inner second element must be the node atom, got {:?}",
                        name_node[1]
                    );
                }
                other => panic!(
                    "monitor inner must be {{Name, Node}} tuple, not a pid; got {other:?}; \
                     OTP 29.0.5 probe: process_info(self(), monitors) -> \
                     {{monitors,[{{process,{{init,nonode@nohost}}}}]}}"
                ),
            }
        }
        other => panic!("monitor list element must be {{process, Inner}}, got {other:?}"),
    }
}
