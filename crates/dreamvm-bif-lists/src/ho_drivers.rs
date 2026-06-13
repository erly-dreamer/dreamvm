//! Resumable drivers for the comparator-merge HO BIFs (`lists:sort/2`,
//! `lists:usort/2`, `lists:merge/3`, `lists:umerge/3`, and -- via the lists
//! sort -- `maps:iterator/2` fun-order).
//!
//! The plain-data state structs live in `dreamvm-error`
//! (`MergeSortState`, `DedupState`, `DedupSub`) so the `ApplyFunContinuation`
//! can name them without a layer cycle. The driver *logic* (the gnarly
//! bottom-up index arithmetic) lives here as free functions over
//! `&mut MergeSortState` -- one tested home for the index math.
//!
//! `MergeSortState` is defined in another crate, so Rust's orphan rule
//! forbids inherent impls here; free functions are the idiomatic equivalent.
//!
//! The bottom-up merge-sort driver replicates `higher_order::merge_sort_by_fun`
//! exactly -- same run-pair order, same "take left on `=<`" stability -- so the
//! resumable path produces a byte-identical ordering to the synchronous
//! fallback.

#![forbid(unsafe_code)]

use dreamvm_error::MergeSortState;
use dreamvm_term::Term;

/// One step of the resumable bottom-up merge sort.
#[derive(Debug)]
pub(crate) enum SortStep {
    /// The driver needs `Fun(a, b)` evaluated; feed the boolean back to
    /// [`sort_step`] to advance.
    NeedCompare(Term, Term),
    /// The sort is complete; the sorted Vec is ready.
    Done(Vec<Term>),
}

/// Construct the initial sort state for `elems` and prime the first comparator
/// pair. For `n <= 1` the input is already sorted, so this returns
/// `SortStep::Done` immediately (the caller never calls [`sort_step`]).
pub(crate) fn sort_start(elems: Vec<Term>) -> (MergeSortState, SortStep) {
    let n = elems.len();
    if n <= 1 {
        return (empty_done_state(n), SortStep::Done(elems));
    }
    let buf = elems.clone();
    let mut state = MergeSortState {
        src: elems,
        buf,
        n,
        width: 1,
        i: 0,
        left: 0,
        mid: 0,
        right: 0,
        ai: 0,
        bi: 0,
        di: 0,
    };
    open_run_pair(&mut state);
    let step = advance_to_compare(&mut state);
    (state, step)
}

/// Apply the comparator result for the in-flight pair, then advance to the next
/// comparator pair or finish.
///
/// `take_left == true` means `Fun(src[ai], src[bi])` returned `true`
/// (left `=<` right) so the left element is taken first, preserving stability.
pub(crate) fn sort_step(state: &mut MergeSortState, take_left: bool) -> SortStep {
    debug_assert!(state.ai < state.mid && state.bi < state.right);
    if take_left {
        state.buf[state.di] = state.src[state.ai].clone();
        state.ai += 1;
    } else {
        state.buf[state.di] = state.src[state.bi].clone();
        state.bi += 1;
    }
    state.di += 1;
    advance_to_compare(state)
}

/// A finished state placeholder (used for the `n <= 1` short-circuit).
fn empty_done_state(n: usize) -> MergeSortState {
    MergeSortState {
        src: Vec::new(),
        buf: Vec::new(),
        n,
        width: usize::MAX,
        i: 0,
        left: 0,
        mid: 0,
        right: 0,
        ai: 0,
        bi: 0,
        di: 0,
    }
}

/// Open the run-pair at the current `i`: set `left/mid/right` and reset the
/// inner merge cursors.
fn open_run_pair(state: &mut MergeSortState) {
    state.left = state.i;
    state.mid = (state.i + state.width).min(state.n);
    state.right = (state.i + 2 * state.width).min(state.n);
    state.ai = state.left;
    state.bi = state.mid;
    state.di = state.left;
}

