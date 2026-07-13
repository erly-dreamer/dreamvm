//! Typed callbacks for Rust services that behave like ordinary BEAM gen_servers.
//!
//! [`TypedGenServer`] owns its state and receives decoded calls, casts, and info
//! messages through `&mut self`. The same [`Request`] type can be used by the
//! service, a Rust [`Node::call`](crate::Node), and an Elixir
//! `GenServer.call/3`. The callback body does not need to unpack raw ETF terms.
//!
//! [`spawn_typed_gen_server`] runs the typed service through the existing raw
//! [`GenServer`] host. This keeps the usual gen_server wire format, registration,
//! links, monitors, timeouts, and supervision behavior. Authors who need direct
//! ETF access can use [`spawn_gen_server`](crate::spawn_gen_server) instead.
//!
//! A message that does not decode as the declared protocol is passed to
//! [`TypedGenServer::handle_foreign`]. Continuing after a foreign call leaves the
//! call unanswered, so its caller eventually times out. Continuing after a
//! foreign cast or info message drops that message and keeps the service alive.
//!
//! The raw host currently converts mailbox terms to ETF before this adapter
//! converts them back for the codec. That extra conversion is specific to the
//! typed path; it does not change the message or decode it twice.

use std::marker::PhantomData;

use dreamvm_etf::{dream_to_etf_for_format, dream_to_etf_unindexed, etf_to_dream_unindexed};
use dreamvm_messaging::Request;
use dreamvm_nif::{ConvError, Decode, Encode, Inspect, TermRef, encode_to_term};
use dreamvm_term::Term as DreamTerm;
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, GenServer, GenServerError, SysReply, SystemMessage};
use erly_node_substrate::GenCallEnvelope;
use erly_symbols::{Atom, Pid as ErlPid};
use tokio::runtime::Handle;

use dreamvm_node_substrate::SubstrateError;
use dreamvm_sched::Scheduler;

use crate::{Hibernate, HibernateAfter};

// The cast / info reply enums are shared verbatim with the raw home -- a cast or
// info callback answers no caller, so there is no reply term to type and nothing
// the codec would add. Re-exported so a `TypedGenServer` author names them
// without a direct `erly-genserver-core` dependency.
pub use erly_genserver_core::{CastReply, InfoReply};

/// The result of handling a typed call.
///
/// The layer encodes `R` back through the envelope on the way out. Exit reasons
/// stay `erly_etf::Term`: a stop reason is an open exit term (it flows to
/// [`TypedGenServer::terminate`] and to linked peers as-is), exactly as the
/// fiber receiver's [`Delivery::Exit`](dreamvm_messaging::Delivery) reason is a
/// raw term -- the codec does not type it.
///
/// Deferred replies are not available yet: a
/// typed deferred reply needs a typed reply capability threaded out of the
/// callback, which the raw boundary does not carry. Use the raw
/// [`CallReply::Defer`] path (`spawn_gen_server`) until the typed defer lands.
pub enum TypedCallReply<R> {
    /// Reply now and continue serving messages.
    Reply(R),
    /// Reply now, continue, and arm a receive-timeout (OTP
    /// `{reply, R, S, Timeout}`).
    ReplyTimeout {
        /// The typed reply, encoded back through the envelope.
        reply: R,
        /// Milliseconds until the receive-timeout fires.
        after_ms: u64,
    },
    /// Reply now, then hibernate until the next message arrives (OTP
    /// `{reply, R, S, hibernate}`).
    ///
    /// Use [`Node::spawn_hibernating_typed_gen_server`](crate::Node::spawn_hibernating_typed_gen_server)
    /// with a [`TypedHibernate`] service to compact Rust state. The ordinary
    /// typed spawn retains the state and simply returns to its blocking wait.
    ReplyHibernate(R),
    /// Reply now, then stop (OTP `{stop, Reason, R, S}`).
    Stop {
        /// The typed reply, encoded back through the envelope.
        reply: R,
        /// The exit reason, delivered to [`TypedGenServer::terminate`].
        reason: EtfTerm,
    },
    /// Stop WITHOUT replying: the caller hangs until its own timeout fires (OTP
    /// `{stop, Reason, S}` from `handle_call`).
    StopNoReply {
        /// The exit reason, delivered to [`TypedGenServer::terminate`].
        reason: EtfTerm,
    },
}

