//! `CodeLive` connection type and BIF wrappers.

use std::time::{Duration, Instant};

use rizer_code::{
    CodeMode, ModuleEntry, ModuleSource, ModuleStatus, PurgeResult, RpcEnvelope, SoftPurgeResult,
    encode_all_loaded_call, encode_get_mode_call, encode_get_path_call,
    encode_module_status_all_call, encode_module_status_call, encode_purge_call,
    encode_soft_purge_call, encode_which_call, parse_all_loaded_reply, parse_get_mode_reply,
    parse_get_path_reply, parse_module_status_all_reply, parse_module_status_reply,
    parse_purge_reply, parse_soft_purge_reply, parse_which_reply,
};
use rizer_erldist::{DistEvent, DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_rpc::{LocalCaller, PendingId, Rpc, Status};
use rizer_symbols::{Atom, NodeName};

use crate::error::CodeLiveError;

pub(crate) const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// A live connection to a remote BEAM node for querying and managing the
/// code server.
///
/// Wraps `code:all_loaded/0`, `code:which/1`, `code:module_status/1`,
/// `code:purge/1`, and `code:soft_purge/1` via the BEAM distribution
/// protocol.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default [`DistConnection`]
/// adapter via [`CodeLive::connect`].
pub struct CodeLive<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
    rpc_timeout: Duration,
}

impl CodeLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for code-server queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    ///
    /// Entry point: standalone Mode-A consumer per ADR 0022. The identity
    /// is fabricated (`LocalCaller::try_from(local)`); no `rizer-node` needed.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, CodeLiveError> {
        let conn = rizer_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(CodeLiveError::Connect)?;
        let peer_info = conn.peer().clone();
        let lc = LocalCaller::try_from(local)
            .expect("caller-supplied HandshakeIdentity must carry non-zero creation for distribution-tier RPC");
        let rpc = Rpc::new(lc, false);
        Ok(Self {
            adapter: conn,
            rpc,
            peer_info,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
        })
    }
}

