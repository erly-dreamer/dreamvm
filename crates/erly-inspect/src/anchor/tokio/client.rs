//! `AsyncAnchorClient`: async peer-side cleanup-on-disconnect handle.
//!
//! Owns the peer-side anchor pid (set after `install`), wraps an
//! [`AsyncClient`] for the dist adapter, and exposes async methods that
//! mirror the blocking [`crate::anchor::Anchor`] surface.
//!
//! ## Wire encoding
//!
//! Argument encoding reuses the re-exported helpers from `erly_anchor`:
//! [`args_cleanup_anchor`] and [`args_update_anchor`] are available via the
//! crate's public API. For the other calls (install, ping, dismiss, load,
//! version, otp_release) we build the `RpcEnvelope` inline: the shapes are
//! trivial and the encoding module is not exposed as a public `_internals`
//! surface in `erly_inspect::anchor`.
//!
//! ## Install and orphan semantics
//!
//! The install flow is driven step-by-step using individual `run_rpc` calls.
//! The mid-install orphan scenario (companion spawned but reply lost) uses
//! a separate `run_rpc_with_timeout` call for the `install_anchor` RPC and
//! maps `NodeDown` to
//! [`AnchorTokioClientError::OrphanedInstall { DisconnectFired }`] and
//! `RpcTimeout` to `OrphanedInstall { Unknown }`. `DriverGone` propagates
//! unchanged: the request may never have entered the driver task, so no
//! orphan is claimed. All other install steps are clean-failure (no
//! peer-side state was created).

use std::time::Duration;

use crate::anchor::error::{CompanionError, OrphanState};
use crate::anchor::{
    CleanupAction, MIN_COMPANION_VERSION, args_cleanup_anchor, args_update_anchor,
    min_cleanup_timeout,
};
use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, Rpc, RpcEnvelope, is_badrpc};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};

use crate::anchor::tokio::decoding::{
    decode_cleanup_anchor, decode_dismiss_anchor, decode_install_anchor, decode_load_binary,
    decode_otp_release, decode_ping_anchor, decode_update_anchor, decode_version,
};
use crate::anchor::tokio::error::AnchorTokioClientError;

// ---------------------------------------------------------------------------
// AsyncAnchorClient
// ---------------------------------------------------------------------------

/// An async connection to a remote BEAM node for peer-side
/// cleanup-on-disconnect management.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed anchor session surface. Generic over the control-plane adapter so
/// tests can substitute a recording mock; production code uses the default
/// [`erly_dist::tokio::DistConnection`] adapter via
/// [`AsyncAnchorClient::connect`].
///
/// ## Lifecycle
///
/// 1. [`connect`](Self::connect): handshake, then the async driver task is
///    spawned.
/// 2. [`install`](Self::install): load the companion and spawn the peer-side
///    process.
/// 3. [`ping`](Self::ping) / [`update`](Self::update): liveness checks and
///    action-list updates.
/// 4. [`cleanup_now`](Self::cleanup_now) or [`dismiss`](Self::dismiss):
///    explicit teardown; both consume the client.
/// 5. [`close`](Self::close): graceful driver shutdown.
///
/// Unlike [`crate::anchor::Anchor`], this client owns the underlying adapter
/// (the `AsyncClient` driver task holds it). It has no lifetime parameters
/// and is safe to move across `.await` points.
///
/// The `anchor_pid` is `None` before `install` and `Some` after. Methods
/// that require an installed anchor return
/// [`AnchorTokioClientError::NodeDown`] (channel variant) or panic if called
/// before `install`; the caller is responsible for correct ordering.
pub struct AsyncAnchorClient<A: AsyncAdapter + Send + 'static> {
    inner: AsyncClient<A, AnchorTokioClientError>,
    peer_info: PeerInfo,
    /// Peer-side anchor pid. `None` before `install`; `Some` after.
    anchor_pid: Option<Pid>,
    /// Number of cleanup actions currently registered on the peer-side anchor.
    /// Updated by `update`; used by `cleanup_now` to scale the reply timeout.
    action_count: usize,
}

