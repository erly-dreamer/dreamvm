//! Next-generation synchronous and off-scheduler [`NodeSubstrate`] adapters
//! backed directly by `dreamvm-core-actor` (`Actor`, `PidSlotDirectory`, and
//! `LocalTimerWheel`) and `dreamvm-core-word::erly_bridge`.
//!
//! - [`DirectNodeSubstrate`] executes `NodeSubstrate` operations as synchronous,
//!   zero-channel in-memory mutations on [`ActorKernel`], including `O(1)`
//!   `LocalTimerWheel` `start_timer` and `cancel_timer`.
//! - [`QueuedNodeSubstrate`] connects off-scheduler tasks and OS threads to the
//!   same [`ActorKernel`], pushing messages directly into per-process
//!   `SignalEnvelope` slots while serving `whereis` and `is_process_alive`
//!   concurrently from [`PidSlotDirectory`] with no query-channel round-trip.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use dreamvm_core_heap::etf_wire::{
    EtfDecodeOpts, EtfEncodeOpts, VmIdentity, decode_etf_v131_to_heap, encode_etf_v131,
};
use dreamvm_core_heap::region::ensure_proc_vec_space;
use dreamvm_core_heap::{OriginAlloc, Processes, RegionOwner};
use dreamvm_core_word::erly_bridge::{
    BridgeError, erly_pid_to_external_words, erly_pid_to_local_raw_word,
    erly_port_to_local_raw_word, erly_ref_to_identity, intern_erly_atom,
    local_raw_word_to_erly_pid, local_raw_word_to_erly_port, resolve_erly_atom,
};
use dreamvm_core_word::{
    ATOM_NORMAL, ATOM_TIMEOUT, AtomTable, EMPTY_TUPLE_RAW, NIL_RAW, NodeIdentityTable, RawWord,
    SMALL_MAX, SMALL_MIN, SPACE_DETACHED, SPACE_YOUNG, TAG_BOXED, TAG_TUPLE,
};
use erly_etf::Term as EtfTerm;
use erly_node_substrate::{
    GenCallEnvelope, GenCallTag, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions,
    SpawnResponse, SubstrateEvent, TimerError, classify_system_message, try_decode_system_message,
    try_from_down_object, try_strip_gen_cast,
};
use erly_symbols::{Atom, MonitorTarget, NodeName, Pid, Port, Ref};

use crate::{
    ALIAS_REF_FLAG, Actor, ActorStatus, AsyncActorBody, AsyncPoll, AsyncTurnCtx, DetachedTerm,
    LocalTimerWheel, MonitorEntry, PidSlotDirectory, SignalEnvelope, SignalFoldResult, TimerToken,
    alloc_kernel_ref_id, alloc_local_ref_on_owner, enqueue_down_object_tuple_ext,
    fold_signal_into_actor,
};

/// Sentinel atom tag for internal `NodeUp` forwarding envelopes (`{'$nodeup', Node}`).
pub const NODEUP_FORWARD_SENTINEL: &str = "$nodeup";

/// Sentinel atom tag for internal `NodeDown` forwarding envelopes (`{'$nodedown', Node, Reason}`).
pub const NODEDOWN_FORWARD_SENTINEL: &str = "$nodedown";

/// Exit control for a composite native process that must release owned children
/// before publishing its own final exit.
pub trait HostExitControl: Send + Sync {
    /// Deliver an exit request; returns `false` if the control owner already stopped.
    fn request_exit(&self, reason: EtfTerm) -> bool;
}

const SUBSTRATE_TIMER_ID2_TAG: u32 = 1 << 31;
const SUBSTRATE_TIMER_RAW_MARKER: u64 = 0x7FFF_0000_0000_0000;
const SUBSTRATE_TIMER_RAW_MASK: u64 = 0xFFFF_0000_0000_0000;
const FIRST_UNSPAWNED_LOCAL_ID: u32 = 0x4000_0000;
const EXTERNAL_EXIT_SIGNAL_SENDER: RawWord = RawWord::local_pid(0, 0x3FFF, 0x7FFF_FFFF);

struct IdleHostActorBody;

impl AsyncActorBody for IdleHostActorBody {
    fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        AsyncPoll::WaitRecv
    }
}

/// Errors surfaced by [`DirectNodeSubstrate`] and [`QueuedNodeSubstrate`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CoreSubstrateError {
    /// Attempted to register the reserved atom `undefined`.
    #[error("cannot register reserved process name 'undefined'")]
    InvalidName,
    /// Supplied PID does not belong to the local node incarnation.
    #[error("pid does not belong to the local node")]
    NotLocalPid,
    /// Target local process does not exist or has already terminated.
    #[error("no such live local process (noproc)")]
    NoProc,
    /// Target local process already owns a registered name.
    #[error("process already has a registered name")]
    AlreadyRegistered,
    /// Requested atom name is already bound to another live process.
    #[error("registered name is already taken")]
    NameAlreadyRegistered,
    /// Requested atom name is not currently bound to a live process.
    #[error("registered name is not bound to a live process")]
    UnregisteredName,
    /// Timer owner PID does not belong to the local node incarnation.
    #[error("timer owner is not a local pid")]
    InvalidTimerOwner,
    /// Timer destination PID does not belong to the local node incarnation.
    #[error("timer destination is not a local pid")]
    InvalidTimerDestination,
    /// Term failed to cross the `erly_etf::Term` boundary.
    #[error("term conversion failed: {0}")]
    TermConversion(String),
    /// Off-scheduler kernel ingress queue has been shut down.
    #[error("actor kernel ingress channel is closed")]
    KernelClosed,
}

impl From<BridgeError> for CoreSubstrateError {
    fn from(err: BridgeError) -> Self {
        Self::TermConversion(err.to_string())
    }
}

/// Outbound remote or VM-apply effect recorded by [`ActorKernel`].
#[derive(Debug, Clone)]
pub enum CoreOutboundEffect {
    /// Outbound message addressed to a remote PID.
    RemotePidSend {
        /// Originating local PID.
        from: Pid,
        /// Remote destination PID.
        to: Pid,
        /// Message payload.
        message: EtfTerm,
    },
    /// Outbound message addressed to `{Name, RemoteNode}`.
    RemoteNameSend {
        /// Originating local PID.
        from: Pid,
        /// Target node name.
        node: NodeName,
        /// Registered name on `node`.
        name: Atom,
        /// Message payload.
        message: EtfTerm,
    },
    /// Outbound message addressed to a remote alias reference.
    RemoteAliasSend {
        /// Originating local PID.
        from: Pid,
        /// Alias reference.
        alias_ref: Ref,
        /// Message payload.
        message: EtfTerm,
    },
    /// Distributed `SPAWN_REPLY` dispatched in response to an inbound `SPAWN_REQUEST`.
    SpawnReply {
        /// Carrying peer node when recorded via `remember_spawn_request_peer`.
        peer_node: Option<NodeName>,
        /// Original spawn request reference.
        request_ref: Ref,
        /// Requester PID on the remote node.
        requester: Pid,
        /// Accepted PID or refusal reason atom.
        response: SpawnResponse,
    },
    /// File-device `catch Module:Function(Args)` evaluation request.
    ApplyMfa {
        /// Requesting device PID to receive `{'$file_io_apply_result', Token, Outcome}`.
        device: Pid,
        /// Correlation token echoed back in the apply result tuple.
        token: u64,
        /// Target BEAM module.
        module: Atom,
        /// Target BEAM function.
        function: Atom,
        /// Evaluated arguments.
        args: Vec<EtfTerm>,
    },
}

/// Shared lossless identity and ETF conversion bridge for [`ActorKernel`].
#[derive(Clone)]
pub struct CoreIdentityBridge {
    atoms: Arc<AtomTable>,
    nodes: Arc<NodeIdentityTable>,
    local_node: Atom,
    local_creation: u32,
    vm_identity: VmIdentity,
    next_unspawned_id: Arc<AtomicU32>,
}

impl CoreIdentityBridge {
    /// Creates a new identity bridge over `atoms` and `nodes` for `(node_name, creation)`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreSubstrateError::TermConversion`] if `node_name` exceeds OTP's
    /// 255-character atom limit.
    pub fn new(
        atoms: Arc<AtomTable>,
        nodes: Arc<NodeIdentityTable>,
        node_name: &str,
        creation: u32,
    ) -> Result<Self, CoreSubstrateError> {
        let local_node = Atom::from_utf8(node_name.as_bytes())
            .map_err(|e| CoreSubstrateError::TermConversion(e.to_string()))?;
        let vm_identity = VmIdentity::new(&atoms, node_name, creation);
        Ok(Self {
            atoms,
            nodes,
            local_node,
            local_creation: creation,
            vm_identity,
            next_unspawned_id: Arc::new(AtomicU32::new(FIRST_UNSPAWNED_LOCAL_ID)),
        })
    }

    /// Returns the shared [`AtomTable`].
    #[must_use]
    pub fn atoms(&self) -> &Arc<AtomTable> {
        &self.atoms
    }

    /// Returns the shared [`NodeIdentityTable`].
    #[must_use]
    pub fn nodes(&self) -> &Arc<NodeIdentityTable> {
        &self.nodes
    }

    /// Returns the local node atom.
    #[must_use]
    pub fn local_node(&self) -> &Atom {
        &self.local_node
    }

    /// Returns the local node incarnation creation number.
    #[must_use]
    pub const fn local_creation(&self) -> u32 {
        self.local_creation
    }

    /// Returns the interned `u32` atom index of the local node name.
    #[must_use]
    pub fn local_node_atom_id(&self) -> u32 {
        self.vm_identity.node_atom_id
    }

    /// Returns `true` when `pid` belongs to this local node name and creation.
    #[inline]
    #[must_use]
    pub fn is_local_pid(&self, pid: &Pid) -> bool {
        self.to_local_raw_pid(pid).is_some()
    }

    /// Encodes `pid` as an immediate `RawWord` when it belongs to this local node incarnation.
    #[inline]
    #[must_use]
    pub fn to_local_raw_pid(&self, pid: &Pid) -> Option<RawWord> {
        erly_pid_to_local_raw_word(pid, self.local_node.as_str(), self.local_creation)
    }

    /// Decodes a local immediate PID `RawWord` into a canonical [`Pid`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreSubstrateError`] if `word` is not an immediate local PID.
    #[inline]
    pub fn raw_pid_to_erly(&self, word: RawWord) -> Result<Pid, CoreSubstrateError> {
        Ok(local_raw_word_to_erly_pid(
            word,
            &self.local_node,
            self.local_creation,
        )?)
    }

    /// Decodes a local immediate port `RawWord` into a canonical [`Port`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreSubstrateError`] if `word` is not an immediate local port.
    #[inline]
    pub fn raw_port_to_erly(&self, word: RawWord) -> Result<Port, CoreSubstrateError> {
        Ok(local_raw_word_to_erly_port(
            word,
            &self.local_node,
            self.local_creation,
        )?)
    }

    /// Mints an unspawned local [`Pid`] (`is_local_pid == true`, `is_process_alive == false`).
    #[must_use]
    pub fn mint_unspawned_local_pid(&self) -> Pid {
        let id = self.next_unspawned_id.fetch_add(1, Ordering::Relaxed);
        Pid::new(self.local_node.clone(), id, 1, self.local_creation)
    }

    /// Mints a fresh local 96-bit [`Ref`] backed by `alloc_kernel_ref_id`.
    #[must_use]
    pub fn mint_local_ref(&self) -> (u64, Ref) {
        let ref_id = alloc_kernel_ref_id();
        let r = self.ref_from_u64_and_id2(ref_id, 0);
        (ref_id, r)
    }

    #[inline]
    fn ref_from_u64_and_id2(&self, word1: u64, id2: u32) -> Ref {
        let id0 = word1 as u32;
        let id1 = (word1 >> 32) as u32;
        Ref::new(
            self.local_node.clone(),
            self.local_creation,
            &[id0, id1, id2],
        )
        .expect("3-word reference IDs are always within 1..=5")
    }

