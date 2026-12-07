//! Multi-Node Deterministic Simulation Engine (`MultiNodeSimCluster`, `SimNetFabric`,
//! Hierarchical PRNG, `dreamvm_sim` BEAM control BIFs, and `ddmin` + preemption-coalescing
//! counterexample shrinker emitting `.sim.cbor`).

use core::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, Weak};

use dreamvm_core_actor::kernel::SpawnSeqTrace;
use dreamvm_core_actor::{
    CoreMonitorNodesOpts, CoreNodeTypeOpt, CoreSubsystemHooks, DetachedSeqTraceToken, DetachedTerm,
    MaxHeapRequest, MonitorOptAtoms, NewProcess, PendingSpawn, ProcessPriority, RemoteLink,
    SignalEnvelope, SpawnHeapRequest, SpawnMemOpts, SpawnReplyMode, SpawnTarget, TurnOutcome,
    parse_monitor_opts,
};
use dreamvm_core_code::CodeServer;
use dreamvm_core_heap::binary::read_binary;
use dreamvm_core_heap::etf_wire::{
    EXT_KIND_PID, EtfDecodeOpts, EtfEncodeOpts, VmIdentity, decode_etf_v131_to_heap,
    encode_etf_v131,
};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, AtomTable, HDR_EXTERNAL_ID,
    HDR_SUBTAG_MASK, HeaderWord, NodeSlot, RawWord, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK,
    TAG_TUPLE,
};
use erly_crashdump::sim_reproducer::{
    SIM_REPRODUCER_SCHEMA_VERSION, SimCounterexampleArtifact, SimFaultEntry,
};

use crate::beam_ops::{alloc_cons_gc, alloc_tuple_gc, raise_bif_error_with_frame};
use crate::cluster::{CodeServerView, KernelTurnCtx, SchedulerShard, SimCluster};
use crate::interp::InterpTurnEnv;

type BifResult = Result<RawWord, Result<usize, TurnOutcome>>;

/// Maximum isolated nodes in a single-OS-thread [`MultiNodeSimCluster`].
pub const MAX_SIM_NODES: usize = 16;

/// Sub-stream tags for [`SimHierarchyRng`], isolating scheduler choices from network
/// delivery, VFS faults, and actor-internal PRNG draws so shrinking one stream does
/// not scramble unrelated decisions.
#[repr(u64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimStreamTag {
    SchedChoice = 1,
    NetDelivery = 2,
    VfsFault = 3,
    ActorRng = 4,
}

/// Hierarchical pure PRNG deriving independent deterministic streams from
/// `(master_seed, epoch_id, stream_tag, sub_idx)`.
#[derive(Clone, Copy, Debug)]
pub struct SimHierarchyRng {
    pub master_seed: u64,
}

impl SimHierarchyRng {
    #[inline]
    #[must_use]
    pub const fn new(master_seed: u64) -> Self {
        Self { master_seed }
    }

    /// Pure SplitMix64 mixing of `(master_seed, epoch_id, tag, sub_idx)`.
    #[inline]
    #[must_use]
    pub const fn draw(&self, epoch_id: u64, tag: SimStreamTag, sub_idx: u64) -> u64 {
        let mut z = self
            .master_seed
            .wrapping_add(epoch_id.wrapping_mul(0x9E37_79B9_7F4A_7C15))
            .wrapping_add((tag as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9))
            .wrapping_add(sub_idx.wrapping_mul(0x94D0_49BB_1331_11EB));
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// Simulated filesystem fault kinds injectable per `(node, path_prefix)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsFaultKind {
    Enospc,
    Eio,
    Eacces,
    CorruptRead,
    ShortWrite,
}

impl FsFaultKind {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "enospc" => Some(Self::Enospc),
            "eio" => Some(Self::Eio),
            "eacces" => Some(Self::Eacces),
            "corrupt_read" => Some(Self::CorruptRead),
            "short_write" => Some(Self::ShortWrite),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_atom_str(self) -> &'static str {
        match self {
            Self::Enospc => "enospc",
            Self::Eio => "eio",
            Self::Eacces => "eacces",
            Self::CorruptRead => "corrupt_read",
            Self::ShortWrite => "short_write",
        }
    }
}

/// Directed link fault & latency policy from `from_node` to `to_node`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkPolicy {
    /// Drops all outbound frames (`true` under symmetric or asymmetric partition).
    pub blocked: bool,
    /// Deterministic packet drop rate in basis points (`0..=10_000`).
    pub drop_bps: u16,
    /// Base one-way propagation delay in virtual milliseconds.
    pub base_delay_ms: u64,
    /// Bounded random jitter (`0..=jitter_ms`), clamped to preserve per-pair causal FIFO.
    pub jitter_ms: u64,
}

#[derive(Clone, Debug)]
enum WirePayload {
    SendPid {
        target_id_serial: u64,
        etf_bytes: Vec<u8>,
        sender_etf: Vec<u8>,
        seq_token: Option<DetachedSeqTraceToken>,
        causal_token: Option<Box<dreamvm_core_actor::CausalToken>>,
    },
    SendReg {
        reg_name: String,
        etf_bytes: Vec<u8>,
        sender_etf: Vec<u8>,
        seq_token: Option<DetachedSeqTraceToken>,
        causal_token: Option<Box<dreamvm_core_actor::CausalToken>>,
    },
    ExitPid {
        target_id_serial: u64,
        caller_id_serial: Option<u64>,
        sender_etf: Vec<u8>,
        reason_etf: Vec<u8>,
        direct_kill: bool,
    },
}

#[derive(Clone, Debug)]
struct InFlightFrame {
    deliver_at_ms: u64,
    seq: u64,
    from_node: usize,
    to_node: usize,
    payload: WirePayload,
}

#[derive(Clone, Debug)]
struct RemoteProcMonitor {
    watcher_node: usize,
    watcher_pid: RawWord,
    mon_ref_id: u64,
    target_node: usize,
    target_etf: Vec<u8>,
    target_pid: Option<RawWord>,
    tag_etf: Option<Vec<u8>>,
}

#[derive(Clone, Debug)]
struct RemoteProcLink {
    node_a: usize,
    pid_a: RawWord,
    pid_a_etf: Vec<u8>,
    node_b: usize,
    pid_b: RawWord,
    pid_b_etf: Vec<u8>,
}

struct NodeEndpoint {
    name: String,
    creation: u32,
    atoms: Arc<AtomTable>,
    code_view: CodeServerView,
    dir: Arc<dreamvm_core_actor::PidSlotDirectory>,
    watch_pid: Arc<dyn Fn(RawWord) + Send + Sync>,
}

struct FabricState {
    rng: SimHierarchyRng,
    virtual_ms: u64,
    pending_advance_ms: u64,
    next_seq: u64,
    endpoints: Vec<NodeEndpoint>,
    /// The connected pairs and the `connection_id` of each connection.
    connected: BTreeMap<(usize, usize), u64>,
    last_connection_id: u64,
    links: BTreeMap<(usize, usize), LinkPolicy>,
    /// Per-sender directed-pair `(from_node, to_node, sender_pid_raw)` last scheduled arrival (`ms`),
    /// guaranteeing strict causal FIFO across PID sends, registered-name sends, and remote `exit/2`
    /// signals unless the link is reset.
    flow_last_arrival_ms: BTreeMap<(usize, usize, u64), u64>,
    in_flight: Vec<InFlightFrame>,
    /// `(watcher_node, watched_node) -> Vec<watcher_pid>` for `erlang:monitor_node/2` & `net_kernel:monitor_nodes/1`.
    node_watchers: BTreeMap<(usize, usize), Vec<RawWord>>,
    monitor_all_nodes: BTreeMap<usize, Vec<(RawWord, CoreMonitorNodesOpts)>>,
    proc_monitors: Vec<RemoteProcMonitor>,
    proc_links: Vec<RemoteProcLink>,
    /// `(node, pid)` of each process whose exit record the fabric asked for on behalf of
    /// a monitor or link and that no host was already observing: remote-spawned children
    /// (the fabric created them) and the targets of ordinary remote monitors and links
    /// whose watch the fabric installed first. They are retired once no relationship
    /// refers to the process, so a host's own watch is never dropped.
    owned_exit_watches: BTreeSet<(usize, u64)>,
    /// Exit watches requested since the last [`MultiNodeSimCluster::claim_new_exit_watches`]
    /// ownership check; transient, never snapshotted.
    watch_requests: Vec<(usize, u64)>,
    fs_faults: BTreeMap<(usize, String), FsFaultKind>,
    delivered_frames: u64,
    dropped_frames: u64,
    delivered_log: Vec<(u64, usize, RawWord, u32)>,
}

#[derive(Clone)]
pub(crate) struct FabricSnapshot {
    rng: SimHierarchyRng,
    virtual_ms: u64,
    pending_advance_ms: u64,
    next_seq: u64,
    /// The connected pairs and the `connection_id` of each connection.
    connected: BTreeMap<(usize, usize), u64>,
    last_connection_id: u64,
    links: BTreeMap<(usize, usize), LinkPolicy>,
    flow_last_arrival_ms: BTreeMap<(usize, usize, u64), u64>,
    in_flight: Vec<InFlightFrame>,
    node_watchers: BTreeMap<(usize, usize), Vec<RawWord>>,
    monitor_all_nodes: BTreeMap<usize, Vec<(RawWord, CoreMonitorNodesOpts)>>,
    proc_monitors: Vec<RemoteProcMonitor>,
    proc_links: Vec<RemoteProcLink>,
    owned_exit_watches: BTreeSet<(usize, u64)>,
    fs_faults: BTreeMap<(usize, String), FsFaultKind>,
    delivered_frames: u64,
    dropped_frames: u64,
    delivered_log: Vec<(u64, usize, RawWord, u32)>,
}

impl FabricState {
    /// Asks `node` to keep the exit record of `pid` for the monitor or link being set up.
    /// Whether the fabric or a host held the watch first is settled after the turn.
    fn watch_exit(&mut self, node: usize, pid: RawWord) {
        (self.endpoints[node].watch_pid)(pid);
        self.watch_requests.push((node, pid.0));
    }

    fn node_idx_by_name(&self, name: &str) -> Option<usize> {
        self.endpoints.iter().position(|e| e.name == name)
    }

    fn is_connected(&self, a: usize, b: usize) -> bool {
        if a == b {
            return false;
        }
        let key = if a < b { (a, b) } else { (b, a) };
        self.connected.contains_key(&key)
    }

    fn policy(&self, from: usize, to: usize) -> LinkPolicy {
        self.links.get(&(from, to)).copied().unwrap_or_default()
    }

    fn try_auto_connect(&mut self, from: usize, to: usize) -> bool {
        if from == to || from >= self.endpoints.len() || to >= self.endpoints.len() {
            return false;
        }
        if self.is_connected(from, to) {
            return true;
        }
        if self.policy(from, to).blocked || self.policy(to, from).blocked {
            return false;
        }
        let key = if from < to { (from, to) } else { (to, from) };
        self.last_connection_id += 1;
        self.connected.insert(key, self.last_connection_id);
        let event = ("nodeup", self.last_connection_id, None);
        self.notify_node_monitors(from, to, event);
        self.notify_node_monitors(to, from, event);
        true
    }

    /// Tells the `net_kernel:monitor_nodes/1,2` subscribers of `observer_idx` that
    /// `peer_idx` came up or went down. Every simulated node is visible.
    fn notify_node_monitors(
        &self,
        observer_idx: usize,
        peer_idx: usize,
        (event, connection_id, down_reason): (&str, u64, Option<&str>),
    ) {
        let obs = &self.endpoints[observer_idx];
        let atom = |name: &str| RawWord::atom(obs.atoms.intern(name));
        let peer = atom(&self.endpoints[peer_idx].name);
        let subscriptions = self.monitor_all_nodes.get(&observer_idx);
        for &(pid, opts) in subscriptions.into_iter().flatten() {
            if !opts.node_type.admits(true) {
                continue;
            }
            let payload = if opts.is_bare() {
                build_detached_tuple(&[atom(event), peer])
            } else {
                let mut info = Vec::with_capacity(3);
                if opts.conn_id {
                    let id = RawWord::small(connection_id as i64);
                    info.push((atom("connection_id"), id));
                }
                if opts.reason
                    && let Some(reason) = down_reason
                {
                    info.push((atom("nodedown_reason"), atom(reason)));
                }
                if opts.node_type != CoreNodeTypeOpt::None {
                    info.push((atom("node_type"), atom("visible")));
                }
                let mut owner = RegionOwner::with_capacity(64, 2);
                let info = node_info_on_owner(&mut owner, &info, opts.info_map);
                let message = alloc_tuple_on_owner(&mut owner, &[atom(event), peer, info]);
                DetachedTerm::from_owner(&mut owner, message)
            };
            let _ = obs.dir.send_signal(
                pid,
                SignalEnvelope::Message {
                    from: peer,
                    payload,
                },
            );
        }
    }

    /// Drops the connection between `a` and `b`, whose node monitors hear `reason`.
    fn reset_connection(&mut self, a: usize, b: usize, reason: &str) -> bool {
        if a == b || a >= self.endpoints.len() || b >= self.endpoints.len() {
            return false;
        }
        let key = if a < b { (a, b) } else { (b, a) };
        let connection_id = self.connected.remove(&key);

        // Drop all in-flight frames across `(a, b)` and `(b, a)` and clear causal flow watermarks!
        let before = self.in_flight.len();
        self.in_flight.retain(|f| {
            !((f.from_node == a && f.to_node == b) || (f.from_node == b && f.to_node == a))
        });
        self.dropped_frames += (before - self.in_flight.len()) as u64;
        self.flow_last_arrival_ms
            .retain(|&(fn_i, tn_i, _), _| !((fn_i == a && tn_i == b) || (fn_i == b && tn_i == a)));

        if let Some(connection_id) = connection_id {
            let event = ("nodedown", connection_id, Some(reason));
            self.notify_nodedown_side(a, b, event);
            self.notify_nodedown_side(b, a, event);
            self.notify_pair_link_exits(a, b);
        }
        connection_id.is_some()
    }

    fn notify_nodedown_side(
        &mut self,
        observer_idx: usize,
        peer_idx: usize,
        event: (&str, u64, Option<&str>),
    ) {
        let peer_name = self.endpoints[peer_idx].name.clone();
        let obs_atoms = Arc::clone(&self.endpoints[observer_idx].atoms);
        let obs_cs = self.endpoints[observer_idx].code_view.current();
        let obs_dir = Arc::clone(&self.endpoints[observer_idx].dir);

        let nodedown_a = obs_atoms.intern("nodedown");
        let peer_a = obs_atoms.intern(&peer_name);
        let noconn_a = obs_atoms.intern("noconnection");
        let nodedown_msg =
            build_detached_tuple(&[RawWord::atom(nodedown_a), RawWord::atom(peer_a)]);

        // 1. One-shot `erlang:monitor_node/2` watchers:
        if let Some(list) = self.node_watchers.remove(&(observer_idx, peer_idx)) {
            for pid in list {
                let _ = obs_dir.send_signal(
                    pid,
                    SignalEnvelope::Message {
                        from: RawWord::atom(peer_a),
                        payload: nodedown_msg.clone(),
                    },
                );
            }
        }

        // 2. Persistent `net_kernel:monitor_nodes/1,2` subscribers:
        self.notify_node_monitors(observer_idx, peer_idx, event);

        // 3. Active remote process monitors (`{'DOWN', Ref, process, Target, noconnection}`):
        let mut remaining_mons = Vec::with_capacity(self.proc_monitors.len());
        for mon in self.proc_monitors.drain(..) {
            if mon.watcher_node == observer_idx && mon.target_node == peer_idx {
                deliver_remote_down(
                    &obs_atoms,
                    &obs_cs,
                    &obs_dir,
                    &mon,
                    DetachedTerm::immediate(RawWord::atom(noconn_a)),
                );
            } else {
                remaining_mons.push(mon);
            }
        }
        self.proc_monitors = remaining_mons;
    }

    /// Submits the paired links' `noconnection` exit (`SignalEnvelope::RemoteExit`)
    /// to BOTH endpoints before releasing each shared record, so the second
    /// disconnect observer still learns its side of every link.
    fn notify_pair_link_exits(&mut self, a: usize, b: usize) {
        let mut remaining_links = Vec::with_capacity(self.proc_links.len());
        for lnk in self.proc_links.drain(..) {
            let matches_pair =
                (lnk.node_a == a && lnk.node_b == b) || (lnk.node_a == b && lnk.node_b == a);
            if !matches_pair {
                remaining_links.push(lnk);
                continue;
            }
            for (observer_idx, peer_idx, pid, peer_pid, peer_etf) in [
                (lnk.node_a, lnk.node_b, lnk.pid_a, lnk.pid_b, &lnk.pid_b_etf),
                (lnk.node_b, lnk.node_a, lnk.pid_b, lnk.pid_a, &lnk.pid_a_etf),
            ] {
                let obs_atoms = Arc::clone(&self.endpoints[observer_idx].atoms);
                let obs_cs = self.endpoints[observer_idx].code_view.current();
                let obs_dir = Arc::clone(&self.endpoints[observer_idx].dir);
                let peer_name = self.endpoints[peer_idx].name.clone();
                let peer_creation = self.endpoints[peer_idx].creation;
                let noconn_a = obs_atoms.intern("noconnection");
                if let Some((num, ser)) = peer_pid.local_pid_numbers()
                    && let Some(sender_det) = decode_etf_on_endpoint(&obs_atoms, &obs_cs, peer_etf)
                {
                    let peer_slot = obs_cs.nodes.intern(&peer_name, peer_creation);
                    let packed = (u64::from(ser) << 32) | u64::from(num);
                    let _ = obs_dir.send_signal(
                        pid,
                        SignalEnvelope::RemoteExit {
                            link: RemoteLink {
                                slot: peer_slot,
                                id_serial: packed,
                            },
                            sender: sender_det,
                            reason: DetachedTerm::immediate(RawWord::atom(noconn_a)),
                            linked: true,
                        },
                    );
                }
            }
        }
        self.proc_links = remaining_links;
    }

    fn enqueue_wire_frame(
        &mut self,
        from_node: usize,
        to_node: usize,
        caller_pid: RawWord,
        noconnect: bool,
        payload: WirePayload,
    ) -> &'static str {
        if !self.is_connected(from_node, to_node) {
            if noconnect {
                return "noconnect";
            }
            if !self.try_auto_connect(from_node, to_node) {
                self.dropped_frames += 1;
                return "ok";
            }
        }
        let pol = self.policy(from_node, to_node);
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);

        if pol.blocked {
            self.dropped_frames += 1;
            return "ok";
        }
        if pol.drop_bps > 0 {
            let roll = self.rng.draw(seq, SimStreamTag::NetDelivery, 0) % 10_000;
            if roll < u64::from(pol.drop_bps) {
                self.dropped_frames += 1;
                return "ok";
            }
        }

        let jitter = if pol.jitter_ms > 0 {
            self.rng.draw(seq, SimStreamTag::NetDelivery, 1) % (pol.jitter_ms + 1)
        } else {
            0
        };
        let raw_arrival = self
            .virtual_ms
            .saturating_add(pol.base_delay_ms)
            .saturating_add(jitter);

        // Enforce strict per-sender directed-pair `(from_node, to_node, sender_pid)` causal FIFO
        // across PID sends, registered-name sends, and remote `exit/2` signals (resolving
        // registered names at delivery as OTP does).
        let flow_key = (from_node, to_node, caller_pid.0);
        let prev_max = self
            .flow_last_arrival_ms
            .get(&flow_key)
            .copied()
            .unwrap_or(0);
        let deliver_at_ms = raw_arrival.max(prev_max);
        self.flow_last_arrival_ms.insert(flow_key, deliver_at_ms);

        self.in_flight.push(InFlightFrame {
            deliver_at_ms,
            seq,
            from_node,
            to_node,
            payload,
        });
        "ok"
    }
}

/// Shared network & VFS simulation fabric connecting all nodes in [`MultiNodeSimCluster`].
#[derive(Clone)]
pub struct SimNetFabric {
    inner: Arc<Mutex<FabricState>>,
}

fn normalize_sim_control_node_name(name: &str) -> std::borrow::Cow<'_, str> {
    if name.contains('@') {
        std::borrow::Cow::Borrowed(name)
    } else {
        std::borrow::Cow::Owned(format!("{name}@sim"))
    }
}

