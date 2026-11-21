//! The typed OTP `gen_server` driver (`CoreTypedService`) over
//! `dreamvm-core-actor`'s `ServiceHomeObj` and
//! `dreamvm_nif::core_codec::{BeamEncode, BeamDecode}`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use dreamvm_core_actor::{
    BoundaryOutcome, DetachedTerm, GenCallFrom, ServiceHomeObj, ServiceTurnStep,
    rust_panic_exit_reason,
};
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::region::{HeapMut, RegionOwner, ensure_proc_vec_space};
use dreamvm_core_word::{
    AtomTable, HDR_SUBTAG_MASK, HDR_TUPLE, NodeIdentityTable, RawWord, TAG_TUPLE,
};
use dreamvm_nif::core_codec::{
    BeamDecode as NifBeamDecode, BeamEncode as NifBeamEncode, CoreDecodeError, CoreEncodeError,
    HeapMutSink, TurnByteScratch, TurnDecoder,
};
use dreamvm_resources::core_resource::{CorePid, CoreResourceOwner};
use erly_symbols::Atom;

use crate::core_host::homes::CoreNodeInner;

/// A VM's node name, creation and node table. The codec needs them to write
/// the VM's own pids, ports and references as local terms; without them a
/// local pid would not round-trip as a pid.
#[derive(Clone, Copy)]
pub(crate) struct LocalNode<'a> {
    pub(crate) nodes: &'a NodeIdentityTable,
    pub(crate) name: &'a Atom,
    pub(crate) creation: u32,
}

