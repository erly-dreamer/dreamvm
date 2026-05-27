//! Minimal term converter for `dreamvm-bif-pg`.
//!
//! Converts the subset of `dreamvm_term::Term` needed to construct pg BIF
//! arguments (`Scope` atom, `Group` arbitrary term) and decode pg BIF results
//! (pid lists, group-name lists).
//!
//! This converter covers only what the pg BIF surface requires at v0.4. It is
//! NOT a general-purpose DREAM<->ETF converter; that lives in
//! `dreamvm-distribution::term_conv`. The restricted scope is intentional:
//! pg groups are `term()` in OTP, but in practice Phoenix.PubSub uses binary
//! or atom group names, and pid lists are the only result shape.
//!
//! ## Supported shapes (dream -> etf)
//!
//! - `Repr::Nil` -- `Term::Nil`
//! - `Repr::Int(i64)` -- `Term::SmallInteger` or `Term::Integer`
//! - `Repr::Atom(AtomIndex)` -- `Term::Atom`
//! - `Repr::Binary(Vec<u8>)` -- `Term::Binary`
//! - `Repr::Tuple(Vec<Term>)` -- `Term::Tuple`
//! - `Repr::Cons(Box<(Term, Term)>)` -- `Term::List`
//! - `Repr::Pid(Pid)` -- `Term::Pid`
//!
//! Unsupported shapes (Float, BigInt, Ref, Port, Fun, Resource, Map,
//! NonValue) raise `PgBifError::UnsupportedGroupShape`.
//!
//! ## Supported shapes (etf -> dream, result conversion)
//!
//! - `Term::Nil` -- `Repr::Nil`
//! - `Term::Atom(Atom)` -- `Repr::Atom(AtomIndex)` via atom table lookup/intern
//! - `Term::Pid(Pid)` -- `Repr::Pid(dreamvm_term::Pid)`
//! - `Term::List { elements, tail }` -- proper list as `Cons` chain
//!
//! Used for `which_groups` results (list of group-name terms) and for building
//! the pid-list result from `get_members` / `get_local_members`.

use dreamvm_atom_table::AtomTable;
use dreamvm_term::{AtomIndex, Pid as DreamPid, Repr, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom as ErlAtom, Pid as ErlPid};

use crate::error::PgBifError;

// ---------------------------------------------------------------------------
// dream_to_etf_group: DREAM Term -> erly_etf::Term (group argument)
// ---------------------------------------------------------------------------

