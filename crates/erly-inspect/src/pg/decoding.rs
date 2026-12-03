//! Decoding of `pg` RPC replies.
//!
//! Entry points:
//! - [`parse_which_groups_reply`]: decodes `which_groups(Scope)` list.
//! - [`parse_get_members_reply`]: decodes `get_members(Scope, Group)` list of pids.
//! - [`parse_join_reply`]: decodes `join(Scope, Group, Pids)`; expects `ok`.
//! - [`parse_leave_reply`]: decodes `leave(Scope, Group, Pids)`; maps
//!   `ok`/`not_joined` to [`LeaveOutcome`].
//!
//! `get_local_members` shares the identical wire shape with `get_members`
//! (both return `[pid()]`); the `pg` module re-exports
//! `parse_get_members_reply` under the name `parse_get_local_members_reply`
//! (see [`crate::pg`]). The encoder
//! distinguishes the two at the wire level (different function atoms).

use crate::deps::erly_rpc::take_badrpc_reason;
use erly_etf::Term;
use erly_symbols::Pid;

use crate::pg::error::{PgError, describe_term};
use crate::pg::types::LeaveOutcome;

// ---------------------------------------------------------------------------
// which_groups
// ---------------------------------------------------------------------------

/// Parse the reply from `pg:which_groups(Scope)`.
///
/// Reply is a list of arbitrary `Term` values (the group names). OTP
/// deletes a known group's ETS row when its membership drops to empty
/// (both the local and the non-local branch of
/// `update_global_view_and_notify/4`; `pg.erl` lines 479 and 523), but
/// a missing row is (re-)inserted with the update's `Add` list
/// (`pg.erl` lines 484, 528), so a join with an empty pid list can
/// expose an empty-membership group even on a single node. The decoder
/// passes through whatever the ETS match yields without filtering.
///
/// **Unknown scope is asymmetric with `get_members` / `get_local_members`.**
/// `which_groups/1` (`pg.erl` lines 411-413) calls `ets:match` with **no
/// `try`/`catch`** around it; an unknown scope therefore lets the ETS
/// `badarg` escape, the rex worker exits, and OTP's `rpc:call/4` wraps
/// the crash in `{badrpc, {'EXIT', {badarg, _}}}` (`rpc.erl::execute_call/3`
/// lines 306-323). This decoder extracts the badrpc reason first and surfaces
/// that envelope as `Err(PgError::BadRpc)`; it is **not** an empty-list reply.
/// Contrast with `get_members/2` (lines 369-375) and
/// `get_local_members/2` (lines 391-398), which both wrap their
/// `ets:lookup_element` in `try`/`catch error:badarg -> []` and so
/// return `[]` for an unknown scope. The asymmetry is in OTP itself,
/// not in this codec.
///
/// Returns `Ok(vec![])` for an empty list (known scope, no groups).
/// Returns `Err(PgError::BadRpc)` when the term carries a `{badrpc, ...}`
/// envelope (including the unknown-scope case described above).
/// Returns `Err(PgError::UnexpectedReply)` for non-badrpc, non-list shapes.
///
/// Reference: `lib/kernel/src/pg.erl::which_groups/1` spec, lines 403-413.
pub fn parse_which_groups_reply(mut term: Term, call: &'static str) -> Result<Vec<Term>, PgError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(PgError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &mut term {
        Term::Nil => Ok(vec![]),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            Ok(std::mem::take(elements))
        }
        _ => Err(PgError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

// ---------------------------------------------------------------------------
// get_members / get_local_members
// ---------------------------------------------------------------------------

/// Parse the reply from `pg:get_members(Scope, Group)`.
///
/// Reply is a list of pids. Returns `Ok(vec![])` for unknown groups or when
/// the scope table does not exist (OTP catches the ETS `badarg` and replies
/// `[]`; see `pg.erl` lines 369-375 and 391-398).
///
/// Returns `Err(PgError::UnexpectedReply)` when the term is not a list.
/// Returns `Err(PgError::DecodeMember)` when an element of the list is not a
/// pid.
///
/// `get_local_members` shares this wire shape identically. The `pg`
/// module re-exports this function as `parse_get_local_members_reply`
/// (see [`crate::pg`]).
///
/// Reference: `lib/kernel/src/pg.erl::get_members/2` spec, lines 357-375.
pub fn parse_get_members_reply(mut term: Term, call: &'static str) -> Result<Vec<Pid>, PgError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(PgError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let elements: Vec<Term> = match &mut term {
        Term::Nil => return Ok(vec![]),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        _ => {
            return Err(PgError::UnexpectedReply {
                call,
                term: Box::new(term),
            });
        }
    };
    let mut pids = Vec::with_capacity(elements.len());
    for elem in elements {
        // Term's custom Drop makes deeply nested ETF destruction stack-safe,
        // so Rust does not permit moving a variant field out of it.
        match &elem {
            Term::Pid(pid) => pids.push(pid.clone()),
            other => {
                return Err(PgError::DecodeMember {
                    call,
                    got: describe_term(other),
                });
            }
        }
    }
    Ok(pids)
}

// ---------------------------------------------------------------------------
// join
// ---------------------------------------------------------------------------

/// Parse the reply from `pg:join(Scope, Group, Pids)`.
///
/// OTP returns the atom `ok` unconditionally on success (`pg.erl::join/3`
/// lines 235-238). A `{badrpc, Reason}` envelope surfaces as `Err(BadRpc)` --
/// most notably the `{'EXIT', {{nolocal, Pid}, _}}` shape when a pid is not
/// local to the scope node (`ensure_local`, `pg.erl` lines 657-669). Any
/// other term surfaces as `UnexpectedReply`.
///
/// Reference: `lib/kernel/src/pg.erl::join/3` spec, lines 235-238.
pub fn parse_join_reply(mut term: Term, call: &'static str) -> Result<(), PgError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(PgError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match term {
        Term::Atom(ref a) if a.as_str() == "ok" => Ok(()),
        other => Err(PgError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// leave
// ---------------------------------------------------------------------------

/// Parse the reply from `pg:leave(Scope, Group, Pids)`.
///
/// OTP returns `ok` when at least one pid was a member (and was removed), or
/// `not_joined` when none of them were members (`pg.erl::leave/3` lines
/// 258-267). Both are successful outcomes, mapped to [`LeaveOutcome::Left`]
/// and [`LeaveOutcome::NotJoined`] respectively -- `not_joined` is not an
/// error.
///
/// A `{badrpc, Reason}` envelope surfaces as `Err(BadRpc)` (including the
/// non-local-pid `{nolocal, _}` crash). Any atom other than `ok`/`not_joined`
/// (or any non-atom) surfaces as `UnexpectedReply`.
///
/// Reference: `lib/kernel/src/pg.erl::leave/3` spec, lines 258-267.
pub fn parse_leave_reply(mut term: Term, call: &'static str) -> Result<LeaveOutcome, PgError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(PgError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match term {
        Term::Atom(ref a) if a.as_str() == "ok" => Ok(LeaveOutcome::Left),
        Term::Atom(ref a) if a.as_str() == "not_joined" => Ok(LeaveOutcome::NotJoined),
        other => Err(PgError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}
