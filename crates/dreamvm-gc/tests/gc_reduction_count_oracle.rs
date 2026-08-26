//! GC reduction-count oracle -- K3 Gap A (reduction model).
//!
//! # Purpose
//!
//! OTP charges reductions for GC work so that a process performing
//! many large GC passes does not starve other processes on the scheduler.
//! DREAM charges this via [`GcStats::reduction_cost`], computed by the
//! gc crate's `gc_cost` helper and deducted at the scheduler's
//! slot-boundary GC site (dreamvm-sched `run_loop`). These tests pin the
//! OTP formula against the value `reduction_cost()` returns.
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
//! # K3 Gap A contract (landed)
//!
//! `GcStats::reduction_cost()` returns OTP's `gc_cost(total_kept, 0)` for a
//! completed collection. The scheduler charges it to `proc.reductions` at
//! the slot-boundary GC site (the DREAM analogue of OTP's `BUMP_REDS(p,
//! reds)` after `garbage_collect`). These tests verify the cost formula is
//! applied correctly.

#![cfg(not(feature = "term-heap-kernel-migration"))]
#![cfg_attr(feature = "unsafe-arena", allow(unsafe_code))]

use dreamvm_gc::{GcStats, ProcessHeap};
use dreamvm_term::Term;

fn two_word_terms(words: usize) -> Vec<Term> {
    assert_eq!(words % 2, 0, "fixture uses two-word one-element tuples");
    (0..words / 2)
        .map(|n| Term::tuple(vec![Term::from(n as i64)]))
        .collect()
}

fn minor_stats(live_words: usize) -> GcStats {
    let mut heap = ProcessHeap::new();

    #[cfg(not(feature = "unsafe-arena"))]
    {
        let roots = two_word_terms(live_words);
        for term in &roots {
            heap.alloc(term.clone());
        }
        heap.gc_minor(&roots, None)
    }

    #[cfg(feature = "unsafe-arena")]
    {
        // Construct after context-in: these are process-heap boxes. A value
        // built before the arena is installed is a literal/off-heap allocation
        // and correctly does not consume this process's generation budget.
        let arena = unsafe { heap.install_arena() };
        let mut roots = two_word_terms(live_words);
        let mut rootset = dreamvm_gc::Rootset::with_capacity(roots.len());
        rootset.extend(roots.iter_mut());
        let stats = heap.gc_minor_roots(&mut rootset, None);
        drop(arena);
        stats
    }
}

fn major_stats(live_words: usize) -> GcStats {
    let mut heap = ProcessHeap::new();

    #[cfg(not(feature = "unsafe-arena"))]
    {
        let roots = two_word_terms(live_words);
        for term in &roots {
            heap.alloc(term.clone());
        }
        heap.gc_major(&roots, None)
    }

    #[cfg(feature = "unsafe-arena")]
    {
        let arena = unsafe { heap.install_arena() };
        let mut roots = two_word_terms(live_words);
        let mut rootset = dreamvm_gc::Rootset::with_capacity(roots.len());
        rootset.extend(roots.iter_mut());
        let stats = heap.gc_major_roots(&mut rootset, None);
        drop(arena);
        stats
    }
}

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
/// K3 Gap A: `GcStats::reduction_cost()` returns this charge.
#[test]
fn minor_gc_empty_heap_charges_one_reduction() {
    let mut heap = ProcessHeap::new();
    // No allocations -- empty heap, empty root set.
    let stats = heap.gc_minor(&[], None);

    // stats.reduction_cost() must equal otp_gc_cost(0, 0) = 1.
    let expected = otp_gc_cost(0, 0);
    assert_eq!(expected, 1, "formula sanity: min cost is 1");
    assert_eq!(stats.reduction_cost(), expected);
}