impl SimNetFabric {
    fn new(rng: SimHierarchyRng) -> Self {
        Self {
            inner: Arc::new(Mutex::new(FabricState {
                rng,
                virtual_ms: 0,
                pending_advance_ms: 0,
                next_seq: 1,
                endpoints: Vec::new(),
                connected: BTreeMap::new(),
                last_connection_id: 0,
                links: BTreeMap::new(),
                flow_last_arrival_ms: BTreeMap::new(),
                in_flight: Vec::new(),
                node_watchers: BTreeMap::new(),
                monitor_all_nodes: BTreeMap::new(),
                proc_monitors: Vec::new(),
                proc_links: Vec::new(),
                owned_exit_watches: BTreeSet::new(),
                watch_requests: Vec::new(),
                fs_faults: BTreeMap::new(),
                delivered_frames: 0,
                dropped_frames: 0,
                delivered_log: Vec::new(),
            })),
        }
    }

    /// Configures a symmetric (`asymmetric == false`) or one-way (`asymmetric == true`)
    /// network partition between `group_a` and `group_b`. Returns whether any link
    /// became blocked: names that resolve to no node, a node paired with itself, and
    /// links that were already blocked change nothing.
    pub fn partition(&self, group_a: &[&str], group_b: &[&str], asymmetric: bool) -> bool {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let idx_a: Vec<usize> = group_a
            .iter()
            .filter_map(|n| st.node_idx_by_name(&normalize_sim_control_node_name(n)))
            .collect();
        let idx_b: Vec<usize> = group_b
            .iter()
            .filter_map(|n| st.node_idx_by_name(&normalize_sim_control_node_name(n)))
            .collect();
        let mut newly_blocked = false;
        for &a in &idx_a {
            for &b in &idx_b {
                if a == b {
                    continue;
                }
                let mut block = |from, to| {
                    let policy = st.links.entry((from, to)).or_default();
                    newly_blocked |= !policy.blocked;
                    policy.blocked = true;
                };
                block(a, b);
                if !asymmetric {
                    block(b, a);
                }
            }
        }
        newly_blocked
    }

    /// Clears all link blocks, packet drops, and artificial link delays across the
    /// fabric. Returns whether any of them was in force: healing a clean fabric
    /// changes nothing.
    pub fn heal_network(&self) -> bool {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut changed = false;
        for pol in st.links.values_mut() {
            changed |=
                pol.blocked || pol.drop_bps != 0 || pol.base_delay_ms != 0 || pol.jitter_ms != 0;
            pol.blocked = false;
            pol.drop_bps = 0;
            pol.base_delay_ms = 0;
            pol.jitter_ms = 0;
        }
        changed
    }

    /// Resets the distribution link between `node_a` and `node_b`, dropping in-flight frames
    /// and delivering `{nodedown, Peer}` + `noconnection` monitor/link notifications.
    pub fn reset_link(&self, node_a: &str, node_b: &str) -> bool {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (Some(a), Some(b)) = (
            st.node_idx_by_name(&normalize_sim_control_node_name(node_a)),
            st.node_idx_by_name(&normalize_sim_control_node_name(node_b)),
        ) else {
            return false;
        };
        st.reset_connection(a, b, "connection_closed")
    }

    /// Configures one-way propagation delay and causal-FIFO-bounded jitter (`ms`).
    /// Returns whether `from` and `to` name two distinct nodes.
    pub fn set_link_delay(&self, from: &str, to: &str, base_delay_ms: u64, jitter_ms: u64) -> bool {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(a), Some(b)) = (
            st.node_idx_by_name(&normalize_sim_control_node_name(from)),
            st.node_idx_by_name(&normalize_sim_control_node_name(to)),
        ) && a != b
        {
            let entry = st.links.entry((a, b)).or_default();
            entry.base_delay_ms = base_delay_ms;
            entry.jitter_ms = jitter_ms;
            return true;
        }
        false
    }

    /// Configures one-way packet drop rate in basis points (`0..=10_000`; larger values
    /// clamp to `10_000`). Returns whether `from` and `to` name two distinct nodes.
    pub fn set_drop_rate_bps(&self, from: &str, to: &str, drop_bps: u16) -> bool {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(a), Some(b)) = (
            st.node_idx_by_name(&normalize_sim_control_node_name(from)),
            st.node_idx_by_name(&normalize_sim_control_node_name(to)),
        ) && a != b
        {
            st.links.entry((a, b)).or_default().drop_bps = drop_bps.min(10_000);
            return true;
        }
        false
    }

    /// Injects a deterministic VFS fault on `node_name` for paths matching `path_prefix`.
    pub fn inject_fs_fault(&self, node_name: &str, path_prefix: &str, fault: FsFaultKind) -> bool {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = st.node_idx_by_name(&normalize_sim_control_node_name(node_name)) else {
            return false;
        };
        st.fs_faults.insert((idx, path_prefix.to_owned()), fault);
        true
    }

    /// Queries whether `path` on `node_idx` triggers an injected [`FsFaultKind`].
    #[must_use]
    pub fn check_fs_fault(&self, node_idx: usize, path: &str) -> Option<FsFaultKind> {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for (&(idx, ref prefix), &kind) in &st.fs_faults {
            if idx == node_idx && path.starts_with(prefix) {
                return Some(kind);
            }
        }
        None
    }

    /// Clears all injected VFS faults across the simulated cluster.
    pub fn clear_fs_faults(&self) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.fs_faults.clear();
    }

    /// Requests an immediate virtual-clock advance of `delta_ms` on the next scheduler boundary.
    pub fn request_advance_time(&self, delta_ms: u64) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.pending_advance_ms = st.pending_advance_ms.saturating_add(delta_ms);
    }

    /// Total frames admitted at a destination process and dropped across `SimNetFabric`.
    #[must_use]
    pub fn stats(&self) -> (u64, u64) {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (st.delivered_frames, st.dropped_frames)
    }

    pub(crate) fn next_frame_seq(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .next_seq
    }

    pub(crate) fn inspect_frames_since(&self, min_seq: u64) -> Vec<(u64, usize, usize, String)> {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.in_flight
            .iter()
            .filter(|f| f.seq >= min_seq && !matches!(f.payload, WirePayload::ExitPid { .. }))
            .map(|f| {
                let desc = match &f.payload {
                    WirePayload::SendPid {
                        target_id_serial, ..
                    } => format!("remote_pid(0x{target_id_serial:x})"),
                    WirePayload::SendReg { reg_name, .. } => format!("{{{reg_name}, peer}}"),
                    WirePayload::ExitPid { .. } => unreachable!("exit frames filtered above"),
                };
                (f.seq, f.from_node, f.to_node, desc)
            })
            .collect()
    }

    pub(crate) fn take_delivered_frames(&self) -> Vec<(u64, usize, RawWord, u32)> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        core::mem::take(&mut st.delivered_log)
    }

    pub(crate) fn capture_snapshot(&self) -> FabricSnapshot {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        FabricSnapshot {
            rng: st.rng,
            virtual_ms: st.virtual_ms,
            pending_advance_ms: st.pending_advance_ms,
            next_seq: st.next_seq,
            connected: st.connected.clone(),
            last_connection_id: st.last_connection_id,
            links: st.links.clone(),
            flow_last_arrival_ms: st.flow_last_arrival_ms.clone(),
            in_flight: st.in_flight.clone(),
            node_watchers: st.node_watchers.clone(),
            monitor_all_nodes: st.monitor_all_nodes.clone(),
            proc_monitors: st.proc_monitors.clone(),
            proc_links: st.proc_links.clone(),
            owned_exit_watches: st.owned_exit_watches.clone(),
            fs_faults: st.fs_faults.clone(),
            delivered_frames: st.delivered_frames,
            dropped_frames: st.dropped_frames,
            delivered_log: st.delivered_log.clone(),
        }
    }

    /// Rewinds the fabric to `snap` and returns the exit watches the fabric took
    /// after the checkpoint, which the caller retires on their nodes once the lock
    /// is released (the checkpoint no longer refers to them).
    #[must_use]
    pub(crate) fn restore_snapshot(&self, snap: &FabricSnapshot) -> Vec<(usize, u64)> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let dropped: Vec<(usize, u64)> = st
            .owned_exit_watches
            .difference(&snap.owned_exit_watches)
            .copied()
            .collect();
        st.rng = snap.rng;
        st.virtual_ms = snap.virtual_ms;
        st.pending_advance_ms = snap.pending_advance_ms;
        st.next_seq = snap.next_seq;
        st.connected.clone_from(&snap.connected);
        st.last_connection_id = snap.last_connection_id;
        st.links.clone_from(&snap.links);
        st.flow_last_arrival_ms
            .clone_from(&snap.flow_last_arrival_ms);
        st.in_flight.clone_from(&snap.in_flight);
        st.node_watchers.clone_from(&snap.node_watchers);
        st.monitor_all_nodes.clone_from(&snap.monitor_all_nodes);
        st.proc_monitors.clone_from(&snap.proc_monitors);
        st.proc_links.clone_from(&snap.proc_links);
        st.owned_exit_watches.clone_from(&snap.owned_exit_watches);
        st.watch_requests.clear();
        // A rewind restores the monitors and links but not the host result tables, which
        // an exit watch swept after the checkpoint left without the watch: reinstall each
        // so the restored relationship still learns the real exit reason.
        for &(node, pid) in &snap.owned_exit_watches {
            (st.endpoints[node].watch_pid)(RawWord(pid));
        }
        st.fs_faults.clone_from(&snap.fs_faults);
        st.delivered_frames = snap.delivered_frames;
        st.dropped_frames = snap.dropped_frames;
        st.delivered_log.clone_from(&snap.delivered_log);
        dropped
    }

    fn earliest_delivery_ms(&self) -> Option<u64> {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.in_flight.iter().map(|f| f.deliver_at_ms).min()
    }

    fn drain_due_frames(&self, now_ms: u64, trace_digest: &mut u64) -> usize {
        type ReadyDelivery = (
            InFlightFrame,
            Arc<AtomTable>,
            Arc<CodeServer>,
            Arc<dreamvm_core_actor::PidSlotDirectory>,
            String,
            u32,
        );
        let due: Vec<ReadyDelivery> = {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.virtual_ms = now_ms;
            let prev_frames = core::mem::take(&mut st.in_flight);
            let mut ready = Vec::new();
            let mut keep = Vec::with_capacity(prev_frames.len());
            for frame in prev_frames {
                if frame.deliver_at_ms <= now_ms {
                    let from_name = st.endpoints[frame.from_node].name.clone();
                    let from_creation = st.endpoints[frame.from_node].creation;
                    let ep = &st.endpoints[frame.to_node];
                    ready.push((
                        frame,
                        Arc::clone(&ep.atoms),
                        ep.code_view.current(),
                        Arc::clone(&ep.dir),
                        from_name,
                        from_creation,
                    ));
                } else {
                    keep.push(frame);
                }
            }
            st.in_flight = keep;
            ready.sort_by_key(|(f, _, _, _, _, _)| (f.deliver_at_ms, f.seq));
            ready
        };

        let count = due.len();
        let mut admitted_frames: u64 = 0;
        let mut newly_delivered: Vec<(u64, usize, RawWord, u32)> = Vec::with_capacity(count);
        for (frame, dst_atoms, dst_cs, dst_dir, from_name, from_creation) in due {
            mix_digest(trace_digest, frame.seq);
            mix_digest(trace_digest, frame.from_node as u64);
            mix_digest(trace_digest, frame.to_node as u64);
            mix_digest(trace_digest, frame.deliver_at_ms);

            match frame.payload {
                WirePayload::SendPid {
                    target_id_serial,
                    etf_bytes,
                    sender_etf,
                    seq_token,
                    causal_token,
                } => {
                    let id = target_id_serial as u32;
                    let serial = (target_id_serial >> 32) as u32;
                    if let Some(dst_pid) = RawWord::local_pid_from_numbers(id, serial)
                        && let Some(payload) =
                            decode_etf_on_endpoint(&dst_atoms, &dst_cs, &etf_bytes)
                    {
                        // The wire sender decodes as a boxed external pid
                        // under the destination identity, which cannot ride
                        // the envelope's `RawWord`; the live distribution
                        // owner falls back to the peer node's name atom, and
                        // the simulator does the same instead of dropping
                        // the source identity.
                        let from_w = match decode_etf_on_endpoint(&dst_atoms, &dst_cs, &sender_etf)
                        {
                            Some(DetachedTerm::Immediate(w)) => w,
                            Some(_) => RawWord::atom(dst_atoms.intern(&from_name)),
                            None => RawWord::nil(),
                        };
                        if let Some(ref ctok) = causal_token {
                            dst_dir.causal_contexts.record_hop(
                                ctok,
                                from_w,
                                dst_pid,
                                frame.deliver_at_ms.saturating_mul(1_000_000),
                                "dist_recv",
                            );
                        }
                        let msg_fp32 = crate::provenance::fingerprint_detached_32(&payload);
                        let sig = match (causal_token, seq_token) {
                            (Some(ctok), sq) => SignalEnvelope::CausalMessage {
                                from: from_w,
                                payload,
                                seq_token: sq,
                                causal_token: ctok,
                            },
                            (None, Some(sq)) => SignalEnvelope::TracedMessage {
                                from: from_w,
                                payload,
                                seq_token: sq,
                            },
                            (None, None) => SignalEnvelope::Message {
                                from: from_w,
                                payload,
                            },
                        };
                        if dst_dir.send_signal(dst_pid, sig) {
                            admitted_frames += 1;
                            newly_delivered.push((frame.seq, frame.to_node, dst_pid, msg_fp32));
                        }
                    }
                }
                WirePayload::SendReg {
                    reg_name,
                    etf_bytes,
                    sender_etf,
                    seq_token,
                    causal_token,
                } => {
                    let reg_atom = dst_atoms.intern(&reg_name);
                    if let Some(dst_pid) = dst_dir.whereis_name(reg_atom)
                        && let Some(payload) =
                            decode_etf_on_endpoint(&dst_atoms, &dst_cs, &etf_bytes)
                    {
                        // The wire sender decodes as a boxed external pid
                        // under the destination identity, which cannot ride
                        // the envelope's `RawWord`; the live distribution
                        // owner falls back to the peer node's name atom, and
                        // the simulator does the same instead of dropping
                        // the source identity.
                        let from_w = match decode_etf_on_endpoint(&dst_atoms, &dst_cs, &sender_etf)
                        {
                            Some(DetachedTerm::Immediate(w)) => w,
                            Some(_) => RawWord::atom(dst_atoms.intern(&from_name)),
                            None => RawWord::nil(),
                        };
                        if let Some(ref ctok) = causal_token {
                            dst_dir.causal_contexts.record_hop(
                                ctok,
                                from_w,
                                dst_pid,
                                frame.deliver_at_ms.saturating_mul(1_000_000),
                                "dist_recv_reg",
                            );
                        }
                        let msg_fp32 = crate::provenance::fingerprint_detached_32(&payload);
                        let sig = match (causal_token, seq_token) {
                            (Some(ctok), sq) => SignalEnvelope::CausalMessage {
                                from: from_w,
                                payload,
                                seq_token: sq,
                                causal_token: ctok,
                            },
                            (None, Some(sq)) => SignalEnvelope::TracedMessage {
                                from: from_w,
                                payload,
                                seq_token: sq,
                            },
                            (None, None) => SignalEnvelope::Message {
                                from: from_w,
                                payload,
                            },
                        };
                        if dst_dir.send_signal(dst_pid, sig) {
                            admitted_frames += 1;
                            newly_delivered.push((frame.seq, frame.to_node, dst_pid, msg_fp32));
                        }
                    }
                }
                WirePayload::ExitPid {
                    target_id_serial,
                    caller_id_serial,
                    sender_etf,
                    reason_etf,
                    direct_kill,
                } => {
                    let id = target_id_serial as u32;
                    let serial = (target_id_serial >> 32) as u32;
                    if let Some(dst_pid) = RawWord::local_pid_from_numbers(id, serial)
                        && let Some(reason_det) =
                            decode_etf_on_endpoint(&dst_atoms, &dst_cs, &reason_etf)
                    {
                        let sig = if direct_kill {
                            let from = RawWord::atom(dst_atoms.intern(&from_name));
                            Some(SignalEnvelope::Exit {
                                from,
                                reason: reason_det,
                                linked: false,
                                direct_kill: true,
                                seq_token: None,
                            })
                        } else if let Some(packed_a) = caller_id_serial
                            && let Some(sender_det) =
                                decode_etf_on_endpoint(&dst_atoms, &dst_cs, &sender_etf)
                        {
                            let slot_a_on_b = dst_cs.nodes.intern(&from_name, from_creation);
                            Some(SignalEnvelope::RemoteExit {
                                link: RemoteLink {
                                    slot: slot_a_on_b,
                                    id_serial: packed_a,
                                },
                                sender: sender_det,
                                reason: reason_det,
                                linked: false,
                            })
                        } else {
                            None
                        };
                        if let Some(sig) = sig
                            && dst_dir.send_signal(dst_pid, sig)
                        {
                            // Count admitted exit frames in fabric stats, but do not push them
                            // into `delivered_log`: remote exit signals are not ordinary mailbox
                            // messages and must not enter replay message-fingerprint matching.
                            admitted_frames += 1;
                        }
                    }
                }
            }
        }
        if admitted_frames != 0 {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            st.delivered_frames += admitted_frames;
            st.delivered_log.extend(newly_delivered);
            if st.delivered_log.len() > 4_096 {
                let excess = st.delivered_log.len() - 4_096;
                st.delivered_log.drain(..excess);
            }
        }
        count
    }
}

/// One simulated node's distribution hooks.
///
/// The fabric owns cross-node sends (remote pids and `{RegName, Node}`),
/// process monitors (`proc_monitors`, including `dist_remote_monitor_target`),
/// links (`proc_links`, `notify_pair_link_exits`), remote pid `exit/2`
/// (`dist_exit_remote`), remote spawns, and node-monitoring/name queries.
/// Sends and `exit/2` signals targeted at external process aliases are not
/// modelled by the simulator fabric and fold through the inherited no-op
/// defaults of [`CoreSubsystemHooks`].
struct SimNodeHooks {
    node_idx: usize,
    code_view: CodeServerView,
    // The fabric owns the node directories that own these hooks.
    fabric: Weak<Mutex<FabricState>>,
}

impl CoreSubsystemHooks for SimNodeHooks {
    fn dist_remote_monitor_target(&self, mon_ref_id: u64) -> Option<DetachedTerm> {
        let fabric = self.fabric.upgrade()?;
        let (atoms, target_etf) = {
            let st = fabric.lock().unwrap_or_else(|e| e.into_inner());
            let mon = st
                .proc_monitors
                .iter()
                .find(|m| m.watcher_node == self.node_idx && m.mon_ref_id == mon_ref_id)?;
            (
                Arc::clone(&st.endpoints[self.node_idx].atoms),
                mon.target_etf.clone(),
            )
        };
        let cs = self.code_view.current();
        decode_etf_on_endpoint(&atoms, &cs, &target_etf)
    }

    fn dist_is_alive(&self) -> bool {
        self.fabric.strong_count() != 0
    }

    fn dist_longnames(&self) -> Option<bool> {
        self.dist_is_alive().then_some(false)
    }

    fn dist_nodes(
        &self,
        filter_words: Option<&[RawWord]>,
        atoms: &AtomTable,
    ) -> Result<Vec<u32>, u32> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum NodesFilter {
            Visible,
            Hidden,
            Connected,
            This,
            Known,
        }
        let kinds: Vec<NodesFilter> = match filter_words {
            None => vec![NodesFilter::Visible],
            Some(words) => {
                let mut v = Vec::with_capacity(words.len());
                for &w in words {
                    let a = w.as_atom().ok_or(ATOM_BADARG)?;
                    let k = match atoms.resolve(a).as_deref() {
                        Some("visible") => NodesFilter::Visible,
                        Some("hidden") => NodesFilter::Hidden,
                        Some("connected") => NodesFilter::Connected,
                        Some("this") => NodesFilter::This,
                        Some("known") => NodesFilter::Known,
                        _ => return Err(ATOM_BADARG),
                    };
                    v.push(k);
                }
                v
            }
        };