/// What a typed cast, info message, or foreign term does after the callback
/// has updated the service.
pub enum TypedAction {
    /// Keep serving messages.
    Continue,
    /// Keep serving messages and arm a receive timeout.
    ContinueTimeout {
        /// Milliseconds until `timeout` is delivered to `handle_info`.
        after_ms: u64,
    },
    /// Hibernate until the next message arrives.
    ///
    /// State compaction requires a [`TypedHibernate`] service started through
    /// the hibernating typed spawn path.
    Hibernate,
    /// Stop the service; `reason` is passed to [`TypedGenServer::terminate`].
    Stop {
        /// The exit reason.
        reason: EtfTerm,
    },
}

/// A protocol with no valid messages.
///
/// Use this as [`TypedGenServer::Cast`] or [`TypedGenServer::Info`] when a
/// service does not support that channel. Every term fails to decode and is
/// passed to [`TypedGenServer::handle_foreign`].
#[derive(Debug)]
pub enum NoMessage {}

impl Decode for NoMessage {
    fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
        Err(ConvError::wrong_type("no message", term))
    }
}

/// Handles one synchronous request type for a typed service.
///
/// Implement this trait once for each request listed in
/// [`TypedGenServer::Calls`]. Keeping handlers separate preserves the
/// request-to-reply relationship expressed by [`Request::Reply`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not handle `{R}`",
    label = "missing request handler",
    note = "implement `HandleCall<{R}>` or remove `{R}` from the service's `calls![...]` list"
)]
pub trait HandleCall<R: Request> {
    /// Handle `request` and choose the reply action.
    fn handle_call(&mut self, request: R) -> TypedCallReply<R::Reply>;
}

/// Dispatches a decoded call set for a typed service.
///
/// This is public only so [`calls!`] can build call sets across crate
/// boundaries. Service authors normally name it only through
/// [`TypedGenServer::Calls`].
#[doc(hidden)]
pub trait CallSet<S> {
    /// Return the raw reply for a matched request, or the untouched service when
    /// no request type matched.
    fn dispatch(state: S, term: TermRef<'_>) -> Result<CallReply<S>, S>;
}

/// One request followed by the remaining request set.
#[doc(hidden)]
#[allow(dead_code)] // Type-level list node; it is named but never constructed.
pub struct CallCons<Head, Tail>(PhantomData<(Head, Tail)>);

impl<S, R> CallSet<S> for R
where
    R: Request + Decode,
    S: HandleCall<R>,
{
    fn dispatch(mut state: S, term: TermRef<'_>) -> Result<CallReply<S>, S> {
        let request = match R::decode(term) {
            Ok(request) => request,
            Err(_) => return Err(state),
        };
        let reply = <S as HandleCall<R>>::handle_call(&mut state, request);
        Ok(encode_call_reply(reply, state))
    }
}

impl<S, Head, Tail> CallSet<S> for CallCons<Head, Tail>
where
    Head: Request + Decode,
    S: HandleCall<Head>,
    Tail: CallSet<S>,
{
    fn dispatch(mut state: S, term: TermRef<'_>) -> Result<CallReply<S>, S> {
        match Head::decode(term) {
            Ok(request) => {
                let reply = <S as HandleCall<Head>>::handle_call(&mut state, request);
                Ok(encode_call_reply(reply, state))
            }
            Err(_) => Tail::dispatch(state, term),
        }
    }
}

impl<S> CallSet<S> for NoMessage {
    fn dispatch(state: S, _term: TermRef<'_>) -> Result<CallReply<S>, S> {
        Err(state)
    }
}

/// Build the request set handled by a [`TypedGenServer`].
///
/// Requests are tried in declaration order. Prefer wire shapes that cannot
/// decode as one another, just as with an untagged enum.
#[macro_export]
macro_rules! calls {
    () => {
        $crate::NoMessage
    };
    ($only:ty $(,)?) => {
        $only
    };
    ($head:ty, $($tail:ty),+ $(,)?) => {
        $crate::CallCons<$head, $crate::calls![$($tail),+]>
    };
}

/// A Rust service with the lifecycle and wire protocol of a BEAM gen_server.
///
/// The service value owns its state. Callbacks mutate it through `&mut self`,
/// while [`TypedCallReply`] and [`TypedAction`] describe only what should happen
/// next. Implement the trait and call [`spawn_typed_gen_server`] to register the
/// service under a real pid.
pub trait TypedGenServer: Send + Sized + 'static {
    /// The request types this service answers.
    ///
    /// Use a single request type directly or `calls![A, B]` for several.
    /// Implement [`HandleCall<R>`] for every listed request.
    type Calls: CallSet<Self>;

