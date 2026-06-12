//! iolist flattening for the write-side BIFs.
//!
//! OTP's `iolist()` type: a possibly-nested list whose leaf elements are
//! byte-range integers (0-255) or binaries, optionally terminated by a
//! binary (improper list tail). Reference: `erlang:iolist_to_binary/1`.

use dreamvm_term::{ReprView, Term};

/// Flatten an iolist `Term` into a `Vec<u8>`.
///
/// Returns `None` for integers outside 0-255 or structurally invalid terms
/// (non-list, non-binary, non-integer leaves).
pub(crate) fn flatten_iolist(term: &Term) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    flatten_into(term, &mut out)?;
    Some(out)
}

fn flatten_into(term: &Term, out: &mut Vec<u8>) -> Option<()> {
    match term.view() {
        ReprView::Binary(bytes) => {
            out.extend_from_slice(bytes);
            Some(())
        }
        ReprView::Nil => Some(()),
        ReprView::Int(n) if (0..=255).contains(&n) => {
            out.push(n as u8);
            Some(())
        }
        ReprView::Cons(cell_h, cell_t) => {
            flatten_into(cell_h, out)?;
            flatten_into(cell_t, out)
        }
        _ => None,
    }
}
