//! Decoding of `net_kernel` RPC replies.
//!
//! Entry points:
//! - [`parse_nodename_reply`]: decodes the `nodename/0` bare-atom reply.
//! - [`parse_get_state_reply`]: decodes the `get_state/0` map reply.
//! - [`parse_get_net_ticktime_reply`]: decodes the `get_net_ticktime/0`
//!   integer / tuple / atom reply.
//! - [`parse_allowed_reply`]: decodes the `allowed/0` `{ok, [node()]}` / `ignored` reply.
//! - [`parse_dflag_unicode_io_reply`]: decodes the `dflag_unicode_io/1`
//!   boolean reply.
//! - [`parse_set_net_ticktime_reply`]: decodes the `set_net_ticktime/1,2`
//!   atom / tuple reply.
//! - [`parse_allow_reply`]: decodes the `allow/1` `ok` / `error` / `ignored`
//!   reply.
//! - [`parse_setopts_reply`]: decodes the `setopts/2` `ok` /
//!   `{error, Reason}` / `ignored` reply.
//!
//! These have distinct wire shapes; no decoder aliasing. Only
//! `dflag_unicode_io/1` is a native (emulator-implemented) BIF; the rest
//! are ordinary Erlang functions in `net_kernel.erl` reached over RPC.

use crate::deps::erly_rpc::take_badrpc_reason;
use erly_etf::{Term, etf_map_get_atom_strict, term_to_u64};

