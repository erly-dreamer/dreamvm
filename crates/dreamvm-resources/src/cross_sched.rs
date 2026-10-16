//! Cross-scheduler signal transport: [`CrossSchedSignal`] and its MPSC
//! [`Channel`].
//!
//! ProcessState and the resident Store are per-scheduler. Scheduler A owns the
//! state and residents for the VM-bound pids *it* runs. A send or signal
//! targeting a pid owned by scheduler B cannot reach those authorities
//! directly. The mechanism is a per-scheduler MPSC inbox carrying
//! [`CrossSchedSignal`] values to the owning scheduler, drained at slot
//! boundaries. The scheduler set supplies the residency-aware routing policy,
//! including static initial-placement overrides.
//!
//! # Placement
//!
//! This crate is the lowest shared home of the signal producers and the owning
//! scheduler. Transport values contain only in-VM identity types and detached
//! terms, so this module introduces no upward dependency. Locating the transport
//! here also makes it amenable to loom model checking: the scheduler crate pulls
//! in `tokio::net` transitively, which is absent under `cfg(loom)`, while this
//! crate has no Tokio dependency. `dreamvm-sched` re-exports
//! `CrossSchedSignal` and `Channel` so callers see one scheduler-facing routing
//! surface.
//!
//! # Sans-IO
//!
//! `std::sync::Mutex` and `Arc` only under the normal build, loom's
//! model-checked equivalents under `cfg(loom)`. No Tokio, no `.await`.

use dreamvm_term::{AtomIndex, Pid, Ref};
use dreamvm_term::{
    DetachedTerm, OwnedTerm, Port, PreparedTermBuildPlan, RegionSetTermBuildRejection, ResourceRef,
};
use erly_symbols::Atom;

#[cfg(not(loom))]
use std::sync::{
    Arc, Mutex, MutexGuard, RwLock, RwLockWriteGuard,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

// Under `cfg(loom)` the `Mutex`/`Arc`/`RwLock`/atomics are loom's model-checked
// equivalents so the loom harness explores every lock/unlock interleaving. The
// production build uses `std::sync`. Mirrors `crate::socket_delivery`'s loom
// pattern.
#[cfg(loom)]
use loom::sync::{
    Arc, Mutex, MutexGuard, RwLock, RwLockWriteGuard,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

/// Exact identity of one original normal-scheduler online operation.
///
/// This observation contains no result, count, requester, or execution owner.
/// The original scheduler operation and stopped call retain their own custody.
#[derive(Clone, Debug)]
pub struct SchedulerOnlineOperationIdentity(Arc<()>);

impl Default for SchedulerOnlineOperationIdentity {
    fn default() -> Self {
        Self::new()
    }
}

impl SchedulerOnlineOperationIdentity {
    /// Mint the identity before publishing the original operation.
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(()))
    }

    /// Compare observations of the same original operation.
    #[must_use]
    pub fn same_operation(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// The seq_trace message-token a cross-scheduler [`CrossSchedSignal::Send`]
/// carries.
///
/// OTP models a message's token (`ERL_MESSAGE_TOKEN`) as one of three states:
/// `am_undefined` preserves the receiver's active token, `NIL` resets it to
/// `[]`, and a live 5-tuple installs the carried token. OTP's `remove_message`
/// branches on that state. `dreamvm-process`'s `MsgToken` is the runtime form of
/// those three states.
///
/// This enum is the transport projection of that three-state token, so the
/// cross-scheduler envelope can carry it without depending on the process
/// layer's `MsgToken`. It mirrors the established idiom where
/// [`CrossSchedSignal::Exit`] carries a detached reason and the drain converts
/// it to the process layer's `ExitReason`: `dreamvm-process` converts
/// `MsgToken` to and from `StagedToken` at the process boundary. In the default
/// build, `Install` carries the canonical 5-tuple wire term used by
/// `DOP_SEND_TT` in detached storage. The selected build carries the label as
/// an immutable owner plus typed scalar token metadata.
#[derive(Debug, Clone)]
pub enum StagedToken {
    /// `am_undefined`: preserve the receiver's active token on receive. The
    /// system-delivery default.
    Preserve,
    /// `NIL`: reset the receiver's active token to `[]` on receive. Used by a
    /// tokenless user send (`!` / `erlang:send`) crossing the scheduler seam.
    Reset,
    /// A live token: install it and emit the RECEIVE event on receive.
    ///
    /// The default payload is the detached canonical
    /// `{Flags, Label, Serial, Sender, LastCnt}` wire term. The selected payload
    /// is `OwnedSeqTraceToken`.
    Install(OwnedSeqTraceToken),
    /// A selected inbound distribution token whose label remains a compiled
    /// ETF recipe until the destination publication transaction.
    InstallEtf(SelectedEtfSeqTraceToken),
}

impl StagedToken {
    /// Compile-time ownership contract for a transported sequence token.
    #[doc(hidden)]
    pub fn assert_detached_root_contract(&self) {
        match self {
            Self::Preserve | Self::Reset => {}
            Self::Install(token) => {
                let _: &OwnedSeqTraceToken = token;
            }
            Self::InstallEtf(token) => {
                let _: &SelectedEtfSeqTraceToken = token;
            }
        }
    }
}

/// Typed selected sequence-trace token with a compiled inbound ETF label.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct SelectedEtfSeqTraceToken {
    label: Arc<dreamvm_etf::SelectedEtfTermBuildRecipe>,
    serial_prev: i64,
    serial_curr: i64,
    send: bool,
    recv: bool,
    print: bool,
    timestamp: bool,
    monotonic_timestamp: bool,
    strict_monotonic_timestamp: bool,
    sender: Option<Pid>,
}

/// Selected inbound distribution exit reason before destination materialization.
///
/// The OTP sentinel reasons remain rootless. Every other reason retains one
/// immutable compiled ETF recipe until the destination process supplies its
/// complete root inventory. This carrier contains no term owner, execution
/// word, or destination authority.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub enum SelectedEtfExitReason {
    /// The canonical `normal` exit reason.
    Normal,
    /// The canonical `kill` exit reason.
    Kill,
    /// The canonical distribution node-loss reason.
    Noconnection,
    /// An arbitrary reason compiled from the distribution payload.
    Abnormal(Arc<dreamvm_etf::SelectedEtfTermBuildRecipe>),
}

impl SelectedEtfExitReason {
    /// Retain one arbitrary compiled reason.
    #[doc(hidden)]
    pub fn abnormal(recipe: dreamvm_etf::SelectedEtfTermBuildRecipe) -> Self {
        Self::Abnormal(Arc::new(recipe))
    }

    /// Consume the carrier without exposing any recipe-internal storage.
    #[doc(hidden)]
    pub fn into_recipe(self) -> Option<Arc<dreamvm_etf::SelectedEtfTermBuildRecipe>> {
        match self {
            Self::Normal | Self::Kill | Self::Noconnection => None,
            Self::Abnormal(recipe) => Some(recipe),
        }
    }

    /// Whether this carrier is the canonical `normal` sentinel.
    #[must_use]
    #[doc(hidden)]
    pub const fn is_normal(&self) -> bool {
        matches!(self, Self::Normal)
    }

    /// Whether this carrier is the canonical `kill` sentinel.
    #[must_use]
    #[doc(hidden)]
    pub const fn is_kill(&self) -> bool {
        matches!(self, Self::Kill)
    }

    /// Whether this carrier is the rootless distribution node-loss reason.
    #[must_use]
    #[doc(hidden)]
    pub const fn is_noconnection(&self) -> bool {
        matches!(self, Self::Noconnection)
    }
}

/// Complete selected inbound exit payload retained at the distribution FIFO.
///
/// A `_TT` opcode carries one typed token whose label remains compiled beside
/// the reason. A plain opcode carries no token. The scheduler consumes both in
/// one destination-owned transaction before publishing the exit signal.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct SelectedEtfExitEnvelope {
    reason: SelectedEtfExitReason,
    trace_token: Option<SelectedEtfSeqTraceToken>,
}

impl SelectedEtfExitEnvelope {
    /// Seal one decoded exit reason and optional typed sequence token.
    #[doc(hidden)]
    pub fn new(
        reason: SelectedEtfExitReason,
        trace_token: Option<SelectedEtfSeqTraceToken>,
    ) -> Self {
        Self {
            reason,
            trace_token,
        }
    }

    /// Consume the envelope into its purpose-qualified carriers.
    #[doc(hidden)]
    pub fn into_parts(self) -> (SelectedEtfExitReason, Option<SelectedEtfSeqTraceToken>) {
        (self.reason, self.trace_token)
    }

    /// Borrow the reason for sentinel inspection without exposing its recipe.
    #[must_use]
    #[doc(hidden)]
    pub const fn reason(&self) -> &SelectedEtfExitReason {
        &self.reason
    }

    /// Whether the wire opcode carried a structurally valid sequence token.
    #[must_use]
    #[doc(hidden)]
    pub const fn has_trace_token(&self) -> bool {
        self.trace_token.is_some()
    }
}

impl SelectedEtfSeqTraceToken {
    /// Seal one decoded distribution token without constructing a term owner.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn new(
        label: Arc<dreamvm_etf::SelectedEtfTermBuildRecipe>,
        serial_prev: i64,
        serial_curr: i64,
        send: bool,
        recv: bool,
        print: bool,
        timestamp: bool,
        monotonic_timestamp: bool,
        strict_monotonic_timestamp: bool,
        sender: Option<Pid>,
    ) -> Self {
        Self {
            label,
            serial_prev,
            serial_curr,
            send,
            recv,
            print,
            timestamp,
            monotonic_timestamp,
            strict_monotonic_timestamp,
            sender,
        }
    }

    /// Consume the token into its compiled label and scalar metadata.
    #[allow(clippy::type_complexity)]
    #[doc(hidden)]
    pub fn into_parts(
        self,
    ) -> (
        Arc<dreamvm_etf::SelectedEtfTermBuildRecipe>,
        i64,
        i64,
        bool,
        bool,
        bool,
        bool,
        bool,
        bool,
        Option<Pid>,
    ) {
        (
            self.label,
            self.serial_prev,
            self.serial_curr,
            self.send,
            self.recv,
            self.print,
            self.timestamp,
            self.monotonic_timestamp,
            self.strict_monotonic_timestamp,
            self.sender,
        )
    }

    fn assert_recipe_contract(&self) {
        let _: &Arc<dreamvm_etf::SelectedEtfTermBuildRecipe> = &self.label;
    }
}

/// Typed selected sequence-trace token retained outside a process owner.
///
/// The arbitrary label owns its immutable term graph. Every other field is
/// identity or scalar metadata from OTP's five-field token. This transport
/// value exposes no `Term`, execution word, fragment coordinate, or raw owner
/// projection.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct OwnedSeqTraceToken {
    label: OwnedTerm,
    serial_prev: i64,
    serial_curr: i64,
    send: bool,
    recv: bool,
    print: bool,
    timestamp: bool,
    monotonic_timestamp: bool,
    strict_monotonic_timestamp: bool,
    sender: Option<Pid>,
}

impl OwnedSeqTraceToken {
    /// Construct one complete owned transport token.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn new(
        label: OwnedTerm,
        serial_prev: i64,
        serial_curr: i64,
        send: bool,
        recv: bool,
        print: bool,
        timestamp: bool,
        monotonic_timestamp: bool,
        strict_monotonic_timestamp: bool,
        sender: Option<Pid>,
    ) -> Self {
        Self {
            label,
            serial_prev,
            serial_curr,
            send,
            recv,
            print,
            timestamp,
            monotonic_timestamp,
            strict_monotonic_timestamp,
            sender,
        }
    }

    /// Borrow the immutable owned label without projecting its representation.
    #[doc(hidden)]
    pub const fn label(&self) -> &OwnedTerm {
        &self.label
    }

    /// Consume the token into its owned label and typed scalar metadata.
    #[doc(hidden)]
    #[allow(clippy::type_complexity)]
    pub fn into_parts(
        self,
    ) -> (
        OwnedTerm,
        i64,
        i64,
        bool,
        bool,
        bool,
        bool,
        bool,
        bool,
        Option<Pid>,
    ) {
        (
            self.label,
            self.serial_prev,
            self.serial_curr,
            self.send,
            self.recv,
            self.print,
            self.timestamp,
            self.monotonic_timestamp,
            self.strict_monotonic_timestamp,
            self.sender,
        )
    }

    fn assert_owned_root_contract(&self) {
        let Self {
            label,
            serial_prev,
            serial_curr,
            send,
            recv,
            print,
            timestamp,
            monotonic_timestamp,
            strict_monotonic_timestamp,
            sender,
        } = self;
        let _: &OwnedTerm = label;
        let _: &i64 = serial_prev;
        let _: &i64 = serial_curr;
        let _: &bool = send;
        let _: &bool = recv;
        let _: &bool = print;
        let _: &bool = timestamp;
        let _: &bool = monotonic_timestamp;
        let _: &bool = strict_monotonic_timestamp;
        let _: &Option<Pid> = sender;
    }
}

/// A socket-registry lifecycle transition built in the destination owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum SocketRegistryAction {
    Add,
    Delete,
}

/// One modern socket readiness notification built in the destination owner.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub enum SocketSelectEvent {
    Select { handle: Ref },
    Abort { handle: Ref, reason: Atom },
}

/// The result leg of a classic `{inet_async, ...}` accept completion.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub enum InetAsyncResult {
    Accepted(ResourceRef),
    Error(Atom),
}

/// Closed native-message build recipes crossing into a resident mailbox.
///
/// Every variant carries only canonical identities and host-side metadata.
/// No execution word, detached `Term`, heap coordinate, or owner projection
/// can leave the producer. The scheduler consumes the recipe only after it
/// has entered the destination process's complete publication transaction.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub enum OwnedMessageBuildRecipe {
    SocketRegistry {
        action: SocketRegistryAction,
        socket: Ref,
    },
    SocketSelect {
        socket: Ref,
        event: SocketSelectEvent,
    },
    InetAsync {
        listener: ResourceRef,
        reference: i64,
        result: InetAsyncResult,
    },
    /// One `prim_tty` readiness edge delivered to its exact reader. OTP's
    /// enif_select carries argv[1] unchanged, including a non-reference term.
    PrimTtySelect {
        tty: ResourceRef,
        reader_token: OwnedTerm,
    },
}

// Source protocol names contain no VM-local indices or destination authority.
// Keep backing local to each preparing thread to avoid a shared clone counter.
mod native_recipe_atoms {
    macro_rules! define_atom {
        ($name:ident, $bytes:literal) => {
            pub(super) fn $name() -> erly_symbols::Atom {
                std::thread_local! {
                    static VALUE: erly_symbols::Atom =
                        super::OwnedMessageBuildRecipe::atom($bytes);
                }
                VALUE.try_with(Clone::clone).unwrap_or_else(|_| {
                    // A caller's earlier TLS destructor may prepare after
                    // this cache has already been retired.
                    super::OwnedMessageBuildRecipe::atom($bytes)
                })
            }
        };
    }
    define_atom!(socket, b"$socket");
    define_atom!(add, b"add");
    define_atom!(delete, b"del");
    define_atom!(select, b"select");
    define_atom!(abort, b"abort");
    define_atom!(inet_async, b"inet_async");
    define_atom!(ok, b"ok");
    define_atom!(error, b"error");
    define_atom!(ready_input, b"ready_input");
}

impl OwnedMessageBuildRecipe {
    fn atom(name: &[u8]) -> Atom {
        Atom::from_utf8(name).expect("native message recipe atom is valid UTF-8")
    }

    /// Prepare a destination build with any source-free owned input roles.
    ///
    /// `prim_tty` may receive an arbitrary BEAM token in argv[1]. Its token
    /// remains an exact owned role until the destination imports it alongside
    /// the `{select, TTY, Token, ready_input}` tuple build. Other recipes have
    /// no owned roles and use the ordinary rootless plan.
    ///
    /// # Errors
    ///
    /// Returns a build rejection before publishing a mailbox value when the
    /// plan or owned-role vector cannot be prepared.
    pub fn prepare_plan_with_owned(
        self,
    ) -> Result<(PreparedTermBuildPlan, Option<Vec<OwnedTerm>>), RegionSetTermBuildRejection> {
        match self {
            Self::PrimTtySelect { tty, reader_token } => {
                let plan = PreparedTermBuildPlan::build(1, move |builder, roots| {
                    let tag = builder.atom(native_recipe_atoms::select())?;
                    let tty = builder.resource(tty)?;
                    let reader_token = builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let ready_input = builder.atom(native_recipe_atoms::ready_input())?;
                    let result = builder.tuple(&[tag, tty, reader_token, ready_input])?;
                    builder.select_result(result)
                })?;
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(1)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                owned.push(reader_token);
                Ok((plan, Some(owned)))
            }
            other => other.prepare_plan().map(|plan| (plan, None)),
        }
    }

    /// Materialize this host DTO as one destination-scoped semantic plan.
    #[doc(hidden)]
    pub fn prepare_plan(self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let result = match self {
                Self::SocketRegistry { action, socket } => {
                    let marker = builder.atom(native_recipe_atoms::socket())?;
                    let action = builder.atom(match action {
                        SocketRegistryAction::Add => native_recipe_atoms::add(),
                        SocketRegistryAction::Delete => native_recipe_atoms::delete(),
                    })?;
                    let socket = builder.reference(socket)?;
                    let handle = builder.tuple(&[marker, socket])?;
                    builder.tuple(&[marker, action, handle])?
                }
                Self::SocketSelect { socket, event } => {
                    let marker = builder.atom(native_recipe_atoms::socket())?;
                    let socket = builder.reference(socket)?;
                    let socket = builder.tuple(&[marker, socket])?;
                    let (tag, info) = match event {
                        SocketSelectEvent::Select { handle } => {
                            let tag = builder.atom(native_recipe_atoms::select())?;
                            let handle = builder.reference(handle)?;
                            (tag, handle)
                        }
                        SocketSelectEvent::Abort { handle, reason } => {
                            let tag = builder.atom(native_recipe_atoms::abort())?;
                            let handle = builder.reference(handle)?;
                            let reason = builder.atom(reason)?;
                            let info = builder.tuple(&[handle, reason])?;
                            (tag, info)
                        }
                    };
                    builder.tuple(&[marker, socket, tag, info])?
                }
                Self::InetAsync {
                    listener,
                    reference,
                    result,
                } => {
                    let tag = builder.atom(native_recipe_atoms::inet_async())?;
                    let listener = builder.resource(listener)?;
                    let reference = builder.small(reference)?;
                    let (status, value) = match result {
                        InetAsyncResult::Accepted(socket) => {
                            let status = builder.atom(native_recipe_atoms::ok())?;
                            let socket = builder.resource(socket)?;
                            (status, socket)
                        }
                        InetAsyncResult::Error(reason) => {
                            let status = builder.atom(native_recipe_atoms::error())?;
                            let reason = builder.atom(reason)?;
                            (status, reason)
                        }
                    };
                    let result = builder.tuple(&[status, value])?;
                    builder.tuple(&[tag, listener, reference, result])?
                }
                Self::PrimTtySelect { .. } => {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
            };
            builder.select_result(result)
        })
    }
}

/// Selected message graph or recipe retained between runtime owners.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub enum OwnedMessagePayload {
    Owned(OwnedTerm),
    Recipe(Arc<OwnedMessageBuildRecipe>),
    /// Structurally validated inbound ETF compiled outside the scheduler.
    Etf(Arc<dreamvm_etf::SelectedEtfTermBuildRecipe>),
}

