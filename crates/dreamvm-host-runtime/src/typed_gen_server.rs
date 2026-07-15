//! Typed callbacks for Rust services that behave like ordinary BEAM gen_servers.
//!
//! [`TypedGenServer`] owns its state and receives decoded calls, casts, and info
//! messages through `&mut self`. The same [`Request`] type can be used by the
//! service, a Rust [`Node::call`](crate::Node), and an Elixir
//! `GenServer.call/3`. The callback body does not need to unpack raw ETF terms.
//!
//! [`Node::spawn_typed_gen_server`](crate::Node::spawn_typed_gen_server) runs
//! the typed service through the existing raw [`GenServer`] host. This keeps
//! the usual gen_server wire format, registration, links, monitors, timeouts,
//! and supervision behavior. Authors who need direct ETF access implement
//! [`GenServer`] and use [`Node::spawn_gen_server`](crate::Node::spawn_gen_server).
//!
//! A message that does not decode as the declared protocol is passed to
//! [`TypedGenServer::handle_foreign`]. Continuing after a foreign call leaves the
//! call unanswered, so its caller eventually times out. Continuing after a
//! foreign cast or info message drops that message and keeps the service alive.
//!
//! The raw host currently converts mailbox terms to ETF before this adapter
//! converts them back for the codec. That extra conversion is specific to the
//! typed path; it does not change the message or decode it twice.

use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_etf::{dream_to_etf_for_format, dream_to_etf_unindexed, etf_to_dream_unindexed};
use dreamvm_messaging::Request;
use dreamvm_nif::{ConvError, Decode, Encode, Inspect, TermRef, encode_to_term};
#[cfg(feature = "beam")]
use dreamvm_nif::{ConvErrorKind, OwnedTerm};
use dreamvm_node_substrate::{DreamSubstrateTx, HostOpSender, SubstrateError};
use dreamvm_process::PidGenerator;
#[cfg(feature = "beam")]
use dreamvm_term::OffHeapTerm;
use dreamvm_term::Term as DreamTerm;
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, GenServer, GenServerError, SysReply, SystemMessage};
use erly_node_substrate::{GenCallEnvelope, NodeSubstrate};
use erly_symbols::{Atom, Pid as ErlPid};
use tokio::runtime::Handle;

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
    /// Continue serving messages and reply with the future's value when it is
    /// ready (OTP `{noreply, State}` followed by `gen_server:reply/2`).
    ///
    /// Construct this action with [`TypedCallReply::defer`]. The future runs on
    /// the VM's Tokio runtime independently of the service's callback loop. A
    /// late reply after the caller's timeout is dropped through the original
    /// call alias, as it is for an ordinary BEAM gen_server.
    Defer(TypedDeferredReply<R>),
    /// Defer the reply and arm a receive timeout for the service.
    ///
    /// Construct this action with [`TypedCallReply::defer_timeout`].
    DeferTimeout {
        /// The future whose value will be sent to the caller.
        reply: TypedDeferredReply<R>,
        /// Milliseconds until `timeout` is delivered to `handle_info` if no
        /// other message arrives first.
        after_ms: u64,
    },
    /// Defer the reply, then hibernate while waiting for the next message.
    ///
    /// Construct this action with [`TypedCallReply::defer_hibernate`].
    DeferHibernate(TypedDeferredReply<R>),
    /// Reply now, then stop (OTP `{stop, Reason, R, S}`).
    Stop {
        /// The typed reply, encoded back through the envelope.
        reply: R,
        /// The exit reason, delivered to [`TypedGenServer::terminate`].
        reason: EtfTerm,
    },
    /// Stop without replying: the caller waits until its own timeout fires (OTP
    /// `{stop, Reason, S}` from `handle_call`).
    StopNoReply {
        /// The exit reason, delivered to [`TypedGenServer::terminate`].
        reason: EtfTerm,
    },
}

/// A type-erased future used by a deferred typed gen_server reply.
///
/// Service code normally creates this through [`TypedCallReply::defer`],
/// [`TypedCallReply::defer_timeout`], or
/// [`TypedCallReply::defer_hibernate`].
pub struct TypedDeferredReply<R> {
    future: Pin<Box<dyn Future<Output = R> + Send + 'static>>,
}