/// Convert a DREAM `Term` to an `erly_etf::Term` for use as a pg group name.
///
/// Covers atoms, integers, binaries, tuples, lists, pids -- the shapes that
/// appear as group names in practice (Phoenix.PubSub uses binaries and atoms).
/// Returns `Err(PgBifError::UnsupportedGroupShape)` for shapes not handled.
pub fn dream_to_etf_group(term: &Term) -> Result<EtfTerm, PgBifError> {
    match &term.0 {
        Repr::Nil => Ok(EtfTerm::Nil),

        Repr::Int(n) => {
            if let Ok(s) = i32::try_from(*n) {
                Ok(EtfTerm::Integer(s))
            } else {
                // Represent as a BigInt in ETF for values outside i32.
                // erly_etf::BigInt is little-endian base-256 magnitude + sign.
                let (sign_etf, magnitude) = if *n < 0 {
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

        Repr::Atom(idx) => {
            let atom = idx.atom().clone();
            Ok(EtfTerm::Atom(atom))
        }

        Repr::Binary(bytes) => Ok(EtfTerm::Binary(bytes.clone())),

        Repr::Tuple(elems) => {
            let converted: Result<Vec<EtfTerm>, PgBifError> =
                elems.iter().map(dream_to_etf_group).collect();
            Ok(EtfTerm::Tuple(converted?))
        }

        Repr::Cons(_cell) => {
            // Flatten the cons chain into elements + tail for EtfTerm::List.
            let mut elems = Vec::new();
            let mut cursor: &Term = term;
            loop {
                match &cursor.0 {
                    Repr::Cons(c) => {
                        elems.push(dream_to_etf_group(&c.0)?);
                        cursor = &c.1;
                    }
                    Repr::Nil => {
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

        Repr::Pid(p) => Ok(EtfTerm::Pid(p.inner().clone())),

        Repr::Float(_) => Err(PgBifError::UnsupportedGroupShape("Float")),
        Repr::BigInt(_) => Err(PgBifError::UnsupportedGroupShape("BigInt")),
        Repr::Ref(_) => Err(PgBifError::UnsupportedGroupShape("Ref")),
        Repr::Port(_) => Err(PgBifError::UnsupportedGroupShape("Port")),
        Repr::Map(_) => Err(PgBifError::UnsupportedGroupShape("Map")),
        Repr::Resource(_) => Err(PgBifError::UnsupportedGroupShape("Resource")),
        Repr::NonValue => Err(PgBifError::UnsupportedGroupShape("NonValue")),
        Repr::Fun(_) => Err(PgBifError::UnsupportedGroupShape("Fun")),
    }
}

// ---------------------------------------------------------------------------
// etf_pids_to_dream_list: Vec<ErlPid> -> DREAM list of Pid terms
// ---------------------------------------------------------------------------

/// Convert a `Vec<erly_symbols::Pid>` (as returned by `PgClient::get_members`
/// and `get_local_members`) into a proper DREAM `Term` list.
///
/// Returns `Term(Repr::Nil)` for an empty slice.
///
/// OTP reference: `pg:get_members/2` returns `[pid()]`
/// (`lib/kernel/src/pg.erl` lines 357-375).
pub fn etf_pids_to_dream_list(pids: Vec<ErlPid>) -> Term {
    // Build proper list as a right-folded Cons chain.
    let mut acc = Term(Repr::Nil);
    for pid in pids.into_iter().rev() {
        let head = Term(Repr::Pid(DreamPid::new(pid)));
        acc = Term(Repr::Cons(Box::new((head, acc))));
    }
    acc
}

// ---------------------------------------------------------------------------
// etf_groups_to_dream_list: Vec<EtfTerm> -> DREAM list of group-name terms
// ---------------------------------------------------------------------------

/// Convert a `Vec<erly_etf::Term>` (as returned by `PgClient::which_groups`)
/// into a proper DREAM `Term` list.
///
/// Each element is converted from ETF to DREAM. Atoms are interned into the
/// provided `AtomTable`. Returns `Err(PgBifError)` on conversion failure.
///
/// OTP reference: `pg:which_groups/1` returns `[group()]`
/// (`lib/kernel/src/pg.erl` lines 403-413).
pub fn etf_groups_to_dream_list(
    groups: Vec<EtfTerm>,
    atom_table: &AtomTable,
) -> Result<Term, PgBifError> {
    let mut dream_groups = Vec::with_capacity(groups.len());
    for g in groups {
        dream_groups.push(etf_to_dream_group(&g, atom_table)?);
    }
    let mut acc = Term(Repr::Nil);
    for g in dream_groups.into_iter().rev() {
        acc = Term(Repr::Cons(Box::new((g, acc))));
    }
    Ok(acc)
}

/// Convert a single `erly_etf::Term` group name to a `dreamvm_term::Term`.
///
/// Covers the shapes that appear as pg group names: atoms, binaries, integers,
/// tuples, lists, pids.
fn etf_to_dream_group(etf: &EtfTerm, atom_table: &AtomTable) -> Result<Term, PgBifError> {
    match etf {
        EtfTerm::Nil => Ok(Term(Repr::Nil)),

        EtfTerm::SmallInteger(n) => Ok(Term(Repr::Int(*n as i64))),

        EtfTerm::Integer(n) => Ok(Term(Repr::Int(*n as i64))),

        EtfTerm::Atom(a) => {
            let idx = intern_atom(a, atom_table)?;
            Ok(Term(Repr::Atom(idx)))
        }

        EtfTerm::Binary(bytes) => Ok(Term(Repr::Binary(bytes.clone()))),

        EtfTerm::Pid(p) => Ok(Term(Repr::Pid(DreamPid::new(p.clone())))),

        EtfTerm::Tuple(elems) => {
            let converted: Result<Vec<Term>, PgBifError> = elems
                .iter()
                .map(|e| etf_to_dream_group(e, atom_table))
                .collect();
            Ok(Term(Repr::Tuple(converted?)))
        }

        EtfTerm::List { elements, tail } => {
            let tail_term = etf_to_dream_group(tail, atom_table)?;
            let head_terms: Result<Vec<Term>, PgBifError> = elements
                .iter()
                .map(|e| etf_to_dream_group(e, atom_table))
                .collect();
            let mut result = tail_term;
            for h in head_terms?.into_iter().rev() {
                result = Term(Repr::Cons(Box::new((h, result))));
            }
            Ok(result)
        }

        EtfTerm::Float(f) => Ok(Term(Repr::Float(f.value()))),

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

        EtfTerm::Reference(r) => Ok(Term(Repr::Ref(dreamvm_term::Ref::new(r.clone())))),

        _ => Err(PgBifError::UnsupportedGroupShape(
            "unsupported ETF group shape",
        )),
    }
}

/// Intern an `erly_symbols::Atom` into the DREAM atom table.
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
/// Returns `Err(PgBifError::ScopeNotAtom)` if the term is not `Repr::Atom`.
///
/// OTP reference: pg scope is always an atom per `pg.erl` function specs
/// (`lib/kernel/src/pg.erl` line 412: `Scope :: atom()`).
pub fn extract_scope_atom(scope: &Term) -> Result<ErlAtom, PgBifError> {
    match &scope.0 {
        Repr::Atom(idx) => Ok(idx.atom().clone()),
        _ => Err(PgBifError::ScopeNotAtom),
    }
}