        let Some(fabric) = self.fabric.upgrade() else {
            return Ok(Vec::new());
        };
        let st = fabric.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for (idx, ep) in st.endpoints.iter().enumerate() {
            let include = if idx == self.node_idx {
                kinds
                    .iter()
                    .any(|k| matches!(k, NodesFilter::This | NodesFilter::Known))
            } else if st.is_connected(self.node_idx, idx) {
                kinds.iter().any(|k| {
                    matches!(
                        k,
                        NodesFilter::Visible | NodesFilter::Connected | NodesFilter::Known
                    )
                })
            } else {
                kinds.contains(&NodesFilter::Known)
            };
            if include {
                let a = atoms.intern(&ep.name);
                if !out.contains(&a) {
                    out.push(a);
                }
            }
        }
        Ok(out)
    }

    fn dist_disconnect_node(&self, node_atom: u32, atoms: &AtomTable) -> Result<u32, u32> {
        let Some(peer_name) = atoms.resolve(node_atom) else {
            return Ok(ATOM_FALSE);
        };
        let Some(fabric) = self.fabric.upgrade() else {
            return Ok(atoms.intern("ignored"));
        };
        let mut st = fabric.lock().unwrap_or_else(|e| e.into_inner());
        if peer_name == st.endpoints[self.node_idx].name {
            return Ok(atoms.intern("ignored"));
        }
        let Some(peer_idx) = st.node_idx_by_name(&peer_name) else {
            return Ok(ATOM_FALSE);
        };
        let disconnected = st.reset_connection(self.node_idx, peer_idx, "disconnect");
        Ok(if disconnected { ATOM_TRUE } else { ATOM_FALSE })
    }

    fn dist_monitor_nodes(
        &self,
        caller_pid: RawWord,
        flag: bool,
        opts: CoreMonitorNodesOpts,
    ) -> Result<(), u32> {
        let Some(fabric) = self.fabric.upgrade() else {
            return Ok(());
        };
        let mut st = fabric.lock().unwrap_or_else(|e| e.into_inner());
        let subscriptions = st.monitor_all_nodes.entry(self.node_idx).or_default();
        if flag {
            subscriptions.push((caller_pid, opts));
        } else {
            subscriptions.retain(|&subscription| subscription != (caller_pid, opts));
        }
        Ok(())
    }

    fn dist_monitor_node(
        &self,
        caller_pid: RawWord,
        node_atom: u32,
        flag: bool,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let Some(peer_name) = atoms.resolve(node_atom) else {
            return Err(ATOM_BADARG);
        };
        let Some(fabric) = self.fabric.upgrade() else {
            return dreamvm_core_actor::kernel::monitor_node_when_not_alive(node_atom, atoms);
        };
        let mut st = fabric.lock().unwrap_or_else(|e| e.into_inner());
        if peer_name == st.endpoints[self.node_idx].name {
            return Ok(());
        }
        let Some(peer_idx) = st.node_idx_by_name(&peer_name) else {
            if flag {
                let nodedown_a = atoms.intern("nodedown");
                let payload =
                    build_detached_tuple(&[RawWord::atom(nodedown_a), RawWord::atom(node_atom)]);
                let _ = st.endpoints[self.node_idx].dir.send_signal(
                    caller_pid,
                    SignalEnvelope::Message {
                        from: RawWord::atom(node_atom),
                        payload,
                    },
                );
            }
            return Ok(());
        };
        if flag {
            if !st.try_auto_connect(self.node_idx, peer_idx) {
                let nodedown_a = atoms.intern("nodedown");
                let payload =
                    build_detached_tuple(&[RawWord::atom(nodedown_a), RawWord::atom(node_atom)]);
                let _ = st.endpoints[self.node_idx].dir.send_signal(
                    caller_pid,
                    SignalEnvelope::Message {
                        from: RawWord::atom(node_atom),
                        payload,
                    },
                );
                return Ok(());
            }
            st.node_watchers
                .entry((self.node_idx, peer_idx))
                .or_default()
                .push(caller_pid);
        } else if let Some(list) = st.node_watchers.get_mut(&(self.node_idx, peer_idx))
            && let Some(pos) = list.iter().position(|&p| p == caller_pid)
        {
            list.remove(pos);
        }
        Ok(())
    }

    fn dist_send_remote_pid(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        msg_word: RawWord,
        noconnect: bool,
        _nosuspend: bool,
        seq_token: Option<DetachedSeqTraceToken>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        let causal_token = crate::provenance::take_dist_causal_token();
        let cs = self.code_view.current();
        let (slot, target_id_serial) = read_ext_pid(heap, remote_pid_word).ok_or(ATOM_BADARG)?;
        let Some((peer_name, _)) = cs.nodes.resolve(slot) else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        let local_vm_id = cs.local_vm_identity();
        let Some(etf_bytes) = encode_word_on_owner(heap, msg_word, atoms, &cs.nodes, &local_vm_id)
        else {
            return Err(ATOM_BADARG);
        };
        let sender_etf = encode_word_on_owner(heap, caller_pid, atoms, &cs.nodes, &local_vm_id)
            .unwrap_or_default();

        let Some(fabric) = self.fabric.upgrade() else {
            return Ok("ok");
        };
        let mut st = fabric.lock().unwrap_or_else(|e| e.into_inner());
        let Some(to_node) = st.node_idx_by_name(&peer_name) else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        Ok(st.enqueue_wire_frame(
            self.node_idx,
            to_node,
            caller_pid,
            noconnect,
            WirePayload::SendPid {
                target_id_serial,
                etf_bytes,
                sender_etf,
                seq_token,
                causal_token,
            },
        ))
    }

    fn dist_send_remote_reg(
        &self,
        caller_pid: RawWord,
        reg_atom: u32,
        node_atom: u32,
        msg_word: RawWord,
        noconnect: bool,
        _nosuspend: bool,
        seq_token: Option<DetachedSeqTraceToken>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        let causal_token = crate::provenance::take_dist_causal_token();
        let Some(reg_name) = atoms.resolve(reg_atom) else {
            return Err(ATOM_BADARG);
        };
        let Some(peer_name) = atoms.resolve(node_atom) else {
            return Err(ATOM_BADARG);
        };
        let cs = self.code_view.current();
        let local_vm_id = cs.local_vm_identity();
        let Some(etf_bytes) = encode_word_on_owner(heap, msg_word, atoms, &cs.nodes, &local_vm_id)
        else {
            return Err(ATOM_BADARG);
        };
        let sender_etf = encode_word_on_owner(heap, caller_pid, atoms, &cs.nodes, &local_vm_id)
            .unwrap_or_default();

        let Some(fabric) = self.fabric.upgrade() else {
            return Ok("ok");
        };
        let mut st = fabric.lock().unwrap_or_else(|e| e.into_inner());
        let Some(to_node) = st.node_idx_by_name(&peer_name) else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        Ok(st.enqueue_wire_frame(
            self.node_idx,
            to_node,
            caller_pid,
            noconnect,
            WirePayload::SendReg {
                reg_name,
                etf_bytes,
                sender_etf,
                seq_token,
                causal_token,
            },
        ))
    }

    fn dist_monitor_remote(
        &self,
        caller_pid: RawWord,
        target_word: RawWord,
        mon_ref_id: u64,
        tag: Option<RawWord>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let cs = self.code_view.current();
        let local_vm_id = cs.local_vm_identity();
        let Some(target_etf) =
            encode_word_on_owner(heap, target_word, atoms, &cs.nodes, &local_vm_id)
        else {
            return Err(ATOM_BADARG);
        };
        let tag_etf =
            tag.and_then(|t| encode_word_on_owner(heap, t, atoms, &cs.nodes, &local_vm_id));

        let parsed: Option<(String, Option<RawWord>, Option<String>)> =
            if let Some((slot, id_ser)) = read_ext_pid(heap, target_word) {
                cs.nodes.resolve(slot).map(|(peer, _)| {
                    let pid = RawWord::local_pid_from_numbers(id_ser as u32, (id_ser >> 32) as u32);
                    (peer, pid, None)
                })
            } else {
                heap.with_turn_read(target_word, |read, bw| {
                    if read.tuple_arity(bw)? != 2 {
                        return None;
                    }
                    let reg_a = read.tuple_element_1based(bw, 1)?.as_atom()?;
                    let nd_a = read.tuple_element_1based(bw, 2)?.as_atom()?;
                    Some((atoms.resolve(nd_a)?, None, Some(atoms.resolve(reg_a)?)))
                })
                .flatten()
            };

        let Some(fabric) = self.fabric.upgrade() else {
            return Ok(());
        };
        let mut st = fabric.lock().unwrap_or_else(|e| e.into_inner());
        let noconn_a = atoms.intern("noconnection");
        let noproc_a = atoms.intern("noproc");

        let Some((peer_name, target_pid, target_reg)) = parsed else {
            let obs = &st.endpoints[self.node_idx];
            let dummy = RemoteProcMonitor {
                watcher_node: self.node_idx,
                watcher_pid: caller_pid,
                mon_ref_id,
                target_node: self.node_idx,
                target_etf,
                target_pid: None,
                tag_etf,
            };
            deliver_remote_down(
                atoms,
                &obs.code_view.current(),
                &obs.dir,
                &dummy,
                DetachedTerm::immediate(RawWord::atom(noconn_a)),
            );
            return Ok(());
        };

        let Some(peer_idx) = st.node_idx_by_name(&peer_name) else {
            let obs = &st.endpoints[self.node_idx];
            let dummy = RemoteProcMonitor {
                watcher_node: self.node_idx,
                watcher_pid: caller_pid,
                mon_ref_id,
                target_node: self.node_idx,
                target_etf,
                target_pid: None,
                tag_etf,
            };
            deliver_remote_down(
                atoms,
                &obs.code_view.current(),
                &obs.dir,
                &dummy,
                DetachedTerm::immediate(RawWord::atom(noconn_a)),
            );
            return Ok(());
        };

        if !st.try_auto_connect(self.node_idx, peer_idx) {
            let obs = &st.endpoints[self.node_idx];
            let dummy = RemoteProcMonitor {
                watcher_node: self.node_idx,
                watcher_pid: caller_pid,
                mon_ref_id,
                target_node: peer_idx,
                target_etf,
                target_pid,
                tag_etf,
            };
            deliver_remote_down(
                atoms,
                &obs.code_view.current(),
                &obs.dir,
                &dummy,
                DetachedTerm::immediate(RawWord::atom(noconn_a)),
            );
            return Ok(());
        }

        // Check whether the remote target currently exists on `peer_idx`:
        let resolved_remote_pid = {
            let peer_ep = &st.endpoints[peer_idx];
            if let Some(p) = target_pid {
                peer_ep.dir.is_alive(p).then_some(p)
            } else if let Some(ref rname) = target_reg {
                let ra = peer_ep.atoms.intern(rname);
                peer_ep
                    .dir
                    .whereis_name(ra)
                    .filter(|&p| peer_ep.dir.is_alive(p))
            } else {
                None
            }
        };

        let mon = RemoteProcMonitor {
            watcher_node: self.node_idx,
            watcher_pid: caller_pid,
            mon_ref_id,
            target_node: peer_idx,
            target_etf,
            target_pid: resolved_remote_pid,
            tag_etf,
        };

        if let Some(rp) = resolved_remote_pid {
            st.watch_exit(peer_idx, rp);
        } else {
            let obs = &st.endpoints[self.node_idx];
            deliver_remote_down(
                atoms,
                &obs.code_view.current(),
                &obs.dir,
                &mon,
                DetachedTerm::immediate(RawWord::atom(noproc_a)),
            );
            return Ok(());
        }

        st.proc_monitors.push(mon);
        Ok(())
    }

    fn dist_demonitor_remote(&self, caller_pid: RawWord, mon_ref_id: u64) {
        let Some(fabric) = self.fabric.upgrade() else {
            return;
        };
        let mut st = fabric.lock().unwrap_or_else(|e| e.into_inner());
        st.proc_monitors.retain(|m| {
            !(m.watcher_node == self.node_idx
                && m.watcher_pid == caller_pid
                && m.mon_ref_id == mon_ref_id)
        });
    }

    fn dist_exit_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        reason_word: RawWord,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let cs = self.code_view.current();
        let Some((slot, id_ser)) = read_ext_pid(heap, remote_pid_word) else {
            // External-alias exit is not modelled by the simulator fabric.
            return Ok(());
        };
        let Some((peer_name, _)) = cs.nodes.resolve(slot) else {
            return Ok(());
        };
        let Some(_) = RawWord::local_pid_from_numbers(id_ser as u32, (id_ser >> 32) as u32) else {
            return Ok(());
        };
        let kill_a = atoms.intern("kill");
        let direct_kill = reason_word.as_atom() == Some(kill_a);
        let local_vm_id = cs.local_vm_identity();
        let Some(reason_etf) =
            encode_word_on_owner(heap, reason_word, atoms, &cs.nodes, &local_vm_id)
        else {
            return Err(ATOM_BADARG);
        };
        let sender_etf = encode_word_on_owner(heap, caller_pid, atoms, &cs.nodes, &local_vm_id)
            .unwrap_or_default();
        let caller_id_serial = caller_pid
            .local_pid_numbers()
            .map(|(num_a, ser_a)| (u64::from(ser_a) << 32) | u64::from(num_a));

        let Some(fabric) = self.fabric.upgrade() else {
            return Ok(());
        };
        let mut st = fabric.lock().unwrap_or_else(|e| e.into_inner());
        let Some(peer_idx) = st.node_idx_by_name(&peer_name) else {
            return Ok(());
        };
        let _ = st.enqueue_wire_frame(
            self.node_idx,
            peer_idx,
            caller_pid,
            false,
            WirePayload::ExitPid {
                target_id_serial: id_ser,
                caller_id_serial,
                sender_etf,
                reason_etf,
                direct_kill,
            },
        );
        Ok(())
    }

    fn dist_link_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        trap_exit: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let cs = self.code_view.current();
        let (slot, id_ser) = read_ext_pid(heap, remote_pid_word).ok_or(ATOM_BADARG)?;
        let noconn_a = atoms.intern("noconnection");
        let Some((peer_name, _)) = cs.nodes.resolve(slot) else {
            return Err(noconn_a);
        };
        let Some(remote_local_pid) =
            RawWord::local_pid_from_numbers(id_ser as u32, (id_ser >> 32) as u32)
        else {
            return Err(ATOM_BADARG);
        };
        let local_vm_id = cs.local_vm_identity();
        let Some(pid_a_etf) =
            encode_word_on_owner(heap, caller_pid, atoms, &cs.nodes, &local_vm_id)
        else {
            return Err(ATOM_BADARG);
        };
        let Some(pid_b_etf) =
            encode_word_on_owner(heap, remote_pid_word, atoms, &cs.nodes, &local_vm_id)
        else {
            return Err(ATOM_BADARG);
        };

        let Some(fabric) = self.fabric.upgrade() else {
            return Ok(());
        };
        let mut st = fabric.lock().unwrap_or_else(|e| e.into_inner());
        let Some(peer_idx) = st.node_idx_by_name(&peer_name) else {
            return Err(noconn_a);
        };
        if !st.try_auto_connect(self.node_idx, peer_idx) {
            if !trap_exit {
                return Err(noconn_a);
            }
            let pid_det = DetachedTerm::from_owner(heap, remote_pid_word);
            let _ = st.endpoints[self.node_idx].dir.send_signal(
                caller_pid,
                SignalEnvelope::RemoteExit {
                    link: RemoteLink {
                        slot,
                        id_serial: id_ser,
                    },
                    sender: pid_det,
                    reason: DetachedTerm::immediate(RawWord::atom(noconn_a)),
                    linked: true,
                },
            );
            return Ok(());
        }
        if !st.endpoints[peer_idx].dir.is_alive(remote_local_pid) {
            if !trap_exit {
                return Err(atoms.intern("noproc"));
            }
            let pid_det = DetachedTerm::from_owner(heap, remote_pid_word);
            let _ = st.endpoints[self.node_idx].dir.send_signal(
                caller_pid,
                SignalEnvelope::RemoteExit {
                    link: RemoteLink {
                        slot,
                        id_serial: id_ser,
                    },
                    sender: pid_det,
                    reason: DetachedTerm::immediate(RawWord::atom(atoms.intern("noproc"))),
                    linked: true,
                },
            );
            return Ok(());
        }

        if let Some((num_a, ser_a)) = caller_pid.local_pid_numbers() {
            let local_name = st.endpoints[self.node_idx].name.clone();
            let local_creation = st.endpoints[self.node_idx].creation;
            let peer_cs = st.endpoints[peer_idx].code_view.current();
            let slot_a_on_b = peer_cs.nodes.intern(&local_name, local_creation);
            let packed_a = (u64::from(ser_a) << 32) | u64::from(num_a);
            let _ = st.endpoints[peer_idx].dir.send_signal(
                remote_local_pid,
                SignalEnvelope::RemoteLinked {
                    link: RemoteLink {
                        slot: slot_a_on_b,
                        id_serial: packed_a,
                    },
                },
            );
        }

        let already = st.proc_links.iter().any(|l| {
            (l.node_a == self.node_idx
                && l.pid_a == caller_pid
                && l.node_b == peer_idx
                && l.pid_b == remote_local_pid)
                || (l.node_b == self.node_idx
                    && l.pid_b == caller_pid
                    && l.node_a == peer_idx
                    && l.pid_a == remote_local_pid)
        });
        if !already {
            st.watch_exit(self.node_idx, caller_pid);
            st.watch_exit(peer_idx, remote_local_pid);
            st.proc_links.push(RemoteProcLink {
                node_a: self.node_idx,
                pid_a: caller_pid,
                pid_a_etf,
                node_b: peer_idx,
                pid_b: remote_local_pid,
                pid_b_etf,
            });
        }
        Ok(())
    }

    fn dist_unlink_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        heap: &RegionOwner,
        _atoms: &AtomTable,
    ) -> Result<(), u32> {
        let cs = self.code_view.current();
        let Some((slot, id_ser)) = read_ext_pid(heap, remote_pid_word) else {
            return Ok(());
        };
        let Some((peer_name, _)) = cs.nodes.resolve(slot) else {
            return Ok(());
        };
        let Some(remote_local_pid) =
            RawWord::local_pid_from_numbers(id_ser as u32, (id_ser >> 32) as u32)
        else {
            return Ok(());
        };
        let Some(fabric) = self.fabric.upgrade() else {
            return Ok(());
        };
        let mut st = fabric.lock().unwrap_or_else(|e| e.into_inner());
        let Some(peer_idx) = st.node_idx_by_name(&peer_name) else {
            return Ok(());
        };
        st.proc_links.retain(|l| {
            !((l.node_a == self.node_idx
                && l.pid_a == caller_pid
                && l.node_b == peer_idx
                && l.pid_b == remote_local_pid)
                || (l.node_b == self.node_idx
                    && l.pid_b == caller_pid
                    && l.node_a == peer_idx
                    && l.pid_a == remote_local_pid))
        });
        if let Some((num_a, ser_a)) = caller_pid.local_pid_numbers() {
            let local_name = st.endpoints[self.node_idx].name.clone();
            let local_creation = st.endpoints[self.node_idx].creation;
            let peer_cs = st.endpoints[peer_idx].code_view.current();
            let slot_a_on_b = peer_cs.nodes.intern(&local_name, local_creation);
            let packed_a = (u64::from(ser_a) << 32) | u64::from(num_a);
            let _ = st.endpoints[peer_idx].dir.send_signal(
                remote_local_pid,
                SignalEnvelope::RemoteUnlinked {
                    link: RemoteLink {
                        slot: slot_a_on_b,
                        id_serial: packed_a,
                    },
                },
            );
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn dist_spawn_request(
        &self,
        caller_pid: RawWord,
        group_leader: RawWord,
        node_atom: u32,
        mod_atom: u32,
        fun_atom: u32,
        arg_list_word: RawWord,
        opts_list_word: RawWord,
        is_spawn_opt: bool,
        seq_trace: Option<SpawnSeqTrace>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(u64, bool), u32> {
        let raw_args = unpack_proper_list(heap, arg_list_word).ok_or(ATOM_BADARG)?;
        let Ok(arity) = u8::try_from(raw_args.len()) else {
            return Err(ATOM_BADARG);
        };
        let raw_opts = unpack_proper_list(heap, opts_list_word).ok_or(ATOM_BADARG)?;
        let mut want_link = false;
        let mut want_monitor = false;
        let mut monitor_tag = None;
        let mut reply_mode = SpawnReplyMode::Yes;
        let mut reply_tag = RawWord::atom(atoms.intern("spawn_reply"));
        let mut is_bad_opt = false;
        // Like the live adapter, intercept only `link`, `monitor`, `reply` and `reply_tag`
        // and forward every other option for the receiving node to accept or refuse.
        let mut forwarded = Vec::with_capacity(raw_opts.len());
        for opt in raw_opts {
            if let Some(a) = opt.as_atom() {
                match atoms.resolve(a).as_deref() {
                    Some("link") => want_link = true,
                    Some("monitor") => want_monitor = true,
                    _ => forwarded.push(opt),
                }
            } else if let Some((name, value)) = heap
                .with_turn_read(opt, |read, bw| {
                    if read.tuple_arity(bw)? != 2 {
                        return None;
                    }
                    Some((
                        read.tuple_element_1based(bw, 1)?.as_atom()?,
                        read.tuple_element_1based(bw, 2)?.raw(),
                    ))
                })
                .flatten()
            {
                match atoms.resolve(name).as_deref() {
                    Some("link") => {
                        if is_link_opts(heap, atoms, value) {
                            want_link = true;
                        } else if is_spawn_opt {
                            return Err(ATOM_BADARG);
                        } else {
                            is_bad_opt = true;
                        }
                    }
                    Some("reply" | "reply_tag") if is_spawn_opt => return Err(ATOM_BADARG),
                    Some("reply_tag") => reply_tag = value,
                    Some("reply") => {
                        match value
                            .as_atom()
                            .and_then(|mode| atoms.resolve(mode))
                            .and_then(|mode| SpawnReplyMode::from_name(&mode))
                        {
                            Some(mode) => reply_mode = mode,
                            None => is_bad_opt = true,
                        }
                    }
                    Some("monitor") => {
                        let names = MonitorOptAtoms::intern(atoms);
                        match parse_monitor_opts(heap, &names, value) {
                            Some(opts) => {
                                want_monitor = true;
                                monitor_tag = opts.tag.or(monitor_tag);
                            }
                            None if is_spawn_opt => return Err(ATOM_BADARG),
                            None => is_bad_opt = true,
                        }
                    }
                    _ => forwarded.push(opt),
                }
            } else {
                forwarded.push(opt);
            }
        }

        let Some(mod_str) = atoms.resolve(mod_atom) else {
            return Err(ATOM_BADARG);
        };
        let Some(fun_str) = atoms.resolve(fun_atom) else {
            return Err(ATOM_BADARG);
        };
        let cs = self.code_view.current();
        let local_vm_id = cs.local_vm_identity();
        let arg_list_etf =
            encode_word_on_owner(heap, arg_list_word, atoms, &cs.nodes, &local_vm_id)
                .ok_or(ATOM_BADARG)?;
        let pid_a_etf = encode_word_on_owner(heap, caller_pid, atoms, &cs.nodes, &local_vm_id)
            .ok_or(ATOM_BADARG)?;

        let group_leader_etf =
            encode_word_on_owner(heap, group_leader, atoms, &cs.nodes, &local_vm_id);
        let tag_etf = match monitor_tag {
            Some(tag) => Some(
                encode_word_on_owner(heap, tag, atoms, &cs.nodes, &local_vm_id)
                    .ok_or(ATOM_BADARG)?,
            ),
            None => None,
        };

        let fabric = self.fabric.upgrade().ok_or(ATOM_BADARG)?;
        let mut st = fabric.lock().unwrap_or_else(|e| e.into_inner());
        st.next_seq += 1;
        let req_ref_id = 0x51A0_0000_0000_u64.wrapping_add(st.next_seq);
        let noconn_a = atoms.intern("noconnection");
        let reply_tag = DetachedTerm::from_owner(heap, reply_tag);
        let caller_dir = Arc::clone(&st.endpoints[self.node_idx].dir);

        // `{ReplyTag, Ref, Status, Result}`.
        let send_reply = |status: u32, result: &DetachedTerm| {
            let mut owner = RegionOwner::with_capacity(32, 4);
            let tag_w = reply_tag.materialize_into(&mut owner);
            let ref_w = alloc_local_ref_on_owner(&mut owner, req_ref_id);
            let result_w = result.materialize_into(&mut owner);
            let tup_w =
                alloc_tuple_on_owner(&mut owner, &[tag_w, ref_w, RawWord::atom(status), result_w]);
            let payload = DetachedTerm::from_owner(&mut owner, tup_w);
            let _ = caller_dir.send_signal(
                caller_pid,
                SignalEnvelope::Message {
                    from: RawWord::nil(),
                    payload,
                },
            );
        };
        let send_err_reply = |reason: u32| {
            if reply_mode.reports_error() {
                send_reply(ATOM_ERROR, &DetachedTerm::immediate(RawWord::atom(reason)));
            }
        };

        if is_bad_opt {
            send_err_reply(atoms.intern("badopt"));
            return Ok((req_ref_id, false));
        }
        let Some(peer_name) = atoms.resolve(node_atom) else {
            send_err_reply(noconn_a);
            return Ok((req_ref_id, want_monitor));
        };
        let Some(peer_idx) = st.node_idx_by_name(&peer_name) else {
            send_err_reply(noconn_a);
            return Ok((req_ref_id, want_monitor));
        };
        if !st.try_auto_connect(self.node_idx, peer_idx) {
            send_err_reply(noconn_a);
            return Ok((req_ref_id, want_monitor));
        }

        let local_name = st.endpoints[self.node_idx].name.clone();
        let local_creation = st.endpoints[self.node_idx].creation;
        let peer_ep = &st.endpoints[peer_idx];
        let peer_atoms = Arc::clone(&peer_ep.atoms);
        let peer_cs = peer_ep.code_view.current();
        let peer_dir = Arc::clone(&peer_ep.dir);

        let Some(peer_det_args) = decode_etf_on_endpoint(&peer_atoms, &peer_cs, &arg_list_etf)
        else {
            send_err_reply(noconn_a);
            return Ok((req_ref_id, want_monitor));
        };

        // The receiving node's option check (`erts_parse_spawn_opts`): refused before any
        // process exists.
        let received =
            parse_received_spawn_opts(heap, atoms, &forwarded, &peer_dir).and_then(|opts| {
                let spawn_heap = peer_dir.resolve_spawn_heap(opts.heap)?;
                Some((opts, spawn_heap))
            });
        let Some((received, spawn_heap)) = received else {
            send_err_reply(atoms.intern("badopt"));
            return Ok((req_ref_id, want_monitor));
        };
        let bound_scheduler = received.scheduler.map_or(0, |n| n as u16);

        let peer_m_atom = peer_atoms.intern(&mod_str);
        let peer_f_atom = peer_atoms.intern(&fun_str);
        let new = NewProcess {
            initial_call: Some((peer_m_atom, peer_f_atom, arity)),
            max_heap: spawn_heap.max_heap,
            off_heap_message_queue: received.mem.off_heap_message_queue,
            ..NewProcess::default()
        };
        let Some((sched_id, child_pid, slot_idx)) =
            peer_dir.try_reserve_pid(bound_scheduler.checked_sub(1), &new)
        else {
            send_err_reply(atoms.intern("system_limit"));
            return Ok((req_ref_id, want_monitor));
        };

        let peer_vm_id = peer_cs.local_vm_identity();
        let child_tmp = RegionOwner::with_capacity(16, 2);
        let Some(pid_b_etf) = encode_word_on_owner(
            &child_tmp,
            child_pid,
            &peer_atoms,
            &peer_cs.nodes,
            &peer_vm_id,
        ) else {
            peer_dir.release_pid(child_pid);
            send_err_reply(noconn_a);
            return Ok((req_ref_id, want_monitor));
        };

        let initial_remote_link = if want_link {
            caller_pid.local_pid_numbers().map(|(num_a, ser_a)| {
                let slot_a_on_b = peer_cs.nodes.intern(&local_name, local_creation);
                RemoteLink {
                    slot: slot_a_on_b,
                    id_serial: (u64::from(ser_a) << 32) | u64::from(num_a),
                }
            })
        } else {
            None
        };

        peer_dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
            pid: child_pid,
            slot_idx,
            target: SpawnTarget::BeamMfa {
                mod_atom: peer_m_atom,
                fun_atom: peer_f_atom,
                args: peer_det_args,
                arity: usize::from(arity),
            },
            initial_link: None,
            initial_remote_link,
            initial_monitor: None,
            young_cap: spawn_heap.young_cap,
            old_cap: 0,
            mem_opts: SpawnMemOpts {
                max_heap: Some(spawn_heap.max_heap),
                min_heap_size: spawn_heap.min_heap_size,
                bound_scheduler,
                ..received.mem
            },
            // The child runs under the requester's group leader, a remote pid to it, so
            // its I/O goes back to the requesting node.
            group_leader: group_leader_etf
                .and_then(|etf| decode_etf_on_endpoint(&peer_atoms, &peer_cs, &etf)),
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: seq_trace.and_then(|seq| {
                let token = DetachedSeqTraceToken {
                    label: carry_term(&seq.token.label, atoms, &cs, &peer_atoms, &peer_cs)?,
                    sender: carry_term(&seq.token.sender, atoms, &cs, &peer_atoms, &peer_cs)?,
                    ..seq.token
                };
                Some((token.serial, token.serial, token))
            }),
            spawn_reply: None,
        });

        if want_link || want_monitor {
            // The fabric created the child, so no host holds interest in its exit.
            st.owned_exit_watches.insert((peer_idx, child_pid.0));
        }
        if want_link {
            st.watch_exit(self.node_idx, caller_pid);
            st.watch_exit(peer_idx, child_pid);
            if let Some((num_b, ser_b)) = child_pid.local_pid_numbers() {
                let slot_b_on_a = cs.nodes.intern(&peer_name, st.endpoints[peer_idx].creation);
                let packed_b = (u64::from(ser_b) << 32) | u64::from(num_b);
                let _ = caller_dir.send_signal(
                    caller_pid,
                    SignalEnvelope::RemoteLinked {
                        link: RemoteLink {
                            slot: slot_b_on_a,
                            id_serial: packed_b,
                        },
                    },
                );
            }
            st.proc_links.push(RemoteProcLink {
                node_a: self.node_idx,
                pid_a: caller_pid,
                pid_a_etf,
                node_b: peer_idx,
                pid_b: child_pid,
                pid_b_etf: pid_b_etf.clone(),
            });
        }

        if want_monitor {
            st.watch_exit(peer_idx, child_pid);
            st.proc_monitors.push(RemoteProcMonitor {
                watcher_node: self.node_idx,
                watcher_pid: caller_pid,
                mon_ref_id: req_ref_id,
                target_node: peer_idx,
                target_etf: pid_b_etf.clone(),
                target_pid: Some(child_pid),
                tag_etf,
            });
        }

        if reply_mode.reports_success()
            && let Some(child) = decode_etf_on_endpoint(atoms, &cs, &pid_b_etf)
        {
            send_reply(ATOM_OK, &child);
        }
        Ok((req_ref_id, want_monitor))
    }
}