/// Source identity carried by one selected message to its receiver.
///
/// This is OTP's `ERL_MESSAGE_FROM` identity at receiver admission. A local
/// sender contributes its PID, distribution contributes its peer node atom,
/// and a port may contribute its port identity. Match-spec evaluation must
/// preserve the variant rather than infer an origin from the destination.
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedMessageFrom {
    Process(Pid),
    Atom(Atom),
    Port(Port),
}

/// Selected message graph and metadata retained between runtime owners.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct OwnedMessageEnvelope {
    payload: OwnedMessagePayload,
    token: StagedToken,
    priority: bool,
    from: SelectedMessageFrom,
}

impl OwnedMessageEnvelope {
    /// Retain one complete message until its destination owner imports it.
    #[doc(hidden)]
    pub fn new(
        payload: OwnedTerm,
        token: StagedToken,
        priority: bool,
        from: SelectedMessageFrom,
    ) -> Self {
        Self {
            payload: OwnedMessagePayload::Owned(payload),
            token,
            priority,
            from,
        }
    }

    /// Retain one native build recipe until destination publication.
    #[doc(hidden)]
    pub fn from_recipe(
        recipe: OwnedMessageBuildRecipe,
        token: StagedToken,
        priority: bool,
        from: SelectedMessageFrom,
    ) -> Self {
        Self {
            payload: OwnedMessagePayload::Recipe(Arc::new(recipe)),
            token,
            priority,
            from,
        }
    }

    /// Retain one compiled inbound ETF recipe until destination publication.
    #[doc(hidden)]
    pub fn from_etf_recipe(
        recipe: dreamvm_etf::SelectedEtfTermBuildRecipe,
        token: StagedToken,
        priority: bool,
        from: SelectedMessageFrom,
    ) -> Self {
        Self {
            payload: OwnedMessagePayload::Etf(Arc::new(recipe)),
            token,
            priority,
            from,
        }
    }

    /// Borrow the immutable payload owner without projecting its storage.
    #[doc(hidden)]
    pub const fn payload(&self) -> &OwnedTerm {
        match &self.payload {
            OwnedMessagePayload::Owned(payload) => payload,
            OwnedMessagePayload::Recipe(_) => {
                panic!("recipe-backed message has no prebuilt payload")
            }
            OwnedMessagePayload::Etf(_) => {
                panic!("ETF-recipe-backed message has no prebuilt payload")
            }
        }
    }

    /// Return whether two clones name the same queued recipe publication.
    #[must_use]
    #[doc(hidden)]
    pub fn same_publication(&self, other: &Self) -> bool {
        match (&self.payload, &other.payload) {
            (OwnedMessagePayload::Recipe(left), OwnedMessagePayload::Recipe(right)) => {
                Arc::ptr_eq(left, right)
            }
            (OwnedMessagePayload::Etf(left), OwnedMessagePayload::Etf(right)) => {
                Arc::ptr_eq(left, right)
            }
            _ => false,
        }
    }

    /// Borrow the typed token classification.
    #[must_use]
    #[doc(hidden)]
    pub const fn token(&self) -> &StagedToken {
        &self.token
    }

    /// Return the EEP-76 delivery intent.
    #[must_use]
    #[doc(hidden)]
    pub const fn priority(&self) -> bool {
        self.priority
    }

    /// Borrow the exact receiver-side message origin.
    #[must_use]
    #[doc(hidden)]
    pub const fn from(&self) -> &SelectedMessageFrom {
        &self.from
    }

    /// Gate wire-priority intent at the exact receiver-side alias authority.
    ///
    /// Distribution decoding cannot decide whether an alias is an active
    /// EEP-76 priority alias. The destination scheduler consumes the envelope
    /// through this method after resolving that authority, without rebuilding
    /// or cloning either the payload or its sequence token.
    #[must_use]
    #[doc(hidden)]
    pub fn gate_priority(mut self, allowed: bool) -> Self {
        self.priority &= allowed;
        self
    }

    /// Consume the carrier at the destination import boundary.
    #[doc(hidden)]
    pub fn into_parts(self) -> (OwnedMessagePayload, StagedToken, bool, SelectedMessageFrom) {
        (self.payload, self.token, self.priority, self.from)
    }

    /// Compile-time ownership contract for the selected message carrier.
    #[doc(hidden)]
    pub fn assert_owned_root_contract(&self) {
        let Self {
            payload,
            token,
            priority,
            from,
        } = self;
        match payload {
            OwnedMessagePayload::Owned(payload) => {
                let _: &OwnedTerm = payload;
            }
            OwnedMessagePayload::Recipe(recipe) => {
                let _: &Arc<OwnedMessageBuildRecipe> = recipe;
            }
            OwnedMessagePayload::Etf(recipe) => {
                let _: &Arc<dreamvm_etf::SelectedEtfTermBuildRecipe> = recipe;
            }
        }
        let _: &StagedToken = token;
        let _: &bool = priority;
        let _: &SelectedMessageFrom = from;
        if let StagedToken::Install(token) = token {
            token.assert_owned_root_contract();
        }
        if let StagedToken::InstallEtf(token) = token {
            token.assert_recipe_contract();
        }
    }
}

/// BEAM-visible object retained by a cross-scheduler monitor DOWN.
///
/// This is semantic monitor identity, not scheduler residency. In particular,
/// a registered-name monitor remains `{Name, Node}` after its resolved process
/// moves, exits, or its physical slot is reused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrossSchedMonitorObject {
    /// A monitor created directly from a process pid.
    Pid(Pid),
    /// A monitor created from a registered process name.
    Name {
        /// Registered process name.
        name: AtomIndex,
        /// Node named by the monitor object.
        node: AtomIndex,
    },
}

/// BEAM-visible object retained by a selected cross-scheduler port DOWN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrossSchedPortMonitorObject {
    /// A monitor established directly against one port handle.
    Handle(Port),
    /// A monitor established through one registered local port name.
    Name(AtomIndex),
}

impl CrossSchedPortMonitorObject {
    fn assert_owned_root_contract(&self) {
        match self {
            Self::Handle(port) => {
                let _: &Port = port;
            }
            Self::Name(name) => {
                let _: &AtomIndex = name;
            }
        }
    }
}

/// Move-only selected port-monitor DOWN source.
///
/// The reason owner remains in this carrier until the destination scheduler
/// either restores the exact signal for retry or consumes it into the resident
/// delivery transaction. If a closed scheduler inbox abandons the carrier,
/// its destructor contains retirement of the reason owner.
#[doc(hidden)]
#[derive(Debug)]
pub struct CrossSchedPortMonitorDown {
    target: Option<Pid>,
    mref: Option<Ref>,
    object: Option<CrossSchedPortMonitorObject>,
    reason: Option<OwnedTerm>,
}

impl CrossSchedPortMonitorDown {
    /// Create one exact cross-scheduler port-monitor DOWN source.
    pub fn new(
        target: Pid,
        mref: Ref,
        object: CrossSchedPortMonitorObject,
        reason: OwnedTerm,
    ) -> Self {
        Self {
            target: Some(target),
            mref: Some(mref),
            object: Some(object),
            reason: Some(reason),
        }
    }

    /// Destination process used by the scheduler router.
    ///
    /// # Panics
    ///
    /// Panics if a live carrier has lost its target before consumption.
    #[must_use]
    pub fn target(&self) -> &Pid {
        self.target
            .as_ref()
            .expect("a live port-monitor DOWN carrier retains its target")
    }

    /// Consume the carrier into its exact resident-delivery roles.
    ///
    /// # Panics
    ///
    /// Panics if a live carrier has lost its target, reference, object, or
    /// reason before consumption.
    pub fn into_parts(mut self) -> (Pid, Ref, CrossSchedPortMonitorObject, OwnedTerm) {
        (
            self.target
                .take()
                .expect("a live port-monitor DOWN carrier retains its target"),
            self.mref
                .take()
                .expect("a live port-monitor DOWN carrier retains its reference"),
            self.object
                .take()
                .expect("a live port-monitor DOWN carrier retains its object"),
            self.reason
                .take()
                .expect("a live port-monitor DOWN carrier retains its reason"),
        )
    }

    fn assert_owned_root_contract(&self) {
        let _: &Pid = self.target();
        let _: &Ref = self
            .mref
            .as_ref()
            .expect("a live port-monitor DOWN carrier retains its reference");
        self.object
            .as_ref()
            .expect("a live port-monitor DOWN carrier retains its object")
            .assert_owned_root_contract();
        let _: &OwnedTerm = self
            .reason
            .as_ref()
            .expect("a live port-monitor DOWN carrier retains its reason");
    }
}

impl Drop for CrossSchedPortMonitorDown {
    fn drop(&mut self) {
        let Some(reason) = self.reason.take() else {
            return;
        };
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reason)))
        {
            // A hostile retirement panic payload may itself panic on drop.
            // Forget it so abandoning this cross-thread carrier cannot unwind.
            std::mem::forget(incident);
        }
    }
}

impl CrossSchedMonitorObject {
    fn assert_detached_root_contract(&self) {
        match self {
            Self::Pid(pid) => {
                let _: &Pid = pid;
            }
            Self::Name { name, node } => {
                let _: &AtomIndex = name;
                let _: &AtomIndex = node;
            }
        }
    }
}

/// Original Port demonitor acknowledgment, ordered behind accepted DOWNs in
/// the same scheduler-control FIFO. No process heap or numeric generation is
/// carried; the caller requalifies its retained original reference and request.
#[doc(hidden)]
pub struct SelectedPortDemonitorAck {
    target: Pid,
    port: Port,
    reference: Ref,
    resume_ip: usize,
    flush: bool,
    info: bool,
    was_active: bool,
    incident: Option<Box<dyn std::any::Any + Send>>,
}
impl std::fmt::Debug for SelectedPortDemonitorAck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SelectedPortDemonitorAck")
            .field("target", &self.target)
            .field("port", &self.port)
            .field("reference", &self.reference)
            .finish_non_exhaustive()
    }
}
impl SelectedPortDemonitorAck {
    /// Retain exact original protocol identities and the first contained incident.
    #[allow(
        clippy::too_many_arguments,
        reason = "the exact scalar protocol roles stay in one move-only acknowledgment"
    )]
    pub fn new(
        target: Pid,
        port: Port,
        reference: Ref,
        resume_ip: usize,
        flush: bool,
        info: bool,
        was_active: bool,
        incident: Option<Box<dyn std::any::Any + Send>>,
    ) -> Self {
        Self {
            target,
            port,
            reference,
            resume_ip,
            flush,
            info,
            was_active,
            incident,
        }
    }
    /// Actual caller used by the original control router.
    #[must_use]
    pub fn target(&self) -> &Pid {
        &self.target
    }
    /// Consume the original scalar roles and incident into caller requalification.
    #[allow(
        clippy::type_complexity,
        reason = "the consuming boundary returns the exact protocol roles without an additional owner"
    )]
    pub fn into_parts(
        mut self,
    ) -> (
        Pid,
        Port,
        Ref,
        usize,
        bool,
        bool,
        bool,
        Option<Box<dyn std::any::Any + Send>>,
    ) {
        (
            self.target.clone(),
            self.port.clone(),
            self.reference.clone(),
            self.resume_ip,
            self.flush,
            self.info,
            self.was_active,
            self.incident.take(),
        )
    }
}
impl Drop for SelectedPortDemonitorAck {
    fn drop(&mut self) {
        if let Some(incident) = self.incident.take()
            && let Err(secondary) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
        {
            std::mem::forget(secondary);
        }
    }
}

/// A signal destined for a process owned by a (possibly different) scheduler.
///
/// A one-scheduler VM keeps every local delivery on the direct resident-owner
/// path. With sibling schedulers, the residency resolver sends this envelope
/// to the current owner and wakes that scheduler's inbox drain.
///
/// The variant set mirrors the signal surface `dreamvm_process::Signal` carries
/// within one scheduler. `CrossSchedSignal` carries it to
/// the owning scheduler, where it is applied into the local
/// `Process.signal_queue` / mailbox under that scheduler's `&mut`.
///
/// # Payload note
///
/// Payloads use in-VM identity types and detached `OwnedTerm` owners rather
/// than process-layer signals. The receiving scheduler imports a payload under
/// its destination owner before publication.
#[derive(Debug)]
pub enum CrossSchedSignal {
    /// Resume only the original stopped normal-scheduler online operation.
    SelectedSchedulerOnlineComplete {
        /// Issuing process, routed to its current physical owner.
        target: Pid,
        /// Observation of the original operation, with no result authority.
        operation: SchedulerOnlineOperationIdentity,
    },
    /// Settle one fired receive timer on the process's current physical owner.
    /// The original arming wheel remains the cancellation authority.
    SelectedReceiveTimeout {
        /// Exact process whose retained receive reference is compared.
        target: Pid,
        /// Original canonical timer reference, consumed at most once.
        timer_ref: Ref,
    },
    /// Republish one exact fired fiber wake on the current physical owner.
    SelectedFiberWake {
        /// Exact process retaining the armed fiber reference.
        target: Pid,
        /// Original canonical fiber deadline reference.
        timer_ref: Ref,
    },
    /// Mark one exact fired mailbox-await deadline on the current owner.
    SelectedMailboxAwaitTimeout {
        /// Exact process retaining the mailbox-await generation and deadline.
        target: Pid,
        /// Original canonical mailbox-await deadline reference.
        timer_ref: Ref,
    },
    /// Final Port demonitor fence, behind earlier DOWN records on this FIFO.
    SelectedPortDemonitorAck(SelectedPortDemonitorAck),
    /// Access one timer on its arming scheduler after the caller's synchronous
    /// BIF trap has been installed. The requester is an identity only: this
    /// control is routed by `arming_home`, never by the requester's PID.
    SelectedTimerAccess {
        /// Process awaiting the result on its own scheduler.
        requester: Pid,
        /// Exact wheel home encoded in the timer reference.
        arming_home: usize,
        /// Canonical VM-owned timer reference.
        timer_ref: Ref,
        /// Cancel when true, otherwise read remaining milliseconds.
        cancel: bool,
        /// Synchronous reply or asynchronous info-message authority.
        completion: SelectedTimerAccessCompletion,
    },
    /// Move one exact recipient timer from its original stamped wheel.
    SelectedTimerPause {
        /// Recipient whose original suspension fold retains the answer.
        recipient: Pid,
        /// Original physical wheel, independent of the recipient's current home.
        arming_home: usize,
        /// Exact original timer identity.
        timer_ref: Ref,
        /// Unique move-only result, completed only after wheel removal.
        ack: SelectedTimerPauseAck,
    },
    /// Deliver the result of an asynchronous timer access to its exact caller.
    /// The original reference is an ordinary canonical identity: payload-
    /// bearing no-timer references are handled in the caller's own process.
    SelectedTimerInfo {
        /// Process that invoked `read_timer/2` or `cancel_timer/2`.
        target: Pid,
        /// Original ordinary timer reference.
        timer_ref: Ref,
        /// Select the OTP info-message tag.
        cancel: bool,
        /// Remaining milliseconds, or no live wheel entry.
        remaining: Option<u64>,
    },
    /// A message sent to `target`'s mailbox (`Pid ! Msg`, `erlang:send/2,3`,
    /// `{Name, Node}` resolved to a local pid on another scheduler).
    Send {
        /// The owning-scheduler-local destination pid.
        target: Pid,
        /// The message term.
        /// The three-state seq_trace message token (preserve, reset, or install)
        /// in its transport shape. `dreamvm-process` converts the sender's
        /// `MsgToken` into this at the routing site and back at the drain, so a
        /// tokenless user send resets (and an active one installs) across the
        /// scheduler seam exactly as the resident `N = 1` path does.
        /// EEP-76 priority flag: `true` when this is an
        /// `erlang:send(PrioAlias, Msg, [priority])` that resolved to a target
        /// owned by a sibling scheduler. The owning scheduler honours it by
        /// folding the staged message into the mailbox's priority prefix
        /// (`Inbox::push_priority_message`) rather than the tail, so a priority
        /// send that crosses the scheduler seam stays priority-first instead of
        /// collapsing to an ordinary message. `false` for every ordinary send
        /// (the overwhelming common case; byte-identical to the pre-EEP-76
        /// envelope).
        /// Complete immutable message owner and delivery metadata.
        message: OwnedMessageEnvelope,
    },
    /// A link request from `from` to `target` (`erlang:link/1`). The target
    /// scheduler records the reverse link under its `&mut`.
    Link {
        /// The process being linked to (owned by the destination scheduler).
        target: Pid,
        /// The linking process (the sender's pid).
        from: Pid,
    },
    /// An unlink request (`erlang:unlink/1`).
    Unlink {
        /// The process being unlinked from.
        target: Pid,
        /// The unlinking process.
        from: Pid,
        /// The unlink-operation id minted by the initiator. The target echoes it
        /// in its [`Self::UnlinkAck`] so the initiator can match the ack against
        /// its `links_unlinking` entry and clear its own link half. Carried (not
        /// zeroed) so a cross-scheduler unlink completes the async protocol.
        id: u64,
    },
    /// An unlink acknowledgement (the OTP async-unlink-id protocol): the target
    /// that drained a [`Self::Unlink`] replies to the unlink *initiator* on its
    /// home scheduler so the initiator can remove its own link half. The `id`
    /// correlates to the initiator's `links_unlinking` entry (a stale id is
    /// silently discarded). Needed at N>1 so a cross-scheduler unlink completes
    /// (the initiator clears its half) instead of stranding the link.
    UnlinkAck {
        /// The unlink initiator receiving the ack (owns this on its scheduler).
        target: Pid,
        /// The process acking (the original unlink target).
        from: Pid,
        /// The unlink-operation id, matched against `links_unlinking`.
        id: u64,
    },
    /// A monitor establishment (`erlang:monitor/2`): `from` watches `target`
    /// under monitor `mref`. The target scheduler records the watcher.
    Monitor {
        /// The monitored process.
        target: Pid,
        /// The watching process.
        from: Pid,
        /// The monitor reference minted by the watcher.
        mref: Ref,
        /// Registered name used to create this local monitor, when any.
        registered_name: Option<AtomIndex>,
    },
    /// A monitor teardown (`erlang:demonitor/1`).
    Demonitor {
        /// The monitored process.
        target: Pid,
        /// The monitor reference to drop.
        mref: Ref,
    },
    /// A `'DOWN'` delivery to a watcher whose monitored process exited on
    /// another scheduler. `target` is the watcher; `mref` keys the monitor;
    /// `reason` is the exit reason term.
    MonitorDown {
        /// The watcher receiving the `'DOWN'`.
        target: Pid,
        /// The monitor reference.
        mref: Ref,
        /// The BEAM-visible monitor object captured at establishment.
        object: CrossSchedMonitorObject,
        /// The exit reason term (converted to `ExitReason` at the drain site).
        /// Immutable reason carried without a process-heap or legacy owner.
        reason: OwnedTerm,
    },
    /// A port-monitor DOWN routed to its observer's owning scheduler.
    ///
    /// The destination builds `{'DOWN', Ref, port, Object, Reason}` only under
    /// its resident inventory, then removes the matching outgoing monitor
    /// origin. The immutable reason remains in this FIFO carrier on refusal.
    PortMonitorDown(CrossSchedPortMonitorDown),
    /// An exit signal (`erlang:exit/2`, link propagation across schedulers).
    /// `target` is the recipient; `from` is the signalling process; `reason` is
    /// the exit reason term.
    Exit {
        /// The process receiving the exit signal.
        target: Pid,
        /// The process sending the exit signal.
        from: Pid,
        /// The exit reason term.
        /// Immutable exit reason carried between scheduler owners.
        reason: OwnedTerm,
        /// Whether this exit is a *link-propagated* exit (a linked peer died)
        /// rather than a direct `erlang:exit/2`. The receiver's signal drain
        /// reads this to apply OTP's link-exit trap semantics: a `normal`
        /// link-exit is inert against a non-trapping partner, and the EXIT
        /// message tagging differs from a direct `exit/2`. `false` for `exit/2`,
        /// `true` for the `exit_process` link cascade.
        link_exit: bool,
        /// EEP-76 priority delivery. `true` only for a `[priority]` exit routed
        /// through an active *priority alias* (`exit(PrioAlias, R, [priority])`),
        /// so the resulting `{'EXIT', ...}` message is folded into the receiver's
        /// priority prefix ahead of ordinary mailbox traffic when the receiver
        /// traps exits. `false` for every plain-pid `exit/2` and every link
        /// cascade (a link-exit's priority is re-derived at the receiver from its
        /// own `priority_links`, not carried on the envelope). OTP gates the
        /// receiver read on `X_PRIO & ERTS_ML_FLG_PRIO_ALIAS`
        /// (`erl_proc_sig_queue.c:4670`); the sender resolves the alias's
        /// priority-ness locally, so the bit is authoritative here.
        priority: bool,
    },
    /// A group-leader change (`erlang:group_leader/2`) targeting a process on
    /// another scheduler.
    GroupLeader {
        /// The process whose group leader is being set.
        target: Pid,
        /// The new group-leader pid.
        group_leader: Pid,
    },
    /// A completed module-autoload flight made one parked waiter runnable.
    AutoloadReady {
        /// The exact-generation waiter owned by the destination scheduler.
        target: Pid,
    },
    /// One synchronous control acknowledgement routed back to the requester's
    /// home scheduler so its trap resumes.
    ///
    /// Process introspection has a dedicated detached reply cell. This
    /// envelope carries sibling suspend and resume acknowledgements.
    ///
    /// `target` is the requester, so the router picks its home rather than the
    /// controlled process's. `req_ref` correlates to the trapped requester's
    /// reply slot. The result owns detached storage and cannot retain a target
    /// process root.
    IntrospectReply {
        /// The trapped requester receiving the reply (owning-scheduler-local on
        /// its own home; the router resolves this pid's home, not the target's).
        target: Pid,
        /// Correlates the reply to the trapped requester's waiter slot.
        req_ref: Ref,
        /// The sibling-control result, owned independently of either
        /// process heap and moved exactly once into this envelope.
        result: OwnedTerm,
    },
    /// An on-exit release of a suspend a dead suspender held on a sibling-owned
    /// target, routed to the target's owning scheduler.
    ///
    /// The target half of selected suspension exit cleanup. When a
    /// process exits, its owning scheduler releases the suspends it held. The
    /// per-suspender count lives on each target's `Process` record, mutable only
    /// under the target's owning `&mut`; for a co-resident target the exit path
    /// releases it inline through the common resident-owner walk, but for a
    /// sibling-owned target it cannot, so it routes this signal to the owner,
    /// whose drain releases the exact suspend (dropping the dead
    /// suspender's full nested count on the target and resuming the target if its
    /// total thereby reaches zero).
    ///
    /// This notification is
    /// fire-and-forget: the suspender is already dead, so there is no trapped
    /// caller to ack and no reply leg. It is idempotent -- an entry the target no
    /// longer carries (the suspender resumed it before dying, or it never took
    /// effect) is a harmless no-op at the owner -- matching OTP's suspend-monitor
    /// DOWN auto-resume, whose target may live on any scheduler. Never enqueued at
    /// N=1 / for a co-resident target (the exit path releases those inline).
    ReleaseSuspend {
        /// The process to release from suspension (owning-scheduler-local).
        target: Pid,
        /// The now-dead suspender whose suspend on `target` is being released.
        suspender: Pid,
    },

