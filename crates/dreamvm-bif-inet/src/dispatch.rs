//! BIF registry and runtime dispatch table for `dreamvm-bif-inet`.
//!
//! [`BIF_REGISTRY`] is a static array of all `gen_tcp:*` and `inet:*` BIFs
//! shipped at v0.4. [`BifTable`] is built once at VM startup by walking the
//! registry and indexing entries by MFA (`(module, function, arity)`).
//!
//! Pattern mirrors `dreamvm-bif-crypto::dispatch` exactly so the interpreter
//! can hold all registries without a shared trait dependency.

use std::collections::HashMap;

use dreamvm_error::Exception;
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::tcp::{
    bif_accept_1_inner, bif_accept_2_inner, bif_close_1_inner, bif_connect_3_inner,
    bif_controlling_process_2_inner, bif_getopts_2_inner, bif_listen_2_inner, bif_peername_1_inner,
    bif_port_1_inner, bif_recv_2_inner, bif_recv_3_inner, bif_send_2_inner, bif_setopts_2_inner,
    bif_sockname_1_inner,
};

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The v0.4 BIF function pointer type (matches `dreamvm-bif-erlang`'s shape).
pub type BifFn = fn(args: &[Term]) -> Result<Term, Exception>;

// ---------------------------------------------------------------------------
// Reduction costs
// ---------------------------------------------------------------------------

/// `gen_tcp:listen/2` -- bind syscall; moderate cost.
const LISTEN_COST: u32 = 20;

/// `gen_tcp:accept/1,2` -- blocks on OS accept; highest cost (will trap at v0.5).
const ACCEPT_COST: u32 = 50;

/// `gen_tcp:connect/3` -- OS connect syscall; moderate-high cost.
const CONNECT_COST: u32 = 30;

/// `gen_tcp:send/2` -- write syscall; moderate cost.
const SEND_COST: u32 = 15;

/// `gen_tcp:recv/2,3` -- read syscall; moderate-high cost (blocks at v0.4).
const RECV_COST: u32 = 20;

/// `gen_tcp:close/1` -- close syscall; low cost.
const CLOSE_COST: u32 = 5;

/// `gen_tcp:controlling_process/2` -- ownership re-target; low cost.
const CONTROLLING_PROCESS_COST: u32 = 5;

/// `inet:setopts/2` -- setsockopt syscall; low cost.
const SETOPTS_COST: u32 = 5;

/// `inet:getopts/2` -- getsockopt syscall; low cost.
const GETOPTS_COST: u32 = 5;

/// `inet:peername/1` -- getpeername syscall; low cost.
const PEERNAME_COST: u32 = 3;

/// `inet:sockname/1` -- getsockname syscall; low cost.
const SOCKNAME_COST: u32 = 3;

/// `inet:port/1` -- cached local port; minimal cost.
const PORT_COST: u32 = 2;

// ---------------------------------------------------------------------------
// Per-arity shims
// ---------------------------------------------------------------------------

fn shim_listen_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_listen_2_inner(args[0].clone(), args[1].clone())
}

fn shim_accept_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_accept_1_inner(args[0].clone())
}

fn shim_accept_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_accept_2_inner(args[0].clone(), args[1].clone())
}

fn shim_connect_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_connect_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_send_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_send_2_inner(args[0].clone(), args[1].clone())
}

fn shim_recv_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_recv_2_inner(args[0].clone(), args[1].clone())
}

fn shim_recv_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_recv_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_close_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_close_1_inner(args[0].clone())
}

fn shim_controlling_process_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_controlling_process_2_inner(args[0].clone(), args[1].clone())
}

fn shim_setopts_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_setopts_2_inner(args[0].clone(), args[1].clone())
}

fn shim_getopts_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_getopts_2_inner(args[0].clone(), args[1].clone())
}

fn shim_peername_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_peername_1_inner(args[0].clone())
}

fn shim_sockname_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_sockname_1_inner(args[0].clone())
}

