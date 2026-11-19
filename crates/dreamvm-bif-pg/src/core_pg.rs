#![forbid(unsafe_code)]

//! Next-Gen `dreamvm-core-bif` host for OTP `pg` (`#![forbid(unsafe_code)]`).
//!
//! Bridges `erly_pg_host_core::PgHost` directly onto [`BifCtx<'call>`], [`CoreBifEnv`],
//! [`BifRet<'call>`], and [`PidSlotDirectory`] with:
//! - Zero `TermDocument` or `OwnedTerm` intermediate staging,
//! - Direct young-space PID list / snapshot / group writing (automatic `OverflowScratch` spill),
//! - Lock-free outbound [`SignalEnvelope`] delivery (`{Ref, join|leave, Group, Pids}` deltas)
//!   and `on_process_exit` automatic group membership + subscription cleanup,
//! - Explicit `TAG_OVERFLOW` and `HDR_BIG_INT` handling with `SystemLimit` caps before `Vec` allocs.

use core::fmt;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use dreamvm_core_actor::{
    Actor, DetachedTerm, PidSlotDirectory, SignalEnvelope, alloc_kernel_ref_id,
    flush_monitor_down_from_mailbox,
};
use dreamvm_core_bif::{
    BifCtx, BifErr, BifRet, BifVal, CoreBifEntry, CoreBifEnv, CoreBifRegistration,
    RegionOwnerBifExt,
};
use dreamvm_core_heap::OriginAlloc;
use dreamvm_core_heap::bigint::from_sign_and_limbs;
use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary};
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::hamt::{alloc_empty_hamt_raw, map_put_raw};
use dreamvm_core_heap::region::{HeapMut, OffHeapBinTable, RegionOwner, TurnRead};
use dreamvm_core_heap::term_cmp::collect_map_pairs;
use dreamvm_core_word::erly_bridge::{
    EncodedIdentity, erly_pid_to_identity, erly_port_to_identity, erly_ref_to_identity,
    identity_to_erly_pid, identity_to_erly_port, identity_to_erly_ref, intern_erly_atom,
    resolve_erly_atom,
};
use dreamvm_core_word::{
    ATOM_OK, AtomTable, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT,
    HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK,
    HDR_TUPLE, IMM_ATOM_TAG, IMM_BYTE_MASK, IMM_PID_TAG, IMM_PORT_TAG, NIL_RAW, NodeIdentityTable,
    RawWord, SMALL_MAX, SMALL_MIN, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_SMALL,
    TAG_TUPLE,
};
use erly_etf::{BigInt, BitBinary, EtfFloat, Sign, Term as EtfTerm};
use erly_node_substrate::{
    GenCallEnvelope, LinkTarget, MonitorDownTarget, NodeSubstrate, SendTarget, SpawnOptions,
    SpawnResponse, SubstrateEvent, TimerError,
};
use erly_pg_host_core::{PgHost, PgHostError};
use erly_symbols::{Atom, MonitorTarget, NodeName, Pid as ErlPid, Ref as ErlRef};

/// Hard cap on container elements (`list`, `tuple`, `map`) during direct `core_pg` term conversion.
pub const MAX_PG_CONTAINER_LEN: usize = 16 * 1024 * 1024;
/// Hard cap on nesting depth during iterative `core_pg` term conversion.
pub const MAX_PG_TERM_DEPTH: usize = 65_536;
/// Hard cap on `HDR_BIG_INT` magnitude limbs (`1 << 20` limbs).
pub const MAX_PG_BIGINT_LIMBS: usize = 1 << 20;

const DEFAULT_PG_SCOPE: &str = "pg";

type ScopeMonitorSnapshot = (ErlRef, Vec<(EtfTerm, Vec<ErlPid>)>);

#[inline(always)]
fn bin_view_slice<'a>(view: &'a dreamvm_core_heap::binary::BinView<'a>) -> &'a [u8] {
    match view {
        dreamvm_core_heap::binary::BinView::Borrowed(s) => s,
        dreamvm_core_heap::binary::BinView::Inline { buf, len } => {
            buf.get(..usize::from(*len)).unwrap_or(buf)
        }
        dreamvm_core_heap::binary::BinView::Owned(v) => v.as_slice(),
    }
}

thread_local! {
    static THREAD_PG_SERVICE: RefCell<Option<Arc<CorePgService>>> = const { RefCell::new(None) };
}

static GLOBAL_PG_SERVICE: RwLock<Option<Arc<CorePgService>>> = RwLock::new(None);

/// Installs or clears the thread-local and process-wide [`CorePgService`] used by bare [`dreamvm_core_bif::CoreBifFn`] entrypoints.
pub fn set_current_core_pg_service(
    service: Option<Arc<CorePgService>>,
) -> Option<Arc<CorePgService>> {
    let prev_tls =
        THREAD_PG_SERVICE.with(|cell| core::mem::replace(&mut *cell.borrow_mut(), service.clone()));
    let prev_global = {
        let mut guard = GLOBAL_PG_SERVICE
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        core::mem::replace(&mut *guard, service)
    };
    prev_tls.or(prev_global)
}

/// Returns the active [`CorePgService`] for the current thread or process.
#[must_use]
pub fn current_core_pg_service() -> Option<Arc<CorePgService>> {
    let tls = THREAD_PG_SERVICE.with(|cell| cell.borrow().clone());
    if tls.is_some() {
        return tls;
    }
    GLOBAL_PG_SERVICE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Temporarily binds `service` on the current thread for the duration of `f`.
pub fn with_core_pg_service<R>(service: Arc<CorePgService>, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<Arc<CorePgService>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            let prev = self.0.take();
            THREAD_PG_SERVICE.with(|cell| {
                *cell.borrow_mut() = prev;
            });
        }
    }
    let prev = THREAD_PG_SERVICE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let old = slot.take();
        *slot = Some(service);
        old
    });
    let _guard = Guard(prev);
    f()
}

// ============================================================================
// Direct Sans-IO Substrate Over `PidSlotDirectory` (Lock-Free Flush)
// ============================================================================

#[derive(Clone, Debug)]
struct CorePgSubstrateError(&'static str);

impl fmt::Display for CorePgSubstrateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for CorePgSubstrateError {}

enum QueuedSubstrateOp {
    Send {
        from: ErlPid,
        target: ErlPid,
        message: EtfTerm,
    },
    Monitor {
        observer: ErlPid,
        target: ErlPid,
        ref_: ErlRef,
    },
    Demonitor {
        observer: ErlPid,
        target: ErlPid,
        ref_: ErlRef,
    },
}

struct CorePgSubstrate<'a> {
    local_node: Atom,
    local_creation: u32,
    self_pid: ErlPid,
    next_ref_seq: &'a AtomicU64,
    prechecked_alive: &'a HashSet<ErlPid>,
    queued_ops: Vec<QueuedSubstrateOp>,
    tracked_monitors: Vec<(ErlPid, ErlRef)>,
    removed_monitors: Vec<ErlRef>,
}

impl<'a> CorePgSubstrate<'a> {
    fn new(
        local_node: Atom,
        local_creation: u32,
        self_pid: ErlPid,
        next_ref_seq: &'a AtomicU64,
        prechecked_alive: &'a HashSet<ErlPid>,
    ) -> Self {
        Self {
            local_node,
            local_creation,
            self_pid,
            next_ref_seq,
            prechecked_alive,
            queued_ops: Vec::new(),
            tracked_monitors: Vec::new(),
            removed_monitors: Vec::new(),
        }
    }

    fn alloc_ref(&self) -> ErlRef {
        loop {
            let seq = self.next_ref_seq.fetch_add(1, Ordering::Relaxed);
            let id0 = seq as u32;
            let id1 = (seq >> 32) as u32;
            if let Ok(r) = ErlRef::new(self.local_node.clone(), self.local_creation, &[id0, id1, 0])
            {
                return r;
            }
        }
    }
}

