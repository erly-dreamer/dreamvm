#![forbid(unsafe_code)]

//! CLI runtime execution adapter over [`CoreVm`] (`ADR 0048` single runtime authority).

use std::collections::HashMap;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm::{CoreExecOutcome, CoreJitBackend, CoreVm, CoreVmConfig, CoreVmError};
use dreamvm_bif_pg::core_pg::{CorePgService, set_current_core_pg_service};
use dreamvm_core_actor::kernel::CoreDistStartRequest;
use dreamvm_core_actor::{
    CoreSubsystemHooks, DetachedTerm, PidSlotDirectory, SignalEnvelope, alloc_kernel_ref_id,
};
use dreamvm_core_code::{CodePath, CodeServer, RuntimeBundle};
use dreamvm_core_heap::etf_wire::{EXT_KIND_PID, VmIdentity};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_DOWN, ATOM_ERROR, ATOM_EXIT_UPPER, ATOM_OK, ATOM_PROCESS, AtomTable,
    HDR_EXTERNAL_ID, HDR_SUBTAG_MASK, HeaderWord, NodeIdentityTable, NodeSlot, RawWord,
    SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_MASK,
};
use dreamvm_distribution::core_dist::{CoreMonitorTarget, OutboundSpawnReplyMode, RemoteWireRef};
use dreamvm_host_runtime::{AttachedVm, NativeChildAttachment, VmNativeChildren};
use dreamvm_node::core_node::{
    CoreDistributionRuntime, CoreDreamNode, CoreMonitorNodesOpts, CoreNodeError, CoreNodeTypeOpt,
    CoreNodesKind,
};
use erly_symbols::NodeName;

use crate::daemon_cmd::{BoundDist, DistBringup, DistOptions, DistStartError, StartedDist};
use crate::{EXIT_EXCEPTION, EXIT_INTERNAL, EXIT_LOAD_ERROR, EXIT_SUCCESS, RunTarget, daemon_cmd};

/// Execution tier selected for [`CoreVm`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoreEngineMode {
    /// Bytecode interpreter over `dreamvm-core-exec`.
    Interp,
    /// Tiered Cranelift W^X native JIT over `dreamvm-core-jit` + `dreamvm-core-exec`.
    Jit,
}

/// Returns the canonical execution tier for this target architecture.
pub(crate) const fn default_engine_mode() -> CoreEngineMode {
    if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
        CoreEngineMode::Jit
    } else {
        CoreEngineMode::Interp
    }
}

struct CraneliftCoreJitBackend {
    engine: dreamvm_core_jit::SharedJitEngine,
}

impl CraneliftCoreJitBackend {
    fn new() -> Result<Self, String> {
        let engine = dreamvm_core_jit::SharedJitEngine::new(false).map_err(|e| e.to_string())?;
        Ok(Self { engine })
    }
}

impl CoreJitBackend for CraneliftCoreJitBackend {
    fn run_cluster_until_quiescent(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, String> {
        self.engine
            .run_sim_cluster_tiered_until_quiescent(cluster, reduction_budget, max_turns)
            .map_err(|e| e.to_string())
    }

    fn park_cluster_until_halt_or_stop(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        stop_flag: &core::sync::atomic::AtomicBool,
    ) -> Result<Option<i32>, String> {
        Ok(self
            .engine
            .park_sim_cluster_until_halt_or_stop(cluster, reduction_budget, stop_flag))
    }

    fn multi_pool_beam_factory(
        &self,
        reduction_budget: u32,
    ) -> Option<dreamvm_core_exec::cluster::CustomBeamFactory> {
        Some(self.engine.custom_beam_factory(reduction_budget))
    }
}

/// Capacity limits selected by `erl +P` and `+t`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CoreVmLimits {
    pub process: dreamvm_core_actor::ProcessLimit,
    pub atom: dreamvm_core_word::AtomLimit,
}

pub(crate) fn build_core_vm_configured(
    mode: CoreEngineMode,
    schedulers_total: usize,
    schedulers_online: usize,
    limits: CoreVmLimits,
    environment: std::sync::Arc<dreamvm_resources::env_store::EnvStore>,
) -> Result<CoreVm, String> {
    let total = schedulers_total.clamp(1, 1024);
    let online = schedulers_online.clamp(1, total);
    let cfg = CoreVmConfig {
        schedulers: total,
        multi_threaded: total > 1,
        reduction_budget: 2_000,
        max_turns: usize::MAX,
        unicode_stdio: dreamvm::host_locale_is_utf8(),
        seed: 0xC0DE_2905_2026,
        process_limit: limits.process,
        atom_limit: limits.atom,
        environment,
    };
    let mut vm = CoreVm::with_config(cfg);
    // The CLI's VM is the only one in its process, so it owns the OS signals.
    vm.claim_os_signals(daemon_cmd::undelivered_os_signal)
        .map_err(|e| format!("failed to claim OS signals: {e}"))?;
    // `dreamvm:spawn_native/2,3`; `install_core_vm_subsystems` attaches its Rust host.
    vm.load_bytes(dreamvm_host_runtime::DREAMVM_MODULE_BEAM, "dreamvm.beam")
        .map_err(|e| format!("failed to load the dreamvm support module: {e}"))?;
    // `dreamvm_native:get_state/1,2`.
    vm.load_bytes(
        dreamvm_host_runtime::DREAMVM_NATIVE_MODULE_BEAM,
        "dreamvm_native.beam",
    )
    .map_err(|e| format!("failed to load the dreamvm_native support module: {e}"))?;
    vm.set_online_schedulers(online);
    vm.enable_real_time_clock();
    if mode == CoreEngineMode::Jit {
        let backend = CraneliftCoreJitBackend::new()
            .map_err(|e| format!("failed to initialize Cranelift JIT backend: {e}"))?;
        vm.set_jit_backend(Some(Box::new(backend)));
    }
    Ok(vm)
}

fn parse_schedulers_from_tokens_and_env(tokens: &[String], default_single: bool) -> (usize, usize) {
    let mut s_spec: Option<String> = None;
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok == "-extra" || tok == "--" {
            break;
        }
        if tok == "+S" {
            if let Some(val) = tokens.get(i + 1) {
                s_spec = Some(val.clone());
                i += 2;
                continue;
            }
        } else if let Some(rest) = tok.strip_prefix("+S")
            && !rest.is_empty()
            && rest.as_bytes()[0].is_ascii_digit()
        {
            s_spec = Some(rest.to_owned());
        }
        i += 1;
    }
    if s_spec.is_none() {
        for var in ["DREAM_SCHEDULERS", "SCHEDULERS"] {
            if let Ok(v) = std::env::var(var)
                && !v.trim().is_empty()
            {
                s_spec = Some(v.trim().to_owned());
                break;
            }
        }
    }
    if let Some(spec) = s_spec {
        if let Some((tot_s, on_s)) = spec.split_once(':') {
            let tot = tot_s.parse::<usize>().unwrap_or(1).clamp(1, 1024);
            let on = on_s.parse::<usize>().unwrap_or(tot).clamp(1, tot);
            return (tot, on);
        }
        if let Ok(n) = spec.parse::<usize>() {
            let tot = n.clamp(1, 1024);
            return (tot, tot);
        }
    }
    if default_single {
        (1, 1)
    } else {
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get().clamp(1, 1024));
        (cpus, cpus)
    }
}