impl AsyncAnchorClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for anchor management.
    ///
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::tokio::connect`]. Call
    /// [`install`](Self::install) next to load the companion and spawn
    /// the peer-side anchor process.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, AnchorTokioClientError> {
        let lc = LocalCaller::try_from(local).map_err(AnchorTokioClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(AnchorTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self {
            inner,
            peer_info,
            anchor_pid: None,
            action_count: 0,
        })
    }
}

impl<A: AsyncAdapter + Send + 'static> AsyncAnchorClient<A> {
    /// Build an `AsyncAnchorClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across multiple BIF
    /// families or wiring a non-default transport (TLS, bespoke). Bypasses
    /// [`AsyncAnchorClient::connect`] when the caller already holds an
    /// authenticated `(adapter, rpc, peer_info)` triple: chain several
    /// client constructors on a single connection without re-running EPMD
    /// lookup + dist handshake. Also the entry point tests use to drive the
    /// lifecycle through a recording
    /// `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    ///
    /// Callers supply a pre-configured [`Rpc`] (tests typically via
    /// `mock_rpc()` from `erly-otp-harness`).
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            inner: AsyncClient::spawn(adapter, rpc),
            peer_info,
            anchor_pid: None,
            action_count: 0,
        }
    }

    /// The per-call RPC timeout. Defaults to 5 s.
    pub fn rpc_timeout(&self) -> Duration {
        self.inner.rpc_timeout()
    }

    /// Set the per-call RPC timeout.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.inner.set_rpc_timeout(timeout);
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// The peer-side anchor pid. `None` before [`install`](Self::install);
    /// `Some` after. Introspection only; the caller does not message it
    /// directly.
    pub fn anchor_pid(&self) -> Option<&Pid> {
        self.anchor_pid.as_ref()
    }

    /// Graceful shutdown of the async driver task.
    ///
    /// Sends a shutdown command to the driver, awaits its exit, and returns a
    /// [`ShutdownResult`]. Inspect `result.clean` to detect driver-task panics:
    /// `true` means the driver exited normally; `false` means the underlying
    /// tokio task panicked (e.g. a bug in the adapter or drive loop). Callers
    /// who do not care about panics can use `let _ = client.close().await`.
    pub async fn close(self) -> ShutdownResult {
        self.inner.shutdown().await
    }

    // -------------------------------------------------------------------------
    // Anchor lifecycle
    // -------------------------------------------------------------------------

    /// Install an anchor on the peer.
    ///
    /// Steps (in order):
    /// 1. Query `erlang:system_info(otp_release)` to determine the peer's OTP
    ///    major (used to pick the bundled `.beam` if a load is needed).
    /// 2. Pick the matching `.beam` from `erly-beam`; surface
    ///    [`CompanionError::PeerOtpUnsupported`] if none matches.
    /// 3. Probe `erly_companion:version/0` BEFORE loading. Branch:
    ///    - integer >= [`MIN_COMPANION_VERSION`]: companion already loaded at
    ///      the right version; skip the load and proceed.
    ///    - integer < [`MIN_COMPANION_VERSION`]: surface
    ///      [`CompanionError::CompanionVsnMismatch`] WITHOUT loading.
    ///    - `{badrpc, {'EXIT', {undef, _}}}` (companion not loaded): load the
    ///      bundled `.beam` via `code:load_binary/3` and re-probe `version/0`.
    ///      A wrong-integer re-probe surfaces
    ///      [`CompanionError::CompanionVsnMismatch`]; an `undef`-shape
    ///      re-probe surfaces [`CompanionError::CompanionNotLoaded`].
    /// 4. Call `erly_companion:install_anchor/2`; store the returned pid.
    ///
    /// If step 4's reply is lost mid-flight -- the channel closes or the
    /// deadline expires -- returns
    /// [`AnchorTokioClientError::OrphanedInstall`]: the request was issued,
    /// so the peer-side process is alive (or already ran its cleanup on
    /// disconnect) and is untracked from this client. `DriverGone`
    /// propagates unchanged instead: the request may never have entered
    /// the driver, so no orphan is claimed.
    ///
    /// Calling `install` again after a successful install replaces the
    /// tracked pid and action count without retiring the previous lease:
    /// the earlier peer-side anchor process stays alive with its
    /// registered actions (it still runs them on disconnect) but is no
    /// longer reachable from this client. Use one client per anchor.
    pub async fn install(
        &mut self,
        local_node: NodeName,
        actions: Vec<CleanupAction>,
        timeout: Duration,
    ) -> Result<(), AnchorTokioClientError> {
        let action_count = actions.len();

        // Step 1: query OTP major version.
        let release_reply = self
            .inner
            .run_rpc_with_timeout(make_system_info_otp_release(), timeout)
            .await?;

        let beams = crate::deps::erly_companion_beams::all();
        let supported_range = otp_range(beams);
        let otp_major = decode_otp_release(release_reply, supported_range)?;

        // Step 2: pick matching .beam -- surface OtpUnsupported before any RPC.
        let companion_beam = crate::deps::erly_companion_beams::for_otp_major(otp_major)
            .ok_or_else(|| {
                AnchorTokioClientError::Companion(CompanionError::PeerOtpUnsupported {
                    saw: otp_major,
                    range: supported_range,
                })
            })?;

        // Step 3: probe companion version BEFORE loading.
        let initial_probe = self.probe_companion_version(timeout).await?;
        match initial_probe {
            ProbeOutcome::Loaded { peer_vsn } if peer_vsn >= MIN_COMPANION_VERSION => {
                // Already loaded at acceptable version: skip the load.
            }
            ProbeOutcome::Loaded { peer_vsn } => {
                return Err(AnchorTokioClientError::Companion(
                    CompanionError::CompanionVsnMismatch {
                        peer_vsn,
                        our_vsn: MIN_COMPANION_VERSION,
                    },
                ));
            }
            ProbeOutcome::NotLoaded => {
                // Companion absent: load the bundled .beam, then re-probe.
                let load_reply = self
                    .inner
                    .run_rpc_with_timeout(make_load_binary(companion_beam.bytes), timeout)
                    .await?;
                decode_load_binary(load_reply)?;

                let post_load = self.probe_companion_version(timeout).await?;
                match post_load {
                    ProbeOutcome::Loaded { peer_vsn } if peer_vsn >= MIN_COMPANION_VERSION => {
                        // Loaded at acceptable version: proceed.
                    }
                    ProbeOutcome::Loaded { peer_vsn } => {
                        return Err(AnchorTokioClientError::Companion(
                            CompanionError::CompanionVsnMismatch {
                                peer_vsn,
                                our_vsn: MIN_COMPANION_VERSION,
                            },
                        ));
                    }
                    ProbeOutcome::NotLoaded => {
                        // Post-load re-probe still reports `undef`: the load
                        // succeeded (load_binary returned `{module, _}`) but
                        // the version probe cannot reach the module. Either
                        // the load was silently rejected or a concurrent
                        // code-purge raced it. Surface the typed
                        // `CompanionNotLoaded` variant rather than fabricating
                        // a `peer_vsn` we never saw.
                        return Err(AnchorTokioClientError::Companion(
                            CompanionError::CompanionNotLoaded {
                                our_vsn: MIN_COMPANION_VERSION,
                            },
                        ));
                    }
                }
            }
        }

        // Step 4: install the anchor. Mid-install failure zone: if the RPC
        // has been sent but the reply does not arrive, the peer has already
        // spawned the anchor process. Map NodeDown -> DisconnectFired and
        // RpcTimeout -> Unknown.
        let install_result = self
            .inner
            .run_rpc_with_timeout(make_install_anchor(&local_node, actions), timeout)
            .await;

        let reply = match install_result {
            Ok(term) => term,
            // The driver observed the channel close while the issued call
            // was in flight. DisconnectFired: if the peer did spawn the
            // anchor, it observed the same disconnect and its actions have
            // run (or are running).
            Err(AnchorTokioClientError::NodeDown { .. }) => {
                return Err(AnchorTokioClientError::OrphanedInstall {
                    last_known_state: OrphanState::DisconnectFired,
                });
            }
            Err(AnchorTokioClientError::RpcTimeout { .. }) => {
                return Err(AnchorTokioClientError::OrphanedInstall {
                    last_known_state: OrphanState::Unknown,
                });
            }
            // NOTE: `AnchorTokioClientError::Adapter` is NOT produced by
            // `run_rpc_with_timeout` in the async path. The `AsyncClient`
            // drive loop converts adapter send/poll errors to `Closed` events,
            // which wake pending callers with `CallOutcome::Closed(reason)` --
            // surfacing here as `NodeDown`. So adapter failures mid-install
            // are already covered by the `NodeDown` arm above, exactly as
            // they are in the blocking sibling (which maps `Adapter` errors
            // from the manual poll loop to `OrphanedInstall { Unknown }`).
            // No explicit `Adapter` arm is needed here.
            //
            // `DriverGone` deliberately propagates unchanged. It fires when
            // the command never enters the driver task (channel send fails)
            // or the driver dies before forwarding the pending id, and the
            // client cannot tell those apart: the request may never have
            // been issued, so claiming a spawned orphan would fabricate
            // peer state. Retry on a fresh client.
            Err(e) => return Err(e),
        };

        let anchor_pid = decode_install_anchor(reply)?;
        self.anchor_pid = Some(anchor_pid);
        self.action_count = action_count;
        Ok(())
    }

    /// Replace the cleanup action list on the live anchor.
    ///
    /// Requires a prior successful [`install`](Self::install) call.
    ///
    /// On a failure after the request was sent the peer may hold either
    /// the old or the new action list, so the tracked count is raised to
    /// the larger of the two; a later [`cleanup_now`](Self::cleanup_now)
    /// then budgets for whichever list the peer actually holds. A
    /// peer-side rejection leaves the old list in place; the raised count
    /// only makes the cleanup floor longer, never shorter.
    ///
    /// # Panics
    ///
    /// Panics if called before `install` (no anchor pid available). Call
    /// `install` first.
    pub async fn update(
        &mut self,
        actions: Vec<CleanupAction>,
        timeout: Duration,
    ) -> Result<(), AnchorTokioClientError> {
        let new_count = actions.len();
        let anchor_pid = self.require_anchor_pid("update");
        let args = args_update_anchor(&anchor_pid, actions);
        let result = self
            .inner
            .run_rpc_with_timeout(make_update_anchor_env(args), timeout)
            .await
            .and_then(decode_update_anchor);
        if let Err(e) = result {
            self.action_count = self.action_count.max(new_count);
            return Err(e);
        }
        // The peer acknowledged the new list.
        self.action_count = new_count;
        Ok(())
    }

    /// Verify the peer-side anchor process is alive.
    ///
    /// Requires a prior successful [`install`](Self::install) call.
    ///
    /// # Panics
    ///
    /// Panics if called before `install`.
    pub async fn ping(&mut self, timeout: Duration) -> Result<(), AnchorTokioClientError> {
        let anchor_pid = self.require_anchor_pid("ping");
        let reply = self
            .inner
            .run_rpc_with_timeout(make_ping_anchor(&anchor_pid), timeout)
            .await?;
        decode_ping_anchor(reply)
    }

    /// Run cleanup actions immediately on the peer and terminate the anchor
    /// process.
    ///
    /// Consumes `self`; the synchronous reply confirms the actions completed
    /// (or surfaces the typed error).
    ///
    /// `timeout` must be at least [`min_cleanup_timeout`]`(action_count)`.
    ///
    /// Local preflight failures ([`AnchorTokioClientError::CleanupTimeoutTooShort`]
    /// and [`AnchorTokioClientError::ActionCountOverflow`]) are raised before
    /// any RPC is created, but they still consume the client: nothing was
    /// sent to the peer, the driver task shuts down with the dropped
    /// client, and the resulting channel close fires the peer-side
    /// anchor's `{nodedown, _}` -- the actions run via disconnect. A caller
    /// that wants to retry with a corrected timeout re-connects and
    /// re-installs (the pid is available via [`anchor_pid`](Self::anchor_pid)
    /// before the call).
    ///
    /// # Panics
    ///
    /// Panics if called before `install`.
    pub async fn cleanup_now(mut self, timeout: Duration) -> Result<(), AnchorTokioClientError> {
        let action_count = self.action_count;
        let anchor_pid = self.require_anchor_pid("cleanup_now");
        let args = args_cleanup_anchor(&anchor_pid, action_count)
            .map_err(AnchorTokioClientError::ActionCountOverflow)?;
        let minimum = min_cleanup_timeout(action_count);
        if timeout < minimum {
            return Err(AnchorTokioClientError::CleanupTimeoutTooShort {
                action_count,
                provided: timeout,
                minimum,
            });
        }
        let start = tokio::time::Instant::now();
        let reply = self
            .inner
            .run_rpc_with_timeout(make_cleanup_anchor_env(args), timeout)
            .await?;
        let elapsed = start.elapsed();
        decode_cleanup_anchor(reply, elapsed)
    }

    /// Terminate the peer-side anchor WITHOUT running its registered actions.
    ///
    /// Consumes `self`; the synchronous reply confirms the anchor has exited
    /// cleanly without executing the registered cleanup actions. Use after a
    /// destructive operation succeeds so the revert anchor does not fire.
    ///
    /// # Panics
    ///
    /// Panics if called before `install`.
    pub async fn dismiss(mut self, timeout: Duration) -> Result<(), AnchorTokioClientError> {
        let anchor_pid = self.require_anchor_pid("dismiss");
        let reply = self
            .inner
            .run_rpc_with_timeout(make_dismiss_anchor(&anchor_pid), timeout)
            .await?;
        decode_dismiss_anchor(reply)
    }

    // -------------------------------------------------------------------------
    // Internal helpers
    // -------------------------------------------------------------------------

    /// Extract the anchor pid; panic if not installed.
    ///
    /// The panic is a programming error (the caller skipped `install`), not a
    /// runtime error. The caller docstring documents the precondition.
    fn require_anchor_pid(&mut self, call: &str) -> Pid {
        self.anchor_pid
            .clone()
            .unwrap_or_else(|| panic!("AsyncAnchorClient::{call} called before install"))
    }

    /// Probe `erly_companion:version/0` and classify the reply.
    async fn probe_companion_version(
        &self,
        timeout: Duration,
    ) -> Result<ProbeOutcome, AnchorTokioClientError> {
        let result = self
            .inner
            .run_rpc_with_timeout(make_version(), timeout)
            .await;
        let reply = match result {
            Ok(term) => term,
            Err(e) => return Err(e),
        };
        // Check the `{badrpc, {'EXIT', {undef, _}}}` shape BEFORE calling
        // `decode_version`, so the outer-envelope detection uses the canonical
        // `crate::deps::erly_rpc::is_badrpc` helper (composed inside `is_badrpc_undef`)
        // rather than re-extracting `reason` from the `BadRpc` variant.
        if is_badrpc_undef(&reply) {
            return Ok(ProbeOutcome::NotLoaded);
        }
        decode_version(reply).map(|peer_vsn| ProbeOutcome::Loaded { peer_vsn })
    }
}

