//! Term converter for the pg BIF surface.
//!
//! Converts the subset of `dreamvm_term::Term` needed to construct pg BIF
//! arguments (`Scope` atom, `Group` arbitrary term) and decode pg BIF results
//! (pid lists, group-name lists).
//!
//! This is not a general-purpose DREAM-to-ETF converter; that lives in
//! `dreamvm-distribution::term_conv`. It covers only the group-name argument
//! shapes and the pid/group-name result shapes the pg BIF surface needs. OTP
//! defines `-type group() :: term()`, so any encodable term is a valid group
//! name; in practice Phoenix.PubSub uses atom or binary names.
//!
//! ## Supported shapes (dream -> etf)
//!
//! - `Repr::Nil` -> `Term::Nil`
//! - `Repr::Int(i64)` -> `Term::Integer`, or `Term::BigInt` out of i32 range
//! - `Repr::BigInt` -> `Term::BigInt` (SMALL_BIG_EXT / LARGE_BIG_EXT)
//! - `Repr::Float` -> `Term::Float` (NEW_FLOAT_EXT; non-finite is an error)
//! - `Repr::Atom(AtomIndex)` -> `Term::Atom`
//! - `Repr::Binary(Vec<u8>)` -> `Term::Binary`
//! - `Repr::Tuple(Vec<Term>)` -> `Term::Tuple`
//! - `Repr::Cons(Box<(Term, Term)>)` -> `Term::List`
//! - `Repr::Map` -> `Term::Map` (MAP_EXT)
//! - `Repr::Pid(Pid)` -> `Term::Pid`
//! - `Repr::Ref(Ref)` -> `Term::Reference` (NEWER_REFERENCE_EXT)
//! - `Repr::Port(Port)` -> `Term::Port` (V4_PORT_EXT)
//!
//! `Repr::Fun` is an error: NEW_FUN_EXT requires an MD5 `uniq` and creator pid
//! that `FunClosure` does not carry, so no correct encoding exists and a
//! synthesized one would diverge from OTP. `Repr::Resource` and `Repr::NonValue`
//! are DREAM-internal with no OTP ETF representation. All three raise
//! [`PgBifError::UnsupportedGroupShape`].
//!
//! ## Supported shapes (etf -> dream, result conversion)
//!
//! The decode path mirrors the encode path: every shape
//! [`dream_to_etf_group`] emits decodes back, so a group key survives a
//! `which_groups/1` / `monitor_scope/1` round-trip.
//!
//! - `Term::Nil` -> `Repr::Nil`
//! - `Term::{SmallInteger,Integer}` / `Term::BigInt` -> `Repr::Int` / `BigInt`
//! - `Term::Float` -> `Repr::Float`
//! - `Term::Atom(Atom)` -> `Repr::Atom(AtomIndex)` via atom table lookup/intern
//! - `Term::Binary` -> `Repr::Binary`
//! - `Term::Pid(Pid)` -> `Repr::Pid(dreamvm_term::Pid)`
//! - `Term::Port(Port)` -> `Repr::Port(dreamvm_term::Port)`
//! - `Term::Reference(Ref)` -> `Repr::Ref(dreamvm_term::Ref)`
//! - `Term::Tuple` -> `Repr::Tuple`
//! - `Term::List { elements, tail }` -> proper/improper list as a `Cons` chain
//! - `Term::Map` -> a DREAM map via `Term::map_from_pairs` (canonical key order)
//!
//! Used for `which_groups` results (list of group-name terms) and for building
//! the pid-list result from `get_members` / `get_local_members`.

use dreamvm_atom_table::AtomTable;
use dreamvm_term::{AtomIndex, Pid as DreamPid, Ref as DreamRef, ReprView, Term, VmIdentityDomain};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom as ErlAtom, Pid as ErlPid, Ref as ErlRef};

use crate::error::PgBifError;

// ---------------------------------------------------------------------------
// dream_to_etf_group: DREAM Term -> erly_etf::Term (group argument)
// ---------------------------------------------------------------------------