/// How the installed hooks reach a distribution node.
pub(crate) enum CoreDistAttachment {
    /// Not distributed, and `net_kernel:start/1,2` cannot start a node (`dreamvm run`).
    Unavailable,
    /// A `-sname`/`-name` boot node, fixed for the VM's lifetime. It is bound and
    /// registered but accepts connections only once `net_sup` starts `net_kernel`.
    Boot { bound: BoundDist, longnames: bool },
    /// Not distributed yet; `net_kernel:start/1,2` starts a node from this configuration.
    OnDemand(Arc<DistBringup>),
}

/// Installs [`CorePgService`], the [`CoreDreamNode`] distribution hooks, and the
/// `dreamvm:spawn_native/2,3` host for registered Rust children and native `os_mon`
/// workers onto `vm`.
pub(crate) fn install_core_vm_subsystems(
    vm: &CoreVm,
    attachment: CoreDistAttachment,
    tokio_handle: Option<tokio::runtime::Handle>,
) -> Arc<CoreNodeSubsystemHooks> {
    let (state, bringup) = match attachment {
        CoreDistAttachment::Unavailable => (DistState::default(), None),
        CoreDistAttachment::Boot { bound, longnames } => (
            DistState {
                node: Some(Arc::clone(&bound.node)),
                longnames: Some(longnames),
                boot_bound: Some(bound),
                ..DistState::default()
            },
            None,
        ),
        CoreDistAttachment::OnDemand(bringup) => (DistState::default(), Some(bringup)),
    };
    let (node_name, creation) = match &state.node {
        Some(n) => (n.local_name().as_str().to_owned(), n.creation()),
        None => ("nonode@nohost".to_owned(), 0),
    };
    let nodes_table = Arc::clone(&vm.code_server().nodes);
    let pg_service = Arc::new(CorePgService::new(
        &node_name,
        creation,
        Arc::clone(vm.dir()),
        Arc::clone(vm.atoms()),
        Arc::clone(&nodes_table),
    ));
    let _ = set_current_core_pg_service(Some(Arc::clone(&pg_service)));

    // The name and creation come from `CoreDreamNode`, so attaching cannot fail.
    let native_children = NativeChildAttachment::attach(
        AttachedVm {
            node_name,
            creation,
            dir: Arc::clone(vm.dir()),
            atoms: Arc::clone(vm.atoms()),
            nodes: Arc::clone(&nodes_table),
            resources: vm.code_server().resources.clone(),
        },
        VmNativeChildren {
            types: &dreamvm::OS_MON_NATIVE_CHILD_TYPES,
            start: dreamvm::os_mon_native_child,
        },
    )
    .expect("a CoreDreamNode name is a valid node name");

    let hooks = Arc::new(CoreNodeSubsystemHooks {
        dir: Arc::clone(vm.dir()),
        pg_service: Arc::clone(&pg_service),
        dist: Arc::new(DistSlot {
            state: Mutex::new(state),
            bringup,
            dir: Arc::clone(vm.dir()),
            code_server: vm.code_server(),
            atoms: Arc::clone(vm.atoms()),
        }),
        tokio_handle,
        nodes_table,
        remote_monitors: Mutex::new(HashMap::new()),
        next_unlink_id: AtomicU64::new(1),
        _native_children: native_children,
    });
    if vm
        .install_external_subsystem_hooks(Arc::clone(&hooks) as Arc<dyn CoreSubsystemHooks>)
        .is_err()
    {
        unreachable!("a VM's subsystem hooks are installed once, when it boots");
    }
    hooks
}

pub(crate) struct CoreNodeSubsystemHooks {
    dir: Arc<PidSlotDirectory>,
    pg_service: Arc<CorePgService>,
    dist: Arc<DistSlot>,
    tokio_handle: Option<tokio::runtime::Handle>,
    nodes_table: Arc<NodeIdentityTable>,
    remote_monitors: Mutex<HashMap<u64, (NodeName, CoreMonitorTarget)>>,
    next_unlink_id: AtomicU64,
    /// Lives exactly as long as these hooks stay installed on the VM.
    _native_children: NativeChildAttachment,
}

/// The node this VM currently runs as.
///
/// A boot node is fixed when the hooks are installed. With an on-demand
/// configuration, `net_kernel:start/1,2` publishes a node here and the
/// `net_kernel` child's termination withdraws it again.
struct DistSlot {
    state: Mutex<DistState>,
    bringup: Option<Arc<DistBringup>>,
    dir: Arc<PidSlotDirectory>,
    code_server: Arc<CodeServer>,
    atoms: Arc<AtomTable>,
}

#[derive(Default)]
struct DistState {
    node: Option<Arc<CoreDreamNode>>,
    longnames: Option<bool>,
    /// The accept loop and EPMD lease of an on-demand node.
    runtime: Option<CoreDistributionRuntime>,
    /// A boot node not yet accepting connections.
    boot_bound: Option<BoundDist>,
    /// The accept loop and EPMD lease of the boot node.
    boot_runtime: Option<CoreDistributionRuntime>,
    /// An on-demand bring-up is in flight.
    starting: bool,
    /// The identity an on-demand node replaced, restored when it stops.
    replaced_identity: Option<(u32, VmIdentity)>,
    /// Nodes this VM has known under earlier identities and connections, which
    /// `nodes(known)` keeps after the node that knew them is gone (OTP retains a
    /// node entry while anything refers to it).
    known_before: std::collections::BTreeSet<String>,
    /// `net_kernel:monitor_nodes/1,2` subscriptions. OTP keeps them per process,
    /// independent of distribution, so they reach every node this VM later runs as.
    node_monitors: Vec<(RawWord, CoreMonitorNodesOpts)>,
}

impl DistSlot {
    fn node(&self) -> Option<Arc<CoreDreamNode>> {
        lock_dist(&self.state).node.clone()
    }

    fn longnames(&self) -> Option<bool> {
        lock_dist(&self.state).longnames
    }

    /// Records a `monitor_nodes` change and applies it to the current node, if any.
    fn monitor_nodes(&self, pid: RawWord, flag: bool, opts: CoreMonitorNodesOpts) {
        let mut state = lock_dist(&self.state);
        if flag {
            state.node_monitors.push((pid, opts));
        } else if let Some(at) = state
            .node_monitors
            .iter()
            .position(|&(p, o)| p == pid && o == opts)
        {
            state.node_monitors.remove(at);
        }
        if let Some(node) = &state.node {
            let _ = node.monitor_nodes(pid, flag, opts);
        }
    }

    /// Answers `{Ref, Result}` to the `dreamvm_net_kernel` caller.
    fn reply(&self, caller_pid: RawWord, ref_id: u64, result: DistReply) {
        let atoms = &self.atoms;
        let payload = build_detached_tuple_on_fresh_owner(|owner| {
            let result_w = match result {
                DistReply::Ok => RawWord::atom(ATOM_OK),
                DistReply::DuplicateName(node_atom) => {
                    let reason = alloc_tuple_on_owner(
                        owner,
                        &[
                            RawWord::atom(atoms.intern("duplicate_name")),
                            RawWord::atom(node_atom),
                        ],
                    );
                    alloc_tuple_on_owner(owner, &[RawWord::atom(ATOM_ERROR), reason])
                }
                DistReply::InfoMsg(text) => {
                    let text_w = alloc_charlist_on_owner(owner, text.as_bytes());
                    let reason = alloc_tuple_on_owner(
                        owner,
                        &[RawWord::atom(atoms.intern("info_msg")), text_w],
                    );
                    alloc_tuple_on_owner(owner, &[RawWord::atom(ATOM_ERROR), reason])
                }
                DistReply::Failed(text) => {
                    let text_w = alloc_charlist_on_owner(owner, text.as_bytes());
                    alloc_tuple_on_owner(owner, &[RawWord::atom(ATOM_ERROR), text_w])
                }
            };
            let ref_w = alloc_local_ref_on_owner(owner, ref_id);
            alloc_tuple_on_owner(owner, &[ref_w, result_w])
        });
        let _ = self.dir.send_signal(
            caller_pid,
            SignalEnvelope::Message {
                from: RawWord::nil(),
                payload,
            },
        );
    }