// ============================================================================
// Thread-Local Simulation Context & `dreamvm_sim` BEAM Control BIFs
// ============================================================================

#[derive(Clone)]
struct ActiveSimCtx {
    node_idx: usize,
    fabric: SimNetFabric,
}

std::thread_local! {
    static ACTIVE_SIM_CTX: RefCell<Option<ActiveSimCtx>> = const { RefCell::new(None) };
}

struct ActiveSimGuard {
    prev: Option<ActiveSimCtx>,
}

impl Drop for ActiveSimGuard {
    fn drop(&mut self) {
        ACTIVE_SIM_CTX.with(|c| {
            *c.borrow_mut() = self.prev.take();
        });
    }
}

fn enter_active_sim_ctx(node_idx: usize, fabric: SimNetFabric) -> ActiveSimGuard {
    let prev = ACTIVE_SIM_CTX.with(|c| c.borrow_mut().replace(ActiveSimCtx { node_idx, fabric }));
    ActiveSimGuard { prev }
}

/// Checks whether the current thread's active simulated node has a scheduled VFS fault
/// matching `path`, returning its Erlang POSIX atom string (`"enospc"`, `"eacces"`, `"eio"`, etc.).
pub fn check_current_sim_fs_fault(path: &str) -> Option<&'static str> {
    ACTIVE_SIM_CTX.with(|c| {
        let borrow = c.borrow();
        let ctx = borrow.as_ref()?;
        ctx.fabric
            .check_fs_fault(ctx.node_idx, path)
            .map(FsFaultKind::as_atom_str)
    })
}

/// Evaluates `dreamvm_sim:*` BIFs. Returns `{error, not_in_simulation}` (or `false` for
/// `is_active/0`) when invoked on `RealDriver` outside a deterministic simulation harness!
pub fn try_eval_dreamvm_sim_bif(
    env: &mut InterpTurnEnv<'_, '_>,
    _kctx: &mut KernelTurnCtx<'_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> Option<BifResult> {
    let known = matches!(
        (fname, arity),
        ("is_active", 0)
            | ("node_names", 0)
            | ("partition", 2 | 3)
            | ("heal_network", 0)
            | ("reset_link", 2)
            | ("set_link_delay", 3)
            | ("advance_time", 1)
            | ("inject_fs_fault", 3)
            | ("check_fs_fault", 1)
            | ("clear_fs_faults", 0)
    );
    if !known {
        return None;
    }

    let active = ACTIVE_SIM_CTX.with(|c| c.borrow().clone());
    let Some(atoms) = env.atoms else {
        return Some(Ok(RawWord::atom(ATOM_FALSE)));
    };

    if fname == "is_active" && arity == 0 {
        let active_bool = active.is_some() || dreamvm_core_heap::clock::is_virtual_clock_active();
        return Some(Ok(RawWord::atom(if active_bool {
            ATOM_TRUE
        } else {
            ATOM_FALSE
        })));
    }

    let Some(sim_ctx) = active else {
        let not_in_sim = atoms.intern("not_in_simulation");
        return Some(Ok(alloc_tuple_gc(
            env,
            &[RawWord::atom(ATOM_ERROR), RawWord::atom(not_in_sim)],
        )));
    };

    Some(match (fname, arity) {
        ("node_names", 0) => {
            let names: Vec<String> = {
                let st = sim_ctx
                    .fabric
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                st.endpoints.iter().map(|e| e.name.clone()).collect()
            };
            let mut list = RawWord::nil();
            for n in names.iter().rev() {
                let a = atoms.intern(n);
                list = alloc_cons_gc(env, RawWord::atom(a), list);
            }
            Ok(list)
        }
        ("partition", 2) => {
            let Some(ga) = parse_node_group(env.heap, atoms, env.regs[0]) else {
                return Some(sim_badarg(env, pc, reds, fname, arity));
            };
            let Some(gb) = parse_node_group(env.heap, atoms, env.regs[1]) else {
                return Some(sim_badarg(env, pc, reds, fname, arity));
            };
            let ga_refs: Vec<&str> = ga.iter().map(String::as_str).collect();
            let gb_refs: Vec<&str> = gb.iter().map(String::as_str).collect();
            sim_ctx.fabric.partition(&ga_refs, &gb_refs, false);
            Ok(RawWord::atom(ATOM_OK))
        }
        ("partition", 3) => {
            let Some(ga) = parse_node_group(env.heap, atoms, env.regs[0]) else {
                return Some(sim_badarg(env, pc, reds, fname, arity));
            };
            let Some(gb) = parse_node_group(env.heap, atoms, env.regs[1]) else {
                return Some(sim_badarg(env, pc, reds, fname, arity));
            };
            let Some(asymmetric) = parse_asymmetric_opt(env.heap, atoms, env.regs[2]) else {
                return Some(sim_badarg(env, pc, reds, fname, arity));
            };
            let ga_refs: Vec<&str> = ga.iter().map(String::as_str).collect();
            let gb_refs: Vec<&str> = gb.iter().map(String::as_str).collect();
            sim_ctx.fabric.partition(&ga_refs, &gb_refs, asymmetric);
            Ok(RawWord::atom(ATOM_OK))
        }
        ("heal_network", 0) => {
            sim_ctx.fabric.heal_network();
            Ok(RawWord::atom(ATOM_OK))
        }
        ("reset_link", 2) => {
            let (Some(na), Some(nb)) = (
                env.regs[0].as_atom().and_then(|a| atoms.resolve(a)),
                env.regs[1].as_atom().and_then(|a| atoms.resolve(a)),
            ) else {
                return Some(sim_badarg(env, pc, reds, fname, arity));
            };
            let _ = sim_ctx.fabric.reset_link(&na, &nb);
            Ok(RawWord::atom(ATOM_OK))
        }
        ("set_link_delay", 3) => {
            let (Some(na), Some(nb), Some(delay)) = (
                env.regs[0].as_atom().and_then(|a| atoms.resolve(a)),
                env.regs[1].as_atom().and_then(|a| atoms.resolve(a)),
                env.regs[2].as_small().filter(|&d| d >= 0),
            ) else {
                return Some(sim_badarg(env, pc, reds, fname, arity));
            };
            sim_ctx.fabric.set_link_delay(&na, &nb, delay as u64, 0);
            Ok(RawWord::atom(ATOM_OK))
        }
        ("advance_time", 1) => {
            let Some(ms) = env.regs[0].as_small().filter(|&m| m >= 0) else {
                return Some(sim_badarg(env, pc, reds, fname, arity));
            };
            sim_ctx.fabric.request_advance_time(ms as u64);
            Ok(RawWord::atom(ATOM_OK))
        }
        ("inject_fs_fault", 3) => {
            let Some(node_str) = env.regs[0].as_atom().and_then(|a| atoms.resolve(a)) else {
                return Some(sim_badarg(env, pc, reds, fname, arity));
            };
            let Some(path_str) = read_utf8_arg(env.heap, env.regs[1]) else {
                return Some(sim_badarg(env, pc, reds, fname, arity));
            };
            let Some(fault_kind) = env.regs[2]
                .as_atom()
                .and_then(|a| atoms.resolve(a))
                .and_then(|s| FsFaultKind::parse(&s))
            else {
                return Some(sim_badarg(env, pc, reds, fname, arity));
            };
            if !sim_ctx
                .fabric
                .inject_fs_fault(&node_str, &path_str, fault_kind)
            {
                return Some(sim_badarg(env, pc, reds, fname, arity));
            }
            Ok(RawWord::atom(ATOM_OK))
        }
        ("check_fs_fault", 1) => {
            let Some(path_str) = read_utf8_arg(env.heap, env.regs[0]) else {
                return Some(sim_badarg(env, pc, reds, fname, arity));
            };
            match sim_ctx.fabric.check_fs_fault(sim_ctx.node_idx, &path_str) {
                Some(kind) => {
                    let fa = atoms.intern(kind.as_atom_str());
                    Ok(alloc_tuple_gc(
                        env,
                        &[RawWord::atom(ATOM_ERROR), RawWord::atom(fa)],
                    ))
                }
                None => Ok(RawWord::atom(ATOM_OK)),
            }
        }
        ("clear_fs_faults", 0) => {
            sim_ctx.fabric.clear_fs_faults();
            Ok(RawWord::atom(ATOM_OK))
        }
        _ => unreachable!(),
    })
}

fn sim_badarg(
    env: &mut InterpTurnEnv<'_, '_>,
    pc: usize,
    reds: u32,
    fname: &str,
    arity: u8,
) -> BifResult {
    let atoms = env.atoms.expect("atom table");
    let m = atoms.intern("dreamvm_sim");
    let f = atoms.intern(fname);
    let args: Vec<RawWord> = env.regs[..usize::from(arity)].to_vec();
    Err(raise_bif_error_with_frame(
        env,
        pc,
        reds,
        RawWord::atom(ATOM_BADARG),
        m,
        f,
        &args,
        None,
    ))
}

// ============================================================================
// Single-OS-Thread Multi-Node `MultiNodeSimCluster` (`1..=16` Isolated Nodes)
// ============================================================================

/// Summary returned after running [`MultiNodeSimCluster`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiNodeRunSummary {
    /// Total scheduler turns executed across all nodes.
    pub turns: usize,
    /// Number of `(node, scheduler)` context switches executed.
    pub schedule_switches: usize,
    /// Final virtual monotonic clock in milliseconds.
    pub virtual_ms: u64,
    /// Canonical 64-bit deterministic execution trace digest.
    pub trace_digest: u64,
    /// Total cross-node frames delivered and dropped on `SimNetFabric`.
    pub net_delivered_and_dropped: (u64, u64),
    /// Short bounded log of key schedule/fault milestones.
    pub causal_steps: Vec<String>,
}