    /// A trace-flag write routed to the owning scheduler of a sibling-owned
    /// target (`erlang:trace/3` and `erts_internal:trace/4` at N>1).
    ///
    /// Trace flags live on the target's PCB, which only its owner may write.
    /// Without this the BIF could only see processes resident on the calling
    /// scheduler and answered `0` -- "no process matched" -- for a live
    /// process, where OTP answers `1` and applies the flags. The caller records
    /// the tracee in the VM-global session registry and counts the match; the
    /// owner performs the PCB write when it drains this signal.
    ///
    /// A coordination signal, not a delivery one: it acts on the owner's live
    /// `Process` state rather than a mailbox, so it keeps the per-scheduler
    /// inbox transport and is absent from `is_cross_sched_delivery`. Never
    /// enqueued at N=1 or for a self-owned target, where the resident write
    /// already succeeded.
    SetTraceFlags {
        /// The process whose trace flags are being written (owner-local).
        target: Pid,
        /// The flag mask the caller asked to set or clear.
        flags: u32,
        /// The tracer the events go to, already resolved by the caller (an
        /// explicit `{tracer, Pid}` if given, else the calling process).
        tracer: Pid,
        /// `true` to set the flags, `false` to clear them.
        how: bool,
    },
}

impl CrossSchedSignal {
    /// Compile-time ownership contract for the cross-scheduler envelope.
    /// All term payloads are detached.
    #[doc(hidden)]
    pub fn assert_detached_root_contract(&self) {
        match self {
            Self::SelectedSchedulerOnlineComplete { target, operation } => {
                let _: &Pid = target;
                let _: &SchedulerOnlineOperationIdentity = operation;
            }
            Self::SelectedReceiveTimeout { target, timer_ref }
            | Self::SelectedFiberWake { target, timer_ref }
            | Self::SelectedMailboxAwaitTimeout { target, timer_ref } => {
                let _: &Pid = target;
                let _: &Ref = timer_ref;
            }
            Self::SelectedPortDemonitorAck(ack) => {
                let _: &SelectedPortDemonitorAck = ack;
            }
            Self::SelectedTimerAccess {
                requester,
                arming_home,
                timer_ref,
                cancel,
                completion,
            } => {
                let _: &Pid = requester;
                let _: &usize = arming_home;
                let _: &Ref = timer_ref;
                let _: &bool = cancel;
                let _: &SelectedTimerAccessCompletion = completion;
            }
            Self::SelectedTimerPause {
                recipient,
                arming_home,
                timer_ref,
                ack,
            } => {
                let _: &Pid = recipient;
                let _: &usize = arming_home;
                let _: &Ref = timer_ref;
                let _: &SelectedTimerPauseAck = ack;
                let _: fn(&dreamvm_timer::PausedTimer) =
                    dreamvm_timer::PausedTimer::assert_detached_root_contract;
            }
            Self::SelectedTimerInfo {
                target,
                timer_ref,
                cancel,
                remaining,
            } => {
                let _: &Pid = target;
                let _: &Ref = timer_ref;
                let _: &bool = cancel;
                let _: &Option<u64> = remaining;
            }
            Self::Send { target, message } => {
                let _: &Pid = target;
                let _: &OwnedMessageEnvelope = message;
            }
            Self::Link { target, from } => {
                let _: &Pid = target;
                let _: &Pid = from;
            }
            Self::Unlink { target, from, id } | Self::UnlinkAck { target, from, id } => {
                let _: &Pid = target;
                let _: &Pid = from;
                let _: &u64 = id;
            }
            Self::Monitor {
                target,
                from,
                mref,
                registered_name,
            } => {
                let _: &Pid = target;
                let _: &Pid = from;
                let _: &Ref = mref;
                let _: &Option<AtomIndex> = registered_name;
            }
            Self::Demonitor { target, mref } => {
                let _: &Pid = target;
                let _: &Ref = mref;
            }
            Self::SetTraceFlags {
                target,
                flags,
                tracer,
                how,
            } => {
                let _: &Pid = target;
                let _: &u32 = flags;
                let _: &Pid = tracer;
                let _: &bool = how;
            }
            Self::MonitorDown {
                target,
                mref,
                object,
                reason,
            } => {
                let _: &Pid = target;
                let _: &Ref = mref;
                let _: &CrossSchedMonitorObject = object;
                let _: &OwnedTerm = reason;
            }
            Self::PortMonitorDown(down) => {
                down.assert_owned_root_contract();
            }
            Self::Exit {
                target,
                from,
                reason,
                link_exit,
                priority,
            } => {
                let _: &Pid = target;
                let _: &Pid = from;
                let _: &OwnedTerm = reason;
                let _: &bool = link_exit;
                let _: &bool = priority;
            }
            Self::GroupLeader {
                target,
                group_leader,
            } => {
                let _: &Pid = target;
                let _: &Pid = group_leader;
            }

            Self::AutoloadReady { target } => {
                let _: &Pid = target;
            }

            Self::IntrospectReply {
                target,
                req_ref,
                result,
            } => {
                let _: &Pid = target;
                let _: &Ref = req_ref;
                let _: &OwnedTerm = result;
            }

            Self::ReleaseSuspend { target, suspender } => {
                let _: &Pid = target;
                let _: &Pid = suspender;
            }
        }
        let _: fn(&StagedToken) = StagedToken::assert_detached_root_contract;
        let _: fn(&OwnedMessageEnvelope) = OwnedMessageEnvelope::assert_owned_root_contract;
        let _: fn(&CrossSchedMonitorObject) =
            CrossSchedMonitorObject::assert_detached_root_contract;
        let _: fn(&CrossSchedPortMonitorObject) =
            CrossSchedPortMonitorObject::assert_owned_root_contract;
        let _: fn(&CrossSchedPortMonitorDown) =
            CrossSchedPortMonitorDown::assert_owned_root_contract;
        let _: fn(&IntrospectItems) = IntrospectItems::assert_detached_root_contract;
    }
}

/// Unique original-wheel answer for one recipient pause request.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedTimerPauseAck(tokio::sync::oneshot::Sender<Option<dreamvm_timer::PausedTimer>>);

/// Original recipient-side observation of one move-only pause answer.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedTimerPauseWait(
    tokio::sync::oneshot::Receiver<Option<dreamvm_timer::PausedTimer>>,
);

/// Nonblocking observation under the original recipient's Service action.
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedTimerPausePoll {
    Pending,
    Ready(Option<dreamvm_timer::PausedTimer>),
    Closed,
}

impl SelectedTimerPauseAck {
    pub fn channel() -> (Self, SelectedTimerPauseWait) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        (Self(tx), SelectedTimerPauseWait(rx))
    }

    pub fn complete(self, timer: Option<dreamvm_timer::PausedTimer>) {
        // A retired recipient cannot retract the accepted wheel removal.
        // The unchanged detached payload retires with the undeliverable answer.
        let _ = self.0.send(timer);
    }
}

impl SelectedTimerPauseWait {
    pub fn try_take(&mut self) -> SelectedTimerPausePoll {
        match self.0.try_recv() {
            Ok(timer) => SelectedTimerPausePoll::Ready(timer),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                SelectedTimerPausePoll::Pending
            }
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                SelectedTimerPausePoll::Closed
            }
        }
    }
}

/// One of OTP's synchronous and asynchronous timer-access terminals.
#[derive(Debug)]
pub enum SelectedTimerAccessCompletion {
    /// The caller is parked and awaits one scalar wheel result.
    Sync(SelectedTimerAccessAck),
    /// The caller has returned `ok`; optionally enqueue the info result.
    Async {
        /// Whether to deliver the read or cancellation result to the caller's
        /// mailbox after its synchronous `ok` return.
        info: bool,
    },
}

#[derive(Default)]
struct SelectedTimerAccessState {
    result: Option<Option<u64>>,
    waker: Option<std::task::Waker>,
}

/// Unique producer for a synchronous selected timer read or cancellation.
///
/// The owner home completes it after touching its wheel. Dropping an
/// unpublished request completes `false`, so route loss cannot strand the
/// caller's already installed trap.
#[doc(hidden)]
pub struct SelectedTimerAccessAck {
    state: Arc<Mutex<SelectedTimerAccessState>>,
    armed: bool,
}

impl SelectedTimerAccessAck {
    /// Create one result producer and caller-side async wait.
    #[must_use]
    pub fn channel() -> (Self, SelectedTimerAccessWait) {
        let state = Arc::new(Mutex::new(SelectedTimerAccessState::default()));
        (
            Self {
                state: Arc::clone(&state),
                armed: true,
            },
            SelectedTimerAccessWait { state },
        )
    }

    /// Publish the exact wheel result once and wake the parked caller.
    pub fn complete(mut self, result: Option<u64>) {
        self.armed = false;
        let wake = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.result.is_some() {
                None
            } else {
                state.result = Some(result);
                state.waker.take()
            }
        };
        if let Some(waker) = wake {
            waker.wake();
        }
    }
}

impl Drop for SelectedTimerAccessAck {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let wake = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.result.is_some() {
                None
            } else {
                state.result = Some(None);
                state.waker.take()
            }
        };
        if let Some(waker) = wake {
            waker.wake();
        }
    }
}

impl std::fmt::Debug for SelectedTimerAccessAck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SelectedTimerAccessAck")
            .field("armed", &self.armed)
            .finish_non_exhaustive()
    }
}

/// Caller-side wait retained by the selected process BIF trap.
#[doc(hidden)]
pub struct SelectedTimerAccessWait {
    state: Arc<Mutex<SelectedTimerAccessState>>,
}

impl std::future::Future for SelectedTimerAccessWait {
    type Output = Option<u64>;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(result) = state.result.take() {
            return std::task::Poll::Ready(result);
        }
        if state
            .waker
            .as_ref()
            .is_none_or(|registered| !registered.will_wake(context.waker()))
        {
            state.waker = Some(context.waker().clone());
        }
        std::task::Poll::Pending
    }
}

/// Which execution-state snapshot keys one process-info request asks its
/// target to compute, the DREAM analogue of OTP's `item_ix[]` array.
///
/// A process-owned stable signal carries this type and retains arbitrary key
/// terms as `OwnedTerm`.
///
/// The variant is intentionally not `#[non_exhaustive]`; API hardening is
/// deferred to the coordinated 1.0 review.
#[derive(Clone, Debug)]
pub enum IntrospectItems {
    /// Ordered per-session trace state, or matching session enumeration.
    TraceInfo {
        /// Exact trace session to inspect, or `None` to enumerate sessions
        /// associated with the target process.
        session: Option<u64>,
    },
    /// `process_info(Pid)` with OTP's fixed default key set.
    DefaultList,
    /// `process_info(Pid, current_stacktrace)`.
    CurrentStacktrace,
    /// `process_info(Pid, dictionary)` -- the full process dictionary as a
    /// `[{K, V}]` list. OTP `ERTS_PI_IX_DICTIONARY`.
    Dictionary,
    /// `process_info(Pid, {dictionary, Key})`: a single dictionary entry,
    /// `undefined` when absent. The looked-up key rides in the request
    /// (OTP `ERTS_PI_IX_DICTIONARY_LOOKUP`, the `ERTS_PI_FLAG_KEY_TUPLE2`
    /// arm). The stable signal owns the key independently as `OwnedTerm`.
    DictionaryKey(OwnedTerm),
    /// `process_info(Pid, stack_size)`: the target's stack size in words.
    /// OTP `ERTS_PI_IX_STACK_SIZE` (`STACK_START - stop`); DREAM serves
    /// it via the snapshot because the Y-stack lives in the scheduler-layer
    /// `ProcessImpl` (the observable `{stack_size, N}` term is identical).
    StackSize,
    /// `process_info(Pid, catchlevel)`: the depth of active `catch`/`try`
    /// frames. OTP `ERTS_PI_IX_CATCHLEVEL` (`make_small(catchlevel(rp))`);
    /// DREAM's catch stack lives in the scheduler-layer `ProcessImpl`, so it
    /// routes via the snapshot (the `{catchlevel, N}` term is identical).
    CatchLevel,
    /// `process_info(Pid, label)` -- the `'$process_label'` pdict entry, or
    /// `undefined` when unset. OTP `ERTS_PI_IX_LABEL`.
    Label,
    /// `process_info(Pid, backtrace)` -- the text stack dump as a binary.
    /// OTP `ERTS_PI_IX_BACKTRACE` (`erts_stack_dump`).
    Backtrace,
    /// Print the target-owner execution backtrace before replying to process_display.
    ProcessDisplay,
    /// `process_info(Pid, current_function)`: the target's currently-executing
    /// `{M, F, A}` (or `undefined`). OTP `ERTS_PI_IX_CURRENT_FUNCTION`
    /// (`current_function`); the MFA is derived from the target's live
    /// `ip` and `call_stack`, which live in the scheduler-layer
    /// `ProcessImpl`, so it routes via the snapshot.
    CurrentFunction,
    /// `process_info(Pid, current_location)` -- the target's current
    /// `{M, F, A, Loc}` with location info. OTP
    /// `ERTS_PI_IX_CURRENT_LOCATION` (the `full_info` arm of
    /// `current_function`). DREAM currently has no source locations, so `Loc`
    /// is `[]`; the observable 4-tuple shape is otherwise identical.
    CurrentLocation,
    /// `process_info(Pid, garbage_collection_info)`: the 11-key GC-counter
    /// proplist in OTP's fixed order. OTP
    /// `ERTS_PI_IX_GARBAGE_COLLECTION_INFO` (`erts_process_gc_info`). One
    /// element (`stack_size`) needs the scheduler-layer Y-stack, so the whole
    /// key routes via the snapshot for a consistent point-in-time view (the
    /// values come from `Process::gc_info_snapshot` plus the interp's `y_top`;
    /// allocator-dependent counts are pinned structurally rather than
    /// byte-for-byte).
    GcInfo,
    /// `process_info(Pid, [Key, ...])`: the list-of-keys form. The carried
    /// `Vec` holds one [`KeyListItem`] per requested key in request order. Each
    /// item is either a scheduler-layer [`Snapshot`](KeyListItem::Snapshot)
    /// key (served at the target's serve point against its live `ProcessImpl`)
    /// or an already-`Resolved` process-layer entry (computed by the requester
    /// at request time, while the target was still parked, so process-layer keys
    /// whose value depends on the target's scheduling state, for example
    /// `status`, observe the parked state, not the transient `running` the serve
    /// slot would show; OTP makes the same correction for a request-for-other).
    ///
    /// The serve point fills the `Snapshot` slots and emits the `Resolved` slots
    /// verbatim, assembling the OTP-ordered `[{Key, Value}, ...]` list with
    /// `ERTS_PI_FLAG_ALWAYS_WRAP` (every entry wrapped, so `{registered_name,
    /// []}` appears even where the single-key form returns a bare `[]`).
    ///
    /// Routing the whole list through one parked request (rather than N parked
    /// requests) gives a single point-in-time snapshot and a single trap/resume,
    /// matching OTP's single-pass `process_info_bif` over the item array.
    /// OTP source: the `process_info_bif` list arm and its result builder.
    KeyList(OwnedTerm),
    /// A single process-layer `process_info` key routed to a sibling-owned
    /// target's owning scheduler for resolution. The carried `Term` is the raw
    /// key (`status`, `links`, `message_queue_len`, `memory`,
    /// `registered_name`, ...).
    ///
    /// The owning scheduler resolves it via the `process_info` BIF at the
    /// ordered target serve point. Cross-target requests retain their
    /// request-position scheduling state for OTP's request-for-other status
    /// correction. Selected self requests use the same stable signal path but
    /// carry a rootless `running` override from lexical invocation. The reply
    /// is the bare single-key value, not `{Key, Value}`-wrapped, matching the
    /// single-key `process_info/2` shape.
    OwnerRead(OwnedTerm),
}

impl IntrospectItems {
    /// Clone the exact immutable request role that the target must import.
    #[doc(hidden)]
    pub fn selected_owned_source(&self) -> Option<OwnedTerm> {
        match self {
            Self::DictionaryKey(source) | Self::KeyList(source) | Self::OwnerRead(source) => {
                Some(source.clone())
            }
            Self::DefaultList
            | Self::CurrentStacktrace
            | Self::Dictionary
            | Self::StackSize
            | Self::CatchLevel
            | Self::Label
            | Self::Backtrace
            | Self::ProcessDisplay
            | Self::CurrentFunction
            | Self::CurrentLocation
            | Self::GcInfo
            | Self::TraceInfo { .. } => None,
        }
    }

