//! Deterministic Time-Travel Replay Engine (`dreamvm debug replay` & DAP `stepBack` / `step-cause`
//! / counterfactual branching) built on zero-swizzle `[RawWord]` [`ActorSliceCheckpoint`]s.
//!
//! Because `RawWord(u64)` coordinates are base-relative `(SpaceId, word_idx)` indices rather
//! than virtual memory pointers, actor heaps snapshot and restore via plain `Vec<RawWord>`
//! slice `memcpy` (`0` pointer swizzling), bounding `step_back(k)` and `goto_turn(n)` to
//! `O(checkpoint_interval)` scheduler turns!

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};

use dreamvm_core_actor::{
    ActorSliceCheckpoint, CausalToken, DetachedTerm, ExecutionHome, FlightKind, LocalTimerWheel,
    StateLineageEntry,
};
use dreamvm_core_heap::term_printer::render_term;
use dreamvm_core_word::{ATOM_ERROR, ATOM_OK, RawWord};
use erly_crashdump::sim_reproducer::{SimCounterexampleArtifact, SimFaultEntry};

use crate::sim_cluster_multi::{
    FabricSnapshot, MultiNodeSimCluster, ReplayPick, ReplayStep, SimHierarchyRng, erlang_text,
};
use crate::snapshot_cbor::format_pid_for_dump;

/// Configuration for initializing a [`SimReplayEngine`].
#[derive(Clone, Debug)]
pub struct ReplayScenarioConfig {
    pub artifact: SimCounterexampleArtifact,
    pub beam_blobs: Vec<Vec<u8>>,
    pub override_entry: Option<(String, String)>,
    pub checkpoint_interval: usize,
}

impl ReplayScenarioConfig {
    #[must_use]
    pub fn new(artifact: SimCounterexampleArtifact, beam_blobs: Vec<Vec<u8>>) -> Self {
        Self {
            artifact,
            beam_blobs,
            override_entry: None,
            checkpoint_interval: 32,
        }
    }
}

/// One recorded causal send edge `(send_turn, sender) -> (dst_node, dst_pid_or_reg)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayCausalSend {
    pub send_turn: usize,
    pub send_node: usize,
    pub sender_pid: RawWord,
    pub dst_node: usize,
    pub dst_pid: Option<RawWord>,
    pub description: String,
    pub causal_serial: Option<u64>,
    pub msg_fp32: u32,
}

/// Resolved happens-before jump returned by [`SimReplayEngine::step_cause`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepCauseJump {
    pub recv_turn: usize,
    pub recv_node: usize,
    pub recv_node_name: String,
    pub recv_pid: RawWord,
    pub send_turn: usize,
    pub send_node: usize,
    pub send_node_name: String,
    pub sender_pid: RawWord,
    pub description: String,
    pub causal_serial: Option<u64>,
    pub replay_steps_from_checkpoint: usize,
}

/// Per-turn metadata recorded by [`SimReplayEngine`].
#[derive(Clone, Debug)]
pub struct ReplayTurnRecord {
    pub turn: usize,
    pub virtual_ms: u64,
    pub node_idx: usize,
    pub node_name: String,
    pub sched_idx: usize,
    pub actor_pid: RawWord,
    pub mfa: Option<String>,
    pub flight_seq_min: u64,
    pub flight_seq_max: u64,
    pub sends: Vec<ReplayCausalSend>,
    pub causal_recv_from: Option<ReplayCausalSend>,
}

/// Counterfactual schedule or fault perturbation applied at a paused replay turn `N`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CounterfactualMutation {
    /// Inject a symmetric (`asymmetric == false`) or one-way (`asymmetric == true`) partition.
    InjectPartition {
        node_a: String,
        node_b: String,
        asymmetric: bool,
    },
    /// Heal all active network partitions and link packet drops at turn `N`.
    HealNetwork,
    /// Cancel active `LocalTimerWheel` and `erlang:send_after`/`start_timer` timers at turn `N`.
    DropTimers {
        node_idx: Option<usize>,
        pid: Option<RawWord>,
    },
    /// Permute the runnable `(node, scheduler)` and `run_queue` head selection at turn `N`.
    PermuteRunnableTurns,
    /// Inject a deterministic VFS fault (`enospc`, `eio`, `eacces`, `short_write`) at turn `N`.
    InjectFsFault {
        node: String,
        path: String,
        kind: String,
    },
}

/// Outcome of forking a counterfactual simulation branch from turn `N`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CounterfactualOutcome {
    pub branched_at_turn: usize,
    pub mutation_description: String,
    /// A failure was observed after the mutation and continuation: an uncaught root
    /// exception, an error-headed root result, or a recorded incident. It is not
    /// compared with the failure seen before the branch.
    pub failure_observed: bool,
    pub failure_reason: Option<String>,
    pub turns_executed: usize,
    pub final_virtual_ms: u64,
    pub trace_digest: u64,
}

/// Rich point-in-time actor & cluster inspection at `cursor_turn`.
#[derive(Clone, Debug)]
pub struct ReplayTurnInspection {
    pub turn: usize,
    pub total_recorded_turns: usize,
    pub virtual_ms: u64,
    pub trace_digest: u64,
    pub focus_node_idx: usize,
    pub focus_node_name: String,
    pub focus_pid: Option<RawWord>,
    pub focus_mfa: Option<String>,
    pub stitched_stack: Vec<String>,
    pub heap_registers: Vec<(String, String)>,
    pub mailbox_preview: Vec<String>,
    pub causal_token: Option<CausalToken>,
    pub causal_ingress: Option<String>,
    pub state_lineage: Vec<StateLineageEntry>,
    pub checkpoints_retained: usize,
    pub checkpoint_raw_words: usize,
    pub last_replay_steps: usize,
}

#[derive(Clone)]
struct ShardSliceCheckpoint {
    run_queue: VecDeque<u32>,
    timer_wheel: LocalTimerWheel,
    actors: Vec<(u32, ActorSliceCheckpoint)>,
}

#[derive(Clone)]
struct NodeSliceCheckpoint {
    virtual_ms: u64,
    shards: Vec<ShardSliceCheckpoint>,
}

/// Periodic zero-swizzle `[RawWord]` slice checkpoint across all simulated nodes.
#[derive(Clone)]
struct ClusterSliceCheckpoint {
    turn: usize,
    topology_epoch: u64,
    world_fingerprints: Vec<u64>,
    virtual_ms: u64,
    epoch: u64,
    rng: SimHierarchyRng,
    trace_digest: u64,
    schedule_switches: usize,
    causal_steps: Vec<String>,
    fault_cursor: usize,
    pick: ReplayPick,
    fabric: FabricSnapshot,
    nodes: Vec<NodeSliceCheckpoint>,
}

impl ClusterSliceCheckpoint {
    fn total_raw_words(&self) -> usize {
        self.nodes
            .iter()
            .flat_map(|n| &n.shards)
            .flat_map(|s| &s.actors)
            .map(|(_, cp)| {
                cp.young_words.len() + cp.old_top + cp.saved_words.len() + cp.mailbox_entries.len()
            })
            .sum()
    }
}

/// Why the most recent forward step of a [`SimReplayEngine`] could not run a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayStop {
    /// Nothing is runnable and no timer, delivery or fault remains: the run is over.
    Quiescent,
    /// Only timers and deliveries that never produced runnable work were left, and the
    /// bound on idle clock advances ran out before the cluster went quiet. Stepping
    /// again continues from there.
    IdleAdvanceLimit,
}

/// Virtual-clock advances a single replay step may spend waiting for work.
const IDLE_ADVANCE_LIMIT: usize = 256;

