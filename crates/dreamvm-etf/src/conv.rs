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
//! `Port` round-trips via `Repr::Port`. Funs round-trip too: `Export`
//! (EXPORT_EXT, external `fun M:F/A`) and `NewFun` (NEW_FUN_EXT, local
//! closures) map to `Repr::Fun`, and `Repr::Fun` encodes back to the matching
//! shape (a local closure needs its `new_uniq` MD5 and `creator` pid to encode).
//!
//! Shapes with no DREAM analogue (`BitBinary`, `NativeRecord`) surface as
//! [`EtfError::UnsupportedTermShape`].

use dreamvm_atom_table::{AtomTable, AtomTableError};
use dreamvm_term::{
    AtomIndex, FunClosure, FunKind, Pid as DreamPid, Port as DreamPort, Ref as DreamRef, ReprView,
    Term,
};
use erly_etf::{
    BigInt as EtfBigInt, BitBinary as EtfBitBinary, EtfFloat, Export as EtfExport,
    NativeRecord as EtfNativeRecord, NewFun as EtfNewFun, Sign as EtfSign, Term as EtfTerm,
};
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
            AtomTableError::CapExceeded { .. } | AtomTableError::ProcessCapacityExceeded { .. } => {
                EtfError::AtomTableCapExceeded
            }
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
/// in scope. Atom identity comes from the canonical `erly_symbols::Atom`; only
/// lookup by a node-local atom-table index is unavailable.
pub fn etf_to_dream_unindexed(etf: &EtfTerm) -> Result<Term, EtfError> {
    etf_to_dream_with(etf, &unindexed_atom)
}

