//! Convert `erly_etf::Term` to `dreamvm_term::Term` and back.
//!
//! The dist layer receives ETF terms decoded by `erly-erldist-tokio` and must
//! convert them into DREAM's in-VM `Term` representation before depositing them
//! into a process mailbox. The inverse path (DREAM Term -> ETF Term) is needed
//! when encoding outbound distribution messages.
//!
//! # Supported subset (v0.3)
//!
//! - `nil` (`[]`)
//! - Small integer / integer
//! - Float
//! - Atom (interned into the local atom table)
//! - Pid, Ref (wrapped per ADR 0004)
//! - Tuple, List (proper and improper)
//! - Binary
//!
//! BigInt, Fun, Port, Export, AtomCacheRef, and Map surface as
//! `DistError::UnsupportedTermShape` at v0.3; they do not appear in the
//! control-message payloads DREAM handles for connect-send-receive acceptance.

use dreamvm_atom_table::AtomTable;
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef, Repr, Term};
use erly_etf::{BigInt as EtfBigInt, EtfFloat, Sign as EtfSign, Term as EtfTerm};
use erly_symbols::{Atom as ErlAtom, Ref as ErlRef};
use num_bigint::{BigInt as NumBigInt, Sign as NumSign};

use crate::error::DistError;

/// Convert an `erly_etf::Term` into a `dreamvm_term::Term`.
///
/// Atoms are interned into `atom_table` on demand.
/// Returns `DistError::UnsupportedTermShape` for shapes not handled at v0.3.
pub fn etf_to_dream(etf: &EtfTerm, atom_table: &AtomTable) -> Result<Term, DistError> {
    match etf {
        EtfTerm::Nil => Ok(Term(Repr::Nil)),

        EtfTerm::SmallInteger(v) => Ok(Term(Repr::Int(*v as i64))),

        EtfTerm::Integer(v) => Ok(Term(Repr::Int(*v as i64))),

        EtfTerm::Float(f) => Ok(Term(Repr::Float(f.value()))),

        EtfTerm::Atom(a) => {
            let idx =
                atom_table
                    .intern(a.as_str())
                    .map_err(|_| DistError::UnsupportedTermShape {
                        reason: "atom table cap exceeded during ETF->DREAM conversion",
                    })?;
            Ok(Term(Repr::Atom(idx)))
        }

        EtfTerm::Pid(p) => {
            let dream_pid = DreamPid::new(p.clone());
            Ok(Term(Repr::Pid(dream_pid)))
        }

        EtfTerm::Reference(r) => {
            let dream_ref = DreamRef::new(r.clone());
            Ok(Term(Repr::Ref(dream_ref)))
        }

        EtfTerm::Tuple(elems) => {
            let converted: Result<Vec<Term>, DistError> =
                elems.iter().map(|e| etf_to_dream(e, atom_table)).collect();
            Ok(Term(Repr::Tuple(converted?)))
        }

        EtfTerm::List { elements, tail } => {
            // Build a cons chain from right-to-left.
            // OTP reference: `erl_dist_protocol.md` LIST_EXT wire shape.
            let tail_term = etf_to_dream(tail, atom_table)?;
            let head_terms: Result<Vec<Term>, DistError> = elements
                .iter()
                .map(|e| etf_to_dream(e, atom_table))
                .collect();
            let mut result = tail_term;
            for h in head_terms?.into_iter().rev() {
                result = Term(Repr::Cons(Box::new((h, result))));
            }
            Ok(result)
        }

        EtfTerm::Binary(bytes) => Ok(Term(Repr::Binary(bytes.clone()))),

        // SMALL_BIG_EXT (tag 110) / LARGE_BIG_EXT (tag 111) -- both arrive
        // as EtfTerm::BigInt after erly-etf decoding.
        // OTP source: `erts/emulator/beam/external.c` `dec_term` tag 110:
        // reads sign byte + little-endian magnitude bytes; if the value fits
        // in a small integer, OTP returns a small (DREAM demotes to Int too).
        EtfTerm::BigInt(b) => {
            let sign = match b.sign {
                EtfSign::Positive => NumSign::Plus,
                EtfSign::Negative => NumSign::Minus,
            };
            // erly-etf BigInt.digits is little-endian base-256 (d[0] = LSB),
            // which matches num_bigint::BigInt::from_bytes_le.
            let n = NumBigInt::from_bytes_le(sign, &b.digits);
            // Demote to Int when the value fits in i64, matching OTP's
            // "small integers stay small" invariant.
            // OTP source: external.c dec_term tag 110, IS_SSMALL check.
            Ok(Term::bigint_or_int(n))
        }

        EtfTerm::Map(_) => Err(DistError::UnsupportedTermShape {
            reason: "Map not supported at v0.3; deferred with persistent-term / ETS work",
        }),

        EtfTerm::BitBinary(_) => Err(DistError::UnsupportedTermShape {
            reason: "BitBinary (partial-byte) not supported at v0.3",
        }),

        EtfTerm::Port(_) => Err(DistError::UnsupportedTermShape {
            reason: "Port not supported at v0.3; deferred with dreamvm-port",
        }),

        EtfTerm::Export(_) => Err(DistError::UnsupportedTermShape {
            reason: "Export (fun M:F/A) not supported at v0.3",
        }),

        EtfTerm::NewFun(_) => Err(DistError::UnsupportedTermShape {
            reason: "NewFun not supported at v0.3; deferred with code-loading",
        }),

        EtfTerm::AtomCacheRef(_) => Err(DistError::UnsupportedTermShape {
            reason: "AtomCacheRef should have been resolved by the dist codec before reaching DREAM",
        }),

        // NativeRecord is an erly-side extension carrying the Rust-side typed
        // payload that survives a Native<->Native ETF roundtrip without going
        // through the generic tuple shape. DREAM does not consume native
        // records at v0.4; the wire-format peer should never send one to a
        // non-Native receiver, so this branch is a defensive error. Route to
        // v0.5 alongside the dreamvm-distribution next-pass scope.
        EtfTerm::NativeRecord(_) => Err(DistError::UnsupportedTermShape {
            reason: "NativeRecord is an erly Native<->Native extension; not consumed by DREAM at v0.4",
        }),
    }
}