    /// Extracts `(word1_u64, id2_u32)` from a local [`Ref`], or returns `None` if external.
    #[inline]
    #[must_use]
    pub fn unpack_local_ref(&self, r: &Ref) -> Option<(u64, u32)> {
        if r.node() != &self.local_node || r.creation() != self.local_creation {
            return None;
        }
        let ids = r.ids();
        let id0 = ids.first().copied()?;
        let id1 = ids.get(1).copied().unwrap_or(0);
        let id2 = ids.get(2).copied().unwrap_or(0);
        Some(((u64::from(id1) << 32) | u64::from(id0), id2))
    }

    #[inline]
    fn try_immediate_from_etf(
        &self,
        term: &EtfTerm,
    ) -> Result<Option<RawWord>, CoreSubstrateError> {
        match term {
            EtfTerm::Nil => Ok(Some(RawWord::nil())),
            EtfTerm::SmallInteger(n) => Ok(Some(RawWord::small(i64::from(*n)))),
            EtfTerm::Integer(n) => Ok(Some(RawWord::small(i64::from(*n)))),
            EtfTerm::Atom(a) => Ok(Some(intern_erly_atom(&self.atoms, a)?)),
            EtfTerm::Pid(p) => Ok(self.to_local_raw_pid(p)),
            EtfTerm::Port(p) => Ok(erly_port_to_local_raw_word(
                p,
                self.local_node.as_str(),
                self.local_creation,
            )),
            EtfTerm::Tuple(elems) if elems.is_empty() => Ok(Some(RawWord(EMPTY_TUPLE_RAW))),
            _ => Ok(None),
        }
    }

    /// Converts an [`EtfTerm`] into a self-contained [`DetachedTerm`], taking a
    /// zero-allocation fast path for immediates, references, external PIDs, and
    /// small (`<= 3`-element) tuples of immediates.
    ///
    /// # Errors
    ///
    /// Returns [`CoreSubstrateError::TermConversion`] if `term` violates OTP identity or
    /// atom limits.
    pub fn etf_to_detached(&self, term: &EtfTerm) -> Result<DetachedTerm, CoreSubstrateError> {
        if let Some(imm) = self.try_immediate_from_etf(term)? {
            return Ok(DetachedTerm::Immediate(imm));
        }
        match term {
            EtfTerm::Tuple(elems) if elems.len() <= 3 => {
                let mut words = [RawWord::nil(); 4];
                words[0] = RawWord::tuple_header(elems.len());
                let mut all_imm = true;
                for (i, el) in elems.iter().enumerate() {
                    if let Some(w) = self.try_immediate_from_etf(el)? {
                        words[i + 1] = w;
                    } else {
                        all_imm = false;
                        break;
                    }
                }
                if all_imm {
                    return Ok(DetachedTerm::InlineWords {
                        root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0),
                        len: (elems.len() + 1) as u8,
                        words,
                    });
                }
            }
            EtfTerm::Pid(p) => {
                let [w0, w1] = erly_pid_to_external_words(&self.nodes, p);
                let mut words = [RawWord::nil(); 4];
                words[0] = w0;
                words[1] = w1;
                return Ok(DetachedTerm::InlineWords {
                    root: RawWord::direct(TAG_BOXED, SPACE_DETACHED, 0),
                    len: 2,
                    words,
                });
            }
            EtfTerm::Reference(r) => {
                let enc = erly_ref_to_identity(
                    &self.nodes,
                    self.local_node.as_str(),
                    self.local_creation,
                    r,
                )?;
                let slice = enc.as_words();
                if slice.len() <= 4 {
                    let mut words = [RawWord::nil(); 4];
                    words[..slice.len()].copy_from_slice(slice);
                    return Ok(DetachedTerm::InlineWords {
                        root: RawWord::direct(TAG_BOXED, SPACE_DETACHED, 0),
                        len: slice.len() as u8,
                        words,
                    });
                }
            }
            EtfTerm::BigInt(big) => {
                if let Some(v) = erly_etf::term_to_i64(term)
                    && (SMALL_MIN..=SMALL_MAX).contains(&v)
                {
                    let _ = big;
                    return Ok(DetachedTerm::Immediate(RawWord::small(v)));
                }
            }
            _ => {}
        }

        let bytes = erly_etf::encode_with_prefix(term);
        let mut scratch_owner = RegionOwner::with_capacity((bytes.len().div_ceil(4)).max(64), 16);
        let (decode_res, overflow) = scratch_owner
            .with_heap_mut(|h| {
                decode_etf_v131_to_heap(
                    &bytes,
                    h,
                    &self.atoms,
                    &self.nodes,
                    &self.vm_identity,
                    None,
                    EtfDecodeOpts::default(),
                )
            })
            .ok_or_else(|| CoreSubstrateError::TermConversion("invalid scratch heap".to_owned()))?;
        let decoded =
            decode_res.map_err(|e| CoreSubstrateError::TermConversion(format!("{e:?}")))?;
        let mut root = decoded.root;
        if let Some(ref ov) = overflow {
            let needed = scratch_owner
                .young_top
                .saturating_add(ov.words.len())
                .saturating_add(16);
            if scratch_owner.spare_young.len() < needed {
                scratch_owner.spare_young.resize(needed, RawWord::nil());
            }
            let _ = scratch_owner.collect_minor(core::slice::from_mut(&mut root), Some(ov));
        }
        Ok(DetachedTerm::from_owner(&mut scratch_owner, root))
    }

    /// Materializes `word` from `owner` into a canonical [`EtfTerm`], taking a
    /// zero-byte-buffer fast path for immediates.
    ///
    /// # Errors
    ///
    /// Returns [`CoreSubstrateError::TermConversion`] if `word` cannot be projected to ETF.
    pub fn owner_word_to_etf(
        &self,
        owner: &RegionOwner,
        word: RawWord,
    ) -> Result<EtfTerm, CoreSubstrateError> {
        if word.0 == NIL_RAW {
            return Ok(EtfTerm::Nil);
        }
        if word.0 == EMPTY_TUPLE_RAW {
            return Ok(EtfTerm::Tuple(Vec::new()));
        }
        if let Some(v) = word.as_small() {
            if let Ok(u) = u8::try_from(v) {
                return Ok(EtfTerm::SmallInteger(u));
            }
            if let Ok(i) = i32::try_from(v) {
                return Ok(EtfTerm::Integer(i));
            }
        }
        if word.as_atom().is_some() {
            return Ok(EtfTerm::Atom(resolve_erly_atom(&self.atoms, word)?));
        }
        if word.as_pid().is_some() {
            return Ok(EtfTerm::Pid(self.raw_pid_to_erly(word)?));
        }
        if word.as_port().is_some() {
            return Ok(EtfTerm::Port(self.raw_port_to_erly(word)?));
        }

        let encoded = owner
            .with_turn_read(word, |read, bw| {
                encode_etf_v131(
                    read,
                    bw.raw(),
                    &self.atoms,
                    &self.nodes,
                    &self.vm_identity,
                    EtfEncodeOpts::default(),
                )
            })
            .ok_or_else(|| CoreSubstrateError::TermConversion("unreadable owner word".to_owned()))?
            .map_err(|e| CoreSubstrateError::TermConversion(format!("{e:?}")))?;
        erly_etf::decode_with_prefix(&encoded)
            .map_err(|e| CoreSubstrateError::TermConversion(e.to_string()))
    }

    /// Converts a [`DetachedTerm`] directly into a canonical [`EtfTerm`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreSubstrateError::TermConversion`] if conversion fails.
    pub fn detached_to_etf(&self, det: &DetachedTerm) -> Result<EtfTerm, CoreSubstrateError> {
        if let DetachedTerm::Immediate(w) = det {
            let dummy = RegionOwner::with_capacity(0, 0);
            return self.owner_word_to_etf(&dummy, *w);
        }
        let mut temp = RegionOwner::with_capacity(16, 4);
        let root = det.materialize_into(&mut temp);
        self.owner_word_to_etf(&temp, root)
    }
}

#[derive(Default)]
struct CoreMailboxBuffer {
    messages: VecDeque<EtfTerm>,
    killed_reason: Option<EtfTerm>,
}

/// Mailbox handle returned by [`DirectNodeSubstrate::spawn_local`] and
/// [`QueuedNodeSubstrate::spawn_local`].
#[derive(Clone)]
pub struct CoreMailbox {
    raw_pid: RawWord,
    erly_pid: Pid,
    buf: Arc<Mutex<CoreMailboxBuffer>>,
}

impl std::fmt::Debug for CoreMailbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreMailbox")
            .field("pid", &self.erly_pid)
            .finish()
    }
}

impl CoreMailbox {
    fn new(raw_pid: RawWord, erly_pid: Pid, buf: Arc<Mutex<CoreMailboxBuffer>>) -> Self {
        Self {
            raw_pid,
            erly_pid,
            buf,
        }
    }

    /// Returns the raw immediate `RawWord` PID of this mailbox's owner.
    #[must_use]
    pub const fn raw_pid(&self) -> RawWord {
        self.raw_pid
    }

    /// Returns the canonical [`Pid`] of this mailbox's owner.
    #[must_use]
    pub fn pid(&self) -> &Pid {
        &self.erly_pid
    }

    /// Pops the next unread message from the mailbox, if any.
    ///
    /// # Panics
    ///
    /// Panics if the internal mailbox mutex was poisoned by a prior panic.
    #[must_use]
    pub fn try_recv(&self) -> Option<EtfTerm> {
        self.buf
            .lock()
            .expect("CoreMailbox mutex poisoned")
            .messages
            .pop_front()
    }

    /// Pops the next unread message and classifies it into a [`SubstrateEvent`].
    ///
    /// # Panics
    ///
    /// Panics if the internal mailbox mutex was poisoned by a prior panic.
    #[must_use]
    pub fn try_recv_event(&self) -> Option<SubstrateEvent> {
        let term = self.try_recv()?;
        Some(classify_term_to_substrate_event(term))
    }

    /// Drains all unread messages currently buffered for this mailbox.
    ///
    /// # Panics
    ///
    /// Panics if the internal mailbox mutex was poisoned by a prior panic.
    #[must_use]
    pub fn drain_messages(&self) -> Vec<EtfTerm> {
        let mut guard = self.buf.lock().expect("CoreMailbox mutex poisoned");
        guard.messages.drain(..).collect()
    }

    /// Consumes and returns the abnormal/kill terminal exit reason if this process was killed.
    ///
    /// # Panics
    ///
    /// Panics if the internal mailbox mutex was poisoned by a prior panic.
    #[must_use]
    pub fn take_killed_reason(&self) -> Option<EtfTerm> {
        self.buf
            .lock()
            .expect("CoreMailbox mutex poisoned")
            .killed_reason
            .take()
    }
}

struct ActiveSubstrateTimer {
    owner: RawWord,
    dest: RawWord,
    ref_word1: u64,
    id2: u32,
    msg: DetachedTerm,
    wrapped: bool,
    token: TimerToken,
}

enum QueuedKernelOp {
    InstallSpawned {
        raw_pid: RawWord,
        slot_idx: u32,
        options: SpawnOptions,
        buf: Arc<Mutex<CoreMailboxBuffer>>,
    },
    TerminateLocal {
        raw_pid: RawWord,
    },
    Link {
        from: RawWord,
        to: RawWord,
    },
    Unlink {
        from: RawWord,
        to: RawWord,
    },
    MonitorPid {
        from: RawWord,
        target: Pid,
        mon_ref: u64,
    },
    MonitorName {
        from: RawWord,
        name: Atom,
        mon_ref: u64,
    },
    Demonitor {
        from: RawWord,
        mon_ref: u64,
    },
    Exit {
        from: RawWord,
        to: RawWord,
        reason: DetachedTerm,
        direct_kill: bool,
    },
    Outbound(CoreOutboundEffect),
}

struct CoreKernelIngress {
    closed: AtomicBool,
    has_ops: AtomicBool,
    ops: Mutex<Vec<QueuedKernelOp>>,
}

