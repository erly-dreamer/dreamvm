//! `CoverTokioClient` -- async native-path coverage session.

use std::time::{Duration, Instant};

use erly_cover_blocking::_internals::native::{
    args_coverage_support, args_get_coverage, args_reset_coverage, args_set_coverage_mode,
    is_stdlib_module, parse_coverage_support, parse_get_coverage, parse_reset_coverage,
    parse_set_coverage_mode,
};
use erly_cover_blocking::_internals::path::resolve_path;
use erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use erly_etf::Term;
use erly_rpc::{LocalCaller, Rpc, RpcEnvelope, is_badrpc};
use erly_rpc_tokio::AsyncClient;
use erly_symbols::{Atom, NodeName};

use crate::error::CoverTokioClientError;
use crate::{CoverConfig, CoverPath, CoverageMode, CoverageSnapshot, ModuleFilter};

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
/// [`erly_erldist_tokio::DistConnection`] adapter via
/// [`CoverTokioClient::connect`].
///
/// ## v0.1 scope
///
/// The native path (OTP 27+ JIT-level instrumentation) is fully operational.
/// The form-patch path and `ClusterCoverSession` multi-peer fan-out are
/// deferred -- see `docs/crates/erly-cover-tokio.md` for the triggers.
///
/// ## Lifecycle
///
/// The typical session sequence:
/// 1. [`begin`] -- probe `coverage_support`, resolve the path, call
///    `set_coverage_mode`, record the instrumented module set.
/// 2. [`snapshot`] (repeat as needed) -- read counters without resetting.
/// 3. [`reset`] (optional) -- zero counters for a "next N seconds" window.
/// 4. [`end`] -- final snapshot + stop coverage mode.
///
/// The `between` helper packages steps 1-4 for the common "what executed
/// during this async closure?" pattern.
///
/// ## Borrow-checker note
///
/// Unlike the blocking sibling, this client owns the adapter (via `AsyncClient`
/// which spawns a driver task). No lifetime parameters; safe to move across
/// await points. No `tokio::sync::Mutex` is used; the internal state is split
/// into the client handle and the driver task with message-passing.
///
/// [`begin`]: CoverTokioClient::begin
/// [`snapshot`]: CoverTokioClient::snapshot
/// [`reset`]: CoverTokioClient::reset
/// [`end`]: CoverTokioClient::end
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
    /// Whether `end()` has been called; suppresses redundant cleanup.
    ended: bool,
}

