//! Cluster-wide coverage session ([`ClusterCoverSession`]).
//!
//! Wraps a [`Pool<A>`] and drives per-peer coverage instrumentation, survey,
//! and cleanup via the pool's `fan_out` primitive. Per-peer RPC state
//! machines live on the pool's worker threads; this session owns only the
//! per-peer coverage metadata.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::anchor::{Anchor, AnchorError, CleanupAction};
use crate::cluster::fanout::{FleetError, FleetResult};
use crate::deps::erly_dist_pool_blocking::{
    FanOutError, FanOutResult, PeerSnapshot, PeerState, Pool, PoolError,
};
use crate::deps::erly_erldist::{Adapter, DistMessage};
use crate::deps::erly_rpc::{LocalCaller, PendingId, Rpc, is_badrpc, take_badrpc_reason};
use erly_etf::{Term, TermDescription};
use erly_symbols::{Atom, NodeName, Pid};

use crate::cover::blocking::error::CoverClientError;
use crate::cover::blocking::form_patch::{
    FormPatchModuleState, fp_instrument_modules, fp_reset, fp_snapshot, fp_uncover_all,
};
use crate::cover::blocking::native::{
    args_coverage_support, args_get_coverage, args_reset_coverage, args_set_coverage_mode,
    is_instrumentation_invariant_skip, is_stdlib_module, parse_coverage_support,
    parse_get_coverage, parse_reset_coverage, parse_set_coverage_mode,
};
use crate::cover::blocking::path::resolve_path;
use crate::cover::blocking::session::{
    ModuleRpcSpec, anchor_err_to_cover, cleanup_actions_for, map_cleanup_anchor_error,
    native_set_coverage_mode_none, pipeline_module_rpcs, probe_companion_present,
};
use crate::cover::blocking::types::{
    AnchorPolicy, CoverConfig, CoverPath, CoverageMode, CoverageSnapshot, ModuleFilter,
};

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn send_msg<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    pending_id: PendingId,
    msg: DistMessage,
) -> Result<(), CoverClientError> {
    if let Err(e) = adapter.send(msg) {
        // `Rpc::call` already inserted the pending entry and its alias-index
        // entry; a rejected send would leave them awaiting in the
        // worker-owned `Rpc`. Cancel, matching the retirement discipline of the
        // anchor module and the single-target session, so the correlation
        // is gone before the error surfaces.
        rpc.cancel(pending_id);
        return Err(CoverClientError::Adapter {
            source: Box::new(e),
        });
    }
    Ok(())
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    timeout: Duration,
    context: &'static str,
) -> Result<Term, CoverClientError> {
    crate::deps::erly_rpc_blocking::drive(adapter, rpc, pending_id, timeout).map_err(|e| match e {
        // No reply term exists on these outcomes, so they map to the typed
        // missing-reply variants rather than the malformed-reply
        // `UnexpectedReply` (same mapping as the single-target session).
        crate::deps::erly_rpc_blocking::DriveError::Timeout => {
            CoverClientError::Timeout { context }
        }
        crate::deps::erly_rpc_blocking::DriveError::NodeDown => {
            CoverClientError::NodeDown { context }
        }
        crate::deps::erly_rpc_blocking::DriveError::Adapter(e) => CoverClientError::Adapter {
            source: Box::new(e),
        },
    })
}

/// `Instant::now() + timeout` with saturation on overflow.
///
/// The naive `Instant + Duration` panics when the sum is unrepresentable,
/// and the caller-supplied timeout has no upper bound (same shape as
/// `erly_dist::blocking::internal::deadline_after`).
fn deadline_after(timeout: Duration) -> Instant {
    Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(60 * 60 * 24 * 365 * 10))
}

fn next_warm_poll_timeout<'a>(
    mut tracked_nodes: impl Iterator<Item = &'a NodeName>,
    peers: &[PeerSnapshot],
    remaining: Duration,
) -> Option<Duration> {
    let all_up = tracked_nodes.all(|node| {
        peers
            .iter()
            .any(|peer| &peer.node == node && matches!(peer.state, PeerState::Up))
    });
    if all_up || remaining.is_zero() {
        None
    } else {
        Some(remaining.min(Duration::from_millis(50)))
    }
}

// ---------------------------------------------------------------------------
// Per-peer cover metadata
// ---------------------------------------------------------------------------

struct PeerCoverState {
    /// The `self_pid` of the pool worker's `Rpc` on the connection this
    /// state was recorded under. The pool creates a fresh `Rpc` per
    /// connection, so a mismatch against the current callback's
    /// `rpc.self_pid()` means the peer reconnected after `begin` and the
    /// recorded inventory/anchor lease belongs to a previous generation.
    owner_pid: Pid,
    /// Stashed anchor pid and registered action count.
    anchor_pid: Option<(Pid, usize)>,
    /// Modules the session drives coverage RPCs against.
    ///
    /// On the native path this is the filtered loaded inventory recorded at
    /// begin time: a survey roster, not a verified instrumented set.
    /// `code:set_coverage_mode/1` only sets the peer's future-load default,
    /// so a member loaded before the mode was set becomes instrumented when
    /// it is reloaded. The peer reports coverage for a member only when its
    /// loaded code supports the requested level, raising `badarg`
    /// otherwise; the snapshot reports per-module reality and skips such
    /// modules. On the form-patch path each member was compiled and loaded
    /// by `fp_instrument_modules`, so the roster is the instrumented set.
    instrumented: Vec<Atom>,
    resolved_path: CoverPath,
    mode: CoverageMode,
    /// Per-module form-patch state; empty on the native path.
    form_patch_states: Vec<FormPatchModuleState>,
}

// ---------------------------------------------------------------------------
// ClusterCoverSession
// ---------------------------------------------------------------------------

/// A live coverage session spanning every healthy peer in a [`Pool`].
///
/// Each peer gets its own instrumentation, anchor, and cleanup. Surveys use
/// the pool's `fan_out` primitive. A failed peer lands in
/// [`FleetResult::failures`]; the session continues on the rest.
///
/// Per-peer Rpc state machines live on the pool's worker threads. This
/// session owns only per-peer coverage metadata (`PeerCoverState`), shared
/// as an `Arc<HashMap<...>>` so closures dispatched to worker threads can
/// read per-peer config without a lock per call.
pub struct ClusterCoverSession<'a, A: Adapter + Send + 'static> {
    pool: &'a mut Pool<A>,
    /// Per-peer coverage metadata (instrumented modules, anchor pid, etc.).
    /// Arc'd for sharing into fan_out closures without a per-call clone of
    /// the full map.
    cover_state: Arc<HashMap<NodeName, PeerCoverState>>,
    /// Local caller identity retained for reference.
    #[allow(dead_code)]
    local_caller: LocalCaller,
    /// Config used at begin time; retained for diagnostics.
    #[allow(dead_code)]
    config: CoverConfig,
}