    /// The typed cast protocol (decoded from the `$gen_cast` payload).
    type Cast: Decode;

    /// The typed info protocol (decoded from a plain inbound message).
    type Info: Decode;

    /// Handle a decoded cast (fire-and-forget).
    ///
    /// The default drops the cast. Call-only services can pair it with
    /// [`NoMessage`] so this method is never reached.
    fn handle_cast(&mut self, _msg: Self::Cast) -> TypedAction {
        TypedAction::Continue
    }

    /// Handle a decoded info message.
    ///
    /// The default drops the message. Call-only services can pair it with
    /// [`NoMessage`] so this method is never reached.
    fn handle_info(&mut self, _msg: Self::Info) -> TypedAction {
        TypedAction::Continue
    }

    /// Handle a term that did not decode as this service's protocol.
    ///
    /// This method is required so unexpected BEAM messages have an explicit
    /// policy. `term` is the undecodable payload as a borrowed codec view. A
    /// foreign call is never replied to; returning [`TypedAction::Continue`]
    /// leaves its caller waiting until its own timeout.
    fn handle_foreign(&mut self, term: TermRef<'_>) -> TypedAction;

    /// Return the state value to render for `sys:get_state` and diagnostics.
    ///
    /// The default is opaque. A service whose state derives [`Inspect`] opts in
    /// without naming DREAM's internal term type:
    ///
    /// ```ignore
    /// fn inspect_state(&self) -> Option<&dyn Inspect> { Some(&self.state) }
    /// ```
    fn inspect_state(&self) -> Option<&dyn Inspect> {
        None
    }

    /// Whether the service traps EXIT signals (default `true`, OTP's
    /// `proc_lib`-spawned gen_server semantics).
    fn trap_exit() -> bool {
        true
    }

    /// Called when the service is stopping. `reason` is an open exit term.
    fn terminate(self, _reason: EtfTerm) {}
}

/// State compaction for a typed service that can hibernate.
///
/// Implement this trait and spawn the service with
/// [`Node::spawn_hibernating_typed_gen_server`](crate::Node::spawn_hibernating_typed_gen_server)
/// when [`TypedCallReply::ReplyHibernate`] or [`TypedAction::Hibernate`] should
/// release reconstructible Rust state. The callback-requested action and the
/// idle [`HibernateAfter`] policy use the same dormant representation.
pub trait TypedHibernate: TypedGenServer {
    /// The compact state retained while the service sleeps.
    type Dormant: Send + 'static;

    /// Replace the working service with its dormant representation.
    fn hibernate(self) -> Self::Dormant;

    /// Rebuild the service before dispatching the message that woke it.
    /// Returning an error exits the service with that reason.
    fn resume(dormant: Self::Dormant) -> Result<Self, EtfTerm>;
}

/// Adapts a [`TypedGenServer`] to the raw [`GenServer`] host.
///
/// This type is normally used through [`spawn_typed_gen_server`].
pub(crate) struct TypedAdapter<T>(PhantomData<T>);

impl<T: TypedGenServer> GenServer for TypedAdapter<T> {
    type State = T;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Err(EtfTerm::Atom(Atom::known(
            "typed_service_requires_constructor",
        )))
    }

    fn trap_exit() -> bool {
        T::trap_exit()
    }