impl CoreKernelIngress {
    fn new() -> Self {
        Self {
            closed: AtomicBool::new(false),
            has_ops: AtomicBool::new(false),
            ops: Mutex::new(Vec::new()),
        }
    }

    fn push(&self, dir: &PidSlotDirectory, op: QueuedKernelOp) -> Result<(), CoreSubstrateError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(CoreSubstrateError::KernelClosed);
        }
        {
            let mut guard = self.ops.lock().expect("CoreKernelIngress mutex poisoned");
            if self.closed.load(Ordering::Acquire) {
                return Err(CoreSubstrateError::KernelClosed);
            }
            guard.push(op);
            self.has_ops.store(true, Ordering::Release);
        }
        if let Some(shard) = dir.shards.first() {
            shard.doorbell.notify();
        }
        Ok(())
    }

    fn drain_into(&self, out: &mut Vec<QueuedKernelOp>) {
        if !self.has_ops.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self.ops.lock().expect("CoreKernelIngress mutex poisoned");
        self.has_ops.store(false, Ordering::Release);
        core::mem::swap(&mut *guard, out);
    }
}

/// Next-generation single-owner process, signal, and timer kernel built on
/// `dreamvm-core-actor` (`Actor`, `PidSlotDirectory`, and `LocalTimerWheel`).
pub struct ActorKernel {
    dir: Arc<PidSlotDirectory>,
    bridge: CoreIdentityBridge,
    slots: Vec<Option<Actor>>,
    mailbox_buffers: Vec<Option<Arc<Mutex<CoreMailboxBuffer>>>>,
    active_monitors: HashMap<u64, RawWord>,
    timer_wheel: LocalTimerWheel,
    substrate_timers: Vec<Option<ActiveSubstrateTimer>>,
    free_timer_slots: Vec<u32>,
    ingress: Arc<CoreKernelIngress>,
    drained_ops: Vec<QueuedKernelOp>,
    drained_signals: Vec<SignalEnvelope, OriginAlloc<Processes>>,
    expired_timers: Vec<RawWord>,
    outbound_effects: Vec<CoreOutboundEffect>,
}

impl Drop for ActorKernel {
    fn drop(&mut self) {
        self.ingress.closed.store(true, Ordering::Release);
    }
}

impl ActorKernel {
    /// Creates a new [`ActorKernel`] rooted at `(node_name, creation)`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreSubstrateError`] if `node_name` is not a valid OTP atom.
    pub fn new(node_name: &str, creation: u32) -> Result<Self, CoreSubstrateError> {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let nodes = Arc::new(NodeIdentityTable::new());
        Self::with_tables(atoms, nodes, node_name, creation, 0)
    }

    /// Creates a new [`ActorKernel`] over caller-supplied [`AtomTable`] and
    /// [`NodeIdentityTable`] instances at initial monotonic timestamp `now_ms`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreSubstrateError`] if `node_name` exceeds 255 characters.
    pub fn with_tables(
        atoms: Arc<AtomTable>,
        nodes: Arc<NodeIdentityTable>,
        node_name: &str,
        creation: u32,
        now_ms: u64,
    ) -> Result<Self, CoreSubstrateError> {
        let bridge = CoreIdentityBridge::new(atoms, nodes, node_name, creation)?;
        let atom_kill = bridge.atoms().intern("kill");
        let atom_killed = bridge.atoms().intern("killed");
        let atom_noproc = bridge.atoms().intern("noproc");
        let dir = PidSlotDirectory::new(1, atom_kill, atom_killed, atom_noproc);
        dir.set_local_node_atom(bridge.local_node_atom_id());
        Ok(Self {
            dir,
            bridge,
            slots: Vec::with_capacity(64),
            mailbox_buffers: Vec::with_capacity(64),
            active_monitors: HashMap::new(),
            timer_wheel: LocalTimerWheel::new(now_ms),
            substrate_timers: Vec::new(),
            free_timer_slots: Vec::new(),
            ingress: Arc::new(CoreKernelIngress::new()),
            drained_ops: Vec::new(),
            drained_signals: Vec::new_in(OriginAlloc::new()),
            expired_timers: Vec::new(),
            outbound_effects: Vec::new(),
        })
    }

    /// Wraps this kernel in a single-threaded [`ActorKernelHandle`] from which both
    /// [`DirectNodeSubstrate`] and [`QueuedNodeSubstrate`] handles can be minted.
    #[must_use]
    pub fn into_handle(self) -> ActorKernelHandle {
        ActorKernelHandle {
            inner: Rc::new(RefCell::new(self)),
        }
    }

    /// Returns the shared [`PidSlotDirectory`].
    #[must_use]
    pub fn directory(&self) -> &Arc<PidSlotDirectory> {
        &self.dir
    }

    /// Returns the shared [`CoreIdentityBridge`].
    #[must_use]
    pub fn bridge(&self) -> &CoreIdentityBridge {
        &self.bridge
    }

    /// Builds an off-scheduler [`QueuedNodeSubstrate`] connected to this kernel.
    #[must_use]
    pub fn queued_substrate(&self) -> QueuedNodeSubstrate {
        QueuedNodeSubstrate {
            dir: Arc::clone(&self.dir),
            bridge: self.bridge.clone(),
            ingress: Arc::clone(&self.ingress),
            self_pid: None,
            bootstrap_pid: None,
            controlled_exits: Arc::new(Mutex::new(HashMap::new())),
            pending_spawn_peers: HashMap::new(),
        }
    }

    /// Drains all outbound remote sends, spawn replies, and apply requests recorded so far.
    pub fn drain_outbound_effects(&mut self) -> Vec<CoreOutboundEffect> {
        core::mem::take(&mut self.outbound_effects)
    }

