//! Term converter for the pg BIF surface.
//!
//! Converts between `dreamvm_term::Term` and `erly_etf::Term` for the pg BIF
//! arguments (`Scope` atom, `Group` arbitrary term) and the pg BIF results
//! (pid lists, group-name lists).
//!
//! ## Group names use the canonical converter
//!
//! OTP defines `-type group() :: term().` (`lib/kernel/src/pg.erl`) and neither
//! `join/3` nor `get_members/2` guards the group argument, so every term is a
//! legal group name: `pg:join(Scope, fun() -> ok end, self())` followed by
//! `pg:get_members(Scope, Fun)` returns the member on OTP 29.
//!
//! The group encode and decode paths therefore delegate to the workspace's
//! canonical converters, [`dreamvm_etf::dream_to_etf`] and
//! [`dreamvm_etf::etf_to_dream`], rather than carrying a narrower private copy
//! that rejects terms OTP accepts. The canonical
//! pair covers funs, bit binaries and native records, walks compound terms on
//! an explicit worklist instead of the Rust call stack, and emits OTP's
//! canonical wire shape for small integers, so a group name minted locally and
//! the same group name decoded from a peer are the same `erly_etf::Term`.
//!
//! ## Shapes with no ETF encoding
//!
//! `Repr::Resource`, `Repr::NonValue`, `Repr::MatchContext`, a non-finite
//! `Repr::Float`, and a local fun whose closure carries neither its 16-byte
//! module MD5 nor its creator pid have no faithful ETF encoding. They surface
//! as [`PgBifError::UnsupportedGroupShape`], which the mutating BIFs raise as
//! `error:badarg`. The read-only BIFs answer `[]` instead: OTP wraps their ETS
//! read in a bare `catch error:badarg -> []`, and a group DREAM cannot encode
//! is a group DREAM cannot have joined, so `[]` is also the true answer.

use dreamvm_atom_table::AtomTable;
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef, ReprView, Term, VmIdentityDomain};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom as ErlAtom, Pid as ErlPid, Ref as ErlRef};

use crate::error::PgBifError;

// ---------------------------------------------------------------------------
// dream_to_etf_group: DREAM Term -> erly_etf::Term (group argument)
// ---------------------------------------------------------------------------

/// Convert a DREAM `Term` to an `erly_etf::Term` for use as a pg group name.
///
/// Delegates to the canonical [`dreamvm_etf::dream_to_etf`], so every term
/// shape DREAM can serialise is a legal group name, matching OTP's unguarded
/// `-type group() :: term().`
///
/// # Errors
///
/// Returns `Err(PgBifError::UnsupportedGroupShape)` for the shapes with no
/// faithful ETF encoding: resources, the `NonValue` sentinel, binary match
/// contexts, non-finite floats, and local funs whose closure lost its module
/// MD5 or creator pid.
pub fn dream_to_etf_group(term: &Term) -> Result<EtfTerm, PgBifError> {
    Ok(dreamvm_etf::dream_to_etf(term)?)
}

/// Encode a `Group` argument for one of the read-only pg BIFs.
///
/// Returns `None` when the group term has no ETF encoding, which the caller
/// answers with `[]` rather than raising.
///
/// OTP's `get_members/2` and `get_local_members/2` carry no clause guard and
/// wrap their whole ETS read in `catch error:badarg -> []`
/// (`lib/kernel/src/pg.erl`), so no group argument can raise out of them. `[]`
/// is also the true answer for DREAM: a group name that does not encode is a
/// group name `join/3` could never have registered, so it has no members.
pub fn dream_to_etf_group_for_read(term: &Term) -> Option<EtfTerm> {
    dream_to_etf_group(term).ok()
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
        let pid = identity_domain.classify_pid(pid, None)?;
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
/// back here, so a group key survives a `which_groups/1` / `monitor_scope/1`
/// round-trip. Delegates to the canonical
/// [`dreamvm_etf::etf_to_dream_in_domain`], which classifies peer identities
/// under this VM's identity domain.
pub(crate) fn etf_to_dream_group_in_domain(
    etf: &EtfTerm,
    atom_table: &AtomTable,
    identity_domain: &VmIdentityDomain,
) -> Result<Term, PgBifError> {
    etf_to_dream_group_in(etf, atom_table, Some(identity_domain))
}

/// Decode a group name, optionally under a VM identity domain.
///
/// Without a domain, peer identities stay External (the sidecar-scope path);
/// with one, exact-current identities become Internal capabilities.
fn etf_to_dream_group_in(
    etf: &EtfTerm,
    atom_table: &AtomTable,
    identity_domain: Option<&VmIdentityDomain>,
) -> Result<Term, PgBifError> {
    Ok(match identity_domain {
        Some(domain) => dreamvm_etf::etf_to_dream_in_domain(etf, atom_table, domain, None)?,
        None => dreamvm_etf::etf_to_dream(etf, atom_table)?,
    })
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
    Ok(identity_domain.classify_ref(ref_.clone(), None)?)
}