    /// Publishes `started` as this VM's node, or reports why there is none.
    fn finish_start(
        &self,
        caller_pid: RawWord,
        ref_id: u64,
        longnames: bool,
        started: Result<StartedDist, DistStartError>,
        requested_node: &str,
    ) {
        let mut state = lock_dist(&self.state);
        state.starting = false;
        let started = match started {
            Ok(started) => started,
            Err(error) => {
                drop(state);
                let reply = if error.is_duplicate_name() {
                    DistReply::DuplicateName(self.atoms.intern(requested_node))
                } else {
                    let text = error.message();
                    tracing::warn!("net_kernel:start distribution bring-up failed: {text}");
                    DistReply::Failed(text)
                };
                self.reply(caller_pid, ref_id, reply);
                return;
            }
        };
        let name = started.node.local_name().as_str().to_owned();
        if let Some(previous) = self.atoms.resolve(self.dir.local_node_atom()) {
            state.known_before.insert(previous);
        } else {
            state.known_before.insert("nonode@nohost".to_owned());
        }
        state.replaced_identity = Some((
            self.dir.local_node_atom(),
            self.code_server.local_vm_identity(),
        ));
        self.dir.set_local_node_atom(self.atoms.intern(&name));
        self.code_server.set_local_vm_identity(VmIdentity::new(
            &self.atoms,
            &name,
            started.node.creation(),
        ));
        for &(pid, opts) in &state.node_monitors {
            let _ = started.node.monitor_nodes(pid, true, opts);
        }
        started.node.notify_local_nodeup();
        state.node = Some(started.node);
        state.longnames = Some(longnames);
        state.runtime = Some(started.runtime);
        drop(state);
        self.reply(caller_pid, ref_id, DistReply::Ok);
    }
}

/// What `net_kernel:start/1,2` hears back from the distribution owner.
enum DistReply {
    Ok,
    /// EPMD refused the name.
    DuplicateName(u32),
    /// The name was refused with this `error_logger:info_msg/1` text.
    InfoMsg(&'static str),
    /// The bring-up failed for this reason.
    Failed(String),
}

fn lock_dist(state: &Mutex<DistState>) -> std::sync::MutexGuard<'_, DistState> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

fn alloc_charlist_on_owner(owner: &mut RegionOwner, bytes: &[u8]) -> RawWord {
    let mut list = RawWord::NIL;
    for &b in bytes.iter().rev() {
        list = alloc_cons_on_owner(owner, RawWord::small(i64::from(b)), list);
    }
    list
}

impl CoreNodeSubsystemHooks {
    /// The node this VM runs as, if distributed.
    pub(crate) fn node(&self) -> Option<Arc<CoreDreamNode>> {
        self.dist.node()
    }

    /// Starts accepting on a boot node whose `net_kernel` child never attached
    /// (a boot without OTP's `net_sup`). Must run inside the Tokio runtime.
    pub(crate) fn ensure_boot_accepting(&self) -> Result<(), String> {
        let mut state = lock_dist(&self.dist.state);
        if let Some(bound) = state.boot_bound.take() {
            state.boot_runtime = Some(bound.accept().map_err(DistStartError::message)?.runtime);
        }
        Ok(())
    }

    /// Ends every distribution runtime still running when the VM exits. Returns
    /// whether one ran and whether it owned an embedded EPMD.
    pub(crate) async fn finish_shutdown(&self) -> Option<bool> {
        let runtimes: Vec<CoreDistributionRuntime> = {
            let mut state = lock_dist(&self.dist.state);
            state.boot_bound = None;
            [state.boot_runtime.take(), state.runtime.take()]
                .into_iter()
                .flatten()
                .collect()
        };
        let mut ran = None;
        for runtime in runtimes {
            let embedded = runtime
                .epmd_lease()
                .is_some_and(|l| l.ownership() == dreamvm_node::EpmdOwnership::Embedded);
            runtime.finish_shutdown().await;
            ran = Some(ran.unwrap_or(false) || embedded);
        }
        ran
    }
}

impl CoreNodeSubsystemHooks {
    fn ensure_connected(&self, peer: &NodeName, noconnect: bool) -> bool {
        let Some(node) = self.node() else {
            return false;
        };
        if node.is_connected(peer) {
            return true;
        }
        if noconnect || peer == node.local_name() {
            return peer == node.local_name();
        }
        let Some(ref rt) = self.tokio_handle else {
            return false;
        };
        rt.block_on(node.connect_node(peer)).unwrap_or(false)
    }