impl<'a, A> ClusterCoverSession<'a, A>
where
    A: Adapter + Send + 'static,
    A::Error: fmt::Display,
{
    /// Begin a cluster-wide coverage session.
    ///
    /// Fans out `begin_peer` over every `Up` peer. A per-peer retry loop
    /// (up to 5 attempts total, 100 ms backoff) absorbs the transient
    /// first-contact `DistEvent::Closed` race that can fire on freshly-opened
    /// dist connections. The pool's workers self-drive reconnects; the retry
    /// loop waits for them via `peers()` snapshots without draining the
    /// caller's event queue.
    ///
    /// `timeout` bounds the whole begin operation: the first fan-out runs
    /// with the full budget and each retry attempt is capped at the
    /// remaining allowance, so a caller's countdown is honored across
    /// attempts instead of being restarted per stage. Deterministic setup
    /// failures (unsupported mode or path, absent companion, modules
    /// already covered) and peers whose mid-setup rollback failed (leaving
    /// coverage state mutated) are not retried; peers dropped either way
    /// are omitted from the session rather than reported. When every peer
    /// fails, the returned Cluster error chains a typed setup failure as
    /// its source.
    pub fn begin(
        pool: &'a mut Pool<A>,
        local_caller: LocalCaller,
        config: CoverConfig,
        timeout: Duration,
    ) -> Result<Self, CoverClientError> {
        let cfg = config.clone();
        // Absolute end of the whole begin operation; every stage and retry
        // draws from what remains rather than reusing the full budget.
        let overall = deadline_after(timeout);

        // First pass: fan_out to all currently-Up peers.
        let initial: FanOutResult<Result<(NodeName, PeerCoverState), BeginPeerError>, FanOutError> =
            pool.fan_out(
                move |node, adapter, rpc| {
                    let mut cs = PeerCoverState {
                        // Recorded under this connection: the callback's
                        // `Rpc` is the pool worker's owner for exactly one
                        // connection generation.
                        owner_pid: rpc.self_pid().clone(),
                        anchor_pid: None,
                        instrumented: Vec::new(),
                        resolved_path: CoverPath::Native,
                        mode: cfg.mode,
                        form_patch_states: Vec::new(),
                    };
                    begin_peer(rpc, adapter, &mut cs, &cfg, timeout).map(|()| (node.clone(), cs))
                },
                timeout,
            );

        let mut cover_state: HashMap<NodeName, PeerCoverState> = HashMap::new();
        let mut pending_nodes: Vec<NodeName> = Vec::new();
        // A typed setup failure observed on any attempt, carried through
        // the retries so a fully-failed begin reports its actual cause.
        let mut last_setup_failure: Option<CoverClientError> = None;

        for (node, result) in initial.successes {
            match result {
                Ok((n, cs)) => {
                    cover_state.insert(n, cs);
                }
                Err(BeginPeerError::Setup {
                    error,
                    retryable: true,
                }) => {
                    pending_nodes.push(node);
                    last_setup_failure = Some(error);
                }
                // Deterministic setup failure or a mutated peer (a failed
                // rollback): a retry cannot resolve either, so the peer is
                // dropped from this begin attempt.
                Err(BeginPeerError::Setup { error, .. })
                | Err(BeginPeerError::Mutated { error }) => {
                    last_setup_failure = Some(error);
                }
            }
        }
        for (node, err) in initial.failures {
            if fan_out_failure_retryable(&err) {
                pending_nodes.push(node);
            }
        }
        // Skipped peers are not retried (they weren't Up).

        // Retry loop: absorb transient first-contact Closed races. Each
        // attempt is capped at the remaining whole-begin allowance, and
        // the backoff never sleeps past it.
        for _ in 0..4 {
            if pending_nodes.is_empty() {
                break;
            }
            let remaining = overall.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            thread::sleep(remaining.min(Duration::from_millis(100)));
            // Workers self-drive reconnects, so a `peers()` snapshot paces
            // the wait (and keeps panic processing current) without draining
            // the caller-facing event queue: this session only borrows the
            // pool, so consumed batches could not be handed back.
            let _ = pool.peers();

            let remaining = overall.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (new_ok, still_failed) =
                retry_begin_peers(pool, pending_nodes, &local_caller, &config, remaining);
            for (node, cs) in new_ok {
                cover_state.insert(node, cs);
            }
            let (requeued, cause) = partition_retry_pass(still_failed, last_setup_failure);
            pending_nodes = requeued;
            last_setup_failure = cause;
        }

        if cover_state.is_empty() {
            return Err(total_begin_failure(last_setup_failure));
        }

        Ok(ClusterCoverSession {
            pool,
            cover_state: Arc::new(cover_state),
            local_caller,
            config,
        })
    }

    /// Tick the pool's event loop briefly to keep connections alive and
    /// reconnect any that dropped while the session was idle.
    ///
    /// This readiness wait paces with `peers()` snapshots rather than
    /// `poll_events`: the pool's workers self-drive reconnects, and this
    /// session only borrows the pool, so drained event batches could not be
    /// returned to its owner.
    fn warm_pool(&mut self, budget: Duration) {
        let deadline = deadline_after(budget);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let peers = self.pool.peers();
            let Some(wait) = next_warm_poll_timeout(self.cover_state.keys(), &peers, remaining)
            else {
                break;
            };

            // Wait for lifecycle progress only while a tracked peer is
            // down; plain sleeps pace the wait without draining the
            // caller's event queue.
            thread::sleep(wait);
        }
    }

    /// Survey all peers. Returns a [`FleetResult`] with one snapshot per peer.
    ///
    /// `timeout` bounds the warm-up wait (at `min(timeout, 3s)`) and each
    /// per-peer snapshot fan-out stage, not the whole operation. Native surveys are best effort per
    /// module: a module the peer cannot report (not covered, unsupported
    /// mode) is omitted from its snapshot with no error, so a peer success
    /// does not establish coverage of every requested module.
    pub fn survey(&mut self, timeout: Duration) -> FleetResult<CoverageSnapshot> {
        self.warm_pool(timeout.min(Duration::from_secs(3)));
        let cover = Arc::clone(&self.cover_state);
        let fan: FanOutResult<Result<CoverageSnapshot, CoverClientError>, FanOutError> =
            self.pool.fan_out(
                move |node, adapter, rpc| {
                    cover
                        .get(node)
                        .map(|cs| peer_snapshot(rpc, adapter, cs, timeout))
                        .unwrap_or_else(|| {
                            Err(CoverClientError::UnexpectedReply {
                                context: "survey: no cover state for peer",
                                term: TermDescription::OtherShape,
                            })
                        })
                },
                timeout,
            );
        fan_to_fleet(fan)
    }

    /// Survey + reset.
    ///
    /// `timeout` bounds the warm-up wait (at `min(timeout, 3s)`) and each
    /// per-peer snapshot-then-reset fan-out stage, not the whole
    /// operation.
    pub fn survey_and_reset(&mut self, timeout: Duration) -> FleetResult<CoverageSnapshot> {
        self.warm_pool(timeout.min(Duration::from_secs(3)));
        let cover = Arc::clone(&self.cover_state);
        let fan: FanOutResult<Result<CoverageSnapshot, CoverClientError>, FanOutError> =
            self.pool.fan_out(
                move |node, adapter, rpc| {
                    cover
                        .get(node)
                        .map(|cs| {
                            let snap = peer_snapshot(rpc, adapter, cs, timeout)?;
                            // Reset exactly the modules the snapshot
                            // reported: `code:reset_coverage/1` raises
                            // badarg for a module the peer never covered,
                            // and the snapshot phase may have narrowed the
                            // inventory by skipping NotCovered modules.
                            match cs.resolved_path {
                                CoverPath::Native => {
                                    let snap_modules: Vec<Atom> =
                                        snap.modules.iter().map(|m| m.module.clone()).collect();
                                    native_reset(rpc, adapter, &snap_modules, timeout)?;
                                }
                                CoverPath::FormPatch => {
                                    fp_reset(rpc, adapter, &cs.form_patch_states, timeout)?
                                }
                                CoverPath::Auto => unreachable!("resolved_path is never Auto"),
                            }
                            Ok(snap)
                        })
                        .unwrap_or_else(|| {
                            Err(CoverClientError::UnexpectedReply {
                                context: "survey_and_reset: no cover state for peer",
                                term: TermDescription::OtherShape,
                            })
                        })
                },
                timeout,
            );
        fan_to_fleet(fan)
    }

    /// End the session. Runs per-peer cleanup. Returns a final snapshot per peer.
    ///
    /// `timeout` bounds the warm-up wait (at `min(timeout, 3s)`) and each
    /// per-peer teardown stage, not the whole operation. Snapshot collection and teardown are
    /// independent obligations: a failed snapshot does not skip the
    /// teardown (this fleet session has no Drop fallback), and a collected
    /// snapshot is not returned past a failed teardown. The snapshot error
    /// wins when both stages fail, matching the single-target session's
    /// snapshot-first order.
    pub fn end(mut self, timeout: Duration) -> FleetResult<CoverageSnapshot> {
        self.warm_pool(timeout.min(Duration::from_secs(3)));
        let cover = Arc::clone(&self.cover_state);
        let fan: FanOutResult<Result<CoverageSnapshot, CoverClientError>, FanOutError> =
            self.pool.fan_out(
                move |node, adapter, rpc| {
                    cover
                        .get(node)
                        .map(|cs| end_peer(rpc, adapter, cs, timeout))
                        .unwrap_or_else(|| {
                            Err(CoverClientError::UnexpectedReply {
                                context: "end: no cover state for peer",
                                term: TermDescription::OtherShape,
                            })
                        })
                },
                timeout,
            );
        fan_to_fleet(fan)
    }
}

// ---------------------------------------------------------------------------
// Per-peer operations
// ---------------------------------------------------------------------------

/// Final snapshot plus full teardown for one peer.
///
/// Both stages always run; see `ClusterCoverSession::end` for the
/// disposition rules.
fn end_peer<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    cs: &PeerCoverState,
    timeout: Duration,
) -> Result<CoverageSnapshot, CoverClientError> {
    let snapshot = peer_snapshot(rpc, adapter, cs, timeout);
    let teardown = teardown_peer(rpc, adapter, cs, timeout);
    match (snapshot, teardown) {
        (Ok(snap), Ok(())) => Ok(snap),
        (Err(e), _) => Err(e),
        (Ok(_), Err(e)) => Err(e),
    }
}