use crate::net_kernel::error::NetKernelError;
use crate::net_kernel::types::{
    AllowOutcome, AllowedNodes, DistState, NameDomain, NameType, NetTicktime, NetTicktimeChange,
    NodenameOutcome, SetoptsOutcome, StartedKind,
};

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
/// sentinel to [`NodenameOutcome::Ignored`]; any other atom maps to
/// [`NodenameOutcome::Named`].
///
/// Returns `Err(NetKernelError::UnexpectedReply)` for any non-atom reply.
///
/// Reference: `lib/kernel/src/net_kernel.erl`:
/// - `handle_call(nodename, ...)` lines 1242-1243
/// - `request/1` lines 745-758
/// - `retry_request_maybe/1` lines 760-771
pub fn parse_nodename_reply(
    mut term: Term,
    call: &'static str,
) -> Result<NodenameOutcome, NetKernelError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(NetKernelError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    // `Term` is a Drop type (partial moves are rejected), so the atom is
    // cloned -- a 24-byte copy or an `Arc` refcount bump, never a text copy.
    match &term {
        Term::Atom(a) if a.as_str() == "ignored" => Ok(NodenameOutcome::Ignored),
        Term::Atom(a) => Ok(NodenameOutcome::Named(a.clone())),
        _ => Err(NetKernelError::UnexpectedReply {
            call,
            term: Box::new(term),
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
/// **Race path:** `get_state/0` has two code paths (`net_kernel.erl` lines
/// 328-339). The `undefined` branch (line 329) maps `ignored` to
/// `#{started => no}` before returning. The `_ ->` branch (line 337)
/// calls `request(get_state)`, which can receive the bare atom `ignored`
/// from `retry_request_maybe/1` if the gen_server crashes between the
/// `whereis` check and `gen_server:call` completing. This bare atom is
/// returned without the `ignored -> #{started => no}` mapping. The decoder
/// maps this bare `ignored` atom to the distribution-unavailable state
/// (`StartedKind::No`, all optional fields `None`), matching what OTP
/// itself does in the `undefined` branch.
///
/// Unknown atoms in `started`, `name_type`, or `name_domain` fields surface
/// as `NetKernelError::DecodeState` so future OTP versions that add new
/// variants do not produce a panic or silent truncation. A non-atom value
/// for the free-form `name` atom is a structural mismatch and surfaces as
/// `NetKernelError::UnexpectedReply` carrying the whole reply map.
///
/// The map is read directly from the caller-supplied `Term`, so repeated
/// known keys resolve to their first occurrence (via the shared
/// `etf_map_get_atom_strict` lookup). ETF decoding never produces duplicate
/// map keys, so stock OTP replies are unaffected; this only defines the
/// policy for a caller-built `Term::Map`.
///
/// Reference: `lib/kernel/src/net_kernel.erl::get_state/0` lines 328-339;
/// `handle_call(get_state, ...)` lines 1322-1343;
/// `request/1` lines 745-758; `retry_request_maybe/1` lines 760-771.
pub fn parse_get_state_reply(
    mut term: Term,
    call: &'static str,
) -> Result<DistState, NetKernelError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(NetKernelError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    // Race path: the gen_server can crash between whereis() returning a pid
    // and gen_server:call completing; request/1 then falls through to
    // retry_request_maybe/1, which returns the bare atom `ignored` for
    // static-name nodes. get_state/0's `_ -> request(get_state)` branch
    // (net_kernel.erl:337-338) does not apply the `ignored -> #{started => no}`
    // mapping that the `undefined` branch uses (lines 330-333). Map it here
    // to the same distribution-unavailable DistState so callers can
    // distinguish transient from wire corruption rather than seeing UnexpectedReply.
    if matches!(&term, Term::Atom(a) if a.as_str() == "ignored") {
        return Ok(DistState {
            started: StartedKind::No,
            name: None,
            name_type: None,
            name_domain: None,
        });
    }

    let pairs = match &mut term {
        Term::Map(pairs) => std::mem::take(pairs),
        _ => {
            return Err(NetKernelError::UnexpectedReply {
                call,
                term: Box::new(term),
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
                got: erly_etf::describe_term(&Term::Atom(started)),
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
    let name = match etf_map_get_atom_strict(&pairs, "name") {
        Ok(Some(name)) => name,
        Ok(None) => return Err(NetKernelError::MissingStateKey { call, key: "name" }),
        Err(_) => {
            // The map was taken out of `term` above, so the whole received
            // reply is reconstructed for the error payload (`UnexpectedReply`
            // documents its `term` field as the reply as received).
            return Err(NetKernelError::UnexpectedReply {
                call,
                term: Box::new(Term::Map(pairs)),
            });
        }
    };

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
                got: erly_etf::describe_term(&Term::Atom(name_type_atom)),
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
                got: erly_etf::describe_term(&Term::Atom(name_domain_atom)),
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
    mut term: Term,
    call: &'static str,
) -> Result<NetTicktime, NetKernelError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(NetKernelError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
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
                && let Some(secs) = term_to_u64(&fields[1]).filter(|&n| n > 0)
            {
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
// allowed
// ---------------------------------------------------------------------------

/// Parse the reply from `net_kernel:allowed/0`.
///
/// OTP's `allowed/0` calls `request(allowed)`, which calls
/// `gen_server:call(net_kernel, allowed, infinity)`. The handler returns
/// `{ok, Allowed}` where `Allowed` is `State#state.allowed` -- the
/// list of explicitly allowed node names (`net_kernel.erl` lines 1222-1223).
///
/// Wire shapes:
/// - `{ok, []}` -> [`AllowedNodes::Open`] (no restriction; any same-cookie
///   node may connect, per `net_kernel.erl` doc lines 270-271).
/// - `{ok, [node(), ...]}` -> [`AllowedNodes::Restricted`] (explicit allow-list).
/// - bare atom `ignored` -> [`AllowedNodes::Ignored`] (gen_server unavailable;
///   `retry_request_maybe/1` path, `net_kernel.erl` lines 760-771).
/// - any other shape -> `Err(NetKernelError::UnexpectedReply)`.
///
/// OTP spec: `-spec allowed() -> {ok, Nodes} | ignored when Nodes :: [node()].`
/// (`net_kernel.erl` lines 274-275).
///
/// Reference: `lib/kernel/src/net_kernel.erl`:
/// - `allowed/0` line 276
/// - spec lines 274-275
/// - `handle_call(allowed, ...)` lines 1222-1223
/// - `request/1` lines 745-758
/// - `retry_request_maybe/1` lines 760-771
pub fn parse_allowed_reply(
    mut term: Term,
    call: &'static str,
) -> Result<AllowedNodes, NetKernelError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(NetKernelError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    // Sentinel: gen_server unavailable on static-name node.
    if matches!(&term, Term::Atom(a) if a.as_str() == "ignored") {
        return Ok(AllowedNodes::Ignored);
    }

    // Expected: {ok, [node()]}
    let fields = match term {
        Term::Tuple(ref f) if f.len() == 2 => f,
        other => {
            return Err(NetKernelError::UnexpectedReply {
                call,
                term: Box::new(other),
            });
        }
    };

    match &fields[0] {
        Term::Atom(tag) if tag.as_str() == "ok" => {}
        _ => {
            return Err(NetKernelError::UnexpectedReply {
                call,
                term: Box::new(term),
            });
        }
    }

    // Decode the node list. OTP returns a proper list (`State#state.allowed`);
    // an improper tail would silently truncate the published allow-list, so
    // it is rejected rather than accepted.
    let nodes = match &fields[1] {
        Term::Nil => {
            // {ok, []} -- open: no restriction.
            return Ok(AllowedNodes::Open);
        }
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements,
        _ => {
            return Err(NetKernelError::UnexpectedReply {
                call,
                term: Box::new(term),
            });
        }
    };

    // Each element must be an atom (node name).
    let mut atoms = Vec::with_capacity(nodes.len());
    for elem in nodes {
        match elem {
            Term::Atom(a) => atoms.push(a.clone()),
            _ => {
                return Err(NetKernelError::UnexpectedReply {
                    call,
                    term: Box::new(term),
                });
            }
        }
    }

    Ok(AllowedNodes::Restricted(atoms))
}

// ---------------------------------------------------------------------------
// dflag_unicode_io
// ---------------------------------------------------------------------------

/// Parse the reply from `net_kernel:dflag_unicode_io/1`.
///
/// OTP's `dflag_unicode_io/1` is a C-implemented BIF
/// (`erts/emulator/beam/dist.c` lines 6669-6685) that returns the bare
/// atoms `true` or `false`: `true` when the pid's originating node is
/// the local node or the dist channel to it negotiated
/// `DFLAG_UNICODE_IO` (`0x1000`, `erts/emulator/beam/dist.h` line 42),
/// `false` otherwise.
///
/// Unlike the gen_server-backed queries in this codec, this BIF does
/// not route through `request/1` / `retry_request_maybe/1`, so the bare
/// atom `ignored` is not part of its documented reply shape. If a future
/// OTP build were to return `ignored`, the decoder surfaces it as
/// [`NetKernelError::UnexpectedReply`] rather than coercing it to a
/// boolean: a sentinel that the BIF does not produce today is a wire
/// shape mismatch, not a "no unicode io" answer (see the
/// "Coercing malformed input at a format boundary" pitfall in
/// `AGENTS.md`).
///
/// A non-pid argument raises `badarg` on the peer; over RPC that surfaces
/// as a `{badrpc, {'EXIT', badarg}}` envelope, which this decoder lifts
/// into [`NetKernelError::BadRpc`] via the standard `is_badrpc` first check.
///
/// Reference: `lib/kernel/src/net_kernel.erl::dflag_unicode_io/1` spec
/// line 233; C BIF in `erts/emulator/beam/dist.c` lines 6669-6685.
pub fn parse_dflag_unicode_io_reply(
    mut term: Term,
    call: &'static str,
) -> Result<bool, NetKernelError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(NetKernelError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "true" => Ok(true),
        Term::Atom(a) if a.as_str() == "false" => Ok(false),
        _ => Err(NetKernelError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

// ---------------------------------------------------------------------------
// set_net_ticktime
// ---------------------------------------------------------------------------

/// Parse the reply from `net_kernel:set_net_ticktime/1,2`.
///
/// OTP's `handle_call({new_ticktime, T, TP}, ...)` returns one of:
/// - `unchanged` -- requested value equals the current tick time
///   (`net_kernel.erl` lines 1261-1263).
/// - `change_initiated` -- a transition to the new tick time has begun
///   (`net_kernel.erl` lines 1264-1300).
/// - `{ongoing_change_to, NewNetTicktime}` -- a change is already in
///   progress; this request was ignored and the in-progress target
///   (in seconds) is returned (`net_kernel.erl` lines 1306-1311).
/// - `ignored` -- the `net_kernel` gen_server was unavailable; same
///   `retry_request_maybe/1` sentinel path as `nodename/0` and
///   `allowed/0` (`ticktime_res/1` passes any atom through unchanged,
///   `net_kernel.erl` line 682).
///
/// Any other shape, or a non-positive integer inside the
/// `ongoing_change_to` tuple, is `Err(NetKernelError::UnexpectedReply)`.
///
/// Reference: `lib/kernel/src/net_kernel.erl`:
/// - `set_net_ticktime/1,2` lines 434-445; spec lines 427-433, 438-443
/// - `handle_call({new_ticktime,...})` lines 1261-1312
/// - `ticktime_res/1` lines 680-682
/// - `request/1` lines 745-758; `retry_request_maybe/1` lines 760-771
pub fn parse_set_net_ticktime_reply(
    mut term: Term,
    call: &'static str,
) -> Result<NetTicktimeChange, NetKernelError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(NetKernelError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "unchanged" => return Ok(NetTicktimeChange::Unchanged),
        Term::Atom(a) if a.as_str() == "change_initiated" => {
            return Ok(NetTicktimeChange::ChangeInitiated);
        }
        Term::Atom(a) if a.as_str() == "ignored" => return Ok(NetTicktimeChange::Ignored),
        Term::Tuple(fields) if fields.len() == 2 => {
            if let Term::Atom(tag) = &fields[0]
                && tag.as_str() == "ongoing_change_to"
                && let Some(secs) = term_to_u64(&fields[1]).filter(|&n| n > 0)
            {
                return Ok(NetTicktimeChange::OngoingChangeTo(secs));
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
// allow
// ---------------------------------------------------------------------------

/// Parse the reply from `net_kernel:allow/1`.
///
/// OTP's `handle_call({allow, Nodes}, ...)` checks `all_atoms(Nodes)`:
/// - `ok` -- every element of `Nodes` was an atom; the allow-list was
///   extended (`net_kernel.erl` lines 1213-1217).
/// - `error` -- at least one element was not an atom; no change was made
///   (`net_kernel.erl` lines 1218-1219).
/// - `ignored` -- the `net_kernel` gen_server was unavailable; same
///   `retry_request_maybe/1` sentinel path as `nodename/0` and
///   `allowed/0`.
///
/// Any other shape is `Err(NetKernelError::UnexpectedReply)`.
///
/// Reference: `lib/kernel/src/net_kernel.erl`:
/// - `allow/1` line 266; spec lines 264-265
/// - `handle_call({allow, Nodes}, ...)` lines 1212-1220
/// - `request/1` lines 745-758; `retry_request_maybe/1` lines 760-771
pub fn parse_allow_reply(
    mut term: Term,
    call: &'static str,
) -> Result<AllowOutcome, NetKernelError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(NetKernelError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "ok" => Ok(AllowOutcome::Allowed),
        Term::Atom(a) if a.as_str() == "error" => Ok(AllowOutcome::Rejected),
        Term::Atom(a) if a.as_str() == "ignored" => Ok(AllowOutcome::Ignored),
        _ => Err(NetKernelError::UnexpectedReply {
            call,
            term: Box::new(term),
        }),
    }
}

// ---------------------------------------------------------------------------
// setopts
// ---------------------------------------------------------------------------

/// Parse the reply from `net_kernel:setopts/2`.
///
/// OTP documents the return as `ok | {error, Reason} | ignored`
/// (`net_kernel.erl` spec lines 3001-3004):
/// - `ok` -- the options were applied ([`SetoptsOutcome::Ok`]). For the
///   `new` target, `setopts_new/3` and `handle_async_response/4` aggregate
///   the per-owner replies and reply `ok` when the last one lands
///   (`net_kernel.erl` lines 3009-3084, 2953-2980); for a connected node it
///   is the pass-through of `inet:setopts/2`'s `ok`.
/// - `{error, Reason}` -- [`SetoptsOutcome::Error`] carrying the `Reason`
///   atom. `Reason` is an `inet:posix()` atom, `noconnection` (`Node` was
///   not connected -- `opts_node/5` lines 3113-3128), or `enotsup`
///   (`setopts_on_listen/2` lines 3021-3030). A non-atom `Reason` is a
///   structural mismatch and surfaces as `UnexpectedReply` -- we do not
///   coerce it.
/// - `ignored` atom -- [`SetoptsOutcome::Ignored`]; the local node is not
///   alive, `request/1` fell through to `retry_request_maybe/1`
///   (`net_kernel.erl` lines 745-771).
///
/// Any other shape is `Err(NetKernelError::UnexpectedReply)`.
///
/// Reference: `lib/kernel/src/net_kernel.erl`:
/// - `setopts/2` lines 3001-3007; spec lines 3001-3004
/// - `handle_call({setopts, new, Opts}, ...)` lines 1312-1313
/// - `handle_call({setopts, Node, Opts}, ...)` lines 1315-1316
/// - `setopts_new/3` lines 3009-3019; `setopts_new_1/3` lines 3031-3084
/// - `opts_node/5` lines 3113-3128; `setopts_on_listen/2` lines 3021-3030
/// - `request/1` lines 745-758; `retry_request_maybe/1` lines 760-771
pub fn parse_setopts_reply(
    mut term: Term,
    call: &'static str,
) -> Result<SetoptsOutcome, NetKernelError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(NetKernelError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "ok" => return Ok(SetoptsOutcome::Ok),
        Term::Atom(a) if a.as_str() == "ignored" => return Ok(SetoptsOutcome::Ignored),
        Term::Tuple(fields) if fields.len() == 2 => {
            if let Term::Atom(tag) = &fields[0]
                && tag.as_str() == "error"
                && let Term::Atom(reason) = &fields[1]
            {
                return Ok(SetoptsOutcome::Error(reason.clone()));
            }
        }
        _ => {}
    }
    Err(NetKernelError::UnexpectedReply {
        call,
        term: Box::new(term),
    })
}
