//! `iolist()` flattening shared by the decode/PER BIFs.
//!
//! OTP's `decode_ber_tlv_raw` and `encode_per_complete` NIFs both inspect
//! their argument via `enif_inspect_iolist_as_binary`
//! (`lib/asn1/c_src/asn1_erl_nif.c:1265` and `:1208`), which transparently
//! flattens an arbitrarily-nested `iolist()` into a contiguous byte buffer.
//! `encode_ber_tlv` takes a `{Tag, Value}` term -- not an iolist -- so it does
//! NOT use this helper.
//!
//! `iolist()` grammar (per `erlang:iolist_to_binary/1`): a `binary()` is
//! iolist-flattenable; an `iolist()` is a (possibly improper) list whose
//! elements are each a `byte()` (`0..=255`), a `binary()`, or a nested
//! `iolist()`, and whose tail is `[]`, a `binary()`, or a further `iolist()`.
//! Anything outside this grammar (a non-byte integer, an atom, a float, a
//! tuple, etc.) cannot be flattened; OTP returns `badarg` in that case, which
//! the caller surfaces.

use dreamvm_term::{Repr, Term};

/// Flatten an `iolist()`/`binary()` term into a contiguous byte vector.
///
/// Returns `None` when the term is not iolist-flattenable, mirroring
/// `enif_inspect_iolist_as_binary` returning false (the NIF then yields
/// `badarg`).
pub(crate) fn flatten_iolist(term: &Term) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    match &term.0 {
        Repr::Binary(v) => {
            out.extend_from_slice(v);
            Some(out)
        }
        Repr::Nil | Repr::Cons(_) => {
            append_iolist(term, &mut out)?;
            Some(out)
        }
        _ => None,
    }
}

/// Walk an `iolist()` spine, appending element bytes. The list may be
/// improper: a non-`Nil` tail must itself be a `binary()` or further iolist.
fn append_iolist(list: &Term, out: &mut Vec<u8>) -> Option<()> {
    let mut cursor = list;
    loop {
        match &cursor.0 {
            Repr::Nil => return Some(()),
            Repr::Cons(cell) => {
                let (head, tail) = cell.as_ref();
                append_elem(head, out)?;
                cursor = tail;
            }
            // Improper tail: a binary terminates the list.
            Repr::Binary(v) => {
                out.extend_from_slice(v);
                return Some(());
            }
            _ => return None,
        }
    }
}

/// Append a single `iolist()` element: a `byte()`, a `binary()`, or a nested
/// `iolist()`.
fn append_elem(elem: &Term, out: &mut Vec<u8>) -> Option<()> {
    match &elem.0 {
        Repr::Int(n) if (0..=255).contains(n) => {
            out.push(*n as u8);
            Some(())
        }
        Repr::Binary(v) => {
            out.extend_from_slice(v);
            Some(())
        }
        Repr::Nil | Repr::Cons(_) => append_iolist(elem, out),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_binary() {
        let t = Term(Repr::Binary(Box::new(vec![1, 2, 3])));
        assert_eq!(flatten_iolist(&t), Some(vec![1, 2, 3]));
    }

    #[test]
    fn nested_list_of_bytes_and_binaries() {
        // [1, 1, [1, 1], <<1,1,1,1>>]
        let inner = list(vec![Term(Repr::Int(1)), Term(Repr::Int(1))]);
        let t = list(vec![
            Term(Repr::Int(1)),
            Term(Repr::Int(1)),
            inner,
            Term(Repr::Binary(Box::new(vec![1, 1, 1, 1]))),
        ]);
        assert_eq!(flatten_iolist(&t), Some(vec![1, 1, 1, 1, 1, 1, 1, 1]));
    }

    #[test]
    fn improper_tail_binary_allowed() {
        // [1 | <<2>>] -> [1, 2]
        let t = Term(Repr::Cons(Box::new((
            Term(Repr::Int(1)),
            Term(Repr::Binary(Box::new(vec![2]))),
        ))));
        assert_eq!(flatten_iolist(&t), Some(vec![1, 2]));
    }

    #[test]
    fn out_of_range_int_rejected() {
        let t = list(vec![Term(Repr::Int(1)), Term(Repr::Int(256))]);
        assert_eq!(flatten_iolist(&t), None);
    }

    #[test]
    fn improper_tail_int_rejected() {
        // [1 | 2] is not flattenable.
        let t = Term(Repr::Cons(Box::new((
            Term(Repr::Int(1)),
            Term(Repr::Int(2)),
        ))));
        assert_eq!(flatten_iolist(&t), None);
    }

    #[test]
    fn non_iolist_rejected() {
        assert_eq!(flatten_iolist(&Term(Repr::Int(5))), None);
    }

    fn list(items: Vec<Term>) -> Term {
        let mut t = Term(Repr::Nil);
        for item in items.into_iter().rev() {
            t = Term(Repr::Cons(Box::new((item, t))));
        }
        t
    }
}
