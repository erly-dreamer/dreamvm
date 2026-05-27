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
use erly_etf::{EtfFloat, Term as EtfTerm};
use erly_symbols::{Atom as ErlAtom, Ref as ErlRef};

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

        EtfTerm::BigInt(_) => Err(DistError::UnsupportedTermShape {
            reason: "BigInt not supported at v0.3; deferred with GC bignum support",
        }),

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
            if *v >= i32::MIN as i64 && *v <= i32::MAX as i64 {
                Ok(EtfTerm::Integer(*v as i32))
            } else {
                Err(DistError::UnsupportedTermShape {
                    reason: "integer out of i32 range at v0.3; bignum encoding deferred",
                })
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

        Repr::Map(_) => Err(DistError::UnsupportedTermShape {
            reason: "Map encoding not supported at v0.3",
        }),

        Repr::Port(_) => Err(DistError::UnsupportedTermShape {
            reason: "Port encoding not supported at v0.3",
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
    use erly_etf::{BigInt, Sign};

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
        let at = atom_table();
        let etf = EtfTerm::Integer(42);
        let dream = etf_to_dream(&etf, &at).unwrap();
        assert!(matches!(dream.0, Repr::Int(42)));
        let back = dream_to_etf(&dream, &at).unwrap();
        assert!(matches!(back, EtfTerm::Integer(42)));
    }

    #[test]
    fn small_integer_converts() {
        let at = atom_table();
        let etf = EtfTerm::SmallInteger(7);
        let dream = etf_to_dream(&etf, &at).unwrap();
        assert!(matches!(dream.0, Repr::Int(7)));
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
    fn bigint_returns_error() {
        let at = atom_table();
        let etf = EtfTerm::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![1, 0, 0, 0, 0, 0, 0, 0, 1],
        });
        assert!(matches!(
            etf_to_dream(&etf, &at),
            Err(DistError::UnsupportedTermShape { .. })
        ));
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
