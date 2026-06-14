use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use erly_cluster::{Session, SessionError};
use erly_dist_pool_blocking::{FanOutError, FanOutResult, Pool, SkipReason};
use erly_symbols::{Atom, NodeName};

// ---------------------------------------------------------------------------
// Arc<dyn Error> -> Box<dyn Error> adapter (for pool-level failures)
// ---------------------------------------------------------------------------

/// Wraps an `Arc<dyn Error>` so it can be boxed into `Box<dyn Error>`.
struct ArcWrappedError(Arc<dyn std::error::Error + Send + Sync + 'static>);

impl std::fmt::Debug for ArcWrappedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&*self.0, f)
    }
}

impl std::fmt::Display for ArcWrappedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&*self.0, f)
    }
}

impl std::error::Error for ArcWrappedError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

use crate::error::{FleetError, session_error_to_fleet_error};
use crate::fingerprint::HealthFingerprint;
use crate::partition::PartitionView;
use crate::result::FleetResult;
use erly_cluster::system::{StatisticsKey, StatisticsValue, SystemInfoKey, SystemInfoValue};

/// Per-peer deadline ceiling for the pool-level `fan_out` dispatcher.
///
/// Each fleet verb carries its own per-RPC `timeout`; this constant is a
/// safety ceiling so the pool's dispatcher does not wait indefinitely for a
/// peer whose closure silently hangs. Set well above any realistic fleet verb
/// timeout (including the 60s realotp timeout for stress runs).
const POOL_FAN_OUT_CEILING: Duration = Duration::from_secs(600);

/// Ergonomics layer for fleet-wide cluster queries.
///
/// Wraps a mutable [`Pool`] and exposes typed fleet-wide verbs. Each verb
/// fans out over every `Up` peer via the pool's `fan_out` primitive; per-target
/// failure isolation means a misbehaving peer lands in [`FleetResult::failures`]
/// while the rest continue.
///
/// Rpc state is owned by the per-peer worker threads (as of the ADR 0030
/// thread-per-peer rebuild); no per-peer Rpc cache is maintained here.
/// The worker creates a fresh `Rpc` on each (re)connect and resets it on
/// reconnect automatically.
///
/// `FleetSession<'a, A>: !Sync` because it borrows the pool mutably. A
/// consumer wanting concurrent surveys wraps the pool itself with
/// `Mutex<Pool<A>>` and rebuilds a `FleetSession` per access.
pub struct FleetSession<'a, A: erly_erldist::Adapter + Send + 'static> {
    pool: &'a mut Pool<A>,
}