    fn resolve_slot_peer(&self, slot: NodeSlot) -> Option<NodeName> {
        let (name, _creation) = self.nodes_table.resolve(slot)?;
        NodeName::parse(&name).ok()
    }
}

fn read_ext_pid_from_owner(owner: &RegionOwner, word: RawWord) -> Option<(NodeSlot, u64)> {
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

fn read_ext_ref_from_owner(owner: &RegionOwner, word: RawWord) -> Option<RemoteWireRef> {
    if (word.0 & TAG_MASK) != TAG_BOXED {
        return None;
    }
    owner
        .with_turn_read(word, |read, _| {
            let idx = (word.0 >> 5) as usize;
            RemoteWireRef::from_words(read.space_slice(word.0).get(idx..)?)
        })
        .flatten()
}

fn unpack_proper_list_owner(owner: &RegionOwner, list_w: RawWord) -> Option<Vec<RawWord>> {
    owner
        .with_turn_read(list_w, |read, bw| {
            let mut cur = bw;
            let mut out = Vec::new();
            let mut steps = 0usize;
            while !cur.raw().is_nil() {
                if steps > 65_536 || cur.raw().tag() != TAG_CONS {
                    return None;
                }
                let (h, t) = read.as_cons(cur)?;
                out.push(h.raw());
                cur = t;
                steps += 1;
            }
            Some(out)
        })
        .flatten()
}

fn build_detached_tuple_on_fresh_owner(
    words_fn: impl FnOnce(&mut RegionOwner) -> RawWord,
) -> DetachedTerm {
    let mut owner = RegionOwner::with_capacity(128, 32);
    let root = words_fn(&mut owner);
    DetachedTerm::from_owner(&mut owner, root)
}

fn ensure_young_words(owner: &mut RegionOwner, needed: usize) {
    let required = owner.young_top + needed;
    if required > owner.young.len() {
        owner
            .young
            .resize(required.next_power_of_two().max(64), RawWord(0));
    }
}

fn alloc_local_ref_on_owner(owner: &mut RegionOwner, ref_id: u64) -> RawWord {
    ensure_young_words(owner, 2);
    let top = owner.young_top;
    owner.young[top] = RawWord::local_ref_header();
    owner.young[top + 1] = RawWord(ref_id);
    owner.young_top = top + 2;
    RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
}

fn alloc_tuple_on_owner(owner: &mut RegionOwner, elems: &[RawWord]) -> RawWord {
    if elems.is_empty() {
        return RawWord::EMPTY_TUPLE;
    }
    ensure_young_words(owner, 1 + elems.len());
    owner.try_alloc_tuple(elems).unwrap_or(RawWord::NIL)
}

fn alloc_cons_on_owner(owner: &mut RegionOwner, head: RawWord, tail: RawWord) -> RawWord {
    ensure_young_words(owner, 2);
    owner.try_alloc_cons(head, tail).unwrap_or(RawWord::NIL)
}

impl CoreSubsystemHooks for CoreNodeSubsystemHooks {
    fn on_scheduler_thread_start(&self, _sched_id: u16) {
        let _ = set_current_core_pg_service(Some(Arc::clone(&self.pg_service)));
    }

    fn on_actor_exit(&self, dead_pid: RawWord, _reason_atom: u32, reason: &DetachedTerm) {
        self.pg_service.on_process_exit(dead_pid);
        lock_dist(&self.dist.state)
            .node_monitors
            .retain(|&(pid, _)| pid != dead_pid);
        if let Some(node) = self.node() {
            node.notify_local_process_exit(dead_pid, reason.clone());
        }
    }

    fn dist_is_alive(&self) -> bool {
        self.node().is_some()
    }

    fn dist_longnames(&self) -> Option<bool> {
        self.dist.longnames()
    }

    fn dist_get_net_ticktime(&self) -> u64 {
        self.node()
            .map_or(60, |n| n.net_ticktime().as_secs().max(1))
    }

    fn dist_set_net_ticktime(&self, secs: u64) -> &'static str {
        let (Some(node), Some(rt)) = (self.node(), &self.tokio_handle) else {
            return "ignored";
        };
        let clamped = secs.max(1);
        if node.net_ticktime().as_secs() == clamped {
            return "unchanged";
        }
        rt.block_on(node.set_net_ticktime(Duration::from_secs(clamped)));
        "change_initiated"
    }

    fn dist_nodes(
        &self,
        filter_words: Option<&[RawWord]>,
        atoms: &AtomTable,
    ) -> Result<Vec<u32>, u32> {
        let kinds: Vec<CoreNodesKind> = match filter_words {
            None => vec![CoreNodesKind::Visible],
            Some(words) => {
                let mut v = Vec::with_capacity(words.len());
                for &w in words {
                    let a = w.as_atom().ok_or(ATOM_BADARG)?;
                    let kind = match atoms.resolve(a).as_deref() {
                        Some("visible") => CoreNodesKind::Visible,
                        Some("hidden") => CoreNodesKind::Hidden,
                        Some("connected") => CoreNodesKind::Connected,
                        Some("this") => CoreNodesKind::This,
                        Some("known") => CoreNodesKind::Known,
                        _ => return Err(ATOM_BADARG),
                    };
                    v.push(kind);
                }
                v
            }
        };
        let mut out: Vec<u32> = if let Some(node) = self.node() {
            node.nodes_list(&kinds)
                .into_iter()
                .map(|n| atoms.intern(n.as_str()))
                .collect()
        } else if kinds
            .iter()
            .any(|k| matches!(k, CoreNodesKind::This | CoreNodesKind::Known))
        {
            let cur = self.dir.local_node_atom();
            vec![if cur != 0 {
                cur
            } else {
                atoms.intern("nonode@nohost")
            }]
        } else {
            Vec::new()
        };
        if kinds.contains(&CoreNodesKind::Known) {
            let before = lock_dist(&self.dist.state).known_before.clone();
            for name in before {
                let atom = atoms.intern(&name);
                if !out.contains(&atom) {
                    out.push(atom);
                }
            }
        }
        Ok(out)
    }

    fn dist_connect_node(&self, node_atom: u32, atoms: &AtomTable) -> Result<u32, u32> {
        let (Some(node), Some(rt)) = (self.node(), &self.tokio_handle) else {
            return Ok(atoms.intern("ignored"));
        };
        let Some(name_str) = atoms.resolve(node_atom) else {
            return Ok(atoms.intern("false"));
        };
        if name_str == "nonode@nohost" {
            return Ok(atoms.intern("false"));
        }
        let Ok(peer) = NodeName::parse(&name_str) else {
            return Ok(atoms.intern("false"));
        };
        let ok = rt.block_on(node.connect_node(&peer)).unwrap_or(false);
        Ok(atoms.intern(if ok { "true" } else { "false" }))
    }

    fn dist_disconnect_node(&self, node_atom: u32, atoms: &AtomTable) -> Result<u32, u32> {
        let (Some(node), Some(rt)) = (self.node(), &self.tokio_handle) else {
            return Ok(atoms.intern("ignored"));
        };
        let Some(name_str) = atoms.resolve(node_atom) else {
            return Ok(atoms.intern("false"));
        };
        if name_str == node.local_name().as_str() {
            return Ok(atoms.intern("ignored"));
        }
        let Ok(peer) = NodeName::parse(&name_str) else {
            return Ok(atoms.intern("false"));
        };
        let ok = rt.block_on(node.disconnect_node(&peer)).unwrap_or(false);
        Ok(atoms.intern(if ok { "true" } else { "false" }))
    }

    fn dist_monitor_nodes(
        &self,
        caller_pid: RawWord,
        flag: bool,
        opts: &[RawWord],
        heap: &RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        if let [map_w] = *opts
            && let Some(parsed) = parse_monitor_nodes_map(heap, atoms, map_w)?
        {
            self.dist.monitor_nodes(caller_pid, flag, parsed);
            return Ok(());
        }
        let mut parsed = CoreMonitorNodesOpts::bare();
        for &opt in opts {
            if let Some(a_id) = opt.as_atom() {
                match atoms.resolve(a_id).as_deref() {
                    Some("nodedown_reason") => parsed.reason = true,
                    Some("connection_id") => parsed.conn_id = true,
                    _ => return Err(ATOM_BADARG),
                }
                continue;
            }
            let kv = heap
                .with_turn_read(opt, |read, bw| {
                    if read.tuple_arity(bw)? != 2 {
                        return None;
                    }
                    Some((
                        read.tuple_element_1based(bw, 1)?.as_atom()?,
                        read.tuple_element_1based(bw, 2)?.as_atom()?,
                    ))
                })
                .flatten()
                .ok_or(ATOM_BADARG)?;
            match (
                atoms.resolve(kv.0).as_deref(),
                atoms.resolve(kv.1).as_deref(),
            ) {
                (Some("node_type"), Some("visible")) => parsed.node_type = CoreNodeTypeOpt::Visible,
                (Some("node_type"), Some("hidden")) => parsed.node_type = CoreNodeTypeOpt::Hidden,
                (Some("node_type"), Some("all")) => parsed.node_type = CoreNodeTypeOpt::All,
                (Some("connection_id"), Some("true")) => parsed.conn_id = true,
                (Some("connection_id"), Some("false")) => parsed.conn_id = false,
                (Some("nodedown_reason"), Some("true")) => parsed.reason = true,
                (Some("nodedown_reason"), Some("false")) => parsed.reason = false,
                _ => return Err(ATOM_BADARG),
            }
        }
        self.dist.monitor_nodes(caller_pid, flag, parsed);
        Ok(())
    }

    fn dist_monitor_node(
        &self,
        caller_pid: RawWord,
        node_atom: u32,
        flag: bool,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        self.dist_monitor_node_opts(caller_pid, node_atom, flag, false, atoms)
    }

    fn dist_monitor_node_opts(
        &self,
        caller_pid: RawWord,
        node_atom: u32,
        flag: bool,
        allow_passive_connect: bool,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let (Some(node), Some(rt)) = (self.node(), &self.tokio_handle) else {
            return dreamvm_core_actor::monitor_node_when_not_alive(node_atom, atoms);
        };
        let Some(name_str) = atoms.resolve(node_atom) else {
            return Err(ATOM_BADARG);
        };
        match NodeName::parse(&name_str) {
            Ok(peer) => {
                rt.block_on(node.monitor_node_connect(
                    caller_pid,
                    &peer,
                    flag,
                    allow_passive_connect,
                ));
            }
            Err(_) => {
                if flag {
                    let nodedown = atoms.intern("nodedown");
                    let payload = build_detached_tuple_on_fresh_owner(|owner| {
                        alloc_tuple_on_owner(
                            owner,
                            &[RawWord::atom(nodedown), RawWord::atom(node_atom)],
                        )
                    });
                    let _ = self.dir.send_signal(
                        caller_pid,
                        SignalEnvelope::Message {
                            from: RawWord::atom(node_atom),
                            payload,
                        },
                    );
                }
            }
        }
        Ok(())
    }

    fn dist_send_remote_pid(
        &self,
        _caller_pid: RawWord,
        remote_pid_word: RawWord,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        heap: &mut RegionOwner,
        _atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        let Some(node) = self.node() else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        let (to_slot, remote_id_serial) =
            read_ext_pid_from_owner(heap, remote_pid_word).ok_or(ATOM_BADARG)?;
        let Some(peer) = self.resolve_slot_peer(to_slot) else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        if !self.ensure_connected(&peer, noconnect) {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        }
        let det = DetachedTerm::from_owner(heap, msg_word);
        match node.send_detached_to_pid(&peer, to_slot, remote_id_serial, det, None) {
            Ok(()) => Ok("ok"),
            Err(CoreNodeError::TxQueueFull { .. }) if nosuspend => Ok("nosuspend"),
            Err(_) => Ok("ok"),
        }
    }

    fn dist_send_remote_alias(
        &self,
        caller_pid: RawWord,
        remote_alias_ref_word: RawWord,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        heap: &mut RegionOwner,
        _atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        let Some(node) = self.node() else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        let wire_ref = read_ext_ref_from_owner(heap, remote_alias_ref_word).ok_or(ATOM_BADARG)?;
        let Some(peer) = self.resolve_slot_peer(wire_ref.node_slot) else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        if !self.ensure_connected(&peer, noconnect) {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        }
        let det = DetachedTerm::from_owner(heap, msg_word);
        match node.alias_send(&peer, caller_pid, wire_ref, det) {
            Ok(()) => Ok("ok"),
            Err(CoreNodeError::TxQueueFull { .. }) if nosuspend => Ok("nosuspend"),
            Err(_) => Ok("ok"),
        }
    }

    fn dist_send_remote_reg(
        &self,
        caller_pid: RawWord,
        reg_atom: u32,
        node_atom: u32,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        let Some(node) = self.node() else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        let Some(name_str) = atoms.resolve(node_atom) else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        let Ok(peer) = NodeName::parse(&name_str) else {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        };
        if !self.ensure_connected(&peer, noconnect) {
            return Ok(if noconnect { "noconnect" } else { "ok" });
        }
        let det = DetachedTerm::from_owner(heap, msg_word);
        match node.reg_send_detached(&peer, caller_pid, reg_atom, det, None) {
            Ok(()) => Ok("ok"),
            Err(CoreNodeError::TxQueueFull { .. }) if nosuspend => Ok("nosuspend"),
            Err(_) => Ok("ok"),
        }
    }

    fn dist_link_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        trap_exit: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let Some(node) = self.node() else {
            return Err(ATOM_BADARG);
        };
        let (to_slot, remote_id_serial) =
            read_ext_pid_from_owner(heap, remote_pid_word).ok_or(ATOM_BADARG)?;
        let noconn = atoms.intern("noconnection");
        let Some(peer) = self.resolve_slot_peer(to_slot) else {
            return Err(noconn);
        };
        if !self.ensure_connected(&peer, false)
            || node
                .link(&peer, caller_pid, to_slot, remote_id_serial)
                .is_err()
        {
            if trap_exit {
                let pid_det = DetachedTerm::from_owner(heap, remote_pid_word);
                let payload = build_detached_tuple_on_fresh_owner(|owner| {
                    let pid_w = pid_det.materialize_into(owner);
                    alloc_tuple_on_owner(
                        owner,
                        &[RawWord::atom(ATOM_EXIT_UPPER), pid_w, RawWord::atom(noconn)],
                    )
                });
                let _ = self.dir.send_signal(
                    caller_pid,
                    SignalEnvelope::Message {
                        from: RawWord::atom(atoms.intern(peer.as_str())),
                        payload,
                    },
                );
                return Ok(());
            }
            return Err(noconn);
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
        let Some(node) = self.node() else {
            return Ok(());
        };
        let Some((to_slot, remote_id_serial)) = read_ext_pid_from_owner(heap, remote_pid_word)
        else {
            return Ok(());
        };
        let Some(peer) = self.resolve_slot_peer(to_slot) else {
            return Ok(());
        };
        if node.is_connected(&peer) {
            let unlink_id = self.next_unlink_id.fetch_add(1, Ordering::Relaxed);
            let _ = node.unlink_id(&peer, unlink_id, caller_pid, to_slot, remote_id_serial);
        }
        Ok(())
    }

    fn dist_monitor_remote(
        &self,
        caller_pid: RawWord,
        target_word: RawWord,
        mon_ref_id: u64,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let Some(node) = self.node() else {
            return Err(ATOM_BADARG);
        };
        let noconn = atoms.intern("noconnection");
        let parsed: Option<(NodeName, CoreMonitorTarget)> =
            if let Some((slot, id_ser)) = read_ext_pid_from_owner(heap, target_word) {
                self.resolve_slot_peer(slot).map(|peer| {
                    (
                        peer,
                        CoreMonitorTarget::Pid {
                            node_slot: slot,
                            packed_id_serial: id_ser,
                        },
                    )
                })
            } else {
                heap.with_turn_read(target_word, |read, bw| {
                    if read.tuple_arity(bw)? != 2 {
                        return None;
                    }
                    let reg_a = read.tuple_element_1based(bw, 1)?.as_atom()?;
                    let nd_a = read.tuple_element_1based(bw, 2)?.as_atom()?;
                    let nd_str = atoms.resolve(nd_a)?;
                    let peer = NodeName::parse(&nd_str).ok()?;
                    Some((peer, CoreMonitorTarget::RegisteredName { name_atom: reg_a }))
                })
                .flatten()
            };

        let Some((peer, mon_target)) = parsed else {
            let target_det = DetachedTerm::from_owner(heap, target_word);
            let payload = build_detached_tuple_on_fresh_owner(|owner| {
                let obj_w = target_det.materialize_into(owner);
                let ref_w = alloc_local_ref_on_owner(owner, mon_ref_id);
                alloc_tuple_on_owner(
                    owner,
                    &[
                        RawWord::atom(ATOM_DOWN),
                        ref_w,
                        RawWord::atom(ATOM_PROCESS),
                        obj_w,
                        RawWord::atom(noconn),
                    ],
                )
            });
            let _ = self.dir.send_signal(
                caller_pid,
                SignalEnvelope::Message {
                    from: RawWord::nil(),
                    payload,
                },
            );
            return Ok(());
        };

        if self.ensure_connected(&peer, false)
            && node
                .monitor_p(&peer, caller_pid, mon_target, mon_ref_id)
                .is_ok()
        {
            self.remote_monitors
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(mon_ref_id, (peer, mon_target));
            return Ok(());
        }

        let target_det = DetachedTerm::from_owner(heap, target_word);
        let payload = build_detached_tuple_on_fresh_owner(|owner| {
            let obj_w = target_det.materialize_into(owner);
            let ref_w = alloc_local_ref_on_owner(owner, mon_ref_id);
            alloc_tuple_on_owner(
                owner,
                &[
                    RawWord::atom(ATOM_DOWN),
                    ref_w,
                    RawWord::atom(ATOM_PROCESS),
                    obj_w,
                    RawWord::atom(noconn),
                ],
            )
        });
        let _ = self.dir.send_signal(
            caller_pid,
            SignalEnvelope::Message {
                from: RawWord::atom(atoms.intern(peer.as_str())),
                payload,
            },
        );
        Ok(())
    }

    fn dist_demonitor_remote(&self, caller_pid: RawWord, mon_ref_id: u64) {
        let entry = self
            .remote_monitors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&mon_ref_id);
        if let (Some(node), Some((peer, target))) = (self.node(), entry) {
            let _ = node.demonitor_p(&peer, caller_pid, target, mon_ref_id);
        }
    }