/// Interactive deterministic replay engine supporting `goto_turn`, `step_back`, `step_cause`,
/// and counterfactual branching.
pub struct SimReplayEngine {
    cfg: ReplayScenarioConfig,
    pub cluster: MultiNodeSimCluster,
    root_pid: RawWord,
    pick: ReplayPick,
    stop: Option<ReplayStop>,
    cursor_turn: usize,
    focus: Option<(usize, RawWord)>,
    topology_epoch: u64,
    last_world_fingerprints: Vec<u64>,
    records: Vec<ReplayTurnRecord>,
    /// FIFO unconsumed causal sends per `(dst_node, dst_pid_raw)`.
    pending_deliveries: BTreeMap<(usize, u64), VecDeque<ReplayCausalSend>>,
    /// Cross-node frames enqueued on `SimNetFabric` indexed by `frame_seq`.
    wire_enqueued: BTreeMap<u64, ReplayCausalSend>,
    /// Resolved `(recv_turn, recv_node, recv_pid_raw) -> ReplayCausalSend`.
    recv_links: Vec<(usize, usize, RawWord, ReplayCausalSend)>,
    checkpoints: Vec<ClusterSliceCheckpoint>,
    last_replay_steps: usize,
}

impl SimReplayEngine {
    /// Initializes a fresh deterministic replay session at turn `0` (post-spawn).
    ///
    /// The artifact's recorded scheduling (scheduler count, burst size and per-turn
    /// reduction budget) is replayed unchanged. The scenario's entry process, from
    /// `override_entry` or the artifact's `Module:Function` scenario, must be loaded on
    /// the first node; an unusable entry is an error, never a session without a root.
    pub fn new(mut cfg: ReplayScenarioConfig) -> Result<Self, String> {
        cfg.checkpoint_interval = cfg.checkpoint_interval.max(1);
        let (cluster, root_pid) = Self::build_fresh_cluster(&cfg)?;
        let initial_focus = Some((0usize, root_pid));
        let last_world_fingerprints = Self::cluster_world_fingerprints(&cluster);
        let mut engine = Self {
            cfg,
            cluster,
            root_pid,
            pick: ReplayPick::default(),
            stop: None,
            cursor_turn: 0,
            focus: initial_focus,
            topology_epoch: 0,
            last_world_fingerprints,
            records: Vec::new(),
            pending_deliveries: BTreeMap::new(),
            wire_enqueued: BTreeMap::new(),
            recv_links: Vec::new(),
            checkpoints: Vec::new(),
            last_replay_steps: 0,
        };
        engine.maybe_capture_checkpoint(true);
        Ok(engine)
    }

    fn cluster_world_fingerprints(cluster: &MultiNodeSimCluster) -> Vec<u64> {
        use dreamvm_core_heap::origin_alloc::{AllocCategory as _, Ets};
        let ets_live = Ets::live_bytes() as u64;
        cluster
            .nodes
            .iter()
            .map(|sim| sim.dir.world_state_fingerprint() ^ ets_live)
            .collect()
    }

    fn build_fresh_cluster(
        cfg: &ReplayScenarioConfig,
    ) -> Result<(MultiNodeSimCluster, RawWord), String> {
        let node_names: Vec<String> = if cfg.artifact.nodes.is_empty() {
            vec!["node_a@sim".to_owned()]
        } else {
            cfg.artifact.nodes.clone()
        };
        let node_refs: Vec<&str> = node_names.iter().map(String::as_str).collect();
        let scheds = cfg.artifact.schedulers_per_node.max(1);
        let mut cluster = MultiNodeSimCluster::new(&node_refs, scheds, cfg.artifact.master_seed);
        cluster.set_burst_turns(cfg.artifact.burst_turns);
        cluster.set_scheduled_faults(cfg.artifact.faults.clone());
        for sim in &cluster.nodes {
            sim.set_default_gates(dreamvm_core_actor::gate_bits::FLIGHT_RING);
        }
        for blob in &cfg.beam_blobs {
            cluster.load_beam_on_all_nodes(blob)?;
        }
        let (m, f) = cfg
            .override_entry
            .as_ref()
            .map(|(m, f)| (m.as_str(), f.as_str()))
            .or_else(|| cfg.artifact.scenario.split_once(':'))
            .ok_or_else(|| {
                format!(
                    "replay scenario {:?} names no entry: expected `Module:Function` or an entry override",
                    cfg.artifact.scenario
                )
            })?;
        let root_atom = cluster.nodes[0].atoms.intern(m);
        let Some(entry_module) = cluster.nodes[0].code_server.get_active(root_atom) else {
            return Err(format!(
                "replay entry module `{m}` is not loaded on {}",
                cluster.node_names[0]
            ));
        };
        let entry_fun = cluster.nodes[0].atoms.intern(f);
        if !entry_module.exports.contains_key(&(entry_fun, 0)) {
            return Err(format!(
                "replay entry module `{m}` does not export `{f}/0`: the entry runs with no arguments"
            ));
        }
        let root_pid = cluster.nodes[0].spawn_beam_mfa(m, f, &[]);
        for shard in &mut cluster.nodes[0].shards {
            shard.drain_spawns_and_signals();
        }
        for peer_sim in cluster.nodes.iter_mut().skip(1) {
            let peer_ma = peer_sim.atoms.intern(m);
            let peer_fa = peer_sim.atoms.intern("sim_peer_entry");
            if peer_sim
                .code_server
                .get_active(peer_ma)
                .is_some_and(|lm| lm.exports.contains_key(&(peer_fa, 0)))
            {
                let pp = peer_sim.spawn_beam_mfa(m, "sim_peer_entry", &[]);
                let reg_atom = peer_sim.atoms.intern("sim_peer");
                let _ = peer_sim.dir.register_name(reg_atom, pp);
                for shard in &mut peer_sim.shards {
                    shard.drain_spawns_and_signals();
                }
            }
        }
        Ok((cluster, root_pid))
    }

    #[inline]
    #[must_use]
    pub const fn cursor_turn(&self) -> usize {
        self.cursor_turn
    }

    #[inline]
    #[must_use]
    pub fn recorded_turns(&self) -> &[ReplayTurnRecord] {
        &self.records
    }

    /// Why the latest forward step ran no turn, or `None` when it ran one (or none was
    /// attempted yet). Tells quiescence from running out of idle clock advances.
    #[inline]
    #[must_use]
    pub const fn stop_reason(&self) -> Option<ReplayStop> {
        self.stop
    }

    /// The scenario's root process on the first node.
    #[inline]
    #[must_use]
    pub const fn root_pid(&self) -> RawWord {
        self.root_pid
    }

    #[inline]
    #[must_use]
    pub const fn last_replay_steps(&self) -> usize {
        self.last_replay_steps
    }

    #[inline]
    #[must_use]
    pub fn checkpoint_count(&self) -> usize {
        self.checkpoints.len()
    }

    /// Focuses inspection on `pid` of node `node_idx`.
    pub fn set_focus(&mut self, node_idx: usize, pid: RawWord) -> Result<(), String> {
        self.check_node(node_idx)?;
        self.focus = Some((node_idx, pid));
        Ok(())
    }

    fn check_node(&self, node_idx: usize) -> Result<(), String> {
        if node_idx < self.cluster.nodes.len() {
            Ok(())
        } else {
            Err(format!(
                "node index {node_idx} is out of range (cluster has {} nodes)",
                self.cluster.nodes.len()
            ))
        }
    }