/// Convert a DREAM `Term` to an `erly_etf::Term` for use as a pg group name.
///
/// Covers atoms, integers, binaries, tuples, lists, and pids: the shapes that
/// appear as group names in practice (Phoenix.PubSub uses binaries and atoms).
///
/// # Errors
///
/// Returns `Err(PgBifError::UnsupportedGroupShape)` for shapes the converter
/// does not encode (funs, resources, non-values, match contexts, bit binaries,
/// native records).
pub fn dream_to_etf_group(term: &Term) -> Result<EtfTerm, PgBifError> {
    match term.view() {
        ReprView::Nil => Ok(EtfTerm::Nil),

        ReprView::Int(n) => {
            if let Ok(s) = i32::try_from(n) {
                Ok(EtfTerm::Integer(s))
            } else {
                // Represent as a BigInt in ETF for values outside i32.
                // erly_etf::BigInt is little-endian base-256 magnitude + sign.
                let (sign_etf, magnitude) = if n < 0 {
                    let magnitude = n.unsigned_abs().to_le_bytes();
                    let trimmed: Vec<u8> = magnitude
                        .iter()
                        .rev()
                        .skip_while(|&&b| b == 0)
                        .copied()
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    (erly_etf::Sign::Negative, trimmed)
                } else {
                    let bytes = n.to_le_bytes();
                    let trimmed: Vec<u8> = bytes
                        .iter()
                        .rev()
                        .skip_while(|&&b| b == 0)
                        .copied()
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    (erly_etf::Sign::Positive, trimmed)
                };
                Ok(EtfTerm::BigInt(erly_etf::BigInt {
                    sign: sign_etf,
                    digits: magnitude,
                }))
            }
        }

        ReprView::Atom(idx) => {
            let atom = idx.atom().clone();
            Ok(EtfTerm::Atom(atom))
        }

        ReprView::Binary(bytes) => Ok(EtfTerm::Binary(bytes.to_vec())),

        ReprView::Tuple(elems) => {
            let converted: Result<Vec<EtfTerm>, PgBifError> =
                elems.iter().map(dream_to_etf_group).collect();
            Ok(EtfTerm::Tuple(converted?))
        }

        ReprView::Cons(_, _) => {
            // Flatten the cons chain into elements + tail for EtfTerm::List.
            let mut elems = Vec::new();
            let mut cursor: &Term = term;
            loop {
                match cursor.view() {
                    ReprView::Cons(c_h, c_t) => {
                        elems.push(dream_to_etf_group(c_h)?);
                        cursor = c_t;
                    }
                    ReprView::Nil => {
                        return Ok(EtfTerm::List {
                            elements: elems,
                            tail: Box::new(EtfTerm::Nil),
                        });
                    }
                    _ => {
                        // Improper list: encode the non-Nil, non-Cons tail directly.
                        // `cursor` is the tail term; it matches neither Nil nor Cons.
                        let tail = dream_to_etf_group(cursor)?;
                        return Ok(EtfTerm::List {
                            elements: elems,
                            tail: Box::new(tail),
                        });
                    }
                }
            }
        }

        ReprView::Pid(p) => Ok(EtfTerm::Pid(p.to_erly())),

        // OTP defines `-type group() :: term()` (`pg.erl` line 168): any term
        // is a valid group name. The shapes below have no `is_atom`/`is_*`
        // guard at the pg layer and are valid ETS keys, so DREAM must encode
        // them rather than rejecting with badarg.

        // NEW_FLOAT_EXT (tag 70). `EtfFloat::try_from` rejects NaN/Infinity,
        // which OTP's term graph never produces; a non-finite ReprView::Float is a
        // DREAM-internal anomaly with no faithful ETF encoding, so it stays an
        // error. OTP source: `external.c` enc_term NEW_FLOAT_EXT arm.
        ReprView::Float(f) => erly_etf::EtfFloat::try_from(f)
            .map(EtfTerm::Float)
            .map_err(|_| PgBifError::UnsupportedGroupShape("non-finite Float")),

        // SMALL_BIG_EXT (tag 110) / LARGE_BIG_EXT (tag 111): sign byte plus
        // little-endian base-256 magnitude. erly-etf selects the tag by digit
        // count at encode time. OTP source: `external.c` enc_big.
        ReprView::BigInt(n) => Ok(num_bigint_to_etf(n)),

        // NEWER_REFERENCE_EXT (tag 90). The canonical `erly_symbols::Ref` is
        // carried verbatim (ADR 0004).
        ReprView::Ref(r) => Ok(EtfTerm::Reference(r.to_erly())),

        // V4_PORT_EXT (tag 120). The canonical `erly_symbols::Port` carried
        // verbatim (ADR 0004).
        ReprView::Port(p) => Ok(EtfTerm::Port(p.to_erly())),

        // MAP_EXT (tag 116). Keys and values converted recursively. DREAM
        // stores map pairs in term-sorted key order; OTP's map iteration order
        // is implementation-defined, so the emitted pair order is a documented
        // BEAM-safe choice. OTP source: `external.c` enc_term MAP_EXT arm.
        ReprView::Map(sm) => {
            let converted: Result<Vec<(EtfTerm, EtfTerm)>, PgBifError> = sm
                .iter()
                .map(|(k, v)| Ok((dream_to_etf_group(k)?, dream_to_etf_group(v)?)))
                .collect();
            Ok(EtfTerm::Map(converted?))
        }
        ReprView::HamtMap(hamt) => {
            // Large map: encode in sorted-key order for deterministic ETF output.
            let mut pairs: Vec<(&Term, &Term)> = hamt.iter().collect();
            pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            let converted: Result<Vec<(EtfTerm, EtfTerm)>, PgBifError> = pairs
                .iter()
                .map(|(k, v)| Ok((dream_to_etf_group(k)?, dream_to_etf_group(v)?)))
                .collect();
            Ok(EtfTerm::Map(converted?))
        }

        // Funs are not faithfully ETF-encodable from DREAM's representation:
        // NEW_FUN_EXT carries a 16-byte MD5 `uniq` over the compiled fun body
        // and the creator pid (`external.c` enc_term NEW_FUN_EXT; erly-etf
        // `write_new_fun`), neither of which `FunClosure` tracks. Fabricating
        // them would emit bytes that diverge from C BEAM for the same fun, a
        // silent BEAM-compat violation. A fun group name is exotic in practice
        // (Phoenix.PubSub uses atoms/binaries), so this stays an error rather
        // than a fabricated encoding.
        ReprView::Fun(_) => Err(PgBifError::UnsupportedGroupShape("Fun")),

        // Resources are DREAM-internal (NIF-style opaque handles) with no OTP
        // ETF representation -- OTP's `erts_encode_ext` fails on them too.
        ReprView::Resource(_) => Err(PgBifError::UnsupportedGroupShape("Resource")),

        // NonValue is an internal sentinel and must never be serialised.
        ReprView::NonValue => Err(PgBifError::UnsupportedGroupShape("NonValue")),

        // A binary match context is a transient internal interpreter value and
        // must never be serialised.
        ReprView::MatchContext(_) => Err(PgBifError::UnsupportedGroupShape("MatchContext")),

        // A sub-byte bitstring group name is encodable as BIT_BINARY_EXT
        // (tag 77); wiring that path is bit-binary chunk 5 (the ETF consumer-
        // surface sweep). The canonical-repr invariant means no sub-byte
        // BitBinary can exist as of chunk 1, so this is unreachable; it returns
        // the same shaped error as the other not-yet-encoded shapes until
        // chunk 5 lands.
        ReprView::BitBinary(_) => Err(PgBifError::UnsupportedGroupShape("BitBinary")),
        // Native records (OTP 29 typed records) are not `pg`-group-encodable.
        ReprView::NativeRecord(_) => Err(PgBifError::UnsupportedGroupShape("NativeRecord")),
    }
}

