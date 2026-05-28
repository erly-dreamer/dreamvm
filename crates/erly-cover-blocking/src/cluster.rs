//! Cluster-wide coverage session (`ClusterCoverSession`).
//!
//! Wraps a `Pool<A>` and drives per-peer coverage instrumentation, survey,
//! and cleanup. Uses the pool's `fan_out` primitive directly so we can carry
//! per-peer anchor pids and instrumented-module sets alongside the per-peer
//! Rpc state machines.

use std::collections::HashMap;
use std::fmt;
use std::thread;
use std::time::{Duration, Instant};

use erly_anchor::{Anchor, AnchorError, CleanupAction};
use erly_cluster_fanout::{FleetError, FleetResult};
use erly_dist_pool_blocking::{FanOutResult, PeerState, Pool};
use erly_erldist::{Adapter, DistMessage};
use erly_etf::{Term, TermDescription};
use erly_rpc::{LocalCaller, PendingId, Rpc, is_badrpc};
use erly_symbols::{Atom, NodeName, Pid};

use crate::error::CoverClientError;
use crate::form_patch::{
    FormPatchModuleState, fp_instrument_modules, fp_reset, fp_snapshot, fp_uncover_all,
};
use crate::native::{
    args_coverage_support, args_get_coverage, args_reset_coverage, args_set_coverage_mode, atom,
    is_stdlib_module, parse_coverage_support, parse_get_coverage, parse_reset_coverage,
    parse_set_coverage_mode,
};
use crate::path::resolve_path;
use crate::session::{anchor_err_to_cover, probe_companion_present};
use crate::types::{
    AnchorPolicy, CoverConfig, CoverPath, CoverageMode, CoverageSnapshot, ModuleFilter,
};

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), CoverClientError> {
    adapter
        .send(msg)
        .map_err(|e| CoverClientError::Adapter(e.to_string()))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    timeout: Duration,
    context: &'static str,
) -> Result<Term, CoverClientError> {
    erly_rpc_blocking::drive(adapter, rpc, pending_id, timeout).map_err(|e| match e {
        erly_rpc_blocking::DriveError::Timeout => CoverClientError::UnexpectedReply {
            context,
            term: TermDescription::Atom("timeout".to_owned()),
        },
        erly_rpc_blocking::DriveError::NodeDown => CoverClientError::UnexpectedReply {
            context,
            term: TermDescription::OtherShape,
        },
        erly_rpc_blocking::DriveError::Adapter(e) => CoverClientError::Adapter(e.to_string()),
    })
}

// ---------------------------------------------------------------------------
// Per-peer cover metadata
// ---------------------------------------------------------------------------

struct PeerCoverState {
    /// Stashed anchor pid and registered action count. The action count is
    /// required by `cleanup_anchor/2` to compute a scaled reply timeout.
    anchor_pid: Option<(Pid, usize)>,
    instrumented: Vec<Atom>,
    resolved_path: CoverPath,
    mode: CoverageMode,
    /// Per-module form-patch state; empty on the native path.
    form_patch_states: Vec<FormPatchModuleState>,
}

/// Peer begin outcome: (node, (rpc, cover_state)) for each successful peer.
type BeginOutcome = (Vec<(NodeName, (Rpc, PeerCoverState))>, Vec<NodeName>);

// ---------------------------------------------------------------------------
// ClusterCoverSession
// ---------------------------------------------------------------------------

/// A live coverage session spanning every healthy peer in a [`Pool`].
///
/// Each peer gets its own instrumentation, anchor, and cleanup. Surveys use
/// the pool's `fan_out` primitive. A failed peer lands in
/// [`FleetResult::failures`]; the session continues on the rest.
pub struct ClusterCoverSession<'a, A: Adapter> {
    pool: &'a mut Pool<A>,
    /// Per-peer Rpc state machines.
    rpcs: HashMap<NodeName, Rpc>,
    /// Per-peer coverage metadata (instrumented modules, anchor pid, etc.).
    cover_state: HashMap<NodeName, PeerCoverState>,
    /// Local caller identity used to create per-peer Rpcs on begin.
    #[allow(dead_code)]
    local_caller: LocalCaller,
    /// Config used at begin time; retained for diagnostics.
    #[allow(dead_code)]
    config: CoverConfig,
}

