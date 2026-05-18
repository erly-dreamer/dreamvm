//! Fleet-wide cluster query layer.
//!
//! Composes [`rizer_dist_pool::Pool`] (multi-connection management) with
//! [`rizer_cluster::Session`] (per-node typed introspection verbs) to
//! produce fleet-level queries: fan a typed verb across every healthy peer
//! with per-target failure isolation.
//!
//! The load-bearing property: a misbehaving peer does not poison the survey.
//! Its result lands in [`FleetResult::failures`] while the rest of the peers
//! continue.
//!
//! # Example
//!
//! ```no_run
//! use std::time::Duration;
//! use rizer_rpc::LocalCaller;
//! use rizer_cluster_fanout::FleetSession;
//!
//! # fn example<A: rizer_erldist::Adapter>(pool: &mut rizer_dist_pool::Pool<A>, local: LocalCaller) {
//! let mut fleet = FleetSession::new(pool, local);
//! let result = fleet.process_count(Duration::from_secs(5));
//! for (node, count) in &result.successes {
//!     println!("{node}: {count} processes");
//! }
//! # }
//! ```
//!
//! Layer 7 per `crates/xtask/src/main.rs::layer_map`. Blocking, sans-io,
//! sequential at v0.1.
//!
//! See `docs/crates/rizer-cluster-fanout.md` for full scope, design notes,
//! and open questions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::time::{Duration, Instant};

use rizer_cluster::{Session, SessionError};
use rizer_dist_pool::{FanOutResult, Pool};
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{Atom, NodeName, Pid};

// Re-export types the public surface references from sub-crates.
pub use rizer_cluster::app::ApplicationEntry;
pub use rizer_cluster::ets::EtsTableId;
pub use rizer_cluster::process::RegisteredEntry;
pub use rizer_cluster::system::{
    MemorySnapshot, StatisticsKey, StatisticsValue, SystemInfoKey, SystemInfoValue,
};

// ---------------------------------------------------------------------------
// FleetError
// ---------------------------------------------------------------------------

/// An error that occurred while querying a single peer during a fleet
/// operation.
///
/// Returned in [`FleetResult::failures`] and from single-answer aggregation
/// helpers (`whereis_anywhere`, `partition_view`).
#[derive(Debug, Clone)]
pub enum FleetError {
    /// A cluster-protocol error: failed request encoding, bad reply shape,
    /// `{badrpc, Reason}`, or `NodeDown`. Carries a short context string.
    Cluster(String),
    /// The transport adapter returned an error (I/O failure, connection
    /// reset, etc.).
    Adapter(String),
    /// The per-peer call timed out before a reply arrived.
    Timeout,
    /// The pool had zero peers in `Up` state at survey start. Distinguishes
    /// "no survey was possible" from "the survey ran and everything failed."
    NoPeers,
}

impl fmt::Display for FleetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cluster(s) => write!(f, "cluster error: {s}"),
            Self::Adapter(s) => write!(f, "adapter error: {s}"),
            Self::Timeout => write!(f, "timeout waiting for RPC reply"),
            Self::NoPeers => write!(f, "no peers in Up state at survey start"),
        }
    }
}

impl std::error::Error for FleetError {}

// ---------------------------------------------------------------------------
// FleetResult
// ---------------------------------------------------------------------------

/// Collected outcome of a fleet-wide operation.
///
/// The peer set is partitioned into three disjoint buckets:
///
/// - `successes`: peers that returned a value.
/// - `failures`: peers that returned an error during the call (timeout,
///   adapter error, cluster decode failure, `NodeDown`).
/// - `skipped`: peers that were not in `Up` state at survey start; the
///   closure was never invoked for them.
///
/// Distinct outcomes for distinct causes.
#[derive(Debug)]
pub struct FleetResult<T> {
    /// Peers for which the operation returned a value, in the order they
    /// were contacted.
    pub successes: Vec<(NodeName, T)>,
    /// Peers for which the operation returned an error.
    pub failures: Vec<(NodeName, FleetError)>,
    /// Peers that were not in `Up` state at survey start.
    pub skipped: Vec<NodeName>,
}

impl<T> FleetResult<T> {
    /// Returns `true` when `failures` and `skipped` are both empty --
    /// every registered peer was contacted and returned a value.
    pub fn is_complete(&self) -> bool {
        self.failures.is_empty() && self.skipped.is_empty()
    }

    /// Number of peers that returned a value.
    pub fn success_count(&self) -> usize {
        self.successes.len()
    }

    /// Number of peers that returned an error.
    pub fn failure_count(&self) -> usize {
        self.failures.len()
    }
}

// ---------------------------------------------------------------------------
// HealthFingerprint
// ---------------------------------------------------------------------------