impl NodeSubstrate for CorePgSubstrate<'_> {
    type Mailbox = ();
    type Error = CorePgSubstrateError;

    fn local_pid(&mut self) -> ErlPid {
        self.self_pid.clone()
    }

    fn local_ref(&mut self) -> ErlRef {
        self.alloc_ref()
    }

    fn spawn_local(
        &mut self,
        _options: SpawnOptions,
    ) -> Result<(ErlPid, Self::Mailbox), Self::Error> {
        Err(CorePgSubstrateError(
            "spawn_local unsupported on CorePgSubstrate",
        ))
    }

    fn spawn_local_named(
        &mut self,
        _name: Atom,
        _options: SpawnOptions,
    ) -> Result<(ErlPid, Self::Mailbox), Self::Error> {
        Err(CorePgSubstrateError(
            "spawn_local_named unsupported on CorePgSubstrate",
        ))
    }

    fn terminate_local(&mut self, _pid: &ErlPid) {}

    fn send(&mut self, target: SendTarget, message: EtfTerm) -> Result<(), Self::Error> {
        match target {
            SendTarget::LocalPid(pid) | SendTarget::RemotePid(pid) => {
                self.queued_ops.push(QueuedSubstrateOp::Send {
                    from: self.self_pid.clone(),
                    target: pid,
                    message,
                });
                Ok(())
            }
            SendTarget::LocalName(_)
            | SendTarget::RemoteName { .. }
            | SendTarget::AliasRef { .. } => Ok(()),
        }
    }

    fn monitor(&mut self, from: ErlPid, target: MonitorTarget) -> Result<ErlRef, Self::Error> {
        let ref_ = self.alloc_ref();
        if let MonitorTarget::Pid(target_pid) = target {
            self.tracked_monitors
                .push((target_pid.clone(), ref_.clone()));
            self.queued_ops.push(QueuedSubstrateOp::Monitor {
                observer: from,
                target: target_pid,
                ref_: ref_.clone(),
            });
        }
        Ok(ref_)
    }

    fn demonitor(&mut self, from: ErlPid, ref_: ErlRef) -> Result<(), Self::Error> {
        self.removed_monitors.push(ref_.clone());
        self.queued_ops.push(QueuedSubstrateOp::Demonitor {
            observer: from,
            target: self.self_pid.clone(),
            ref_,
        });
        Ok(())
    }

    fn link(&mut self, _from: ErlPid, _to: LinkTarget) -> Result<(), Self::Error> {
        Ok(())
    }

    fn unlink(&mut self, _from: ErlPid, _to: LinkTarget) -> Result<(), Self::Error> {
        Ok(())
    }

    fn exit(&mut self, _to: ErlPid, _reason: EtfTerm) -> Result<(), Self::Error> {
        Ok(())
    }

    fn register(&mut self, _name: Atom, _pid: ErlPid) -> Result<(), Self::Error> {
        Ok(())
    }

    fn unregister(&mut self, _name: Atom) -> Result<(), Self::Error> {
        Ok(())
    }

    fn whereis(&self, _name: &Atom) -> Option<ErlPid> {
        None
    }

    fn is_process_alive(&self, pid: &ErlPid) -> bool {
        if self.is_local_pid(pid) {
            self.prechecked_alive.contains(pid)
        } else {
            true
        }
    }

    fn is_local_pid(&self, pid: &ErlPid) -> bool {
        pid.node().as_str() == self.local_node.as_str() && pid.creation() == self.local_creation
    }

    fn reply_gen_call(
        &mut self,
        _envelope: &GenCallEnvelope,
        _reply: EtfTerm,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn reply_spawn_request(
        &mut self,
        _request_ref: &ErlRef,
        _requester: &ErlPid,
        _response: SpawnResponse,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn request_apply(
        &mut self,
        _device: ErlPid,
        _token: u64,
        _module: Atom,
        _function: Atom,
        _args: Vec<EtfTerm>,
    ) -> Result<(), Self::Error> {
        Err(CorePgSubstrateError(
            "request_apply unsupported on CorePgSubstrate",
        ))
    }

    fn start_timer(
        &mut self,
        _owner: ErlPid,
        _dest: ErlPid,
        _after_ms: u64,
        _msg: EtfTerm,
        _wrapped: bool,
    ) -> Result<ErlRef, TimerError<Self::Error>> {
        Err(TimerError::Unsupported)
    }

    fn cancel_timer(
        &mut self,
        _owner: ErlPid,
        _r: &ErlRef,
    ) -> Result<Option<u64>, TimerError<Self::Error>> {
        Err(TimerError::Unsupported)
    }
}

struct ScopeEntry {
    host: PgHost<()>,
    /// Tracks `monitor_ref -> (scope_pid, monitored_pid)` for exit cleanup.
    ref_to_pid: HashMap<ErlRef, ErlPid>,
    pid_to_refs: HashMap<ErlPid, Vec<ErlRef>>,
}

impl ScopeEntry {
    fn new(scope_name: Atom, self_pid: ErlPid) -> Self {
        Self {
            host: PgHost::with_pid(self_pid, (), scope_name),
            ref_to_pid: HashMap::new(),
            pid_to_refs: HashMap::new(),
        }
    }

    fn record_substrate_monitors(&mut self, sub: &mut CorePgSubstrate<'_>) {
        for (pid, ref_) in sub.tracked_monitors.drain(..) {
            self.ref_to_pid.insert(ref_.clone(), pid.clone());
            self.pid_to_refs.entry(pid).or_default().push(ref_);
        }
        for ref_ in sub.removed_monitors.drain(..) {
            if let Some(pid) = self.ref_to_pid.remove(&ref_)
                && let Some(list) = self.pid_to_refs.get_mut(&pid)
            {
                list.retain(|r| r != &ref_);
                if list.is_empty() {
                    self.pid_to_refs.remove(&pid);
                }
            }
        }
    }
}

/// Next-Gen process-group service backed by `erly_pg_host_core::PgHost` and [`PidSlotDirectory`].
pub struct CorePgService {
    local_node: Atom,
    local_node_str: String,
    local_creation: u32,
    directory: Arc<PidSlotDirectory>,
    atoms: Arc<AtomTable>,
    nodes: Arc<NodeIdentityTable>,
    scopes: Mutex<HashMap<String, ScopeEntry>>,
    next_scope_pid_id: AtomicU64,
    next_ref_seq: AtomicU64,
}

impl CorePgService {
    /// Creates a new [`CorePgService`] bound to `directory`, `atoms`, `nodes`, and local node identity.
    #[must_use]
    pub fn new(
        node_name: &str,
        creation: u32,
        directory: Arc<PidSlotDirectory>,
        atoms: Arc<AtomTable>,
        nodes: Arc<NodeIdentityTable>,
    ) -> Self {
        let local_node =
            Atom::from_utf8(node_name.as_bytes()).unwrap_or_else(|_| Atom::known("nonode@nohost"));
        let canonical_name = local_node.as_str().to_owned();
        let _ = nodes.intern(&canonical_name, creation);
        Self {
            local_node,
            local_node_str: canonical_name,
            local_creation: creation,
            directory,
            atoms,
            nodes,
            scopes: Mutex::new(HashMap::new()),
            next_scope_pid_id: AtomicU64::new(0x10_0000),
            next_ref_seq: AtomicU64::new(alloc_kernel_ref_id()),
        }
    }

    /// Returns the local node atom.
    #[must_use]
    pub fn local_node(&self) -> &Atom {
        &self.local_node
    }

    /// Returns the local node creation number.
    #[must_use]
    pub const fn local_creation(&self) -> u32 {
        self.local_creation
    }

    /// Returns the underlying [`PidSlotDirectory`].
    #[must_use]
    pub fn directory(&self) -> &Arc<PidSlotDirectory> {
        &self.directory
    }

    fn alloc_scope_pid(&self) -> ErlPid {
        let id = self.next_scope_pid_id.fetch_add(1, Ordering::Relaxed) as u32;
        ErlPid::new(self.local_node.clone(), id, 0, self.local_creation)
    }

    fn pid_raw_to_erly(&self, raw: RawWord) -> Option<ErlPid> {
        raw.as_pid().map(|(sched_home, generation, local_id)| {
            let serial = ((u32::from(sched_home) & 0x3FF) << 14) | u32::from(generation & 0x3FFF);
            ErlPid::new(
                self.local_node.clone(),
                local_id,
                serial,
                self.local_creation,
            )
        })
    }

    fn erly_pid_is_alive_outside_lock(&self, pid: &ErlPid) -> bool {
        if pid.node().as_str() != self.local_node_str || pid.creation() != self.local_creation {
            return true;
        }
        if let Some(raw) = dreamvm_core_word::erly_bridge::erly_pid_to_local_raw_word(
            pid,
            &self.local_node_str,
            self.local_creation,
        ) {
            self.directory.is_alive(raw)
        } else {
            false
        }
    }

    /// Flushes queued [`QueuedSubstrateOp`]s strictly AFTER releasing `self.scopes` lock (Guardrail #11).
    fn flush_queued_ops(&self, ops: Vec<QueuedSubstrateOp>) {
        if ops.is_empty() {
            return;
        }
        let mut owner = RegionOwner::with_capacity(4096, 256);
        for op in ops {
            match op {
                QueuedSubstrateOp::Send {
                    from,
                    target,
                    message,
                } => {
                    let Some(target_raw) =
                        dreamvm_core_word::erly_bridge::erly_pid_to_local_raw_word(
                            &target,
                            &self.local_node_str,
                            self.local_creation,
                        )
                    else {
                        continue;
                    };
                    let from_raw = dreamvm_core_word::erly_bridge::erly_pid_to_local_raw_word(
                        &from,
                        &self.local_node_str,
                        self.local_creation,
                    )
                    .unwrap_or(RawWord::NIL);
                    owner.young_top = 0;
                    owner.old_top = 0;
                    owner.bins = OffHeapBinTable::default();
                    let Some((root_res, overflow)) = owner.with_bif_ctx(|ctx| {
                        etf_to_raw_word(
                            &mut ctx.heap,
                            &self.atoms,
                            &self.nodes,
                            &self.local_node_str,
                            self.local_creation,
                            &message,
                            0,
                        )
                    }) else {
                        continue;
                    };
                    let Ok(mut root) = root_res else {
                        continue;
                    };
                    if let Some(ov) = overflow.as_ref() {
                        owner.collect_full(core::slice::from_mut(&mut root), Some(ov), false);
                    }
                    let payload = DetachedTerm::from_owner(&mut owner, root);
                    let _ = self.directory.send_signal(
                        target_raw,
                        SignalEnvelope::Message {
                            from: from_raw,
                            payload,
                        },
                    );
                }
                QueuedSubstrateOp::Monitor {
                    observer,
                    target,
                    ref_,
                } => {
                    let Some(target_raw) =
                        dreamvm_core_word::erly_bridge::erly_pid_to_local_raw_word(
                            &target,
                            &self.local_node_str,
                            self.local_creation,
                        )
                    else {
                        continue;
                    };
                    let observer_raw = dreamvm_core_word::erly_bridge::erly_pid_to_local_raw_word(
                        &observer,
                        &self.local_node_str,
                        self.local_creation,
                    )
                    .unwrap_or(RawWord::NIL);
                    let ref_id = ref_to_u64(&ref_);
                    let _ = self.directory.send_signal(
                        target_raw,
                        SignalEnvelope::Monitor {
                            observer: observer_raw,
                            monitor_ref: ref_id,
                        },
                    );
                }
                QueuedSubstrateOp::Demonitor {
                    observer,
                    target,
                    ref_,
                } => {
                    let Some(target_raw) =
                        dreamvm_core_word::erly_bridge::erly_pid_to_local_raw_word(
                            &target,
                            &self.local_node_str,
                            self.local_creation,
                        )
                    else {
                        continue;
                    };
                    let observer_raw = dreamvm_core_word::erly_bridge::erly_pid_to_local_raw_word(
                        &observer,
                        &self.local_node_str,
                        self.local_creation,
                    )
                    .unwrap_or(RawWord::NIL);
                    let ref_id = ref_to_u64(&ref_);
                    let _ = self.directory.send_signal(
                        target_raw,
                        SignalEnvelope::Demonitor {
                            observer: observer_raw,
                            monitor_ref: ref_id,
                        },
                    );
                }
            }
        }
    }

    fn flush_pending_pg_signals_for_pid(&self, caller_pid: RawWord, mon_ref_id: u64) {
        let Some((_sched, generation, _slot_idx)) = caller_pid.as_pid() else {
            return;
        };
        let Some(slot) = self.directory.slot_for_pid(caller_pid) else {
            return;
        };
        if !slot.has_pending_signals() {
            return;
        }
        let join_atom = RawWord::atom(self.atoms.intern("join"));
        let leave_atom = RawWord::atom(self.atoms.intern("leave"));
        let mut drained = Vec::new_in(OriginAlloc::new());
        slot.drain_into(&mut drained);
        for sig in drained {
            if let SignalEnvelope::Message { payload, .. } = &sig
                && is_matching_pg_delta_in_detached(payload, join_atom, leave_atom, mon_ref_id)
            {
                continue;
            }
            let _ = slot.push_signal(generation, sig);
        }
    }

    /// Cleans up all group memberships and subscriptions owned by an exiting process.
    ///
    /// Removes `dead_pid` from every scope, emits `{Ref, leave, Group, Pids}` notifications to
    /// remaining subscribers, and releases the internal lock before delivering mailbox signals.
    pub fn on_process_exit(&self, dead_pid_raw: RawWord) {
        let Some(dead_pid) = self.pid_raw_to_erly(dead_pid_raw) else {
            return;
        };
        self.on_process_exit_erly(&dead_pid);
    }

    fn on_process_exit_erly(&self, dead_pid: &ErlPid) {
        let mut all_ops = Vec::new();
        {
            let empty_alive = HashSet::new();
            let mut scopes = self
                .scopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for entry in scopes.values_mut() {
                let Some(refs) = entry.pid_to_refs.remove(dead_pid) else {
                    continue;
                };
                for r in &refs {
                    entry.ref_to_pid.remove(r);
                }
                let self_pid = entry.host.self_pid().clone();
                let mut sub = CorePgSubstrate::new(
                    self.local_node.clone(),
                    self.local_creation,
                    self_pid,
                    &self.next_ref_seq,
                    &empty_alive,
                );
                for ref_ in refs {
                    let event = SubstrateEvent::MonitorDown {
                        ref_,
                        target: MonitorDownTarget::Pid(dead_pid.clone()),
                        reason: EtfTerm::Atom(Atom::known("noproc")),
                    };
                    let _ = entry.host.handle_event(&mut sub, event);
                }
                entry.record_substrate_monitors(&mut sub);
                all_ops.append(&mut sub.queued_ops);
            }
        }
        self.flush_queued_ops(all_ops);
    }

    /// Delivers an inbound cluster peer protocol message to `scope_name`.
    ///
    /// # Errors
    ///
    /// Returns an error description if `PgHost::handle_peer_message` fails.
    pub fn handle_peer_message(&self, scope_name: &str, msg: &EtfTerm) -> Result<bool, String> {
        let Ok(scope_atom) = Atom::from_utf8(scope_name.as_bytes()) else {
            return Err("invalid scope atom".to_owned());
        };
        let empty_alive = HashSet::new();
        let (handled, ops) = {
            let mut scopes = self
                .scopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = scopes
                .entry(scope_name.to_owned())
                .or_insert_with(|| ScopeEntry::new(scope_atom, self.alloc_scope_pid()));
            let self_pid = entry.host.self_pid().clone();
            let mut sub = CorePgSubstrate::new(
                self.local_node.clone(),
                self.local_creation,
                self_pid,
                &self.next_ref_seq,
                &empty_alive,
            );
            let res = entry
                .host
                .handle_peer_message(&mut sub, msg)
                .map_err(|e| pg_host_err_label(&e).to_owned());
            entry.record_substrate_monitors(&mut sub);
            (res?, sub.queued_ops)
        };
        self.flush_queued_ops(ops);
        Ok(handled)
    }

    /// Enables peer broadcast on `scope_name` for `initial_peers`.
    ///
    /// # Errors
    ///
    /// Returns an error string if the scope atom is invalid or peer broadcast setup fails.
    pub fn enable_peer_broadcast(
        &self,
        scope_name: &str,
        initial_peers: &[NodeName],
    ) -> Result<(), String> {
        let Ok(scope_atom) = Atom::from_utf8(scope_name.as_bytes()) else {
            return Err("invalid scope atom".to_owned());
        };
        let empty_alive = HashSet::new();
        let ops = {
            let mut scopes = self
                .scopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = scopes
                .entry(scope_name.to_owned())
                .or_insert_with(|| ScopeEntry::new(scope_atom, self.alloc_scope_pid()));
            let self_pid = entry.host.self_pid().clone();
            let mut sub = CorePgSubstrate::new(
                self.local_node.clone(),
                self.local_creation,
                self_pid,
                &self.next_ref_seq,
                &empty_alive,
            );
            entry
                .host
                .enable_peer_broadcast(&mut sub, initial_peers)
                .map_err(|e| pg_host_err_label(&e).to_owned())?;
            entry.record_substrate_monitors(&mut sub);
            sub.queued_ops
        };
        self.flush_queued_ops(ops);
        Ok(())
    }

    /// Notifies `scope_name` that peer `node` disconnected, purging its remote members and
    /// notifying local subscribers.
    ///
    /// # Errors
    ///
    /// Returns an error string if handling the disconnect fails.
    pub fn on_node_down(&self, scope_name: &str, node: &NodeName) -> Result<(), String> {
        let empty_alive = HashSet::new();
        let ops = {
            let mut scopes = self
                .scopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = scopes.get_mut(scope_name) else {
                return Ok(());
            };
            let self_pid = entry.host.self_pid().clone();
            let mut sub = CorePgSubstrate::new(
                self.local_node.clone(),
                self.local_creation,
                self_pid,
                &self.next_ref_seq,
                &empty_alive,
            );
            entry
                .host
                .handle_peer_disconnected(&mut sub, node)
                .map_err(|e| pg_host_err_label(&e).to_owned())?;
            entry.record_substrate_monitors(&mut sub);
            sub.queued_ops
        };
        self.flush_queued_ops(ops);
        Ok(())
    }

    fn execute_join(
        &self,
        scope_name: &str,
        group: EtfTerm,
        pids: Vec<ErlPid>,
    ) -> Result<(), BifErr> {
        let Ok(scope_atom) = Atom::from_utf8(scope_name.as_bytes()) else {
            return Err(BifErr::BadArg);
        };
        let mut alive_set = HashSet::with_capacity(pids.len());
        for p in &pids {
            if self.erly_pid_is_alive_outside_lock(p) {
                alive_set.insert(p.clone());
            }
        }
        let check_pids = pids.clone();
        let ops = {
            let mut scopes = self
                .scopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = scopes
                .entry(scope_name.to_owned())
                .or_insert_with(|| ScopeEntry::new(scope_atom, self.alloc_scope_pid()));
            let self_pid = entry.host.self_pid().clone();
            let mut sub = CorePgSubstrate::new(
                self.local_node.clone(),
                self.local_creation,
                self_pid,
                &self.next_ref_seq,
                &alive_set,
            );
            let res = entry.host.join_many(&mut sub, group, pids);
            entry.record_substrate_monitors(&mut sub);
            if res.is_err() {
                return Err(BifErr::BadArg);
            }
            sub.queued_ops
        };
        self.flush_queued_ops(ops);
        // Reconcile any local PID that was already dead or exited concurrently before its
        // monitor registered, matching OTP `pg` immediate `'DOWN'` `noproc` cleanup.
        for pid in &check_pids {
            if !self.erly_pid_is_alive_outside_lock(pid) {
                self.on_process_exit_erly(pid);
            }
        }
        Ok(())
    }

    fn execute_leave(
        &self,
        scope_name: &str,
        group: EtfTerm,
        pids: Vec<ErlPid>,
    ) -> Result<bool, BifErr> {
        let Ok(scope_atom) = Atom::from_utf8(scope_name.as_bytes()) else {
            return Err(BifErr::BadArg);
        };
        let mut alive_set = HashSet::with_capacity(pids.len());
        for p in &pids {
            if self.erly_pid_is_alive_outside_lock(p) {
                alive_set.insert(p.clone());
            }
        }
        let (all_left, ops) = {
            let mut scopes = self
                .scopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = scopes
                .entry(scope_name.to_owned())
                .or_insert_with(|| ScopeEntry::new(scope_atom, self.alloc_scope_pid()));
            let self_pid = entry.host.self_pid().clone();
            let mut sub = CorePgSubstrate::new(
                self.local_node.clone(),
                self.local_creation,
                self_pid,
                &self.next_ref_seq,
                &alive_set,
            );
            let res = match entry.host.leave_many(&mut sub, &group, &pids) {
                Ok(()) => true,
                Err(PgHostError::NotJoined { .. }) => false,
                Err(_) => return Err(BifErr::BadArg),
            };
            entry.record_substrate_monitors(&mut sub);
            (res, sub.queued_ops)
        };
        self.flush_queued_ops(ops);
        Ok(all_left)
    }

    fn execute_monitor_scope(
        &self,
        scope_name: &str,
        subscriber: ErlPid,
    ) -> Result<ScopeMonitorSnapshot, BifErr> {
        let Ok(scope_atom) = Atom::from_utf8(scope_name.as_bytes()) else {
            return Err(BifErr::BadArg);
        };
        let mut alive_set = HashSet::with_capacity(1);
        if self.erly_pid_is_alive_outside_lock(&subscriber) {
            alive_set.insert(subscriber.clone());
        }
        let check_sub = subscriber.clone();
        let (out, ops) = {
            let mut scopes = self
                .scopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = scopes
                .entry(scope_name.to_owned())
                .or_insert_with(|| ScopeEntry::new(scope_atom, self.alloc_scope_pid()));
            let self_pid = entry.host.self_pid().clone();
            let mut sub = CorePgSubstrate::new(
                self.local_node.clone(),
                self.local_creation,
                self_pid,
                &self.next_ref_seq,
                &alive_set,
            );
            let res = entry
                .host
                .monitor_scope(&mut sub, subscriber)
                .map_err(|_| BifErr::BadArg)?;
            entry.record_substrate_monitors(&mut sub);
            (res, sub.queued_ops)
        };
        self.flush_queued_ops(ops);
        if !self.erly_pid_is_alive_outside_lock(&check_sub) {
            self.on_process_exit_erly(&check_sub);
        }
        Ok(out)
    }

    fn execute_monitor(
        &self,
        scope_name: &str,
        group: EtfTerm,
        subscriber: ErlPid,
    ) -> Result<(ErlRef, Vec<ErlPid>), BifErr> {
        let Ok(scope_atom) = Atom::from_utf8(scope_name.as_bytes()) else {
            return Err(BifErr::BadArg);
        };
        let mut alive_set = HashSet::with_capacity(1);
        if self.erly_pid_is_alive_outside_lock(&subscriber) {
            alive_set.insert(subscriber.clone());
        }
        let check_sub = subscriber.clone();
        let (out, ops) = {
            let mut scopes = self
                .scopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = scopes
                .entry(scope_name.to_owned())
                .or_insert_with(|| ScopeEntry::new(scope_atom, self.alloc_scope_pid()));
            let self_pid = entry.host.self_pid().clone();
            let mut sub = CorePgSubstrate::new(
                self.local_node.clone(),
                self.local_creation,
                self_pid,
                &self.next_ref_seq,
                &alive_set,
            );
            let res = entry
                .host
                .monitor(&mut sub, group, subscriber)
                .map_err(|_| BifErr::BadArg)?;
            entry.record_substrate_monitors(&mut sub);
            (res, sub.queued_ops)
        };
        self.flush_queued_ops(ops);
        if !self.erly_pid_is_alive_outside_lock(&check_sub) {
            self.on_process_exit_erly(&check_sub);
        }
        Ok(out)
    }

    fn execute_demonitor(
        &self,
        scope_name: &str,
        caller_pid: RawWord,
        ref_: ErlRef,
    ) -> Result<bool, BifErr> {
        let Ok(scope_atom) = Atom::from_utf8(scope_name.as_bytes()) else {
            return Err(BifErr::BadArg);
        };
        let mon_ref_id = ref_to_u64(&ref_);
        let empty_alive = HashSet::new();
        let (removed, ops) = {
            let mut scopes = self
                .scopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = scopes
                .entry(scope_name.to_owned())
                .or_insert_with(|| ScopeEntry::new(scope_atom, self.alloc_scope_pid()));
            let self_pid = entry.host.self_pid().clone();
            let mut sub = CorePgSubstrate::new(
                self.local_node.clone(),
                self.local_creation,
                self_pid,
                &self.next_ref_seq,
                &empty_alive,
            );
            let res = entry.host.demonitor(&mut sub, ref_);
            entry.record_substrate_monitors(&mut sub);
            (res, sub.queued_ops)
        };
        self.flush_queued_ops(ops);
        self.flush_pending_pg_signals_for_pid(caller_pid, mon_ref_id);
        Ok(removed)
    }

    fn execute_get_members(
        &self,
        scope_name: &str,
        group: &EtfTerm,
        local_only: bool,
    ) -> Vec<ErlPid> {
        let scopes = self
            .scopes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = scopes.get(scope_name) else {
            return Vec::new();
        };
        if local_only {
            entry.host.get_local_members(group)
        } else {
            entry.host.get_members(group)
        }
    }

    fn execute_which_groups(&self, scope_name: &str, local_only: bool) -> Vec<EtfTerm> {
        let scopes = self
            .scopes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = scopes.get(scope_name) else {
            return Vec::new();
        };
        if local_only {
            let all_groups = entry.host.which_groups();
            all_groups
                .into_iter()
                .filter(|g| !entry.host.get_local_members(g).is_empty())
                .collect()
        } else {
            entry.host.which_groups()
        }
    }
}

#[inline]
fn pg_host_err_label(err: &PgHostError<CorePgSubstrateError>) -> &'static str {
    match err {
        PgHostError::Substrate(s) => s.0,
        PgHostError::PidNotLocal => "pid is not local to this node",
        PgHostError::NotJoined { .. } => "pid is not a member of group",
        PgHostError::PeerPidNotRemote { .. } => "peer scope pid carries an invalid node name",
    }
}