impl<A: Adapter> CodeLive<A> {
    /// Build a `CodeLive` from caller-supplied parts.
    ///
    /// First-class entry point for non-default transports (TLS, bespoke
    /// adapters) and for tests using `MockAdapter`. Production code that
    /// wants plaintext dist uses [`CodeLive::connect`].
    ///
    /// Per ADR 0024, `with_node` is the upcoming entry point for sharing an
    /// existing `rizer-node` adapter; `with_adapter` is the current
    /// low-level building block.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            adapter,
            rpc,
            peer_info,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
        }
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`CodeLiveError::RpcTimeout`]).
    /// Defaults to [`DEFAULT_RPC_TIMEOUT`] (5s).
    pub fn rpc_timeout(&self) -> Duration {
        self.rpc_timeout
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment: a short timeout for interactive use, a longer one for
    /// slow operations. Applies to every subsequent query on this client.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.rpc_timeout = timeout;
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// Explicit close. Equivalent to letting `CodeLive` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        drop(self);
    }

    // ----- all_loaded -----

    /// Query `code:all_loaded()`.
    ///
    /// Returns the list of all currently loaded modules with their source
    /// locations (`File(path)`, `Preloaded`, or `CoverCompiled`).
    ///
    /// Reference: `lib/kernel/src/code.erl:794-797`.
    pub fn all_loaded(&mut self) -> Result<Vec<ModuleEntry>, CodeLiveError> {
        let env = encode_all_loaded_call();
        let reply = self.run_rpc(env)?;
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
    pub fn which(&mut self, module: &Atom) -> Result<Option<ModuleSource>, CodeLiveError> {
        let env = encode_which_call(module);
        let reply = self.run_rpc(env)?;
        parse_which_reply(reply).map_err(Into::into)
    }

    // ----- module_status -----

    /// Query `code:module_status(Module)`.
    ///
    /// Returns one of `NotLoaded`, `Loaded`, `Modified`, or `Removed`.
    ///
    /// Reference: `lib/kernel/src/code.erl:2083-2089`.
    pub fn module_status(&mut self, module: &Atom) -> Result<ModuleStatus, CodeLiveError> {
        let env = encode_module_status_call(module);
        let reply = self.run_rpc(env)?;
        parse_module_status_reply(reply).map_err(Into::into)
    }

    // ----- purge -----

    /// Query `code:purge(Module)`.
    ///
    /// **DESTRUCTIVE.** Removes old (replaced) code for `Module`. Any
    /// process still executing old code is killed by the VM. Use
    /// `soft_purge` if you want to avoid killing processes.
    ///
    /// Returns `PurgeResult { had_old_code: true }` when old code existed
    /// and was removed; `PurgeResult { had_old_code: false }` when there
    /// was no old version to purge. Both are success.
    ///
    /// Reference: `lib/kernel/src/code.erl:720-722`.
    pub fn purge(&mut self, module: &Atom) -> Result<PurgeResult, CodeLiveError> {
        let env = encode_purge_call(module);
        let reply = self.run_rpc(env)?;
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
    pub fn soft_purge(&mut self, module: &Atom) -> Result<SoftPurgeResult, CodeLiveError> {
        let env = encode_soft_purge_call(module);
        let reply = self.run_rpc(env)?;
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
    /// Reference: `lib/kernel/src/code.erl:2074-2080`.
    pub fn module_status_all(&mut self) -> Result<Vec<(Atom, ModuleStatus)>, CodeLiveError> {
        let env = encode_module_status_all_call();
        let reply = self.run_rpc(env)?;
        parse_module_status_all_reply(reply).map_err(Into::into)
    }

    // ----- get_path -----

    /// Query `code:get_path/0`.
    ///
    /// Returns the code server's current load path -- an ordered list of
    /// filesystem directories searched for `.beam` files. The list is
    /// always non-empty (the live BEAM has at least `kernel` and `stdlib`
    /// paths).
    ///
    /// Reference: `lib/kernel/src/code.erl:1015-1017`.
    pub fn get_path(&mut self) -> Result<Vec<String>, CodeLiveError> {
        let env = encode_get_path_call();
        let reply = self.run_rpc(env)?;
        parse_get_path_reply(reply).map_err(Into::into)
    }

    // ----- get_mode -----

    /// Query `code:get_mode/0`.
    ///
    /// Returns `CodeMode::Interactive` or `CodeMode::Embedded`. The mode is
    /// fixed at boot via the `-mode` argument; this BIF is informational
    /// and never mutates code-server state.
    ///
    /// Reference: `lib/kernel/src/code.erl:1023-1025`.
    pub fn get_mode(&mut self) -> Result<CodeMode, CodeLiveError> {
        let env = encode_get_mode_call();
        let reply = self.run_rpc(env)?;
        parse_get_mode_reply(reply).map_err(Into::into)
    }

    // ----- internal -----

    /// Drive one RPC round-trip through the adapter.
    fn run_rpc(&mut self, env: RpcEnvelope) -> Result<Term, CodeLiveError> {
        let RpcEnvelope {
            module,
            function,
            args,
            label,
        } = env;
        let (pending_id, msg) = self.rpc.call(module, function, args);
        send_msg(&mut self.adapter, msg)?;
        drive_pending(
            &mut self.adapter,
            &mut self.rpc,
            pending_id,
            label,
            self.rpc_timeout,
        )
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), CodeLiveError> {
    adapter
        .send(msg)
        .map_err(|e| CodeLiveError::Adapter(Box::new(e)))
}

fn poll_events<A: Adapter>(
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<DistEvent>, CodeLiveError> {
    adapter
        .poll(timeout)
        .map_err(|e| CodeLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
    rpc_timeout: Duration,
) -> Result<Term, CodeLiveError> {
    let deadline = Instant::now() + rpc_timeout;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(CodeLiveError::RpcTimeout { call: label });
        }
        let events = poll_events(adapter, remaining.min(Duration::from_millis(200)))?;
        for ev in &events {
            rpc.on_event(ev);
        }
        while let Some(out) = rpc.take_outbound() {
            send_msg(adapter, out)?;
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return Ok(reply),
            Status::Pending => {
                if Instant::now() >= deadline {
                    return Err(CodeLiveError::RpcTimeout { call: label });
                }
            }
            Status::Unknown => return Err(CodeLiveError::NodeDown { call: label }),
        }
    }
}
