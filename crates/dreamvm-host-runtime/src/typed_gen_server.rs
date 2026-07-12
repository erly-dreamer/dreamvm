//! The typed callback boundary over the C1 gen_server home (v0.8 C2b, the
//! SDK's two-term-worlds close, `docs/rust-interop/04-messaging.md` "server
//! side").
//!
//! # The two worlds this closes
//!
//! The C1 service home ([`gen_server_host`](crate::spawn_gen_server)) speaks the
//! erly term world: its callbacks receive `erly_etf::Term` +
//! [`GenCallEnvelope`] and hand back raw reply terms. The C2 messaging surface
//! ([`dreamvm_messaging`]) speaks the codec world:
//! [`Request`]/[`Decode`]/[`Encode`] over [`TermRef`], the SAME `Request` type a
//! native [`Node::call`](crate::Node) or an Elixir `GenServer.call` puts on the
//! wire. `04`'s law -- "the same `Request` types arrive through the erly
//! `GenServer` callbacks" -- requires unifying them.
//!
//! This module is that unification: [`TypedGenServer`] is a callback trait whose
//! `handle_call` receives the DECODED [`Request`] and returns a typed reply, and
//! whose `handle_cast` / `handle_info` receive decoded protocol values. One
//! protocol definition then serves all three audiences at once -- Elixir
//! callers, native callers, and the service implementation -- with no
//! hand-written `erly_etf::Term` matching in the callback body.
//!
//! # It is ADDITIVE over the C1 home
//!
//! [`spawn_typed_gen_server`] is a thin adapter over
//! [`spawn_gen_server`](crate::spawn_gen_server): [`TypedAdapter`] implements the
//! C1 [`GenServer`] trait, decoding each inbound payload at the boundary and
//! encoding the reply, then delegating to the typed callbacks. The raw C1 layer
//! stays exactly as it was -- a first-party host that wants zero-conversion
//! access to `erly_etf::Term` keeps using [`spawn_gen_server`](crate::spawn_gen_server)
//! directly. The typed layer is the ergonomic surface an SDK author reaches for;
//! the raw layer is the perf-critical seam it sits on.
//!
//! # The decode-miss contract (Foreign, mirrored server-side)
//!
//! A term that decodes as none of the service's protocol must NOT crash the
//! service -- exactly [`Delivery::Foreign`](dreamvm_messaging::Delivery)'s
//! open-world philosophy, pointed at the server. Here the typed layer's contract
//! is explicit: a decode miss on a call / cast / info routes to a REQUIRED
//! [`TypedGenServer::handle_foreign`] arm. `handle_foreign` has no default impl,
//! so an author cannot silently drop the open world -- the same unskippability
//! `Delivery::Foreign`-as-a-variant buys the fiber receiver, expressed here as a
//! mandatory trait method. A foreign CALL is left un-replied (the caller's
//! monitor/alias times out, BEAM-faithfully, exactly as
//! [`classify`](dreamvm_messaging::classify) drops a foreign `$gen_call`
//! caller-side); a foreign CAST / INFO simply continues.
//!
//! # Conversion cost (a known, bounded follow-up)
//!
//! The C1 drive loop hands the callback an `erly_etf::Term` (it converts the
//! inbound DREAM mailbox term to ETF to build the envelope). Decoding through the
//! codec then converts that ETF back to a DREAM term to run [`Decode`]. That
//! DREAM -> ETF -> DREAM round trip is redundant work the raw C1 path does not
//! pay; it is the price of staying strictly ADDITIVE over the C1 boundary (the
//! alternative -- a parallel typed drive loop decoding straight from the original
//! DREAM mailbox term -- forks the drive loop this increment deliberately does
//! not touch). It is one codec decode, not a double-decode; the redundant
//! conversion is a bounded perf follow-up, not a correctness issue.

use std::marker::PhantomData;

use dreamvm_etf::{dream_to_etf_for_format, dream_to_etf_unindexed, etf_to_dream_unindexed};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode, TermRef, encode_to_term};
use dreamvm_term::Term as DreamTerm;
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, GenServer, GenServerError, SysReply, SystemMessage};
use erly_node_substrate::GenCallEnvelope;
use erly_symbols::{Atom, Pid as ErlPid};
use tokio::runtime::Handle;

use dreamvm_node_substrate::SubstrateError;
use dreamvm_sched::Scheduler;

