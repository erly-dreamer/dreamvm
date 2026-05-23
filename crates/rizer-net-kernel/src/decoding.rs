//! Decoding of `net_kernel` BIF RPC replies.
//!
//! Entry points:
//! - [`parse_nodename_reply`]: decodes the `nodename/0` bare-atom reply.
//! - [`parse_get_state_reply`]: decodes the `get_state/0` map reply.
//! - [`parse_get_net_ticktime_reply`]: decodes the `get_net_ticktime/0`
//!   integer / tuple / atom reply.
//!
//! All three BIFs have distinct wire shapes; no decoder aliasing.

use rizer_etf::{Term, etf_map_get_atom_strict, term_to_u64};

use crate::error::NetKernelError;
use crate::types::{DistState, NameDomain, NameType, NetTicktime, NodeName, StartedKind};

// ---------------------------------------------------------------------------
// nodename
// ---------------------------------------------------------------------------

/// Parse the reply from `net_kernel:nodename/0`.
///
/// The OTP gen_server handler returns `State#state.node`, which is the
/// atom node name (e.g. `'peer@host'`). The reply is a bare atom on the
/// wire.
///
/// When the `net_kernel` gen_server is unavailable (crashed or restarting
/// under `net_sup`) and the node uses a static name, `request/1` falls
/// through to `retry_request_maybe/1`, which returns the bare atom
/// `ignored` (`net_kernel.erl` lines 760-771). This decoder maps that
/// sentinel to [`NodeName::Ignored`]; any other atom maps to
/// [`NodeName::Named`].
///
/// Returns `Err(NetKernelError::UnexpectedReply)` for any non-atom reply.
///
/// Reference: `lib/kernel/src/net_kernel.erl`:
/// - `handle_call(nodename, ...)` lines 1242-1243
/// - `request/1` lines 745-758
/// - `retry_request_maybe/1` lines 760-771
pub fn parse_nodename_reply(term: Term, call: &'static str) -> Result<NodeName, NetKernelError> {
    match term {
        Term::Atom(a) if a.as_str() == "ignored" => Ok(NodeName::Ignored),
        Term::Atom(a) => Ok(NodeName::Named(a)),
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

    let started = etf_map_get_atom_strict(&pairs, "started")
        .map_err(|got| NetKernelError::DecodeState {
            call,
            field: "started",
            got,
        })?
        .ok_or(NetKernelError::MissingStateKey {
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
                got: rizer_etf::describe_term(&Term::Atom(started)),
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
    // are a decoder error -- we do not coerce them. A missing `name` key
    // when started != no is also a decoder error.
    let name = etf_map_get_atom_strict(&pairs, "name")
        .map_err(|got| NetKernelError::DecodeState {
            call,
            field: "name",
            got,
        })?
        .ok_or(NetKernelError::MissingStateKey { call, key: "name" })?;

    let name_type_atom = etf_map_get_atom_strict(&pairs, "name_type")
        .map_err(|got| NetKernelError::DecodeState {
            call,
            field: "name_type",
            got,
        })?
        .ok_or(NetKernelError::MissingStateKey {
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
                got: rizer_etf::describe_term(&Term::Atom(name_type_atom)),
            });
        }
    };

    let name_domain_atom = etf_map_get_atom_strict(&pairs, "name_domain")
        .map_err(|got| NetKernelError::DecodeState {
            call,
            field: "name_domain",
            got,
        })?
        .ok_or(NetKernelError::MissingStateKey {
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
                got: rizer_etf::describe_term(&Term::Atom(name_domain_atom)),
            });
        }
    };

    Ok(DistState {
        started: started_kind,
        name: Some(name),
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
    // Try bare integer first: SmallInteger, Integer, or BigInt -- all handled
    // by term_to_u64. OTP spec is pos_integer() so 0 is rejected.
    if let Some(n) = term_to_u64(&term) {
        if n > 0 {
            return Ok(NetTicktime::Seconds(n));
        }
        // n == 0: non-positive, fall through to UnexpectedReply.
        return Err(NetKernelError::UnexpectedReply {
            call,
            term: Box::new(term),
        });
    }

    match &term {
        Term::Atom(a) if a.as_str() == "ignored" => return Ok(NetTicktime::Ignored),
        Term::Tuple(fields) if fields.len() == 2 => {
            if let Term::Atom(tag) = &fields[0]
                && tag.as_str() == "ongoing_change_to"
            {
                // Use term_to_u64 to handle SmallInteger, Integer, or BigInt.
                let secs = term_to_u64(&fields[1]).filter(|&n| n > 0).ok_or_else(|| {
                    NetKernelError::UnexpectedReply {
                        call,
                        term: Box::new(term.clone()),
                    }
                })?;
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
