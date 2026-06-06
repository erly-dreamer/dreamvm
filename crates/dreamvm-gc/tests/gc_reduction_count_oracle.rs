//! GC reduction-count oracle scaffold -- blocked on K3 (reduction model).
//!
//! # Purpose
//!
//! OTP charges reductions for GC work so that a process performing
//! many large GC passes does not starve other processes on the scheduler.
//! DREAM does not yet implement reduction charging for GC (K3 cluster item).
//! These tests pin the OTP formula and the expected DREAM behaviour so that
//! when K3 lands the oracle is ready to verify correctness.
//!
//! # OTP reduction accounting (ADR 0008 reference)
//!
//! OTP source: `erts/emulator/beam/erl_gc.c:219-234` (`gc_cost` function):
//!
//! ```c
//! static ERTS_INLINE int
//! gc_cost(Uint gc_moved_live_words, Uint resize_moved_words)
//! {
//!     Sint reds;
//!     reds = gc_moved_live_words/10;
//!     reds += resize_moved_words/100;
//!     if (reds < 1) return 1;
//!     if (reds > INT_MAX) return INT_MAX;
//!     return (int) reds;
//! }
//! ```
//!
//! The scheduler deducts the returned value from the process's reduction
//! budget via `scheduler_gc_proc` (`erl_process.c:9559-9575`).
//!
//! For a minor GC that promotes `L` live words and grows the young limit
//! by `R` resize words:
//!   `reductions = max(1, L/10 + R/100)`
//!
//! For a major (full-sweep) GC that copies `L` live words:
//!   `reductions = max(1, L/10 + L/100)` (resize_moved = final_size per
//!   `erl_gc.c:1539`: `gc_cost(size_after, size_after)` when adjusted).
//!
//! # K3 implementation contract
//!
//! When K3 lands, `ProcessHeap::gc_minor` and `ProcessHeap::gc_major` must
//! return a reduction cost alongside `GcStats`. The scheduler deducts this
//! from the process reduction budget (equivalent to OTP's `fcalls` decrease).
//! These tests verify the cost formula is applied correctly.
//!
//! Tests are `#[ignore]` until K3 lands. Do not remove the ignore; activate
//! them by implementing the `reduction_cost` helper in `GcStats` and wiring
//! the charge in the scheduler.

use dreamvm_gc::ProcessHeap;
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Formula helper (mirrors OTP gc_cost)
// ---------------------------------------------------------------------------

/// OTP `gc_cost` formula (`erl_gc.c:219-234`).
///
/// `live_words` : number of words promoted / moved during the collection.
/// `resize_words`: number of words moved by a heap resize (0 if no resize).
///
/// Returns the reduction cost to charge the process, minimum 1.
fn otp_gc_cost(live_words: usize, resize_words: usize) -> usize {
    let reds = live_words / 10 + resize_words / 100;
    reds.max(1)
}

// ---------------------------------------------------------------------------
// Minor GC: reduction cost formula
// ---------------------------------------------------------------------------

/// An empty minor GC (no live terms) must charge at least 1 reduction.
///
/// OTP formula: `max(1, 0/10 + 0/100) = 1`.
///
/// BLOCKED: K3 -- `ProcessHeap::gc_minor` does not yet return a reduction cost.
/// When K3 lands, `GcStats` will carry a `reduction_cost: usize` field and
/// this assertion becomes the first K3 acceptance criterion.
#[test]
#[ignore = "blocked on K3: GC reduction charging not yet implemented"]
fn minor_gc_empty_heap_charges_one_reduction() {
    let mut heap = ProcessHeap::new();
    // No allocations -- empty heap, empty root set.
    let stats = heap.gc_minor(&[], None);

    // When K3 lands: stats.reduction_cost must equal otp_gc_cost(0, 0) = 1.
    // Replace this assert once GcStats carries reduction_cost.
    let expected = otp_gc_cost(0, 0);
    assert_eq!(expected, 1, "formula sanity: min cost is 1");
    // TODO(K3): assert_eq!(stats.reduction_cost, expected);
    let _ = stats; // suppress unused until K3.
}

/// A minor GC that keeps 10 live terms charges `max(1, 10/10) = 1` reduction.
///
/// OTP formula for minor GC with 10 live words and no resize:
///   `max(1, 10/10 + 0/100) = max(1, 1) = 1`.
///
/// BLOCKED: K3.
#[test]
#[ignore = "blocked on K3: GC reduction charging not yet implemented"]
fn minor_gc_ten_live_terms_charges_one_reduction() {
    let mut heap = ProcessHeap::new();
    let roots: Vec<Term> = (0..10).map(Term::from).collect();
    for t in &roots {
        heap.alloc(t.clone());
    }
    let stats = heap.gc_minor(&roots, None);
    assert_eq!(stats.young_kept, 10);

    // 10 live words / 10 = 1, no resize -> cost = max(1, 1) = 1.
    let expected = otp_gc_cost(10, 0);
    assert_eq!(expected, 1, "formula sanity");
    // TODO(K3): assert_eq!(stats.reduction_cost, expected);
    let _ = stats;
}

