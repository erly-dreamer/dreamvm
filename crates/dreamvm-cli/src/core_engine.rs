#![forbid(unsafe_code)]

//! CLI adapter for the generational `dreamvm-core-*` runtime (`DREAMVM_ENGINE`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm::{CoreExecOutcome, CoreJitBackend, CoreVm, CoreVmConfig, CoreVmError};
use dreamvm_bif_pg::core_pg::{CorePgService, set_current_core_pg_service};
use dreamvm_core_actor::{
    CoreSubsystemHooks, DetachedTerm, PidSlotDirectory, SignalEnvelope, alloc_kernel_ref_id,
};
use dreamvm_core_code::{CodePath, CodePathSources, EMBEDDED_ELIXIR_ROOT, RuntimeBundle};
use dreamvm_core_heap::etf_wire::{EXT_KIND_PID, EXT_KIND_REF};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_DOWN, ATOM_ERROR, ATOM_EXIT_UPPER, ATOM_PROCESS, AtomTable, HDR_EXTERNAL_ID,
    HDR_SUBTAG_MASK, HeaderWord, NodeIdentityTable, NodeSlot, RawWord, SPACE_YOUNG, TAG_BOXED,
    TAG_CONS, TAG_MASK,
};
use dreamvm_distribution::core_dist::{CoreMonitorTarget, OutboundSpawnReplyMode, RemoteWireRef};
use dreamvm_node::core_node::{
    CoreDreamNode, CoreMonitorNodesOpts, CoreNodeError, CoreNodeTypeOpt, CoreNodesKind,
};
use erly_symbols::NodeName;

use crate::{
    EXIT_EXCEPTION, EXIT_INTERNAL, EXIT_LOAD_ERROR, EXIT_SUCCESS, RunTarget, daemon_cmd,
    direct_mix_cli_args, discover_elixir_root, elixir_erl_options_env, elixir_root_lib,
    parse_elixir_launcher_args,
};

/// Selected execution mode for `dreamvm-core-*` when `DREAMVM_ENGINE` opts in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CoreEngineMode {
    /// Bytecode interpreter over `dreamvm-core-exec`.
    Interp,
    /// Tiered Cranelift W^X native JIT over `dreamvm-core-jit` + `dreamvm-core-exec`.
    Jit,
}

