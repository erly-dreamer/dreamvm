//! Decoding of `persistent_term` BIF RPC replies.
//!
//! Entry points:
//! - [`parse_get_all_reply`]: decodes `get/0` list of `{Key, Value}` 2-tuples.
//! - [`parse_get_reply`]: decodes `get/1` reply; maps the `badarg` EXIT shape
//!   to `Ok(None)` and other badrpc envelopes to `Err(BadRpc)`.
//! - [`parse_get_default_reply`]: decodes `get/2` reply; returns the term
//!   unconditionally (cannot distinguish present-with-value-equal-to-default
//!   from absent).
//! - [`parse_info_reply`]: decodes `info/0` map reply into [`PersistentTermInfo`].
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

use erly_etf::{Sign, Term};
use erly_rpc::is_badrpc;

use crate::error::PersistentTermError;
use crate::types::PersistentTermInfo;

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
    term: Term,
    call: &'static str,
) -> Result<Vec<(Term, Term)>, PersistentTermError> {
    if let Some(reason) = is_badrpc(&term) {
        return Err(PersistentTermError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    let elements = match term {
        Term::Nil => return Ok(vec![]),
        Term::List { elements, .. } => elements,
        other => {
            return Err(PersistentTermError::UnexpectedReply {
                call,
                term: Box::new(other),
            });
        }
    };

    elements
        .into_iter()
        .map(|elem| decode_kv_tuple(elem, call))
        .collect()
}

/// Decode one `{Key, Value}` 2-tuple from the `get/0` reply list.
fn decode_kv_tuple(elem: Term, call: &'static str) -> Result<(Term, Term), PersistentTermError> {
    match elem {
        Term::Tuple(mut fields) if fields.len() == 2 => {
            let value = fields.pop().unwrap(); // safe: len == 2 guard above
            let key = fields.pop().unwrap();
            Ok((key, value))
        }
        other => Err(PersistentTermError::UnexpectedReply {
            call,
            term: Box::new(other),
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
/// there is no safe structural guard against accidentally treating an atom
/// value like `badrpc` as a badrpc signal. The decoder inspects the full
/// 3-level nested tuple structure (`{badrpc, {'EXIT', {badarg, _}}}`) which
/// is specific enough that a legitimate value would have to exactly match
/// that nested form to trigger a false positive -- an effectively impossible
/// collision in practice.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::get/1` spec,
/// lines 192-196.
pub fn parse_get_reply(
    term: Term,
    call: &'static str,
) -> Result<Option<Term>, PersistentTermError> {
    if is_badarg_exit(&term) {
        return Ok(None);
    }
    if let Some(reason) = is_badrpc(&term) {
        return Err(PersistentTermError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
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
/// `badarg`. From the codec's perspective there is no wire-level distinction
/// between "present" and "absent" -- the returned term is the caller's chosen
/// default in the absent case and the stored value in the present case. The
/// decoder returns the term unconditionally, EXCEPT when the remote `rex`
/// envelope surfaces a `{badrpc, Reason}` (e.g. the remote node went down
/// mid-call, or some other RPC-layer failure occurred). Without the
/// badrpc check the envelope would be returned to the consumer AS IF it
/// were the stored value or default, silently fabricating a typed reply
/// from an error tuple.
///
/// **False-positive caveat.** Unlike [`parse_get_reply`] -- which gates a
/// narrower `is_badarg_exit` check before the broad `is_badrpc` -- this
/// decoder uses `is_badrpc` directly because `get/2` has no `{badarg, _}`
/// EXIT envelope to distinguish (the BIF never raises `badarg`). A user-
/// stored value whose shape happens to be `{badrpc, _}` (a 2-tuple whose
/// first element is the atom `badrpc`) would be misclassified as an RPC
/// error. The risk is narrow because no production persistent_term value
/// is plausibly that shape, but consumers storing arbitrary user data
/// should be aware that the badrpc envelope is structurally
/// indistinguishable from a stored value that happens to share it.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::get/2` spec,
/// lines 211-216.
pub fn parse_get_default_reply(
    term: Term,
    call: &'static str,
) -> Result<Term, PersistentTermError> {
    if let Some(reason) = is_badrpc(&term) {
        return Err(PersistentTermError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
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
    term: Term,
    call: &'static str,
) -> Result<PersistentTermInfo, PersistentTermError> {
    if let Some(reason) = is_badrpc(&term) {
        return Err(PersistentTermError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    let pairs = match term {
        Term::Map(pairs) => pairs,
        other => {
            return Err(PersistentTermError::UnexpectedReply {
                call,
                term: Box::new(other),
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
