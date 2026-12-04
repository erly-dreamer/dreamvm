//! RPC state machine.
//!
//! [`Rpc`] is the central type: a sans-io state machine that encodes OTP
//! `rpc:call` / `rpc:cast` / `erpc:call` / `erpc:cast` requests and matches
//! inbound distribution events back to their pending callers.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::{
    AltactTarget, DistEvent, DistMessage, MonitorTarget, NodeDownReason, SpawnOptList, SpawnOption,
    SpawnResult,
};
use erly_etf::{Term, into_tuple};
use erly_symbols::{Atom, Pid, Ref};

use crate::rpc::{LocalCaller, SpawnNotNegotiated};

/// An opaque handle to a pending `rpc:call`.
///
/// Returned by [`Rpc::call`] and passed to [`Rpc::poll`]. The id is
/// monotonically increasing and is never reused within a given `Rpc`
/// instance, so a stale id from a previous call will always produce
/// [`Status::Unknown`] rather than matching a later call.
///
/// A `PendingId` is only meaningful for the [`Rpc`] instance that issued it:
/// two `Rpc` machines number their calls independently from the same starting
/// value, so passing a handle across machines selects whatever entry the
/// receiving machine holds under the same number, or [`Status::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PendingId(u64);

/// The current status of a pending `rpc:call`.
///
/// Returned by [`Rpc::poll`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Status {
    /// The call was registered and no reply has been observed yet.
    Pending,
    /// A reply was matched; the pending entry is removed on read, so a
    /// subsequent `poll` of the same id returns [`Status::Unknown`].
    ///
    /// For the legacy rex path the term is the reply from the remote
    /// gen_server. For `erpc_call`, the term is the raw reason from the
    /// `MonitorPExit` / `PayloadMonitorPExit` event: a tuple of the form
    /// `{result_ref, Tag, Value}` or `{result_ref, error, Reason, Stack}`,
    /// or a non-tuple atom like `noconnection` when the dist channel breaks;
    /// non-tuple shapes surface via [`ErpcReply::Down(reason)`](ErpcReply::Down)
    /// from [`ErpcReply::parse`].
    /// Use [`ErpcReply::parse`] to destructure the raw term into the typed enum.
    ///
    /// A failed remote call surfaces here as `{badrpc, _}` (OTP's
    /// `rpcify_exception` at `rpc.erl:540-563`). The discrimination
    /// between success and failure belongs in the caller's reply
    /// parser, not in the state machine.
    Ready(Term),
    /// The `PendingId` was either never issued or has already been
    /// polled to completion. The two cases are not distinguished.
    Unknown,
}

/// Typed erpc reply variants decoded from the worker's exit reason.
///
/// The worker's exit reason on the `MonitorPExit` / `PayloadMonitorPExit`
/// event is a tuple produced by `erpc:execute_call/4` at `erpc.erl:1262-1274`:
///
/// ```text
/// {result_ref, return, Value}        -> ErpcReply::Return(Value)
/// {result_ref, throw, Term}          -> ErpcReply::Throw(Term)
/// {result_ref, exit, Reason}         -> ErpcReply::Exit(Reason)
/// {result_ref, error, Reason}        -> ErpcReply::Error(Reason)
/// {result_ref, error, Reason, Stack} -> ErpcReply::Error4 { reason, stack }
/// noconnection (or other non-tuple)  -> ErpcReply::Down(reason)
/// ```
///
/// Use [`ErpcReply::parse`] to decode the raw `Term` stored in
/// [`Status::Ready`] for an erpc-originated pending.
#[derive(Debug, Clone, PartialEq)]
pub enum ErpcReply {
    /// The function returned normally; the return value.
    Return(Term),
    /// The function threw an exception; the thrown value.
    Throw(Term),
    /// The function exited; the exit reason.
    Exit(Term),
    /// The function raised an error (single-element form).
    Error(Term),
    /// The function raised an error with a stack trace attached.
    Error4 {
        /// The error reason.
        reason: Term,
        /// The trimmed stack trace.
        stack: Term,
    },
    /// The monitor fired for a reason other than the typed result tuple --
    /// typically `noconnection` when the dist channel broke between spawn
    /// and the worker's reply.
    Down(Term),
}

impl ErpcReply {
    /// Attempt to decode the raw exit-reason `Term` stored in [`Status::Ready`]
    /// for an erpc-originated pending into the typed [`ErpcReply`] enum.
    ///
    /// The expected shapes are the tuples produced by `erpc:execute_call/4`
    /// at `erpc.erl:1262-1274`. Any term that does not match one of the five
    /// tagged-tuple shapes is classified as [`ErpcReply::Down`].
    ///
    /// Note: the `result_ref` embedded in the tuple is NOT validated here.
    /// Validation happens inside [`Rpc::on_event`] when the pending entry is
    /// resolved; by the time the caller calls `parse`, the ref has already
    /// been verified.
    ///
    /// Consumes the term. The payload -- the user's return value, thrown
    /// value, exit reason, or stack trace -- is moved into the returned
    /// variant rather than copied, and an unrecognised shape is handed back
    /// whole as [`ErpcReply::Down`]. Every erpc call funnels its result
    /// through here, so a borrowing signature would deep-copy the entire
    /// result and stack trace on each one.
    pub fn parse(mut reason: Term) -> ErpcReply {
        // Classify on a shared borrow first: the mismatch arms need the
        // original term back rather than a typed error, so `erly-etf`'s
        // `into_*` family does not fit and the take has to be local. Doing
        // the shape check up front keeps the `&mut` borrow below confined to
        // the arms that actually move a payload out.
        let Some(shape) = ErpcShape::classify(&reason) else {
            return ErpcReply::Down(reason);
        };
        let Term::Tuple(elems) = &mut reason else {
            unreachable!("classify returns Some only for a tuple");
        };
        match shape {
            // Popped in reverse: the stack is the last element.
            ErpcShape::ErrorWithStack => {
                let stack = elems.pop().expect("classified as arity 4");
                let reason = elems.pop().expect("classified as arity 4");
                ErpcReply::Error4 { reason, stack }
            }
            ErpcShape::Return => ErpcReply::Return(elems.pop().expect("classified as arity 3")),
            ErpcShape::Throw => ErpcReply::Throw(elems.pop().expect("classified as arity 3")),
            ErpcShape::Exit => ErpcReply::Exit(elems.pop().expect("classified as arity 3")),
            ErpcShape::Error => ErpcReply::Error(elems.pop().expect("classified as arity 3")),
        }
    }
}

/// The tag / arity combinations `erpc:execute_call/4` produces, as a
/// borrow-free classification of a reply term.
///
/// Exists so [`ErpcReply::parse`] can decide what to extract before it takes
/// the `&mut` borrow it needs to move the payload out.
#[derive(Debug, Clone, Copy)]
enum ErpcShape {
    Return,
    Throw,
    Exit,
    Error,
    ErrorWithStack,
}

impl ErpcShape {
    fn classify(reason: &Term) -> Option<ErpcShape> {
        let Term::Tuple(elems) = reason else {
            return None;
        };
        // Expect at least {result_ref, tag, ...}; `get` covers shorter tuples.
        let Some(Term::Atom(tag)) = elems.get(1) else {
            return None;
        };
        match (tag.as_bytes(), elems.len()) {
            (b"return", 3) => Some(ErpcShape::Return),
            (b"throw", 3) => Some(ErpcShape::Throw),
            (b"exit", 3) => Some(ErpcShape::Exit),
            (b"error", 3) => Some(ErpcShape::Error),
            (b"error", 4) => Some(ErpcShape::ErrorWithStack),
            _ => None,
        }
    }
}

/// The target of a direct `gen_server:call` (used by [`Rpc::gen_server_call`]).
///
/// Determines whether the call is encoded as a `RegSend` (named target)
/// or a `Send` (pid target).
#[derive(Debug, Clone, PartialEq)]
pub enum GenServerTarget {
    /// A process registered under this atom name on the remote node.
    Named(Atom),
    /// A direct process pid on the remote node.
    Pid(Pid),
}

/// The group-leader slot for an `rpc:call` / `rpc:block_call` request.
///
/// Mirrors the two shapes OTP's `rpc.erl` accepts for the fifth element of the
/// `{call, M, F, A, Gleader}` tuple: a plain process pid for the group leader,
/// or the `{send_stdout_to_caller, CallerPid}` tuple used by hidden C-nodes to
/// route stdout through a dedicated group-leader process.
///
/// Reference: `lib/kernel/src/rpc.erl`, `handle_call/3` (rex path,
/// lines 179-189) and `set_group_leader/1` (lines 327-328).
#[derive(Debug, Clone, PartialEq)]
pub enum GleaderSlot {
    /// Plain process pid for the group leader. OTP's rex worker calls
    /// `group_leader(Pid, self())` directly.
    Pid(Pid),
    /// `{send_stdout_to_caller, CallerPid}`: OTP's rex worker spawns a
    /// dedicated `cnode_call_group_leader` process and sets it as the group
    /// leader, routing stdout to `CallerPid` before sending the reply.
    SendStdoutToCaller(Pid),
}