// ---------------------------------------------------------------------------
// ProbeOutcome
// ---------------------------------------------------------------------------

/// Outcome of probing `erly_companion:version/0`.
enum ProbeOutcome {
    /// Companion responded with a version integer.
    Loaded { peer_vsn: u32 },
    /// Companion responded with `{badrpc, {'EXIT', {undef, _}}}` (not loaded).
    NotLoaded,
}

// ---------------------------------------------------------------------------
// RpcEnvelope builders (inline -- encoding module not pub in erly_inspect::anchor)
// ---------------------------------------------------------------------------

fn proper_list(elems: Vec<Term>) -> Term {
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

fn node_name_atom(node: &NodeName) -> Term {
    // NodeName::parse enforces the 255-codepoint OTP atom cap
    // (NodeName::TooLong error), so this conversion cannot fail on a
    // value that passed parse. The panic here is an invariant check,
    // not a fallible runtime condition.
    Term::Atom(Atom::from_utf8(node.as_str().as_bytes()).expect(
        "NodeName invariant: fits OTP atom cap (255 codepoints); enforced at NodeName::parse",
    ))
}

fn charlist(s: &str) -> Term {
    let elements: Vec<Term> = s.chars().map(|c| Term::Integer(c as i32)).collect();
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn encode_action(action: CleanupAction) -> Term {
    match action {
        CleanupAction::CoverUncover { module, owner } => Term::Tuple(vec![
            Term::Atom(Atom::known("cover_uncover")),
            Term::Atom(module),
            Term::Reference(owner),
        ]),
        CleanupAction::SetCoverageModeNone => Term::Atom(Atom::known("set_coverage_mode_none")),
        CleanupAction::StopTracer => Term::Atom(Atom::known("stop_tracer")),
        CleanupAction::UnregisterName(n) => Term::Tuple(vec![
            Term::Atom(Atom::known("unregister_name")),
            Term::Atom(n),
        ]),
        CleanupAction::DeleteEtsTable(t) => {
            Term::Tuple(vec![Term::Atom(Atom::known("delete_ets")), Term::Atom(t)])
        }
        CleanupAction::Apply {
            module,
            function,
            args,
        } => {
            let args_list = proper_list(args);
            Term::Tuple(vec![
                Term::Atom(Atom::known("apply")),
                Term::Atom(module),
                Term::Atom(function),
                args_list,
            ])
        }
    }
}

fn encode_actions(actions: Vec<CleanupAction>) -> Term {
    let encoded: Vec<Term> = actions.into_iter().map(encode_action).collect();
    proper_list(encoded)
}

fn make_system_info_otp_release() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("erlang"),
        function: Atom::known("system_info"),
        args: proper_list(vec![Term::Atom(Atom::known("otp_release"))]),
        label: "erlang:system_info(otp_release)",
    }
}