    fn terminate(reason: EtfTerm, state: Self::State) {
        state.terminate(reason);
    }

    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        // Convert the ETF request back to a DREAM term, then decode it once at
        // the typed boundary.
        let request = to_dream(&envelope.request);
        match T::Calls::dispatch(state, TermRef::new(&request)) {
            Ok(reply) => reply,
            Err(mut state) => {
                // A foreign call is deliberately unanswered. Keeping its envelope
                // deferred preserves the caller's monitor or alias until timeout.
                match T::handle_foreign(&mut state, TermRef::new(&request)) {
                    TypedAction::Continue => CallReply::Defer { envelope, state },
                    TypedAction::ContinueTimeout { after_ms } => CallReply::DeferTimeout {
                        envelope,
                        state,
                        after_ms,
                    },
                    TypedAction::Hibernate => CallReply::DeferHibernate { envelope, state },
                    TypedAction::Stop { reason } => CallReply::StopNoReply { reason, state },
                }
            }
        }
    }

    fn handle_cast(mut state: Self::State, msg: EtfTerm) -> CastReply<Self::State> {
        let msg = to_dream(&msg);
        match <T::Cast as Decode>::decode(TermRef::new(&msg)) {
            Ok(m) => cast_action(T::handle_cast(&mut state, m), state),
            Err(_) => cast_action(T::handle_foreign(&mut state, TermRef::new(&msg)), state),
        }
    }

    fn handle_info(mut state: Self::State, msg: EtfTerm) -> InfoReply<Self::State> {
        let msg = to_dream(&msg);
        match <T::Info as Decode>::decode(TermRef::new(&msg)) {
            Ok(m) => info_action(T::handle_info(&mut state, m), state),
            Err(_) => info_action(T::handle_foreign(&mut state, TermRef::new(&msg)), state),
        }
    }

    fn handle_sys(state: Self::State, message: SystemMessage) -> SysReply<Self::State> {
        match message {
            // Render on the drive task, where the service state lives.
            SystemMessage::GetState => {
                let rendered = state
                    .inspect_state()
                    .map(Inspect::inspect)
                    .unwrap_or_else(|| DreamTerm::atom(Atom::known("$opaque")));
                let ok_tuple = DreamTerm::tuple(vec![DreamTerm::atom(Atom::known("ok")), rendered]);
                let reply_term = dream_to_etf_unindexed(&ok_tuple)
                    .unwrap_or_else(|_| dream_to_etf_for_format(&ok_tuple));
                SysReply::Reply { reply_term, state }
            }
            // Unsupported sys commands retain the raw host's ignore behavior.
            _ => SysReply::Ignore { state },
        }
    }
}

impl<T: TypedHibernate> Hibernate for TypedAdapter<T> {
    type Dormant = T::Dormant;

    fn hibernate(state: Self::State) -> Self::Dormant {
        T::hibernate(state)
    }

    fn resume(dormant: Self::Dormant) -> Result<Self::State, EtfTerm> {
        T::resume(dormant)
    }
}

/// Spawn a typed Rust gen_server registered under `name`.
///
/// Initialization is synchronous. On success the service has a real pid and
/// uses the same registration, links, monitors, timeouts, and supervision path
/// as the raw gen_server host.
pub fn spawn_typed_gen_server<T: TypedGenServer>(
    sched: &mut Scheduler,
    name: Atom,
    service: T,
    runtime: &Handle,
) -> Result<ErlPid, GenServerError<SubstrateError>> {
    crate::gen_server_host::spawn_gen_server_with_state::<TypedAdapter<T>>(
        sched, name, service, runtime,
    )
}

/// Spawn a typed service that can compact its Rust state while hibernating.
///
/// `hibernate_after` controls idle hibernation. A callback can request the same
/// transition immediately with [`TypedCallReply::ReplyHibernate`] or
/// [`TypedAction::Hibernate`]. [`HibernateAfter::Never`] disables only the idle
/// deadline; callback-requested hibernation remains active.
pub fn spawn_hibernating_typed_gen_server<T: TypedHibernate>(
    sched: &mut Scheduler,
    name: Atom,
    service: T,
    runtime: &Handle,
    hibernate_after: HibernateAfter,
) -> Result<ErlPid, GenServerError<SubstrateError>> {
    crate::gen_server_host::spawn_hibernating_gen_server_with_state::<TypedAdapter<T>>(
        sched,
        name,
        service,
        runtime,
        hibernate_after,
    )
}

