//! The single canonical home for `dreamvm_term::Term` <-> `erly_etf::Term`
//! conversion.
//!
//! Before this crate existed the conversion lived in
//! `dreamvm-distribution::term_conv` (layer 8). That meant the
//! `term_to_binary` / `binary_to_term` BIFs in `dreamvm-bif-erlang` (layer 6)
//! could not reach it without an upward dependency. `dreamvm-etf` is layer 5,
//! below both consumers, so the conversion lives here once and both the BIF
//! surface and the distribution wire codec delegate to it.
//!
//! # Supported shapes
//!
//! Every shape `erly_etf::Term` can represent that has a `dreamvm_term::Term`
//! analogue round-trips here: nil, integers (small / sint32 / bignum), floats,
//! atoms, pids, ports, refs, tuples, lists (proper and improper), binaries,
//! and maps.
//!
//! Maps were rejected by the old distribution copy at v0.3 because no
//! control-message payload carried them. `term_to_binary/1` is the opposite
//! case: Phoenix stores arbitrary terms (including maps) via ETS and
//! `term_to_binary`, so map conversion is required and is implemented here as
//! an additive extension. The distribution delegating wrapper inherits it for
//! free, which is strictly more capable than the old reject-Map behaviour and
//! matches OTP (maps are distributable).
//!
//! Shapes with no DREAM analogue (`BitBinary`, `Export`, `NewFun`,
//! `AtomCacheRef`, `NativeRecord`) surface as
//! [`EtfError::UnsupportedTermShape`]. `Port` round-trips via `Repr::Port`.

use dreamvm_atom_table::{AtomTable, AtomTableError};
use dreamvm_term::{AtomIndex, Pid as DreamPid, Port as DreamPort, Ref as DreamRef, Repr, Term};
use erly_etf::{BigInt as EtfBigInt, EtfFloat, Sign as EtfSign, Term as EtfTerm};
use erly_symbols::{Atom as ErlAtom, Port as ErlPort, Ref as ErlRef};
use num_bigint::{BigInt as NumBigInt, Sign as NumSign};

use crate::error::EtfError;

/// How a decoded atom is turned into an [`AtomIndex`].
///
/// Two strategies exist:
///
/// - [`etf_to_dream`] interns the atom name into a node `AtomTable`, so the
///   resulting index participates in the node's atom registry and GC. The
///   distribution layer needs this (decoded atoms land in mailboxes and must
///   be resolvable via `AtomTable::by_index`).
/// - [`etf_to_dream_unindexed`] builds the atom directly from its canonical
///   `erly_symbols::Atom` with a zero table index (`AtomIndex::pack(a, 0, 0)`).
///   Atom identity is the canonical `Atom` (ADR 0004), so equality, ordering,
///   and MFA dispatch all behave identically; only `by_index` lookup is
///   meaningless. `binary_to_term` uses this because the plain `BifFn` shim
///   has no `AtomTable` in scope.
fn intern_into(atom_table: &AtomTable) -> impl Fn(&ErlAtom) -> Result<AtomIndex, EtfError> + '_ {
    move |a| {
        atom_table.intern(a.as_str()).map_err(|e| match e {
            // Distinguish cap-exceeded from other errors (name too long etc.) so
            // the distribution layer can detect peer-induced atom flooding and
            // close the connection rather than silently dropping the message.
            // OTP source: `external.c` `erts_atom_put` -- returns THE_NON_VALUE
            // when the atom table is full; dist controller tears down connection.
            AtomTableError::CapExceeded { .. } => EtfError::AtomTableCapExceeded,
            _ => EtfError::UnsupportedTermShape {
                reason: "atom table error during ETF->DREAM conversion",
            },
        })
    }
}

fn unindexed_atom(a: &ErlAtom) -> Result<AtomIndex, EtfError> {
    Ok(AtomIndex::pack(a.clone(), 0, 0))
}

/// Convert an `erly_etf::Term` into a `dreamvm_term::Term`, interning atoms
/// into `atom_table`.
///
/// Returns [`EtfError::UnsupportedTermShape`] for shapes with no DREAM analogue.
pub fn etf_to_dream(etf: &EtfTerm, atom_table: &AtomTable) -> Result<Term, EtfError> {
    etf_to_dream_with(etf, &intern_into(atom_table))
}