    fn compute_topology_changed(&mut self) -> bool {
        let cur = Self::cluster_world_fingerprints(&self.cluster);
        if cur != self.last_world_fingerprints {
            self.last_world_fingerprints = cur;
            self.topology_epoch = self.topology_epoch.wrapping_add(1);
            true
        } else {
            false
        }
    }

    fn has_any_pending_inbox_or_bif_timers(&self) -> bool {
        self.cluster.nodes.iter().any(|sim| {
            sim.dir.earliest_bif_timer_deadline().is_some()
                || sim
                    .shards
                    .iter()
                    .any(|s| s.has_pending_inbox_work() || s.has_pending_outbox())
        })
    }

    fn maybe_capture_checkpoint(&mut self, force: bool) {
        let interval = self.cfg.checkpoint_interval;
        if !force && !self.cursor_turn.is_multiple_of(interval) {
            return;
        }
        if self.checkpoints.iter().any(|c| c.turn == self.cursor_turn) {
            return;
        }
        if self.has_any_pending_inbox_or_bif_timers() && !force {
            return;
        }
        let mut nodes_cp = Vec::with_capacity(self.cluster.nodes.len());
        for sim in &self.cluster.nodes {
            let mut shards_cp = Vec::with_capacity(sim.shards.len());
            for shard in &sim.shards {
                let mut actors = Vec::new();
                for (slot_idx, slot_opt) in shard.slots.iter().enumerate() {
                    if let Some(actor) = slot_opt.as_ref() {
                        let Some(actor_cp) = actor.capture_slice_checkpoint() else {
                            return;
                        };
                        actors.push((slot_idx as u32, actor_cp));
                    }
                }
                shards_cp.push(ShardSliceCheckpoint {
                    run_queue: shard.run_queue.clone(),
                    timer_wheel: shard.timer_wheel.clone(),
                    actors,
                });
            }
            nodes_cp.push(NodeSliceCheckpoint {
                virtual_ms: sim.virtual_ms,
                shards: shards_cp,
            });
        }
        if self.checkpoints.len() >= 128 {
            // Keep checkpoint 0 and drop every other older middle checkpoint.
            self.checkpoints.remove(1);
        }
        self.checkpoints.push(ClusterSliceCheckpoint {
            turn: self.cursor_turn,
            topology_epoch: self.topology_epoch,
            world_fingerprints: Self::cluster_world_fingerprints(&self.cluster),
            virtual_ms: self.cluster.virtual_ms,
            epoch: self.cluster.epoch,
            rng: self.cluster.rng,
            trace_digest: self.cluster.trace_digest,
            schedule_switches: self.cluster.schedule_switches,
            causal_steps: self.cluster.causal_steps.clone(),
            fault_cursor: self.cluster.fault_cursor(),
            pick: self.pick,
            fabric: self.cluster.fabric.capture_snapshot(),
            nodes: nodes_cp,
        });
    }

    /// Whether `Actor::restore_slice_checkpoint` will accept `slice` for `actor`: the
    /// same pid, a BEAM home, and a module the code server resolves (or the one already
    /// running). Checked for every actor before any actor is touched, because a
    /// rejection after the first restore would leave the earlier actors rewound. The
    /// slice's cold state needs no check: capture refused to snapshot anything that
    /// cannot be cloned again, and the snapshot it kept clones the same way.
    fn actor_accepts_slice(
        actor: &dreamvm_core_actor::Actor,
        slice: &ActorSliceCheckpoint,
        code_server: &dreamvm_core_code::CodeServer,
    ) -> bool {
        let ExecutionHome::Beam(beam) = &actor.exec.home else {
            return false;
        };
        actor.hot.pid == slice.hot.pid
            && (code_server.get_arc_by_id(slice.active_mod_id).is_some()
                || beam.active_mod_id == slice.active_mod_id)
    }

    fn try_restore_checkpoint_in_place(&mut self, cp_idx: usize) -> bool {
        let cur_world = Self::cluster_world_fingerprints(&self.cluster);
        let cp = &self.checkpoints[cp_idx];
        if cp.topology_epoch != self.topology_epoch
            || cp.world_fingerprints != cur_world
            || self.has_any_pending_inbox_or_bif_timers()
        {
            return false;
        }
        // Verify exact live slot + exact generational `actor.hot.pid` match across all shards:
        for (n_idx, n_cp) in cp.nodes.iter().enumerate() {
            let Some(sim) = self.cluster.nodes.get(n_idx) else {
                return false;
            };
            for (s_idx, s_cp) in n_cp.shards.iter().enumerate() {
                let Some(shard) = sim.shards.get(s_idx) else {
                    return false;
                };
                let cur_live = shard.slots.iter().filter(|o| o.is_some()).count();
                if cur_live != s_cp.actors.len() {
                    return false;
                }
                for (slot_idx, actor_cp) in &s_cp.actors {
                    let Some(live_actor) =
                        shard.slots.get(*slot_idx as usize).and_then(Option::as_ref)
                    else {
                        return false;
                    };
                    if !Self::actor_accepts_slice(live_actor, actor_cp, &sim.code_server) {
                        return false;
                    }
                }
            }
        }

        // Every actor accepted its slice, so the restores below cannot fail part-way:
        // a rejection anywhere leaves the cluster, fabric, cursor, run queues and
        // timers exactly as they were, and the next candidate (or the rebuild) starts
        // from state no failed attempt has touched.
        for (n_idx, n_cp) in cp.nodes.iter().enumerate() {
            let sim = &mut self.cluster.nodes[n_idx];
            let cs = &sim.code_server;
            for (s_idx, s_cp) in n_cp.shards.iter().enumerate() {
                let shard = &mut sim.shards[s_idx];
                for (slot_idx, actor_cp) in &s_cp.actors {
                    if let Some(Some(actor)) = shard.slots.get_mut(*slot_idx as usize) {
                        let restored = actor.restore_slice_checkpoint(actor_cp, |mid| {
                            cs.get_arc_by_id(mid).cloned()
                        });
                        if !restored {
                            debug_assert!(false, "a pre-validated actor slice must restore");
                            return false;
                        }
                    }
                }
            }
        }

        // Every actor is restored: publish zero-swizzle shard run queues, timers and
        // cluster + fabric state.
        for (n_idx, n_cp) in cp.nodes.iter().enumerate() {
            let sim = &mut self.cluster.nodes[n_idx];
            sim.virtual_ms = n_cp.virtual_ms;
            for (s_idx, s_cp) in n_cp.shards.iter().enumerate() {
                let shard = &mut sim.shards[s_idx];
                shard.run_queue.clone_from(&s_cp.run_queue);
                shard.timer_wheel = s_cp.timer_wheel.clone();
            }
        }
        self.cluster.virtual_ms = cp.virtual_ms;
        self.cluster.epoch = cp.epoch;
        self.cluster.rng = cp.rng;
        self.cluster.trace_digest = cp.trace_digest;
        self.cluster.schedule_switches = cp.schedule_switches;
        self.cluster.causal_steps.clone_from(&cp.causal_steps);
        self.cluster.set_fault_cursor(cp.fault_cursor);
        self.cluster.restore_fabric_snapshot(&cp.fabric);
        self.pick = cp.pick;
        self.stop = None;
        self.cursor_turn = cp.turn;
        true
    }

    fn snapshot_flight_max_seqs(&self) -> Vec<Vec<u64>> {
        self.cluster
            .nodes
            .iter()
            .map(|sim| {
                sim.dir
                    .shard_flight_rings
                    .iter()
                    .take(sim.dir.online_schedulers())
                    .map(|r| r.coverage_bounds().0)
                    .collect()
            })
            .collect()
    }

