#![forbid(unsafe_code)]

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
use dreamvm_core_heap::region::{HeapMut, RegionOwner};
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
    let from = owner.young_top;
    let mark = owner.young_mark();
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
        owner.rewind_young(mark);
        return Err(e);
    }
    let Some((mut word, overflow)) = out else {
        owner.rewind_young(mark);
        return Err(CoreEncodeError::SystemLimit);
    };
    if let Some(ov) = overflow {
        owner.absorb_overflow(ov, from, core::slice::from_mut(&mut word));
    }
    Ok(word)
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
    decode_nif_on_owner_with_arcs(owner, word, atoms, resources, node, None)
}

pub(crate) type VmDecodeArcs<'a> = (
    &'a Arc<AtomTable>,
    Option<&'a Arc<SharedColdResourceTable>>,
    Option<&'a Arc<dreamvm_core_word::NodeIdentityTable>>,
);

pub(crate) fn decode_nif_on_owner_with_arcs<T>(
    owner: &RegionOwner,
    word: RawWord,
    atoms: &AtomTable,
    resources: Option<&SharedColdResourceTable>,
    node: Option<LocalNode<'_>>,
    vm_arcs: Option<VmDecodeArcs<'_>>,
) -> Result<T, CoreDecodeError>
where
    T: for<'turn> NifBeamDecode<'turn>,
{
    decode_on_owner_with(owner, word, atoms, resources, node, vm_arcs, |dec, word| {
        T::decode_beam(dec, word)
    })
}

