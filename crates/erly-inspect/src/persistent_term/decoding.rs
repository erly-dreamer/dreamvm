//! Decoding of `persistent_term` BIF RPC replies.
//!
//! Entry points:
//! - [`parse_get_all_reply`]: decodes `get/0` list of `{Key, Value}` 2-tuples.
//! - [`parse_get_reply`]: decodes `get/1` reply; maps the `badarg` EXIT shape
//!   to `Ok(None)` and other badrpc envelopes to `Err(BadRpc)`.
//! - [`parse_get_default_reply`]: decodes `get/2` reply; returns non-badrpc
//!   terms as data (cannot distinguish present-with-value-equal-to-default
//!   from absent, and lifts any `{badrpc, _}` reply to `Err(BadRpc)`).
//! - [`parse_info_reply`]: decodes `info/0` map reply into [`PersistentTermInfo`].
//! - [`parse_put_reply`]: decodes `put/2` reply; expects the atom `ok`.
//! - [`parse_put_new_reply`]: decodes `put_new/2` reply; expects `ok` and
//!   preserves existing-key `badarg` exceptions as `BadRpc`.
//! - [`parse_erase_reply`]: decodes `erase/1` reply; maps `true`/`false` to a
//!   `bool`.
//!
//! ## `get/1` and the badarg EXIT shape
//!
//! `persistent_term:get/1` raises `error:badarg` when the key is absent.
//! When called via `rpc:call/4`, this surfaces as the reply term
//! `{badrpc, {'EXIT', {badarg, _Stacktrace}}}`. The decoder recognises this
//! exact shape and maps it to `Ok(None)`. Other `{badrpc, _}` envelopes
//! (nodedown, undef, ...) surface as `Err(PersistentTermError::BadRpc)`.
//!
//! This is the same semantic as `supervisor:get_childspec/2`'s
//! `{error, not_found}` -> `Ok(None)` mapping, but implemented via the
//! BIF-raises-badarg path instead of an explicit ok/error protocol.

use crate::deps::erly_rpc::take_badrpc_reason;
use erly_etf::{Sign, Term};

use crate::persistent_term::error::PersistentTermError;
use crate::persistent_term::types::PersistentTermInfo;

// ---------------------------------------------------------------------------
// get/0
// ---------------------------------------------------------------------------

/// Parse the reply from `persistent_term:get/0`.
///
/// OTP returns a list of `{Key, Value}` 2-tuples, one per stored persistent
/// term (`persistent_term.erl` lines 173-176). Both Key and Value are
/// arbitrary `term()` and are returned opaque.
///
/// Returns `Ok(vec![])` for an empty dictionary. Returns
/// `Err(PersistentTermError::UnexpectedReply)` when the reply is not a list.
/// Returns `Err(PersistentTermError::UnexpectedReply)` when any entry is not
/// a 2-tuple.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::get/0` spec,
/// lines 173-176.
pub fn parse_get_all_reply(
    mut term: Term,
    call: &'static str,
) -> Result<Vec<(Term, Term)>, PersistentTermError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(PersistentTermError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let elements = match &mut term {
        Term::Nil => return Ok(vec![]),
        Term::List { elements, .. } => std::mem::take(elements),
        _ => {
            return Err(PersistentTermError::UnexpectedReply {
                call,
                term: Box::new(term),
            });
        }
    };

    elements
        .into_iter()
        .map(|elem| decode_kv_tuple(elem, call))
        .collect()
}

/// Decode one `{Key, Value}` 2-tuple from the `get/0` reply list.
fn decode_kv_tuple(
    mut elem: Term,
    call: &'static str,
) -> Result<(Term, Term), PersistentTermError> {
    match &mut elem {
        Term::Tuple(fields) if fields.len() == 2 => {
            let value = fields.pop().unwrap(); // safe: len == 2 guard above
            let key = fields.pop().unwrap();
            Ok((key, value))
        }
        _ => Err(PersistentTermError::UnexpectedReply {
            call,
            term: Box::new(elem),
        }),
    }
}

// ---------------------------------------------------------------------------
// get/1
// ---------------------------------------------------------------------------