    fn dist_exit_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        reason_word: RawWord,
        heap: &mut RegionOwner,
        _atoms: &AtomTable,
    ) -> Result<(), u32> {
        let Some(node) = self.node() else {
            return Err(ATOM_BADARG);
        };
        let (to_slot, remote_id_serial) =
            read_ext_pid_from_owner(heap, remote_pid_word).ok_or(ATOM_BADARG)?;
        let Some(peer) = self.resolve_slot_peer(to_slot) else {
            return Ok(());
        };
        if self.ensure_connected(&peer, false) {
            let det = DetachedTerm::from_owner(heap, reason_word);
            let _ = node.exit2(&peer, caller_pid, to_slot, remote_id_serial, det);
        }
        Ok(())
    }

    fn dist_get_cookie(&self, peer_node_atom: Option<u32>, atoms: &AtomTable) -> Result<u32, u32> {
        let Some(node) = self.node() else {
            return Ok(atoms.intern("nocookie"));
        };
        let cookie_str = match peer_node_atom {
            None => node.default_cookie(),
            Some(pa) => match atoms.resolve(pa).and_then(|s| NodeName::parse(&s).ok()) {
                Some(peer) => node.cookie_for(&peer),
                None => node.default_cookie(),
            },
        };
        Ok(atoms.intern(&cookie_str))
    }

    fn dist_set_cookie(
        &self,
        peer_node_atom: Option<u32>,
        cookie_atom: u32,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let Some(node) = self.node() else {
            return Err(atoms.intern("distribution_not_started"));
        };
        let cookie_str = atoms.resolve(cookie_atom).ok_or(ATOM_BADARG)?;
        match peer_node_atom {
            None => node.set_default_cookie(cookie_str),
            Some(pa) => {
                let s = atoms.resolve(pa).ok_or(ATOM_BADARG)?;
                if let Ok(peer) = NodeName::parse(&s) {
                    node.set_peer_cookie(&peer, cookie_str);
                } else {
                    node.set_default_cookie(cookie_str);
                }
            }
        }
        Ok(())
    }

    fn dist_start(
        &self,
        caller_pid: RawWord,
        reply_ref_id: u64,
        request: CoreDistStartRequest,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let name = atoms.resolve(request.name_atom).ok_or(ATOM_BADARG)?;
        let qualified_name = match DistBringup::qualify(&name, request.longnames) {
            Ok(qualified) => qualified,
            Err(text) => {
                self.dist
                    .reply(caller_pid, reply_ref_id, DistReply::InfoMsg(text));
                return Ok(());
            }
        };
        {
            let mut state = lock_dist(&self.dist.state);
            if let Some(node) = &state.node {
                // A `-sname`/`-name` boot: `kernel_sup`'s own `net_sup` starts its
                // `net_kernel` child for the node the daemon already brought up.
                if node.local_name().as_str() != qualified_name {
                    return Err(atoms.intern("already_started"));
                }
                let node = Arc::clone(node);
                if let Some(bound) = state.boot_bound.take() {
                    let Some(rt) = &self.tokio_handle else {
                        return Err(atoms.intern("not_supported"));
                    };
                    let _enter = rt.enter();
                    match bound.accept() {
                        Ok(started) => state.boot_runtime = Some(started.runtime),
                        Err(error) => {
                            drop(state);
                            let text = error.message();
                            tracing::warn!("boot node could not start accepting: {text}");
                            self.dist
                                .reply(caller_pid, reply_ref_id, DistReply::Failed(text));
                            return Ok(());
                        }
                    }
                }
                node.notify_local_nodeup();
                drop(state);
                self.dist.reply(caller_pid, reply_ref_id, DistReply::Ok);
                return Ok(());
            }
            if state.starting {
                return Err(atoms.intern("already_started"));
            }
            if self.dist.bringup.is_none() || self.tokio_handle.is_none() {
                return Err(atoms.intern("not_supported"));
            }
            state.starting = true;
        }
        let (Some(bringup), Some(rt)) = (&self.dist.bringup, &self.tokio_handle) else {
            return Err(atoms.intern("not_supported"));
        };
        let slot = Arc::clone(&self.dist);
        let bringup = Arc::clone(bringup);
        rt.spawn(async move {
            let started = bringup
                .bind(DistOptions {
                    qualified_name: qualified_name.clone(),
                    hidden: request.hidden,
                    net_ticktime: Some(Duration::from_millis(request.net_ticktime_ms)),
                    tick_intensity: Some(request.tick_intensity),
                })
                .await
                .and_then(|bound| {
                    tracing::info!("{}", bound.listening_note(bringup.config()));
                    bound.accept()
                });
            slot.finish_start(
                caller_pid,
                reply_ref_id,
                request.longnames,
                started,
                &qualified_name,
            );
        });
        Ok(())
    }

    fn dist_connection_id(&self, node_atom: u32, atoms: &AtomTable) -> Option<u64> {
        let node = self.node()?;
        let peer = NodeName::parse(&atoms.resolve(node_atom)?).ok()?;
        node.peer_connection_id(&peer)
    }

    fn dist_stop(&self) -> bool {
        let Some(rt) = &self.tokio_handle else {
            return false;
        };
        let (node, runtime, replaced) = {
            let mut state = lock_dist(&self.dist.state);
            let Some(runtime) = state.runtime.take() else {
                return false;
            };
            state.longnames = None;
            if let Some(node) = &state.node {
                let known = node.nodes_list(&[CoreNodesKind::Known]);
                state
                    .known_before
                    .extend(known.into_iter().map(|n| n.as_str().to_owned()));
            }
            (state.node.take(), runtime, state.replaced_identity.take())
        };
        if let Some((node_atom, identity)) = replaced {
            self.dist.dir.set_local_node_atom(node_atom);
            self.dist.code_server.set_local_vm_identity(identity);
        }
        // Peers go down first; then the node itself, as OTP's `set_node_not_alive`.
        rt.spawn(async move {
            runtime.finish_shutdown().await;
            if let Some(node) = node {
                node.notify_local_nodedown();
            }
        });
        true
    }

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
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(u64, bool), u32> {
        let raw_args = unpack_proper_list_owner(heap, arg_list_word).ok_or(ATOM_BADARG)?;
        let Ok(arity) = u8::try_from(raw_args.len()) else {
            return Err(ATOM_BADARG);
        };
        let raw_opts = unpack_proper_list_owner(heap, opts_list_word).ok_or(ATOM_BADARG)?;

        // OTP's sender (`erts_internal_dist_spawn_request_4`, `dist.c:5826`) intercepts only
        // `{reply_tag, _}`, `{reply, _}`, `{monitor, _}` and `{link, _}`, and forwards every
        // other option VERBATIM: the receiver alone decides what it accepts. The intercepted
        // tuples are dropped from the wire list, `{monitor, _}` / `{link, _}` reappear as the
        // bare atoms at its head (`[link, monitor | Rest]`), and an invalid value answers a
        // local `badopt` spawn reply for `spawn_request` (`badarg` for `spawn_opt`).
        let mut mon_opt = false;
        let mut reply_mode = OutboundSpawnReplyMode::Yes;
        let mut reply_tag_det: Option<DetachedTerm> = None;
        let mut monitor_tag_det: Option<DetachedTerm> = None;
        let mut add_link = false;
        let mut add_monitor = false;
        let mut forwarded: Vec<RawWord> = Vec::with_capacity(raw_opts.len());
        let mut invalid_value = false;

        for opt in raw_opts {
            if let Some(a_id) = opt.as_atom() {
                if atoms.resolve(a_id).as_deref() == Some("monitor") {
                    mon_opt = true;
                }
                forwarded.push(opt);
                continue;
            }
            let Some((key, value)) = heap
                .with_turn_read(opt, |read, bw| {
                    if read.tuple_arity(bw)? != 2 {
                        return None;
                    }
                    Some((
                        read.tuple_element_1based(bw, 1)?.raw(),
                        read.tuple_element_1based(bw, 2)?.raw(),
                    ))
                })
                .flatten()
            else {
                forwarded.push(opt);
                continue;
            };
            match key.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
                Some("reply_tag") => {
                    if is_spawn_opt {
                        return Err(ATOM_BADARG);
                    }
                    reply_tag_det = Some(DetachedTerm::from_owner(heap, value));
                }
                Some("reply") => {
                    reply_mode = match value.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
                        Some("yes") => OutboundSpawnReplyMode::Yes,
                        Some("no") => OutboundSpawnReplyMode::No,
                        Some("error_only") => OutboundSpawnReplyMode::ErrorOnly,
                        Some("success_only") => OutboundSpawnReplyMode::SuccessOnly,
                        _ if is_spawn_opt => return Err(ATOM_BADARG),
                        _ => {
                            invalid_value = true;
                            break;
                        }
                    };
                    if is_spawn_opt {
                        return Err(ATOM_BADARG);
                    }
                }
                Some("monitor") => match parse_monitor_opts(heap, atoms, value) {
                    Some(tag) => {
                        if tag.is_some() {
                            monitor_tag_det = tag;
                        }
                        mon_opt = true;
                        add_monitor = true;
                    }
                    None if is_spawn_opt => return Err(ATOM_BADARG),
                    None => {
                        invalid_value = true;
                        break;
                    }
                },
                Some("link") => {
                    if !link_opts_valid(heap, atoms, value) {
                        if is_spawn_opt {
                            return Err(ATOM_BADARG);
                        }
                        invalid_value = true;
                        break;
                    }
                    add_link = true;
                }
                _ => forwarded.push(opt),
            }
        }

        let mut wire_opts_words: Vec<RawWord> = Vec::with_capacity(forwarded.len() + 2);
        if add_link {
            wire_opts_words.push(RawWord::atom(atoms.intern("link")));
        }
        if add_monitor {
            wire_opts_words.push(RawWord::atom(atoms.intern("monitor")));
        }
        wire_opts_words.extend(forwarded);

        let req_ref_id = alloc_kernel_ref_id();
        let args_det = DetachedTerm::from_owner(heap, arg_list_word);
        let wire_opts_det = {
            let mut list_w = RawWord::nil();
            for &w in wire_opts_words.iter().rev() {
                list_w = alloc_cons_on_owner(heap, w, list_w);
            }
            DetachedTerm::from_owner(heap, list_w)
        };

        let send_error_reply = |err_atom: u32| {
            if is_spawn_opt
                || matches!(
                    reply_mode,
                    OutboundSpawnReplyMode::Yes | OutboundSpawnReplyMode::ErrorOnly
                )
            {
                let spawn_reply_atom = atoms.intern("spawn_reply");
                let payload = build_detached_tuple_on_fresh_owner(|owner| {
                    let tag_w = match reply_tag_det {
                        Some(ref dt) => dt.materialize_into(owner),
                        None => RawWord::atom(spawn_reply_atom),
                    };
                    let ref_w = alloc_local_ref_on_owner(owner, req_ref_id);
                    alloc_tuple_on_owner(
                        owner,
                        &[
                            tag_w,
                            ref_w,
                            RawWord::atom(ATOM_ERROR),
                            RawWord::atom(err_atom),
                        ],
                    )
                });
                let _ = self.dir.send_signal(
                    caller_pid,
                    SignalEnvelope::Message {
                        from: RawWord::nil(),
                        payload,
                    },
                );
            }
        };

        if invalid_value {
            send_error_reply(atoms.intern("badopt"));
            return Ok((req_ref_id, mon_opt));
        }
        let noconn = atoms.intern("noconnection");
        let Some(node) = self.node() else {
            send_error_reply(noconn);
            return Ok((req_ref_id, mon_opt));
        };
        let Some(peer_str) = atoms.resolve(node_atom) else {
            send_error_reply(noconn);
            return Ok((req_ref_id, mon_opt));
        };
        let Ok(peer) = NodeName::parse(&peer_str) else {
            send_error_reply(noconn);
            return Ok((req_ref_id, mon_opt));
        };
        if !self.ensure_connected(&peer, false) {
            send_error_reply(noconn);
            return Ok((req_ref_id, mon_opt));
        }
        if node
            .spawn_request_with_policy(
                &peer,
                req_ref_id,
                caller_pid,
                group_leader,
                mod_atom,
                fun_atom,
                arity,
                wire_opts_det,
                args_det,
                reply_mode,
                reply_tag_det.clone(),
                monitor_tag_det,
            )
            .is_err()
        {
            send_error_reply(noconn);
        }
        Ok((req_ref_id, mon_opt))
    }
}