/// A minor GC that keeps 10 live words charges `max(1, 10/10) = 1` reduction.
///
/// OTP formula for minor GC with 10 live words and no resize:
///   `max(1, 10/10 + 0/100) = max(1, 1) = 1`.
///
/// K3 Gap A: pinned against `GcStats::reduction_cost()`.
#[test]
fn minor_gc_ten_live_words_charges_one_reduction() {
    let stats = minor_stats(10);
    assert_eq!(stats.total_kept(), 10);

    // 10 live words / 10 = 1, no resize -> cost = max(1, 1) = 1.
    let expected = otp_gc_cost(10, 0);
    assert_eq!(expected, 1, "formula sanity");
    assert_eq!(stats.reduction_cost(), expected);
}

/// A minor GC that keeps 100 live words charges `max(1, 100/10) = 10` reductions.
///
/// OTP formula: `max(1, 100/10 + 0/100) = 10`.
///
/// K3 Gap A: pinned against `GcStats::reduction_cost()`.
#[test]
fn minor_gc_hundred_live_words_charges_ten_reductions() {
    let stats = minor_stats(100);
    assert_eq!(stats.total_kept(), 100);

    // 100 live words / 10 = 10, no resize -> cost = 10.
    let expected = otp_gc_cost(100, 0);
    assert_eq!(expected, 10, "formula sanity");
    assert_eq!(stats.reduction_cost(), expected);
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
/// K3 Gap A: pinned against `GcStats::reduction_cost()`.
#[test]
fn major_gc_empty_heap_charges_one_reduction() {
    let mut heap = ProcessHeap::new();
    let stats = heap.gc_major(&[], None);

    // size_after = 0 live terms; gc_cost(0, 0) = 1.
    let expected = otp_gc_cost(0, 0);
    assert_eq!(expected, 1, "formula sanity");
    assert_eq!(stats.reduction_cost(), expected);
}

/// A major GC that keeps 50 live words charges `max(1, 50/10 + 50/100) = 5`.
///
/// OTP: `gc_cost(size_after=50, size_after=50)` when adjusted:
///   `50/10 + 50/100 = 5 + 0 = 5`.
///
/// K3 Gap A: pinned against `GcStats::reduction_cost()`.
#[test]
fn major_gc_fifty_live_words_charges_five_reductions() {
    let stats = major_stats(50);
    assert_eq!(stats.total_kept(), 50);

    // gc_cost(50, 50) = 50/10 + 50/100 = 5 + 0 = 5.
    let expected = otp_gc_cost(50, 50);
    assert_eq!(expected, 5, "formula sanity");
    assert_eq!(stats.reduction_cost(), expected);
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

// ---------------------------------------------------------------------------
// K3 Gap A: GcStats::reduction_cost is proportional to live heap
// ---------------------------------------------------------------------------

/// `GcStats::reduction_cost()` grows with the live data the collection kept,
/// matching OTP's `gc_cost(size_after, 0)` proportionality
/// (`erl_gc.c:1539` / `:1928`).
///
/// This is the K3 Gap A acceptance test at the collector level: a collection
/// that keeps more live words charges strictly more reductions (in the
/// proportional region, above the floor of 1), so a GC-heavy process is paced
/// against an allocation-light one. The exact charge for each size is pinned
/// by the per-size tests above; this one pins the *monotone-in-live-data*
/// shape end to end through the real collector, not just the formula helper.
#[test]
fn reduction_cost_is_proportional_to_live_heap() {
    // Sizes chosen above the floor (>= 10 kept => cost >= 1, and each +100
    // kept adds +10 to the charge) so the proportional region is exercised.
    let sizes = [10usize, 100, 250, 500];
    let mut prev_cost = 0usize;
    let mut prev_size = 0usize;
    for &n in &sizes {
        let stats = minor_stats(n);
        assert_eq!(stats.total_kept(), n, "all {n} words are live and kept");

        let cost = stats.reduction_cost();
        assert_eq!(
            cost,
            otp_gc_cost(n, 0),
            "reduction_cost() must equal OTP gc_cost({n}, 0)"
        );
        assert!(
            cost > prev_cost,
            "reduction_cost must increase with live heap: kept {n} charged {cost}, \
             kept {prev_size} charged {prev_cost}"
        );
        prev_cost = cost;
        prev_size = n;
    }
}
