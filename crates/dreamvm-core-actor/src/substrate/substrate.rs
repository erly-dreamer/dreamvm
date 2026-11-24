//! The `NodeSubstrate` trait.

use erly_etf::Term;
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

use crate::substrate::options::SpawnOptions;
use crate::substrate::spawn::SpawnResponse;
use crate::substrate::timer::TimerError;
use crate::substrate::value_types::{GenCallEnvelope, LinkTarget, SendTarget};

/// The seam the OTP-service host crates target instead of a concrete
/// `&mut Node`.
///
/// **Sans-io.** Every operation is non-blocking: a direct state
/// mutation against an in-process structure (a `NodeCore`, an
/// `Arc<Mutex<NodeCore>>`, or a foreign VM's process table). The trait
/// carries no `recv`, no `poll(timeout)`, no `await`. *Waiting* is the
/// driver's job. The caller's outer loop produces
/// [`SubstrateEvent`](crate::substrate::SubstrateEvent)s by blocking, awaiting, or
/// yielding on its own substrate, and feeds each one into the host.
/// Because nothing here waits, one synchronous trait definition serves
/// the blocking, tokio, and cooperative-scheduler drivers alike; an
/// `async` variant would force a function-colour split and defeat the
/// cooperative-scheduler caller.
///
/// Every op is called single-threaded on the substrate-owning thread
/// (matching `erly-node-blocking`'s `!Send` `Rc<RefCell<...>>` model and
/// a cooperative scheduler's single-scheduler-per-node model). Deferred
/// replies are caller-controlled: a worker thread does the work, then
/// hands the reply back to the owning thread as the `Send`
/// [`GenCallEnvelope`](crate::substrate::GenCallEnvelope) for a gen_call, or as a
/// spawn-request ref, which replies via the `&mut self`
/// `reply_gen_call` / `reply_spawn_request` op. No `Send + Sync` node
/// handle is needed.
///
/// # Trait shape
///
/// The trait is consumed by generic bound. The synchronous surface is
/// part of the contract: adding an `async fn` or a `recv` that returns
/// a future would break every caller. The example below compiles only
/// while the trait stays synchronous.
///
/// ```
/// use dreamvm_core_actor::substrate::NodeSubstrate;
///
/// // A host is generic over the substrate and calls only synchronous ops.
/// fn host_drives<S: NodeSubstrate>(substrate: &mut S, options: dreamvm_core_actor::substrate::SpawnOptions) {
///     let _pid = substrate.local_pid();
///     let _ref = substrate.local_ref();
///     let _ = options;
/// }
/// ```
pub trait NodeSubstrate {
    /// The inbound-event handle a spawned local pid owns. The host treats it
    /// opaquely; the caller's drive loop reads it to produce
    /// [`SubstrateEvent`](crate::substrate::SubstrateEvent)s.
    type Mailbox;

    /// The substrate's typed error. The host maps it into its own error enum
    /// (typically via `#[from]`).
    type Error: std::error::Error + Send + Sync + 'static;

    /// Allocate a fresh local pid.
    fn local_pid(&mut self) -> Pid;

    /// Allocate a fresh local reference.
    fn local_ref(&mut self) -> Ref;

    /// Allocate a local pid and its mailbox.
    fn spawn_local(&mut self, options: SpawnOptions) -> Result<(Pid, Self::Mailbox), Self::Error>;

    /// Allocate a local pid and its mailbox, atomically registered under
    /// `name`, so no peer can race a `gen_server:call` to the name before the
    /// mailbox is live.
    fn spawn_local_named(
        &mut self,
        name: Atom,
        options: SpawnOptions,
    ) -> Result<(Pid, Self::Mailbox), Self::Error>;

    /// Terminate a locally-spawned process, freeing its per-process resources.
    ///
    /// The teardown counterpart of [`spawn_local`](Self::spawn_local) /
    /// [`spawn_local_named`](Self::spawn_local_named): it unregisters any name
    /// the pid held, fires EXIT to its links and DOWN to its monitors, and
    /// unsubscribes its mailbox. This is distinct from [`exit`](Self::exit),
    /// which only *sends* an exit signal; `terminate_local` reclaims the
    /// process slot itself.
    ///
    /// Hosts call this on the failure paths a real `gen_server` takes
    /// (for example `gen_server:init_it/6` at gen_server.erl:2249-2272,
    /// which unregisters the name and exits the process on `init`
    /// failure, freeing the mailbox). Without a substrate teardown op a
    /// host would leak one process slot per failed init.
    ///
    /// Infallible and idempotent: terminating an unknown or already-terminated
    /// pid is a no-op (it carries no signal to deliver and no slot to reclaim).
    fn terminate_local(&mut self, pid: &Pid);

    /// Send `message` to `target` (fire-and-forget, matching OTP `!`).
    fn send(&mut self, target: SendTarget, message: Term) -> Result<(), Self::Error>;