/// `net_kernel:monitor_nodes/2` with an options map: the checks of `dist.c:6740-6800`,
/// returning `Ok(None)` when `map_w` is not a map. The map selects map-shaped `Info`
/// unless it carries `list => true`, and every key must be one OTP knows.
fn parse_monitor_nodes_map(
    heap: &RegionOwner,
    atoms: &AtomTable,
    map_w: RawWord,
) -> Result<Option<CoreMonitorNodesOpts>, u32> {
    let Some(pairs) = heap
        .with_turn_read(map_w, |read, bw| {
            let hdr = read.space_slice(bw.raw().0).get(bw.raw().ptr_index())?.0;
            let sub = hdr & HDR_SUBTAG_MASK;
            (sub == dreamvm_core_word::HDR_FLATMAP || sub == dreamvm_core_word::HDR_HAMT_NODE)
                .then(|| dreamvm_core_heap::term_cmp::collect_map_pairs(read, map_w))
        })
        .flatten()
    else {
        return Ok(None);
    };
    let mut parsed = CoreMonitorNodesOpts::info_map(CoreNodeTypeOpt::None, false);
    let name = |w: RawWord| w.as_atom().and_then(|a| atoms.resolve(a));
    for (k, v) in pairs {
        match (name(k).as_deref(), name(v).as_deref()) {
            (Some("list"), Some("true")) => parsed.info_map = false,
            (Some("connection_id"), Some(b @ ("true" | "false"))) => parsed.conn_id = b == "true",
            (Some("node_type"), Some("visible")) => parsed.node_type = CoreNodeTypeOpt::Visible,
            (Some("node_type"), Some("hidden")) => parsed.node_type = CoreNodeTypeOpt::Hidden,
            (Some("node_type"), Some("all")) => parsed.node_type = CoreNodeTypeOpt::All,
            (Some("nodedown_reason"), Some(b @ ("true" | "false"))) => {
                parsed.reason = b == "true";
            }
            _ => return Err(ATOM_BADARG),
        }
    }
    Ok(Some(parsed))
}