/// Run one peer's teardown.
///
/// With a registered anchor, the anchor's recipe is the authoritative
/// teardown (its registered actions include the native mode reset or the
/// per-module uncover, and the synchronous reply confirms them). Without
/// one, the direct teardown runs: FormPatch uncovers every instrumented
/// module; Native resets the node-global coverage mode so code loaded on
/// the peer afterwards is no longer instrumented.
fn teardown_peer<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    cs: &PeerCoverState,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    ensure_owner_connection(rpc, cs)?;
    if let Some((ref pid, action_count)) = cs.anchor_pid {
        // Dispatch regardless of the caller's timeout: this fleet session
        // has no Drop fallback and `end` consumes the session, so skipping
        // the dispatch here would leave an anchored peer instrumenting
        // subsequent loads until disconnect. A short timeout surfaces as
        // the typed cleanup outcome instead.
        return cleanup_anchor(rpc, adapter, pid, action_count, timeout);
    }
    match cs.resolved_path {
        CoverPath::FormPatch if !cs.form_patch_states.is_empty() => {
            fp_uncover_all(rpc, adapter, &cs.form_patch_states, timeout)
        }
        CoverPath::Native => native_set_coverage_mode_none(rpc, adapter, timeout),
        CoverPath::FormPatch => Ok(()),
        CoverPath::Auto => unreachable!("resolved_path is never Auto"),
    }
}

/// Attempt `begin_peer` via `pool.with_peer` for each node in `pending`.
/// Returns `(successes, still-failing)` where each still-failing entry
/// carries the typed attempt cause when the callback ran, and `None` for
/// pool-level churn (peer gone before dispatch) or an exhausted budget.
/// Used by the retry loop in [`ClusterCoverSession::begin`].
fn retry_begin_peers<A>(
    pool: &mut Pool<A>,
    pending: Vec<NodeName>,
    local: &LocalCaller,
    config: &CoverConfig,
    timeout: Duration,
) -> RetryPassResult
where
    A: Adapter + Send + 'static,
    A::Error: fmt::Display,
{
    let _ = local; // Rpc is now managed by the worker thread
    // One allowance for the whole peer pass: each peer's stage is capped
    // at what remains, so N pending peers cannot multiply the budget.
    let overall = deadline_after(timeout);
    let mut successes = Vec::new();
    let mut failures = Vec::new();
    for node in pending {
        let remaining = overall.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            failures.push((node, None));
            continue;
        }
        let cfg = config.clone();
        let result = pool.with_peer(&node, move |adapter, rpc| {
            let mut cs = PeerCoverState {
                // Recorded under this connection: the callback's `Rpc` is
                // the pool worker's owner for exactly one connection
                // generation.
                owner_pid: rpc.self_pid().clone(),
                anchor_pid: None,
                instrumented: Vec::new(),
                resolved_path: CoverPath::Native,
                mode: cfg.mode,
                form_patch_states: Vec::new(),
            };
            begin_peer(rpc, adapter, &mut cs, &cfg, remaining).map(|()| cs)
        });
        match result {
            Ok(Ok(cs)) => successes.push((node, cs)),
            // Deterministic setup failure or a mutated peer (a failed
            // rollback): retrying cannot resolve either, so the peer is
            // dropped from this begin attempt with its typed cause.
            Ok(Err(e)) => failures.push((node, Some(e))),
            Err(
                PoolError::NoSuchPeer { .. }
                | PoolError::PeerUnavailable { .. }
                | PoolError::PeerExited { .. },
            ) => {
                failures.push((node, None));
            }
        }
    }
    (successes, failures)
}

/// Whether re-attempting a failed peer setup after the pool's reconnect
/// cycle can plausibly succeed.
///
/// Deterministic configuration and classification failures (unsupported
/// coverage mode or path, absent companion, modules already covered by
/// another session, an unwired spawn flag) cannot succeed on a retry, so
/// the peer is dropped from the begin attempt instead of burning the retry
/// budget. Everything else -- transport, reply, anchor-install, and
/// form-patch instrumentation failures -- may have hit the transient
/// first-contact close or a fresh-peer module-state race that the retry
/// loop exists to absorb.
fn retryable_setup_error(err: &CoverClientError) -> bool {
    !matches!(
        err,
        CoverClientError::CoverNotAvailable { .. }
            | CoverClientError::CoverModeUnsupported { .. }
            | CoverClientError::CompanionRequired { .. }
            | CoverClientError::AlreadyCovered { .. }
            | CoverClientError::LoadedCodeDiffers { .. }
            | CoverClientError::FormPatchDeferred { .. }
            | CoverClientError::ActionCountOverflow(_)
            | CoverClientError::SpawnNotNegotiated(_)
            | CoverClientError::Cluster { .. }
    )
}

/// Whether a failed `begin_peer` attempt may be re-attempted after the
/// pool's reconnect cycle.
///
/// A `Setup` failure left no peer-state mutation behind (or its best-effort
/// rollback succeeded), so a retry starts from a clean slate; it is
/// retryable exactly when its cause is one a reconnect cycle can plausibly
/// resolve (see [`retryable_setup_error`]). A `Mutated` failure changed
/// peer coverage state (live instrumentation, the node-global coverage
/// mode, or an unretired anchor) and the rollback itself failed; retrying
/// would layer a second instrumentation attempt on unknown state, so the
/// peer is dropped from the begin attempt instead.
/// The `begin` aggregation keeps this typed cause so a fully-failed begin
/// can report what actually went wrong instead of a generic marker.
#[derive(Debug)]
enum BeginPeerError {
    Setup {
        error: CoverClientError,
        retryable: bool,
    },
    Mutated {
        error: CoverClientError,
    },
}

/// One retry pass's per-peer outcomes: successes publish their recorded
/// setup state; still-failing peers carry the typed attempt cause when the
/// callback ran, and `None` for pool-level churn or an exhausted budget.
type RetryPassResult = (
    Vec<(NodeName, PeerCoverState)>,
    Vec<(NodeName, Option<BeginPeerError>)>,
);

/// Partition one retry pass's still-failing peers.
///
/// Peers worth another attempt are re-queued with their remaining retry
/// budget: a retryable typed cause, and pool-level churn (`None`), where a
/// peer that was still reconnecting when the pass dispatched must not lose
/// its remaining attempts. A deterministic typed cause or a mutated peer
/// is dropped from the begin attempt. The typed cause recorded for a
/// fully-failed begin is carried through and updated from this pass.
fn partition_retry_pass(
    still_failed: Vec<(NodeName, Option<BeginPeerError>)>,
    last_setup_failure: Option<CoverClientError>,
) -> (Vec<NodeName>, Option<CoverClientError>) {
    let mut pending = Vec::new();
    let mut last = last_setup_failure;
    for (node, err) in still_failed {
        match err {
            Some(BeginPeerError::Setup {
                error,
                retryable: true,
            }) => {
                pending.push(node);
                last = Some(error);
            }
            Some(BeginPeerError::Setup { error, .. }) | Some(BeginPeerError::Mutated { error }) => {
                last = Some(error);
            }
            None => pending.push(node),
        }
    }
    (pending, last)
}

/// The typed error a fully-failed begin reports: a typed peer setup
/// failure becomes the chained source, so a one-peer fleet whose mode
/// write was refused reports that refusal rather than only a generic
/// marker. The generic marker remains for a begin whose every attempt
/// drained the retry budget without a typed cause.
fn total_begin_failure(last: Option<CoverClientError>) -> CoverClientError {
    match last {
        Some(cause) => CoverClientError::Cluster {
            source: Box::new(cause),
        },
        None => CoverClientError::Cluster {
            source: Box::from("no peers initialized for cluster cover session"),
        },
    }
}

/// Whether a pool-level fan-out failure is safe to retry.
///
/// A timed-out worker may still be running its callback: it can complete
/// late and mutate the peer's coverage state without this session having
/// custody of the attempt, so the peer must not be re-attempted. Peer
/// churn before dispatch (`PeerGone`) never ran the callback, so it is
/// safe to retry.
fn fan_out_failure_retryable(err: &FanOutError) -> bool {
    !matches!(err, FanOutError::Timeout)
}