/// Inspects `DREAMVM_ENGINE` to determine whether this CLI invocation runs on [`CoreVm`].
///
/// Unset or `"legacy"` / `"v1"` keeps the existing scheduler path active until the Wave 6 cutover.
pub(crate) fn selected_mode() -> Option<CoreEngineMode> {
    let raw = std::env::var("DREAMVM_ENGINE").ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "core" | "core-jit" | "jit" => Some(CoreEngineMode::Jit),
        "core-interp" | "interp" => Some(CoreEngineMode::Interp),
        _ => None,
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

pub(crate) fn build_core_vm_configured(
    mode: CoreEngineMode,
    schedulers_total: usize,
    schedulers_online: usize,
    unicode_io: bool,
) -> Result<CoreVm, String> {
    let total = schedulers_total.clamp(1, 1024);
    let online = schedulers_online.clamp(1, total);
    let cfg = CoreVmConfig {
        schedulers: total,
        multi_threaded: total > 1,
        reduction_budget: 2_000,
        max_turns: usize::MAX,
        unicode_io,
        seed: 0xC0DE_2905_2026,
    };
    let mut vm = CoreVm::with_config(cfg);
    vm.set_online_schedulers(online);
    vm.enable_real_time_clock();
    if mode == CoreEngineMode::Jit {
        let backend = CraneliftCoreJitBackend::new()
            .map_err(|e| format!("failed to initialize Cranelift JIT backend: {e}"))?;
        vm.set_jit_backend(Some(Box::new(backend)));
    }
    Ok(vm)
}

fn default_unicode_io() -> bool {
    for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Ok(val) = std::env::var(var)
            && !val.is_empty()
        {
            let upper = val.to_ascii_uppercase();
            return upper.contains("UTF-8") || upper.contains("UTF8");
        }
    }
    true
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

/// Installs [`CorePgService`] and optional [`CoreDreamNode`] distribution hooks onto `vm`.
pub(crate) fn install_core_vm_subsystems(
    vm: &CoreVm,
    node: Option<Arc<CoreDreamNode>>,
    longnames: Option<bool>,
    tokio_handle: Option<tokio::runtime::Handle>,
) -> Arc<CorePgService> {
    let (node_name, creation) = match &node {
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

    let hooks = Arc::new(CoreNodeSubsystemHooks {
        dir: Arc::clone(vm.dir()),
        pg_service: Arc::clone(&pg_service),
        node,
        longnames,
        tokio_handle,
        nodes_table,
        remote_monitors: Mutex::new(HashMap::new()),
        next_unlink_id: AtomicU64::new(1),
    });
    vm.set_external_subsystem_hooks(Some(hooks));
    pg_service
}

struct CoreNodeSubsystemHooks {
    dir: Arc<PidSlotDirectory>,
    pg_service: Arc<CorePgService>,
    node: Option<Arc<CoreDreamNode>>,
    longnames: Option<bool>,
    tokio_handle: Option<tokio::runtime::Handle>,
    nodes_table: Arc<NodeIdentityTable>,
    remote_monitors: Mutex<HashMap<u64, (NodeName, CoreMonitorTarget)>>,
    next_unlink_id: AtomicU64,
}

impl CoreNodeSubsystemHooks {
    fn ensure_connected(&self, peer: &NodeName, noconnect: bool) -> bool {
        let Some(ref node) = self.node else {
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
            let tail = read.space_slice(word.0).get(idx..idx + 2)?;
            let hdr = tail.first()?.0;
            if (hdr & HDR_SUBTAG_MASK) != HDR_EXTERNAL_ID
                || (HeaderWord(hdr).flags() & 0b11) != EXT_KIND_REF
            {
                return None;
            }
            let w1 = tail.get(1)?.0;
            let payload = RawWord::header_payload(hdr) as u64;
            let slot = NodeSlot((payload & 0x1_FFFF) as u32);
            let id0 = w1 as u32;
            let id1 = (w1 >> 32) as u32;
            let id2 = (payload >> 17) as u32;
            Some(RemoteWireRef {
                node_slot: slot,
                ids: [id0, id1, id2],
            })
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

fn alloc_local_ref_on_owner(owner: &mut RegionOwner, ref_id: u64) -> RawWord {
    if owner.young_top + 2 <= owner.young.len() {
        let top = owner.young_top;
        owner.young[top] = RawWord::local_ref_header();
        owner.young[top + 1] = RawWord(ref_id);
        owner.young_top = top + 2;
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
    } else if let Some((mut w, ov)) =
        owner.with_heap_mut(|h| h.overflow_mut().alloc_local_ref(ref_id))
    {
        if ov.is_some() {
            owner.collect_minor(core::slice::from_mut(&mut w), ov.as_ref());
        }
        w
    } else {
        RawWord::NIL
    }
}

fn alloc_tuple_on_owner(owner: &mut RegionOwner, elems: &[RawWord]) -> RawWord {
    if let Some(w) = owner.try_alloc_tuple(elems) {
        return w;
    }
    if let Some((mut w, ov)) = owner.with_heap_mut(|h| h.overflow_mut().alloc_tuple(elems)) {
        if ov.is_some() {
            owner.collect_minor(core::slice::from_mut(&mut w), ov.as_ref());
        }
        w
    } else {
        RawWord::NIL
    }
}

fn alloc_cons_on_owner(owner: &mut RegionOwner, head: RawWord, tail: RawWord) -> RawWord {
    if let Some(w) = owner.try_alloc_cons(head, tail) {
        return w;
    }
    if let Some((mut w, ov)) = owner.with_heap_mut(|h| h.overflow_mut().alloc_cons(head, tail)) {
        if ov.is_some() {
            owner.collect_minor(core::slice::from_mut(&mut w), ov.as_ref());
        }
        w
    } else {
        RawWord::NIL
    }
}

impl CoreSubsystemHooks for CoreNodeSubsystemHooks {
    fn on_scheduler_thread_start(&self, _sched_id: u16) {
        let _ = set_current_core_pg_service(Some(Arc::clone(&self.pg_service)));
    }

    fn on_actor_exit(&self, dead_pid: RawWord, _reason_atom: u32, reason: &DetachedTerm) {
        self.pg_service.on_process_exit(dead_pid);
        if let Some(ref node) = self.node {
            node.notify_local_process_exit(dead_pid, reason.clone());
        }
    }

    fn dist_is_alive(&self) -> bool {
        self.node.is_some()
    }

    fn dist_longnames(&self) -> Option<bool> {
        self.longnames
    }

    fn dist_get_net_ticktime(&self) -> u64 {
        self.node
            .as_ref()
            .map_or(60, |n| n.net_ticktime().as_secs().max(1))
    }

    fn dist_set_net_ticktime(&self, secs: u64) -> &'static str {
        let (Some(node), Some(rt)) = (&self.node, &self.tokio_handle) else {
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
        if let Some(ref node) = self.node {
            Ok(node
                .nodes_list(&kinds)
                .into_iter()
                .map(|n| atoms.intern(n.as_str()))
                .collect())
        } else {
            if kinds
                .iter()
                .any(|k| matches!(k, CoreNodesKind::This | CoreNodesKind::Known))
            {
                let cur = self.dir.local_node_atom();
                let local = if cur != 0 {
                    cur
                } else {
                    atoms.intern("nonode@nohost")
                };
                Ok(vec![local])
            } else {
                Ok(Vec::new())
            }
        }
    }

    fn dist_connect_node(&self, node_atom: u32, atoms: &AtomTable) -> Result<u32, u32> {
        let (Some(node), Some(rt)) = (&self.node, &self.tokio_handle) else {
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
        let (Some(node), Some(rt)) = (&self.node, &self.tokio_handle) else {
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
        if let Some(ref node) = self.node {
            let _ = node.monitor_nodes(caller_pid, flag, parsed);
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
        let (Some(node), Some(rt)) = (&self.node, &self.tokio_handle) else {
            return Err(atoms.intern("notalive"));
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
        let Some(ref node) = self.node else {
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
        let Some(ref node) = self.node else {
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
        let Some(ref node) = self.node else {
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
        let Some(ref node) = self.node else {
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
        let Some(ref node) = self.node else {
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
        let Some(ref node) = self.node else {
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
        if let (Some(node), Some((peer, target))) = (&self.node, entry) {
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
        let Some(ref node) = self.node else {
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
        let Some(ref node) = self.node else {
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
        let Some(ref node) = self.node else {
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

        let badopt = if is_spawn_opt {
            ATOM_BADARG
        } else {
            atoms.intern("badopt")
        };
        let mut mon_opt = false;
        let mut reply_mode = OutboundSpawnReplyMode::Yes;
        let mut reply_tag_det: Option<DetachedTerm> = None;
        let mut monitor_tag_det: Option<DetachedTerm> = None;
        let mut wire_opts_words: Vec<RawWord> = Vec::with_capacity(raw_opts.len());

        for opt in raw_opts {
            if let Some(a_id) = opt.as_atom() {
                match atoms.resolve(a_id).as_deref() {
                    Some("link") => wire_opts_words.push(opt),
                    Some("monitor") => {
                        mon_opt = true;
                        wire_opts_words.push(opt);
                    }
                    _ => return Err(badopt),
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
                        read.tuple_element_1based(bw, 2)?.raw(),
                    ))
                })
                .flatten()
                .ok_or(badopt)?;
            match atoms.resolve(kv.0).as_deref() {
                Some("reply") => {
                    reply_mode = match kv.1.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
                        Some("yes") => OutboundSpawnReplyMode::Yes,
                        Some("no") => OutboundSpawnReplyMode::No,
                        Some("error_only") => OutboundSpawnReplyMode::ErrorOnly,
                        Some("success_only") => OutboundSpawnReplyMode::SuccessOnly,
                        _ => return Err(badopt),
                    };
                }
                Some("reply_tag") => {
                    reply_tag_det = Some(DetachedTerm::from_owner(heap, kv.1));
                }
                Some("monitor") => {
                    let sub_opts = unpack_proper_list_owner(heap, kv.1).ok_or(badopt)?;
                    for sopt in sub_opts {
                        if let Some((sk, sv)) = heap
                            .with_turn_read(sopt, |read, bw| {
                                if read.tuple_arity(bw)? != 2 {
                                    return None;
                                }
                                Some((
                                    read.tuple_element_1based(bw, 1)?.as_atom()?,
                                    read.tuple_element_1based(bw, 2)?.raw(),
                                ))
                            })
                            .flatten()
                            && atoms.resolve(sk).as_deref() == Some("tag")
                        {
                            monitor_tag_det = Some(DetachedTerm::from_owner(heap, sv));
                        }
                    }
                    mon_opt = true;
                    wire_opts_words.push(RawWord::atom(atoms.intern("monitor")));
                }
                Some(
                    "priority" | "fullsweep_after" | "min_heap_size" | "min_bin_vheap_size"
                    | "max_heap_size" | "message_queue_data",
                ) => {
                    wire_opts_words.push(opt);
                }
                _ => return Err(badopt),
            }
        }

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

        let noconn = atoms.intern("noconnection");
        let Some(ref node) = self.node else {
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
    let mut vm =
        match build_core_vm_configured(mode, sched_total, sched_online, default_unicode_io()) {
            Ok(v) => v,
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::from(EXIT_INTERNAL);
            }
        };
    let _pg = install_core_vm_subsystems(&vm, None, None, None);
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
            match vm.format_term_pretty(&result) {
                Ok(Some(rendered)) => println!("{rendered}"),
                Ok(None) | Err(_) => {
                    println!("{}", erly_dialect::Dialect::Erlang.term(&result));
                }
            }
            ExitCode::from(EXIT_SUCCESS)
        }
        Ok(CoreExecOutcome::Halted(code)) => ExitCode::from(daemon_cmd::halt_code_for_exit(code)),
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

/// Attempts to execute `elixir`, `elixirc`, or `mix` on [`CoreVm`] when headless and non-distributed.
/// Distributed `--sname` / `--name` Elixir invocations return `None` here and route through
/// `daemon_cmd` -> `core_daemon::run_node_on_core_vm`.
pub(crate) fn try_run_elixir_on_core_vm(
    tool: &str,
    user_args: &[String],
    bundle: &RuntimeBundle,
    mode: CoreEngineMode,
) -> Option<ExitCode> {
    if std::env::var_os("DREAM_NODE").is_some() {
        return None;
    }
    let raw_args = match tool {
        "elixir" => user_args.to_vec(),
        "elixirc" => {
            let mut v = vec!["+elixirc".to_owned()];
            v.extend_from_slice(user_args);
            v
        }
        "mix" => direct_mix_cli_args(user_args.iter().cloned()),
        _ => return None,
    };

    let parsed = parse_elixir_launcher_args(raw_args);
    if parsed.iex_mode
        || parsed
            .erl_pre
            .iter()
            .any(|f| matches!(f.as_str(), "-name" | "-sname" | "-remsh"))
        || parsed.elixir_post.iter().any(|f| f == "--remsh")
    {
        return None;
    }
    if parsed
        .elixir_post
        .first()
        .is_some_and(|tok| matches!(tok.as_str(), "-v" | "--version" | "-h" | "--help"))
    {
        return None;
    }

    daemon_cmd::mark_quiet_launcher();

    let mut erl_tokens = elixir_erl_options_env();
    erl_tokens.extend(parsed.erl_pre);
    let mut pa = Vec::new();
    let mut pz = Vec::new();
    let mut i = 0;
    while i < erl_tokens.len() {
        match erl_tokens[i].as_str() {
            "-pa" => {
                i += 1;
                while i < erl_tokens.len() && !erl_tokens[i].starts_with('-') {
                    pa.push(PathBuf::from(&erl_tokens[i]));
                    i += 1;
                }
            }
            "-pz" => {
                i += 1;
                while i < erl_tokens.len() && !erl_tokens[i].starts_with('-') {
                    pz.push(PathBuf::from(&erl_tokens[i]));
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }

    let (elixir_lib_root, elixir_ebins, embedded_elixir) =
        if let Some(root) = discover_elixir_root() {
            let lib = elixir_root_lib(&root);
            let mut ebins = vec![lib.join("elixir").join("ebin")];
            if let Ok(rd) = std::fs::read_dir(root.join("lib")) {
                let mut sibs: Vec<PathBuf> = rd
                    .filter_map(Result::ok)
                    .map(|e| e.path().join("ebin"))
                    .filter(|p| p.is_dir())
                    .collect();
                sibs.sort();
                for s in sibs {
                    if !ebins.contains(&s) {
                        ebins.push(s);
                    }
                }
            }
            (lib, ebins, None)
        } else if let Some(arch) = bundle.elixir_archive().cloned() {
            let lib = Path::new(EMBEDDED_ELIXIR_ROOT).join("lib");
            let ebins = arch.lib_ebin_dirs();
            (lib, ebins, Some(arch))
        } else {
            eprintln!(
                "dreamvm: no Elixir installation found (DREAM_ELIXIR_ROOT is unset, no \
             `elixir`/`iex`/`mix` with a lib/elixir/ebin is on PATH, and this build \
             carries no embedded Elixir). Set DREAM_ELIXIR_ROOT to an Elixir install \
             root."
            );
            return Some(ExitCode::FAILURE);
        };

    pa.extend(elixir_ebins);
    let sources = CodePathSources {
        pa,
        erl_libs: std::env::var_os("ERL_LIBS"),
        ..Default::default()
    };
    let mut code_path = CodePath::from_sources(&sources);
    bundle.applications().append_code_paths(&mut code_path);
    let mut entries: Vec<PathBuf> = code_path.get_path().to_vec();

    let (otp_ebins, embedded_otp, _) = daemon_cmd::discover_otp_ebins_for_core_vm(None, bundle);
    for ebin in otp_ebins {
        if !entries.contains(&ebin) {
            entries.push(ebin);
        }
    }
    if !entries.iter().any(|p| p.as_os_str() == ".") {
        entries.push(PathBuf::from("."));
    }
    for dir in pz {
        if !entries.contains(&dir) {
            entries.push(dir);
        }
    }
    code_path.set_path(entries);
    if let Some(arch) = embedded_elixir {
        code_path.add_embedded_archive(arch);
    }
    if let Some(arch) = embedded_otp {
        code_path.add_embedded_archive(arch);
    }
    bundle.register_archives(&mut code_path);

    let (sched_total, sched_online) = parse_schedulers_from_tokens_and_env(&erl_tokens, false);
    let mut vm =
        match build_core_vm_configured(mode, sched_total, sched_online, default_unicode_io()) {
            Ok(v) => v,
            Err(err) => {
                eprintln!("error: {err}");
                return Some(ExitCode::from(EXIT_INTERNAL));
            }
        };
    let _pg = install_core_vm_subsystems(&vm, None, None, None);
    vm.configure_code_path(code_path);
    let ex_lib_str = elixir_lib_root.to_string_lossy().into_owned();

    let code = match vm.run_elixir_cli(&parsed.elixir_post, Some(&ex_lib_str)) {
        Ok(CoreExecOutcome::Halted(status)) => {
            ExitCode::from(daemon_cmd::halt_code_for_exit(status))
        }
        Ok(CoreExecOutcome::Value(_)) => ExitCode::from(EXIT_SUCCESS),
        Ok(CoreExecOutcome::Exception { class, reason }) => {
            eprintln!(
                "init terminating in do_boot ({{{class},{}}})",
                erly_dialect::Dialect::Erlang.term(&reason),
            );
            ExitCode::from(EXIT_EXCEPTION)
        }
        Err(err) => {
            eprintln!("error: {err}");
            return Some(ExitCode::from(EXIT_INTERNAL));
        }
    };
    Some(code)
}
