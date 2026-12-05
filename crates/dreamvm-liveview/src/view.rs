//! Owned callback actions on the original Phoenix caller.

use std::time::Duration;

use crate::{
    Assigns, Field, InternalRoute, LiveEvent, Payload, ProjectionBudget, Template, Value, ViewError,
};
use dreamvm::codec::raw::{BrandWord, RawWord, TermSink, TurnDecoder};
use dreamvm::codec::{Decode, DecodeError, Encode, EncodeError};
use dreamvm::prelude::Pid;

/// Optional acknowledgement of a client event.
#[derive(Debug)]
pub enum EventOutcome {
    /// No client reply.
    NoReply,
    /// String-keyed bounded payload pairs. Each value may be a scalar, record,
    /// tuple, or bounded list, and only event callbacks (and their host
    /// resumes) may set this outcome.
    Reply(Vec<(String, Value)>),
}

/// Ordered outgoing effects, published only with a successful Ready result.
#[derive(Default, Debug)]
pub struct ViewEffects {
    pub(crate) pushes: Vec<(String, Vec<(String, Value)>)>,
    pub(crate) navigation: Option<Navigation>,
    budget: ProjectionBudget,
}

#[derive(Debug)]
pub(crate) enum Navigation {
    Patch(InternalRoute, bool),
    Navigate(InternalRoute, bool),
}

fn collect_pairs(
    payload: impl IntoIterator<Item = (impl AsRef<str>, impl Into<Value>)>,
    budget: &ProjectionBudget,
) -> Result<Vec<(String, Value)>, ViewError> {
    budget.nested(|| {
        let mut pairs = Vec::new();
        for (key, value) in payload {
            let key = key.as_ref();
            let value = value.into();
            budget.nodes(3)?;
            crate::dispatch::admit_text(key, budget)?;
            crate::dispatch::admit_value(&value, budget)?;
            pairs
                .try_reserve(1)
                .map_err(|_| ViewError::AllocationRefused)?;
            pairs.push((key.to_owned(), value));
        }
        Ok(pairs)
    })
}

impl ViewEffects {
    /// Queue an event with admission before allocating its collected payload.
    ///
    /// A later duplicate payload key overwrites an earlier one when the
    /// companion adapter builds the client map.
    ///
    /// # Errors
    /// Returns a typed size/work limit or [`ViewError::AllocationRefused`] before collecting excess payload data.
    ///
    /// Admission charges already applied to this value's staging budget remain
    /// applied when an error is returned and no message is queued, so later
    /// operations on the same `ViewEffects` share the reduced remaining budget.
    pub fn push_event(
        &mut self,
        name: impl AsRef<str>,
        payload: impl IntoIterator<Item = (impl AsRef<str>, impl Into<Value>)>,
    ) -> Result<(), ViewError> {
        let name = name.as_ref();
        self.budget.nodes(2)?;
        crate::dispatch::admit_text(name, &self.budget)?;
        let pairs = collect_pairs(payload, &self.budget)?;
        self.pushes
            .try_reserve(1)
            .map_err(|_| ViewError::AllocationRefused)?;
        self.pushes.push((name.to_owned(), pairs));
        Ok(())
    }

    /// Select one local live patch; a second navigation is refused.
    ///
    /// # Errors
    /// Returns [`ViewError::MultipleNavigation`] if this result already selected navigation.
    pub fn push_patch(&mut self, to: InternalRoute, replace: bool) -> Result<(), ViewError> {
        self.navigate(Navigation::Patch(to, replace))
    }

    /// Select one live navigation; a second navigation is refused.
    ///
    /// # Errors
    /// Returns [`ViewError::MultipleNavigation`] if this result already selected navigation.
    pub fn push_navigate(&mut self, to: InternalRoute, replace: bool) -> Result<(), ViewError> {
        self.navigate(Navigation::Navigate(to, replace))
    }

    fn navigate(&mut self, navigation: Navigation) -> Result<(), ViewError> {
        if self.navigation.is_some() {
            return Err(ViewError::MultipleNavigation);
        }
        self.navigation = Some(navigation);
        Ok(())
    }
}

/// Final callback result. No intermediate host-stage changes are published.
#[derive(Debug)]
pub struct ViewReady<A> {
    /// Complete typed application assigns; Phoenix compares assigned values.
    pub assigns: A,
    /// Event acknowledgement, permitted only for handle_event/resume thereof.
    pub event_reply: EventOutcome,
    /// Ordered framework effects.
    pub effects: ViewEffects,
}

impl<A> ViewReady<A> {
    /// Ready with no acknowledgement or outgoing effects.
    pub fn new(assigns: A) -> Self {
        Self {
            assigns,
            event_reply: EventOutcome::NoReply,
            effects: ViewEffects::default(),
        }
    }

