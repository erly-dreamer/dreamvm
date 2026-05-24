//! Decoding of `global` BIF RPC replies.
//!
//! Entry points:
//! - [`parse_registered_names_reply`]: decodes `registered_names()` list.
//! - [`parse_whereis_name_reply`]: decodes `whereis_name(Name)` pid-or-undefined.
//!
//! The two BIFs have distinct wire shapes (list-of-terms vs pid-or-atom);
//! no decoder aliasing. The `undefined` atom reply from `whereis_name`
//! maps to `Ok(None)`, not an error.

use rizer_etf::Term;
use rizer_rpc::is_badrpc;
use rizer_symbols::Pid;

use crate::error::GlobalError;

// ---------------------------------------------------------------------------
// registered_names
// ---------------------------------------------------------------------------

/// Parse the reply from `global:registered_names()`.
///
/// Reply is a list of arbitrary `Term` values (the globally-registered
/// names). Order is whatever OTP's ETS table-scan returns; the decoder
/// preserves it verbatim (`global.erl` lines 534-535).
///
/// Returns `Ok(vec![])` for an empty list. Returns
/// `Err(GlobalError::UnexpectedReply)` when the term is not a list at all.
///
/// Reference: `lib/kernel/src/global.erl::registered_names/0` spec,
/// lines 531-535.
pub fn parse_registered_names_reply(
    term: Term,
    call: &'static str,
) -> Result<Vec<Term>, GlobalError> {
    if let Some(reason) = is_badrpc(&term) {
        return Err(GlobalError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    match term {
        Term::Nil => Ok(vec![]),
        Term::List { elements, .. } => Ok(elements),
        other => Err(GlobalError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// whereis_name
// ---------------------------------------------------------------------------

/// Parse the reply from `global:whereis_name(Name)`.
///
/// OTP returns a bare `pid()` when the name is registered, or the atom
/// `undefined` when it is not (`global.erl` lines 380-383). The decoder
/// maps `undefined` to `Ok(None)` and a valid pid to `Ok(Some(pid))`.
///
/// Returns `Err(GlobalError::UnexpectedReply)` when the reply is neither a
/// pid nor the atom `undefined`.
///
/// Reference: `lib/kernel/src/global.erl::whereis_name/1` spec,
/// lines 380-383.
pub fn parse_whereis_name_reply(
    term: Term,
    call: &'static str,
) -> Result<Option<Pid>, GlobalError> {
    if let Some(reason) = is_badrpc(&term) {
        return Err(GlobalError::BadRpc {
            call,
            reason: Box::new(reason.clone()),
        });
    }
    match term {
        // The registered name was found; reply is the owning pid.
        Term::Pid(p) => Ok(Some(p)),
        // Name not registered; OTP returns the literal atom `undefined`.
        Term::Atom(ref a) if a.as_str() == "undefined" => Ok(None),
        // Any other reply is a shape we don't understand.
        other => Err(GlobalError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}
