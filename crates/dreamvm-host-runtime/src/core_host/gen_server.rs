//! Next-generation typed (`CoreTypedService`) and raw (`CoreRawGenServerDriver`)
//! OTP `gen_server` drivers over `dreamvm-core-actor` (`ServiceHomeObj`),
//! `dreamvm_nif::core_codec::{BeamEncode, BeamDecode}`, and
//! `dreamvm_core_actor::substrate::{DirectNodeSubstrate, QueuedNodeSubstrate}`.

use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use dreamvm_core_actor::substrate::{CoreMailbox, CoreSubstrateError};
use dreamvm_core_actor::{
    ALIAS_REF_FLAG, BoundaryOutcome, DetachedTerm, GenCallFrom, ServiceHomeObj, ServiceTurnStep,
    alloc_local_ref_on_owner,
};
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::region::{HeapMut, RegionOwner, ensure_proc_vec_space};
use dreamvm_core_word::{
    AtomTable, HDR_LOCAL_REF, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_YOUNG, TAG_BOXED,
    TAG_TUPLE,
};
use dreamvm_nif::core_codec::{
    BeamDecode as NifBeamDecode, BeamEncode as NifBeamEncode, CoreDecodeError, CoreEncodeError,
    HeapMutSink, TurnByteScratch, TurnDecoder,
};
use dreamvm_resources::core_resource::{CorePid, CoreResourceOwner, CoreResourceOwnerRegistry};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{
    ApplyResult, ContinueApply, GenServer, GenServerError, Timeout, TimeoutTimer, TimerVerdict,
    apply_outcome, dispatch_continue, dispatch_event,
};
use erly_node_substrate::{
    GenCallEnvelope, NodeSubstrate, SpawnOptions, SubstrateEvent, classify_system_message,
    try_decode_system_message, try_from_down_object, try_strip_gen_cast,
};
use erly_symbols::{Atom, Pid as ErlPid};

/// Encodes `val` directly onto `heap` via `dreamvm_nif::core_codec::BeamEncode`.
pub(crate) fn encode_nif_on_owner<T: NifBeamEncode>(
    val: &T,
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    resources: Option<&SharedColdResourceTable>,
) -> Result<RawWord, CoreEncodeError> {
    let saved_young_top = owner.young_top;
    let saved_bin_vheap = owner.bin_vheap_young;
    let saved_needs_gc = owner.needs_gc;

    let mut err: Option<CoreEncodeError> = None;
    let out = owner.with_heap_mut(|h: &mut HeapMut<'_>| {
        let mut sink = HeapMutSink::new(h, atoms);
        if let Some(res) = resources {
            sink = sink.with_shared_cold_table(res);
        }
        match val.encode_beam(&mut sink) {
            Ok(w) => w,
            Err(e) => {
                err = Some(e);
                RawWord::nil()
            }
        }
    });
    if let Some(e) = err {
        return Err(e);
    }
    let (word, overflow) = out.ok_or(CoreEncodeError::SystemLimit)?;
    if let Some(ov) = overflow {
        // Rewind the partial attempt and grow `owner.young` in place instead of running
        // an unrequested `collect_minor` that could invalidate caller-held `RawWord`s!
        owner.young_top = saved_young_top;
        owner.bin_vheap_young = saved_bin_vheap;
        owner.needs_gc = saved_needs_gc;
        let needed = (owner.young.len().saturating_sub(saved_young_top))
            .saturating_add(ov.words.len())
            .saturating_add(64);
        ensure_proc_vec_space(&mut owner.young, saved_young_top, needed);
        let mut retry_err: Option<CoreEncodeError> = None;
        let retry_out = owner.with_heap_mut(|h: &mut HeapMut<'_>| {
            let mut sink = HeapMutSink::new(h, atoms);
            if let Some(res) = resources {
                sink = sink.with_shared_cold_table(res);
            }
            match val.encode_beam(&mut sink) {
                Ok(w) => w,
                Err(e) => {
                    retry_err = Some(e);
                    RawWord::nil()
                }
            }
        });
        if let Some(e) = retry_err {
            return Err(e);
        }
        let (retry_word, retry_ov) = retry_out.ok_or(CoreEncodeError::SystemLimit)?;
        if retry_ov.is_some() {
            return Err(CoreEncodeError::SystemLimit);
        }
        Ok(retry_word)
    } else {
        Ok(word)
    }
}

