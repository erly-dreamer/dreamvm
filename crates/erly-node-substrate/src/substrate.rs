//! The `NodeSubstrate` trait.

use erly_etf::Term;
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

use crate::options::SpawnOptions;
use crate::spawn::SpawnResponse;
use crate::value_types::{GenCallEnvelope, LinkTarget, SendTarget};

/// The seam the OTP-service host crates target instead of a concrete
/// `&mut Node` (ADR 0034).
///
/// **Sans-io.** Every operation is **non-blocking**: a direct state mutation
/// against an in-process structure (a `NodeCore`, an `Arc<Mutex<NodeCore>>`,
/// or a foreign VM's process table). The trait carries **no** `recv`, **no**
/// `poll(timeout)`, **no** `await`: *waiting* is the driver's job. The
/// consumer's outer loop produces [`SubstrateEvent`](crate::SubstrateEvent)s
/// -- by blocking, awaiting, or yielding on its own substrate -- and feeds
/// each one into the host. Because nothing here waits, one **synchronous**
/// trait definition serves the blocking, tokio, and cooperative-scheduler
/// drivers alike; an `async` variant would force a function-colour split and
/// defeat the cooperative-scheduler consumer.
///
/// Every op is called single-threaded on the substrate-owning thread (matching
/// `erly-node-blocking`'s `!Send` `Rc<RefCell<…>>` model and DREAM's
/// single-scheduler-per-node model). Cross-thread deferred replies go through
/// the `Send + Sync` [`ReplyHandle`](Self::ReplyHandle) (ADR 0023).
///
/// # Pinning the shape
///
/// The trait is object-safe-agnostic but consumed by generic bound. This
/// compiles only while the trait stays synchronous with the associated-type
/// bounds below -- adding an `async fn` or a `recv` that returns a future
/// would break it:
///
/// ```
/// use erly_node_substrate::NodeSubstrate;
///
/// // A host is generic over the substrate and calls only synchronous ops.
/// fn host_drives<S: NodeSubstrate>(substrate: &mut S, options: erly_node_substrate::SpawnOptions) {
///     let _pid = substrate.local_pid();
///     // The reply handle is `Send + Sync` so a worker thread can hold it.
///     let handle: S::ReplyHandle = substrate.reply_handle();
///     fn assert_send_sync<T: Send + Sync>(_: &T) {}
///     assert_send_sync(&handle);
///     let _ = options;
/// }
/// ```
pub trait NodeSubstrate {
    /// The inbound-event handle a spawned local pid owns. The host treats it
    /// opaquely; the consumer's drive loop reads it to produce
    /// [`SubstrateEvent`](crate::SubstrateEvent)s.
    type Mailbox;

    /// The `Send + Sync` deferred-reply side-channel (the `NodeReplyHandle`
    /// analogue, ADR 0023). Clonable so a worker thread / task / follow-up
    /// process can hold it without `&mut Self`.
    type ReplyHandle: Clone + Send + Sync;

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
    /// Hosts call this on the OTP-faithful failure paths a real `gen_server`
    /// would take -- e.g. `gen_server:init_it/6` (gen_server.erl:2249-2272)
    /// unregisters the name AND exits the process on `init` failure, freeing
    /// the mailbox; without a substrate teardown op a host would leak one
    /// process slot per failed init.
    ///
    /// Infallible and idempotent: terminating an unknown or already-terminated
    /// pid is a no-op (it carries no signal to deliver and no slot to reclaim).
    fn terminate_local(&mut self, pid: &Pid);

    /// Send `message` to `target` (fire-and-forget, matching OTP `!`).
    fn send(&mut self, target: SendTarget, message: Term) -> Result<(), Self::Error>;

    /// Establish a monitor from `from` to `target`, returning the monitor ref.
    fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, Self::Error>;

    /// Remove a monitor.
    fn demonitor(&mut self, from: Pid, ref_: Ref) -> Result<(), Self::Error>;

    /// Establish a link from `from` to `to`.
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
    /// the OTP `is_process_alive/1` BIF / `global:where/1` liveness gate. For a
    /// **local** pid (see [`is_local_pid`](Self::is_local_pid)) it reports
    /// whether the process is currently live (e.g. has a subscribed mailbox);
    /// for a **non-local** pid it returns `true` -- the owning node is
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
    fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: Term,
    ) -> Result<(), Self::Error>;

    /// Return a clonable `Send + Sync` reply handle for enqueuing deferred
    /// replies from a worker thread / task without holding `&mut self`.
    fn reply_handle(&self) -> Self::ReplyHandle;

    /// Reply to an inbound [`SpawnRequest`](crate::SpawnRequest), identified by
    /// its request ref.
    ///
    /// The substrate stashed a reply slot when it surfaced
    /// [`SubstrateEvent::SpawnRequest`](crate::SubstrateEvent::SpawnRequest); this
    /// dispatches the `SPAWN_REPLY` (accept with the spawned pid, or refuse) and
    /// consumes the slot. Replying to an unknown ref (already replied, or never
    /// requested) is a no-op. The host owns the accept/refuse decision; the
    /// substrate owns the wire dispatch.
    fn reply_spawn_request(
        &mut self,
        request_ref: &Ref,
        response: SpawnResponse,
    ) -> Result<(), Self::Error>;
}