    /// Compile-time ownership contract for parked introspection payloads.
    #[doc(hidden)]
    pub fn assert_detached_root_contract(&self) {
        match self {
            Self::DefaultList | Self::TraceInfo { .. } => {}
            Self::CurrentStacktrace
            | Self::Dictionary
            | Self::StackSize
            | Self::CatchLevel
            | Self::Label
            | Self::Backtrace
            | Self::ProcessDisplay
            | Self::CurrentFunction
            | Self::CurrentLocation
            | Self::GcInfo => {}

            Self::DictionaryKey(key) | Self::OwnerRead(key) => {
                let _: &OwnedTerm = key;
            }
            Self::KeyList(items) => {
                let _: &OwnedTerm = items;
            }
        }
        let _: fn(&KeyListItem) = KeyListItem::assert_detached_root_contract;
    }
}

/// One element of an [`IntrospectItems::KeyList`], in request order.
#[derive(Debug)]
pub enum KeyListItem {
    /// A scheduler-layer snapshot key: the carried [`IntrospectItems`] is served
    /// at the target's serve point against its live `ProcessImpl`. (Never itself
    /// a `KeyList`; one level only.)
    Snapshot(IntrospectItems),
    /// A process-layer key the requester already resolved (while the target was
    /// parked). The carried `Term` is the final `{Key, Value}` entry, emitted
    /// verbatim by the serve point. Used on the local or self path, where the
    /// requester's table holds the target's record.
    Resolved(OwnedTerm),
    /// A process-layer key routed to a sibling-owned target's owning scheduler
    /// for resolution. The carried `Term` is the raw key; the owning scheduler
    /// resolves it via the process-info BIF in always-wrap mode against its
    /// table at request-arrival time, while the target is parked, and folds it
    /// into the list. The requester cannot pre-resolve it (its table lacks the
    /// sibling target's record), so unlike `Resolved` the value is filled at
    /// the owner.
    OwnerResolve(OwnedTerm),
}

impl KeyListItem {
    /// Compile-time ownership contract for one introspection list item.
    #[doc(hidden)]
    pub fn assert_detached_root_contract(&self) {
        match self {
            Self::Snapshot(item) => {
                let _: &IntrospectItems = item;
            }

            Self::Resolved(value) | Self::OwnerResolve(value) => {
                let _: &OwnedTerm = value;
            }
        }
        let _: fn(&IntrospectItems) = IntrospectItems::assert_detached_root_contract;
    }
}

/// Canonical tracer identity retained by an immutable trace-info answer.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum ResidentTraceInfoTracer {
    /// Process mailbox tracer.
    Process(Pid),
    /// Port output tracer.
    Port(dreamvm_term::Port),
    /// Module callback and its exact retained state.
    Module {
        module: erly_symbols::Atom,
        state: OwnedTerm,
    },
}

/// Refusal while deriving an immutable trace-info snapshot.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum ResidentTraceInfoFailure {
    /// The requested custom session no longer exists.
    Badarg,
    /// Snapshot storage could not be reserved.
    SystemLimit,
    /// Exact VM state was unavailable.
    Unavailable,
}

/// Trace state observed by the target owner after the ordered request prefix.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct ResidentTraceInfoSnapshot {
    /// The selected session's process flags.
    pub flags: u32,
    /// Exact selected tracer association, when present.
    pub tracer: Option<ResidentTraceInfoTracer>,
    /// Weak session name and index pairs, in session enumeration order.
    /// `None` denotes the legacy `default` atom; `Some(0)` is the first
    /// custom session's numeric weak index, not the legacy session.
    pub sessions: Vec<(erly_symbols::Atom, Option<u64>)>,
}

/// One selected process-introspection result after caller-owned ingress.
///
/// `Undefined` is the OTP dead-target fallback. `Term` owns a detached process
/// snapshot. `TraceInfo` retains canonical identities, scalars, and existing
/// semantic source owners until the requester builds its result.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "retain the exact Fragment result without allocating on ingress or refusal"
)]
pub enum ResidentIntrospectResult {
    /// The target disappeared before serving the ordered request.
    Undefined,
    /// The target served one snapshot and detached it from its process heap.
    Term(DetachedTerm),
    /// Immutable trace state containing no process word or registry handle.
    TraceInfo(Result<ResidentTraceInfoSnapshot, ResidentTraceInfoFailure>),
}

impl ResidentIntrospectResult {
    /// Consume the result into its optional detached owner.
    #[must_use]
    pub fn into_detached(self) -> Option<DetachedTerm> {
        match self {
            Self::Undefined | Self::TraceInfo(_) => None,
            Self::Term(value) => Some(value),
        }
    }
}

#[derive(Default)]
struct ResidentIntrospectReplyState {
    result: Option<ResidentIntrospectResult>,
    waker: Option<std::task::Waker>,
}

/// Typed one-shot cell shared only by the unique selected introspection
/// producer, its caller-side wait, and the stable requester-ingress fence.
///
/// The ready payload is either the scalar dead-target fallback or one
/// move-only [`DetachedTerm`]. No process word or raw owner coordinate,
/// or heap authority crosses this cell.
#[doc(hidden)]
struct ResidentIntrospectReplyCell {
    state: Arc<Mutex<ResidentIntrospectReplyState>>,
}

impl ResidentIntrospectReplyCell {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ResidentIntrospectReplyState::default())),
        }
    }

    fn settle(&self, result: ResidentIntrospectResult) -> Option<std::task::Waker> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.result.is_some() {
            return None;
        }
        state.result = Some(result);
        state.waker.take()
    }
}

/// Unique producer for one selected process-introspection answer.
///
/// Accepted requests convert this producer into a stable caller-ingress
/// [`ResidentIntrospectReplyFence`]. Dropping an unconverted producer fails
/// closed with the OTP `undefined` result so no admitted trap can strand.
#[doc(hidden)]
pub struct ResidentIntrospectReplyAck {
    cell: Option<ResidentIntrospectReplyCell>,
}

impl ResidentIntrospectReplyAck {
    /// Create one unique producer and its caller-side wait.
    #[must_use]
    pub fn channel() -> (Self, ResidentIntrospectReplyWait) {
        let cell = ResidentIntrospectReplyCell::new();
        (
            Self {
                cell: Some(ResidentIntrospectReplyCell {
                    state: Arc::clone(&cell.state),
                }),
            },
            ResidentIntrospectReplyWait { cell },
        )
    }

    /// Convert the accepted request into its stable caller-ingress terminal.
    #[must_use]
    #[allow(
        clippy::missing_panics_doc,
        reason = "a consumed unique producer always owns its completion state"
    )]
    pub fn into_reply_fence(mut self) -> ResidentIntrospectReplyFence {
        ResidentIntrospectReplyFence {
            cell: self
                .cell
                .take()
                .expect("unique reply producer owns its cell"),
            result: ResidentIntrospectResult::Undefined,
            armed: true,
        }
    }
}

impl Drop for ResidentIntrospectReplyAck {
    fn drop(&mut self) {
        if let Some(cell) = &self.cell
            && let Some(waker) = cell.settle(ResidentIntrospectResult::Undefined)
        {
            waker.wake();
        }
    }
}

impl std::fmt::Debug for ResidentIntrospectReplyAck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidentIntrospectReplyAck")
            .field("armed", &self.cell.is_some())
            .finish_non_exhaustive()
    }
}

/// Unique caller-ingress terminal for one selected introspection reply.
///
/// The fence is born with `undefined`. Target service replaces that scalar
/// fallback with one detached snapshot immediately before publishing the fence
/// through the requester's arrival route. Only requester-side signal folding
/// completes the wait.
#[doc(hidden)]
pub struct ResidentIntrospectReplyFence {
    cell: ResidentIntrospectReplyCell,
    result: ResidentIntrospectResult,
    armed: bool,
}

impl ResidentIntrospectReplyFence {
    /// Select the served target result before stable reply publication.
    pub fn select_result(&mut self, result: DetachedTerm) {
        self.result = ResidentIntrospectResult::Term(result);
    }

    /// Select an immutable trace-info snapshot before caller-ingress publication.
    pub fn select_trace_info(
        &mut self,
        snapshot: Result<ResidentTraceInfoSnapshot, ResidentTraceInfoFailure>,
    ) {
        self.result = ResidentIntrospectResult::TraceInfo(snapshot);
    }

    /// Complete the caller wait after this fence reaches caller-owned ingress.
    pub fn complete(mut self) {
        self.armed = false;
        let result = core::mem::replace(&mut self.result, ResidentIntrospectResult::Undefined);
        if let Some(waker) = self.cell.settle(result) {
            waker.wake();
        }
    }
}

impl Drop for ResidentIntrospectReplyFence {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(waker) = self.cell.settle(ResidentIntrospectResult::Undefined) {
            waker.wake();
        }
    }
}

impl std::fmt::Debug for ResidentIntrospectReplyFence {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResidentIntrospectReplyFence")
            .field(
                "served",
                &matches!(self.result, ResidentIntrospectResult::Term(_)),
            )
            .field("armed", &self.armed)
            .finish_non_exhaustive()
    }
}

/// Caller-side future for one selected process-introspection answer.
#[doc(hidden)]
pub struct ResidentIntrospectReplyWait {
    cell: ResidentIntrospectReplyCell,
}

impl std::future::Future for ResidentIntrospectReplyWait {
    type Output = ResidentIntrospectResult;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let mut state = self
            .cell
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(result) = state.result.take() {
            return std::task::Poll::Ready(result);
        }
        if state
            .waker
            .as_ref()
            .is_none_or(|registered| !registered.will_wake(context.waker()))
        {
            state.waker = Some(context.waker().clone());
        }
        std::task::Poll::Pending
    }
}

impl CrossSchedSignal {
    /// The owning-scheduler-local pid this signal is destined for.
    ///
    /// The router uses this to pick the destination scheduler's inbox via the
    /// routing function.
    pub fn target(&self) -> &Pid {
        match self {
            CrossSchedSignal::SelectedTimerAccess { requester, .. } => requester,
            CrossSchedSignal::SelectedTimerPause { recipient, .. } => recipient,
            CrossSchedSignal::SelectedSchedulerOnlineComplete { target, .. }
            | CrossSchedSignal::SelectedTimerInfo { target, .. }
            | CrossSchedSignal::SelectedReceiveTimeout { target, .. }
            | CrossSchedSignal::SelectedFiberWake { target, .. }
            | CrossSchedSignal::SelectedMailboxAwaitTimeout { target, .. } => target,
            CrossSchedSignal::Send { target, .. }
            | CrossSchedSignal::Link { target, .. }
            | CrossSchedSignal::Unlink { target, .. }
            | CrossSchedSignal::UnlinkAck { target, .. }
            | CrossSchedSignal::Monitor { target, .. }
            | CrossSchedSignal::Demonitor { target, .. }
            | CrossSchedSignal::MonitorDown { target, .. }
            | CrossSchedSignal::Exit { target, .. }
            | CrossSchedSignal::GroupLeader { target, .. }
            | CrossSchedSignal::IntrospectReply { target, .. }
            | CrossSchedSignal::ReleaseSuspend { target, .. }
            | CrossSchedSignal::SetTraceFlags { target, .. } => target,

            CrossSchedSignal::AutoloadReady { target } => target,
            CrossSchedSignal::PortMonitorDown(down) => down.target(),
            CrossSchedSignal::SelectedPortDemonitorAck(ack) => ack.target(),
        }
    }
}

#[derive(Default)]
struct ProcessLivenessState {
    result: Option<bool>,
    waker: Option<std::task::Waker>,
}

fn settle_process_liveness(
    state: &std::sync::Arc<std::sync::Mutex<ProcessLivenessState>>,
    result: bool,
) -> Option<std::task::Waker> {
    let mut state = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.result.is_some() {
        return None;
    }
    state.result = Some(result);
    state.waker.take()
}

/// Unique producer for one ordered process-liveness answer.
///
/// The request carrier cannot complete the caller directly. It must first be
/// converted into a [`ProcessLivenessReplyFence`], which is admitted through
/// the requester's exact arrival route before completion. Dropping either unique
/// half fails closed so retirement cannot strand a caller.
pub struct ProcessLivenessAck {
    state: Option<std::sync::Arc<std::sync::Mutex<ProcessLivenessState>>>,
}

impl ProcessLivenessAck {
    /// Create one unique completion producer and its caller-side wait.
    #[must_use]
    pub fn channel() -> (Self, ProcessLivenessWait) {
        let state = std::sync::Arc::new(std::sync::Mutex::new(ProcessLivenessState::default()));
        (
            Self {
                state: Some(std::sync::Arc::clone(&state)),
            },
            ProcessLivenessWait { state },
        )
    }

    /// Convert the accepted request into its arrival reply fence.
    #[must_use]
    #[allow(
        clippy::missing_panics_doc,
        reason = "a consumed unique producer always owns its completion state"
    )]
    pub fn into_reply_fence(mut self) -> ProcessLivenessReplyFence {
        ProcessLivenessReplyFence {
            state: self
                .state
                .take()
                .expect("unique reply producer owns its state"),
            result: false,
            armed: true,
        }
    }
}

/// Unique caller-ingress terminal for one ordered liveness reply.
///
/// The fence is born with the dead-target result. A target that survives the
/// request prefix marks it alive before publishing this fence through the
/// requester's arrival route. Only the requester-side signal fold calls
/// [`Self::complete`].
pub struct ProcessLivenessReplyFence {
    state: std::sync::Arc<std::sync::Mutex<ProcessLivenessState>>,
    result: bool,
    armed: bool,
}

impl ProcessLivenessReplyFence {
    /// Whether this reply completes the exact retained caller wait.
    ///
    /// Matching observes the existing completion identity without retaining a
    /// new owner or selecting a result.
    #[must_use]
    pub fn matches_wait(&self, wait: &ProcessLivenessWait) -> bool {
        std::sync::Arc::ptr_eq(&self.state, &wait.state)
    }

    /// Select the live-target result before stable reply publication.
    pub fn mark_alive(&mut self) {
        self.result = true;
    }

    /// Complete the caller wait after the reply reaches caller-owned ingress.
    pub fn complete(mut self) {
        self.armed = false;
        let wake = settle_process_liveness(&self.state, self.result);
        if let Some(waker) = wake {
            waker.wake();
        }
    }
}

impl Drop for ProcessLivenessReplyFence {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let wake = settle_process_liveness(&self.state, false);
        if let Some(waker) = wake {
            waker.wake();
        }
    }
}

impl std::fmt::Debug for ProcessLivenessReplyFence {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessLivenessReplyFence")
            .field("result", &self.result)
            .field("armed", &self.armed)
            .finish_non_exhaustive()
    }
}

impl Drop for ProcessLivenessAck {
    fn drop(&mut self) {
        if let Some(state) = &self.state
            && let Some(waker) = settle_process_liveness(state, false)
        {
            waker.wake();
        }
    }
}

impl std::fmt::Debug for ProcessLivenessAck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessLivenessAck")
            .field("armed", &self.state.is_some())
            .finish_non_exhaustive()
    }
}

/// Caller-side future for one ordered process-liveness answer.
#[derive(Clone)]
pub struct ProcessLivenessWait {
    state: std::sync::Arc<std::sync::Mutex<ProcessLivenessState>>,
}

impl ProcessLivenessWait {
    /// Whether the unique producer has selected its boolean result.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .result
            .is_some()
    }

    /// Read the selected boolean without consuming the shared wait handle.
    #[must_use]
    pub fn result(&self) -> Option<bool> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .result
    }
}

impl std::fmt::Debug for ProcessLivenessWait {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessLivenessWait")
            .field("result", &self.result())
            .finish()
    }
}

impl std::future::Future for ProcessLivenessWait {
    type Output = bool;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(result) = state.result {
            return std::task::Poll::Ready(result);
        }
        if state
            .waker
            .as_ref()
            .is_none_or(|registered| !registered.will_wake(context.waker()))
        {
            state.waker = Some(context.waker().clone());
        }
        std::task::Poll::Pending
    }
}

/// Closed caller result from one selected suspension control request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProcessSuspensionResult {
    /// A suspend or resume changes this caller's hold.
    True,
    /// `unless_suspending` finds an existing caller hold.
    False,
    /// The target is gone, or the caller has no hold to resume.
    Badarg,
    /// An asynchronous conditional hold finds its prior target has died.
    DeadUnlessSuspending,
    /// Relationship count or allocation admission refuses another hold.
    SystemLimit,
    /// A retained request or reply retires before owner settlement.
    Cancelled,
}

#[derive(Default)]
struct ProcessSuspensionState {
    result: Option<ProcessSuspensionResult>,
    waker: Option<std::task::Waker>,
}

fn settle_process_suspension(
    state: &std::sync::Arc<std::sync::Mutex<ProcessSuspensionState>>,
    result: ProcessSuspensionResult,
) -> Option<std::task::Waker> {
    let mut state = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.result.is_some() {
        return None;
    }
    state.result = Some(result);
    state.waker.take()
}

/// Recipient-owned timer arm outcome, without a process-heap result.
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedTimerArmResult {
    /// The recipient admitted the timer under this wheel-routable reference.
    Armed(Ref),
    /// Cohort, wheel or result preparation refused before timer publication.
    SystemLimit,
}

/// Unique producer retained by the original recipient's timer-arm request.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedTimerArmAck {
    reply: tokio::sync::oneshot::Sender<SelectedTimerArmResult>,
}

impl SelectedTimerArmAck {
    /// Pair an original arm request with its caller's no-timer default.
    pub fn channel(default_ref: Ref) -> (Self, SelectedTimerArmWait) {
        let (reply, receiver) = tokio::sync::oneshot::channel();
        (
            Self { reply },
            SelectedTimerArmWait {
                receiver,
                default_ref,
            },
        )
    }

    /// Publish one owner-selected result after timer and cohort commit.
    pub fn complete(self, result: SelectedTimerArmResult) {
        let _ = self.reply.send(result);
    }
}

/// Original caller wait; dropping it never retracts an accepted timer arm.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedTimerArmWait {
    receiver: tokio::sync::oneshot::Receiver<SelectedTimerArmResult>,
    default_ref: Ref,
}

impl std::future::Future for SelectedTimerArmWait {
    type Output = SelectedTimerArmResult;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        match std::pin::Pin::new(&mut self.receiver).poll(cx) {
            std::task::Poll::Ready(Ok(result)) => std::task::Poll::Ready(result),
            std::task::Poll::Ready(Err(_)) => {
                std::task::Poll::Ready(SelectedTimerArmResult::Armed(self.default_ref.clone()))
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

/// Unique producer for one ordered process-suspension answer.
///
/// The request carrier cannot complete the caller directly. It must first be
/// converted into a [`ProcessSuspensionReplyFence`], which is admitted through
/// the requester's exact arrival route before completion. Dropping either unique
/// half fails closed so retirement cannot strand a caller.
pub struct ProcessSuspensionAck {
    state: Option<std::sync::Arc<std::sync::Mutex<ProcessSuspensionState>>>,
}

impl ProcessSuspensionAck {
    /// Create one unique completion producer and its caller-side wait.
    #[must_use]
    pub fn channel() -> (Self, ProcessSuspensionWait) {
        let state = std::sync::Arc::new(std::sync::Mutex::new(ProcessSuspensionState::default()));
        (
            Self {
                state: Some(std::sync::Arc::clone(&state)),
            },
            ProcessSuspensionWait { state },
        )
    }

    /// Convert the accepted request into its arrival reply fence.
    #[must_use]
    #[allow(
        clippy::missing_panics_doc,
        reason = "a consumed unique producer always owns its completion state"
    )]
    pub fn into_reply_fence(mut self) -> ProcessSuspensionReplyFence {
        ProcessSuspensionReplyFence {
            state: self
                .state
                .take()
                .expect("unique reply producer owns its state"),
            result: ProcessSuspensionResult::Cancelled,
            armed: true,
        }
    }
}

/// Unique caller-ingress terminal for one ordered suspension reply.
///
/// The fence is born with the cancellation result. A target that survives the
/// request prefix selects its result before publishing this fence through the
/// requester's arrival route. Only the requester-side signal fold calls
/// [`Self::complete`].
pub struct ProcessSuspensionReplyFence {
    state: std::sync::Arc<std::sync::Mutex<ProcessSuspensionState>>,
    result: ProcessSuspensionResult,
    armed: bool,
}

impl ProcessSuspensionReplyFence {
    /// Select the owner result before stable reply publication.
    pub fn select(&mut self, result: ProcessSuspensionResult) {
        self.result = result;
    }

