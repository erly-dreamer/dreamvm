use std::collections::HashMap;
use std::time::{Duration, Instant};

use erly_cluster::{Session, SessionError};
use erly_dist_pool_blocking::{FanOutResult, Pool};
use erly_rpc::{LocalCaller, Rpc};
use erly_symbols::{Atom, NodeName};

use crate::error::{FleetError, session_error_to_fleet_error};
use crate::fingerprint::HealthFingerprint;
use crate::partition::PartitionView;
use crate::result::FleetResult;
use erly_cluster::system::{StatisticsKey, StatisticsValue, SystemInfoKey, SystemInfoValue};

/// Ergonomics layer for fleet-wide cluster queries.
///
/// Borrows a mutable [`Pool`] and maintains one [`Rpc`] state machine per
/// peer it has contacted. Subsequent calls to the same peer reuse the same
/// pending-state machinery. The session cleans up per-peer state via
/// [`Rpc::on_disconnect`] when a peer is no longer in `Up` state after a
/// fan-out.
///
/// `FleetSession<'a, A>: !Sync` because it borrows the pool mutably and
/// mutates its per-peer `rpcs` map across calls; concurrent access would
/// race. A consumer that wants concurrent surveys wraps the pool itself with
/// `Mutex<Pool<A>>` and rebuilds a `FleetSession` per access.
pub struct FleetSession<'a, A: erly_erldist::Adapter> {
    pool: &'a mut Pool<A>,
    rpcs: HashMap<NodeName, CachedRpc>,
    local_caller: LocalCaller,
}

/// A cached per-peer [`Rpc`] tagged with the connection generation it was
/// built against.
///
/// `generation` is the peer's `PeerSnapshot::failure_count` observed when the
/// `Rpc` was last (re)used. The pool increments `failure_count` on every
/// disconnect, so a change between two `fan_out` calls means the peer's
/// underlying connection was replaced (an Up->Down->Up cycle that completed
/// between calls, which the post-fan-out "no longer Up" cleanup cannot see
/// because the peer is Up again). When the generation changes, the cached
/// `Rpc` carries stale `alias_index` / `spawn_index` / `outbound` / pending
/// state from the dead connection; we reset it via [`Rpc::on_disconnect`]
/// before reuse, mirroring OTP's per-connection session reset.
struct CachedRpc {
    rpc: Rpc,
    generation: u32,
}