/// Parse the reply from `persistent_term:get/1`.
///
/// When the key is present, OTP returns the value term directly.
/// When the key is absent, the BIF raises `error:badarg`, which `rpc:call/4`
/// delivers as `{badrpc, {'EXIT', {badarg, _Stacktrace}}}`.
///
/// This decoder maps:
/// - `{badrpc, {'EXIT', {badarg, _}}}` -> `Ok(None)` (key absent).
/// - Any other `{badrpc, _}` shape -> `Err(BadRpc)` (remote crash or nodedown).
/// - Any other term -> `Ok(Some(term))` (key present, value returned).
///
/// Note: because `get/1` returns the value directly (not wrapped in `{ok, V}`),
/// there is no structural guard against treating an atom value like `badrpc`
/// as a badrpc signal. The decoder matches the full 3-level nested tuple
/// structure (`{badrpc, {'EXIT', {badarg, _}}}`), so only a value with that
/// exact nested shape would be misclassified.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::get/1` spec,
/// lines 192-196.
pub fn parse_get_reply(
    mut term: Term,
    call: &'static str,
) -> Result<Option<Term>, PersistentTermError> {
    if is_badarg_exit(&term) {
        return Ok(None);
    }
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(PersistentTermError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    Ok(Some(term))
}

/// Return true iff `term` matches `{badrpc, {'EXIT', {badarg, _}}}`.
///
/// The OTP `rpc:call/4` implementation wraps a remote `error:badarg` as:
///   `{badrpc, {'EXIT', {badarg, Stacktrace}}}`
///
/// We match strictly: the outer tuple must be a 2-tuple whose first element
/// is the atom `badrpc`; the inner must be a 2-tuple beginning with the atom
/// `'EXIT'`; the exit reason must be a 2-tuple (or larger) beginning with
/// `badarg`. Any deviation from this shape is treated as a legitimate value.
fn is_badarg_exit(term: &Term) -> bool {
    let Term::Tuple(outer) = term else {
        return false;
    };
    if outer.len() != 2 {
        return false;
    }
    let Term::Atom(tag) = &outer[0] else {
        return false;
    };
    if tag.as_str() != "badrpc" {
        return false;
    }
    let Term::Tuple(exit_pair) = &outer[1] else {
        return false;
    };
    if exit_pair.len() != 2 {
        return false;
    }
    let Term::Atom(exit_tag) = &exit_pair[0] else {
        return false;
    };
    if exit_tag.as_str() != "EXIT" {
        return false;
    }
    // The reason is {badarg, Stacktrace} -- a 2-tuple starting with `badarg`.
    match &exit_pair[1] {
        Term::Tuple(reason) if !reason.is_empty() => {
            matches!(&reason[0], Term::Atom(a) if a.as_str() == "badarg")
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// get/2
// ---------------------------------------------------------------------------

/// Parse the reply from `persistent_term:get/2`.
///
/// OTP returns the value if the key is present, or the Default term if the
/// key is absent (`persistent_term.erl` lines 211-216). The BIF never raises
/// `badarg`, so there is no wire-level distinction between "present" and
/// "absent": the returned term is the caller's chosen default in the absent
/// case and the stored value in the present case.
///
/// The decoder returns the term unconditionally, except when the reply is
/// a `{badrpc, Reason}` envelope (the remote node went down mid-call, or
/// another RPC-layer failure occurred). Surfacing that envelope as
/// `Err(PersistentTermError::BadRpc)` prevents the error tuple from being
/// returned as if it were the stored value or default.
///
/// Unlike [`parse_get_reply`], which gates a narrower `is_badarg_exit`
/// check before the broad `is_badrpc`, this decoder uses `is_badrpc`
/// directly: `get/2` never raises `badarg`, so there is no EXIT envelope
/// to distinguish. A user-stored value whose shape is exactly `{badrpc, _}`
/// (a 2-tuple whose first element is the atom `badrpc`) would be
/// misclassified as an RPC error. Callers storing arbitrary user data
/// should be aware that the badrpc envelope is structurally
/// indistinguishable from a stored value of the same shape.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::get/2` spec,
/// lines 211-216.
pub fn parse_get_default_reply(
    mut term: Term,
    call: &'static str,
) -> Result<Term, PersistentTermError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(PersistentTermError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    Ok(term)
}

// ---------------------------------------------------------------------------
// info/0
// ---------------------------------------------------------------------------

/// Parse the reply from `persistent_term:info/0`.
///
/// OTP returns a map `#{count := non_neg_integer(), memory := non_neg_integer()}`
/// with both keys guaranteed to be present (`persistent_term.erl` lines
/// 229-233).
///
/// The decoder extracts `count` and `memory` from the map pairs. Unknown
/// extra keys are silently tolerated (future OTP versions could add new
/// fields; rejecting them would be brittle). Missing required keys surface
/// as `MissingInfoKey`; values present but of a shape the decoder cannot
/// narrow to `u64` (e.g. a `BigInt`, a negative integer) surface as
/// `UnexpectedReply` carrying the offending value.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::info/0` spec,
/// lines 229-234.
pub fn parse_info_reply(
    mut term: Term,
    call: &'static str,
) -> Result<PersistentTermInfo, PersistentTermError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(PersistentTermError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let pairs = match &mut term {
        Term::Map(pairs) => std::mem::take(pairs),
        _ => {
            return Err(PersistentTermError::UnexpectedReply {
                call,
                term: Box::new(term),
            });
        }
    };

    let mut count: Option<u64> = None;
    let mut memory: Option<u64> = None;

    for (key, value) in pairs {
        let Term::Atom(key_atom) = &key else {
            // Non-atom key: ignore (tolerant of extended maps in future OTP).
            continue;
        };
        match key_atom.as_str() {
            "count" => count = Some(extract_nonneg_int(value, call)?),
            "memory" => memory = Some(extract_nonneg_int(value, call)?),
            _ => {} // unknown future key; tolerated
        }
    }

    Ok(PersistentTermInfo {
        count: count.ok_or(PersistentTermError::MissingInfoKey { call, key: "count" })?,
        memory: memory.ok_or(PersistentTermError::MissingInfoKey {
            call,
            key: "memory",
        })?,
    })
}

// ---------------------------------------------------------------------------
// put/2
// ---------------------------------------------------------------------------

/// Parse the reply from `persistent_term:put/2`.
///
/// OTP returns the atom `ok` unconditionally (`persistent_term.erl` lines
/// 248-252). A `{badrpc, Reason}` envelope (e.g. the remote node went down
/// mid-call, or a `system_limit` crash if too many persistent terms exist)
/// surfaces as `Err(BadRpc)`. Any other term surfaces as `UnexpectedReply`.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::put/2` spec,
/// lines 248-252.
pub fn parse_put_reply(term: Term, call: &'static str) -> Result<(), PersistentTermError> {
    parse_ok_reply(term, call)
}

// ---------------------------------------------------------------------------
// put_new/2
// ---------------------------------------------------------------------------

/// Parse the reply from `persistent_term:put_new/2`.
///
/// OTP returns `ok` for a new key or an existing key with the same value. An
/// existing key with a different value raises `badarg`; `rpc:call/4` wraps
/// that exception as `{badrpc, Reason}`, which surfaces as `Err(BadRpc)`.
/// Peers older than OTP 28.4 report `undef` through the same typed path.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::put_new/2` spec,
/// lines 254-269; implementation in
/// `erts/emulator/beam/erl_bif_persistent.c::put_common`.
pub fn parse_put_new_reply(term: Term, call: &'static str) -> Result<(), PersistentTermError> {
    parse_ok_reply(term, call)
}

fn parse_ok_reply(mut term: Term, call: &'static str) -> Result<(), PersistentTermError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(PersistentTermError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match term {
        Term::Atom(ref a) if a.as_str() == "ok" => Ok(()),
        other => Err(PersistentTermError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// erase/1
// ---------------------------------------------------------------------------

/// Parse the reply from `persistent_term:erase/1`.
///
/// OTP returns `true` when a term was associated with the key (and removes
/// it), or `false` when no term was associated (`persistent_term.erl` lines
/// 160-164). The BIF never raises `badarg` for an absent key, so there is no
/// EXIT envelope to distinguish here (unlike `get/1`).
///
/// A `{badrpc, Reason}` envelope surfaces as `Err(BadRpc)`. Any term other
/// than the atoms `true` / `false` surfaces as `UnexpectedReply`.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::erase/1` spec,
/// lines 160-164.
pub fn parse_erase_reply(mut term: Term, call: &'static str) -> Result<bool, PersistentTermError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(PersistentTermError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match term {
        Term::Atom(ref a) if a.as_str() == "true" => Ok(true),
        Term::Atom(ref a) if a.as_str() == "false" => Ok(false),
        other => Err(PersistentTermError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}

/// Extract a `u64` from an integer `Term`.
///
/// Accepts:
/// - `SmallInteger` (u8): always fits.
/// - `Integer` (i32): accepted when non-negative.
/// - `BigInt` with `Sign::Positive` and at most 8 little-endian base-256
///   digits (i.e. the value fits in u64): accepted.
///
/// OTP's `non_neg_integer()` spec covers all non-negative integers with no
/// size bound. `BigInt` represents `SMALL_BIG_EXT`/`LARGE_BIG_EXT` and arises
/// for values that exceed i32::MAX -- e.g. `memory` values above ~2 GiB on
/// a heavily-loaded node.
///
/// Any shape that cannot be narrowed to a non-negative u64 -- a negative
/// `Integer`, a negative `BigInt`, a `BigInt` exceeding u64::MAX, or any
/// non-integer term -- surfaces as `UnexpectedReply` rather than collapsing
/// to `MissingInfoKey`.
fn extract_nonneg_int(t: Term, call: &'static str) -> Result<u64, PersistentTermError> {
    match t {
        Term::SmallInteger(n) => Ok(u64::from(n)),
        Term::Integer(n) if n >= 0 => Ok(u64::try_from(n).expect("non-negative i32 fits u64")),
        Term::BigInt(ref big) if big.sign == Sign::Positive && big.digits.len() <= 8 => {
            // Little-endian base-256: accumulate from most-significant to least.
            let mut value: u64 = 0;
            for &byte in big.digits.iter().rev() {
                value = value
                    .checked_shl(8)
                    .and_then(|v| v.checked_add(u64::from(byte)))
                    .ok_or_else(|| PersistentTermError::UnexpectedReply {
                        call,
                        term: Box::new(t.clone()),
                    })?;
            }
            Ok(value)
        }
        other => Err(PersistentTermError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}