    /// Inspect the selected result while folding caller-owned count settlement.
    #[must_use]
    pub fn result(&self) -> ProcessSuspensionResult {
        self.result
    }

    /// Complete the caller wait after the reply reaches caller-owned ingress.
    pub fn complete(mut self) {
        self.armed = false;
        let wake = settle_process_suspension(&self.state, self.result);
        if let Some(waker) = wake {
            waker.wake();
        }
    }
}

impl Drop for ProcessSuspensionReplyFence {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let wake = settle_process_suspension(&self.state, ProcessSuspensionResult::Cancelled);
        if let Some(waker) = wake {
            waker.wake();
        }
    }
}

impl std::fmt::Debug for ProcessSuspensionReplyFence {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessSuspensionReplyFence")
            .field("result", &self.result)
            .field("armed", &self.armed)
            .finish_non_exhaustive()
    }
}

impl Drop for ProcessSuspensionAck {
    fn drop(&mut self) {
        if let Some(state) = &self.state
            && let Some(waker) =
                settle_process_suspension(state, ProcessSuspensionResult::Cancelled)
        {
            waker.wake();
        }
    }
}

impl std::fmt::Debug for ProcessSuspensionAck {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessSuspensionAck")
            .field("armed", &self.state.is_some())
            .finish_non_exhaustive()
    }
}

/// Caller-side future for one ordered process-suspension answer.
#[derive(Clone)]
pub struct ProcessSuspensionWait {
    state: std::sync::Arc<std::sync::Mutex<ProcessSuspensionState>>,
}

impl ProcessSuspensionWait {
    /// Whether the unique producer has selected its control result.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .result
            .is_some()
    }

    /// Read the selected control result without consuming the shared wait handle.
    #[must_use]
    pub fn result(&self) -> Option<ProcessSuspensionResult> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .result
    }
}

impl std::fmt::Debug for ProcessSuspensionWait {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessSuspensionWait")
            .field("result", &self.result())
            .finish()
    }
}

impl std::future::Future for ProcessSuspensionWait {
    type Output = ProcessSuspensionResult;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(result) = state.result {
            return std::task::Poll::Ready(result);
        }
        if state
            .waker
            .as_ref()
            .is_none_or(|registered| !registered.will_wake(context.waker()))
        {
            state.waker = Some(context.waker().clone());
        }
        std::task::Poll::Pending
    }
}

// ---------------------------------------------------------------------------
// MigrationOverride: the static initial-placement pid -> home directory.
// ---------------------------------------------------------------------------

/// Number of shards in the [`MigrationOverride`] map. A small power of two keeps
/// the index (`pid.id() % SHARDS`) a cheap mask and bounds lock contention.
const OVERRIDE_SHARDS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct LocalMigrationPid {
    id: u32,
    serial: u32,
}

/// Failure to retain the exact placement-override publication shard.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MigrationOverrideReservationError {
    /// The pid does not belong to this override directory's VM.
    ForeignPid,
    /// The exact pid already has an override entry.
    AlreadyPresent,
    /// The exact shard could not retain capacity for a fresh entry.
    Capacity,
}

/// A move-only placement override whose fallible allocation is complete.
///
/// The token retains the exact pid shard from validation through publication.
/// Dropping it writes nothing. [`Self::publish`] has no fallible branch and is
/// suitable for the no-error tail of a larger admission transaction.
#[doc(hidden)]
#[must_use = "dropping a prepared placement override publishes nothing"]
pub struct PreparedMigrationOverride<'a> {
    owner: &'a MigrationOverride,
    guard: RwLockWriteGuard<'a, std::collections::HashMap<LocalMigrationPid, usize>>,
    key: LocalMigrationPid,
    home: usize,
}

impl PreparedMigrationOverride<'_> {
    /// Publish the retained exact-shard update.
    ///
    /// # Panics
    ///
    /// Panics if the fresh key became occupied despite this token holding its
    /// exclusive write guard.
    pub fn publish(mut self) {
        let replaced = self.guard.insert(self.key, self.home).is_some();
        assert!(
            !replaced,
            "a retained fresh placement-override key cannot change before publication"
        );
        self.owner.len.fetch_add(1, Ordering::AcqRel);
        #[cfg(feature = "test-observability")]
        {
            self.owner
                .observation
                .publications
                .fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl LocalMigrationPid {
    fn from_pid(pid: &Pid, domain: &dreamvm_term::VmIdentityDomain) -> Option<Self> {
        let (id, serial) = pid.local_parts(domain)?;
        Some(Self { id, serial })
    }
}

/// The static initial-placement `pid -> home-scheduler-index` override directory.
///
/// The normal home resolver is the pure function `pid.id() % N`. A scheduler
/// may choose another home before publishing a fresh process, so the resolver
/// consults this directory after the pure function:
///
/// ```text
/// home_of(pid) = override.get(pid).unwrap_or_else(|| pid.id() % N)
/// ```
///
/// # Single-scheduler fast path
///
/// The directory is empty until initial placement selects a non-default home.
/// The fast path is an
/// `is_empty()`-guarded read: with no entries, [`Self::get`] returns `None`
/// without touching a shard lock, so the resolver collapses back to the pure
/// `pid.id() % N` function. At N=1 there is no non-default home, so no entry is ever
/// written, the `is_empty()` guard is always `true`, and the resolver is
/// equivalent to the pure resolver. The guard reads one `AtomicUsize`; the
/// per-shard `RwLock`s are touched only after placement registers an entry.
///
/// # Structure
///
/// `OVERRIDE_SHARDS` independent `RwLock<HashMap<LocalMigrationPid, usize>>`
/// shards, indexed
/// by `pid.id() % SHARDS`. The sharded-`RwLock` choice (over `dashmap`) avoids a
/// new dependency, mirroring [`Channel`]'s hand-rolled `Arc<Mutex<Vec>>`.
/// The map is `Arc`-shared across all schedulers
/// via `Environment`, the one place the N schedulers coordinate.
///
/// # Entry lifecycle
///
/// Written before a freshly admitted process publishes on a non-default home
/// and removed at process exit. A prepared publication rejects an occupied key,
/// so live placement never changes through this directory.
pub struct MigrationOverride {
    /// The one VM whose local pids may enter this routing directory.
    identity_domain: dreamvm_term::VmIdentityDomain,
    /// Per-shard `pid -> home-index` maps. Empty until the first override.
    /// Keys are derived only after exact-domain validation and remain stable
    /// across node activation.
    shards: Vec<RwLock<std::collections::HashMap<LocalMigrationPid, usize>>>,
    /// Total live entries across all shards. The `is_empty()` fast-path guard:
    /// `home_of` reads this one atomic and skips the shard lock entirely when it
    /// is zero, so the default-placement case
    /// pays one acquire atomic load, never a lock.
    len: AtomicUsize,
    /// Shared-directory counters, absent from ordinary builds.
    #[cfg(feature = "test-observability")]
    observation: MigrationOverrideCounters,
}

/// Stopped-VM snapshot of physical placement-override operations.
///
/// One directory is shared by every scheduler. Read or take this snapshot only
/// after every scheduler that can resolve or publish residency has stopped.
/// This is not a route-epoch observer: the current directory stores only the
/// latest `pid -> home` value and has no versioned route authority.
#[cfg(feature = "test-observability")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MigrationOverrideSnapshot {
    lookups: u64,
    hits: u64,
    misses: u64,
    empty_fast_path_misses: u64,
    publications: u64,
    removal_attempts: u64,
    removals: u64,
}

#[cfg(feature = "test-observability")]
impl MigrationOverrideSnapshot {
    /// Override lookups, including the empty-directory fast path.
    pub const fn lookups(self) -> u64 {
        self.lookups
    }
    /// Lookups that found a published override.
    pub const fn hits(self) -> u64 {
        self.hits
    }
    /// Lookups that used no override.
    pub const fn misses(self) -> u64 {
        self.misses
    }
    /// Misses resolved without taking a shard lock because the map was empty.
    pub const fn empty_fast_path_misses(self) -> u64 {
        self.empty_fast_path_misses
    }
    /// Valid `pid -> home` publications.
    pub const fn publications(self) -> u64 {
        self.publications
    }
    /// Valid removal attempts, including pids without an override.
    pub const fn removal_attempts(self) -> u64 {
        self.removal_attempts
    }
    /// Removal attempts that scrubbed an existing entry.
    pub const fn removals(self) -> u64 {
        self.removals
    }
}

#[cfg(feature = "test-observability")]
struct MigrationOverrideCounters {
    lookups: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    empty_fast_path_misses: AtomicU64,
    publications: AtomicU64,
    removal_attempts: AtomicU64,
    removals: AtomicU64,
}

#[cfg(feature = "test-observability")]
impl Default for MigrationOverrideCounters {
    fn default() -> Self {
        Self {
            lookups: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            empty_fast_path_misses: AtomicU64::new(0),
            publications: AtomicU64::new(0),
            removal_attempts: AtomicU64::new(0),
            removals: AtomicU64::new(0),
        }
    }
}

#[cfg(feature = "test-observability")]
impl MigrationOverrideCounters {
    fn read(counter: &AtomicU64) -> u64 {
        counter.load(Ordering::Relaxed)
    }

    fn take(counter: &AtomicU64) -> u64 {
        counter.swap(0, Ordering::Relaxed)
    }

    fn snapshot(&self) -> MigrationOverrideSnapshot {
        MigrationOverrideSnapshot {
            lookups: Self::read(&self.lookups),
            hits: Self::read(&self.hits),
            misses: Self::read(&self.misses),
            empty_fast_path_misses: Self::read(&self.empty_fast_path_misses),
            publications: Self::read(&self.publications),
            removal_attempts: Self::read(&self.removal_attempts),
            removals: Self::read(&self.removals),
        }
    }

    fn take_snapshot(&self) -> MigrationOverrideSnapshot {
        MigrationOverrideSnapshot {
            lookups: Self::take(&self.lookups),
            hits: Self::take(&self.hits),
            misses: Self::take(&self.misses),
            empty_fast_path_misses: Self::take(&self.empty_fast_path_misses),
            publications: Self::take(&self.publications),
            removal_attempts: Self::take(&self.removal_attempts),
            removals: Self::take(&self.removals),
        }
    }
}

impl MigrationOverride {
    /// Create an empty override directory (no entries; the pure-resolver fast
    /// path is active).
    pub fn new(identity_domain: dreamvm_term::VmIdentityDomain) -> Self {
        let mut shards = Vec::with_capacity(OVERRIDE_SHARDS);
        for _ in 0..OVERRIDE_SHARDS {
            shards.push(RwLock::new(std::collections::HashMap::new()));
        }
        MigrationOverride {
            identity_domain,
            shards,
            len: AtomicUsize::new(0),
            #[cfg(feature = "test-observability")]
            observation: MigrationOverrideCounters::default(),
        }
    }

    #[inline]
    fn shard_index(pid: LocalMigrationPid) -> usize {
        (pid.id as usize) % OVERRIDE_SHARDS
    }

    /// `true` when no override entry exists -- the pure `pid.id() % N` resolver is
    /// authoritative. One acquire atomic load; no shard lock.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len.load(Ordering::Acquire) == 0
    }

    /// The overridden home index for `pid`, or `None` when the pure resolver
    /// applies. Short-circuits on the `is_empty` guard so the default-placement path
    /// never takes a shard read lock.
    #[inline]
    pub fn get(&self, pid: &Pid) -> Option<usize> {
        #[cfg(feature = "test-observability")]
        self.observation.lookups.fetch_add(1, Ordering::Relaxed);
        if self.is_empty() {
            #[cfg(feature = "test-observability")]
            {
                self.observation.misses.fetch_add(1, Ordering::Relaxed);
                self.observation
                    .empty_fast_path_misses
                    .fetch_add(1, Ordering::Relaxed);
            }
            return None;
        }
        let Some(key) = LocalMigrationPid::from_pid(pid, &self.identity_domain) else {
            #[cfg(feature = "test-observability")]
            self.observation.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        let shard = &self.shards[Self::shard_index(key)];
        let guard = shard
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = guard.get(&key).copied();
        #[cfg(feature = "test-observability")]
        if result.is_some() {
            self.observation.hits.fetch_add(1, Ordering::Relaxed);
        } else {
            self.observation.misses.fetch_add(1, Ordering::Relaxed);
        }
        result
    }

    /// Retain the exact shard and capacity needed to publish a fresh override.
    ///
    /// Dropping the returned token changes neither the directory nor its
    /// non-empty fast-path guard. The fresh key is validated and one slot is
    /// reserved while retaining the shard write lock.
    #[doc(hidden)]
    pub fn prepare_fresh_set(
        &self,
        pid: &Pid,
        home: usize,
    ) -> Result<PreparedMigrationOverride<'_>, MigrationOverrideReservationError> {
        let key = LocalMigrationPid::from_pid(pid, &self.identity_domain)
            .ok_or(MigrationOverrideReservationError::ForeignPid)?;
        let shard = &self.shards[Self::shard_index(key)];
        let mut guard = shard
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.contains_key(&key) {
            return Err(MigrationOverrideReservationError::AlreadyPresent);
        }
        guard
            .try_reserve(1)
            .map_err(|_| MigrationOverrideReservationError::Capacity)?;
        Ok(PreparedMigrationOverride {
            owner: self,
            guard,
            key,
            home,
        })
    }

    /// Scrub `pid`'s entry at process exit. This is a no-op when initial
    /// placement used the pure resolver.
    pub fn remove(&self, pid: &Pid) -> bool {
        let Some(key) = LocalMigrationPid::from_pid(pid, &self.identity_domain) else {
            return false;
        };
        #[cfg(feature = "test-observability")]
        self.observation
            .removal_attempts
            .fetch_add(1, Ordering::Relaxed);
        // Fast path: nothing to scrub if placement has never registered an
        // entry. Avoids a write lock on every process exit at N=1.
        if self.is_empty() {
            return true;
        }
        let shard = &self.shards[Self::shard_index(key)];
        let mut guard = shard
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.remove(&key).is_some() {
            self.len.fetch_sub(1, Ordering::AcqRel);
            #[cfg(feature = "test-observability")]
            self.observation.removals.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    /// Snapshot physical override operations after every scheduler stops.
    #[cfg(feature = "test-observability")]
    pub fn observation(&self) -> MigrationOverrideSnapshot {
        self.observation.snapshot()
    }

    /// Take and reset physical override operations after every scheduler stops.
    #[cfg(feature = "test-observability")]
    pub fn take_observation(&self) -> MigrationOverrideSnapshot {
        self.observation.take_snapshot()
    }
}

impl std::fmt::Debug for MigrationOverride {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MigrationOverride")
            .field("entries", &self.len.load(Ordering::Acquire))
            .field("shards", &self.shards.len())
            .finish()
    }
}

// CrossSchedulerActivity - source-owned quiescence generations.

/// Per-source generations for work routed between sibling schedulers.
///
/// Every scheduler advances only the cell matching its home index. Padding
/// keeps concurrently active sources off the same 64-byte or 128-byte cache
/// line, while a quiescence fence snapshots every source to detect work which
/// crossed the scheduler boundary during its round. Sequential consistency is
/// retained from the original VM-wide generation counter: this type changes
/// the counter topology, not the fence's ordering contract.
pub struct CrossSchedulerActivity {
    sources: Box<[PaddedActivityGeneration]>,
    #[cfg(feature = "test-observability")]
    observed_advances: Box<[PaddedActivityGeneration]>,
}

/// Stopped-VM snapshot of source activity-generation advances.
///
/// The tracker is shared by process and host routing. Read or take it once
/// after every scheduler stops; do not merge one copy per scheduler.
#[cfg(feature = "test-observability")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CrossSchedulerActivitySnapshot {
    source_advances: Box<[u64]>,
}

#[cfg(feature = "test-observability")]
impl CrossSchedulerActivitySnapshot {
    /// Advances by source scheduler index.
    pub fn source_advances(&self) -> &[u64] {
        &self.source_advances
    }

    /// Advances across every source scheduler.
    pub fn total_advances(&self) -> u64 {
        self.source_advances
            .iter()
            .copied()
            .fold(0, u64::saturating_add)
    }
}

// 128-byte spacing is conservative across the 64-byte and 128-byte cache-line
// sizes used by DREAM's supported development and deployment hosts. The
// allocation is tiny (one cell per scheduler), and avoiding false sharing on
// this route-hot counter is more important than packing it densely.
#[repr(align(128))]
struct PaddedActivityGeneration(AtomicU64);

impl CrossSchedulerActivity {
    /// Create one source-owned activity generation per scheduler.
    ///
    /// # Panics
    ///
    /// Panics when `schedulers` is zero. A live scheduler set always has at
    /// least one participant.
    #[must_use]
    pub fn new(schedulers: usize) -> Self {
        assert!(schedulers > 0, "activity tracking needs a scheduler");
        let sources = (0..schedulers)
            .map(|_| PaddedActivityGeneration(AtomicU64::new(0)))
            .collect();
        Self {
            sources,
            #[cfg(feature = "test-observability")]
            observed_advances: (0..schedulers)
                .map(|_| PaddedActivityGeneration(AtomicU64::new(0)))
                .collect(),
        }
    }