// The cast / info reply enums are shared verbatim with the raw home -- a cast or
// info callback answers no caller, so there is no reply term to type and nothing
// the codec would add. Re-exported so a `TypedGenServer` author names them
// without a direct `erly-genserver-core` dependency.
pub use erly_genserver_core::{CastReply, InfoReply};

/// The typed reply from [`TypedGenServer::handle_call`]: the codec-world twin of
/// [`CallReply`], carrying a typed reply value `R` instead of a raw reply term.
///
/// The layer encodes `R` back through the envelope on the way out. Exit reasons
/// stay `erly_etf::Term`: a stop reason is an open exit term (it flows to
/// [`TypedGenServer::terminate`] and to linked peers as-is), exactly as the
/// fiber receiver's [`Delivery::Exit`](dreamvm_messaging::Delivery) reason is a
/// raw term -- the codec does not type it.
///
/// The `{noreply, ...}` deferred-reply family (holding the reply capability to
/// answer later -- the reentrancy-law defer) is intentionally absent in v0.8: a
/// typed deferred reply needs a typed reply capability threaded out of the
/// static callback, which the C1 boundary does not carry. Defer through the raw
/// [`CallReply::Defer`] path (`spawn_gen_server`) until the typed defer lands.
pub enum TypedCallReply<R, S> {
    /// Reply now with `reply` and continue with `state` (OTP `{reply, R, S}`).
    Reply {
        /// The typed reply, encoded back through the envelope.
        reply: R,
        /// The next state.
        state: S,
    },
    /// Reply now, continue, and arm a receive-timeout (OTP
    /// `{reply, R, S, Timeout}`).
    ReplyTimeout {
        /// The typed reply, encoded back through the envelope.
        reply: R,
        /// The next state.
        state: S,
        /// Milliseconds until the receive-timeout fires.
        after_ms: u64,
    },
    /// Reply now, then stop (OTP `{stop, Reason, R, S}`).
    Stop {
        /// The typed reply, encoded back through the envelope.
        reply: R,
        /// The exit reason, delivered to [`TypedGenServer::terminate`].
        reason: EtfTerm,
        /// The final state, delivered to [`TypedGenServer::terminate`].
        state: S,
    },
    /// Stop WITHOUT replying: the caller hangs until its own timeout fires (OTP
    /// `{stop, Reason, S}` from `handle_call`).
    StopNoReply {
        /// The exit reason, delivered to [`TypedGenServer::terminate`].
        reason: EtfTerm,
        /// The final state, delivered to [`TypedGenServer::terminate`].
        state: S,
    },
}

/// The reply from [`TypedGenServer::handle_foreign`]: continue past the
/// open-world term, or stop.
///
/// A foreign CALL is never replied to regardless of this reply -- the caller
/// times out BEAM-faithfully; `Continue` vs `Stop` only decides whether the
/// SERVICE keeps running.
pub enum ForeignReply<S> {
    /// Continue with `state` (a foreign call is left un-replied; a foreign
    /// cast / info is simply dropped).
    Continue {
        /// The next state.
        state: S,
    },
    /// Stop the service; `reason` goes to [`TypedGenServer::terminate`].
    Stop {
        /// The exit reason.
        reason: EtfTerm,
        /// The final state.
        state: S,
    },
}