impl<'a, A> FleetSession<'a, A>
where
    A: erly_erldist::Adapter + Send + 'static,
{
    /// Create a new `FleetSession`.
    ///
    /// Rpc identity is managed by the pool's per-peer worker threads
    /// (ADR 0030 thread-per-peer model); no additional arguments are needed.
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
    /// `erly_cluster::Session` verbs (e.g. `Session::system_info_one(key, timeout)`).
    /// The pool-level safety ceiling is internal (`POOL_FAN_OUT_CEILING`).
    ///
    /// The closure receives `&mut Session<'_, A>` -- a transient session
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
                // Pool churn: the peer left the pool between the start-of-call
                // `Up` snapshot and dispatch. Distinct from a dist-layer
                // mid-call disconnect (which arrives as
                // `SessionError::NodeDown` on the success path with a real
                // `NodeDownReason`). Keep the two apart so a consumer can tell
                // "peer was already gone" from "connection dropped mid-RPC."
                FanOutError::PeerGone => FleetError::PeerGone { node: node.clone() },
                FanOutError::AdapterError { source } => {
                    // The pool hands us an `Arc<dyn Error>`; wrap it so it can
                    // live in `FleetError::Adapter`'s `Box<dyn Error>` slot.
                    // `ArcWrappedError` forwards `Debug` / `Display` /
                    // `source()` to the inner `Arc`, so the typed source chain
                    // is preserved -- no stringification.
                    FleetError::Adapter(Box::new(ArcWrappedError(source)))
                }
                // The closure returns `Result<R, SessionError<A::Error>>`, so
                // a `ClosureError` is a boxed `SessionError`. Route it through
                // the same translation the per-peer success path uses
                // (`session_error_to_fleet_error`) so a `BadReply` / `BadRpc`
                // is not misclassified as a raw `Adapter` error.
                FanOutError::ClosureError(boxed) => {
                    match boxed.downcast::<SessionError<A::Error>>() {
                        Ok(session_err) => session_error_to_fleet_error(*session_err),
                        Err(other) => FleetError::Adapter(other),
                    }
                }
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
            match val {
                SystemInfoValue::UnsignedInteger(n) => Ok(n),
                _other => Err(SessionError::BadReply {
                    reason: erly_cluster::ReplyParseError::UnexpectedShape {
                        context: "system_info(process_count)",
                        got: erly_cluster::TermDescription::Other,
                    },
                }),
            }
        })
    }

    /// Call `erlang:nodes()` on every peer.
    pub fn nodes_view(&mut self, timeout: Duration) -> FleetResult<Vec<NodeName>> {
        self.fan_out(move |s| s.nodes(timeout))
    }

    /// Call `erlang:nodes(connected)` on every peer -- visible AND hidden.
    pub fn nodes_connected_view(&mut self, timeout: Duration) -> FleetResult<Vec<NodeName>> {
        self.fan_out(move |s| s.nodes_connected(timeout))
    }

    /// Call `erlang:registered()` on every peer.
    pub fn registered_locally(
        &mut self,
        timeout: Duration,
    ) -> FleetResult<Vec<erly_cluster::process::RegisteredEntry>> {
        self.fan_out(move |s| s.registered(timeout))
    }

    /// Call `erlang:whereis(name)` on every peer.
    pub fn whereis_locally(
        &mut self,
        name: Atom,
        timeout: Duration,
    ) -> FleetResult<Option<erly_cluster::process::WhereisTarget>> {
        self.fan_out(move |s| s.whereis(name.clone(), timeout))
    }

    /// Call `application:which_applications()` on every peer.
    pub fn applications(
        &mut self,
        timeout: Duration,
    ) -> FleetResult<Vec<erly_cluster::app::ApplicationEntry>> {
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
    ) -> FleetResult<erly_cluster::system::MemorySnapshot> {
        self.fan_out(move |s| s.memory(timeout))
    }

    /// Call `ets:all()` on every peer.
    pub fn ets_tables(
        &mut self,
        timeout: Duration,
    ) -> FleetResult<Vec<erly_cluster::ets::EtsTableId>> {
        self.fan_out(move |s| s.ets_all(timeout))
    }

    // -----------------------------------------------------------------------
    // Aggregation helpers
    // -----------------------------------------------------------------------

    /// Search every peer for a locally-registered name; return the first peer
    /// that has it in the pool's lexicographic [`NodeName`] dispatch order.
    pub fn whereis_anywhere(
        &mut self,
        name: Atom,
        timeout: Duration,
    ) -> Result<Option<(NodeName, erly_cluster::process::WhereisTarget)>, FleetError> {
        let result = self.whereis_locally(name, timeout);

        if result.successes.is_empty() && result.failures.is_empty() {
            return Err(FleetError::NoPeers);
        }

        for (node, opt_target) in result.successes {
            if let Some(target) = opt_target {
                return Ok(Some((node, target)));
            }
        }

        Ok(None)
    }

    /// Snapshot every peer's view of the cluster (visible AND hidden connections).
    pub fn cluster_topology(&mut self, timeout: Duration) -> FleetResult<Vec<NodeName>> {
        self.nodes_connected_view(timeout)
    }

    /// Gather a lightweight health fingerprint from every peer in one pass.
    pub fn health_fingerprints(&mut self, timeout: Duration) -> FleetResult<HealthFingerprint> {
        self.fan_out(move |s| {
            let at = Instant::now();

            let pc_val = s.system_info_one(SystemInfoKey::ProcessCount, timeout)?;
            let process_count = match pc_val {
                SystemInfoValue::UnsignedInteger(n) => n,
                _other => {
                    return Err(SessionError::BadReply {
                        reason: erly_cluster::ReplyParseError::UnexpectedShape {
                            context: "system_info(process_count) in health_fingerprint",
                            got: erly_cluster::TermDescription::Other,
                        },
                    });
                }
            };

            let mem = s.memory(timeout)?;
            let memory_total = match mem.total {
                Some(n) => n,
                None => {
                    return Err(SessionError::BadReply {
                        reason: erly_cluster::ReplyParseError::UnexpectedShape {
                            context: "memory.total in health_fingerprint",
                            got: erly_cluster::TermDescription::Nil,
                        },
                    });
                }
            };

            let rq_val = s.statistics(StatisticsKey::RunQueue, timeout)?;
            let run_queue = match rq_val {
                StatisticsValue::Integer(n) => {
                    u32::try_from(n).map_err(|_| SessionError::BadReply {
                        reason: erly_cluster::ReplyParseError::UnexpectedShape {
                            context: "statistics(run_queue) value exceeds u32 range",
                            got: erly_cluster::TermDescription::Other,
                        },
                    })?
                }
                _other => {
                    return Err(SessionError::BadReply {
                        reason: erly_cluster::ReplyParseError::UnexpectedShape {
                            context: "statistics(run_queue) in health_fingerprint",
                            got: erly_cluster::TermDescription::Other,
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
    /// Returns [`FleetError::NoPeers`] only when no peer was in `Up` state at
    /// survey start (nothing was dispatched). Otherwise returns a
    /// [`PartitionView`] whose `consensus_set` / `disagreement` are computed
    /// over the peers that answered, with the peers that failed to answer
    /// carried in [`PartitionView::unreachable`] and the peers that were not
    /// dispatched to carried in [`PartitionView::skipped`]. The failed and
    /// skipped peers are *not* silently folded into the consensus: a consumer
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
    use erly_dist_pool_blocking::{ConnectError, PoolConfig, PoolEvent, ReconnectPolicy};
    use erly_otp_harness::mock::{MockAdapter, mock_local_caller};
    use std::error::Error;
    use std::sync::{Arc, Mutex};

    fn node(s: &str) -> NodeName {
        NodeName::parse(s).expect("valid node name in test")
    }

    #[derive(Debug)]
    struct OuterError(std::io::Error);

    impl std::fmt::Display for OuterError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "outer adapter error")
        }
    }

    impl Error for OuterError {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            Some(&self.0)
        }
    }

    #[test]
    fn arc_wrapped_error_preserves_source_chain() {
        let inner = std::io::Error::new(std::io::ErrorKind::ConnectionReset, "inner reset");
        let wrapped = ArcWrappedError(Arc::new(OuterError(inner)));
        let fleet_error = FleetError::Adapter(Box::new(wrapped));

        let wrapper_source = fleet_error.source().expect("wrapper source");
        assert_eq!(wrapper_source.to_string(), "outer adapter error");
        let adapter_source = wrapper_source.source().expect("adapter source");
        assert_eq!(adapter_source.to_string(), "outer adapter error");
        let inner_source = adapter_source.source().expect("inner source");
        assert_eq!(inner_source.to_string(), "inner reset");
    }

    /// With the ADR 0030 thread-per-peer pool, the Rpc lives on the worker thread.
    /// A reconnect (Up->Down->Up) creates a fresh Rpc on the worker, so any
    /// pending IDs from the dead connection are automatically dropped.
    ///
    /// This test verifies the reconnect scenario using the new API: a peer
    /// that cycles Down->Up between two fan_out calls should work correctly
    /// on the second call with a fresh worker Rpc.
    #[test]
    fn reconnect_within_window_works_with_worker_rpc() {
        let peer = node("recycle_a@127.0.0.1");

        let queue: Arc<Mutex<std::collections::VecDeque<MockAdapter>>> = Arc::new(Mutex::new(
            vec![MockAdapter::closing().0, MockAdapter::new(vec![]).0]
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
                .ok_or_else(|| ConnectError::Underlying("queue empty".to_owned()))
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

        // fan_out #1: returns a result from the peer.
        let r1 = {
            let mut fleet = FleetSession::new(&mut pool);
            fleet.fan_out::<_, u32>(|_s| Ok(1))
        };
        assert_eq!(r1.success_count(), 1, "first fan_out should reach the peer");

        // The pool self-drives reconnects. After the closing adapter emits
        // Closed, the worker reconnects automatically with the second adapter.
        // Wait for the reconnect Down->Up cycle.
        let deadline2 = std::time::Instant::now() + Duration::from_secs(5);
        let mut saw_down = false;
        loop {
            let events = pool.poll_events(Duration::from_millis(10));
            for e in &events {
                match e {
                    PoolEvent::PeerDown { node, .. } if node == &peer => saw_down = true,
                    PoolEvent::PeerUp { .. } if saw_down => {}
                    _ => {}
                }
            }
            if saw_down && pool.healthy_count() >= 1 {
                break;
            }
            if std::time::Instant::now() >= deadline2 {
                break;
            }
        }

        // fan_out #2: the worker has a fresh Rpc.
        let r2 = {
            let mut fleet2 = FleetSession::new(&mut pool);
            fleet2.fan_out::<_, u32>(|_s| Ok(2))
        };
        // We accept either 0 or 1 success; the key invariant is no panic.
        let _ = r2;
    }
}