    fn step_one_internal(&mut self, permute_choice: bool) -> bool {
        let next_turn = self.cursor_turn + 1;
        let record_new = next_turn > self.records.len();
        let before_flight = if record_new {
            self.snapshot_flight_max_seqs()
        } else {
            Vec::new()
        };
        let before_net_seq = self.cluster.fabric.next_frame_seq();
        let budget = self.cfg.artifact.reduction_budget.max(1);

        let step = self.cluster.step_single_turn_for_replay(
            self.cursor_turn,
            budget,
            &mut self.pick,
            permute_choice,
            IDLE_ADVANCE_LIMIT,
        );
        let ReplayStep::Ran {
            node_idx,
            sched_idx,
            actor_pid,
            entry_mfa,
        } = step
        else {
            self.stop = Some(if matches!(step, ReplayStep::IdleLimit) {
                ReplayStop::IdleAdvanceLimit
            } else {
                ReplayStop::Quiescent
            });
            return false;
        };
        self.stop = None;

        self.cursor_turn = next_turn;
        self.focus = Some((node_idx, actor_pid));
        let topo_changed = self.compute_topology_changed();
        let delivered_wire = self.cluster.fabric.take_delivered_frames();

        if record_new {
            let mfa = self.resolve_actor_mfa(node_idx, actor_pid).or(entry_mfa);
            let mut sends = Vec::new();
            let mut causal_recv_from: Option<ReplayCausalSend> = None;
            let mut seq_min = u64::MAX;
            let mut seq_max = 0u64;

            // Move cross-node message frames (excluding remote exit signals) delivered
            // before/during this turn from `wire_enqueued` into
            // `pending_deliveries[(dst_node, resolved_dst_pid)]` with exact `msg_fp32`.
            for (f_seq, dst_n, dst_pid, msg_fp32) in delivered_wire {
                if let Some(mut edge) = self.wire_enqueued.remove(&f_seq) {
                    edge.dst_node = dst_n;
                    edge.dst_pid = Some(dst_pid);
                    edge.msg_fp32 = msg_fp32;
                    self.pending_deliveries
                        .entry((dst_n, dst_pid.0))
                        .or_default()
                        .push_back(edge);
                }
            }

            // Newly enqueued cross-node wire frames. The fabric does not record which
            // process sent a frame, so only frames leaving the selected actor's node
            // are attributed to it; frames other nodes emitted while the turn's
            // service work ran have no known sender and record no edge.
            for (f_seq, from_n, to_n, desc) in self
                .cluster
                .fabric
                .inspect_frames_since(before_net_seq)
                .into_iter()
                .filter(|(_, from_n, _, _)| *from_n == node_idx)
            {
                let serial = self.read_actor_causal_serial(from_n, actor_pid);
                let edge = ReplayCausalSend {
                    send_turn: next_turn,
                    send_node: from_n,
                    sender_pid: actor_pid,
                    dst_node: to_n,
                    dst_pid: None,
                    description: desc,
                    causal_serial: serial,
                    msg_fp32: 0,
                };
                self.wire_enqueued.insert(f_seq, edge.clone());
                sends.push(edge);
            }

            // Check newly written `FlightEvent`s across nodes/shards:
            for (n_idx, sim) in self.cluster.nodes.iter().enumerate() {
                let online = sim.dir.online_schedulers();
                for (r_idx, ring) in sim.dir.shard_flight_rings.iter().take(online).enumerate() {
                    let prev_seq = before_flight
                        .get(n_idx)
                        .and_then(|v| v.get(r_idx))
                        .copied()
                        .unwrap_or(0);
                    let cur_written = ring.coverage_bounds().0;
                    if cur_written <= prev_seq {
                        continue;
                    }
                    let delta = (cur_written - prev_seq).min(128) as usize;
                    for ev in ring.snapshot_tail(delta) {
                        if ev.seq <= prev_seq {
                            continue;
                        }
                        seq_min = seq_min.min(ev.seq);
                        seq_max = seq_max.max(ev.seq);
                        match ev.kind {
                            FlightKind::Send => {
                                let dst_pid = RawWord(ev.peer_or_aux);
                                let serial = self.read_actor_causal_serial(n_idx, ev.actor_pid);
                                let edge = ReplayCausalSend {
                                    send_turn: next_turn,
                                    send_node: n_idx,
                                    sender_pid: ev.actor_pid,
                                    dst_node: n_idx,
                                    dst_pid: Some(dst_pid),
                                    description: format!(
                                        "{} -> {}",
                                        format_pid_for_dump(ev.actor_pid),
                                        format_pid_for_dump(dst_pid)
                                    ),
                                    causal_serial: serial,
                                    msg_fp32: ev.reductions,
                                };
                                self.pending_deliveries
                                    .entry((n_idx, dst_pid.0))
                                    .or_default()
                                    .push_back(edge.clone());
                                sends.push(edge);
                            }
                            // Correlation is best-effort: a receive is matched to the oldest
                            // pending send with an equal 32-bit message fingerprint, and each
                            // ring contributes at most 128 events per turn.
                            FlightKind::Recv => {
                                let recv_fp32 = ev.peer_or_aux as u32;
                                let matched_edge = self
                                    .pending_deliveries
                                    .get_mut(&(n_idx, ev.actor_pid.0))
                                    .and_then(|q| {
                                        if recv_fp32 != 0
                                            && let Some(pos) =
                                                q.iter().position(|cand| cand.msg_fp32 == recv_fp32)
                                        {
                                            // Several sends with one sampled digest cannot be told
                                            // apart: consume the oldest but claim no sender.
                                            let ambiguous = q
                                                .iter()
                                                .filter(|cand| cand.msg_fp32 == recv_fp32)
                                                .count()
                                                > 1;
                                            let edge = q.remove(pos);
                                            edge.filter(|_| !ambiguous)
                                        } else if recv_fp32 == 0 {
                                            q.pop_front()
                                        } else {
                                            // If only an un-fingerprinted (`0`) entry exists, match it.
                                            q.iter()
                                                .position(|cand| cand.msg_fp32 == 0)
                                                .and_then(|pos| q.remove(pos))
                                        }
                                    });
                                if let Some(edge) = matched_edge {
                                    self.recv_links.push((
                                        next_turn,
                                        n_idx,
                                        ev.actor_pid,
                                        edge.clone(),
                                    ));
                                    if n_idx == node_idx && ev.actor_pid == actor_pid {
                                        causal_recv_from = Some(edge);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }

            if seq_min == u64::MAX {
                seq_min = 0;
            }
            self.records.push(ReplayTurnRecord {
                turn: next_turn,
                virtual_ms: self.cluster.virtual_ms,
                node_idx,
                node_name: self.cluster.node_names[node_idx].clone(),
                sched_idx,
                actor_pid,
                mfa,
                flight_seq_min: seq_min,
                flight_seq_max: seq_max,
                sends,
                causal_recv_from,
            });
        }

        self.maybe_capture_checkpoint(topo_changed);
        true
    }

    /// Steps forward up to `steps` turns, returning the number of turns actually executed.
    pub fn step_forward(&mut self, steps: usize) -> usize {
        let mut ran = 0usize;
        for _ in 0..steps {
            if !self.step_one_internal(false) {
                break;
            }
            ran += 1;
        }
        self.last_replay_steps = ran;
        ran
    }

    /// Deterministically jumps to exact scheduler `target_turn` (`0..=max`), using periodic
    /// zero-swizzle `[RawWord]` slice checkpoints when stepping backward (`O(checkpoint_interval)`!).
    pub fn goto_turn(&mut self, target_turn: usize) -> Result<usize, String> {
        if target_turn == self.cursor_turn {
            self.last_replay_steps = 0;
            return Ok(self.cursor_turn);
        }
        if target_turn > self.cursor_turn {
            let delta = target_turn - self.cursor_turn;
            let _ = self.step_forward(delta);
            return Ok(self.cursor_turn);
        }

        // Backward seek: pick latest `ClusterSliceCheckpoint` with `cp.turn <= target_turn`!
        let mut restored = false;
        let cand_indices: Vec<usize> = self
            .checkpoints
            .iter()
            .enumerate()
            .filter(|(_, cp)| cp.turn <= target_turn)
            .map(|(i, _)| i)
            .rev()
            .collect();
        for idx in cand_indices {
            if self.try_restore_checkpoint_in_place(idx) {
                restored = true;
                break;
            }
        }
        if !restored {
            // World state / topology changed since `target_turn`: reset to turn 0
            // and replay forward to `target_turn`.
            let (fresh_cluster, root_pid) = Self::build_fresh_cluster(&self.cfg)?;
            self.cluster = fresh_cluster;
            self.root_pid = root_pid;
            self.pick = ReplayPick::default();
            self.stop = None;
            self.cursor_turn = 0;
            self.topology_epoch = 0;
            self.last_world_fingerprints = Self::cluster_world_fingerprints(&self.cluster);
        }

        let needed = target_turn.saturating_sub(self.cursor_turn);
        let mut steps = 0usize;
        for _ in 0..needed {
            if !self.step_one_internal(false) {
                break;
            }
            steps += 1;
        }
        self.last_replay_steps = steps;
        if let Some(rec) = self
            .cursor_turn
            .checked_sub(1)
            .and_then(|i| self.records.get(i))
        {
            self.focus = Some((rec.node_idx, rec.actor_pid));
        }
        Ok(self.cursor_turn)
    }

    /// Seeks to the first turn during which some scheduler ring wrote an event with a
    /// sequence at or beyond `seq`. Ring sequences are per scheduler, so with several
    /// rings this is the first turn whose newest sampled sequence reaches `seq`, not a
    /// proof that the event itself was written then. Errors when no recorded turn within
    /// `max_turns` reaches it.
    pub fn goto_flight_seq(&mut self, target_seq: u64, max_turns: usize) -> Result<usize, String> {
        let find = |records: &[ReplayTurnRecord]| {
            records
                .iter()
                .take(max_turns)
                .find(|r| r.flight_seq_max >= target_seq && r.flight_seq_min > 0)
                .map(|r| r.turn)
        };
        while find(&self.records).is_none() && self.records.len() < max_turns {
            if !self.step_one_internal(false) {
                break;
            }
        }
        let Some(turn) = find(&self.records) else {
            return Err(format!(
                "no replayed turn reaches flight sequence {target_seq} within {max_turns} turns"
            ));
        };
        self.goto_turn(turn)
    }

    /// Reverses `k` turns (`step-back` / DAP `stepBack`), bounded by `O(checkpoint_interval)`.
    pub fn step_back(&mut self, k: usize) -> Result<usize, String> {
        let target = self.cursor_turn.saturating_sub(k.max(1));
        self.goto_turn(target)
    }

    /// Causal reverse step (`step-cause`): jumps backward from a message received by
    /// `target_pid` (or the focused actor) at or before the cursor to the turn of the send it
    /// is linked to. Links are sampled candidates, not proofs: a receive is matched to a send
    /// by a digest of the message's first bytes and by flight-ring events, and a receive that
    /// several recorded sends could explain is left unlinked.
    pub fn step_cause(
        &mut self,
        target_pid: Option<RawWord>,
    ) -> Result<Option<StepCauseJump>, String> {
        let cur = self.cursor_turn;
        // An explicit pid matches on any node; the stored focus matches its node too.
        let focus = match target_pid {
            Some(pid) => Some((None, pid)),
            None => self.focus.map(|(n, p)| (Some(n), p)),
        };
        let found = self
            .recv_links
            .iter()
            .rev()
            .find(|(r_turn, r_node, r_pid, _)| {
                *r_turn <= cur
                    && focus.is_none_or(|(n, p)| *r_pid == p && n.is_none_or(|n| n == *r_node))
            })
            .cloned();

        let Some((recv_turn, recv_node, recv_pid, edge)) = found else {
            return Ok(None);
        };
        let reached = self.goto_turn(edge.send_turn)?;
        if reached != edge.send_turn {
            return Err(format!(
                "replay reached turn {reached} but the sending turn is {}",
                edge.send_turn
            ));
        }
        self.focus = Some((edge.send_node, edge.sender_pid));
        Ok(Some(StepCauseJump {
            recv_turn,
            recv_node,
            recv_node_name: self.cluster.node_names[recv_node].clone(),
            recv_pid,
            send_turn: edge.send_turn,
            send_node: edge.send_node,
            send_node_name: self.cluster.node_names[edge.send_node].clone(),
            sender_pid: edge.sender_pid,
            description: edge.description,
            causal_serial: edge.causal_serial,
            replay_steps_from_checkpoint: self.last_replay_steps,
        }))
    }

    /// Forks an isolated counterfactual replay at the current `cursor_turn`, injects `mutation`,
    /// runs up to `remaining_max_turns`, and reports whether any failure is observed afterwards
    /// (leaving `self`'s paused state untouched!).
    pub fn fork_counterfactual(
        &self,
        mutation: CounterfactualMutation,
        remaining_max_turns: usize,
    ) -> Result<CounterfactualOutcome, String> {
        let mut forked = Self::new(self.cfg.clone())?;
        let branch_turn = self.cursor_turn;
        let reached = forked.goto_turn(branch_turn)?;
        if reached != branch_turn {
            return Err(format!(
                "counterfactual replay reached turn {reached}, not branch turn {branch_turn}"
            ));
        }

        let mut permute_first = false;
        let mutation_description = match &mutation {
            CounterfactualMutation::InjectPartition {
                node_a,
                node_b,
                asymmetric,
            } => {
                if !forked.cluster.fabric.partition(
                    &[node_a.as_str()],
                    &[node_b.as_str()],
                    *asymmetric,
                ) {
                    return Err(format!(
                        "partition({node_a}, {node_b}) blocks no new link: both names must resolve to distinct nodes of this cluster ({}) whose link is not already partitioned",
                        self.cluster.node_names.join(", ")
                    ));
                }
                format!(
                    "partition({node_a} {} {node_b})",
                    if *asymmetric { "->" } else { "<->" }
                )
            }
            CounterfactualMutation::HealNetwork => {
                forked.cluster.fabric.heal_network();
                "heal_network()".to_owned()
            }
            CounterfactualMutation::DropTimers { node_idx, pid } => {
                let mut dropped = 0usize;
                for (idx, sim) in forked.cluster.nodes.iter_mut().enumerate() {
                    if node_idx.is_none_or(|n| n == idx) {
                        dropped += sim.dir.clear_bif_timers(*pid);
                        for shard in &mut sim.shards {
                            dropped += shard.timer_wheel.clear_timers(*pid);
                        }
                    }
                }
                format!("drop_timers(dropped={dropped})")
            }
            CounterfactualMutation::PermuteRunnableTurns => {
                permute_first = true;
                "permute_runnable_turns".to_owned()
            }
            CounterfactualMutation::InjectFsFault { node, path, kind } => {
                if !forked.cluster.apply_fault_entry(&SimFaultEntry {
                    step: branch_turn,
                    kind: "fs_fault".to_owned(),
                    node_a: node.clone(),
                    node_b: path.clone(),
                    param: 0,
                    detail: kind.clone(),
                }) {
                    return Err(format!(
                        "inject_fs_fault({node}, {path:?}, {kind}) changed nothing: unknown node or fault kind"
                    ));
                }
                format!("inject_fs_fault({node}, {path:?}, {kind})")
            }
        };

        let mut executed = 0usize;
        let cap = remaining_max_turns;
        for step_i in 0..cap {
            if !forked.step_one_internal(permute_first && step_i == 0) {
                break;
            }
            executed += 1;
        }

        let failure_reason = forked.evaluate_failure_reason();
        Ok(CounterfactualOutcome {
            branched_at_turn: branch_turn,
            mutation_description,
            failure_observed: failure_reason.is_some(),
            failure_reason,
            turns_executed: executed,
            final_virtual_ms: forked.cluster.virtual_ms,
            trace_digest: forked.cluster.trace_digest,
        })
    }

    /// Whether the scenario's root process has exited and left its record.
    #[must_use]
    pub fn root_completed(&self) -> bool {
        self.cluster.nodes[0].has_completed_record(self.root_pid)
    }

    /// Evaluates whether the replay cluster currently exhibits an uncaught exception, recorded
    /// abnormal incident, or `{error, ...}` return from the root entrypoint.
    #[must_use]
    pub fn evaluate_failure_reason(&self) -> Option<String> {
        if let Some(rec) = self.cluster.nodes[0].completed_record(self.root_pid) {
            if rec.uncaught_exception.is_some() {
                return Some(format!(
                    "uncaught_exception:{}",
                    erlang_text(&rec.exit_reason, &self.cluster.nodes[0].atoms)
                ));
            }
            if let Some(ref ret) = rec.normal_return
                && !matches!(ret, DetachedTerm::Immediate(w) if *w == RawWord::atom(ATOM_OK))
            {
                let mut tmp = dreamvm_core_heap::RegionOwner::with_capacity(16, 2);
                let rw = ret.materialize_into(&mut tmp);
                let is_err = tmp
                    .with_turn_read(rw, |read, bw| {
                        read.tuple_arity(bw).is_some_and(|a| a >= 1)
                            && read.tuple_element_1based(bw, 1).and_then(|e| e.as_atom())
                                == Some(ATOM_ERROR)
                    })
                    .unwrap_or(false);
                if is_err {
                    return Some(format!(
                        "invariant_failed:{}",
                        erlang_text(ret, &self.cluster.nodes[0].atoms)
                    ));
                }
            }
        }
        for (idx, sim) in self.cluster.nodes.iter().enumerate() {
            let incs = sim.dir.incidents.recent();
            if let Some(last) = incs.last() {
                return Some(format!(
                    "incident_on_{}:{}",
                    self.cluster.node_names[idx], last.exit_reason
                ));
            }
        }
        None
    }

    fn read_actor_causal_serial(&self, node_idx: usize, pid: RawWord) -> Option<u64> {
        let sim = self.cluster.nodes.get(node_idx)?;
        for shard in &sim.shards {
            if let Some(slot_idx) = shard.local_index(pid)
                && let Some(Some(actor)) = shard.slots.get(slot_idx as usize)
            {
                return actor
                    .exec
                    .cold_suspended
                    .as_deref()
                    .and_then(|c| c.causal_token.as_deref().map(|t| t.serial));
            }
        }
        None
    }

    fn resolve_actor_mfa(&self, node_idx: usize, pid: RawWord) -> Option<String> {
        let sim = self.cluster.nodes.get(node_idx)?;
        for shard in &sim.shards {
            if let Some(slot_idx) = shard.local_index(pid)
                && let Some(Some(actor)) = shard.slots.get(slot_idx as usize)
                && let ExecutionHome::Beam(ref beam) = actor.exec.home
            {
                let m = sim
                    .code_server
                    .get_by_id(beam.active_mod_id)
                    .unwrap_or(&beam.module);
                if let Some(f) = m.function_containing_pc(actor.hot.pc) {
                    return Some(format!(
                        "{}:{}/{}",
                        sim.atoms.resolve(m.name_atom).unwrap_or_default(),
                        sim.atoms.resolve(f.fun_atom).unwrap_or_default(),
                        f.arity
                    ));
                }
            }
        }
        None
    }

    /// Inspects stacks, `ShadowRing`, `RegionOwner` live heap registers/mailbox, `CausalToken`,
    /// and `StateLineage` at `cursor_turn`.
    pub fn inspect_turn(
        &self,
        focus_override: Option<(usize, RawWord)>,
    ) -> Result<ReplayTurnInspection, String> {
        let (n_idx, pid_opt) = match focus_override.or(self.focus) {
            Some((n, p)) => {
                self.check_node(n)?;
                (n, Some(p))
            }
            None => (
                0,
                self.cluster.nodes[0].dir.all_live_pids().first().copied(),
            ),
        };
        let sim = &self.cluster.nodes[n_idx];
        let mut stitched_stack = Vec::new();
        let mut heap_registers = Vec::new();
        let mut mailbox_preview = Vec::new();
        let mut causal_token = None;
        let mut causal_ingress = None;
        let mut state_lineage = Vec::new();
        let mut focus_mfa = None;

        if let Some(pid) = pid_opt {
            let mut found_live = false;
            for shard in &sim.shards {
                let Some(slot_idx) = shard.local_index(pid) else {
                    continue;
                };
                let Some(Some(actor)) = shard.slots.get(slot_idx as usize) else {
                    continue;
                };
                found_live = true;
                for (i, &w) in actor.hot.x.iter().enumerate() {
                    if !w.is_nil() {
                        let rendered = actor
                            .exec
                            .heap
                            .with_turn_read(w, |read, _| {
                                render_term(read, &sim.atoms, None, w, 16, Some(120))
                                    .ok()
                                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                            })
                            .flatten()
                            .unwrap_or_else(|| format!("{w:?}"));
                        heap_registers.push((format!("X{i}"), rendered));
                    }
                }
                let mut unread = Vec::new();
                actor
                    .exec
                    .mailbox
                    .push_live_roots(actor.hot.msg_head, &mut unread);
                for mw in unread.into_iter().take(8) {
                    if let Some(s) = actor
                        .exec
                        .heap
                        .with_turn_read(mw, |read, _| {
                            render_term(read, &sim.atoms, None, mw, 16, Some(120))
                                .ok()
                                .map(|b| String::from_utf8_lossy(&b).into_owned())
                        })
                        .flatten()
                    {
                        mailbox_preview.push(s);
                    }
                }
                if let ExecutionHome::Beam(ref beam) = actor.exec.home {
                    let cur_mod = sim
                        .code_server
                        .get_by_id(beam.active_mod_id)
                        .unwrap_or(&beam.module);
                    if let Some(f) = cur_mod.function_containing_pc(actor.hot.pc) {
                        let mfa_s = format!(
                            "{}:{}/{}",
                            sim.atoms.resolve(cur_mod.name_atom).unwrap_or_default(),
                            sim.atoms.resolve(f.fun_atom).unwrap_or_default(),
                            f.arity
                        );
                        focus_mfa = Some(mfa_s.clone());
                        stitched_stack.push(mfa_s);
                    }
                    if let Some(ring) = actor
                        .exec
                        .cold_suspended
                        .as_deref()
                        .and_then(|c| c.shadow_ring.as_deref())
                    {
                        let (head, dropped, tail) = ring.ordered_frames();
                        for sf in tail.into_iter().rev() {
                            stitched_stack.push(format!(
                                "[elided] {}:{}/{} x{}",
                                sim.atoms.resolve(sf.module_atom).unwrap_or_default(),
                                sim.atoms.resolve(sf.fun_atom).unwrap_or_default(),
                                sf.arity,
                                sf.repeat
                            ));
                        }
                        if dropped > 0 {
                            stitched_stack.push(format!("[{dropped} elided frames dropped]"));
                        }
                        for sf in head.into_iter().rev() {
                            stitched_stack.push(format!(
                                "[elided] {}:{}/{} x{}",
                                sim.atoms.resolve(sf.module_atom).unwrap_or_default(),
                                sim.atoms.resolve(sf.fun_atom).unwrap_or_default(),
                                sf.arity,
                                sf.repeat
                            ));
                        }
                    }
                    for cf in beam.call_frames.iter().rev().take(16) {
                        if cf.ret_dst == dreamvm_core_code::CALL_FRAME_BEAM_MARKER {
                            let cpc = cf.ret_pc.saturating_sub(1);
                            if let Some(cm) = sim.code_server.get_by_id(cf.caller_mod_id)
                                && let Some(fd) = cm.function_containing_pc(cpc)
                            {
                                stitched_stack.push(format!(
                                    "{}:{}/{}",
                                    sim.atoms.resolve(cm.name_atom).unwrap_or_default(),
                                    sim.atoms.resolve(fd.fun_atom).unwrap_or_default(),
                                    fd.arity
                                ));
                            }
                        }
                    }
                }
                if let Some(cold) = actor.exec.cold_suspended.as_deref() {
                    causal_token = cold.causal_token.as_deref().copied();
                    if let Some(ct) = causal_token {
                        causal_ingress = sim
                            .dir
                            .causal_contexts
                            .get(ct.context_id)
                            .map(|r| r.ingress_label)
                            .or_else(|| sim.atoms.resolve(ct.ingress_tag));
                    }
                    if let Some(lin) = cold.state_lineage.as_deref() {
                        state_lineage = lin.ordered_entries();
                    }
                }
                break;
            }
            // If `pid` already crashed at or before `cursor_turn`, pull its frozen `IncidentRecord`!
            if !found_live
                && let Some(inc) = sim
                    .dir
                    .incidents
                    .recent()
                    .into_iter()
                    .rev()
                    .find(|i| i.crashed_pid == pid)
            {
                stitched_stack = inc.stitched_stack;
                mailbox_preview = inc.mailbox_heads;
                causal_token = inc.causal_token;
                causal_ingress = inc.causal_ingress;
                state_lineage = inc.state_lineage;
                focus_mfa = stitched_stack.first().cloned();
            }
        }

        let cp_words: usize = self
            .checkpoints
            .iter()
            .map(ClusterSliceCheckpoint::total_raw_words)
            .sum();

        Ok(ReplayTurnInspection {
            turn: self.cursor_turn,
            total_recorded_turns: self.records.len(),
            virtual_ms: self.cluster.virtual_ms,
            trace_digest: self.cluster.trace_digest,
            focus_node_idx: n_idx,
            focus_node_name: self.cluster.node_names[n_idx].clone(),
            focus_pid: pid_opt,
            focus_mfa,
            stitched_stack,
            heap_registers,
            mailbox_preview,
            causal_token,
            causal_ingress,
            state_lineage,
            checkpoints_retained: self.checkpoints.len(),
            checkpoint_raw_words: cp_words,
            last_replay_steps: self.last_replay_steps,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_crashdump::sim_reproducer::SIM_REPRODUCER_SCHEMA_VERSION;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    const PROBE_ERL: &str = r#"-module(w1_replay_probe).
-export([run/0, sim_peer_entry/0, spin/1]).

run() ->
    spawn(?MODULE, spin, [300]),
    spawn(?MODULE, spin, [300]),
    spin(300).

sim_peer_entry() -> spin(300).

spin(0) -> ok;
spin(N) -> spin(N - 1).
"#;

    /// The probe module's `.beam`, compiled once per process and shared by every config.
    fn probe_beam() -> &'static [u8] {
        static BEAM: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        BEAM.get_or_init(|| {
            let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("discover OTP");
            let dir = tempfile::tempdir().expect("temp dir");
            let erl = dir.path().join("w1_replay_probe.erl");
            std::fs::write(&erl, PROBE_ERL).expect("write erl");
            let mut erlc = Command::new(otp.executable("erlc").expect("erlc"));
            erlc.env("ERL_CRASH_DUMP", "/dev/null")
                .arg("+deterministic")
                .arg("-o")
                .arg(dir.path())
                .arg(&erl)
                .stdin(Stdio::null());
            let out = dreamvm_test_toolchain::output_bounded(&mut erlc, Duration::from_secs(120));
            assert!(
                out.status.success(),
                "erlc failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            std::fs::read(dir.path().join("w1_replay_probe.beam")).expect("beam")
        })
    }

    fn probe_config(burst_turns: usize, reduction_budget: u32) -> ReplayScenarioConfig {
        let artifact = SimCounterexampleArtifact {
            schema_version: SIM_REPRODUCER_SCHEMA_VERSION,
            scenario: "w1_replay_probe:run".to_owned(),
            master_seed: 0x51_4D,
            nodes: vec!["node_x@sim".into(), "node_y@sim".into()],
            schedulers_per_node: 1,
            reduction_budget,
            max_turns: 100_000,
            burst_turns,
            faults: Vec::new(),
            original_fault_count: 0,
            trace_digest: 0,
            virtual_ms: 0,
            schedule_switches: 0,
            causal_steps: Vec::new(),
            failure_reason: String::new(),
        };
        ReplayScenarioConfig::new(artifact, vec![probe_beam().to_vec()])
    }

    /// Replaying an artifact's recorded burst size and reduction budget walks the very
    /// schedule the bulk driver ran, so both end on the same digest.
    #[test]
    fn replay_keeps_the_recorded_burst_and_budget() {
        let mut digests = Vec::new();
        for (burst_turns, budget) in [(1, 20), (4, 20), (3, 37)] {
            let cfg = probe_config(burst_turns, budget);
            let (mut bulk, _) = SimReplayEngine::build_fresh_cluster(&cfg).expect("bulk cluster");
            let summary = bulk.run_until_quiescent(budget, 100_000);

            let mut engine = SimReplayEngine::new(cfg).expect("replay engine");
            engine.step_forward(100_000);
            assert_eq!(engine.stop_reason(), Some(ReplayStop::Quiescent));
            assert_eq!(engine.cursor_turn(), summary.turns, "burst {burst_turns}");
            assert_eq!(
                (
                    engine.cluster.trace_digest,
                    engine.cluster.schedule_switches
                ),
                (summary.trace_digest, summary.schedule_switches),
                "burst {burst_turns}, budget {budget}"
            );
            digests.push(summary.trace_digest);
        }
        assert!(
            digests[0] != digests[1] && digests[1] != digests[2],
            "the probe must be sensitive to burst size and budget: {digests:?}"
        );
    }

    #[test]
    fn replay_needs_a_loadable_entry() {
        let mut cfg = probe_config(1, 100);
        cfg.artifact.scenario = "ghost_module:run".to_owned();
        let err = SimReplayEngine::new(cfg.clone()).err().expect("no module");
        assert!(err.contains("`ghost_module` is not loaded"), "{err}");

        cfg.artifact.scenario = "just_a_label".to_owned();
        let err = SimReplayEngine::new(cfg.clone()).err().expect("no entry");
        assert!(err.contains("names no entry"), "{err}");

        cfg.artifact.scenario = "w1_replay_probe:ghost_fun".to_owned();
        let err = SimReplayEngine::new(cfg.clone()).err().expect("no export");
        assert!(err.contains("does not export `ghost_fun/0`"), "{err}");
        cfg.artifact.scenario = "w1_replay_probe:spin".to_owned();
        let err = SimReplayEngine::new(cfg.clone())
            .err()
            .expect("wrong arity");
        assert!(err.contains("does not export `spin/0`"), "{err}");

        cfg.override_entry = Some(("w1_replay_probe".to_owned(), "run".to_owned()));
        let engine = SimReplayEngine::new(cfg).expect("an override names the entry");
        assert!(!engine.root_completed());
        assert_eq!(
            engine.inspect_turn(None).unwrap().focus_pid,
            Some(engine.root_pid())
        );
    }

    #[test]
    fn counterfactuals_that_change_nothing_are_errors() {
        let engine = SimReplayEngine::new(probe_config(1, 100)).expect("replay engine");
        let partition = |a: &str, b: &str| {
            engine.fork_counterfactual(
                CounterfactualMutation::InjectPartition {
                    node_a: a.to_owned(),
                    node_b: b.to_owned(),
                    asymmetric: false,
                },
                0,
            )
        };
        assert!(partition("node_x@sim", "ghost@sim").is_err());
        assert!(partition("node_x@sim", "node_x@sim").is_err());
        assert_eq!(
            partition("node_x@sim", "node_y@sim")
                .expect("two real nodes")
                .mutation_description,
            "partition(node_x@sim <-> node_y@sim)"
        );
        let fs_fault = |node: &str, kind: &str| {
            engine.fork_counterfactual(
                CounterfactualMutation::InjectFsFault {
                    node: node.to_owned(),
                    path: "/data".to_owned(),
                    kind: kind.to_owned(),
                },
                0,
            )
        };
        assert!(fs_fault("ghost@sim", "enospc").is_err());
        assert!(fs_fault("node_x@sim", "melted").is_err());
        assert!(fs_fault("node_x@sim", "enospc").is_ok());
    }

    /// What a restore rewinds, per live actor in slot order.
    fn actor_positions(engine: &SimReplayEngine) -> Vec<(u32, u64)> {
        engine
            .cluster
            .nodes
            .iter()
            .flat_map(|sim| sim.shards.iter())
            .flat_map(|shard| shard.slots.iter().flatten())
            .map(|actor| (actor.hot.pc, actor.hot.total_reds))
            .collect()
    }

    /// A checkpoint that one actor rejects leaves every actor, including those ahead of
    /// it in restore order, exactly where it was, so the next candidate checkpoint or
    /// the rebuild starts from untouched state.
    #[test]
    fn a_rejected_checkpoint_publishes_nothing() {
        let mut cfg = probe_config(1, 20);
        cfg.checkpoint_interval = 1;
        let mut engine = SimReplayEngine::new(cfg).expect("replay engine");
        engine.step_forward(8);
        let digest_at_8 = engine.cluster.trace_digest;
        let positions_at_8 = actor_positions(&engine);
        // Far enough on that every actor ahead of the rejecting one has run again.
        engine.step_forward(8);
        assert_eq!(engine.cursor_turn(), 16);

        let idx = engine
            .checkpoints
            .iter()
            .position(|cp| cp.turn == 8)
            .expect("a checkpoint at turn 8");
        // The last actor in restore order rejects its slice; the others accept theirs.
        let slices = &mut engine.checkpoints[idx];
        let rejecting = slices
            .nodes
            .iter_mut()
            .flat_map(|node| node.shards.iter_mut())
            .flat_map(|shard| shard.actors.iter_mut())
            .last()
            .expect("an actor in the checkpoint");
        rejecting.1.active_mod_id = u32::MAX;

        let positions = actor_positions(&engine);
        // An actor ahead of the rejecting one has moved on since the checkpoint, so a
        // partial restore would visibly rewind it.
        let ahead = positions.len() - 1;
        assert_ne!(
            positions[..ahead],
            positions_at_8[..ahead],
            "an accepted actor must differ from its checkpoint for the test to see a partial restore"
        );
        let before = (
            engine.cursor_turn(),
            engine.cluster.trace_digest,
            engine.cluster.epoch,
            engine.cluster.virtual_ms,
            engine.pick.burst_left,
        );
        assert!(!engine.try_restore_checkpoint_in_place(idx));
        assert_eq!(
            before,
            (
                engine.cursor_turn(),
                engine.cluster.trace_digest,
                engine.cluster.epoch,
                engine.cluster.virtual_ms,
                engine.pick.burst_left,
            )
        );
        assert_eq!(
            positions,
            actor_positions(&engine),
            "an accepted actor was rewound"
        );

        // The seek, still facing the rejected slice, falls back to the previous
        // checkpoint, replays the remaining turn and lands on the same state.
        assert_eq!(engine.goto_turn(8).unwrap(), 8);
        assert_eq!(
            engine.last_replay_steps, 1,
            "one turn past the turn-7 checkpoint"
        );
        assert_eq!(engine.cluster.trace_digest, digest_at_8);
        assert_eq!(positions_at_8, actor_positions(&engine));
        engine.step_forward(8);
        assert_eq!(engine.cursor_turn(), 16);
        assert_eq!(positions, actor_positions(&engine));

        // The same checkpoint restores once every actor accepts it, and moves the actors
        // the rejected attempt left alone: the comparison above is not vacuous.
        let slices = &mut engine.checkpoints[idx];
        let accepted = slices
            .nodes
            .iter_mut()
            .flat_map(|node| node.shards.iter_mut())
            .flat_map(|shard| shard.actors.iter_mut())
            .last()
            .expect("an actor in the checkpoint");
        accepted.1.active_mod_id = engine.cluster.nodes[0]
            .code_server
            .active_id_of(engine.cluster.nodes[0].atoms.intern("w1_replay_probe"))
            .expect("the probe module");
        assert!(engine.try_restore_checkpoint_in_place(idx));
        assert_ne!(positions, actor_positions(&engine));
        assert_eq!(engine.cluster.trace_digest, digest_at_8);
    }

    /// A queue entry naming no process runs no turn. The replay moves on to the shards
    /// that still have work, as the bulk driver does, instead of reporting quiescence.
    #[test]
    fn a_dispatch_that_runs_nothing_does_not_end_the_replay() {
        let mut engine = SimReplayEngine::new(probe_config(1, 20)).expect("replay engine");
        for _ in 0..64 {
            engine.cluster.nodes[1].shards[0]
                .run_queue
                .push_front(9_999);
        }
        assert_eq!(engine.step_forward(12), 12, "{:?}", engine.stop_reason());
        assert_eq!(engine.stop_reason(), None);
    }

    /// A permutation requested in the middle of a burst changes that burst's choice
    /// instead of waiting for the next burst.
    #[test]
    fn a_counterfactual_permutation_applies_mid_burst() {
        let mut plain = SimReplayEngine::new(probe_config(4, 20)).expect("replay engine");
        let mut permuted = SimReplayEngine::new(probe_config(4, 20)).expect("replay engine");
        assert_eq!(plain.step_forward(1), 1);
        assert_eq!(permuted.step_forward(1), 1);
        assert_eq!(plain.pick.burst_left, 3);
        assert!(plain.step_one_internal(false));
        assert!(permuted.step_one_internal(true));
        assert_eq!(
            plain.pick.burst_left, 2,
            "the plain step continues the burst"
        );
        assert_eq!(
            permuted.pick.burst_left, 3,
            "the permuted step starts a new burst"
        );
        assert_ne!(plain.focus, permuted.focus);
    }
}