// erly-no-badrpc-check: the `match` arms here are on config.anchor_policy
// (an enum) and the local `resolved_path` value resolved from config.path and
// the coverage-support probe (an enum), not on raw RPC reply Terms.
// Each drive_pending result is immediately passed to a same-crate parse helper
// (parse_coverage_support, parse_loaded_atoms, parse_set_coverage_mode) which
// carries its own is_badrpc guard at the top of the decoder.
/// Successful post-anchor setup state to publish into [`PeerCoverState`].
struct PeerSetup {
    modules: Vec<Atom>,
    form_patch_states: Vec<FormPatchModuleState>,
    anchor_pid: Option<(Pid, usize)>,
}

fn begin_peer<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    cs: &mut PeerCoverState,
    config: &CoverConfig,
    timeout: Duration,
) -> Result<(), BeginPeerError> {
    let mut mutated = false;
    let result = begin_peer_with_rollback_flag(rpc, adapter, cs, config, timeout, &mut mutated);
    match result {
        Ok(()) => Ok(()),
        Err(e) => {
            if mutated {
                // The best-effort rollback itself failed: the peer is left
                // with mutated coverage state, so the cause's retryability
                // no longer matters.
                Err(BeginPeerError::Mutated { error: e })
            } else {
                Err(BeginPeerError::Setup {
                    retryable: retryable_setup_error(&e),
                    error: e,
                })
            }
        }
    }
}

/// Attempt context shared by the post-anchor stages: the caller's config,
/// the anchor installed at step 4, the stage deadline, and the flag a
/// failed best-effort rollback reports through.
struct BeginPeerCtx<'a> {
    config: &'a CoverConfig,
    anchor_pid: &'a mut Option<(Pid, usize)>,
    timeout: Duration,
    mutated: &'a mut bool,
}

/// The `begin_peer` body, reporting through `mutated` whether any
/// best-effort rollback of peer coverage state itself failed.
fn begin_peer_with_rollback_flag<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    cs: &mut PeerCoverState,
    config: &CoverConfig,
    timeout: Duration,
    mutated: &mut bool,
) -> Result<(), CoverClientError> {
    // Step 1: resolve the path.
    let resolved_path = if config.path == CoverPath::FormPatch {
        CoverPath::FormPatch
    } else {
        let (pending_id, msg) = rpc.call(
            Atom::known("code"),
            Atom::known("coverage_support"),
            args_coverage_support(),
        );
        send_msg(rpc, adapter, pending_id, msg)?;
        let reply = drive_pending(adapter, rpc, pending_id, timeout, "code:coverage_support/0")?;
        let coverage_support = parse_coverage_support(reply)?;
        resolve_path(config.path, coverage_support, config.mode)?
    };

    // Step 2: query loaded modules and apply filter.
    let (pending_id, msg) = rpc.call(Atom::known("erlang"), Atom::known("loaded"), Term::Nil);
    send_msg(rpc, adapter, pending_id, msg)?;
    let loaded_reply = drive_pending(adapter, rpc, pending_id, timeout, "erlang:loaded/0")?;
    let loaded = parse_loaded_atoms(loaded_reply)?;
    let modules = apply_module_filter(&config.module_filter, &loaded);

    // Step 3: derive local node name.
    let local_node: NodeName = {
        let node_atom = rpc.self_pid().node();
        NodeName::parse(node_atom.as_str()).unwrap_or_else(|_| {
            NodeName::parse("erly@127.0.0.1").expect("fallback node name is valid")
        })
    };

    // Step 4: install the per-peer anchor per AnchorPolicy.
    let mut anchor_pid: Option<(Pid, usize)> = match config.anchor_policy {
        AnchorPolicy::RequireAnchor => {
            let anchor = Anchor::install(rpc, adapter, local_node, vec![], timeout)
                .map_err(anchor_err_to_cover)?;
            let pid = anchor.anchor_pid().clone();
            drop(anchor);
            Some((pid, 0))
        }
        AnchorPolicy::OptionalAnchor => {
            match Anchor::install(rpc, adapter, local_node, vec![], timeout) {
                Ok(anchor) => {
                    let pid = anchor.anchor_pid().clone();
                    drop(anchor);
                    Some((pid, 0))
                }
                Err(AnchorError::Companion(_)) => None,
                Err(e) => return Err(anchor_err_to_cover(e)),
            }
        }
        AnchorPolicy::NoAnchor => None,
    };

    // Steps 5-7 run against a peer whose freshly-installed anchor (if any)
    // holds no registered actions yet. If setup fails, the peer-side lease
    // would otherwise stay alive with no local record of its pid, so retire
    // it best-effort before returning (the peer-side anchor also cleans up
    // on disconnect if this call does not reach it). Mirrors the
    // single-target session's begin error branch.
    let result = {
        let mut ctx = BeginPeerCtx {
            config,
            anchor_pid: &mut anchor_pid,
            timeout,
            mutated,
        };
        begin_peer_after_anchor(rpc, adapter, &mut ctx, resolved_path, modules)
    };
    match result {
        Ok(setup) => {
            cs.resolved_path = resolved_path;
            cs.mode = config.mode;
            cs.instrumented = setup.modules;
            cs.anchor_pid = setup.anchor_pid;
            cs.form_patch_states = setup.form_patch_states;
            Ok(())
        }
        Err(setup_err) => {
            if let Some((ref pid, action_count)) = anchor_pid
                && cleanup_anchor(rpc, adapter, pid, action_count, timeout).is_err()
            {
                // The peer-side lease stays alive with no local record
                // of its pid; a retry would install a second anchor.
                *mutated = true;
            }
            Err(setup_err)
        }
    }
}

/// Run the post-anchor-install steps of `begin_peer`.
///
/// Covers steps 5-7: companion-presence probe, instrumentation per the
/// resolved path, and anchor action registration. On success returns
/// `(modules, form_patch_states, final_anchor_pid)` for publication into
/// the peer's [`PeerCoverState`].
///
/// On an anchor-registration failure the just-applied instrumentation is
/// undone directly (best-effort) before the error is returned, because the
/// anchor's registered recipe cannot be relied on for rollback when the
/// update may not have reached the peer. Mirrors the single-target
/// session's post-anchor setup. A rollback that itself fails reports
/// through `mutated` (see [`BeginPeerError`]).
fn begin_peer_after_anchor<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    ctx: &mut BeginPeerCtx<'_>,
    resolved_path: CoverPath,
    modules: Vec<Atom>,
) -> Result<PeerSetup, CoverClientError> {
    // Step 5: probe companion presence for form-patch.
    if resolved_path == CoverPath::FormPatch && ctx.config.companion_required_for_form_patch {
        probe_companion_present(rpc, adapter, ctx.timeout)?;
    }

    // Step 6: instrument per the resolved path.
    let form_patch_states = match resolved_path {
        CoverPath::Native => {
            let (pending_id, msg) = rpc.call(
                Atom::known("code"),
                Atom::known("set_coverage_mode"),
                args_set_coverage_mode(ctx.config.mode),
            );
            send_msg(rpc, adapter, pending_id, msg)?;
            // The mode request is on the wire: a missing or undecodable
            // reply leaves the peer's node-global coverage mode unknown.
            // Undo it with the direct reset; if that also fails, the
            // attempt left mutated state and must not be retried.
            let set = drive_pending(
                adapter,
                rpc,
                pending_id,
                ctx.timeout,
                "code:set_coverage_mode/1",
            )
            .and_then(parse_set_coverage_mode);
            if set.is_err() && native_set_coverage_mode_none(rpc, adapter, ctx.timeout).is_err() {
                *ctx.mutated = true;
            }
            set?;
            vec![]
        }
        CoverPath::FormPatch => {
            let anchor_clone = ctx.anchor_pid.as_ref().map(|(pid, _)| pid.clone());
            let mut attempted = 0usize;
            let res = fp_instrument_modules(
                rpc,
                adapter,
                &modules,
                ctx.config.mode,
                anchor_clone.as_ref(),
                &mut attempted,
                ctx.timeout,
            );
            if let Some((_, count)) = ctx.anchor_pid.as_mut() {
                *count = (*count).saturating_add(attempted);
            }
            match res {
                Ok(states) => states,
                Err((acknowledged, instrument_err)) => {
                    if fp_uncover_all(rpc, adapter, &acknowledged, ctx.timeout).is_err()
                        || matches!(
                            instrument_err,
                            CoverClientError::InstrumentationUncertain { .. }
                        )
                    {
                        // Instrumented modules may stay live on the peer; a
                        // retry would instrument them again.
                        *ctx.mutated = true;
                    }
                    return Err(instrument_err);
                }
            }
        }
        CoverPath::Auto => unreachable!("resolve_path must not return CoverPath::Auto"),
    };

    // Step 7: register the per-peer cleanup actions for the resolved path
    // (see `cleanup_actions_for`).
    let final_anchor_pid = if let Some((pid, count)) = ctx.anchor_pid.as_mut() {
        let actions = cleanup_actions_for(resolved_path, &form_patch_states);
        let new_count = actions.len();
        *count = (*count).max(new_count);
        if let Err(update_err) = update_anchor_actions_peer(rpc, adapter, pid, actions, ctx.timeout)
        {
            match resolved_path {
                CoverPath::Native => {
                    if native_set_coverage_mode_none(rpc, adapter, ctx.timeout).is_err() {
                        // The node-global coverage mode stays set; a retry
                        // would reason about an unknown mode.
                        *ctx.mutated = true;
                    }
                }
                CoverPath::FormPatch => {
                    if fp_uncover_all(rpc, adapter, &form_patch_states, ctx.timeout).is_err() {
                        // Instrumented modules stay live on the peer; a
                        // retry would instrument them again.
                        *ctx.mutated = true;
                    }
                }
                CoverPath::Auto => {
                    unreachable!("resolve_path must not return CoverPath::Auto")
                }
            }
            return Err(update_err);
        }
        Some((pid.clone(), new_count))
    } else {
        None
    };

    Ok(PeerSetup {
        modules,
        form_patch_states,
        anchor_pid: final_anchor_pid,
    })
}