#[inline]
fn is_matching_pg_delta_in_detached(
    payload: &DetachedTerm,
    join_atom: RawWord,
    leave_atom: RawWord,
    mon_ref_id: u64,
) -> bool {
    let DetachedTerm::Slab(slab) = payload else {
        return false;
    };
    if slab.root.tag() != TAG_TUPLE {
        return false;
    }
    let t_idx = slab.root.ptr_index();
    let Some(hdr_w) = slab.words.get(t_idx) else {
        return false;
    };
    if (hdr_w.0 & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr_w.0) != 4 {
        return false;
    }
    let Some(&kind_w) = slab.words.get(t_idx + 2) else {
        return false;
    };
    if kind_w != join_atom && kind_w != leave_atom {
        return false;
    }
    let Some(&ref_w) = slab.words.get(t_idx + 1) else {
        return false;
    };
    if ref_w.tag() != TAG_BOXED {
        return false;
    }
    let r_idx = ref_w.ptr_index();
    let (Some(r_hdr), Some(r_id)) = (slab.words.get(r_idx), slab.words.get(r_idx + 1)) else {
        return false;
    };
    (r_hdr.0 & HDR_SUBTAG_MASK) == HDR_LOCAL_REF && r_id.0 == mon_ref_id
}

#[inline]
fn ref_to_u64(r: &ErlRef) -> u64 {
    let ids = r.ids();
    let id0 = u64::from(ids.first().copied().unwrap_or(0));
    let id1 = u64::from(ids.get(1).copied().unwrap_or(0));
    (id1 << 32) | id0
}

