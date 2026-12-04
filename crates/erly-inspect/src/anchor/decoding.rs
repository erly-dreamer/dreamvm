//! Reply decoders for `erly_companion` RPC calls.
//!
//! Each function decodes a [`Term`] reply from one companion RPC. On
//! unexpected shapes, returns a typed [`AnchorError::UnexpectedReply`]
//! carrying a [`TermDescription`]; never a debug-stringified or
//! fabricated value.

use std::time::Duration;

use crate::deps::erly_rpc::is_badrpc;
use erly_etf::{Term, describe_term, term_to_u64};
use erly_symbols::Pid;

use crate::anchor::error::{ActionFailure, AnchorError, CompanionError};

/// Detect `{badrpc, Reason}` envelopes and surface them as
/// [`AnchorError::BadRpc`] before any success-shape pattern matching.
///
/// OTP's `rpc:call/4` wraps remote crashes and `nodedown` failures in
/// this envelope (`rpc.erl::execute_call/3` lines 306-323 and
/// `rpcify_exception/1` lines 540-563). Without this guard the envelope
/// would either decode as `Ok(_)` via fabrication or be swallowed as
/// `UnexpectedReply`; both discard the typed source.
///
/// The reason is cloned rather than moved out of the reply because
/// `Term` implements `Drop`, which forbids partial field moves; this
/// helper only runs on the badrpc error path.
fn check_badrpc<E: std::error::Error + 'static>(
    reply: &Term,
    call: &'static str,
) -> Result<(), AnchorError<E>> {
    if let Some(reason) = is_badrpc(reply) {
        return Err(AnchorError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// version/0 reply
// ---------------------------------------------------------------------------

/// Decode the reply from `erly_companion:version/0`.
///
/// Expected shape: a non-negative integer that fits in `u32`. The shared
/// checked conversion accepts every integer wire variant (small integer,
/// boxed integer, bigint) whose value is representable; negative or
/// out-of-range integers and any other shape are `UnexpectedReply`.
pub fn decode_version<E: std::error::Error + 'static>(reply: Term) -> Result<u32, AnchorError<E>> {
    check_badrpc(&reply, "erly_companion:version")?;
    match term_to_u64(&reply) {
        Some(v) if v <= u32::MAX as u64 => return Ok(v as u32),
        _ => {}
    }
    Err(AnchorError::UnexpectedReply {
        context: "erly_companion:version",
        term: describe_term(&reply),
    })
}

// ---------------------------------------------------------------------------
// erlang:system_info(otp_release) reply
// ---------------------------------------------------------------------------

/// Decode the reply from `erlang:system_info(otp_release)`.
///
/// OTP returns the ASCII decimal major release as a charlist. Accumulate its
/// digits directly into a `u32`, without allocating an intermediate string.
/// A non-charlist reply or a charlist that is not a decimal `u32` surfaces
/// as `UnexpectedReply` carrying a description of the term that arrived; we
/// surface the actual shape we got rather than fabricate a
/// `PeerOtpUnsupported { saw: 0 }`, because a future OTP shape like `"27.1"`
/// or `"rc-28"` is something we have not seen and the caller deserves the
/// real shape, not a fabricated zero. `PeerOtpUnsupported` is reserved for
/// the case where the parsed major is genuinely outside the bundled
/// `for_otp_major` matrix: that check lives in the caller
/// (`Anchor::install`), not here.
pub fn decode_otp_release<E: std::error::Error + 'static>(
    reply: Term,
) -> Result<u32, AnchorError<E>> {
    check_badrpc(&reply, "erlang:system_info(otp_release)")?;
    parse_otp_release_major(&reply).map_err(|error| AnchorError::UnexpectedReply {
        context: match error {
            OtpReleaseParseError::NotCharlist => "erlang:system_info(otp_release)",
            OtpReleaseParseError::NotInteger => "erlang:system_info(otp_release) integer parse",
        },
        term: describe_term(&reply),
    })
}

/// Decode the reply from `code:load_binary/3`.
///
/// Expected shapes:
/// - `{module, erly_companion}` -> `Ok(())`
/// - `{error, Reason}` -> `CompanionLoadFailed { reason }`
/// - anything else -> `UnexpectedReply`. A `module` tag naming any other
///   module is also `UnexpectedReply`: the load request carries
///   `erly_companion` (see `args_load_binary`), so a different identity in
///   the success shape contradicts what was sent.
pub fn decode_load_binary<E: std::error::Error + 'static>(
    reply: Term,
) -> Result<(), AnchorError<E>> {
    check_badrpc(&reply, "code:load_binary")?;
    match &reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            if atom_eq(&elems[0], "module") && atom_eq(&elems[1], "erly_companion") {
                return Ok(());
            }
            if atom_eq(&elems[0], "error") {
                let reason = elems[1].clone();
                return Err(AnchorError::Companion(
                    CompanionError::CompanionLoadFailed { reason },
                ));
            }
        }
        _ => {}
    }
    Err(AnchorError::UnexpectedReply {
        context: "code:load_binary",
        term: describe_term(&reply),
    })
}