/// Find the next comparator pair, draining exhausted runs and advancing
/// `i`/`width` as needed. Returns `Done` when `width >= n`.
fn advance_to_compare(state: &mut MergeSortState) -> SortStep {
    loop {
        // Inner merge of the active run-pair: emit a compare if both runs
        // still have elements.
        if state.ai < state.mid && state.bi < state.right {
            let a = state.src[state.ai].clone();
            let b = state.src[state.bi].clone();
            return SortStep::NeedCompare(a, b);
        }
        // One side exhausted: drain the rest of this run-pair into buf.
        while state.ai < state.mid {
            state.buf[state.di] = state.src[state.ai].clone();
            state.ai += 1;
            state.di += 1;
        }
        while state.bi < state.right {
            state.buf[state.di] = state.src[state.bi].clone();
            state.bi += 1;
            state.di += 1;
        }
        // Advance to the next run-pair in this pass.
        state.i += 2 * state.width;
        if state.i < state.n {
            open_run_pair(state);
            continue;
        }
        // Pass complete: swap src/buf, double width.
        std::mem::swap(&mut state.src, &mut state.buf);
        state.width *= 2;
        state.i = 0;
        if state.width >= state.n {
            // Fully sorted; result is in src.
            return SortStep::Done(std::mem::take(&mut state.src));
        }
        open_run_pair(state);
    }
}

// ---------------------------------------------------------------------------
// Tests: the resumable sort produces the same order as a reference sort.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::ReprView;

    /// Drive the resumable sort with a `=<` ascending comparator over i64s and
    /// return the sorted Vec.
    fn drive_sort(input: Vec<i64>, ascending: bool) -> Vec<i64> {
        let elems: Vec<Term> = input.into_iter().map(Term::int).collect();
        let (mut state, mut step) = sort_start(elems);
        loop {
            match step {
                SortStep::Done(v) => {
                    return v
                        .iter()
                        .map(|t| match t.view() {
                            ReprView::Int(n) => n,
                            other => panic!("expected Int, got {other:?}"),
                        })
                        .collect();
                }
                SortStep::NeedCompare(a, b) => {
                    let (ai, bi) = match (a.view(), b.view()) {
                        (ReprView::Int(x), ReprView::Int(y)) => (x, y),
                        _ => panic!("non-int compare"),
                    };
                    let take_left = if ascending { ai <= bi } else { ai >= bi };
                    step = sort_step(&mut state, take_left);
                }
            }
        }
    }

    #[test]
    fn resumable_sort_ascending_matches_reference() {
        let input = vec![5, 3, 8, 1, 9, 2, 7, 4, 6, 0];
        let mut expected = input.clone();
        expected.sort();
        assert_eq!(drive_sort(input, true), expected);
    }

    #[test]
    fn resumable_sort_descending() {
        let input = vec![3, 1, 4, 1, 5, 9, 2, 6];
        let mut expected = input.clone();
        expected.sort_by(|a, b| b.cmp(a));
        assert_eq!(drive_sort(input, false), expected);
    }

    #[test]
    fn resumable_sort_empty_and_singleton() {
        assert_eq!(drive_sort(vec![], true), Vec::<i64>::new());
        assert_eq!(drive_sort(vec![42], true), vec![42]);
    }

    #[test]
    fn resumable_sort_stable_takes_left_on_equal() {
        // Ties: the comparator returns true (left =< right) for equal keys, so
        // the bottom-up sort must keep input order among equals. We sort pairs
        // by their first element but observe the second (the original index).
        // Drive with a comparator that compares only the first element.
        let input: Vec<(i64, i64)> = vec![(2, 0), (1, 1), (2, 2), (1, 3), (2, 4)];
        let elems: Vec<Term> = input
            .iter()
            .map(|(k, v)| Term::tuple(vec![Term::int(*k), Term::int(*v)]))
            .collect();
        let (mut state, mut step) = sort_start(elems);
        let result = loop {
            match step {
                SortStep::Done(v) => break v,
                SortStep::NeedCompare(a, b) => {
                    let key = |t: &Term| match t.view() {
                        ReprView::Tuple(p) => match p[0].view() {
                            ReprView::Int(n) => n,
                            _ => unreachable!(),
                        },
                        _ => unreachable!(),
                    };
                    let take_left = key(&a) <= key(&b);
                    step = sort_step(&mut state, take_left);
                }
            }
        };
        let got: Vec<(i64, i64)> = result
            .iter()
            .map(|t| match t.view() {
                ReprView::Tuple(p) => match (p[0].view(), p[1].view()) {
                    (ReprView::Int(k), ReprView::Int(v)) => (k, v),
                    _ => unreachable!(),
                },
                _ => unreachable!(),
            })
            .collect();
        // Stable: among key==1, original indices 1,3 preserved; among key==2,
        // indices 0,2,4 preserved.
        assert_eq!(got, vec![(1, 1), (1, 3), (2, 0), (2, 2), (2, 4)]);
    }
}
