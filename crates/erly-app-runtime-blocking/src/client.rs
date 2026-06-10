//! `AppRuntimeClient` connection type and BIF wrappers.

use std::time::Duration;

use erly_app_runtime::{
    AppKeys, AppTimeout, ApplicationEntry, ApplicationKey, ApplicationKeyValue, PidOrModule,
    encode_get_all_env_call, encode_get_all_key_call, encode_get_application_call,
    encode_get_key_call, encode_loaded_applications_call, encode_which_applications_call,
    encode_which_applications_with_timeout_call, parse_get_all_env_reply, parse_get_all_key_reply,
    parse_get_application_reply, parse_get_key_reply, parse_which_applications_reply,
};
use erly_erldist::{HandshakeIdentity, PeerInfo};
use erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use erly_etf::Term;
use erly_rpc::Rpc;
use erly_rpc_blocking::BlockingClient;
use erly_symbols::{Atom, NodeName};

use crate::error::AppRuntimeClientError;

/// A live connection to a remote BEAM node for querying application information.
///
/// Wraps `application:which_applications/0`, `application:which_applications/1`,
/// `application:loaded_applications/0`, `application:get_all_env/1`,
/// `application:get_all_key/1`, `application:get_application/1`, and
/// `application:get_key/2` via the BEAM distribution protocol.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter, the
/// RPC correlation state machine, and the per-call timeout); this type adds the
/// typed application-query surface. Generic over the control-plane adapter so
/// tests can substitute a recording mock; production code uses the default
/// [`DistConnection`] adapter via [`AppRuntimeClient::connect`].
pub struct AppRuntimeClient<A: Adapter = DistConnection>(BlockingClient<A, AppRuntimeClientError>);

impl AppRuntimeClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for application queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, AppRuntimeClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> AppRuntimeClient<A> {
    /// Build an `AppRuntimeClient` from caller-supplied parts.
    ///
    /// ADR-0024 constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses [`AppRuntimeClient::connect`] when the
    /// consumer already holds an authenticated `(adapter, rpc,
    /// peer_info)` triple -- chain several client constructors on a
    /// single connection without re-running EPMD lookup + dist
    /// handshake. Also the entry point tests use to drive the
    /// lifecycle through a recording `erly_otp_harness::mock::MockAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
    }

    /// Override the per-call RPC timeout.
    ///
    /// Only for testing: production code uses the 5s default. Setting a short
    /// deadline lets the `RpcTimeout` error path be exercised without waiting
    /// for the full 5-second wall-clock budget.
    #[doc(hidden)]
    pub fn with_rpc_timeout(mut self, timeout: Duration) -> Self {
        self.0.set_rpc_timeout(timeout);
        self
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`AppRuntimeClientError::RpcTimeout`]).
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

    /// Explicit close. Equivalent to letting `AppRuntimeClient` drop;
    /// surfaced for symmetry with `erly-erldist-blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    // ----- which_applications -----

    /// Query `application:which_applications/0`.
    ///
    /// Returns the list of currently running applications as typed
    /// `ApplicationEntry` values.
    ///
    /// Reference: `lib/kernel/src/application.erl::which_applications/0` spec,
    /// lines 710-716.
    pub fn which_applications(&mut self) -> Result<Vec<ApplicationEntry>, AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_which_applications_call())?;
        parse_which_applications_reply(reply, "application:which_applications").map_err(Into::into)
    }

    // ----- which_applications/1 -----

    /// Query `application:which_applications/1` with an explicit AC-internal timeout.
    ///
    /// The `timeout` is passed to the `application_controller` gen_server call as
    /// its *internal* deadline, **not** to the underlying RPC wire layer.  The
    /// arity-0 form (`which_applications`) uses the AC's hardcoded 5 000 ms default;
    /// use this form to extend the deadline (`AppTimeout::Millis(n)`) or remove it
    /// entirely (`AppTimeout::Infinity`).
    ///
    /// The reply shape is identical to `which_applications/0`:
    /// a list of typed [`ApplicationEntry`] values.
    ///
    /// Reference: `lib/kernel/src/application.erl::which_applications/1` spec,
    /// lines 729-738.
    pub fn which_applications_with_timeout(
        &mut self,
        timeout: AppTimeout,
    ) -> Result<Vec<ApplicationEntry>, AppRuntimeClientError> {
        let reply = self
            .0
            .run_rpc(encode_which_applications_with_timeout_call(timeout))?;
        parse_which_applications_reply(reply, "application:which_applications/1")
            .map_err(Into::into)
    }

    // ----- loaded_applications -----

    /// Query `application:loaded_applications/0`.
    ///
    /// Returns the list of all *loaded* applications (started or not) as typed
    /// `ApplicationEntry` values. The reply wire shape is identical to
    /// `which_applications/0` -- `[{Name, Description, Vsn}]` -- so the same
    /// decoder handles both.
    ///
    /// Reference: `lib/kernel/src/application.erl::loaded_applications/0` spec,
    /// lines 740-752.
    pub fn loaded_applications(&mut self) -> Result<Vec<ApplicationEntry>, AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_loaded_applications_call())?;
        parse_which_applications_reply(reply, "application:loaded_applications").map_err(Into::into)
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
    pub fn get_all_env(&mut self, app: Atom) -> Result<Vec<(Atom, Term)>, AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_get_all_env_call(app))?;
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
    pub fn get_all_key(&mut self, app: Atom) -> Result<Option<AppKeys>, AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_get_all_key_call(app))?;
        parse_get_all_key_reply(reply, "application:get_all_key").map_err(Into::into)
    }

    // ----- get_application -----

    /// Query `application:get_application(PidOrModule)`.
    ///
    /// Accepts either a `pid()` (the application the process belongs to, via
    /// its group leader) or a module atom (the application that declared the
    /// module in its `.app` resource). Use [`PidOrModule::Pid`] or
    /// [`PidOrModule::Module`] to select the form.
    ///
    /// `Ok(None)` = atom `undefined` (not in any application).
    /// `Ok(Some(name))` = `{ok, Name}`.
    ///
    /// Reference: `lib/kernel/src/application.erl::get_application/1` spec
    /// and clauses, lines 1017-1029.
    pub fn get_application(
        &mut self,
        arg: PidOrModule,
    ) -> Result<Option<Atom>, AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_get_application_call(arg))?;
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
    ) -> Result<Option<ApplicationKeyValue>, AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_get_key_call(app, key))?;
        parse_get_key_reply(reply, key, "application:get_key").map_err(Into::into)
    }
}