// ---------------------------------------------------------------------------
// install_anchor/2 reply
// ---------------------------------------------------------------------------

/// Decode the reply from `erly_companion:install_anchor/2`.
///
/// Expected shapes:
/// - `{ok, Pid}` -> `Ok(Pid)`
/// - `{error, {bad_action, _}}` -> `CompanionError::InvalidAction`
/// - `{error, Reason}` -> `CompanionError::PeerError`
/// - anything else -> `UnexpectedReply`
pub fn decode_install_anchor<E: std::error::Error + 'static>(
    reply: Term,
) -> Result<Pid, AnchorError<E>> {
    check_badrpc(&reply, "erly_companion:install_anchor")?;
    match &reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            if atom_eq(&elems[0], "ok")
                && let Term::Pid(pid) = &elems[1]
            {
                return Ok(pid.clone());
            }
            if atom_eq(&elems[0], "error") {
                return Err(map_companion_error(elems[1].clone()));
            }
        }
        _ => {}
    }
    Err(AnchorError::UnexpectedReply {
        context: "erly_companion:install_anchor",
        term: describe_term(&reply),
    })
}

// ---------------------------------------------------------------------------
// update_anchor/2 reply
// ---------------------------------------------------------------------------

/// Decode the reply from `erly_companion:update_anchor/2`.
///
/// Expected shapes:
/// - `ok` (atom) -> `Ok(())`
/// - `{error, Reason}` -> companion error
/// - anything else -> `UnexpectedReply`
pub fn decode_update_anchor<E: std::error::Error + 'static>(
    reply: Term,
) -> Result<(), AnchorError<E>> {
    check_badrpc(&reply, "erly_companion:update_anchor")?;
    match &reply {
        Term::Atom(a) if a.as_str() == "ok" => return Ok(()),
        Term::Tuple(elems) if elems.len() == 2 && atom_eq(&elems[0], "error") => {
            return Err(map_companion_error(elems[1].clone()));
        }
        _ => {}
    }
    Err(AnchorError::UnexpectedReply {
        context: "erly_companion:update_anchor",
        term: describe_term(&reply),
    })
}

// ---------------------------------------------------------------------------
// ping_anchor/1 reply
// ---------------------------------------------------------------------------

/// Decode the reply from `erly_companion:ping_anchor/1`.
///
/// Expected shapes:
/// - `pong` (atom) -> `Ok(())`
/// - `{error, Reason}` -> companion error
/// - anything else -> `UnexpectedReply`
pub fn decode_ping_anchor<E: std::error::Error + 'static>(
    reply: Term,
) -> Result<(), AnchorError<E>> {
    check_badrpc(&reply, "erly_companion:ping_anchor")?;
    match &reply {
        Term::Atom(a) if a.as_str() == "pong" => return Ok(()),
        Term::Tuple(elems) if elems.len() == 2 && atom_eq(&elems[0], "error") => {
            return Err(map_companion_error(elems[1].clone()));
        }
        _ => {}
    }
    Err(AnchorError::UnexpectedReply {
        context: "erly_companion:ping_anchor",
        term: describe_term(&reply),
    })
}

// ---------------------------------------------------------------------------
// cleanup_anchor/2 reply
// ---------------------------------------------------------------------------

/// Decode the reply from `erly_companion:cleanup_anchor/2`.
///
/// Expected shapes (companion protocol vsn 5+):
/// - `ok` (atom) -> `Ok(())`
/// - `{error, {action_failures, Failures}}` -> `CompanionError::CleanupFailed`
/// - `{error, timeout}` -> `CompanionError::CleanupTimeoutStillRunning`
/// - `{error, noproc}` -> `CompanionError::PeerError { reason: noproc }`
/// - `{error, Reason}` -> `CompanionError::PeerError` (other reasons)
/// - anything else -> `UnexpectedReply`
///
/// The `elapsed` parameter is used to populate `CleanupTimeoutStillRunning`;
/// it should be the wall-clock time spent waiting for the cleanup reply.
pub fn decode_cleanup_anchor<E: std::error::Error + 'static>(
    reply: Term,
    elapsed: Duration,
) -> Result<(), AnchorError<E>> {
    check_badrpc(&reply, "erly_companion:cleanup_anchor")?;
    match &reply {
        Term::Atom(a) if a.as_str() == "ok" => return Ok(()),
        Term::Tuple(elems) if elems.len() == 2 && atom_eq(&elems[0], "error") => {
            return Err(map_cleanup_error(elems[1].clone(), elapsed));
        }
        _ => {}
    }
    Err(AnchorError::UnexpectedReply {
        context: "erly_companion:cleanup_anchor",
        term: describe_term(&reply),
    })
}