fn make_load_binary(bytes: &'static [u8]) -> RpcEnvelope {
    let module = Term::Atom(Atom::known("erly_companion"));
    let filename = charlist("erly_companion.beam");
    let binary = Term::Binary(bytes.to_vec());
    RpcEnvelope {
        module: Atom::known("code"),
        function: Atom::known("load_binary"),
        args: proper_list(vec![module, filename, binary]),
        label: "code:load_binary",
    }
}

fn make_version() -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("erly_companion"),
        function: Atom::known("version"),
        args: Term::Nil,
        label: "erly_companion:version",
    }
}

fn make_install_anchor(local_node: &NodeName, actions: Vec<CleanupAction>) -> RpcEnvelope {
    let node_atom = node_name_atom(local_node);
    let actions_list = encode_actions(actions);
    RpcEnvelope {
        module: Atom::known("erly_companion"),
        function: Atom::known("install_anchor"),
        args: proper_list(vec![node_atom, actions_list]),
        label: "erly_companion:install_anchor",
    }
}

/// Build an `update_anchor` RpcEnvelope from a pre-built args term.
///
/// The args term is produced by [`args_update_anchor`] which is re-exported
/// from `erly_anchor`; the caller side encodes PID + action list before
/// calling here.
fn make_update_anchor_env(args: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("erly_companion"),
        function: Atom::known("update_anchor"),
        args,
        label: "erly_companion:update_anchor",
    }
}