/// Multi-node deterministic simulation cluster (`1..=16` isolated `SimCluster` nodes
/// stepped on a single OS thread, advancing virtual time by jumping to the next timer
/// epoch without real sleeping).
///
/// Cross-node distribution models sends to remote PIDs and `{RegName, Node}`,
/// links, process monitors (including `process_info(_, monitors)` target readback),
/// `exit/2` to remote PIDs, `monitor_node/2`, `net_kernel:monitor_nodes/1`, and
/// remote spawn requests. Sends and `exit/2` signals targeted at external process
/// aliases are not modelled by the simulator fabric and fold as no-ops.
pub struct MultiNodeSimCluster {
    pub master_seed: u64,
    pub rng: SimHierarchyRng,
    pub fabric: SimNetFabric,
    pub nodes: Vec<SimCluster>,
    pub node_names: Vec<String>,
    pub virtual_ms: u64,
    pub epoch: u64,
    pub burst_turns: usize,
    pub trace_digest: u64,
    pub schedule_switches: usize,
    pub causal_steps: Vec<String>,
    scheduled_faults: Vec<SimFaultEntry>,
    next_fault_cursor: usize,
}

impl MultiNodeSimCluster {
    /// Constructs an isolated multi-node simulation cluster (`1..=MAX_SIM_NODES` nodes,
    /// each with `schedulers_per_node` schedulers) driven on one OS thread.
    ///
    /// Node names normalize to their routing identity: an unqualified name
    /// gains the `@sim` domain. Two endpoints naming the same normalized
    /// identity would collapse into one routing key, so they are rejected.
    ///
    /// # Panics
    ///
    /// Panics if `node_names` is empty or exceeds [`MAX_SIM_NODES`], or if two
    /// names normalize to the same routing identity.
    #[must_use]
    pub fn new(node_names: &[&str], schedulers_per_node: usize, master_seed: u64) -> Self {
        assert!(
            !node_names.is_empty() && node_names.len() <= MAX_SIM_NODES,
            "MultiNodeSimCluster supports 1..={MAX_SIM_NODES} nodes, got {}",
            node_names.len()
        );
        let normalize = |raw_name: &str| {
            if raw_name.contains('@') {
                raw_name.to_owned()
            } else {
                format!("{raw_name}@sim")
            }
        };
        let mut seen = BTreeSet::new();
        for &raw_name in node_names {
            assert!(
                seen.insert(normalize(raw_name)),
                "duplicate node name {raw_name:?}: endpoints must have distinct routing identities"
            );
        }
        let rng = SimHierarchyRng::new(master_seed);
        let fabric = SimNetFabric::new(rng);
        let mut nodes = Vec::with_capacity(node_names.len());
        let mut names_vec = Vec::with_capacity(node_names.len());

        for (idx, &raw_name) in node_names.iter().enumerate() {
            let full_name = normalize(raw_name);
            let creation = (idx as u32) + 1;
            let atoms = Arc::new(AtomTable::with_bootstrap());
            let cs = Arc::new(CodeServer::new());
            let vm_id = VmIdentity::new(&atoms, &full_name, creation);
            cs.set_local_vm_identity(vm_id);

            let node_seed = rng.draw(idx as u64, SimStreamTag::ActorRng, 0);
            let sim = SimCluster::with_code_and_atoms(
                schedulers_per_node.max(1),
                node_seed,
                Arc::clone(&cs),
                Arc::clone(&atoms),
            );
            sim.dir.set_local_node_atom(atoms.intern(&full_name));
            sim.dir.causal_contexts.set_context_id_stream(
                dreamvm_core_actor::FIRST_CONTEXT_ID + idx as u64,
                node_names.len().max(1) as u64,
            );

            let code_view = sim.code_server_view();
            {
                let mut st = fabric.inner.lock().unwrap_or_else(|e| e.into_inner());
                st.endpoints.push(NodeEndpoint {
                    name: full_name.clone(),
                    creation,
                    atoms: Arc::clone(&atoms),
                    code_view: code_view.clone(),
                    dir: Arc::clone(&sim.dir),
                    watch_pid: sim.watch_fn(),
                });
            }

            let hooks = Arc::new(SimNodeHooks {
                node_idx: idx,
                code_view,
                fabric: Arc::downgrade(&fabric.inner),
            });
            sim.dir.set_subsystems(Some(hooks));

            nodes.push(sim);
            names_vec.push(full_name);
        }

        // Pre-populate peer `NodeIdentityTable` slots and initial mesh connectivity:
        {
            let mut st = fabric.inner.lock().unwrap_or_else(|e| e.into_inner());
            let count = st.endpoints.len();
            for i in 0..count {
                for j in 0..count {
                    if i != j {
                        let peer_name = st.endpoints[j].name.clone();
                        let peer_creation = st.endpoints[j].creation;
                        let _ = st.endpoints[i]
                            .code_view
                            .current()
                            .nodes
                            .intern(&peer_name, peer_creation);
                        if i < j {
                            st.last_connection_id += 1;
                            let connection_id = st.last_connection_id;
                            st.connected.insert((i, j), connection_id);
                        }
                    }
                }
            }
        }

        let mut trace_digest = 0xCBF2_9CE4_8422_2325_u64;
        mix_digest(&mut trace_digest, master_seed);
        mix_digest(&mut trace_digest, nodes.len() as u64);

        Self {
            master_seed,
            rng,
            fabric,
            nodes,
            node_names: names_vec,
            virtual_ms: 0,
            epoch: 0,
            burst_turns: 1,
            trace_digest,
            schedule_switches: 0,
            causal_steps: Vec::new(),
            scheduled_faults: Vec::new(),
            next_fault_cursor: 0,
        }
    }

    /// Registers a `.beam` module atomically across all simulated nodes in the cluster,
    /// running any `-on_load` hooks inside the active cluster simulation context before
    /// publishing exports on any node.
    ///
    /// If `.beam` decoding, module staging, or `-on_load` fails on any node, staged
    /// pending entries across all nodes are rolled back so no node publishes a partial
    /// installation.
    pub fn load_beam_on_all_nodes(&mut self, beam_bytes: &[u8]) -> Result<(), String> {
        let mut parsed = Vec::with_capacity(self.nodes.len());
        for (idx, sim) in self.nodes.iter().enumerate() {
            let module = dreamvm_core_code::beam_loader::load_beam_module_with(
                beam_bytes,
                &sim.atoms,
                sim.code_server.load_options(),
            )
            .map_err(|e| format!("node {} beam load error: {e:?}", self.node_names[idx]))?;
            parsed.push(module);
        }

        let mut staged: Vec<(usize, u32, Option<RawWord>)> = Vec::with_capacity(parsed.len());
        for (idx, module) in parsed.into_iter().enumerate() {
            match self.nodes[idx].stage_beam_pending(module) {
                Ok((mod_atom, owner_opt)) => staged.push((idx, mod_atom, owner_opt)),
                Err(err) => {
                    for (prev_idx, prev_atom, prev_owner) in staged {
                        self.nodes[prev_idx].abort_staged_on_load(prev_atom, prev_owner);
                    }
                    return Err(format!(
                        "node {} beam stage error: {err:?}",
                        self.node_names[idx]
                    ));
                }
            }
        }

        let owners: Vec<(usize, RawWord)> = staged
            .iter()
            .filter_map(|&(idx, _, owner)| owner.map(|pid| (idx, pid)))
            .collect();
        if !owners.is_empty() {
            let max_turns = 10_000usize.saturating_mul(self.nodes.len().max(1));
            self.drive_until_targets_complete(&owners, 4_000, max_turns);
        }

        let mut first_failure: Option<String> = None;
        for &(idx, _, owner_opt) in &staged {
            if let Some(owner_pid) = owner_opt
                && let Err(err) = self.nodes[idx].check_staged_on_load_outcome(owner_pid)
                && first_failure.is_none()
            {
                first_failure = Some(format!(
                    "node {} on_load failed: {err:?}",
                    self.node_names[idx]
                ));
            }
        }

        if let Some(err_msg) = first_failure {
            for (idx, mod_atom, owner_opt) in staged {
                self.nodes[idx].abort_staged_on_load(mod_atom, owner_opt);
            }
            return Err(err_msg);
        }

        for (idx, mod_atom, _) in &staged {
            if let Err(err) = self.nodes[*idx].commit_staged_on_load(*mod_atom) {
                for &(rem_idx, rem_atom, rem_owner) in staged.iter().skip(idx + 1) {
                    self.nodes[rem_idx].abort_staged_on_load(rem_atom, rem_owner);
                }
                return Err(format!(
                    "node {} on_load commit failed: {err:?}",
                    self.node_names[*idx]
                ));
            }
        }
        Ok(())
    }

    fn drive_until_targets_complete(
        &mut self,
        targets: &[(usize, RawWord)],
        reduction_budget: u32,
        max_turns: usize,
    ) {
        let _clock_guard = dreamvm_core_heap::clock::enter_virtual_clock_ns(
            self.virtual_ms.saturating_mul(1_000_000),
        );
        let mut turns = 0usize;
        let mut timer_advances = 0usize;
        let mut ready: Vec<(usize, usize)> = Vec::new();
        let mut last_picked: Option<(usize, usize)> = None;

        while turns < max_turns {
            self.apply_due_scheduled_faults(turns);

            let pending_adv = {
                let mut st = self.fabric.inner.lock().unwrap_or_else(|e| e.into_inner());
                let adv = st.pending_advance_ms;
                st.pending_advance_ms = 0;
                adv
            };
            if pending_adv > 0 {
                self.advance_virtual_clock_to(self.virtual_ms.saturating_add(pending_adv));
            }

            let _ = self
                .fabric
                .drain_due_frames(self.virtual_ms, &mut self.trace_digest);

            for _ in 0..4_096 {
                let mut any_progress = false;
                for sim in &mut self.nodes {
                    for shard in &mut sim.shards {
                        shard.drain_spawns_and_signals();
                    }
                    if sim.service_code_traps() {
                        any_progress = true;
                    }
                }
                self.drain_remote_process_exits();
                if !any_progress
                    && !self.nodes.iter().any(|sim| {
                        sim.shards
                            .iter()
                            .any(SchedulerShard::has_pending_inbox_work)
                    })
                {
                    break;
                }
            }

            if targets
                .iter()
                .all(|&(n_idx, pid)| self.nodes[n_idx].has_completed_record(pid))
            {
                break;
            }

            ready.clear();
            for (n_idx, sim) in self.nodes.iter().enumerate() {
                for (s_idx, shard) in sim.shards.iter().enumerate() {
                    if !shard.run_queue.is_empty() {
                        ready.push((n_idx, s_idx));
                    }
                }
            }

            if ready.is_empty() {
                if self.nodes.iter().any(|sim| {
                    sim.shards
                        .iter()
                        .any(SchedulerShard::has_pending_inbox_work)
                }) {
                    continue;
                }
                if timer_advances >= max_turns {
                    break;
                }
                let mut earliest: Option<u64> = self.fabric.earliest_delivery_ms();
                for sim in &self.nodes {
                    let shard_min = sim
                        .shards
                        .iter()
                        .filter_map(|s| s.timer_wheel.earliest_active_deadline())
                        .min();
                    for cand in [shard_min, sim.dir.earliest_bif_timer_deadline()]
                        .into_iter()
                        .flatten()
                    {
                        earliest = Some(earliest.map_or(cand, |cur| cur.min(cand)));
                    }
                }
                if earliest.is_none()
                    && let Some(f) = self.scheduled_faults.get(self.next_fault_cursor)
                    && f.step <= turns
                {
                    continue;
                }
                let Some(next_ms) = earliest else {
                    break;
                };
                timer_advances += 1;
                self.advance_virtual_clock_to(next_ms);
                continue;
            }

            self.epoch = self.epoch.wrapping_add(1);
            let draw = self.rng.draw(self.epoch, SimStreamTag::SchedChoice, 0);
            let (node_idx, sched_idx) = ready[(draw as usize) % ready.len()];

            if last_picked != Some((node_idx, sched_idx)) {
                if last_picked.is_some() {
                    self.schedule_switches += 1;
                }
                last_picked = Some((node_idx, sched_idx));
                if self.causal_steps.len() < 24 {
                    self.causal_steps.push(format!(
                        "turn {turns} (@{}ms): run {}[sched {sched_idx}]",
                        self.virtual_ms, self.node_names[node_idx]
                    ));
                }
            }

            let _sim_guard = enter_active_sim_ctx(node_idx, self.fabric.clone());
            dreamvm_core_heap::clock::set_virtual_clock_ns(
                self.virtual_ms.saturating_mul(1_000_000),
            );

            let burst_limit = self.burst_turns.min(max_turns - turns);
            for _ in 0..burst_limit {
                if self.nodes[node_idx].shards[sched_idx].run_queue.is_empty() {
                    break;
                }
                if self.step_turn_claiming_exit_watches(node_idx, sched_idx, reduction_budget) {
                    turns += 1;
                    mix_digest(&mut self.trace_digest, node_idx as u64);
                    mix_digest(&mut self.trace_digest, sched_idx as u64);
                    mix_digest(&mut self.trace_digest, self.virtual_ms);
                } else {
                    break;
                }
                self.nodes[node_idx].shards[sched_idx].drain_spawns_and_signals();
                if targets
                    .iter()
                    .all(|&(n_idx, pid)| self.nodes[n_idx].has_completed_record(pid))
                {
                    break;
                }
            }
        }
    }

    /// Schedules an ordered list of fault events to fire at their `step` index.
    pub fn set_scheduled_faults(&mut self, mut faults: Vec<SimFaultEntry>) {
        faults.sort_by_key(|f| f.step);
        self.scheduled_faults = faults;
        self.next_fault_cursor = 0;
    }

    /// Sets the preemption-coalescing burst size (`1` = finest per-turn interleaving).
    pub fn set_burst_turns(&mut self, burst_turns: usize) {
        self.burst_turns = burst_turns.max(1);
    }

    /// Resolves a node index by exact identity or `@sim`-normalized short name.
    #[must_use]
    pub fn node_index(&self, name: &str) -> Option<usize> {
        let normalized = normalize_sim_control_node_name(name);
        self.node_names
            .iter()
            .position(|n| n == normalized.as_ref())
    }

    fn apply_due_scheduled_faults(&mut self, current_step: usize) {
        while let Some(fault) = self.scheduled_faults.get(self.next_fault_cursor).cloned() {
            if fault.step > current_step {
                break;
            }
            self.next_fault_cursor += 1;
            self.apply_fault_entry(&fault);
        }
    }

    /// Applies one [`SimFaultEntry`] directly to the cluster and records a causal step.
    ///
    /// Returns whether the fault changed the simulation. A fault naming an unknown node,
    /// pairing a node with itself, resetting a link with no live connection, or carrying an
    /// unknown kind changes nothing; its causal step says it was ignored instead of
    /// claiming the requested change. Logged parameters are the effective ones.
    pub fn apply_fault_entry(&mut self, fault: &SimFaultEntry) -> bool {
        let na = normalize_sim_control_node_name(&fault.node_a).into_owned();
        let nb = normalize_sim_control_node_name(&fault.node_b).into_owned();
        let (applied, what) = match fault.kind.as_str() {
            "partition" => (
                self.fabric.partition(&[na.as_str()], &[nb.as_str()], false),
                format!("partition({na} <-> {nb})"),
            ),
            "asymmetric_partition" => (
                self.fabric.partition(&[na.as_str()], &[nb.as_str()], true),
                format!("asymmetric_partition({na} -> {nb})"),
            ),
            "heal_network" => (self.fabric.heal_network(), "heal_network()".to_owned()),
            "reset_link" => (
                self.fabric.reset_link(&na, &nb),
                format!("reset_link({na}, {nb})"),
            ),
            "link_delay" => (
                self.fabric.set_link_delay(&na, &nb, fault.param, 0),
                format!("set_link_delay({na} -> {nb}, {}ms)", fault.param),
            ),
            "drop_rate" => {
                let bps = u16::try_from(fault.param).map_or(10_000, |bps| bps.min(10_000));
                (
                    self.fabric.set_drop_rate_bps(&na, &nb, bps),
                    format!("set_drop_rate({na} -> {nb}, {bps} bps)"),
                )
            }
            "fs_fault" => match FsFaultKind::parse(&fault.detail) {
                Some(kind) => (
                    self.fabric.inject_fs_fault(&na, &fault.node_b, kind),
                    format!(
                        "inject_fs_fault({na}, {:?}, {})",
                        fault.node_b, fault.detail
                    ),
                ),
                None => (
                    false,
                    format!(
                        "inject_fs_fault({na}, {:?}, {}) with an unknown fault kind",
                        fault.node_b, fault.detail
                    ),
                ),
            },
            "advance_time" => {
                self.advance_virtual_clock_to(self.virtual_ms.saturating_add(fault.param));
                (true, format!("advance_time(+{}ms)", fault.param))
            }
            other => (false, format!("unknown fault kind {other:?}")),
        };
        let outcome = if applied {
            ""
        } else {
            " ignored: changed nothing"
        };
        self.record_step(format!("step {}: {what}{outcome}", fault.step));
        applied
    }

    fn record_step(&mut self, msg: String) {
        if self.causal_steps.len() < 32 {
            self.causal_steps.push(msg);
        }
    }

    /// Jumps virtual time to `target_ms` across all `M` nodes without real sleeping, then
    /// services what falls due: in-flight `SimNetFabric` frames, each node's BIF timers,
    /// and every shard's `LocalTimerWheel` epochs. Work scales with the nodes, shards,
    /// and timers actually due, not with elapsed virtual time.
    pub fn advance_virtual_clock_to(&mut self, target_ms: u64) {
        let next_ms = target_ms.max(self.virtual_ms);
        self.virtual_ms = next_ms;
        dreamvm_core_heap::clock::set_virtual_clock_ns(next_ms.saturating_mul(1_000_000));
        mix_digest(&mut self.trace_digest, 0x714E_AD7A);
        mix_digest(&mut self.trace_digest, next_ms);

        let _ = self
            .fabric
            .drain_due_frames(next_ms, &mut self.trace_digest);
        for sim in &mut self.nodes {
            sim.virtual_ms = next_ms;
            sim.wake_epochs_ms.push(next_ms);
            let _ = sim.dir.advance_bif_timers_to(next_ms);
            for shard in &mut sim.shards {
                shard.advance_timers_to(next_ms);
            }
        }
    }

    /// The exit watches and exit records every node holds, as one number each: it grows
    /// by one for each watch installed and stays put when a watched process exits and
    /// its watch becomes a record.
    fn exit_watch_totals(&self) -> Vec<usize> {
        self.nodes
            .iter()
            .map(|sim| {
                let (watched, completed) = sim.result_watch_and_completed_counts();
                watched + completed
            })
            .collect()
    }

    /// Runs one turn of `(node_idx, sched_idx)`, then settles who owns the exit watches
    /// that turn's monitors, links and remote spawns requested.
    fn step_turn_claiming_exit_watches(
        &mut self,
        node_idx: usize,
        sched_idx: usize,
        reduction_budget: u32,
    ) -> bool {
        let before = self.exit_watch_totals();
        let stepped =
            self.nodes[node_idx].shards[sched_idx].step_one_turn_with(reduction_budget, None);
        self.claim_new_exit_watches(&before);
        stepped
    }

    /// Takes ownership of the exit watches requested since `before` that were new to
    /// their node: a watch a host already held stays the host's, and so does its record.
    /// A node counts as the fabric's only when its watch total grew by exactly the
    /// number of distinct unowned pids requested on it; any other change leaves those
    /// watches to their holder rather than risk dropping a host's record.
    fn claim_new_exit_watches(&mut self, before: &[usize]) {
        let mut st = self.fabric.inner.lock().unwrap_or_else(|e| e.into_inner());
        if st.watch_requests.is_empty() {
            return;
        }
        let requests = core::mem::take(&mut st.watch_requests);
        let after = self.exit_watch_totals();
        for node in 0..self.nodes.len() {
            let fresh: BTreeSet<u64> = requests
                .iter()
                .filter(|&&(n, pid)| n == node && !st.owned_exit_watches.contains(&(n, pid)))
                .map(|&(_, pid)| pid)
                .collect();
            if !fresh.is_empty() && after[node] == before[node] + fresh.len() {
                st.owned_exit_watches
                    .extend(fresh.into_iter().map(|pid| (node, pid)));
            }
        }
    }

    /// Rewinds the fabric to `snap` and retires the exit watches it took after the
    /// checkpoint, so a rewind leaves no watch or record the checkpoint never had.
    pub(crate) fn restore_fabric_snapshot(&mut self, snap: &FabricSnapshot) {
        for (node_idx, pid) in self.fabric.restore_snapshot(snap) {
            self.nodes[node_idx].discard_completed_record(RawWord(pid));
        }
    }