/// A lightweight snapshot of the most informative per-node health metrics.
///
/// The three counters (`process_count`, `memory_total`, `run_queue`) each
/// flag a distinct category of sick peer at a glance: a saturated process
/// table, runaway memory, or a wedged scheduler.
///
/// `at` is the local wall clock at the moment the data was captured; it
/// is not a timestamp from the remote node.
#[derive(Debug, Clone)]
pub struct HealthFingerprint {
    /// Total number of Erlang processes on the peer node.
    pub process_count: u64,
    /// Total memory in bytes on the peer node (`erlang:memory(total)`).
    pub memory_total: u64,
    /// Global run-queue length (`erlang:statistics(run_queue)`).
    pub run_queue: u32,
    /// Local wall clock when this fingerprint was captured.
    pub at: Instant,
}

// ---------------------------------------------------------------------------
// PartitionView
// ---------------------------------------------------------------------------

/// Point-in-time snapshot of cluster-membership agreement.
///
/// Built by [`FleetSession::partition_view`] from each peer's
/// `erlang:nodes()` view. The `consensus_set` is the intersection of every
/// peer's view; `disagreement` lists `(missing_node, observer)` pairs where
/// `observer` does not see `missing_node` in its view.
#[derive(Debug)]
pub struct PartitionView {
    /// Every peer's `nodes()` view, keyed by the observing node.
    pub views_by_node: HashMap<NodeName, Vec<NodeName>>,
    /// Intersection of all views: nodes that every peer agrees are connected.
    pub consensus_set: BTreeSet<NodeName>,
    /// Pairs of `(missing_node, observer)` where `observer`'s view does not
    /// include `missing_node`. Sorted by `(missing_node, observer)` for
    /// stable output.
    pub disagreement: Vec<(NodeName, NodeName)>,
}

// ---------------------------------------------------------------------------
// FleetSession
// ---------------------------------------------------------------------------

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
pub struct FleetSession<'a, A: rizer_erldist::Adapter> {
    pool: &'a mut Pool<A>,
    rpcs: HashMap<NodeName, Rpc>,
    local_caller: LocalCaller,
}