fn make_ping_anchor(anchor_pid: &Pid) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("erly_companion"),
        function: Atom::known("ping_anchor"),
        args: proper_list(vec![Term::Pid(anchor_pid.clone())]),
        label: "erly_companion:ping_anchor",
    }
}

/// Build a `cleanup_anchor` RpcEnvelope from a pre-built args term.
///
/// The args term is produced by [`args_cleanup_anchor`]; the caller encodes
/// pid + action_count before calling here.
fn make_cleanup_anchor_env(args: Term) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("erly_companion"),
        function: Atom::known("cleanup_anchor"),
        args,
        label: "erly_companion:cleanup_anchor",
    }
}

fn make_dismiss_anchor(anchor_pid: &Pid) -> RpcEnvelope {
    RpcEnvelope {
        module: Atom::known("erly_companion"),
        function: Atom::known("dismiss_anchor"),
        args: proper_list(vec![Term::Pid(anchor_pid.clone())]),
        label: "erly_companion:dismiss_anchor",
    }
}

/// Compute the (min, max) OTP major range from the bundled beams slice.
fn otp_range(beams: &[crate::deps::erly_companion_beams::CompanionBeam]) -> (u32, u32) {
    let min = beams.iter().map(|b| b.otp_major).min().unwrap_or(0);
    let max = beams.iter().map(|b| b.otp_major).max().unwrap_or(0);
    (min, max)
}