    /// Record one cross-scheduler route initiated by `source_home`.
    ///
    /// # Panics
    ///
    /// Panics when `source_home` is not a scheduler represented by this
    /// tracker. Scheduler-set wiring installs matching home indices and tracker
    /// width as one construction invariant.
    #[inline]
    pub fn record(&self, source_home: usize) {
        self.sources[source_home].0.fetch_add(1, Ordering::SeqCst);
        #[cfg(feature = "test-observability")]
        self.observed_advances[source_home]
            .0
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Capture every source generation for a quiescence round.
    #[must_use]
    pub fn snapshot(&self) -> Box<[u64]> {
        self.sources
            .iter()
            .map(|source| source.0.load(Ordering::SeqCst))
            .collect()
    }

    /// Snapshot exact activity-generation advances after every scheduler stops.
    #[cfg(feature = "test-observability")]
    pub fn observation(&self) -> CrossSchedulerActivitySnapshot {
        CrossSchedulerActivitySnapshot {
            source_advances: self
                .observed_advances
                .iter()
                .map(|source| source.0.load(Ordering::Relaxed))
                .collect(),
        }
    }

    /// Take and reset observed advances after every scheduler stops.
    ///
    /// This resets only diagnostic counters. The generations used by the
    /// quiescence protocol remain monotone and untouched.
    #[cfg(feature = "test-observability")]
    pub fn take_observation(&self) -> CrossSchedulerActivitySnapshot {
        CrossSchedulerActivitySnapshot {
            source_advances: self
                .observed_advances
                .iter()
                .map(|source| source.0.swap(0, Ordering::Relaxed))
                .collect(),
        }
    }
}

// Prepared owned batches shared by queue wrappers.

/// An allocation-complete batch which can join an [`OwnedBatchQueue`] without
/// allocating or dropping an element.
///
/// Preparation owns both the entries and one private seal node. The seal node
/// is a one-element `Vec` because stable safe Rust exposes fallible `Vec`
/// reservation while a fallible `Box` allocation is not available. The queue
/// uses that node to retain its current ordinary-entry segment when the batch
/// commits.
///
/// This value registers no reservation with a destination. It can therefore
/// remain deferred indefinitely or be dropped without locking or mutating the
/// eventual queue.
#[doc(hidden)]
#[must_use = "a prepared owned batch must be committed or explicitly dropped"]
pub struct PreparedOwnedBatch<T> {
    entries: Vec<T>,
    seal: OwnedBatchSealLink<T>,
    limit: usize,
}

/// One allocation-complete segment retained behind the queue's current `Vec`.
struct OwnedBatchSeal<T> {
    entries: Vec<T>,
    next: Option<OwnedBatchSealLink<T>>,
}

/// Exactly one seal node stored in one fallibly allocated safe-Rust extent.
type OwnedBatchSealLink<T> = Vec<OwnedBatchSeal<T>>;

impl<T> PreparedOwnedBatch<T> {
    /// Prepare an already-filled entry vector and one private seal node.
    ///
    /// On seal-allocation failure, the exact supplied vector is returned
    /// unchanged beside the allocation error.
    ///
    /// # Errors
    ///
    /// Returns the allocation error and the unchanged input when the private
    /// seal node cannot be allocated.
    pub fn try_from_vec(
        entries: Vec<T>,
    ) -> Result<Self, (std::collections::TryReserveError, Vec<T>)> {
        let limit = entries.len();
        let seal = match try_owned_batch_seal() {
            Ok(seal) => seal,
            Err(error) => return Err((error, entries)),
        };
        Ok(Self {
            entries,
            seal,
            limit,
        })
    }

    /// Reserve an exact bounded entry census and one private seal node.
    ///
    /// [`Self::push_prepared`] can then fill at most `capacity` entries without
    /// another allocation.
    ///
    /// # Errors
    ///
    /// Returns the allocation error when either the entry storage or the
    /// private seal node cannot be allocated.
    pub fn try_with_capacity(capacity: usize) -> Result<Self, std::collections::TryReserveError> {
        let mut entries = Vec::new();
        entries.try_reserve_exact(capacity)?;
        let seal = try_owned_batch_seal()?;
        Ok(Self {
            entries,
            seal,
            limit: capacity,
        })
    }

    /// Add one entry within the census reserved by
    /// [`Self::try_with_capacity`].
    ///
    /// This operation performs no allocation.
    ///
    /// # Panics
    ///
    /// Panics when the prepared census is already full. A batch created by
    /// [`Self::try_from_vec`] begins full and therefore cannot accept another
    /// entry.
    pub fn push_prepared(&mut self, entry: T) {
        self.try_push_prepared(entry)
            .unwrap_or_else(|_| panic!("a prepared owned batch cannot exceed its reserved census"));
    }

    /// Add one entry when the prepared census still has a vacant slot.
    ///
    /// This is the non-panicking form used by lifecycle commits which must
    /// retain their close authority even when an internal census is stale. It
    /// performs no allocation and returns the exact entry on rejection.
    ///
    /// # Errors
    ///
    /// Returns `entry` unchanged when the prepared census is already full.
    pub fn try_push_prepared(&mut self, entry: T) -> Result<(), T> {
        if self.entries.len() >= self.limit {
            return Err(entry);
        }
        debug_assert!(self.entries.len() < self.entries.capacity());
        self.entries.push(entry);
        Ok(())
    }

    /// Number of entries currently retained by this batch.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Withdraw the last unpublished entry while retaining its admitted seal.
    /// No destination has adopted this batch and no payload is destroyed.
    #[doc(hidden)]
    pub fn pop_prepared(&mut self) -> Option<T> {
        self.entries.pop()
    }

    /// Whether this batch currently retains no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Recover every prepared entry without committing the destination seal.
    ///
    /// Abort paths call this only after releasing any destination lock. The
    /// entries remain in their original order and the unused seal contains no
    /// payload.
    #[doc(hidden)]
    pub fn into_entries(self) -> Vec<T> {
        self.entries
    }
}

fn try_owned_batch_seal<T>() -> Result<OwnedBatchSealLink<T>, std::collections::TryReserveError> {
    #[cfg(test)]
    if fail_next_owned_batch_seal() {
        return Err(Vec::<u8>::new()
            .try_reserve(usize::MAX)
            .expect_err("the injected capacity overflow must fail"));
    }

    let mut seal = Vec::new();
    seal.try_reserve_exact(1)?;
    seal.push(OwnedBatchSeal {
        entries: Vec::new(),
        next: None,
    });
    Ok(seal)
}

/// A purpose-neutral FIFO which accepts allocation-complete owned batches.
///
/// Ordinary [`Self::push`] calls append to the current `Vec`. A prepared batch
/// commit moves that current vector into the batch's preallocated seal node,
/// installs the batch vector as the new current segment, and links the seal at
/// the head of a newest-first segment chain. [`Self::drain`] reverses that
/// chain by pointer moves, so entries emerge in queue-mutation order across
/// ordinary pushes and any number of prepared commits.
///
/// This type owns no synchronization. A shared wrapper must serialize `push`,
/// `commit_prepared`, and `drain` under the same lock. The commit operation
/// performs no allocation and drops no `T`; a wrapper can check admission and
/// return a rejected [`PreparedOwnedBatch`] for destruction after releasing
/// its lock.
#[doc(hidden)]
pub struct OwnedBatchQueue<T> {
    restored_front: Option<T>,
    sealed_newest: Option<OwnedBatchSealLink<T>>,
    current: Vec<T>,
}

impl<T> OwnedBatchQueue<T> {
    /// Construct an empty queue.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            restored_front: None,
            sealed_newest: None,
            current: Vec::new(),
        }
    }

    /// Append one ordinary entry to the current segment.
    ///
    /// Like `Vec::push`, this operation may allocate. Publication paths which
    /// require an allocation-free commit use [`Self::commit_prepared`].
    pub fn push(&mut self, entry: T) {
        self.current.push(entry);
    }

    /// Join one allocation-complete batch in O(1) without allocation or
    /// element destruction.
    pub fn commit_prepared(&mut self, batch: PreparedOwnedBatch<T>) {
        let PreparedOwnedBatch {
            mut entries,
            mut seal,
            limit: _,
        } = batch;
        std::mem::swap(&mut self.current, &mut entries);
        let mut previous = self.sealed_newest.take();
        for node in &mut seal {
            node.entries = std::mem::take(&mut entries);
            node.next = previous.take();
        }
        self.sealed_newest = Some(seal);
    }

    /// Visit queued entries in FIFO order without changing the queue.
    ///
    /// This iterator allocates no traversal storage. Segment lookup is linear
    /// in the number of newer prepared commits, which keeps inspection outside
    /// the allocation-free publication contract.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        OwnedBatchIter {
            restored_front: self.restored_front.as_ref(),
            sealed_newest: self.sealed_newest.as_ref(),
            sealed_remaining: owned_batch_seal_count(self.sealed_newest.as_ref()),
            active: [].iter(),
            current: self.current.iter(),
        }
    }

    /// Retain only entries accepted by `keep`, preserving their FIFO order.
    ///
    /// The predicate visits entries in FIFO order. It may drop rejected
    /// entries and is therefore intended for callers which do not hold an
    /// externally reentrant queue lock.
    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        if self
            .restored_front
            .as_ref()
            .is_some_and(|entry| !keep(entry))
        {
            self.restored_front = None;
        }

        let seal_count = owned_batch_seal_count(self.sealed_newest.as_ref());
        for newest_depth in (0..seal_count).rev() {
            let mut cursor = self.sealed_newest.as_mut();
            for _ in 0..newest_depth {
                cursor = cursor
                    .and_then(|link| link.first_mut())
                    .and_then(|node| node.next.as_mut());
            }
            if let Some(node) = cursor.and_then(|link| link.first_mut()) {
                node.entries.retain(&mut keep);
            }
        }
        self.current.retain(keep);
    }

    /// Number of queued entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.restored_front
            .iter()
            .count()
            .saturating_add(owned_batch_sealed_len(self.sealed_newest.as_ref()))
            .saturating_add(self.current.len())
    }

    /// Whether this queue retains no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.restored_front.is_none()
            && self.current.is_empty()
            && owned_batch_sealed_len(self.sealed_newest.as_ref()) == 0
    }

    /// Remove and destroy every entry through the iterative owned drain.
    ///
    /// This method drops payloads. A synchronized wrapper must call it only
    /// after releasing any lock which payload destruction may reenter.
    pub fn clear(&mut self) {
        drop(self.drain());
    }

    /// Take every queued entry as one allocation-free, oldest-first iterator.
    ///
    /// The queue is empty when this method returns. The iterator owns each
    /// segment, so a mutex wrapper can release its lock before iteration or
    /// payload destruction.
    pub fn drain(&mut self) -> OwnedBatchDrain<T> {
        let len = self.len();
        let mut newest = self.sealed_newest.take();
        let mut oldest = None;
        while let Some(mut link) = newest {
            let mut next = None;
            for node in &mut link {
                next = node.next.take();
                node.next = oldest.take();
            }
            oldest = Some(link);
            newest = next;
        }
        OwnedBatchDrain {
            restored_front: self.restored_front.take(),
            sealed_oldest: oldest,
            current: Some(std::mem::take(&mut self.current)),
            active: None,
            len,
        }
    }

    /// Restore one uncommitted entry ahead of every currently queued entry.
    ///
    /// The single consumer uses this after a selected destination publication
    /// rejects before commit. Producers may have appended newer entries since
    /// the head was claimed, so the dedicated front slot preserves FIFO order
    /// without moving or reallocating either payload.
    ///
    /// # Errors
    ///
    /// Returns `entry` unchanged if another uncommitted entry already occupies
    /// the front slot.
    fn restore_entry_front(&mut self, entry: T) -> Result<(), T> {
        if self.restored_front.is_some() {
            return Err(entry);
        }
        self.restored_front = Some(entry);
        Ok(())
    }

    /// Restore an owned drain into an otherwise untouched empty queue.
    ///
    /// The operation relinks existing segment storage in O(number of prepared
    /// segments), without allocation, payload destruction, or panics. A queue
    /// wrapper can use it while retaining the same exclusive lock from drain
    /// through guarded-prefix processing.
    ///
    /// # Errors
    ///
    /// Returns the drain unchanged when the destination has received an entry
    /// or segment since it was drained.
    pub fn restore_front(
        &mut self,
        mut drain: OwnedBatchDrain<T>,
    ) -> Result<(), OwnedBatchDrain<T>> {
        if self.restored_front.is_some() || self.sealed_newest.is_some() || !self.current.is_empty()
        {
            return Err(drain);
        }

        let mut oldest = drain.sealed_oldest.take();
        if let Some(active) = drain.active.take() {
            match active {
                OwnedBatchActive::Sealed(mut link) => {
                    for node in &mut link {
                        node.entries.reverse();
                        node.next = oldest.take();
                    }
                    oldest = Some(link);
                }
                OwnedBatchActive::Current(mut entries) => {
                    entries.reverse();
                    drain.current = Some(entries);
                }
            }
        }

        let mut newest = None;
        while let Some(mut link) = oldest {
            let mut next = None;
            for node in &mut link {
                next = node.next.take();
                node.next = newest.take();
            }
            newest = Some(link);
            oldest = next;
        }

        self.restored_front = drain.restored_front.take();
        self.sealed_newest = newest;
        self.current = drain.current.take().unwrap_or_default();
        drain.len = 0;
        Ok(())
    }
}

fn owned_batch_seal_count<T>(mut newest: Option<&OwnedBatchSealLink<T>>) -> usize {
    let mut count = 0usize;
    while let Some(link) = newest {
        count = count.saturating_add(1);
        newest = link.first().and_then(|node| node.next.as_ref());
    }
    count
}

fn owned_batch_sealed_len<T>(mut newest: Option<&OwnedBatchSealLink<T>>) -> usize {
    let mut len = 0usize;
    while let Some(link) = newest {
        let Some(node) = link.first() else {
            break;
        };
        len = len.saturating_add(node.entries.len());
        newest = node.next.as_ref();
    }
    len
}

struct OwnedBatchIter<'a, T> {
    restored_front: Option<&'a T>,
    sealed_newest: Option<&'a OwnedBatchSealLink<T>>,
    sealed_remaining: usize,
    active: std::slice::Iter<'a, T>,
    current: std::slice::Iter<'a, T>,
}

impl<'a, T> Iterator for OwnedBatchIter<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(entry) = self.restored_front.take() {
            return Some(entry);
        }
        loop {
            if let Some(entry) = self.active.next() {
                return Some(entry);
            }
            if self.sealed_remaining == 0 {
                return self.current.next();
            }

            let mut cursor = self.sealed_newest;
            for _ in 1..self.sealed_remaining {
                cursor = cursor
                    .and_then(|link| link.first())
                    .and_then(|node| node.next.as_ref());
            }
            self.sealed_remaining -= 1;
            let Some(node) = cursor.and_then(|link| link.first()) else {
                continue;
            };
            self.active = node.entries.iter();
        }
    }
}

impl<T> std::iter::FusedIterator for OwnedBatchIter<'_, T> {}

impl<T> Default for OwnedBatchQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Drop for OwnedBatchQueue<T> {
    fn drop(&mut self) {
        drop(self.drain());
    }
}

/// Consuming oldest-first traversal of one [`OwnedBatchQueue`] drain.
#[doc(hidden)]
#[must_use = "a drained owned batch queue must be consumed or explicitly dropped"]
pub struct OwnedBatchDrain<T> {
    restored_front: Option<T>,
    sealed_oldest: Option<OwnedBatchSealLink<T>>,
    current: Option<Vec<T>>,
    active: Option<OwnedBatchActive<T>>,
    len: usize,
}

enum OwnedBatchActive<T> {
    Sealed(OwnedBatchSealLink<T>),
    Current(Vec<T>),
}

impl<T> OwnedBatchDrain<T> {
    fn empty() -> Self {
        Self {
            restored_front: None,
            sealed_oldest: None,
            current: None,
            active: None,
            len: 0,
        }
    }

    /// Restore one claimed entry ahead of the untouched drain suffix.
    ///
    /// This operation allocates and drops nothing.
    ///
    /// # Errors
    ///
    /// Returns `entry` unchanged if a previously restored entry still occupies
    /// the front slot.
    pub fn restore_front(&mut self, entry: T) -> Result<(), T> {
        if self.restored_front.is_some() {
            return Err(entry);
        }
        self.restored_front = Some(entry);
        self.len = self.len.saturating_add(1);
        Ok(())
    }

    /// Number of entries not yet consumed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether this drain has no unconsumed entry.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl<T> Iterator for OwnedBatchDrain<T> {
    type Item = T;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(entry) = self.restored_front.take() {
            self.len = self.len.saturating_sub(1);
            return Some(entry);
        }
        loop {
            if let Some(active) = self.active.as_mut() {
                let entry = match active {
                    OwnedBatchActive::Sealed(link) => {
                        link.first_mut().and_then(|node| node.entries.pop())
                    }
                    OwnedBatchActive::Current(entries) => entries.pop(),
                };
                if let Some(entry) = entry {
                    self.len = self.len.saturating_sub(1);
                    return Some(entry);
                }
                self.active = None;
            }
            if let Some(mut link) = self.sealed_oldest.take() {
                let mut next = None;
                for node in &mut link {
                    next = node.next.take();
                    node.entries.reverse();
                }
                self.sealed_oldest = next;
                self.active = Some(OwnedBatchActive::Sealed(link));
                continue;
            }
            let mut current = self.current.take()?;
            current.reverse();
            self.active = Some(OwnedBatchActive::Current(current));
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.len, Some(self.len))
    }
}

impl<T> std::iter::FusedIterator for OwnedBatchDrain<T> {}
impl<T> ExactSizeIterator for OwnedBatchDrain<T> {}

impl<T> Drop for OwnedBatchDrain<T> {
    fn drop(&mut self) {
        for entry in self.by_ref() {
            drop(entry);
        }
    }
}

