//! `AppRuntimeLive` connection type and BIF wrappers.

use std::time::{Duration, Instant};

use rizer_app_runtime::{
    AppKeys, ApplicationEntry, ApplicationKey, ApplicationKeyValue, RpcEnvelope,
    encode_get_all_env_call, encode_get_all_key_call, encode_get_application_call,
    encode_get_key_call, encode_which_applications_call, parse_get_all_env_reply,
    parse_get_all_key_reply, parse_get_application_reply, parse_get_key_reply,
    parse_which_applications_reply,
};
use rizer_erldist::{DistEvent, DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_rpc::{LocalCaller, PendingId, Rpc, Status};
use rizer_symbols::{Atom, NodeName, Pid};

use crate::error::AppRuntimeLiveError;

pub(crate) const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// A live connection to a remote BEAM node for querying application information.
///
/// Wraps `application:which_applications/0`, `application:get_all_env/1`,
/// `application:get_all_key/1`, `application:get_application/1`, and
/// `application:get_key/2` via the BEAM distribution protocol.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default [`DistConnection`]
/// adapter via [`AppRuntimeLive::connect`].
pub struct AppRuntimeLive<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
    rpc_timeout: Duration,
}

impl AppRuntimeLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for application queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, AppRuntimeLiveError> {
        let conn = rizer_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(AppRuntimeLiveError::Connect)?;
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

impl<A: Adapter> AppRuntimeLive<A> {
    /// Build an `AppRuntimeLive` from caller-supplied parts.
    ///
    /// Test-only entry point used to drive the lifecycle through a
    /// recording mock adapter; production code calls
    /// [`AppRuntimeLive::connect`].
    #[doc(hidden)]
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            adapter,
            rpc,
            peer_info,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
        }
    }

    /// Override the per-call RPC timeout.
    ///
    /// Only for testing: production code uses `DEFAULT_RPC_TIMEOUT` (5 s).
    /// Setting a short deadline lets the `RpcTimeout` error path be exercised
    /// without waiting for the full 5-second wall-clock budget.
    #[doc(hidden)]
    pub fn with_rpc_timeout(mut self, timeout: Duration) -> Self {
        self.rpc_timeout = timeout;
        self
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// Explicit close. Equivalent to letting `AppRuntimeLive` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        drop(self);
    }

    // ----- which_applications -----

    /// Query `application:which_applications/0`.
    ///
    /// Returns the list of currently running applications as typed
    /// `ApplicationEntry` values.
    ///
    /// Reference: `lib/kernel/src/application.erl::which_applications/0` spec,
    /// lines 710-716.
    pub fn which_applications(&mut self) -> Result<Vec<ApplicationEntry>, AppRuntimeLiveError> {
        let env = encode_which_applications_call();
        let reply = self.run_rpc(env)?;
        parse_which_applications_reply(reply, "application:which_applications").map_err(Into::into)
    }

    // ----- get_all_env -----

    /// Query `application:get_all_env(App)`.
    ///
    /// Returns the full environment proplist for the given application.
    /// Returns `[]` when the application is not loaded; the BIF does not
    /// distinguish "not loaded" from "no env" at this surface.
    ///
    /// Reference: `lib/kernel/src/application.erl::get_all_env/1` spec,
    /// lines 948-953.
    pub fn get_all_env(&mut self, app: Atom) -> Result<Vec<(Atom, Term)>, AppRuntimeLiveError> {
        let env = encode_get_all_env_call(app);
        let reply = self.run_rpc(env)?;
        parse_get_all_env_reply(reply, "application:get_all_env").map_err(Into::into)
    }

    // ----- get_all_key -----

    /// Query `application:get_all_key(App)`.
    ///
    /// Returns the full application-spec key set.
    /// `Ok(None)` = atom `undefined` (application not loaded).
    /// `Ok(Some(keys))` = `{ok, [{Key, Val}, ...]}` decoded.
    ///
    /// Reference: `lib/kernel/src/application.erl::get_all_key/1` spec,
    /// lines 996-1002.
    pub fn get_all_key(&mut self, app: Atom) -> Result<Option<AppKeys>, AppRuntimeLiveError> {
        let env = encode_get_all_key_call(app);
        let reply = self.run_rpc(env)?;
        parse_get_all_key_reply(reply, "application:get_all_key").map_err(Into::into)
    }

    // ----- get_application -----

    /// Query `application:get_application(Pid)`.
    ///
    /// Returns the application the pid's group leader belongs to.
    /// `Ok(None)` = atom `undefined` (pid not in any application).
    /// `Ok(Some(name))` = `{ok, Name}`.
    ///
    /// Reference: `lib/kernel/src/application.erl::get_application/1` spec,
    /// lines 1017-1024.
    pub fn get_application(&mut self, pid: Pid) -> Result<Option<Atom>, AppRuntimeLiveError> {
        let env = encode_get_application_call(pid);
        let reply = self.run_rpc(env)?;
        parse_get_application_reply(reply, "application:get_application").map_err(Into::into)
    }

    // ----- get_key -----

    /// Query `application:get_key(App, Key)`.
    ///
    /// Returns one typed application-spec key value.
    /// `Ok(None)` = atom `undefined` (app not loaded or key absent).
    /// `Ok(Some(value))` = `{ok, Value}` decoded per key.
    ///
    /// Reference: `lib/kernel/src/application.erl::get_key/2` spec,
    /// lines 972-978.
    pub fn get_key(
        &mut self,
        app: Atom,
        key: ApplicationKey,
    ) -> Result<Option<ApplicationKeyValue>, AppRuntimeLiveError> {
        let env = encode_get_key_call(app, key);
        let reply = self.run_rpc(env)?;
        parse_get_key_reply(reply, key, "application:get_key").map_err(Into::into)
    }

    // ----- internal -----

    /// Drive one RPC round-trip through the adapter.
    fn run_rpc(&mut self, env: RpcEnvelope) -> Result<Term, AppRuntimeLiveError> {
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

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), AppRuntimeLiveError> {
    adapter
        .send(msg)
        .map_err(|e| AppRuntimeLiveError::Adapter(Box::new(e)))
}

fn poll_events<A: Adapter>(
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<DistEvent>, AppRuntimeLiveError> {
    adapter
        .poll(timeout)
        .map_err(|e| AppRuntimeLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
    timeout: Duration,
) -> Result<Term, AppRuntimeLiveError> {
    let deadline = Instant::now() + timeout;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(AppRuntimeLiveError::RpcTimeout { call: label });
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
                    return Err(AppRuntimeLiveError::RpcTimeout { call: label });
                }
            }
            Status::Unknown => return Err(AppRuntimeLiveError::NodeDown { call: label }),
        }
    }
}
