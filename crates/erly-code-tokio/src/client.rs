//! `CodeTokioClient` connection type and async BIF wrappers.

use std::time::Duration;

use erly_code::{
    CodeMode, ModuleEntry, ModuleSource, ModuleStatus, PurgeResult, SoftPurgeResult,
    encode_all_loaded_call, encode_get_mode_call, encode_get_path_call,
    encode_module_status_all_call, encode_module_status_call, encode_purge_call,
    encode_soft_purge_call, encode_which_call, parse_all_loaded_reply, parse_get_mode_reply,
    parse_get_path_reply, parse_module_status_all_reply, parse_module_status_reply,
    parse_purge_reply, parse_soft_purge_reply, parse_which_reply,
};
use erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use erly_rpc::{LocalCaller, Rpc};
use erly_rpc_tokio::{AsyncClient, ShutdownResult};
use erly_symbols::{Atom, NodeName};

use crate::error::CodeTokioClientError;

/// An async connection to a remote BEAM node for querying and managing the
/// code server.
///
/// Wraps `code:all_loaded/0`, `code:which/1`, `code:module_status/1`,
/// `code:module_status_all/0`, `code:get_path/0`, `code:get_mode/0`,
/// `code:purge/1`, and `code:soft_purge/1` via the BEAM distribution protocol.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed code-server query and mutation surface. Generic over the control-plane
/// adapter so tests can substitute a recording mock; production code uses the
/// default [`erly_erldist_tokio::DistConnection`] adapter via
/// [`CodeTokioClient::connect`].
pub struct CodeTokioClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, CodeTokioClientError>,
    PeerInfo,
);

impl CodeTokioClient<erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for code-server queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_tokio::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, CodeTokioClientError> {
        let conn = erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(CodeTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let lc = LocalCaller::try_from(local).map_err(CodeTokioClientError::ZeroCreation)?;
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self(inner, peer_info))
    }
}

impl<A: AsyncAdapter + Send + 'static> CodeTokioClient<A> {
    /// Build a `CodeTokioClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across multiple BIF
    /// families or wiring a non-default transport (TLS, bespoke).
    /// Bypasses [`CodeTokioClient::connect`] when the consumer already
    /// holds an authenticated `(adapter, rpc, peer_info)` triple, letting
    /// several client constructors share a single connection without
    /// re-running EPMD lookup + dist handshake. Also the entry point
    /// tests use to drive the lifecycle through a recording
    /// `erly_otp_harness::mock_async::MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`CodeTokioClientError::RpcTimeout`]).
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
        &self.1
    }

    /// Graceful shutdown of the async driver task.
    ///
    /// Returns [`ShutdownResult`] so callers can observe whether the driver
    /// task exited cleanly (`clean: true`) or panicked (`clean: false`).
    /// Callers who do not care can use `let _ = client.close().await`.
    pub async fn close(self) -> ShutdownResult {
        self.0.shutdown().await
    }

    // ----- all_loaded -----

    /// Query `code:all_loaded()`.
    ///
    /// Returns the list of all currently loaded modules with their source
    /// locations (`File(path)`, `Preloaded`, or `CoverCompiled`).
    ///
    /// Reference: `lib/kernel/src/code.erl:794-797`.
    pub async fn all_loaded(&self) -> Result<Vec<ModuleEntry>, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_all_loaded_call()).await?;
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
    pub async fn which(&self, module: &Atom) -> Result<Option<ModuleSource>, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_which_call(module)).await?;
        parse_which_reply(reply).map_err(Into::into)
    }

    // ----- module_status -----

    /// Query `code:module_status(Module)`.
    ///
    /// Returns one of `NotLoaded`, `Loaded`, `Modified`, or `Removed`.
    ///
    /// Reference: `lib/kernel/src/code.erl:2083-2089`.
    pub async fn module_status(&self, module: &Atom) -> Result<ModuleStatus, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_module_status_call(module)).await?;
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
    pub async fn purge(&self, module: &Atom) -> Result<PurgeResult, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_purge_call(module)).await?;
        parse_purge_reply(reply).map_err(Into::into)
    }

    // ----- soft_purge -----

    /// Query `code:soft_purge(Module)`.
    ///
    /// Removes old code for `Module` only when no process is currently
    /// executing it. Unlike `purge`, this never kills processes.
    ///
    /// Returns:
    /// - `Ok(SoftPurgeResult::Purged)`: the old code was removed.
    /// - `Ok(SoftPurgeResult::BlockedByProcess)`: not an error; the purge
    ///   was skipped because at least one process is still using the old
    ///   version.
    ///
    /// Reference: `lib/kernel/src/code.erl:738-740`.
    pub async fn soft_purge(&self, module: &Atom) -> Result<SoftPurgeResult, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_soft_purge_call(module)).await?;
        parse_soft_purge_reply(reply).map_err(Into::into)
    }

    // ----- module_status_all -----

    /// Query `code:module_status/0`, the bulk form.
    ///
    /// Returns the status (`NotLoaded | Loaded | Modified | Removed`) for
    /// every module the code server tracks, in one RPC. The list is
    /// non-empty in practice (preloaded modules alone produce dozens of
    /// entries). Order is unspecified.
    ///
    /// Reference: `lib/kernel/src/code.erl` `code:module_status/0` (bulk form).
    pub async fn module_status_all(
        &self,
    ) -> Result<Vec<(Atom, ModuleStatus)>, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_module_status_all_call()).await?;
        parse_module_status_all_reply(reply).map_err(Into::into)
    }

    // ----- get_path -----

    /// Query `code:get_path/0`.
    ///
    /// Returns the code server's current load path, an ordered list of
    /// filesystem directories searched for `.beam` files. Empty in
    /// principle (the wire allows it); in practice the live BEAM has at
    /// least `kernel` and `stdlib` paths.
    ///
    /// Reference: `lib/kernel/src/code.erl` `code:get_path/0`.
    pub async fn get_path(&self) -> Result<Vec<String>, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_get_path_call()).await?;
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
    pub async fn get_mode(&self) -> Result<CodeMode, CodeTokioClientError> {
        let reply = self.0.run_rpc(encode_get_mode_call()).await?;
        parse_get_mode_reply(reply).map_err(Into::into)
    }
}