    /// Advances the `LocalTimerWheel` to `target_ms`, delivering any due timer messages
    /// (`{timeout, Ref, Msg}` when `wrapped`, or `Msg` when `send_after`) and folding all
    /// resulting signals.
    pub fn advance_timers_to(&mut self, target_ms: u64) {
        self.service();
        self.expired_timers.clear();
        self.timer_wheel
            .advance_to(target_ms, &mut self.expired_timers);
        let expired = core::mem::take(&mut self.expired_timers);
        for &marker in &expired {
            if (marker.0 & SUBSTRATE_TIMER_RAW_MASK) == SUBSTRATE_TIMER_RAW_MARKER {
                let timer_slot_id = (marker.0 & 0xFFFF_FFFF) as usize;
                if let Some(timer) = self
                    .substrate_timers
                    .get_mut(timer_slot_id)
                    .and_then(Option::take)
                {
                    self.free_timer_slots.push(timer_slot_id as u32);
                    self.deliver_fired_substrate_timer(timer);
                }
            } else if let Some((_, _, slot_idx)) = marker.as_pid()
                && let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize)
            {
                actor.hot.active_timer = TimerToken::NONE;
                actor.hot.status = ActorStatus::Runnable;
            }
        }
        let mut reuse = expired;
        reuse.clear();
        self.expired_timers = reuse;
        self.drain_all_local_signals();
    }

    /// Drains queued off-scheduler [`QueuedNodeSubstrate`] operations and folds all pending
    /// per-process `SignalEnvelope`s to quiescence.
    pub fn service(&mut self) {
        loop {
            let mut did_work = false;
            self.drained_ops.clear();
            self.ingress.drain_into(&mut self.drained_ops);
            if !self.drained_ops.is_empty() {
                did_work = true;
                let ops = core::mem::take(&mut self.drained_ops);
                for op in ops {
                    self.apply_queued_op(op);
                }
                self.drained_ops.clear();
            }
            if self.drain_all_local_signals() {
                did_work = true;
            }
            if !did_work {
                break;
            }
        }
    }

    fn ensure_slot_capacity(&mut self, slot_idx: u32) {
        let needed = (slot_idx as usize) + 1;
        if self.slots.len() < needed {
            self.slots.resize_with(needed, || None);
        }
        if self.mailbox_buffers.len() < needed {
            self.mailbox_buffers.resize_with(needed, || None);
        }
    }

    fn install_actor_at(
        &mut self,
        raw_pid: RawWord,
        slot_idx: u32,
        options: SpawnOptions,
        buf: Arc<Mutex<CoreMailboxBuffer>>,
    ) {
        self.ensure_slot_capacity(slot_idx);
        let mut actor = Actor::new_rust_async(raw_pid, Box::new(IdleHostActorBody), 32, 8);
        actor.hot.trap_exit = options.trap_exit;
        self.slots[slot_idx as usize] = Some(actor);
        self.mailbox_buffers[slot_idx as usize] = Some(buf);
    }

    /// Spawns a local host-managed actor synchronously in-place.
    ///
    /// # Errors
    ///
    /// Returns [`CoreSubstrateError`] if identity projection fails.
    pub fn spawn_local(
        &mut self,
        options: SpawnOptions,
    ) -> Result<(RawWord, Pid, CoreMailbox), CoreSubstrateError> {
        let (_, raw_pid, slot_idx) = self.dir.reserve_pid_on(0);
        let erly_pid = self.bridge.raw_pid_to_erly(raw_pid)?;
        let buf = Arc::new(Mutex::new(CoreMailboxBuffer::default()));
        self.install_actor_at(raw_pid, slot_idx, options, Arc::clone(&buf));
        let mb = CoreMailbox::new(raw_pid, erly_pid.clone(), buf);
        Ok((raw_pid, erly_pid, mb))
    }

    /// Spawns a local host-managed actor and atomically registers it under `name`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreSubstrateError::InvalidName`] if `name` is `undefined`, or
    /// [`CoreSubstrateError::NameAlreadyRegistered`] if `name` is already bound.
    pub fn spawn_local_named(
        &mut self,
        name: &Atom,
        options: SpawnOptions,
    ) -> Result<(RawWord, Pid, CoreMailbox), CoreSubstrateError> {
        if name.as_str() == "undefined" {
            return Err(CoreSubstrateError::InvalidName);
        }
        let name_atom = intern_erly_atom(self.bridge.atoms(), name)?
            .as_atom()
            .unwrap_or(0);
        if self.dir.whereis_name(name_atom).is_some() {
            return Err(CoreSubstrateError::NameAlreadyRegistered);
        }
        let (raw_pid, erly_pid, mb) = self.spawn_local(options)?;
        if !self.dir.register_name(name_atom, raw_pid) {
            self.terminate_actor_by_pid(
                raw_pid,
                DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL)),
                true,
            );
            self.drain_all_local_signals();
            return Err(CoreSubstrateError::NameAlreadyRegistered);
        }
        Ok((raw_pid, erly_pid, mb))
    }

    /// Validates and registers `pid` under `name` following OTP `erlang:register/2`.
    ///
    /// # Errors
    ///
    /// Returns a typed [`CoreSubstrateError`] when `name` is `undefined`, `pid` is
    /// remote or dead, `pid` already owns a name, or `name` is already bound.
    pub fn register_checked(&self, name: &Atom, pid: &Pid) -> Result<(), CoreSubstrateError> {
        if name.as_str() == "undefined" {
            return Err(CoreSubstrateError::InvalidName);
        }
        let Some(raw_pid) = self.bridge.to_local_raw_pid(pid) else {
            return Err(CoreSubstrateError::NotLocalPid);
        };
        if !self.dir.is_alive(raw_pid) {
            return Err(CoreSubstrateError::NoProc);
        }
        if self.dir.registered_name_of(raw_pid).is_some() {
            return Err(CoreSubstrateError::AlreadyRegistered);
        }
        let name_atom = intern_erly_atom(self.bridge.atoms(), name)?
            .as_atom()
            .unwrap_or(0);
        if !self.dir.register_name(name_atom, raw_pid) {
            if !self.dir.is_alive(raw_pid) {
                return Err(CoreSubstrateError::NoProc);
            }
            if self.dir.registered_name_of(raw_pid).is_some() {
                return Err(CoreSubstrateError::AlreadyRegistered);
            }
            return Err(CoreSubstrateError::NameAlreadyRegistered);
        }
        Ok(())
    }

    /// Unregisters `name` following OTP `erlang:unregister/1`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreSubstrateError::UnregisteredName`] if `name` is not registered.
    pub fn unregister_checked(&self, name: &Atom) -> Result<(), CoreSubstrateError> {
        let name_atom = intern_erly_atom(self.bridge.atoms(), name)?
            .as_atom()
            .unwrap_or(0);
        if !self.dir.unregister_name(name_atom) {
            return Err(CoreSubstrateError::UnregisteredName);
        }
        Ok(())
    }

    fn live_slot_idx(&self, pid: RawWord) -> Option<u32> {
        let (sched, generation, slot_idx) = pid.as_pid()?;
        if sched != 0 || !self.dir.is_alive(pid) {
            return None;
        }
        let actor = self.slots.get(slot_idx as usize)?.as_ref()?;
        let (_, actor_gen, _) = actor.hot.pid.as_pid()?;
        (actor_gen == generation).then_some(slot_idx)
    }

    fn slot_actor_mut(&mut self, pid: RawWord) -> Option<(u32, &mut Actor)> {
        let slot_idx = self.live_slot_idx(pid)?;
        let actor = self.slots.get_mut(slot_idx as usize)?.as_mut()?;
        Some((slot_idx, actor))
    }

    fn drain_mailbox_for_slot(&mut self, slot_idx: u32) {
        let Some(Some(buf_arc)) = self.mailbox_buffers.get(slot_idx as usize).cloned() else {
            return;
        };
        let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) else {
            return;
        };
        let mut converted = Vec::new();
        while let Some(word) = actor
            .exec
            .mailbox
            .pop_front(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
        {
            if let Ok(etf) = self.bridge.owner_word_to_etf(&actor.exec.heap, word) {
                converted.push(etf);
            }
        }
        if !converted.is_empty() {
            let mut guard = buf_arc.lock().expect("CoreMailbox mutex poisoned");
            guard.messages.extend(converted);
        }
    }

    fn drain_all_local_signals(&mut self) -> bool {
        let mut any_work = false;
        loop {
            let mut pass_work = false;
            let len = self.slots.len();
            for slot_idx in 0..len {
                let Some(actor_pid) = self
                    .slots
                    .get(slot_idx)
                    .and_then(|s| s.as_ref().map(|a| a.hot.pid))
                else {
                    continue;
                };
                let Some(ps) = self
                    .dir
                    .shards
                    .first()
                    .and_then(|sh| sh.slot_arc(slot_idx as u32))
                else {
                    continue;
                };
                self.drained_signals.clear();
                ps.drain_into(&mut self.drained_signals);
                let killed_flag = ps.is_killed();
                if self.drained_signals.is_empty() && !killed_flag {
                    continue;
                }
                pass_work = true;
                any_work = true;
                let signals =
                    core::mem::replace(&mut self.drained_signals, Vec::new_in(OriginAlloc::new()));
                let mut term_reason: Option<DetachedTerm> = None;
                for sig in signals {
                    if let Some(Some(actor)) = self.slots.get_mut(slot_idx) {
                        match fold_signal_into_actor(actor, sig, &self.dir, &mut self.timer_wheel) {
                            SignalFoldResult::KeepRunning { .. } => {}
                            SignalFoldResult::Terminate { reason } => {
                                term_reason = Some(reason);
                                break;
                            }
                        }
                    }
                }
                self.drained_signals = Vec::new_in(OriginAlloc::new());
                if term_reason.is_none() && killed_flag {
                    term_reason =
                        Some(DetachedTerm::immediate(RawWord::atom(self.dir.atom_killed)));
                }
                if let Some(reason) = term_reason {
                    self.terminate_actor_by_pid(actor_pid, reason, false);
                } else {
                    self.drain_mailbox_for_slot(slot_idx as u32);
                }
            }
            if !pass_work {
                break;
            }
        }
        any_work
    }

    fn terminate_actor_by_pid(
        &mut self,
        raw_pid: RawWord,
        reason: DetachedTerm,
        orderly_terminate_local: bool,
    ) {
        let Some((sched, generation, slot_idx)) = raw_pid.as_pid() else {
            return;
        };
        if sched != 0 || !self.dir.is_alive(raw_pid) {
            return;
        }
        let Some(mut actor) = self.slots.get_mut(slot_idx as usize).and_then(Option::take) else {
            self.dir.release_pid(raw_pid);
            return;
        };
        if actor.hot.pid.as_pid().map(|(_, g, _)| g) != Some(generation) {
            self.slots[slot_idx as usize] = Some(actor);
            return;
        }
        if actor.hot.active_timer.is_some() {
            let _ = self.timer_wheel.cancel(actor.hot.active_timer);
            actor.hot.active_timer = TimerToken::NONE;
        }
        // Drain any mailbox items that arrived prior to termination before recording death.
        if let Some(Some(buf_arc)) = self.mailbox_buffers.get(slot_idx as usize).cloned() {
            let mut guard = buf_arc.lock().expect("CoreMailbox mutex poisoned");
            while let Some(word) = actor
                .exec
                .mailbox
                .pop_front(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
            {
                if let Ok(etf) = self.bridge.owner_word_to_etf(&actor.exec.heap, word) {
                    guard.messages.push_back(etf);
                }
            }
            if !orderly_terminate_local && let Ok(reason_etf) = self.bridge.detached_to_etf(&reason)
            {
                guard.killed_reason = Some(reason_etf);
            }
        }
        self.mailbox_buffers[slot_idx as usize] = None;
        crate::kernel::release_suspend_on_exit(&mut actor, &self.dir);

        let links = core::mem::replace(&mut actor.exec.links, Vec::new_in(OriginAlloc::new()));
        let monitors =
            core::mem::replace(&mut actor.exec.monitors, Vec::new_in(OriginAlloc::new()));
        for mon in &monitors {
            self.active_monitors.remove(&mon.monitor_ref);
        }

        for linked_pid in links {
            let _ = self.dir.send_signal(
                linked_pid,
                SignalEnvelope::Exit {
                    from: raw_pid,
                    reason: reason.clone(),
                    linked: true,
                    direct_kill: false,
                },
            );
        }
        for mon in monitors {
            let _ = self.dir.send_signal(
                mon.observer_pid,
                SignalEnvelope::Down {
                    monitor_ref: mon.monitor_ref,
                    dead_pid: raw_pid,
                    named_target_atom: mon.named_target_atom,
                    reason: reason.clone(),
                },
            );
        }

        drop(actor);
        self.dir.release_pid(raw_pid);
    }

    fn deliver_message_direct(&mut self, from: RawWord, target: RawWord, payload: DetachedTerm) {
        if let Some(slot_idx) = self.live_slot_idx(target) {
            if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                let msg_word = payload.materialize_into(&mut actor.exec.heap);
                actor.hot.young_top = actor.exec.heap.young_used() as u32;
                actor.hot.young_limit = actor.exec.heap.young_capacity() as u32;
                actor.exec.mailbox.push_back(msg_word);
                let _ = actor.wake_on_message(&mut self.timer_wheel);
            }
            self.drain_mailbox_for_slot(slot_idx);
        } else {
            let _ = self
                .dir
                .send_signal(target, SignalEnvelope::Message { from, payload });
        }
    }

    fn deliver_immediate_noproc_down_pid(
        &mut self,
        observer: RawWord,
        mon_ref: u64,
        dead_pid: &Pid,
    ) {
        let noproc = RawWord::atom(self.dir.atom_noproc);
        let local_raw = self.bridge.to_local_raw_pid(dead_pid);
        let nodes = Arc::clone(self.bridge.nodes());
        if let Some(slot_idx) = self.live_slot_idx(observer) {
            if let Some(Some(obs)) = self.slots.get_mut(slot_idx as usize) {
                let dead_obj = if let Some(raw) = local_raw {
                    raw
                } else {
                    let [w0, w1] = erly_pid_to_external_words(&nodes, dead_pid);
                    ensure_proc_vec_space(&mut obs.exec.heap.young, obs.exec.heap.young_top, 2);
                    let idx = obs.exec.heap.young_top;
                    obs.exec.heap.young[idx] = w0;
                    obs.exec.heap.young[idx + 1] = w1;
                    obs.exec.heap.young_top = idx + 2;
                    RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx)
                };
                let priority = obs.take_prio_monitor(mon_ref);
                let _ = enqueue_down_object_tuple_ext(
                    obs,
                    mon_ref,
                    dead_obj,
                    noproc,
                    priority,
                    &mut self.timer_wheel,
                );
            }
            self.drain_mailbox_for_slot(slot_idx);
        }
    }

    fn deliver_immediate_noproc_down_name(
        &mut self,
        observer: RawWord,
        mon_ref: u64,
        name_atom: u32,
    ) {
        let noproc = RawWord::atom(self.dir.atom_noproc);
        let node_atom = self.bridge.local_node_atom_id();
        if let Some(slot_idx) = self.live_slot_idx(observer) {
            if let Some(Some(obs)) = self.slots.get_mut(slot_idx as usize) {
                ensure_proc_vec_space(&mut obs.exec.heap.young, obs.exec.heap.young_top, 3);
                let idx = obs.exec.heap.young_top;
                obs.exec.heap.young[idx] = RawWord::tuple_header(2);
                obs.exec.heap.young[idx + 1] = RawWord::atom(name_atom);
                obs.exec.heap.young[idx + 2] = RawWord::atom(node_atom);
                obs.exec.heap.young_top = idx + 3;
                let name_obj = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
                let priority = obs.take_prio_monitor(mon_ref);
                let _ = enqueue_down_object_tuple_ext(
                    obs,
                    mon_ref,
                    name_obj,
                    noproc,
                    priority,
                    &mut self.timer_wheel,
                );
            }
            self.drain_mailbox_for_slot(slot_idx);
        } else {
            let _ = self.dir.send_signal(
                observer,
                SignalEnvelope::Down {
                    monitor_ref: mon_ref,
                    dead_pid: RawWord::nil(),
                    named_target_atom: name_atom,
                    reason: DetachedTerm::immediate(noproc),
                },
            );
        }
    }

    fn monitor_pid_in_place(&mut self, observer: RawWord, target: &Pid, mon_ref: u64) {
        if let Some(target_raw) = self.bridge.to_local_raw_pid(target) {
            if target_raw == observer {
                return;
            }
            if !self.dir.is_alive(target_raw) {
                self.deliver_immediate_noproc_down_pid(observer, mon_ref, target);
                return;
            }
            if let Some((_, obs_actor)) = self.slot_actor_mut(observer) {
                obs_actor.register_outbound_monitor(mon_ref, target_raw);
            }
            self.active_monitors.insert(mon_ref, target_raw);
            if let Some((_, tgt_actor)) = self.slot_actor_mut(target_raw) {
                tgt_actor
                    .exec
                    .monitors
                    .push(MonitorEntry::pid(mon_ref, observer));
            } else if !self.dir.send_signal(
                target_raw,
                SignalEnvelope::Monitor {
                    observer,
                    monitor_ref: mon_ref,
                    named_target_atom: 0,
                },
            ) {
                self.active_monitors.remove(&mon_ref);
                self.deliver_immediate_noproc_down_pid(observer, mon_ref, target);
            }
            return;
        }
        // Stale incarnation of THIS node has no remote peer -> immediate DOWN(noproc).
        if target.node() == self.bridge.local_node() {
            self.deliver_immediate_noproc_down_pid(observer, mon_ref, target);
        }
    }

    fn monitor_name_in_place(
        &mut self,
        observer: RawWord,
        name: &Atom,
        mon_ref: u64,
    ) -> Result<(), CoreSubstrateError> {
        let name_atom = intern_erly_atom(self.bridge.atoms(), name)?
            .as_atom()
            .unwrap_or(0);
        let Some(target_raw) = self.dir.whereis_name(name_atom) else {
            self.deliver_immediate_noproc_down_name(observer, mon_ref, name_atom);
            return Ok(());
        };
        if target_raw == observer {
            return Ok(());
        }
        if let Some((_, obs_actor)) = self.slot_actor_mut(observer) {
            obs_actor.register_outbound_monitor(mon_ref, target_raw);
        }
        self.active_monitors.insert(mon_ref, target_raw);
        if let Some((_, tgt_actor)) = self.slot_actor_mut(target_raw) {
            tgt_actor
                .exec
                .monitors
                .push(MonitorEntry::named(mon_ref, observer, name_atom));
        } else if !self.dir.send_signal(
            target_raw,
            SignalEnvelope::Monitor {
                observer,
                monitor_ref: mon_ref,
                named_target_atom: name_atom,
            },
        ) {
            self.active_monitors.remove(&mon_ref);
            self.deliver_immediate_noproc_down_name(observer, mon_ref, name_atom);
        }
        Ok(())
    }

    fn demonitor_in_place(&mut self, observer: RawWord, mon_ref: u64) {
        let target_from_obs = self
            .slot_actor_mut(observer)
            .and_then(|(_, obs)| obs.remove_outbound_monitor(mon_ref))
            .map(|m| m.target);
        let target_raw = self.active_monitors.remove(&mon_ref).or(target_from_obs);
        if let Some(target) = target_raw {
            if let Some((_, tgt_actor)) = self.slot_actor_mut(target) {
                tgt_actor
                    .exec
                    .monitors
                    .retain(|m| !(m.monitor_ref == mon_ref && m.observer_pid == observer));
            } else {
                let _ = self.dir.send_signal(
                    target,
                    SignalEnvelope::Demonitor {
                        observer,
                        monitor_ref: mon_ref,
                    },
                );
            }
        }
    }

    fn link_in_place(&mut self, from: RawWord, to: RawWord) -> Result<(), CoreSubstrateError> {
        if !self.dir.is_alive(to) {
            return Err(CoreSubstrateError::NoProc);
        }
        if from == to {
            return Ok(());
        }
        if let Some((_, a)) = self.slot_actor_mut(from)
            && !a.exec.links.contains(&to)
        {
            a.exec.links.push(to);
        }
        if let Some((_, b)) = self.slot_actor_mut(to) {
            if !b.exec.links.contains(&from) {
                b.exec.links.push(from);
            }
        } else {
            let _ = self.dir.send_signal(to, SignalEnvelope::Link { from });
        }
        Ok(())
    }

    fn unlink_in_place(&mut self, from: RawWord, to: RawWord) {
        if from == to {
            return;
        }
        if let Some((_, a)) = self.slot_actor_mut(from) {
            a.exec.links.retain(|&p| p != to);
        }
        if let Some((_, b)) = self.slot_actor_mut(to) {
            b.exec.links.retain(|&p| p != from);
        } else {
            let _ = self
                .dir
                .send_signal(to, SignalEnvelope::Unlink { from, unlink_id: 0 });
        }
    }

    fn exit_in_place(
        &mut self,
        from: RawWord,
        to: RawWord,
        reason: DetachedTerm,
        direct_kill: bool,
    ) {
        // On `NodeSubstrate`, `exit` is `erlang:exit_signal/2` (self-termination uses
        // `terminate_local`), so `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` is never set.
        let effective_from = if from == to {
            EXTERNAL_EXIT_SIGNAL_SENDER
        } else {
            from
        };
        if let Some(slot_idx) = self.live_slot_idx(to) {
            let outcome = if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                Some(fold_signal_into_actor(
                    actor,
                    SignalEnvelope::Exit {
                        from: effective_from,
                        reason,
                        linked: false,
                        direct_kill,
                    },
                    &self.dir,
                    &mut self.timer_wheel,
                ))
            } else {
                None
            };
            match outcome {
                Some(SignalFoldResult::KeepRunning { .. }) => {
                    self.drain_mailbox_for_slot(slot_idx);
                }
                Some(SignalFoldResult::Terminate { reason: term_r }) => {
                    self.terminate_actor_by_pid(to, term_r, false);
                    self.drain_all_local_signals();
                }
                None => {}
            }
        } else {
            let _ = self.dir.send_signal(
                to,
                SignalEnvelope::Exit {
                    from: effective_from,
                    reason,
                    linked: false,
                    direct_kill,
                },
            );
            self.drain_all_local_signals();
        }
    }

    /// Arms a timer directly on `LocalTimerWheel` (`O(1)` schedule).
    ///
    /// # Errors
    ///
    /// Returns [`TimerError::Substrate`] if `owner` or `dest` is not a local PID or if
    /// `msg` fails ETF conversion.
    pub fn start_timer_direct(
        &mut self,
        owner: &Pid,
        dest: &Pid,
        after_ms: u64,
        msg: &EtfTerm,
        wrapped: bool,
    ) -> Result<Ref, TimerError<CoreSubstrateError>> {
        let Some(owner_raw) = self.bridge.to_local_raw_pid(owner) else {
            return Err(TimerError::Substrate(CoreSubstrateError::InvalidTimerOwner));
        };
        let Some(dest_raw) = self.bridge.to_local_raw_pid(dest) else {
            return Err(TimerError::Substrate(
                CoreSubstrateError::InvalidTimerDestination,
            ));
        };
        let msg_det = self
            .bridge
            .etf_to_detached(msg)
            .map_err(TimerError::Substrate)?;
        let timer_slot_id = if let Some(free_id) = self.free_timer_slots.pop() {
            free_id
        } else {
            let next_id = self.substrate_timers.len() as u32;
            self.substrate_timers.push(None);
            next_id
        };
        let marker_raw = SUBSTRATE_TIMER_RAW_MARKER | u64::from(timer_slot_id);
        let token = self.timer_wheel.schedule(after_ms, marker_raw);
        let id2 = SUBSTRATE_TIMER_ID2_TAG | (timer_slot_id & 0x7FFF_FFFF);
        self.substrate_timers[timer_slot_id as usize] = Some(ActiveSubstrateTimer {
            owner: owner_raw,
            dest: dest_raw,
            ref_word1: token.0,
            id2,
            msg: msg_det,
            wrapped,
            token,
        });
        Ok(self.bridge.ref_from_u64_and_id2(token.0, id2))
    }

    /// Cancels a timer directly on `LocalTimerWheel` (`O(1)` `27`-instruction cancel).
    ///
    /// # Errors
    ///
    /// Returns [`TimerError::Substrate`] if `owner` is not a local PID.
    pub fn cancel_timer_direct(
        &mut self,
        owner: &Pid,
        r: &Ref,
    ) -> Result<Option<u64>, TimerError<CoreSubstrateError>> {
        let Some(owner_raw) = self.bridge.to_local_raw_pid(owner) else {
            return Err(TimerError::Substrate(CoreSubstrateError::InvalidTimerOwner));
        };
        let Some((word1, id2)) = self.bridge.unpack_local_ref(r) else {
            return Ok(None);
        };
        if (id2 & SUBSTRATE_TIMER_ID2_TAG) == 0 {
            return Ok(None);
        }
        let timer_slot_id = (id2 & !SUBSTRATE_TIMER_ID2_TAG) as usize;
        let matches = self
            .substrate_timers
            .get(timer_slot_id)
            .and_then(Option::as_ref)
            .is_some_and(|t| t.token.0 == word1 && t.owner == owner_raw);
        if !matches {
            return Ok(None);
        }
        self.substrate_timers[timer_slot_id] = None;
        self.free_timer_slots.push(timer_slot_id as u32);
        Ok(self.timer_wheel.cancel(TimerToken(word1)))
    }

    fn deliver_fired_substrate_timer(&mut self, timer: ActiveSubstrateTimer) {
        if !self.dir.is_alive(timer.dest) {
            return;
        }
        if !timer.wrapped {
            self.deliver_message_direct(timer.owner, timer.dest, timer.msg);
            return;
        }
        if let Some(slot_idx) = self.live_slot_idx(timer.dest) {
            if let Some(Some(actor)) = self.slots.get_mut(slot_idx as usize) {
                let msg_w = timer.msg.materialize_into(&mut actor.exec.heap);
                ensure_proc_vec_space(&mut actor.exec.heap.young, actor.exec.heap.young_top, 6);
                let ref_idx = actor.exec.heap.young_top;
                actor.exec.heap.young[ref_idx] = RawWord(
                    dreamvm_core_word::HeaderWord::new(
                        dreamvm_core_word::HeaderSubtag::LocalRef,
                        3,
                        u64::from(timer.id2),
                    )
                    .0,
                );
                actor.exec.heap.young[ref_idx + 1] = RawWord(timer.ref_word1);
                actor.exec.heap.young_top = ref_idx + 2;
                let ref_w = RawWord::direct(TAG_BOXED, SPACE_YOUNG, ref_idx);

                let tup_idx = actor.exec.heap.young_top;
                actor.exec.heap.young[tup_idx] = RawWord::tuple_header(3);
                actor.exec.heap.young[tup_idx + 1] = RawWord::atom(ATOM_TIMEOUT);
                actor.exec.heap.young[tup_idx + 2] = ref_w;
                actor.exec.heap.young[tup_idx + 3] = msg_w;
                actor.exec.heap.young_top = tup_idx + 4;
                actor.hot.young_top = actor.exec.heap.young_top as u32;
                actor.hot.young_limit = actor.exec.heap.young_capacity() as u32;
                let tup_w = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, tup_idx);
                actor.exec.mailbox.push_back(tup_w);
                let _ = actor.wake_on_message(&mut self.timer_wheel);
            }
            self.drain_mailbox_for_slot(slot_idx);
        } else {
            let mut scratch = RegionOwner::with_capacity(16, 4);
            let msg_w = timer.msg.materialize_into(&mut scratch);
            let ref_w = alloc_local_ref_on_owner(&mut scratch, timer.ref_word1);
            ensure_proc_vec_space(&mut scratch.young, scratch.young_top, 4);
            let idx = scratch.young_top;
            scratch.young[idx] = RawWord::tuple_header(3);
            scratch.young[idx + 1] = RawWord::atom(ATOM_TIMEOUT);
            scratch.young[idx + 2] = ref_w;
            scratch.young[idx + 3] = msg_w;
            scratch.young_top = idx + 4;
            let tup_w = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
            let det = DetachedTerm::from_owner(&mut scratch, tup_w);
            let _ = self.dir.send_signal(
                timer.dest,
                SignalEnvelope::Message {
                    from: timer.owner,
                    payload: det,
                },
            );
        }
    }

    fn apply_queued_op(&mut self, op: QueuedKernelOp) {
        match op {
            QueuedKernelOp::InstallSpawned {
                raw_pid,
                slot_idx,
                options,
                buf,
            } => {
                if self.dir.is_alive(raw_pid) {
                    self.install_actor_at(raw_pid, slot_idx, options, buf);
                }
            }
            QueuedKernelOp::TerminateLocal { raw_pid } => {
                self.terminate_actor_by_pid(
                    raw_pid,
                    DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL)),
                    true,
                );
            }
            QueuedKernelOp::Link { from, to } => {
                let _ = self.link_in_place(from, to);
            }
            QueuedKernelOp::Unlink { from, to } => {
                self.unlink_in_place(from, to);
            }
            QueuedKernelOp::MonitorPid {
                from,
                target,
                mon_ref,
            } => {
                self.monitor_pid_in_place(from, &target, mon_ref);
            }
            QueuedKernelOp::MonitorName {
                from,
                name,
                mon_ref,
            } => {
                let _ = self.monitor_name_in_place(from, &name, mon_ref);
            }
            QueuedKernelOp::Demonitor { from, mon_ref } => {
                self.demonitor_in_place(from, mon_ref);
            }
            QueuedKernelOp::Exit {
                from,
                to,
                reason,
                direct_kill,
            } => {
                self.exit_in_place(from, to, reason, direct_kill);
            }
            QueuedKernelOp::Outbound(ev) => {
                self.outbound_effects.push(ev);
            }
        }
    }
}