// ============================================================================
// Direct `BifCtx<'call>` Term Conversion (Zero `TermDocument` / `OwnedTerm`)
// ============================================================================

#[inline(always)]
const fn is_immediate_word(w: RawWord) -> bool {
    (w.0 & 0b110) == 0
}

#[inline(always)]
const fn is_cons_word(w: RawWord) -> bool {
    let t = w.0 & TAG_MASK;
    t == TAG_CONS || (t == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_CONS)
}

#[inline(always)]
const fn is_tuple_word(w: RawWord) -> bool {
    let t = w.0 & TAG_MASK;
    t == TAG_TUPLE || (t == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_TUPLE)
}

#[inline(always)]
const fn is_boxed_word(w: RawWord) -> bool {
    let t = w.0 & TAG_MASK;
    t == TAG_BOXED || (t == TAG_OVERFLOW && ((w.0 >> 3) & TAG_MASK) == TAG_BOXED)
}

fn turn_read_for<'a, 'call>(heap: &'a HeapMut<'call>) -> Option<TurnRead<'a, 'call>> {
    let young_ro = heap.young.get(..heap.young_top)?;
    let old_ro = &*heap.old;
    let lit_ro = heap.lit;
    let ovf_ro = heap
        .overflow
        .as_ref()
        .map_or(&[][..], |ov| ov.words.as_slice());
    Some(TurnRead::new([young_ro, old_ro, lit_ro, ovf_ro], heap.bins))
}

fn raw_word_to_etf(
    heap: &HeapMut<'_>,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    local_node: &Atom,
    local_creation: u32,
    root: RawWord,
) -> Result<EtfTerm, BifErr> {
    enum Work {
        Val(RawWord, usize),
        BuildTuple(usize),
        BuildList { count: usize },
        BuildMap(usize),
    }

    let mut stack = Vec::with_capacity(16);
    let mut results: Vec<EtfTerm> = Vec::with_capacity(16);
    stack.push(Work::Val(root, 0));

    while let Some(item) = stack.pop() {
        match item {
            Work::BuildTuple(arity) => {
                let start = results.len().checked_sub(arity).ok_or(BifErr::BadArg)?;
                let elems: Vec<EtfTerm> = results.drain(start..).collect();
                results.push(EtfTerm::Tuple(elems));
            }
            Work::BuildList { count } => {
                let tail = results.pop().ok_or(BifErr::BadArg)?;
                let start = results.len().checked_sub(count).ok_or(BifErr::BadArg)?;
                let elements: Vec<EtfTerm> = results.drain(start..).collect();
                results.push(EtfTerm::List {
                    elements,
                    tail: Box::new(tail),
                });
            }
            Work::BuildMap(pairs) => {
                let need = pairs.checked_mul(2).ok_or(BifErr::SystemLimit)?;
                let start = results.len().checked_sub(need).ok_or(BifErr::BadArg)?;
                let mut map_pairs = Vec::with_capacity(pairs);
                {
                    let mut it = results.drain(start..);
                    while let (Some(k), Some(v)) = (it.next(), it.next()) {
                        map_pairs.push((k, v));
                    }
                }
                results.push(EtfTerm::Map(map_pairs));
            }
            Work::Val(w, depth) => {
                if depth > MAX_PG_TERM_DEPTH {
                    return Err(BifErr::SystemLimit);
                }
                if is_immediate_word(w) {
                    if w.0 == NIL_RAW {
                        results.push(EtfTerm::Nil);
                    } else if w.0 == EMPTY_TUPLE_RAW {
                        results.push(EtfTerm::Tuple(Vec::new()));
                    } else if (w.0 & TAG_MASK) == TAG_SMALL {
                        let v = w.as_small().unwrap_or(0);
                        if let Ok(b) = u8::try_from(v) {
                            results.push(EtfTerm::SmallInteger(b));
                        } else if let Ok(i) = i32::try_from(v) {
                            results.push(EtfTerm::Integer(i));
                        } else {
                            let sign = if v < 0 {
                                Sign::Negative
                            } else {
                                Sign::Positive
                            };
                            let mut digits = v.unsigned_abs().to_le_bytes().to_vec();
                            while digits.last() == Some(&0) && digits.len() > 1 {
                                digits.pop();
                            }
                            results.push(EtfTerm::BigInt(BigInt { sign, digits }));
                        }
                    } else if (w.0 & IMM_BYTE_MASK) == IMM_ATOM_TAG {
                        let atom = resolve_erly_atom(atoms, w).map_err(|_| BifErr::BadArg)?;
                        results.push(EtfTerm::Atom(atom));
                    } else if (w.0 & IMM_BYTE_MASK) == IMM_PID_TAG {
                        let pid = identity_to_erly_pid(nodes, local_node, local_creation, &[w])
                            .map_err(|_| BifErr::BadArg)?;
                        results.push(EtfTerm::Pid(pid));
                    } else if (w.0 & IMM_BYTE_MASK) == IMM_PORT_TAG {
                        let port = identity_to_erly_port(nodes, local_node, local_creation, &[w])
                            .map_err(|_| BifErr::BadArg)?;
                        results.push(EtfTerm::Port(port));
                    } else {
                        return Err(BifErr::BadArg);
                    }
                    continue;
                }

                if is_cons_word(w) {
                    let mut elems = Vec::new();
                    let mut cur = w;
                    while is_cons_word(cur) {
                        let pair = heap
                            .object_tail(cur, TAG_CONS)
                            .and_then(|s| s.get(..2))
                            .ok_or(BifErr::BadArg)?;
                        if elems.len() >= MAX_PG_CONTAINER_LEN {
                            return Err(BifErr::SystemLimit);
                        }
                        elems.push(pair[0]);
                        cur = pair[1];
                    }
                    let count = elems.len();
                    stack.push(Work::BuildList { count });
                    stack.push(Work::Val(cur, depth + 1));
                    for elem in elems.into_iter().rev() {
                        stack.push(Work::Val(elem, depth + 1));
                    }
                    continue;
                }

                if is_tuple_word(w) {
                    let tail = heap.object_tail(w, TAG_TUPLE).ok_or(BifErr::BadArg)?;
                    let hdr = tail.first().ok_or(BifErr::BadArg)?.0;
                    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                        return Err(BifErr::BadArg);
                    }
                    let arity = RawWord::header_payload(hdr);
                    if arity > MAX_PG_CONTAINER_LEN {
                        return Err(BifErr::SystemLimit);
                    }
                    let elems = tail.get(1..1 + arity).ok_or(BifErr::BadArg)?;
                    stack.push(Work::BuildTuple(arity));
                    for &elem in elems.iter().rev() {
                        stack.push(Work::Val(elem, depth + 1));
                    }
                    continue;
                }

                if is_boxed_word(w) {
                    let tail = heap.object_tail(w, TAG_BOXED).ok_or(BifErr::BadArg)?;
                    let hdr = tail.first().ok_or(BifErr::BadArg)?.0;
                    match hdr & HDR_SUBTAG_MASK {
                        HDR_BIG_INT => {
                            let is_neg = ((hdr >> 7) & 1) != 0;
                            let limb_count = RawWord::header_payload(hdr);
                            if limb_count == 0 || limb_count > MAX_PG_BIGINT_LIMBS {
                                return Err(BifErr::SystemLimit);
                            }
                            let limb_words = tail.get(1..1 + limb_count).ok_or(BifErr::BadArg)?;
                            let mut bytes = Vec::with_capacity(limb_count * 8);
                            for lw in limb_words {
                                bytes.extend_from_slice(&lw.0.to_le_bytes());
                            }
                            while bytes.last() == Some(&0) && bytes.len() > 1 {
                                bytes.pop();
                            }
                            let sign = if is_neg {
                                Sign::Negative
                            } else {
                                Sign::Positive
                            };
                            results.push(EtfTerm::BigInt(BigInt {
                                sign,
                                digits: bytes,
                            }));
                        }
                        HDR_FLOAT => {
                            let bits = tail.get(1).ok_or(BifErr::BadArg)?.0;
                            let f = f64::from_bits(bits);
                            results.push(EtfTerm::Float(
                                EtfFloat::try_from(f).map_err(|_| BifErr::BadArg)?,
                            ));
                        }
                        HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => {
                            let read = turn_read_for(heap).ok_or(BifErr::BadArg)?;
                            if (hdr & HDR_SUBTAG_MASK) == HDR_SUB_BIN {
                                let (bit_len_rem, _) = RawWord::sub_bin_rem_bits(hdr);
                                if bit_len_rem != 0 {
                                    let bit_len = tail.get(3).ok_or(BifErr::BadArg)?.0 as usize;
                                    if bit_len > MAX_PG_CONTAINER_LEN {
                                        return Err(BifErr::SystemLimit);
                                    }
                                    // Extract whole bytes + trailing partial byte
                                    let view =
                                        read_binary(&read, read.brand(w)).ok_or(BifErr::BadArg)?;
                                    let bb =
                                        BitBinary::new(bin_view_slice(&view).to_vec(), bit_len_rem)
                                            .map_err(|_| BifErr::BadArg)?;
                                    results.push(EtfTerm::BitBinary(bb));
                                    continue;
                                }
                            }
                            let view = read_binary(&read, read.brand(w)).ok_or(BifErr::BadArg)?;
                            results.push(EtfTerm::Binary(bin_view_slice(&view).to_vec()));
                        }
                        HDR_LOCAL_REF | HDR_EXTERNAL_ID => {
                            let kind = (hdr >> 7) & 0b11;
                            if (hdr & HDR_SUBTAG_MASK) == HDR_LOCAL_REF {
                                let ref_val =
                                    identity_to_erly_ref(nodes, local_node, local_creation, tail)
                                        .map_err(|_| BifErr::BadArg)?;
                                results.push(EtfTerm::Reference(ref_val));
                            } else {
                                match kind {
                                    0 => {
                                        let pid = identity_to_erly_pid(
                                            nodes,
                                            local_node,
                                            local_creation,
                                            tail,
                                        )
                                        .map_err(|_| BifErr::BadArg)?;
                                        results.push(EtfTerm::Pid(pid));
                                    }
                                    1 => {
                                        let port = identity_to_erly_port(
                                            nodes,
                                            local_node,
                                            local_creation,
                                            tail,
                                        )
                                        .map_err(|_| BifErr::BadArg)?;
                                        results.push(EtfTerm::Port(port));
                                    }
                                    _ => {
                                        let ref_val = identity_to_erly_ref(
                                            nodes,
                                            local_node,
                                            local_creation,
                                            tail,
                                        )
                                        .map_err(|_| BifErr::BadArg)?;
                                        results.push(EtfTerm::Reference(ref_val));
                                    }
                                }
                            }
                        }
                        HDR_FLATMAP | HDR_HAMT_NODE => {
                            let read = turn_read_for(heap).ok_or(BifErr::BadArg)?;
                            let pairs = collect_map_pairs(&read, w);
                            if pairs.len() > MAX_PG_CONTAINER_LEN {
                                return Err(BifErr::SystemLimit);
                            }
                            let count = pairs.len();
                            stack.push(Work::BuildMap(count));
                            for (k, v) in pairs.into_iter().rev() {
                                stack.push(Work::Val(v, depth + 1));
                                stack.push(Work::Val(k, depth + 1));
                            }
                        }
                        _ => return Err(BifErr::BadArg),
                    }
                    continue;
                }

                return Err(BifErr::BadArg);
            }
        }
    }

    results.pop().ok_or(BifErr::BadArg)
}

