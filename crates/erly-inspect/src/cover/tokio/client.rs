//! `CoverTokioClient` -- async native-path coverage session.

use std::collections::HashSet;
use std::time::{Duration, SystemTime};

use crate::cover::blocking::_internals::native::{
    args_coverage_support, args_get_coverage, args_reset_coverage, args_set_coverage_mode,
    args_set_coverage_mode_none, is_instrumentation_invariant_skip, is_stdlib_module,
    parse_coverage_support, parse_get_coverage,
    parse_loaded_modules as blocking_parse_loaded_modules, parse_reset_coverage,
    parse_set_coverage_mode,
};
use crate::cover::blocking::_internals::path::resolve_path;
use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, Rpc, RpcEnvelope, take_badrpc_reason};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName};

use crate::cover::tokio::error::CoverTokioClientError;
use crate::cover::tokio::{CoverConfig, CoverPath, CoverageMode, CoverageSnapshot, ModuleFilter};

/// Match the async RPC driver's bounded command channel so a large module set
/// pipelines network round trips without making every module pending at once.
const MAX_IN_FLIGHT_MODULE_RPCS: usize = 64;

// ---------------------------------------------------------------------------
// CoverTokioClient
// ---------------------------------------------------------------------------

/// An async connection to a remote BEAM node for native-path code coverage
/// via `code:set_coverage_mode/1`, `code:get_coverage/2`,
/// `code:reset_coverage/1`, and `code:coverage_support/0`.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed coverage session surface. Generic over the control-plane adapter so
/// tests can substitute a recording mock; production code uses the default
/// [`erly_dist::tokio::DistConnection`] adapter via
/// [`CoverTokioClient::connect`].
///
/// ## Lifecycle
///
/// The typical session sequence:
/// 1. [`begin`] probes `coverage_support`, resolves the path, records the
///    filtered loaded-module roster, and calls `set_coverage_mode`.
/// 2. [`snapshot`] (repeat as needed) -- read counters without resetting.
/// 3. [`reset`] (optional) -- zero counters for a "next N seconds" window.
/// 4. [`end`] -- final snapshot + stop coverage mode.
///
/// The [`between`] helper packages steps 1-4 for the common "what executed
/// during this async closure?" pattern.
///
/// ## Ownership
///
/// This client owns the adapter (via `AsyncClient`, which spawns a driver
/// task). There are no lifetime parameters and the handle is safe to move
/// across await points. No `tokio::sync::Mutex` is used; the internal state
/// is split between the client handle and the driver task with
/// message-passing.
///
/// [`begin`]: CoverTokioClient::begin
/// [`snapshot`]: CoverTokioClient::snapshot
/// [`reset`]: CoverTokioClient::reset
/// [`end`]: CoverTokioClient::end
/// [`between`]: CoverTokioClient::between
pub struct CoverTokioClient<A: AsyncAdapter + Send + 'static> {
    inner: AsyncClient<A, CoverTokioClientError>,
    peer_info: PeerInfo,
    /// The resolved instrumentation path (set on `begin`; `None` before `begin`
    /// is called).
    resolved_path: Option<CoverPath>,
    /// Coverage mode in effect.
    mode: Option<CoverageMode>,
    /// Modules instrumented by this session; used for cleanup.
    instrumented: Vec<Atom>,
}