/// Cloneable single-threaded handle onto an [`ActorKernel`].
#[derive(Clone)]
pub struct ActorKernelHandle {
    inner: Rc<RefCell<ActorKernel>>,
}

impl ActorKernelHandle {
    /// Creates an [`ActorKernelHandle`] rooted at `(node_name, creation)`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreSubstrateError`] if `node_name` is invalid.
    pub fn new(node_name: &str, creation: u32) -> Result<Self, CoreSubstrateError> {
        Ok(ActorKernel::new(node_name, creation)?.into_handle())
    }

    /// Runs `f` with mutable access to the underlying [`ActorKernel`].
    pub fn with_kernel_mut<R>(&self, f: impl FnOnce(&mut ActorKernel) -> R) -> R {
        let mut guard = self.inner.borrow_mut();
        f(&mut guard)
    }

    /// Runs `f` with shared access to the underlying [`ActorKernel`].
    pub fn with_kernel<R>(&self, f: impl FnOnce(&ActorKernel) -> R) -> R {
        let guard = self.inner.borrow();
        f(&guard)
    }

    /// Mints a synchronous, zero-channel [`DirectNodeSubstrate`] bound to this kernel.
    #[must_use]
    pub fn direct_substrate(&self) -> DirectNodeSubstrate {
        DirectNodeSubstrate {
            kernel: self.clone(),
            self_pid: None,
            bootstrap_pid: None,
            controlled_exits: HashMap::new(),
            pending_spawn_peers: HashMap::new(),
        }
    }