    /// Retires the exit watch and any exit record the fabric owns for each process that
    /// no monitor or link refers to any longer (demonitored, unlinked, completed or cut
    /// by a disconnect), so a relationship that ended leaves no record behind.
    fn release_unreferenced_exit_watches(&mut self) {
        let released: Vec<(usize, u64)> = {
            let mut st = self.fabric.inner.lock().unwrap_or_else(|e| e.into_inner());
            if st.owned_exit_watches.is_empty() {
                return;
            }
            let mut referenced = BTreeSet::new();
            for mon in &st.proc_monitors {
                if let Some(pid) = mon.target_pid {
                    referenced.insert((mon.target_node, pid.0));
                }
            }
            for lnk in &st.proc_links {
                referenced.insert((lnk.node_a, lnk.pid_a.0));
                referenced.insert((lnk.node_b, lnk.pid_b.0));
            }
            let free: Vec<_> = st
                .owned_exit_watches
                .iter()
                .filter(|watch| !referenced.contains(watch))
                .copied()
                .collect();
            for watch in &free {
                st.owned_exit_watches.remove(watch);
            }
            free
        };
        for (node_idx, pid) in released {
            self.nodes[node_idx].discard_completed_record(RawWord(pid));
        }
    }

    fn drain_remote_process_exits(&mut self) {
        // Check if any monitored or linked remote process on any node has exited:
        let mut dead_mons = Vec::new();
        let mut dead_links: Vec<(usize, RawWord, Vec<u8>, usize, RawWord)> = Vec::new();
        {
            let mut st = self.fabric.inner.lock().unwrap_or_else(|e| e.into_inner());
            let prev_mons = core::mem::take(&mut st.proc_monitors);
            let mut keep_mons = Vec::with_capacity(prev_mons.len());
            for mon in prev_mons {
                let alive = mon
                    .target_pid
                    .is_some_and(|p| st.endpoints[mon.target_node].dir.is_alive(p));
                if alive {
                    keep_mons.push(mon);
                } else {
                    dead_mons.push(mon);
                }
            }
            st.proc_monitors = keep_mons;

            let prev_links = core::mem::take(&mut st.proc_links);
            let mut keep_links = Vec::with_capacity(prev_links.len());
            for lnk in prev_links {
                let alive_a = st.endpoints[lnk.node_a].dir.is_alive(lnk.pid_a);
                let alive_b = st.endpoints[lnk.node_b].dir.is_alive(lnk.pid_b);
                if alive_a && alive_b {
                    keep_links.push(lnk);
                } else if !alive_b && alive_a {
                    dead_links.push((lnk.node_b, lnk.pid_b, lnk.pid_b_etf, lnk.node_a, lnk.pid_a));
                } else if !alive_a && alive_b {
                    dead_links.push((lnk.node_a, lnk.pid_a, lnk.pid_a_etf, lnk.node_b, lnk.pid_b));
                }
            }
            st.proc_links = keep_links;
        }
        for mon in dead_mons {
            let exit_reason_etf = mon.target_pid.and_then(|tp| {
                let target_sim = &self.nodes[mon.target_node];
                let rec = target_sim.completed_record(tp)?;
                let mut temp = RegionOwner::with_capacity(32, 4);
                let rw = rec.exit_reason.materialize_into(&mut temp);
                let vm_id = target_sim.code_server.local_vm_identity();
                encode_word_on_owner(
                    &temp,
                    rw,
                    &target_sim.atoms,
                    &target_sim.code_server.nodes,
                    &vm_id,
                )
            });
            let obs_sim = &self.nodes[mon.watcher_node];
            let reason = exit_reason_etf
                .and_then(|bytes| {
                    decode_etf_on_endpoint(&obs_sim.atoms, &obs_sim.code_server, &bytes)
                })
                .unwrap_or_else(|| {
                    DetachedTerm::immediate(RawWord::atom(obs_sim.atoms.intern("noproc")))
                });
            deliver_remote_down(
                &obs_sim.atoms,
                &obs_sim.code_server,
                &obs_sim.dir,
                &mon,
                reason,
            );
        }
        for (dead_node, dead_pid, dead_pid_etf, surv_node, surv_pid) in dead_links {
            let Some((num, ser)) = dead_pid.local_pid_numbers() else {
                continue;
            };
            let dead_sim = &self.nodes[dead_node];
            let exit_reason_etf = dead_sim.completed_record(dead_pid).and_then(|rec| {
                let mut temp = RegionOwner::with_capacity(32, 4);
                let rw = rec.exit_reason.materialize_into(&mut temp);
                let vm_id = dead_sim.code_server.local_vm_identity();
                encode_word_on_owner(
                    &temp,
                    rw,
                    &dead_sim.atoms,
                    &dead_sim.code_server.nodes,
                    &vm_id,
                )
            });
            let surv_sim = &self.nodes[surv_node];
            let Some(sender_det) =
                decode_etf_on_endpoint(&surv_sim.atoms, &surv_sim.code_server, &dead_pid_etf)
            else {
                continue;
            };
            let reason_det = exit_reason_etf
                .and_then(|bytes| {
                    decode_etf_on_endpoint(&surv_sim.atoms, &surv_sim.code_server, &bytes)
                })
                .unwrap_or_else(|| {
                    DetachedTerm::immediate(RawWord::atom(surv_sim.atoms.intern("noproc")))
                });
            let (dead_name, dead_creation) = {
                let st = self.fabric.inner.lock().unwrap_or_else(|e| e.into_inner());
                (
                    st.endpoints[dead_node].name.clone(),
                    st.endpoints[dead_node].creation,
                )
            };
            let dead_slot = surv_sim.code_server.nodes.intern(&dead_name, dead_creation);
            let packed = (u64::from(ser) << 32) | u64::from(num);
            let _ = surv_sim.dir.send_signal(
                surv_pid,
                SignalEnvelope::RemoteExit {
                    link: RemoteLink {
                        slot: dead_slot,
                        id_serial: packed,
                    },
                    sender: sender_det,
                    reason: reason_det,
                    linked: true,
                },
            );
        }
        self.release_unreferenced_exit_watches();
    }

    /// Runs the multi-node simulated cluster until all nodes & in-flight `SimNetFabric`
    /// channels reach quiescence (or `max_turns` elapses).
    pub fn run_until_quiescent(
        &mut self,
        reduction_budget: u32,
        max_turns: usize,
    ) -> MultiNodeRunSummary {
        let _clock_guard = dreamvm_core_heap::clock::enter_virtual_clock_ns(
            self.virtual_ms.saturating_mul(1_000_000),
        );
        let mut turns = 0usize;
        let mut timer_advances = 0usize;
        let mut ready: Vec<(usize, usize)> = Vec::new();
        let mut last_picked: Option<(usize, usize)> = None;

        while turns < max_turns {
            self.apply_due_scheduled_faults(turns);

            // Honor any programmatic `dreamvm_sim:advance_time/1` request queued by BEAM:
            let pending_adv = {
                let mut st = self.fabric.inner.lock().unwrap_or_else(|e| e.into_inner());
                let adv = st.pending_advance_ms;
                st.pending_advance_ms = 0;
                adv
            };
            if pending_adv > 0 {
                self.advance_virtual_clock_to(self.virtual_ms.saturating_add(pending_adv));
            }

            let _ = self
                .fabric
                .drain_due_frames(self.virtual_ms, &mut self.trace_digest);

            for _ in 0..4_096 {
                let mut any_progress = false;
                for sim in &mut self.nodes {
                    for shard in &mut sim.shards {
                        shard.drain_spawns_and_signals();
                    }
                    if sim.service_code_traps() {
                        any_progress = true;
                    }
                }
                self.drain_remote_process_exits();
                if !any_progress
                    && !self.nodes.iter().any(|sim| {
                        sim.shards
                            .iter()
                            .any(SchedulerShard::has_pending_inbox_work)
                    })
                {
                    break;
                }
            }

            ready.clear();
            for (n_idx, sim) in self.nodes.iter().enumerate() {
                for (s_idx, shard) in sim.shards.iter().enumerate() {
                    if !shard.run_queue.is_empty() {
                        ready.push((n_idx, s_idx));
                    }
                }
            }

            if ready.is_empty() {
                if self.nodes.iter().any(|sim| {
                    sim.shards
                        .iter()
                        .any(SchedulerShard::has_pending_inbox_work)
                }) {
                    continue;
                }
                if timer_advances >= max_turns {
                    break;
                }
                let mut earliest: Option<u64> = self.fabric.earliest_delivery_ms();
                for sim in &self.nodes {
                    let shard_min = sim
                        .shards
                        .iter()
                        .filter_map(|s| s.timer_wheel.earliest_active_deadline())
                        .min();
                    for cand in [shard_min, sim.dir.earliest_bif_timer_deadline()]
                        .into_iter()
                        .flatten()
                    {
                        earliest = Some(earliest.map_or(cand, |cur| cur.min(cand)));
                    }
                }
                // Also check if a scheduled fault sits further ahead even while idle:
                if earliest.is_none()
                    && let Some(f) = self.scheduled_faults.get(self.next_fault_cursor)
                    && f.step <= turns
                {
                    continue;
                }
                let Some(next_ms) = earliest else {
                    break;
                };
                timer_advances += 1;
                self.advance_virtual_clock_to(next_ms);
                continue;
            }

            self.epoch = self.epoch.wrapping_add(1);
            let draw = self.rng.draw(self.epoch, SimStreamTag::SchedChoice, 0);
            let (node_idx, sched_idx) = ready[(draw as usize) % ready.len()];

            if last_picked != Some((node_idx, sched_idx)) {
                if last_picked.is_some() {
                    self.schedule_switches += 1;
                }
                last_picked = Some((node_idx, sched_idx));
                if self.causal_steps.len() < 24 {
                    self.causal_steps.push(format!(
                        "turn {turns} (@{}ms): run {}[sched {sched_idx}]",
                        self.virtual_ms, self.node_names[node_idx]
                    ));
                }
            }

            let _sim_guard = enter_active_sim_ctx(node_idx, self.fabric.clone());
            dreamvm_core_heap::clock::set_virtual_clock_ns(
                self.virtual_ms.saturating_mul(1_000_000),
            );

            let burst_limit = self.burst_turns.min(max_turns - turns);
            for _ in 0..burst_limit {
                if self.nodes[node_idx].shards[sched_idx].run_queue.is_empty() {
                    break;
                }
                if self.step_turn_claiming_exit_watches(node_idx, sched_idx, reduction_budget) {
                    turns += 1;
                    mix_digest(&mut self.trace_digest, node_idx as u64);
                    mix_digest(&mut self.trace_digest, sched_idx as u64);
                    mix_digest(&mut self.trace_digest, self.virtual_ms);
                } else {
                    break;
                }
                // Drain local spawns/signals inside burst so intra-burst wakeups stay responsive:
                self.nodes[node_idx].shards[sched_idx].drain_spawns_and_signals();
            }
        }

        MultiNodeRunSummary {
            turns,
            schedule_switches: self.schedule_switches,
            virtual_ms: self.virtual_ms,
            trace_digest: self.trace_digest,
            net_delivered_and_dropped: self.fabric.stats(),
            causal_steps: self.causal_steps.clone(),
        }
    }

    pub(crate) fn fault_cursor(&self) -> usize {
        self.next_fault_cursor
    }

    pub(crate) fn set_fault_cursor(&mut self, cursor: usize) {
        self.next_fault_cursor = cursor;
    }

    /// Steps the simulation forward by at most ONE actor turn, scheduling exactly as
    /// [`Self::run_until_quiescent`] does: a scheduler is chosen once per burst of
    /// [`Self::set_burst_turns`] turns, and the turns after the first continue on it
    /// without servicing faults, timers or the fabric in between.
    ///
    /// `idle_advance_limit` bounds the virtual-clock advances spent waiting for work
    /// that never becomes runnable; running out is [`ReplayStep::IdleLimit`], distinct
    /// from the quiescence [`ReplayStep::Quiescent`] reports.
    pub(crate) fn step_single_turn_for_replay(
        &mut self,
        current_turn: usize,
        reduction_budget: u32,
        pick: &mut ReplayPick,
        permute_choice: bool,
        idle_advance_limit: usize,
    ) -> ReplayStep {
        let _clock_guard = dreamvm_core_heap::clock::enter_virtual_clock_ns(
            self.virtual_ms.saturating_mul(1_000_000),
        );
        // A permutation request ends the burst: the scheduler choice below is then made
        // afresh and permuted, so the counterfactual is honoured mid-burst too.
        if pick.burst_left > 0
            && !permute_choice
            && let Some((node_idx, sched_idx)) = pick.last
            && !self.nodes[node_idx].shards[sched_idx].run_queue.is_empty()
        {
            pick.burst_left -= 1;
            if let Some(ran) = self.run_replay_turn(node_idx, sched_idx, reduction_budget) {
                return ran;
            }
        }
        pick.burst_left = 0;

        let mut timer_advances = 0usize;
        let mut ready: Vec<(usize, usize)> = Vec::new();

        loop {
            self.apply_due_scheduled_faults(current_turn);

            let pending_adv = {
                let mut st = self.fabric.inner.lock().unwrap_or_else(|e| e.into_inner());
                let adv = st.pending_advance_ms;
                st.pending_advance_ms = 0;
                adv
            };
            if pending_adv > 0 {
                self.advance_virtual_clock_to(self.virtual_ms.saturating_add(pending_adv));
            }

            let _ = self
                .fabric
                .drain_due_frames(self.virtual_ms, &mut self.trace_digest);

            for _ in 0..4_096 {
                let mut any_progress = false;
                for sim in &mut self.nodes {
                    for shard in &mut sim.shards {
                        shard.drain_spawns_and_signals();
                    }
                    if sim.service_code_traps() {
                        any_progress = true;
                    }
                }
                self.drain_remote_process_exits();
                if !any_progress
                    && !self.nodes.iter().any(|sim| {
                        sim.shards
                            .iter()
                            .any(SchedulerShard::has_pending_inbox_work)
                    })
                {
                    break;
                }
            }

            ready.clear();
            for (n_idx, sim) in self.nodes.iter().enumerate() {
                for (s_idx, shard) in sim.shards.iter().enumerate() {
                    if !shard.run_queue.is_empty() {
                        ready.push((n_idx, s_idx));
                    }
                }
            }

            if ready.is_empty() {
                if self.nodes.iter().any(|sim| {
                    sim.shards
                        .iter()
                        .any(SchedulerShard::has_pending_inbox_work)
                }) {
                    continue;
                }
                let mut earliest: Option<u64> = self.fabric.earliest_delivery_ms();
                for sim in &self.nodes {
                    let shard_min = sim
                        .shards
                        .iter()
                        .filter_map(|s| s.timer_wheel.earliest_active_deadline())
                        .min();
                    for cand in [shard_min, sim.dir.earliest_bif_timer_deadline()]
                        .into_iter()
                        .flatten()
                    {
                        earliest = Some(earliest.map_or(cand, |cur| cur.min(cand)));
                    }
                }
                if earliest.is_none()
                    && let Some(f) = self.scheduled_faults.get(self.next_fault_cursor)
                    && f.step <= current_turn
                {
                    continue;
                }
                let Some(next_ms) = earliest else {
                    return ReplayStep::Quiescent;
                };
                if timer_advances >= idle_advance_limit {
                    return ReplayStep::IdleLimit;
                }
                timer_advances += 1;
                self.advance_virtual_clock_to(next_ms);
                continue;
            }

            self.epoch = self.epoch.wrapping_add(1);
            let draw = self.rng.draw(self.epoch, SimStreamTag::SchedChoice, 0);
            let mut pick_idx = (draw as usize) % ready.len();
            if permute_choice && ready.len() >= 2 {
                pick_idx = (pick_idx + 1) % ready.len();
            }
            let (node_idx, sched_idx) = ready[pick_idx];
            if permute_choice && self.nodes[node_idx].shards[sched_idx].run_queue.len() >= 2 {
                self.nodes[node_idx].shards[sched_idx]
                    .run_queue
                    .rotate_left(1);
            }

            if pick.last != Some((node_idx, sched_idx)) {
                if pick.last.is_some() {
                    self.schedule_switches += 1;
                }
                pick.last = Some((node_idx, sched_idx));
                if self.causal_steps.len() < 24 {
                    self.causal_steps.push(format!(
                        "turn {current_turn} (@{}ms): run {}[sched {sched_idx}]",
                        self.virtual_ms, self.node_names[node_idx]
                    ));
                }
            }
            pick.burst_left = self.burst_turns.saturating_sub(1);
            if let Some(ran) = self.run_replay_turn(node_idx, sched_idx, reduction_budget) {
                return ran;
            }
            // The dispatch ran no turn (the queued slot was stale or not runnable). Like
            // the bulk driver, choose again among the shards that still have work rather
            // than reporting quiescence while one of them is runnable.
            pick.burst_left = 0;
        }
    }

    /// Runs the next turn of `(node_idx, sched_idx)` for [`Self::step_single_turn_for_replay`].
    /// `None` means the dispatch ran no turn: it consumed a queue entry that held no
    /// runnable process, or the queue was empty.
    fn run_replay_turn(
        &mut self,
        node_idx: usize,
        sched_idx: usize,
        reduction_budget: u32,
    ) -> Option<ReplayStep> {
        let front_slot = self.nodes[node_idx].shards[sched_idx]
            .run_queue
            .front()
            .copied()?;
        let (actor_pid, entry_mfa) = {
            let sim = &self.nodes[node_idx];
            match sim.shards[sched_idx]
                .slots
                .get(front_slot as usize)
                .and_then(|o| o.as_ref())
            {
                Some(a) => {
                    let mfa_opt =
                        if let dreamvm_core_actor::ExecutionHome::Beam(ref beam) = a.exec.home {
                            let m = sim
                                .code_server
                                .get_by_id(beam.active_mod_id)
                                .unwrap_or(&beam.module);
                            m.function_containing_pc(a.hot.pc).map(|f| {
                                format!(
                                    "{}:{}/{}",
                                    sim.atoms.resolve(m.name_atom).unwrap_or_default(),
                                    sim.atoms.resolve(f.fun_atom).unwrap_or_default(),
                                    f.arity
                                )
                            })
                        } else {
                            None
                        };
                    (a.hot.pid, mfa_opt)
                }
                None => (RawWord::NIL, None),
            }
        };

        let _sim_guard = enter_active_sim_ctx(node_idx, self.fabric.clone());
        dreamvm_core_heap::clock::set_virtual_clock_ns(self.virtual_ms.saturating_mul(1_000_000));
        if !self.step_turn_claiming_exit_watches(node_idx, sched_idx, reduction_budget) {
            return None;
        }
        mix_digest(&mut self.trace_digest, node_idx as u64);
        mix_digest(&mut self.trace_digest, sched_idx as u64);
        mix_digest(&mut self.trace_digest, self.virtual_ms);
        self.nodes[node_idx].shards[sched_idx].drain_spawns_and_signals();
        Some(ReplayStep::Ran {
            node_idx,
            sched_idx,
            actor_pid,
            entry_mfa,
        })
    }
}

/// Scheduler choice carried between [`MultiNodeSimCluster::step_single_turn_for_replay`]
/// calls: the scheduler last picked and how many turns remain in its burst.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ReplayPick {
    pub last: Option<(usize, usize)>,
    pub burst_left: usize,
}

/// Result of one [`MultiNodeSimCluster::step_single_turn_for_replay`] call.
#[derive(Debug)]
pub(crate) enum ReplayStep {
    /// One actor turn ran.
    Ran {
        node_idx: usize,
        sched_idx: usize,
        actor_pid: RawWord,
        entry_mfa: Option<String>,
    },
    /// No runnable work, pending delivery, or timer remains.
    Quiescent,
    /// Only timers and deliveries that never produced runnable work were left, and the
    /// idle-advance limit ran out before the cluster went quiet.
    IdleLimit,
}

// ============================================================================
// Zeller `ddmin` Fault Shrinker & Preemption-Coalescing Schedule Minimizer
// ============================================================================