impl CoverTokioClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for coverage collection.
    ///
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::tokio::connect`].
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, CoverTokioClientError> {
        let lc = LocalCaller::try_from(local).map_err(CoverTokioClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(CoverTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self {
            inner,
            peer_info,
            resolved_path: None,
            mode: None,
            instrumented: Vec::new(),
        })
    }
}

impl<A: AsyncAdapter + Send + 'static> CoverTokioClient<A> {
    /// Build a `CoverTokioClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across multiple BIF
    /// families or wiring a non-default transport (TLS, bespoke). Bypasses
    /// [`CoverTokioClient::connect`] when the caller already holds an
    /// authenticated `(adapter, rpc, peer_info)` triple: chain several
    /// client constructors on a single connection without re-running EPMD
    /// lookup + dist handshake. Also the entry point tests use to drive
    /// the lifecycle through a recording
    /// `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            inner: AsyncClient::spawn(adapter, rpc),
            peer_info,
            resolved_path: None,
            mode: None,
            instrumented: Vec::new(),
        }
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`CoverTokioClientError::RpcTimeout`]).
    /// Defaults to 5s.
    pub fn rpc_timeout(&self) -> Duration {
        self.inner.rpc_timeout()
    }

    /// Set the per-call RPC timeout. Applies to every subsequent query on
    /// this client.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.inner.set_rpc_timeout(timeout);
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// The resolved instrumentation path for the current session.
    ///
    /// After a successful [`begin`], returns [`CoverPath::Native`]: this
    /// crate only drives the native path. Before `begin` is called (or after
    /// `end` clears the session state), returns [`CoverPath::Auto`] as the
    /// unresolved-path sentinel. A `begin` that would resolve to
    /// [`CoverPath::FormPatch`] fails with
    /// [`CoverTokioClientError::FormPatchDeferred`] instead.
    ///
    /// [`begin`]: CoverTokioClient::begin
    pub fn path(&self) -> CoverPath {
        self.resolved_path.unwrap_or(CoverPath::Auto)
    }

    /// Graceful shutdown of the async driver task.
    ///
    /// Explicit close awaits the driver task exit and returns a typed
    /// [`ShutdownResult`] so callers can observe whether the driver task
    /// exited cleanly (`clean: true`) or panicked (`clean: false`). Dropping
    /// the client fires shutdown asynchronously without surfacing the
    /// outcome. Callers who do not care can use
    /// `let _ = client.close().await`.
    pub async fn close(self) -> ShutdownResult {
        self.inner.shutdown().await
    }

    /// Probe `code:coverage_support/0` on the peer.
    ///
    /// Returns the peer's literal capability answer: `true` when that OTP
    /// build supports native coverage, `false` when it does not. This is
    /// not a version probe (an OTP 27+ peer whose build lacks coverage
    /// support answers `false`); a `{badrpc, {'EXIT', {undef, _}}}` reply
    /// surfaces as [`CoverTokioClientError::CoverageSupportUndef`]. Any
    /// other unexpected reply is an error.
    pub async fn coverage_support(&self) -> Result<bool, CoverTokioClientError> {
        let env = RpcEnvelope {
            module: Atom::known("code"),
            function: Atom::known("coverage_support"),
            args: args_coverage_support(),
            label: "code:coverage_support/0",
        };
        let reply = self.inner.run_rpc(env).await?;
        parse_coverage_support(reply).map_err(blocking_to_tokio_err)
    }

    /// Begin a single-peer coverage session.
    ///
    /// Returns [`CoverTokioClientError::SessionAlreadyBegun`] without
    /// issuing any RPC when a session is already active: the active
    /// session owns the peer's coverage mode and the recorded roster,
    /// and a second `begin` would replace both without collecting the
    /// first session's final snapshot. Call [`end`](Self::end) first.
    ///
    /// Probes `code:coverage_support()` to resolve [`CoverPath::Auto`] or an
    /// explicit [`CoverPath::Native`]. Returns
    /// [`CoverTokioClientError::FormPatchDeferred`] when the resolved path
    /// would be [`CoverPath::FormPatch`] (this crate drives the native path
    /// only; use `erly_inspect::cover::blocking` for form-patch coverage).
    /// The filtered loaded inventory is queried via `erlang:loaded/0`
    /// *before* the mode write: that query is fallible, and failing it
    /// after `code:set_coverage_mode/1` had already changed the peer's
    /// future-load default would strand the setting with no recorded
    /// session to clean up. On success, `set_coverage_mode` runs on the
    /// peer and the filtered inventory is recorded as the query roster.
    /// That roster is the set of modules later snapshots and resets are
    /// driven against; it is not a verified instrumented set.
    /// `code:set_coverage_mode/1` only sets the peer's future-load
    /// default, so a member loaded before the mode was set becomes
    /// instrumented when it is reloaded. The peer reports coverage for a
    /// member only when its loaded code supports the requested level
    /// (`erl_bif_coverage.c` raises badarg otherwise); the snapshot
    /// reports per-module reality and skips such modules.
    ///
    /// The `config.module_filter` is applied against the peer's loaded module
    /// list (queried via `erlang:loaded/0`). `AnchorPolicy` is accepted in
    /// [`CoverConfig`] for API parity with the blocking sibling but has no
    /// effect on the native path: stopping coverage mode on the peer in
    /// [`CoverTokioClient::end`] is sufficient cleanup because the native
    /// path holds no per-module state worth anchoring.
    pub async fn begin(&mut self, config: CoverConfig) -> Result<(), CoverTokioClientError> {
        // Reject a second begin before any RPC: the active session owns
        // the recorded mode and roster, and replacing them would skip the
        // earlier session's final snapshot.
        if self.mode.is_some() {
            return Err(CoverTokioClientError::SessionAlreadyBegun { call: "begin" });
        }

        // Resolve the instrumentation path.
        let resolved_path = if config.path == CoverPath::FormPatch {
            return Err(CoverTokioClientError::FormPatchDeferred {
                reason: "form-patch path is deferred in erly-inspect's tokio cover client; \
                         use erly_inspect::cover::blocking for form-patch coverage",
            });
        } else {
            let support = self.coverage_support().await?;
            resolve_path(config.path, support, config.mode).map_err(blocking_to_tokio_err)?
        };

        if resolved_path == CoverPath::FormPatch {
            return Err(CoverTokioClientError::FormPatchDeferred {
                reason: "Auto resolved to FormPatch (mode requires it or native not supported); \
                         form-patch is deferred in erly-inspect's tokio cover client",
            });
        }

        // Query the loaded-module roster and apply the filter before the
        // mode write: this query is fallible, and failing it after
        // `set_coverage_mode` changed the peer's default would strand the
        // setting with no recorded session to clean up (the same
        // roster-first order the blocking sibling uses).
        let loaded = self.query_loaded_modules().await?;
        let instrumented = resolve_module_filter(&config.module_filter, &loaded);

        // Call code:set_coverage_mode(Mode).
        let env = RpcEnvelope {
            module: Atom::known("code"),
            function: Atom::known("set_coverage_mode"),
            args: args_set_coverage_mode(config.mode),
            label: "code:set_coverage_mode/1",
        };
        let reply = self.inner.run_rpc(env).await?;
        parse_set_coverage_mode(reply).map_err(blocking_to_tokio_err)?;

        self.resolved_path = Some(resolved_path);
        self.mode = Some(config.mode);
        self.instrumented = instrumented;
        Ok(())
    }

    /// Snapshot the current counters without resetting.
    ///
    /// Returns [`SessionNotBegun`] if `begin` has not been called. A module
    /// whose loaded code does not support the requested level (loaded before
    /// `begin`, or sticky stdlib) returns `NotCovered` from the peer and is
    /// silently skipped from the snapshot (best-effort per module).
    ///
    /// [`SessionNotBegun`]: CoverTokioClientError::SessionNotBegun
    pub async fn snapshot(&self) -> Result<CoverageSnapshot, CoverTokioClientError> {
        let mode = self.require_begun("snapshot")?;
        self.native_snapshot(mode).await
    }

    /// Zero the counters in place.
    ///
    /// Returns [`SessionNotBegun`] if `begin` has not been called.
    ///
    /// [`SessionNotBegun`]: CoverTokioClientError::SessionNotBegun
    pub async fn reset(&self) -> Result<(), CoverTokioClientError> {
        self.require_begun("reset")?;
        let modules = self.instrumented.clone();
        self.native_reset(&modules).await
    }

    /// Snapshot + reset in one logical operation. Each phase pipelines a
    /// bounded number of per-module RPCs; the snapshot phase completes before
    /// the reset phase begins, so the operation is not atomic across the
    /// module set.
    ///
    /// The native reset targets exactly the modules the snapshot reported:
    /// `code:reset_coverage/1` raises badarg for a module not covered on
    /// the peer (`lib/kernel/src/code.erl` reset contract), so replaying
    /// the full pre-instrumentation inventory (which the snapshot phase
    /// may have narrowed by skipping `NotCovered` modules) would fail on
    /// entries the peer never covered.
    ///
    /// Returns [`SessionNotBegun`] if `begin` has not been called.
    ///
    /// [`SessionNotBegun`]: CoverTokioClientError::SessionNotBegun
    pub async fn snapshot_and_reset(&self) -> Result<CoverageSnapshot, CoverTokioClientError> {
        let mode = self.require_begun("snapshot_and_reset")?;
        let snap = self.native_snapshot(mode).await?;
        let snap_modules: Vec<Atom> = snap.modules.iter().map(|m| m.module.clone()).collect();
        self.native_reset(&snap_modules).await?;
        Ok(snap)
    }

    /// End the session: take a final snapshot, set the peer's coverage
    /// mode to `none`, and return the snapshot.
    ///
    /// Issues `code:set_coverage_mode(none)` on the peer so subsequently
    /// loaded modules are no longer instrumented (already-loaded
    /// instrumented modules keep their instrumentation and counters until
    /// reloaded). This sets mode `none` unconditionally; it does not
    /// restore whatever mode was configured before the session began. If
    /// that RPC fails, the error is returned and local state
    /// is NOT cleared (the session can be retried). On success, the session
    /// state is cleared and the client can be reused for a fresh `begin()`.
    ///
    /// Returns [`SessionNotBegun`] if `begin` has not been called.
    ///
    /// [`SessionNotBegun`]: CoverTokioClientError::SessionNotBegun
    pub async fn end(&mut self) -> Result<CoverageSnapshot, CoverTokioClientError> {
        let mode = self.require_begun("end")?;
        let snap = self.native_snapshot(mode).await?;
        // Set the peer's coverage mode to `none` before clearing local
        // state so subsequent code loads are not instrumented.
        let stop_env = RpcEnvelope {
            module: Atom::known("code"),
            function: Atom::known("set_coverage_mode"),
            args: args_set_coverage_mode_none(),
            label: "code:set_coverage_mode/1 (none)",
        };
        let stop_reply = self.inner.run_rpc(stop_env).await?;
        parse_set_coverage_mode(stop_reply).map_err(blocking_to_tokio_err)?;
        // Clear local state only after successful peer cleanup.
        self.resolved_path = None;
        self.mode = None;
        self.instrumented.clear();
        Ok(snap)
    }

    /// Convenience wrapper: `begin` -> run `f` -> `end`, returning the
    /// closure result and the final snapshot.
    ///
    /// This is the ergonomic entry point for the common
    /// "what executed during this async operation?" pattern.
    ///
    /// # Panics
    ///
    /// This method does not panic itself, but if `f()` panics, the panic
    /// propagates and `end` is not run. The session stays active: the
    /// peer's coverage mode is still set and `begin` would refuse a
    /// replacement with `SessionAlreadyBegun`. Recover by calling
    /// [`end`](Self::end) on this client, which collects the final
    /// snapshot and stops the peer's coverage mode; only a peer restart
    /// is needed if `end` itself cannot reach the peer. Wrap `f` in
    /// `AssertUnwindSafe` plus a drop guard if you need panic-safe
    /// cleanup.
    pub async fn between<F, Fut, R>(
        &mut self,
        config: CoverConfig,
        f: F,
    ) -> Result<(R, CoverageSnapshot), CoverTokioClientError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = R>,
    {
        self.begin(config).await?;
        let result = f().await;
        let snap = self.end().await?;
        Ok((result, snap))
    }

    // -------------------------------------------------------------------------
    // Internal helpers
    // -------------------------------------------------------------------------

    /// Verify a session is active. Returns the mode on success or
    /// `SessionNotBegun` if `begin` has not been called yet.
    fn require_begun(&self, call: &'static str) -> Result<CoverageMode, CoverTokioClientError> {
        match self.mode {
            Some(mode) => Ok(mode),
            None => Err(CoverTokioClientError::SessionNotBegun { call }),
        }
    }

    /// Query `erlang:loaded/0` to get all loaded module atoms.
    async fn query_loaded_modules(&self) -> Result<Vec<Atom>, CoverTokioClientError> {
        let env = RpcEnvelope {
            module: Atom::known("erlang"),
            function: Atom::known("loaded"),
            args: Term::Nil,
            label: "erlang:loaded/0",
        };
        let mut reply = self.inner.run_rpc(env).await?;
        if let Some(reason) = take_badrpc_reason(&mut reply) {
            return Err(CoverTokioClientError::BadRpc {
                call: "erlang:loaded/0",
                reason: Box::new(reason),
            });
        }
        blocking_parse_loaded_modules(reply).map_err(blocking_to_tokio_err)
    }

    /// Issue `code:get_coverage/2` for each instrumented module and collect
    /// the results into a snapshot.
    // erly-no-badrpc-check: the match arms here are on the Result from
    // parse_get_coverage (same-workspace native.rs), not on a raw RPC reply
    // Term. parse_get_coverage discriminates the {badrpc, _} envelope
    // internally.
    async fn native_snapshot(
        &self,
        mode: CoverageMode,
    ) -> Result<CoverageSnapshot, CoverTokioClientError> {
        let mut snap = CoverageSnapshot {
            modules: Vec::new(),
            mode,
            path_used: CoverPath::Native,
            at: SystemTime::now(),
        };
        let results = join_bounded(
            self.instrumented.iter().map(|module| {
                Box::pin(async move {
                    let env = RpcEnvelope {
                        module: Atom::known("code"),
                        function: Atom::known("get_coverage"),
                        args: args_get_coverage(mode, module),
                        label: "code:get_coverage/2",
                    };
                    self.inner.run_rpc(env).await.map(|reply| (module, reply))
                })
                    as std::pin::Pin<Box<dyn std::future::Future<Output = _> + Send + '_>>
            }),
            MAX_IN_FLIGHT_MODULE_RPCS,
        )
        .await;

        for result in results {
            let (module, reply): (&Atom, Term) = result?;
            // Best-effort per module: not-covered is skipped, not a hard failure.
            match parse_get_coverage(mode, module.clone(), reply, &mut snap) {
                Ok(()) => {}
                Err(crate::cover::blocking::CoverClientError::NotCovered { .. }) => {}
                Err(e) => return Err(blocking_to_tokio_err(e)),
            }
        }
        Ok(snap)
    }

    /// Issue `code:reset_coverage/1` for each listed module.
    async fn native_reset(&self, modules: &[Atom]) -> Result<(), CoverTokioClientError> {
        let results = join_bounded(
            modules.iter().map(|module| {
                Box::pin(async move {
                    let env = RpcEnvelope {
                        module: Atom::known("code"),
                        function: Atom::known("reset_coverage"),
                        args: args_reset_coverage(module),
                        label: "code:reset_coverage/1",
                    };
                    self.inner.run_rpc(env).await
                })
                    as std::pin::Pin<Box<dyn std::future::Future<Output = _> + Send + '_>>
            }),
            MAX_IN_FLIGHT_MODULE_RPCS,
        )
        .await;

        for result in results {
            let reply: Term = result?;
            parse_reset_coverage(reply).map_err(blocking_to_tokio_err)?;
        }
        Ok(())
    }
}

