//! Decoding of `persistent_term` BIF RPC replies.
//!
//! Entry points:
//! - [`parse_get_all_reply`]: decodes `get/0` list of `{Key, Value}` 2-tuples.
//! - [`parse_get_reply`]: decodes the `get/1` value probe; maps the
//!   `badarg` EXIT shape to `Ok(None)` and other badrpc envelopes to
//!   `Err(BadRpc)`.
//! - [`parse_get_default_reply`]: decodes the `get/2` value probe; returns
//!   the framed term as data (cannot distinguish
//!   present-with-value-equal-to-default from absent, and lifts any
//!   `{badrpc, _}` reply to `Err(BadRpc)`).
//! - [`parse_info_reply`]: decodes `info/0` map reply into [`PersistentTermInfo`].
//! - [`parse_put_reply`]: decodes `put/2` reply; expects the atom `ok`.
//! - [`parse_put_new_reply`]: decodes `put_new/2` reply; expects `ok` and
//!   preserves existing-key `badarg` exceptions as `BadRpc`.
//! - [`parse_erase_reply`]: decodes `erase/1` reply; maps `true`/`false` to a
//!   `bool`.
//!
//! ## The `get/1` and `get/2` list frame
//!
//! The value probes are framed peer-side: `get/1` calls
//! `lists:map(fun persistent_term:get/1, [Key])` and `get/2` calls
//! `lists:zipwith(fun persistent_term:get/2, [Key], [Default])`. On
//! success the peer therefore returns a 1-element list `[Value]`, and
//! every stored or default term, including one shaped like `rpc:call`'s
//! own `{badrpc, _}` envelope, arrives inside that frame. The
//! exceptions (absent key in `get/1`, RPC-layer failures) are raised
//! outside the fun and come back as bare `{badrpc, _}` envelopes, so the
//! frame separates data from the transport's error domain: no stored
//! value is misclassified.

use crate::deps::erly_rpc::take_badrpc_reason;
use erly_etf::{Sign, Term};

use crate::persistent_term::error::PersistentTermError;
use crate::persistent_term::types::PersistentTermInfo;

// ---------------------------------------------------------------------------
// get/0
// ---------------------------------------------------------------------------

/// Parse the reply from `persistent_term:get/0`.
///
/// OTP returns a proper list of `{Key, Value}` 2-tuples, one per stored
/// persistent term (`persistent_term.erl` lines 173-176; the endpoint
/// builds it by prepending each pair onto an initial `[]`, see
/// `erl_bif_persistent.c` `get/0`). Both Key and Value are arbitrary
/// `term()` and are returned opaque.
///
/// The list is walked segment by segment (see the private
/// `collect_proper_list_elements` helper). Returns `Ok(vec![])` for an
/// empty dictionary. Returns
/// `Err(PersistentTermError::UnexpectedReply)` when the reply is not a
/// proper list (including a list whose terminal tail is improper, in any
/// segment position: the endpoint never produces one, and accepting it
/// would publish a partial inventory as complete; the offending tail is
/// what the error carries). Returns
/// `Err(PersistentTermError::UnexpectedReply)` when any entry is not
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
    let elements = collect_proper_list_elements(&mut term, call)?;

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