/// A supervised Rust gen_server whose callbacks speak the codec, not raw
/// `erly_etf::Term` (v0.8 C2b).
///
/// The typed twin of the C1 [`GenServer`] trait: `handle_call` receives the
/// decoded [`Request`] and returns a [`TypedCallReply`] the layer encodes back
/// through the envelope; `handle_cast` / `handle_info` receive decoded protocol
/// values. Define the protocol once ([`Call`](Self::Call) with
/// `#[derive(Request)]` + `#[reply(T)]`) and it serves the native
/// [`Node::call`](crate::Node), a raw wire `gen_server:call` from Elixir, and
/// this service -- one definition end to end.
///
/// Implement this and call [`spawn_typed_gen_server`]; the service runs
/// supervised with a real pid, reachable from BEAM by an ordinary
/// `gen_server:call` to its registered name.
pub trait TypedGenServer: Send + 'static {
    /// Per-service callback state.
    type State: Send + 'static;

    /// The typed request protocol this service answers. [`Request`] supplies the
    /// [`Reply`](Request::Reply) type the layer encodes back; [`Decode`] decodes
    /// the inbound `$gen_call` payload.
    type Call: Request + Decode;

    /// The typed cast protocol (decoded from the `$gen_cast` payload).
    type Cast: Decode;

    /// The typed info protocol (decoded from a plain inbound message).
    type Info: Decode;

    /// Initialise the service state from `args`. `Ok(state)` starts the loop;
    /// `Err(reason)` aborts before it (the name is unregistered, the slot freed)
    /// -- OTP's `gen_server:init_it/6`. Args stay `erly_etf::Term`: init args
    /// arrive from BEAM `start_link` and are not part of the typed protocol.
    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm>;

    /// Answer a decoded synchronous request.
    fn handle_call(
        state: Self::State,
        request: Self::Call,
    ) -> TypedCallReply<<Self::Call as Request>::Reply, Self::State>;

    /// Handle a decoded cast (fire-and-forget).
    fn handle_cast(state: Self::State, msg: Self::Cast) -> CastReply<Self::State>;

    /// Handle a decoded info message.
    fn handle_info(state: Self::State, msg: Self::Info) -> InfoReply<Self::State>;

    /// Handle a term that decoded as NONE of the service's protocol -- the open
    /// world, server-side.
    ///
    /// REQUIRED (no default): a decode miss must not crash the service, and the
    /// author must decide what an unexpected message means, so the open world is
    /// unskippable -- exactly as [`Delivery::Foreign`](dreamvm_messaging::Delivery)
    /// being a variant makes it unskippable for the fiber receiver. `term` is the
    /// undecodable payload as a borrowed codec view (inspect it with
    /// [`TermRef`], or re-decode it as some other shape). A foreign CALL is left
    /// un-replied whatever this returns.
    fn handle_foreign(state: Self::State, term: TermRef<'_>) -> ForeignReply<Self::State>;

    /// Render this service's state as a map-shaped term for
    /// `dreamvm_native:get_state/1` (and the crash dump) -- the E3 `:sys.get_state`
    /// analog, rendered WHERE the state lives (in this drive task, synchronously).
    ///
    /// Default: the `'$opaque'` sentinel (the state is not introspectable). A
    /// service whose `State` derives [`Inspect`](dreamvm_nif::Inspect) opts in
    /// with a one-line override:
    ///
    /// ```ignore
    /// fn inspect_state(state: &Self::State) -> Term { state.inspect() }
    /// ```
    ///
    /// The override is manual because stable Rust cannot auto-detect an `Inspect`
    /// impl at the generic render site (no `min_specialization`); the redaction /
    /// map shape all come from the derive, only the opt-in wiring is by hand.
    fn inspect_state(_state: &Self::State) -> DreamTerm {
        DreamTerm::atom(Atom::known("$opaque"))
    }

    /// Whether the service traps EXIT signals (default `true`, OTP's
    /// `proc_lib`-spawned gen_server semantics).
    fn trap_exit() -> bool {
        true
    }

    /// Called when the service is stopping. `reason` is an open exit term.
    fn terminate(_reason: EtfTerm, _state: Self::State) {}
}

/// The C1-[`GenServer`] adapter that makes a [`TypedGenServer`] `T` run on the
/// existing service home: it decodes each inbound payload at the boundary,
/// encodes the reply, and delegates to `T`'s typed callbacks. Never
/// instantiated -- the `GenServer` callbacks are static; the type only carries
/// `T`.
pub struct TypedAdapter<T>(PhantomData<T>);

impl<T: TypedGenServer> GenServer for TypedAdapter<T> {
    type State = T::State;

    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm> {
        T::init(args)
    }

    fn trap_exit() -> bool {
        T::trap_exit()
    }