    /// Mints an off-scheduler [`QueuedNodeSubstrate`] bound to this kernel.
    #[must_use]
    pub fn queued_substrate(&self) -> QueuedNodeSubstrate {
        self.inner.borrow().queued_substrate()
    }

    /// Services queued off-scheduler ingress and pending signals to quiescence.
    pub fn service(&self) {
        self.inner.borrow_mut().service();
    }

    /// Advances the kernel's `LocalTimerWheel` to `target_ms` and delivers due timers.
    pub fn advance_timers_to(&self, target_ms: u64) {
        self.inner.borrow_mut().advance_timers_to(target_ms);
    }
}

/// Zero-MPSC, zero-`SubstrateQuery` synchronous [`NodeSubstrate`] executing in-memory
/// mutations directly on [`ActorKernel`], [`PidSlotDirectory`], and [`LocalTimerWheel`].
pub struct DirectNodeSubstrate {
    kernel: ActorKernelHandle,
    self_pid: Option<RawWord>,
    bootstrap_pid: Option<(Pid, CoreMailbox)>,
    controlled_exits: HashMap<u64, Arc<dyn HostExitControl>>,
    pending_spawn_peers: HashMap<Ref, NodeName>,
}

impl DirectNodeSubstrate {
    /// Creates a new standalone [`DirectNodeSubstrate`] and its owning [`ActorKernel`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreSubstrateError`] if `node_name` is invalid.
    pub fn new_standalone(node_name: &str, creation: u32) -> Result<Self, CoreSubstrateError> {
        Ok(ActorKernelHandle::new(node_name, creation)?.direct_substrate())
    }

    /// Returns a clone of the underlying [`ActorKernelHandle`].
    #[must_use]
    pub fn kernel_handle(&self) -> ActorKernelHandle {
        self.kernel.clone()
    }

    /// Pre-binds the substrate's self-PID and optional bootstrap mailbox for an
    /// already-admitted host process.
    #[must_use]
    pub fn with_self_pid(mut self, pid: RawWord, bootstrap: Option<(Pid, CoreMailbox)>) -> Self {
        self.self_pid = Some(pid);
        self.bootstrap_pid = bootstrap;
        self
    }

    /// Registers a composite exit controller for `pid`.
    pub fn register_controlled_exit(&mut self, pid: &Pid, control: Arc<dyn HostExitControl>) {
        if let Some(raw) = self.kernel.with_kernel(|k| k.bridge.to_local_raw_pid(pid)) {
            self.controlled_exits.insert(raw.0, control);
        }
    }

    /// Removes a composite exit controller for `pid`.
    pub fn unregister_controlled_exit(&mut self, pid: &Pid) {
        if let Some(raw) = self.kernel.with_kernel(|k| k.bridge.to_local_raw_pid(pid)) {
            self.controlled_exits.remove(&raw.0);
        }
    }

    /// Records the distribution peer that carried an inbound `erpc` spawn request.
    pub fn remember_spawn_request_peer(&mut self, request_ref: Ref, peer_node: NodeName) {
        self.pending_spawn_peers.insert(request_ref, peer_node);
    }

    /// Drops an unconsumed carrying-peer entry.
    pub fn forget_spawn_request_peer(&mut self, request_ref: &Ref) {
        self.pending_spawn_peers.remove(request_ref);
    }

    fn send_from_raw(&self) -> RawWord {
        self.self_pid.unwrap_or(EXTERNAL_EXIT_SIGNAL_SENDER)
    }

    fn record_first_self_pid(&mut self, raw_pid: RawWord) {
        if self.self_pid.is_none() {
            self.self_pid = Some(raw_pid);
        }
    }

    fn send_from_erly(&self, k: &ActorKernel) -> Pid {
        self.self_pid
            .and_then(|raw| k.bridge.raw_pid_to_erly(raw).ok())
            .unwrap_or_else(|| {
                Pid::new(
                    k.bridge.local_node().clone(),
                    0,
                    0,
                    k.bridge.local_creation(),
                )
            })
    }
}

impl NodeSubstrate for DirectNodeSubstrate {
    type Mailbox = CoreMailbox;
    type Error = CoreSubstrateError;

    fn local_pid(&mut self) -> Pid {
        self.kernel
            .with_kernel(|k| k.bridge.mint_unspawned_local_pid())
    }

    fn local_ref(&mut self) -> Ref {
        self.kernel.with_kernel(|k| k.bridge.mint_local_ref().1)
    }

    fn spawn_local(&mut self, options: SpawnOptions) -> Result<(Pid, Self::Mailbox), Self::Error> {
        if let Some((pid, mb)) = self.bootstrap_pid.take() {
            return Ok((pid, mb));
        }
        let (raw_pid, erly_pid, mb) = self.kernel.with_kernel_mut(|k| k.spawn_local(options))?;
        self.record_first_self_pid(raw_pid);
        Ok((erly_pid, mb))
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        options: SpawnOptions,
    ) -> Result<(Pid, Self::Mailbox), Self::Error> {
        if let Some((pid, mb)) = self.bootstrap_pid.take() {
            self.kernel
                .with_kernel(|k| k.register_checked(&name, &pid))?;
            return Ok((pid, mb));
        }
        let (raw_pid, erly_pid, mb) = self
            .kernel
            .with_kernel_mut(|k| k.spawn_local_named(&name, options))?;
        self.record_first_self_pid(raw_pid);
        Ok((erly_pid, mb))
    }

    fn terminate_local(&mut self, pid: &Pid) {
        self.kernel.with_kernel_mut(|k| {
            if let Some(raw_pid) = k.bridge.to_local_raw_pid(pid) {
                k.terminate_actor_by_pid(
                    raw_pid,
                    DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL)),
                    true,
                );
                k.drain_all_local_signals();
            }
        });
    }

    fn send(&mut self, target: SendTarget, message: EtfTerm) -> Result<(), Self::Error> {
        let from_raw = self.send_from_raw();
        self.kernel.with_kernel_mut(|k| match target {
            SendTarget::LocalPid(pid) => {
                if let Some(target_raw) = k.bridge.to_local_raw_pid(&pid)
                    && k.dir.is_alive(target_raw)
                {
                    let payload = k.bridge.etf_to_detached(&message)?;
                    k.deliver_message_direct(from_raw, target_raw, payload);
                    k.drain_all_local_signals();
                }
                Ok(())
            }
            SendTarget::LocalName(name) => {
                let name_atom = intern_erly_atom(k.bridge.atoms(), &name)?
                    .as_atom()
                    .unwrap_or(0);
                let Some(target_raw) = k.dir.whereis_name(name_atom) else {
                    return Err(CoreSubstrateError::UnregisteredName);
                };
                let payload = k.bridge.etf_to_detached(&message)?;
                k.deliver_message_direct(from_raw, target_raw, payload);
                k.drain_all_local_signals();
                Ok(())
            }
            SendTarget::RemotePid(to) => {
                let from = self.send_from_erly(k);
                k.outbound_effects
                    .push(CoreOutboundEffect::RemotePidSend { from, to, message });
                Ok(())
            }
            SendTarget::RemoteName { node, name } => {
                let from = self.send_from_erly(k);
                k.outbound_effects.push(CoreOutboundEffect::RemoteNameSend {
                    from,
                    node,
                    name,
                    message,
                });
                Ok(())
            }
            SendTarget::AliasRef {
                peer_node: _,
                alias_ref,
            } => {
                if let Some((word1, _)) = k.bridge.unpack_local_ref(&alias_ref) {
                    if (word1 & ALIAS_REF_FLAG) != 0 {
                        let payload = k.bridge.etf_to_detached(&message)?;
                        let _ = k.dir.send_alias_reply(from_raw, word1, payload);
                        k.drain_all_local_signals();
                    }
                } else {
                    let from = self.send_from_erly(k);
                    k.outbound_effects
                        .push(CoreOutboundEffect::RemoteAliasSend {
                            from,
                            alias_ref,
                            message,
                        });
                }
                Ok(())
            }
        })
    }

    fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, Self::Error> {
        self.kernel.with_kernel_mut(|k| {
            let (mon_ref, erly_ref) = k.bridge.mint_local_ref();
            let Some(from_raw) = k.bridge.to_local_raw_pid(&from) else {
                return Ok(erly_ref);
            };
            match target {
                MonitorTarget::Pid(pid) => {
                    k.monitor_pid_in_place(from_raw, &pid, mon_ref);
                }
                MonitorTarget::Name(name) => {
                    k.monitor_name_in_place(from_raw, &name, mon_ref)?;
                }
            }
            k.drain_all_local_signals();
            Ok(erly_ref)
        })
    }

    fn demonitor(&mut self, from: Pid, ref_: Ref) -> Result<(), Self::Error> {
        self.kernel.with_kernel_mut(|k| {
            if let (Some(from_raw), Some((mon_ref, _))) = (
                k.bridge.to_local_raw_pid(&from),
                k.bridge.unpack_local_ref(&ref_),
            ) {
                k.demonitor_in_place(from_raw, mon_ref);
                k.drain_all_local_signals();
            }
            Ok(())
        })
    }

    fn link(&mut self, from: Pid, to: LinkTarget) -> Result<(), Self::Error> {
        self.kernel.with_kernel_mut(|k| {
            let from_raw = k
                .bridge
                .to_local_raw_pid(&from)
                .ok_or(CoreSubstrateError::NotLocalPid)?;
            match to {
                LinkTarget::LocalPid(target_pid) => {
                    let to_raw = k
                        .bridge
                        .to_local_raw_pid(&target_pid)
                        .ok_or(CoreSubstrateError::NoProc)?;
                    k.link_in_place(from_raw, to_raw)?;
                    k.drain_all_local_signals();
                    Ok(())
                }
                LinkTarget::RemotePid(_) => Ok(()),
            }
        })
    }

    fn unlink(&mut self, from: Pid, to: LinkTarget) -> Result<(), Self::Error> {
        self.kernel.with_kernel_mut(|k| {
            if let (Some(from_raw), LinkTarget::LocalPid(target_pid)) =
                (k.bridge.to_local_raw_pid(&from), to)
                && let Some(to_raw) = k.bridge.to_local_raw_pid(&target_pid)
            {
                k.unlink_in_place(from_raw, to_raw);
                k.drain_all_local_signals();
            }
            Ok(())
        })
    }

    fn exit(&mut self, to: Pid, reason: EtfTerm) -> Result<(), Self::Error> {
        let local_to = self.kernel.with_kernel(|k| k.bridge.to_local_raw_pid(&to));
        if let Some(to_raw) = local_to
            && let Some(ctrl) = self.controlled_exits.get(&to_raw.0).cloned()
            && ctrl.request_exit(reason.clone())
        {
            return Ok(());
        }
        let from_raw = self.send_from_raw();
        let is_kill = matches!(&reason, EtfTerm::Atom(a) if a.as_str() == "kill");
        self.kernel.with_kernel_mut(|k| {
            if let Some(to_raw) = local_to {
                let det = k.bridge.etf_to_detached(&reason)?;
                k.exit_in_place(from_raw, to_raw, det, is_kill);
            }
            Ok(())
        })
    }

    fn register(&mut self, name: Atom, pid: Pid) -> Result<(), Self::Error> {
        self.kernel.with_kernel(|k| k.register_checked(&name, &pid))
    }

    fn unregister(&mut self, name: Atom) -> Result<(), Self::Error> {
        self.kernel.with_kernel(|k| k.unregister_checked(&name))
    }

    fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.kernel.with_kernel(|k| {
            let atom_id = intern_erly_atom(k.bridge.atoms(), name).ok()?.as_atom()?;
            let raw_pid = k.dir.whereis_name(atom_id)?;
            k.bridge.raw_pid_to_erly(raw_pid).ok()
        })
    }

    fn is_process_alive(&self, pid: &Pid) -> bool {
        self.kernel.with_kernel(|k| {
            let Some(raw_pid) = k.bridge.to_local_raw_pid(pid) else {
                return true;
            };
            k.dir.is_alive(raw_pid)
        })
    }

    fn is_local_pid(&self, pid: &Pid) -> bool {
        self.kernel.with_kernel(|k| k.bridge.is_local_pid(pid))
    }

    fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: EtfTerm,
    ) -> Result<(), Self::Error> {
        let (target, tag) =
            gen_call_reply_parts(&self.kernel.with_kernel(|k| k.bridge.clone()), envelope);
        let msg = EtfTerm::Tuple(vec![tag, reply]);
        self.send(target, msg)
    }

    fn reply_spawn_request(
        &mut self,
        request_ref: &Ref,
        requester: &Pid,
        response: SpawnResponse,
    ) -> Result<(), Self::Error> {
        let Some(peer_node) = self.pending_spawn_peers.remove(request_ref) else {
            return Ok(());
        };
        self.kernel.with_kernel_mut(|k| {
            k.outbound_effects.push(CoreOutboundEffect::SpawnReply {
                peer_node: Some(peer_node),
                request_ref: request_ref.clone(),
                requester: requester.clone(),
                response,
            });
        });
        Ok(())
    }

    fn request_apply(
        &mut self,
        device: Pid,
        token: u64,
        module: Atom,
        function: Atom,
        args: Vec<EtfTerm>,
    ) -> Result<(), Self::Error> {
        self.kernel.with_kernel_mut(|k| {
            k.outbound_effects.push(CoreOutboundEffect::ApplyMfa {
                device,
                token,
                module,
                function,
                args,
            });
        });
        Ok(())
    }

    fn start_timer(
        &mut self,
        owner: Pid,
        dest: Pid,
        after_ms: u64,
        msg: EtfTerm,
        wrapped: bool,
    ) -> Result<Ref, TimerError<Self::Error>> {
        self.kernel
            .with_kernel_mut(|k| k.start_timer_direct(&owner, &dest, after_ms, &msg, wrapped))
    }

    fn cancel_timer(
        &mut self,
        owner: Pid,
        r: &Ref,
    ) -> Result<Option<u64>, TimerError<Self::Error>> {
        self.kernel
            .with_kernel_mut(|k| k.cancel_timer_direct(&owner, r))
    }
}