/// `true` when `reply` is `{badrpc, {'EXIT', {undef, _}}}`, the shape
/// that OTP's `rpc:call/4` produces for a call to an undefined module
/// (`code_server` raises `undef`, `rpc.erl::rpcify_exception/1` wraps
/// it in `{'EXIT', {undef, _}}`, and the outer `{badrpc, _}` envelope
/// comes from `execute_call/3`).
///
/// Composes with [`erly_dist::rpc::is_badrpc`] for the outer envelope check so
/// the outer-unwrap logic is not duplicated here.
fn is_badrpc_undef(reply: &Term) -> bool {
    // Unwrap the outer {badrpc, Reason} envelope via the canonical helper.
    let Some(reason) = is_badrpc(reply) else {
        return false;
    };
    // Check the inner {'EXIT', {undef, _}} shape. No upstream helper for
    // this specific inner shape; inspection is in-crate.
    let Term::Tuple(outer) = reason else {
        return false;
    };
    if outer.len() != 2 {
        return false;
    }
    let Term::Atom(tag) = &outer[0] else {
        return false;
    };
    if tag.as_str() != "EXIT" {
        return false;
    }
    let Term::Tuple(inner) = &outer[1] else {
        return false;
    };
    if inner.len() != 2 {
        return false;
    }
    matches!(&inner[0], Term::Atom(a) if a.as_str() == "undef")
}