impl<R> TypedCallReply<R> {
    /// Continue serving messages and reply with `future`'s value when ready.
    ///
    /// The future is spawned after the callback returns. It may outlive the
    /// service process; VM shutdown cancels it with the rest of the VM-owned
    /// runtime. Encode expected failures in the request's reply type because a
    /// dropped or panicking future leaves the caller to its normal timeout.
    pub fn defer(future: impl Future<Output = R> + Send + 'static) -> Self {
        Self::Defer(TypedDeferredReply {
            future: Box::pin(future),
        })
    }

    /// Defer the reply and arm a receive timeout for the service.
    pub fn defer_timeout(future: impl Future<Output = R> + Send + 'static, after_ms: u64) -> Self {
        Self::DeferTimeout {
            reply: TypedDeferredReply {
                future: Box::pin(future),
            },
            after_ms,
        }
    }

    /// Defer the reply, then hibernate while waiting for the next message.
    pub fn defer_hibernate(future: impl Future<Output = R> + Send + 'static) -> Self {
        Self::DeferHibernate(TypedDeferredReply {
            future: Box::pin(future),
        })
    }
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

#[derive(Clone)]
struct TypedReplyRouter {
    runtime: Handle,
    host_op_tx: HostOpSender,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
}

impl TypedReplyRouter {
    fn from_scheduler(sched: &Scheduler, runtime: &Handle) -> Self {
        Self {
            runtime: runtime.clone(),
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
        }
    }

    fn spawn<R: Encode + 'static>(&self, envelope: GenCallEnvelope, reply: TypedDeferredReply<R>) {
        let host_op_tx = self.host_op_tx.clone();
        let pid_gen = Arc::clone(&self.pid_gen);
        let atom_table = Arc::clone(&self.atom_table);
        self.runtime.spawn(async move {
            let value = reply.future.await;
            let mut tx = DreamSubstrateTx::new(host_op_tx, pid_gen, atom_table);
            let _ = tx.reply_gen_call(&envelope, encode_reply(&value));
        });
    }
}

/// Runtime reply routing supplied to [`CallSet`] implementations.
///
/// This type is public only because [`calls!`] builds call sets across crate
/// boundaries. Service authors do not construct or use it.
#[doc(hidden)]
pub struct TypedReplyContext {
    router: TypedReplyRouter,
    envelope: GenCallEnvelope,
}

impl TypedReplyContext {
    fn defer<R: Encode + 'static>(self, reply: TypedDeferredReply<R>) -> GenCallEnvelope {
        self.router.spawn(self.envelope.clone(), reply);
        self.envelope
    }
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
    fn dispatch(state: S, term: TermRef<'_>, reply: TypedReplyContext) -> Result<CallReply<S>, S>;
}

/// One request followed by the remaining request set.
#[doc(hidden)]
#[allow(dead_code)] // Type-level list node; it is named but never constructed.
pub struct CallCons<Head, Tail>(PhantomData<(Head, Tail)>);

impl<S, R> CallSet<S> for R
where
    R: Request + Decode,
    R::Reply: 'static,
    S: HandleCall<R>,
{
    fn dispatch(
        mut state: S,
        term: TermRef<'_>,
        reply_context: TypedReplyContext,
    ) -> Result<CallReply<S>, S> {
        let request = match R::decode(term) {
            Ok(request) => request,
            Err(_) => return Err(state),
        };
        let reply = <S as HandleCall<R>>::handle_call(&mut state, request);
        Ok(encode_call_reply(reply, state, reply_context))
    }
}

impl<S, Head, Tail> CallSet<S> for CallCons<Head, Tail>
where
    Head: Request + Decode,
    Head::Reply: 'static,
    S: HandleCall<Head>,
    Tail: CallSet<S>,
{
    fn dispatch(
        mut state: S,
        term: TermRef<'_>,
        reply_context: TypedReplyContext,
    ) -> Result<CallReply<S>, S> {
        match Head::decode(term) {
            Ok(request) => {
                let reply = <S as HandleCall<Head>>::handle_call(&mut state, request);
                Ok(encode_call_reply(reply, state, reply_context))
            }
            Err(_) => Tail::dispatch(state, term, reply_context),
        }
    }
}