/// Convert a `dreamvm_term::Term` to an `erly_etf::Term` for outbound encoding.
///
/// Atom indices are resolved to names via `atom_table`.
/// Returns `DistError::UnsupportedTermShape` for shapes DREAM does not encode
/// at v0.3.
pub fn dream_to_etf(term: &Term, atom_table: &AtomTable) -> Result<EtfTerm, DistError> {
    match &term.0 {
        Repr::Nil => Ok(EtfTerm::Nil),

        Repr::Int(v) => {
            if (0..=255).contains(v) {
                // OTP emits SMALL_INTEGER_EXT (tag 97) for unsigned bytes
                // 0..=255; INTEGER_EXT (tag 98) only for the rest of sint32.
                // OTP source: `external.c` SMALL_DEF -- `if ((Uint)val < 256)`.
                Ok(EtfTerm::SmallInteger(*v as u8))
            } else if *v >= i32::MIN as i64 && *v <= i32::MAX as i64 {
                Ok(EtfTerm::Integer(*v as i32))
            } else {
                // i64 value outside i32 range: encode as SMALL_BIG_EXT.
                // OTP encodes out-of-range integers as bignums on the wire.
                // OTP source: `external.c` `enc_term` INTEGER_EXT path falls
                // through to bignum encoding for values outside sint32 range.
                let n = NumBigInt::from(*v);
                Ok(bigint_to_etf(&n))
            }
        }

        Repr::Float(f) => EtfFloat::try_from(*f).map(EtfTerm::Float).map_err(|_| {
            DistError::UnsupportedTermShape {
                reason: "non-finite float cannot be encoded in ETF",
            }
        }),

        Repr::Atom(idx) => {
            let name = atom_table
                .by_index(idx.clone())
                .ok_or(DistError::UnsupportedTermShape {
                    reason: "atom index has no name in atom table",
                })?;
            let erl_atom = ErlAtom::from_utf8(name.as_bytes()).map_err(|_| {
                DistError::UnsupportedTermShape {
                    reason: "atom name is not valid for ETF encoding",
                }
            })?;
            Ok(EtfTerm::Atom(erl_atom))
        }

        Repr::Pid(p) => {
            let erl_pid = p.inner().clone();
            Ok(EtfTerm::Pid(erl_pid))
        }

        Repr::Ref(r) => {
            let erl_ref: ErlRef = r.inner().clone();
            Ok(EtfTerm::Reference(erl_ref))
        }

        Repr::Tuple(elems) => {
            let converted: Result<Vec<EtfTerm>, DistError> =
                elems.iter().map(|e| dream_to_etf(e, atom_table)).collect();
            Ok(EtfTerm::Tuple(converted?))
        }

        Repr::Cons(cell) => {
            // Flatten the cons chain.
            let (head_terms, tail_term) = flatten_cons(&cell.0, &cell.1, atom_table)?;
            Ok(EtfTerm::List {
                elements: head_terms,
                tail: Box::new(tail_term),
            })
        }

        Repr::Binary(bytes) => Ok(EtfTerm::Binary(bytes.clone())),

        // BigInt -> SMALL_BIG_EXT (tag 110) if magnitude fits in u8 bytes,
        // else LARGE_BIG_EXT (tag 111). erly-etf's encode selects tag based
        // on the digit count (n <= 255 -> SMALL_BIG_EXT, else LARGE_BIG_EXT).
        // OTP source: `external.c` `enc_term` bignum path (enc_big / tag 110/111).
        Repr::BigInt(n) => Ok(bigint_to_etf(n)),

        Repr::Map(_) => Err(DistError::UnsupportedTermShape {
            reason: "Map encoding not supported at v0.3",
        }),

        Repr::Port(_) => Err(DistError::UnsupportedTermShape {
            reason: "Port encoding not supported at v0.3",
        }),

        // Fun terms are not distribution-serialisable at v0.4.
        // OTP encodes local funs as NEW_FUN_EXT and external funs as EXPORT_EXT;
        // DREAM defers fun-distribution encoding to a future chunk (the dist
        // codec for fun terms requires FunT metadata not carried in the term
        // representation at this layer).
        // OTP source: erts/emulator/beam/external.c `enc_term` NEW_FUN_EXT path.
        Repr::Fun(_) => Err(DistError::UnsupportedTermShape {
            reason: "Fun terms are not ETF-serialisable at v0.4; deferred",
        }),
        // Resources are not ETF-serialisable. OTP raises an error if Erlang code
        // attempts to pass a resource through the distribution protocol.
        // OTP source: erts_encode_ext in erts/emulator/beam/external.c returns
        // EXP_FAIL for the resource type (not a distributable BEAM term shape).
        Repr::Resource(_) => Err(DistError::UnsupportedTermShape {
            reason: "Resource terms are not ETF-serialisable (OTP: not distributable)",
        }),

        Repr::NonValue => Err(DistError::UnsupportedTermShape {
            reason: "NonValue sentinel must never appear in an outbound dist message",
        }),
    }
}

