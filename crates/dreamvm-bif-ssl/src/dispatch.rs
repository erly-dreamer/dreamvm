//! BIF registry and runtime dispatch table for `dreamvm-bif-ssl`.
//!
//! [`BIF_REGISTRY`] is a static array of all `ssl:*` BIFs shipped at v0.4.
//! [`BifTable`] is built once at VM startup by walking the registry and
//! indexing entries by MFA (`(module, function, arity)`).
//!
//! Pattern mirrors `dreamvm-bif-inet::dispatch` exactly so the interpreter
//! can hold all registries without a shared trait dependency.

use std::collections::HashMap;

use dreamvm_error::Exception;
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::tls::{
    bif_accept_1_inner, bif_accept_2_inner, bif_close_1_inner, bif_controlling_process_2_inner,
    bif_getopts_2_inner, bif_getstat_1_inner, bif_getstat_2_inner, bif_handshake_1_inner,
    bif_handshake_2_inner, bif_listen_2_inner, bif_negotiated_protocol_1_inner,
    bif_peercert_1_inner, bif_peername_1_inner, bif_recv_2_inner, bif_recv_3_inner,
    bif_send_2_inner, bif_setopts_2_inner, bif_sockname_1_inner, bif_transport_accept_1_inner,
};

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The v0.4 BIF function pointer type (matches `dreamvm-bif-inet`'s shape).
pub type BifFn = fn(args: &[Term]) -> Result<Term, Exception>;

// ---------------------------------------------------------------------------
// Reduction costs
// ---------------------------------------------------------------------------

/// `ssl:listen/2` -- bind + load cert/key; moderate-high cost (file I/O).
const LISTEN_COST: u32 = 50;

/// `ssl:transport_accept/1` -- blocks on TCP accept + TLS handshake; high cost.
const TRANSPORT_ACCEPT_COST: u32 = 100;

/// `ssl:handshake/1,2` -- no-op passthrough at v0.4; minimal cost.
const HANDSHAKE_COST: u32 = 5;

/// `ssl:accept/1,2` -- delegates to transport_accept; same cost.
const ACCEPT_COST: u32 = 100;

/// `ssl:send/2` -- TLS write; moderate cost.
const SEND_COST: u32 = 20;

/// `ssl:recv/2,3` -- TLS read; moderate-high cost.
const RECV_COST: u32 = 25;

/// `ssl:close/1` -- TLS close_notify + drop; moderate cost.
const CLOSE_COST: u32 = 10;

/// `ssl:peercert/1` -- memory read; minimal cost.
const PEERCERT_COST: u32 = 3;

/// `ssl:controlling_process/2` -- ownership re-target; minimal cost.
const CONTROLLING_PROCESS_COST: u32 = 3;

/// `ssl:setopts/2` -- accept-and-ignore at v0.4; low cost.
const SETOPTS_COST: u32 = 5;

/// `ssl:getopts/2` -- placeholder values at v0.4; low cost.
const GETOPTS_COST: u32 = 5;

/// `ssl:sockname/1` -- memory read off the resource state; minimal cost.
const SOCKNAME_COST: u32 = 3;

/// `ssl:peername/1` -- memory read off the resource state; minimal cost.
const PEERNAME_COST: u32 = 3;

/// `ssl:negotiated_protocol/1` -- memory read off the resource state.
const NEGOTIATED_PROTOCOL_COST: u32 = 3;

/// `ssl:getstat/{1,2}` -- builds a stub stats list; pure term construction.
const GETSTAT_COST: u32 = 3;

// ---------------------------------------------------------------------------
// Per-arity shims
// ---------------------------------------------------------------------------

fn shim_listen_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_listen_2_inner(args[0].clone(), args[1].clone())
}

fn shim_transport_accept_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_transport_accept_1_inner(args[0].clone())
}

fn shim_handshake_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_handshake_1_inner(args[0].clone())
}

fn shim_handshake_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_handshake_2_inner(args[0].clone(), args[1].clone())
}

