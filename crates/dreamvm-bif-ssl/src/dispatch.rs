//! BIF registry and runtime dispatch table for `dreamvm-bif-ssl`.
//!
//! [`BIF_REGISTRY`] is a static array of all synchronous `ssl:*` BIFs.
//! [`BifTable`] is built once at VM startup by walking the registry and
//! indexing entries by MFA (`(module, function, arity)`).
//!
//! [`SslHoBifTable`] is the higher-order dispatch table for `ssl:*` BIFs
//! that take an Erlang fun argument (`ssl:filter_cipher_suites/2`). These
//! are generic over `P: BifProcess` and cannot be stored as plain `fn`
//! pointers. The pattern mirrors `dreamvm_bif_lists::HoBifTable`.
//!
//! Pattern mirrors `dreamvm-bif-inet::dispatch` exactly so the interpreter
//! can hold all registries without a shared trait dependency.

use std::collections::HashMap;

use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::tls::{
    bif_accept_1_shim, bif_accept_2_shim, bif_append_cipher_suites_2_shim,
    bif_cipher_suites_2_shim, bif_cipher_suites_3_shim, bif_clear_pem_cache_0_shim,
    bif_close_1_shim, bif_close_2_shim, bif_connect_3_shim, bif_connect_4_shim,
    bif_connection_information_1_shim, bif_connection_information_2_shim,
    bif_controlling_process_2_shim, bif_eccs_0_shim, bif_eccs_1_shim,
    bif_export_key_materials_4_shim, bif_format_error_1_shim, bif_getopts_2_shim,
    bif_getstat_1_shim, bif_getstat_2_shim, bif_groups_0_shim, bif_groups_1_shim,
    bif_handshake_1_shim, bif_handshake_2_shim, bif_handshake_3_shim, bif_handshake_cancel_1_shim,
    bif_handshake_continue_2_shim, bif_handshake_continue_3_shim, bif_listen_2_shim,
    bif_negotiated_protocol_1_shim, bif_peercert_1_shim, bif_peername_1_shim,
    bif_prepend_cipher_suites_2_shim, bif_prf_5_shim, bif_recv_2_shim, bif_recv_3_shim,
    bif_renegotiate_1_shim, bif_send_2_shim, bif_setopts_2_shim, bif_shutdown_2_shim,
    bif_signature_algs_2_shim, bif_sockname_1_shim, bif_str_to_suite_1_shim,
    bif_suite_to_openssl_str_1_shim, bif_suite_to_str_1_shim, bif_tls_version_1_shim,
    bif_transport_accept_1_shim, bif_update_keys_2_shim, bif_versions_0_shim,
    ssl_filter_cipher_suites_2_ho,
};

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The v0.4 BIF function pointer type (matches `dreamvm-bif-inet`'s shape).
pub use dreamvm_error::BifFn;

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

/// `ssl:connect/3,4` -- TCP connect + TLS handshake; high cost (async trap).
const CONNECT_COST: u32 = 100;

/// `ssl:connection_information/{1,2}` -- memory read from session info.
const CONNECTION_INFORMATION_COST: u32 = 3;

/// `ssl:cipher_suites/{2,3}` -- build list from static cipher suite table.
const CIPHER_SUITES_COST: u32 = 10;

/// `ssl:suite_to_str/1`, `suite_to_openssl_str/1`, `str_to_suite/1` --
/// pure suite-name codecs; a small table lookup + term build.
const SUITE_STR_COST: u32 = 5;

/// `ssl:prepend_cipher_suites/2`, `append_cipher_suites/2` -- list ops over
/// the suite list (subtraction + concat).
const CIPHER_LIST_OP_COST: u32 = 10;

/// `ssl:versions/0`, `groups/0,1`, `eccs/0,1`, `signature_algs/2`,
/// `tls_version/1`, `clear_pem_cache/0`, `format_error/1` -- static / pure
/// capability and formatting BIFs; small table lookup + term build.
const INTROSPECT_COST: u32 = 3;

/// `ssl:renegotiate/1`, `update_keys/2`, `export_key_materials/4`, `prf/5`,
/// `handshake_continue/2,3`, `handshake_cancel/1` -- post-handshake control
/// ops; a socket-table classify + term build (no network round-trip, since
/// the live rustls connection is unreachable post-split; see `tls.rs`).
const POST_HANDSHAKE_CTRL_COST: u32 = 5;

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
        func: bif_listen_2_shim,
    },
    BifEntry {
        module: "ssl",
        function: "transport_accept",
        arity: 1,
        cost: TRANSPORT_ACCEPT_COST,
        func: bif_transport_accept_1_shim,
    },
    BifEntry {
        module: "ssl",
        function: "handshake",
        arity: 1,
        cost: HANDSHAKE_COST,
        func: bif_handshake_1_shim,
    },
    BifEntry {
        module: "ssl",
        function: "handshake",
        arity: 2,
        cost: HANDSHAKE_COST,
        func: bif_handshake_2_shim,
    },
    BifEntry {
        module: "ssl",
        function: "handshake",
        arity: 3,
        cost: HANDSHAKE_COST,
        func: bif_handshake_3_shim,
    },
    BifEntry {
        module: "ssl",
        function: "accept",
        arity: 1,
        cost: ACCEPT_COST,
        func: bif_accept_1_shim,
    },
    BifEntry {
        module: "ssl",
        function: "accept",
        arity: 2,
        cost: ACCEPT_COST,
        func: bif_accept_2_shim,
    },
    BifEntry {
        module: "ssl",
        function: "send",
        arity: 2,
        cost: SEND_COST,
        func: bif_send_2_shim,
    },
    BifEntry {
        module: "ssl",
        function: "recv",
        arity: 2,
        cost: RECV_COST,
        func: bif_recv_2_shim,
    },
    BifEntry {
        module: "ssl",
        function: "recv",
        arity: 3,
        cost: RECV_COST,
        func: bif_recv_3_shim,
    },
    BifEntry {
        module: "ssl",
        function: "close",
        arity: 1,
        cost: CLOSE_COST,
        func: bif_close_1_shim,
    },
    // ssl:close/2 -- OTP 29 arity-2 close with timeout or downgrade arg.
    // Timeout form (infinity | non-neg integer): close immediately, return ok.
    // Downgrade form ({Pid, Timeout}): return {error, notsup} (no gen_statem).
    // OTP: lib/ssl/src/ssl.erl:close/2.
    BifEntry {
        module: "ssl",
        function: "close",
        arity: 2,
        cost: CLOSE_COST,
        func: bif_close_2_shim,
    },
    BifEntry {
        module: "ssl",
        function: "shutdown",
        arity: 2,
        cost: CLOSE_COST,
        func: bif_shutdown_2_shim,
    },
    BifEntry {
        module: "ssl",
        function: "peercert",
        arity: 1,
        cost: PEERCERT_COST,
        func: bif_peercert_1_shim,
    },
    BifEntry {
        module: "ssl",
        function: "controlling_process",
        arity: 2,
        cost: CONTROLLING_PROCESS_COST,
        func: bif_controlling_process_2_shim,
    },
    BifEntry {
        module: "ssl",
        function: "setopts",
        arity: 2,
        cost: SETOPTS_COST,
        func: bif_setopts_2_shim,
    },
    BifEntry {
        module: "ssl",
        function: "getopts",
        arity: 2,
        cost: GETOPTS_COST,
        func: bif_getopts_2_shim,
    },
    // ssl:sockname/1 -- local address + port of a TLS listener or socket.
    // Phase 6.2: Bandit / ThousandIsland calls this to discover the bound
    // port after `ssl:listen/2` returns; OTP's clause-based dispatch on
    // `#sslsocket{}` records can never match DREAM's Resource-backed
    // listen result, so we shim it natively. See `tls::bif_sockname_1`.
    BifEntry {
        module: "ssl",
        function: "sockname",
        arity: 1,
        cost: SOCKNAME_COST,
        func: bif_sockname_1_shim,
    },
    // ssl:peername/1 -- peer address + port of a connected TLS socket.
    // Phase 6.3: Bandit's `DelegatingHandler:init/1` calls this immediately
    // after acquiring the accepted socket; OTP's clause-based dispatch on
    // `#sslsocket{}` records can never match DREAM's Resource-backed
    // socket, so we shim it natively. See `tls::bif_peername_1`.
    BifEntry {
        module: "ssl",
        function: "peername",
        arity: 1,
        cost: PEERNAME_COST,
        func: bif_peername_1_shim,
    },
    // ssl:negotiated_protocol/1 -- the ALPN-negotiated application protocol.
    // Phase 6.3: Bandit's `InitialHandler.handle_connection/2` calls this to
    // choose between HTTP/1.1 and HTTP/2; OTP routes through ssl_gen_statem,
    // which DREAM's Resource-backed socket has no equivalent of. See
    // `tls::bif_negotiated_protocol_1`.
    BifEntry {
        module: "ssl",
        function: "negotiated_protocol",
        arity: 1,
        cost: NEGOTIATED_PROTOCOL_COST,
        func: bif_negotiated_protocol_1_shim,
    },
    // ssl:getstat/{1,2} -- stub stats. Bandit / ThousandIsland call this
    // during connection lifecycle; OTP returns inet statistics, DREAM
    // returns a synthesized minimal list.
    BifEntry {
        module: "ssl",
        function: "getstat",
        arity: 1,
        cost: GETSTAT_COST,
        func: bif_getstat_1_shim,
    },
    BifEntry {
        module: "ssl",
        function: "getstat",
        arity: 2,
        cost: GETSTAT_COST,
        func: bif_getstat_2_shim,
    },
    // ssl:connect/3,4 -- client-side TLS outbound connection.
    BifEntry {
        module: "ssl",
        function: "connect",
        arity: 3,
        cost: CONNECT_COST,
        func: bif_connect_3_shim,
    },
    BifEntry {
        module: "ssl",
        function: "connect",
        arity: 4,
        cost: CONNECT_COST,
        func: bif_connect_4_shim,
    },
    // ssl:connection_information/{1,2} -- negotiated TLS session metadata.
    BifEntry {
        module: "ssl",
        function: "connection_information",
        arity: 1,
        cost: CONNECTION_INFORMATION_COST,
        func: bif_connection_information_1_shim,
    },
    BifEntry {
        module: "ssl",
        function: "connection_information",
        arity: 2,
        cost: CONNECTION_INFORMATION_COST,
        func: bif_connection_information_2_shim,
    },
    // ssl:cipher_suites/{2,3} -- rustls-backed cipher suite list.
    BifEntry {
        module: "ssl",
        function: "cipher_suites",
        arity: 2,
        cost: CIPHER_SUITES_COST,
        func: bif_cipher_suites_2_shim,
    },
    BifEntry {
        module: "ssl",
        function: "cipher_suites",
        arity: 3,
        cost: CIPHER_SUITES_COST,
        func: bif_cipher_suites_3_shim,
    },
    // ssl:suite_to_str/1, suite_to_openssl_str/1, str_to_suite/1 -- pure
    // suite-name codecs over the AEAD cipher-suite namespace.
    BifEntry {
        module: "ssl",
        function: "suite_to_str",
        arity: 1,
        cost: SUITE_STR_COST,
        func: bif_suite_to_str_1_shim,
    },
    BifEntry {
        module: "ssl",
        function: "suite_to_openssl_str",
        arity: 1,
        cost: SUITE_STR_COST,
        func: bif_suite_to_openssl_str_1_shim,
    },
    BifEntry {
        module: "ssl",
        function: "str_to_suite",
        arity: 1,
        cost: SUITE_STR_COST,
        func: bif_str_to_suite_1_shim,
    },
    // ssl:prepend_cipher_suites/2, append_cipher_suites/2 -- map-list reorder.
    BifEntry {
        module: "ssl",
        function: "prepend_cipher_suites",
        arity: 2,
        cost: CIPHER_LIST_OP_COST,
        func: bif_prepend_cipher_suites_2_shim,
    },
    BifEntry {
        module: "ssl",
        function: "append_cipher_suites",
        arity: 2,
        cost: CIPHER_LIST_OP_COST,
        func: bif_append_cipher_suites_2_shim,
    },
    // ssl:versions/0, groups/0,1, eccs/0,1 -- capability introspection.
    BifEntry {
        module: "ssl",
        function: "versions",
        arity: 0,
        cost: INTROSPECT_COST,
        func: bif_versions_0_shim,
    },
    BifEntry {
        module: "ssl",
        function: "groups",
        arity: 0,
        cost: INTROSPECT_COST,
        func: bif_groups_0_shim,
    },
    BifEntry {
        module: "ssl",
        function: "groups",
        arity: 1,
        cost: INTROSPECT_COST,
        func: bif_groups_1_shim,
    },
    BifEntry {
        module: "ssl",
        function: "eccs",
        arity: 0,
        cost: INTROSPECT_COST,
        func: bif_eccs_0_shim,
    },
    BifEntry {
        module: "ssl",
        function: "eccs",
        arity: 1,
        cost: INTROSPECT_COST,
        func: bif_eccs_1_shim,
    },
    // ssl:signature_algs/2 -- honest rustls-backed sign_scheme() subset.
    BifEntry {
        module: "ssl",
        function: "signature_algs",
        arity: 2,
        cost: INTROSPECT_COST,
        func: bif_signature_algs_2_shim,
    },
    // ssl:tls_version/1 -- internal {Major,Minor} version-record helper.
    BifEntry {
        module: "ssl",
        function: "tls_version",
        arity: 1,
        cost: INTROSPECT_COST,
        func: bif_tls_version_1_shim,
    },
    // ssl:clear_pem_cache/0 -- DREAM has no PEM cache; ok (honest no-op).
    BifEntry {
        module: "ssl",
        function: "clear_pem_cache",
        arity: 0,
        cost: INTROSPECT_COST,
        func: bif_clear_pem_cache_0_shim,
    },
    // ssl:format_error/1 -- printable error string (do_format_error/1 parity).
    BifEntry {
        module: "ssl",
        function: "format_error",
        arity: 1,
        cost: INTROSPECT_COST,
        func: bif_format_error_1_shim,
    },
    // Post-handshake control ops. The live rustls Connection is unreachable
    // after tokio::io::split, so these return OTP's honest error for the case
    // OTP itself declines (TLS-1.3 renegotiate -> notsup, etc.); see tls.rs.
    BifEntry {
        module: "ssl",
        function: "renegotiate",
        arity: 1,
        cost: POST_HANDSHAKE_CTRL_COST,
        func: bif_renegotiate_1_shim,
    },
    BifEntry {
        module: "ssl",
        function: "update_keys",
        arity: 2,
        cost: POST_HANDSHAKE_CTRL_COST,
        func: bif_update_keys_2_shim,
    },
    BifEntry {
        module: "ssl",
        function: "export_key_materials",
        arity: 4,
        cost: POST_HANDSHAKE_CTRL_COST,
        func: bif_export_key_materials_4_shim,
    },
    BifEntry {
        module: "ssl",
        function: "prf",
        arity: 5,
        cost: POST_HANDSHAKE_CTRL_COST,
        func: bif_prf_5_shim,
    },
    BifEntry {
        module: "ssl",
        function: "handshake_continue",
        arity: 2,
        cost: POST_HANDSHAKE_CTRL_COST,
        func: bif_handshake_continue_2_shim,
    },
    BifEntry {
        module: "ssl",
        function: "handshake_continue",
        arity: 3,
        cost: POST_HANDSHAKE_CTRL_COST,
        func: bif_handshake_continue_3_shim,
    },
    BifEntry {
        module: "ssl",
        function: "handshake_cancel",
        arity: 1,
        cost: POST_HANDSHAKE_CTRL_COST,
        func: bif_handshake_cancel_1_shim,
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
    pub fn dispatch(
        &self,
        bif: BifRef,
        args: &[Term],
    ) -> Result<dreamvm_error::NativeOutcome, dreamvm_error::Exception> {
        let entry = BIF_REGISTRY.get(bif.index() as usize).unwrap_or_else(|| {
            panic!(
                "BifRef({}) out of range (ssl registry len {})",
                bif.index(),
                BIF_REGISTRY.len()
            )
        });
        match (entry.func)(args) {
            dreamvm_error::NativeOutcome::Except(e) => Err(e),
            other => Ok(other),
        }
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

// ---------------------------------------------------------------------------
// SslHoBifTable -- higher-order ssl:* BIFs
// ---------------------------------------------------------------------------

/// Runtime dispatch table for higher-order `ssl:*` BIFs.
///
/// Currently contains one entry: `ssl:filter_cipher_suites/2`, which takes
/// filter closures that must be invoked per suite component. The BIF body
/// is generic over `P: BifProcess` so it can call `apply_fun`; it cannot
/// be stored as a plain `fn` pointer.
///
/// Mirrors the `ListsHoBifTable` shape from `dreamvm-bif-lists`.
#[derive(Clone)]
pub struct SslHoBifTable {
    /// Maps `(module, function, arity)` -> a marker index.
    /// Currently one entry; kept as a `HashMap` to match the `lists` pattern
    /// and allow future additions without interface churn.
    by_mfa: HashMap<(String, String, u32), usize>,
}

impl SslHoBifTable {
    /// Build the dispatch table.
    pub fn new() -> Self {
        let mut by_mfa = HashMap::with_capacity(1);
        by_mfa.insert(
            ("ssl".to_string(), "filter_cipher_suites".to_string(), 2),
            0,
        );
        Self { by_mfa }
    }

    /// Look up a higher-order BIF by MFA. Returns a registry index (opaque).
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<usize> {
        let key = (module.to_string(), function.to_string(), arity);
        self.by_mfa.get(&key).copied()
    }

    /// Dispatch `ssl:filter_cipher_suites/2`.
    ///
    /// `process` provides `apply_fun` for calling user-supplied filter
    /// closures. `ctx` is the calling slot's process context forwarded so
    /// closures can reach other process-aware BIFs.
    ///
    /// Generic over `P` (not `dyn`) because the BIF body must name
    /// `P::Ctx<'_>`.
    pub fn dispatch<P: dreamvm_bif_traits::BifProcess + ?Sized>(
        &self,
        idx: usize,
        process: &mut P,
        ctx: Option<&mut P::Ctx<'_>>,
        args: &[dreamvm_term::Term],
    ) -> Result<dreamvm_term::Term, dreamvm_error::Exception> {
        match idx {
            0 => ssl_filter_cipher_suites_2_ho(process, ctx, args),
            _ => panic!(
                "SslHoBifTable: index {} out of range (table has 1 entry)",
                idx
            ),
        }
    }
}

impl Default for SslHoBifTable {
    fn default() -> Self {
        Self::new()
    }
}
