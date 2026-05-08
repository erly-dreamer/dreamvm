//! RPC state machine.
//!
//! [`Rpc`] is the central type: a sans-io state machine that encodes OTP
//! `rpc:call` / `rpc:cast` requests and matches inbound distribution
//! events back to their pending callers.

use std::collections::HashMap;

use rizer_erldist::{DistEvent, DistMessage};
use rizer_etf::Term;
use rizer_symbols::{Atom, Pid, Ref};

use crate::{LocalCaller, RpcEncodeError};

/// An opaque handle to a pending `rpc:call`.
///
/// Returned by [`Rpc::call`] and passed to [`Rpc::poll`]. The id is
/// monotonically increasing and is never reused within a given `Rpc`
/// instance, so a stale id from a previous call will always produce
/// [`Status::Unknown`] rather than matching a later call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PendingId(u64);

/// The current status of a pending `rpc:call`.
///
/// Returned by [`Rpc::poll`].
#[derive(Debug)]
pub enum Status {
    /// The call was registered and no reply has been observed yet.
    Pending,
    /// A reply was matched; the pending entry is removed on read, so a
    /// subsequent `poll` of the same id returns [`Status::Unknown`].
    ///
    /// A failed remote call surfaces here as `{badrpc, _}` (OTP's
    /// `rpcify_exception` at `rpc.erl:540-563`). The discrimination
    /// between success and failure belongs in the consumer's reply
    /// parser, not in the state machine.
    Ready(Term),
    /// The `PendingId` was either never issued or has already been
    /// polled to completion. The two cases are not distinguished.
    Unknown,
}

/// Internal pending-call state.
#[allow(dead_code)]
enum PendingEntry {
    /// The alias-reference has been sent but no matching reply has
    /// arrived yet.
    Awaiting {
        /// The alias reference included in the `[alias | Mref]` improper
        /// list sent to the remote rex server.
        alias: Ref,
    },
    /// A reply matching this pending's alias has been observed.
    Ready {
        /// The reply `Term` extracted from the inbound `Send` message.
        reply: Term,
    },
}

/// A sans-io state machine for OTP `rpc:call` / `rpc:cast`.
///
/// Encodes typed `rpc:call` and `rpc:cast` requests as
/// [`DistMessage::RegSend`] values directed to the registered atom `rex`,
/// and matches inbound [`DistEvent`] reply messages back to the pending
/// caller via alias-reference correlation.
///
/// The state machine owns no sockets, no timers, and no runtime. The
/// blocking adapter (`rizer-erldist-blocking`, phase 4) drives the
/// underlying [`rizer_erldist::Connection`] and owns the per-pending
/// deadline wheel.
///
/// # Construction
///
/// ```ignore
/// let caller = LocalCaller { node, creation };
/// let rpc = Rpc::new(caller)?;
/// ```
///
/// Note: the scope doc declares `Rpc::new` as returning `Rpc` directly,
/// but since `creation != 0` must be validated before the state machine
/// can synthesise a valid `Pid`, `Rpc::new` returns
/// `Result<Rpc, RpcEncodeError>`. This matches the `rizer-symbols`
/// convention of validated constructors. Pass a non-zero `creation` (the
/// value negotiated by the underlying handshake) and the `Result` will
/// always be `Ok`.
#[allow(dead_code)]
pub struct Rpc {
    local: LocalCaller,
    /// Synthesised once at `Rpc::new` time; reused for every call.
    /// See scope doc "Notes on design choices" -- shared pid saves one
    /// allocation per call; rex uses send-not-monitor so uniqueness is
    /// not load-bearing.
    self_pid: Pid,
    /// Monotonic counter feeding `Reference` id + serial fields.
    next_alias_id: u64,
    /// Monotonic counter for `PendingId` values. Never reused.
    next_pending_id: u64,
    pending: HashMap<PendingId, PendingEntry>,
    /// Reverse index from alias `Ref` to `PendingId`, populated by
    /// `call` and cleared by `on_event` when a reply arrives.
    alias_index: HashMap<Ref, PendingId>,
}