fn alloc_encoded_identity(heap: &mut HeapMut<'_>, id: EncodedIdentity) -> RawWord {
    if let Some(imm) = id.as_immediate() {
        return imm;
    }
    let words = id.as_words();
    let top = heap.young_top;
    if let Some(end) = top.checked_add(words.len())
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst.copy_from_slice(words);
        heap.young_top = end;
        return RawWord::direct(TAG_BOXED, dreamvm_core_word::SPACE_YOUNG, top);
    }
    let ov = heap.overflow_mut();
    let idx = ov.words.len();
    ov.words.extend_from_slice(words);
    RawWord::overflow_ref(TAG_BOXED, idx)
}

fn etf_to_raw_word(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    local_node: &str,
    local_creation: u32,
    root_term: &EtfTerm,
    initial_depth: usize,
) -> Result<RawWord, BifErr> {
    enum EtfWork<'a> {
        Term(&'a EtfTerm, usize),
        BuildTuple(usize),
        BuildList(usize),
        BuildMap(usize),
    }

    let mut stack = Vec::with_capacity(16);
    let mut results: Vec<RawWord> = Vec::with_capacity(16);
    stack.push(EtfWork::Term(root_term, initial_depth));

    while let Some(step) = stack.pop() {
        match step {
            EtfWork::BuildTuple(arity) => {
                let start = results.len().checked_sub(arity).ok_or(BifErr::BadArg)?;
                let elems = results.get(start..).ok_or(BifErr::BadArg)?;
                let tup = heap.alloc_tuple(elems);
                results.truncate(start);
                results.push(tup);
            }
            EtfWork::BuildList(count) => {
                let mut acc = results.pop().ok_or(BifErr::BadArg)?;
                let start = results.len().checked_sub(count).ok_or(BifErr::BadArg)?;
                let elems = results.get(start..).ok_or(BifErr::BadArg)?;
                for &elem in elems.iter().rev() {
                    acc = heap.alloc_cons(elem, acc);
                }
                results.truncate(start);
                results.push(acc);
            }
            EtfWork::BuildMap(pair_count) => {
                let need = pair_count.checked_mul(2).ok_or(BifErr::SystemLimit)?;
                let start = results.len().checked_sub(need).ok_or(BifErr::BadArg)?;
                let mut raw_pairs = Vec::with_capacity(pair_count);
                {
                    let mut it = results.drain(start..);
                    while let (Some(k), Some(v)) = (it.next(), it.next()) {
                        raw_pairs.push((k, v));
                    }
                }
                let map_w = if raw_pairs.len() <= 32 {
                    alloc_flatmap_pairs_raw(heap, &raw_pairs).map_err(BifErr::from_heap_err)?
                } else {
                    let mut m = alloc_empty_hamt_raw(heap);
                    for (k, v) in raw_pairs {
                        m = map_put_raw(heap, m, k, v).map_err(BifErr::from_heap_err)?;
                    }
                    m
                };
                results.push(map_w);
            }
            EtfWork::Term(term, depth) => {
                if depth > MAX_PG_TERM_DEPTH {
                    return Err(BifErr::SystemLimit);
                }
                match term {
                    EtfTerm::Nil => results.push(RawWord::NIL),
                    EtfTerm::SmallInteger(v) => results.push(RawWord::small(i64::from(*v))),
                    EtfTerm::Integer(v) => results.push(RawWord::small(i64::from(*v))),
                    EtfTerm::BigInt(bi) => {
                        let max_bytes = MAX_PG_BIGINT_LIMBS.saturating_mul(8);
                        if bi.digits.len() > max_bytes {
                            return Err(BifErr::SystemLimit);
                        }
                        if bi.digits.len() <= 8 {
                            let mut buf = [0u8; 8];
                            if let Some(dst) = buf.get_mut(..bi.digits.len()) {
                                dst.copy_from_slice(&bi.digits);
                            }
                            let mag = u64::from_le_bytes(buf);
                            let signed = if bi.sign == Sign::Negative {
                                -i128::from(mag)
                            } else {
                                i128::from(mag)
                            };
                            if (i128::from(SMALL_MIN)..=i128::from(SMALL_MAX)).contains(&signed) {
                                results.push(RawWord::small(signed as i64));
                                continue;
                            }
                        }
                        let limb_cap = bi.digits.len().div_ceil(8).max(1);
                        let mut limbs = Vec::with_capacity(limb_cap);
                        for chunk in bi.digits.chunks(8) {
                            let mut buf = [0u8; 8];
                            if let Some(dst) = buf.get_mut(..chunk.len()) {
                                dst.copy_from_slice(chunk);
                            }
                            limbs.push(u64::from_le_bytes(buf));
                        }
                        while limbs.last() == Some(&0) && limbs.len() > 1 {
                            limbs.pop();
                        }
                        results.push(from_sign_and_limbs(heap, bi.sign == Sign::Negative, &limbs));
                    }
                    EtfTerm::Float(f) => results.push(heap.alloc_float(f.value())),
                    EtfTerm::Atom(a) => {
                        let w = intern_erly_atom(atoms, a).map_err(|_| BifErr::SystemLimit)?;
                        results.push(w);
                    }
                    EtfTerm::Binary(bytes) => {
                        if bytes.len() > MAX_PG_CONTAINER_LEN * 16 {
                            return Err(BifErr::SystemLimit);
                        }
                        results.push(alloc_binary_raw(heap, bytes));
                    }
                    EtfTerm::BitBinary(bb) => {
                        let bytes = bb.bytes();
                        let bin = alloc_binary_raw(heap, bytes);
                        let bits = bb.bits_in_last_byte();
                        if bits == 8 || bytes.is_empty() {
                            results.push(bin);
                        } else {
                            let byte_len = bytes.len() - 1;
                            let sb = dreamvm_core_heap::binary::alloc_sub_bin_raw(
                                heap, bits, 0, bin, 0, byte_len,
                            )
                            .map_err(|_| BifErr::SystemLimit)?;
                            results.push(sb);
                        }
                    }
                    EtfTerm::Pid(pid) => {
                        let id = erly_pid_to_identity(nodes, local_node, local_creation, pid);
                        results.push(alloc_encoded_identity(heap, id));
                    }
                    EtfTerm::Port(port) => {
                        let id = erly_port_to_identity(nodes, local_node, local_creation, port);
                        results.push(alloc_encoded_identity(heap, id));
                    }
                    EtfTerm::Reference(r) => {
                        let id = erly_ref_to_identity(nodes, local_node, local_creation, r)
                            .map_err(|_| BifErr::BadArg)?;
                        results.push(alloc_encoded_identity(heap, id));
                    }
                    EtfTerm::Tuple(elems) => {
                        if elems.is_empty() {
                            results.push(RawWord::EMPTY_TUPLE);
                            continue;
                        }
                        if elems.len() > MAX_PG_CONTAINER_LEN {
                            return Err(BifErr::SystemLimit);
                        }
                        stack.push(EtfWork::BuildTuple(elems.len()));
                        for elem in elems.iter().rev() {
                            stack.push(EtfWork::Term(elem, depth + 1));
                        }
                    }
                    EtfTerm::List { elements, tail } => {
                        if elements.len() > MAX_PG_CONTAINER_LEN {
                            return Err(BifErr::SystemLimit);
                        }
                        stack.push(EtfWork::BuildList(elements.len()));
                        stack.push(EtfWork::Term(tail, depth + 1));
                        for elem in elements.iter().rev() {
                            stack.push(EtfWork::Term(elem, depth + 1));
                        }
                    }
                    EtfTerm::Map(pairs) => {
                        if pairs.is_empty() {
                            results.push(alloc_empty_hamt_raw(heap));
                            continue;
                        }
                        if pairs.len() > MAX_PG_CONTAINER_LEN {
                            return Err(BifErr::SystemLimit);
                        }
                        stack.push(EtfWork::BuildMap(pairs.len()));
                        for (k, v) in pairs.iter().rev() {
                            stack.push(EtfWork::Term(v, depth + 1));
                            stack.push(EtfWork::Term(k, depth + 1));
                        }
                    }
                    _ => return Err(BifErr::BadArg),
                }
            }
        }
    }

    results.pop().ok_or(BifErr::BadArg)
}