    /// Set the event acknowledgement with eager budget admission, replacing
    /// any earlier acknowledgement from this builder. When the companion
    /// adapter builds the client map, a later duplicate key overwrites an
    /// earlier one.
    ///
    /// # Errors
    /// Returns a typed size/work limit, [`ViewError::InvalidField`], or [`ViewError::AllocationRefused`]
    /// before collecting excess payload data.
    pub fn reply(
        mut self,
        payload: impl IntoIterator<Item = (impl AsRef<str>, impl Into<Value>)>,
    ) -> Result<Self, ViewError> {
        let pairs = collect_pairs(payload, &self.effects.budget)?;
        self.event_reply = EventOutcome::Reply(pairs);
        Ok(self)
    }

    /// Queue an outgoing event; limits fail before collecting an oversized iterator.
    ///
    /// # Errors
    /// Returns a typed size/work limit, [`ViewError::InvalidField`], or [`ViewError::AllocationRefused`]
    /// before collecting excess payload data.
    pub fn push_event(
        mut self,
        name: impl AsRef<str>,
        payload: impl IntoIterator<Item = (impl AsRef<str>, impl Into<Value>)>,
    ) -> Result<Self, ViewError> {
        self.effects.push_event(name, payload)?;
        Ok(self)
    }

    /// Select a live patch.
    ///
    /// # Errors
    /// Returns [`ViewError::MultipleNavigation`] if this result already selected navigation.
    pub fn push_patch(mut self, to: InternalRoute, replace: bool) -> Result<Self, ViewError> {
        self.effects.push_patch(to, replace)?;
        Ok(self)
    }

    /// Select a live navigation.
    ///
    /// # Errors
    /// Returns [`ViewError::MultipleNavigation`] if this result already selected navigation.
    pub fn push_navigate(mut self, to: InternalRoute, replace: bool) -> Result<Self, ViewError> {
        self.effects.push_navigate(to, replace)?;
        Ok(self)
    }
}

/// Exactly one bounded host exchange or a completed callback.
pub enum ViewAction<V: LiveView> {
    /// Publish the final assigns/effects and optional acknowledgement.
    Ready(ViewReady<V::Assigns>),
    /// Ask the fixed VM-local service; temporary callback assigns are discarded.
    Host {
        /// Bounded admission or snapshot request.
        request: <V::Host as HostProtocol>::Request,
        /// Finite app continuation, encoded as ordinary bounded BEAM data.
        continuation: <V::Host as HostProtocol>::Continuation,
    },
}

impl<V: LiveView> ViewAction<V> {
    /// Complete a callback without additional effects.
    pub fn ready(assigns: V::Assigns) -> Self {
        Self::Ready(ViewReady::new(assigns))
    }

    /// Select the only host exchange permitted by this callback.
    pub fn host(
        request: <V::Host as HostProtocol>::Request,
        continuation: <V::Host as HostProtocol>::Continuation,
    ) -> Self {
        Self::Host {
            request,
            continuation,
        }
    }
}

/// One compiled service capability in the executing VM.
#[derive(Clone, Copy, Debug)]
pub struct HostService {
    /// Static service name selected at compile time. Dispatch validates the
    /// declaration and emits the descriptor; the adapter then resolves the
    /// name through `GenServer.call` to the process registered under it.
    pub name: &'static str,
    /// Whole-millisecond admission/snapshot deadline in `1..=u32::MAX`, matching OTP.
    pub timeout: Duration,
}

impl HostService {
    /// Declare a capability; the Host action validates its name and deadline.
    #[must_use]
    pub const fn new(name: &'static str, timeout: Duration) -> Self {
        Self { name, timeout }
    }
}

/// Typed protocol to a finite set of compiled services in the executing VM.
pub trait HostProtocol: Send + Sync + 'static {
    /// Native service request; its wire shape must match the bounded Field codec.
    type Request: Field + for<'a> Decode<'a> + dreamvm::messaging::Request<Reply = Self::Reply>;
    /// Native service reply. Linked LiveView resume projects it through the
    /// bounded `Field` codec before arbitrary decoding; a native SDK caller
    /// awaiting a `HostEnvelope<Q>` call receives it through the ordinary
    /// native decoder.
    type Reply: Field + Encode + for<'a> Decode<'a>;
    /// Finite serializable continuation value (typically an enum), never a
    /// retained Rust closure. Only the bounded `Field` contract is required.
    type Continuation: Field;
    /// At most eight compiled capabilities; NoHost uses the empty list.
    const SERVICES: &'static [HostService];
    /// Pure request-to-capability selection. No dynamic address is accepted.
    fn service_index(_request: &Self::Request) -> usize {
        0
    }
}

/// Uninhabited protocol value used by views with no host service, server info, or client events.
#[derive(crate::LiveEvent)]
pub enum Never {}

/// Type alias for [`Never`] for views that receive no server `handle_info` messages.
pub type NoInfo = Never;

/// Type alias for [`Never`] for views that handle no client `handle_event` events.
pub type NoEvent = Never;

impl Encode for Never {
    fn encode_beam<S: TermSink>(&self, _: &mut S) -> Result<RawWord, EncodeError> {
        match *self {}
    }
}

impl<'a> Decode<'a> for Never {
    fn decode_beam<'turn>(
        _: &TurnDecoder<'a, 'turn>,
        _: BrandWord<'turn>,
    ) -> Result<Self, DecodeError> {
        Err(DecodeError::WrongType {
            expected: "no host message",
            actual: "term",
        })
    }
}

