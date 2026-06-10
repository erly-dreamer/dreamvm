//! `CodeClient` connection type and BIF wrappers.

use std::time::Duration;

use erly_code::{
    CodeMode, ModuleEntry, ModuleSource, ModuleStatus, PurgeResult, SoftPurgeResult,
    encode_all_loaded_call, encode_get_mode_call, encode_get_path_call,
    encode_module_status_all_call, encode_module_status_call, encode_purge_call,
    encode_soft_purge_call, encode_which_call, parse_all_loaded_reply, parse_get_mode_reply,
    parse_get_path_reply, parse_module_status_all_reply, parse_module_status_reply,
    parse_purge_reply, parse_soft_purge_reply, parse_which_reply,
};
use erly_erldist::{HandshakeIdentity, PeerInfo};
use erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use erly_rpc::Rpc;
use erly_rpc_blocking::BlockingClient;
use erly_symbols::{Atom, NodeName};

use crate::error::CodeClientError;

/// A live connection to a remote BEAM node for querying and managing the
/// code server.
///
/// Wraps `code:all_loaded/0`, `code:which/1`, `code:module_status/1`,
/// `code:module_status_all/0`, `code:get_path/0`, `code:get_mode/0`,
/// `code:purge/1`, and `code:soft_purge/1` via the BEAM distribution
/// protocol.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed code-server query surface. Generic over the control-plane
/// adapter so tests can substitute a recording mock; production code uses the
/// default [`DistConnection`] adapter via [`CodeClient::connect`].
pub struct CodeClient<A: Adapter = DistConnection>(BlockingClient<A, CodeClientError>);