/// How a simulated scenario failed. [`shrink_sim_counterexample`] keeps a
/// smaller candidate only when it fails the same way as the original run.
///
/// Each failure is identified by stable names only (an atom tag, a function),
/// never by run-specific payloads such as pids, counts, or timestamps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SimFailureKind {
    /// The scenario's code could not be loaded.
    LoadFailed,
    /// The entry process exited with an uncaught exception.
    UncaughtException {
        /// `error`, `exit`, or `throw`.
        class: String,
        /// The reason's atom, or the first atom of a tagged reason tuple.
        tag: String,
        /// `Module:Function/Arity` of the frame that raised it, when known.
        location: String,
    },
    /// The entry point returned `{error, Reason}`.
    InvariantFailed {
        /// `Reason`'s atom, or the first atom of a tagged `Reason` tuple.
        tag: String,
    },
    /// The entry point did not finish within the turn horizon.
    Incomplete,
    /// A process crash was recorded as an incident.
    Incident {
        /// The incident's reason-class and stack-spine fingerprint.
        fingerprint: u64,
    },
}

/// Renders a detached term as Erlang term text on one line, as `~p` prints it.
/// The printer emits Latin-1 bytes, so `{boom,[233]}` renders as `{boom,"é"}`.
/// Falls back to Rust debug text only if rendering fails.
#[must_use]
pub fn erlang_text(term: &DetachedTerm, atoms: &AtomTable) -> String {
    term.with_read(|read, root| {
        dreamvm_core_heap::term_printer::render_term(read, atoms, None, root.raw(), i64::MAX, None)
            .ok()
            .map(|bytes| bytes.iter().map(|&b| char::from(b)).collect())
    })
    .unwrap_or_else(|| format!("{term:?}"))
}

impl SimFailureKind {
    /// The failure an entry point's `{error, Reason}` return value describes.
    ///
    /// Uses the atom tag (or leading tuple atom) when present; for non-atom
    /// reasons such as `{error, 42}` or `{error, <<"bad">>}`, falls back to the
    /// rendered Erlang term text so distinct failures never collapse onto an
    /// empty tag during shrinking.
    #[must_use]
    pub fn invariant(ret: &DetachedTerm, atoms: &AtomTable) -> Self {
        Self::InvariantFailed {
            tag: ret
                .with_read(|read, root| {
                    read.tuple_element_1based(root, 2).map(|reason| {
                        let tag = term_tag(read, reason, atoms);
                        if !tag.is_empty() {
                            return tag;
                        }
                        dreamvm_core_heap::term_printer::render_term(
                            read,
                            atoms,
                            None,
                            reason.raw(),
                            256,
                            None,
                        )
                        .ok()
                        .map(|bytes| bytes.iter().map(|&b| char::from(b)).collect())
                        .unwrap_or_else(|| format!("{:?}", reason.raw()))
                    })
                })
                .unwrap_or_default(),
        }
    }

    /// The failure an uncaught exception of `class` with `reason` describes;
    /// `exit_reason` is the process's `{Reason, Stacktrace}` exit value.
    #[must_use]
    pub fn uncaught(
        class: u32,
        reason: &DetachedTerm,
        exit_reason: &DetachedTerm,
        atoms: &AtomTable,
    ) -> Self {
        Self::UncaughtException {
            class: atoms.resolve(class).unwrap_or_default(),
            tag: reason.with_read(|read, root| term_tag(read, root, atoms)),
            location: exit_reason
                .with_read(|read, root| {
                    let (frame, _) = read.as_cons(read.tuple_element_1based(root, 2)?)?;
                    let name = |i| {
                        read.tuple_element_1based(frame, i)?
                            .as_atom()
                            .and_then(|a| atoms.resolve(a))
                    };
                    let arity = read.tuple_element_1based(frame, 3)?;
                    let arity = arity.as_small().or_else(|| {
                        let mut count = 0;
                        let mut cell = arity;
                        while let Some((_, tail)) = read.as_cons(cell) {
                            count += 1;
                            cell = tail;
                        }
                        Some(count)
                    })?;
                    Some(format!("{}:{}/{arity}", name(1)?, name(2)?))
                })
                .unwrap_or_default(),
        }
    }
}

/// An atom's name, or the name of a tuple's leading atom, else empty.
fn term_tag<'turn>(
    read: &dreamvm_core_heap::region::TurnRead<'_, 'turn>,
    word: dreamvm_core_word::BrandWord<'turn>,
    atoms: &AtomTable,
) -> String {
    word.as_atom()
        .or_else(|| read.tuple_element_1based(word, 1)?.as_atom())
        .and_then(|atom| atoms.resolve(atom))
        .unwrap_or_default()
}

/// Outcome of one candidate evaluation during [`shrink_sim_counterexample`].
#[derive(Clone, Debug)]
pub struct SimProbeFailure {
    pub kind: SimFailureKind,
    pub failure_reason: String,
    pub summary: MultiNodeRunSummary,
}

/// Reduces a failing multi-node simulation schedule via:
/// 1. **Fault-Event Delta Debugging (`ddmin`)**: binary-searches `initial_faults` to find a
///    1-minimal fault subset reproducing the failure;
/// 2. **Turn-Horizon Prefix Truncation**: binary-searches `max_turns` to the shortest failing prefix;
/// 3. **Schedule-Switch Coalescing**: tests larger `burst_turns` (`[16, 8, 4, 2]`) to collapse
///    interleaving switches down to a minimal human-readable counterexample.
///
/// Every phase keeps a candidate only when it fails with the original run's
/// [`SimFailureKind`]: a horizon too short for the entry point to finish is a
/// different failure, not a smaller reproducer of the original one.
#[allow(clippy::too_many_arguments)]
pub fn shrink_sim_counterexample<F>(
    scenario: &str,
    master_seed: u64,
    node_names: &[&str],
    schedulers_per_node: usize,
    reduction_budget: u32,
    initial_max_turns: usize,
    initial_faults: &[SimFaultEntry],
    mut run_probe: F,
) -> Option<SimCounterexampleArtifact>
where
    F: FnMut(&[SimFaultEntry], usize, usize) -> Option<SimProbeFailure>,
{
    let initial_failure = run_probe(initial_faults, initial_max_turns, 1)?;
    Some(shrink_sim_counterexample_with_initial(
        scenario,
        master_seed,
        node_names,
        schedulers_per_node,
        reduction_budget,
        initial_max_turns,
        initial_faults,
        initial_failure,
        run_probe,
    ))
}

/// Same shrinking pipeline as [`shrink_sim_counterexample`], reusing an already
/// observed `initial_failure` instead of redundantly re-running the unshrunk
/// failing schedule first.
#[allow(clippy::too_many_arguments)]
pub fn shrink_sim_counterexample_with_initial<F>(
    scenario: &str,
    master_seed: u64,
    node_names: &[&str],
    schedulers_per_node: usize,
    reduction_budget: u32,
    initial_max_turns: usize,
    initial_faults: &[SimFaultEntry],
    mut best_failure: SimProbeFailure,
    mut run_probe: F,
) -> SimCounterexampleArtifact
where
    F: FnMut(&[SimFaultEntry], usize, usize) -> Option<SimProbeFailure>,
{
    let kind = best_failure.kind.clone();
    let mut run_probe = |faults: &[SimFaultEntry], max_turns, burst| {
        run_probe(faults, max_turns, burst).filter(|failure| failure.kind == kind)
    };
    let mut best_faults: Vec<SimFaultEntry> = initial_faults.to_vec();

    // Phase 1: Zeller's `ddmin` over `best_faults`:
    if !best_faults.is_empty() {
        // First check if 0 faults already fails!
        if let Some(zero_fail) = run_probe(&[], initial_max_turns, 1) {
            best_faults.clear();
            best_failure = zero_fail;
        } else {
            let mut n = 2usize;
            while best_faults.len() >= 2 {
                let len = best_faults.len();
                let chunks = n.min(len);
                let mut reduced = false;

                // Try `subset` (single chunk) first when `chunks >= 2`:
                for i in 0..chunks {
                    let start = (i * len) / chunks;
                    let end = ((i + 1) * len) / chunks;
                    let subset = best_faults[start..end].to_vec();
                    if !subset.is_empty()
                        && subset.len() < len
                        && let Some(fail) = run_probe(&subset, initial_max_turns, 1)
                    {
                        best_faults = subset;
                        best_failure = fail;
                        n = 2;
                        reduced = true;
                        break;
                    }
                }
                if reduced {
                    continue;
                }

                // Try `complement` (all except chunk `i`):
                for i in 0..chunks {
                    let start = (i * len) / chunks;
                    let end = ((i + 1) * len) / chunks;
                    let mut comp = Vec::with_capacity(len - (end - start));
                    comp.extend_from_slice(&best_faults[..start]);
                    comp.extend_from_slice(&best_faults[end..]);
                    if !comp.is_empty()
                        && comp.len() < len
                        && let Some(fail) = run_probe(&comp, initial_max_turns, 1)
                    {
                        best_faults = comp;
                        best_failure = fail;
                        n = (n - 1).max(2);
                        reduced = true;
                        break;
                    }
                }
                if reduced {
                    continue;
                }

                if n >= len {
                    break;
                }
                n = (n * 2).min(len);
            }
        }
    }

    // Phase 2: Prefix turn-horizon binary search. Every probe so far ran at
    // `initial_max_turns`, so the horizon is only narrowed to a tuple that was itself
    // probed: first the turn count the failing run reported, then a bisection below it.
    let mut best_max_turns = initial_max_turns;
    let reported_turns = best_failure.summary.turns.max(1);
    if reported_turns < initial_max_turns
        && let Some(fail) = run_probe(&best_faults, reported_turns, 1)
    {
        best_max_turns = reported_turns;
        best_failure = fail;
    }
    let mut lo = 1usize;
    let mut hi = best_max_turns;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if let Some(fail) = run_probe(&best_faults, mid, 1) {
            best_max_turns = mid;
            best_failure = fail;
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }

    // Phase 3: Preemption coalescing (prefer larger uninterrupted bursts with fewer switches):
    let mut best_burst = 1usize;
    for &cand_burst in &[16usize, 8, 4, 2] {
        if let Some(fail) = run_probe(&best_faults, best_max_turns, cand_burst)
            && fail.summary.schedule_switches <= best_failure.summary.schedule_switches
        {
            best_burst = cand_burst;
            best_failure = fail;
            break;
        }
    }

    let qualified_names: Vec<String> = node_names
        .iter()
        .map(|s| {
            if s.contains('@') {
                (*s).to_owned()
            } else {
                format!("{s}@sim")
            }
        })
        .collect();

    SimCounterexampleArtifact {
        schema_version: SIM_REPRODUCER_SCHEMA_VERSION,
        scenario: scenario.to_owned(),
        master_seed,
        nodes: qualified_names,
        schedulers_per_node,
        reduction_budget,
        max_turns: best_max_turns,
        burst_turns: best_burst,
        original_fault_count: initial_faults.len(),
        faults: best_faults,
        failure_reason: best_failure.failure_reason,
        trace_digest: best_failure.summary.trace_digest,
        schedule_switches: best_failure.summary.schedule_switches,
        virtual_ms: best_failure.summary.virtual_ms,
        causal_steps: best_failure.summary.causal_steps,
    }
}

// ============================================================================
// Wire / Heap Helper Functions (`#![forbid(unsafe_code)]`)
// ============================================================================

#[inline]
fn mix_digest(digest: &mut u64, val: u64) {
    for b in val.to_le_bytes() {
        *digest ^= u64::from(b);
        *digest = digest.wrapping_mul(0x0000_0100_0000_01B3);
    }
}

/// The `Info` of a node monitor's message, as a map or a property list.
fn node_info_on_owner(
    owner: &mut RegionOwner,
    info: &[(RawWord, RawWord)],
    is_map: bool,
) -> RawWord {
    if is_map {
        return owner
            .with_heap_mut(|heap| dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(heap, info))
            .and_then(|(map, _)| map.ok())
            .unwrap_or(RawWord::nil());
    }
    let mut list = RawWord::nil();
    for &(key, value) in info.iter().rev() {
        let pair = alloc_tuple_on_owner(owner, &[key, value]);
        let cell = owner.alloc_young(2);
        owner.young[cell] = pair;
        owner.young[cell + 1] = list;
        list = RawWord::direct(TAG_CONS, SPACE_YOUNG, cell);
    }
    list
}

fn build_detached_tuple(elems: &[RawWord]) -> DetachedTerm {
    let mut owner = RegionOwner::with_capacity(elems.len() + 8, 2);
    owner.reserve_young(elems.len() + 1);
    let idx = owner.young_top;
    owner.young[idx] = RawWord::tuple_header(elems.len());
    owner.young[idx + 1..idx + 1 + elems.len()].copy_from_slice(elems);
    owner.young_top = idx + 1 + elems.len();
    let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
    DetachedTerm::from_owner(&mut owner, tup)
}

fn encode_word_on_owner(
    owner: &RegionOwner,
    word: RawWord,
    atoms: &AtomTable,
    nodes: &dreamvm_core_word::NodeIdentityTable,
    local_id: &VmIdentity,
) -> Option<Vec<u8>> {
    owner
        .with_turn_read(word, |read, _| {
            encode_etf_v131(
                read,
                word,
                atoms,
                nodes,
                local_id,
                EtfEncodeOpts {
                    deterministic: true,
                    local: false,
                },
            )
            .ok()
        })
        .flatten()
}

fn decode_etf_on_endpoint(
    atoms: &AtomTable,
    cs: &CodeServer,
    bytes: &[u8],
) -> Option<DetachedTerm> {
    if bytes.is_empty() {
        return None;
    }
    let vm_id = cs.local_vm_identity();
    let mut owner = RegionOwner::with_capacity(64, 8);
    let (dec_res, ov) = owner.with_heap_mut(|hm| {
        decode_etf_v131_to_heap(
            bytes,
            hm,
            atoms,
            &cs.nodes,
            &vm_id,
            None,
            EtfDecodeOpts::default(),
        )
    })?;
    let mut root = dec_res.ok()?.root;
    if let Some(ov_ref) = ov {
        let mut roots = [root];
        owner.collect_minor(&mut roots, Some(&ov_ref));
        root = roots[0];
    }
    Some(DetachedTerm::from_owner(&mut owner, root))
}

/// Re-materializes `term` on another node through the external term format, as it
/// would cross the wire, so the other node's atoms and node identities apply.
fn carry_term(
    term: &DetachedTerm,
    from_atoms: &AtomTable,
    from_cs: &CodeServer,
    to_atoms: &AtomTable,
    to_cs: &CodeServer,
) -> Option<DetachedTerm> {
    let mut owner = RegionOwner::with_capacity(32, 4);
    let word = term.materialize_into(&mut owner);
    let etf = encode_word_on_owner(
        &owner,
        word,
        from_atoms,
        &from_cs.nodes,
        &from_cs.local_vm_identity(),
    )?;
    decode_etf_on_endpoint(to_atoms, to_cs, &etf)
}

/// The options a spawn request forwarded, as the receiving node accepts them.
struct ReceivedSpawnOpts {
    mem: SpawnMemOpts,
    heap: SpawnHeapRequest,
    scheduler: Option<i64>,
}

/// Whether `value` is a valid `{link, Opts}` option list (`erts_link_opts`): a proper
/// list of link options, of which only `priority` exists. `{link, true}` is refused too.
fn is_link_opts(heap: &RegionOwner, atoms: &AtomTable, value: RawWord) -> bool {
    unpack_proper_list(heap, value).is_some_and(|opts| {
        opts.iter().all(|opt| {
            opt.as_atom()
                .and_then(|a| atoms.resolve(a))
                .is_some_and(|name| name == "priority")
        })
    })
}

/// The receiver's option check (`erts_parse_spawn_opts` without `reply` or `reply_tag`):
/// exactly the process-creation options below are accepted, and any other option, bare
/// atom or malformed value is `None`, answered `badopt`. Each element is checked for
/// type and sign as it is read; the combined heap request is resolved once by the
/// caller, so `[{max_heap_size, 1}, {max_heap_size, 10000}]` is judged by its last
/// value, as `erl_process.c` does.
fn parse_received_spawn_opts(
    heap: &RegionOwner,
    atoms: &AtomTable,
    forwarded: &[RawWord],
    peer_dir: &dreamvm_core_actor::PidSlotDirectory,
) -> Option<ReceivedSpawnOpts> {
    let name = |w: RawWord| w.as_atom().and_then(|a| atoms.resolve(a));
    let non_negative = |w: RawWord| w.as_small().and_then(|n| u64::try_from(n).ok());
    let boolean = |w: RawWord| match name(w)?.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    };
    let mut out = ReceivedSpawnOpts {
        mem: SpawnMemOpts::default(),
        heap: SpawnHeapRequest::default(),
        scheduler: None,
    };
    for &opt in forwarded {
        let (key, val) = heap
            .with_turn_read(opt, |read, bw| {
                if read.tuple_arity(bw)? != 2 {
                    return None;
                }
                Some((
                    read.tuple_element_1based(bw, 1)?.raw(),
                    read.tuple_element_1based(bw, 2)?.raw(),
                ))
            })
            .flatten()?;
        match name(key)?.as_str() {
            "priority" => out.mem.priority = ProcessPriority::from_name(&name(val)?)?,
            "async_dist" => out.mem.async_dist = boolean(val)?,
            "message_queue_data" => {
                out.mem.off_heap_message_queue = match name(val)?.as_str() {
                    "off_heap" => true,
                    "on_heap" => false,
                    _ => return None,
                };
            }
            "min_heap_size" => {
                out.heap.min_heap_size = Some(non_negative(val)?);
            }
            "max_heap_size" => {
                out.heap.max_heap = Some(if let Some(size) = non_negative(val) {
                    MaxHeapRequest {
                        size,
                        ..MaxHeapRequest::default()
                    }
                } else {
                    // `erts_max_heap_size/3`: a map with a mandatory `size` and optional
                    // boolean `kill`, `error_logger` and `include_shared_binaries`.
                    let pairs = heap.with_turn_read(val, |read, _| {
                        dreamvm_core_heap::term_cmp::collect_map_pairs(read, val)
                    })?;
                    let mut size = None;
                    let mut request = MaxHeapRequest::default();
                    for (k, v) in pairs {
                        let flag = match name(k)?.as_str() {
                            "size" => {
                                size = Some(non_negative(v)?);
                                continue;
                            }
                            "kill" => &mut request.kill,
                            "error_logger" => &mut request.error_logger,
                            "include_shared_binaries" => &mut request.include_shared_binaries,
                            _ => continue,
                        };
                        *flag = Some(boolean(v)?);
                    }
                    request.size = size?;
                    request
                });
            }
            "min_bin_vheap_size" => out.mem.min_bin_vheap_size = non_negative(val)?,
            "fullsweep_after" => {
                out.mem.fullsweep_after =
                    Some(u32::try_from(non_negative(val)?).unwrap_or(u32::MAX));
            }
            "scheduler" => {
                let n = val.as_small()?;
                if !(0..=peer_dir.num_schedulers() as i64).contains(&n) {
                    return None;
                }
                out.scheduler = Some(n);
            }
            _ => return None,
        }
    }
    Some(out)
}

fn deliver_remote_down(
    atoms: &AtomTable,
    cs: &CodeServer,
    dir: &dreamvm_core_actor::PidSlotDirectory,
    mon: &RemoteProcMonitor,
    reason: DetachedTerm,
) {
    let tag = mon
        .tag_etf
        .as_deref()
        .and_then(|bytes| decode_etf_on_endpoint(atoms, cs, bytes));
    let object = decode_etf_on_endpoint(atoms, cs, &mon.target_etf)
        .unwrap_or_else(|| DetachedTerm::immediate(RawWord::nil()));
    let _ = dir.send_signal(
        mon.watcher_pid,
        SignalEnvelope::RemoteDown {
            monitor_ref: mon.mon_ref_id,
            object,
            reason,
            tag,
        },
    );
}

fn read_ext_pid(owner: &RegionOwner, word: RawWord) -> Option<(NodeSlot, u64)> {
    if (word.0 & TAG_MASK) != TAG_BOXED {
        return None;
    }
    owner
        .with_turn_read(word, |read, _| {
            let idx = (word.0 >> 5) as usize;
            let tail = read.space_slice(word.0).get(idx..idx + 2)?;
            let hdr = tail.first()?.0;
            if (hdr & HDR_SUBTAG_MASK) != HDR_EXTERNAL_ID
                || (HeaderWord(hdr).flags() & 0b11) != EXT_KIND_PID
            {
                return None;
            }
            let id_ser = tail.get(1)?.0;
            let slot = NodeSlot(RawWord::header_payload(hdr) as u32);
            Some((slot, id_ser))
        })
        .flatten()
}