/// Writes a slice of [`ErlPid`] directly into `BifCtx<'call>` young space (automatic `OverflowScratch` spill)
/// with zero `TermDocument` / `OwnedTerm` intermediates.
fn write_pid_list_to_ctx<'call>(
    ctx: &mut BifCtx<'call>,
    nodes: &NodeIdentityTable,
    local_node: &str,
    local_creation: u32,
    pids: &[ErlPid],
) -> Result<RawWord, BifErr> {
    if pids.len() > MAX_PG_CONTAINER_LEN {
        return Err(BifErr::SystemLimit);
    }
    let mut acc = RawWord::NIL;
    for pid in pids.iter().rev() {
        let id = erly_pid_to_identity(nodes, local_node, local_creation, pid);
        let pid_w = alloc_encoded_identity(&mut ctx.heap, id);
        acc = ctx.heap.alloc_cons(pid_w, acc);
    }
    Ok(acc)
}

fn decode_scope_name(atoms: &AtomTable, word: RawWord) -> Result<String, BifErr> {
    let idx = word.as_atom().ok_or(BifErr::BadArg)?;
    if idx == 0 {
        return Err(BifErr::BadArg);
    }
    atoms.resolve(idx).ok_or(BifErr::BadArg)
}

fn decode_pid_or_list(
    service: &CorePgService,
    heap: &HeapMut<'_>,
    word: RawWord,
) -> Result<Vec<ErlPid>, BifErr> {
    if let Some(pid) = service.pid_raw_to_erly(word) {
        return Ok(vec![pid]);
    }
    if !is_cons_word(word) && word.0 != NIL_RAW {
        return Err(BifErr::BadArg);
    }
    let mut pids = Vec::new();
    let mut cur = word;
    while is_cons_word(cur) {
        let pair = heap
            .object_tail(cur, TAG_CONS)
            .and_then(|s| s.get(..2))
            .ok_or(BifErr::BadArg)?;
        if pids.len() >= MAX_PG_CONTAINER_LEN {
            return Err(BifErr::SystemLimit);
        }
        let pid = service.pid_raw_to_erly(pair[0]).ok_or(BifErr::BadArg)?;
        pids.push(pid);
        cur = pair[1];
    }
    if cur.0 != NIL_RAW {
        return Err(BifErr::BadArg);
    }
    Ok(pids)
}

fn decode_ref(
    service: &CorePgService,
    heap: &HeapMut<'_>,
    word: RawWord,
) -> Result<ErlRef, BifErr> {
    if !is_boxed_word(word) {
        return Err(BifErr::BadArg);
    }
    let tail = heap.object_tail(word, TAG_BOXED).ok_or(BifErr::BadArg)?;
    identity_to_erly_ref(
        &service.nodes,
        &service.local_node,
        service.local_creation,
        tail,
    )
    .map_err(|_| BifErr::BadArg)
}

// ============================================================================
// CoreBifFn Entrypoints (`0` `sret`, `0` `panic_bounds_check`)
// ============================================================================

/// `pg:join/3` -> `ok`
pub fn cbif_pg_join_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(arg0), Some(arg1), Some(arg2)) = (args.first(), args.get(1), args.get(2)) else {
        return BifRet::err(BifErr::BadArity);
    };
    pg_join_impl(env, arg0.raw(), arg1.raw(), arg2.raw())
}

/// `pg:join/2` -> `ok` (default `pg` scope)
pub fn cbif_pg_join_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(arg0), Some(arg1)) = (args.first(), args.get(1)) else {
        return BifRet::err(BifErr::BadArity);
    };
    let scope = RawWord::atom(env.atoms.intern(DEFAULT_PG_SCOPE));
    pg_join_impl(env, scope, arg0.raw(), arg1.raw())
}

fn pg_join_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    scope_w: RawWord,
    group_w: RawWord,
    pids_w: RawWord,
) -> BifRet<'call> {
    let Some(service) = current_core_pg_service() else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(scope) = decode_scope_name(env.atoms, scope_w) else {
        return BifRet::err(BifErr::BadArg);
    };
    let pids = match decode_pid_or_list(&service, &env.ctx.heap, pids_w) {
        Ok(p) => p,
        Err(e) => return BifRet::err(e),
    };
    let group = match raw_word_to_etf(
        &env.ctx.heap,
        env.atoms,
        &service.nodes,
        &service.local_node,
        service.local_creation,
        group_w,
    ) {
        Ok(g) => g,
        Err(e) => return BifRet::err(e),
    };
    match service.execute_join(&scope, group, pids) {
        Ok(()) => BifRet::ok(BifVal::atom(ATOM_OK)),
        Err(e) => BifRet::err(e),
    }
}

/// `pg:leave/3` -> `ok | not_joined`
pub fn cbif_pg_leave_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(arg0), Some(arg1), Some(arg2)) = (args.first(), args.get(1), args.get(2)) else {
        return BifRet::err(BifErr::BadArity);
    };
    pg_leave_impl(env, arg0.raw(), arg1.raw(), arg2.raw())
}

/// `pg:leave/2` -> `ok | not_joined` (default `pg` scope)
pub fn cbif_pg_leave_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(arg0), Some(arg1)) = (args.first(), args.get(1)) else {
        return BifRet::err(BifErr::BadArity);
    };
    let scope = RawWord::atom(env.atoms.intern(DEFAULT_PG_SCOPE));
    pg_leave_impl(env, scope, arg0.raw(), arg1.raw())
}

fn pg_leave_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    scope_w: RawWord,
    group_w: RawWord,
    pids_w: RawWord,
) -> BifRet<'call> {
    let Some(service) = current_core_pg_service() else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(scope) = decode_scope_name(env.atoms, scope_w) else {
        return BifRet::err(BifErr::BadArg);
    };
    let pids = match decode_pid_or_list(&service, &env.ctx.heap, pids_w) {
        Ok(p) => p,
        Err(e) => return BifRet::err(e),
    };
    let group = match raw_word_to_etf(
        &env.ctx.heap,
        env.atoms,
        &service.nodes,
        &service.local_node,
        service.local_creation,
        group_w,
    ) {
        Ok(g) => g,
        Err(e) => return BifRet::err(e),
    };
    match service.execute_leave(&scope, group, pids) {
        Ok(true) => BifRet::ok(BifVal::atom(ATOM_OK)),
        Ok(false) => {
            let not_joined = env.atoms.intern("not_joined");
            BifRet::ok(BifVal::atom(not_joined))
        }
        Err(e) => BifRet::err(e),
    }
}

/// `pg:monitor_scope/1` -> `{Ref, #{Group => [Pid]}}`
pub fn cbif_pg_monitor_scope_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg0) = args.first() else {
        return BifRet::err(BifErr::BadArity);
    };
    pg_monitor_scope_impl(env, arg0.raw())
}

/// `pg:monitor_scope/0` -> `{Ref, #{Group => [Pid]}}`
pub fn cbif_pg_monitor_scope_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let scope = RawWord::atom(env.atoms.intern(DEFAULT_PG_SCOPE));
    pg_monitor_scope_impl(env, scope)
}

fn pg_monitor_scope_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    scope_w: RawWord,
) -> BifRet<'call> {
    let Some(service) = current_core_pg_service() else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(scope) = decode_scope_name(env.atoms, scope_w) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(subscriber) = service.pid_raw_to_erly(env.self_pid) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (ref_, snapshot) = match service.execute_monitor_scope(&scope, subscriber) {
        Ok(res) => res,
        Err(e) => return BifRet::err(e),
    };
    if snapshot.len() > MAX_PG_CONTAINER_LEN {
        return BifRet::err(BifErr::SystemLimit);
    }
    let Ok(ref_id) = erly_ref_to_identity(
        &service.nodes,
        &service.local_node_str,
        service.local_creation,
        &ref_,
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let ref_word = alloc_encoded_identity(&mut env.ctx.heap, ref_id);
    let mut pairs = Vec::with_capacity(snapshot.len());
    for (g, pids) in snapshot {
        let gw = match etf_to_raw_word(
            &mut env.ctx.heap,
            env.atoms,
            &service.nodes,
            &service.local_node_str,
            service.local_creation,
            &g,
            0,
        ) {
            Ok(w) => w,
            Err(e) => return BifRet::err(e),
        };
        let pw = match write_pid_list_to_ctx(
            env.ctx,
            &service.nodes,
            &service.local_node_str,
            service.local_creation,
            &pids,
        ) {
            Ok(w) => w,
            Err(e) => return BifRet::err(e),
        };
        pairs.push((gw, pw));
    }
    let map_word = if pairs.is_empty() {
        alloc_empty_hamt_raw(&mut env.ctx.heap)
    } else if pairs.len() <= 32 {
        match alloc_flatmap_pairs_raw(&mut env.ctx.heap, &pairs) {
            Ok(w) => w,
            Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
        }
    } else {
        let mut m = alloc_empty_hamt_raw(&mut env.ctx.heap);
        for (k, v) in pairs {
            m = match map_put_raw(&mut env.ctx.heap, m, k, v) {
                Ok(w) => w,
                Err(e) => return BifRet::err(BifErr::from_heap_err(e)),
            };
        }
        m
    };
    let tup = env.ctx.heap.alloc_tuple2(ref_word, map_word);
    BifRet::ok(env.ctx.brand_raw(tup))
}

/// `pg:monitor/2` -> `{Ref, [Pid]}`
pub fn cbif_pg_monitor_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(arg0), Some(arg1)) = (args.first(), args.get(1)) else {
        return BifRet::err(BifErr::BadArity);
    };
    pg_monitor_impl(env, arg0.raw(), arg1.raw())
}