/// Decodes `T` directly from `word` on `owner` via `dreamvm_nif::core_codec::BeamDecode`.
pub(crate) fn decode_nif_on_owner<T>(
    owner: &RegionOwner,
    word: RawWord,
    atoms: &AtomTable,
    resources: Option<&SharedColdResourceTable>,
) -> Result<T, CoreDecodeError>
where
    T: for<'turn> NifBeamDecode<'turn>,
{
    owner
        .with_turn_read(word, |read, bw| {
            let scratch = TurnByteScratch::new();
            let mut dec = TurnDecoder::new(read, atoms, &scratch);
            if let Some(res) = resources {
                dec = dec.with_shared_cold_table(res);
            }
            T::decode_beam(&dec, bw)
        })
        .ok_or(CoreDecodeError::WrongType {
            expected: "valid turn term",
            actual: "invalid pointer",
        })?
}

/// Exclusive initialization context passed to [`CoreTypedService::init`] before
/// the service enters its message loop.
pub struct CoreServiceInitCtx<'a> {
    self_pid: RawWord,
    resource_owner: CoreResourceOwner,
    atoms: &'a AtomTable,
}

impl<'a> CoreServiceInitCtx<'a> {
    pub(crate) fn new(
        self_pid: RawWord,
        resource_owner: CoreResourceOwner,
        atoms: &'a AtomTable,
    ) -> Self {
        Self {
            self_pid,
            resource_owner,
            atoms,
        }
    }

    /// Returns the service actor's immediate `RawWord` PID.
    #[inline(always)]
    #[must_use]
    pub const fn raw_pid(&self) -> RawWord {
        self.self_pid
    }

    /// Returns the service's `CoreResourceOwner` capability for owner-tracked resources.
    #[inline(always)]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        &self.resource_owner
    }

    /// Interns an atom in the owning VM's `AtomTable`.
    #[inline]
    #[must_use]
    pub fn intern_atom(&self, name: &str) -> u32 {
        self.atoms.intern(name)
    }
}

/// Consumable token representing a deferred `$gen_call` reply (`TypedCallReply::defer`).
///
/// Routes via the caller's one-shot reply alias (`ALIAS_REF_FLAG`) when present so
/// callers whose deadline already expired never receive stale mailbox replies.
#[derive(Debug)]
pub struct CoreDeferredReply {
    pub(crate) from: GenCallFrom,
}

impl CoreDeferredReply {
    /// Constructs a deferred reply capability from an inbound `GenCallFrom`.
    #[inline(always)]
    #[must_use]
    pub const fn new(from: GenCallFrom) -> Self {
        Self { from }
    }

    /// Returns the caller's immediate `RawWord` PID.
    #[inline(always)]
    #[must_use]
    pub const fn caller_raw_pid(&self) -> RawWord {
        self.from.client_pid
    }
}

/// Return action from [`CoreTypedService::handle_call`].
pub enum CoreCallReply<R> {
    /// Immediately send `{Tag, R}` back to the caller and continue running.
    Reply(R),
    /// Defer replying; the service retains a [`CoreDeferredReply`] to answer later.
    Defer,
    /// Run `terminate(reason)`, deliver the optional reply, and stop the service.
    Stop {
        /// Exit reason atom name (e.g. `"normal"` or `"shutdown"`).
        reason: String,
        /// Optional reply delivered after `terminate` runs.
        reply: Option<R>,
    },
}

impl<R> CoreCallReply<R> {
    /// Convenience constructor for [`Self::Defer`].
    #[inline(always)]
    #[must_use]
    pub const fn defer() -> Self {
        Self::Defer
    }