fn shim_port_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_port_1_inner(args[0].clone())
}

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry (mirrors `dreamvm-bif-erlang::BifEntry`).
pub struct BifEntry {
    /// The Erlang module (`"gen_tcp"` or `"inet"`).
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// The BIF body function pointer (via per-arity shim).
    pub func: BifFn,
}

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// The v0.4 static BIF registry for `gen_tcp:*` and `inet:*`.
///
/// BIFs shipped at v0.4:
/// - `gen_tcp:listen/2`   -- bind + listen.
/// - `gen_tcp:accept/1`   -- accept (blocks; v0.4 synchronous stance).
/// - `gen_tcp:accept/2`   -- accept with timeout.
/// - `gen_tcp:connect/3`  -- outbound connect.
/// - `gen_tcp:send/2`     -- send bytes.
/// - `gen_tcp:recv/2`     -- receive bytes.
/// - `gen_tcp:recv/3`     -- receive bytes with timeout.
/// - `gen_tcp:close/1`    -- close socket or listener.
/// - `gen_tcp:controlling_process/2` -- record the new controlling pid on the
///   socket (active-message re-target half).
/// - `inet:setopts/2`     -- set socket options (accept-and-ignore at v0.4).
/// - `inet:getopts/2`     -- get socket options (placeholder values at v0.4).
/// - `inet:peername/1`    -- remote address.
/// - `inet:sockname/1`    -- local address.
/// - `inet:port/1`        -- local port number.
///
/// Deferred from v0.4:
/// - `gen_tcp:connect/4`  -- outbound connect with timeout. Engineering reason:
///   the timeout path requires the same async-timeout machinery as accept/2;
///   deferred to keep connect/3 simple at v0.4.
/// - `gen_udp:*`          -- UDP sockets. Not required for Phoenix HTTP/WS.
/// - `gen_sctp:*`         -- SCTP. Out of v0.4 domain.
/// - `:socket` API        -- lower-level NIF socket API; not required for
///   Cowboy/Bandit HTTP accept loops at v0.4.
/// - Full `inet:setopts` enforcement (actually applying `SO_NODELAY`, etc.) --
///   deferred to v0.5 when `SocketState` adds a sync `set_nodelay` accessor.
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "gen_tcp",
        function: "listen",
        arity: 2,
        cost: LISTEN_COST,
        func: shim_listen_2,
    },
    BifEntry {
        module: "gen_tcp",
        function: "accept",
        arity: 1,
        cost: ACCEPT_COST,
        func: shim_accept_1,
    },
    BifEntry {
        module: "gen_tcp",
        function: "accept",
        arity: 2,
        cost: ACCEPT_COST,
        func: shim_accept_2,
    },
    BifEntry {
        module: "gen_tcp",
        function: "connect",
        arity: 3,
        cost: CONNECT_COST,
        func: shim_connect_3,
    },
    BifEntry {
        module: "gen_tcp",
        function: "send",
        arity: 2,
        cost: SEND_COST,
        func: shim_send_2,
    },
    BifEntry {
        module: "gen_tcp",
        function: "recv",
        arity: 2,
        cost: RECV_COST,
        func: shim_recv_2,
    },
    BifEntry {
        module: "gen_tcp",
        function: "recv",
        arity: 3,
        cost: RECV_COST,
        func: shim_recv_3,
    },
    BifEntry {
        module: "gen_tcp",
        function: "close",
        arity: 1,
        cost: CLOSE_COST,
        func: shim_close_1,
    },
    BifEntry {
        module: "gen_tcp",
        function: "controlling_process",
        arity: 2,
        cost: CONTROLLING_PROCESS_COST,
        func: shim_controlling_process_2,
    },
    BifEntry {
        module: "inet",
        function: "setopts",
        arity: 2,
        cost: SETOPTS_COST,
        func: shim_setopts_2,
    },
    BifEntry {
        module: "inet",
        function: "getopts",
        arity: 2,
        cost: GETOPTS_COST,
        func: shim_getopts_2,
    },
    BifEntry {
        module: "inet",
        function: "peername",
        arity: 1,
        cost: PEERNAME_COST,
        func: shim_peername_1,
    },
    BifEntry {
        module: "inet",
        function: "sockname",
        arity: 1,
        cost: SOCKNAME_COST,
        func: shim_sockname_1,
    },
    BifEntry {
        module: "inet",
        function: "port",
        arity: 1,
        cost: PORT_COST,
        func: shim_port_1,
    },
];

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// The runtime BIF dispatch table for `gen_tcp:*` and `inet:*`.
///
/// Built once at VM startup from [`BIF_REGISTRY`]. Maps MFA triples to
/// [`BifRef`] handles.
pub struct BifTable {
    by_mfa: HashMap<(String, String, u32), BifRef>,
}

impl BifTable {
    /// Build the dispatch table from [`BIF_REGISTRY`].
    ///
    /// Panics in debug builds if the same MFA appears twice.
    pub fn new() -> Self {
        let mut by_mfa = HashMap::with_capacity(BIF_REGISTRY.len());
        for (idx, entry) in BIF_REGISTRY.iter().enumerate() {
            let key = (
                entry.module.to_string(),
                entry.function.to_string(),
                entry.arity,
            );
            let bif_ref = BifRef::new(idx as u32);
            let existing = by_mfa.insert(key, bif_ref);
            debug_assert!(
                existing.is_none(),
                "duplicate inet BIF registration for {}:{}/{} at index {idx}",
                entry.module,
                entry.function,
                entry.arity,
            );
        }
        Self { by_mfa }
    }

    /// Look up a BIF by MFA.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<BifRef> {
        let key = (module.to_string(), function.to_string(), arity);
        self.by_mfa.get(&key).copied()
    }

    /// Retrieve the `BifEntry` for a resolved [`BifRef`].
    pub fn entry(&self, bif: BifRef) -> Option<&'static BifEntry> {
        BIF_REGISTRY.get(bif.index() as usize)
    }

    /// Dispatch a BIF call by [`BifRef`].
    pub fn dispatch(&self, bif: BifRef, args: &[Term]) -> Result<Term, Exception> {
        let entry = BIF_REGISTRY.get(bif.index() as usize).unwrap_or_else(|| {
            panic!(
                "BifRef({}) out of range (inet registry len {})",
                bif.index(),
                BIF_REGISTRY.len()
            )
        });
        (entry.func)(args)
    }
}

impl Default for BifTable {
    fn default() -> Self {
        Self::new()
    }
}

impl BifResolver for BifTable {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.lookup(module.as_str(), function.as_str(), arity)
    }
}