pub(crate) fn decode_on_owner_with<T>(
    owner: &RegionOwner,
    word: RawWord,
    atoms: &AtomTable,
    resources: Option<&SharedColdResourceTable>,
    node: Option<LocalNode<'_>>,
    vm_arcs: Option<VmDecodeArcs<'_>>,
    decode: impl for<'a, 'turn> FnOnce(
        &TurnDecoder<'a, 'turn>,
        dreamvm_core_word::BrandWord<'turn>,
    ) -> Result<T, CoreDecodeError>,
) -> Result<T, CoreDecodeError> {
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
            if let Some((atoms_arc, res_arc, nodes_arc)) = vm_arcs {
                dec = dec.with_vm_arcs(atoms_arc, res_arc, nodes_arc);
            }
            decode(&dec, bw)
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
    inner: &'a CoreNodeInner,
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

    /// Encodes `reply` and stages a deferred `$gen_call` response on this turn's
    /// outbound queue.
    ///
    /// Returning `Ok(())` acknowledges encoding and turn-local staging; the
    /// scheduler delivers staged replies after the callback returns. If the
    /// caller has neither a local PID nor a local reply-alias route, staging is
    /// a no-op (unlike OTP's `gen:reply/2`, which also routes remote PIDs).
    ///
    /// # Errors
    ///
    /// Returns `Err(Box::new((deferred, error)))` if `reply` fails `BeamEncode`,
    /// returning the unconsumed [`CoreDeferredReply`] so the caller may retry or drop it.
    pub fn reply_deferred<R: NifBeamEncode>(
        &mut self,
        deferred: CoreDeferredReply,
        reply: &R,
    ) -> Result<(), Box<(CoreDeferredReply, CoreEncodeError)>> {
        if let Err(err) = self.send_gen_reply(&deferred.from, reply) {
            return Err(Box::new((deferred, err)));
        }
        Ok(())
    }

    pub(crate) fn send_gen_reply<R: NifBeamEncode>(
        &mut self,
        from: &GenCallFrom,
        reply: &R,
    ) -> Result<(), CoreEncodeError> {
        let reply_w = self.inner.encode_on(reply, self.heap)?;
        from.push_reply(self.heap, reply_w, self.outbound, self.alias_outbound);
        Ok(())
    }

    /// Encodes, detaches, and stages a `BeamEncode` message to `target_pid` in
    /// this turn's outbound list.
    ///
    /// Returning `Ok(())` acknowledges construction and turn-local staging; the
    /// scheduler delivers staged messages after the callback returns.
    pub fn send<M: NifBeamEncode>(
        &mut self,
        target_pid: RawWord,
        msg: &M,
    ) -> Result<(), CoreEncodeError> {
        let w = self.inner.encode_on(msg, self.heap)?;
        let det = DetachedTerm::from_owner(self.heap, w);
        self.outbound.push((target_pid, det));
        Ok(())
    }

    /// Decodes an arbitrary info `RawWord` from the service's heap, preserving
    /// the VM's atom, resource, and node tables for retained terms such as
    /// [`OwnedTerm`](dreamvm_nif::core_codec::OwnedTerm).
    pub fn decode_info<T>(&self, word: RawWord) -> Result<T, CoreDecodeError>
    where
        T: for<'turn> NifBeamDecode<'turn>,
    {
        self.inner.decode_on(self.heap, word)
    }

    /// Schedules a same-pid `.beam` `M:F(Args)` call via `ParkedNativeActivation`!
    pub fn request_apply_beam<A: NifBeamEncode>(
        &mut self,
        mod_name: &str,
        fun_name: &str,
        args: &[A],
        catch_exceptions: bool,
    ) -> Result<(), CoreEncodeError> {
        let mut raw_args = Vec::with_capacity(args.len());
        for a in args {
            raw_args.push(self.inner.encode_on(a, self.heap)?);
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
    ///
    /// `msg` is a turn-local `RawWord` valid only for the duration of this
    /// callback; call [`CoreServiceCtx::decode_info`] to decode or retain it as
    /// an [`OwnedTerm`](dreamvm_nif::core_codec::OwnedTerm). The adapter also
    /// routes messages here when a `$gen_call` or `$gen_cast` envelope has an
    /// unrecognized shape or fails to decode as `Self::CallReq` / `Self::CastMsg`.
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
        let scope_owner = owner.clone();
        let mut init_ctx = CoreServiceInitCtx::new(pid, owner.clone(), &self.inner.atoms);
        dreamvm_resources::core_resource::with_core_resource_owner(scope_owner, || {
            self.state.init(&mut init_ctx)
        })?;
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

enum ServiceStopReason {
    Atom(u32),
    Panic(Box<dyn std::any::Any + Send>),
    ReplyEncodeError(CoreEncodeError),
}

fn reply_encode_exit_reason(
    heap: &mut RegionOwner,
    atoms: &AtomTable,
    err: &CoreEncodeError,
) -> DetachedTerm {
    let tag = RawWord::atom(atoms.intern("reply_encode_error"));
    let msg_bytes = err.to_string().into_bytes();
    let from = heap.young_top;
    let (mut bin_w, overflow) = heap
        .with_heap_mut(|h| dreamvm_core_heap::binary::alloc_binary_raw(h, &msg_bytes))
        .unwrap_or((RawWord::nil(), None));
    if let Some(ov) = overflow {
        heap.absorb_overflow(ov, from, core::slice::from_mut(&mut bin_w));
    }
    heap.reserve_young(3);
    let idx = heap.young_top;
    heap.young[idx] = RawWord::tuple_header(2);
    heap.young[idx + 1] = tag;
    heap.young[idx + 2] = bin_w;
    heap.young_top = idx + 3;
    let tup = RawWord::direct(TAG_TUPLE, dreamvm_core_word::SPACE_YOUNG, idx);
    DetachedTerm::from_owner(heap, tup)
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
        let scope_owner = self.owner_for(self_pid).clone();
        dreamvm_resources::core_resource::with_core_resource_owner(scope_owner, || {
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
                    let dec = TurnDecoder::new(read, &atoms, &scratch)
                        .with_shared_cold_table(&resources)
                        .with_local_node(&self.inner.node_atom, self.inner.creation())
                        .with_node_table(&self.inner.nodes)
                        .with_vm_arcs(&atoms, Some(&resources), Some(&self.inner.nodes));
                    if arity == 3
                        && tag_atom == Some(atom_gen_call)
                        && let Some(from_bw) = read.tuple_element_1based(bw, 2)
                        && read.tuple_arity(from_bw) == Some(2)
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

            let owner_ref = self
                .cached_owner
                .as_ref()
                .expect("cached_owner initialized");
            let mut pending_apply = None;
            let mut ctx = CoreServiceCtx {
                self_pid,
                resource_owner: owner_ref,
                inner: &self.inner,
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
            let stop: Option<ServiceStopReason> = match parsed {
                Parsed::Call(client, tag, req) => {
                    let from = GenCallFrom::detach(ctx.heap, client, tag);
                    match self.state.handle_call(from.clone(), req, &mut ctx) {
                        CoreCallReply::Reply(rep) => match ctx.send_gen_reply(&from, &rep) {
                            Ok(()) => None,
                            Err(err) => {
                                match terminate_caught(&mut self.state, atoms, "reply_encode_error")
                                {
                                    Ok(_) => Some(ServiceStopReason::ReplyEncodeError(err)),
                                    Err(payload) => Some(ServiceStopReason::Panic(payload)),
                                }
                            }
                        },
                        CoreCallReply::Defer => None,
                        CoreCallReply::Stop { reason, reply } => {
                            let stopped = terminate_caught(&mut self.state, atoms, &reason);
                            let reply_err = reply
                                .as_ref()
                                .and_then(|rep| ctx.send_gen_reply(&from, rep).err());
                            Some(match (stopped, reply_err) {
                                (Err(payload), _) => ServiceStopReason::Panic(payload),
                                (Ok(_), Some(err)) => ServiceStopReason::ReplyEncodeError(err),
                                (Ok(reason_atom), None) => ServiceStopReason::Atom(reason_atom),
                            })
                        }
                    }
                }
                Parsed::Cast(cmsg) => match self.state.handle_cast(cmsg, &mut ctx) {
                    CoreCastAction::Continue => None,
                    CoreCastAction::Stop { reason } => {
                        Some(match terminate_caught(&mut self.state, atoms, &reason) {
                            Ok(atom) => ServiceStopReason::Atom(atom),
                            Err(payload) => ServiceStopReason::Panic(payload),
                        })
                    }
                },
                Parsed::Info => match self.state.handle_info(msg, &mut ctx) {
                    CoreCastAction::Continue => None,
                    CoreCastAction::Stop { reason } => {
                        Some(match terminate_caught(&mut self.state, atoms, &reason) {
                            Ok(atom) => ServiceStopReason::Atom(atom),
                            Err(payload) => ServiceStopReason::Panic(payload),
                        })
                    }
                },
            };

            match stop {
                Some(ServiceStopReason::Atom(reason_atom)) => {
                    ServiceTurnStep::stop_atom(reason_atom)
                }
                Some(ServiceStopReason::Panic(payload)) => ServiceTurnStep::Stop {
                    reason: rust_panic_exit_reason(heap, atoms, &*payload),
                },
                Some(ServiceStopReason::ReplyEncodeError(err)) => ServiceTurnStep::Stop {
                    reason: reply_encode_exit_reason(heap, atoms, &err),
                },
                None => match pending_apply {
                    Some((mod_name, fun_name, args, catch_exceptions)) => {
                        ServiceTurnStep::ApplyBeam {
                            mod_name,
                            fun_name,
                            args,
                            catch_exceptions,
                        }
                    }
                    None => ServiceTurnStep::YieldMore,
                },
            }
        })
    }

    fn resume_after_apply(
        &mut self,
        self_pid: RawWord,
        outcome: BoundaryOutcome,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> ServiceTurnStep {
        let scope_owner = self.owner_for(self_pid).clone();
        dreamvm_resources::core_resource::with_core_resource_owner(scope_owner, || {
            let owner_ref = self
                .cached_owner
                .as_ref()
                .expect("cached_owner initialized");
            let mut pending_apply = None;
            let mut ctx = CoreServiceCtx {
                self_pid,
                resource_owner: owner_ref,
                inner: &self.inner,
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
        })
    }
}