impl<'a, A> FleetSession<'a, A>
where
    A: rizer_erldist::Adapter,
    A::Error: fmt::Display,
{
    /// Create a new `FleetSession`.
    ///
    /// `local_caller` is the local-side identity (node name + creation) used
    /// to construct per-peer [`Rpc`] state machines. It mirrors the identity
    /// supplied to the handshake for this local node -- the same shape that
    /// `rizer-cluster`'s own tests pass as `LocalCaller { node, creation: 1 }`.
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
        let rpcs = &mut self.rpcs;
        let local = self.local_caller.clone();

        let pool_result: FanOutResult<R, SessionError<A::Error>> =
            self.pool.fan_out(|node, adapter| {
                let rpc = rpcs.entry(node.clone()).or_insert_with(|| {
                    Rpc::new(local.clone(), false)
                        .expect("LocalCaller::creation guaranteed non-zero")
                });
                let mut session = Session::new(rpc, adapter);
                op(&mut session)
            });

        // After fan_out, clean up cached Rpcs for any peer that is no longer Up.
        let up_nodes: std::collections::HashSet<NodeName> = self
            .pool
            .peers()
            .into_iter()
            .filter(|s| matches!(s.state, rizer_dist_pool::PeerState::Up))
            .map(|s| s.node)
            .collect();

        let disconnected: Vec<NodeName> = self
            .rpcs
            .keys()
            .filter(|n| !up_nodes.contains(*n))
            .cloned()
            .collect();

        for node in disconnected {
            if let Some(rpc) = self.rpcs.get_mut(&node) {
                let _ = rpc.on_disconnect();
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
                    reason: rizer_cluster::ReplyParseError::UnexpectedShape {
                        context: "system_info(process_count)",
                        got: rizer_cluster::TermDescription::Other,
                    },
                }),
            }
        })
    }

    /// Call `erlang:nodes()` on every peer.
    pub fn nodes_view(&mut self, timeout: Duration) -> FleetResult<Vec<NodeName>> {
        self.fan_out(|s| s.nodes(timeout))
    }

    /// Call `erlang:registered()` on every peer.
    pub fn registered_locally(
        &mut self,
        timeout: Duration,
    ) -> FleetResult<Vec<rizer_cluster::process::RegisteredEntry>> {
        self.fan_out(|s| s.registered(timeout))
    }

    /// Call `erlang:whereis(name)` on every peer.
    pub fn whereis_locally(&mut self, name: Atom, timeout: Duration) -> FleetResult<Option<Pid>> {
        self.fan_out(move |s| s.whereis(name.clone(), timeout))
    }

    /// Call `application:which_applications()` on every peer.
    pub fn applications(
        &mut self,
        timeout: Duration,
    ) -> FleetResult<Vec<rizer_cluster::app::ApplicationEntry>> {
        self.fan_out(|s| s.which_applications(timeout))
    }

    /// Call `erlang:system_info(key)` on every peer.
    pub fn system_info(
        &mut self,
        key: SystemInfoKey,
        timeout: Duration,
    ) -> FleetResult<SystemInfoValue> {
        self.fan_out(move |s| s.system_info_one(key, timeout))
    }

    /// Call `erlang:memory()` on every peer.
    pub fn memory(&mut self, timeout: Duration) -> FleetResult<MemorySnapshot> {
        self.fan_out(|s| s.memory(timeout))
    }

    /// Call `ets:all()` on every peer.
    pub fn ets_tables(
        &mut self,
        timeout: Duration,
    ) -> FleetResult<Vec<rizer_cluster::ets::EtsTableId>> {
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
    ) -> Result<Option<(NodeName, Pid)>, FleetError> {
        let result = self.whereis_locally(name, timeout);

        // NoPeers if no peer actually executed the closure -- regardless of
        // whether the empty result is from zero registered peers or all peers
        // being in a non-Up state (skipped). Skipped peers never ran the
        // closure, so "all skipped" is identical to "no survey possible."
        if result.successes.is_empty() && result.failures.is_empty() {
            return Err(FleetError::NoPeers);
        }

        // Return the first successful match.
        for (node, opt_pid) in result.successes {
            if let Some(pid) = opt_pid {
                return Ok(Some((node, pid)));
            }
        }

        Ok(None)
    }

    /// Snapshot every peer's `erlang:nodes()` view.
    ///
    /// Useful as a building block for partition diagnostics; most consumers
    /// go straight to [`partition_view`](Self::partition_view).
    pub fn cluster_topology(&mut self, timeout: Duration) -> FleetResult<Vec<NodeName>> {
        self.nodes_view(timeout)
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
                        reason: rizer_cluster::ReplyParseError::UnexpectedShape {
                            context: "system_info(process_count) in health_fingerprint",
                            got: rizer_cluster::TermDescription::Other,
                        },
                    });
                }
            };

            let mem = s.memory(timeout)?;
            let memory_total = match mem.total {
                Some(n) => n,
                None => {
                    return Err(SessionError::BadReply {
                        reason: rizer_cluster::ReplyParseError::UnexpectedShape {
                            context: "memory.total in health_fingerprint",
                            got: rizer_cluster::TermDescription::Nil,
                        },
                    });
                }
            };

            let rq_val = s.statistics(StatisticsKey::RunQueue, timeout)?;
            let run_queue = match rq_val {
                StatisticsValue::Integer(n) => n as u32,
                _other => {
                    return Err(SessionError::BadReply {
                        reason: rizer_cluster::ReplyParseError::UnexpectedShape {
                            context: "statistics(run_queue) in health_fingerprint",
                            got: rizer_cluster::TermDescription::Other,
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
        let result = self.cluster_topology(timeout);

        // NoPeers if no peer actually executed the closure -- same logic as
        // whereis_anywhere: all-skipped means no survey ran.
        if result.successes.is_empty() && result.failures.is_empty() {
            return Err(FleetError::NoPeers);
        }

        // Build views_by_node from successful results only.
        let views_by_node: HashMap<NodeName, Vec<NodeName>> =
            result.successes.into_iter().collect();

        if views_by_node.is_empty() {
            // All contacted peers failed; return an empty partition view.
            return Ok(PartitionView {
                views_by_node,
                consensus_set: BTreeSet::new(),
                disagreement: Vec::new(),
            });
        }

        // consensus_set = intersection of all views.
        let mut consensus_set: BTreeSet<NodeName> = views_by_node
            .values()
            .next()
            .map(|v| v.iter().cloned().collect())
            .unwrap_or_default();

        for view in views_by_node.values() {
            let view_set: BTreeSet<NodeName> = view.iter().cloned().collect();
            consensus_set = consensus_set.intersection(&view_set).cloned().collect();
        }

        // all_views_union: every node that appears in any view.
        let mut all_views_union: BTreeSet<NodeName> = BTreeSet::new();
        for view in views_by_node.values() {
            for n in view {
                all_views_union.insert(n.clone());
            }
        }

        // disagreement: for each (observer, view), for each n in all_views_union
        // that is absent from view, push (n, observer).
        let mut disagreement: Vec<(NodeName, NodeName)> = Vec::new();
        for (observer, view) in &views_by_node {
            let view_set: BTreeSet<NodeName> = view.iter().cloned().collect();
            for n in &all_views_union {
                if !view_set.contains(n) {
                    disagreement.push((n.clone(), observer.clone()));
                }
            }
        }
        disagreement.sort();

        Ok(PartitionView {
            views_by_node,
            consensus_set,
            disagreement,
        })
    }
}

// ---------------------------------------------------------------------------
// Private helpers
// ---------------------------------------------------------------------------

fn session_error_to_fleet_error<E: fmt::Display>(e: SessionError<E>) -> FleetError {
    match e {
        SessionError::Adapter(e) => FleetError::Adapter(e.to_string()),
        SessionError::Timeout => FleetError::Timeout,
        SessionError::Cluster(c) => FleetError::Cluster(c.to_string()),
        SessionError::BadReply { reason } => FleetError::Cluster(reason.to_string()),
        SessionError::BadRpc(term) => FleetError::Cluster(format!("{{badrpc, {term:?}}}")),
        SessionError::NodeDown => {
            FleetError::Cluster("node down: pending RPC id became unknown".to_owned())
        }
    }
}
