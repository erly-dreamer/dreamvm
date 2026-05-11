//! ETF encoding for `net_kernel` BIF RPC envelopes.
//!
//! One entry point per queried BIF:
//!
//! - [`encode_nodename_call`] -- `net_kernel:nodename/0`
//! - [`encode_get_state_call`] -- `net_kernel:get_state/0`
//! - [`encode_get_net_ticktime_call`] -- `net_kernel:get_net_ticktime/0`
//!
//! All three BIFs take no arguments; each encoder produces an `RpcEnvelope`
//! with an empty argument list (`Term::Nil`).
//!
//! Reference: `lib/kernel/src/net_kernel.erl`.
//! - `nodename/0` lines 281-282 (calls `request(nodename)` -> `gen_server:call`)
//! - `get_state/0` lines 328-339 (spec lines 324-327)
//! - `get_net_ticktime/0` lines 465-466 (spec lines 462-464)

use rizer_etf::Term;
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// RpcEnvelope
// ---------------------------------------------------------------------------

/// Per-call envelope ready to feed to `rizer_rpc::Rpc::call`.
#[derive(Debug, Clone)]
pub struct RpcEnvelope {
    /// Module name (`net_kernel`).
    pub module: Atom,
    /// Function name.
    pub function: Atom,
    /// Call arguments as a proper Erlang list (or `Term::Nil` for no args).
    pub args: Term,
    /// A short label used in error messages.
    pub label: &'static str,
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Encode a `net_kernel:nodename/0` envelope.
///
/// Returns the local node atom (`State#state.node`) via `gen_server:call`.
/// This is an undocumented internal function (`-doc false`) but is stable
/// and present across all supported OTP versions. The reply is a bare atom.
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
/// pos_integer()}` (seconds), or `ignored`. The conversion from internal
/// milliseconds to seconds is performed by `ticktime_res/1` on the remote
/// node inside `get_net_ticktime/0` itself.
///
/// Reference: `lib/kernel/src/net_kernel.erl::get_net_ticktime/0`
/// lines 465-466; spec lines 462-464; `ticktime_res/1` lines 680-682.
pub fn encode_get_net_ticktime_call() -> RpcEnvelope {
    RpcEnvelope {
        module: known_atom("net_kernel"),
        function: known_atom("get_net_ticktime"),
        args: Term::Nil,
        label: "net_kernel:get_net_ticktime",
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Intern a statically-known UTF-8 atom.
fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}