impl<S> CallSet<S> for NoMessage {
    fn dispatch(
        state: S,
        _term: TermRef<'_>,
        _reply: TypedReplyContext,
    ) -> Result<CallReply<S>, S> {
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

    /// Whether the service turns linked exits into messages.
    ///
    /// The default is `false`, matching an ordinary OTP `gen_server`. Override
    /// this only when [`handle_info`](Self::handle_info) or
    /// [`handle_foreign`](Self::handle_foreign) needs to handle `{'EXIT', ...}`
    /// messages explicitly.
    fn trap_exit() -> bool {
        false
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

pub(crate) struct TypedState<T> {
    service: T,
    reply_router: TypedReplyRouter,
}

pub(crate) struct TypedDormant<T: TypedHibernate> {
    service: T::Dormant,
    reply_router: TypedReplyRouter,
}

/// Adapts a [`TypedGenServer`] to the raw [`GenServer`] host.
///
/// This type is normally used through [`spawn_typed_gen_server`].
pub(crate) struct TypedAdapter<T>(PhantomData<T>);

impl<T: TypedGenServer> GenServer for TypedAdapter<T> {
    type State = TypedState<T>;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Err(EtfTerm::Atom(Atom::known(
            "typed_service_requires_constructor",
        )))
    }

    fn trap_exit() -> bool {
        T::trap_exit()
    }

    fn terminate(reason: EtfTerm, state: Self::State) {
        state.service.terminate(reason);
    }

    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        // Convert the ETF request back to a DREAM term, then decode it once at
        // the typed boundary.
        let request = to_dream(&envelope.request);
        let TypedState {
            service,
            reply_router,
        } = state;
        let reply_context = TypedReplyContext {
            router: reply_router.clone(),
            envelope: envelope.clone(),
        };
        match T::Calls::dispatch(service, TermRef::new(&request), reply_context) {
            Ok(reply) => wrap_call_reply(reply, reply_router),
            Err(mut service) => {
                // A foreign call is deliberately unanswered. Keeping its envelope
                // deferred preserves the caller's monitor or alias until timeout.
                let action = T::handle_foreign(&mut service, TermRef::new(&request));
                let state = TypedState {
                    service,
                    reply_router,
                };
                match action {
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
            Ok(m) => {
                let action = T::handle_cast(&mut state.service, m);
                cast_action(action, state)
            }
            Err(_) => {
                let action = T::handle_foreign(&mut state.service, TermRef::new(&msg));
                cast_action(action, state)
            }
        }
    }

    fn handle_info(mut state: Self::State, msg: EtfTerm) -> InfoReply<Self::State> {
        let msg = to_dream(&msg);
        match <T::Info as Decode>::decode(TermRef::new(&msg)) {
            Ok(m) => {
                let action = T::handle_info(&mut state.service, m);
                info_action(action, state)
            }
            Err(_) => {
                let action = T::handle_foreign(&mut state.service, TermRef::new(&msg));
                info_action(action, state)
            }
        }
    }

    fn handle_sys(state: Self::State, message: SystemMessage) -> SysReply<Self::State> {
        match message {
            // Render on the drive task, where the service state lives.
            SystemMessage::GetState => {
                let rendered = state
                    .service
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
    type Dormant = TypedDormant<T>;

    fn hibernate(state: Self::State) -> Self::Dormant {
        TypedDormant {
            service: T::hibernate(state.service),
            reply_router: state.reply_router,
        }
    }

    fn resume(dormant: Self::Dormant) -> Result<Self::State, EtfTerm> {
        Ok(TypedState {
            service: T::resume(dormant.service)?,
            reply_router: dormant.reply_router,
        })
    }
}

/// Scheduler-level assembly seam for a named typed Rust gen_server.
///
/// Application code uses
/// [`Node::spawn_named_typed_gen_server`](crate::Node::spawn_named_typed_gen_server),
/// which owns scheduler ingress and returns a VM-scoped process handle.
#[doc(hidden)]
pub fn spawn_typed_gen_server<T: TypedGenServer>(
    sched: &mut Scheduler,
    name: Atom,
    service: T,
    runtime: &Handle,
) -> Result<ErlPid, GenServerError<SubstrateError>> {
    let state = TypedState {
        service,
        reply_router: TypedReplyRouter::from_scheduler(sched, runtime),
    };
    crate::gen_server_host::spawn_gen_server_with_state::<TypedAdapter<T>>(
        sched,
        Some(name),
        state,
        runtime,
    )
}

pub(crate) fn spawn_anonymous_typed_gen_server<T: TypedGenServer>(
    sched: &mut Scheduler,
    service: T,
    runtime: &Handle,
) -> Result<ErlPid, GenServerError<SubstrateError>> {
    let state = TypedState {
        service,
        reply_router: TypedReplyRouter::from_scheduler(sched, runtime),
    };
    crate::gen_server_host::spawn_gen_server_with_state::<TypedAdapter<T>>(
        sched, None, state, runtime,
    )
}

/// Scheduler-level assembly seam for a named hibernating typed service.
///
/// Application code uses
/// [`Node::spawn_named_hibernating_typed_gen_server`](crate::Node::spawn_named_hibernating_typed_gen_server).
#[doc(hidden)]
pub fn spawn_hibernating_typed_gen_server<T: TypedHibernate>(
    sched: &mut Scheduler,
    name: Atom,
    service: T,
    runtime: &Handle,
    hibernate_after: HibernateAfter,
) -> Result<ErlPid, GenServerError<SubstrateError>> {
    let state = TypedState {
        service,
        reply_router: TypedReplyRouter::from_scheduler(sched, runtime),
    };
    crate::gen_server_host::spawn_hibernating_gen_server_with_state::<TypedAdapter<T>>(
        sched,
        Some(name),
        state,
        runtime,
        hibernate_after,
    )
}

pub(crate) fn spawn_anonymous_hibernating_typed_gen_server<T: TypedHibernate>(
    sched: &mut Scheduler,
    service: T,
    runtime: &Handle,
    hibernate_after: HibernateAfter,
) -> Result<ErlPid, GenServerError<SubstrateError>> {
    let state = TypedState {
        service,
        reply_router: TypedReplyRouter::from_scheduler(sched, runtime),
    };
    crate::gen_server_host::spawn_hibernating_gen_server_with_state::<TypedAdapter<T>>(
        sched,
        None,
        state,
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
#[cfg(feature = "beam")]
pub fn spawn_registered_typed_gen_server<T, I, E, F>(
    sched: &mut Scheduler,
    name: Atom,
    init_args: OffHeapTerm,
    runtime: &Handle,
    constructor: F,
) -> Result<ErlPid, crate::native_spawn_host::NativeChildStartError>
where
    T: TypedGenServer,
    I: Decode,
    E: Encode,
    F: FnOnce(I) -> Result<T, E>,
{
    let reply_router = TypedReplyRouter::from_scheduler(sched, runtime);
    crate::gen_server_host::spawn_gen_server_with_owned_init::<TypedAdapter<T>, _>(
        sched,
        Some(name),
        runtime,
        || {
            let init_args = OwnedTerm::from_off_heap(init_args);
            let decoded = init_args.decode::<I>().map_err(typed_init_decode_reason)?;
            constructor(decoded)
                .map_err(|reason| OwnedTerm::encode_owned(reason).into_off_heap())
                .map(|service| TypedState {
                    service,
                    reply_router,
                })
        },
    )
    .map_err(crate::native_spawn_host::NativeChildStartError::new)
}

/// Convert a codec error into the stable reason returned by
/// `dreamvm:spawn_native/2,3` when typed initialization cannot decode its
/// argument.
///
/// Shape: `{native_init_decode_error, Path, Detail}`. `Path` is `undefined` or
/// a UTF-8 binary. `Detail` is a tagged tuple whose remaining fields are
/// binaries or integers, so callers can match the category without parsing
/// display text.
#[cfg(feature = "beam")]
fn typed_init_decode_reason(error: ConvError) -> OffHeapTerm {
    let path = error.path().map_or_else(
        || DreamTerm::atom(Atom::known("undefined")),
        |path| DreamTerm::binary(path.as_bytes().to_vec()),
    );
    let binary = |value: &str| DreamTerm::binary(value.as_bytes().to_vec());
    let detail = match error.kind() {
        ConvErrorKind::WrongType { expected, got } => DreamTerm::tuple(vec![
            DreamTerm::atom(Atom::known("wrong_type")),
            binary(expected),
            binary(got),
        ]),
        ConvErrorKind::IntRange { target } => DreamTerm::tuple2(
            DreamTerm::atom(Atom::known("integer_out_of_range")),
            binary(target),
        ),
        ConvErrorKind::Utf8 { valid_up_to } => DreamTerm::tuple2(
            DreamTerm::atom(Atom::known("invalid_utf8")),
            encode_to_term(valid_up_to),
        ),
        ConvErrorKind::MissingKey { key } => {
            DreamTerm::tuple2(DreamTerm::atom(Atom::known("missing_key")), binary(key))
        }
        ConvErrorKind::UnknownVariant { expected, got } => {
            let expected = expected.iter().rev().fold(DreamTerm::nil(), |tail, value| {
                DreamTerm::cons(binary(value), tail)
            });
            DreamTerm::tuple(vec![
                DreamTerm::atom(Atom::known("unknown_variant")),
                expected,
                binary(got),
            ])
        }
        ConvErrorKind::NonAtomKey { got } => {
            DreamTerm::tuple2(DreamTerm::atom(Atom::known("non_atom_key")), binary(got))
        }
        ConvErrorKind::ImproperList { got_tail } => DreamTerm::tuple2(
            DreamTerm::atom(Atom::known("improper_list")),
            binary(got_tail),
        ),
    };
    OffHeapTerm::detach(&DreamTerm::tuple(vec![
        DreamTerm::atom(Atom::known("native_init_decode_error")),
        path,
        detail,
    ]))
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
fn encode_call_reply<R: Encode + 'static, S>(
    reply: TypedCallReply<R>,
    state: S,
    reply_context: TypedReplyContext,
) -> CallReply<S> {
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
        TypedCallReply::Defer(reply) => CallReply::Defer {
            envelope: reply_context.defer(reply),
            state,
        },
        TypedCallReply::DeferTimeout { reply, after_ms } => CallReply::DeferTimeout {
            envelope: reply_context.defer(reply),
            state,
            after_ms,
        },
        TypedCallReply::DeferHibernate(reply) => CallReply::DeferHibernate {
            envelope: reply_context.defer(reply),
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

fn wrap_call_reply<S>(
    reply: CallReply<S>,
    reply_router: TypedReplyRouter,
) -> CallReply<TypedState<S>> {
    let state = |service| TypedState {
        service,
        reply_router: reply_router.clone(),
    };
    match reply {
        CallReply::Reply {
            reply_term,
            state: service,
        } => CallReply::Reply {
            reply_term,
            state: state(service),
        },
        CallReply::ReplyTimeout {
            reply_term,
            state: service,
            after_ms,
        } => CallReply::ReplyTimeout {
            reply_term,
            state: state(service),
            after_ms,
        },
        CallReply::ReplyHibernate {
            reply_term,
            state: service,
        } => CallReply::ReplyHibernate {
            reply_term,
            state: state(service),
        },
        CallReply::Defer {
            envelope,
            state: service,
        } => CallReply::Defer {
            envelope,
            state: state(service),
        },
        CallReply::DeferTimeout {
            envelope,
            state: service,
            after_ms,
        } => CallReply::DeferTimeout {
            envelope,
            state: state(service),
            after_ms,
        },
        CallReply::DeferHibernate {
            envelope,
            state: service,
        } => CallReply::DeferHibernate {
            envelope,
            state: state(service),
        },
        CallReply::Stop {
            reply_term,
            reason,
            state: service,
        } => CallReply::Stop {
            reply_term,
            reason,
            state: state(service),
        },
        CallReply::StopNoReply {
            reason,
            state: service,
        } => CallReply::StopNoReply {
            reason,
            state: state(service),
        },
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