/// Spawn a typed service from BEAM init arguments.
///
/// This is the implementation seam used by
/// [`register_native_typed_gen_server!`](crate::register_native_typed_gen_server).
/// Rust callers should construct `T` normally and use
/// [`spawn_typed_gen_server`] instead.
#[doc(hidden)]
pub fn spawn_registered_typed_gen_server<T, F>(
    sched: &mut Scheduler,
    name: Atom,
    init_args: EtfTerm,
    runtime: &Handle,
    constructor: F,
) -> Result<ErlPid, GenServerError<SubstrateError>>
where
    T: TypedGenServer,
    F: FnOnce(EtfTerm) -> Result<T, EtfTerm>,
{
    crate::gen_server_host::spawn_gen_server_with_init::<TypedAdapter<T>, _>(
        sched,
        name,
        runtime,
        || constructor(init_args),
    )
}

/// Convert an inbound `erly_etf::Term` payload to a DREAM term for decoding.
///
/// The payload was a DREAM mailbox term before the drive loop's `dream_to_etf`,
/// so this back-conversion round-trips. A genuinely un-representable shape (not
/// reachable for a real mailbox term) yields the atom `undefined`, which decodes
/// as no protocol and routes to `handle_foreign` -- never a panic, never a
/// crash.
fn to_dream(etf: &EtfTerm) -> DreamTerm {
    etf_to_dream_unindexed(etf).unwrap_or_else(|_| DreamTerm::atom(Atom::known("undefined")))
}

/// Encode a typed callback result for the raw gen_server reply path.
fn encode_call_reply<R: Encode, S>(reply: TypedCallReply<R>, state: S) -> CallReply<S> {
    match reply {
        TypedCallReply::Reply(reply) => CallReply::Reply {
            reply_term: encode_reply(&reply),
            state,
        },
        TypedCallReply::ReplyTimeout { reply, after_ms } => CallReply::ReplyTimeout {
            reply_term: encode_reply(&reply),
            state,
            after_ms,
        },
        TypedCallReply::ReplyHibernate(reply) => CallReply::ReplyHibernate {
            reply_term: encode_reply(&reply),
            state,
        },
        TypedCallReply::Stop { reply, reason } => CallReply::Stop {
            reply_term: encode_reply(&reply),
            reason,
            state,
        },
        TypedCallReply::StopNoReply { reason } => CallReply::StopNoReply { reason, state },
    }
}

fn cast_action<S>(action: TypedAction, state: S) -> CastReply<S> {
    match action {
        TypedAction::Continue => CastReply::Continue { state },
        TypedAction::ContinueTimeout { after_ms } => CastReply::ContinueTimeout { state, after_ms },
        TypedAction::Hibernate => CastReply::Hibernate { state },
        TypedAction::Stop { reason } => CastReply::Stop { reason, state },
    }
}

fn info_action<S>(action: TypedAction, state: S) -> InfoReply<S> {
    match action {
        TypedAction::Continue => InfoReply::Continue { state },
        TypedAction::ContinueTimeout { after_ms } => InfoReply::ContinueTimeout { state, after_ms },
        TypedAction::Hibernate => InfoReply::Hibernate { state },
        TypedAction::Stop { reason } => InfoReply::Stop { reason, state },
    }
}

/// Encode a typed reply to the ETF term sent by the raw reply path.
///
/// An encoded reply is a standard term, so `dream_to_etf_unindexed` succeeds;
/// the infallible `dream_to_etf_for_format` is the belt-and-braces fallback for
/// the (unreachable here) shapes it rejects, keeping the reply path panic-free.
fn encode_reply<R: Encode>(reply: &R) -> EtfTerm {
    let dream = encode_to_term(reply);
    dream_to_etf_unindexed(&dream).unwrap_or_else(|_| dream_to_etf_for_format(&dream))
}
