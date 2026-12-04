//! `AppRuntimeClient` connection type and async `application` wrappers.

use std::time::Duration;

use crate::app_runtime::{
    AppEnv, AppKeys, AppTimeout, ApplicationEntry, ApplicationKey, ApplicationKeyValue, AppsArg,
    PidOrModule, RestartType, SetEnvOpts, StartMode, encode_ensure_all_started_call,
    encode_ensure_all_started_with_mode_call, encode_ensure_all_started_with_type_call,
    encode_ensure_started_call, encode_ensure_started_with_type_call, encode_get_all_env_call,
    encode_get_all_key_call, encode_get_application_call, encode_get_key_call, encode_load_call,
    encode_loaded_applications_call, encode_permit_call, encode_set_env_call,
    encode_set_env_kv_call, encode_set_env_kv_with_opts_call, encode_set_env_with_opts_call,
    encode_start_call, encode_start_with_type_call, encode_stop_call, encode_unload_call,
    encode_unset_env_call, encode_unset_env_with_opts_call, encode_which_applications_call,
    encode_which_applications_with_timeout_call, parse_ensure_all_started_reply,
    parse_get_all_env_reply, parse_get_all_key_reply, parse_get_application_reply,
    parse_get_key_reply, parse_loaded_applications_reply, parse_mutation_reply, parse_ok_reply,
    parse_which_applications_reply,
};
use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, Rpc};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName};

use crate::app_runtime::tokio::error::AppRuntimeClientError;

/// An async connection to a remote BEAM node for querying and managing
/// remote applications.
///
/// Wraps the `application` module's query surface
/// (`which_applications/0,1`, `loaded_applications/0`, `get_all_env/1`,
/// `get_all_key/1`, `get_application/1`, `get_key/2`) and its lifecycle
/// and environment mutations (`load`, `unload`, `start`, `stop`,
/// `ensure_started`, `ensure_all_started`, `permit`, `set_env`,
/// `unset_env`) via the BEAM distribution protocol.
///
/// Wraps [`AsyncClient`] (which owns the adapter task, the RPC correlation
/// state machine, and the per-call timeout) plus the validated peer identity;
/// this type adds the typed application surface. Generic over the
/// control-plane adapter so tests can substitute a recording mock; production
/// code uses the default [`erly_dist::tokio::DistConnection`] adapter via
/// [`AppRuntimeClient::connect`].
pub struct AppRuntimeClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, AppRuntimeClientError>,
    PeerInfo,
);