impl<'a, A> ClusterCoverSession<'a, A>
where
    A: Adapter,
    A::Error: fmt::Display,
{
    /// Begin a cluster-wide coverage session.
    ///
    /// Fans out `begin_peer` over every `Up` peer. The first-contact RPC may
    /// hit a transient `DistEvent::Closed` rex-readiness race on freshly-opened
    /// dist connections. A per-peer retry loop (up to 5 attempts total, 100 ms
    /// backoff) absorbs the race: the pool is ticked between attempts so it can
    /// process the `Closed` event, transition the peer through `Reconnecting`,
    /// and re-establish the connection before the next attempt. Once the first
    /// call answers, the connection is ready and the rest of `begin_peer`
    /// proceeds without retrying.
    pub fn begin(
        pool: &'a mut Pool<A>,
        local_caller: LocalCaller,
        config: CoverConfig,
        timeout: Duration,
    ) -> Result<Self, CoverClientError> {
        let local = local_caller.clone();
        let cfg = config.clone();

        // First pass: fan_out to all currently-Up peers.
        let initial: FanOutResult<(Rpc, PeerCoverState), CoverClientError> =
            pool.fan_out(|_node, adapter| {
                let mut rpc = Rpc::new(local.clone(), false);
                let mut cs = PeerCoverState {
                    anchor_pid: None,
                    instrumented: Vec::new(),
                    resolved_path: CoverPath::Native,
                    mode: cfg.mode,
                    form_patch_states: Vec::new(),
                };
                begin_peer(&mut rpc, adapter, &mut cs, &cfg, timeout).map(|()| (rpc, cs))
            });

        let mut rpcs: HashMap<NodeName, Rpc> = HashMap::new();
        let mut cover_state: HashMap<NodeName, PeerCoverState> = HashMap::new();
        for (node, (rpc, cs)) in initial.successes {
            rpcs.insert(node.clone(), rpc);
            cover_state.insert(node, cs);
        }

        // Retry loop: absorb transient first-contact Closed races.
        // OTP may close a freshly-opened dist connection before rex is wired
        // into the kernel. Up to 4 more attempts (5 total) with a 100 ms
        // backoff; the pool tick between attempts drives reconnect.
        let mut pending: Vec<NodeName> = initial.failures.into_iter().map(|(n, _)| n).collect();
        for _ in 0..4 {
            if pending.is_empty() {
                break;
            }
            // Let the pool process the Closed event and schedule a reconnect.
            thread::sleep(Duration::from_millis(100));
            pool.tick(Duration::from_millis(200));

            let (new_ok, still_failed) = retry_begin_peers(pool, pending, &local, &cfg, timeout);
            for (node, (rpc, cs)) in new_ok {
                rpcs.insert(node.clone(), rpc);
                cover_state.insert(node, cs);
            }
            pending = still_failed;
        }

        if cover_state.is_empty() {
            return Err(CoverClientError::Cluster(
                "no peers initialized for cluster cover session".to_owned(),
            ));
        }

        Ok(ClusterCoverSession {
            pool,
            rpcs,
            cover_state,
            local_caller,
            config,
        })
    }

    /// Keep the pool's connections alive and reconnect any that dropped while
    /// the session was idle, before an operation that fans out over them.
    ///
    /// `erly-dist-pool-blocking` is sans-io with no background tick thread: connections
    /// are only serviced when the consumer calls `Pool::tick`. A
    /// `ClusterCoverSession` that sits idle between `begin` and a survey (e.g. a
    /// consumer doing other work, or this crate's realotp tests driving the
    /// peers over auxiliary connections) stops ticking the pool, so its dist
    /// connections fall silent and the peer tears them down on `net_ticktime`
    /// expiry (~60s). The dropped connection's `Closed` event then drains the
    /// per-peer `Rpc` pending map, and the next survey RPC polls a drained
    /// pending -> `Status::Unknown`.
    ///
    /// This ticks the pool over a bounded `budget`: buffered `Closed` events are
    /// processed, `FixedDelay` reconnects fire (the peer BEAM node is still
    /// alive, so its coverage state -- `set_coverage_mode` / `persistent_term`
    /// counters -- survives the blip and re-survey is valid), and live
    /// connections are pumped. Returns as soon as every session peer is `Up`,
    /// or when the budget expires -- a peer that genuinely stays down (e.g. a
    /// killed node) is left for the subsequent `fan_out` to skip, so this never
    /// blocks the full budget once the recoverable peers are back.
    fn warm_pool(&mut self, budget: Duration) {
        let deadline = Instant::now() + budget;
        loop {
            self.pool.tick(Duration::from_millis(50));
            let peers = self.pool.peers();
            let all_up = self.cover_state.keys().all(|node| {
                peers
                    .iter()
                    .any(|p| &p.node == node && matches!(p.state, PeerState::Up))
            });
            if all_up || Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Survey all peers. Returns a [`FleetResult`] with one snapshot per peer.
    pub fn survey(&mut self, timeout: Duration) -> FleetResult<CoverageSnapshot> {
        self.warm_pool(Duration::from_secs(3));
        let rpcs = &mut self.rpcs;
        let cover = &mut self.cover_state;
        let fan: FanOutResult<CoverageSnapshot, CoverClientError> =
            self.pool.fan_out(|node, adapter| {
                if let (Some(rpc), Some(cs)) = (rpcs.get_mut(node), cover.get(node)) {
                    peer_snapshot(rpc, adapter, cs, timeout)
                } else {
                    Err(CoverClientError::UnexpectedReply {
                        context: "survey: no cover state for peer",
                        term: TermDescription::OtherShape,
                    })
                }
            });
        fan_to_fleet(fan)
    }

    /// Survey + reset.
    pub fn survey_and_reset(&mut self, timeout: Duration) -> FleetResult<CoverageSnapshot> {
        self.warm_pool(Duration::from_secs(3));
        let rpcs = &mut self.rpcs;
        let cover = &mut self.cover_state;
        let fan: FanOutResult<CoverageSnapshot, CoverClientError> =
            self.pool.fan_out(|node, adapter| {
                if let (Some(rpc), Some(cs)) = (rpcs.get_mut(node), cover.get(node)) {
                    let snap = peer_snapshot(rpc, adapter, cs, timeout)?;
                    peer_reset(rpc, adapter, cs, timeout)?;
                    Ok(snap)
                } else {
                    Err(CoverClientError::UnexpectedReply {
                        context: "survey_and_reset: no cover state for peer",
                        term: TermDescription::OtherShape,
                    })
                }
            });
        fan_to_fleet(fan)
    }

    /// End the session. Runs per-peer cleanup. Returns a final snapshot per peer.
    pub fn end(mut self, timeout: Duration) -> FleetResult<CoverageSnapshot> {
        self.warm_pool(Duration::from_secs(3));
        let rpcs = &mut self.rpcs;
        let cover = &mut self.cover_state;
        let fan: FanOutResult<CoverageSnapshot, CoverClientError> =
            self.pool.fan_out(|node, adapter| {
                if let (Some(rpc), Some(cs)) = (rpcs.get_mut(node), cover.get(node)) {
                    let snap = peer_snapshot(rpc, adapter, cs, timeout)?;
                    // Form-patch: uncover modules (best-effort; first error returned).
                    if cs.resolved_path == CoverPath::FormPatch && !cs.form_patch_states.is_empty()
                    {
                        fp_uncover_all(rpc, adapter, &cs.form_patch_states, timeout)?;
                    }
                    if let Some((ref pid, action_count)) = cs.anchor_pid {
                        // Best-effort anchor cleanup; ignore errors.
                        let _ = cleanup_anchor(rpc, adapter, pid, action_count, timeout);
                    }
                    Ok(snap)
                } else {
                    Err(CoverClientError::UnexpectedReply {
                        context: "end: no cover state for peer",
                        term: TermDescription::OtherShape,
                    })
                }
            });
        fan_to_fleet(fan)
    }
}

// ---------------------------------------------------------------------------
// Per-peer operations
// ---------------------------------------------------------------------------

/// Attempt `begin_peer` once for each node in `pending` using the pool's live
/// adapter. Returns `(successes, still-failing)`. Used by the retry loop in
/// [`ClusterCoverSession::begin`].
fn retry_begin_peers<A>(
    pool: &mut Pool<A>,
    pending: Vec<NodeName>,
    local: &LocalCaller,
    config: &CoverConfig,
    timeout: Duration,
) -> BeginOutcome
where
    A: Adapter,
    A::Error: fmt::Display,
{
    let mut successes = Vec::new();
    let mut failures = Vec::new();
    for node in pending {
        let adapter = match pool.get_or_connect(&node) {
            Ok(a) => a,
            Err(_) => {
                failures.push(node);
                continue;
            }
        };
        let mut rpc = Rpc::new(local.clone(), false);
        let mut cs = PeerCoverState {
            anchor_pid: None,
            instrumented: Vec::new(),
            resolved_path: CoverPath::Native,
            mode: config.mode,
            form_patch_states: Vec::new(),
        };
        match begin_peer(&mut rpc, adapter, &mut cs, config, timeout) {
            Ok(()) => successes.push((node, (rpc, cs))),
            Err(_) => failures.push(node),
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
    // Step 1: resolve the path. Explicit FormPatch does not need the native
    // coverage probe, which is absent before OTP 27.
    let resolved_path = if config.path == CoverPath::FormPatch {
        CoverPath::FormPatch
    } else {
        let (pending_id, msg) = rpc.call(
            atom("code"),
            atom("coverage_support"),
            args_coverage_support(),
        );
        send_msg(adapter, msg)?;
        let reply = drive_pending(adapter, rpc, pending_id, timeout, "code:coverage_support/0")?;
        let coverage_support = parse_coverage_support(reply)?;
        resolve_path(config.path, coverage_support, config.mode)?
    };

    // Step 2: query loaded modules and apply filter (needed before anchor install
    // for UncoverModule action list, and before form-patch instrumentation).
    let (pending_id, msg) = rpc.call(atom("erlang"), atom("loaded"), Term::Nil);
    send_msg(adapter, msg)?;
    let loaded_reply = drive_pending(adapter, rpc, pending_id, timeout, "erlang:loaded/0")?;
    let loaded = parse_loaded_atoms(loaded_reply)?;
    let modules = apply_module_filter(&config.module_filter, &loaded);

    // Step 3: derive local node name (same technique as CoverSession::begin in session.rs).
    let local_node: NodeName = {
        let node_atom = rpc.self_pid().node();
        NodeName::parse(node_atom.as_str()).unwrap_or_else(|_| {
            NodeName::parse("erly@127.0.0.1").expect("fallback node name is valid")
        })
    };

    // Step 4: install the per-peer anchor per AnchorPolicy. Each peer carries its own
    // anchor with UncoverModule actions scoped to that peer's instrumented set.
    // See docs/crates/erly-cover-blocking.md "Per-peer anchor disposition in
    // cluster sessions": one Anchor per peer.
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

    // Step 5: B2 -- probe companion presence for form-patch AFTER anchor install
    // (RequireAnchor loads the companion; probe must run after so it passes).
    // For NoAnchor / OptionalAnchor-without-companion the probe fires here and
    // returns CompanionRequired before any instrumentation work starts.
    if resolved_path == CoverPath::FormPatch && config.companion_required_for_form_patch {
        probe_companion_present(rpc, adapter, timeout)?;
    }

    // Step 6: instrument per the resolved path.
    let form_patch_states = match resolved_path {
        CoverPath::Native => {
            let (pending_id, msg) = rpc.call(
                atom("code"),
                atom("set_coverage_mode"),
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
            // B1: instrument modules via the form-patch path (same as CoverSession::begin).
            // On partial failure, uncover any already-instrumented modules before
            // returning the error (same discipline as CoverSession::begin_after_anchor).
            match fp_instrument_modules(rpc, adapter, &modules, config.mode, timeout) {
                Ok(states) => states,
                Err((partial_states, instrument_err)) => {
                    if !partial_states.is_empty() {
                        let _ = fp_uncover_all(rpc, adapter, &partial_states, timeout);
                    }
                    return Err(instrument_err);
                }
            }
        }
        CoverPath::Auto => unreachable!("resolve_path must not return CoverPath::Auto"),
    };

    // Step 7: register per-peer UncoverModule cleanup actions with the anchor.
    let anchor_pid = if let Some((ref pid, _)) = anchor_pid {
        let actions: Vec<CleanupAction> = modules
            .iter()
            .map(|m| CleanupAction::UncoverModule(m.clone()))
            .collect();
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
    use erly_anchor::args_update_anchor;
    let (pending_id, msg) = rpc.call(
        atom("erly_companion"),
        atom("update_anchor"),
        args_update_anchor(pid, actions),
    );
    send_msg(adapter, msg)?;
    let reply = drive_pending(
        adapter,
        rpc,
        pending_id,
        timeout,
        "erly_companion:update_anchor/2",
    )?;
    if let Some(reason) = is_badrpc(&reply) {
        return Err(CoverClientError::UnexpectedReply {
            context: "erly_companion:update_anchor/2",
            term: erly_etf::describe_term(reason),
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

/// Snapshot coverage data for one peer, dispatching on the resolved path.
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

/// Reset coverage counters for one peer, dispatching on the resolved path.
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
// parse_get_coverage discriminates the {badrpc, _} envelope internally.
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
        at: Instant::now(),
    };
    for module in &cs.instrumented {
        let (pending_id, msg) = rpc.call(
            atom("code"),
            atom("get_coverage"),
            args_get_coverage(cs.mode, module),
        );
        send_msg(adapter, msg)?;
        let reply = drive_pending(adapter, rpc, pending_id, timeout, "code:get_coverage/2")?;
        // Best-effort per module: skip NotCovered (module not instrumented).
        match parse_get_coverage(cs.mode, module.clone(), reply, &mut snap) {
            Ok(()) => {}
            Err(CoverClientError::NotCovered { .. }) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(snap)
}

fn native_reset<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    cs: &PeerCoverState,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    for module in &cs.instrumented {
        let (pending_id, msg) = rpc.call(
            atom("code"),
            atom("reset_coverage"),
            args_reset_coverage(module),
        );
        send_msg(adapter, msg)?;
        let reply = drive_pending(adapter, rpc, pending_id, timeout, "code:reset_coverage/1")?;
        parse_reset_coverage(reply)?;
    }
    Ok(())
}

fn cleanup_anchor<A: Adapter>(
    rpc: &mut Rpc,
    adapter: &mut A,
    pid: &Pid,
    action_count: usize,
    timeout: Duration,
) -> Result<(), CoverClientError> {
    let args = erly_anchor::args_cleanup_anchor(pid, action_count)?;
    let (pending_id, msg) = rpc.call(atom("erly_companion"), atom("cleanup_anchor"), args);
    send_msg(adapter, msg)?;
    let reply = drive_pending(
        adapter,
        rpc,
        pending_id,
        timeout,
        "erly_companion:cleanup_anchor/2",
    )?;
    if let Some(reason) = is_badrpc(&reply) {
        return Err(CoverClientError::UnexpectedReply {
            context: "erly_companion:cleanup_anchor/2",
            term: erly_etf::describe_term(reason),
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
        ModuleFilter::Exclude(excluded) => loaded
            .iter()
            .filter(|m| !excluded.contains(m))
            .cloned()
            .collect(),
    }
}

fn parse_loaded_atoms(reply: Term) -> Result<Vec<Atom>, CoverClientError> {
    if let Some(reason) = is_badrpc(&reply) {
        return Err(CoverClientError::UnexpectedReply {
            context: "erlang:loaded/0",
            term: erly_etf::describe_term(reason),
        });
    }
    let items = match &reply {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements.clone(),
        _ => {
            return Err(CoverClientError::UnexpectedReply {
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
                return Err(CoverClientError::UnexpectedReply {
                    context: "erlang:loaded/0 atom",
                    term: erly_etf::describe_term(&other),
                });
            }
        }
    }
    Ok(modules)
}

// ---------------------------------------------------------------------------
// FanOutResult -> FleetResult
// ---------------------------------------------------------------------------

fn fan_to_fleet<T>(fan: FanOutResult<T, CoverClientError>) -> FleetResult<T> {
    FleetResult {
        successes: fan.successes,
        failures: fan
            .failures
            .into_iter()
            .map(|(n, e)| (n, FleetError::Adapter(Box::new(e))))
            .collect(),
        skipped: fan.skipped.into_iter().map(|(n, _)| n).collect(),
    }
}