/// Map a `{error, Reason}` reason term from `cleanup_anchor/2` to a typed
/// [`AnchorError`].
///
/// Dispatches on cleanup-specific shapes before falling through to the
/// generic companion-error mapper:
/// - `timeout` atom -> `CompanionError::CleanupTimeoutStillRunning`
/// - `{action_failures, Fs}` -> `CompanionError::CleanupFailed`
/// - anything else -> generic companion error (noproc, bad_action, ...)
fn map_cleanup_error<E: std::error::Error + 'static>(
    reason: Term,
    elapsed: Duration,
) -> AnchorError<E> {
    // {error, timeout} -> the receive window expired; peer still running.
    if let Term::Atom(a) = &reason
        && a.as_str() == "timeout"
    {
        return AnchorError::Companion(CompanionError::CleanupTimeoutStillRunning { elapsed });
    }

    // {error, {action_failures, [{Action, Reason}, ...]}} -> failures reported.
    if let Term::Tuple(elems) = &reason
        && elems.len() == 2
        && atom_eq(&elems[0], "action_failures")
    {
        return match decode_action_failures(&elems[1]) {
            Ok(failures) => AnchorError::Companion(CompanionError::CleanupFailed { failures }),
            Err(e) => e,
        };
    }

    // Fall through to the generic mapper for noproc, bad_action, etc.
    map_companion_error(reason)
}

/// Decode a list of `{Action, Reason}` pairs from the peer into a
/// `Vec<ActionFailure>`.
///
/// Fails loud on malformed entries (an entry that is not a 2-tuple)
/// rather than silently dropping them: an `UnexpectedReply` carrying a
/// description of the offending term is surfaced instead of a fabricated
/// empty or truncated failure list.
///
/// An empty failure list is also `UnexpectedReply`: the companion answers
/// `ok` when every action succeeded (`erly_companion.erl` cleanup path),
/// and the public `CleanupFailed` error documents at least one failed
/// action, so `{action_failures, []}` contradicts its own envelope.
/// Any other outer non-list term is `Err(UnexpectedReply)` as well.
fn decode_action_failures<E: std::error::Error + 'static>(
    term: &Term,
) -> Result<Vec<ActionFailure>, AnchorError<E>> {
    let elements = match term {
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements,
        Term::Nil => return Err(unexpected_empty_action_failures()),
        other => {
            return Err(AnchorError::UnexpectedReply {
                context: "cleanup_anchor action-failure outer list",
                term: describe_term(other),
            });
        }
    };
    if elements.is_empty() {
        return Err(unexpected_empty_action_failures());
    }
    elements
        .iter()
        .map(|entry| match entry {
            Term::Tuple(pair) if pair.len() == 2 => Ok(ActionFailure {
                action: pair[0].clone(),
                reason: pair[1].clone(),
            }),
            other => Err(AnchorError::UnexpectedReply {
                context: "cleanup_anchor action-failure entry",
                term: describe_term(other),
            }),
        })
        .collect()
}

fn unexpected_empty_action_failures<E: std::error::Error + 'static>() -> AnchorError<E> {
    AnchorError::UnexpectedReply {
        context: "cleanup_anchor action-failure list is empty",
        term: erly_etf::TermDescription::List { length: 0 },
    }
}

// ---------------------------------------------------------------------------
// dismiss_anchor/1 reply
// ---------------------------------------------------------------------------

/// Decode the reply from `erly_companion:dismiss_anchor/1`.
///
/// Expected shapes:
/// - `ok` (atom) -> `Ok(())`
/// - `{error, Reason}` -> companion error
/// - anything else -> `UnexpectedReply`
pub fn decode_dismiss_anchor<E: std::error::Error + 'static>(
    reply: Term,
) -> Result<(), AnchorError<E>> {
    check_badrpc(&reply, "erly_companion:dismiss_anchor")?;
    match &reply {
        Term::Atom(a) if a.as_str() == "ok" => return Ok(()),
        Term::Tuple(elems) if elems.len() == 2 && atom_eq(&elems[0], "error") => {
            return Err(map_companion_error(elems[1].clone()));
        }
        _ => {}
    }
    Err(AnchorError::UnexpectedReply {
        context: "erly_companion:dismiss_anchor",
        term: describe_term(&reply),
    })
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Map a companion `{error, Reason}` reason term to a typed
/// [`AnchorError<E>`]. Dispatches on known companion error shapes:
/// - `{bad_action, _}` -> `CompanionError::InvalidAction`
/// - anything else -> `CompanionError::PeerError` (forwarded verbatim)
fn map_companion_error<E: std::error::Error + 'static>(reason: Term) -> AnchorError<E> {
    // {bad_action, Action} -- companion validation rejected the action list.
    // Capture elems[1] (the offending action term) so callers can correlate
    // the rejection with their registered action list.
    if let Term::Tuple(elems) = &reason
        && elems.len() == 2
        && atom_eq(&elems[0], "bad_action")
    {
        let offending_action = Box::new(elems[1].clone());
        return AnchorError::Companion(CompanionError::InvalidAction {
            reason: "companion rejected action shape (bad_action)",
            offending_action,
        });
    }
    AnchorError::Companion(CompanionError::PeerError { reason })
}