/// Encodes `val` directly onto `heap` via `dreamvm_nif::core_codec::BeamEncode`.
/// `node` is the VM's identity; `None` only outside a VM node.
pub(crate) fn encode_nif_on_owner<T: NifBeamEncode>(
    val: &T,
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    resources: Option<&SharedColdResourceTable>,
    node: Option<LocalNode<'_>>,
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
        if let Some(node) = node {
            sink = sink
                .with_local_node(node.name.as_str(), node.creation)
                .with_node_table(node.nodes);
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
            if let Some(node) = node {
                sink = sink
                    .with_local_node(node.name.as_str(), node.creation)
                    .with_node_table(node.nodes);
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
/// Decodes `word` on `owner`. `node` is the VM's identity, so its own pids,
/// ports and references read back as this node's; `None` only outside a VM.
pub(crate) fn decode_nif_on_owner<T>(
    owner: &RegionOwner,
    word: RawWord,
    atoms: &AtomTable,
    resources: Option<&SharedColdResourceTable>,
    node: Option<LocalNode<'_>>,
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
            if let Some(node) = node {
                dec = dec
                    .with_local_node(node.name, node.creation)
                    .with_node_table(node.nodes);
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

    /// Returns the caller's pid word when the caller is a local process.
    #[inline(always)]
    #[must_use]
    pub fn caller_raw_pid(&self) -> Option<RawWord> {
        self.from.client_pid()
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
    node: LocalNode<'a>,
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
        self.send_gen_reply(&deferred.from, reply)
    }

    pub(crate) fn send_gen_reply<R: NifBeamEncode>(
        &mut self,
        from: &GenCallFrom,
        reply: &R,
    ) -> Result<(), CoreEncodeError> {
        let reply_w = encode_nif_on_owner(
            reply,
            self.heap,
            self.atoms,
            Some(self.resources),
            Some(self.node),
        )?;
        from.push_reply(self.heap, reply_w, self.outbound, self.alias_outbound);
        Ok(())
    }

    /// Sends a `BeamEncode` message to `target_pid`.
    pub fn send<M: NifBeamEncode>(
        &mut self,
        target_pid: RawWord,
        msg: &M,
    ) -> Result<(), CoreEncodeError> {
        let w = encode_nif_on_owner(
            msg,
            self.heap,
            self.atoms,
            Some(self.resources),
            Some(self.node),
        )?;
        let det = DetachedTerm::from_owner(self.heap, w);
        self.outbound.push((target_pid, det));
        Ok(())
    }

    /// Decodes an arbitrary info `RawWord` from the service's heap.
    pub fn decode_info<T>(&self, word: RawWord) -> Result<T, CoreDecodeError>
    where
        T: for<'turn> NifBeamDecode<'turn>,
    {
        decode_nif_on_owner(
            self.heap,
            word,
            self.atoms,
            Some(self.resources),
            Some(self.node),
        )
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
                Some(self.node),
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
    inner: Arc<CoreNodeInner>,
    cached_owner: Option<CoreResourceOwner>,
}

impl<S: CoreTypedService> CoreTypedServiceAdapter<S> {
    pub(crate) const fn new(state: S, inner: Arc<CoreNodeInner>) -> Self {
        Self {
            state,
            inner,
            cached_owner: None,
        }
    }

    pub(crate) fn run_init(&mut self, pid: RawWord) -> Result<(), String> {
        let core_pid = CorePid::from_raw(pid).unwrap_or_else(|| CorePid::new(0, 1));
        let owner = self.inner.owners.owner_for(core_pid);
        let mut init_ctx = CoreServiceInitCtx::new(pid, owner.clone(), &self.inner.atoms);
        self.state.init(&mut init_ctx)?;
        self.cached_owner = Some(owner);
        Ok(())
    }

    fn owner_for(&mut self, pid: RawWord) -> &CoreResourceOwner {
        if self.cached_owner.is_none() {
            let core_pid = CorePid::from_raw(pid).unwrap_or_else(|| CorePid::new(0, 1));
            self.cached_owner = Some(self.inner.owners.owner_for(core_pid));
        }
        self.cached_owner.as_ref().expect("cached_owner populated")
    }
}

/// Runs `terminate`; `Ok` carries the stop reason atom, `Err` a panic payload.
fn terminate_caught<S: CoreTypedService>(
    state: &mut S,
    atoms: &AtomTable,
    reason: &str,
) -> Result<u32, Box<dyn std::any::Any + Send>> {
    catch_unwind(AssertUnwindSafe(|| state.terminate(reason))).map(|()| atoms.intern(reason))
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
            Call(RawWord, RawWord, Req),
            Cast(Cast),
            Info,
        }
        let atoms = Arc::clone(&self.inner.atoms);
        let resources = Arc::clone(&self.inner.resources);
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
                    return Parsed::Call(client_bw.raw(), tag_bw.raw(), decoded_req);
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
            atoms: &self.inner.atoms,
            resources: &self.inner.resources,
            node: self.inner.local_node(),
            heap: &mut *heap,
            outbound,
            alias_outbound,
            pending_apply: &mut pending_apply,
            last_apply_outcome: None,
        };

        // A panicking callback unwinds to the scheduler turn, which exits this
        // process with `{rust_panic, Message}`. A panicking `terminate` still
        // replies first, as gen_server's `after reply(From, Reply)` does.
        let atoms = &self.inner.atoms;
        let stop = match parsed {
            Parsed::Call(client, tag, req) => {
                let from = GenCallFrom::detach(ctx.heap, client, tag);
                match self.state.handle_call(from.clone(), req, &mut ctx) {
                    CoreCallReply::Reply(rep) => {
                        let _ = ctx.send_gen_reply(&from, &rep);
                        None
                    }
                    CoreCallReply::Defer => None,
                    CoreCallReply::Stop { reason, reply } => {
                        let stopped = terminate_caught(&mut self.state, atoms, &reason);
                        if let Some(rep) = reply {
                            let _ = ctx.send_gen_reply(&from, &rep);
                        }
                        Some(stopped)
                    }
                }
            }
            Parsed::Cast(cmsg) => match self.state.handle_cast(cmsg, &mut ctx) {
                CoreCastAction::Continue => None,
                CoreCastAction::Stop { reason } => {
                    Some(terminate_caught(&mut self.state, atoms, &reason))
                }
            },
            Parsed::Info => match self.state.handle_info(msg, &mut ctx) {
                CoreCastAction::Continue => None,
                CoreCastAction::Stop { reason } => {
                    Some(terminate_caught(&mut self.state, atoms, &reason))
                }
            },
        };

        match stop {
            Some(Ok(reason_atom)) => ServiceTurnStep::stop_atom(reason_atom),
            Some(Err(payload)) => ServiceTurnStep::Stop {
                reason: rust_panic_exit_reason(heap, atoms, &*payload),
            },
            None => match pending_apply {
                Some((mod_name, fun_name, args, catch_exceptions)) => ServiceTurnStep::ApplyBeam {
                    mod_name,
                    fun_name,
                    args,
                    catch_exceptions,
                },
                None => ServiceTurnStep::YieldMore,
            },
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
            atoms: &self.inner.atoms,
            resources: &self.inner.resources,
            node: self.inner.local_node(),
            heap,
            outbound,
            alias_outbound,
            pending_apply: &mut pending_apply,
            last_apply_outcome: Some(outcome.clone()),
        };
        self.state.on_apply_complete(outcome, &mut ctx);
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