fn shim_accept_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_accept_1_inner(args[0].clone())
}

fn shim_accept_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_accept_2_inner(args[0].clone(), args[1].clone())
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

fn shim_peercert_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_peercert_1_inner(args[0].clone())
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

fn shim_sockname_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_sockname_1_inner(args[0].clone())
}

fn shim_peername_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_peername_1_inner(args[0].clone())
}

fn shim_negotiated_protocol_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_negotiated_protocol_1_inner(args[0].clone())
}

fn shim_getstat_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_getstat_1_inner(args[0].clone())
}

fn shim_getstat_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_getstat_2_inner(args[0].clone(), args[1].clone())
}

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry (mirrors `dreamvm-bif-inet::BifEntry`).
pub struct BifEntry {
    /// The Erlang module (`"ssl"`).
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

/// The v0.4 static BIF registry for `ssl:*`.
///
/// BIFs shipped at v0.4:
/// - `ssl:listen/2`               -- bind + load TLS cert/key.
/// - `ssl:transport_accept/1`     -- TCP accept + TLS handshake.
/// - `ssl:handshake/1`            -- no-op passthrough (handshake done in accept).
/// - `ssl:handshake/2`            -- as above, with timeout (validated, ignored).
/// - `ssl:accept/1`               -- OTP compatibility alias for transport_accept/1.
/// - `ssl:accept/2`               -- as above, with timeout.
/// - `ssl:send/2`                 -- send bytes over TLS.
/// - `ssl:recv/2`                 -- receive bytes from TLS.
/// - `ssl:recv/3`                 -- receive bytes from TLS with timeout.
/// - `ssl:close/1`                -- TLS close_notify + drop.
/// - `ssl:peercert/1`             -- DER-encoded peer certificate.
/// - `ssl:controlling_process/2`  -- records the new controlling pid on the
///   socket (active-message re-target half; the mailbox flush + delivery loop
///   land with the scheduler/process-model integration).
/// - `ssl:setopts/2`              -- accept-and-ignore socket options.
/// - `ssl:getopts/2`              -- placeholder option values.
///
/// Deferred from v0.4:
/// - `ssl:connect/3,4`            -- client-side TLS handshake. Engineering
///   reason: Phoenix HTTPS at v0.4 only requires server-side TLS; client-side
///   connect deferred to v0.5 when Phoenix reverse-proxy upstream connections
///   need it. The rustls `ClientConfig` plumbing is not wired.
/// - Full `ssl:setopts/2` enforcement -- actual kernel socket options deferred
///   to v0.5 per the same reasoning as `dreamvm-bif-inet`.
/// - `ssl:controlling_process/2` mailbox flush + active-message delivery loop
///   -- the owner-pid re-target is done here; flushing already-queued
///   `{ssl, Socket, _}` messages and delivering active messages to the owner
///   require the scheduler/process-model integration above this crate's layer.
/// - Mutual TLS (client certificate verification) -- server-side mTLS not
///   required for Phoenix's standard deployment; deferred to v0.5.
/// - TLS session resumption -- correctness-irrelevant at v0.4 single-tenant.
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "ssl",
        function: "listen",
        arity: 2,
        cost: LISTEN_COST,
        func: shim_listen_2,
    },
    BifEntry {
        module: "ssl",
        function: "transport_accept",
        arity: 1,
        cost: TRANSPORT_ACCEPT_COST,
        func: shim_transport_accept_1,
    },
    BifEntry {
        module: "ssl",
        function: "handshake",
        arity: 1,
        cost: HANDSHAKE_COST,
        func: shim_handshake_1,
    },
    BifEntry {
        module: "ssl",
        function: "handshake",
        arity: 2,
        cost: HANDSHAKE_COST,
        func: shim_handshake_2,
    },
    BifEntry {
        module: "ssl",
        function: "accept",
        arity: 1,
        cost: ACCEPT_COST,
        func: shim_accept_1,
    },
    BifEntry {
        module: "ssl",
        function: "accept",
        arity: 2,
        cost: ACCEPT_COST,
        func: shim_accept_2,
    },
    BifEntry {
        module: "ssl",
        function: "send",
        arity: 2,
        cost: SEND_COST,
        func: shim_send_2,
    },
    BifEntry {
        module: "ssl",
        function: "recv",
        arity: 2,
        cost: RECV_COST,
        func: shim_recv_2,
    },
    BifEntry {
        module: "ssl",
        function: "recv",
        arity: 3,
        cost: RECV_COST,
        func: shim_recv_3,
    },
    BifEntry {
        module: "ssl",
        function: "close",
        arity: 1,
        cost: CLOSE_COST,
        func: shim_close_1,
    },
    BifEntry {
        module: "ssl",
        function: "peercert",
        arity: 1,
        cost: PEERCERT_COST,
        func: shim_peercert_1,
    },
    BifEntry {
        module: "ssl",
        function: "controlling_process",
        arity: 2,
        cost: CONTROLLING_PROCESS_COST,
        func: shim_controlling_process_2,
    },
    BifEntry {
        module: "ssl",
        function: "setopts",
        arity: 2,
        cost: SETOPTS_COST,
        func: shim_setopts_2,
    },
    BifEntry {
        module: "ssl",
        function: "getopts",
        arity: 2,
        cost: GETOPTS_COST,
        func: shim_getopts_2,
    },
    // ssl:sockname/1 -- local address + port of a TLS listener or socket.
    // Phase 6.2: Bandit / ThousandIsland calls this to discover the bound
    // port after `ssl:listen/2` returns; OTP's clause-based dispatch on
    // `#sslsocket{}` records can never match DREAM's Resource-backed
    // listen result, so we shim it natively. See `tls::bif_sockname_1_inner`.
    BifEntry {
        module: "ssl",
        function: "sockname",
        arity: 1,
        cost: SOCKNAME_COST,
        func: shim_sockname_1,
    },
    // ssl:peername/1 -- peer address + port of a connected TLS socket.
    // Phase 6.3: Bandit's `DelegatingHandler:init/1` calls this immediately
    // after acquiring the accepted socket; OTP's clause-based dispatch on
    // `#sslsocket{}` records can never match DREAM's Resource-backed
    // socket, so we shim it natively. See `tls::bif_peername_1_inner`.
    BifEntry {
        module: "ssl",
        function: "peername",
        arity: 1,
        cost: PEERNAME_COST,
        func: shim_peername_1,
    },
    // ssl:negotiated_protocol/1 -- the ALPN-negotiated application protocol.
    // Phase 6.3: Bandit's `InitialHandler.handle_connection/2` calls this to
    // choose between HTTP/1.1 and HTTP/2; OTP routes through ssl_gen_statem,
    // which DREAM's Resource-backed socket has no equivalent of. See
    // `tls::bif_negotiated_protocol_1_inner`.
    BifEntry {
        module: "ssl",
        function: "negotiated_protocol",
        arity: 1,
        cost: NEGOTIATED_PROTOCOL_COST,
        func: shim_negotiated_protocol_1,
    },
    // ssl:getstat/{1,2} -- stub stats. Bandit / ThousandIsland call this
    // during socket close for telemetry. OTP dispatches on the
    // `#sslsocket{}` record shape, which DREAM's Resource-backed socket
    // can never match -- the resulting function_clause kills the Bandit
    // handler mid-close and aborts in-flight WS frames. See
    // `tls::bif_getstat_1_inner` for the full rationale.
    BifEntry {
        module: "ssl",
        function: "getstat",
        arity: 1,
        cost: GETSTAT_COST,
        func: shim_getstat_1,
    },
    BifEntry {
        module: "ssl",
        function: "getstat",
        arity: 2,
        cost: GETSTAT_COST,
        func: shim_getstat_2,
    },
];

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// The runtime BIF dispatch table for `ssl:*`.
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
                "duplicate ssl BIF registration for {}:{}/{} at index {idx}",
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
                "BifRef({}) out of range (ssl registry len {})",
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