    /// Convenience constructor stopping with a reply (`terminate` runs first).
    #[inline]
    #[must_use]
    pub fn stop_with_reply(reply: R, reason: impl Into<String>) -> Self {
        Self::Stop {
            reason: reason.into(),
            reply: Some(reply),
        }
    }
}

/// Return action from [`CoreTypedService::handle_cast`] and [`CoreTypedService::handle_info`].
pub enum CoreCastAction {
    /// Keep processing subsequent messages.
    Continue,
    /// Run `terminate(reason)` and exit the service.
    Stop {
        /// Exit reason atom name.
        reason: String,
    },
}

/// Synchronous callback context lent to [`CoreTypedService`] handlers.
pub struct CoreServiceCtx<'a> {
    self_pid: RawWord,
    resource_owner: &'a CoreResourceOwner,
    atoms: &'a AtomTable,
    resources: &'a SharedColdResourceTable,
    pub(crate) heap: &'a mut RegionOwner,
    outbound: &'a mut Vec<(RawWord, DetachedTerm)>,
    alias_outbound: &'a mut Vec<(u64, DetachedTerm)>,
    pending_apply: &'a mut Option<(String, String, Vec<RawWord>, bool)>,
    last_apply_outcome: Option<BoundaryOutcome>,
}

impl<'a> CoreServiceCtx<'a> {
    /// Returns the service's immediate `RawWord` PID.
    #[inline(always)]
    #[must_use]
    pub const fn raw_pid(&self) -> RawWord {
        self.self_pid
    }

    /// Borrows the service's [`CoreResourceOwner`] capability.
    #[inline(always)]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        self.resource_owner
    }

    /// Returns the outcome of the most recent same-pid `.beam` `apply` when resuming.
    #[inline(always)]
    #[must_use]
    pub fn last_apply_outcome(&self) -> Option<&BoundaryOutcome> {
        self.last_apply_outcome.as_ref()
    }

    /// Wraps `from` into an owned [`CoreDeferredReply`] token for asynchronous/late replies.
    #[inline(always)]
    #[must_use]
    pub const fn defer(&self, from: GenCallFrom) -> CoreDeferredReply {
        CoreDeferredReply::new(from)
    }

    /// Answers a previously deferred `$gen_call` directly from the service actor.
    pub fn reply_deferred<R: NifBeamEncode>(
        &mut self,
        deferred: CoreDeferredReply,
        reply: &R,
    ) -> Result<(), CoreEncodeError> {
        self.send_gen_reply(deferred.from, reply)
    }

    pub(crate) fn send_gen_reply<R: NifBeamEncode>(
        &mut self,
        from: GenCallFrom,
        reply: &R,
    ) -> Result<(), CoreEncodeError> {
        let reply_w = encode_nif_on_owner(reply, self.heap, self.atoms, Some(self.resources))?;
        let tag_w = if let Some(ref_id) = from.tag_ref_id {
            alloc_local_ref_on_owner(self.heap, ref_id)
        } else {
            from.raw_tag
        };
        ensure_proc_vec_space(&mut self.heap.young, self.heap.young_top, 3);
        let idx = self.heap.young_top;
        self.heap.young[idx] = RawWord::tuple_header(2);
        self.heap.young[idx + 1] = tag_w;
        self.heap.young[idx + 2] = reply_w;
        self.heap.young_top = idx + 3;
        let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
        let det = DetachedTerm::from_owner(self.heap, tup);
        if let Some(ref_id) = from.tag_ref_id
            && (ref_id & ALIAS_REF_FLAG) != 0
        {
            self.alias_outbound.push((ref_id, det));
        } else {
            self.outbound.push((from.client_pid, det));
        }
        Ok(())
    }

    /// Sends a `BeamEncode` message to `target_pid`.
    pub fn send<M: NifBeamEncode>(
        &mut self,
        target_pid: RawWord,
        msg: &M,
    ) -> Result<(), CoreEncodeError> {
        let w = encode_nif_on_owner(msg, self.heap, self.atoms, Some(self.resources))?;
        let det = DetachedTerm::from_owner(self.heap, w);
        self.outbound.push((target_pid, det));
        Ok(())
    }

    /// Decodes an arbitrary info `RawWord` from the service's heap.
    pub fn decode_info<T>(&self, word: RawWord) -> Result<T, CoreDecodeError>
    where
        T: for<'turn> NifBeamDecode<'turn>,
    {
        decode_nif_on_owner(self.heap, word, self.atoms, Some(self.resources))
    }

    /// Schedules a same-pid `.beam` `M:F(Args)` call via `SuspendedContinuation`!
    pub fn request_apply_beam<A: NifBeamEncode>(
        &mut self,
        mod_name: &str,
        fun_name: &str,
        args: &[A],
        catch_exceptions: bool,
    ) -> Result<(), CoreEncodeError> {
        let mut raw_args = Vec::with_capacity(args.len());
        for a in args {
            raw_args.push(encode_nif_on_owner(
                a,
                self.heap,
                self.atoms,
                Some(self.resources),
            )?);
        }
        *self.pending_apply = Some((
            mod_name.to_owned(),
            fun_name.to_owned(),
            raw_args,
            catch_exceptions,
        ));
        Ok(())
    }
}