/// The recursive decode core, parameterised by the atom-building strategy.
fn etf_to_dream_with(
    etf: &EtfTerm,
    mk_atom: &dyn Fn(&ErlAtom) -> Result<AtomIndex, EtfError>,
) -> Result<Term, EtfError> {
    match etf {
        EtfTerm::Nil => Ok(Term::nil()),

        EtfTerm::SmallInteger(v) => Ok(Term::int(*v as i64)),

        EtfTerm::Integer(v) => Ok(Term::int(*v as i64)),

        EtfTerm::Float(f) => Ok(Term::float(f.value())),

        EtfTerm::Atom(a) => Ok(Term::atom_indexed(mk_atom(a)?)),

        EtfTerm::Pid(p) => {
            let dream_pid = DreamPid::new(p.clone());
            Ok(Term::pid(dream_pid))
        }

        EtfTerm::Reference(r) => {
            let dream_ref = DreamRef::new(r.clone());
            Ok(Term::reference(dream_ref))
        }

        EtfTerm::Tuple(elems) => {
            let converted: Result<Vec<Term>, EtfError> = elems
                .iter()
                .map(|e| etf_to_dream_with(e, mk_atom))
                .collect();
            Ok(Term::tuple(converted?))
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
                result = Term::cons(h, result);
            }
            Ok(result)
        }

        EtfTerm::Binary(bytes) => Ok(Term::binary(bytes.clone())),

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

        // BIT_BINARY_EXT (tag 77) -- a sub-byte bitstring. erly-etf has already
        // validated the OTP bit-count rule (`bits_in_last_byte` in 1..=8 for a
        // non-empty buffer, 0 only for the empty bitstring) on decode. The wire
        // carries `(bytes, bits_in_last_byte)`; the significant bits are stored
        // MSB-first, with the last byte's `bits_in_last_byte` high bits live.
        // The bit length is therefore `(len-1)*8 + bits_in_last_byte`, or 0 for
        // an empty buffer. `Term::bitstring` demotes a byte-aligned result back
        // to `Repr::Binary` (the canonical-repr invariant), so a whole-byte
        // value that somehow arrives as tag 77 still lands as `Repr::Binary`.
        // OTP source: `erts/emulator/beam/external.c` `dec_term` BIT_BINARY_EXT;
        // `external.h` `BIT_BINARY_EXT` (tag 77).
        EtfTerm::BitBinary(bb) => {
            let bytes = bb.bytes();
            let bit_len = if bytes.is_empty() {
                0
            } else {
                (bytes.len() as u64 - 1) * 8 + u64::from(bb.bits_in_last_byte())
            };
            Ok(Term::bitstring(std::sync::Arc::from(bytes), 0, bit_len))
        }

        // V4_PORT_EXT (tag 120) / NEW_PORT_EXT (tag 89) -- both arrive as
        // EtfTerm::Port after erly-etf decoding (the decoder widens legacy
        // tags to the canonical V4 shape).
        // OTP source: `erts/emulator/beam/external.c` `dec_term` tag 120/89.
        EtfTerm::Port(p) => {
            let dream_port = DreamPort::new(p.clone());
            Ok(Term::port(dream_port))
        }

        // EXPORT_EXT (tag 113) -- an external `fun M:F/A` reference. Built as an
        // external `FunClosure` with no environment; the interpreter dispatches
        // it by MFA at call time, so `fun_label` carries the `u32::MAX`
        // "resolve at call time" sentinel (mirrors the loader's literal-table
        // lowering in `dreamvm-ir::lower`). OTP source:
        // `erts/emulator/beam/external.c` `dec_term` EXPORT_EXT arm +
        // `erl_fun.h` (`is_external_fun`).
        EtfTerm::Export(e) => {
            let module = AtomIndex::pack(e.module.clone(), 0, 0);
            let function = AtomIndex::pack(e.function.clone(), 0, 0);
            Ok(Term::fun(FunClosure {
                module,
                function,
                arity: u32::from(e.arity),
                fun_label: u32::MAX,
                env: Vec::new(),
                index: 0,
                old_uniq: 0,
                new_uniq: None,
                kind: FunKind::External,
                creator: None,
            }))
        }

        // NEW_FUN_EXT (tag 112) -- a local closure. Carries the 16-byte MD5
        // `uniq`, the per-module `index`, the legacy `old_uniq`, the creator
        // pid, and the free-variable environment. `fun_label` is the
        // "resolve at call time" sentinel: an ETF-decoded fun has no entry
        // label until it is resolved against the loaded module's fun table
        // (OTP does this at call time via `erts_fun_entry_get_or_make_stub`).
        // NEW_FUN_EXT carries no function-name atom, so `function` mirrors
        // `module` as a placeholder until the entry is resolved -- the same
        // shape `dreamvm-ir::lower` produces for ETF-sourced funs.
        // OTP source: `erts/emulator/beam/external.c` `dec_term` NEW_FUN_EXT arm.
        EtfTerm::NewFun(f) => {
            let module = AtomIndex::pack(f.module.clone(), 0, 0);
            let function = module.clone();
            let env: Result<Vec<Term>, EtfError> = f
                .free_vars
                .iter()
                .map(|v| etf_to_dream_with(v, mk_atom))
                .collect();
            Ok(Term::fun(FunClosure {
                module,
                function,
                arity: u32::from(f.arity),
                fun_label: u32::MAX,
                env: env?,
                index: f.index,
                old_uniq: u32::try_from(f.old_uniq).unwrap_or(0),
                new_uniq: Some(Box::new(f.uniq)),
                kind: FunKind::Local,
                creator: Some(DreamPid::new(f.pid.clone())),
            }))
        }

        // RECORD_EXT (tag 67) -> a DREAM native record (OTP 29 typed records).
        // The wire form is fully self-describing (module, name, export flag, and
        // the field-name atoms + values in definition order), so a decoded
        // record needs no reference to the defining module's loaded definition --
        // exactly OTP's `binary_to_term` behaviour (external.c:5236 rebuilds the
        // ErtsRecordDefinition from the wire bytes, `erts_canonical_record_def`).
        // `erly_etf` decodes RECORD_EXT into `EtfTerm::NativeRecord` preserving
        // the definition field order; the DREAM instance mirrors that order.
        EtfTerm::NativeRecord(rec) => {
            let module = mk_atom(&rec.module)?;
            let name = mk_atom(&rec.name)?;
            let fields = rec
                .fields
                .iter()
                .map(|(fname, fval)| Ok((mk_atom(fname)?, etf_to_dream_with(fval, mk_atom)?)))
                .collect::<Result<Vec<_>, EtfError>>()?;
            Ok(Term::native_record(dreamvm_term::NativeRecord {
                module,
                name,
                is_exported: rec.is_exported,
                fields,
            }))
        }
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

/// Convert a `dreamvm_term::Term` to an `erly_etf::Term` for display purposes
/// (io:format `~p` / `~w`).
///
/// Identical to [`dream_to_etf_unindexed`] except that `Repr::Resource` terms
/// are converted to a synthetic `EtfTerm::Port` instead of returning an error.
///
/// ## OTP fidelity
///
/// In OTP, sockets and similar handles are ports and print as `#Port<0.N>`.
/// DREAM models them as `Repr::Resource` for internal reasons. When
/// `io_lib:format("~p", [Socket])` is called, the term must not raise badarg;
/// it should print as an OTP-shaped port. The pointer address of the resource's
/// `Arc` allocation provides a stable, unique port id.
///
/// OTP source for port printing: `lib/stdlib/src/io_lib.erl::write1/4`,
/// `is_port` guard -> `erlang:port_to_list(Term)` -> `"#Port<0.N>"`.
pub fn dream_to_etf_for_format(term: &Term) -> EtfTerm {
    dream_to_etf_display_inner(term)
}

/// Recursive helper for [`dream_to_etf_for_format`].
///
/// Mirrors `dream_to_etf_inner` but substitutes Resource terms with a synthetic
/// port. Every other arm delegates to `dream_to_etf_inner` for the leaves, and
/// recurses through `dream_to_etf_display_inner` for containers.
fn dream_to_etf_display_inner(term: &Term) -> EtfTerm {
    match term.view() {
        // Resource: synthesise a port whose id is the Arc pointer address.
        // The node atom "nonode@nohost" is OTP's standard local-node name
        // (the default when no -name/-sname is given).  creation = 0 matches
        // the local-encoding fast path (ADR 0012 / OTP erts_node_tabs.c).
        // OTP source: erl_printf_term.c PORT_DEF "#Port<channel_no.id>".
        ReprView::Resource(rref) => {
            let id = rref.as_ptr() as usize as u64;
            let node = ErlAtom::known("nonode@nohost");
            let port = ErlPort::new(node, id, 0);
            EtfTerm::Port(port)
        }

        // Containers: recurse via the display variant so nested resources are
        // handled too.
        ReprView::Tuple(elems) => {
            EtfTerm::Tuple(elems.iter().map(dream_to_etf_display_inner).collect())
        }
        ReprView::Cons(cell_h, cell_t) => {
            // Flatten the cons chain the same way dream_to_etf_inner does, but
            // recurse through the display variant.
            let mut elements = Vec::new();
            let mut head = cell_h;
            let mut tail = cell_t;
            loop {
                elements.push(dream_to_etf_display_inner(head));
                match tail.view() {
                    ReprView::Nil => {
                        return EtfTerm::List {
                            elements,
                            tail: Box::new(EtfTerm::Nil),
                        };
                    }
                    ReprView::Cons(h, t) => {
                        head = h;
                        tail = t;
                    }
                    _ => {
                        // Improper list: the tail becomes the ETF tail.
                        return EtfTerm::List {
                            elements,
                            tail: Box::new(dream_to_etf_display_inner(tail)),
                        };
                    }
                }
            }
        }
        ReprView::Map(sm) => {
            let pairs = sm
                .iter()
                .map(|(k, v)| (dream_to_etf_display_inner(k), dream_to_etf_display_inner(v)))
                .collect();
            EtfTerm::Map(pairs)
        }
        ReprView::HamtMap(hamt) => {
            let mut pairs: Vec<(&Term, &Term)> = hamt.iter().collect();
            pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            let converted = pairs
                .iter()
                .map(|(k, v)| (dream_to_etf_display_inner(k), dream_to_etf_display_inner(v)))
                .collect();
            EtfTerm::Map(converted)
        }

        // All other arms: delegate to the infallible standard conversion.
        // The only shapes dream_to_etf_inner can fail on are Resource (handled
        // above), NonValue, and MatchContext. Those two are internal sentinels
        // that never appear as user-supplied io:format args; fall through to the
        // standard path which will fail loudly if they do appear.
        _ => dream_to_etf_inner(term).unwrap_or_else(|_| {
            // NonValue / MatchContext: produce a recognisable atom placeholder
            // rather than panicking. These are internal sentinels and should
            // never reach a user-visible io:format call; the placeholder aids
            // debugging if they somehow do.
            let node = ErlAtom::known("nonode@nohost");
            EtfTerm::Port(ErlPort::new(node, 0, 0))
        }),
    }
}

fn dream_to_etf_inner(term: &Term) -> Result<EtfTerm, EtfError> {
    match term.view() {
        ReprView::Nil => Ok(EtfTerm::Nil),

        ReprView::Int(v) => {
            if (0..=255).contains(&v) {
                // DRIFT 1 fix: OTP emits SMALL_INTEGER_EXT (tag 97) for unsigned
                // bytes 0..=255; INTEGER_EXT (tag 98) only for the rest of
                // sint32. Emitting Integer here would diverge from OTP's
                // canonical wire shape.
                // OTP source: `external.c` SMALL_DEF -- `if ((Uint)val < 256)`.
                Ok(EtfTerm::SmallInteger(v as u8))
            } else if v >= i32::MIN as i64 && v <= i32::MAX as i64 {
                Ok(EtfTerm::Integer(v as i32))
            } else {
                // i64 value outside i32 range: encode as SMALL_BIG_EXT.
                // OTP encodes out-of-range integers as bignums on the wire.
                // OTP source: `external.c` `enc_term` INTEGER_EXT path falls
                // through to bignum encoding for values outside sint32 range.
                let n = NumBigInt::from(v);
                Ok(bigint_to_etf(&n))
            }
        }

        ReprView::Float(f) => {
            EtfFloat::try_from(f)
                .map(EtfTerm::Float)
                .map_err(|_| EtfError::UnsupportedTermShape {
                    reason: "non-finite float cannot be encoded in ETF",
                })
        }

        // The canonical atom carries the name directly (ADR 0004), so no
        // atom-table lookup is needed; `idx.atom()` is the authority.
        ReprView::Atom(idx) => Ok(EtfTerm::Atom(idx.atom().clone())),

        ReprView::Pid(p) => {
            let erl_pid = p.inner().clone();
            Ok(EtfTerm::Pid(erl_pid))
        }

        ReprView::Ref(r) => {
            let erl_ref: ErlRef = r.inner().clone();
            Ok(EtfTerm::Reference(erl_ref))
        }

        ReprView::Tuple(elems) => {
            let converted: Result<Vec<EtfTerm>, EtfError> =
                elems.iter().map(dream_to_etf_inner).collect();
            Ok(EtfTerm::Tuple(converted?))
        }

        ReprView::Cons(cell_h, cell_t) => {
            // Flatten the cons chain.
            let (head_terms, tail_term) = flatten_cons(cell_h, cell_t)?;
            Ok(EtfTerm::List {
                elements: head_terms,
                tail: Box::new(tail_term),
            })
        }

        ReprView::Binary(bytes) => Ok(EtfTerm::Binary(bytes.to_vec())),

        // A sub-byte bitstring encodes to BIT_BINARY_EXT (tag 77;
        // `EtfTerm::BitBinary`). `to_canonical_bytes` normalises the view to an
        // offset-0 buffer (`ceil(bit_len/8)` bytes, significant bits packed
        // MSB-first, trailing low bits zeroed) plus `tail_bits = bit_len % 8`.
        // That is exactly OTP's wire layout: e.g. `<<5:3>>` -> `([160], 3)`.
        // The canonical-repr invariant guarantees a `ReprView::BitBinary` is never
        // byte-aligned, so `tail_bits` is always in `1..=7` here and satisfies
        // erly-etf's `BitBinary::new` rule (`bits_in_last_byte` in `1..=8` for a
        // non-empty buffer). `BitBinary::new` is total over that range; the
        // `expect` documents the invariant rather than guarding a runtime case.
        // OTP source: `erts/emulator/beam/external.c` `enc_term` BIT_BINARY_EXT.
        ReprView::BitBinary(bb) => {
            let (bytes, tail_bits) = bb.to_canonical_bytes();
            let bit_bin = EtfBitBinary::new(bytes, tail_bits)
                .expect("canonical BitBinary has 1..=7 tail bits over a non-empty buffer");
            Ok(EtfTerm::BitBinary(bit_bin))
        }

        // MAP_EXT (tag 116). Each key/value is converted recursively. DREAM
        // stores map pairs in term-sorted key order; OTP does not guarantee a
        // particular order, so the pair order DREAM emits is a documented
        // BEAM-safe choice.
        // OTP source: `erts/emulator/beam/external.c` `enc_term` MAP_EXT arm.
        ReprView::Map(sm) => {
            let converted: Result<Vec<(EtfTerm, EtfTerm)>, EtfError> = sm
                .iter()
                .map(|(k, v)| Ok((dream_to_etf_inner(k)?, dream_to_etf_inner(v)?)))
                .collect();
            Ok(EtfTerm::Map(converted?))
        }
        ReprView::HamtMap(hamt) => {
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
        ReprView::BigInt(n) => Ok(bigint_to_etf(n)),

        // Encode as V4_PORT_EXT (tag 120). erly-etf's encoder emits
        // TAG_V4_PORT_EXT with node atom + u64 id + u32 creation.
        // OTP source: `erts/emulator/beam/external.c` `enc_term` port path.
        ReprView::Port(p) => {
            let erl_port: ErlPort = p.inner().clone();
            Ok(EtfTerm::Port(erl_port))
        }

        // OTP encodes external `fun M:F/A` references as EXPORT_EXT (tag 113)
        // and local closures as NEW_FUN_EXT (tag 112).
        // OTP source: erts/emulator/beam/external.c `enc_term` NEW_FUN_EXT /
        // EXPORT_EXT paths.
        ReprView::Fun(closure) => fun_to_etf(closure),

        // Resources are not ETF-serialisable. OTP raises an error if Erlang
        // code attempts to pass a resource through the external term format.
        // OTP source: erts_encode_ext in erts/emulator/beam/external.c returns
        // EXP_FAIL for the resource type.
        ReprView::Resource(_) => Err(EtfError::UnsupportedTermShape {
            reason: "Resource terms are not ETF-serialisable (OTP: not distributable)",
        }),

        ReprView::NonValue => Err(EtfError::UnsupportedTermShape {
            reason: "NonValue sentinel must never be serialised",
        }),

        // A binary match context is a transient internal interpreter value; it
        // never escapes the binary-matching opcode sequence and is never sent
        // over the distribution protocol. OTP's match context (ErlSubBits
        // flagged ERL_SUB_BITS_FLAGS_MATCH_CONTEXT) is likewise not a term that
        // can be ETF-encoded.
        ReprView::MatchContext(_) => Err(EtfError::UnsupportedTermShape {
            reason: "binary match context must never be serialised",
        }),

        // Native records (OTP 29 typed records) -> RECORD_EXT (tag 67). OTP's
        // wire layout (external.c:4002 `enc_term` RECORD_DEF arm) is: tag,
        // put_int32(field_count), is_exported byte, module atom, name atom, then
        // the field-name atoms in DEFINITION order, then the field values in the
        // same order. `erly_etf`'s `write_native_record` emits exactly that; the
        // canonical `AtomIndex` carries its `erly_symbols::Atom` (ADR 0004), so
        // module / name / field-name atoms read straight from the index.
        // DREAM's `NativeRecord.fields` are stored in definition order (built by
        // `put_record` creation from the `RecordDef`'s definition-ordered field
        // list), matching OTP's wire emission order byte-for-byte.
        ReprView::NativeRecord(rec) => {
            let fields = rec
                .fields
                .iter()
                .map(|(name, val)| Ok((name.atom().clone(), dream_to_etf_inner(val)?)))
                .collect::<Result<Vec<_>, EtfError>>()?;
            Ok(EtfTerm::NativeRecord(EtfNativeRecord {
                module: rec.module.atom().clone(),
                name: rec.name.atom().clone(),
                is_exported: rec.is_exported,
                fields,
            }))
        }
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

/// Encode a `FunClosure` to its ETF form: EXPORT_EXT for external `fun M:F/A`
/// references, NEW_FUN_EXT for local closures.
///
/// External funs need only module / function / arity, all of which the closure
/// carries, so they always encode. Local closures need the 16-byte MD5 `uniq`
/// (`FunClosure.new_uniq`) and the creator pid (`FunClosure.creator`) for a
/// faithful NEW_FUN_EXT; a closure missing either cannot be encoded without
/// fabricating identity bytes, which would make the re-decoded fun fail to
/// match the loaded module's fun entry on the receiving node, so we return an
/// error rather than emit a divergent term.
///
/// OTP source: `erts/emulator/beam/external.c` `enc_term` NEW_FUN_EXT /
/// EXPORT_EXT paths; `erl_fun.c` (the `uniq` MD5 is the fun-entry identity key).
fn fun_to_etf(closure: &FunClosure) -> Result<EtfTerm, EtfError> {
    // OTP caps function arity at 255 and encodes it in a single byte on both
    // the EXPORT_EXT and NEW_FUN_EXT wire shapes.
    let arity = u8::try_from(closure.arity).map_err(|_| EtfError::UnsupportedTermShape {
        reason: "fun arity exceeds the 255 ETF wire limit",
    })?;

    match closure.kind {
        FunKind::External => Ok(EtfTerm::Export(EtfExport {
            module: closure.module.atom().clone(),
            function: closure.function.atom().clone(),
            arity,
        })),
        FunKind::Local => {
            let uniq = closure
                .new_uniq
                .as_ref()
                .ok_or(EtfError::UnsupportedTermShape {
                    reason: "local fun cannot be ETF-encoded without its 16-byte MD5 uniq",
                })?;
            let creator = closure
                .creator
                .as_ref()
                .ok_or(EtfError::UnsupportedTermShape {
                    reason: "local fun cannot be ETF-encoded without its creator pid",
                })?;
            let free_vars: Result<Vec<EtfTerm>, EtfError> =
                closure.env.iter().map(dream_to_etf_inner).collect();
            Ok(EtfTerm::NewFun(EtfNewFun {
                // The encoder recomputes `size` from the body, so 0 is fine.
                size: 0,
                arity,
                uniq: **uniq,
                index: closure.index,
                module: closure.module.atom().clone(),
                // OTP emits OldIndex / OldUniq through encode_small; DREAM keeps
                // `index` and `old_uniq` as the source of those legacy fields.
                old_index: i32::try_from(closure.index).unwrap_or(0),
                old_uniq: i32::try_from(closure.old_uniq).unwrap_or(0),
                pid: creator.inner().clone(),
                free_vars: free_vars?,
            }))
        }
    }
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
        match current_tail.view() {
            ReprView::Cons(cell_h, cell_t) => {
                heads.push(dream_to_etf_inner(cell_h)?);
                current_tail = cell_t;
            }
            ReprView::Nil => {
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
    use dreamvm_term::{ReprView, Term};

    fn atom_table() -> AtomTable {
        AtomTable::default()
    }

    #[test]
    fn nil_round_trips() {
        let at = atom_table();
        let etf = EtfTerm::Nil;
        let dream = etf_to_dream(&etf, &at).unwrap();
        assert!(matches!(dream.view(), ReprView::Nil));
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
        assert!(matches!(dream.view(), ReprView::Int(4242)));
        let back = dream_to_etf(&dream, &at).unwrap();
        assert!(matches!(back, EtfTerm::Integer(4242)));
    }

    #[test]
    fn small_integer_converts() {
        let at = atom_table();
        let etf = EtfTerm::SmallInteger(7);
        let dream = etf_to_dream(&etf, &at).unwrap();
        assert!(matches!(dream.view(), ReprView::Int(7)));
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
        let ReprView::Atom(idx) = dream.view() else {
            panic!("expected Atom repr");
        };
        assert_eq!(idx.atom().as_str(), "hello");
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
        let dream_in = make_map(vec![(Term::atom_indexed(k), Term::from(42i64))]);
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

    /// Sub-byte bitstring round-trips via BIT_BINARY_EXT (tag 77):
    /// `Repr::BitBinary` <-> `EtfTerm::BitBinary`.
    ///
    /// The 3-bit value `<<5:3>>` stores its significant bits MSB-first in the
    /// single backing byte: bits `101` left-aligned = `0b1010_0000` = 160. The
    /// ETF wire form carries `(bytes=[160], bits_in_last_byte=3)`. OTP probed
    /// (29.0.1): `term_to_binary(<<5:3>>)` = `<<131,77,0,0,0,1,3,160>>`.
    ///
    /// OTP source: `erts/emulator/beam/external.c` BIT_BINARY_EXT enc/dec;
    /// `external.h` `BIT_BINARY_EXT` (tag 77).
    #[test]
    fn sub_byte_bitstring_round_trips() {
        use std::sync::Arc;
        let at = atom_table();
        // <<5:3>>: 3 significant bits, value 5 = 0b101, stored MSB-first as 0xA0.
        let data: Arc<[u8]> = Arc::from([0b1010_0000u8].as_slice());
        let dream_in = Term::bitstring(data, 0, 3);
        // Canonical-repr invariant: a 3-bit value is genuinely sub-byte.
        assert!(dream_in.as_bit_binary().is_some(), "got {dream_in:?}");

        // DREAM -> ETF: tag 77 with the canonical (bytes, bits_in_last_byte).
        let etf = dream_to_etf(&dream_in, &at).unwrap();
        let EtfTerm::BitBinary(ref bb) = etf else {
            panic!("expected EtfTerm::BitBinary, got {etf:?}");
        };
        assert_eq!(bb.bytes(), &[0b1010_0000u8]);
        assert_eq!(bb.bits_in_last_byte(), 3);

        // ETF -> DREAM: back to the same sub-byte value.
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        assert_eq!(dream_in, dream_out, "tag-77 round-trip preserves value");
    }

    /// A multi-byte sub-byte bitstring (`<<0:9>>`: one full byte + 1 bit)
    /// round-trips. OTP probed: `term_to_binary(<<0:9>>)` =
    /// `<<131,77,0,0,0,2,1,0,0>>` (Len=2 bytes, bits=1, data=[0,0]).
    #[test]
    fn multi_byte_sub_byte_bitstring_round_trips() {
        use std::sync::Arc;
        let at = atom_table();
        // <<0:9>>: 9 zero bits across 2 bytes, last byte carries 1 bit.
        let data: Arc<[u8]> = Arc::from([0u8, 0u8].as_slice());
        let dream_in = Term::bitstring(data, 0, 9);
        assert!(dream_in.as_bit_binary().is_some(), "got {dream_in:?}");
        let etf = dream_to_etf(&dream_in, &at).unwrap();
        let EtfTerm::BitBinary(ref bb) = etf else {
            panic!("expected EtfTerm::BitBinary, got {etf:?}");
        };
        assert_eq!(bb.bytes().len(), 2);
        assert_eq!(bb.bits_in_last_byte(), 1);
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        assert_eq!(dream_in, dream_out);
    }

    /// A byte-aligned value never reaches tag 77: the canonical-repr invariant
    /// demotes it to `Repr::Binary`, which encodes as BINARY_EXT (tag 109).
    /// OTP probed: `term_to_binary(<<255:8>>)` = `<<131,109,0,0,0,1,255>>`.
    #[test]
    fn byte_aligned_value_does_not_reach_bit_binary() {
        let at = atom_table();
        let dream = Term::binary(vec![255]);
        let etf = dream_to_etf(&dream, &at).unwrap();
        assert!(
            matches!(etf, EtfTerm::Binary(_)),
            "byte-aligned encodes as BINARY_EXT, got {etf:?}"
        );
    }

    #[test]
    fn nonvalue_encoding_returns_error() {
        let at = atom_table();
        let nv = Term::NON_VALUE;
        assert!(matches!(
            dream_to_etf(&nv, &at),
            Err(EtfError::UnsupportedTermShape { .. })
        ));
    }

    /// A native record (OTP 29 typed records) round-trips DREAM -> ETF -> DREAM
    /// through the RECORD_EXT (tag 67) codec: module, name, export flag, and the
    /// definition-ordered `(field_name, value)` pairs are all preserved.
    #[test]
    fn native_record_round_trips_dream_etf_dream() {
        let at = atom_table();
        let mk_idx = |n: &str| AtomIndex::pack(ErlAtom::from_utf8(n.as_bytes()).unwrap(), 0, 0);
        let original = Term::native_record(dreamvm_term::NativeRecord {
            module: mk_idx("xrec_defs"),
            name: mk_idx("vec"),
            is_exported: true,
            fields: vec![
                (mk_idx("x"), Term::int(11)),
                (mk_idx("y"), Term::int(22)),
                (mk_idx("z"), Term::int(100)),
            ],
        });

        // DREAM -> ETF: must build an EtfTerm::NativeRecord (not an error).
        let etf = dream_to_etf(&original, &at).expect("record encodes to RECORD_EXT");
        let EtfTerm::NativeRecord(ref er) = etf else {
            panic!("expected EtfTerm::NativeRecord, got {etf:?}");
        };
        assert_eq!(er.module.as_str(), "xrec_defs");
        assert_eq!(er.name.as_str(), "vec");
        assert!(er.is_exported);
        let field_names: Vec<&str> = er.fields.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(field_names, ["x", "y", "z"], "definition order preserved");

        // ETF -> DREAM: reconstruct an equal native record.
        let back = etf_to_dream(&etf, &at).expect("RECORD_EXT decodes to a native record");
        assert_eq!(back, original, "record survives the ETF round-trip");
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
        let ReprView::Port(dp) = dream.view() else {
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

    /// External `fun M:F/A` round-trips via EXPORT_EXT (tag 113).
    ///
    /// OTP encodes `fun erlang:length/1` as EXPORT_EXT and decodes it back to
    /// an external fun. DREAM must do the same; before this fix the encoder
    /// rejected every `Repr::Fun`.
    ///
    /// OTP source: `erts/emulator/beam/external.c` `enc_term` / `dec_term`
    /// EXPORT_EXT arms.
    #[test]
    fn external_fun_round_trips() {
        let at = atom_table();
        let module = AtomIndex::pack(ErlAtom::from_utf8(b"erlang").unwrap(), 0, 0);
        let function = AtomIndex::pack(ErlAtom::from_utf8(b"length").unwrap(), 0, 0);
        let dream_in = Term::fun(FunClosure {
            module,
            function,
            arity: 1,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        });

        let etf = dream_to_etf(&dream_in, &at).unwrap();
        assert!(matches!(etf, EtfTerm::Export(_)), "got {etf:?}");
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        let ReprView::Fun(c) = dream_out.view() else {
            panic!("expected Repr::Fun, got {dream_out:?}");
        };
        assert_eq!(c.module.atom().as_str(), "erlang");
        assert_eq!(c.function.atom().as_str(), "length");
        assert_eq!(c.arity, 1);
        assert_eq!(c.kind, FunKind::External);
    }

    /// Local closure round-trips via NEW_FUN_EXT (tag 112) when it carries the
    /// 16-byte MD5 `uniq` and the creator pid.
    ///
    /// OTP source: `erts/emulator/beam/external.c` `enc_term` / `dec_term`
    /// NEW_FUN_EXT arms.
    #[test]
    fn local_fun_round_trips() {
        let at = atom_table();
        let module = AtomIndex::pack(ErlAtom::from_utf8(b"mymod").unwrap(), 0, 0);
        let creator = DreamPid::new(erly_symbols::Pid::new(
            ErlAtom::from_utf8(b"nonode@nohost").unwrap(),
            7,
            0,
            0,
        ));
        let dream_in = Term::fun(FunClosure {
            module: module.clone(),
            function: module,
            arity: 0,
            fun_label: u32::MAX,
            env: vec![Term::from(42i64)],
            index: 3,
            old_uniq: 99,
            new_uniq: Some(Box::new([0xABu8; 16])),
            kind: FunKind::Local,
            creator: Some(creator),
        });

        let etf = dream_to_etf(&dream_in, &at).unwrap();
        assert!(matches!(etf, EtfTerm::NewFun(_)), "got {etf:?}");
        let dream_out = etf_to_dream(&etf, &at).unwrap();
        let ReprView::Fun(c) = dream_out.view() else {
            panic!("expected Repr::Fun, got {dream_out:?}");
        };
        assert_eq!(c.module.atom().as_str(), "mymod");
        assert_eq!(c.arity, 0);
        assert_eq!(c.index, 3);
        assert_eq!(c.kind, FunKind::Local);
        assert_eq!(c.new_uniq.as_deref(), Some(&[0xABu8; 16]));
        assert_eq!(c.env, vec![Term::from(42i64)]);
    }

    /// A local closure missing its MD5 `uniq` cannot be encoded: NEW_FUN_EXT
    /// needs the digest and DREAM must not fabricate it.
    #[test]
    fn local_fun_without_uniq_is_error() {
        let at = atom_table();
        let module = AtomIndex::pack(ErlAtom::from_utf8(b"mymod").unwrap(), 0, 0);
        let dream_in = Term::fun(FunClosure {
            module: module.clone(),
            function: module,
            arity: 0,
            fun_label: u32::MAX,
            env: Vec::new(),
            index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        });
        assert!(matches!(
            dream_to_etf(&dream_in, &at),
            Err(EtfError::UnsupportedTermShape { .. })
        ));
    }
}