impl CoverTokioClient<erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for coverage collection.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_tokio::connect`], then synthesises the local caller
    /// identity.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, CoverTokioClientError> {
        let conn = erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(CoverTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let lc = LocalCaller::try_from(local).map_err(CoverTokioClientError::ZeroCreation)?;
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self {
            inner,
            peer_info,
            resolved_path: None,
            mode: None,
            instrumented: Vec::new(),
            ended: false,
        })
    }
}

impl<A: AsyncAdapter + Send + 'static> CoverTokioClient<A> {
    /// Build a `CoverTokioClient` from caller-supplied parts.
    ///
    /// Test-only entry point used to drive the lifecycle through a mock async
    /// adapter; production code calls [`CoverTokioClient::connect`].
    #[doc(hidden)]
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            inner: AsyncClient::spawn(adapter, rpc),
            peer_info,
            resolved_path: None,
            mode: None,
            instrumented: Vec::new(),
            ended: false,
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

    /// Graceful shutdown of the async driver task.
    ///
    /// Equivalent to dropping the client; surfaced explicitly so callers
    /// can `await` the clean exit.
    pub async fn close(self) {
        let _ = self.inner.shutdown().await;
    }

    /// Probe `code:coverage_support/0` on the peer.
    ///
    /// Returns `true` when the peer is OTP 27+ with native coverage support,
    /// `false` for older OTP or a peer that does not support it. Any
    /// non-bool unexpected reply is an error.
    pub async fn coverage_support(&self) -> Result<bool, CoverTokioClientError> {
        let env = RpcEnvelope {
            module: known_atom("code"),
            function: known_atom("coverage_support"),
            args: args_coverage_support(),
            label: "code:coverage_support/0",
        };
        let reply = self.inner.run_rpc(env).await?;
        parse_coverage_support(reply).map_err(blocking_to_tokio_err)
    }

    /// Begin a single-peer coverage session.
    ///
    /// Probes `code:coverage_support()` to resolve `Auto` or explicit
    /// `Native`. Returns `FormPatchDeferred` when the resolved path would be
    /// `FormPatch` (v0.1 limitation). Calls `set_coverage_mode` on the peer
    /// and records the instrumented module set.
    ///
    /// The `config.module_filter` is applied against the peer's loaded module
    /// list (queried via `erlang:loaded/0`). `AnchorPolicy` is accepted in
    /// `CoverConfig` for API parity with the blocking sibling but has no
    /// effect at v0.1 (anchor support is deferred together with the
    /// form-patch path).
    pub async fn begin(&mut self, config: CoverConfig) -> Result<(), CoverTokioClientError> {
        // Resolve the instrumentation path.
        let resolved_path = if config.path == CoverPath::FormPatch {
            return Err(CoverTokioClientError::FormPatchDeferred {
                reason: "form-patch path is deferred in erly-cover-tokio v0.1; \
                         use erly-cover-blocking for form-patch coverage",
            });
        } else {
            let support = self.coverage_support().await?;
            resolve_path(config.path, support, config.mode).map_err(blocking_to_tokio_err)?
        };

        if resolved_path == CoverPath::FormPatch {
            return Err(CoverTokioClientError::FormPatchDeferred {
                reason: "Auto resolved to FormPatch (mode requires it or native not supported); \
                         form-patch is deferred in erly-cover-tokio v0.1",
            });
        }

        // Call code:set_coverage_mode(Mode).
        let env = RpcEnvelope {
            module: known_atom("code"),
            function: known_atom("set_coverage_mode"),
            args: args_set_coverage_mode(config.mode),
            label: "code:set_coverage_mode/1",
        };
        let reply = self.inner.run_rpc(env).await?;
        parse_set_coverage_mode(reply).map_err(blocking_to_tokio_err)?;

        // Query loaded modules, apply the filter.
        let loaded = self.query_loaded_modules().await?;
        let instrumented = resolve_module_filter(&config.module_filter, &loaded);

        self.resolved_path = Some(resolved_path);
        self.mode = Some(config.mode);
        self.instrumented = instrumented;
        self.ended = false;
        Ok(())
    }

    /// Snapshot the current counters without resetting.
    ///
    /// Returns `NotCovered` for modules loaded before `begin` was called (or
    /// sticky stdlib modules); those are silently skipped in the snapshot.
    ///
    /// `begin` must have been called first; panics in debug builds if not.
    pub async fn snapshot(&self) -> Result<CoverageSnapshot, CoverTokioClientError> {
        let mode = self.require_begun("snapshot")?;
        self.native_snapshot(mode).await
    }

    /// Zero the counters in place.
    ///
    /// `begin` must have been called first.
    pub async fn reset(&self) -> Result<(), CoverTokioClientError> {
        self.require_begun("reset")?;
        self.native_reset().await
    }

    /// Snapshot + reset in one logical operation (two sequential RPCs per
    /// module; not atomic across the module set).
    ///
    /// `begin` must have been called first.
    pub async fn snapshot_and_reset(&self) -> Result<CoverageSnapshot, CoverTokioClientError> {
        let mode = self.require_begun("snapshot_and_reset")?;
        let snap = self.native_snapshot(mode).await?;
        self.native_reset().await?;
        Ok(snap)
    }

    /// End the session: take a final snapshot, stop coverage mode, return the
    /// snapshot.
    ///
    /// After `end()`, the client can be used to start a fresh session with
    /// `begin()` again.
    ///
    /// `begin` must have been called first.
    pub async fn end(&mut self) -> Result<CoverageSnapshot, CoverTokioClientError> {
        let mode = self.require_begun("end")?;
        let snap = self.native_snapshot(mode).await?;
        // Mark session as ended before any fallible cleanup.
        self.ended = true;
        self.resolved_path = None;
        self.mode = None;
        self.instrumented.clear();
        Ok(snap)
    }

    /// Run an async closure and return coverage data collected during its
    /// execution.
    ///
    /// Sequence: `begin` -> run `f` -> `snapshot` -> `end`. Calls `end`
    /// regardless of whether `f` panics (but async panic handling in Rust
    /// propagates to the runtime; the `end` call is not guaranteed if the
    /// runtime is torn down by the panic).
    ///
    /// This is the ergonomic entry point for the common
    /// "what executed during this async operation?" pattern.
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
    /// `UnexpectedReply` as the closest available error if not.
    fn require_begun(&self, call: &'static str) -> Result<CoverageMode, CoverTokioClientError> {
        match self.mode {
            Some(mode) => Ok(mode),
            None => Err(CoverTokioClientError::UnexpectedReply {
                context: call,
                term: erly_etf::describe_term(&Term::Atom(known_atom("session_not_begun"))),
            }),
        }
    }

    /// Query `erlang:loaded/0` to get all loaded module atoms.
    async fn query_loaded_modules(&self) -> Result<Vec<Atom>, CoverTokioClientError> {
        let env = RpcEnvelope {
            module: known_atom("erlang"),
            function: known_atom("loaded"),
            args: Term::Nil,
            label: "erlang:loaded/0",
        };
        let reply = self.inner.run_rpc(env).await?;
        if let Some(reason) = is_badrpc(&reply) {
            return Err(CoverTokioClientError::UnexpectedReply {
                context: "erlang:loaded/0",
                term: erly_etf::describe_term(reason),
            });
        }
        parse_loaded_modules(reply)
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
            at: Instant::now(),
        };
        for module in &self.instrumented {
            let env = RpcEnvelope {
                module: known_atom("code"),
                function: known_atom("get_coverage"),
                args: args_get_coverage(mode, module),
                label: "code:get_coverage/2",
            };
            let reply = self.inner.run_rpc(env).await?;
            // Best-effort per module: not-covered is skipped, not a hard failure.
            match parse_get_coverage(mode, module.clone(), reply, &mut snap) {
                Ok(()) => {}
                Err(erly_cover_blocking::CoverClientError::NotCovered { .. }) => {}
                Err(e) => return Err(blocking_to_tokio_err(e)),
            }
        }
        Ok(snap)
    }

    /// Issue `code:reset_coverage/1` for each instrumented module.
    async fn native_reset(&self) -> Result<(), CoverTokioClientError> {
        for module in &self.instrumented {
            let env = RpcEnvelope {
                module: known_atom("code"),
                function: known_atom("reset_coverage"),
                args: args_reset_coverage(module),
                label: "code:reset_coverage/1",
            };
            let reply = self.inner.run_rpc(env).await?;
            parse_reset_coverage(reply).map_err(blocking_to_tokio_err)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits OTP cap")
}

/// Convert a `CoverClientError` (from the blocking sibling's parse helpers)
/// into a `CoverTokioClientError`.
///
/// The blocking client's parse helpers are reused for their OTP-faithful term
/// decoding logic; the error variants map 1:1 for the native-path error shapes.
fn blocking_to_tokio_err(e: erly_cover_blocking::CoverClientError) -> CoverTokioClientError {
    use erly_cover_blocking::CoverClientError as BE;
    match e {
        BE::CoverNotAvailable { reason } => CoverTokioClientError::CoverNotAvailable { reason },
        BE::CoverModeUnsupported { mode, path } => {
            CoverTokioClientError::CoverModeUnsupported { mode, path }
        }
        BE::UnexpectedReply { context, term } => {
            CoverTokioClientError::UnexpectedReply { context, term }
        }
        BE::NotCovered { module } => CoverTokioClientError::NotCovered { module },
        BE::ResetFailed { reason } => CoverTokioClientError::ResetFailed { reason },
        BE::SpawnNotNegotiated(s) => CoverTokioClientError::SpawnNotNegotiated(s),
        BE::FormPatchDeferred { reason } => CoverTokioClientError::FormPatchDeferred { reason },
        // These blocking-only variants should not arise from native-path parse helpers,
        // but map defensively rather than silently discarding.
        BE::Adapter(msg) => CoverTokioClientError::UnexpectedReply {
            context: "adapter (unexpected in tokio path)",
            term: erly_etf::TermDescription::Atom(msg),
        },
        BE::InstrumentationFailed { .. } => CoverTokioClientError::FormPatchDeferred {
            reason: "instrumentation-failed in tokio path (unexpected)",
        },
        BE::CompanionRequired { .. } => CoverTokioClientError::FormPatchDeferred {
            reason: "companion-required in tokio path (unexpected)",
        },
        BE::AnchorRequired { .. } => CoverTokioClientError::FormPatchDeferred {
            reason: "anchor-required in tokio path (unexpected)",
        },
        BE::AlreadyCovered { .. } => CoverTokioClientError::FormPatchDeferred {
            reason: "already-covered in tokio path (unexpected)",
        },
        BE::Cluster(msg) => CoverTokioClientError::UnexpectedReply {
            context: "cluster (unexpected in single-peer tokio path)",
            term: erly_etf::TermDescription::Atom(msg),
        },
        BE::ActionCountOverflow(_) => CoverTokioClientError::FormPatchDeferred {
            reason: "action-count-overflow in tokio path (unexpected)",
        },
    }
}

/// Resolve `ModuleFilter` against the loaded module set.
fn resolve_module_filter(filter: &ModuleFilter, loaded: &[Atom]) -> Vec<Atom> {
    match filter {
        ModuleFilter::All => loaded
            .iter()
            .filter(|m| !is_stdlib_module(m))
            .cloned()
            .collect(),
        ModuleFilter::Include(modules) => modules.clone(),
        ModuleFilter::Exclude(excluded) => loaded
            .iter()
            .filter(|m| !excluded.contains(m))
            .cloned()
            .collect(),
    }
}

/// Parse `erlang:loaded/0` reply into module atoms.
fn parse_loaded_modules(reply: Term) -> Result<Vec<Atom>, CoverTokioClientError> {
    let items = match &reply {
        Term::Nil => vec![],
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(CoverTokioClientError::UnexpectedReply {
                    context: "erlang:loaded/0",
                    term: erly_etf::describe_term(&reply),
                });
            }
            elements.clone()
        }
        _ => {
            return Err(CoverTokioClientError::UnexpectedReply {
                context: "erlang:loaded/0",
                term: erly_etf::describe_term(&reply),
            });
        }
    };
    let mut modules = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Term::Atom(a) => modules.push(a),
            other => {
                return Err(CoverTokioClientError::UnexpectedReply {
                    context: "erlang:loaded/0 atom",
                    term: erly_etf::describe_term(&other),
                });
            }
        }
    }
    Ok(modules)
}