fn update_anchor_actions_peer<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    pid: &Pid,
    actions: Vec<CleanupAction>,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    use crate::anchor::args_update_anchor;
    let (pending_id, msg) = rpc.call(
        Atom::known("erly_companion"),
        Atom::known("update_anchor"),
        args_update_anchor(pid, actions),
    );
    send_msg(rpc, adapter, pending_id, msg)?;
    let mut reply = drive_pending(
        adapter,
        rpc,
        pending_id,
        timeout,
        "erly_companion:update_anchor/2",
    )?;
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(CoverClientError::BadRpc {
            call: "erly_companion:update_anchor/2",
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Atom(a) if a.as_str() == "ok" => Ok(()),
        _ => Err(CoverClientError::UnexpectedReply {
            context: "erly_companion:update_anchor/2",
            term: erly_etf::describe_term(&reply),
        }),
    }
}

fn peer_snapshot<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    cs: &PeerCoverState,
    timeout: Duration,
) -> Result<CoverageSnapshot, CoverClientError> {
    ensure_owner_connection(rpc, cs)?;
    match cs.resolved_path {
        CoverPath::Native => native_snapshot(rpc, adapter, cs, timeout),
        CoverPath::FormPatch => fp_snapshot(rpc, adapter, &cs.form_patch_states, cs.mode, timeout),
        CoverPath::Auto => unreachable!("resolved_path is never Auto"),
    }
}

/// Reject peer state recorded under an earlier connection.
///
/// The pool gives every connection a fresh worker-owned `Rpc`, so the
/// recorded `owner_pid` names the connection generation `begin` ran
/// under. A mismatch means the peer reconnected since then: the recorded
/// inventory and anchor lease describe the previous node, and operating
/// on them would, for example, clear a replacement node's coverage mode
/// or snapshot modules it never instrumented.
fn ensure_owner_connection(rpc: &Rpc, cs: &PeerCoverState) -> Result<(), CoverClientError> {
    if rpc.self_pid() != &cs.owner_pid {
        return Err(CoverClientError::Cluster {
            source: Box::from(
                "peer reconnected since begin; recorded cover state is stale \
                 for this connection",
            ),
        });
    }
    Ok(())
}

// erly-no-badrpc-check: the `match` here is on the Result returned by
// parse_get_coverage (same-crate native.rs), not on a raw RPC reply Term.
fn native_snapshot<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    cs: &PeerCoverState,
    timeout: Duration,
) -> Result<CoverageSnapshot, CoverClientError> {
    let mut snap = CoverageSnapshot {
        modules: Vec::new(),
        mode: cs.mode,
        path_used: cs.resolved_path,
        at: std::time::SystemTime::now(),
    };
    pipeline_module_rpcs(
        rpc,
        adapter,
        &cs.instrumented,
        ModuleRpcSpec::code("get_coverage", "code:get_coverage/2"),
        timeout,
        |module| args_get_coverage(cs.mode, module),
        |module, reply| match parse_get_coverage(cs.mode, module.clone(), reply, &mut snap) {
            Ok(()) | Err(CoverClientError::NotCovered { .. }) => Ok(()),
            Err(e) => Err(e),
        },
    )?;
    Ok(snap)
}

fn native_reset<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    modules: &[Atom],
    timeout: Duration,
) -> Result<(), CoverClientError> {
    pipeline_module_rpcs(
        rpc,
        adapter,
        modules,
        ModuleRpcSpec::code("reset_coverage", "code:reset_coverage/1"),
        timeout,
        args_reset_coverage,
        |_module, reply| parse_reset_coverage(reply),
    )
}

fn cleanup_anchor<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    pid: &Pid,
    action_count: usize,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    let args = crate::anchor::args_cleanup_anchor(pid, action_count)?;
    let (pending_id, msg) = rpc.call(
        Atom::known("erly_companion"),
        Atom::known("cleanup_anchor"),
        args,
    );
    send_msg(rpc, adapter, pending_id, msg)?;
    let start = Instant::now();
    let mut reply = drive_pending(
        adapter,
        rpc,
        pending_id,
        timeout,
        "erly_companion:cleanup_anchor/2",
    )?;
    let elapsed = start.elapsed();
    // Decode through the anchor decoder so the typed cleanup outcomes
    // (`{error, timeout}`, `{error, {action_failures, _}}`) survive.
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(CoverClientError::BadRpc {
            call: "erly_companion:cleanup_anchor/2",
            reason: Box::new(reason),
        });
    }
    decode_cleanup_reply(reply, elapsed)
}

/// Lift the anchor decoder's typed cleanup outcomes into the cover error
/// type. `ok` succeeds; the `{error, _}` failures keep their typed
/// dispositions; any other shape is `UnexpectedReply`.
fn decode_cleanup_reply(reply: Term, elapsed: Duration) -> Result<(), CoverClientError> {
    crate::anchor::_decoding::decode_cleanup_anchor::<std::io::Error>(reply, elapsed)
        .map_err(map_cleanup_anchor_error)
}