/// Strongly-typed OTP `GenServer` trait using `dreamvm_nif::core_codec::{BeamEncode, BeamDecode}`.
pub trait CoreTypedService: Send + 'static {
    /// Inbound `$gen_call` request type.
    type CallReq: for<'turn> NifBeamDecode<'turn>;
    /// Outbound `$gen_call` reply type.
    type CallReply: NifBeamEncode;
    /// Inbound `$gen_cast` message type.
    type CastMsg: for<'turn> NifBeamDecode<'turn>;

    /// Exclusive synchronous initializer run after PID reservation and before the
    /// service accepts mailbox messages.
    ///
    /// # Errors
    ///
    /// Returning `Err(reason_atom)` aborts startup cleanly.
    fn init(&mut self, ctx: &mut CoreServiceInitCtx<'_>) -> Result<(), String> {
        let _ = ctx;
        Ok(())
    }

    /// Handles a sequential `$gen_call` request.
    fn handle_call(
        &mut self,
        from: GenCallFrom,
        req: Self::CallReq,
        ctx: &mut CoreServiceCtx<'_>,
    ) -> CoreCallReply<Self::CallReply>;

    /// Handles a sequential `$gen_cast` message.
    fn handle_cast(&mut self, msg: Self::CastMsg, ctx: &mut CoreServiceCtx<'_>) -> CoreCastAction {
        let _ = (msg, ctx);
        CoreCastAction::Continue
    }

    /// Handles an out-of-band info message.
    fn handle_info(&mut self, msg: RawWord, ctx: &mut CoreServiceCtx<'_>) -> CoreCastAction {
        let _ = (msg, ctx);
        CoreCastAction::Continue
    }

    /// Resumes the service when a same-pid `.beam` `request_apply_beam` completes.
    fn on_apply_complete(&mut self, outcome: BoundaryOutcome, ctx: &mut CoreServiceCtx<'_>) {
        let _ = (outcome, ctx);
    }

    /// Invoked when the service stops cleanly via `CoreCallReply::Stop` or `CoreCastAction::Stop`.
    fn terminate(&mut self, reason: &str) {
        let _ = reason;
    }
}

pub(crate) struct CoreTypedServiceAdapter<S: CoreTypedService> {
    state: S,
    atoms: Arc<AtomTable>,
    resources: Arc<SharedColdResourceTable>,
    owners: Arc<CoreResourceOwnerRegistry>,
    cached_owner: Option<CoreResourceOwner>,
}

impl<S: CoreTypedService> CoreTypedServiceAdapter<S> {
    pub(crate) fn new(
        state: S,
        atoms: Arc<AtomTable>,
        resources: Arc<SharedColdResourceTable>,
        owners: Arc<CoreResourceOwnerRegistry>,
    ) -> Self {
        Self {
            state,
            atoms,
            resources,
            owners,
            cached_owner: None,
        }
    }