/// `erts_monitor_opts/2` (`bif.c:697`): `Some(tag)` for a valid `{monitor, Opts}` list,
/// `None` when OTP answers `~0`.
fn parse_monitor_opts(
    heap: &mut RegionOwner,
    atoms: &AtomTable,
    opts: RawWord,
) -> Option<Option<DetachedTerm>> {
    let items = unpack_proper_list_owner(heap, opts)?;
    let mut tag = None;
    for item in items {
        if item.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("priority") {
            continue;
        }
        let (key, value) = heap
            .with_turn_read(item, |read, bw| {
                if read.tuple_arity(bw)? != 2 {
                    return None;
                }
                Some((
                    read.tuple_element_1based(bw, 1)?.raw(),
                    read.tuple_element_1based(bw, 2)?.raw(),
                ))
            })
            .flatten()?;
        match key.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
            Some("alias") => {
                let mode = value.as_atom().and_then(|a| atoms.resolve(a));
                if !matches!(
                    mode.as_deref(),
                    Some("explicit_unalias" | "demonitor" | "reply_demonitor")
                ) {
                    return None;
                }
            }
            Some("tag") => tag = Some(DetachedTerm::from_owner(heap, value)),
            _ => return None,
        }
    }
    Some(tag)
}

/// `erts_link_opts/2` (`bif.c:670`): a proper list of `priority` atoms.
fn link_opts_valid(heap: &mut RegionOwner, atoms: &AtomTable, opts: RawWord) -> bool {
    unpack_proper_list_owner(heap, opts).is_some_and(|items| {
        items
            .iter()
            .all(|w| w.as_atom().and_then(|a| atoms.resolve(a)).as_deref() == Some("priority"))
    })
}

