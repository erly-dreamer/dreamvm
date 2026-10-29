#![cfg(feature = "beam")]

//! Differential oracle: `erlang:statistics` run-queue key family.
//!
//! # Purpose
//!
//! Pins the OTP 29.0.5 observable SHAPES and INVARIANTS for the run-queue
//! statistics surface, driven through the full VM stack via the
//! `run_queue_probe` fixture:
//!
//!   - `statistics(run_queue)` -- scalar non-negative integer, NOT equal to
//!     the total process count.
//!   - `statistics(run_queue_lengths)` -- non-empty list of non-negative integers.
//!   - `statistics(run_queue_lengths_all)` -- non-empty list, length >=
//!     `run_queue_lengths` (dirty-cpu + dirty-io queues included).
//!   - `statistics(total_run_queue_lengths)` -- equals `run_queue` (invariant).
//!   - `statistics(total_run_queue_lengths_all)` -- >= `total_run_queue_lengths`.
//!
//! # Regression context
//!
//! DREAM's prior implementation returned `process_table.len()` for `run_queue`
//! -- the total number of processes in the process table, not the number of
//! processes waiting in the scheduler run queue. With 32 processes loaded at
//! startup, this returned 32 instead of 0 or 1, causing `recon:node_stats` to
//! print `{run_queue, 32}` and `run_queue_lengths` to display as the character
//! string `" "` (charlist `[32]` = ASCII space). The correct BEAM semantics:
//! `run_queue` is the number of processes WAITING to be scheduled (not running),
//! which is 0 or 1 for a single-process idle DREAM node.
//!
//! # OTP authority
//!
//!   `erts/emulator/beam/bif.c::statistics_1` (`am_run_queue` arm) ->
//!   `erts_runqs_to_read_count()` which walks the run queues.
//!   `erts/preloaded/src/erlang.erl::statistics/1` spec lines 9390-9425.
//!
//! OTP 29.0.5 on a 32-scheduler host with a single escript process:
//!   `run_queue = 1` (the process itself was just scheduled)
//!   `run_queue_lengths = [0,1,0,...,0]` (32 normal queues)
//!   `run_queue_lengths_all = [0,1,0,...,0,0,0]` (34 total including dirty)
//!   `total_run_queue_lengths = 1`
//!   `total_run_queue_lengths_all = 1`
//!
//! DREAM (single-scheduler):
//!   `run_queue = 0` (the current process is RUNNING, not in the queue)
//!   `run_queue_lengths = [0]` (one queue, empty)
//!   `run_queue_lengths_all = [0]`
//!   `total_run_queue_lengths = 0`
//!   `total_run_queue_lengths_all = 0`
//!
//! # ADR 0008
//!
//! Real `.beam` fixture (`run_queue_probe`) compiled against the mise-pinned
//! OTP 29.0.5. The oracle asserts the SHAPES and INVARIANTS that both OTP
//! and DREAM must satisfy -- exact queue lengths are not asserted (timing
//! dependent), but the invariants RQ == TRQL and RQ == sum(RQL) are exact.

use dreamvm_test_harness::Harness;
use erly_etf::Term;

fn run_probe() -> Term {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut harness = Harness::new();
    for name in ["otp/erlang", "otp/lists"] {
        harness
            .load_fixture(name)
            .expect("load actual OTP provider");
    }
    harness
        .load_fixture("run_queue_probe")
        .expect("run_queue_probe fixture must load cleanly");
    dreamvm_etf::owned_to_etf(
        harness
            .run_scheduled_etf("run_queue_probe", "shapes", &[])
            .expect_ok(),
    )
    .expect("project run queue result")
}

/// Extract a bool from a `{Key, Bool}` 2-tuple inside a proplist.
fn find_bool(proplist: &Term, key: &str) -> bool {
    let Term::List { elements, tail } = proplist else {
        panic!("malformed proplist: {proplist:?}");
    };
    assert!(matches!(tail.as_ref(), Term::Nil), "improper proplist");
    for item in elements {
        if let Term::Tuple(pair) = item
            && pair.len() == 2
            && let Term::Atom(atom) = &pair[0]
            && atom.as_str() == key
        {
            return matches!(&pair[1], Term::Atom(atom) if atom.as_str() == "true");
        }
    }
    panic!("key {key} not found in proplist");
}

/// `statistics(run_queue)` returns a non-negative integer that is strictly
/// less than the total process count (not a total-process-count proxy) and
/// satisfies the mathematical invariants for the run-queue family.
///
/// Regression: DREAM returned `process_table.len()` (total processes) instead
/// of the run-queue length (processes WAITING to be scheduled). With 32
/// startup processes, this produced `{run_queue, 32}` instead of `{run_queue, 0}`,
/// and `run_queue_lengths` displayed as the charlist `" "` (ASCII 32 = space).
///
/// OTP 29.0.5 oracle: all 14 `run_queue_probe:shapes()` entries return `true`.
#[test]
fn statistics_run_queue_not_process_count_proxy() {
    let proplist = run_probe();

    // All 14 invariant assertions must be true.
    let keys = [
        "rq_is_integer",
        "rq_non_negative",
        "rq_lt_proc_count", // <- the core regression guard
        "rq_eq_trql",
        "rq_eq_sum_rql",
        "rql_is_list",
        "rql_nonempty",
        "rql_all_non_neg",
        "rqla_is_list",
        "rqla_nonempty",
        "rqla_all_non_neg",
        "rqla_ge_rql_len",
        "trqla_ge_trql",
        "trqla_eq_sum_rqla",
    ];

    let mut failed = Vec::new();
    for key in &keys {
        let v = find_bool(&proplist, key);
        if !v {
            failed.push(*key);
        }
    }

    assert!(
        failed.is_empty(),
        "run_queue_probe invariants failed: {failed:?}\n\
         proplist: {proplist:?}\n\
         Most likely cause: statistics(run_queue) / run_queue_lengths is returning\n\
         the total process count instead of the scheduler run queue length.\n\
         OTP 29.0.5 oracle: all entries are `true`."
    );
}