/// Off-scheduler `Send + Sync` [`NodeSubstrate`] pushing `SignalEnvelope`s and
/// queued control operations into [`ActorKernel`] while serving `whereis` and
/// `is_process_alive` directly from [`PidSlotDirectory`] with zero query round-trips.
#[derive(Clone)]
pub struct QueuedNodeSubstrate {
    dir: Arc<PidSlotDirectory>,
    bridge: CoreIdentityBridge,
    ingress: Arc<CoreKernelIngress>,
    self_pid: Option<RawWord>,
    bootstrap_pid: Option<(Pid, CoreMailbox)>,
    controlled_exits: Arc<Mutex<HashMap<u64, Arc<dyn HostExitControl>>>>,
    pending_spawn_peers: HashMap<Ref, NodeName>,
}

impl QueuedNodeSubstrate {
    /// Returns the shared [`PidSlotDirectory`] backing lock-free liveness and registry reads.
    #[must_use]
    pub fn directory(&self) -> &Arc<PidSlotDirectory> {
        &self.dir
    }

    /// Returns the shared [`CoreIdentityBridge`].
    #[must_use]
    pub fn bridge(&self) -> &CoreIdentityBridge {
        &self.bridge
    }

    /// Pre-binds the substrate's self-PID and optional bootstrap mailbox.
    #[must_use]
    pub fn with_self_pid(mut self, pid: RawWord, bootstrap: Option<(Pid, CoreMailbox)>) -> Self {
        self.self_pid = Some(pid);
        self.bootstrap_pid = bootstrap;
        self
    }

    /// Registers a composite exit controller for `pid`.
    ///
    /// # Panics
    ///
    /// Panics if the internal `controlled_exits` mutex was poisoned by a prior panic.
    pub fn register_controlled_exit(&self, pid: &Pid, control: Arc<dyn HostExitControl>) {
        if let Some(raw) = self.bridge.to_local_raw_pid(pid) {
            self.controlled_exits
                .lock()
                .expect("controlled_exits mutex poisoned")
                .insert(raw.0, control);
        }
    }

    /// Removes a composite exit controller for `pid`.
    ///
    /// # Panics
    ///
    /// Panics if the internal `controlled_exits` mutex was poisoned by a prior panic.
    pub fn unregister_controlled_exit(&self, pid: &Pid) {
        if let Some(raw) = self.bridge.to_local_raw_pid(pid) {
            self.controlled_exits
                .lock()
                .expect("controlled_exits mutex poisoned")
                .remove(&raw.0);
        }
    }

    /// Records the distribution peer that carried an inbound `erpc` spawn request.
    pub fn remember_spawn_request_peer(&mut self, request_ref: Ref, peer_node: NodeName) {
        self.pending_spawn_peers.insert(request_ref, peer_node);
    }

    /// Drops an unconsumed carrying-peer entry.
    pub fn forget_spawn_request_peer(&mut self, request_ref: &Ref) {
        self.pending_spawn_peers.remove(request_ref);
    }

    fn send_from_raw(&self) -> RawWord {
        self.self_pid.unwrap_or(EXTERNAL_EXIT_SIGNAL_SENDER)
    }

    fn send_from_erly(&self) -> Pid {
        self.self_pid
            .and_then(|raw| self.bridge.raw_pid_to_erly(raw).ok())
            .unwrap_or_else(|| {
                Pid::new(
                    self.bridge.local_node().clone(),
                    0,
                    0,
                    self.bridge.local_creation(),
                )
            })
    }

    fn record_first_self_pid(&mut self, raw_pid: RawWord) {
        if self.self_pid.is_none() {
            self.self_pid = Some(raw_pid);
        }
    }
}

impl NodeSubstrate for QueuedNodeSubstrate {
    type Mailbox = CoreMailbox;
    type Error = CoreSubstrateError;

    fn local_pid(&mut self) -> Pid {
        self.bridge.mint_unspawned_local_pid()
    }

    fn local_ref(&mut self) -> Ref {
        self.bridge.mint_local_ref().1
    }

    fn spawn_local(&mut self, options: SpawnOptions) -> Result<(Pid, Self::Mailbox), Self::Error> {
        if let Some((pid, mb)) = self.bootstrap_pid.take() {
            return Ok((pid, mb));
        }
        let (_, raw_pid, slot_idx) = self.dir.reserve_pid_on(0);
        let erly_pid = self.bridge.raw_pid_to_erly(raw_pid)?;
        let buf = Arc::new(Mutex::new(CoreMailboxBuffer::default()));
        if let Err(err) = self.ingress.push(
            &self.dir,
            QueuedKernelOp::InstallSpawned {
                raw_pid,
                slot_idx,
                options,
                buf: Arc::clone(&buf),
            },
        ) {
            self.dir.release_pid(raw_pid);
            return Err(err);
        }
        self.record_first_self_pid(raw_pid);
        Ok((erly_pid.clone(), CoreMailbox::new(raw_pid, erly_pid, buf)))
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        options: SpawnOptions,
    ) -> Result<(Pid, Self::Mailbox), Self::Error> {
        if name.as_str() == "undefined" {
            return Err(CoreSubstrateError::InvalidName);
        }
        let name_atom = intern_erly_atom(self.bridge.atoms(), &name)?
            .as_atom()
            .unwrap_or(0);
        if self.dir.whereis_name(name_atom).is_some() {
            return Err(CoreSubstrateError::NameAlreadyRegistered);
        }
        if let Some((pid, mb)) = self.bootstrap_pid.take() {
            let raw_pid = self
                .bridge
                .to_local_raw_pid(&pid)
                .ok_or(CoreSubstrateError::NotLocalPid)?;
            if !self.dir.register_name(name_atom, raw_pid) {
                return Err(CoreSubstrateError::NameAlreadyRegistered);
            }
            return Ok((pid, mb));
        }
        let (_, raw_pid, slot_idx) = self.dir.reserve_pid_on(0);
        if !self.dir.register_name(name_atom, raw_pid) {
            self.dir.release_pid(raw_pid);
            return Err(CoreSubstrateError::NameAlreadyRegistered);
        }
        let erly_pid = self.bridge.raw_pid_to_erly(raw_pid)?;
        let buf = Arc::new(Mutex::new(CoreMailboxBuffer::default()));
        if let Err(err) = self.ingress.push(
            &self.dir,
            QueuedKernelOp::InstallSpawned {
                raw_pid,
                slot_idx,
                options,
                buf: Arc::clone(&buf),
            },
        ) {
            self.dir.release_pid(raw_pid);
            return Err(err);
        }
        self.record_first_self_pid(raw_pid);
        Ok((erly_pid.clone(), CoreMailbox::new(raw_pid, erly_pid, buf)))
    }

    fn terminate_local(&mut self, pid: &Pid) {
        if let Some(raw_pid) = self.bridge.to_local_raw_pid(pid) {
            let _ = self
                .ingress
                .push(&self.dir, QueuedKernelOp::TerminateLocal { raw_pid });
        }
    }

    fn send(&mut self, target: SendTarget, message: EtfTerm) -> Result<(), Self::Error> {
        let from_raw = self.send_from_raw();
        match target {
            SendTarget::LocalPid(pid) => {
                if let Some(target_raw) = self.bridge.to_local_raw_pid(&pid)
                    && self.dir.is_alive(target_raw)
                {
                    let payload = self.bridge.etf_to_detached(&message)?;
                    let _ = self.dir.send_signal(
                        target_raw,
                        SignalEnvelope::Message {
                            from: from_raw,
                            payload,
                        },
                    );
                }
                Ok(())
            }
            SendTarget::LocalName(name) => {
                let name_atom = intern_erly_atom(self.bridge.atoms(), &name)?
                    .as_atom()
                    .unwrap_or(0);
                let Some(target_raw) = self.dir.whereis_name(name_atom) else {
                    return Err(CoreSubstrateError::UnregisteredName);
                };
                let payload = self.bridge.etf_to_detached(&message)?;
                let _ = self.dir.send_signal(
                    target_raw,
                    SignalEnvelope::Message {
                        from: from_raw,
                        payload,
                    },
                );
                Ok(())
            }
            SendTarget::RemotePid(to) => self.ingress.push(
                &self.dir,
                QueuedKernelOp::Outbound(CoreOutboundEffect::RemotePidSend {
                    from: self.send_from_erly(),
                    to,
                    message,
                }),
            ),
            SendTarget::RemoteName { node, name } => self.ingress.push(
                &self.dir,
                QueuedKernelOp::Outbound(CoreOutboundEffect::RemoteNameSend {
                    from: self.send_from_erly(),
                    node,
                    name,
                    message,
                }),
            ),
            SendTarget::AliasRef {
                peer_node: _,
                alias_ref,
            } => {
                if let Some((word1, _)) = self.bridge.unpack_local_ref(&alias_ref) {
                    if (word1 & ALIAS_REF_FLAG) != 0 {
                        let payload = self.bridge.etf_to_detached(&message)?;
                        let _ = self.dir.send_alias_reply(from_raw, word1, payload);
                    }
                    Ok(())
                } else {
                    self.ingress.push(
                        &self.dir,
                        QueuedKernelOp::Outbound(CoreOutboundEffect::RemoteAliasSend {
                            from: self.send_from_erly(),
                            alias_ref,
                            message,
                        }),
                    )
                }
            }
        }
    }

    fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, Self::Error> {
        let (mon_ref, erly_ref) = self.bridge.mint_local_ref();
        let Some(from_raw) = self.bridge.to_local_raw_pid(&from) else {
            return Ok(erly_ref);
        };
        match target {
            MonitorTarget::Pid(pid) => {
                self.ingress.push(
                    &self.dir,
                    QueuedKernelOp::MonitorPid {
                        from: from_raw,
                        target: pid,
                        mon_ref,
                    },
                )?;
            }
            MonitorTarget::Name(name) => {
                self.ingress.push(
                    &self.dir,
                    QueuedKernelOp::MonitorName {
                        from: from_raw,
                        name,
                        mon_ref,
                    },
                )?;
            }
        }
        Ok(erly_ref)
    }

    fn demonitor(&mut self, from: Pid, ref_: Ref) -> Result<(), Self::Error> {
        if let (Some(from_raw), Some((mon_ref, _))) = (
            self.bridge.to_local_raw_pid(&from),
            self.bridge.unpack_local_ref(&ref_),
        ) {
            self.ingress.push(
                &self.dir,
                QueuedKernelOp::Demonitor {
                    from: from_raw,
                    mon_ref,
                },
            )?;
        }
        Ok(())
    }

    fn link(&mut self, from: Pid, to: LinkTarget) -> Result<(), Self::Error> {
        let from_raw = self
            .bridge
            .to_local_raw_pid(&from)
            .ok_or(CoreSubstrateError::NotLocalPid)?;
        match to {
            LinkTarget::LocalPid(target_pid) => {
                let to_raw = self
                    .bridge
                    .to_local_raw_pid(&target_pid)
                    .ok_or(CoreSubstrateError::NoProc)?;
                if !self.dir.is_alive(to_raw) {
                    return Err(CoreSubstrateError::NoProc);
                }
                self.ingress.push(
                    &self.dir,
                    QueuedKernelOp::Link {
                        from: from_raw,
                        to: to_raw,
                    },
                )
            }
            LinkTarget::RemotePid(_) => Ok(()),
        }
    }

    fn unlink(&mut self, from: Pid, to: LinkTarget) -> Result<(), Self::Error> {
        if let (Some(from_raw), LinkTarget::LocalPid(target_pid)) =
            (self.bridge.to_local_raw_pid(&from), to)
            && let Some(to_raw) = self.bridge.to_local_raw_pid(&target_pid)
        {
            self.ingress.push(
                &self.dir,
                QueuedKernelOp::Unlink {
                    from: from_raw,
                    to: to_raw,
                },
            )?;
        }
        Ok(())
    }

    fn exit(&mut self, to: Pid, reason: EtfTerm) -> Result<(), Self::Error> {
        let Some(to_raw) = self.bridge.to_local_raw_pid(&to) else {
            return Ok(());
        };
        let control = self
            .controlled_exits
            .lock()
            .expect("controlled_exits mutex poisoned")
            .get(&to_raw.0)
            .cloned();
        if let Some(ctrl) = control
            && ctrl.request_exit(reason.clone())
        {
            return Ok(());
        }
        let is_kill = matches!(&reason, EtfTerm::Atom(a) if a.as_str() == "kill");
        let det = self.bridge.etf_to_detached(&reason)?;
        self.ingress.push(
            &self.dir,
            QueuedKernelOp::Exit {
                from: self.send_from_raw(),
                to: to_raw,
                reason: det,
                direct_kill: is_kill,
            },
        )
    }

    fn register(&mut self, name: Atom, pid: Pid) -> Result<(), Self::Error> {
        if name.as_str() == "undefined" {
            return Err(CoreSubstrateError::InvalidName);
        }
        let Some(raw_pid) = self.bridge.to_local_raw_pid(&pid) else {
            return Err(CoreSubstrateError::NotLocalPid);
        };
        if !self.dir.is_alive(raw_pid) {
            return Err(CoreSubstrateError::NoProc);
        }
        if self.dir.registered_name_of(raw_pid).is_some() {
            return Err(CoreSubstrateError::AlreadyRegistered);
        }
        let name_atom = intern_erly_atom(self.bridge.atoms(), &name)?
            .as_atom()
            .unwrap_or(0);
        if !self.dir.register_name(name_atom, raw_pid) {
            return Err(CoreSubstrateError::NameAlreadyRegistered);
        }
        Ok(())
    }

    fn unregister(&mut self, name: Atom) -> Result<(), Self::Error> {
        let name_atom = intern_erly_atom(self.bridge.atoms(), &name)?
            .as_atom()
            .unwrap_or(0);
        if !self.dir.unregister_name(name_atom) {
            return Err(CoreSubstrateError::UnregisteredName);
        }
        Ok(())
    }

    fn whereis(&self, name: &Atom) -> Option<Pid> {
        let atom_id = intern_erly_atom(self.bridge.atoms(), name)
            .ok()?
            .as_atom()?;
        let raw_pid = self.dir.whereis_name(atom_id)?;
        self.bridge.raw_pid_to_erly(raw_pid).ok()
    }

    fn is_process_alive(&self, pid: &Pid) -> bool {
        let Some(raw_pid) = self.bridge.to_local_raw_pid(pid) else {
            return true;
        };
        self.dir.is_alive(raw_pid)
    }

    fn is_local_pid(&self, pid: &Pid) -> bool {
        self.bridge.is_local_pid(pid)
    }

    fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: EtfTerm,
    ) -> Result<(), Self::Error> {
        let (target, tag) = gen_call_reply_parts(&self.bridge, envelope);
        let msg = EtfTerm::Tuple(vec![tag, reply]);
        self.send(target, msg)
    }

    fn reply_spawn_request(
        &mut self,
        request_ref: &Ref,
        requester: &Pid,
        response: SpawnResponse,
    ) -> Result<(), Self::Error> {
        let Some(peer_node) = self.pending_spawn_peers.remove(request_ref) else {
            return Ok(());
        };
        self.ingress.push(
            &self.dir,
            QueuedKernelOp::Outbound(CoreOutboundEffect::SpawnReply {
                peer_node: Some(peer_node),
                request_ref: request_ref.clone(),
                requester: requester.clone(),
                response,
            }),
        )
    }

    fn request_apply(
        &mut self,
        device: Pid,
        token: u64,
        module: Atom,
        function: Atom,
        args: Vec<EtfTerm>,
    ) -> Result<(), Self::Error> {
        self.ingress.push(
            &self.dir,
            QueuedKernelOp::Outbound(CoreOutboundEffect::ApplyMfa {
                device,
                token,
                module,
                function,
                args,
            }),
        )
    }
}

fn classify_term_to_substrate_event(term: EtfTerm) -> SubstrateEvent {
    if let Some(envelope) = GenCallEnvelope::try_from_term(&term) {
        return SubstrateEvent::GenCall { envelope };
    }
    if let Some(sys_env) = try_decode_system_message(&term) {
        return SubstrateEvent::SysCall {
            from_pid: sys_env.from_pid,
            tag: sys_env.tag,
            message: classify_system_message(sys_env.request),
        };
    }
    let term = match try_strip_gen_cast(term) {
        Ok(msg) => return SubstrateEvent::Cast { msg },
        Err(original) => original,
    };
    if let EtfTerm::Tuple(elems) = &term {
        if elems.len() == 3
            && elems[0] == EtfTerm::Atom(Atom::known("EXIT"))
            && let EtfTerm::Pid(from) = &elems[1]
        {
            return SubstrateEvent::Exit {
                from: from.clone(),
                reason: elems[2].clone(),
            };
        }
        if elems.len() == 5
            && elems[0] == EtfTerm::Atom(Atom::known("DOWN"))
            && elems[2] == EtfTerm::Atom(Atom::known("process"))
            && let EtfTerm::Reference(ref_) = &elems[1]
            && let Some(target) = try_from_down_object(&elems[3])
        {
            return SubstrateEvent::MonitorDown {
                ref_: ref_.clone(),
                target,
                reason: elems[4].clone(),
            };
        }
        if elems.len() == 2
            && let EtfTerm::Atom(tag) = &elems[0]
            && tag.as_str() == crate::NODEUP_FORWARD_SENTINEL
            && let EtfTerm::Atom(node_atom) = &elems[1]
            && let Ok(node) = NodeName::parse(node_atom.as_str())
        {
            return SubstrateEvent::NodeUp(node);
        }
        if elems.len() == 3
            && let EtfTerm::Atom(tag) = &elems[0]
            && tag.as_str() == crate::NODEDOWN_FORWARD_SENTINEL
            && let EtfTerm::Atom(node_atom) = &elems[1]
            && let Ok(node) = NodeName::parse(node_atom.as_str())
        {
            return SubstrateEvent::NodeDown {
                node,
                reason: elems[2].clone(),
            };
        }
    }
    SubstrateEvent::Message(term)
}

fn gen_call_reply_parts(
    bridge: &CoreIdentityBridge,
    envelope: &GenCallEnvelope,
) -> (SendTarget, EtfTerm) {
    match &envelope.tag {
        GenCallTag::Mref(reference) => {
            let target = if bridge.is_local_pid(&envelope.from_pid) {
                SendTarget::LocalPid(envelope.from_pid.clone())
            } else {
                SendTarget::RemotePid(envelope.from_pid.clone())
            };
            (target, EtfTerm::Reference(reference.clone()))
        }
        GenCallTag::Alias {
            alias_ref,
            reply_tag,
        } => {
            let peer_node = NodeName::parse(alias_ref.node().as_str()).unwrap_or_else(|_| {
                NodeName::parse("nonode@nohost").expect("static fallback node name is valid")
            });
            (
                SendTarget::AliasRef {
                    peer_node,
                    alias_ref: alias_ref.clone(),
                },
                reply_tag.clone(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etf_to_detached_roundtrips_large_list_and_1kib_overflow_charlist() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let nodes = Arc::new(NodeIdentityTable::new());
        let bridge = CoreIdentityBridge::new(atoms, nodes, "unit@127.0.0.1", 1)
            .expect("valid CoreIdentityBridge");

        let large_list = EtfTerm::List {
            elements: (1..=400_i32)
                .map(|i| {
                    EtfTerm::Tuple(vec![
                        EtfTerm::Atom(Atom::known("entry")),
                        EtfTerm::Integer(i * 1000),
                        EtfTerm::Binary(format!("payload-{i}").into_bytes()),
                    ])
                })
                .collect(),
            tail: Box::new(EtfTerm::Nil),
        };
        let det_list = bridge
            .etf_to_detached(&large_list)
            .expect("etf_to_detached >256 list");
        assert_eq!(
            bridge
                .detached_to_etf(&det_list)
                .expect("detached_to_etf >256 list"),
            large_list
        );

        let charlist = EtfTerm::List {
            elements: (0..1024_usize)
                .map(|i| EtfTerm::SmallInteger(b'a' + ((i % 26) as u8)))
                .collect(),
            tail: Box::new(EtfTerm::Nil),
        };
        let det_chars = bridge
            .etf_to_detached(&charlist)
            .expect("etf_to_detached 1 KiB charlist");
        assert_eq!(
            bridge
                .detached_to_etf(&det_chars)
                .expect("detached_to_etf 1 KiB charlist"),
            charlist
        );
    }
}
