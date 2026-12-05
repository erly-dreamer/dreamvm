use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::cluster::{Session, SessionError};
use crate::deps::erly_dist_pool_blocking::{FanOutError, FanOutResult, Pool, SkipReason};
use erly_symbols::{Atom, NodeName};

use crate::cluster::fanout::error::{FleetError, session_error_to_fleet_error};
use crate::cluster::fanout::fingerprint::HealthFingerprint;
use crate::cluster::fanout::partition::PartitionView;
use crate::cluster::fanout::result::FleetResult;
use crate::cluster::system::{StatisticsKey, StatisticsValue, SystemInfoKey, SystemInfoValue};

/// Per-peer deadline ceiling for the pool-level `fan_out` dispatcher.
///
/// Each fleet verb carries its own per-RPC `timeout`; this constant bounds
/// how long the pool's dispatcher will wait for any peer's outcome, even if
/// the verb timeout alone would not. It does not cancel caller work: a
/// closure that keeps running still occupies its worker thread, but its
/// late result is reported as [`FleetError::Timeout`] once the ceiling
/// elapses. Set well above any realistic fleet verb timeout.
const POOL_FAN_OUT_CEILING: Duration = Duration::from_secs(600);

fn extract_process_count(
    value: SystemInfoValue,
    context: &'static str,
) -> Result<u64, crate::cluster::ReplyParseError> {
    match value {
        SystemInfoValue::UnsignedInteger(count) => Ok(count),
        other => Err(crate::cluster::ReplyParseError::UnexpectedShape {
            context,
            got: crate::cluster::system::describe_system_info_value(&other),
        }),
    }
}

/// Ergonomics layer for fleet-wide cluster queries.
///
/// Wraps a mutable [`Pool`] and exposes typed fleet-wide verbs. Each verb
/// fans out over every `Up` peer via the pool's `fan_out` primitive; per-target
/// failure isolation means a misbehaving peer lands in [`FleetResult::failures`]
/// while the rest continue.
///
/// RPC state is owned by the pool's per-peer worker threads; this session
/// holds no per-peer cache. The worker creates a fresh `Rpc` on each
/// (re)connect and resets it on reconnect automatically.
///
/// A `FleetSession` takes exclusive (`&mut`) access to the pool for its
/// lifetime; there is no shared-reference API. A caller wanting concurrent
/// surveys wraps the pool itself with `Mutex<Pool<A>>` and rebuilds a
/// `FleetSession` per access.
pub struct FleetSession<'a, A: crate::deps::erly_erldist::Adapter + Send + 'static> {
    pool: &'a mut Pool<A>,
}