/// Convert a `num_bigint::BigInt` to an `erly_etf::Term::BigInt`.
///
/// erly-etf's encoder selects SMALL_BIG_EXT (tag 110) when the digit count
/// fits in u8 (0..=255 bytes), otherwise LARGE_BIG_EXT (tag 111).
///
/// OTP source: `erts/emulator/beam/external.c` `enc_big` function:
/// uses `SMALL_BIG_EXT` when `bignum_header_arity(*bp) <= 255`, else
/// `LARGE_BIG_EXT`. The body in both cases is: sign byte + little-endian
/// base-256 magnitude digits.
fn bigint_to_etf(n: &NumBigInt) -> EtfTerm {
    let (sign, bytes) = n.to_bytes_le();
    let etf_sign = match sign {
        NumSign::Minus => EtfSign::Negative,
        // Plus and NoSign (zero) are both positive for the wire encoding.
        NumSign::Plus | NumSign::NoSign => EtfSign::Positive,
    };
    EtfTerm::BigInt(EtfBigInt {
        sign: etf_sign,
        digits: bytes,
    })
}

/// Flatten a Cons chain into `(head_elements, tail)` for ETF List encoding.
fn flatten_cons(
    head: &Term,
    tail: &Term,
    atom_table: &AtomTable,
) -> Result<(Vec<EtfTerm>, EtfTerm), DistError> {
    let mut heads = vec![dream_to_etf(head, atom_table)?];
    let mut current_tail = tail;

    loop {
        match &current_tail.0 {
            Repr::Cons(cell) => {
                heads.push(dream_to_etf(&cell.0, atom_table)?);
                current_tail = &cell.1;
            }
            Repr::Nil => {
                return Ok((heads, EtfTerm::Nil));
            }
            _ => {
                // Improper list tail that isn't a Cons or Nil.
                let etf_tail = dream_to_etf(current_tail, atom_table)?;
                return Ok((heads, etf_tail));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_term::{Repr, Term};

    fn atom_table() -> AtomTable {
        AtomTable::default()
    }

    #[test]
    fn nil_round_trips() {
        let at = atom_table();
        let etf = EtfTerm::Nil;
        let dream = etf_to_dream(&etf, &at).unwrap();
        assert!(matches!(dream.0, Repr::Nil));
        let back = dream_to_etf(&dream, &at).unwrap();
        assert!(matches!(back, EtfTerm::Nil));
    }

    #[test]
    fn integer_round_trips() {
        // Use a value above 255 so it stays in the INTEGER_EXT path; values
        // in 0..=255 canonicalize to SmallInteger (see small_integer_canonicalizes).
        let at = atom_table();
        let etf = EtfTerm::Integer(4242);
        let dream = etf_to_dream(&etf, &at).unwrap();
        assert!(matches!(dream.0, Repr::Int(4242)));
        let back = dream_to_etf(&dream, &at).unwrap();
        assert!(matches!(back, EtfTerm::Integer(4242)));
    }

    #[test]
    fn small_integer_converts() {
        let at = atom_table();
        let etf = EtfTerm::SmallInteger(7);
        let dream = etf_to_dream(&etf, &at).unwrap();
        assert!(matches!(dream.0, Repr::Int(7)));
    }

    #[test]
    fn small_integer_canonicalizes() {
        // dream_to_etf must emit SmallInteger (-> SMALL_INTEGER_EXT) for
        // 0..=255 to match OTP's canonical wire shape (DRIFT 1 fix).
        let at = atom_table();
        for v in [0i64, 7, 255] {
            let back = dream_to_etf(&Term::from(v), &at).unwrap();
            assert!(
                matches!(back, EtfTerm::SmallInteger(b) if b as i64 == v),
                "Int({v}) must encode as SmallInteger, got {back:?}"
            );
        }
        // 256 stays Integer.
        assert!(matches!(
            dream_to_etf(&Term::from(256i64), &at).unwrap(),
            EtfTerm::Integer(256)
        ));
    }

    #[test]
    fn atom_round_trips() {
        let at = atom_table();
        let erl_atom = erly_symbols::Atom::from_utf8(b"hello").unwrap();
        let etf = EtfTerm::Atom(erl_atom);
        let dream = etf_to_dream(&etf, &at).unwrap();
        let Repr::Atom(ref idx) = dream.0 else {
            panic!("expected Atom repr");
        };
        let name = at.by_index(idx.clone()).unwrap();
        assert_eq!(&*name, "hello");
        let back = dream_to_etf(&dream, &at).unwrap();
        let EtfTerm::Atom(a) = back else {
            panic!("expected ETF Atom");
        };
        assert_eq!(a.as_str(), "hello");
    }

    #[test]
    fn tuple_round_trips() {
        let at = atom_table();
        let etf = EtfTerm::Tuple(vec![EtfTerm::Integer(1), EtfTerm::Integer(2)]);
        let dream = etf_to_dream(&etf, &at).unwrap();
        let Repr::Tuple(ref elems) = dream.0 else {
            panic!("expected Tuple");
        };
        assert_eq!(elems.len(), 2);
        let back = dream_to_etf(&dream, &at).unwrap();
        let EtfTerm::Tuple(back_elems) = back else {
            panic!("expected ETF Tuple");
        };
        assert_eq!(back_elems.len(), 2);
    }

    #[test]
    fn proper_list_round_trips() {
        let at = atom_table();
        let etf = EtfTerm::List {
            elements: vec![EtfTerm::Integer(10), EtfTerm::Integer(20)],
            tail: Box::new(EtfTerm::Nil),
        };
        let dream = etf_to_dream(&etf, &at).unwrap();
        // Should be Cons(10, Cons(20, Nil))
        assert!(matches!(dream.0, Repr::Cons(_)));
        let back = dream_to_etf(&dream, &at).unwrap();
        let EtfTerm::List { elements, tail } = back else {
            panic!("expected List");
        };
        assert_eq!(elements.len(), 2);
        assert!(matches!(*tail, EtfTerm::Nil));
    }

    #[test]
    fn binary_round_trips() {
        let at = atom_table();
        let etf = EtfTerm::Binary(vec![1, 2, 3]);
        let dream = etf_to_dream(&etf, &at).unwrap();
        assert!(matches!(dream.0, Repr::Binary(_)));
        let back = dream_to_etf(&dream, &at).unwrap();
        let EtfTerm::Binary(bytes) = back else {
            panic!("expected Binary");
        };
        assert_eq!(bytes, vec![1, 2, 3]);
    }

    #[test]
    fn bigint_round_trips() {
        // Encode a BigInt that doesn't fit in i64 (2^64), round-trip through
        // ETF and verify we get the same BigInt back.
        use num_bigint::BigInt as NumBigInt;
        let at = atom_table();
        let n: NumBigInt = NumBigInt::from(1u64) << 64; // 2^64
        let dream_in = Term::bigint(n.clone());
        // Encode to ETF
        let etf = dream_to_etf(&dream_in, &at).unwrap();
        // Decode back
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        assert!(
            dream_out.is_bigint(),
            "2^64 should decode to BigInt (doesn't fit in i64)"
        );
        assert_eq!(dream_in, dream_out, "BigInt round-trip preserves value");
    }

    #[test]
    fn bigint_demotes_to_int_when_small() {
        // A BigInt that fits in i64 should demote to Int on decode.
        use num_bigint::BigInt as NumBigInt;
        let at = atom_table();
        // Use a BigInt wrapping 42 for the encode
        let n: NumBigInt = NumBigInt::from(42i64);
        let dream_in = Term::bigint(n);
        let etf = dream_to_etf(&dream_in, &at).unwrap();
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        // Should demote to Int(42) because 42 fits in i64.
        assert!(
            matches!(dream_out.0, Repr::Int(42)),
            "BigInt(42) round-trips to Int(42) after demotion"
        );
    }

    #[test]
    fn int_out_of_i32_encodes_as_bigint() {
        // i64 values outside i32 range should encode via bigint path.
        let at = atom_table();
        let big_int = Term::from(i64::MAX);
        let etf = dream_to_etf(&big_int, &at).unwrap();
        // Should be a BigInt in ETF
        assert!(
            matches!(etf, EtfTerm::BigInt(_)),
            "i64::MAX encodes as BigInt in ETF"
        );
        // And round-trip back
        let back = etf_to_dream(&etf, &at).unwrap();
        assert_eq!(back, Term::from(i64::MAX), "i64::MAX round-trips correctly");
    }

    #[test]
    fn nonvalue_encoding_returns_error() {
        let at = atom_table();
        let nv = Term(Repr::NonValue);
        assert!(matches!(
            dream_to_etf(&nv, &at),
            Err(DistError::UnsupportedTermShape { .. })
        ));
    }
}