/// `pg:monitor/1` -> `{Ref, [Pid]}`
pub fn cbif_pg_monitor_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg0) = args.first() else {
        return BifRet::err(BifErr::BadArity);
    };
    let scope = RawWord::atom(env.atoms.intern(DEFAULT_PG_SCOPE));
    pg_monitor_impl(env, scope, arg0.raw())
}

fn pg_monitor_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    scope_w: RawWord,
    group_w: RawWord,
) -> BifRet<'call> {
    let Some(service) = current_core_pg_service() else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(scope) = decode_scope_name(env.atoms, scope_w) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(subscriber) = service.pid_raw_to_erly(env.self_pid) else {
        return BifRet::err(BifErr::BadArg);
    };
    let group = match raw_word_to_etf(
        &env.ctx.heap,
        env.atoms,
        &service.nodes,
        &service.local_node,
        service.local_creation,
        group_w,
    ) {
        Ok(g) => g,
        Err(e) => return BifRet::err(e),
    };
    let (ref_, pids) = match service.execute_monitor(&scope, group, subscriber) {
        Ok(res) => res,
        Err(e) => return BifRet::err(e),
    };
    let Ok(ref_id) = erly_ref_to_identity(
        &service.nodes,
        &service.local_node_str,
        service.local_creation,
        &ref_,
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let ref_word = alloc_encoded_identity(&mut env.ctx.heap, ref_id);
    let pid_list = match write_pid_list_to_ctx(
        env.ctx,
        &service.nodes,
        &service.local_node_str,
        service.local_creation,
        &pids,
    ) {
        Ok(w) => w,
        Err(e) => return BifRet::err(e),
    };
    let tup = env.ctx.heap.alloc_tuple2(ref_word, pid_list);
    BifRet::ok(env.ctx.brand_raw(tup))
}

/// `pg:demonitor/2` -> `ok`
pub fn cbif_pg_demonitor_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(arg0), Some(arg1)) = (args.first(), args.get(1)) else {
        return BifRet::err(BifErr::BadArity);
    };
    pg_demonitor_impl(env, arg0.raw(), arg1.raw())
}

/// `pg:demonitor/1` -> `ok`
pub fn cbif_pg_demonitor_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg0) = args.first() else {
        return BifRet::err(BifErr::BadArity);
    };
    let scope = RawWord::atom(env.atoms.intern(DEFAULT_PG_SCOPE));
    pg_demonitor_impl(env, scope, arg0.raw())
}

fn pg_demonitor_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    scope_w: RawWord,
    ref_w: RawWord,
) -> BifRet<'call> {
    let Some(service) = current_core_pg_service() else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(scope) = decode_scope_name(env.atoms, scope_w) else {
        return BifRet::err(BifErr::BadArg);
    };
    let ref_ = match decode_ref(&service, &env.ctx.heap, ref_w) {
        Ok(r) => r,
        Err(e) => return BifRet::err(e),
    };
    // OTP 29 `pg:demonitor/1,2` (`pg.erl:350` + `data_publisher:flush_join_leave_messages`)
    // always returns `ok` (even if already demonitored or unknown `Ref`) and flushes any
    // pending `{Ref, join | leave, Group, Pids}` messages from the caller's inbox.
    match service.execute_demonitor(&scope, env.self_pid, ref_) {
        Ok(_) => BifRet::ok(BifVal::atom(ATOM_OK)),
        Err(e) => BifRet::err(e),
    }
}

/// `pg:get_members/2` -> `[Pid]`
pub fn cbif_pg_get_members_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(arg0), Some(arg1)) = (args.first(), args.get(1)) else {
        return BifRet::err(BifErr::BadArity);
    };
    pg_get_members_impl(env, arg0.raw(), arg1.raw(), false)
}

/// `pg:get_members/1` -> `[Pid]`
pub fn cbif_pg_get_members_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg0) = args.first() else {
        return BifRet::err(BifErr::BadArity);
    };
    let scope = RawWord::atom(env.atoms.intern(DEFAULT_PG_SCOPE));
    pg_get_members_impl(env, scope, arg0.raw(), false)
}

/// `pg:get_local_members/2` -> `[Pid]`
pub fn cbif_pg_get_local_members_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(arg0), Some(arg1)) = (args.first(), args.get(1)) else {
        return BifRet::err(BifErr::BadArity);
    };
    pg_get_members_impl(env, arg0.raw(), arg1.raw(), true)
}

/// `pg:get_local_members/1` -> `[Pid]`
pub fn cbif_pg_get_local_members_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg0) = args.first() else {
        return BifRet::err(BifErr::BadArity);
    };
    let scope = RawWord::atom(env.atoms.intern(DEFAULT_PG_SCOPE));
    pg_get_members_impl(env, scope, arg0.raw(), true)
}

fn pg_get_members_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    scope_w: RawWord,
    group_w: RawWord,
    local_only: bool,
) -> BifRet<'call> {
    let Some(service) = current_core_pg_service() else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(scope) = decode_scope_name(env.atoms, scope_w) else {
        return BifRet::ok(BifVal::nil());
    };
    let Ok(group) = raw_word_to_etf(
        &env.ctx.heap,
        env.atoms,
        &service.nodes,
        &service.local_node,
        service.local_creation,
        group_w,
    ) else {
        return BifRet::ok(BifVal::nil());
    };
    let pids = service.execute_get_members(&scope, &group, local_only);
    match write_pid_list_to_ctx(
        env.ctx,
        &service.nodes,
        &service.local_node_str,
        service.local_creation,
        &pids,
    ) {
        Ok(list_w) => BifRet::ok(env.ctx.brand_raw(list_w)),
        Err(e) => BifRet::err(e),
    }
}

/// `pg:which_groups/1` -> `[Group]`
pub fn cbif_pg_which_groups_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg0) = args.first() else {
        return BifRet::err(BifErr::BadArity);
    };
    pg_which_groups_impl(env, arg0.raw(), false)
}

/// `pg:which_groups/0` -> `[Group]`
pub fn cbif_pg_which_groups_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let scope = RawWord::atom(env.atoms.intern(DEFAULT_PG_SCOPE));
    pg_which_groups_impl(env, scope, false)
}

/// `pg:which_local_groups/1` -> `[Group]`
pub fn cbif_pg_which_local_groups_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg0) = args.first() else {
        return BifRet::err(BifErr::BadArity);
    };
    pg_which_groups_impl(env, arg0.raw(), true)
}

/// `pg:which_local_groups/0` -> `[Group]`
pub fn cbif_pg_which_local_groups_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let scope = RawWord::atom(env.atoms.intern(DEFAULT_PG_SCOPE));
    pg_which_groups_impl(env, scope, true)
}

fn pg_which_groups_impl<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    scope_w: RawWord,
    local_only: bool,
) -> BifRet<'call> {
    let Some(service) = current_core_pg_service() else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(scope) = decode_scope_name(env.atoms, scope_w) else {
        return BifRet::err(BifErr::BadArg);
    };
    let groups = service.execute_which_groups(&scope, local_only);
    if groups.len() > MAX_PG_CONTAINER_LEN {
        return BifRet::err(BifErr::SystemLimit);
    }
    let mut acc = RawWord::NIL;
    for g in groups.iter().rev() {
        let gw = match etf_to_raw_word(
            &mut env.ctx.heap,
            env.atoms,
            &service.nodes,
            &service.local_node_str,
            service.local_creation,
            g,
            0,
        ) {
            Ok(w) => w,
            Err(e) => return BifRet::err(e),
        };
        acc = env.ctx.heap.alloc_cons(gw, acc);
    }
    BifRet::ok(env.ctx.brand_raw(acc))
}

/// Flushes unread `{Ref(mon_ref_id), join | leave, Group, Pids}` notifications already folded
/// into `actor`'s mailbox (`pg:demonitor/1,2` `flush_join_leave_messages` semantics).
pub fn flush_pg_notifications_in_actor(
    actor: &mut Actor,
    atoms: &AtomTable,
    mon_ref_id: u64,
) -> usize {
    let join_atom = RawWord::atom(atoms.intern("join"));
    let leave_atom = RawWord::atom(atoms.intern("leave"));
    let mut removed = 0usize;
    let mut abs_idx = actor.hot.msg_head as usize;
    while let Some(&msg) = actor.exec.mailbox.entries.get(abs_idx) {
        let cur_head = actor.hot.msg_head as usize;
        if abs_idx < cur_head {
            abs_idx = cur_head;
            continue;
        }
        let is_match = if msg.tag() == TAG_TUPLE {
            actor
                .exec
                .heap
                .with_turn_read(msg, |read, _| {
                    let s = read.space_slice(msg.0);
                    let idx = msg.ptr_index();
                    let hdr = s.get(idx)?.0;
                    if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(hdr) != 4 {
                        return Some(false);
                    }
                    let kind_w = *s.get(idx + 2)?;
                    if kind_w != join_atom && kind_w != leave_atom {
                        return Some(false);
                    }
                    let ref_w = *s.get(idx + 1)?;
                    if ref_w.tag() != TAG_BOXED {
                        return Some(false);
                    }
                    let rs = read.space_slice(ref_w.0);
                    let r_idx = ref_w.ptr_index();
                    if (rs.get(r_idx)?.0 & HDR_SUBTAG_MASK) != HDR_LOCAL_REF {
                        return Some(false);
                    }
                    Some(rs.get(r_idx + 1)?.0 == mon_ref_id)
                })
                .flatten()
                .unwrap_or(false)
        } else {
            false
        };
        if is_match {
            let mut cur = (abs_idx - cur_head) as u32;
            actor
                .exec
                .mailbox
                .remove_at_cursor(&mut actor.hot.msg_head, &mut cur);
            removed += 1;
        }
        abs_idx += 1;
    }
    removed
}

/// Suppresses unused import warnings for `flush_monitor_down_from_mailbox` while keeping the hook available.
#[doc(hidden)]
pub fn flush_pg_monitor_down_in_actor(actor: &mut Actor, mon_ref_id: u64) -> bool {
    flush_monitor_down_from_mailbox(actor, mon_ref_id)
}

// ============================================================================
// Single-Source `CORE_PG_BIF_TABLE` + `CorePgBifRegistry` + `CoreBifRegistration`
// ============================================================================

macro_rules! declare_core_pg_bifs {
    ($(($name:expr, $arity:expr, $cost:expr, $func:ident)),* $(,)?) => {
        /// Static zero-`dyn` table of Next-Gen `pg:*` BIF entrypoints.
        pub static CORE_PG_BIF_TABLE: &[CoreBifEntry] = &[
            $(
                CoreBifEntry {
                    module: "pg",
                    name: $name,
                    arity: $arity,
                    func: $func,
                },
            )*
        ];

        $(
            inventory::submit! {
                CoreBifRegistration {
                    module: "pg",
                    function: $name,
                    arity: $arity,
                    base_cost: $cost,
                    capability: None,
                    is_public: true,
                    wants_process: true,
                    func: $func,
                    native_impl: env!("CARGO_PKG_NAME"),
                    origin: module_path!(),
                }
            }
        )*
    };
}