/// Convert an `erly_etf::Term` into a `dreamvm_term::Term` without an atom
/// table, building atoms from their canonical identity (`pack(a, 0, 0)`).
///
/// Used by `binary_to_term`, which runs in a `BifFn` shim with no `AtomTable`
/// in scope. See [`intern_into`] for why this is identity-correct.
pub fn etf_to_dream_unindexed(etf: &EtfTerm) -> Result<Term, EtfError> {
    etf_to_dream_with(etf, &unindexed_atom)
}

/// The recursive decode core, parameterised by the atom-building strategy.
fn etf_to_dream_with(
    etf: &EtfTerm,
    mk_atom: &dyn Fn(&ErlAtom) -> Result<AtomIndex, EtfError>,
) -> Result<Term, EtfError> {
    match etf {
        EtfTerm::Nil => Ok(Term(Repr::Nil)),

        EtfTerm::SmallInteger(v) => Ok(Term(Repr::Int(*v as i64))),

        EtfTerm::Integer(v) => Ok(Term(Repr::Int(*v as i64))),

        EtfTerm::Float(f) => Ok(Term(Repr::Float(f.value()))),

        EtfTerm::Atom(a) => Ok(Term(Repr::Atom(mk_atom(a)?))),

        EtfTerm::Pid(p) => {
            let dream_pid = DreamPid::new(p.clone());
            Ok(Term(Repr::Pid(dream_pid)))
        }

        EtfTerm::Reference(r) => {
            let dream_ref = DreamRef::new(r.clone());
            Ok(Term(Repr::Ref(dream_ref)))
        }

        EtfTerm::Tuple(elems) => {
            let converted: Result<Vec<Term>, EtfError> = elems
                .iter()
                .map(|e| etf_to_dream_with(e, mk_atom))
                .collect();
            Ok(Term(Repr::Tuple(converted?)))
        }

        EtfTerm::List { elements, tail } => {
            // Build a cons chain from right-to-left.
            // OTP reference: `erl_dist_protocol.md` LIST_EXT wire shape.
            let tail_term = etf_to_dream_with(tail, mk_atom)?;
            let head_terms: Result<Vec<Term>, EtfError> = elements
                .iter()
                .map(|e| etf_to_dream_with(e, mk_atom))
                .collect();
            let mut result = tail_term;
            for h in head_terms?.into_iter().rev() {
                result = Term(Repr::Cons(Box::new((h, result))));
            }
            Ok(result)
        }

        EtfTerm::Binary(bytes) => Ok(Term(Repr::Binary(bytes.clone()))),

        // MAP_EXT (tag 116). Each key/value is converted recursively. DREAM
        // stores map pairs in a `Vec<(Term, Term)>`; `Term::map` canonicalises
        // them into term-sorted key order (the dreamvm-term map invariant).
        // OTP source: `erts/emulator/beam/external.c` `dec_term` MAP_EXT arm.
        EtfTerm::Map(pairs) => {
            let converted: Result<Vec<(Term, Term)>, EtfError> = pairs
                .iter()
                .map(|(k, v)| {
                    Ok((
                        etf_to_dream_with(k, mk_atom)?,
                        etf_to_dream_with(v, mk_atom)?,
                    ))
                })
                .collect();
            Ok(make_map(converted?))
        }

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

        EtfTerm::BitBinary(_) => Err(EtfError::UnsupportedTermShape {
            reason: "BitBinary (partial-byte) has no byte-aligned DREAM analogue",
        }),

        // V4_PORT_EXT (tag 120) / NEW_PORT_EXT (tag 89) -- both arrive as
        // EtfTerm::Port after erly-etf decoding (the decoder widens legacy
        // tags to the canonical V4 shape).
        // OTP source: `erts/emulator/beam/external.c` `dec_term` tag 120/89.
        EtfTerm::Port(p) => {
            let dream_port = DreamPort::new(p.clone());
            Ok(Term(Repr::Port(dream_port)))
        }

        EtfTerm::Export(_) => Err(EtfError::UnsupportedTermShape {
            reason: "Export (fun M:F/A) decode not supported",
        }),

        EtfTerm::NewFun(_) => Err(EtfError::UnsupportedTermShape {
            reason: "NewFun decode not supported; deferred with code-loading",
        }),

        EtfTerm::AtomCacheRef(_) => Err(EtfError::UnsupportedTermShape {
            reason: "AtomCacheRef should be resolved by the dist codec before conversion",
        }),

        // NativeRecord is an erly-side extension carrying the Rust-side typed
        // payload that survives a Native<->Native ETF roundtrip without going
        // through the generic tuple shape. DREAM does not consume native
        // records; the wire-format peer should never send one to a
        // non-Native receiver, so this branch is a defensive error.
        EtfTerm::NativeRecord(_) => Err(EtfError::UnsupportedTermShape {
            reason: "NativeRecord is an erly Native<->Native extension; not consumed by DREAM",
        }),
    }
}