/// Executes `dreamvm run` on [`CoreVm`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_cmd_on_core_vm(
    run_target: &RunTarget,
    resolved: &Path,
    module: &str,
    function: &str,
    arity: u32,
    args: &[erly_etf::Term],
    code_path: CodePath,
    bundle: &RuntimeBundle,
    mode: CoreEngineMode,
) -> ExitCode {
    std::thread::scope(|s| {
        match std::thread::Builder::new()
            .name("dreamvm-core-run".into())
            .stack_size(dreamvm_core_exec::BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                dreamvm_alloc::use_thread_caches();
                run_cmd_on_core_vm_inner(
                    run_target, resolved, module, function, arity, args, code_path, bundle, mode,
                )
            }) {
            Ok(h) => match h.join() {
                Ok(code) => code,
                Err(payload) => std::panic::resume_unwind(payload),
            },
            Err(err) => {
                eprintln!("error: failed to spawn scheduler thread: {err}");
                ExitCode::from(EXIT_INTERNAL)
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn run_cmd_on_core_vm_inner(
    run_target: &RunTarget,
    resolved: &Path,
    module: &str,
    function: &str,
    arity: u32,
    args: &[erly_etf::Term],
    mut code_path: CodePath,
    bundle: &RuntimeBundle,
    mode: CoreEngineMode,
) -> ExitCode {
    let Ok(arity_u8) = u8::try_from(arity) else {
        eprintln!("error: MFA arity {arity} exceeds maximum BEAM arity (255)");
        return ExitCode::from(EXIT_LOAD_ERROR);
    };

    let has_kernel_ebin = code_path.get_path().iter().any(|p| {
        p.parent()
            .and_then(|parent| parent.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "kernel" || n.starts_with("kernel-"))
    });
    if !has_kernel_ebin {
        let (otp_ebins, embedded_otp, _) = daemon_cmd::discover_otp_ebins_for_core_vm(None, bundle);
        if !otp_ebins.is_empty() {
            code_path.add_paths(otp_ebins);
        }
        if let Some(arch) = embedded_otp {
            code_path.add_embedded_archive(arch);
        }
    }

    let (sched_total, sched_online) = parse_schedulers_from_tokens_and_env(&[], true);
    let mut vm = match build_core_vm_configured(
        mode,
        sched_total,
        sched_online,
        CoreVmLimits::default(),
        std::sync::Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
    ) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(EXIT_INTERNAL);
        }
    };
    let _hooks = install_core_vm_subsystems(&vm, CoreDistAttachment::Unavailable, None);
    vm.configure_code_path(code_path.clone());

    let load_res = match run_target {
        RunTarget::File => vm.load_file(resolved),
        RunTarget::Module(target_mod) => {
            let mod_name = target_mod.as_str();
            match code_path.resolve_module(target_mod) {
                Ok(Some(res_mod)) => vm.load_bytes(&res_mod.bytes, mod_name),
                Ok(None) => {
                    eprintln!("error: bundled module {mod_name:?} disappeared during load");
                    return ExitCode::from(EXIT_LOAD_ERROR);
                }
                Err(err) => {
                    eprintln!("error: could not read bundled module {mod_name:?}: {err}");
                    return ExitCode::from(EXIT_LOAD_ERROR);
                }
            }
        }
    };
    if let Err(err) = load_res {
        eprintln!("error: load failed for {}: {err}", resolved.display());
        return ExitCode::from(EXIT_LOAD_ERROR);
    }

    match vm.check_module_export(module, function, arity_u8) {
        Ok(()) => {}
        Err(false) => {
            eprintln!("error: no module named {module:?} was loaded");
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
        Err(true) => {
            eprintln!("error: {module}:{function}/{arity} is not exported");
            return ExitCode::from(EXIT_LOAD_ERROR);
        }
    }

    if let Err(err) = vm.ensure_kernel_io() {
        eprintln!("error: kernel I/O initialization failed: {err}");
        return ExitCode::from(EXIT_INTERNAL);
    }

    match vm.run_scheduled_etf(module, function, args) {
        Ok(CoreExecOutcome::Value(result)) => {
            if let Some(rendered) =
                crate::result_format::pretty_format_result(&mut vm, &result, bundle.otp_archive())
            {
                print!("{rendered}");
            } else {
                println!("{}", erly_dialect::Dialect::Erlang.term(&result));
            }
            ExitCode::from(EXIT_SUCCESS)
        }
        Ok(CoreExecOutcome::Halted(code)) => {
            ExitCode::from(daemon_cmd::halt_code_for_exit(&vm, code))
        }
        Ok(CoreExecOutcome::Exception { class, reason }) => {
            eprintln!(
                "error: runtime exception: {class}:{}\n[]",
                erly_dialect::Dialect::Erlang.term(&reason),
            );
            ExitCode::from(EXIT_EXCEPTION)
        }
        Err(CoreVmError::BeamLoad { label, detail }) => {
            eprintln!("error: load error ({label}): {detail}");
            ExitCode::from(EXIT_LOAD_ERROR)
        }
        Err(other) => {
            eprintln!("error: runtime fault: {other}");
            ExitCode::from(EXIT_INTERNAL)
        }
    }
}