// ---------------------------------------------------------------------------
// Wire-encoding tests for `encode_action`
// ---------------------------------------------------------------------------

#[cfg(test)]
mod encode_action_tests {
    //! One test per `CleanupAction` variant. The sans-io codec in
    //! `erly_inspect::anchor::encoding` is the canonical implementation; this test
    //! mod proves the local `encode_action` in this crate produces an
    //! equivalent `Term` shape so the tokio install path emits the same
    //! wire format as the blocking sibling. Mirrors
    //! `crates/erly_inspect::anchor/src/encoding.rs` tests.
    use super::*;

    fn test_owner() -> erly_symbols::Ref {
        erly_symbols::Ref::new(Atom::known("peer@host"), 1, &[7, 8, 9]).expect("valid reference")
    }

    #[test]
    fn encode_cover_uncover() {
        let action = CleanupAction::CoverUncover {
            module: Atom::known("my_module"),
            owner: test_owner(),
        };
        let term = encode_action(action);
        match &term {
            Term::Tuple(elems) if elems.len() == 3 => {
                assert!(matches!(&elems[0], Term::Atom(a) if a == &Atom::known("cover_uncover")));
                assert!(matches!(&elems[1], Term::Atom(a) if a == &Atom::known("my_module")));
                assert!(matches!(&elems[2], Term::Reference(r) if r == &test_owner()));
            }
            other => panic!("expected 3-tuple, got {other:?}"),
        }
    }

    #[test]
    fn encode_set_coverage_mode_none() {
        let action = CleanupAction::SetCoverageModeNone;
        let term = encode_action(action);
        assert!(matches!(&term, Term::Atom(a) if a == &Atom::known("set_coverage_mode_none")));
    }

    #[test]
    fn encode_stop_tracer() {
        let action = CleanupAction::StopTracer;
        let term = encode_action(action);
        assert!(matches!(&term, Term::Atom(a) if a == &Atom::known("stop_tracer")));
    }

    #[test]
    fn encode_unregister_name() {
        let action = CleanupAction::UnregisterName(Atom::known("my_server"));
        let term = encode_action(action);
        match &term {
            Term::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(&elems[0], Term::Atom(a) if a == &Atom::known("unregister_name")));
                assert!(matches!(&elems[1], Term::Atom(a) if a == &Atom::known("my_server")));
            }
            other => panic!("expected 2-tuple, got {other:?}"),
        }
    }

    #[test]
    fn encode_delete_ets_table() {
        let action = CleanupAction::DeleteEtsTable(Atom::known("my_table"));
        let term = encode_action(action);
        match &term {
            Term::Tuple(elems) if elems.len() == 2 => {
                assert!(matches!(&elems[0], Term::Atom(a) if a == &Atom::known("delete_ets")));
                assert!(matches!(&elems[1], Term::Atom(a) if a == &Atom::known("my_table")));
            }
            other => panic!("expected 2-tuple, got {other:?}"),
        }
    }

    #[test]
    fn encode_apply() {
        let action = CleanupAction::Apply {
            module: Atom::known("mymod"),
            function: Atom::known("myfun"),
            args: vec![Term::SmallInteger(42)],
        };
        let term = encode_action(action);
        match &term {
            Term::Tuple(elems) if elems.len() == 4 => {
                assert!(matches!(&elems[0], Term::Atom(a) if a == &Atom::known("apply")));
                assert!(matches!(&elems[1], Term::Atom(a) if a == &Atom::known("mymod")));
                assert!(matches!(&elems[2], Term::Atom(a) if a == &Atom::known("myfun")));
                match &elems[3] {
                    Term::List { elements, tail } => {
                        assert_eq!(elements.len(), 1);
                        assert!(matches!(elements[0], Term::SmallInteger(42)));
                        assert!(matches!(**tail, Term::Nil));
                    }
                    other => panic!("expected args list, got {other:?}"),
                }
            }
            other => panic!("expected 4-tuple, got {other:?}"),
        }
    }
}