/// Convert a `dreamvm_term::Term` to an `erly_etf::Term` for outbound encoding.
///
/// The `atom_table` parameter is accepted for API symmetry with [`etf_to_dream`]
/// and to keep the distribution call sites unchanged, but encoding does not
/// consult it: an `AtomIndex` carries its canonical `erly_symbols::Atom`
/// (ADR 0004), so the atom *name* is read straight from the index. Returns
/// [`EtfError::UnsupportedTermShape`] for shapes DREAM cannot serialise.
pub fn dream_to_etf(term: &Term, _atom_table: &AtomTable) -> Result<EtfTerm, EtfError> {
    dream_to_etf_inner(term)
}

/// Convert a `dreamvm_term::Term` to an `erly_etf::Term` without an atom table.
///
/// Used by `term_to_binary`. Identical to [`dream_to_etf`] -- encoding never
/// needs a table.
pub fn dream_to_etf_unindexed(term: &Term) -> Result<EtfTerm, EtfError> {
    dream_to_etf_inner(term)
}

fn dream_to_etf_inner(term: &Term) -> Result<EtfTerm, EtfError> {
    match &term.0 {
        Repr::Nil => Ok(EtfTerm::Nil),

        Repr::Int(v) => {
            if (0..=255).contains(v) {
                // DRIFT 1 fix: OTP emits SMALL_INTEGER_EXT (tag 97) for unsigned
                // bytes 0..=255; INTEGER_EXT (tag 98) only for the rest of
                // sint32. Emitting Integer here would diverge from OTP's
                // canonical wire shape.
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

        Repr::Float(f) => {
            EtfFloat::try_from(*f)
                .map(EtfTerm::Float)
                .map_err(|_| EtfError::UnsupportedTermShape {
                    reason: "non-finite float cannot be encoded in ETF",
                })
        }

        // The canonical atom carries the name directly (ADR 0004), so no
        // atom-table lookup is needed; `idx.atom()` is the authority.
        Repr::Atom(idx) => Ok(EtfTerm::Atom(idx.atom().clone())),

        Repr::Pid(p) => {
            let erl_pid = p.inner().clone();
            Ok(EtfTerm::Pid(erl_pid))
        }

        Repr::Ref(r) => {
            let erl_ref: ErlRef = r.inner().clone();
            Ok(EtfTerm::Reference(erl_ref))
        }

        Repr::Tuple(elems) => {
            let converted: Result<Vec<EtfTerm>, EtfError> =
                elems.iter().map(dream_to_etf_inner).collect();
            Ok(EtfTerm::Tuple(converted?))
        }

        Repr::Cons(cell) => {
            // Flatten the cons chain.
            let (head_terms, tail_term) = flatten_cons(&cell.0, &cell.1)?;
            Ok(EtfTerm::List {
                elements: head_terms,
                tail: Box::new(tail_term),
            })
        }

        Repr::Binary(bytes) => Ok(EtfTerm::Binary(bytes.clone())),

        // MAP_EXT (tag 116). Each key/value is converted recursively. DREAM
        // stores map pairs in term-sorted key order; OTP does not guarantee a
        // particular order, so the pair order DREAM emits is a documented
        // BEAM-safe choice.
        // OTP source: `erts/emulator/beam/external.c` `enc_term` MAP_EXT arm.
        Repr::Map(sm) => {
            let converted: Result<Vec<(EtfTerm, EtfTerm)>, EtfError> = sm
                .iter()
                .map(|(k, v)| Ok((dream_to_etf_inner(k)?, dream_to_etf_inner(v)?)))
                .collect();
            Ok(EtfTerm::Map(converted?))
        }
        Repr::HamtMap(hamt) => {
            // Encode large map in sorted-key order for deterministic ETF output.
            let mut pairs: Vec<(&Term, &Term)> = hamt.iter().collect();
            pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            let converted: Result<Vec<(EtfTerm, EtfTerm)>, EtfError> = pairs
                .iter()
                .map(|(k, v)| Ok((dream_to_etf_inner(k)?, dream_to_etf_inner(v)?)))
                .collect();
            Ok(EtfTerm::Map(converted?))
        }

        // BigInt -> SMALL_BIG_EXT (tag 110) if magnitude fits in u8 bytes,
        // else LARGE_BIG_EXT (tag 111). erly-etf's encode selects tag based
        // on the digit count (n <= 255 -> SMALL_BIG_EXT, else LARGE_BIG_EXT).
        // OTP source: `external.c` `enc_term` bignum path (enc_big / tag 110/111).
        Repr::BigInt(n) => Ok(bigint_to_etf(n)),

        // Encode as V4_PORT_EXT (tag 120). erly-etf's encoder emits
        // TAG_V4_PORT_EXT with node atom + u64 id + u32 creation.
        // OTP source: `erts/emulator/beam/external.c` `enc_term` port path.
        Repr::Port(p) => {
            let erl_port: ErlPort = p.inner().clone();
            Ok(EtfTerm::Port(erl_port))
        }

        // OTP encodes local funs as NEW_FUN_EXT and external funs as EXPORT_EXT.
        // DREAM now carries the creator pid (`FunClosure.creator`, stamped at
        // make_fun3 runtime) and `old_uniq`, but NOT the 16-byte MD5 `uniq` that
        // NEW_FUN_EXT requires (`erly_etf::write_new_fun` writes `f.uniq`; OTP's
        // fun-entry identity hashes that MD5 -- `erl_fun.c:84` memcmp on
        // `fe->uniq`). DREAM does not compute the MD5 (it is not needed for
        // Display or term ordering), so a faithful NEW_FUN_EXT cannot be
        // produced without fabricating the digest -- which would make the
        // re-decoded fun fail to match the loaded module's fun entry on the
        // receiving node. The MD5 computation is the remaining step before the
        // encoder can land.
        // OTP source: erts/emulator/beam/external.c `enc_term` NEW_FUN_EXT path;
        // erts/emulator/beam/erl_fun.c:60-85 (uniq is the identity key).
        Repr::Fun(_) => Err(EtfError::UnsupportedTermShape {
            reason: "Fun terms are not ETF-serialisable; NEW_FUN_EXT needs the \
                     16-byte MD5 uniq DREAM does not compute",
        }),

        // Resources are not ETF-serialisable. OTP raises an error if Erlang
        // code attempts to pass a resource through the external term format.
        // OTP source: erts_encode_ext in erts/emulator/beam/external.c returns
        // EXP_FAIL for the resource type.
        Repr::Resource(_) => Err(EtfError::UnsupportedTermShape {
            reason: "Resource terms are not ETF-serialisable (OTP: not distributable)",
        }),

        Repr::NonValue => Err(EtfError::UnsupportedTermShape {
            reason: "NonValue sentinel must never be serialised",
        }),

        // A binary match context is a transient internal interpreter value; it
        // never escapes the binary-matching opcode sequence and is never sent
        // over the distribution protocol. OTP's match context (ErlSubBits
        // flagged ERL_SUB_BITS_FLAGS_MATCH_CONTEXT) is likewise not a term that
        // can be ETF-encoded.
        Repr::MatchContext(_) => Err(EtfError::UnsupportedTermShape {
            reason: "binary match context must never be serialised",
        }),
    }
}

/// Convert a `num_bigint::BigInt` to an `erly_etf::Term::BigInt`.
///
/// erly-etf's encoder selects SMALL_BIG_EXT (tag 110) when the digit count
/// fits in u8 (0..=255 bytes), otherwise LARGE_BIG_EXT (tag 111).
///
/// OTP source: `erts/emulator/beam/external.c` `enc_big`: uses `SMALL_BIG_EXT`
/// when `bignum_header_arity(*bp) <= 255`, else `LARGE_BIG_EXT`. The body in
/// both cases is sign byte + little-endian base-256 magnitude digits.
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

/// Build a `Repr::Map` from key/value pairs, enforcing DREAM's map invariant:
/// pairs sorted by key in BEAM term order, duplicate keys collapsed
/// last-write-wins.
///
/// This mirrors `dreamvm-bif-maps::make_map_from_unsorted`, reimplemented here
/// because that helper lives at layer 6 (above this crate). The sort key is
/// `Term`'s `Ord`, which is BEAM term order defined in `dreamvm-term` (layer 4).
///
/// OTP source: `erl_map.c` `flatmap_from_validated_list` -- duplicate keys keep
/// the last value; decode of MAP_EXT preserves wire pair order, but DREAM
/// normalises to sorted key order (a documented BEAM-safe choice, since OTP
/// map iteration order is implementation-defined).
fn make_map(pairs: Vec<(Term, Term)>) -> Term {
    // `map_from_pairs` is stable-sort + last-value-wins for duplicate keys
    // (matching OTP `flatmap_from_validated_list`: duplicate keys -> last
    // value in list wins). Wire pair order is the input here, so the right
    // value falls out by construction.
    Term::map_from_pairs(pairs)
}

/// Flatten a Cons chain into `(head_elements, tail)` for ETF List encoding.
fn flatten_cons(head: &Term, tail: &Term) -> Result<(Vec<EtfTerm>, EtfTerm), EtfError> {
    let mut heads = vec![dream_to_etf_inner(head)?];
    let mut current_tail = tail;

    loop {
        match &current_tail.0 {
            Repr::Cons(cell) => {
                heads.push(dream_to_etf_inner(&cell.0)?);
                current_tail = &cell.1;
            }
            Repr::Nil => {
                return Ok((heads, EtfTerm::Nil));
            }
            _ => {
                // Improper list tail that isn't a Cons or Nil.
                let etf_tail = dream_to_etf_inner(current_tail)?;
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
        // A value above 255 stays in the INTEGER_EXT path; 0..=255 canonicalise
        // to SmallInteger (see small_integer_canonicalizes).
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
    fn map_round_trips() {
        // MAP_EXT support is additive over the old distribution copy, which
        // rejected maps. Phoenix needs it for term_to_binary of stored state.
        let at = atom_table();
        let k = at.intern("key").unwrap();
        let dream_in = make_map(vec![(Term(Repr::Atom(k)), Term::from(42i64))]);
        let etf = dream_to_etf(&dream_in, &at).unwrap();
        assert!(matches!(etf, EtfTerm::Map(_)), "got {etf:?}");
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        assert_eq!(dream_in, dream_out, "map round-trip preserves value");
    }

    #[test]
    fn bigint_round_trips() {
        let at = atom_table();
        let n: NumBigInt = NumBigInt::from(1u64) << 64; // 2^64, doesn't fit i64
        let dream_in = Term::bigint(n.clone());
        let etf = dream_to_etf(&dream_in, &at).unwrap();
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        assert!(dream_out.is_bigint(), "2^64 stays BigInt");
        assert_eq!(dream_in, dream_out);
    }

    #[test]
    fn nonvalue_encoding_returns_error() {
        let at = atom_table();
        let nv = Term(Repr::NonValue);
        assert!(matches!(
            dream_to_etf(&nv, &at),
            Err(EtfError::UnsupportedTermShape { .. })
        ));
    }

    #[test]
    fn native_record_decode_is_defensive_error() {
        use erly_etf::NativeRecord;
        let at = atom_table();
        let rec = EtfTerm::NativeRecord(NativeRecord {
            module: ErlAtom::from_utf8(b"m").unwrap(),
            name: ErlAtom::from_utf8(b"r").unwrap(),
            is_exported: false,
            fields: vec![],
        });
        assert!(matches!(
            etf_to_dream(&rec, &at),
            Err(EtfError::UnsupportedTermShape { .. })
        ));
    }

    /// ETF Port round-trip: `Repr::Port` <-> `EtfTerm::Port` via V4_PORT_EXT
    /// (tag 120). erly-etf's encoder always emits V4_PORT_EXT regardless of
    /// the legacy tag that was decoded (NEW_PORT_EXT tag 89 is widened to the
    /// V4 shape on the way in).
    ///
    /// OTP source: `erts/emulator/beam/external.c` `enc_term` port path
    /// (emits V4_PORT_EXT) + `dec_term` tags 120/89.
    #[test]
    fn round_trip_port() {
        let at = atom_table();
        let node = ErlAtom::from_utf8(b"nonode@nohost").unwrap();
        let erl_port = ErlPort::new(node, 42u64, 0u32);
        let etf_in = EtfTerm::Port(erl_port.clone());

        // ETF -> DREAM
        let dream = etf_to_dream(&etf_in, &at).unwrap();
        let Repr::Port(ref dp) = dream.0 else {
            panic!("expected Repr::Port, got {:?}", dream);
        };
        assert_eq!(dp.inner(), &erl_port);

        // DREAM -> ETF
        let etf_out = dream_to_etf(&dream, &at).unwrap();
        let EtfTerm::Port(ref out_port) = etf_out else {
            panic!("expected EtfTerm::Port, got {etf_out:?}");
        };
        assert_eq!(out_port, &erl_port, "round-trip preserves Port identity");
    }
}
