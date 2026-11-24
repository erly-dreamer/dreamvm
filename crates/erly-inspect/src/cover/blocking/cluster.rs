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
    fp_uncover_cleanup,
};
use crate::cover::blocking::native::{
    args_coverage_support, args_get_coverage, args_reset_coverage, args_set_coverage_mode,
    is_stdlib_module, parse_coverage_support, parse_get_coverage, parse_reset_coverage,
    parse_set_coverage_mode,
};
use crate::cover::blocking::path::resolve_path;
use crate::cover::blocking::session::{
    ModuleRpcSpec, anchor_err_to_cover, cleanup_actions_for, pipeline_module_rpcs,
    probe_companion_present,
};
use crate::cover::blocking::types::{
    AnchorPolicy, CoverConfig, CoverPath, CoverageMode, CoverageSnapshot, ModuleFilter,
};

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), CoverClientError> {
    adapter.send(msg).map_err(|e| CoverClientError::Adapter {
        source: Box::new(e),
    })
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    timeout: Duration,
    context: &'static str,
) -> Result<Term, CoverClientError> {
    crate::deps::erly_rpc_blocking::drive(adapter, rpc, pending_id, timeout).map_err(|e| match e {
        crate::deps::erly_rpc_blocking::DriveError::Timeout => CoverClientError::UnexpectedReply {
            context,
            term: TermDescription::Atom("timeout".to_owned()),
        },
        crate::deps::erly_rpc_blocking::DriveError::NodeDown => CoverClientError::UnexpectedReply {
            context,
            term: TermDescription::OtherShape,
        },
        crate::deps::erly_rpc_blocking::DriveError::Adapter(e) => CoverClientError::Adapter {
            source: Box::new(e),
        },
    })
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
    /// Stashed anchor pid and registered action count.
    anchor_pid: Option<(Pid, usize)>,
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
    /// loop waits for them via `poll_events`.
    pub fn begin(
        pool: &'a mut Pool<A>,
        local_caller: LocalCaller,
        config: CoverConfig,
        timeout: Duration,
    ) -> Result<Self, CoverClientError> {
        let cfg = config.clone();

        // First pass: fan_out to all currently-Up peers.
        let initial: FanOutResult<
            Result<(NodeName, PeerCoverState), CoverClientError>,
            FanOutError,
        > = pool.fan_out(
            move |node, adapter, rpc| {
                let mut cs = PeerCoverState {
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

        for (node, result) in initial.successes {
            match result {
                Ok((n, cs)) => {
                    cover_state.insert(n, cs);
                }
                Err(_) => {
                    pending_nodes.push(node);
                }
            }
        }
        for (node, _) in initial.failures {
            pending_nodes.push(node);
        }
        // Skipped peers are not retried (they weren't Up).

        // Retry loop: absorb transient first-contact Closed races.
        for _ in 0..4 {
            if pending_nodes.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
            // Let pool process events (workers self-drive reconnect).
            let _ = pool.poll_events(Duration::from_millis(200));

            let (new_ok, still_failed) =
                retry_begin_peers(pool, pending_nodes, &local_caller, &config, timeout);
            for (node, cs) in new_ok {
                cover_state.insert(node, cs);
            }
            pending_nodes = still_failed;
        }

        if cover_state.is_empty() {
            return Err(CoverClientError::Cluster {
                source: Box::from("no peers initialized for cluster cover session"),
            });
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
    fn warm_pool(&mut self, budget: Duration) {
        let deadline = Instant::now() + budget;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let peers = self.pool.peers();
            let Some(poll_timeout) =
                next_warm_poll_timeout(self.cover_state.keys(), &peers, remaining)
            else {
                break;
            };

            // Wait for lifecycle events only while a tracked peer is down.
            // poll_events supplies the retry pacing as well as draining.
            let _ = self.pool.poll_events(poll_timeout);
        }
    }

    /// Survey all peers. Returns a [`FleetResult`] with one snapshot per peer.
    pub fn survey(&mut self, timeout: Duration) -> FleetResult<CoverageSnapshot> {
        self.warm_pool(Duration::from_secs(3));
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
    pub fn survey_and_reset(&mut self, timeout: Duration) -> FleetResult<CoverageSnapshot> {
        self.warm_pool(Duration::from_secs(3));
        let cover = Arc::clone(&self.cover_state);
        let fan: FanOutResult<Result<CoverageSnapshot, CoverClientError>, FanOutError> =
            self.pool.fan_out(
                move |node, adapter, rpc| {
                    cover
                        .get(node)
                        .map(|cs| {
                            let snap = peer_snapshot(rpc, adapter, cs, timeout)?;
                            peer_reset(rpc, adapter, cs, timeout)?;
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
    pub fn end(mut self, timeout: Duration) -> FleetResult<CoverageSnapshot> {
        self.warm_pool(Duration::from_secs(3));
        let cover = Arc::clone(&self.cover_state);
        let fan: FanOutResult<Result<CoverageSnapshot, CoverClientError>, FanOutError> =
            self.pool.fan_out(
                move |node, adapter, rpc| {
                    cover
                        .get(node)
                        .map(|cs| {
                            let snap = peer_snapshot(rpc, adapter, cs, timeout)?;
                            if cs.resolved_path == CoverPath::FormPatch
                                && !cs.form_patch_states.is_empty()
                            {
                                fp_uncover_all(rpc, adapter, &cs.form_patch_states, timeout)?;
                            }
                            if let Some((ref pid, action_count)) = cs.anchor_pid {
                                let _ = cleanup_anchor(rpc, adapter, pid, action_count, timeout);
                            }
                            Ok(snap)
                        })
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

/// Attempt `begin_peer` via `pool.with_peer` for each node in `pending`.
/// Returns `(successes, still-failing)`. Used by the retry loop in
/// [`ClusterCoverSession::begin`].
fn retry_begin_peers<A>(
    pool: &mut Pool<A>,
    pending: Vec<NodeName>,
    local: &LocalCaller,
    config: &CoverConfig,
    timeout: Duration,
) -> (Vec<(NodeName, PeerCoverState)>, Vec<NodeName>)
where
    A: Adapter + Send + 'static,
    A::Error: fmt::Display,
{
    let _ = local; // Rpc is now managed by the worker thread
    let mut successes = Vec::new();
    let mut failures = Vec::new();
    for node in pending {
        let cfg = config.clone();
        let result = pool.with_peer(&node, move |adapter, rpc| {
            let mut cs = PeerCoverState {
                anchor_pid: None,
                instrumented: Vec::new(),
                resolved_path: CoverPath::Native,
                mode: cfg.mode,
                form_patch_states: Vec::new(),
            };
            begin_peer(rpc, adapter, &mut cs, &cfg, timeout).map(|()| cs)
        });
        match result {
            Ok(Ok(cs)) => successes.push((node, cs)),
            Ok(Err(_))
            | Err(
                PoolError::NoSuchPeer { .. }
                | PoolError::PeerUnavailable { .. }
                | PoolError::PeerExited { .. },
            ) => {
                failures.push(node);
            }
        }
    }
    (successes, failures)
}

// erly-no-badrpc-check: the `match` arms here are on config.anchor_policy
// (an enum) and config.resolved_path (an enum), not on raw RPC reply Terms.
// Each drive_pending result is immediately passed to a same-crate parse helper
// (parse_coverage_support, parse_loaded_atoms, parse_set_coverage_mode) which
// carries its own is_badrpc guard at the top of the decoder.
fn begin_peer<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    cs: &mut PeerCoverState,
    config: &CoverConfig,
    timeout: Duration,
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
        send_msg(adapter, msg)?;
        let reply = drive_pending(adapter, rpc, pending_id, timeout, "code:coverage_support/0")?;
        let coverage_support = parse_coverage_support(reply)?;
        resolve_path(config.path, coverage_support, config.mode)?
    };

    // Step 2: query loaded modules and apply filter.
    let (pending_id, msg) = rpc.call(Atom::known("erlang"), Atom::known("loaded"), Term::Nil);
    send_msg(adapter, msg)?;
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
    let anchor_pid: Option<(Pid, usize)> = match config.anchor_policy {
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

    // Step 5: probe companion presence for form-patch.
    if resolved_path == CoverPath::FormPatch && config.companion_required_for_form_patch {
        probe_companion_present(rpc, adapter, timeout)?;
    }

    // Step 6: instrument per the resolved path.
    let form_patch_states = match resolved_path {
        CoverPath::Native => {
            let (pending_id, msg) = rpc.call(
                Atom::known("code"),
                Atom::known("set_coverage_mode"),
                args_set_coverage_mode(config.mode),
            );
            send_msg(adapter, msg)?;
            let reply = drive_pending(
                adapter,
                rpc,
                pending_id,
                timeout,
                "code:set_coverage_mode/1",
            )?;
            parse_set_coverage_mode(reply)?;
            vec![]
        }
        CoverPath::FormPatch => {
            match fp_instrument_modules(rpc, adapter, &modules, config.mode, timeout) {
                Ok(states) => states,
                Err((partial_items, instrument_err)) => {
                    if !partial_items.is_empty() {
                        let _ = fp_uncover_cleanup(rpc, adapter, &partial_items, timeout);
                    }
                    return Err(instrument_err);
                }
            }
        }
        CoverPath::Auto => unreachable!("resolve_path must not return CoverPath::Auto"),
    };

    // Step 7: register the per-peer cleanup actions for the resolved path
    // (see `cleanup_actions_for`).
    let anchor_pid = if let Some((ref pid, _)) = anchor_pid {
        let actions = cleanup_actions_for(resolved_path, &form_patch_states);
        let new_count = actions.len();
        update_anchor_actions_peer(rpc, adapter, pid, actions, timeout)?;
        Some((pid.clone(), new_count))
    } else {
        None
    };

    cs.resolved_path = resolved_path;
    cs.mode = config.mode;
    cs.instrumented = modules;
    cs.anchor_pid = anchor_pid;
    cs.form_patch_states = form_patch_states;

    Ok(())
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
    send_msg(adapter, msg)?;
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
    match cs.resolved_path {
        CoverPath::Native => native_snapshot(rpc, adapter, cs, timeout),
        CoverPath::FormPatch => fp_snapshot(rpc, adapter, &cs.form_patch_states, cs.mode, timeout),
        CoverPath::Auto => unreachable!("resolved_path is never Auto"),
    }
}

fn peer_reset<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    cs: &PeerCoverState,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    match cs.resolved_path {
        CoverPath::Native => native_reset(rpc, adapter, cs, timeout),
        CoverPath::FormPatch => fp_reset(rpc, adapter, &cs.form_patch_states, timeout),
        CoverPath::Auto => unreachable!("resolved_path is never Auto"),
    }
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
    cs: &PeerCoverState,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    pipeline_module_rpcs(
        rpc,
        adapter,
        &cs.instrumented,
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
    send_msg(adapter, msg)?;
    let mut reply = drive_pending(
        adapter,
        rpc,
        pending_id,
        timeout,
        "erly_companion:cleanup_anchor/2",
    )?;
    if let Some(reason) = take_badrpc_reason(&mut reply) {
        return Err(CoverClientError::BadRpc {
            call: "erly_companion:cleanup_anchor/2",
            reason: Box::new(reason),
        });
    }
    match &reply {
        Term::Atom(a) if a.as_str() == "ok" => Ok(()),
        _ => Err(CoverClientError::UnexpectedReply {
            context: "erly_companion:cleanup_anchor/2",
            term: erly_etf::describe_term(&reply),
        }),
    }
}

fn apply_module_filter(filter: &ModuleFilter, loaded: &[Atom]) -> Vec<Atom> {
    match filter {
        ModuleFilter::All => loaded
            .iter()
            .filter(|m| !is_stdlib_module(m))
            .cloned()
            .collect(),
        ModuleFilter::Include(modules) => modules.clone(),
        ModuleFilter::Exclude(excluded) => {
            let excluded: HashSet<&Atom> = excluded.iter().collect();
            loaded
                .iter()
                .filter(|m| !excluded.contains(m))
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