/// Convert a `num_bigint::BigInt` to an `erly_etf::Term::BigInt`.
///
/// erly-etf's encoder selects SMALL_BIG_EXT (tag 110) when the digit count
/// fits in u8, else LARGE_BIG_EXT (tag 111); the body is a sign byte plus
/// little-endian base-256 magnitude in both cases.
fn num_bigint_to_etf(n: &num_bigint::BigInt) -> EtfTerm {
    use num_bigint::Sign as NumSign;
    let (sign, bytes) = n.to_bytes_le();
    let etf_sign = match sign {
        NumSign::Minus => erly_etf::Sign::Negative,
        // Plus and NoSign (zero) are both positive on the wire.
        NumSign::Plus | NumSign::NoSign => erly_etf::Sign::Positive,
    };
    EtfTerm::BigInt(erly_etf::BigInt {
        sign: etf_sign,
        digits: bytes,
    })
}

// ---------------------------------------------------------------------------
// etf_pids_to_dream_list: Vec<ErlPid> -> DREAM list of Pid terms
// ---------------------------------------------------------------------------

/// Convert a `Vec<erly_symbols::Pid>` (as returned by `PgClient::get_members`
/// and `get_local_members`) into a proper DREAM `Term` list.
///
/// Returns `Term::nil()` for an empty slice.
pub fn etf_pids_to_dream_list(pids: Vec<ErlPid>) -> Term {
    // Build proper list as a right-folded Cons chain.
    let mut acc = Term::nil();
    for pid in pids.into_iter().rev() {
        let head = Term::pid(DreamPid::external(pid));
        acc = Term::cons(head, acc);
    }
    acc
}

