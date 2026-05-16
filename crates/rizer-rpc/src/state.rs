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
#[derive(Debug, PartialEq)]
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
#[derive(Debug)]
enum PendingEntry {
    Awaiting,
    Ready { reply: Term },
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
#[derive(Debug)]
pub struct Rpc {
    /// Synthesised once at `Rpc::new` time; reused for every call. See
    /// scope doc "Notes on design choices" -- shared pid saves one
    /// allocation per call; rex uses send-not-monitor so uniqueness is
    /// not load-bearing.
    self_pid: Pid,
    /// Atom identifying the local node, derived from `LocalCaller::node`.
    /// Reused for synthesised `Pid` and `Ref` values.
    self_node_atom: Atom,
    /// Local creation, mirrored from `LocalCaller::creation`. Stamped
    /// onto every synthesised `Ref`.
    self_creation: u32,
    /// The destination atom `rex`. Built once at `Rpc::new` and reused.
    rex_atom: Atom,
    /// The atom `'$gen_call'`. Built once at `Rpc::new` and reused.
    gen_call_atom: Atom,
    /// The atom `'$gen_cast'`. Built once at `Rpc::new` and reused.
    gen_cast_atom: Atom,
    /// The atom `call` (the rex request tag for call). Reused.
    call_atom: Atom,
    /// The atom `cast` (the rex request tag for cast). Reused.
    cast_atom: Atom,
    /// The atom `block_call` (the rex request tag for block_call). Reused.
    block_call_atom: Atom,
    /// The atom `alias` (the improper-list head in the alias-mref tag).
    /// Reused.
    alias_atom: Atom,
    /// Monotonic counter feeding `Reference` id words. Each call consumes
    /// one increment.
    next_alias_counter: u64,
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
    /// Validates that `local.creation` is non-zero. RPC over
    /// distribution embeds the local pid as the `from` field of
    /// every `gen_call` it sends; the remote `gen_server` replies
    /// to that pid via the distribution layer, which keys delivery
    /// on the caller's node-incarnation creation. `creation == 0`
    /// is the pre-distribution / local-encoding marker (ADR 0012)
    /// and would not match any live incarnation, so replies would
    /// be silently dropped. Returns
    /// `Err(RpcEncodeError::InvalidLocalCreation)` on zero.
    ///
    /// In normal usage `creation` comes from the value negotiated
    /// by the underlying [`rizer_erldist::Handshake`]; that path
    /// always produces a non-zero value, so the `Result` will
    /// always be `Ok`.
    pub fn new(local: LocalCaller) -> Result<Rpc, RpcEncodeError> {
        if local.creation == 0 {
            return Err(RpcEncodeError::InvalidLocalCreation {
                creation: local.creation,
            });
        }

        let self_node_atom = atom_from_node_name(&local);
        let self_pid = Pid::new(self_node_atom.clone(), 0, 0, local.creation);

        Ok(Rpc {
            self_pid,
            self_node_atom,
            self_creation: local.creation,
            rex_atom: known_atom("rex"),
            gen_call_atom: known_atom("$gen_call"),
            gen_cast_atom: known_atom("$gen_cast"),
            call_atom: known_atom("call"),
            cast_atom: known_atom("cast"),
            block_call_atom: known_atom("block_call"),
            alias_atom: known_atom("alias"),
            next_alias_counter: 1,
            next_pending_id: 1,
            pending: HashMap::new(),
            alias_index: HashMap::new(),
        })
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
    /// The fifth element (`Gleader` in OTP) is set to `self_pid`; use
    /// [`Rpc::call_with_gleader`] to redirect IO to a specific group-leader
    /// pid.
    pub fn call(&mut self, module: Atom, function: Atom, args: Term) -> (PendingId, DistMessage) {
        let alias = self.fresh_ref();
        let pending_id = PendingId(self.next_pending_id);
        self.next_pending_id += 1;

        self.pending.insert(pending_id, PendingEntry::Awaiting);
        self.alias_index.insert(alias.clone(), pending_id);

        let alias_tag = Term::List {
            elements: vec![Term::Atom(self.alias_atom.clone())],
            tail: Box::new(Term::Reference(alias)),
        };
        let from_with_alias = Term::Tuple(vec![Term::Pid(self.self_pid.clone()), alias_tag]);
        let request = Term::Tuple(vec![
            Term::Atom(self.call_atom.clone()),
            Term::Atom(module),
            Term::Atom(function),
            args,
            Term::Pid(self.self_pid.clone()),
        ]);
        let envelope = Term::Tuple(vec![
            Term::Atom(self.gen_call_atom.clone()),
            from_with_alias,
            request,
        ]);

        let dist_message = DistMessage::RegSend {
            from: self.self_pid.clone(),
            to_name: self.rex_atom.clone(),
            message: envelope,
            trace_token: None,
        };

        (pending_id, dist_message)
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
    pub fn cast(&self, module: Atom, function: Atom, args: Term) -> DistMessage {
        let request = Term::Tuple(vec![
            Term::Atom(self.cast_atom.clone()),
            Term::Atom(module),
            Term::Atom(function),
            args,
            Term::Pid(self.self_pid.clone()),
        ]);
        let envelope = Term::Tuple(vec![Term::Atom(self.gen_cast_atom.clone()), request]);

        DistMessage::RegSend {
            from: self.self_pid.clone(),
            to_name: self.rex_atom.clone(),
            message: envelope,
            trace_token: None,
        }
    }

    /// Inspect an inbound distribution event.
    ///
    /// Matches the two reply shapes a real BEAM peer can use:
    ///
    /// - `DistMessage::AliasSend { alias, message: {[alias|Mref], Reply}, .. }`:
    ///   the canonical OTP path. `gen:reply/2` for an alias-tagged
    ///   `From` does `Alias ! {Tag, Reply}` (`gen.erl:549-550`);
    ///   on the wire this is `DOP_ALIAS_SEND` (op 33), gated on
    ///   `DFLAG_ALIAS`. The `alias` field of `AliasSend` is the
    ///   alias-ref directly; the message body wraps the same ref in
    ///   the `[alias|Ref]` envelope (per OTP's send-side `Tag`).
    /// - `DistMessage::Send { to: self_pid, message: {[alias|Mref], Reply} }`:
    ///   the legacy path used by older OTP releases that lack
    ///   `DFLAG_ALIAS`, or by tooling that emits the old shape.
    ///   Kept for compatibility; v0.1's outgoing flag set advertises
    ///   `DFLAG_ALIAS` so a modern peer prefers `AliasSend`.
    ///
    /// On a match the pending entry transitions to `Ready(Reply)` and
    /// the [`PendingId`] is returned. All other event shapes are
    /// ignored and `None` is returned; they belong to the consumer.
    pub fn on_event(&mut self, event: &DistEvent) -> Option<PendingId> {
        // `Closed` carries no per-call match information; it drains all
        // pending state so subsequent `poll(id)` calls return
        // `Status::Unknown`. The consumer reads that as "peer went down
        // mid-call" without needing to inspect the event stream itself.
        if let DistEvent::Closed = event {
            let _ = self.on_disconnect();
            return None;
        }
        let DistEvent::Message(msg) = event else {
            return None;
        };
        let (matched_alias, reply): (Ref, Term) = match msg.as_ref() {
            DistMessage::AliasSend { alias, message, .. } => {
                // Validate the message body is `{[alias|Ref], Reply}` and
                // cross-check the inner Ref against the wire alias. Per
                // gen.erl:549-550, OTP sends `Alias ! {Tag, Reply}` where
                // `Tag = [alias|Alias]`, so the inner Ref MUST equal the
                // send target. A mismatch is a peer protocol error.
                let Term::Tuple(elements) = message else {
                    return None;
                };
                if elements.len() != 2 {
                    return None;
                }
                let inner_ref = match_alias_tag(&elements[0], &self.alias_atom)?;
                if inner_ref != alias {
                    return None;
                }
                (alias.clone(), elements[1].clone())
            }
            DistMessage::Send { to, message, .. } => {
                if to != &self.self_pid {
                    return None;
                }
                let Term::Tuple(elements) = message else {
                    return None;
                };
                if elements.len() != 2 {
                    return None;
                }
                let alias_ref = match_alias_tag(&elements[0], &self.alias_atom)?;
                (alias_ref.clone(), elements[1].clone())
            }
            _ => return None,
        };

        let pending_id = self.alias_index.remove(&matched_alias)?;
        self.pending
            .insert(pending_id, PendingEntry::Ready { reply });
        Some(pending_id)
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
    pub fn poll(&mut self, id: PendingId) -> Status {
        match self.pending.remove(&id) {
            None => Status::Unknown,
            Some(PendingEntry::Awaiting) => {
                self.pending.insert(id, PendingEntry::Awaiting);
                Status::Pending
            }
            Some(PendingEntry::Ready { reply }) => Status::Ready(reply),
        }
    }

    /// Encode an `rpc:block_call` request.
    ///
    /// Same wire shape as [`Rpc::call`] but uses the `block_call` request
    /// tag, which instructs the remote rex server to run the function
    /// synchronously (blocking the rex gen_server loop) rather than spawning
    /// a worker process. Use sparingly: while the rex server is blocked no
    /// other rpc calls on the remote node can be dispatched.
    ///
    /// Wire shape (`rpc.erl:201`):
    /// ```text
    /// RegSend { from: self_pid, to_name: atom("rex"),
    ///           message: {'$gen_call', {self_pid, [alias | Mref]},
    ///                                  {block_call, M, F, A, self_pid}} }
    /// ```
    ///
    /// **Group-leader divergence from OTP.** OTP's `rpc:block_call/4`
    /// passes the caller's `group_leader()` as the `Gleader` element so
    /// remote `io:format` output streams back to the caller's IO server.
    /// This crate has no real local process to serve as a group leader,
    /// so the slot defaults to `self_pid` (the synthesised originator);
    /// any IO the remote function attempts is sent to that pid and
    /// silently consumed because no process listens. Consumers that
    /// need IO routing reach for [`Rpc::block_call_with_gleader`],
    /// mirroring the [`Rpc::call_with_gleader`] / [`Rpc::call`] split.
    ///
    /// Returns `(PendingId, DistMessage)` like [`Rpc::call`]; poll with
    /// [`Rpc::poll`] the same way.
    pub fn block_call(
        &mut self,
        module: Atom,
        function: Atom,
        args: Term,
    ) -> (PendingId, DistMessage) {
        let alias = self.fresh_ref();
        let pending_id = PendingId(self.next_pending_id);
        self.next_pending_id += 1;

        self.pending.insert(pending_id, PendingEntry::Awaiting);
        self.alias_index.insert(alias.clone(), pending_id);

        let alias_tag = Term::List {
            elements: vec![Term::Atom(self.alias_atom.clone())],
            tail: Box::new(Term::Reference(alias)),
        };
        let from_with_alias = Term::Tuple(vec![Term::Pid(self.self_pid.clone()), alias_tag]);
        let request = Term::Tuple(vec![
            Term::Atom(self.block_call_atom.clone()),
            Term::Atom(module),
            Term::Atom(function),
            args,
            Term::Pid(self.self_pid.clone()),
        ]);
        let envelope = Term::Tuple(vec![
            Term::Atom(self.gen_call_atom.clone()),
            from_with_alias,
            request,
        ]);

        let dist_message = DistMessage::RegSend {
            from: self.self_pid.clone(),
            to_name: self.rex_atom.clone(),
            message: envelope,
            trace_token: None,
        };

        (pending_id, dist_message)
    }

    /// Encode an `rpc:call` with a caller-supplied group-leader pid.
    ///
    /// Identical to [`Rpc::call`] except the fifth element of the request
    /// tuple (`Gleader` in OTP) is `gleader` rather than `self_pid`. The
    /// remote rex worker sets its group leader to this pid, so IO produced
    /// during the call (e.g. `io:format`) is routed to a process the caller
    /// controls.
    ///
    /// Wire shape (`rpc.erl:180-189`):
    /// ```text
    /// RegSend { from: self_pid, to_name: atom("rex"),
    ///           message: {'$gen_call', {self_pid, [alias | Mref]},
    ///                                  {call, M, F, A, gleader}} }
    /// ```
    ///
    /// Returns `(PendingId, DistMessage)` like [`Rpc::call`].
    pub fn call_with_gleader(
        &mut self,
        gleader: Pid,
        module: Atom,
        function: Atom,
        args: Term,
    ) -> (PendingId, DistMessage) {
        let alias = self.fresh_ref();
        let pending_id = PendingId(self.next_pending_id);
        self.next_pending_id += 1;

        self.pending.insert(pending_id, PendingEntry::Awaiting);
        self.alias_index.insert(alias.clone(), pending_id);

        let alias_tag = Term::List {
            elements: vec![Term::Atom(self.alias_atom.clone())],
            tail: Box::new(Term::Reference(alias)),
        };
        let from_with_alias = Term::Tuple(vec![Term::Pid(self.self_pid.clone()), alias_tag]);
        let request = Term::Tuple(vec![
            Term::Atom(self.call_atom.clone()),
            Term::Atom(module),
            Term::Atom(function),
            args,
            Term::Pid(gleader),
        ]);
        let envelope = Term::Tuple(vec![
            Term::Atom(self.gen_call_atom.clone()),
            from_with_alias,
            request,
        ]);

        let dist_message = DistMessage::RegSend {
            from: self.self_pid.clone(),
            to_name: self.rex_atom.clone(),
            message: envelope,
            trace_token: None,
        };

        (pending_id, dist_message)
    }

    /// Encode an `rpc:block_call` with a caller-supplied group-leader pid.
    ///
    /// Identical to [`Rpc::block_call`] except the fifth element of the
    /// request tuple (`Gleader` in OTP) is `gleader` rather than `self_pid`.
    /// Combines serialised remote execution (blocking the rex gen_server) with
    /// IO routing to a specific group-leader process.
    ///
    /// Wire shape:
    /// ```text
    /// RegSend { from: self_pid, to_name: atom("rex"),
    ///           message: {'$gen_call', {self_pid, [alias | Mref]},
    ///                                  {block_call, M, F, A, gleader}} }
    /// ```
    ///
    /// Returns `(PendingId, DistMessage)` like [`Rpc::block_call`].
    pub fn block_call_with_gleader(
        &mut self,
        gleader: Pid,
        module: Atom,
        function: Atom,
        args: Term,
    ) -> (PendingId, DistMessage) {
        let alias = self.fresh_ref();
        let pending_id = PendingId(self.next_pending_id);
        self.next_pending_id += 1;

        self.pending.insert(pending_id, PendingEntry::Awaiting);
        self.alias_index.insert(alias.clone(), pending_id);

        let alias_tag = Term::List {
            elements: vec![Term::Atom(self.alias_atom.clone())],
            tail: Box::new(Term::Reference(alias)),
        };
        let from_with_alias = Term::Tuple(vec![Term::Pid(self.self_pid.clone()), alias_tag]);
        let request = Term::Tuple(vec![
            Term::Atom(self.block_call_atom.clone()),
            Term::Atom(module),
            Term::Atom(function),
            args,
            Term::Pid(gleader),
        ]);
        let envelope = Term::Tuple(vec![
            Term::Atom(self.gen_call_atom.clone()),
            from_with_alias,
            request,
        ]);

        let dist_message = DistMessage::RegSend {
            from: self.self_pid.clone(),
            to_name: self.rex_atom.clone(),
            message: envelope,
            trace_token: None,
        };

        (pending_id, dist_message)
    }

    /// Drain all pending entries on connection close.
    ///
    /// When the adapter detects that the underlying connection has closed
    /// (nodedown), it calls this method to flush outstanding pendings.
    /// Returns the drained [`PendingId`]s in ascending order so the caller
    /// can iterate them and clean up application-side state.
    ///
    /// Both `Awaiting` and `Ready` entries are drained. After this call,
    /// `pending` and `alias_index` are empty; polling any of the returned
    /// ids returns [`Status::Unknown`].
    pub fn on_disconnect(&mut self) -> Vec<PendingId> {
        self.alias_index.clear();
        let mut ids: Vec<PendingId> = self.pending.drain().map(|(id, _)| id).collect();
        ids.sort_unstable_by_key(|id| id.0);
        ids
    }

    /// The synthesised local pid the state machine claims on the wire.
    ///
    /// Exposed so consumers (and tests) can confirm the pid the state
    /// machine is using; not generally needed for normal call/cast/poll
    /// flow.
    pub fn self_pid(&self) -> &Pid {
        &self.self_pid
    }

    fn fresh_ref(&mut self) -> Ref {
        let counter = self.next_alias_counter;
        self.next_alias_counter += 1;
        let lo = counter as u32;
        let hi = (counter >> 32) as u32;
        // Trailing constant `1` keeps `Ref::new`'s zero-stripping from
        // collapsing the high word when `hi == 0`, so every counter
        // value yields a distinct three-word reference.
        Ref::new(
            self.self_node_atom.clone(),
            self.self_creation,
            &[lo, hi, 1],
        )
        .expect("creation non-zero and ids slice length 3")
    }
}

fn match_alias_tag<'a>(term: &'a Term, alias_atom: &Atom) -> Option<&'a Ref> {
    let Term::List { elements, tail } = term else {
        return None;
    };
    if elements.len() != 1 {
        return None;
    }
    let Term::Atom(head_atom) = &elements[0] else {
        return None;
    };
    if head_atom != alias_atom {
        return None;
    }
    let Term::Reference(ref_) = tail.as_ref() else {
        return None;
    };
    Some(ref_)
}

fn atom_from_node_name(local: &LocalCaller) -> Atom {
    // NodeName::parse already validated the contents on construction;
    // every byte is valid UTF-8 fitting in 255 chars (NodeName caps name
    // and host segments well under that), so `Atom::from_utf8` always
    // succeeds on a NodeName.
    Atom::from_utf8(local.node.as_str().as_bytes()).expect("NodeName is always a valid atom")
}

fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}