fn atom_eq(t: &Term, name: &str) -> bool {
    matches!(t, Term::Atom(a) if a.as_str() == name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OtpReleaseParseError {
    NotCharlist,
    NotInteger,
}

fn parse_otp_release_major(t: &Term) -> Result<u32, OtpReleaseParseError> {
    let elements = match t {
        Term::Nil => &[][..],
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements.as_slice(),
        _ => return Err(OtpReleaseParseError::NotCharlist),
    };
    if elements.is_empty() {
        return Err(OtpReleaseParseError::NotInteger);
    }

    let mut major = 0_u32;
    for element in elements {
        let codepoint = match element {
            Term::SmallInteger(value) => u32::from(*value),
            Term::Integer(value) if *value >= 0 => *value as u32,
            _ => return Err(OtpReleaseParseError::NotCharlist),
        };
        if char::from_u32(codepoint).is_none() {
            return Err(OtpReleaseParseError::NotCharlist);
        }
        let digit = codepoint
            .checked_sub(u32::from(b'0'))
            .filter(|digit| *digit <= 9)
            .ok_or(OtpReleaseParseError::NotInteger)?;
        major = major
            .checked_mul(10)
            .and_then(|value| value.checked_add(digit))
            .ok_or(OtpReleaseParseError::NotInteger)?;
    }
    Ok(major)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::{Term, TermDescription};
    use erly_symbols::{Atom, Pid};

    fn atom_term(s: &str) -> Term {
        Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn error_tuple(reason: Term) -> Term {
        Term::Tuple(vec![atom_term("error"), reason])
    }

    fn make_pid() -> Pid {
        let node_atom = Atom::from_utf8(b"target@127.0.0.1").unwrap();
        Pid::new(node_atom, 1, 0, 1)
    }

    // --- version ---

    #[test]
    fn decode_version_small_integer() {
        let result: Result<u32, AnchorError<std::io::Error>> =
            decode_version(Term::SmallInteger(1));
        assert_eq!(result.unwrap(), 1);
    }

    #[test]
    fn decode_version_integer() {
        let result: Result<u32, AnchorError<std::io::Error>> = decode_version(Term::Integer(2));
        assert_eq!(result.unwrap(), 2);
    }

    #[test]
    fn decode_version_bigint_fits_u32() {
        // A wider boxed integer whose value fits u32 is representable: the
        // shared checked conversion (erly-etf term_shape) accepts it.
        let big = Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: 4_000_000_000u64.to_le_bytes().to_vec(),
        });
        let result: Result<u32, AnchorError<std::io::Error>> = decode_version(big);
        assert_eq!(result.unwrap(), 4_000_000_000);
    }

    #[test]
    fn decode_version_negative_integer_is_unexpected() {
        let result: Result<u32, AnchorError<std::io::Error>> = decode_version(Term::Integer(-1));
        assert!(matches!(
            result.unwrap_err(),
            AnchorError::UnexpectedReply { .. }
        ));
    }

    #[test]
    fn decode_version_unexpected_shape() {
        let result: Result<u32, AnchorError<std::io::Error>> = decode_version(atom_term("wat"));
        assert!(matches!(
            result.unwrap_err(),
            AnchorError::UnexpectedReply {
                context: "erly_companion:version",
                ..
            }
        ));
    }

    // --- otp_release ---

    #[test]
    fn decode_otp_release_charlist() {
        let release = charlist("27");
        let result: Result<u32, AnchorError<std::io::Error>> = decode_otp_release(release);
        assert_eq!(result.unwrap(), 27);
    }

    #[test]
    fn decode_otp_release_non_charlist() {
        let result: Result<u32, AnchorError<std::io::Error>> =
            decode_otp_release(atom_term("nope"));
        assert!(matches!(
            result.unwrap_err(),
            AnchorError::UnexpectedReply {
                context: "erlang:system_info(otp_release)",
                ..
            }
        ));
    }

    #[test]
    fn decode_otp_release_non_numeric_charlist() {
        // "27.1" is a valid charlist but does not parse as u32; the
        // parse failure surfaces as UnexpectedReply, not a fabricated
        // major version.
        let result: Result<u32, AnchorError<std::io::Error>> = decode_otp_release(charlist("27.1"));
        assert!(matches!(
            result.unwrap_err(),
            AnchorError::UnexpectedReply {
                context: "erlang:system_info(otp_release) integer parse",
                ..
            }
        ));
    }

    #[test]
    fn decode_otp_release_empty_charlist() {
        let result: Result<u32, AnchorError<std::io::Error>> = decode_otp_release(Term::Nil);
        assert!(matches!(
            result.unwrap_err(),
            AnchorError::UnexpectedReply {
                context: "erlang:system_info(otp_release) integer parse",
                ..
            }
        ));
    }

    #[test]
    fn decode_otp_release_overflow() {
        let result: Result<u32, AnchorError<std::io::Error>> =
            decode_otp_release(charlist("4294967296"));
        assert!(matches!(
            result.unwrap_err(),
            AnchorError::UnexpectedReply {
                context: "erlang:system_info(otp_release) integer parse",
                ..
            }
        ));
    }

    // --- load_binary ---

    #[test]
    fn decode_load_binary_ok() {
        let reply = Term::Tuple(vec![atom_term("module"), atom_term("erly_companion")]);
        let result: Result<(), AnchorError<std::io::Error>> = decode_load_binary(reply);
        assert!(result.is_ok());
    }

    #[test]
    fn decode_load_binary_other_module_is_unexpected() {
        // The load request carries `erly_companion`; a `module` tag naming
        // any other module contradicts what was sent.
        let reply = Term::Tuple(vec![atom_term("module"), atom_term("something_else")]);
        let result: Result<(), AnchorError<std::io::Error>> = decode_load_binary(reply);
        assert!(matches!(
            result.unwrap_err(),
            AnchorError::UnexpectedReply {
                context: "code:load_binary",
                ..
            }
        ));
    }

    #[test]
    fn decode_load_binary_error() {
        let reply = error_tuple(atom_term("badfile"));
        let result: Result<(), AnchorError<std::io::Error>> = decode_load_binary(reply);
        match result.unwrap_err() {
            AnchorError::Companion(CompanionError::CompanionLoadFailed { reason }) => {
                assert!(matches!(&reason, Term::Atom(a) if a.as_str() == "badfile"));
            }
            other => panic!("expected CompanionLoadFailed, got {other:?}"),
        }
    }

    // --- install_anchor ---

    #[test]
    fn decode_install_anchor_ok() {
        let pid = make_pid();
        let reply = Term::Tuple(vec![atom_term("ok"), Term::Pid(pid.clone())]);
        let result: Result<Pid, AnchorError<std::io::Error>> = decode_install_anchor(reply);
        assert_eq!(result.unwrap(), pid);
    }

    #[test]
    fn decode_install_anchor_bad_action() {
        let offending = atom_term("unknown_action");
        let reason = Term::Tuple(vec![atom_term("bad_action"), offending.clone()]);
        let reply = error_tuple(reason);
        let result: Result<Pid, AnchorError<std::io::Error>> = decode_install_anchor(reply);
        match result.unwrap_err() {
            AnchorError::Companion(CompanionError::InvalidAction {
                offending_action, ..
            }) => assert_eq!(*offending_action, offending),
            other => panic!("expected InvalidAction, got {other:?}"),
        }
    }

    /// The offending action term (`{bad_action, Action}` second element)
    /// must be preserved verbatim in `InvalidAction::offending_action`.
    ///
    /// A multi-action install might register several actions; the caller
    /// needs the actual offending term to correlate the rejection with the
    /// list they registered. Discarding it (the pre-fix behaviour) forced
    /// callers to guess which action was rejected.
    #[test]
    fn decode_install_anchor_bad_action_captures_offending_term() {
        // Use a distinctive tuple as the offending action so we can
        // assert the captured value is exactly what the companion returned.
        let offending = Term::Tuple(vec![
            atom_term("delete_ets_table"),
            atom_term("my_weird_table"),
        ]);
        let reason = Term::Tuple(vec![atom_term("bad_action"), offending.clone()]);
        let reply = error_tuple(reason);
        let result: Result<Pid, AnchorError<std::io::Error>> = decode_install_anchor(reply);
        match result.unwrap_err() {
            AnchorError::Companion(CompanionError::InvalidAction {
                offending_action, ..
            }) => {
                assert_eq!(
                    *offending_action, offending,
                    "offending_action must be the exact term from {{bad_action, Action}}"
                );
            }
            other => panic!("expected InvalidAction, got {other:?}"),
        }
    }

    #[test]
    fn decode_install_anchor_peer_error() {
        let reply = error_tuple(atom_term("noproc"));
        let result: Result<Pid, AnchorError<std::io::Error>> = decode_install_anchor(reply);
        match result.unwrap_err() {
            AnchorError::Companion(CompanionError::PeerError { reason }) => {
                assert!(matches!(&reason, Term::Atom(a) if a.as_str() == "noproc"));
            }
            other => panic!("expected PeerError, got {other:?}"),
        }
    }

    #[test]
    fn decode_install_anchor_unexpected() {
        let result: Result<Pid, AnchorError<std::io::Error>> =
            decode_install_anchor(atom_term("wat"));
        match result.unwrap_err() {
            AnchorError::UnexpectedReply { context, term } => {
                assert_eq!(context, "erly_companion:install_anchor");
                assert_eq!(term, TermDescription::Atom("wat".to_owned()));
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }

    // --- ping_anchor ---

    #[test]
    fn decode_ping_pong() {
        let result: Result<(), AnchorError<std::io::Error>> = decode_ping_anchor(atom_term("pong"));
        assert!(result.is_ok());
    }

    #[test]
    fn decode_ping_peer_error() {
        let reply = error_tuple(atom_term("noproc"));
        let result: Result<(), AnchorError<std::io::Error>> = decode_ping_anchor(reply);
        match result.unwrap_err() {
            AnchorError::Companion(CompanionError::PeerError { reason }) => {
                assert!(matches!(&reason, Term::Atom(a) if a.as_str() == "noproc"));
            }
            other => panic!("expected PeerError, got {other:?}"),
        }
    }

    /// A reply shape that is neither `pong` nor `{error, _}` must surface
    /// as `UnexpectedReply` carrying a description of the term that
    /// arrived, never collapsing silently to `Ok(())` or to `PeerError`.
    /// Mirrors the install-anchor unexpected-reply test; covers the
    /// `_ => {}` fallback in `decode_ping_anchor`.
    #[test]
    fn decode_ping_anchor_unexpected() {
        let reply = Term::Tuple(vec![atom_term("a"), atom_term("b"), atom_term("c")]);
        let result: Result<(), AnchorError<std::io::Error>> = decode_ping_anchor(reply);
        match result.unwrap_err() {
            AnchorError::UnexpectedReply { context, term } => {
                assert_eq!(context, "erly_companion:ping_anchor");
                assert_eq!(term, TermDescription::Tuple(3));
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }

    // --- update_anchor ---

    #[test]
    fn decode_update_ok() {
        let result: Result<(), AnchorError<std::io::Error>> = decode_update_anchor(atom_term("ok"));
        assert!(result.is_ok());
    }

    #[test]
    fn decode_update_peer_error() {
        let reply = error_tuple(atom_term("timeout"));
        let result: Result<(), AnchorError<std::io::Error>> = decode_update_anchor(reply);
        match result.unwrap_err() {
            AnchorError::Companion(CompanionError::PeerError { reason }) => {
                assert!(matches!(&reason, Term::Atom(a) if a.as_str() == "timeout"));
            }
            other => panic!("expected PeerError, got {other:?}"),
        }
    }

    /// A reply shape that is neither `ok` nor `{error, _}` must surface as
    /// `UnexpectedReply` carrying a description of the term that arrived.
    /// Covers the `_ => {}` fallback in `decode_update_anchor`.
    #[test]
    fn decode_update_anchor_unexpected() {
        let reply = Term::Tuple(vec![atom_term("a"), atom_term("b"), atom_term("c")]);
        let result: Result<(), AnchorError<std::io::Error>> = decode_update_anchor(reply);
        match result.unwrap_err() {
            AnchorError::UnexpectedReply { context, term } => {
                assert_eq!(context, "erly_companion:update_anchor");
                assert_eq!(term, TermDescription::Tuple(3));
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }

    // --- cleanup_anchor ---

    #[test]
    fn decode_cleanup_ok() {
        let result: Result<(), AnchorError<std::io::Error>> =
            decode_cleanup_anchor(atom_term("ok"), std::time::Duration::ZERO);
        assert!(result.is_ok());
    }

    #[test]
    fn decode_cleanup_peer_error_noproc() {
        let reply = error_tuple(atom_term("noproc"));
        let result: Result<(), AnchorError<std::io::Error>> =
            decode_cleanup_anchor(reply, std::time::Duration::ZERO);
        match result.unwrap_err() {
            AnchorError::Companion(CompanionError::PeerError { reason }) => {
                assert!(matches!(&reason, Term::Atom(a) if a.as_str() == "noproc"));
            }
            other => panic!("expected PeerError, got {other:?}"),
        }
    }

    /// `{error, timeout}` from the companion projects to
    /// `CleanupTimeoutStillRunning` (carrying the measured elapsed
    /// window), not the generic `PeerError`. The peer-side liveness and
    /// retry guidance are documented on the error variant, not asserted
    /// by this decode-level fixture.
    #[test]
    fn decode_cleanup_timeout_surfaces_still_running() {
        let reply = error_tuple(atom_term("timeout"));
        let elapsed = std::time::Duration::from_secs(31);
        let result: Result<(), AnchorError<std::io::Error>> = decode_cleanup_anchor(reply, elapsed);
        assert!(
            matches!(
                result.unwrap_err(),
                AnchorError::Companion(CompanionError::CleanupTimeoutStillRunning {
                    elapsed: e,
                }) if e == elapsed
            ),
            "expected CleanupTimeoutStillRunning"
        );
    }

    /// `{error, {action_failures, [...]}}` surfaces as `CleanupFailed`
    /// with the decoded failure list. The caller should escalate.
    #[test]
    fn decode_cleanup_action_failures_surfaces_cleanup_failed() {
        let failure = Term::Tuple(vec![atom_term("stop_tracer"), atom_term("notsup")]);
        let failures_list = Term::List {
            elements: vec![failure],
            tail: Box::new(Term::Nil),
        };
        let reason = Term::Tuple(vec![atom_term("action_failures"), failures_list]);
        let reply = error_tuple(reason);
        let result: Result<(), AnchorError<std::io::Error>> =
            decode_cleanup_anchor(reply, std::time::Duration::ZERO);
        match result.unwrap_err() {
            AnchorError::Companion(CompanionError::CleanupFailed { failures }) => {
                assert_eq!(failures.len(), 1);
                assert!(
                    matches!(&failures[0].action, Term::Atom(a) if a.as_str() == "stop_tracer")
                );
                assert!(matches!(&failures[0].reason, Term::Atom(a) if a.as_str() == "notsup"));
            }
            other => panic!("expected CleanupFailed, got {other:?}"),
        }
    }

    /// Malformed entries in `{error, {action_failures, [...]}}` surface
    /// as `UnexpectedReply` carrying a description of the offending
    /// term, NOT as
    /// `CleanupFailed { failures: [] }`. This matches the decode
    /// discipline across the rest of the crate (no silent fabrication
    /// on malformed input).
    #[test]
    fn decode_cleanup_malformed_action_failure_entry_surfaces_unexpected_reply() {
        // [bogus_atom] -- the entry is an atom, not a {Action, Reason} 2-tuple.
        let bogus_list = Term::List {
            elements: vec![atom_term("bogus_atom")],
            tail: Box::new(Term::Nil),
        };
        let reason = Term::Tuple(vec![atom_term("action_failures"), bogus_list]);
        let reply = error_tuple(reason);
        let result: Result<(), AnchorError<std::io::Error>> =
            decode_cleanup_anchor(reply, std::time::Duration::ZERO);
        match result.unwrap_err() {
            AnchorError::UnexpectedReply { context, term } => {
                assert_eq!(context, "cleanup_anchor action-failure entry");
                assert_eq!(term, TermDescription::Atom("bogus_atom".to_owned()));
            }
            other => {
                panic!("expected UnexpectedReply for malformed action-failure entry, got {other:?}")
            }
        }
    }

    /// Empty `{error, {action_failures, []}}` surfaces as `UnexpectedReply`:
    /// the companion answers `ok` for an empty failure accumulator, and the
    /// public `CleanupFailed` error documents at least one failed action, so
    /// a failure envelope without failures contradicts itself and must not
    /// decode as a fabricated `CleanupFailed { failures: [] }`.
    #[test]
    fn decode_cleanup_empty_action_failures_surfaces_unexpected_reply() {
        let reason = Term::Tuple(vec![atom_term("action_failures"), Term::Nil]);
        let reply = error_tuple(reason);
        let result: Result<(), AnchorError<std::io::Error>> =
            decode_cleanup_anchor(reply, std::time::Duration::ZERO);
        match result.unwrap_err() {
            AnchorError::UnexpectedReply { context, .. } => {
                assert_eq!(context, "cleanup_anchor action-failure list is empty");
            }
            other => panic!("expected UnexpectedReply(empty), got {other:?}"),
        }
    }

    // --- badrpc detection ---

    /// `{badrpc, undef}` (companion module not loaded on the peer) must
    /// surface as `AnchorError::BadRpc` rather than `UnexpectedReply`.
    /// This one fixture pins the install decoder's call label and reason
    /// retention; the cross-decoder sweep below drives every reply
    /// decoder through the same envelope.
    #[test]
    fn decode_install_anchor_badrpc_surfaces_bad_rpc() {
        let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("undef")]);
        let result: Result<Pid, AnchorError<std::io::Error>> = decode_install_anchor(reply);
        match result.unwrap_err() {
            AnchorError::BadRpc { call, reason } => {
                assert_eq!(call, "erly_companion:install_anchor");
                assert!(matches!(&*reason, Term::Atom(a) if a.as_str() == "undef"));
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    /// Cross-decoder sweep: a `{badrpc, undef}` reply MUST surface as
    /// `AnchorError::BadRpc { call, .. }` from every reply decoder, with the
    /// `call` label naming the companion function. This catches the
    /// regression where a future decoder is added (or an existing one
    /// refactored) without the `check_badrpc(&reply, "...")` guard at the
    /// top of the body, leaving a remote `undef` / `nodedown` / crash to
    /// fall through to `UnexpectedReply` and lose the typed source.
    ///
    /// The eight decoder shapes have slightly different signatures
    /// (extra `elapsed` on `decode_cleanup_anchor`); we drive each by name
    /// rather than via a generic helper so a signature change is a
    /// compile-time prompt to update this test.
    #[test]
    fn every_reply_decoder_surfaces_badrpc() {
        fn assert_badrpc<T>(result: Result<T, AnchorError<std::io::Error>>, expected_call: &str)
        where
            T: std::fmt::Debug,
        {
            match result {
                Err(AnchorError::BadRpc { call, reason }) => {
                    assert_eq!(call, expected_call);
                    assert!(
                        matches!(&*reason, Term::Atom(a) if a.as_str() == "undef"),
                        "expected reason atom `undef`, got {reason:?}"
                    );
                }
                other => panic!("expected BadRpc {{ call: {expected_call} }}, got {other:?}"),
            }
        }
        fn badrpc_reply() -> Term {
            Term::Tuple(vec![atom_term("badrpc"), atom_term("undef")])
        }

        assert_badrpc(decode_version(badrpc_reply()), "erly_companion:version");
        assert_badrpc(
            decode_otp_release(badrpc_reply()),
            "erlang:system_info(otp_release)",
        );
        assert_badrpc(decode_load_binary(badrpc_reply()), "code:load_binary");
        assert_badrpc(
            decode_install_anchor(badrpc_reply()),
            "erly_companion:install_anchor",
        );
        assert_badrpc(
            decode_update_anchor(badrpc_reply()),
            "erly_companion:update_anchor",
        );
        assert_badrpc(
            decode_ping_anchor(badrpc_reply()),
            "erly_companion:ping_anchor",
        );
        assert_badrpc(
            decode_cleanup_anchor(badrpc_reply(), Duration::from_millis(0)),
            "erly_companion:cleanup_anchor",
        );
        assert_badrpc(
            decode_dismiss_anchor(badrpc_reply()),
            "erly_companion:dismiss_anchor",
        );
    }

    // --- dismiss_anchor ---

    #[test]
    fn decode_dismiss_ok() {
        let result: Result<(), AnchorError<std::io::Error>> =
            decode_dismiss_anchor(atom_term("ok"));
        assert!(result.is_ok());
    }

    #[test]
    fn decode_dismiss_peer_error() {
        let reply = error_tuple(atom_term("noproc"));
        let result: Result<(), AnchorError<std::io::Error>> = decode_dismiss_anchor(reply);
        match result.unwrap_err() {
            AnchorError::Companion(CompanionError::PeerError { reason }) => {
                assert!(matches!(&reason, Term::Atom(a) if a.as_str() == "noproc"));
            }
            other => panic!("expected PeerError, got {other:?}"),
        }
    }

    /// A reply shape that is neither `ok` nor `{error, _}` must surface as
    /// `UnexpectedReply` carrying a description of the term that arrived.
    /// Covers the `_ => {}` fallback in `decode_dismiss_anchor`.
    #[test]
    fn decode_dismiss_anchor_unexpected() {
        let reply = Term::Tuple(vec![atom_term("a"), atom_term("b"), atom_term("c")]);
        let result: Result<(), AnchorError<std::io::Error>> = decode_dismiss_anchor(reply);
        match result.unwrap_err() {
            AnchorError::UnexpectedReply { context, term } => {
                assert_eq!(context, "erly_companion:dismiss_anchor");
                assert_eq!(term, TermDescription::Tuple(3));
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }

    // helper
    fn charlist(s: &str) -> Term {
        let elements: Vec<Term> = s.chars().map(|c| Term::Integer(c as i32)).collect();
        if elements.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements,
                tail: Box::new(Term::Nil),
            }
        }
    }
}