    fn terminate(reason: EtfTerm, state: Self::State) {
        T::terminate(reason, state);
    }

    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        // Convert the ETF request back to a DREAM term so the codec can read it
        // (the DREAM -> ETF -> DREAM round trip noted in the module docs), then
        // decode once at this boundary.
        let request = to_dream(&envelope.request);
        match <T::Call as Decode>::decode(TermRef::new(&request)) {
            Ok(req) => encode_call_reply(T::handle_call(state, req)),
            // A foreign call is left un-replied: hand the envelope to `Defer`
            // and never answer it, so the caller's monitor/alias times out
            // exactly as `classify` drops a foreign `$gen_call` caller-side.
            Err(_) => match T::handle_foreign(state, TermRef::new(&request)) {
                ForeignReply::Continue { state } => CallReply::Defer { envelope, state },
                ForeignReply::Stop { reason, state } => CallReply::StopNoReply { reason, state },
            },
        }
    }

    fn handle_cast(state: Self::State, msg: EtfTerm) -> CastReply<Self::State> {
        let msg = to_dream(&msg);
        match <T::Cast as Decode>::decode(TermRef::new(&msg)) {
            Ok(m) => T::handle_cast(state, m),
            Err(_) => match T::handle_foreign(state, TermRef::new(&msg)) {
                ForeignReply::Continue { state } => CastReply::Continue { state },
                ForeignReply::Stop { reason, state } => CastReply::Stop { reason, state },
            },
        }
    }

    fn handle_info(state: Self::State, msg: EtfTerm) -> InfoReply<Self::State> {
        let msg = to_dream(&msg);
        match <T::Info as Decode>::decode(TermRef::new(&msg)) {
            Ok(m) => T::handle_info(state, m),
            Err(_) => match T::handle_foreign(state, TermRef::new(&msg)) {
                ForeignReply::Continue { state } => InfoReply::Continue { state },
                ForeignReply::Stop { reason, state } => InfoReply::Stop { reason, state },
            },
        }
    }

    fn handle_sys(state: Self::State, message: SystemMessage) -> SysReply<Self::State> {
        match message {
            // `sys:get_state` / `dreamvm_native:get_state` (E3): render T's state
            // WHERE it lives -- synchronously, in this drive task -- via the
            // service's Inspect hook, replying the OTP-verbatim `{ok, State}`.
            SystemMessage::GetState => {
                let rendered = T::inspect_state(&state);
                let ok_tuple = DreamTerm::tuple(vec![DreamTerm::atom(Atom::known("ok")), rendered]);
                let reply_term = dream_to_etf_unindexed(&ok_tuple)
                    .unwrap_or_else(|_| dream_to_etf_for_format(&ok_tuple));
                SysReply::Reply { reply_term, state }
            }
            // Every other sys command keeps the C1 default (Ignore -> the peer's
            // `sys:` call times out), unchanged by this override.
            _ => SysReply::Ignore { state },
        }
    }
}

/// Spawn a supervised typed Rust gen_server registered under `name`, returning
/// its pid (v0.8 C2b).
///
/// A thin, purely additive wrapper over
/// [`spawn_gen_server`](crate::spawn_gen_server): it hosts `T` through the
/// [`TypedAdapter`], so `T` gets the full C1 lifecycle (mint pid + register name
/// atomically, `init` on the caller's thread, tokio drive task, P2
/// exit-to-peers supervision) with typed callbacks.
pub fn spawn_typed_gen_server<T: TypedGenServer>(
    sched: &mut Scheduler,
    name: Atom,
    init_args: EtfTerm,
    runtime: &Handle,
) -> Result<ErlPid, GenServerError<SubstrateError>> {
    crate::spawn_gen_server::<TypedAdapter<T>>(sched, name, init_args, runtime)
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

/// Map a [`TypedCallReply`] onto the raw [`CallReply`], encoding the typed reply
/// value back through the codec. The envelope is retained by the C1 dispatch
/// (it clones before calling the callback), so the reply-bearing arms carry no
/// envelope here.
fn encode_call_reply<R: Encode, S>(reply: TypedCallReply<R, S>) -> CallReply<S> {
    match reply {
        TypedCallReply::Reply { reply, state } => CallReply::Reply {
            reply_term: encode_reply(&reply),
            state,
        },
        TypedCallReply::ReplyTimeout {
            reply,
            state,
            after_ms,
        } => CallReply::ReplyTimeout {
            reply_term: encode_reply(&reply),
            state,
            after_ms,
        },
        TypedCallReply::Stop {
            reply,
            reason,
            state,
        } => CallReply::Stop {
            reply_term: encode_reply(&reply),
            reason,
            state,
        },
        TypedCallReply::StopNoReply { reason, state } => CallReply::StopNoReply { reason, state },
    }
}

/// Encode a typed reply to the `erly_etf::Term` the C1 reply path sends.
///
/// An encoded reply is a standard term, so `dream_to_etf_unindexed` succeeds;
/// the infallible `dream_to_etf_for_format` is the belt-and-braces fallback for
/// the (unreachable here) shapes it rejects, keeping the reply path panic-free.
fn encode_reply<R: Encode>(reply: &R) -> EtfTerm {
    let dream = encode_to_term(reply);
    dream_to_etf_unindexed(&dream).unwrap_or_else(|_| dream_to_etf_for_format(&dream))
}
