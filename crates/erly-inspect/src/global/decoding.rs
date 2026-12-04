//! Decoding of `global` BIF RPC replies.
//!
//! Entry points:
//! - [`parse_registered_names_reply`]: decodes `registered_names()` list.
//! - [`parse_whereis_name_reply`]: decodes `whereis_name(Name)` pid-or-undefined.
//! - [`parse_register_name_reply`]: decodes `register_name(Name, Pid)`
//!   `yes`/`no` to `bool`.
//! - [`parse_unregister_name_reply`]: decodes `unregister_name(Name)`;
//!   always the literal atom `ok`.
//! - [`parse_re_register_name_reply`]: decodes `re_register_name(Name, Pid)`;
//!   always the literal atom `yes`.
//! - [`parse_set_lock_reply`]: decodes `set_lock/1,2,3` `boolean()` reply.
//! - [`parse_del_lock_reply`]: decodes `del_lock/1,2`; always the literal
//!   atom `true`.
//!
//! Each decoder has a distinct wire shape; no decoder aliasing. The
//! `undefined` atom reply from `whereis_name` maps to `Ok(None)`, not an
//! error.

use crate::deps::erly_rpc::take_badrpc_reason;
use erly_etf::Term;
use erly_symbols::{NodeName, Pid};

use crate::global::error::GlobalError;