impl GleaderSlot {
    /// Encode the slot as the wire `Term` placed in position 4 of the
    /// `{call, M, F, A, Gleader}` request tuple.
    ///
    /// - `Pid(p)` encodes as a bare `Term::Pid(p)`.
    /// - `SendStdoutToCaller(p)` encodes as the 2-tuple
    ///   `Term::Tuple([Atom("send_stdout_to_caller"), Pid(p)])`.
    pub(crate) fn into_term(self) -> Term {
        match self {
            GleaderSlot::Pid(p) => Term::Pid(p),
            GleaderSlot::SendStdoutToCaller(p) => Term::Tuple(vec![
                Term::Atom(Atom::known("send_stdout_to_caller")),
                Term::Pid(p),
            ]),
        }
    }
}

/// Options for [`Rpc::erpc_call_with_options`].
///
/// All fields default to `false` / `None`. `timeout_hint` is for observability
/// only: the sans-io state machine has no clock and does not enforce timeouts;
/// the adapter remains the timeout authority.
#[derive(Debug, Clone, Default)]
pub struct ErpcOptions {
    /// Establish a link with the spawned worker process.
    pub link: bool,
    /// Override the group leader for the spawned worker.
    pub group_leader: Option<Pid>,
    /// Scheduling priority atom: one of `normal`, `low`, `high`, `max`.
    pub priority: Option<Atom>,
    /// Maximum heap size ceiling for the spawned worker.
    pub max_heap_size: Option<u64>,
    /// Observability-only timeout hint; not transmitted on the wire.
    pub timeout_hint: Option<Duration>,
}

/// Internal pending-call state.
#[derive(Debug)]
enum PendingEntry {
    /// Legacy gen_server / rex path: awaiting alias-mref reply.
    ///
    /// The alias is stored so [`Rpc::cancel`](Self::cancel) can drop the
    /// `alias_index` entry in O(1) instead of scanning. Mirrors the spawn
    /// path, which keeps `request_id` on `AwaitingSpawn` / `AwaitingExecute`
    /// for the same reason.
    Awaiting { alias: Ref },
    /// `rpc:server_call` path: awaiting a `{reply_wrapper, Node, Reply}`
    /// 3-tuple reply delivered as `Send { to: self_pid, .. }`.
    ServerCallAwaiting {
        /// The reply-wrapper term to match against `message[0]`.
        reply_wrapper: Term,
    },
    /// erpc path: spawn request sent; waiting for either a `SpawnReply`
    /// (error case) or a `MonitorPExit` (success and error case under
    /// `{reply, error_only}`).
    AwaitingSpawn {
        /// The spawn correlation reference (the `SpawnReply` / `MonitorPExit`
        /// carrier reference).
        request_id: Ref,
        /// The second reference embedded in the erpc arg-list; the worker's
        /// exit reason carries `{result_ref, Tag, Value}`.
        result_ref: Ref,
    },
    /// erpc path: spawn succeeded (received `SpawnReply::Spawned`); waiting
    /// for the `MonitorPExit` carrying the worker's exit reason.
    AwaitingExecute {
        /// The spawn correlation reference (matches the `MonitorPExit` ref).
        request_id: Ref,
        /// The erpc result correlation reference.
        result_ref: Ref,
        /// The spawned worker pid (informational; not used for matching).
        #[allow(dead_code)]
        worker: Pid,
    },
    /// A reply arrived and is queued for the caller to poll.
    Ready {
        /// The reply term. For the legacy path this is the gen_server reply.
        /// For erpc this is the raw exit reason from the `MonitorPExit`.
        reply: Term,
    },
}

/// Node-global incarnation counter modelling the BEAM runtime's pid/ref
/// allocator. A real Erlang node hands out a fresh pid to every spawned
/// process and a fresh reference to every `make_ref/0`, unique within the
/// node incarnation; two processes never share a pid and `make_ref` never
/// repeats. Each [`Rpc`] is a distinct caller "process" on our node, so it
/// claims a unique slice of this counter at construction: a unique
/// `self_pid` and a per-`Rpc` reference namespace. One process-wide counter
/// is sufficient: references and pids also carry the node atom, so distinct
/// nodes never collide regardless.
///
/// The pid slice takes the full 64-bit counter (`id` + `serial` words), but
/// the reference namespace is a 31-bit slice (see `Rpc::ref_instance_word`):
/// constructions beyond 2^31 on one node incarnation wrap around and reuse
/// earlier reference namespaces. See `Rpc::new` / `Rpc::fresh_ref`.
static NEXT_RPC_INSTANCE: AtomicU64 = AtomicU64::new(0);

/// A sans-io state machine for OTP `rpc` and `erpc` calls.
///
/// Encodes typed requests as [`DistMessage`] values and matches inbound
/// [`DistEvent`] reply messages back to the pending caller via alias-reference
/// or spawn-request-reference correlation.
///
/// The state machine owns no sockets, no timers, and no runtime. The
/// caller drives the underlying [`crate::Connection`] (typically
/// via `crate::blocking` or `crate::tokio`) and feeds the
/// resulting dist events to [`Rpc::on_event`].
#[derive(Debug)]
pub struct Rpc {
    /// Synthesised once at `Rpc::new` time; reused for every call (one
    /// `Rpc` models one caller process, which keeps one pid for its
    /// lifetime). The id/serial are drawn from [`NEXT_RPC_INSTANCE`] so
    /// each `Rpc` has a distinct pid, like distinct spawned processes on
    /// a real node.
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
    /// The atom `erpc` (the erpc module name for SpawnRequest). Reused.
    erpc_atom: Atom,
    /// The atom `execute_call` (erpc function name). Reused.
    execute_call_atom: Atom,
    /// The atom `execute_cast` (erpc cast function name). Reused.
    execute_cast_atom: Atom,
    // `reply` / `error_only` / `no` atoms were used to populate the source-
    // level `{reply, ...}` spawn options. OTP strips these locally in the
    // BIF before they hit the wire (see `erpc_call_impl`'s options comment),
    // so we no longer emit them and the atoms are not needed.
    /// Whether `DFLAG_SPAWN` was negotiated at handshake time.
    /// Required for erpc entry points; checked at call time.
    spawn_negotiated: bool,
    /// Monotonic counter feeding `Reference` id words. Each call consumes
    /// one increment. Combined with `ref_instance_word` (the third id word)
    /// so references stay unique across every `Rpc` on the node, not just
    /// within this one -- mirroring `make_ref/0`'s node-wide uniqueness
    /// within the instance partition described on `ref_instance_word`.
    next_alias_counter: u64,
    /// Third `Reference` id word: this `Rpc`'s incarnation slice from
    /// [`NEXT_RPC_INSTANCE`], with the high bit set so the word is always
    /// non-zero. Distinct per `Rpc`, so two `Rpc`s never emit the same
    /// reference even though each counts its own `next_alias_counter` from 0.
    ///
    /// The slice is the counter's low 31 bits (plus the forced high bit), so
    /// constructions numbered 2^31 apart on the same node incarnation share
    /// a namespace; every concurrently live set of `Rpc`s well below that
    /// bound has disjoint namespaces.
    ref_instance_word: u32,
    /// Monotonic counter for `PendingId` values. Never reused.
    next_pending_id: u64,
    pending: HashMap<PendingId, PendingEntry>,
    /// Reverse index from alias `Ref` to `PendingId`, populated by
    /// `call` / `gen_server_call` and cleared by `on_event` when a reply
    /// arrives.
    alias_index: HashMap<Ref, PendingId>,
    /// Reverse index from erpc spawn `request_id` `Ref` to `PendingId`.
    /// Populated by `erpc_call`; cleared when a `SpawnReply` or
    /// `MonitorPExit` is matched.
    spawn_index: HashMap<Ref, PendingId>,
    /// Outbound auto-replies the state machine wants the adapter to put
    /// on the wire on its behalf. Populated by `on_event` when a peer
    /// signal targets a synthesised local identity that has no real
    /// process to handle it; drained by callers via [`Rpc::take_outbound`].
    ///
    /// The canonical case is a `MONITOR_P` from the peer targeting
    /// `self_pid` (no real mailbox, no real monitor table). OTP's runtime
    /// would immediately fire `MONITOR_P_EXIT` with reason `noproc` for
    /// any monitor targeting a non-existent local pid (see
    /// `erts/emulator/beam/dist.c:2340-2411`, `am_noproc` path); we
    /// mirror that behaviour so the peer's `io:format` / `io.erl:1667`
    /// `erlang:monitor(process, GleaderPid)` path receives a `'DOWN'`
    /// promptly and does not hang the io_reply round trip.
    outbound: VecDeque<DistMessage>,
    /// The atom `noproc`, reused for synthesised `MONITOR_P_EXIT`
    /// reasons.
    noproc_atom: Atom,
    /// Whether `self_pid` was synthesised by [`Rpc::new`] (`true`) or bound
    /// to a host-owned pid via [`Rpc::with_self_pid`] (`false`). Only a
    /// synthesised pid has no real mailbox, so only it gets the automatic
    /// `noproc` monitor-exit auto-reply; a bound pid's monitor handling
    /// belongs to the hosting registry.
    synthesised_self_pid: bool,
    /// Optional group-leader override used for the `Gleader` slot of
    /// `call` / `block_call` envelopes when the caller does not supply
    /// one via `_with_gleader`. When `None`, the slot falls back to
    /// `self_pid` (the historical default).
    ///
    /// Callers typically set this to the peer-side `user` group pid
    /// (obtained via `erlang:whereis(user)` once at session start) so
    /// that peer-side BIFs which capture or inherit `group_leader()`
    /// route their IO to a real, responsive process. Without this, a
    /// peer-side gen_server spawned by the rex worker (e.g.
    /// `eprof:start/0` -> the eprof gen_server) inherits the rex
    /// worker's GL = `self_pid` and any subsequent `io:format/2` on
    /// the gen_server blocks forever waiting for an `io_reply` from
    /// our dead synthesised pid.
    ///
    /// Mutated via [`Rpc::set_default_gleader`].
    gleader_override: Option<Pid>,