/// Parse the reply from the `persistent_term:get/1` value probe.
///
/// The probe is framed peer-side as `lists:map(fun persistent_term:get/1,
/// [Key])`, so a present key returns the 1-element list `[Value]` and
/// every stored term arrives inside the frame. An absent key raises
/// `error:badarg` inside the map fun; `rpc:call/4` delivers that as
/// `{badrpc, {'EXIT', {badarg, _Stacktrace}}}` outside the frame.
///
/// This decoder maps:
/// - `{badrpc, {'EXIT', {badarg, Stacktrace}}}` with a proper-list
///   stacktrace -> `Ok(None)` (key absent).
/// - Any other `{badrpc, _}` shape -> `Err(BadRpc)` (remote crash or nodedown).
/// - A proper 1-element list `[V]` -> `Ok(Some(V))` (key present; the
///   frame carries the value, however it is shaped; a segmented
///   construction like `[V | []]` is walked the same way).
/// - Any other term -> `Err(UnexpectedReply)` (outside the endpoint
///   contract: `lists:map` over a 1-element list always yields exactly
///   one element).
///
/// Because values travel inside the frame, a stored `{badrpc, _}` tuple
/// is data, not an RPC failure: the frame is the discriminator, and no
/// stored value is misclassified.
///
/// Reference: `erts/preloaded/src/persistent_term.erl::get/1` spec,
/// lines 192-196.
pub fn parse_get_reply(
    mut term: Term,
    call: &'static str,
) -> Result<Option<Term>, PersistentTermError> {
    // Absence is raised outside the frame, so this shape can only be the
    // missing-key exit; every other badrpc is a transport failure.
    if is_badarg_exit(&term) {
        return Ok(None);
    }
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(PersistentTermError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let framed = singleton_list_element(&mut term, call)?;
    Ok(Some(framed))
}

/// Return true iff `term` matches
/// `{badrpc, {'EXIT', {badarg, Stacktrace}}}` with a proper-list
/// stacktrace.
///
/// The OTP `rpc:call/4` implementation wraps a remote `error:badarg` as
/// `{badrpc, {'EXIT', {badarg, Stacktrace}}}`: `rpc.erl`
/// `execute_call/3` pairs the error class with `erpc:trim_stack/4`'s
/// trimmed frame list, which is always a (possibly empty) proper list.
/// `persistent_term:get/1` raises `error:badarg` for a missing key, and
/// under the `lists:map` probe framing this shape is only produced by
/// that exception; stored values travel inside the frame instead.
///
/// We match strictly: the outer tuple must be a 2-tuple whose first
/// element is the atom `badrpc`; the inner must be a 2-tuple beginning
/// with the atom `'EXIT'`; the exit reason must be exactly a 2-tuple
/// whose first element is `badarg` and whose second field is a proper
/// list (the frames stay opaque). Any deviation from this shape is
/// treated as data or a different RPC-layer failure, not absence.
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
    // The reason is {badarg, Stacktrace}: exactly a 2-tuple starting
    // with `badarg`, and the stacktrace field must be a proper list
    // (`erpc:trim_stack/4` builds it as one).
    match &exit_pair[1] {
        Term::Tuple(reason) if reason.len() == 2 => {
            matches!(&reason[0], Term::Atom(a) if a.as_str() == "badarg")
                && is_proper_list(&reason[1])
        }
        _ => false,
    }
}

/// Walk a reply that must be a proper list and return its elements.
///
/// The walk is iterative and moves each `Term::List` segment's element
/// buffer into the result: the first non-empty segment is taken
/// directly (the flat single-segment replies the wire produces keep
/// their original buffer, no reallocation), later segments append.
/// Rust callers can construct proper lists as chained `Term::List`
/// segments ([kv1 | [kv2]]; ETF wire decoding flattens `LIST_EXT`
/// chains), and every segment is collected. Any terminal tail other
/// than `Nil`, in any segment position, surfaces as
/// `UnexpectedReply` carrying the offending tail; on success `term` is
/// left holding placeholder shells.
fn collect_proper_list_elements(
    term: &mut Term,
    call: &'static str,
) -> Result<Vec<Term>, PersistentTermError> {
    let mut elements: Vec<Term> = Vec::new();
    let mut rest = term;
    loop {
        match rest {
            Term::Nil => break,
            Term::List {
                elements: segment,
                tail,
            } => {
                if elements.is_empty() {
                    elements = std::mem::take(segment);
                } else {
                    elements.append(&mut std::mem::take(segment));
                }
                rest = tail;
            }
            other => {
                let offending = std::mem::replace(other, Term::Nil);
                return Err(PersistentTermError::UnexpectedReply {
                    call,
                    term: Box::new(offending),
                });
            }
        }
    }
    Ok(elements)
}