    pub(crate) fn run_init(&mut self, pid: RawWord) -> Result<(), String> {
        let core_pid = CorePid::from_raw(pid).unwrap_or_else(|| CorePid::new(0, 1));
        let owner = self.owners.owner_for(core_pid);
        let mut init_ctx = CoreServiceInitCtx::new(pid, owner.clone(), &self.atoms);
        self.state.init(&mut init_ctx)?;
        self.cached_owner = Some(owner);
        Ok(())
    }

    fn owner_for(&mut self, pid: RawWord) -> &CoreResourceOwner {
        if self.cached_owner.is_none() {
            let core_pid = CorePid::from_raw(pid).unwrap_or_else(|| CorePid::new(0, 1));
            self.cached_owner = Some(self.owners.owner_for(core_pid));
        }
        self.cached_owner.as_ref().expect("cached_owner populated")
    }
}

impl<S: CoreTypedService> ServiceHomeObj for CoreTypedServiceAdapter<S> {
    fn step_message(
        &mut self,
        self_pid: RawWord,
        msg: RawWord,
        atom_gen_call: u32,
        atom_gen_cast: u32,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> ServiceTurnStep {
        enum Parsed<Req, Cast> {
            Call(GenCallFrom, Req),
            Cast(Cast),
            Info,
        }
        let atoms = Arc::clone(&self.atoms);
        let resources = Arc::clone(&self.resources);
        let parsed: Parsed<S::CallReq, S::CastMsg> = heap
            .with_turn_read(msg, |read, bw| {
                if msg.tag() != TAG_TUPLE {
                    return Parsed::Info;
                }
                let s = read.space_slice(msg.0);
                let idx = msg.ptr_index();
                let Some(hdr) = s.get(idx).map(|w| w.0) else {
                    return Parsed::Info;
                };
                if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                    return Parsed::Info;
                }
                let arity = RawWord::header_payload(hdr);
                let tag_atom = s.get(idx + 1).and_then(|w| w.as_atom());
                let scratch = TurnByteScratch::new();
                let dec =
                    TurnDecoder::new(read, &atoms, &scratch).with_shared_cold_table(&resources);
                if arity == 3
                    && tag_atom == Some(atom_gen_call)
                    && let Some(from_bw) = read.tuple_element_1based(bw, 2)
                    && let Some(client_bw) = read.tuple_element_1based(from_bw, 1)
                    && let Some(tag_bw) = read.tuple_element_1based(from_bw, 2)
                    && let Some(req_bw) = read.tuple_element_1based(bw, 3)
                    && let Ok(decoded_req) = S::CallReq::decode_beam(&dec, req_bw)
                {
                    let ref_id = if tag_bw.raw().tag() == TAG_BOXED {
                        let rs = read.space_slice(tag_bw.raw().0);
                        let ri = tag_bw.raw().ptr_index();
                        if rs
                            .get(ri)
                            .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_LOCAL_REF)
                        {
                            rs.get(ri + 1).map(|w| w.0)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    return Parsed::Call(
                        GenCallFrom {
                            client_pid: client_bw.raw(),
                            tag_ref_id: ref_id,
                            raw_tag: tag_bw.raw(),
                        },
                        decoded_req,
                    );
                }
                if arity == 2
                    && tag_atom == Some(atom_gen_cast)
                    && let Some(cast_bw) = read.tuple_element_1based(bw, 2)
                    && let Ok(decoded_cast) = S::CastMsg::decode_beam(&dec, cast_bw)
                {
                    return Parsed::Cast(decoded_cast);
                }
                Parsed::Info
            })
            .unwrap_or(Parsed::Info);

        let _ = self.owner_for(self_pid);
        let owner_ref = self
            .cached_owner
            .as_ref()
            .expect("cached_owner initialized");
        let mut pending_apply = None;
        let mut ctx = CoreServiceCtx {
            self_pid,
            resource_owner: owner_ref,
            atoms: &self.atoms,
            resources: &self.resources,
            heap,
            outbound,
            alias_outbound,
            pending_apply: &mut pending_apply,
            last_apply_outcome: None,
        };

        let panic_atom = self.atoms.intern("rust_panic");
        let step_res = catch_unwind(AssertUnwindSafe(|| match parsed {
            Parsed::Call(from, req) => match self.state.handle_call(from, req, &mut ctx) {
                CoreCallReply::Reply(rep) => {
                    let _ = ctx.send_gen_reply(from, &rep);
                    None
                }
                CoreCallReply::Defer => None,
                CoreCallReply::Stop { reason, reply } => {
                    let term_res = catch_unwind(AssertUnwindSafe(|| {
                        self.state.terminate(&reason);
                    }));
                    if let Some(rep) = reply {
                        let _ = ctx.send_gen_reply(from, &rep);
                    }
                    if term_res.is_err() {
                        Some(panic_atom)
                    } else {
                        Some(self.atoms.intern(&reason))
                    }
                }
            },
            Parsed::Cast(cmsg) => match self.state.handle_cast(cmsg, &mut ctx) {
                CoreCastAction::Continue => None,
                CoreCastAction::Stop { reason } => {
                    if catch_unwind(AssertUnwindSafe(|| self.state.terminate(&reason))).is_err() {
                        Some(panic_atom)
                    } else {
                        Some(self.atoms.intern(&reason))
                    }
                }
            },
            Parsed::Info => match self.state.handle_info(msg, &mut ctx) {
                CoreCastAction::Continue => None,
                CoreCastAction::Stop { reason } => {
                    if catch_unwind(AssertUnwindSafe(|| self.state.terminate(&reason))).is_err() {
                        Some(panic_atom)
                    } else {
                        Some(self.atoms.intern(&reason))
                    }
                }
            },
        }));

        let stop_reason = match step_res {
            Ok(r) => r,
            Err(_) => Some(panic_atom),
        };

        if let Some(reason_atom) = stop_reason {
            ServiceTurnStep::stop_atom(reason_atom)
        } else if let Some((mod_name, fun_name, args, catch_exceptions)) = pending_apply {
            ServiceTurnStep::ApplyBeam {
                mod_name,
                fun_name,
                args,
                catch_exceptions,
            }
        } else {
            ServiceTurnStep::YieldMore
        }
    }

    fn resume_after_apply(
        &mut self,
        self_pid: RawWord,
        outcome: BoundaryOutcome,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> ServiceTurnStep {
        let _ = self.owner_for(self_pid);
        let owner_ref = self
            .cached_owner
            .as_ref()
            .expect("cached_owner initialized");
        let mut pending_apply = None;
        let mut ctx = CoreServiceCtx {
            self_pid,
            resource_owner: owner_ref,
            atoms: &self.atoms,
            resources: &self.resources,
            heap,
            outbound,
            alias_outbound,
            pending_apply: &mut pending_apply,
            last_apply_outcome: Some(outcome.clone()),
        };
        let _ = catch_unwind(AssertUnwindSafe(|| {
            self.state.on_apply_complete(outcome, &mut ctx);
        }));
        match pending_apply {
            Some((mod_name, fun_name, args, catch_exceptions)) => ServiceTurnStep::ApplyBeam {
                mod_name,
                fun_name,
                args,
                catch_exceptions,
            },
            None => ServiceTurnStep::YieldMore,
        }
    }
}

// ============================================================================
// Raw `erly_genserver_core::GenServer` Driver over `DirectNodeSubstrate` /
// `QueuedNodeSubstrate`
// ============================================================================

/// Converts a raw `EtfTerm` popped from [`CoreMailbox`] into its [`SubstrateEvent`].
#[must_use]
pub fn classify_mailbox_etf_event(etf: EtfTerm, trap_exit: bool) -> SubstrateEvent {
    if let Some(sys_env) = try_decode_system_message(&etf) {
        return SubstrateEvent::SysCall {
            from_pid: sys_env.from_pid,
            tag: sys_env.tag,
            message: classify_system_message(sys_env.request),
        };
    }
    if let Some(envelope) = GenCallEnvelope::try_from_term(&etf) {
        return SubstrateEvent::GenCall { envelope };
    }
    let etf = match try_strip_gen_cast(etf) {
        Ok(cast_msg) => return SubstrateEvent::Cast { msg: cast_msg },
        Err(original) => original,
    };
    if let EtfTerm::Tuple(els) = &etf {
        if els.len() == 5
            && matches!(els.first(), Some(EtfTerm::Atom(a)) if a.as_str() == "DOWN")
            && let EtfTerm::Reference(ref_) = &els[1]
            && let Some(target) = try_from_down_object(&els[3])
        {
            return SubstrateEvent::MonitorDown {
                ref_: ref_.clone(),
                target,
                reason: els[4].clone(),
            };
        }
        if trap_exit
            && els.len() == 3
            && matches!(els.first(), Some(EtfTerm::Atom(a)) if a.as_str() == "EXIT")
            && let EtfTerm::Pid(from) = &els[1]
        {
            return SubstrateEvent::Exit {
                from: from.clone(),
                reason: els[2].clone(),
            };
        }
    }
    SubstrateEvent::Message(etf)
}

/// Stateful driver running any [`erly_genserver_core::GenServer`] directly over
/// [`DirectNodeSubstrate`](dreamvm_core_actor::substrate::DirectNodeSubstrate)
/// or [`QueuedNodeSubstrate`](dreamvm_core_actor::substrate::QueuedNodeSubstrate).
pub struct CoreRawGenServerDriver<G: GenServer> {
    pid: ErlPid,
    mailbox: CoreMailbox,
    state: Option<G::State>,
    timer: TimeoutTimer,
    stop_reason: Option<EtfTerm>,
    _marker: PhantomData<G>,
}

impl<G: GenServer> CoreRawGenServerDriver<G> {
    /// Spawns `G` on `substrate` (optionally registered under `name`), runs `G::init`
    /// and any `init_continue` chain, and arms `G::init_timeout` on `LocalTimerWheel`.
    ///
    /// # Errors
    ///
    /// Returns [`GenServerError`] if spawning, name registration, or `G::init` fails.
    pub fn spawn_on<S>(
        substrate: &mut S,
        name: Option<Atom>,
        init_args: EtfTerm,
    ) -> Result<Self, GenServerError<CoreSubstrateError>>
    where
        S: NodeSubstrate<Mailbox = CoreMailbox, Error = CoreSubstrateError>,
    {
        let opts = SpawnOptions {
            trap_exit: G::trap_exit(),
        };
        let (pid, mailbox) = match name {
            Some(reg_name) => substrate
                .spawn_local_named(reg_name, opts)
                .map_err(GenServerError::Substrate)?,
            None => substrate
                .spawn_local(opts)
                .map_err(GenServerError::Substrate)?,
        };

        let mut state = match G::init(init_args) {
            Ok(s) => s,
            Err(reason) => {
                substrate.terminate_local(&pid);
                return Err(GenServerError::InitFailed { reason });
            }
        };

        let mut timer = TimeoutTimer::new();
        let mut stop_reason = None;

        if let Some(mut cont) = G::init_continue(&state) {
            loop {
                match dispatch_continue::<G>(state, cont) {
                    ContinueApply::Done { state: next } => {
                        state = next;
                        break;
                    }
                    ContinueApply::Hibernate { state: next } => {
                        state = next;
                        break;
                    }
                    ContinueApply::Timeout {
                        state: next,
                        after_ms,
                    } => {
                        state = next;
                        timer.arm(substrate, &pid, after_ms);
                        break;
                    }
                    ContinueApply::Chain {
                        state: next,
                        cont: next_cont,
                    } => {
                        state = next;
                        cont = next_cont;
                    }
                    ContinueApply::Stop {
                        reason,
                        state: final_state,
                    } => {
                        G::terminate(reason.clone(), final_state);
                        let _ = substrate.exit(pid.clone(), reason.clone());
                        return Ok(Self {
                            pid,
                            mailbox,
                            state: None,
                            timer,
                            stop_reason: Some(reason),
                            _marker: PhantomData,
                        });
                    }
                }
            }
        } else if let Timeout::After { after_ms } = G::init_timeout(&state) {
            timer.arm(substrate, &pid, after_ms);
        }

        Ok(Self {
            pid,
            mailbox,
            state: Some(state),
            timer,
            stop_reason: stop_reason.take(),
            _marker: PhantomData,
        })
    }

    /// Returns the server's canonical [`ErlPid`].
    #[inline(always)]
    #[must_use]
    pub const fn pid(&self) -> &ErlPid {
        &self.pid
    }

    /// Returns `true` if the server is still running.
    #[inline(always)]
    #[must_use]
    pub const fn is_running(&self) -> bool {
        self.state.is_some()
    }

    /// Returns the server's stop reason once it has terminated.
    #[inline(always)]
    #[must_use]
    pub const fn stop_reason(&self) -> Option<&EtfTerm> {
        self.stop_reason.as_ref()
    }

    /// Borrows the current state when running.
    #[inline(always)]
    #[must_use]
    pub const fn state(&self) -> Option<&G::State> {
        self.state.as_ref()
    }

    /// Drains all queued messages in [`CoreMailbox`], dispatching callbacks and
    /// applying replies/timeouts over `substrate`. Returns the number of events processed.
    pub fn drain_turn<S>(&mut self, substrate: &mut S) -> usize
    where
        S: NodeSubstrate<Mailbox = CoreMailbox, Error = CoreSubstrateError>,
    {
        if self.state.is_none() {
            return 0;
        }
        if let Some(killed_reason) = self.mailbox.take_killed_reason() {
            if let Some(st) = self.state.take()
                && !matches!(&killed_reason, EtfTerm::Atom(a) if a.as_str() == "killed")
            {
                G::terminate(killed_reason.clone(), st);
            }
            self.stop_reason = Some(killed_reason);
            return 1;
        }

        let mut processed = 0usize;
        while let Some(raw_etf) = self.mailbox.try_recv() {
            let Some(cur_state) = self.state.take() else {
                break;
            };
            let ev = classify_mailbox_etf_event(raw_etf, G::trap_exit());
            let event = match self.timer.intercept(substrate, &self.pid, ev) {
                TimerVerdict::Deliver(boxed_ev) => *boxed_ev,
                TimerVerdict::Stale => {
                    self.state = Some(cur_state);
                    continue;
                }
            };
            processed += 1;
            let outcome = dispatch_event::<G>(event, cur_state);
            match apply_outcome(substrate, outcome) {
                ApplyResult::Continue(next) | ApplyResult::Hibernate(next) => {
                    self.state = Some(next);
                }
                ApplyResult::ContinueTimeout { state, after_ms } => {
                    self.timer.arm(substrate, &self.pid, after_ms);
                    self.state = Some(state);
                }
                ApplyResult::Stop { reason, state } => {
                    G::terminate(reason.clone(), state);
                    if matches!(&reason, EtfTerm::Atom(a) if a.as_str() == "normal") {
                        substrate.terminate_local(&self.pid);
                    } else {
                        let _ = substrate.exit(self.pid.clone(), reason.clone());
                    }
                    self.stop_reason = Some(reason);
                    break;
                }
                ApplyResult::StopWithReply {
                    envelope,
                    reply_term,
                    reason,
                    state,
                } => {
                    let term_res = catch_unwind(AssertUnwindSafe(|| {
                        G::terminate(reason.clone(), state);
                    }));
                    let _ = substrate.reply_gen_call(&envelope, reply_term);
                    let final_reason = if term_res.is_err() {
                        EtfTerm::Atom(Atom::known("rust_panic"))
                    } else {
                        reason
                    };
                    if matches!(&final_reason, EtfTerm::Atom(a) if a.as_str() == "normal") {
                        substrate.terminate_local(&self.pid);
                    } else {
                        let _ = substrate.exit(self.pid.clone(), final_reason.clone());
                    }
                    self.stop_reason = Some(final_reason);
                    break;
                }
            }
        }
        processed
    }
}