/// A minor GC that keeps 100 live terms charges `max(1, 100/10) = 10` reductions.
///
/// OTP formula: `max(1, 100/10 + 0/100) = 10`.
///
/// BLOCKED: K3.
#[test]
#[ignore = "blocked on K3: GC reduction charging not yet implemented"]
fn minor_gc_hundred_live_terms_charges_ten_reductions() {
    let mut heap = ProcessHeap::new();
    let roots: Vec<Term> = (0..100).map(Term::from).collect();
    for t in &roots {
        heap.alloc(t.clone());
    }
    let stats = heap.gc_minor(&roots, None);
    assert_eq!(stats.young_kept, 100);

    // 100 live words / 10 = 10, no resize -> cost = 10.
    let expected = otp_gc_cost(100, 0);
    assert_eq!(expected, 10, "formula sanity");
    // TODO(K3): assert_eq!(stats.reduction_cost, expected);
    let _ = stats;
}

// ---------------------------------------------------------------------------
// Major GC: reduction cost formula
// ---------------------------------------------------------------------------

/// A major GC on an empty heap charges at least 1 reduction (min floor).
///
/// OTP: `gc_cost(size_after=0, size_after=0) = max(1, 0) = 1`.
/// Source: `erl_gc.c:1539`: full-sweep calls `gc_cost(size_after, size_after)`
/// when the heap was resized (adjusted=true).
///
/// BLOCKED: K3.
#[test]
#[ignore = "blocked on K3: GC reduction charging not yet implemented"]
fn major_gc_empty_heap_charges_one_reduction() {
    let mut heap = ProcessHeap::new();
    let stats = heap.gc_major(&[], None);

    // size_after = 0 live terms; gc_cost(0, 0) = 1.
    let expected = otp_gc_cost(0, 0);
    assert_eq!(expected, 1, "formula sanity");
    // TODO(K3): assert_eq!(stats.reduction_cost, expected);
    let _ = stats;
}

/// A major GC that keeps 50 live terms charges `max(1, 50/10 + 50/100) = 5`.
///
/// OTP: `gc_cost(size_after=50, size_after=50)` when adjusted:
///   `50/10 + 50/100 = 5 + 0 = 5`.
///
/// BLOCKED: K3.
#[test]
#[ignore = "blocked on K3: GC reduction charging not yet implemented"]
fn major_gc_fifty_live_terms_charges_five_reductions() {
    let mut heap = ProcessHeap::new();
    let roots: Vec<Term> = (0..50).map(Term::from).collect();
    for t in &roots {
        heap.alloc(t.clone());
    }
    let stats = heap.gc_major(&roots, None);
    assert_eq!(stats.young_kept + stats.old_kept, 50);

    // gc_cost(50, 50) = 50/10 + 50/100 = 5 + 0 = 5.
    let expected = otp_gc_cost(50, 50);
    assert_eq!(expected, 5, "formula sanity");
    // TODO(K3): assert_eq!(stats.reduction_cost, expected);
    let _ = stats;
}

// ---------------------------------------------------------------------------
// Formula property: cost is monotone in live word count
// ---------------------------------------------------------------------------

/// The OTP `gc_cost` formula is monotonically non-decreasing in `live_words`.
///
/// This property test verifies the formula itself -- it is not blocked on K3.
/// It documents the expected shape of the reduction curve and will stay green
/// even before K3 lands.
#[test]
fn gc_cost_formula_is_monotone_in_live_words() {
    let sizes = [0usize, 1, 5, 9, 10, 11, 50, 99, 100, 101, 500, 1000];
    let mut prev = 0usize;
    for &n in &sizes {
        let cost = otp_gc_cost(n, 0);
        assert!(
            cost >= prev,
            "gc_cost({n}, 0)={cost} must be >= gc_cost({prev_n}, 0)={prev}",
            prev_n = if n == 0 {
                0
            } else {
                sizes[sizes.iter().position(|&x| x == n).unwrap() - 1]
            }
        );
        prev = cost;
    }
}

/// The minimum cost floor is 1, even for zero live words.
#[test]
fn gc_cost_formula_minimum_is_one() {
    assert_eq!(otp_gc_cost(0, 0), 1);
    assert_eq!(otp_gc_cost(0, 99), 1); // 0/10 + 99/100 = 0, floor -> 1
    assert_eq!(otp_gc_cost(9, 0), 1); // 9/10 = 0, floor -> 1
}

/// Cost grows by 1 for every 10 additional live words.
#[test]
fn gc_cost_formula_live_word_divisor_is_ten() {
    // Boundary at each multiple of 10.
    for multiple in 1usize..=20 {
        let words = multiple * 10;
        let cost = otp_gc_cost(words, 0);
        assert_eq!(cost, multiple, "gc_cost({words}, 0) should be {multiple}");
    }
}
