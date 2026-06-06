//! `crypto:exor/2` -- pairwise XOR of two equal-length binaries.
//!
//! ## OTP semantics
//!
//! ```erlang
//! crypto:exor(Bin1, Bin2) -> binary()
//! ```
//!
//! XOR each byte of `Bin1` with the corresponding byte of `Bin2` and return
//! the result as a binary of the same length. Accepts any `iodata()` (the OTP
//! Erlang wrapper flattens via `iolist_to_binary` before calling the NIF).
//! DREAM receives the data already as a flat binary from the interpreter.
//!
//! Raises `error:badarg` if either argument is not a binary, or if their
//! lengths differ.
//!
//! Used by WebSocket mask/unmask (RFC 6455 §5.3), custom crypto wrapping, and
//! any code that needs a cheap XOR over raw bytes.
//!
//! OTP source: `lib/crypto/src/crypto.erl:exor/2` (Erlang wrapper),
//! `lib/crypto/c_src/math.c:do_exor` (NIF body),
//! `lib/crypto/c_src/crypto.c:{"do_exor", 2, do_exor, 0}` (registration).

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

/// `crypto:exor(Bin1, Bin2) -> binary()`
///
/// Pairwise XOR of two equal-length binaries. Returns a binary the same length
/// as the inputs.
///
/// Raises `error:badarg` if either argument is not a binary or if their byte
/// lengths differ.
///
/// OTP source: `lib/crypto/c_src/math.c:do_exor`
#[bif(module = "crypto", name = "exor", arity = 2, cost = 5)]
pub fn bif_exor_2(a: Term, b: Term) -> Result<Term, Exception> {
    let a_bytes = match &a.0 {
        Repr::Binary(v) => v.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let b_bytes = match &b.0 {
        Repr::Binary(v) => v.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    if a_bytes.len() != b_bytes.len() {
        return Err(Exception::badarg_no_interner());
    }

    let result: Vec<u8> = a_bytes
        .iter()
        .zip(b_bytes.iter())
        .map(|(x, y)| x ^ y)
        .collect();

    Ok(Term(Repr::Binary(result)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binary(s: &[u8]) -> Term {
        Term(Repr::Binary(s.to_vec()))
    }

    #[test]
    fn xor_equal_length_binaries() {
        // crypto:exor(<<1, 2, 3>>, <<4, 5, 6>>) -> <<5, 7, 5>>
        // 1^4=5, 2^5=7, 3^6=5
        let result =
            bif_exor_2_inner(binary(&[1, 2, 3]), binary(&[4, 5, 6])).expect("should succeed");
        match &result.0 {
            Repr::Binary(b) => assert_eq!(b.as_slice(), &[5u8, 7, 5]),
            _ => panic!("expected binary"),
        }
    }

    #[test]
    fn xor_with_itself_yields_zeros() {
        // crypto:exor(X, X) -> <<0, 0, ...>>  (XOR identity)
        let data = [0xDE, 0xAD, 0xBE, 0xEF];
        let result = bif_exor_2_inner(binary(&data), binary(&data)).expect("should succeed");
        match &result.0 {
            Repr::Binary(b) => assert!(b.iter().all(|&x| x == 0)),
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
        match &unmasked.0 {
            Repr::Binary(b) => assert_eq!(b.as_slice(), payload),
            _ => panic!("expected binary"),
        }
    }

    #[test]
    fn xor_empty_binaries_returns_empty() {
        // crypto:exor(<<>>, <<>>) -> <<>>
        let result = bif_exor_2_inner(binary(b""), binary(b"")).expect("should succeed");
        match &result.0 {
            Repr::Binary(b) => assert!(b.is_empty()),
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
    fn xor_non_binary_first_arg_returns_badarg() {
        // crypto:exor(not_a_binary, <<1>>) -> badarg
        let not_binary = Term::int(42);
        let err = bif_exor_2_inner(not_binary, binary(&[1]));
        assert!(err.is_err(), "non-binary arg must raise badarg");
    }

    #[test]
    fn xor_non_binary_second_arg_returns_badarg() {
        // crypto:exor(<<1>>, not_a_binary) -> badarg
        let not_binary = Term::int(42);
        let err = bif_exor_2_inner(binary(&[1]), not_binary);
        assert!(err.is_err(), "non-binary arg must raise badarg");
    }
}
