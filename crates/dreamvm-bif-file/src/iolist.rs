//! iolist flattening for the write-side BIFs.
//!
//! OTP's `iolist()` type: a possibly-nested list whose leaf elements are
//! byte-range integers (0-255) or binaries, optionally terminated by a
//! binary (improper list tail). Reference: `erlang:iolist_to_binary/1`.

use dreamvm_term::{ReprView, Term};

/// Maximum byte-vector length Rust can address without pointer arithmetic
/// overflowing. Allocation failure below this bound is still handled through
/// `try_reserve`.
const MAX_OUTPUT_BYTES: usize = isize::MAX as usize;

#[derive(Clone, Copy)]
enum Position {
    ListHead,
    RootOrTail,
}

#[derive(Clone, Copy)]
struct WorkItem<'a> {
    term: &'a Term,
    position: Position,
}

/// Maximum explicit traversal stack length supported by `Vec<WorkItem>`.
const MAX_WORK_ITEMS: usize = (isize::MAX as usize) / std::mem::size_of::<WorkItem<'static>>();

/// Flatten an iolist `Term` into a `Vec<u8>`.
///
/// Returns `None` for integers outside 0-255 or structurally invalid terms
/// (non-list, non-binary, non-integer leaves), or when the output/work stack
/// exceeds Rust's addressable vector bound or cannot be allocated.
pub(crate) fn flatten_iolist(term: &Term) -> Option<Vec<u8>> {
    flatten_iolist_with_limits(term, MAX_OUTPUT_BYTES, MAX_WORK_ITEMS)
}

/// Iteratively flatten `term`, with explicit limits split out for regression
/// tests of the allocation boundary.
fn flatten_iolist_with_limits(
    term: &Term,
    max_output_bytes: usize,
    max_work_items: usize,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut work = Vec::new();
    reserve_within(&mut work, 1, max_work_items)?;
    work.push(WorkItem {
        term,
        position: Position::RootOrTail,
    });

    // Push tail before head so LIFO traversal preserves the original byte
    // order without using the native call stack. Keep each node's grammatical
    // position: OTP accepts byte integers only as list heads, never as the
    // root iodata value or an improper list tail.
    while let Some(item) = work.pop() {
        match item.term.view() {
            ReprView::Binary(bytes) => {
                reserve_within(&mut out, bytes.len(), max_output_bytes)?;
                out.extend_from_slice(bytes);
            }
            ReprView::Nil => {}
            ReprView::Int(n)
                if matches!(item.position, Position::ListHead) && (0..=255).contains(&n) =>
            {
                reserve_within(&mut out, 1, max_output_bytes)?;
                out.push(n as u8);
            }
            ReprView::Cons(cell_h, cell_t) => {
                reserve_within(&mut work, 2, max_work_items)?;
                work.push(WorkItem {
                    term: cell_t,
                    position: Position::RootOrTail,
                });
                work.push(WorkItem {
                    term: cell_h,
                    position: Position::ListHead,
                });
            }
            // BigInts, partial bitstrings, and every other leaf remain
            // invalid even if their numeric or storage payload looks byte-like.
            _ => return None,
        }
    }

    Some(out)
}

/// Reserve `additional` elements without crossing `limit` or aborting on an
/// allocation/capacity failure.
fn reserve_within<T>(items: &mut Vec<T>, additional: usize, limit: usize) -> Option<()> {
    let required = items.len().checked_add(additional)?;
    if required > limit {
        return None;
    }
    items.try_reserve(additional).ok()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use num_bigint::BigInt;

    use super::*;

    #[test]
    fn deep_heads_and_long_tails_use_the_explicit_work_stack() {
        let mut value = Term::binary(vec![b'z']);
        for _ in 0..20_000 {
            value = Term::cons(value, Term::nil());
        }
        assert_eq!(flatten_iolist(&value), Some(vec![b'z']));

        let mut flat = Term::nil();
        for _ in 0..20_000 {
            flat = Term::cons(Term::int(1), flat);
        }
        assert_eq!(flatten_iolist(&flat), Some(vec![1; 20_000]));
    }

    #[test]
    fn byte_binary_and_improper_binary_tail_shapes_are_preserved() {
        let value = Term::cons(
            Term::int(255),
            Term::cons(Term::binary(vec![1, 2]), Term::binary(vec![3, 4])),
        );
        assert_eq!(flatten_iolist(&value), Some(vec![255, 1, 2, 3, 4]));

        // DREAM canonicalizes an i64-range BigInt constructor to `Int`, just
        // as OTP normalizes small bignum results. It is accepted in a list head.
        let canonical_small_bigint = Term::cons(Term::bigint(BigInt::from(42)), Term::nil());
        assert_eq!(flatten_iolist(&canonical_small_bigint), Some(vec![42]));
    }

    #[test]
    fn root_and_improper_tail_integers_are_rejected() {
        assert_eq!(flatten_iolist(&Term::int(42)), None);
        assert_eq!(
            flatten_iolist(&Term::cons(Term::int(1), Term::int(2))),
            None
        );

        let nested = Term::cons(Term::cons(Term::int(1), Term::int(2)), Term::nil());
        assert_eq!(flatten_iolist(&nested), None);
    }

    #[test]
    fn invalid_head_integer_bigint_and_partial_bitstring_leaves_stay_rejected() {
        assert_eq!(
            flatten_iolist(&Term::cons(Term::int(256), Term::nil())),
            None
        );
        assert_eq!(
            flatten_iolist(&Term::cons(
                Term::bigint(BigInt::from(i64::MAX) + 1),
                Term::nil(),
            )),
            None
        );

        let partial = Term::bitstring(Arc::from([0b1010_0000].as_slice()), 0, 3);
        assert_eq!(flatten_iolist(&Term::cons(partial, Term::nil())), None);
    }

    #[test]
    fn output_and_work_limits_fail_without_panicking() {
        let bytes = Term::binary(vec![1, 2]);
        assert_eq!(flatten_iolist_with_limits(&bytes, 1, 1), None);

        let nested = Term::cons(Term::int(1), Term::nil());
        assert_eq!(flatten_iolist_with_limits(&nested, 1, 1), None);
    }
}