impl CodeClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for code-server queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    ///
    /// Entry point: standalone Mode-A consumer per ADR 0022. The identity
    /// is fabricated (`LocalCaller::try_from(local)`); no `erly-node-blocking` needed.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, CodeClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> CodeClient<A> {
    /// Build a `CodeClient` from caller-supplied parts.
    ///
    /// First-class entry point for non-default transports (TLS, bespoke
    /// adapters) and for tests using `MockAdapter`. Production code that
    /// wants plaintext dist uses [`CodeClient::connect`].
    ///
    /// Per ADR 0024, `with_node` is the upcoming entry point for sharing an
    /// existing `erly-node-blocking` adapter; `with_adapter` is the current
    /// low-level building block.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`CodeClientError::RpcTimeout`]).
    /// Defaults to 5s.
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment: a short timeout for interactive use, a longer one for
    /// slow operations. Applies to every subsequent query on this client.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        self.0.peer()
    }

    /// Explicit close. Equivalent to letting `CodeClient` drop;
    /// surfaced for symmetry with `erly-erldist-blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    // ----- all_loaded -----

    /// Query `code:all_loaded()`.
    ///
    /// Returns the list of all currently loaded modules with their source
    /// locations (`File(path)`, `Preloaded`, or `CoverCompiled`).
    ///
    /// Reference: `lib/kernel/src/code.erl:794-797`.
    pub fn all_loaded(&mut self) -> Result<Vec<ModuleEntry>, CodeClientError> {
        let reply = self.0.run_rpc(encode_all_loaded_call())?;
        parse_all_loaded_reply(reply).map_err(Into::into)
    }

    // ----- which -----

    /// Query `code:which(Module)`.
    ///
    /// Returns the source location of the given module's object code:
    /// - `Ok(Some(ModuleSource::File(path)))` for a file-loaded module.
    /// - `Ok(Some(ModuleSource::Preloaded))` for a preloaded module.
    /// - `Ok(Some(ModuleSource::CoverCompiled))` for a Cover-compiled module.
    /// - `Ok(None)` when the module is not loaded and cannot be found on
    ///   the code path (OTP returned `non_existing`).
    ///
    /// Reference: `lib/kernel/src/code.erl:1779-1789`.
    pub fn which(&mut self, module: &Atom) -> Result<Option<ModuleSource>, CodeClientError> {
        let reply = self.0.run_rpc(encode_which_call(module))?;
        parse_which_reply(reply).map_err(Into::into)
    }

    // ----- module_status -----

    /// Query `code:module_status(Module)`.
    ///
    /// Returns one of `NotLoaded`, `Loaded`, `Modified`, or `Removed`.
    ///
    /// Reference: `lib/kernel/src/code.erl:2083-2089`.
    pub fn module_status(&mut self, module: &Atom) -> Result<ModuleStatus, CodeClientError> {
        let reply = self.0.run_rpc(encode_module_status_call(module))?;
        parse_module_status_reply(reply).map_err(Into::into)
    }

    // ----- purge -----

    /// Query `code:purge(Module)`.
    ///
    /// **DESTRUCTIVE.** Removes old (replaced) code for `Module`. Any
    /// process still executing old code is killed by the VM. Use
    /// `soft_purge` if you want to avoid killing processes.
    ///
    /// Returns `PurgeResult { did_kill: true }` when at least one process
    /// running old code was killed during the purge;
    /// `PurgeResult { did_kill: false }` when no processes needed to be
    /// killed. Both are success.
    ///
    /// Reference: `lib/kernel/src/code.erl` `purge/1` -doc;
    /// `lib/kernel/src/code_server.erl:1202-1204`.
    pub fn purge(&mut self, module: &Atom) -> Result<PurgeResult, CodeClientError> {
        let reply = self.0.run_rpc(encode_purge_call(module))?;
        parse_purge_reply(reply).map_err(Into::into)
    }

    // ----- soft_purge -----

    /// Query `code:soft_purge(Module)`.
    ///
    /// **DESTRUCTIVE, but safe.** Removes old code for `Module` only if no
    /// process is currently executing it.
    ///
    /// Returns:
    /// - `Ok(SoftPurgeResult::Purged)` -- the purge succeeded; old code is
    ///   gone.
    /// - `Ok(SoftPurgeResult::BlockedByProcess)` -- the purge was **not**
    ///   performed because at least one process is still using the old
    ///   version. This is NOT an error; it is a meaningful signal that the
    ///   caller must handle (retry, wait, alert, etc.).
    ///
    /// Reference: `lib/kernel/src/code.erl:738-740`.
    pub fn soft_purge(&mut self, module: &Atom) -> Result<SoftPurgeResult, CodeClientError> {
        let reply = self.0.run_rpc(encode_soft_purge_call(module))?;
        parse_soft_purge_reply(reply).map_err(Into::into)
    }

    // ----- module_status_all -----

    /// Query `code:module_status/0` -- the bulk form.
    ///
    /// Returns the status (`NotLoaded | Loaded | Modified | Removed`) for
    /// every module the code server tracks, in one RPC. The list is
    /// non-empty in practice -- preloaded modules alone produce dozens of
    /// entries. Order is unspecified.
    ///
    /// Reference: `lib/kernel/src/code.erl` `code:module_status/0` (bulk form).
    pub fn module_status_all(&mut self) -> Result<Vec<(Atom, ModuleStatus)>, CodeClientError> {
        let reply = self.0.run_rpc(encode_module_status_all_call())?;
        parse_module_status_all_reply(reply).map_err(Into::into)
    }

    // ----- get_path -----

    /// Query `code:get_path/0`.
    ///
    /// Returns the code server's current load path -- an ordered list of
    /// filesystem directories searched for `.beam` files. Empty in
    /// principle (the wire allows it); in practice the live BEAM has at
    /// least `kernel` and `stdlib` paths.
    ///
    /// Reference: `lib/kernel/src/code.erl` `code:get_path/0`.
    pub fn get_path(&mut self) -> Result<Vec<String>, CodeClientError> {
        let reply = self.0.run_rpc(encode_get_path_call())?;
        parse_get_path_reply(reply).map_err(Into::into)
    }

    // ----- get_mode -----

    /// Query `code:get_mode/0`.
    ///
    /// Returns `CodeMode::Interactive` or `CodeMode::Embedded`. The mode is
    /// fixed at boot via the `-mode` argument; this BIF is informational
    /// and never mutates code-server state.
    ///
    /// Reference: `lib/kernel/src/code.erl` `code:get_mode/0`.
    pub fn get_mode(&mut self) -> Result<CodeMode, CodeClientError> {
        let reply = self.0.run_rpc(encode_get_mode_call())?;
        parse_get_mode_reply(reply).map_err(Into::into)
    }
}