impl Rpc {
    /// Build a new RPC state machine from a local caller identity.
    ///
    /// Validates that `local.creation` is non-zero (the `dist.h` zero
    /// value is the "no creation" sentinel and is rejected by
    /// `rizer-symbols`' `Pid` constructor). Returns
    /// `Err(RpcEncodeError::InvalidLocalCreation)` if the check fails.
    ///
    /// In normal usage `creation` comes from the value negotiated by
    /// the underlying [`rizer_erldist::Handshake`]; that path always
    /// produces a non-zero value, so the `Result` will always be `Ok`.
    pub fn new(local: LocalCaller) -> Result<Rpc, RpcEncodeError> {
        if local.creation == 0 {
            return Err(RpcEncodeError::InvalidLocalCreation {
                creation: local.creation,
            });
        }
        todo!("synthesise self_pid from local; initialise counters and maps")
    }

    /// Encode an `rpc:call` request.
    ///
    /// Synthesises a fresh alias-reference, records pending state keyed
    /// on it, and returns the [`DistMessage::RegSend`] ready to feed to
    /// `Connection::send` together with the [`PendingId`] to pass to
    /// [`Rpc::poll`].
    ///
    /// Wire shape:
    /// ```text
    /// RegSend { from: self_pid, to_name: atom("rex"),
    ///           message: {'$gen_call', {self_pid, [alias | Mref]},
    ///                                  {call, M, F, A, self_pid}} }
    /// ```
    ///
    /// The fifth element (`Gleader` in OTP) is set to `self_pid` in
    /// v0.1; group-leader redirection is out of scope (open question 2
    /// in the scope doc).
    #[allow(clippy::todo)]
    pub fn call(
        &mut self,
        _module: Atom,
        _function: Atom,
        _args: Term,
    ) -> (PendingId, DistMessage) {
        todo!(
            "synthesise alias-ref; build RegSend; insert pending + alias_index; return (PendingId, DistMessage)"
        )
    }

    /// Encode an `rpc:cast` (fire-and-forget) request.
    ///
    /// Builds the cast variant of the rex envelope. Returns the
    /// [`DistMessage::RegSend`] ready to feed to `Connection::send`.
    /// No [`PendingId`] is returned because the state machine has
    /// nothing to match on a cast.
    ///
    /// Wire shape:
    /// ```text
    /// RegSend { from: self_pid, to_name: atom("rex"),
    ///           message: {'$gen_cast', {cast, M, F, A, self_pid}} }
    /// ```
    #[allow(clippy::todo)]
    pub fn cast(&self, _module: Atom, _function: Atom, _args: Term) -> DistMessage {
        todo!("build RegSend cast envelope; no pending state")
    }

    /// Inspect an inbound distribution event.
    ///
    /// If the event is a `DistEvent::Message(DistMessage::Send { to:
    /// self_pid, message: {[alias | Mref], Reply} })` whose alias
    /// reference matches one of our pending calls, transitions that
    /// pending to `Ready(Reply)` and returns its [`PendingId`].
    ///
    /// All other event shapes are ignored and `None` is returned; they
    /// belong to the consumer.
    #[allow(clippy::todo)]
    pub fn on_event(&mut self, _event: &DistEvent) -> Option<PendingId> {
        todo!(
            "match Send to self_pid; extract [alias|Mref]; look up alias_index; transition to Ready"
        )
    }

    /// Query the status of a pending call.
    ///
    /// Returns:
    /// - [`Status::Pending`] if the alias is unmatched.
    /// - [`Status::Ready`]`(Term)` if a matching reply was observed; the
    ///   pending entry is removed on read so a second `poll` of the same
    ///   id returns [`Status::Unknown`].
    /// - [`Status::Unknown`] if the id was never issued or has already
    ///   been polled to completion.
    #[allow(clippy::todo)]
    pub fn poll(&mut self, _id: PendingId) -> Status {
        todo!("look up pending map; remove-on-Ready; return Status variant")
    }
}