impl AppRuntimeClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for application queries.
    ///
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::tokio::connect`].
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, AppRuntimeClientError> {
        let lc = LocalCaller::try_from(local).map_err(AppRuntimeClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(AppRuntimeClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self(inner, peer_info))
    }
}

impl<A: AsyncAdapter + Send + 'static> AppRuntimeClient<A> {
    /// Build an `AppRuntimeClient` from caller-supplied parts.
    ///
    /// Constructor for wiring a non-default transport (TLS, bespoke) or
    /// adopting the `(adapter, rpc, peer_info)` triple another client
    /// family already assembled. The parts move by value into this
    /// client and this wrapper exposes no way to split them back out;
    /// sharing one connection across several client types happens in the
    /// caller's adapter or ownership structure, not through this type.
    /// Also the entry point tests use to drive the lifecycle through
    /// a recording `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
    }

    /// The per-call RPC timeout: the reply-wait budget each call waits
    /// for a reply before returning [`AppRuntimeClientError::RpcTimeout`].
    /// It does not cap admission into the driver. Defaults to 5s.
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment: a short timeout for interactive use, a longer one for
    /// slow operations. Applies to every subsequent call on this client,
    /// queries and lifecycle mutations alike.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// The remote peer identity stored on this client. Handshake-derived
    /// for [`AppRuntimeClient::connect`]; stored verbatim as supplied for
    /// [`AppRuntimeClient::with_adapter`], whose `(adapter, rpc, peer_info)`
    /// triple is caller-assembled.
    pub fn peer(&self) -> &PeerInfo {
        &self.1
    }

    /// Graceful shutdown of the async driver task.
    ///
    /// Returns [`ShutdownResult`] so callers can observe whether the
    /// driver task joined successfully (`clean: true`) or not
    /// (`clean: false`: the task panicked or was cancelled before the
    /// shutdown completed). Callers who do not care can use
    /// `let _ = client.close().await`.
    pub async fn close(self) -> ShutdownResult {
        self.0.shutdown().await
    }

    // ----- which_applications -----

    /// Query `application:which_applications/0`.
    ///
    /// Returns the list of currently running applications as typed
    /// `ApplicationEntry` values.
    ///
    /// Reference: `lib/kernel/src/application.erl::which_applications/0` spec,
    /// lines 710-716.
    pub async fn which_applications(&self) -> Result<Vec<ApplicationEntry>, AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_which_applications_call()).await?;
        parse_which_applications_reply(reply, "application:which_applications").map_err(Into::into)
    }

    // ----- which_applications/1 -----

    /// Query `application:which_applications/1` with an explicit AC-internal timeout.
    ///
    /// The `timeout` is passed to the `application_controller` gen_server call as
    /// its *internal* deadline, **not** to the underlying RPC wire layer. The
    /// arity-0 form (`which_applications`) uses the AC's hardcoded 5 000 ms default;
    /// use this form to extend the deadline (`AppTimeout::Millis(n)`) or remove it
    /// entirely (`AppTimeout::Infinity`).
    ///
    /// The wire-level deadline is governed separately; set it with
    /// [`AppRuntimeClient::set_rpc_timeout`]. It bounds the wait for the
    /// reply once the call is admitted, not the admission itself, which
    /// can take longer. A reply that arrives wrapped in `{badrpc, _}`
    /// surfaces as [`AppRuntimeClientError::BadRpc`]; exceeding the
    /// reply-wait budget surfaces as [`AppRuntimeClientError::RpcTimeout`].
    ///
    /// The reply shape is identical to `which_applications/0`:
    /// a list of typed [`ApplicationEntry`] values.
    ///
    /// Reference: `lib/kernel/src/application.erl::which_applications/1` spec,
    /// lines 729-738.
    pub async fn which_applications_with_timeout(
        &self,
        timeout: AppTimeout,
    ) -> Result<Vec<ApplicationEntry>, AppRuntimeClientError> {
        let reply = self
            .0
            .run_rpc(encode_which_applications_with_timeout_call(timeout))
            .await?;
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
    pub async fn loaded_applications(
        &self,
    ) -> Result<Vec<ApplicationEntry>, AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_loaded_applications_call()).await?;
        parse_loaded_applications_reply(reply).map_err(Into::into)
    }

    // ----- get_all_env -----

    /// Query `application:get_all_env(App)`.
    ///
    /// Returns the full environment proplist for the given application:
    /// every `{Key, Val}` entry the controller has stored, `[]` when
    /// there are none. Loading state is not part of the answer:
    /// `set_env/3,4` inserts entries without a loaded check and the
    /// projection reads the table verbatim
    /// (`application_controller.erl:369-371,926-933`).
    ///
    /// Reference: `lib/kernel/src/application.erl::get_all_env/1` spec,
    /// lines 948-953.
    pub async fn get_all_env(&self, app: Atom) -> Result<Vec<(Atom, Term)>, AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_get_all_env_call(app)).await?;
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
    pub async fn get_all_key(&self, app: Atom) -> Result<Option<AppKeys>, AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_get_all_key_call(app)).await?;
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
    pub async fn get_application(
        &self,
        arg: PidOrModule,
    ) -> Result<Option<Atom>, AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_get_application_call(arg)).await?;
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
    pub async fn get_key(
        &self,
        app: Atom,
        key: ApplicationKey,
    ) -> Result<Option<ApplicationKeyValue>, AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_get_key_call(app, key)).await?;
        parse_get_key_reply(reply, key, "application:get_key").map_err(Into::into)
    }

    // ----- load -----

    /// Call `application:load(Application)`.
    ///
    /// Loads the application specification (found via the remote node's
    /// code path) into the application controller. Does not start it.
    ///
    /// Reference: `lib/kernel/src/application.erl::load/1` spec, lines
    /// 210-213.
    pub async fn load(&self, app: Atom) -> Result<(), AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_load_call(app)).await?;
        parse_mutation_reply(reply, "application:load").map_err(Into::into)
    }

    // ----- unload -----

    /// Call `application:unload(Application)`.
    ///
    /// Reference: `lib/kernel/src/application.erl::unload/1` spec, lines
    /// 289-291.
    pub async fn unload(&self, app: Atom) -> Result<(), AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_unload_call(app)).await?;
        parse_mutation_reply(reply, "application:unload").map_err(Into::into)
    }

    // ----- start -----

    /// Call `application:start(Application)` with the default `temporary`
    /// restart type.
    ///
    /// Reference: `lib/kernel/src/application.erl::start/1` spec, lines
    /// 485-487.
    pub async fn start(&self, app: Atom) -> Result<(), AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_start_call(app)).await?;
        parse_mutation_reply(reply, "application:start").map_err(Into::into)
    }

    /// Call `application:start(Application, RestartType)`.
    ///
    /// Reference: `lib/kernel/src/application.erl::start/2` spec, lines
    /// 538-541.
    pub async fn start_with_type(
        &self,
        app: Atom,
        restart_type: RestartType,
    ) -> Result<(), AppRuntimeClientError> {
        let reply = self
            .0
            .run_rpc(encode_start_with_type_call(app, restart_type))
            .await?;
        parse_mutation_reply(reply, "application:start/2").map_err(Into::into)
    }

    // ----- stop -----

    /// Call `application:stop(Application)`.
    ///
    /// Reference: `lib/kernel/src/application.erl::stop/1` spec, lines
    /// 702-704.
    pub async fn stop(&self, app: Atom) -> Result<(), AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_stop_call(app)).await?;
        parse_mutation_reply(reply, "application:stop").map_err(Into::into)
    }

    // ----- ensure_started -----

    /// Call `application:ensure_started(Application)`.
    ///
    /// Like [`start`](Self::start) except an already-running application
    /// returns `Ok(())` instead of a `MutationFailed` carrying the
    /// `already_started` reason.
    ///
    /// Reference: `lib/kernel/src/application.erl::ensure_started/1` spec,
    /// lines 566-568.
    pub async fn ensure_started(&self, app: Atom) -> Result<(), AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_ensure_started_call(app)).await?;
        parse_mutation_reply(reply, "application:ensure_started").map_err(Into::into)
    }

    /// Call `application:ensure_started(Application, RestartType)`.
    ///
    /// Reference: `lib/kernel/src/application.erl::ensure_started/2` spec,
    /// lines 578-581.
    pub async fn ensure_started_with_type(
        &self,
        app: Atom,
        restart_type: RestartType,
    ) -> Result<(), AppRuntimeClientError> {
        let reply = self
            .0
            .run_rpc(encode_ensure_started_with_type_call(app, restart_type))
            .await?;
        parse_mutation_reply(reply, "application:ensure_started/2").map_err(Into::into)
    }

    // ----- ensure_all_started -----

    /// Call `application:ensure_all_started(Applications)`.
    ///
    /// Starts `Applications` and every not-yet-started dependency, `serial`
    /// mode, default `temporary` restart type. Returns the list of
    /// applications actually started (already-running dependencies are
    /// omitted).
    ///
    /// Reference: `lib/kernel/src/application.erl::ensure_all_started/1`
    /// spec, lines 300-303.
    pub async fn ensure_all_started(
        &self,
        apps: AppsArg,
    ) -> Result<Vec<Atom>, AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_ensure_all_started_call(apps)).await?;
        parse_ensure_all_started_reply(reply, "application:ensure_all_started").map_err(Into::into)
    }

    /// Call `application:ensure_all_started(Applications, Type)`.
    ///
    /// Reference: `lib/kernel/src/application.erl::ensure_all_started/2`
    /// spec, lines 310-314.
    pub async fn ensure_all_started_with_type(
        &self,
        apps: AppsArg,
        restart_type: RestartType,
    ) -> Result<Vec<Atom>, AppRuntimeClientError> {
        let reply = self
            .0
            .run_rpc(encode_ensure_all_started_with_type_call(apps, restart_type))
            .await?;
        parse_ensure_all_started_reply(reply, "application:ensure_all_started/2")
            .map_err(Into::into)
    }

    /// Call `application:ensure_all_started(Applications, Type, Mode)`.
    ///
    /// OTP-26.0+; on an older peer this surfaces as
    /// [`AppRuntimeClientError::BadRpc`] carrying an `undef` exit reason.
    ///
    /// Reference: `lib/kernel/src/application.erl::ensure_all_started/3`
    /// spec, lines 344-349.
    pub async fn ensure_all_started_with_mode(
        &self,
        apps: AppsArg,
        restart_type: RestartType,
        mode: StartMode,
    ) -> Result<Vec<Atom>, AppRuntimeClientError> {
        let reply = self
            .0
            .run_rpc(encode_ensure_all_started_with_mode_call(
                apps,
                restart_type,
                mode,
            ))
            .await?;
        parse_ensure_all_started_reply(reply, "application:ensure_all_started/3")
            .map_err(Into::into)
    }

    // ----- permit -----

    /// Call `application:permit(Application, Permission)`.
    ///
    /// Changes whether `Application` is permitted to run at the current
    /// node. The application must already be loaded (via
    /// [`load`](Self::load)) for this to have effect.
    ///
    /// Reference: `lib/kernel/src/application.erl::permit/2` spec, lines
    /// 659-662.
    pub async fn permit(&self, app: Atom, permission: bool) -> Result<(), AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_permit_call(app, permission)).await?;
        parse_mutation_reply(reply, "application:permit").map_err(Into::into)
    }

    // ----- set_env -----

    /// Call `application:set_env(Config)`.
    ///
    /// Sets the environment for multiple applications in one call.
    ///
    /// Reference: `lib/kernel/src/application.erl::set_env/1` spec, lines
    /// 762-765.
    pub async fn set_env(&self, config: Vec<AppEnv>) -> Result<(), AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_set_env_call(config)).await?;
        parse_ok_reply(reply, "application:set_env").map_err(Into::into)
    }

    /// Call `application:set_env(Config, Opts)`.
    ///
    /// Reference: `lib/kernel/src/application.erl::set_env/2` spec, lines
    /// 799-803.
    pub async fn set_env_with_opts(
        &self,
        config: Vec<AppEnv>,
        opts: SetEnvOpts,
    ) -> Result<(), AppRuntimeClientError> {
        let reply = self
            .0
            .run_rpc(encode_set_env_with_opts_call(config, opts))
            .await?;
        parse_ok_reply(reply, "application:set_env/2").map_err(Into::into)
    }

    /// Call `application:set_env(Application, Par, Val)`.
    ///
    /// Reference: `lib/kernel/src/application.erl::set_env/3` spec, lines
    /// 812-815.
    pub async fn set_env_kv(
        &self,
        app: Atom,
        key: Atom,
        val: Term,
    ) -> Result<(), AppRuntimeClientError> {
        let reply = self
            .0
            .run_rpc(encode_set_env_kv_call(app, key, val))
            .await?;
        parse_ok_reply(reply, "application:set_env/3").map_err(Into::into)
    }

    /// Call `application:set_env(Application, Par, Val, Opts)`.
    ///
    /// Reference: `lib/kernel/src/application.erl::set_env/4` spec, lines
    /// 844-848.
    pub async fn set_env_kv_with_opts(
        &self,
        app: Atom,
        key: Atom,
        val: Term,
        opts: SetEnvOpts,
    ) -> Result<(), AppRuntimeClientError> {
        let reply = self
            .0
            .run_rpc(encode_set_env_kv_with_opts_call(app, key, val, opts))
            .await?;
        parse_ok_reply(reply, "application:set_env/4").map_err(Into::into)
    }

    // ----- unset_env -----

    /// Call `application:unset_env(Application, Par)`.
    ///
    /// Reference: `lib/kernel/src/application.erl::unset_env/2` spec, lines
    /// 858-860.
    pub async fn unset_env(&self, app: Atom, key: Atom) -> Result<(), AppRuntimeClientError> {
        let reply = self.0.run_rpc(encode_unset_env_call(app, key)).await?;
        parse_ok_reply(reply, "application:unset_env").map_err(Into::into)
    }

    /// Call `application:unset_env(Application, Par, Opts)`.
    ///
    /// Reference: `lib/kernel/src/application.erl::unset_env/3` spec, lines
    /// 884-887.
    pub async fn unset_env_with_opts(
        &self,
        app: Atom,
        key: Atom,
        opts: SetEnvOpts,
    ) -> Result<(), AppRuntimeClientError> {
        let reply = self
            .0
            .run_rpc(encode_unset_env_with_opts_call(app, key, opts))
            .await?;
        parse_ok_reply(reply, "application:unset_env/3").map_err(Into::into)
    }
}
