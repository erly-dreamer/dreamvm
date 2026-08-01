//! `crypto:exor/2`: pairwise XOR of two equal-length iodata inputs.
//!
//! ## OTP semantics
//!
//! ```erlang
//! crypto:exor(Bin1, Bin2) -> binary()
//! ```
//!
//! XOR each byte of `Bin1` with the corresponding byte of `Bin2` and return
//! the result as a binary of the same length. Accepts any `iodata()` on both
//! arguments: the OTP Erlang wrapper flattens via `iolist_to_binary/1` and the
//! NIF itself inspects iolists with `enif_inspect_iolist_as_binary`
//! (`lib/crypto/c_src/math.c:do_exor`). DREAM flattens via [`flatten_iodata`]
//! to match.
//!
//! Raises `error:badarg` if either argument is not valid `iodata()`, or if the
//! flattened lengths differ.
//!
//! Used by WebSocket mask/unmask (RFC 6455 §5.3), custom crypto wrapping, and
//! any code that needs a cheap XOR over raw bytes.
//!
//! OTP source: `lib/crypto/src/crypto.erl:exor/2` (Erlang wrapper),
//! `lib/crypto/c_src/math.c:do_exor` (NIF body),
//! `lib/crypto/c_src/crypto.c:{"do_exor", 2, do_exor, 0}` (registration).

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_term::Term;

use crate::hash::flatten_iodata;