    /// `Some(reason)` once the underlying transport has emitted a
    /// `DistEvent::Closed`. Set inside [`Rpc::on_event`] and never cleared
    /// (the `Rpc` is single-use: the caller drops it and reconnects).
    ///
    /// Driver loops check [`Rpc::close_reason`] before sending a fresh
    /// request so subsequent calls on a once-closed connection surface
    /// the same `NodeDown` shape as the call that first observed the close.
    /// Without this, the first post-close call would surface as an
    /// adapter-error `Closed` while the call that observed the close
    /// surfaced as `NodeDown`, breaking any caller matching on
    /// `NodeDown` to drive reconnection logic.
    close_reason: Option<NodeDownReason>,
}

impl Rpc {
    /// Build a new RPC state machine from a local caller identity.
    ///
    /// `spawn_negotiated` must be `true` when the underlying `Connection`
    /// has negotiated `DFLAG_SPAWN` (required for the erpc entry points).
    /// Pass `false` for connections that do not negotiate spawn; erpc methods
    /// will return `Err(SpawnNotNegotiated)`.
    ///
    /// Infallible: `LocalCaller::creation` is [`NonZeroU32`] so the
    /// non-zero invariant is enforced at the type level.
    ///
    /// [`NonZeroU32`]: std::num::NonZeroU32
    pub fn new(local: LocalCaller, spawn_negotiated: bool) -> Rpc {
        // Claim a unique incarnation slice, modelling a freshly spawned
        // process getting a fresh pid + a private make_ref namespace on a
        // real node. `id`/`serial` split the 64-bit instance so the pid is
        // unique across every `Rpc`; the low 31 bits (high bit forced on)
        // become the reference's third id word so references never collide
        // across `Rpc`s within that partition.
        let instance = NEXT_RPC_INSTANCE.fetch_add(1, Ordering::Relaxed);
        let self_pid = Pid::new(
            atom_from_node_name(&local),
            instance as u32,
            (instance >> 32) as u32,
            local.creation.get(),
        );
        Self::from_parts(
            local,
            spawn_negotiated,
            self_pid,
            (instance as u32) | 0x8000_0000,
            true,
        )
    }

    /// Build an RPC state machine bound to a caller-supplied `self_pid`.
    ///
    /// Unlike [`Rpc::new`], which synthesises a fabricated `self_pid` from a
    /// process-global counter, this binds the state machine to a pid the
    /// caller already owns. Use this when the state machine is hosted inside
    /// a process registry that allocates a real local pid: the wire `from`
    /// and `group_leader` fields then carry a registered identity, and
    /// peer-side `process_info` / IO routing behave as if a real local
    /// process had issued the call. The reference namespace is still drawn
    /// from the global counter: references stay unique across `Rpc`s until
    /// 2^31 constructions on one node incarnation, beyond which the 31-bit
    /// instance partition wraps and namespaces repeat (see [`Rpc::new`]).
    ///
    /// Because the bound pid belongs to the hosting registry, this state
    /// machine does **not** auto-reply `noproc` when a peer monitors it: the
    /// host's own monitor routing owns that duty, and answering on the real
    /// pid's behalf here would race it. Monitor authority stays with the
    /// host.
    pub fn with_self_pid(local: LocalCaller, spawn_negotiated: bool, self_pid: Pid) -> Rpc {
        let instance = NEXT_RPC_INSTANCE.fetch_add(1, Ordering::Relaxed);
        Self::from_parts(
            local,
            spawn_negotiated,
            self_pid,
            (instance as u32) | 0x8000_0000,
            false,
        )
    }

    fn from_parts(
        local: LocalCaller,
        spawn_negotiated: bool,
        self_pid: Pid,
        ref_instance_word: u32,
        synthesised_self_pid: bool,
    ) -> Rpc {
        Rpc {
            self_pid,
            self_node_atom: atom_from_node_name(&local),
            self_creation: local.creation.get(),
            rex_atom: Atom::known("rex"),
            gen_call_atom: Atom::known("$gen_call"),
            gen_cast_atom: Atom::known("$gen_cast"),
            call_atom: Atom::known("call"),
            cast_atom: Atom::known("cast"),
            block_call_atom: Atom::known("block_call"),
            alias_atom: Atom::known("alias"),
            erpc_atom: Atom::known("erpc"),
            execute_call_atom: Atom::known("execute_call"),
            execute_cast_atom: Atom::known("execute_cast"),
            spawn_negotiated,
            next_alias_counter: 1,
            ref_instance_word,
            next_pending_id: 1,
            pending: HashMap::new(),
            alias_index: HashMap::new(),
            spawn_index: HashMap::new(),
            outbound: VecDeque::new(),
            noproc_atom: Atom::known("noproc"),
            synthesised_self_pid,
            gleader_override: None,
            close_reason: None,
        }
    }

