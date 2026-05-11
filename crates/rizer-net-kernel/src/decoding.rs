//! Decoding of `net_kernel` BIF RPC replies.
//!
//! Entry points:
//! - [`parse_nodename_reply`]: decodes the `nodename/0` bare-atom reply.
//! - [`parse_get_state_reply`]: decodes the `get_state/0` map reply.
//! - [`parse_get_net_ticktime_reply`]: decodes the `get_net_ticktime/0`
//!   integer / tuple / atom reply.
//!
//! All three BIFs have distinct wire shapes; no decoder aliasing.

use rizer_etf::{Term, describe_term};
use rizer_symbols::Atom;

use crate::error::NetKernelError;
use crate::types::{DistState, NameDomain, NameType, NetTicktime, StartedKind};

// ---------------------------------------------------------------------------
// nodename
// ---------------------------------------------------------------------------

/// Parse the reply from `net_kernel:nodename/0`.
///
/// The OTP gen_server handler returns `State#state.node`, which is the
/// atom node name (e.g. `'peer@host'`). The reply is a bare atom on the
/// wire.
///
/// Returns `Err(NetKernelError::UnexpectedReply)` for any non-atom reply.
///
/// Reference: `lib/kernel/src/net_kernel.erl::handle_call(nodename, ...)`
/// lines 1242-1243.
pub fn parse_nodename_reply(term: Term, call: &'static str) -> Result<Atom, NetKernelError> {
    match term {
        Term::Atom(a) => Ok(a),
        other => Err(NetKernelError::UnexpectedReply {
            call,
            term: Box::new(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// get_state
// ---------------------------------------------------------------------------

/// Parse the reply from `net_kernel:get_state/0`.
///
/// OTP returns a map with the following fields (since OTP 25.0):
/// - `started => no | static | dynamic`
/// - `name => atom()` (present when `started != no`; is the atom
///   `undefined` when `name_type = dynamic` and no peer has assigned
///   a name yet -- surfaces as `Some(atom("undefined"))`, not `None`)
/// - `name_type => static | dynamic` (present when `started != no`)
/// - `name_domain => shortnames | longnames` (present when `started != no`)
///
/// When distribution is fully off, only `#{started => no}` is returned.
///
/// Unknown atoms in `started`, `name_type`, or `name_domain` fields surface
/// as `NetKernelError::DecodeState` so future OTP versions that add new
/// variants do not produce a panic or silent truncation. A non-atom value
/// for the `name` field also surfaces as `NetKernelError::DecodeState`.
///
/// Reference: `lib/kernel/src/net_kernel.erl::get_state/0` lines 328-339;
/// `handle_call(get_state, ...)` lines 1322-1343.
pub fn parse_get_state_reply(term: Term, call: &'static str) -> Result<DistState, NetKernelError> {
    let pairs = match term {
        Term::Map(pairs) => pairs,
        other => {
            return Err(NetKernelError::UnexpectedReply {
                call,
                term: Box::new(other),
            });
        }
    };

    let started = map_get_atom(&pairs, "started").ok_or(NetKernelError::MissingStateKey {
        call,
        key: "started",
    })?;

    let started_kind = match started.as_str() {
        "static" => StartedKind::Static,
        "dynamic" => StartedKind::Dynamic,
        "no" => StartedKind::No,
        _ => {
            return Err(NetKernelError::DecodeState {
                call,
                field: "started",
                got: describe_term(&Term::Atom(started)),
            });
        }
    };

    if started_kind == StartedKind::No {
        // Only `#{started => no}` is present; remaining keys are absent.
        return Ok(DistState {
            started: StartedKind::No,
            name: None,
            name_type: None,
            name_domain: None,
        });
    }

    // When started, the other three keys are guaranteed by the OTP source
    // (net_kernel.erl lines 1339-1342).
    //
    // `name` is the atom node name. When name_type is dynamic and no peer
    // has connected yet, OTP puts the atom `undefined` in the map; we
    // preserve it as-is (net_kernel.erl lines 1330-1332). Non-atom values
    // are a decoder error -- we do not coerce them.
    let name = map_get_atom(&pairs, "name")
        .map(Ok)
        .or_else(|| {
            // Key is present but not an atom: look up the raw term and fail.
            pairs.iter().find_map(|(k, v)| {
                if let Term::Atom(ka) = k
                    && ka.as_str() == "name"
                {
                    Some(Err(NetKernelError::DecodeState {
                        call,
                        field: "name",
                        got: describe_term(v),
                    }))
                } else {
                    None
                }
            })
        })
        .transpose()?;

    let name_type_atom =
        map_get_atom(&pairs, "name_type").ok_or(NetKernelError::MissingStateKey {
            call,
            key: "name_type",
        })?;
    let name_type = match name_type_atom.as_str() {
        "static" => NameType::Static,
        "dynamic" => NameType::Dynamic,
        _ => {
            return Err(NetKernelError::DecodeState {
                call,
                field: "name_type",
                got: describe_term(&Term::Atom(name_type_atom)),
            });
        }
    };

    let name_domain_atom =
        map_get_atom(&pairs, "name_domain").ok_or(NetKernelError::MissingStateKey {
            call,
            key: "name_domain",
        })?;
    let name_domain = match name_domain_atom.as_str() {
        "shortnames" => NameDomain::Shortnames,
        "longnames" => NameDomain::Longnames,
        _ => {
            return Err(NetKernelError::DecodeState {
                call,
                field: "name_domain",
                got: describe_term(&Term::Atom(name_domain_atom)),
            });
        }
    };

    Ok(DistState {
        started: started_kind,
        name,
        name_type: Some(name_type),
        name_domain: Some(name_domain),
    })
}

// ---------------------------------------------------------------------------
// get_net_ticktime
// ---------------------------------------------------------------------------

/// Parse the reply from `net_kernel:get_net_ticktime/0`.
///
/// OTP's `get_net_ticktime/0` calls `ticktime_res(request(ticktime))`
/// on the remote node (`net_kernel.erl` lines 465-466). The `ticktime_res/1`
/// helper (`net_kernel.erl` lines 680-682) converts the internal millisecond
/// tick time to seconds before returning. The wire reply is therefore already
/// in seconds:
///
/// - `pos_integer()` -> `NetTicktime::Seconds(n)`
/// - `{ongoing_change_to, pos_integer()}` -> `NetTicktime::ChangingTo(n)`
/// - `ignored` atom -> `NetTicktime::Ignored`
///
/// Any other shape is `Err(NetKernelError::UnexpectedReply)`.
///
/// Reference: `lib/kernel/src/net_kernel.erl::get_net_ticktime/0`
/// lines 465-466; `ticktime_res/1` lines 680-682; spec lines 462-464.
pub fn parse_get_net_ticktime_reply(
    term: Term,
    call: &'static str,
) -> Result<NetTicktime, NetKernelError> {
    match &term {
        Term::SmallInteger(n) if *n > 0 => return Ok(NetTicktime::Seconds(*n as u64)),
        Term::Integer(n) if *n > 0 => return Ok(NetTicktime::Seconds(*n as u64)),
        Term::Atom(a) if a.as_str() == "ignored" => return Ok(NetTicktime::Ignored),
        Term::Tuple(fields) if fields.len() == 2 => {
            if let Term::Atom(tag) = &fields[0]
                && tag.as_str() == "ongoing_change_to"
            {
                let secs = match &fields[1] {
                    Term::SmallInteger(n) if *n > 0 => *n as u64,
                    Term::Integer(n) if *n > 0 => *n as u64,
                    _ => {
                        return Err(NetKernelError::UnexpectedReply {
                            call,
                            term: Box::new(term),
                        });
                    }
                };
                return Ok(NetTicktime::ChangingTo(secs));
            }
        }
        _ => {}
    }
    Err(NetKernelError::UnexpectedReply {
        call,
        term: Box::new(term),
    })
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Look up a key in an ETF map by atom name, returning the atom value if
/// both the key and value are atoms.
fn map_get_atom(pairs: &[(Term, Term)], key: &str) -> Option<Atom> {
    for (k, v) in pairs {
        if let Term::Atom(ka) = k
            && ka.as_str() == key
            && let Term::Atom(va) = v
        {
            return Some(va.clone());
        }
    }
    None
}