pub(crate) fn etf_pids_to_dream_list_in_domain(
    pids: Vec<ErlPid>,
    identity_domain: &VmIdentityDomain,
) -> Result<Term, PgBifError> {
    let mut acc = Term::nil();
    for pid in pids.into_iter().rev() {
        let pid = identity_domain
            .classify_pid(pid, None)
            .map_err(|_| PgBifError::UnsupportedGroupShape("invalid Pid identity"))?;
        acc = Term::cons(Term::pid(pid), acc);
    }
    Ok(acc)
}

// ---------------------------------------------------------------------------
// etf_groups_to_dream_list: Vec<EtfTerm> -> DREAM list of group-name terms
// ---------------------------------------------------------------------------

/// Convert a `Vec<erly_etf::Term>` (as returned by `PgClient::which_groups`)
/// into a proper DREAM `Term` list.
///
/// Each element is converted from ETF to DREAM. Atoms are interned into the
/// provided `AtomTable`.
///
/// # Errors
///
/// Returns `Err(PgBifError)` on conversion failure (an unsupported group shape
/// or a full atom table).
pub fn etf_groups_to_dream_list(
    groups: Vec<EtfTerm>,
    atom_table: &AtomTable,
) -> Result<Term, PgBifError> {
    let mut dream_groups = Vec::with_capacity(groups.len());
    for g in groups {
        dream_groups.push(etf_to_dream_group_in(&g, atom_table, None)?);
    }
    let mut acc = Term::nil();
    for g in dream_groups.into_iter().rev() {
        acc = Term::cons(g, acc);
    }
    Ok(acc)
}

pub(crate) fn etf_groups_to_dream_list_in_domain(
    groups: Vec<EtfTerm>,
    atom_table: &AtomTable,
    identity_domain: &VmIdentityDomain,
) -> Result<Term, PgBifError> {
    let mut acc = Term::nil();
    for group in groups.into_iter().rev() {
        acc = Term::cons(
            etf_to_dream_group_in(&group, atom_table, Some(identity_domain))?,
            acc,
        );
    }
    Ok(acc)
}

/// Convert a single `erly_etf::Term` group name to a `dreamvm_term::Term`.
///
/// The inverse of [`dream_to_etf_group`]: every shape the encoder emits decodes
/// here, so a group key survives the round-trip. `Fun` / `Export` group keys
/// are the one gap (NEW_FUN_EXT decode is not supported); they raise
/// [`PgBifError::UnsupportedGroupShape`].
pub(crate) fn etf_to_dream_group_in_domain(
    etf: &EtfTerm,
    atom_table: &AtomTable,
    identity_domain: &VmIdentityDomain,
) -> Result<Term, PgBifError> {
    etf_to_dream_group_in(etf, atom_table, Some(identity_domain))
}