/// Return true iff the term is a proper list (any terminal tail other
/// than `Nil` makes it improper).
///
/// The walk is iterative: Rust callers can construct `Term` inputs
/// with deeply chained `Term::List` segments (ETF wire decoding
/// flattens `LIST_EXT` chains), and a recursive walk would overflow the
/// call stack on a long chain in debug builds.
fn is_proper_list(term: &Term) -> bool {
    let mut rest = term;
    loop {
        match rest {
            Term::Nil => return true,
            Term::List { tail, .. } => rest = tail,
            _ => return false,
        }
    }
}

/// Walk a reply that must be a proper 1-element list and return its
/// element.
///
/// The list is walked segment by segment (see the private
/// `collect_proper_list_elements` helper). An element count other than one
/// surfaces as `UnexpectedReply` carrying the collected elements
/// rebuilt as a list. On success the frame segments are consumed and
/// `term` is left holding placeholder shells.
fn singleton_list_element(
    term: &mut Term,
    call: &'static str,
) -> Result<Term, PersistentTermError> {
    let mut elements = collect_proper_list_elements(term, call)?;
    if elements.len() != 1 {
        return Err(PersistentTermError::UnexpectedReply {
            call,
            term: Box::new(Term::List {
                elements,
                tail: Box::new(Term::Nil),
            }),
        });
    }
    // Exactly one element: the len == 1 guard above.
    Ok(elements.pop().unwrap())
}

// ---------------------------------------------------------------------------
// get/2
// ---------------------------------------------------------------------------

/// Parse the reply from the `persistent_term:get/2` value probe.
///
/// The probe is framed peer-side as `lists:zipwith(fun
/// persistent_term:get/2, [Key], [Default])`: the peer returns the
/// 1-element list `[Value]` for a present key and `[Default]` for an
/// absent one (`persistent_term.erl` lines 211-216). `get/2` never
/// raises `badarg`, so there is no wire-level distinction between
/// "present" and "absent": the framed term is the caller's chosen
/// default in the absent case and the stored value in the present case.
///
/// The decoder returns the framed term, except when the reply is a
/// bare `{badrpc, Reason}` envelope (the remote node went down
/// mid-call, or another RPC-layer failure occurred): under the probe
/// framing a stored or default `{badrpc, _}` value arrives inside the
/// frame and is returned as data, so a bare envelope can only be a
/// transport failure. Surfacing it as `Err(PersistentTermError::BadRpc)`
/// prevents the error tuple from being returned as if it were the
/// stored value or default.
///
/// Any reply that is neither a badrpc envelope nor a proper 1-element
/// list (a segmented construction like `[V | []]` is walked the same
/// way) is outside the endpoint contract (`lists:zipwith` over
/// 1-element lists always yields exactly one element) and surfaces as
/// `Err(PersistentTermError::UnexpectedReply)`.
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
    let framed = singleton_list_element(&mut term, call)?;
    Ok(framed)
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
/// `UnexpectedReply` carrying the offending value. A repeated `count` or
/// `memory` field also surfaces as `UnexpectedReply`: the endpoint
/// constructs exactly one of each (`erl_bif_persistent.c` info/0), and the
/// owned `Term::Map` representation is a plain pair vector that can carry
/// duplicates a wire decoder would have rejected; silently keeping the
/// last occurrence would fabricate an inventory.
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
            "count" if count.is_none() => count = Some(extract_nonneg_int(value, call)?),
            "count" => {
                return Err(PersistentTermError::UnexpectedReply {
                    call,
                    term: Box::new(value),
                });
            }
            "memory" if memory.is_none() => memory = Some(extract_nonneg_int(value, call)?),
            "memory" => {
                return Err(PersistentTermError::UnexpectedReply {
                    call,
                    term: Box::new(value),
                });
            }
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