impl<'a, A> FleetSession<'a, A>
where
    A: erly_erldist::Adapter,
{
    /// Create a new `FleetSession`.
    ///
    /// `local_caller` is the local-side identity (node name + creation) used
    /// to construct per-peer [`Rpc`] state machines. It mirrors the identity
    /// supplied to the handshake for this local node; construct it via
    /// `LocalCaller::try_from_raw` or `LocalCaller::try_from(&handshake_identity)`.
    pub fn new(pool: &'a mut Pool<A>, local_caller: LocalCaller) -> Self {
        FleetSession {
            pool,
            rpcs: HashMap::new(),
            local_caller,
        }
    }

    // -----------------------------------------------------------------------
    // Core fan_out primitive
    // -----------------------------------------------------------------------

    /// Run `op` against every peer currently in `Up` state.
    ///
    /// Walks the pool's `Up` peers in [`NodeName`] lexicographic order; for
    /// each one, constructs (or reuses) the per-peer [`Rpc`], wraps the
    /// pool's adapter in a transient [`Session`], and invokes `op`. The
    /// `timeout` is passed through to the cluster verb the closure invokes.
    ///
    /// Failure isolation: a closure returning `Err` records in
    /// [`FleetResult::failures`] without interrupting subsequent peers. Peers
    /// not in `Up` state at the snapshot moment land in
    /// [`FleetResult::skipped`].
    ///
    /// After the fan-out, any peer that is no longer in `Up` state (detected
    /// by inspecting the pool snapshot post-fan-out) has its cached [`Rpc`]
    /// cleaned up via [`Rpc::on_disconnect`].
    pub fn fan_out<F, R>(&mut self, mut op: F) -> FleetResult<R>
    where
        F: FnMut(&mut Session<'_, A>) -> Result<R, SessionError<A::Error>>,
    {
        // Snapshot each peer's connection generation (the pool's per-peer
        // disconnect counter) before fanning out. A peer that cycled
        // Up->Down->Up entirely between this call and the previous one is Up
        // again now, so the post-fan-out "no longer Up" cleanup never sees the
        // drop -- but its `failure_count` advanced. Comparing the recorded
        // generation against this snapshot detects that connection
        // replacement and lets us reset the stale cached `Rpc` before reuse.
        let generations: HashMap<NodeName, u32> = self
            .pool
            .peers()
            .into_iter()
            .map(|s| (s.node, s.failure_count))
            .collect();

        let rpcs = &mut self.rpcs;
        let local = self.local_caller.clone();

        let pool_result: FanOutResult<R, SessionError<A::Error>> =
            self.pool.fan_out(|node, adapter| {
                // `fan_out` only invokes the closure for `Up` peers, so the
                // generation snapshot always has an entry for `node`.
                // `failure_count` is a sanctioned per-connection generation
                // signal: it advances on every teardown / failed reconnect and
                // never while a peer stays Up (see the contract on
                // `PeerSnapshot::failure_count`). A change therefore proves the
                // established connection was replaced, which is exactly what the
                // reconnect-reset below depends on.
                let current_gen = generations.get(node).copied().unwrap_or(0);
                let cached = rpcs.entry(node.clone()).or_insert_with(|| CachedRpc {
                    rpc: Rpc::new(local.clone(), false),
                    generation: current_gen,
                });
                if cached.generation != current_gen {
                    // The peer reconnected since we last used this `Rpc`; the
                    // old connection's pending/index state is dead. Reset the
                    // state machine before reusing it against the fresh
                    // connection.
                    let _ = cached.rpc.on_disconnect();
                    cached.generation = current_gen;
                }
                let mut session = Session::new(&mut cached.rpc, adapter);
                op(&mut session)
            });

        // After fan_out, clean up cached Rpcs for any peer that is no longer Up.
        let up_nodes: std::collections::HashSet<NodeName> = self
            .pool
            .peers()
            .into_iter()
            .filter(|s| matches!(s.state, erly_dist_pool_blocking::PeerState::Up))
            .map(|s| s.node)
            .collect();

        let disconnected: Vec<NodeName> = self
            .rpcs
            .keys()
            .filter(|n| !up_nodes.contains(*n))
            .cloned()
            .collect();

        for node in disconnected {
            if let Some(cached) = self.rpcs.get_mut(&node) {
                let _ = cached.rpc.on_disconnect();
            }
            self.rpcs.remove(&node);
        }

        // Translate FanOutResult into FleetResult.
        let successes = pool_result.successes;
        let failures = pool_result
            .failures
            .into_iter()
            .map(|(node, e)| (node, session_error_to_fleet_error(e)))
            .collect();
        let skipped = pool_result
            .skipped
            .into_iter()
            .map(|(node, _reason)| node)
            .collect();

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
        self.fan_out(|s| {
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
        self.fan_out(|s| s.nodes(timeout))
    }

    /// Call `erlang:nodes(connected)` on every peer -- visible AND hidden.
    ///
    /// Partition diagnostics need the full per-peer connection set, not just
    /// the visible-published subset `erlang:nodes/0` returns. A peer connected
    /// to a hidden node (e.g. a erly-cluster-fanout client that didn't set
    /// `DFlag::Published`) reports `[]` from plain `nodes()`; this variant
    /// includes the hidden connection.
    pub fn nodes_connected_view(&mut self, timeout: Duration) -> FleetResult<Vec<NodeName>> {
        self.fan_out(|s| s.nodes_connected(timeout))
    }

    /// Call `erlang:registered()` on every peer.
    pub fn registered_locally(
        &mut self,
        timeout: Duration,
    ) -> FleetResult<Vec<erly_cluster::process::RegisteredEntry>> {
        self.fan_out(|s| s.registered(timeout))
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
        self.fan_out(|s| s.which_applications(timeout))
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
        self.fan_out(|s| s.memory(timeout))
    }

    /// Call `ets:all()` on every peer.
    pub fn ets_tables(
        &mut self,
        timeout: Duration,
    ) -> FleetResult<Vec<erly_cluster::ets::EtsTableId>> {
        self.fan_out(|s| s.ets_all(timeout))
    }

    // -----------------------------------------------------------------------
    // Aggregation helpers
    // -----------------------------------------------------------------------

    /// Search every peer for a locally-registered name; return the first
    /// peer that has it.
    ///
    /// Returns `Ok(Some((node, pid)))` on first match, `Ok(None)` when no
    /// peer has the name, or `Err(FleetError::NoPeers)` when the pool has
    /// no `Up` peers at survey start.
    pub fn whereis_anywhere(
        &mut self,
        name: Atom,
        timeout: Duration,
    ) -> Result<Option<(NodeName, erly_cluster::process::WhereisTarget)>, FleetError> {
        let result = self.whereis_locally(name, timeout);

        // NoPeers if no peer actually executed the closure -- regardless of
        // whether the empty result is from zero registered peers or all peers
        // being in a non-Up state (skipped). Skipped peers never ran the
        // closure, so "all skipped" is identical to "no survey possible."
        if result.successes.is_empty() && result.failures.is_empty() {
            return Err(FleetError::NoPeers);
        }

        // Return the first successful match.
        for (node, opt_target) in result.successes {
            if let Some(target) = opt_target {
                return Ok(Some((node, target)));
            }
        }

        Ok(None)
    }

    /// Snapshot every peer's view of the cluster -- visible AND hidden
    /// connections, via `erlang:nodes(connected)`.
    ///
    /// Topology surveys want the full connection set, not the
    /// visible-published subset `erlang:nodes/0` returns. A hidden
    /// initiator peer (the typical erly-cluster-fanout client, which
    /// connects with `DFlags::default()` and no `DFLAG_PUBLISHED`) is
    /// invisible to `nodes/0` on its peers, so visible-only topology
    /// would silently miss the client itself. Calling `nodes(connected)`
    /// surfaces hidden peers and matches the OTP-faithful "what does this
    /// peer know about the cluster?" question.
    ///
    /// Useful as a building block for partition diagnostics; most
    /// consumers go straight to [`partition_view`](Self::partition_view).
    /// For the visible-only subset (e.g. compatibility with OTP tooling
    /// that mirrors `nodes/0` semantics) use [`nodes_view`](Self::nodes_view).
    pub fn cluster_topology(&mut self, timeout: Duration) -> FleetResult<Vec<NodeName>> {
        self.nodes_connected_view(timeout)
    }

    /// Gather a lightweight health fingerprint from every peer in one pass.
    ///
    /// Each fingerprint captures `process_count`, `memory.total`, and
    /// `run_queue` -- enough to spot a saturated process table, runaway
    /// memory, or a wedged scheduler at a glance.
    pub fn health_fingerprints(&mut self, timeout: Duration) -> FleetResult<HealthFingerprint> {
        self.fan_out(|s| {
            // Capture timestamp before issuing the first RPC so `at` reflects
            // when the data collection started, not when it finished.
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
                // OTP specifies `statistics(run_queue)` as `non_neg_integer()`
                // (erlang.erl ~9072) -- mathematically unbounded; the practical
                // ceiling is an emergent property of scheduler and process-table
                // sizing, not a documented contract. We narrow to `u32` and
                // guard with `try_from` so a future or exotic OTP value that
                // exceeds `u32::MAX` surfaces as a typed `BadReply` rather than
                // silently truncating.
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

    /// Compare every peer's `nodes()` view to detect partition-like splits.
    ///
    /// Returns a [`PartitionView`] describing the consensus set (intersection
    /// of all views) and the disagreement pairs `(missing_node, observer)`
    /// where `observer` does not see `missing_node` in its view.
    ///
    /// Returns `Err(FleetError::NoPeers)` when the pool has no `Up` peers.
    pub fn partition_view(&mut self, timeout: Duration) -> Result<PartitionView, FleetError> {
        // Use `nodes(connected)` rather than `nodes/0` so hidden peers
        // (the typical erly-cluster-fanout client, which connects without
        // `DFlag::Published`) are included in each peer's reported view.
        // A partition diagnostic that drops hidden connections silently
        // mis-classifies a healthy hidden-client topology as a partition.
        let result = self.nodes_connected_view(timeout);

        // NoPeers if no peer actually executed the closure -- same logic as
        // whereis_anywhere: all-skipped means no survey ran.
        if result.successes.is_empty() && result.failures.is_empty() {
            return Err(FleetError::NoPeers);
        }

        // Build views_by_node from successful results only.
        let views_by_node: HashMap<NodeName, Vec<NodeName>> =
            result.successes.into_iter().collect();

        Ok(PartitionView::compute(views_by_node))
    }
}

#[cfg(test)]
mod tests {
    //! In-crate tests for per-peer `Rpc` lifecycle that need access to the
    //! private `rpcs` cache. Public-API routing tests live in
    //! `tests/mock_pool.rs`.

    use super::*;
    use erly_dist_pool_blocking::{ConnectError, PoolConfig, PoolEvent, ReconnectPolicy};
    use erly_etf::Term;
    use erly_otp_harness::mock::{MockAdapter, mock_local_caller};
    use std::cell::RefCell;
    use std::rc::Rc;

    fn node(s: &str) -> NodeName {
        NodeName::parse(s).expect("valid node name in test")
    }

    fn small_atom(bytes: &[u8]) -> Atom {
        Atom::from_utf8(bytes).expect("valid atom")
    }

    /// Up->Down->Up between two `fan_out` calls leaves the cached `Rpc` Up at
    /// post-fan-out cleanup, so the "no longer Up" sweep never resets it. The
    /// fix detects the connection-generation bump (`PeerSnapshot::failure_count`)
    /// and resets the stale state machine before reusing it.
    ///
    /// Failing-test-first: before the fix, the pending entry seeded against the
    /// dead connection survives into the second fan_out (poll returns
    /// `Status::Pending`); after the fix, `on_disconnect` clears it (poll
    /// returns `Status::Unknown`).
    #[test]
    fn reconnect_within_window_resets_cached_rpc() {
        let peer = node("recycle_a@127.0.0.1");

        // Connector hands out a self-closing adapter first (comes Up, then its
        // first poll emits Closed -> Down), then a healthy adapter for the
        // reconnect.
        let queue: Rc<RefCell<std::collections::VecDeque<MockAdapter>>> = Rc::new(RefCell::new(
            vec![MockAdapter::closing().0, MockAdapter::new(vec![]).0]
                .into_iter()
                .collect(),
        ));
        let queue_c = queue.clone();
        let config = PoolConfig {
            // Reconnect immediately so the Down->Up cycle completes between the
            // two fan_out calls without a real delay.
            reconnect: ReconnectPolicy::FixedDelay {
                delay: Duration::ZERO,
                max_attempts: None,
            },
            tick_interval: Duration::from_millis(1),
            max_pending_events: 64,
            fan_out_wait_connecting: false,
            jitter_seed: None,
        };
        let mut pool = Pool::with_connector(config, move |_node| {
            queue_c
                .borrow_mut()
                .pop_front()
                .ok_or_else(|| ConnectError::Underlying("queue empty".to_owned()))
        });
        pool.add_peer(peer.clone());

        // Drive to the first Up.
        drain_until_up(&mut pool, &peer);

        let local = mock_local_caller();
        let mut fleet = FleetSession::new(&mut pool, local);

        // fan_out #1: caches an Rpc at generation 0.
        let r1 = fleet.fan_out::<_, u32>(|_s| Ok(1));
        assert_eq!(r1.success_count(), 1, "first fan_out should reach the peer");

        // Seed a pending entry against the (about-to-die) connection so we can
        // observe whether it survives the reconnect.
        let seeded_id = {
            let cached = fleet
                .rpcs
                .get_mut(&peer)
                .expect("cached Rpc after first fan_out");
            assert_eq!(cached.generation, 0, "first connection is generation 0");
            let (id, _msg) = cached
                .rpc
                .call(small_atom(b"erlang"), small_atom(b"node"), Term::Nil);
            assert!(
                matches!(cached.rpc.poll(id), erly_rpc::Status::Pending),
                "seeded call should be pending before the reconnect"
            );
            id
        };

        // Now drive the Up->Down->Up cycle: a tick polls the closing adapter
        // (Down, failure_count -> 1), the immediate reconnect brings the
        // healthy adapter Up. This all happens between fan_out #1 and #2.
        drain_through_reconnect(fleet.pool, &peer);

        // fan_out #2: the generation bumped (failure_count 0 -> 1), so the fix
        // resets the cached Rpc before reuse.
        let r2 = fleet.fan_out::<_, u32>(|_s| Ok(2));
        assert_eq!(
            r2.success_count(),
            1,
            "second fan_out should reach the reconnected peer"
        );

        let cached = fleet
            .rpcs
            .get_mut(&peer)
            .expect("cached Rpc after reconnect");
        assert_eq!(
            cached.generation, 1,
            "cached generation should track the post-reconnect failure_count"
        );
        assert!(
            matches!(cached.rpc.poll(seeded_id), erly_rpc::Status::Unknown),
            "stale pending entry from the dead connection must be cleared by the \
             on_disconnect reset"
        );
    }

    /// Tick until the peer reaches Up at least once.
    fn drain_until_up(pool: &mut Pool<MockAdapter>, peer: &NodeName) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            for e in pool.tick(Duration::from_millis(1)) {
                if let PoolEvent::PeerUp { node, .. } = e
                    && &node == peer
                {
                    return;
                }
            }
        }
        panic!("peer did not come Up");
    }

    /// Tick until the peer goes Down and comes back Up (a full reconnect),
    /// observed via the pool's events.
    fn drain_through_reconnect(pool: &mut Pool<MockAdapter>, peer: &NodeName) {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_down = false;
        while Instant::now() < deadline {
            for e in pool.tick(Duration::from_millis(1)) {
                match e {
                    PoolEvent::PeerDown { node, .. } if &node == peer => saw_down = true,
                    PoolEvent::PeerUp { node, .. } if &node == peer && saw_down => return,
                    _ => {}
                }
            }
        }
        panic!("peer did not complete a Down->Up reconnect (saw_down={saw_down})");
    }
}