/// Parse `global:sync/0,1`.
pub fn parse_sync_reply(mut term: Term, call: &'static str) -> Result<(), GlobalError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(GlobalError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &mut term {
        Term::Atom(atom) if atom.as_str() == "ok" => Ok(()),
        Term::Tuple(fields)
            if fields.len() == 2
                && matches!(&fields[0], Term::Atom(atom) if atom.as_str() == "error") =>
        {
            let mut fields = std::mem::take(fields);
            Err(GlobalError::SyncFailed {
                call,
                reason: Box::new(fields.remove(1)),
            })
        }
        _ => Err(GlobalError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

/// Parse the node list returned by `global:disconnect/0`.
pub fn parse_disconnect_reply(
    mut term: Term,
    call: &'static str,
) -> Result<Vec<NodeName>, GlobalError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(GlobalError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let elements = match &mut term {
        Term::Nil => return Ok(Vec::new()),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => std::mem::take(elements),
        _ => {
            return Err(GlobalError::UnexpectedReply {
                call,
                term: Box::new(term),
            });
        }
    };
    let mut nodes = Vec::with_capacity(elements.len());
    for element in elements {
        let node = match &element {
            Term::Atom(atom) => NodeName::parse(atom.as_str()),
            _ => {
                return Err(GlobalError::UnexpectedReply {
                    call,
                    term: Box::new(element),
                });
            }
        };
        let Ok(node) = node else {
            return Err(GlobalError::UnexpectedReply {
                call,
                term: Box::new(element),
            });
        };
        nodes.push(node);
    }
    Ok(nodes)
}

/// Return the opaque internal state from `global:info/0`.
///
/// OTP marks this call undocumented and returns its private `#state{}`
/// record. The codec only strips `{badrpc, Reason}` and otherwise preserves
/// the term so OTP can evolve that record without a false stable Rust type.
pub fn parse_info_reply(mut term: Term, call: &'static str) -> Result<Term, GlobalError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(GlobalError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    Ok(term)
}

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
/// `Err(GlobalError::UnexpectedReply)` when the term is not a proper list:
/// neither a non-list term nor an improper tail (a tail would silently
/// truncate the name list, so it is rejected instead).
///
/// Reference: `lib/kernel/src/global.erl::registered_names/0` spec,
/// lines 531-535.
pub fn parse_registered_names_reply(
    mut term: Term,
    call: &'static str,
) -> Result<Vec<Term>, GlobalError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(GlobalError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &mut term {
        Term::Nil => Ok(vec![]),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
            Ok(std::mem::take(elements))
        }
        _ => Err(GlobalError::UnexpectedReply {
            call,
            term: Box::new(term),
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
    mut term: Term,
    call: &'static str,
) -> Result<Option<Pid>, GlobalError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(GlobalError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        // The registered name was found; reply is the owning pid.
        Term::Pid(p) => Ok(Some(p.clone())),
        // Name not registered; OTP returns the literal atom `undefined`.
        Term::Atom(a) if a.as_str() == "undefined" => Ok(None),
        // Any other reply is a shape we don't understand.
        _ => Err(GlobalError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

// ---------------------------------------------------------------------------
// register_name
// ---------------------------------------------------------------------------

/// Parse the reply from `global:register_name(Name, Pid)`.
///
/// OTP returns the atom `yes` on success or `no` on failure: the name is
/// already registered, or -- under OTP's default duplicate-PID policy --
/// `Pid` is already registered under a different name
/// (`global.erl::register_name/3` lines 452-466, the registrar `Fun`'s
/// `where(Name)` and `check_dupname` conjuncts). Kernel's
/// `global_multi_name_action = allow` opts out of the duplicate-PID
/// rejection; the unused-name rule always holds. Decoded to `true` /
/// `false` respectively.
///
/// Reference: `lib/kernel/src/global.erl::register_name/2` spec,
/// lines 399-402.
pub fn parse_register_name_reply(mut term: Term, call: &'static str) -> Result<bool, GlobalError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(GlobalError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match term {
        Term::Atom(ref a) if a.as_str() == "yes" => Ok(true),
        Term::Atom(ref a) if a.as_str() == "no" => Ok(false),
        other => Err(GlobalError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// unregister_name
// ---------------------------------------------------------------------------

/// Parse the reply from `global:unregister_name(Name)`.
///
/// OTP always returns the literal atom `ok`, whether or not `Name` was
/// registered (`global.erl::unregister_name/1` lines 487-500).
///
/// Reference: `lib/kernel/src/global.erl::unregister_name/1` spec,
/// lines 485-486.
pub fn parse_unregister_name_reply(mut term: Term, call: &'static str) -> Result<(), GlobalError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(GlobalError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match term {
        Term::Atom(ref a) if a.as_str() == "ok" => Ok(()),
        other => Err(GlobalError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// re_register_name
// ---------------------------------------------------------------------------

/// Parse the reply from `global:re_register_name(Name, Pid)`.
///
/// OTP always returns the literal atom `yes`
/// (`global.erl::re_register_name/3` lines 519-528 -- the registrar `Fun`
/// unconditionally returns `yes`, no `no` branch).
///
/// Reference: `lib/kernel/src/global.erl::re_register_name/2` spec,
/// lines 503-506.
pub fn parse_re_register_name_reply(mut term: Term, call: &'static str) -> Result<(), GlobalError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(GlobalError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match term {
        Term::Atom(ref a) if a.as_str() == "yes" => Ok(()),
        other => Err(GlobalError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// set_lock
// ---------------------------------------------------------------------------

/// Parse the reply from `global:set_lock/1,2,3`.
///
/// OTP's declared return type is `boolean()` (`global.erl` lines 580-582
/// and 588-591), but both arities default `Retries` to `infinity`, so in
/// practice the call blocks until the lock is acquired. The `false` branch is
/// reachable through `set_lock/3` with a finite retry policy.
///
/// Two caveats on the boolean's meaning:
///
/// - An explicit empty node list (arity 2/3 with `Nodes == []`) returns
///   `true` immediately without contacting any peer lock server
///   (`global.erl`: `set_lock({_ResourceId, _LockRequesterId}, [], _, _) ->
///   true`) -- a successful no-op, independent of the executing process's
///   lifetime.
/// - A `true` from a nonempty node set reflects the replies OTP collected:
///   `set_lock_on_nodes` inspects `Replies` and discards `BadNodes`
///   (`global.erl` lines 1765-1796), so the boolean is not proof that every
///   targeted member participated.
///
/// Reference: `lib/kernel/src/global.erl::set_lock/1` spec, lines 580-582;
/// `set_lock/2` spec, lines 588-591; `set_lock/3` spec and implementation,
/// lines 626-648.
pub fn parse_set_lock_reply(mut term: Term, call: &'static str) -> Result<bool, GlobalError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(GlobalError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match term {
        Term::Atom(ref a) if a.as_str() == "true" => Ok(true),
        Term::Atom(ref a) if a.as_str() == "false" => Ok(false),
        other => Err(GlobalError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// del_lock
// ---------------------------------------------------------------------------

/// Parse the reply from `global:del_lock/1,2`.
///
/// OTP always returns the literal atom `true`
/// (`global.erl::del_lock/2` lines 661-664).
///
/// Reference: `lib/kernel/src/global.erl::del_lock/1` spec, lines 652-653;
/// `del_lock/2` spec, lines 658-660.
pub fn parse_del_lock_reply(mut term: Term, call: &'static str) -> Result<(), GlobalError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(GlobalError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match term {
        Term::Atom(ref a) if a.as_str() == "true" => Ok(()),
        other => Err(GlobalError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}