declare_core_pg_bifs!(
    ("join", 2, 3, cbif_pg_join_2),
    ("join", 3, 3, cbif_pg_join_3),
    ("leave", 2, 3, cbif_pg_leave_2),
    ("leave", 3, 3, cbif_pg_leave_3),
    ("monitor_scope", 0, 2, cbif_pg_monitor_scope_0),
    ("monitor_scope", 1, 2, cbif_pg_monitor_scope_1),
    ("monitor", 1, 2, cbif_pg_monitor_1),
    ("monitor", 2, 2, cbif_pg_monitor_2),
    ("demonitor", 1, 2, cbif_pg_demonitor_1),
    ("demonitor", 2, 2, cbif_pg_demonitor_2),
    ("get_members", 1, 2, cbif_pg_get_members_1),
    ("get_members", 2, 2, cbif_pg_get_members_2),
    ("get_local_members", 1, 2, cbif_pg_get_local_members_1),
    ("get_local_members", 2, 2, cbif_pg_get_local_members_2),
    ("which_groups", 0, 2, cbif_pg_which_groups_0),
    ("which_groups", 1, 2, cbif_pg_which_groups_1),
    ("which_local_groups", 0, 2, cbif_pg_which_local_groups_0),
    ("which_local_groups", 1, 2, cbif_pg_which_local_groups_1),
);

/// Static zero-`dyn` lookup & dispatch facade over [`CORE_PG_BIF_TABLE`].
pub struct CorePgBifRegistry;

impl CorePgBifRegistry {
    /// Resolves `(module, name, arity)` into a slot index inside [`CORE_PG_BIF_TABLE`].
    #[must_use]
    pub fn resolve_by_names(module: &str, name: &str, arity: u8) -> Option<usize> {
        CORE_PG_BIF_TABLE
            .iter()
            .position(|e| e.arity == arity && e.module == module && e.name == name)
    }

    /// Resolves atom indices into a slot index inside [`CORE_PG_BIF_TABLE`].
    #[must_use]
    pub fn resolve_atoms(
        atoms: &AtomTable,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
    ) -> Option<usize> {
        atoms.with_read_slice(|slice| {
            let m = slice.get(mod_atom as usize)?.as_str();
            let f = slice.get(fun_atom as usize)?.as_str();
            Self::resolve_by_names(m, f, arity)
        })
    }

    /// Dispatches a previously resolved [`CORE_PG_BIF_TABLE`] slot returning [`BifRet<'call>`] in `%rax`.
    #[inline(always)]
    pub fn call<'ctx, 'call, 'vm>(
        slot: usize,
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        let Some(entry) = CORE_PG_BIF_TABLE.get(slot) else {
            return BifRet::err(BifErr::BadArg);
        };
        (entry.func)(env, args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_actor::{
        Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, LocalTimerWheel, fold_signal_into_actor,
    };
    use dreamvm_core_bif::RegionOwnerBifExt;
    use dreamvm_core_heap::{OriginAlloc, ets::EtsRegistry};
    use dreamvm_core_word::ATOM_NORMAL;

    struct DummySubBody;
    impl AsyncActorBody for DummySubBody {
        fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
            AsyncPoll::WaitRecv
        }
    }

    fn make_service() -> (
        Arc<PidSlotDirectory>,
        Arc<AtomTable>,
        Arc<NodeIdentityTable>,
        Arc<CorePgService>,
    ) {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let atom_kill = atoms.intern("kill");
        let atom_killed = atoms.intern("killed");
        let atom_noproc = atoms.intern("noproc");
        let dir = PidSlotDirectory::new(1, atom_kill, atom_killed, atom_noproc);
        let nodes = Arc::new(NodeIdentityTable::new());
        let svc = Arc::new(CorePgService::new(
            "core_pg_test@localhost",
            1,
            Arc::clone(&dir),
            Arc::clone(&atoms),
            Arc::clone(&nodes),
        ));
        (dir, atoms, nodes, svc)
    }

    #[test]
    fn core_pg_multi_actor_join_leave_monitor_and_exit_cleanup() {
        let (dir, atoms, _nodes, svc) = make_service();
        let ets = EtsRegistry::new();

        let (_, pid_sub, _) = dir.reserve_pid_on(0);
        let (_, pid_m1, _) = dir.reserve_pid_on(0);
        let (_, pid_m2, _) = dir.reserve_pid_on(0);

        let mut actor_sub = Actor::new_rust_async(pid_sub, Box::new(DummySubBody), 256, 64);
        let mut wheel = LocalTimerWheel::new(0);

        with_core_pg_service(Arc::clone(&svc), || {
            let scope_w = RawWord::atom(atoms.intern("my_scope"));
            let group_w = RawWord::atom(atoms.intern("workers"));

            // Subscriber calls monitor/2
            let mon_slot = CorePgBifRegistry::resolve_by_names("pg", "monitor", 2).unwrap();
            let mut owner = RegionOwner::with_capacity(256, 64);
            let (mon_res, _) = owner
                .with_bif_ctx(|ctx| {
                    let args = [ctx.brand_raw(scope_w), ctx.brand_raw(group_w)];
                    let mut cenv = CoreBifEnv {
                        ctx,
                        self_pid: pid_sub,
                        atoms: &atoms,
                        ets: &ets,
                        bad_culprit: RawWord::NIL,
                    };
                    CorePgBifRegistry::call(mon_slot, &mut cenv, &args)
                        .into_result()
                        .unwrap()
                        .raw()
                })
                .unwrap();

            // Extract Ref from {Ref, []}
            let tail = owner.young.get(mon_res.ptr_index()..).unwrap();
            let mon_ref = tail[1];
            assert_eq!(tail[2], RawWord::NIL);

            // Member 1 joins
            let join_slot = CorePgBifRegistry::resolve_by_names("pg", "join", 3).unwrap();
            let (j1, _) = owner
                .with_bif_ctx(|ctx| {
                    let args = [
                        ctx.brand_raw(scope_w),
                        ctx.brand_raw(group_w),
                        ctx.brand_raw(pid_m1),
                    ];
                    let mut cenv = CoreBifEnv {
                        ctx,
                        self_pid: pid_m1,
                        atoms: &atoms,
                        ets: &ets,
                        bad_culprit: RawWord::NIL,
                    };
                    CorePgBifRegistry::call(join_slot, &mut cenv, &args)
                        .into_result()
                        .unwrap()
                        .raw()
                })
                .unwrap();
            assert_eq!(j1, RawWord::atom(ATOM_OK));

            // Member 2 joins
            let (j2, _) = owner
                .with_bif_ctx(|ctx| {
                    let args = [
                        ctx.brand_raw(scope_w),
                        ctx.brand_raw(group_w),
                        ctx.brand_raw(pid_m2),
                    ];
                    let mut cenv = CoreBifEnv {
                        ctx,
                        self_pid: pid_m2,
                        atoms: &atoms,
                        ets: &ets,
                        bad_culprit: RawWord::NIL,
                    };
                    CorePgBifRegistry::call(join_slot, &mut cenv, &args)
                        .into_result()
                        .unwrap()
                        .raw()
                })
                .unwrap();
            assert_eq!(j2, RawWord::atom(ATOM_OK));

            // Member 1 leaves explicitly
            let leave_slot = CorePgBifRegistry::resolve_by_names("pg", "leave", 3).unwrap();
            let (l1, _) = owner
                .with_bif_ctx(|ctx| {
                    let args = [
                        ctx.brand_raw(scope_w),
                        ctx.brand_raw(group_w),
                        ctx.brand_raw(pid_m1),
                    ];
                    let mut cenv = CoreBifEnv {
                        ctx,
                        self_pid: pid_m1,
                        atoms: &atoms,
                        ets: &ets,
                        bad_culprit: RawWord::NIL,
                    };
                    CorePgBifRegistry::call(leave_slot, &mut cenv, &args)
                        .into_result()
                        .unwrap()
                        .raw()
                })
                .unwrap();
            assert_eq!(l1, RawWord::atom(ATOM_OK));

            // Member 2 exits without leaving -> automatic group cleanup + leave notification!
            dir.release_pid(pid_m2);
            svc.on_process_exit(pid_m2);

            // Verify get_members is now empty
            let get_slot = CorePgBifRegistry::resolve_by_names("pg", "get_members", 2).unwrap();
            let (members_w, _) = owner
                .with_bif_ctx(|ctx| {
                    let args = [ctx.brand_raw(scope_w), ctx.brand_raw(group_w)];
                    let mut cenv = CoreBifEnv {
                        ctx,
                        self_pid: pid_sub,
                        atoms: &atoms,
                        ets: &ets,
                        bad_culprit: RawWord::NIL,
                    };
                    CorePgBifRegistry::call(get_slot, &mut cenv, &args)
                        .into_result()
                        .unwrap()
                        .raw()
                })
                .unwrap();
            assert_eq!(members_w, RawWord::NIL);

            // Verify subscriber actor received join(m1), join(m2), leave(m1), leave(m2)!
            let slot_arc = dir.slot_for_pid(pid_sub).unwrap();
            let mut signals = Vec::new_in(OriginAlloc::new());
            slot_arc.drain_into(&mut signals);
            let mut delivered = Vec::new();
            for sig in signals {
                if let SignalEnvelope::Message { .. } = &sig {
                    let _ = fold_signal_into_actor(&mut actor_sub, sig, &dir, &mut wheel);
                    if let Some(msg) = actor_sub
                        .exec
                        .mailbox
                        .pop_front(&mut actor_sub.hot.msg_head, &mut actor_sub.hot.save_cursor)
                    {
                        delivered.push(msg);
                    }
                }
            }
            assert_eq!(delivered.len(), 4);
            let join_atom = RawWord::atom(atoms.intern("join"));
            let leave_atom = RawWord::atom(atoms.intern("leave"));
            let mut kinds = Vec::new();
            for w in delivered {
                let h = dreamvm_core_heap::region::HeapMut {
                    young: &mut actor_sub.exec.heap.young,
                    young_top: actor_sub.exec.heap.young_top,
                    old: &mut actor_sub.exec.heap.old,
                    lit: &actor_sub.exec.heap.lit,
                    bins: &mut actor_sub.exec.heap.bins,
                    bin_vheap_young: 0,
                    bin_vheap_limit: usize::MAX,
                    needs_gc: false,
                    overflow: None,
                };
                let tup = h.object_tail(w, TAG_TUPLE).unwrap();
                assert_eq!(RawWord::header_payload(tup[0].0), 4);
                let _ = mon_ref;
                kinds.push(tup[2]);
            }
            assert_eq!(kinds, vec![join_atom, join_atom, leave_atom, leave_atom]);
            let _ = ATOM_NORMAL;
        });
    }
}
