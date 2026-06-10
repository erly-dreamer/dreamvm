//! Decoding of `pg` BIF RPC replies.
//!
//! Entry points:
//! - [`parse_which_groups_reply`]: decodes `which_groups(Scope)` list.
//! - [`parse_get_members_reply`]: decodes `get_members(Scope, Group)` list of pids.
//!
//! `get_local_members` shares the identical wire shape with `get_members`
//! (both return `[pid()]`); the crate re-exports `parse_get_members_reply`
//! under the name `parse_get_local_members_reply` in `lib.rs`. The encoder
//! distinguishes the two at the wire level (different function atoms).

use erly_etf::Term;
use erly_rpc::is_badrpc;
use erly_symbols::Pid;

use crate::error::{PgError, describe_term};

// ---------------------------------------------------------------------------
// which_groups
// ---------------------------------------------------------------------------

/// Parse the reply from `pg:which_groups(Scope)`.
///
/// Reply is a list of arbitrary `Term` values (the group names). On the
/// local node OTP deletes the ETS row when membership drops to empty
/// (`pg.erl` lines 478-479), but the non-local update branch
/// (`pg.erl` lines 518-526) does not, so transient empty-membership
/// rows can appear in multi-node clusters. The decoder passes through
/// whatever the ETS match yields without filtering.
///
/// **Unknown scope is asymmetric with `get_members` / `get_local_members`.**
/// `which_groups/1` (`pg.erl` lines 411-413) calls `ets:match` with **no
/// `try`/`catch`** around it; an unknown scope therefore lets the ETS
/// `badarg` escape, the rex worker exits, and OTP's `rpc:call/4` wraps
/// the crash in `{badrpc, {'EXIT', {badarg, _}}}` (`rpc.erl::execute_call/3`
/// lines 306-323). This decoder calls `is_badrpc` first and surfaces that
/// envelope as `Err(PgError::BadRpc)` -- it is **not** an empty-list reply.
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
pub fn parse_which_groups_reply(term: Term, call: &'static str) -> Result<Vec<Term>, PgError> {
    if let Some(reason) = is_badrpc(&term) {
        return Err(PgError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    match term {
        Term::Nil => Ok(vec![]),
        Term::List { elements, tail } if matches!(*tail, Term::Nil) => Ok(elements),
        other => Err(PgError::UnexpectedReply {
            call,
            term: Box::new(other),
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
/// `get_local_members` shares this wire shape identically. The crate
/// re-exports this function under `parse_get_local_members_reply` in
/// `lib.rs`.
///
/// Reference: `lib/kernel/src/pg.erl::get_members/2` spec, lines 357-375.
pub fn parse_get_members_reply(term: Term, call: &'static str) -> Result<Vec<Pid>, PgError> {
    if let Some(reason) = is_badrpc(&term) {
        return Err(PgError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    let elements: Vec<Term> = match term {
        Term::Nil => return Ok(vec![]),
        Term::List { elements, tail } if matches!(*tail, Term::Nil) => elements,
        other => {
            return Err(PgError::UnexpectedReply {
                call,
                term: Box::new(other),
            });
        }
    };
    let mut pids = Vec::with_capacity(elements.len());
    for elem in elements {
        match elem {
            Term::Pid(p) => pids.push(p),
            ref other => {
                return Err(PgError::DecodeMember {
                    call,
                    got: describe_term(other),
                });
            }
        }
    }
    Ok(pids)
}