async fn join_bounded<'a, T>(
    futs: impl IntoIterator<Item = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>>,
    max_in_flight: usize,
) -> Vec<T> {
    let mut pending = futs.into_iter();
    let mut active: Vec<
        Option<std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>>,
    > = Vec::new();
    let mut out = Vec::new();
    for _ in 0..max_in_flight {
        match pending.next() {
            Some(f) => active.push(Some(f)),
            None => break,
        }
    }
    while active.iter().any(Option::is_some) {
        let ready = std::future::poll_fn(|cx| {
            let mut results = Vec::new();
            for (idx, slot) in active.iter_mut().enumerate() {
                if let Some(fut) = slot.as_mut()
                    && let std::task::Poll::Ready(val) = fut.as_mut().poll(cx)
                {
                    *slot = None;
                    results.push((idx, val));
                }
            }
            if results.is_empty() {
                std::task::Poll::Pending
            } else {
                std::task::Poll::Ready(results)
            }
        })
        .await;
        for (idx, val) in ready {
            out.push(val);
            if let Some(next) = pending.next() {
                active[idx] = Some(next);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Convert a `CoverClientError` (from the blocking sibling's parse helpers)
/// into a `CoverTokioClientError`.
///
/// The blocking client's parse helpers are reused for their OTP term decoding
/// logic; the error variants map 1:1 for the native-path error shapes.
fn blocking_to_tokio_err(e: crate::cover::blocking::CoverClientError) -> CoverTokioClientError {
    use crate::cover::blocking::CoverClientError as BE;
    match e {
        BE::CoverNotAvailable { reason } => CoverTokioClientError::CoverNotAvailable { reason },
        BE::CoverModeUnsupported { mode, path } => {
            CoverTokioClientError::CoverModeUnsupported { mode, path }
        }
        BE::BadRpc { call, reason } => CoverTokioClientError::BadRpc { call, reason },
        BE::UnexpectedReply { context, term } => {
            CoverTokioClientError::UnexpectedReply { context, term }
        }
        BE::NotCovered { module } => CoverTokioClientError::NotCovered { module },
        BE::SpawnNotNegotiated(s) => CoverTokioClientError::SpawnNotNegotiated(s),
        BE::FormPatchDeferred { reason } => CoverTokioClientError::FormPatchDeferred { reason },
        BE::CoverageSupportUndef => CoverTokioClientError::CoverageSupportUndef,
        // These blocking-only variants should not arise from native-path parse helpers
        // (they are specific to the form-patch / anchor code paths), but map to Backend
        // to preserve the typed source for downcasting rather than discarding the
        // information or conflating them with FormPatchDeferred.
        BE::InstrumentationFailed { .. }
        | BE::CompanionRequired { .. }
        | BE::AnchorRequired { .. }
        | BE::AlreadyCovered { .. }
        | BE::LoadedCodeDiffers { .. }
        | BE::InstrumentationUncertain { .. }
        | BE::ActionCountOverflow(_) => CoverTokioClientError::Backend {
            source: Box::new(e),
        },
        // Typed anchor-cleanup outcomes: preserve them as boxed sources so
        // the disposition (failed actions vs still running vs companion
        // rejection with its reason) is not lost.
        BE::CleanupFailed { .. }
        | BE::CleanupTimeoutStillRunning { .. }
        | BE::AnchorOperationFailed { .. } => CoverTokioClientError::Backend {
            source: Box::new(e),
        },
        BE::Adapter { source } => CoverTokioClientError::Backend { source },
        BE::Cluster { source } => CoverTokioClientError::Backend { source },
        // Local timeout and channel-close outcomes carry no reply term, so
        // they are preserved as boxed sources rather than flattened into a
        // reply-shape error.
        BE::Timeout { .. } | BE::NodeDown { .. } => CoverTokioClientError::Backend {
            source: Box::new(e),
        },
    }
}

/// Resolve `ModuleFilter` against the loaded module set.
fn resolve_module_filter(filter: &ModuleFilter, loaded: &[Atom]) -> Vec<Atom> {
    match filter {
        ModuleFilter::All => loaded
            .iter()
            .filter(|m| !is_stdlib_module(m)) // already excludes cover_* prefix
            .cloned()
            .collect(),
        ModuleFilter::Include(modules) => modules
            .iter()
            .filter(|m| !is_instrumentation_invariant_skip(m))
            .cloned()
            .collect(),
        ModuleFilter::Exclude(excluded) => {
            let excluded: HashSet<&Atom> = excluded.iter().collect();
            loaded
                .iter()
                .filter(|m| !excluded.contains(m) && !is_instrumentation_invariant_skip(m))
                .cloned()
                .collect()
        }
    }
}