#[cfg(test)]
thread_local! {
    static FAIL_NEXT_OWNED_BATCH_SEAL: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

#[cfg(test)]
fn fail_next_owned_batch_seal() -> bool {
    FAIL_NEXT_OWNED_BATCH_SEAL.with(|armed| armed.replace(false))
}

#[cfg(test)]
fn arm_owned_batch_seal_fault() {
    FAIL_NEXT_OWNED_BATCH_SEAL.with(|armed| armed.set(true));
}

#[cfg(all(test, not(loom)))]
mod owned_batch_tests {
    use super::*;
    use std::sync::Weak;

    fn prepared(values: Vec<u8>) -> PreparedOwnedBatch<u8> {
        PreparedOwnedBatch::try_from_vec(values)
            .unwrap_or_else(|_| panic!("the focused fixture allocates one seal node"))
    }

    #[test]
    fn prepared_commits_preserve_fifo_with_ordinary_entries() {
        let mut queue = OwnedBatchQueue::new();
        queue.push(1);
        queue.push(2);
        queue.commit_prepared(prepared(vec![3, 4]));
        queue.push(5);
        queue.commit_prepared(prepared(vec![6, 7]));
        queue.push(8);

        assert_eq!(
            queue.drain().collect::<Vec<_>>(),
            (1..=8).collect::<Vec<_>>()
        );
        assert!(queue.drain().next().is_none());
    }

    #[test]
    fn delayed_commit_survives_intervening_drains() {
        let delayed = prepared(vec![4, 5]);
        let mut queue = OwnedBatchQueue::new();
        queue.push(1);
        queue.push(2);
        assert_eq!(queue.drain().collect::<Vec<_>>(), vec![1, 2]);
        queue.push(3);
        assert_eq!(queue.drain().collect::<Vec<_>>(), vec![3]);

        queue.commit_prepared(delayed);
        queue.push(6);
        assert_eq!(queue.drain().collect::<Vec<_>>(), vec![4, 5, 6]);
    }

    #[test]
    fn partially_consumed_drain_restores_claim_and_suffix_before_later_pushes() {
        let mut queue = OwnedBatchQueue::new();
        queue.push(1);
        queue.commit_prepared(prepared(vec![2, 3]));
        queue.push(4);

        let mut drain = queue.drain();
        assert_eq!(drain.next(), Some(1));
        let claimed = drain.next().expect("the prepared segment has a front");
        drain
            .restore_front(claimed)
            .unwrap_or_else(|_| panic!("the claimed front slot is empty"));
        queue
            .restore_front(drain)
            .unwrap_or_else(|_| panic!("the exclusively drained queue is empty"));

        queue.push(5);
        assert_eq!(queue.iter().copied().collect::<Vec<_>>(), vec![2, 3, 4, 5]);
        assert_eq!(queue.len(), 4);
        assert_eq!(queue.drain().collect::<Vec<_>>(), vec![2, 3, 4, 5]);
    }

    #[test]
    fn restore_rejects_a_refilled_queue_without_consuming_either_side() {
        let mut queue = OwnedBatchQueue::new();
        queue.commit_prepared(prepared(vec![1, 2]));
        let drain = queue.drain();
        queue.push(3);

        let returned = queue
            .restore_front(drain)
            .expect_err("a refilled destination rejects restoration");
        assert_eq!(queue.iter().copied().collect::<Vec<_>>(), vec![3]);
        assert_eq!(returned.collect::<Vec<_>>(), vec![1, 2]);
    }

    #[test]
    fn inspection_retain_and_clear_preserve_segment_chronology() {
        let mut queue = OwnedBatchQueue::new();
        queue.push(1);
        queue.commit_prepared(prepared(vec![2, 3]));
        queue.push(4);
        queue.commit_prepared(prepared(vec![5]));
        queue.push(6);

        assert_eq!(
            queue.iter().copied().collect::<Vec<_>>(),
            (1..=6).collect::<Vec<_>>()
        );
        queue.retain(|entry| entry % 2 == 1);
        assert_eq!(queue.iter().copied().collect::<Vec<_>>(), vec![1, 3, 5]);
        assert_eq!(queue.len(), 3);

        queue.clear();
        assert!(queue.is_empty());
        assert!(queue.iter().next().is_none());
    }

    #[test]
    fn prepared_commit_drops_no_entries() {
        struct DropProbe(Arc<AtomicUsize>);

        impl Drop for DropProbe {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let mut queue = OwnedBatchQueue::new();
        queue.push(DropProbe(Arc::clone(&drops)));
        let batch = PreparedOwnedBatch::try_from_vec(vec![
            DropProbe(Arc::clone(&drops)),
            DropProbe(Arc::clone(&drops)),
        ])
        .unwrap_or_else(|_| panic!("the focused fixture allocates one seal node"));
        queue.commit_prepared(batch);
        assert_eq!(drops.load(Ordering::Relaxed), 0);

        drop(queue.drain());
        assert_eq!(drops.load(Ordering::Relaxed), 3);
    }

    struct RejectOwner {
        closed: bool,
        queue: OwnedBatchQueue<ReentrantDrop>,
    }

    struct ReentrantDrop {
        owner: Weak<Mutex<RejectOwner>>,
        observed_unlocked: Arc<AtomicBool>,
    }

    impl Drop for ReentrantDrop {
        fn drop(&mut self) {
            let unlocked = self
                .owner
                .upgrade()
                .is_some_and(|owner| owner.try_lock().is_ok());
            self.observed_unlocked.store(unlocked, Ordering::Relaxed);
        }
    }

    fn commit_if_open(
        owner: &Arc<Mutex<RejectOwner>>,
        batch: PreparedOwnedBatch<ReentrantDrop>,
    ) -> Result<(), PreparedOwnedBatch<ReentrantDrop>> {
        let mut guard = owner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.closed {
            return Err(batch);
        }
        guard.queue.commit_prepared(batch);
        Ok(())
    }

    #[test]
    fn closed_wrapper_returns_batch_for_reentrant_drop_after_unlock() {
        let observed_unlocked = Arc::new(AtomicBool::new(false));
        let owner = Arc::new(Mutex::new(RejectOwner {
            closed: true,
            queue: OwnedBatchQueue::new(),
        }));
        let entry = ReentrantDrop {
            owner: Arc::downgrade(&owner),
            observed_unlocked: Arc::clone(&observed_unlocked),
        };
        let batch = PreparedOwnedBatch::try_from_vec(vec![entry])
            .unwrap_or_else(|_| panic!("the focused fixture allocates one seal node"));

        let rejected = commit_if_open(&owner, batch).expect_err("the wrapper is closed");
        assert!(
            owner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .queue
                .drain()
                .next()
                .is_none(),
            "a rejected batch never touches the queue"
        );
        drop(rejected);
        assert!(observed_unlocked.load(Ordering::Relaxed));
    }

    #[test]
    fn preparation_reports_entry_and_seal_allocation_failures() {
        assert!(PreparedOwnedBatch::<u8>::try_with_capacity(usize::MAX).is_err());

        arm_owned_batch_seal_fault();
        let entries = vec![1, 2, 3];
        let returned = match PreparedOwnedBatch::try_from_vec(entries) {
            Ok(_) => panic!("the armed seal allocation must fail"),
            Err((_error, entries)) => entries,
        };
        assert_eq!(returned, vec![1, 2, 3]);

        arm_owned_batch_seal_fault();
        assert!(PreparedOwnedBatch::<u8>::try_with_capacity(4).is_err());
    }

    #[test]
    fn prepared_builder_fills_its_reserved_census_without_allocation() {
        let mut batch = PreparedOwnedBatch::try_with_capacity(3)
            .expect("the focused fixture reserves its exact census");
        assert!(batch.is_empty());
        batch.push_prepared(1);
        batch.push_prepared(2);
        batch.push_prepared(3);
        assert_eq!(batch.len(), 3);

        let mut queue = OwnedBatchQueue::new();
        queue.commit_prepared(batch);
        assert_eq!(queue.drain().collect::<Vec<_>>(), vec![1, 2, 3]);
    }

    #[test]
    fn prepared_builder_returns_an_entry_beyond_its_census() {
        let mut batch = PreparedOwnedBatch::try_with_capacity(1)
            .expect("the focused fixture reserves its exact census");
        assert_eq!(batch.try_push_prepared(1), Ok(()));
        assert_eq!(batch.try_push_prepared(2), Err(2));
        assert_eq!(batch.len(), 1);
    }
}

#[cfg(test)]
thread_local! {
    static YIELD_AFTER_CHANNEL_RESTORE_UNLOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// Channel<T> - the MPSC transport for each scheduler inbox.

struct ChannelInner<T> {
    queue: Mutex<OwnedBatchQueue<T>>,
    queued: AtomicUsize,
    receiver_open: AtomicBool,
}

type Inner<T> = Arc<ChannelInner<T>>;

/// A minimal multi-producer / single-consumer FIFO channel.
///
/// This is the transport for each cross-scheduler inbox. It follows the
/// [`crate::dist_inbox::DistInbox`] pattern: an `Arc`-shared queue plus a
/// pending count, split into a cloneable [`Sender`] (producers push) and a
/// single [`Receiver`] (the owning scheduler drains the whole buffer at a slot
/// boundary). The segmented queue also accepts a [`PreparedOwnedBatch`]
/// allocation-free under the same poison-recovering mutex. The pending count
/// lets empty scheduler slots skip the lock.
///
/// Generic over the payload so the inbox can carry `CrossSchedSignal` and the
/// loom harness can also exercise it with a cheap stand-in payload. `Channel` is
/// a zero-state factory (like [`crate::dist_inbox::DistInbox`]): the backing
/// buffer lives in the `(Sender, Receiver)` pair `new` returns.
pub struct Channel<T>(std::marker::PhantomData<T>);

/// The producer half of a [`Channel`]. Cloneable; every scheduler (and tokio
/// I/O task) holds a clone of the owning scheduler's sender.
pub struct Sender<T>(Inner<T>);

/// The consumer half of a [`Channel`]. Held by the owning scheduler, which
/// drains the buffer at each slot boundary.
pub struct Receiver<T>(Inner<T>);

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Sender(Arc::clone(&self.0))
    }
}

impl<T> Channel<T> {
    /// Create a matched `(sender, receiver)` pair sharing one backing buffer.
    ///
    /// Follows the `std::sync::mpsc::channel` ownership model: producers call
    /// [`Sender::send`]; the single consumer calls [`Receiver::drain`].
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> (Sender<T>, Receiver<T>) {
        let inner: Inner<T> = Arc::new(ChannelInner {
            queue: Mutex::new(OwnedBatchQueue::new()),
            queued: AtomicUsize::new(0),
            receiver_open: AtomicBool::new(true),
        });
        (Sender(Arc::clone(&inner)), Receiver(inner))
    }
}

impl<T> Sender<T> {
    /// Admit one value into the original queue, retaining it on refusal.
    ///
    /// # Errors
    /// Returns the original value on allocation refusal or receiver closure.
    ///
    /// # Panics
    /// Panics if the prepared single-value batch loses its unpublished entry,
    /// violating the channel's internal custody invariant.
    pub fn try_send_recovering(&self, value: T) -> Result<(), T> {
        let mut batch = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(batch) => batch,
            Err(_) => return Err(value),
        };
        batch.push_prepared(value);
        self.commit_prepared(batch).map_err(|batch| {
            batch
                .into_entries()
                .pop()
                .expect("one selected value remains unpublished")
        })
    }

    /// Enqueue one value. Never blocks beyond acquiring the lock for a single
    /// `Vec::push`.
    pub fn send(&self, value: T) {
        let mut guard = self
            .0
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.0.receiver_open.load(Ordering::Acquire) {
            drop(guard);
            drop(value);
            return;
        }
        guard.push(value);
        self.0.queued.fetch_add(1, Ordering::Release);
    }

    /// Commit one allocation-complete batch under the channel lock.
    ///
    /// Successful commit is O(1), allocation-free, and drops no payload. A
    /// closed receiver returns the untouched batch after releasing the queue
    /// lock so the caller controls where its payloads are destroyed.
    ///
    /// # Errors
    ///
    /// Returns `batch` unchanged when the receiver has closed.
    pub fn commit_prepared(
        &self,
        batch: PreparedOwnedBatch<T>,
    ) -> Result<(), PreparedOwnedBatch<T>> {
        let mut guard = self
            .0
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.0.receiver_open.load(Ordering::Acquire) {
            drop(guard);
            return Err(batch);
        }
        let len = batch.len();
        guard.commit_prepared(batch);
        self.0.queued.fetch_add(len, Ordering::Release);
        Ok(())
    }

    /// Hold receiver admission while a paired publication becomes durable.
    ///
    /// The batch stays private until [`PreparedSendCommit::commit`]. A caller
    /// can therefore publish a destination payload while this guard prevents a
    /// concurrent receiver close from overtaking the paired wake. Dropping an
    /// uncommitted guard unlocks the channel before destroying the batch.
    ///
    /// # Errors
    ///
    /// Returns `batch` unchanged when the receiver has already closed.
    #[doc(hidden)]
    pub fn begin_prepared_commit(
        &self,
        batch: PreparedOwnedBatch<T>,
    ) -> Result<PreparedSendCommit<'_, T>, PreparedOwnedBatch<T>> {
        let guard = self
            .0
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.0.receiver_open.load(Ordering::Acquire) {
            drop(guard);
            return Err(batch);
        }
        Ok(PreparedSendCommit {
            shared: &self.0,
            queue: Some(guard),
            batch: Some(batch),
        })
    }
}

/// One prepared channel batch holding receiver admission.
#[doc(hidden)]
#[must_use = "a prepared send commit must be committed or explicitly dropped"]
pub struct PreparedSendCommit<'sender, T> {
    shared: &'sender ChannelInner<T>,
    queue: Option<MutexGuard<'sender, OwnedBatchQueue<T>>>,
    batch: Option<PreparedOwnedBatch<T>>,
}

impl<T> PreparedSendCommit<'_, T> {
    /// Fill one previously reserved batch slot while receiver admission remains held.
    ///
    /// This is allocation-free. It lets a caller make a paired source admission
    /// durable only after the destination transport has proved it cannot close.
    #[doc(hidden)]
    pub fn try_push_prepared(&mut self, entry: T) -> Result<(), T> {
        let Some(batch) = self.batch.as_mut() else {
            return Err(entry);
        };
        batch.try_push_prepared(entry)
    }

    /// Release receiver admission and return the exact unpublished batch.
    /// Payload custody leaves the destination lock before an outer abort.
    #[doc(hidden)]
    pub fn into_uncommitted_batch(mut self) -> PreparedOwnedBatch<T> {
        drop(self.queue.take());
        self.batch
            .take()
            .expect("one uncommitted send retains its original batch")
    }

    /// Publish the prepared batch and release receiver admission.
    pub fn commit(mut self) {
        let Some(batch) = self.batch.take() else {
            return;
        };
        let len = batch.len();
        let Some(queue) = self.queue.as_mut() else {
            drop(batch);
            return;
        };
        queue.commit_prepared(batch);
        self.shared.queued.fetch_add(len, Ordering::Release);
    }
}

impl<T> Drop for PreparedSendCommit<'_, T> {
    fn drop(&mut self) {
        drop(self.queue.take());
        drop(self.batch.take());
    }
}

impl<T> Receiver<T> {
    /// Drain the whole buffer, returning queued values in FIFO order.
    pub fn drain(&self) -> Vec<T> {
        self.drain_owned().collect()
    }

    /// Drain the whole buffer as an allocation-free owned FIFO iterator.
    pub fn drain_owned(&self) -> OwnedBatchDrain<T> {
        if self.0.queued.load(Ordering::Acquire) == 0 {
            return OwnedBatchDrain::empty();
        }
        let mut guard = self
            .0
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let drained = guard.drain();
        self.0.queued.store(0, Ordering::Release);
        drained
    }

    /// Close receiver admission and return every value already accepted.
    ///
    /// VM-owned transports use this terminal instead of relying on `Drop` so
    /// payload-specific shutdown code can classify each accepted value. A
    /// concurrent prepared sender either commits before this lock is acquired
    /// and appears in the returned drain, or observes the closed receiver and
    /// recovers its unchanged batch.
    #[doc(hidden)]
    pub fn close_and_drain_owned(&self) -> OwnedBatchDrain<T> {
        let mut queue = self
            .0
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.0.receiver_open.store(false, Ordering::Release);
        self.0.queued.store(0, Ordering::Release);
        queue.drain()
    }

    /// Withdraw the exact FIFO head for selected scheduler settlement.
    ///
    /// The untouched suffix is restored under the same queue lock. The caller
    /// must either commit the returned entry or restore it with
    /// [`Self::restore_front`].
    #[doc(hidden)]
    pub fn take_front(&self) -> Option<T> {
        if self.0.queued.load(Ordering::Acquire) == 0 {
            return None;
        }
        let mut queue = self
            .0
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut drained = queue.drain();
        let front = drained.next();
        let remaining = drained.len();
        queue
            .restore_front(drained)
            .unwrap_or_else(|_| panic!("a guarded head claim retains an empty queue"));
        self.0.queued.store(remaining, Ordering::Release);
        front
    }

    /// Restore an uncommitted selected entry to the exact FIFO head.
    ///
    /// Concurrent producers may have appended newer entries after
    /// [`Self::take_front`]. The queue's dedicated restored-front slot keeps
    /// the rejected entry ahead of them without allocation.
    #[doc(hidden)]
    pub fn restore_front(&self, entry: T) {
        {
            let mut queue = self
                .0
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            queue
                .restore_entry_front(entry)
                .unwrap_or_else(|_| panic!("the single consumer restores at most one head"));
            self.0.queued.store(queue.len(), Ordering::Release);
        }
        #[cfg(test)]
        YIELD_AFTER_CHANNEL_RESTORE_UNLOCK.with(|enabled| {
            if enabled.get() {
                std::thread::yield_now();
            }
        });
    }

    /// `true` if no value is currently queued.
    pub fn is_empty(&self) -> bool {
        self.0.queued.load(Ordering::Acquire) == 0
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        let drained = self.close_and_drain_owned();
        drop(drained);
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn restoring_head_conserves_concurrent_append_count() {
        let (sender, receiver) = Channel::<u64>::new();
        YIELD_AFTER_CHANNEL_RESTORE_UNLOCK.with(|enabled| enabled.set(true));
        let start = std::sync::Barrier::new(2);
        let finished = std::sync::Barrier::new(2);
        let mut valid = true;
        std::thread::scope(|scope| {
            let sender = &sender;
            let start = &start;
            let finished = &finished;
            scope.spawn(move || {
                for round in 0..20000 {
                    start.wait();
                    sender.send(round * 2 + 1);
                    finished.wait();
                }
            });
            for round in 0..20000 {
                sender.send(round * 2);
                let head = receiver.take_front().unwrap();
                start.wait();
                receiver.restore_front(head);
                finished.wait();
                valid &= receiver.0.queued.load(Ordering::Acquire) == 2;
                valid &= receiver.take_front() == Some(round * 2);
                valid &= receiver.take_front() == Some(round * 2 + 1);
                // A lost count must not leave custody behind for the next leg.
                let leftover = receiver.0.queue.lock().unwrap().drain();
                receiver.0.queued.store(0, Ordering::Release);
                drop(leftover);
            }
        });
        YIELD_AFTER_CHANNEL_RESTORE_UNLOCK.with(|enabled| enabled.set(false));
        assert!(
            valid,
            "restoration must conserve FIFO custody and pending count"
        );
    }

    #[test]
    fn closing_receiver_contains_abandoned_port_down_reason_retirement() {
        struct PanicsOnDrop {
            drops: Arc<AtomicUsize>,
        }

        impl dreamvm_term::ErasedResource for PanicsOnDrop {
            fn is_closed(&self) -> bool {
                false
            }

            fn force_close(&self) {}

            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
        }

        impl Drop for PanicsOnDrop {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::SeqCst);
                panic!("hostile abandoned port-DOWN reason retirement");
            }
        }