impl<'a, A> FleetSession<'a, A>
where
    A: crate::deps::erly_erldist::Adapter + Send + 'static,
{
    /// Create a new `FleetSession`.
    ///
    /// RPC identity is managed by the pool's per-peer worker threads; no
    /// additional arguments are needed.
    pub fn new(pool: &'a mut Pool<A>) -> Self {
        FleetSession { pool }
    }

    // -----------------------------------------------------------------------
    // Core fan_out primitive
    // -----------------------------------------------------------------------

    /// Run `op` against every peer currently in `Up` state.
    ///
    /// Dispatches to all `Up` peers in [`NodeName`] lexicographic order. Each
    /// peer's closure runs on its worker thread.
    ///
    /// Per-peer RPC deadlines are enforced inside the closure via the
    /// `erly_inspect::cluster::Session` verbs (e.g. `Session::system_info_one(key, timeout)`).
    /// The pool-level safety ceiling is internal (`POOL_FAN_OUT_CEILING`).
    ///
    /// The closure receives `&mut Session<'_, A>`, a transient session
    /// wrapping the worker-thread Rpc and adapter for one call. Rpc state
    /// (pending IDs, etc.) persists across calls on the worker thread.
    ///
    /// Failure isolation: a closure returning `Err` records in
    /// [`FleetResult::failures`] without interrupting subsequent peers.
    pub fn fan_out<F, R>(&mut self, op: F) -> FleetResult<R>
    where
        F: Fn(&mut Session<'_, A>) -> Result<R, SessionError<A::Error>>
            + Send
            + Sync
            + Clone
            + 'static,
        R: Send + 'static,
    {
        let pool_result: FanOutResult<Result<R, SessionError<A::Error>>, FanOutError> =
            self.pool.fan_out(
                move |_node, adapter, rpc| {
                    let mut session = Session::new(rpc, adapter);
                    op(&mut session)
                },
                POOL_FAN_OUT_CEILING,
            );

        // Split successes into Ok and Err buckets; pool-level failures go to failures.
        let mut successes: Vec<(NodeName, R)> = Vec::new();
        let mut failures: Vec<(NodeName, FleetError)> = Vec::new();

        for (node, result) in pool_result.successes {
            match result {
                Ok(r) => successes.push((node, r)),
                Err(e) => failures.push((node, session_error_to_fleet_error(e))),
            }
        }
        for (node, e) in pool_result.failures {
            let fleet_err = match e {
                FanOutError::Timeout => FleetError::Timeout,
                // Pool churn: the pool lost the peer's outcome (the peer
                // was unavailable at dispatch, or its worker's reply
                // channel disconnected before an outcome was returned).
                // Distinct
                // from a dist-layer mid-call disconnect (which arrives as
                // `SessionError::NodeDown` on the success path with a real
                // `NodeDownReason`). Keep the two apart so a caller can tell
                // "pool lost the peer" from "connection dropped mid-RPC."
                FanOutError::PeerGone => FleetError::PeerGone { node: node.clone() },
            };
            failures.push((node, fleet_err));
        }

        let skipped: Vec<(NodeName, SkipReason)> = pool_result.skipped;

        FleetResult {
            successes,
            failures,
            skipped,
        }
    }

    // -----------------------------------------------------------------------
    // Typed cluster-wide queries
    // -----------------------------------------------------------------------

    /// Call `erlang:system_info(process_count)` on every peer.
    pub fn process_count(&mut self, timeout: Duration) -> FleetResult<u64> {
        self.fan_out(move |s| {
            let val = s.system_info_one(SystemInfoKey::ProcessCount, timeout)?;
            extract_process_count(val, "system_info(process_count)")
                .map_err(|reason| SessionError::BadReply { reason })
        })
    }

    /// Call `erlang:nodes()` on every peer.
    pub fn nodes_view(&mut self, timeout: Duration) -> FleetResult<Vec<NodeName>> {
        self.fan_out(move |s| s.nodes(timeout))
    }

    /// Call `erlang:nodes(connected)` on every peer: visible and hidden.
    pub fn nodes_connected_view(&mut self, timeout: Duration) -> FleetResult<Vec<NodeName>> {
        self.fan_out(move |s| s.nodes_connected(timeout))
    }

    /// Call `erlang:registered()` on every peer.
    pub fn registered_locally(
        &mut self,
        timeout: Duration,
    ) -> FleetResult<Vec<crate::cluster::process::RegisteredEntry>> {
        self.fan_out(move |s| s.registered(timeout))
    }

    /// Call `erlang:whereis(name)` on every peer.
    pub fn whereis_locally(
        &mut self,
        name: Atom,
        timeout: Duration,
    ) -> FleetResult<Option<crate::cluster::process::WhereisTarget>> {
        self.fan_out(move |s| s.whereis(name.clone(), timeout))
    }

    /// Call `application:which_applications()` on every peer.
    pub fn applications(
        &mut self,
        timeout: Duration,
    ) -> FleetResult<Vec<crate::cluster::app::ApplicationEntry>> {
        self.fan_out(move |s| s.which_applications(timeout))
    }

    /// Call `erlang:system_info(key)` on every peer.
    pub fn system_info(
        &mut self,
        key: SystemInfoKey,
        timeout: Duration,
    ) -> FleetResult<SystemInfoValue> {
        self.fan_out(move |s| s.system_info_one(key.clone(), timeout))
    }

    /// Call `erlang:memory()` on every peer.
    pub fn memory(
        &mut self,
        timeout: Duration,
    ) -> FleetResult<crate::cluster::system::MemorySnapshot> {
        self.fan_out(move |s| s.memory(timeout))
    }

    /// Call `ets:all()` on every peer.
    pub fn ets_tables(
        &mut self,
        timeout: Duration,
    ) -> FleetResult<Vec<crate::cluster::ets::EtsTableId>> {
        self.fan_out(move |s| s.ets_all(timeout))
    }

    // -----------------------------------------------------------------------
    // Aggregation helpers
    // -----------------------------------------------------------------------

    /// Search every peer for a locally-registered name.
    ///
    /// Returns the first match in the pool's lexicographic [`NodeName`]
    /// dispatch order, even when another peer failed to answer. Returns
    /// `Ok(None)` only when every dispatched peer answered `undefined`. If no
    /// peer found the name and any dispatched peer failed, returns the error
    /// from the lexicographically first failed peer. Returns
    /// [`FleetError::NoPeers`] when no peer was dispatched.
    pub fn whereis_anywhere(
        &mut self,
        name: Atom,
        timeout: Duration,
    ) -> Result<Option<(NodeName, crate::cluster::process::WhereisTarget)>, FleetError> {
        let result = self.whereis_locally(name, timeout);

        if result.successes.is_empty() && result.failures.is_empty() {
            return Err(FleetError::NoPeers);
        }

        for (node, opt_target) in result.successes {
            if let Some(target) = opt_target {
                return Ok(Some((node, target)));
            }
        }

        match result
            .failures
            .into_iter()
            .min_by(|(left, _), (right, _)| left.cmp(right))
        {
            Some((_node, error)) => Err(error),
            None => Ok(None),
        }
    }

    /// Snapshot every peer's view of the cluster (visible AND hidden connections).
    pub fn cluster_topology(&mut self, timeout: Duration) -> FleetResult<Vec<NodeName>> {
        self.nodes_connected_view(timeout)
    }

    /// Gather a lightweight health fingerprint from every peer.
    ///
    /// Each peer's fingerprint is three sequential reads on that peer:
    /// `erlang:system_info(process_count)`, `erlang:memory/0` (keeping its
    /// `total` entry), and `erlang:statistics(run_queue)`. Each read is
    /// bounded by `timeout`, so one peer's fingerprint can take up to
    /// `3 * timeout`. The capture timestamp is taken once, before the reads.
    pub fn health_fingerprints(&mut self, timeout: Duration) -> FleetResult<HealthFingerprint> {
        self.fan_out(move |s| {
            let at = Instant::now();

            let pc_val = s.system_info_one(SystemInfoKey::ProcessCount, timeout)?;
            let process_count =
                extract_process_count(pc_val, "system_info(process_count) in health_fingerprint")
                    .map_err(|reason| SessionError::BadReply { reason })?;

            let mem = s.memory(timeout)?;
            let memory_total = match mem.total {
                Some(n) => n,
                None => {
                    return Err(SessionError::BadReply {
                        reason: crate::cluster::ReplyParseError::MissingField {
                            context: "memory.total in health_fingerprint",
                            field: "total",
                        },
                    });
                }
            };

            let rq_val = s.statistics(StatisticsKey::RunQueue, timeout)?;
            let run_queue = match rq_val {
                StatisticsValue::Integer(n) => {
                    u32::try_from(n).map_err(|_| SessionError::BadReply {
                        reason: crate::cluster::ReplyParseError::UnexpectedShape {
                            context: "statistics(run_queue) value exceeds u32 range",
                            got: crate::cluster::TermDescription::Integer,
                        },
                    })?
                }
                other => {
                    return Err(SessionError::BadReply {
                        reason: crate::cluster::ReplyParseError::UnexpectedShape {
                            context: "statistics(run_queue) in health_fingerprint",
                            got: crate::cluster::system::describe_statistics_value(&other),
                        },
                    });
                }
            };

            Ok(HealthFingerprint {
                process_count,
                memory_total,
                run_queue,
                at,
            })
        })
    }

    /// Compare every peer's `nodes(connected)` view to detect partition-like splits.
    ///
    /// Returns [`FleetError::NoPeers`] only when the survey produced no
    /// successes and no failures: every peer was skipped (nothing was
    /// dispatched) or the pool was empty. The per-peer skip reasons are not
    /// carried on the error: a caller that needs the skip list in that
    /// case should call [`FleetSession::nodes_connected_view`] directly and
    /// inspect its `skipped` bucket. Otherwise returns a
    /// [`PartitionView`] whose `consensus_set` / `disagreement` are computed
    /// over the peers that answered, with the peers that failed to answer
    /// carried in [`PartitionView::unreachable`] and the peers that were not
    /// dispatched to carried in [`PartitionView::skipped`]. The failed and
    /// skipped peers are *not* silently folded into the consensus: a caller
    /// must inspect those sets to tell "node unreachable" from "node sees a
    /// different cluster," rather than reading a falsely-confident consensus
    /// computed over a partial subset.
    pub fn partition_view(&mut self, timeout: Duration) -> Result<PartitionView, FleetError> {
        let result = self.nodes_connected_view(timeout);

        // `NoPeers` means no peer was dispatched: successes and failures are
        // both empty (every peer was skipped, or the pool was empty). Skipped
        // peers do not count as "in scope" for the survey -- they were never
        // in `Up` state -- so they alone do not avert `NoPeers`.
        if result.successes.is_empty() && result.failures.is_empty() {
            return Err(FleetError::NoPeers);
        }

        let views_by_node: HashMap<NodeName, Vec<NodeName>> =
            result.successes.into_iter().collect();

        Ok(PartitionView::compute_with_outcomes(
            views_by_node,
            result.failures,
            result.skipped,
        ))
    }
}

#[cfg(test)]
mod tests {
    //! In-crate tests for FleetSession behavior using MockAdapter.
    //! Public-API routing tests live in `tests/mock_pool.rs`.

    use super::*;
    use crate::deps::erly_dist_pool_blocking::{
        ConnectError, PoolConfig, PoolEvent, ReconnectPolicy,
    };
    use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_local_caller};
    use erly_etf::Term;
    use std::sync::{Arc, Mutex};

    fn node(s: &str) -> NodeName {
        NodeName::parse(s).expect("valid node name in test")
    }

    #[test]
    fn process_count_value_preserves_unexpected_shape() {
        let error = extract_process_count(
            SystemInfoValue::Boolean(false),
            "system_info(process_count)",
        )
        .expect_err("boolean is not a process count");

        assert_eq!(
            error,
            crate::cluster::ReplyParseError::UnexpectedShape {
                context: "system_info(process_count)",
                got: crate::cluster::TermDescription::Atom("false".to_owned()),
            }
        );
    }

    /// With the ADR 0030 thread-per-peer pool, the Rpc lives on the worker thread.
    /// A reconnect (Up->Down->Up) creates a fresh Rpc on the worker, so stale
    /// pending IDs and the dead connection's close state are dropped.
    ///
    /// This test drives the full cycle: the first adapter closes on its very
    /// first poll, the worker observes PeerDown and reconnects automatically
    /// onto the healthy adapter, and the next fan_out issues a real RPC
    /// through the worker. The healthy mock answers `erlang:node/0`, so the
    /// post-reconnect probe can only succeed on a fresh working Rpc: one
    /// that reused the closed connection fails at
    /// `Session::drive_with_deadline`'s once-closed short-circuit as
    /// `NodeDown`.
    #[test]
    fn reconnect_within_window_works_with_worker_rpc() {
        let peer = node("recycle_a@127.0.0.1");
        let peer_atom = Atom::known("recycle_a@127.0.0.1");

        let queue: Arc<Mutex<std::collections::VecDeque<MockAdapter>>> = Arc::new(Mutex::new(
            vec![
                MockAdapter::closing().0,
                // Healthy second connection: one canned `erlang:node/0`
                // reply for the post-reconnect probe.
                MockAdapter::new(vec![Term::Atom(peer_atom.clone())]).0,
            ]
            .into_iter()
            .collect(),
        ));
        let queue_c = queue.clone();
        let config = PoolConfig {
            reconnect: ReconnectPolicy::FixedDelay {
                delay: Duration::ZERO,
                max_attempts: None,
            },
            tick_interval: Duration::from_millis(1),
            max_pending_events: 64,
            fan_out_wait_connecting: false,
            jitter_seed: None,
        };
        let local = mock_local_caller();
        let mut pool = Pool::with_connector(config, local.clone(), move |_node| {
            queue_c
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| ConnectError::message("queue empty".to_owned()))
        });
        pool.add_peer(peer.clone());

        // Wait until the peer snapshot is Up AND a PeerDown has been observed.
        // The closing adapter fires Closed on its very first poll, so the
        // worker cycles: PeerUp(closing) -> PeerDown -> PeerUp(healthy).
        // We require PeerDown before proceeding so we know the snapshot
        // reflects the STABLE second connection, not the transient first one.
        //
        // Approach: a single accumulating loop that processes all events until
        // both conditions are met. If only PeerUp(closing) has arrived but
        // PeerDown has not, saw_down stays false and we keep polling. Once
        // PeerDown arrives and healthy_count() reflects PeerUp(healthy), both
        // conditions are met and we break.
        //
        // 30s budget: under workspace-parallel preflight with many concurrent
        // test binaries, the worker thread may be starved. The closing adapter
        // fires Closed immediately (no idle sleep), so PeerDown arrives very
        // soon after the worker is first scheduled -- typically within 10ms,
        // but occasionally several seconds under extreme load.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut saw_down = false;
        let mut saw_up2 = false;
        loop {
            let events = pool.poll_events(Duration::from_millis(10));
            for e in &events {
                match e {
                    PoolEvent::PeerDown { node, .. } if *node == peer => saw_down = true,
                    PoolEvent::PeerUp { node, .. } if *node == peer && saw_down => saw_up2 = true,
                    _ => {}
                }
            }
            // Re-check snapshot after events are processed.
            if saw_up2 && pool.healthy_count() >= 1 {
                break;
            }
            if std::time::Instant::now() >= deadline {
                panic!(
                    "closing-adapter cycle did not complete within 30s \
                     (saw_down={saw_down}, saw_up2={saw_up2})"
                );
            }
        }

        // The worker reconnected onto the healthy adapter with a fresh Rpc.
        // Probe the peer through a fan_out so the RPC runs on the worker
        // thread: the healthy mock's reply completes the round trip, and a
        // worker that reused the closed Rpc short-circuits the probe as
        // `NodeDown`.
        let mut fleet = FleetSession::new(&mut pool);
        let result = fleet.fan_out(move |s| s.probe(Duration::from_secs(5)));
        assert!(
            result.failures.is_empty() && result.skipped.is_empty(),
            "probe after the observed reconnect should run, got: {result:?}"
        );
        assert_eq!(
            result.success_count(),
            1,
            "exactly one probed peer, got: {result:?}"
        );
        assert_eq!(
            result.successes[0].1, peer_atom,
            "probe should return the peer's node name, got: {:?}",
            result.successes[0].1
        );
    }
}