/// No host service. Selecting Host is impossible through its uninhabited request.
pub struct NoHost;

impl HostProtocol for NoHost {
    type Request = Never;
    type Reply = Never;
    type Continuation = Never;
    const SERVICES: &'static [HostService] = &[];
}

/// Finite host failure. A timeout does not establish that admission failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, crate::Field)]
pub enum HostError {
    /// No acknowledged reply by the declared deadline.
    Timeout,
    /// Service exited or was unavailable.
    ServerDown,
    /// Recognized reply failed bounded shape validation.
    InvalidReply,
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Timeout => "host service call timed out",
            Self::ServerDown => "host service is unavailable or exited",
            Self::InvalidReply => "host service reply failed Field validation",
        })
    }
}

impl std::error::Error for HostError {}

/// Service request envelope as delivered by the shipped BEAM companion adapter.
/// Decoding validates the envelope shape only; it cannot establish provenance.
pub struct HostEnvelope<Q> {
    /// Original connected channel/static-render process address.
    pub subscriber: Pid,
    /// Typed application request.
    pub request: Q,
}

impl<Q: Encode> Encode for HostEnvelope<Q> {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        (&self.subscriber, &self.request).encode_beam(sink)
    }
}

impl<Q: dreamvm::messaging::Request> dreamvm::messaging::Request for HostEnvelope<Q> {
    type Reply = Q::Reply;
}

impl dreamvm::messaging::Request for Never {
    type Reply = Never;
}

impl<'a, Q: Decode<'a>> Decode<'a> for HostEnvelope<Q> {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, DecodeError> {
        let (subscriber, request) = <(Pid, Q) as Decode<'a>>::decode_beam(dec, word)?;
        Ok(Self {
            subscriber,
            request,
        })
    }
}

/// Read-only context for the actual Phoenix caller. No effect can be queued here.
pub struct ViewCtx<'a> {
    pub(crate) pid: &'a Pid,
    pub(crate) connected: bool,
    pub(crate) budget: &'a ProjectionBudget,
}

impl ViewCtx<'_> {
    /// Original callback process; connected callbacks use the channel itself.
    #[must_use]
    pub fn pid(&self) -> &Pid {
        self.pid
    }

    /// Distinguish dead render from a connected socket mount.
    #[must_use]
    pub fn connected(&self) -> bool {
        self.connected
    }

    /// Shared operation ledger for all declared payload projections.
    #[must_use]
    pub fn budget(&self) -> &ProjectionBudget {
        self.budget
    }
}

/// Typed callbacks on Phoenix's original process. Callbacks perform bounded local
/// work; Host requests return admission/published data, never native I/O completion.
pub trait LiveView: Send + Sync + Sized + 'static {
    /// Session-selected immutable view key.
    const NAME: &'static str;
    /// Socket-owned application assigns.
    type Assigns: Assigns;
    /// Client event protocol (browser numbers remain string fields).
    type Event: LiveEvent;
    /// Ordinary atom or `{tag, record}` server messages.
    type Info: Field;
    /// VM-local service protocol or NoHost.
    type Host: HostProtocol;
    /// Compiled checked template.
    fn template() -> &'static Template<Self::Assigns>;

    /// Build initial socket assigns. Dead render must not subscribe or replay effects.
    ///
    /// # Errors
    /// Returns the application callback or bounded field error; Phoenix handles it through its ordinary callback failure lifecycle.
    fn mount(
        params: Payload<'_>,
        session: Payload<'_>,
        connect_params: Payload<'_>,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError>;

    /// Handle one declared browser event with owned temporary assigns.
    ///
    /// # Errors
    /// Returns the application callback or bounded field error before assign/effect publication.
    fn handle_event(
        event: Self::Event,
        assigns: Self::Assigns,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError>;

    /// Handle a declared server notification. Unknown tags are ignored by dispatch.
    ///
    /// # Errors
    /// Returns a recognized-message or application callback error; unknown tags are ignored before dispatch.
    fn handle_info(
        info: Self::Info,
        assigns: Self::Assigns,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        let _ = (info, ctx);
        Ok(ViewAction::ready(assigns))
    }

    /// Handle Phoenix's initial route and live patches without rerunning mount.
    ///
    /// # Errors
    /// Returns a route, projection or application callback error before publication.
    fn handle_params(
        params: Payload<'_>,
        route: InternalRoute,
        assigns: Self::Assigns,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        let _ = (params, route, ctx);
        Ok(ViewAction::ready(assigns))
    }

    /// Complete the single host exchange. This return type cannot request another.
    ///
    /// # Errors
    /// Returns the application continuation error; the default returns [`ViewError::HostUnavailable`].
    fn resume_host(
        continuation: <Self::Host as HostProtocol>::Continuation,
        reply: Result<<Self::Host as HostProtocol>::Reply, HostError>,
        original: Option<Self::Assigns>,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, ViewError> {
        let _ = (continuation, reply, original, ctx);
        Err(ViewError::HostUnavailable)
    }
}
