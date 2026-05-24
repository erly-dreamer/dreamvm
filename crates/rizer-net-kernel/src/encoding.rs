//! ETF encoding for `net_kernel` BIF RPC envelopes.
//!
//! One entry point per queried BIF:
//!
//! - [`encode_nodename_call`] -- `net_kernel:nodename/0`
//! - [`encode_get_state_call`] -- `net_kernel:get_state/0`
//! - [`encode_get_net_ticktime_call`] -- `net_kernel:get_net_ticktime/0`
//! - [`encode_allowed_call`] -- `net_kernel:allowed/0`
//!
//! All four BIFs take no arguments; each encoder produces an `RpcEnvelope`
//! with an empty argument list (`Term::Nil`).
//!
//! Reference: `lib/kernel/src/net_kernel.erl`.
//! - `nodename/0` lines 281-282 (calls `request(nodename)` -> `gen_server:call`)
//! - `get_state/0` lines 328-339 (spec lines 324-327)
//! - `get_net_ticktime/0` lines 465-466 (spec lines 462-464)
//! - `allowed/0` line 276 (spec lines 274-275; `handle_call(allowed)` lines 1222-1223)

use rizer_etf::Term;
use rizer_symbols::Atom;

pub use rizer_rpc::RpcEnvelope;

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode a `net_kernel:nodename/0` envelope.
///
/// Returns the peer's own node name (from the caller's perspective on this
/// `Rpc` connection) via `gen_server:call`. Internally reads
/// `State#state.node` on the remote peer. This is an undocumented internal
/// function (`-doc false`) but is stable and present across all supported
/// OTP versions. The reply is a bare atom.
///
/// Reference: `lib/kernel/src/net_kernel.erl::nodename/0` line 282;
/// `handle_call(nodename, ...)` lines 1242-1243.
pub fn encode_nodename_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("net_kernel"),
        function: known_atom("nodename"),
        args: Term::Nil,
        label: "net_kernel:nodename",
    }
}

/// Encode a `net_kernel:get_state/0` envelope.
///
/// Returns a map `#{started => ..., name => ..., name_type => ...,
/// name_domain => ...}`. Available since OTP 25.0.
///
/// Reference: `lib/kernel/src/net_kernel.erl::get_state/0` lines 328-339;
/// spec lines 324-327; handler lines 1322-1343.
pub fn encode_get_state_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("net_kernel"),
        function: known_atom("get_state"),
        args: Term::Nil,
        label: "net_kernel:get_state",
    }
}

/// Encode a `net_kernel:get_net_ticktime/0` envelope.
///
/// Returns one of: `pos_integer()` (seconds), `{ongoing_change_to,
/// pos_integer()}` (seconds), or `ignored`. The raw `handle_call(ticktime,
/// ...)` reply is in milliseconds; `get_net_ticktime/0` passes it through
/// `ticktime_res/1` (which applies `div 1000`) before returning, so the
/// wire reply is already in seconds.
///
/// Reference: `lib/kernel/src/net_kernel.erl::get_net_ticktime/0`
/// lines 465-466; spec lines 462-464; `ticktime_res/1` lines 680-682;
/// `handle_call(ticktime, ...)` lines 1256-1259.
pub fn encode_get_net_ticktime_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("net_kernel"),
        function: known_atom("get_net_ticktime"),
        args: Term::Nil,
        label: "net_kernel:get_net_ticktime",
    }
}

/// Encode a `net_kernel:allowed/0` envelope.
///
/// Returns the list of explicitly allowed nodes (or the atom `ignored` when
/// the gen_server is unavailable). The reply is either `{ok, [node()]}` or
/// the bare atom `ignored`.
///
/// Available since OTP 26.0 (exported). Documented with `since => OTP 28.0`.
/// The function is present and returns the same shape across OTP 26.0-29.0.
///
/// Reference: `lib/kernel/src/net_kernel.erl::allowed/0` line 276;
/// spec lines 274-275; `handle_call(allowed, ...)` lines 1222-1223.
pub fn encode_allowed_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("net_kernel"),
        function: known_atom("allowed"),
        args: Term::Nil,
        label: "net_kernel:allowed",
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Allocate an Atom from a statically-known UTF-8 string.
fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}