        let domain = dreamvm_term::VmIdentityDomain::new();
        let target = domain.mint_pid(7, 0).expect("fixture observer identity");
        let mref = domain
            .mint_ref([8, 0, 0])
            .expect("fixture monitor identity");
        let port = domain.mint_port(9).expect("fixture port identity");
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain);
        let (_term_owner, lease) = runtime
            .claim_term_domain_owner()
            .expect("fixture runtime claims one term domain");
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = ResourceRef::from_erased(
            Arc::new(PanicsOnDrop {
                drops: Arc::clone(&drops),
            }),
            "cross_sched::PanicsOnDrop",
        );
        let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
            let resource = builder.resource(resource)?;
            builder.select_result(resource)
        })
        .expect("fixture resource plan");
        let (reason, retirement_incident) = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            &lease,
            plan,
            |_atom| -> Result<AtomIndex, core::convert::Infallible> {
                unreachable!("the resource-only plan has no atoms")
            },
        ) {
            Ok(built) => built,
            Err(_) => panic!("fixture resource owner build"),
        };
        assert!(!retirement_incident);
        let carrier = CrossSchedPortMonitorDown::new(
            target.clone(),
            mref.clone(),
            CrossSchedPortMonitorObject::Handle(port.clone()),
            reason,
        );
        assert_eq!(carrier.target(), &target);
        let (moved_target, moved_mref, moved_object, moved_reason) = carrier.into_parts();
        assert_eq!(moved_target, target);
        assert_eq!(moved_mref, mref);
        assert_eq!(moved_object, CrossSchedPortMonitorObject::Handle(port));

        let (sender, receiver) = Channel::<CrossSchedSignal>::new();
        sender.send(CrossSchedSignal::PortMonitorDown(
            CrossSchedPortMonitorDown::new(moved_target, moved_mref, moved_object, moved_reason),
        ));
        drop(sender);
        assert!(std::panic::catch_unwind(|| drop(receiver)).is_ok());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    fn poll_liveness(wait: &mut ProcessLivenessWait) -> std::task::Poll<bool> {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        std::future::Future::poll(std::pin::Pin::new(wait), &mut context)
    }

    fn poll_introspect(
        wait: &mut ResidentIntrospectReplyWait,
    ) -> std::task::Poll<ResidentIntrospectResult> {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        std::future::Future::poll(std::pin::Pin::new(wait), &mut context)
    }

    #[test]
    fn process_liveness_reply_completes_only_after_fence() {
        let (ack, mut wait) = ProcessLivenessAck::channel();
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Pending);
        let mut reply = ack.into_reply_fence();
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Pending);
        reply.mark_alive();
        reply.complete();
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(true));
    }

    #[test]
    fn process_liveness_ack_drop_fails_closed() {
        let (ack, mut wait) = ProcessLivenessAck::channel();
        drop(ack);
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(false));
    }

    #[test]
    fn resident_introspect_ack_drop_fails_closed() {
        let (ack, mut wait) = ResidentIntrospectReplyAck::channel();
        assert!(matches!(
            poll_introspect(&mut wait),
            std::task::Poll::Pending
        ));
        drop(ack);
        assert!(matches!(
            poll_introspect(&mut wait),
            std::task::Poll::Ready(ResidentIntrospectResult::Undefined)
        ));
    }

    #[test]
    fn resident_introspect_fence_completes_only_at_caller_ingress() {
        let (ack, mut wait) = ResidentIntrospectReplyAck::channel();
        let fence = ack.into_reply_fence();
        assert!(matches!(
            poll_introspect(&mut wait),
            std::task::Poll::Pending
        ));
        fence.complete();
        assert!(matches!(
            poll_introspect(&mut wait),
            std::task::Poll::Ready(ResidentIntrospectResult::Undefined)
        ));
    }

    #[test]
    fn resident_introspect_fence_drop_fails_closed() {
        let (ack, mut wait) = ResidentIntrospectReplyAck::channel();
        let fence = ack.into_reply_fence();
        drop(fence);
        assert!(matches!(
            poll_introspect(&mut wait),
            std::task::Poll::Ready(ResidentIntrospectResult::Undefined)
        ));
    }

    #[test]
    fn process_liveness_reply_drop_fails_closed() {
        let (ack, mut wait) = ProcessLivenessAck::channel();
        let mut reply = ack.into_reply_fence();
        reply.mark_alive();
        drop(reply);
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(false));
    }

    #[test]
    fn process_liveness_settlement_wakes_once() {
        struct CountWake(std::sync::atomic::AtomicUsize);
        impl std::task::Wake for CountWake {
            fn wake(self: std::sync::Arc<Self>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }

            fn wake_by_ref(self: &std::sync::Arc<Self>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let (ack, mut wait) = ProcessLivenessAck::channel();
        let counter = std::sync::Arc::new(CountWake(std::sync::atomic::AtomicUsize::new(0)));
        let waker = std::task::Waker::from(std::sync::Arc::clone(&counter));
        let mut context = std::task::Context::from_waker(&waker);
        assert_eq!(
            std::future::Future::poll(std::pin::Pin::new(&mut wait), &mut context),
            std::task::Poll::Pending
        );
        let mut reply = ack.into_reply_fence();
        reply.mark_alive();
        reply.complete();
        assert_eq!(counter.0.load(Ordering::Relaxed), 1);
        assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(true));
    }

    #[test]
    fn cross_scheduler_activity_tracks_sources_independently() {
        let activity = CrossSchedulerActivity::new(3);

        activity.record(0);
        activity.record(2);
        activity.record(2);

        assert_eq!(&*activity.snapshot(), &[1, 0, 2]);
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn cross_scheduler_activity_observation_takes_only_diagnostic_counts() {
        let activity = CrossSchedulerActivity::new(2);
        activity.record(0);
        activity.record(1);
        activity.record(1);

        let observed = activity.take_observation();
        assert_eq!(observed.source_advances(), &[1, 2]);
        assert_eq!(observed.total_advances(), 3);
        assert_eq!(activity.observation().source_advances(), &[0, 0]);
        assert_eq!(&*activity.snapshot(), &[1, 2]);
    }

    #[test]
    fn cross_scheduler_activity_separates_source_cache_lines() {
        let activity = CrossSchedulerActivity::new(2);
        let first = std::ptr::addr_of!(activity.sources[0]) as usize;
        let second = std::ptr::addr_of!(activity.sources[1]) as usize;

        assert_eq!(first % 128, 0);
        assert_eq!(second - first, 128);
    }

    #[test]
    fn cross_scheduler_activity_preserves_concurrent_source_increments() {
        const INCREMENTS: usize = 10_000;
        let activity = std::sync::Arc::new(CrossSchedulerActivity::new(2));
        let writers: Vec<_> = (0..2)
            .map(|source| {
                let activity = std::sync::Arc::clone(&activity);
                std::thread::spawn(move || {
                    for _ in 0..INCREMENTS {
                        activity.record(source);
                    }
                })
            })
            .collect();

        for writer in writers {
            writer.join().expect("activity writer");
        }

        assert_eq!(
            &*activity.snapshot(),
            &[INCREMENTS as u64, INCREMENTS as u64]
        );
    }

    fn test_pid(n: u32) -> Pid {
        test_domain().mint_pid(n, 0).expect("test pid")
    }

    fn test_domain() -> &'static dreamvm_term::VmIdentityDomain {
        static DOMAIN: std::sync::OnceLock<dreamvm_term::VmIdentityDomain> =
            std::sync::OnceLock::new();
        DOMAIN.get_or_init(dreamvm_term::VmIdentityDomain::new)
    }

    #[test]
    fn recovering_send_retains_closed_receiver_value_and_admits_once() {
        let (sender, receiver) = Channel::new();
        assert!(sender.try_send_recovering(7).is_ok());
        assert_eq!(receiver.take_front(), Some(7));
        assert_eq!(receiver.take_front(), None);
        drop(receiver);
        assert_eq!(sender.try_send_recovering(9), Err(9));
    }

    #[test]
    fn cross_sched_signal_target_matches_constructed_pid() {
        let p = test_pid(7);
        let sig = CrossSchedSignal::Send {
            target: p.clone(),
            message: OwnedMessageEnvelope::new(
                OwnedTerm::portable_atom(erly_symbols::Atom::from_utf8(b"hello").expect("valid")),
                StagedToken::Reset,
                false,
                SelectedMessageFrom::Process(p.clone()),
            ),
        };
        assert_eq!(sig.target(), &p);
    }

    #[test]
    fn channel_preserves_fifo_across_drain() {
        let (tx, rx) = Channel::<u32>::new();
        tx.send(1);
        tx.send(2);
        tx.send(3);
        assert!(!rx.is_empty());
        assert_eq!(rx.drain(), vec![1, 2, 3]);
        assert!(rx.is_empty());
        assert_eq!(rx.drain(), Vec::<u32>::new());
    }

    #[test]
    fn selected_head_restore_stays_ahead_of_concurrent_producers() {
        let (tx, rx) = Channel::<u32>::new();
        tx.send(1);
        tx.send(2);
        let claimed = rx
            .take_front()
            .expect("the selected consumer claims one head");
        assert_eq!(claimed, 1);

        let producer = std::thread::spawn(move || tx.send(3));
        producer.join().expect("the concurrent producer completes");
        rx.restore_front(claimed);

        assert_eq!(rx.drain(), vec![1, 2, 3]);
        assert!(rx.is_empty());
    }

    #[test]
    fn selected_retry_restores_one_head_without_duplication() {
        let (tx, rx) = Channel::<u32>::new();
        tx.send(7);
        let claimed = rx
            .take_front()
            .expect("the selected consumer claims one head");
        rx.restore_front(claimed);
        assert_eq!(rx.take_front(), Some(7));
        assert_eq!(rx.take_front(), None);
    }

    #[test]
    fn channel_sender_clone_shares_buffer() {
        let (tx, rx) = Channel::<u32>::new();
        let tx2 = tx.clone();
        tx.send(10);
        tx2.send(20);
        assert_eq!(rx.drain(), vec![10, 20]);
    }

    #[test]
    fn channel_prepared_commits_share_fifo_with_ordinary_sends() {
        let (tx, rx) = Channel::<u32>::new();
        tx.send(1);
        tx.commit_prepared(
            PreparedOwnedBatch::try_from_vec(vec![2, 3])
                .unwrap_or_else(|_| panic!("the focused batch allocates its seal")),
        )
        .unwrap_or_else(|_| panic!("the receiver remains open"));
        tx.send(4);
        tx.commit_prepared(
            PreparedOwnedBatch::try_from_vec(vec![5, 6])
                .unwrap_or_else(|_| panic!("the focused batch allocates its seal")),
        )
        .unwrap_or_else(|_| panic!("the receiver remains open"));

        let drained = rx.drain_owned();
        assert_eq!(drained.len(), 6);
        assert_eq!(drained.collect::<Vec<_>>(), (1..=6).collect::<Vec<_>>());
        assert!(rx.is_empty());
    }

    #[test]
    fn closed_channel_returns_prepared_batch_unchanged() {
        struct DropProbe(Arc<AtomicUsize>);

        impl Drop for DropProbe {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = Channel::<DropProbe>::new();
        drop(rx);
        let batch = PreparedOwnedBatch::try_from_vec(vec![
            DropProbe(Arc::clone(&drops)),
            DropProbe(Arc::clone(&drops)),
        ])
        .unwrap_or_else(|_| panic!("the focused batch allocates its seal"));

        let returned = tx
            .commit_prepared(batch)
            .expect_err("the receiver is closed");
        assert_eq!(returned.len(), 2);
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        drop(returned);
        assert_eq!(drops.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn prepared_channel_admission_fences_receiver_close_until_commit() {
        struct DropProbe(Arc<AtomicUsize>);

        impl Drop for DropProbe {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = Channel::<DropProbe>::new();
        let batch = PreparedOwnedBatch::try_from_vec(vec![DropProbe(Arc::clone(&drops))])
            .unwrap_or_else(|_| panic!("the focused batch allocates its seal"));
        let commit = tx
            .begin_prepared_commit(batch)
            .unwrap_or_else(|_| panic!("the receiver remains open"));
        let (started_tx, started_rx) = std::sync::mpsc::sync_channel(0);
        let closer = std::thread::spawn(move || {
            started_tx
                .send(())
                .expect("the test owner waits for the close attempt");
            drop(rx);
        });

        started_rx
            .recv()
            .expect("the receiver close attempt begins");
        assert!(tx.0.receiver_open.load(Ordering::Acquire));
        assert_eq!(tx.0.queued.load(Ordering::Acquire), 0);
        assert_eq!(drops.load(Ordering::Relaxed), 0);

        commit.commit();
        closer.join().expect("the receiver closes after commit");
        assert!(!tx.0.receiver_open.load(Ordering::Acquire));
        assert_eq!(tx.0.queued.load(Ordering::Acquire), 0);
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn placement_override_empty_until_first_set() {
        let ov = MigrationOverride::new(test_domain().clone());
        assert!(ov.is_empty(), "a fresh override directory is empty");
        // The N=1 byte-identical guarantee: every lookup short-circuits to None
        // without taking a shard lock, so the pure pid.id() % N resolver applies.
        assert_eq!(ov.get(&test_pid(1)), None);
        assert_eq!(ov.get(&test_pid(999)), None);
    }

    #[test]
    fn prepared_placement_override_publishes_only_when_consumed() {
        let ov = MigrationOverride::new(test_domain().clone());
        let pid = test_pid(9);

        drop(
            ov.prepare_fresh_set(&pid, 2)
                .expect("fresh exact-shard capacity"),
        );
        assert!(ov.is_empty());
        assert_eq!(ov.get(&pid), None);

        ov.prepare_fresh_set(&pid, 2)
            .expect("dropped preparation retained no entry")
            .publish();
        assert!(!ov.is_empty());
        assert_eq!(ov.get(&pid), Some(2));
        assert!(matches!(
            ov.prepare_fresh_set(&pid, 3),
            Err(MigrationOverrideReservationError::AlreadyPresent)
        ));
    }

    #[test]
    fn placement_override_set_get_remove_roundtrip() {
        let ov = MigrationOverride::new(test_domain().clone());
        let p = test_pid(7);
        // A fresh non-default placement registers p -> home 2.
        ov.prepare_fresh_set(&p, 2)
            .expect("fresh placement capacity")
            .publish();
        assert!(!ov.is_empty(), "an entry flips the fast-path guard");
        assert_eq!(ov.get(&p), Some(2));
        // A default-placed pid still falls through to the pure resolver.
        assert_eq!(ov.get(&test_pid(8)), None);
        assert!(matches!(
            ov.prepare_fresh_set(&p, 3),
            Err(MigrationOverrideReservationError::AlreadyPresent)
        ));
        assert_eq!(ov.get(&p), Some(2));
        // Exit scrubs the entry; the directory returns to empty.
        ov.remove(&p);
        assert!(
            ov.is_empty(),
            "scrubbing the last entry re-arms the fast path"
        );
        assert_eq!(ov.get(&p), None);
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn placement_override_observes_physical_operations_and_resets() {
        let ov = MigrationOverride::new(test_domain().clone());
        let pid = test_pid(77);
        let other = test_pid(78);

        assert_eq!(ov.get(&pid), None);
        ov.prepare_fresh_set(&pid, 1)
            .expect("first static placement")
            .publish();
        assert_eq!(ov.get(&pid), Some(1));
        ov.prepare_fresh_set(&other, 2)
            .expect("second static placement")
            .publish();
        assert!(ov.remove(&pid));
        assert!(ov.remove(&pid));
        assert!(ov.remove(&other));

        let snapshot = ov.take_observation();
        assert_eq!(snapshot.lookups(), 2);
        assert_eq!(snapshot.hits(), 1);
        assert_eq!(snapshot.misses(), 1);
        assert_eq!(snapshot.empty_fast_path_misses(), 1);
        assert_eq!(snapshot.publications(), 2);
        assert_eq!(snapshot.removal_attempts(), 3);
        assert_eq!(snapshot.removals(), 2);
        assert_eq!(ov.observation(), MigrationOverrideSnapshot::default());
    }

    #[test]
    fn placement_override_remove_default_pid_is_noop() {
        let ov = MigrationOverride::new(test_domain().clone());
        // Removing a pid without an override must not underflow the count or
        // flip is_empty (the exit path calls remove for every dying process).
        ov.remove(&test_pid(5));
        assert!(ov.is_empty());
        // One real entry, then a spurious remove of a different pid leaves it.
        ov.prepare_fresh_set(&test_pid(5), 1)
            .expect("fresh static placement")
            .publish();
        ov.remove(&test_pid(6));
        assert_eq!(ov.get(&test_pid(5)), Some(1));
        assert!(!ov.is_empty());
    }

    #[test]
    fn placement_override_rejects_foreign_and_external_same_visible_pids() {
        let local_domain = dreamvm_term::VmIdentityDomain::new();
        let foreign_domain = dreamvm_term::VmIdentityDomain::new();
        let local = local_domain.mint_pid(7, 0).expect("local pid");
        let foreign = foreign_domain.mint_pid(7, 0).expect("foreign pid");
        let external = Pid::external(local.to_erly());
        let ov = MigrationOverride::new(local_domain);

        ov.prepare_fresh_set(&local, 2)
            .expect("local static placement")
            .publish();
        assert!(matches!(
            ov.prepare_fresh_set(&foreign, 3),
            Err(MigrationOverrideReservationError::ForeignPid)
        ));
        assert!(matches!(
            ov.prepare_fresh_set(&external, 4),
            Err(MigrationOverrideReservationError::ForeignPid)
        ));
        assert_eq!(ov.get(&local), Some(2));
        assert_eq!(ov.get(&foreign), None);
        assert_eq!(ov.get(&external), None);
        assert!(!ov.remove(&foreign));
        assert!(!ov.remove(&external));
        assert_eq!(ov.get(&local), Some(2));
    }
}

// -- Mutex poisoning --------------------------------------------------------
//
// A contained panic (BIF, native process, fiber) can land while a scheduler
// holds one of this module's locks. `resilience.md` ("Mutex poisoning")
// requires a later acquisition to recover rather than re-raise: these critical
// sections are plain container operations, so the guarded value still
// satisfies its own invariants. Resolving the poison with `unwrap` would
// re-raise the contained panic on whatever thread arrived next, often outside
// any `catch_unwind`.

#[cfg(test)]
mod poisoning_tests {
    use super::*;

    #[test]
    fn poisoned_channel_lock_does_not_disable_cross_scheduler_delivery() {
        let (tx, rx) = Channel::<u32>::new();
        tx.send(1);

        let owner = tx.clone();
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.0.queue.lock().expect("queue lock");
                panic!("poison the cross-sched queue");
            })
            .join()
            .is_err()
        );

        tx.send(2);
        tx.commit_prepared(
            PreparedOwnedBatch::try_from_vec(vec![3, 4])
                .unwrap_or_else(|_| panic!("the focused batch allocates its seal")),
        )
        .unwrap_or_else(|_| panic!("the receiver remains open"));
        assert_eq!(rx.drain(), vec![1, 2, 3, 4]);
    }

    #[test]
    fn poisoned_override_shard_does_not_misroute_a_placed_process() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let overrides = std::sync::Arc::new(MigrationOverride::new(domain.clone()));
        let pid = domain.mint_pid(1, 0).expect("local test pid");
        overrides
            .prepare_fresh_set(&pid, 3)
            .expect("fresh static placement")
            .publish();

        let shard = MigrationOverride::shard_index(
            LocalMigrationPid::from_pid(&pid, &domain).expect("local key"),
        );
        let owner = std::sync::Arc::clone(&overrides);
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.shards[shard].write().expect("shard lock");
                panic!("poison the override shard");
            })
            .join()
            .is_err()
        );

        assert_eq!(overrides.get(&pid), Some(3));
        assert!(overrides.remove(&pid));
        assert_eq!(overrides.get(&pid), None);
    }
}

#[cfg(all(test, target_os = "linux", not(loom)))]
#[path = "native_recipe_perf.rs"]
mod recipe_perf;

#[cfg(test)]
mod recipe_atom_teardown_tests {
    use super::native_recipe_atoms;
    use std::cell::RefCell;
    use std::sync::mpsc::Sender;

    struct OnExit(Sender<bool>);
    impl Drop for OnExit {
        fn drop(&mut self) {
            let valid = native_recipe_atoms::select().as_str() == "select";
            let _ = self.0.send(valid);
        }
    }

    std::thread_local! {
        static ON_EXIT: RefCell<Option<OnExit>> = const { RefCell::new(None) };
    }

    #[test]
    fn source_atoms_remain_available_during_thread_teardown() {
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // Initialized first: its destructor calls preparation after the
            // later-initialized atom cache has been destroyed.
            ON_EXIT.with(|slot| *slot.borrow_mut() = Some(OnExit(sent)));
            assert_eq!(native_recipe_atoms::select().as_str(), "select");
        })
        .join()
        .unwrap();
        assert!(
            received
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
        );
    }
}

#[cfg(all(test, target_os = "linux", not(loom)))]
#[path = "reply_fence_perf.rs"]
mod reply_fence_perf;

#[cfg(all(test, not(loom)))]
mod reply_fence_custody_tests {
    use super::*;
    use std::future::Future;
    use std::pin::Pin;
    use std::task::{Context, Poll, Waker};

    #[test]
    fn conversion_retains_the_exact_liveness_wait() {
        let (ack, mut wait) = ProcessLivenessAck::channel();
        let (_, unrelated) = ProcessLivenessAck::channel();
        let mut context = Context::from_waker(Waker::noop());
        let mut fence = ack.into_reply_fence();
        assert!(fence.matches_wait(&wait));
        assert!(!fence.matches_wait(&unrelated));
        assert_eq!(Pin::new(&mut wait).poll(&mut context), Poll::Pending);
        fence.mark_alive();
        assert_eq!(Pin::new(&mut wait).poll(&mut context), Poll::Pending);
        fence.complete();
        assert_eq!(Pin::new(&mut wait).poll(&mut context), Poll::Ready(true));
    }

    #[test]
    fn retired_waiters_allow_every_producer_terminal() {
        macro_rules! retired {
            ($ack:ty) => {
                for end in 0..3 {
                    let (ack, wait) = <$ack>::channel();
                    drop(wait);
                    match end {
                        0 => drop(ack),
                        1 => drop(ack.into_reply_fence()),
                        2 => ack.into_reply_fence().complete(),
                        _ => unreachable!(),
                    }
                }
            };
        }
        retired!(ProcessLivenessAck);
        retired!(ProcessSuspensionAck);
        retired!(ResidentIntrospectReplyAck);
    }
}