    /// Establish a monitor from `from` to `target`, returning the monitor ref.
    ///
    /// `target` is a pid (local or remote; the pid carries its node) or a
    /// **local** registered name. Monitoring a *remote* registered name
    /// (`erlang:monitor(process, {Name, Node})`) is not on this seam: it
    /// is a distribution-layer operation, handled off-trait by the node's
    /// own `monitor_named` dist path (and, for a BYO runtime, by that
    /// runtime's own distribution layer). Hosts monitor their local
    /// children and registered names; cross-node named monitoring is the
    /// node/VM's concern, not the host's. See `MonitorTarget::Name`.
    fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, Self::Error>;

    /// Remove a monitor.
    fn demonitor(&mut self, from: Pid, ref_: Ref) -> Result<(), Self::Error>;

    /// Establish a link from `from` to `to`.
    ///
    /// Local targets must be pids issued by the substrate. Mailbox-less issued
    /// pids may still be valid hosted process identities; fabricated same-node
    /// pids fail.
    fn link(&mut self, from: Pid, to: LinkTarget) -> Result<(), Self::Error>;

    /// Remove a link from `from` to `to`.
    fn unlink(&mut self, from: Pid, to: LinkTarget) -> Result<(), Self::Error>;

    /// Send an exit signal to `to` with `reason`.
    fn exit(&mut self, to: Pid, reason: Term) -> Result<(), Self::Error>;

    /// Register `pid` under `name`.
    fn register(&mut self, name: Atom, pid: Pid) -> Result<(), Self::Error>;

    /// Unregister `name`.
    fn unregister(&mut self, name: Atom) -> Result<(), Self::Error>;

    /// Look up the pid registered under `name`.
    fn whereis(&self, name: &Atom) -> Option<Pid>;

    /// Whether `pid` refers to a live process from this substrate's perspective.
    ///
    /// A node-state query a host cannot compose from the other ops: it answers
    /// the OTP `is_process_alive/1` BIF and `global:where/1` liveness gate. For
    /// a **local** pid (see [`is_local_pid`](Self::is_local_pid)) it reports
    /// whether the process is currently live (e.g. has a subscribed mailbox);
    /// for a **non-local** pid it returns `true`: the owning node is
    /// authoritative for remote liveness, so the substrate does not claim a
    /// remote process is dead (matching `global:where/1`, which returns remote
    /// pids without a local liveness check). Read-only and non-blocking.
    fn is_process_alive(&self, pid: &Pid) -> bool;

    /// Whether `pid` belongs to this substrate's own node incarnation.
    ///
    /// The local/remote classification a host needs to route a `send` (a local
    /// pid goes to its mailbox, a remote pid over the peer connection). OTP
    /// decides this with `node(Pid) =:= node()`; an implementor may additionally
    /// compare the creation counter to reject a stale incarnation. Read-only and
    /// non-blocking.
    fn is_local_pid(&self, pid: &Pid) -> bool;

