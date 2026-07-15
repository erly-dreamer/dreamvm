//! Shared `iolist_to_binary/1`-equivalent flattening.
//!
//! Used by `encode`'s `{json, IoData}` pre-encoded splice. Decode has its own
//! resumable traversal because flattening a large iolist must yield.

use dreamvm_term::{ReprView, Term};

/// Flatten an iodata term (binary / byte 0..255 / nested list) into `out`.
///
/// Returns `Err(())` if any element is not iodata (mirroring the `badarg` an
/// `iolist_to_binary/1` on a malformed iolist would raise; callers translate
/// that into the appropriate jiffy error).
pub(crate) fn flatten(term: &Term, out: &mut Vec<u8>) -> Result<(), ()> {
    match term.view() {
        ReprView::Binary(b) => out.extend_from_slice(b),
        ReprView::Nil => {}
        ReprView::Int(n) if (0..=255).contains(&n) => out.push(n as u8),
        ReprView::Cons(head, tail) => {
            flatten(head, out)?;
            flatten(tail, out)?;
        }
        _ => return Err(()),
    }
    Ok(())
}