/// Resolve `ModuleFilter` against the loaded module set.
///
/// Like the single-target session's `resolve_module_filter`, every branch
/// applies the `cover_`-prefix invariant skip: `cover_server` and its
/// helpers are instrumented by no user filter, explicit or not — feeding
/// them through the fleet's `fp_instrument_modules` would break the cover
/// machinery itself. Only `All` additionally applies the stdlib skip set.
fn apply_module_filter(filter: &ModuleFilter, loaded: &[Atom]) -> Vec<Atom> {
    match filter {
        ModuleFilter::All => loaded
            .iter()
            .filter(|m| !is_stdlib_module(m))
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

fn parse_loaded_atoms(mut reply: Term) -> Result<Vec<Atom>, CoverClientError> {
    if is_badrpc(&reply).is_some() {
        let Term::Tuple(fields) = &mut reply else {
            unreachable!("is_badrpc accepted a non-tuple term");
        };
        let reason = std::mem::take(fields)
            .pop()
            .expect("is_badrpc accepted a tuple without a reason");
        return Err(CoverClientError::BadRpc {
            call: "erlang:loaded/0",
            reason: Box::new(reason),
        });
    }
    let items = match &mut reply {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        _ => {
            return Err(CoverClientError::UnexpectedReply {
                context: "erlang:loaded/0",
                term: erly_etf::describe_term(&reply),
            });
        }
    };
    let mut modules = Vec::with_capacity(items.len());
    for item in items {
        match &item {
            Term::Atom(a) => modules.push(a.clone()),
            other => {
                return Err(CoverClientError::UnexpectedReply {
                    context: "erlang:loaded/0 atom",
                    term: erly_etf::describe_term(other),
                });
            }
        }
    }
    Ok(modules)
}

// ---------------------------------------------------------------------------
// FanOutResult -> FleetResult
// ---------------------------------------------------------------------------

fn fan_to_fleet<T>(fan: FanOutResult<Result<T, CoverClientError>, FanOutError>) -> FleetResult<T> {
    let mut successes = Vec::new();
    let mut failures = Vec::new();

    for (node, result) in fan.successes {
        match result {
            Ok(v) => successes.push((node, v)),
            Err(e) => failures.push((node, FleetError::Adapter(Box::new(e)))),
        }
    }
    for (node, e) in fan.failures {
        let fleet_err = match e {
            FanOutError::Timeout => FleetError::Timeout,
            // Pool churn (peer gone before dispatch) is distinct from a
            // dist-layer mid-call disconnect; surface it as `PeerGone`.
            FanOutError::PeerGone => FleetError::PeerGone { node: node.clone() },
        };
        failures.push((node, fleet_err));
    }

    // Carry the pool's SkipReason through verbatim: `FleetResult::skipped` is
    // `Vec<(NodeName, SkipReason)>`, so a caller can tell a peer still
    // dialing in from one that has exhausted its reconnect budget.
    let skipped = fan.skipped;

    FleetResult {
        successes,
        failures,
        skipped,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use crate::deps::erly_dist_pool_blocking::{
        FanOutError, FanOutResult, PeerSnapshot, PeerState,
    };
    use erly_etf::Term;
    use erly_symbols::{Atom, NodeName};

    use super::*;
    use crate::cover::blocking::types::ModuleFilter;

    fn a(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("fits OTP cap")
    }

    fn node(s: &str) -> NodeName {
        NodeName::parse(s).expect("valid node name")
    }

    fn peer(s: &str, state: PeerState) -> PeerSnapshot {
        PeerSnapshot {
            node: node(s),
            state,
            connected_at: None,
            failure_count: 0,
        }
    }

    // ---- warm_pool readiness ----

    #[test]
    fn warm_pool_skips_poll_when_all_tracked_peers_are_up() {
        let tracked = [node("a@host"), node("b@host")];
        let peers = [peer("a@host", PeerState::Up), peer("b@host", PeerState::Up)];

        assert_eq!(
            next_warm_poll_timeout(tracked.iter(), &peers, Duration::from_secs(3),),
            None
        );
    }

    #[test]
    fn warm_pool_polls_only_for_remaining_budget_when_peer_is_down() {
        let tracked = [node("a@host"), node("b@host")];
        let peers = [
            peer("a@host", PeerState::Up),
            peer("b@host", PeerState::Connecting),
        ];

        assert_eq!(
            next_warm_poll_timeout(tracked.iter(), &peers, Duration::from_millis(20),),
            Some(Duration::from_millis(20))
        );
    }

    // ---- apply_module_filter ----

    #[test]
    fn apply_module_filter_all_excludes_stdlib() {
        let loaded = vec![a("kernel"), a("my_app"), a("cover_server")];
        let result = apply_module_filter(&ModuleFilter::All, &loaded);
        let names: Vec<&str> = result.iter().map(|a| a.as_str()).collect();
        assert!(!names.contains(&"kernel"), "kernel must be excluded by All");
        assert!(!names.contains(&"cover_server"), "cover_ prefix excluded");
        assert!(names.contains(&"my_app"));
    }

    #[test]
    fn apply_module_filter_include_returns_named_set() {
        let loaded = vec![a("kernel"), a("my_app"), a("other")];
        let filter = ModuleFilter::Include(vec![a("my_app")]);
        let result = apply_module_filter(&filter, &loaded);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].as_str(), "my_app");
    }

    #[test]
    fn apply_module_filter_exclude_drops_named_modules() {
        let loaded = vec![a("a"), a("b"), a("c")];
        let filter = ModuleFilter::Exclude(vec![a("b")]);
        let result = apply_module_filter(&filter, &loaded);
        let names: Vec<&str> = result.iter().map(|a| a.as_str()).collect();
        assert_eq!(result.len(), 2);
        assert!(names.contains(&"a"));
        assert!(names.contains(&"c"));
        assert!(!names.contains(&"b"));
    }

    #[test]
    fn apply_module_filter_include_drops_instrumentation_invariant_modules() {
        // The cover machinery itself is instrumented by no user filter:
        // a counter feedback loop or instrumentation-owner break would
        // corrupt the cover server on every fleet peer.
        let filter = ModuleFilter::Include(vec![a("my_app"), a("cover_server")]);
        let result = apply_module_filter(&filter, &[a("my_app"), a("cover_server")]);
        let names: Vec<&str> = result.iter().map(|a| a.as_str()).collect();
        assert_eq!(result.len(), 1);
        assert!(names.contains(&"my_app"));
        assert!(!names.contains(&"cover_server"));
    }

    #[test]
    fn apply_module_filter_exclude_drops_instrumentation_invariant_modules() {
        let loaded = vec![a("my_app"), a("cover_server")];
        let filter = ModuleFilter::Exclude(vec![a("my_app")]);
        let result = apply_module_filter(&filter, &loaded);
        assert!(
            result.is_empty(),
            "cover_server must be dropped even though the caller excluded only my_app"
        );
    }

    // ---- parse_loaded_atoms ----

    #[test]
    fn parse_loaded_atoms_proper_list_of_atoms() {
        let reply = Term::List {
            elements: vec![
                Term::Atom(a("mod_a")),
                Term::Atom(a("mod_b")),
                Term::Atom(a("mod_c")),
            ],
            tail: Box::new(Term::Nil),
        };
        let result = parse_loaded_atoms(reply).unwrap();
        assert_eq!(result.len(), 3);
        assert_eq!(result[0].as_str(), "mod_a");
        assert_eq!(result[2].as_str(), "mod_c");
    }

    #[test]
    fn parse_loaded_atoms_nil_gives_empty_vec() {
        let result = parse_loaded_atoms(Term::Nil).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn parse_loaded_atoms_non_atom_element_is_unexpected_reply() {
        let reply = Term::List {
            elements: vec![Term::SmallInteger(42)],
            tail: Box::new(Term::Nil),
        };
        assert!(matches!(
            parse_loaded_atoms(reply),
            Err(CoverClientError::UnexpectedReply { .. })
        ));
    }

    #[test]
    fn parse_loaded_atoms_improper_list_is_unexpected_reply() {
        let reply = Term::List {
            elements: vec![Term::Atom(a("mod_a"))],
            tail: Box::new(Term::Atom(a("tail"))),
        };
        assert!(matches!(
            parse_loaded_atoms(reply),
            Err(CoverClientError::UnexpectedReply {
                context: "erlang:loaded/0",
                ..
            })
        ));
    }

    #[test]
    fn parse_loaded_atoms_badrpc_preserves_reason() {
        let reason = Term::Tuple(vec![Term::Atom(a("EXIT")), Term::Atom(a("undef"))]);
        let reply = Term::Tuple(vec![Term::Atom(a("badrpc")), reason.clone()]);

        match parse_loaded_atoms(reply) {
            Err(CoverClientError::BadRpc {
                call,
                reason: actual,
            }) => {
                assert_eq!(call, "erlang:loaded/0");
                assert_eq!(actual.as_ref(), &reason);
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    // ---- fan_to_fleet ----

    #[test]
    fn fan_to_fleet_success_lands_in_successes() {
        let fan: FanOutResult<Result<u32, CoverClientError>, FanOutError> = FanOutResult {
            successes: vec![(node("peer@host"), Ok(42u32))],
            failures: vec![],
            skipped: vec![],
        };
        let fleet = fan_to_fleet(fan);
        assert_eq!(fleet.successes.len(), 1);
        assert_eq!(fleet.failures.len(), 0);
        assert_eq!(fleet.skipped.len(), 0);
        assert_eq!(fleet.successes[0].1, 42u32);
    }

    #[test]
    fn fan_to_fleet_inner_err_becomes_failure() {
        let cover_err = CoverClientError::UnexpectedReply {
            context: "test",
            term: erly_etf::TermDescription::OtherShape,
        };
        let fan: FanOutResult<Result<u32, CoverClientError>, FanOutError> = FanOutResult {
            successes: vec![(node("peer@host"), Err(cover_err))],
            failures: vec![],
            skipped: vec![],
        };
        let fleet = fan_to_fleet(fan);
        assert_eq!(fleet.successes.len(), 0);
        assert_eq!(fleet.failures.len(), 1);
    }

    #[test]
    fn fan_to_fleet_timeout_failure_is_fleet_timeout() {
        let fan: FanOutResult<Result<u32, CoverClientError>, FanOutError> = FanOutResult {
            successes: vec![],
            failures: vec![(node("peer@host"), FanOutError::Timeout)],
            skipped: vec![],
        };
        let fleet = fan_to_fleet(fan);
        assert_eq!(fleet.failures.len(), 1);
        assert!(matches!(
            fleet.failures[0].1,
            crate::cluster::fanout::FleetError::Timeout
        ));
    }
}

// ---- retry-safety classification ----

#[cfg(test)]
mod begin_peer_retry_classification {
    use dreamvm_test_support::otp_harness::mock::MockAdapter;

    use super::*;
    use crate::cover::blocking::types::CoverageMode;

    fn test_rpc() -> Rpc {
        let caller =
            LocalCaller::try_from_raw(NodeName::parse("erly@host").expect("valid node name"), 7)
                .expect("nonzero literal");
        Rpc::new(caller, false)
    }

    /// A timed-out fan-out worker may still complete late and mutate the
    /// peer without custody, so only pre-dispatch churn is retryable at
    /// the pool level.
    #[test]
    fn fan_out_timeout_is_not_retryable() {
        assert!(!fan_out_failure_retryable(&FanOutError::Timeout));
        assert!(fan_out_failure_retryable(&FanOutError::PeerGone));
    }

    /// A native setup whose `set_coverage_mode` reply is missing or
    /// undecodable must not blindly retry when the direct reset also
    /// fails: the peer's node-global coverage mode is unknown.
    #[test]
    fn unconfirmed_set_coverage_mode_marks_mutated_on_failed_reset() {
        let mut rpc = test_rpc();
        let replies = vec![
            Term::Atom(Atom::known("true")), // code:coverage_support/0 -> native viable
            Term::Nil,                       // erlang:loaded/0 -> no modules
            Term::SmallInteger(1),           // code:set_coverage_mode/1 -> parse error
            Term::SmallInteger(1),           // reset -> parse error too
        ];
        let (mut adapter, _sent) = MockAdapter::new(replies);

        let mut cs = PeerCoverState {
            owner_pid: rpc.self_pid().clone(),
            anchor_pid: None,
            instrumented: Vec::new(),
            resolved_path: CoverPath::Native,
            mode: CoverageMode::FunctionCounters,
            form_patch_states: Vec::new(),
        };
        let config = CoverConfig {
            path: CoverPath::Native,
            mode: CoverageMode::FunctionCounters,
            anchor_policy: AnchorPolicy::NoAnchor,
            module_filter: ModuleFilter::Include(vec![]),
            companion_required_for_form_patch: false,
        };

        let err = begin_peer(
            &mut rpc,
            &mut adapter,
            &mut cs,
            &config,
            Duration::from_secs(2),
        )
        .expect_err("an undecodable mode reply must fail the attempt");
        assert!(
            matches!(err, BeginPeerError::Mutated { .. }),
            "unknown coverage mode must classify as Mutated, got {err:?}"
        );
    }

    /// A mode write refused by the peer surfaces as a badrpc envelope, and
    /// the direct reset that follows succeeds, so the attempt classifies as
    /// a clean retryable setup failure that keeps the peer's typed cause:
    /// a fully-failed begin must be able to report that refusal instead of
    /// a generic marker.
    #[test]
    fn refused_mode_write_setup_failure_carries_typed_cause() {
        let mut rpc = test_rpc();
        let denied = Term::Tuple(vec![
            Term::Atom(Atom::known("badrpc")),
            Term::Atom(Atom::known("denied")),
        ]);
        let replies = vec![
            Term::Atom(Atom::known("true")), // code:coverage_support/0 -> native viable
            Term::Nil,                       // erlang:loaded/0 -> no modules
            denied,                          // code:set_coverage_mode/1 -> refused
            Term::Atom(Atom::known("none")), // direct reset -> succeeds
        ];
        let (mut adapter, _sent) = MockAdapter::new(replies);

        let mut cs = PeerCoverState {
            owner_pid: rpc.self_pid().clone(),
            anchor_pid: None,
            instrumented: Vec::new(),
            resolved_path: CoverPath::Native,
            mode: CoverageMode::Function,
            form_patch_states: Vec::new(),
        };
        let config = CoverConfig {
            path: CoverPath::Native,
            mode: CoverageMode::Function,
            anchor_policy: AnchorPolicy::NoAnchor,
            module_filter: ModuleFilter::Include(vec![]),
            companion_required_for_form_patch: false,
        };

        let err = begin_peer(
            &mut rpc,
            &mut adapter,
            &mut cs,
            &config,
            Duration::from_secs(2),
        )
        .expect_err("a refused mode write must fail the attempt");
        match err {
            BeginPeerError::Setup {
                retryable, error, ..
            } => {
                assert!(retryable, "a badrpc mode refusal stays retryable");
                match error {
                    CoverClientError::BadRpc { call, reason } => {
                        assert_eq!(call, "code:set_coverage_mode/1");
                        assert!(
                            matches!(reason.as_ref(), Term::Atom(a) if a.as_str() == "denied"),
                            "the peer's refusal reason must be preserved, got {reason:?}"
                        );
                    }
                    other => panic!("expected BadRpc, got {other:?}"),
                }
            }
            other => panic!("expected Setup, got {other:?}"),
        }
    }

    /// A fully-failed begin reports a typed cause as the chained source;
    /// without one it keeps the generic marker.
    #[test]
    fn total_begin_failure_chains_the_typed_cause() {
        let cause = CoverClientError::BadRpc {
            call: "code:set_coverage_mode/1",
            reason: Box::new(Term::Atom(Atom::known("denied"))),
        };
        let err = total_begin_failure(Some(cause));
        let CoverClientError::Cluster { source } = &err else {
            panic!("expected Cluster, got {err:?}");
        };
        let CoverClientError::BadRpc { call, reason } = source
            .downcast_ref::<CoverClientError>()
            .expect("cover cause")
        else {
            panic!("expected the chained cause to be BadRpc, got {source:?}");
        };
        assert_eq!(*call, "code:set_coverage_mode/1");
        assert!(
            matches!(reason.as_ref(), Term::Atom(a) if a.as_str() == "denied"),
            "the refusal reason must survive the chain, got {reason:?}"
        );

        let generic = total_begin_failure(None);
        assert!(
            generic.to_string().contains("no peers initialized"),
            "no typed cause keeps the generic marker, got {generic}"
        );
    }

    /// A retry pass re-queues peers worth another attempt: pool-level
    /// churn (`None`, a peer still reconnecting when the pass dispatched)
    /// keeps its remaining retry budget, and a retryable typed cause is
    /// re-queued and recorded. A deterministic typed cause is recorded
    /// but not re-queued.
    fn node_name(s: &str) -> NodeName {
        NodeName::parse(s).expect("valid node name")
    }

    #[test]
    fn retry_pass_requeues_churn_and_retryable_causes() {
        let churn = (node_name("churn@host"), None::<BeginPeerError>);
        let retryable = (
            node_name("retryable@host"),
            Some(BeginPeerError::Setup {
                retryable: true,
                error: CoverClientError::Timeout {
                    context: "code:set_coverage_mode/1",
                },
            }),
        );
        let deterministic = (
            node_name("deterministic@host"),
            Some(BeginPeerError::Setup {
                retryable: false,
                error: CoverClientError::CoverModeUnsupported {
                    mode: CoverageMode::Branch,
                    path: CoverPath::Native,
                },
            }),
        );

        let (pending, last) = partition_retry_pass(vec![churn, retryable, deterministic], None);
        let names: Vec<&str> = pending.iter().map(|n| n.as_str()).collect();
        assert_eq!(
            names,
            ["churn@host", "retryable@host"],
            "churn and retryable peers keep their remaining attempts, got {names:?}"
        );
        let Some(CoverClientError::CoverModeUnsupported { mode, .. }) = &last else {
            panic!("the deterministic cause must be recorded, got {last:?}");
        };
        assert_eq!(*mode, CoverageMode::Branch);
    }

    /// The cause classifier: transport-, reply-, and anchor-shaped causes
    /// may have hit the transient first-contact close the retry loop
    /// exists for; deterministic configuration causes cannot succeed on a
    /// retry (the transient `get_object_code` race behind
    /// `InstrumentationFailed` is why that variant stays retryable).
    #[test]
    fn retryable_setup_error_classification() {
        let retryable = [
            CoverClientError::Adapter {
                source: Box::new(std::io::Error::other("closed")),
            },
            CoverClientError::Timeout {
                context: "code:coverage_support/0",
            },
            CoverClientError::NodeDown {
                context: "code:coverage_support/0",
            },
            CoverClientError::BadRpc {
                call: "code:coverage_support/0",
                reason: Box::new(Term::Nil),
            },
            CoverClientError::UnexpectedReply {
                context: "code:coverage_support/0",
                term: TermDescription::OtherShape,
            },
            CoverClientError::AnchorRequired {
                reason: "orphaned install",
            },
            CoverClientError::InstrumentationFailed {
                module: Atom::known("cov"),
                reason: "code:get_object_code/1 returned error".to_owned(),
            },
        ];
        for err in &retryable {
            assert!(retryable_setup_error(err), "expected retryable: {err:?}");
        }

        let deterministic = [
            CoverClientError::CoverNotAvailable {
                reason: "coverage_support() = false".to_owned(),
            },
            CoverClientError::CoverModeUnsupported {
                mode: CoverageMode::Branch,
                path: CoverPath::Native,
            },
            CoverClientError::CompanionRequired { reason: "probe" },
            CoverClientError::AlreadyCovered {
                module: Atom::known("cov"),
            },
            CoverClientError::FormPatchDeferred {
                reason: "no abstract_code",
            },
            CoverClientError::Cluster {
                source: Box::from("no peers initialized"),
            },
        ];
        for err in &deterministic {
            assert!(
                !retryable_setup_error(err),
                "expected non-retryable: {err:?}"
            );
        }
    }
}

// ---- drive_pending missing-reply classification ----

#[cfg(test)]
mod drive_pending_classification {
    use dreamvm_test_support::otp_harness::mock::MockAdapter;

    use super::*;
    use crate::deps::erly_rpc::LocalCaller;

    fn a(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("fits OTP cap")
    }

    fn test_rpc() -> Rpc {
        let caller =
            LocalCaller::try_from_raw(NodeName::parse("erly@host").expect("valid node name"), 7)
                .expect("nonzero literal");
        Rpc::new(caller, false)
    }

    /// A reply deadline with no reply is the typed `Timeout`, not a
    /// malformed-reply `UnexpectedReply`: no reply term exists to describe.
    #[test]
    fn no_reply_within_deadline_is_typed_timeout() {
        let mut rpc = test_rpc();
        let (mut adapter, _sent) = MockAdapter::new(vec![]);
        let (pending_id, msg) = rpc.call(a("code"), a("coverage_support"), Term::Nil);
        adapter.send(msg).expect("send");

        let err = drive_pending(
            &mut adapter,
            &mut rpc,
            pending_id,
            Duration::from_millis(50),
            "code:coverage_support/0",
        )
        .expect_err("no reply must time out");
        assert!(
            matches!(&err, CoverClientError::Timeout { context } if *context == "code:coverage_support/0"),
            "got {err:?}"
        );
    }

    /// A channel close before the reply is the typed `NodeDown`, not a
    /// malformed-reply `UnexpectedReply`.
    #[test]
    fn closed_channel_is_typed_node_down() {
        let mut rpc = test_rpc();
        let (mut adapter, _sent) = MockAdapter::dropping_after_send();
        let (pending_id, msg) = rpc.call(a("code"), a("coverage_support"), Term::Nil);
        adapter.send(msg).expect("send");

        let err = drive_pending(
            &mut adapter,
            &mut rpc,
            pending_id,
            Duration::from_secs(2),
            "code:coverage_support/0",
        )
        .expect_err("closed channel must surface NodeDown");
        assert!(
            matches!(&err, CoverClientError::NodeDown { context } if *context == "code:coverage_support/0"),
            "got {err:?}"
        );
    }

    #[test]
    fn begin_peer_rollback_passes_nonzero_action_count_to_cleanup_anchor() {
        const BOOL_OPS_BEAM: &[u8] =
            include_bytes!("../../../../erly-syntax/tests/fixtures/bool_ops.beam");
        let pid = Pid::new(a("peer@host"), 1, 0, 1);
        let owner = erly_symbols::Ref::new(a("peer@host"), 1, &[1, 2, 3]).expect("valid ref");
        let replies = vec![
            // 1. erlang:loaded -> [bool_ops]
            Term::List {
                elements: vec![Term::Atom(a("bool_ops"))],
                tail: Box::new(Term::Nil),
            },
            // 2-4. Anchor::install
            Term::List {
                elements: vec![Term::SmallInteger(b'2'), Term::SmallInteger(b'7')],
                tail: Box::new(Term::Nil),
            },
            Term::SmallInteger(crate::deps::erly_companion_beams::COMPANION_PROTOCOL_VSN as u8),
            Term::Tuple(vec![Term::Atom(a("ok")), Term::Pid(pid)]),
            // 5. companion probe -> true
            Term::Atom(a("true")),
            // 6. get_object_code -> {bool_ops, Beam, Path}
            Term::Tuple(vec![
                Term::Atom(a("bool_ops")),
                Term::Binary(BOOL_OPS_BEAM.to_vec()),
                Term::Binary(b"/tmp/bool_ops.beam".to_vec()),
            ]),
            // 7. cover_instrument -> {ok, Owner}
            Term::Tuple(vec![Term::Atom(a("ok")), Term::Reference(owner)]),
            // 8. update_anchor -> {badrpc, nodedown}
            Term::Tuple(vec![Term::Atom(a("badrpc")), Term::Atom(a("nodedown"))]),
            // 9. fp_uncover_all -> ok
            Term::Atom(a("ok")),
            // 10. cleanup_anchor -> ok
            Term::Atom(a("ok")),
        ];
        let (mut adapter, sent) = MockAdapter::new(replies);
        let mut rpc = test_rpc();
        let mut cs = PeerCoverState {
            owner_pid: rpc.self_pid().clone(),
            anchor_pid: None,
            instrumented: Vec::new(),
            resolved_path: CoverPath::FormPatch,
            mode: CoverageMode::Function,
            form_patch_states: Vec::new(),
        };
        let config = CoverConfig {
            path: CoverPath::FormPatch,
            mode: CoverageMode::Function,
            anchor_policy: AnchorPolicy::RequireAnchor,
            module_filter: ModuleFilter::Include(vec![a("bool_ops")]),
            companion_required_for_form_patch: true,
        };
        let mut mutated = false;
        assert!(
            begin_peer_with_rollback_flag(
                &mut rpc,
                &mut adapter,
                &mut cs,
                &config,
                Duration::from_secs(2),
                &mut mutated,
            )
            .is_err()
        );
        let msgs = sent.lock().unwrap();
        let cleanup_args = msgs
            .iter()
            .find_map(|m| match m {
                crate::deps::erly_erldist::DistMessage::RegSend {
                    message: Term::Tuple(env),
                    ..
                } if env.len() >= 3 => match &env[2] {
                    Term::Tuple(call)
                        if call.len() >= 4
                            && matches!(&call[1], Term::Atom(m) if m.as_str() == "erly_companion")
                            && matches!(&call[2], Term::Atom(f) if f.as_str() == "cleanup_anchor") =>
                    {
                        match &call[3] {
                            Term::List { elements, .. } => Some(elements.clone()),
                            _ => None,
                        }
                    }
                    _ => None,
                },
                _ => None,
            })
            .expect("cleanup_anchor must be dispatched");
        assert_eq!(
            cleanup_args[1],
            Term::Integer(1),
            "cluster rollback cleanup_anchor must carry non-zero action_count"
        );
    }
}

#[cfg(test)]
mod owner_connection_guard {
    use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_rpc};
    use erly_symbols::{Atom, Pid};

    use super::*;

    fn state_with_owner(owner_pid: Pid) -> PeerCoverState {
        PeerCoverState {
            owner_pid,
            anchor_pid: None,
            instrumented: Vec::new(),
            resolved_path: CoverPath::FormPatch,
            mode: CoverageMode::Function,
            form_patch_states: Vec::new(),
        }
    }

    /// Survey operations must reject state recorded for an earlier
    /// connection: after a same-name reconnect the recorded inventory and
    /// anchor lease describe the previous node.
    #[test]
    fn snapshot_rejects_state_from_an_older_connection() {
        let mut rpc = mock_rpc();
        let (mut adapter, _sent) = MockAdapter::new(vec![]);
        let cs = state_with_owner(Pid::new(Atom::known("other@127.0.0.1"), 1, 0, 1));
        let err = peer_snapshot(&mut rpc, &mut adapter, &cs, Duration::from_millis(50))
            .expect_err("stale state must be rejected");
        assert!(
            matches!(err, CoverClientError::Cluster { .. }),
            "expected the stale-state error, got {err:?}"
        );
    }

    /// The same state recorded under the current connection is fresh.
    #[test]
    fn snapshot_accepts_state_from_the_current_connection() {
        let mut rpc = mock_rpc();
        let (mut adapter, _sent) = MockAdapter::new(vec![]);
        let cs = state_with_owner(rpc.self_pid().clone());
        peer_snapshot(&mut rpc, &mut adapter, &cs, Duration::from_millis(50))
            .expect("state from the current connection is fresh");
    }
}