    /// Reply to a decoded `'$gen_call'` envelope.
    ///
    /// Alias-routed replies use the alias reference for the distribution route
    /// and echo the complete reply tag unchanged in `{Tag, Reply}`. This
    /// distinction is required by `gen_server:multi_call/4`.
    fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: Term,
    ) -> Result<(), Self::Error>;

    /// Reply to an inbound [`SpawnRequest`](crate::substrate::SpawnRequest), identified by
    /// its request ref, delivering the reply to `requester`.
    ///
    /// The substrate stashed a reply slot when it surfaced
    /// [`SubstrateEvent::SpawnRequest`](crate::substrate::SubstrateEvent::SpawnRequest); this
    /// dispatches the `SPAWN_REPLY` (accept with the spawned pid, or refuse) and
    /// consumes the slot. Replying to an unknown ref (already replied, or never
    /// requested) is a no-op. The host owns the accept/refuse decision; the
    /// substrate owns the wire dispatch.
    ///
    /// `requester` is the pid that issued the `spawn_request`, the value the
    /// host already holds as `request.from` from the surfaced
    /// [`SpawnRequest`](crate::substrate::SpawnRequest). OTP's reply control frame is
    /// `{DOP_SPAWN_REPLY, Ref, To, Flags, From}`
    /// (`erts/emulator/beam/dist.c` `erts_dsig_send_spawn_reply`, sourced from
    /// `parent_id` in `erl_process.c`'s `erl_create_process`), where
    /// `To` is the requester pid the reply must be routed back to. That `To`
    /// is not recoverable from `request_ref` alone, so the host threads it
    /// here: a stash-free substrate (one that surfaces the event without
    /// keeping an out-of-band slot keyed by ref, e.g. a foreign scheduler)
    /// needs it to build the frame and route the reply, otherwise the
    /// requester's `receive {spawn_reply, Ref, ...}` would hang. A substrate
    /// that *does* stash the requester alongside the ref (the native `Node`
    /// drivers stash a reply context keyed by ref, which they also need for
    /// the deferred-reply timeout sweep that has no host call to supply a
    /// requester) may treat its own stashed copy as authoritative; the two
    /// are the same pid.
    fn reply_spawn_request(
        &mut self,
        request_ref: &Ref,
        requester: &Pid,
        response: SpawnResponse,
    ) -> Result<(), Self::Error>;

    /// Request the VM to evaluate `catch module:function(args)` and re-deliver
    /// the outcome to the `device` pid (fire-and-forget).
    ///
    /// The native file device's `get_until` loop (`io_lib:get_until` driving a
    /// user-supplied tokenizer such as `erl_scan:tokens`) applies an arbitrary
    /// BEAM MFA over each read chunk until it returns `{stop, Result, Buf}`.
    /// That MFA is loaded bytecode, so it cannot be special-cased in Rust; the
    /// sans-io device yields the single `catch Mod:Func(...)` step here and the
    /// substrate runs it on the VM. This is the one reach-back the device
    /// makes; file reads stay in the device (`std::fs`).
    ///
    /// **Contract.** Evaluate `catch module:function(args)` and re-deliver the
    /// outcome to the `device` pid as an apply-result message carrying
    /// `{token, result}`: the returned value, or `{'EXIT', Reason}` if the
    /// apply raised (mirroring OTP `catch`, which never propagates). The
    /// `token` round-trips unchanged so the device matches the result to the
    /// suspended request. The host's `apply_result_message` builder produces
    /// the canonical re-delivery shape `{'$file_io_apply_result', Token,
    /// Result}` so every substrate agrees on the wire. This op MUST NOT block:
    /// it enqueues the work (a transient VM process, or an inline mock
    /// resolution) and returns immediately. One apply is outstanding per
    /// device at a time (the `get_until` caller blocks awaiting the single
    /// io_reply).
    ///
    /// Only a substrate that hosts a BEAM VM (or a test mock) can honour
    /// this. A Rust-side participant with no local VM
    /// (`erly-node-blocking`, `erly-node-tokio`) cannot evaluate arbitrary
    /// loaded bytecode and returns a typed error; such substrates are never
    /// driven with a `get_until` request (the native-device consult / dets
    /// path is VM-backed only).
    fn request_apply(
        &mut self,
        device: Pid,
        token: u64,
        module: Atom,
        function: Atom,
        args: Vec<Term>,
    ) -> Result<(), Self::Error>;

    /// Arm a timer owned by `owner` that fires after `after_ms` milliseconds,
    /// delivering `msg` to `dest` as an ordinary message, and return the
    /// timer ref.
    ///
    /// # No new event variant
    ///
    /// A fired timer is not a distinct
    /// [`SubstrateEvent`](crate::substrate::SubstrateEvent): it reaches the
    /// destination as a normal
    /// [`SubstrateEvent::Message`](crate::substrate::SubstrateEvent::Message), the
    /// same seam that already carries `!` and gen_call traffic. When
    /// `wrapped` is `true` the delivered term is `{timeout, Ref, Msg}`
    /// (the `erlang:start_timer/3` shape); when `false` it is the bare
    /// `Msg` (the `erlang:send_after/3` shape). One delivery channel,
    /// no special case, which keeps the trait sans-io: the wheel and
    /// the monotonic clock live entirely substrate-side.
    ///
    /// # Engine is substrate-side
    ///
    /// The trait only names the contract; it owns no wheel. A substrate
    /// that hosts a timer engine overrides this; every other substrate
    /// inherits the default, which reports
    /// [`TimerError::Unsupported`]. An existing impl compiles
    /// unchanged; a caller that needs timers detects the unsupported
    /// case and falls back. See [`TimerError`].
    ///
    /// Arm-time rules carried over from the engine (restated as
    /// contract): `dest` is a **local** pid; the message term is
    /// detached off-heap at arm so it outlives the caller's GC. The
    /// registered-name / remote-pid and async/info option matrix is
    /// BIF-visible surface that stays above this seam; native callers
    /// use the direct return.
    fn start_timer(
        &mut self,
        owner: Pid,
        dest: Pid,
        after_ms: u64,
        msg: Term,
        wrapped: bool,
    ) -> Result<Ref, TimerError<Self::Error>> {
        let _ = (owner, dest, after_ms, msg, wrapped);
        Err(TimerError::Unsupported)
    }

    /// Cancel the timer `r` owned by `owner`, returning the number of
    /// milliseconds that were left until it would have fired, or `None` if it
    /// could not be cancelled.
    ///
    /// The read-back value follows `erlang:cancel_timer/1`
    /// (`erts/emulator/beam/erl_hl_timer.c`, `return_info`): the remaining time
    /// in milliseconds for a still-active timer, or `false` (here `None`) when
    /// `time_left < 0`, i.e. the timer had already fired, was already
    /// cancelled, or never existed. `None` is therefore both the
    /// "cancelled-after-fire" and the "unknown-ref" answer, matching OTP's
    /// single `false`.
    ///
    /// Default-implemented to [`TimerError::Unsupported`] on a substrate with
    /// no timer engine, symmetric with [`start_timer`](Self::start_timer).
    fn cancel_timer(
        &mut self,
        owner: Pid,
        r: &Ref,
    ) -> Result<Option<u64>, TimerError<Self::Error>> {
        let _ = (owner, r);
        Err(TimerError::Unsupported)
    }
}