/// `crypto:exor(Data1, Data2) -> binary()`
///
/// Pairwise XOR of two equal-length `iodata()` inputs. Returns a binary the
/// same length as the (flattened) inputs.
///
/// OTP source: `lib/crypto/c_src/math.c:do_exor`
///
/// # Errors
///
/// Raises `error:badarg` if either argument is not valid `iodata()` or if their
/// flattened byte lengths differ.
#[bif(module = "crypto", name = "exor", arity = 2, cost = 5)]
pub fn bif_exor_2(a: Term, b: Term) -> Result<Term, Exception> {
    let a_bytes = flatten_iodata(&a)?;
    let b_bytes = flatten_iodata(&b)?;

    if a_bytes.len() != b_bytes.len() {
        return Err(Exception::badarg_no_interner());
    }

    let result: Vec<u8> = a_bytes
        .iter()
        .zip(b_bytes.iter())
        .map(|(x, y)| x ^ y)
        .collect();

    Ok(Term::binary(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    // N1 (ADR 0013): lib body routes construction through `Term::*`; the
    // remaining `Repr::` sites here are test-only match patterns (N3
    // exception). Import scoped to tests so module-top stays Repr-free.
    use dreamvm_term::ReprView;

    fn binary(s: &[u8]) -> Term {
        Term::binary(s.to_vec())
    }

    /// Build a proper Erlang list term from a slice of element terms.
    fn list(elems: &[Term]) -> Term {
        let mut acc = Term::nil();
        for e in elems.iter().rev() {
            acc = Term::cons(e.clone(), acc);
        }
        acc
    }

    #[test]
    fn xor_equal_length_binaries() {
        // crypto:exor(<<1, 2, 3>>, <<4, 5, 6>>) -> <<5, 7, 5>>
        // 1^4=5, 2^5=7, 3^6=5
        let result =
            bif_exor_2_inner(binary(&[1, 2, 3]), binary(&[4, 5, 6])).expect("should succeed");
        match result.view() {
            ReprView::Binary(b) => assert_eq!(b, &[5u8, 7, 5]),
            _ => panic!("expected binary"),
        }
    }

    #[test]
    fn xor_with_itself_yields_zeros() {
        // crypto:exor(X, X) -> <<0, 0, ...>>  (XOR identity)
        let data = [0xDE, 0xAD, 0xBE, 0xEF];
        let result = bif_exor_2_inner(binary(&data), binary(&data)).expect("should succeed");
        match result.view() {
            ReprView::Binary(b) => assert!(b.iter().all(|&x| x == 0)),
            _ => panic!("expected binary"),
        }
    }

    #[test]
    fn xor_websocket_mask_unmask() {
        // RFC 6455 §5.3: applying the same 4-byte mask twice recovers the original.
        // This is the primary use-case for exor in WebSocket code.
        let payload = b"Hello";
        let mask = [0x37u8, 0xFA, 0x21, 0x3D, 0xAB]; // 5-byte mask for 5-byte payload
        let masked: Vec<u8> = payload
            .iter()
            .zip(mask.iter())
            .map(|(p, m)| p ^ m)
            .collect();
        let unmasked = bif_exor_2_inner(binary(&masked), binary(&mask)).expect("should succeed");
        match unmasked.view() {
            ReprView::Binary(b) => assert_eq!(b, payload),
            _ => panic!("expected binary"),
        }
    }

    #[test]
    fn xor_empty_binaries_returns_empty() {
        // crypto:exor(<<>>, <<>>) -> <<>>
        let result = bif_exor_2_inner(binary(b""), binary(b"")).expect("should succeed");
        match result.view() {
            ReprView::Binary(b) => assert!(b.is_empty()),
            _ => panic!("expected binary"),
        }
    }

    #[test]
    fn xor_length_mismatch_returns_badarg() {
        // crypto:exor(<<1, 2>>, <<3>>) -> badarg
        let err = bif_exor_2_inner(binary(&[1, 2]), binary(&[3]));
        assert!(err.is_err(), "length mismatch must raise badarg");
    }

    #[test]
    fn xor_accepts_iodata_list_of_bytes() {
        // OTP 29.0.1: crypto:exor([1, 2, 3], [4, 5, 6]) -> <<5, 7, 5>>.
        // OTP's wrapper flattens iodata before the NIF; DREAM must too.
        let a = list(&[Term::int(1), Term::int(2), Term::int(3)]);
        let b = list(&[Term::int(4), Term::int(5), Term::int(6)]);
        let result = bif_exor_2_inner(a, b).expect("iodata lists must be accepted");
        match result.view() {
            ReprView::Binary(out) => assert_eq!(out, &[5u8, 7, 5]),
            _ => panic!("expected binary"),
        }
    }

    #[test]
    fn xor_accepts_mixed_binary_and_list_iodata() {
        // OTP 29.0.1: crypto:exor([<<1>>, 2], [<<3>>, 4]) -> <<2, 6>>.
        // 1^3=2, 2^4=6.
        let a = list(&[binary(&[1]), Term::int(2)]);
        let b = list(&[binary(&[3]), Term::int(4)]);
        let result = bif_exor_2_inner(a, b).expect("nested iodata must be accepted");
        match result.view() {
            ReprView::Binary(out) => assert_eq!(out, &[2u8, 6]),
            _ => panic!("expected binary"),
        }
    }

    #[test]
    fn xor_iodata_length_mismatch_returns_badarg() {
        // Flattened lengths differ -> badarg, same as the binary path.
        let a = list(&[Term::int(1), Term::int(2)]);
        let b = list(&[Term::int(3)]);
        assert!(
            bif_exor_2_inner(a, b).is_err(),
            "flattened length mismatch must raise badarg"
        );
    }

    #[test]
    fn xor_non_iodata_first_arg_returns_badarg() {
        // crypto:exor(not_iodata, <<1>>) -> badarg (an integer is not iodata).
        let not_iodata = Term::int(42);
        let err = bif_exor_2_inner(not_iodata, binary(&[1]));
        assert!(err.is_err(), "non-iodata arg must raise badarg");
    }

    #[test]
    fn xor_non_binary_second_arg_returns_badarg() {
        // crypto:exor(<<1>>, not_a_binary) -> badarg
        let not_binary = Term::int(42);
        let err = bif_exor_2_inner(binary(&[1]), not_binary);
        assert!(err.is_err(), "non-binary arg must raise badarg");
    }
}