    /// Set the default group-leader pid used for the `Gleader` slot of
    /// subsequent `call` / `block_call` envelopes. Pass `Some(pid)` to
    /// route peer-side IO at a real responsive process (typically the
    /// peer's `user` group pid, obtained via `erlang:whereis(user)`),
    /// or `None` to fall back to the `self_pid` default.
    ///
    /// Has no effect on `_with_gleader` variants: those still take
    /// their pid argument as the explicit override and ignore this
    /// default.
    ///
    /// ## When to call this
    ///
    /// The rex worker on the peer sets *its* group leader to the
    /// `Gleader` slot of the incoming `{call, M, F, A, Gleader}`
    /// tuple (`rpc.erl:176`). When `Gleader` is the synthesised
    /// `self_pid`, peer-side BIFs that capture or inherit
    /// `group_leader()` (a gen_server spawned by the rex worker,
    /// `fprof`'s `#analyse{group_leader = ...}` record, any
    /// `io:format/2` in the worker's spawn tree) write to that
    /// dead pid and either hang waiting for an `io_reply` that
    /// never arrives or, for monitor-then-write paths, return
    /// `{error, terminated}` and fall back to the next available
    /// group leader.
    ///
    /// The `MONITOR_P_EXIT { reason: noproc }` auto-reply queued by
    /// [`Rpc::on_event`] keeps the first failure mode from hanging,
    /// but it cannot rescue the second: an `io:format/2` with no
    /// explicit `Fd` argument never enters the monitor-with-fallback
    /// path. Pointing the default at the peer-side `user` process
    /// routes peer-side IO to a real io server, matching `erpc`'s
    /// behaviour for locally-initiated calls.
    ///
    /// Reference: `rpc.erl:173-200` (rex worker's `set_group_leader`),
    /// `eprof.erl:789-792` (the dual-write that exposes the inherited
    /// group leader).
    pub fn set_default_gleader(&mut self, gleader: Option<Pid>) {
        self.gleader_override = gleader;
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
    /// The fifth element (`Gleader` in OTP) is set to (in order of
    /// precedence) the pid most recently passed to
    /// [`Rpc::set_default_gleader`], or `self_pid` if no default has
    /// been set. Pointing the default at the peer-side `user` pid at
    /// connect time routes peer-side IO from BIFs that inherit
    /// `group_leader()` to a real io server; see
    /// [`Rpc::set_default_gleader`] for the full rationale. Use
    /// [`Rpc::call_with_gleader`] for a per-call override.
    pub fn call(&mut self, module: Atom, function: Atom, args: Term) -> (PendingId, DistMessage) {
        self.call_impl(module, function, args, None)
    }

    /// Encode an `rpc:call` with a caller-supplied group-leader pid.
    ///
    /// Identical to [`Rpc::call`] except the fifth element of the request
    /// tuple (`Gleader` in OTP) is `gleader` rather than `self_pid`. The
    /// remote rex worker sets its group leader to this pid, so IO produced
    /// during the call (e.g. `io:format`) is routed to a process the caller
    /// controls.
    ///
    /// Wire shape (`rpc.erl:173`):
    /// ```text
    /// RegSend { from: self_pid, to_name: atom("rex"),
    ///           message: {'$gen_call', {self_pid, [alias | Mref]},
    ///                                  {call, M, F, A, gleader}} }
    /// ```
    ///
    /// Returns `(PendingId, DistMessage)` like [`Rpc::call`].
    pub fn call_with_gleader(
        &mut self,
        gleader: GleaderSlot,
        module: Atom,
        function: Atom,
        args: Term,
    ) -> (PendingId, DistMessage) {
        self.call_impl(module, function, args, Some(gleader))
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
    /// This crate has no real local process to serve as a group leader.
    /// The slot defaults to whatever was supplied to
    /// [`Rpc::set_default_gleader`] (typically the peer-side `user` pid,
    /// set at connect time so peer-side IO routes to a real, responsive
    /// io server) or, when unset, falls back to `self_pid` (the
    /// synthesised originator). See [`Rpc::set_default_gleader`] for the
    /// full rationale and the failure modes the default protects against.
    /// Callers that need IO routed back to a local process can use
    /// [`Rpc::block_call_with_gleader`] with a real local pid, mirroring
    /// the [`Rpc::call_with_gleader`] / [`Rpc::call`] split.
    ///
    /// Returns `(PendingId, DistMessage)` like [`Rpc::call`]; poll with
    /// [`Rpc::poll`] the same way.
    pub fn block_call(
        &mut self,
        module: Atom,
        function: Atom,
        args: Term,
    ) -> (PendingId, DistMessage) {
        self.block_call_impl(module, function, args, None)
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
        gleader: GleaderSlot,
        module: Atom,
        function: Atom,
        args: Term,
    ) -> (PendingId, DistMessage) {
        self.block_call_impl(module, function, args, Some(gleader))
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
    ///           message: {'$gen_cast', {cast, M, F, A, Gleader}} }
    /// ```
    /// `Gleader` is the value set via [`Rpc::set_default_gleader`], or
    /// `self_pid` when no override is configured.
    pub fn cast(&self, module: Atom, function: Atom, args: Term) -> DistMessage {
        let gl_pid = self
            .gleader_override
            .clone()
            .unwrap_or_else(|| self.self_pid.clone());
        let request = Term::Tuple(vec![
            Term::Atom(self.cast_atom.clone()),
            Term::Atom(module),
            Term::Atom(function),
            args,
            Term::Pid(gl_pid),
        ]);
        let envelope = Term::Tuple(vec![Term::Atom(self.gen_cast_atom.clone()), request]);

        DistMessage::RegSend {
            from: self.self_pid.clone(),
            to_name: self.rex_atom.clone(),
            message: envelope,
            trace_token: None,
        }
    }

    /// Encode an `rpc:server_call` request.
    ///
    /// Sends a raw 2-tuple `{self_pid, msg}` to the named process on the
    /// remote node (not a `'$gen_call'` envelope). The remote process is
    /// expected to reply with `{reply_wrapper, Node, Reply}`.
    ///
    /// Wire shape (`rpc.erl:627-641`):
    /// ```text
    /// RegSend { from: self_pid, to_name: server_name,
    ///           message: {self_pid, msg} }
    /// ```
    ///
    /// Reply match arm: `Send { to: self_pid, message: {reply_wrapper, Node, Reply} }`
    /// where `reply_wrapper == message[0]`.
    ///
    /// The wrapper is the correlation key: the reply branch scans the
    /// pending map for the first `server_call` whose stored wrapper equals
    /// the reply's. `reply_wrapper` must therefore be unique among this
    /// machine's in-flight server calls -- OTP's `rpc:server_call/4` makes
    /// the same demand on `Clientname` (kernel docs: a unique client
    /// identity, e.g. `{self(), make_ref()}`). Two in-flight calls with an
    /// equal wrapper are indistinguishable and resolve onto whichever
    /// pending entry the scan finds first. A `debug_assert!` guards the
    /// precondition in test builds.
    ///
    /// Returns `(PendingId, DistMessage)` and is polled the same way as `call`.
    pub fn server_call(
        &mut self,
        server_name: Atom,
        reply_wrapper: Term,
        msg: Term,
    ) -> (PendingId, DistMessage) {
        debug_assert!(
            !self.pending.values().any(|entry| matches!(
                entry,
                PendingEntry::ServerCallAwaiting { reply_wrapper: existing }
                    if *existing == reply_wrapper
            )),
            "server_call reply_wrapper must be unique among in-flight server calls"
        );
        let pending_id = PendingId(self.next_pending_id);
        self.next_pending_id += 1;

        self.pending.insert(
            pending_id,
            PendingEntry::ServerCallAwaiting {
                reply_wrapper: reply_wrapper.clone(),
            },
        );

        let message = Term::Tuple(vec![Term::Pid(self.self_pid.clone()), msg]);
        let dist_message = DistMessage::RegSend {
            from: self.self_pid.clone(),
            to_name: server_name,
            message,
            trace_token: None,
        };

        (pending_id, dist_message)
    }

    /// Encode a direct `gen_server:call` to a named or pid-targeted process.
    ///
    /// Bypasses the rex `{call, M, F, A, Gleader}` envelope entirely.
    /// The caller passes the raw `request` term the remote gen_server will
    /// receive in its `handle_call/3` callback. Useful for tools that need to
    /// talk directly to ets servers, dbg, or any custom gen_server.
    ///
    /// Wire shape (per `gen.erl:254-262`):
    ///
    /// For `GenServerTarget::Named(name)`:
    /// ```text
    /// RegSend { from: self_pid, to_name: name,
    ///           message: {'$gen_call', {self_pid, [alias | Mref]}, request} }
    /// ```
    ///
    /// For `GenServerTarget::Pid(pid)`:
    /// ```text
    /// Send { to: pid, message: {'$gen_call', {self_pid, [alias | Mref]}, request} }
    /// ```
    ///
    /// The reply uses the same alias-mref path as `call`.
    pub fn gen_server_call(
        &mut self,
        target: GenServerTarget,
        request: Term,
    ) -> (PendingId, DistMessage) {
        let alias = self.fresh_ref();
        let pending_id = PendingId(self.next_pending_id);
        self.next_pending_id += 1;

        self.pending.insert(
            pending_id,
            PendingEntry::Awaiting {
                alias: alias.clone(),
            },
        );
        self.alias_index.insert(alias.clone(), pending_id);

        let alias_tag = Term::List {
            elements: vec![Term::Atom(self.alias_atom.clone())],
            tail: Box::new(Term::Reference(alias)),
        };
        let from_with_alias = Term::Tuple(vec![Term::Pid(self.self_pid.clone()), alias_tag]);
        let envelope = Term::Tuple(vec![
            Term::Atom(self.gen_call_atom.clone()),
            from_with_alias,
            request,
        ]);

        let dist_message = match target {
            GenServerTarget::Named(name) => DistMessage::RegSend {
                from: self.self_pid.clone(),
                to_name: name,
                message: envelope,
                trace_token: None,
            },
            GenServerTarget::Pid(pid) => DistMessage::Send {
                to: pid,
                message: envelope,
                trace_token: None,
            },
        };

        (pending_id, dist_message)
    }

    /// Encode an `erpc:call` request using the modern erpc / `SpawnRequest` path.
    ///
    /// Requires `DFLAG_SPAWN` to have been negotiated; returns
    /// `Err(SpawnNotNegotiated)` otherwise.
    ///
    /// Wire shape (`erpc.erl:305`):
    /// ```text
    /// SpawnRequest {
    ///     request_id: fresh_ref,
    ///     from: self_pid,
    ///     group_leader: self_pid,
    ///     module: atom("erpc"),
    ///     function: atom("execute_call"),
    ///     arity: 4,
    ///     arg_list: [result_ref, module, function, args],
    ///     options: [monitor],
    /// }
    /// ```
    ///
    /// Two distinct fresh refs are synthesised: `request_id` (the spawn
    /// correlation ref, tracked in `spawn_index` and used to route inbound
    /// `SpawnReply` / `MonitorPExit`) and `result_ref` (the erpc worker
    /// result ref embedded in the arg-list, stored on the pending entry
    /// and validated against the embedded ref in the monitor-exit reason).
    pub fn erpc_call(
        &mut self,
        module: Atom,
        function: Atom,
        args: Vec<Term>,
    ) -> Result<(PendingId, DistMessage), SpawnNotNegotiated> {
        self.erpc_call_impl(module, function, args, &ErpcOptions::default())
    }

    /// Encode an `erpc:call` with caller-supplied options.
    ///
    /// Same as [`Rpc::erpc_call`] but `options` controls the group leader,
    /// link / monitor flags, priority, and max-heap-size on the
    /// `SpawnRequest`. `timeout_hint` is observability-only; the adapter
    /// enforces deadlines.
    pub fn erpc_call_with_options(
        &mut self,
        module: Atom,
        function: Atom,
        args: Vec<Term>,
        options: &ErpcOptions,
    ) -> Result<(PendingId, DistMessage), SpawnNotNegotiated> {
        self.erpc_call_impl(module, function, args, options)
    }

    /// Encode an `erpc:cast` fire-and-forget request.
    ///
    /// No pending state is recorded; the spawned process's exit is ignored.
    /// Requires `DFLAG_SPAWN`; returns `Err(SpawnNotNegotiated)` otherwise.
    ///
    /// Wire shape:
    /// ```text
    /// SpawnRequest {
    ///     request_id: fresh_ref,
    ///     from: self_pid,
    ///     group_leader: self_pid,
    ///     module: atom("erpc"),
    ///     function: atom("execute_cast"),
    ///     arity: 3,
    ///     arg_list: [module, function, args],
    ///     options: [],
    /// }
    /// ```
    pub fn erpc_cast(
        &mut self,
        module: Atom,
        function: Atom,
        args: Vec<Term>,
    ) -> Result<DistMessage, SpawnNotNegotiated> {
        if !self.spawn_negotiated {
            return Err(SpawnNotNegotiated);
        }

        let request_id = self.fresh_ref();
        let arg_list = Term::List {
            elements: vec![
                Term::Atom(module),
                Term::Atom(function),
                Term::List {
                    elements: args,
                    tail: Box::new(Term::Nil),
                },
            ],
            tail: Box::new(Term::Nil),
        };

        // OTP's `erpc:cast/4` source passes `[{reply, no}]` to
        // `spawn_request/4`, but the BIF strips it locally (`dist.c:5959`)
        // before sending; the wire shape OTP emits is an empty options list.
        // We mirror exactly. The peer always sends a SpawnReply anyway;
        // since cast registers no pending entry, `on_event`'s
        // `spawn_index.get(request_id)?` returns None and the SpawnReply is
        // silently dropped. See `erpc.erl:1247-1248` (source-level options)
        // and the comment in `erpc_call_impl` for the BIF stripping
        // rationale.
        let options = SpawnOptList::proper(Vec::new());

        Ok(DistMessage::SpawnRequest {
            request_id,
            from: self.self_pid.clone(),
            group_leader: self.self_pid.clone(),
            module: self.erpc_atom.clone(),
            function: self.execute_cast_atom.clone(),
            arity: 3,
            arg_list,
            options,
            trace_token: None,
        })
    }

    /// Cancel a pending call.
    ///
    /// Removes the pending entry and all corresponding index entries
    /// (`alias_index`, `spawn_index`). Returns the entry's prior status:
    /// - `Status::Pending` if the call was still in flight.
    /// - `Status::Ready(term)` if a reply had already been queued but not yet
    ///   polled.
    /// - `Status::Unknown` if the id was never issued or has already been
    ///   cancelled (both cases are indistinguishable after the first cancel).
    ///
    /// Cancellation is clean: the entry is removed entirely, so any late
    /// inbound reply that arrives after cancel finds no index entry and is
    /// silently dropped.
    pub fn cancel(&mut self, id: PendingId) -> Status {
        match self.pending.remove(&id) {
            None => Status::Unknown,
            Some(PendingEntry::Awaiting { alias }) => {
                // alias_index maps alias_ref -> pending_id; the stored alias
                // gives an O(1) removal, mirroring the spawn path's
                // `spawn_index.remove(&request_id)`.
                self.alias_index.remove(&alias);
                Status::Pending
            }
            Some(PendingEntry::ServerCallAwaiting { .. }) => {
                // server_call replies are matched via the reply_wrapper term,
                // not an alias ref, so no alias_index entry exists to remove.
                Status::Pending
            }
            Some(PendingEntry::AwaitingSpawn { request_id, .. }) => {
                self.spawn_index.remove(&request_id);
                Status::Pending
            }
            Some(PendingEntry::AwaitingExecute { request_id, .. }) => {
                self.spawn_index.remove(&request_id);
                Status::Pending
            }
            Some(PendingEntry::Ready { reply }) => {
                // Already resolved; no index entries remain (they are cleared
                // when the reply first matches). Just return the queued reply.
                Status::Ready(reply)
            }
        }
    }

    /// Correlate an alias-targeted reply (from either `DOP_ALIAS_SEND` op 33
    /// or `DOP_ALTACT_SIG_SEND` op 37) against a pending alias-mref call.
    ///
    /// The reply payload is the canonical `{[alias|Mref], Reply}` 2-tuple; we
    /// match the alias tag, confirm the inner reference equals the signal's
    /// alias, and resolve the pending entry. Returns `None` (ignore) on any
    /// shape mismatch or if the alias is not pending.
    ///
    /// `message` is taken by value: the reply slot is the caller's RPC result
    /// and is moved out rather than deep-copied. A shape mismatch drops the
    /// term, which is what "ignore" means here -- there is no diagnostic to
    /// build, because an unrecognised inbound signal is not an error.
    fn correlate_alias_reply(&mut self, alias: &Ref, message: Term) -> Option<PendingId> {
        let mut elements = into_tuple(message, 2).ok()?;
        let inner_ref = match_alias_tag(&elements[0], &self.alias_atom)?;
        if inner_ref != alias {
            return None;
        }
        let pending_id = self.alias_index.remove(alias)?;
        let reply = elements
            .pop()
            .expect("into_tuple(_, 2) yields two elements");
        self.resolve_if_not_cancelled(pending_id, reply)
    }

    /// Correlate a pid-addressed reply (`to == self_pid`) against pending
    /// calls. Shared by every non-exit delivery variant that targets the
    /// caller pid: `Send` (op 2 / 12), `SendSender` (op 22 / 23), and the
    /// pid-targeted non-exit `AltactSigSend` (op 37).
    ///
    /// Two accepted shapes with different arities share this arm, so the
    /// term cannot go to `into_tuple` (which consumes on an arity mismatch
    /// and would destroy the 3-tuple candidate while testing for the
    /// 2-tuple one). Inspect through `&mut` and pop the reply slot -- the
    /// last element in both shapes -- out of the tuple in place. Nothing is
    /// deep-copied either way.
    fn correlate_pid_reply(&mut self, mut message: Term) -> Option<PendingId> {
        if let Term::Tuple(elements) = &mut message {
            // First, try alias-mref shape: {[alias|Mref], Reply}
            if elements.len() == 2
                && let Some(alias_ref) = match_alias_tag(&elements[0], &self.alias_atom)
            {
                let pending_id = self.alias_index.remove(alias_ref)?;
                let reply = elements.pop().expect("2-tuple has a second element");
                return self.resolve_if_not_cancelled(pending_id, reply);
            }
            // server_call shape: {reply_wrapper, Node, Reply} (3-tuple)
            if elements.len() == 3
                && let Some(pending_id) = self.find_server_call_pending(&elements[0])
            {
                let reply = elements.pop().expect("3-tuple has a third element");
                return self.resolve_if_not_cancelled(pending_id, reply);
            }
        }
        None
    }

    /// Inspect an inbound distribution event.
    ///
    /// Matches reply shapes for all pending families:
    ///
    /// 1. `AliasSend { alias, message: {[alias|Mref], Reply} }`: canonical OTP path.
    /// 2. `Send` / `SendSender` / pid-targeted non-exit `AltactSigSend`,
    ///    each addressed to `self_pid`: legacy alias-mref and server_call
    ///    replies across every negotiated delivery variant.
    /// 3. `SpawnReply { to: self_pid, request_id, result: Error(reason) }`: erpc spawn-error.
    /// 4. `MonitorPExit { to: self_pid, ref_: request_id, reason }`: erpc worker exit.
    /// 5. `PayloadMonitorPExit { to: self_pid, ref_: request_id, reason }`: erpc worker exit (payload variant).
    /// 6. `DistEvent::Closed`: drains all pending state internally.
    ///
    /// Also handles one inbound shape that has no pending entry: a peer
    /// `MONITOR_P` targeting a *synthesised* [`Rpc::self_pid`]. The
    /// synthesised `self_pid`
    /// has no real mailbox or monitor table on our side, so the state
    /// machine mirrors OTP's runtime behaviour for a monitor against a
    /// non-existent local pid: it enqueues an immediate `MONITOR_P_EXIT`
    /// carrying reason `noproc` onto the outbound queue (drainable via
    /// [`Rpc::take_outbound`]). Without this auto-reply a peer that
    /// monitors the synthesised group leader before sending `io_request`
    /// (as `io.erl:1667` does) hangs waiting for the `'DOWN'` that never
    /// arrives. See OTP `dist.c:2340-2411`'s `am_noproc` path.
    ///
    /// On a reply match the pending entry transitions to `Ready(reply)`
    /// and the [`PendingId`] is returned. All other shapes are ignored;
    /// returns `None`.
    ///
    /// The event is taken **by value**. Every reply shape above carries the
    /// caller's RPC result -- an arbitrary term of arbitrary size -- and
    /// ownership lets the state machine move it into the pending entry
    /// instead of deep-copying it out of a borrow on every reply. Adapters
    /// hand out `Vec<DistEvent>` from `poll`, so drive loops already own
    /// what they feed here; iterate `for ev in events`, not `&events`.
    /// A caller that also needs to inspect the event (for
    /// [`DistEvent::Closed`], typically) reads what it needs before the
    /// call, or uses [`Rpc::close_reason`] after it.
    pub fn on_event(&mut self, event: DistEvent) -> Option<PendingId> {
        let msg = match event {
            DistEvent::Closed { reason } => {
                // Remember the close so subsequent driver-loop calls
                // short-circuit to `NodeDown` instead of routing through an
                // adapter-error path. Keep the first reason if we somehow see
                // multiple closes -- the first one is the genuine cause.
                if self.close_reason.is_none() {
                    self.close_reason = Some(reason);
                }
                let _ = self.on_disconnect();
                return None;
            }
            DistEvent::Message(msg) => msg,
            _ => return None,
        };

        match *msg {
            // --- canonical OTP alias-send reply (DOP_ALIAS_SEND, op 33) ---
            DistMessage::AliasSend { alias, message, .. } => {
                self.correlate_alias_reply(&alias, message)
            }

            // --- modern alias-send reply (DOP_ALTACT_SIG_SEND, op 37) ---
            //
            // When DFLAG_ALTACT_SIG is negotiated (the modern default), an
            // OTP-28+ peer delivers an alias-targeted message signal as op 37
            // instead of op 33. A `gen_server:call` / `rpc:call` reply is sent
            // to the caller's alias, so it arrives here. The correlation is
            // identical to the op-33 path: To carries the alias reference and
            // the payload is the `{[alias|Mref], Reply}` tuple. Exit signals
            // (`is_exit`) are not replies and fall through to `None`.
            DistMessage::AltactSigSend {
                to: AltactTarget::Alias(alias),
                is_exit: false,
                payload,
                ..
            } => self.correlate_alias_reply(&alias, payload),

            // --- legacy Send reply (alias-mref) and server_call reply ---
            //
            // `SendSender` (op 22, DFLAG_SEND_SENDER) and the pid-targeted
            // non-exit `AltactSigSend` (op 37, DFLAG_ALTACT_SIG) carry the
            // same payload to the same destination as plain `Send`: when
            // either flag is negotiated, a modern peer delivers an ordinary
            // pid-addressed reply through them instead of op 2. OTP's
            // `rpc:server_call` reply is exactly such a pid send
            // (`rpc.erl:603-641`, `dist.c` DOP_SEND_SENDER emit), so the
            // reply matcher must cover every non-exit delivery variant.
            DistMessage::Send { to, message, .. } | DistMessage::SendSender { to, message, .. }
                if to == self.self_pid =>
            {
                self.correlate_pid_reply(message)
            }

            DistMessage::AltactSigSend {
                to: AltactTarget::Pid(target),
                is_exit: false,
                payload,
                ..
            } if target == self.self_pid => self.correlate_pid_reply(payload),

            // --- erpc SpawnReply (always emitted by the peer; Spawned advances
            //     AwaitingSpawn -> AwaitingExecute, Error resolves to Ready).
            //     The reply is routed to the request's `from` pid, so a reply
            //     addressed elsewhere is not ours even when its reference
            //     matches an entry in our spawn_index.
            DistMessage::SpawnReply {
                request_id,
                result,
                to,
                ..
            } if to == self.self_pid => {
                let pending_id = *self.spawn_index.get(&request_id)?;
                match result {
                    SpawnResult::Error(reason) => {
                        self.spawn_index.remove(&request_id);
                        let reply = Term::Atom(reason);
                        match self.pending.remove(&pending_id) {
                            None => {
                                // Pending vanished (cancelled and index already
                                // cleaned); drop silently.
                                None
                            }
                            Some(_) => {
                                self.pending
                                    .insert(pending_id, PendingEntry::Ready { reply });
                                Some(pending_id)
                            }
                        }
                    }
                    SpawnResult::Spawned(worker_pid) => {
                        // Advance AwaitingSpawn -> AwaitingExecute.
                        // If the entry is gone (cancelled), spawn_index was
                        // already cleaned by cancel(); the MonitorPExit lookup
                        // will also return None via spawn_index.get() -> None.
                        //
                        // The match is exhaustive: we must NOT unconditionally
                        // `remove()` and rely on a let-else pattern, because a
                        // duplicate `Spawned` (after the entry has already been
                        // advanced to `AwaitingExecute`) would otherwise destroy
                        // the entry and orphan the pending (spawn_index still
                        // points at a `pending` slot that no longer exists).
                        match self.pending.remove(&pending_id) {
                            Some(PendingEntry::AwaitingSpawn {
                                request_id: req,
                                result_ref,
                            }) => {
                                self.pending.insert(
                                    pending_id,
                                    PendingEntry::AwaitingExecute {
                                        request_id: req,
                                        result_ref,
                                        worker: worker_pid,
                                    },
                                );
                            }
                            Some(other) => {
                                // Duplicate / late Spawned for an entry we have
                                // already advanced. Trust-model says peers are
                                // cookie-authenticated; treat this as a peer
                                // protocol error and put the entry back
                                // unchanged rather than dropping the pending.
                                self.pending.insert(pending_id, other);
                            }
                            None => {
                                // Entry truly gone (cancelled); spawn_index was
                                // already cleaned by cancel().
                            }
                        }
                        None // not yet ready
                    }
                }
            }

            // --- peer monitor targeting our synthesised self_pid ---
            // OTP's runtime fires MONITOR_P_EXIT with `noproc` immediately
            // for any monitor against a non-existent local pid
            // (`dist.c:2340-2411`). Our synthesised self_pid has no real
            // mailbox; mirror that behaviour so an io:format path
            // (`io.erl:1667 erlang:monitor(process, GleaderPid)`) gets its
            // 'DOWN' promptly and the io_reply round trip can complete.
            // A pid bound via `with_self_pid` belongs to the hosting
            // registry, whose own monitor routing owns the reply; answering
            // on its behalf here would race the host, so this arm stays
            // scoped to synthesised identities.
            DistMessage::MonitorP {
                from,
                to: MonitorTarget::Pid(target),
                ref_,
            } if self.synthesised_self_pid && target == self.self_pid => {
                self.outbound.push_back(DistMessage::MonitorPExit {
                    from: MonitorTarget::Pid(self.self_pid.clone()),
                    to: from,
                    ref_,
                    reason: Term::Atom(self.noproc_atom.clone()),
                });
                None
            }

            // --- erpc MonitorPExit (worker exited) ---
            // The monitor-exit is delivered to the process that set the
            // monitor (`to`) on behalf of the monitored pid (`from`). A
            // signal addressed elsewhere is not ours even when its
            // reference matches a spawn_index entry; the event consumer
            // checks both participants at correlation.
            DistMessage::MonitorPExit {
                from,
                to,
                ref_,
                reason,
            } if to == self.self_pid => self.handle_monitor_exit(&ref_, &from, reason),

            // --- erpc PayloadMonitorPExit (worker exited, payload variant) ---
            DistMessage::PayloadMonitorPExit {
                from,
                to,
                ref_,
                reason,
            } if to == self.self_pid => self.handle_monitor_exit(&ref_, &from, reason),

            _ => None,
        }
    }

    /// Query the status of a pending call.
    ///
    /// Returns:
    /// - [`Status::Pending`] if the alias is unmatched.
    /// - [`Status::Ready`]`(Term)` if a matching reply was observed; the
    ///   pending entry is removed on read so a second `poll` of the same
    ///   id returns [`Status::Unknown`].
    /// - [`Status::Unknown`] if the id was never issued, has already been
    ///   polled to completion, or was cancelled (cancel removes the entry).
    pub fn poll(&mut self, id: PendingId) -> Status {
        match self.pending.remove(&id) {
            None => Status::Unknown,
            Some(entry @ PendingEntry::Awaiting { .. })
            | Some(entry @ PendingEntry::ServerCallAwaiting { .. })
            | Some(entry @ PendingEntry::AwaitingSpawn { .. })
            | Some(entry @ PendingEntry::AwaitingExecute { .. }) => {
                // Put it back; the entry is still pending.
                self.pending.insert(id, entry);
                Status::Pending
            }
            Some(PendingEntry::Ready { reply }) => Status::Ready(reply),
        }
    }

    /// Return the close reason if the channel has been observed closed.
    ///
    /// Driver loops check this before sending a fresh request: once a
    /// `DistEvent::Closed { reason }` has been observed (either by an
    /// explicit `on_event` call or because the adapter emitted one during
    /// a previous round-trip), subsequent calls short-circuit to a
    /// `NodeDown`-shaped error carrying this reason rather than routing
    /// through an adapter-error path. That keeps the post-close error
    /// shape consistent across the call that first observed the close
    /// and every call after it, so callers matching on `NodeDown` to
    /// trigger reconnection logic see every post-close call.
    pub fn close_reason(&self) -> Option<&NodeDownReason> {
        self.close_reason.as_ref()
    }

    /// Resolve still-awaiting pending entries on connection close.
    ///
    /// When the adapter detects that the underlying connection has closed
    /// (nodedown), it calls this method to flush outstanding pendings.
    /// Returns the drained [`PendingId`]s in ascending order so the caller
    /// can iterate them and clean up application-side state.
    ///
    /// Entries still awaiting a reply are drained: a call with no reply
    /// becomes `NodeDown`. **`Ready` entries are preserved**, however: a
    /// reply that has already arrived is still delivered to its caller
    /// even though the connection then closed in the same event batch.
    /// This mirrors OTP's `gen:call`: a `receive` matches mailbox messages
    /// in arrival order, so a reply that landed before the
    /// `{'DOWN', _, _, _, noconnection}` message is selected first, and the
    /// reply arm's `demonitor(Mref, [flush])` then purges the latent DOWN
    /// (OTP 29.1.2 `gen.erl` `do_call`). Draining a `Ready` entry here
    /// would silently discard that already observed reply.
    ///
    /// Cancelled calls are not present in the map (cancel removes the entry
    /// entirely), so they do not appear in the returned ids.
    ///
    /// After this call both indices are empty. A `Ready` entry was already
    /// removed from `alias_index` / `spawn_index` when it matched, so
    /// clearing the indices does not orphan it; it remains pollable from
    /// `pending` by id.
    pub fn on_disconnect(&mut self) -> Vec<PendingId> {
        self.alias_index.clear();
        self.spawn_index.clear();
        self.outbound.clear();
        let mut ids: Vec<PendingId> = Vec::new();
        self.pending.retain(|id, entry| match entry {
            // A reply that already arrived survives the disconnect.
            PendingEntry::Ready { .. } => true,
            _ => {
                ids.push(*id);
                false
            }
        });
        ids.sort_unstable_by_key(|id| id.0);
        ids
    }

    /// Pull the next outbound auto-reply, if any, that the state machine
    /// wants the adapter to put on the wire on its behalf.
    ///
    /// Driver loops call this after every `on_event` (or once per batch of
    /// events) and feed each returned message to the adapter's `send`.
    /// The only shape populated today is a `MONITOR_P_EXIT` answering a
    /// peer `MONITOR_P` against our synthesised `self_pid`; see
    /// [`Rpc::on_event`] for the rationale. The queue is drained FIFO.
    pub fn take_outbound(&mut self) -> Option<DistMessage> {
        self.outbound.pop_front()
    }

    /// The synthesised local pid the state machine claims on the wire.
    ///
    /// Exposed so callers (and tests) can confirm the pid the state
    /// machine is using; not generally needed for normal call/cast/poll
    /// flow.
    pub fn self_pid(&self) -> &Pid {
        &self.self_pid
    }

    /// Whether `alias` maps to an outstanding (not-yet-resolved) RPC call.
    ///
    /// Used by transport routers (e.g. the blocking RPC client's reply filter) to
    /// decide whether an inbound `AliasSend` / `AltactSigSend(Alias)` is an
    /// RPC reply for this client or unrelated alias traffic that should be
    /// routed elsewhere. Returns `true` only when `alias` is present in the
    /// internal alias index; i.e., a `call` / `gen_server_call` registered
    /// it and no reply has been matched yet.
    pub fn has_pending_alias(&self, alias: &Ref) -> bool {
        self.alias_index.contains_key(alias)
    }

    /// Number of entries currently in the `pending` map.
    ///
    /// Used by unit tests to assert that cancelled calls do not accumulate
    /// tombstone entries in the map. Not part of the stable public API.
    #[doc(hidden)]
    pub fn _test_pending_count(&self) -> usize {
        self.pending.len()
    }

    // -----------------------------------------------------------------------
    // Private helpers
    // -----------------------------------------------------------------------

    fn call_impl(
        &mut self,
        module: Atom,
        function: Atom,
        args: Term,
        gleader: Option<GleaderSlot>,
    ) -> (PendingId, DistMessage) {
        let alias = self.fresh_ref();
        let pending_id = PendingId(self.next_pending_id);
        self.next_pending_id += 1;

        self.pending.insert(
            pending_id,
            PendingEntry::Awaiting {
                alias: alias.clone(),
            },
        );
        self.alias_index.insert(alias.clone(), pending_id);

        let alias_tag = Term::List {
            elements: vec![Term::Atom(self.alias_atom.clone())],
            tail: Box::new(Term::Reference(alias)),
        };
        let from_with_alias = Term::Tuple(vec![Term::Pid(self.self_pid.clone()), alias_tag]);
        let gl_term = gleader
            .or_else(|| self.gleader_override.clone().map(GleaderSlot::Pid))
            .map(GleaderSlot::into_term)
            .unwrap_or_else(|| Term::Pid(self.self_pid.clone()));
        let request = Term::Tuple(vec![
            Term::Atom(self.call_atom.clone()),
            Term::Atom(module),
            Term::Atom(function),
            args,
            gl_term,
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

    fn block_call_impl(
        &mut self,
        module: Atom,
        function: Atom,
        args: Term,
        gleader: Option<GleaderSlot>,
    ) -> (PendingId, DistMessage) {
        let alias = self.fresh_ref();
        let pending_id = PendingId(self.next_pending_id);
        self.next_pending_id += 1;

        self.pending.insert(
            pending_id,
            PendingEntry::Awaiting {
                alias: alias.clone(),
            },
        );
        self.alias_index.insert(alias.clone(), pending_id);

        let alias_tag = Term::List {
            elements: vec![Term::Atom(self.alias_atom.clone())],
            tail: Box::new(Term::Reference(alias)),
        };
        let from_with_alias = Term::Tuple(vec![Term::Pid(self.self_pid.clone()), alias_tag]);
        let gl_term = gleader
            .or_else(|| self.gleader_override.clone().map(GleaderSlot::Pid))
            .map(GleaderSlot::into_term)
            .unwrap_or_else(|| Term::Pid(self.self_pid.clone()));
        let request = Term::Tuple(vec![
            Term::Atom(self.block_call_atom.clone()),
            Term::Atom(module),
            Term::Atom(function),
            args,
            gl_term,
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

    fn erpc_call_impl(
        &mut self,
        module: Atom,
        function: Atom,
        args: Vec<Term>,
        options: &ErpcOptions,
    ) -> Result<(PendingId, DistMessage), SpawnNotNegotiated> {
        if !self.spawn_negotiated {
            return Err(SpawnNotNegotiated);
        }

        let request_id = self.fresh_ref();
        let result_ref = self.fresh_ref();
        let pending_id = PendingId(self.next_pending_id);
        self.next_pending_id += 1;

        let args_list = Term::List {
            elements: args,
            tail: Box::new(Term::Nil),
        };

        // arg_list: [result_ref, module, function, args]
        let arg_list = Term::List {
            elements: vec![
                Term::Reference(result_ref.clone()),
                Term::Atom(module),
                Term::Atom(function),
                args_list,
            ],
            tail: Box::new(Term::Nil),
        };

        // Build spawn options list to match OTP's wire shape exactly.
        //
        // OTP's spawn_request/4 BIF strips local-control options before they
        // hit the wire: the BIF parses `{reply, ...}`, `monitor`, `link`, and
        // `reply_tag`, sets local flags (`ERTS_ML_FLG_SPAWN_NO_SMSG` /
        // `NO_EMSG` to suppress incoming SpawnReply variants), and trims them
        // from the options list it forwards to `dsig_send_spawn_request`. See
        // `dist.c:5826-5984` (BIF body) and `dist.c:5959` (`rm_opts++`).
        // Result: for `erpc:call/4` (source options `[{reply, error_only},
        // monitor]`), the wire carries `[monitor]`; for `erpc:cast/4`
        // (source options `[{reply, no}]`), the wire carries `[]`.
        //
        // The peer always emits both SpawnReply::Spawned (success) and
        // SpawnReply::Error (error); local-side filtering happens inside our
        // `on_event` machinery (Spawned advances to AwaitingExecute, Error
        // resolves to Ready, MonitorPExit carries the worker's result).
        let mut spawn_opts: Vec<SpawnOption> = Vec::new();

        if options.link {
            spawn_opts.push(SpawnOption::Link);
        }

        // monitor -- always set for erpc (delivers MonitorPExit on worker exit).
        // The `{reply, error_only}` option that the source-level `erpc:call/4`
        // passes to `spawn_request/4` is local-only and never makes it to the
        // wire; do not emit it here.
        spawn_opts.push(SpawnOption::Monitor);

        // NOTE: `options.group_leader` flows ONLY into the dedicated
        // `group_leader` field of the SpawnRequest control tuple (below);
        // it must never be pushed into the opts list. OTP's
        // `erts_parse_spawn_opts` (erl_process.c:12222-12434) does not
        // recognise `group_leader` as a valid spawn-option key -- the
        // 2-tuple falls through to `result = -1` (line 12419),
        // `dist.c:2931-2935` maps that to `am_badopt`, and the peer
        // responds with `SpawnReply{error, badopt}` so the spawn never
        // runs. OTP itself places the GL only in the dedicated control-
        // tuple field (`dist.c:6128-6130`); we mirror that.
        if let Some(ref p) = options.priority {
            spawn_opts.push(SpawnOption::Priority(p.clone()));
        }
        if let Some(mhs) = options.max_heap_size {
            spawn_opts.push(SpawnOption::MaxHeapSize(mhs));
        }

        let gl_pid = options
            .group_leader
            .clone()
            .unwrap_or_else(|| self.self_pid.clone());

        let dist_message = DistMessage::SpawnRequest {
            request_id: request_id.clone(),
            from: self.self_pid.clone(),
            group_leader: gl_pid,
            module: self.erpc_atom.clone(),
            function: self.execute_call_atom.clone(),
            arity: 4,
            arg_list,
            options: SpawnOptList::proper(spawn_opts),
            trace_token: None,
        };

        // Record pending state.
        self.pending.insert(
            pending_id,
            PendingEntry::AwaitingSpawn {
                request_id: request_id.clone(),
                result_ref,
            },
        );
        self.spawn_index.insert(request_id, pending_id);

        Ok((pending_id, dist_message))
    }

    /// Handle `MonitorPExit` or `PayloadMonitorPExit` events for the erpc path.
    ///
    /// `origin` is the monitored party carried by the event (`from`); a
    /// pending entry that has already recorded its worker pid (post
    /// `SpawnReply::Spawned`) only accepts an exit signal from that pid.
    /// Completion before the worker identity is known (`AwaitingSpawn`) is
    /// preserved -- the request reference is then the only correlation the
    /// event offers.
    ///
    /// `reason` is the erpc worker's exit reason, which carries the caller's
    /// result term; it is taken by value and moved into the pending entry.
    /// The validation below runs against a borrow first, so a rejected event
    /// is dropped intact rather than half-consumed.
    fn handle_monitor_exit(
        &mut self,
        ref_: &Ref,
        origin: &MonitorTarget,
        reason: Term,
    ) -> Option<PendingId> {
        let pending_id = *self.spawn_index.get(ref_)?;

        // Worker-identity check. Once the spawn reply recorded the concrete
        // worker pid, a monitor exit claiming a different origin is not this
        // call's completion -- drop it and leave the pending state intact.
        if let Some(PendingEntry::AwaitingExecute { worker, .. }) = self.pending.get(&pending_id)
            && *origin != MonitorTarget::Pid(worker.clone())
        {
            return None;
        }

        // Result-ref validation. The spawn ref correlates the monitor event to
        // a pending; for typed erpc reply shapes (`{result_ref, Tag, V}` or
        // `{result_ref, error, R, Stack}`) the embedded ref must match what
        // we stamped onto the SpawnRequest arg-list. Reference, recipient
        // and worker are all checked by now, so a typed-shaped reason whose
        // first element is anything else -- a differing reference, or not a
        // reference at all -- cannot be a genuine completion; only an
        // outside exit signal with a forged reason shape reaches this
        // branch. Known divergence from OTP: `erpc`'s catch-all
        // `result(down, _, _, Reason) -> exit({signal, Reason})`
        // (`erpc.erl:1260-1277,1373-1388`) resolves the call there, while
        // this state machine drops the event and the call waits until its
        // deadline. The drop is deliberate: with every correlation checked,
        // the event carries no trustworthy result to resolve with, and the
        // pending state stays intact for a real reply. Non-typed shapes (a
        // bare atom like `noconnection`, an arbitrary exit tuple) are
        // ordinary monitor-down reasons and pass through unvalidated.
        if let Some(stored) = self.stored_result_ref_for(pending_id)
            && let Term::Tuple(elems) = &reason
            && elems.len() >= 3
            && ErpcShape::classify(&reason).is_some()
            && !matches!(&elems[0], Term::Reference(embedded) if *embedded == stored)
        {
            return None;
        }

        self.spawn_index.remove(ref_);

        match self.pending.remove(&pending_id) {
            None => {
                // Pending entry vanished: either cancelled (cancel cleaned
                // both the entry and spawn_index) or a defensive case where
                // spawn_index outlived the entry. Either way, drop without
                // resurrecting a Ready for a non-existent pending.
                None
            }
            Some(_) => {
                self.pending
                    .insert(pending_id, PendingEntry::Ready { reply: reason });
                Some(pending_id)
            }
        }
    }

    /// Fetch the stored `result_ref` for a pending erpc call, if the entry is
    /// still in an `AwaitingSpawn` / `AwaitingExecute` state. Returns `None`
    /// for Ready / non-erpc entries (validation is skipped in those cases).
    fn stored_result_ref_for(&self, pending_id: PendingId) -> Option<Ref> {
        match self.pending.get(&pending_id) {
            Some(PendingEntry::AwaitingSpawn { result_ref, .. }) => Some(result_ref.clone()),
            Some(PendingEntry::AwaitingExecute { result_ref, .. }) => Some(result_ref.clone()),
            _ => None,
        }
    }

    /// Test-only inspection of the pending-entry variant.
    ///
    /// Returns the variant name ("AwaitingReply", "AwaitingSpawn",
    /// "AwaitingExecute", "ServerCallAwaiting", "Ready") so tests can
    /// pin internal state transitions that no other public observable
    /// distinguishes -- for example the `AwaitingSpawn` -> `AwaitingExecute`
    /// advance after a `SpawnReply::Spawned`. Not part of the public API
    /// surface; the `#[doc(hidden)]` keeps it off the docs.rs page.
    #[doc(hidden)]
    pub fn debug_pending_variant(&self, id: PendingId) -> Option<&'static str> {
        self.pending.get(&id).map(|entry| match entry {
            PendingEntry::Awaiting { .. } => "Awaiting",
            PendingEntry::ServerCallAwaiting { .. } => "ServerCallAwaiting",
            PendingEntry::AwaitingSpawn { .. } => "AwaitingSpawn",
            PendingEntry::AwaitingExecute { .. } => "AwaitingExecute",
            PendingEntry::Ready { .. } => "Ready",
        })
    }

    /// Scan `ServerCallAwaiting` pendings for one whose `reply_wrapper` matches.
    ///
    /// Runs a linear scan over the pending map. `server_call` is rare and
    /// concurrent server_calls are uncommon, so the linear scan is
    /// acceptable. The scan order over the hash map is unspecified, which is
    /// exactly why `server_call` documents (and debug-asserts) the
    /// wrapper-uniqueness precondition: with a duplicate wrapper in flight
    /// there is no defined which-call-wins.
    fn find_server_call_pending(&self, candidate_wrapper: &Term) -> Option<PendingId> {
        for (id, entry) in &self.pending {
            if let PendingEntry::ServerCallAwaiting { reply_wrapper } = entry
                && reply_wrapper == candidate_wrapper
            {
                return Some(*id);
            }
        }
        None
    }

    /// Transition a pending entry to `Ready`.
    ///
    /// Returns the pending id on transition, or `None` when the entry is
    /// absent (cancelled -- cancel cleans the alias index, so the
    /// `alias_index.remove()` call in the caller already returned `None`
    /// via `?` and we normally never reach here for a cancelled call; the
    /// `None` arm is a defensive guard for future refactors).
    fn resolve_if_not_cancelled(
        &mut self,
        pending_id: PendingId,
        reply: Term,
    ) -> Option<PendingId> {
        match self.pending.remove(&pending_id) {
            None => {
                // Pending entry absent: cancelled (alias index was cleaned
                // by cancel() before the index lookup that led here could
                // fire) or a defensive future-refactor case. Either way,
                // do not resurrect a Ready for a non-existent pending.
                None
            }
            Some(_) => {
                self.pending
                    .insert(pending_id, PendingEntry::Ready { reply });
                Some(pending_id)
            }
        }
    }

    fn fresh_ref(&mut self) -> Ref {
        let counter = self.next_alias_counter;
        self.next_alias_counter += 1;
        let lo = counter as u32;
        let hi = (counter >> 32) as u32;
        // The third word is this `Rpc`'s instance slice (high bit set, so
        // always non-zero). `Ref::new` preserves the supplied word count
        // exactly, so the three words arrive intact on the wire. Words
        // [0,1] make the reference unique within this `Rpc`; word [2] makes
        // it unique across every `Rpc` on the node up to the 31-bit
        // partition bound documented on `ref_instance_word`, mirroring
        // node-wide `make_ref/0` within that bound.
        Ref::new(
            self.self_node_atom.clone(),
            self.self_creation,
            &[lo, hi, self.ref_instance_word],
        )
        .expect("ids slice has length 3")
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
    // NodeName::parse enforces the 255-codepoint OTP atom cap on its full
    // input, so `Atom::from_utf8` always succeeds on a NodeName's bytes.
    Atom::from_utf8(local.node.as_str().as_bytes()).expect("NodeName is always a valid atom")
}