fn etf_to_dream_group_in(
    etf: &EtfTerm,
    atom_table: &AtomTable,
    identity_domain: Option<&VmIdentityDomain>,
) -> Result<Term, PgBifError> {
    match etf {
        EtfTerm::Nil => Ok(Term::nil()),

        EtfTerm::SmallInteger(n) => Ok(Term::int(*n as i64)),

        EtfTerm::Integer(n) => Ok(Term::int(*n as i64)),

        EtfTerm::Atom(a) => {
            let idx = intern_atom(a, atom_table)?;
            Ok(Term::atom_indexed(idx))
        }

        EtfTerm::Binary(bytes) => Ok(Term::binary(bytes.clone())),

        EtfTerm::Pid(p) => Ok(Term::pid(match identity_domain {
            Some(domain) => domain
                .classify_pid(p.clone(), None)
                .map_err(|_| PgBifError::UnsupportedGroupShape("invalid Pid identity"))?,
            None => DreamPid::external(p.clone()),
        })),

        EtfTerm::Tuple(elems) => {
            let converted: Result<Vec<Term>, PgBifError> = elems
                .iter()
                .map(|e| etf_to_dream_group_in(e, atom_table, identity_domain))
                .collect();
            Ok(Term::tuple(converted?))
        }

        EtfTerm::List { elements, tail } => {
            let tail_term = etf_to_dream_group_in(tail, atom_table, identity_domain)?;
            let head_terms: Result<Vec<Term>, PgBifError> = elements
                .iter()
                .map(|e| etf_to_dream_group_in(e, atom_table, identity_domain))
                .collect();
            let mut result = tail_term;
            for h in head_terms?.into_iter().rev() {
                result = Term::cons(h, result);
            }
            Ok(result)
        }

        EtfTerm::Float(f) => Ok(Term::float(f.value())),

        EtfTerm::BigInt(b) => {
            use num_bigint::{BigInt, Sign};
            let sign = match b.sign {
                erly_etf::Sign::Positive => Sign::Plus,
                erly_etf::Sign::Negative => Sign::Minus,
            };
            let n = BigInt::from_bytes_le(sign, &b.digits);
            // Demote to Int when the value fits in i64, matching OTP's
            // small-integer normalisation. Term::bigint_or_int enforces the
            // invariant that Repr::BigInt only holds values outside i64 range.
            // OTP source: `external.c` dec_term tag 110, IS_SSMALL check.
            Ok(Term::bigint_or_int(n))
        }

        EtfTerm::Reference(r) => Ok(Term::reference(match identity_domain {
            Some(domain) => domain
                .classify_ref(r.clone(), None)
                .map_err(|_| PgBifError::UnsupportedGroupShape("invalid Reference identity"))?,
            None => DreamRef::external(r.clone()),
        })),

        // V4_PORT_EXT (tag 120) -> Repr::Port. The encode path emits ports for
        // `Repr::Port` group keys, so the decode path must rebuild them or a
        // port group key would be lost from `which_groups/1` / `monitor_scope/1`.
        EtfTerm::Port(p) => Ok(Term::port(match identity_domain {
            Some(domain) => domain
                .classify_port(p.clone(), None)
                .map_err(|_| PgBifError::UnsupportedGroupShape("invalid Port identity"))?,
            None => dreamvm_term::Port::external(p.clone()),
        })),

        // MAP_EXT (tag 116) -> a DREAM map. Keys and values decode recursively;
        // `Term::map_from_pairs` re-imposes DREAM's term-sorted key order (the
        // same canonical order the encode path reads from), so a map group key
        // round-trips. OTP returns map group keys verbatim from `which_groups/1`
        // (`pg.erl` `-type group() :: term().`).
        EtfTerm::Map(pairs) => {
            let mut converted = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                converted.push((
                    etf_to_dream_group_in(k, atom_table, identity_domain)?,
                    etf_to_dream_group_in(v, atom_table, identity_domain)?,
                ));
            }
            Ok(Term::map_from_pairs(converted))
        }

        _ => Err(PgBifError::UnsupportedGroupShape(
            "unsupported ETF group shape",
        )),
    }
}