fn parse_node_group(heap: &RegionOwner, atoms: &AtomTable, w: RawWord) -> Option<Vec<String>> {
    if let Some(a) = w.as_atom() {
        return Some(vec![atoms.resolve(a)?]);
    }
    if w.is_nil() {
        return Some(Vec::new());
    }
    heap.with_turn_read(w, |read, bw| {
        let mut cur = bw;
        let mut out = Vec::new();
        for _ in 0..64 {
            if cur.raw().is_nil() {
                return Some(out);
            }
            if cur.raw().tag() != TAG_CONS {
                return None;
            }
            let (h, t) = read.as_cons(cur)?;
            let a = h.as_atom()?;
            out.push(atoms.resolve(a)?);
            cur = t;
        }
        None
    })
    .flatten()
}

fn parse_asymmetric_opt(heap: &RegionOwner, atoms: &AtomTable, w: RawWord) -> Option<bool> {
    if let Some(a) = w.as_atom() {
        return match atoms.resolve(a).as_deref() {
            Some("asymmetric" | "true") => Some(true),
            Some("symmetric" | "false") => Some(false),
            _ => None,
        };
    }
    let asym_atom = atoms.intern("asymmetric");
    heap.with_turn_read(w, |read, bw| {
        let mut ic = 0u32;
        if let Some(val_bw) = dreamvm_core_heap::flatmap::map_get_atom(read, bw, asym_atom, &mut ic)
        {
            return match val_bw.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
                Some("true") => Some(true),
                Some("false") => Some(false),
                _ => None,
            };
        }
        Some(false)
    })
    .flatten()
}

fn alloc_local_ref_on_owner(owner: &mut RegionOwner, ref_id: u64) -> RawWord {
    owner.reserve_young(2);
    let idx = owner.young_top;
    owner.young[idx] = RawWord::local_ref_header();
    owner.young[idx + 1] = RawWord(ref_id);
    owner.young_top = idx + 2;
    RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx)
}

fn alloc_tuple_on_owner(owner: &mut RegionOwner, elems: &[RawWord]) -> RawWord {
    owner.reserve_young(elems.len() + 1);
    let idx = owner.young_top;
    owner.young[idx] = RawWord::tuple_header(elems.len());
    owner.young[idx + 1..idx + 1 + elems.len()].copy_from_slice(elems);
    owner.young_top = idx + 1 + elems.len();
    RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
}

fn unpack_proper_list(heap: &RegionOwner, w: RawWord) -> Option<Vec<RawWord>> {
    if w.is_nil() {
        return Some(Vec::new());
    }
    heap.with_turn_read(w, |read, bw| {
        let mut cur = bw;
        let mut out = Vec::new();
        for _ in 0..512 {
            if cur.raw().is_nil() {
                return Some(out);
            }
            if cur.raw().tag() != TAG_CONS {
                return None;
            }
            let (h, t) = read.as_cons(cur)?;
            out.push(h.raw());
            cur = t;
        }
        None
    })
    .flatten()
}

fn read_utf8_arg(heap: &RegionOwner, w: RawWord) -> Option<String> {
    heap.with_turn_read(w, |read, bw| {
        if let Some(view) = read_binary(read, bw) {
            return std::str::from_utf8(view.as_slice()).ok().map(str::to_owned);
        }
        let mut cur = bw;
        let mut chars = String::new();
        for _ in 0..4096 {
            if cur.raw().is_nil() {
                return Some(chars);
            }
            if cur.raw().tag() != TAG_CONS {
                return None;
            }
            let (h, t) = read.as_cons(cur)?;
            let code = u32::try_from(h.as_small()?).ok()?;
            chars.push(char::from_u32(code)?);
            cur = t;
        }
        None
    })
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulator_releases_fabric_and_directories_after_run() {
        let (fabric, dirs) = {
            let mut sim = MultiNodeSimCluster::new(&["left", "right"], 1, 1);
            let fabric = Arc::downgrade(&sim.fabric.inner);
            let dirs: Vec<_> = sim
                .nodes
                .iter()
                .map(|node| Arc::downgrade(&node.dir))
                .collect();
            sim.run_until_quiescent(4_000, 1);
            (fabric, dirs)
        };
        assert!(fabric.upgrade().is_none(), "simulation retained its fabric");
        assert!(dirs.iter().all(|dir| dir.upgrade().is_none()));
    }

    #[test]
    fn node_monitors_get_the_info_they_asked_for() {
        let sim = MultiNodeSimCluster::new(&["left", "right"], 1, 1);
        let dir = &sim.nodes[0].dir;
        let hooks = dir.subsystems().unwrap();
        let (_, pid, _) = dir.try_reserve_pid(None, &NewProcess::default()).unwrap();
        let all = CoreMonitorNodesOpts {
            conn_id: true,
            ..CoreMonitorNodesOpts::info_list(CoreNodeTypeOpt::All, true)
        };
        let map = CoreMonitorNodesOpts::info_map(CoreNodeTypeOpt::None, true);
        let hidden = CoreMonitorNodesOpts::info_list(CoreNodeTypeOpt::Hidden, false);
        let stopped = CoreMonitorNodesOpts::info_list(CoreNodeTypeOpt::Visible, false);
        for opts in [CoreMonitorNodesOpts::bare(), all, map, hidden, stopped] {
            hooks.dist_monitor_nodes(pid, true, opts).unwrap();
        }
        hooks.dist_monitor_nodes(pid, false, stopped).unwrap();

        let right = sim.fabric.inner.lock().unwrap().endpoints[1].name.clone();
        let left = sim.fabric.inner.lock().unwrap().endpoints[0].name.clone();
        assert!(sim.fabric.reset_link(&left, &right));
        let mut signals = Vec::new_in(dreamvm_core_heap::OriginAlloc::new());
        dir.slot_for_pid(pid).unwrap().drain_into(&mut signals);
        let messages: Vec<String> = signals
            .iter()
            .map(|signal| match signal {
                SignalEnvelope::Message { payload, .. } => {
                    erlang_text(payload, &sim.nodes[0].atoms)
                }
                other => panic!("{other:?}"),
            })
            .collect();
        let down = |info: &str| format!("{{nodedown,{right}{info}}}").replace('"', "");
        assert_eq!(
            messages
                .iter()
                .map(|text| text.replace('\'', ""))
                .collect::<Vec<_>>(),
            [
                down(""),
                down(
                    ",[{connection_id,1},{nodedown_reason,connection_closed},{node_type,visible}]"
                ),
                down(",#{nodedown_reason=>connection_closed}"),
            ]
        );
    }

    fn probe_failure(kind: SimFailureKind, turns: usize) -> SimProbeFailure {
        SimProbeFailure {
            failure_reason: match &kind {
                SimFailureKind::InvariantFailed { tag } => tag.clone(),
                other => format!("{other:?}"),
            },
            kind,
            summary: MultiNodeRunSummary {
                turns,
                schedule_switches: 0,
                virtual_ms: 0,
                trace_digest: 0,
                net_delivered_and_dropped: (0, 0),
                causal_steps: Vec::new(),
            },
        }
    }

    #[test]
    fn shrinking_keeps_only_candidates_that_fail_the_same_way() {
        // The split-brain invariant breaks only after 40 turns with fault 3. A
        // shorter horizon does not finish, and without fault 3 the run fails
        // with a different invariant: neither is the original failure.
        let fault = |step| SimFaultEntry {
            step,
            kind: "drop_rate".into(),
            node_a: "a@sim".into(),
            node_b: "b@sim".into(),
            param: 50,
            detail: String::new(),
        };
        let faults = [fault(1), fault(2), fault(3), fault(4)];
        let shrunk = shrink_sim_counterexample(
            "probe",
            7,
            &["a@sim", "b@sim"],
            1,
            1_000,
            100,
            &faults,
            |candidate, max_turns, _burst| {
                let tag = if candidate.iter().any(|f| f.step == 3) {
                    "split_brain"
                } else {
                    "stale_epoch"
                };
                if max_turns >= 40 {
                    Some(probe_failure(
                        SimFailureKind::InvariantFailed { tag: tag.into() },
                        40,
                    ))
                } else {
                    Some(probe_failure(SimFailureKind::Incomplete, max_turns))
                }
            },
        )
        .expect("the original run fails");
        assert_eq!(shrunk.failure_reason, "split_brain");
        assert_eq!(shrunk.faults, [fault(3)]);
        assert_eq!(shrunk.max_turns, 40);
    }

    #[test]
    fn shrinking_emits_only_a_horizon_that_was_probed() {
        // The failure needs a 70-turn horizon, though the failing run reported 60
        // turns. Emitting the reported count would name a horizon that never failed.
        let shrunk = shrink_sim_counterexample(
            "probe",
            7,
            &["a@sim"],
            1,
            1_000,
            100,
            &[],
            |_, max_turns, _burst| {
                if max_turns >= 70 {
                    Some(probe_failure(
                        SimFailureKind::InvariantFailed { tag: "late".into() },
                        60,
                    ))
                } else {
                    Some(probe_failure(SimFailureKind::Incomplete, max_turns))
                }
            },
        )
        .expect("the original run fails");
        assert_eq!(shrunk.max_turns, 70);
    }

    fn fault(kind: &str, node_a: &str, node_b: &str, param: u64, detail: &str) -> SimFaultEntry {
        SimFaultEntry {
            step: 3,
            kind: kind.into(),
            node_a: node_a.into(),
            node_b: node_b.into(),
            param,
            detail: detail.into(),
        }
    }

    #[test]
    fn scheduled_faults_report_what_they_changed() {
        let mut sim = MultiNodeSimCluster::new(&["a", "b"], 1, 1);
        // Faults that change nothing are recorded as ignored, not as applied.
        for ignored in [
            fault("reset_link", "a", "nowhere", 0, ""),
            fault("partition", "a", "a", 0, ""),
            fault("partition", "ghost", "b", 0, ""),
            fault("link_delay", "a", "a", 9, ""),
            fault("drop_rate", "ghost", "b", 5, ""),
            fault("fs_fault", "ghost", "/tmp", 0, "enospc"),
            fault("fs_fault", "a", "/tmp", 0, "melted"),
            fault("lightning", "a", "b", 0, ""),
        ] {
            assert!(!sim.apply_fault_entry(&ignored), "{ignored:?}");
            let step = sim.causal_steps.last().expect("a recorded step");
            assert!(step.ends_with("ignored: changed nothing"), "{step}");
        }
        // Applied faults keep their plain description, with the effective parameters.
        assert!(sim.apply_fault_entry(&fault("drop_rate", "a", "b", 70_000, "")));
        assert_eq!(
            sim.causal_steps.last().map(String::as_str),
            Some("step 3: set_drop_rate(a@sim -> b@sim, 10000 bps)")
        );
        assert!(sim.apply_fault_entry(&fault("partition", "a", "b", 0, "")));
        assert!(
            !sim.apply_fault_entry(&fault("partition", "a", "b", 0, "")),
            "the pair is already partitioned"
        );
        assert!(sim.apply_fault_entry(&fault("heal_network", "", "", 0, "")));
        assert!(
            !sim.apply_fault_entry(&fault("heal_network", "", "", 0, "")),
            "nothing is left to heal"
        );
        assert!(sim.apply_fault_entry(&fault("reset_link", "a", "b", 0, "")));
        assert!(
            !sim.apply_fault_entry(&fault("reset_link", "a", "b", 0, "")),
            "the link is already down"
        );
    }

    /// A live pid on node 1 and a monitor of it from node 0, installed as the fabric's
    /// own monitor and exit watch would be.
    fn monitor_a_pid_on_node_1(sim: &MultiNodeSimCluster) -> RawWord {
        let (_, pid, _) = sim.nodes[1]
            .dir
            .try_reserve_pid(None, &NewProcess::default())
            .expect("a pid");
        let mut st = sim.fabric.inner.lock().unwrap();
        st.watch_exit(1, pid);
        st.proc_monitors.push(RemoteProcMonitor {
            watcher_node: 0,
            watcher_pid: RawWord::NIL,
            mon_ref_id: 7,
            target_node: 1,
            target_etf: Vec::new(),
            target_pid: Some(pid),
            tag_etf: None,
        });
        pid
    }

    #[test]
    fn the_fabric_owns_only_the_exit_watches_it_installed_first() {
        let mut sim = MultiNodeSimCluster::new(&["a", "b"], 1, 1);
        let reserve = |sim: &MultiNodeSimCluster| {
            let (_, pid, _) = sim.nodes[1]
                .dir
                .try_reserve_pid(None, &NewProcess::default())
                .expect("a pid");
            pid
        };
        let host_pid = reserve(&sim);
        sim.nodes[1].watch_fn()(host_pid);

        // A host watched it before the fabric asked, so the watch stays the host's.
        let before = sim.exit_watch_totals();
        sim.fabric.inner.lock().unwrap().watch_exit(1, host_pid);
        sim.claim_new_exit_watches(&before);
        assert!(
            sim.fabric
                .inner
                .lock()
                .unwrap()
                .owned_exit_watches
                .is_empty()
        );

        // Nobody watched this one: the fabric's request installs the watch and owns it.
        let fabric_pid = reserve(&sim);
        let before = sim.exit_watch_totals();
        sim.fabric.inner.lock().unwrap().watch_exit(1, fabric_pid);
        sim.claim_new_exit_watches(&before);
        assert_eq!(
            sim.fabric.inner.lock().unwrap().owned_exit_watches,
            BTreeSet::from([(1, fabric_pid.0)])
        );

        // One new watch for two requests is ambiguous, settled in the host's favour.
        let (other_host, other_new) = (reserve(&sim), reserve(&sim));
        sim.nodes[1].watch_fn()(other_host);
        let before = sim.exit_watch_totals();
        {
            let mut st = sim.fabric.inner.lock().unwrap();
            st.watch_exit(1, other_host);
            st.watch_exit(1, other_new);
        }
        sim.claim_new_exit_watches(&before);
        assert_eq!(
            sim.fabric.inner.lock().unwrap().owned_exit_watches.len(),
            1,
            "a node whose watches grew by less than the requests claims nothing"
        );
    }

    #[test]
    fn a_swept_exit_watch_is_back_after_a_rewind() {
        let mut sim = MultiNodeSimCluster::new(&["a", "b"], 1, 1);
        let pid = monitor_a_pid_on_node_1(&sim);
        sim.fabric
            .inner
            .lock()
            .unwrap()
            .owned_exit_watches
            .insert((1, pid.0));
        assert_eq!(sim.nodes[1].result_watch_and_completed_counts(), (1, 0));
        let checkpoint = sim.fabric.capture_snapshot();

        // The monitor ends and the sweep retires the watch the fabric owned.
        sim.fabric.inner.lock().unwrap().proc_monitors.clear();
        sim.release_unreferenced_exit_watches();
        assert_eq!(sim.nodes[1].result_watch_and_completed_counts(), (0, 0));

        // Rewinding restores the monitor, so its exit watch must come back with it.
        sim.restore_fabric_snapshot(&checkpoint);
        assert_eq!(sim.nodes[1].result_watch_and_completed_counts(), (1, 0));
    }

    #[test]
    fn a_rewind_retires_the_exit_watches_taken_after_the_checkpoint() {
        let mut sim = MultiNodeSimCluster::new(&["a", "b"], 1, 1);
        let checkpoint = sim.fabric.capture_snapshot();
        let pid = monitor_a_pid_on_node_1(&sim);
        sim.fabric
            .inner
            .lock()
            .unwrap()
            .owned_exit_watches
            .insert((1, pid.0));
        assert_eq!(sim.nodes[1].result_watch_and_completed_counts(), (1, 0));

        sim.restore_fabric_snapshot(&checkpoint);
        assert_eq!(
            sim.nodes[1].result_watch_and_completed_counts(),
            (0, 0),
            "the checkpoint never had this watch"
        );
        assert!(
            sim.fabric
                .inner
                .lock()
                .unwrap()
                .owned_exit_watches
                .is_empty()
        );
    }

    #[test]
    fn a_replay_step_tells_an_idle_limit_from_quiescence() {
        let mut sim = MultiNodeSimCluster::new(&["a", "b"], 1, 1);
        // A frame due in the future and addressed to nothing: the cluster has no
        // runnable work, only a delivery that never yields any.
        sim.fabric
            .inner
            .lock()
            .unwrap()
            .in_flight
            .push(InFlightFrame {
                deliver_at_ms: 50,
                seq: 1,
                from_node: 0,
                to_node: 1,
                payload: WirePayload::SendReg {
                    reg_name: "nobody".into(),
                    etf_bytes: Vec::new(),
                    sender_etf: Vec::new(),
                    seq_token: None,
                    causal_token: None,
                },
            });
        let mut pick = ReplayPick::default();
        assert!(matches!(
            sim.step_single_turn_for_replay(0, 1_000, &mut pick, false, 0),
            ReplayStep::IdleLimit
        ));
        assert!(matches!(
            sim.step_single_turn_for_replay(0, 1_000, &mut pick, false, 1),
            ReplayStep::Quiescent
        ));
        assert_eq!(sim.virtual_ms, 50);
    }

    #[test]
    #[should_panic(expected = "duplicate node name")]
    fn simulator_rejects_endpoint_names_that_collapse_to_one_routing_key() {
        let _ = MultiNodeSimCluster::new(&["left", "left@sim"], 1, 1);
    }

    #[test]
    fn distribution_uses_exact_peer_identity_while_control_normalizes_at_sim() {
        let sim = MultiNodeSimCluster::new(&["a@one", "a@two", "n1"], 1, 0x51A0);
        assert_eq!(sim.node_names, ["a@one", "a@two", "n1@sim"]);
        assert_eq!(sim.node_index("a@one"), Some(0));
        assert_eq!(sim.node_index("a@two"), Some(1));
        assert_eq!(sim.node_index("a"), None);
        assert_eq!(sim.node_index("n1"), Some(2));

        // Distribution `disconnect_node` must require exact `NodeName` match (never prefix-matching
        // `"a"` onto `"a@one"` or confusing `"a@one"` with `"a@two"`):
        let n1_hooks = sim.nodes[2]
            .dir
            .subsystems()
            .expect("SimNodeHooks attached on n1@sim");
        let n1_atoms = &sim.nodes[2].atoms;
        let bare_a = n1_atoms.intern("a");
        let exact_a_two = n1_atoms.intern("a@two");
        assert_eq!(
            n1_hooks.dist_disconnect_node(bare_a, n1_atoms),
            Ok(dreamvm_core_word::ATOM_FALSE),
            "bare `a` must not disconnect `a@one` in distribution"
        );
        assert_eq!(
            n1_hooks.dist_disconnect_node(exact_a_two, n1_atoms),
            Ok(dreamvm_core_word::ATOM_TRUE),
            "exact `a@two` must disconnect n1@sim <-> a@two"
        );
        let st = sim.fabric.inner.lock().unwrap();
        assert!(
            st.is_connected(0, 2),
            "a@one <-> n1@sim must remain connected when a@two disconnects"
        );
        assert!(
            !st.is_connected(1, 2),
            "a@two <-> n1@sim must be disconnected"
        );
        drop(st);

        // Simulation control normalizes `"n1"` -> `"n1@sim"` while keeping `"a"` unbound:
        assert!(
            !sim.fabric.reset_link("a", "n1"),
            "bare `a` must not match `a@one` when `a@sim` is absent"
        );
        assert!(
            sim.fabric.reset_link("a@one", "n1"),
            "exact `a@one` and short `n1` (`n1@sim`) must reset their active link"
        );
    }

    #[test]
    fn non_atom_invariant_failures_keep_distinct_tags() {
        let atoms = AtomTable::with_bootstrap();
        let err_atom = dreamvm_core_word::RawWord::atom(atoms.intern("error"));
        let make_err = |reason: dreamvm_core_word::RawWord| -> DetachedTerm {
            let mut heap = dreamvm_core_heap::region::RegionOwner::with_capacity(64, 0);
            let tup = heap
                .try_alloc_tuple(&[err_atom, reason])
                .expect("alloc tuple");
            DetachedTerm::from_owner(&mut heap, tup)
        };
        let f1 = SimFailureKind::invariant(&make_err(dreamvm_core_word::RawWord::small(1)), &atoms);
        let f2 = SimFailureKind::invariant(&make_err(dreamvm_core_word::RawWord::small(2)), &atoms);
        assert_ne!(
            f1, f2,
            "distinct non-atom {{error, Reason}} failures must not collapse to empty tags"
        );
        assert_eq!(
            f1,
            SimFailureKind::InvariantFailed {
                tag: "1".to_owned()
            }
        );
        assert_eq!(
            f2,
            SimFailureKind::InvariantFailed {
                tag: "2".to_owned()
            }
        );
    }
}