/// Intern an `erly_symbols::Atom` into the DREAM atom table.
///
/// # Errors
///
/// Returns `Err(PgBifError::AtomTableFull)` if the atom table is at capacity.
pub fn intern_atom(atom: &ErlAtom, atom_table: &AtomTable) -> Result<AtomIndex, PgBifError> {
    atom_table
        .intern(atom.as_str())
        .map_err(|_| PgBifError::AtomTableFull)
}

// ---------------------------------------------------------------------------
// scope_atom: extract scope atom from a DREAM Term
// ---------------------------------------------------------------------------

/// Extract the `erly_symbols::Atom` from a DREAM `Term` expected to be an atom
/// (the `Scope` argument to all pg BIFs).
///
/// # Errors
///
/// Returns `Err(PgBifError::ScopeNotAtom)` if the term is not `Repr::Atom`. The
/// pg scope is always an atom per OTP's `pg` function specs
/// (`Scope :: atom()`).
pub fn extract_scope_atom(scope: &Term) -> Result<ErlAtom, PgBifError> {
    match scope.view() {
        ReprView::Atom(idx) => Ok(idx.atom().clone()),
        _ => Err(PgBifError::ScopeNotAtom),
    }
}

/// Extract the scope atom, or `None` when the term is not an atom.
///
/// `pg:get_members/2` and `pg:get_local_members/2` carry no `is_atom(Scope)`
/// guard. In OTP a non-atom Scope makes `ets:lookup_element` raise
/// `error:badarg`, which the surrounding `try`/`catch` swallows, yielding `[]`.
/// DREAM mirrors that: a non-atom Scope is not an error, it just means "no such
/// table", so the dispatch arm returns `[]` rather than raising.
/// `pg:which_groups/1` does not use this helper; it has a clause guard and
/// raises `function_clause`.
pub fn scope_atom_opt(scope: &Term) -> Option<ErlAtom> {
    match scope.view() {
        ReprView::Atom(idx) => Some(idx.atom().clone()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Host-side BIF helpers (v0.5 C7): pid / pid-list / ref extraction
// ---------------------------------------------------------------------------

/// Extract a single `erly_symbols::Pid` from a DREAM `Term` expected to be a
/// pid.
///
/// Used outside the `join`/`leave` argument path (which has its own
/// `{nolocal, _}` / `function_clause` shaping via [`extract_pids`]).
///
/// # Errors
///
/// Returns `Err(PgBifError::NotAPid)` (which maps to `error:badarg`) for any
/// non-pid term.
pub fn extract_pid(term: &Term) -> Result<ErlPid, PgBifError> {
    match term.view() {
        ReprView::Pid(p) => Ok(p.to_erly()),
        _ => Err(PgBifError::NotAPid),
    }
}

/// Extract the `pid() | [pid()]` argument of `pg:join/3` / `pg:leave/3` into a
/// `Vec<DreamPid>`, shaping the OTP error classes the head guard and
/// `ensure_local/1` produce, validating locality against `self_node` in list
/// order (the order OTP's `ensure_local` `lists:foreach` walks):
///
/// - a bare pid that is local widens to a one-element vector; a proper list of
///   local pids maps element-wise; `[]` is the empty list;
/// - a non-pid, non-list scalar (atom, integer, tuple) misses the `join/3`
///   head guard `when is_pid(PidOrPids); is_list(PidOrPids)` and yields
///   [`PgBifError::PidOrPidsGuardMiss`] (`error:function_clause`);
/// - the first element (in list order) that is not a pid or is a non-local pid
///   yields [`PgBifError::NotLocal`]`(element)` (`error:{nolocal, Bad}`),
///   matching `ensure_local/1`'s per-element `erlang:error({nolocal, Bad})`
///   reporting the first failure. A bare non-local pid takes the same path
///   with the pid itself as `Bad`;
/// - an improper-list tail crashes OTP's `lists:foreach` with a
///   `function_clause`, so it maps to [`PgBifError::PidOrPidsGuardMiss`].
///
/// `self_node` is the DREAM node's own name; a pid is local iff
/// `pid.node() == self_node`, the same check the host's `ensure_local` applies.
/// Validating here (rather than relying on the host) is what lets the
/// `{nolocal, Bad}` reason name the first bad element in list order even when a
/// non-pid follows a non-local pid.
///
/// # Errors
///
/// Returns `Err(PgBifError::PidOrPidsGuardMiss)` for a scalar or improper-list
/// argument that misses the head guard, or `Err(PgBifError::NotLocal(bad))` for
/// the first non-local or non-pid element.
pub fn extract_pids(
    term: &Term,
    identity_domain: &VmIdentityDomain,
) -> Result<Vec<DreamPid>, PgBifError> {
    match term.view() {
        ReprView::Pid(p) => {
            if p.local_parts(identity_domain).is_some() {
                Ok(vec![p.clone()])
            } else {
                // A bare non-local pid: ensure_local's third clause ->
                // {nolocal, Pid}.
                Err(PgBifError::NotLocal(term.clone()))
            }
        }
        ReprView::Nil => Ok(vec![]),
        ReprView::Cons(_, _) => {
            let mut out = Vec::new();
            let mut cursor: &Term = term;
            loop {
                match cursor.view() {
                    ReprView::Cons(c_h, c_t) => {
                        match c_h.view() {
                            // First bad-in-order wins: a non-pid OR a non-local
                            // pid is `{nolocal, Element}`.
                            ReprView::Pid(p) if p.local_parts(identity_domain).is_some() => {
                                out.push(p.clone());
                            }
                            _ => return Err(PgBifError::NotLocal(c_h.clone())),
                        }
                        cursor = c_t;
                    }
                    ReprView::Nil => return Ok(out),
                    // Improper list tail: OTP's lists:foreach crashes with
                    // function_clause on the non-list tail.
                    _ => return Err(PgBifError::PidOrPidsGuardMiss),
                }
            }
        }
        // A bare non-pid, non-list scalar never reaches ensure_local: it misses
        // the join/3 / leave/3 head guard -> function_clause.
        _ => Err(PgBifError::PidOrPidsGuardMiss),
    }
}

/// Extract a retained DREAM reference from a `Term` expected to be a reference
/// (the `Ref` argument to `pg:demonitor/2`).
///
/// # Errors
///
/// Returns `Err(PgBifError::NotARef)` for any non-reference term. OTP
/// `pg:demonitor(Scope, Ref)` requires a monitor ref previously returned by
/// `monitor_scope/1` or `monitor/2`.
pub fn extract_ref(
    term: &Term,
    identity_domain: &VmIdentityDomain,
) -> Result<DreamRef, PgBifError> {
    match term.view() {
        ReprView::Ref(r) if r.local_parts(identity_domain).is_some() => Ok(r.clone()),
        _ => Err(PgBifError::NotARef),
    }
}

/// Classify an `erly_symbols::Ref` returned by the pg host as a DREAM reference
/// (the result of `pg:monitor_scope/1` / `pg:monitor/2`).
///
/// The host response is a source-erased erly value, so retain its complete
/// node, creation, and id identity through the domain classifier instead of
/// minting a new local reference from only its id words.
pub fn erl_ref_to_dream(
    ref_: &ErlRef,
    identity_domain: &VmIdentityDomain,
) -> Result<DreamRef, PgBifError> {
    identity_domain
        .classify_ref(ref_.clone(), None)
        .map_err(|error| {
            PgBifError::Host(format!("invalid pg host subscription reference: {error}"))
        })
}
