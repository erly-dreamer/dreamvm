//! Connect native host code to the VM's scheduler-owned process runtime.
//!
//! [`DreamSubstrateTx`] implements the synchronous [`NodeSubstrate`] trait for
//! DREAM, so a Tokio task or OS thread can drive process effects, off-VM eval,
//! and authoritative reads without borrowing the scheduler's
//! [`dreamvm_process::ProcessState`] or resident Store. It is the seam between
//! host behavior (the file, code, I/O, global, and distribution hosts, plus
//! native process homes) and the scheduler that owns VM state.
//!
//! Most application authors do not use this crate directly. Hosts obtain a
//! [`DreamSubstrateTx`] and its sibling handles from the scheduler when they
//! are installed; application code calls the public `Node` API in
//! `dreamvm-native` instead. This crate is for runtime integrations that also
//! own the scheduler drive loop and process runtime.
//!
//! # Example
//!
//! The following default-feature example wires a push-only handle that
//! validates an ETF payload and queues a typed effect for the scheduler drain.
//! A selected integration instead obtains its generation-bound sender and PID
//! directory from the scheduler, then carries a move-only semantic source and
//! constructs the resident term only after scheduler admission:
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use std::sync::Arc;
//! use std::sync::mpsc;
//!
//! use dreamvm_atom_table::AtomTable;
//! use dreamvm_messaging::ReplyScope;
//! use dreamvm_node_substrate::{DreamSubstrateTx, HostOpSender, LiveNodeIdentity};
//! use dreamvm_process::PidGenerator;
//! use dreamvm_term::VmIdentityDomain;
//! use erly_etf::Term as EtfTerm;
//! use erly_node_substrate::{NodeSubstrate, SendTarget};
//! use erly_symbols::Atom;
//!
//! let atoms = Arc::new(AtomTable::default());
//! let pid_gen = Arc::new(PidGenerator::new());
//! let identity_domain = VmIdentityDomain::new();
//! let (tx, _rx) = mpsc::channel();
//! let host_ops = HostOpSender::new(
//!     tx,
//!     Arc::new(tokio::sync::Notify::new()),
//!     ReplyScope::from_domain(identity_domain.clone()),
//!     LiveNodeIdentity::from_domain(identity_domain),
//! );
//! let mut substrate = DreamSubstrateTx::new(
//!     host_ops,
//!     pid_gen,
//!     atoms,
//! );
//!
//! // `send` queues the payload through the feature's authoritative host
//! // effect carrier. The scheduler performs the resident mutation.
//! let dest = SendTarget::LocalName(Atom::from_utf8(b"logger").expect("valid atom"));
//! substrate.send(dest, EtfTerm::Atom(Atom::from_utf8(b"hello").expect("valid atom")))?;
//! # Ok(())
//! # }
//! ```
//!
//! # Background: the substrate seam
//!
//! OTP keeps every process, mailbox, timer wheel, and name registry behind the
//! scheduler. DREAM splits that ownership between
//! [`dreamvm_process::ProcessState`] and the resident Store. Code that runs off
//! the scheduler thread (a native host task, a Rust process home, an off-VM
//! caller) cannot borrow either. The [`NodeSubstrate`] trait, defined in
//! `erly-node-substrate`, is the contract such code programs against: a small
//! set of synchronous operations (spawn, send, monitor, link, exit, register,
//! read liveness) that a concrete runtime implements. [`DreamSubstrateTx`] is
//! that implementation for DREAM. It performs the work that is safe off-thread
//! (pid and reference allocation, plus structural payload validation) and
//! turns every state change into a [`HostOp`] the scheduler applies while it
//! owns both authorities. This
//! decouples host behavior from a concrete scheduler, so the same host crates
//! run over any runtime that implements the seam.
//!
//! The trait's synchronous `monitor` method is push-only: it mints and returns
//! the reference before the scheduler applies the queued operation. If that
//! operation targets an external pid while no distribution carrier exists,
//! the scheduler resolves the returned reference with an immediate
//! `DOWN(noconnection)`. Acknowledged process-home monitor APIs keep their
//! typed `RemoteUnsupported` result instead.
//!
//! # Main entry points
//!
//! - [`DreamSubstrateTx`]: the [`NodeSubstrate`] implementation hosts drive.
//! - [`HostOp`] and [`HostOpSender`]: the ordered effect lane and its sender.
//! - [`SubstrateQuery`] and [`QueryHandle`]: authoritative reads of
//!   scheduler-owned state (liveness, names, process summaries, memory).
//! - [`EvalHandle`]: off-VM eval, `gen_call`, and sends through a bounded
//!   ingress lane, each paired with a cancel-on-drop guard.
//! - [`NativeCallbackHandle`]: apply an Erlang fun or MFA on the VM from native
//!   code and await the result.
//!
//! # Related crates
//!
//! - `erly-node-substrate` defines the [`NodeSubstrate`] trait this crate
//!   implements.
//! - `dreamvm-sched` owns the scheduler that drains [`HostOp`] and answers
//!   [`SubstrateQuery`]; it depends on this crate, not the reverse.
//! - `dreamvm-host-runtime` is the public SDK for native process homes and the
//!   built-in hosts (file, code, I/O, global, distribution).
//! - `dreamvm-native` is the application facade (`Node`, `Vm`).
//!
//! # Runtime stance
//!
//! The crate is synchronous and runtime-neutral. The effect lane is a
//! `std::sync::mpsc` channel; `tokio::sync` primitives appear only where a
//! handle must integrate with a Tokio host task (the off-VM eval ingress and
//! native-callback result channels). It holds no scheduler state and spawns no
//! tasks; the host or scheduler owns every thread. Production code never
//! depends on `dreamvm-sched`; that dependency is dev-only, for end-to-end
//! tests.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod eval;
mod host_op;
mod native_callback;
mod query;

use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_etf::etf_to_dream_in_domain;
use dreamvm_process::{FreshPidReservation, PidDirectory, PidGenerator};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::transfer_off_heap_term_to_vm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{OffHeapTerm, Term as DreamTerm};
use dreamvm_term::{
    Pid as DreamPid, Ref as DreamRef, VmIdentityDomain, VmIdentityError, next_ref_counter,
    ref_counter_words,
};
use erly_etf::Term as EtfTerm;
use erly_node_substrate::{
    GenCallEnvelope, GenCallTag, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions,
    SpawnResponse, TimerError,
};
use erly_symbols::{Atom, MonitorTarget, NodeName, Pid, Ref};

use dreamvm_messaging::ReplyTo;
pub use dreamvm_messaging::{ProcessEffectError, ReplyScope};
pub use eval::{
    EvalArgs, EvalCancellationGuard, EvalDispatchError, EvalHandle, EvalPending, LiveNodeIdentity,
};
pub use host_op::{
    HostOp, HostOpSendError, HostOpSender, MonitorTarget as HostMonitorTarget, OffVmCallSource,
    ProcessEffectAck, ProcessEffectOutcome, QuiescenceAck, QuiescenceWaitOutcome,
    ResidentHostEffects, ResidentHostOp, SendDest, SpawnReplyResponse, SubstrateTimerAck,
    SubstrateTimerOutcome, SupervisedHostTaskOutcome, SupervisedHostTaskRole,
};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use host_op::{
    SelectedBoundedHostOpSender, SelectedBoundedHostOpTryError, SelectedHostOpRejected,
    SelectedHostSendPreparation, SelectedHostSendSource, SelectedHostedExitAck,
    SelectedHostedExitBuildOutcome, SelectedHostedExitSource, SelectedIngressGate,
    SelectedNativeExitSource, SelectedNativeTimerDestination, SelectedOffVmCallRecipe,
    SelectedOffVmCallRecipeSealFailure, SelectedOffVmCallSealFailure,
};
pub use native_callback::{
    NativeApplyPending, NativeCallbackError, NativeCallbackHandle, NativeCallbackReceiveError,
    NativeCallbackReceiver, NativeCallbackSender, NativeCallbackTryRecvError,
    clear_current_native_callback_handle, current_native_callback_handle,
    set_current_native_callback_handle,
};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use native_callback::{
    NativeCallbackProjectionError, SelectedApplyMfaSource, SelectedNativeApplyFunSource,
    SelectedNativeApplyFunTarget, SelectedNativeApplyOutcome, SelectedNativeApplyReply,
};
#[cfg(feature = "term-heap-kernel-migration")]
pub use query::AllocatorObservationFailure;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use query::LargestProcessMemoryAggregation;
pub use query::{
    BreakInfoEntry, BreakInfoKind, BreakInfoQueryAggregation, MemoryQueryAggregation,
    ProcessKillEntry, ProcessListQueryAggregation, QueryError, QueryHandle, SubstrateQuery,
    SystemInfoProcessStats, SystemInfoQueryAggregation, SystemInfoShared, query_break_info,
    query_kill_process, query_process_killer_list,
};

/// Tag used to forward a distribution node-up event to the native
/// `net_kernel` host as an
/// [`erly_node_substrate::SubstrateEvent::NodeUp`].
///
/// The mailbox message is `{'$nodeup', NodeAtom}`. Defining the tag here keeps
/// the scheduler producer and host-runtime consumer in agreement.
pub const NODEUP_FORWARD_SENTINEL: &str = "$nodeup";

/// Tag used to forward a distribution node-down event to the native
/// `net_kernel` host as an
/// [`erly_node_substrate::SubstrateEvent::NodeDown`].
///
/// The wire shape is `{'$nodedown', NodeAtom, Reason}`. See
/// [`NODEUP_FORWARD_SENTINEL`] for why the contract lives here.
pub const NODEDOWN_FORWARD_SENTINEL: &str = "$nodedown";

/// The error a [`DreamSubstrateTx`] op can fail with.
///
/// An operation fails when the VM has stopped accepting host effects, when
/// an ETF value has no corresponding DREAM term representation, or when an
/// inverse-only effect route has been retired.
#[derive(Debug, thiserror::Error)]
pub enum SubstrateError {
    /// The VM resident authority rejected creation of a native host process.
    #[error("VM process limit reached")]
    ProcessLimitReached,

    /// A seated resident must spawn through its generation-bound child lane.
    #[error("resident child spawn requires scheduler admission")]
    ResidentSpawnRequiresAdmission,

    /// The scheduler-side `HostOp` receiver was dropped; the effect is
    /// undeliverable.
    #[error("scheduler HostOp channel closed; effect dropped")]
    ChannelClosed,

    /// The inverse hosted-exit reason carrier has been retired.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[error("inverse hosted exit route is unavailable")]
    HostedExitUnavailable,

    /// A term could not be converted across the `erly_etf` <-> `dreamvm_term`
    /// boundary (a shape with no DREAM analogue).
    #[error("term conversion across the etf boundary failed: {0}")]
    TermConversion(String),

    /// A DREAM term originated in another VM and could not be transferred.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[error("term transfer into the substrate VM failed: {0}")]
    TermTransfer(#[from] dreamvm_term::TermTransferError),

    /// A timer owner did not belong to this VM.
    #[error("timer owner is not a local pid")]
    InvalidTimerOwner,

    /// A timer destination did not belong to this VM.
    #[error("timer destination is not a local pid")]
    InvalidTimerDestination,
}

/// Source-preserving refusal to enqueue one selected resident reply.
#[cfg(feature = "term-heap-kernel-migration")]
#[must_use = "a rejected reply value or recipe must be retried or retired"]
pub enum SelectedSubstrateReplyFailure<T> {
    /// Reply capability scope validation failed before HostOp admission.
    Prepare(dreamvm_messaging::SelectedNodeReplySourceFailure<T>),
    /// The substrate was not resident-bound or its exact scheduler lane closed.
    Submit {
        /// Exact unconsumed pid or alias target.
        target: dreamvm_messaging::runtime::ReplyTarget,
        /// Exact unconsumed Send semantic reply source.
        source: dreamvm_messaging::SelectedNodeReplySource,
    },
}

/// Exit control for a composite native process.
///
/// A composite host may need to release owned processes before its own pid
/// becomes dead. Registering one of these routes lets the host consume an exit
/// request, including untrappable `kill`, and publish its final process exit
/// only after that cleanup has completed. Ordinary BEAM and native processes
/// continue through the scheduler's ordinary exit signal path.
pub trait HostExitControl: Send + Sync {
    /// Deliver an exit request. Returns `false` when the control owner has
    /// already stopped, in which case the substrate falls back to the ordinary
    /// exit signal path.
    fn request_exit(&self, reason: EtfTerm) -> bool;
}

/// A Tokio host task's handle onto DREAM's process substrate.
///
/// Mutations are converted into [`HostOp`] values. Pid and reference
/// allocation uses the VM's shared generators, and ETF conversion uses its
/// shared atom table. [`Self::new`] provides local snapshot behavior;
/// [`Self::with_query`] adds synchronous authoritative reads of scheduler-owned
/// state.
pub struct DreamSubstrateTx {
    /// The channel to the scheduler-side `HostOp` drain.
    tx: HostEffectLane,
    /// The node pid generator (shared), for `local_pid` / `is_local_pid`.
    pid_gen: Arc<PidGenerator>,
    /// Joined process-birth authority when this handle came from a scheduler.
    pid_directory: Option<Arc<PidDirectory>>,
    /// Resident handles cannot reserve a sibling outside child admission.
    resident_spawn_restricted: bool,
    /// The VM identity retained by every local pid and reference this seam mints.
    identity_domain: VmIdentityDomain,
    /// The shared node atom table, for etf -> DREAM term conversion.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    atom_table: Arc<AtomTable>,
    /// Snapshot of the host's own registered names, for `whereis`.
    own_names: Mutex<HashMap<Atom, DreamPid>>,
    /// The host's own self-pid, used as the distribution `From` for
    /// [`HostOp::Send`]. Substrate-created hosts record their first
    /// `spawn_local` / `spawn_local_named` pid; scheduler-installed hosts bind
    /// their existing resident pid through [`Self::with_self_pid`].
    self_pid: Mutex<Option<DreamPid>>,
    /// Existing resident PID consumed by one generic host constructor spawn.
    resident_bootstrap_pid: Mutex<Option<DreamPid>>,
    /// Composite native processes whose exit is settled by their owning host
    /// before the scheduler publishes DOWN.
    controlled_exits: Mutex<HashMap<DreamPid, Arc<dyn HostExitControl>>>,
    /// Distribution peer retained between an inbound erpc spawn request and
    /// erly's synchronous accept/refuse reply callback.
    pending_spawn_peers: HashMap<Ref, NodeName>,
    /// The authoritative-read query channel, or `None` for a push-only host.
    ///
    /// `Some` for a host (global) that needs an authoritative
    /// `is_process_alive` / `whereis` for an arbitrary pid/name mid-turn: those
    /// ops round-trip a [`SubstrateQuery`] to the scheduler drain and block on
    /// the reply, reading the live process authority instead of the `own_names`
    /// snapshot. With `None`, `whereis` uses `own_names`, arbitrary liveness is
    /// conservatively true, and typed introspection returns empty values. See
    /// [`SubstrateQuery`].
    query_tx: Option<Sender<SubstrateQuery>>,
}

#[derive(Clone)]
enum HostEffectLane {
    Trusted(HostOpSender),
    Resident(ResidentHostEffects),
}

/// One selected hosted-exit callback reason with its completion terminal.
///
/// Taking the reason transfers only the callback's immutable owner. This guard
/// retains the rootless completion capability, so cancellation or unwinding
/// after the scheduler acknowledges preparation still releases the parked
/// owner-exit transaction exactly once.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct SelectedHostedExitReady {
    reason: Option<dreamvm_term::OwnedTerm>,
    lane: Option<HostEffectLane>,
    pid: DreamPid,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedHostedExitReady {
    /// Take the exact callback reason while retaining the completion terminal.
    ///
    /// # Panics
    ///
    /// Panics if the callback reason was already taken.
    pub fn take_reason(&mut self) -> dreamvm_term::OwnedTerm {
        self.reason
            .take()
            .expect("one hosted-exit callback takes its reason once")
    }

    /// Publish the completion terminal after the callback returns.
    ///
    /// # Errors
    ///
    /// Returns [`SubstrateError::ChannelClosed`] when the scheduler has
    /// stopped. The terminal is consumed in either case.
    pub fn complete(mut self) -> Result<(), SubstrateError> {
        self.publish_completion()
    }

    fn publish_completion(&mut self) -> Result<(), SubstrateError> {
        let Some(lane) = self.lane.take() else {
            return Ok(());
        };
        lane.send(HostOp::CompleteHostedExitOwned {
            pid: self.pid.clone(),
        })
        .map_err(|_| SubstrateError::ChannelClosed)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for SelectedHostedExitReady {
    fn drop(&mut self) {
        let _ = self.publish_completion();
    }
}

impl HostEffectLane {
    fn send(&self, op: HostOp) -> Result<(), HostOpSendError> {
        match self {
            Self::Trusted(sender) => sender.send(op),
            Self::Resident(sender) => sender.send_substrate_op(op),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn send_reply_source(
        &self,
        subject: DreamPid,
        target: dreamvm_messaging::runtime::ReplyTarget,
        source: dreamvm_messaging::SelectedNodeReplySource,
    ) -> Result<
        (),
        (
            dreamvm_messaging::runtime::ReplyTarget,
            dreamvm_messaging::SelectedNodeReplySource,
        ),
    > {
        match self {
            Self::Trusted(sender) => sender.send_selected_reply_source(subject, target, source),
            Self::Resident(sender) if sender.pid() == &subject => sender
                .send_recover(ResidentHostOp::ReplySource { target, source })
                .map_err(|rejected| {
                    let rejected = rejected.into_op();
                    let ResidentHostOp::ReplySource { target, source } = rejected else {
                        unreachable!("the selected reply lane returns its exact source")
                    };
                    (target, source)
                }),
            Self::Resident(_) => Err((target, source)),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn send_host_source(
        &self,
        subject: DreamPid,
        dest: SendDest,
        source: SelectedHostSendSource,
    ) -> Result<(), SelectedHostSendSource> {
        match self {
            Self::Trusted(sender) => sender.send_selected_host_source(subject, dest, source),
            Self::Resident(sender) if sender.pid() == &subject => {
                sender.send_selected_host_source(dest, source)
            }
            Self::Resident(_) => Err(source),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn send_exit_source(
        &self,
        subject: DreamPid,
        to: DreamPid,
        source: SelectedHostSendSource,
        ack: Option<ProcessEffectAck>,
    ) -> Result<(), SelectedHostSendSource> {
        match self {
            Self::Trusted(sender) => sender.send_selected_exit_source(subject, to, source, ack),
            Self::Resident(sender) if sender.pid() == &subject => {
                sender.send_selected_exit_source(to, source, ack)
            }
            Self::Resident(_) => {
                if let Some(ack) = ack {
                    ack.complete(Err(ProcessEffectError::ProcessGone));
                }
                Err(source)
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn send_native_exit_source(
        &self,
        subject: DreamPid,
        source: SelectedNativeExitSource,
    ) -> Result<(), SelectedNativeExitSource> {
        match self {
            Self::Trusted(sender) => sender.send_selected_native_exit_source(subject, source),
            Self::Resident(sender) if sender.pid() == &subject => {
                sender.send_selected_native_exit_source(source)
            }
            Self::Resident(_) => Err(source),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn send_hosted_exit_source(
        &self,
        subject: DreamPid,
        source: SelectedHostedExitSource,
        ack: Option<SelectedHostedExitAck>,
    ) -> Result<(), SelectedHostedExitSource> {
        match self {
            Self::Trusted(sender) => sender.send_selected_hosted_exit_source(subject, source, ack),
            Self::Resident(sender) if sender.pid() == &subject => {
                sender.send_selected_hosted_exit_source(source, ack)
            }
            Self::Resident(_) => {
                if let Some(ack) = ack {
                    ack.complete(SelectedHostedExitBuildOutcome::Rejected);
                }
                Err(source)
            }
        }
    }
}

/// Opaque mailbox token returned for a native host process.
///
/// The real mailbox lives in the scheduler-owned resident Store. The host
/// runtime installs the matching native process driver and forwards messages;
/// erly host code only needs an associated mailbox value to retain.
#[derive(Debug)]
pub struct HostMailbox {
    reservation: Option<FreshPidReservation>,
}

impl HostMailbox {
    fn reserved(reservation: FreshPidReservation) -> Self {
        Self {
            reservation: Some(reservation),
        }
    }

    /// Build a mailbox marker for a host process already resident in DREAM.
    #[doc(hidden)]
    #[must_use]
    pub const fn resident() -> Self {
        Self { reservation: None }
    }

    /// Take the joined fresh-PID reservation carried by this mailbox.
    #[doc(hidden)]
    #[must_use]
    pub fn take_fresh_pid_reservation(&mut self) -> Option<FreshPidReservation> {
        self.reservation.take()
    }
}

impl Default for HostMailbox {
    fn default() -> Self {
        Self::resident()
    }
}

impl DreamSubstrateTx {
    /// Borrow the VM identity domain used to classify source-erased protocol
    /// values at adapter boundaries.
    #[doc(hidden)]
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    /// Build a push-only substrate handle around the scheduler's `HostOp`
    /// channel, the node pid generator, and the shared atom table.
    ///
    /// `whereis` can resolve names registered through this handle. Arbitrary
    /// liveness is conservatively reported as alive, and introspection reads
    /// return empty values. Use [`Self::with_query`] when behavior depends on
    /// authoritative VM state.
    pub fn new(tx: HostOpSender, pid_gen: Arc<PidGenerator>, atom_table: Arc<AtomTable>) -> Self {
        let identity_domain = tx.identity_domain().clone();
        let pid_directory = tx.pid_directory_handle();
        #[cfg(feature = "term-heap-kernel-migration")]
        let _ = atom_table;
        Self {
            tx: HostEffectLane::Trusted(tx),
            pid_gen,
            pid_directory,
            resident_spawn_restricted: false,
            identity_domain,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            atom_table,
            own_names: Mutex::new(HashMap::new()),
            self_pid: Mutex::new(None),
            resident_bootstrap_pid: Mutex::new(None),
            controlled_exits: Mutex::new(HashMap::new()),
            pending_spawn_peers: HashMap::new(),
            query_tx: None,
        }
    }

    /// Build a substrate handle for a host process that was installed outside
    /// [`NodeSubstrate::spawn_local`].
    ///
    /// Most erly hosts let the substrate mint their pid and therefore record
    /// it during `spawn_local`. DREAM's supervisor bridge installs its Rust
    /// process directly in the scheduler first, so it supplies that existing
    /// provenance-bearing pid here without erasing and reclassifying it.
    /// Outbound send and exit effects then carry the real sender.
    pub fn with_self_pid(
        tx: HostOpSender,
        pid_gen: Arc<PidGenerator>,
        atom_table: Arc<AtomTable>,
        self_pid: DreamPid,
    ) -> Self {
        let substrate = Self::new(tx, pid_gen, atom_table);
        substrate.record_self_pid(&self_pid);
        substrate
    }

    /// Build a substrate for a resident host whose generic constructor will
    /// immediately call `spawn_local` or `spawn_local_named` for that same host.
    ///
    /// The next process-spawn operation returns `self_pid` with an empty mailbox
    /// marker instead of minting and reserving a second process identity. Later
    /// child spawns use the joined PID directory normally.
    #[doc(hidden)]
    pub fn with_resident_bootstrap_pid(
        tx: HostOpSender,
        pid_gen: Arc<PidGenerator>,
        atom_table: Arc<AtomTable>,
        self_pid: DreamPid,
    ) -> Self {
        let substrate = Self::with_self_pid(tx, pid_gen, atom_table, self_pid.clone());
        *substrate
            .resident_bootstrap_pid
            .lock()
            .expect("resident_bootstrap_pid mutex poisoned") = Some(self_pid);
        substrate
    }

    /// Build a substrate handle wired to the authoritative-read query channel.
    ///
    /// Identical to [`Self::new`] plus a [`SubstrateQuery`] sender: the
    /// `is_process_alive`, `whereis`, and typed introspection operations
    /// round-trip a query to the scheduler drain and block on the reply, reading
    /// scheduler-owned VM state instead of the `own_names` snapshot. The global
    /// host uses this so
    /// `global:where/1`'s liveness gate sees an authoritative answer for an
    /// arbitrary registered pid (one a snapshot of the host's own names cannot
    /// give). The scheduler holds the matching receiver and answers it in its
    /// `drain_substrate_queries` step.
    pub fn with_query(
        tx: HostOpSender,
        query_tx: Sender<SubstrateQuery>,
        pid_gen: Arc<PidGenerator>,
        atom_table: Arc<AtomTable>,
    ) -> Self {
        let identity_domain = tx.identity_domain().clone();
        let pid_directory = tx.pid_directory_handle();
        #[cfg(feature = "term-heap-kernel-migration")]
        let _ = atom_table;
        Self {
            tx: HostEffectLane::Trusted(tx),
            pid_gen,
            pid_directory,
            resident_spawn_restricted: false,
            identity_domain,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            atom_table,
            own_names: Mutex::new(HashMap::new()),
            self_pid: Mutex::new(None),
            resident_bootstrap_pid: Mutex::new(None),
            controlled_exits: Mutex::new(HashMap::new()),
            pending_spawn_peers: HashMap::new(),
            query_tx: Some(query_tx),
        }
    }

    /// Build an authoritative-read substrate handle for an already-installed
    /// host process.
    ///
    /// This combines [`Self::with_query`] with [`Self::with_self_pid`]:
    /// scheduler-owned reads use `query_tx`, while outbound send and reply
    /// effects carry the resident host process as their sender.
    pub fn with_query_and_self_pid(
        tx: HostOpSender,
        query_tx: Sender<SubstrateQuery>,
        pid_gen: Arc<PidGenerator>,
        atom_table: Arc<AtomTable>,
        self_pid: DreamPid,
    ) -> Self {
        let mut substrate = Self::with_self_pid(tx, pid_gen, atom_table, self_pid);
        substrate.query_tx = Some(query_tx);
        substrate
    }

    /// Build a push-only substrate bound to one exact resident generation.
    ///
    /// Registration and arbitrary local teardown are absent from this lane,
    /// and every effect fails closed after the retained generation stops being
    /// current.
    #[doc(hidden)]
    pub fn with_resident(
        effects: ResidentHostEffects,
        pid_gen: Arc<PidGenerator>,
        atom_table: Arc<AtomTable>,
    ) -> Self {
        let identity_domain = effects.identity_domain().clone();
        let self_pid = effects.pid().clone();
        #[cfg(feature = "term-heap-kernel-migration")]
        let _ = atom_table;
        Self {
            tx: HostEffectLane::Resident(effects),
            pid_gen,
            pid_directory: None,
            resident_spawn_restricted: true,
            identity_domain,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            atom_table,
            own_names: Mutex::new(HashMap::new()),
            self_pid: Mutex::new(Some(self_pid)),
            resident_bootstrap_pid: Mutex::new(None),
            controlled_exits: Mutex::new(HashMap::new()),
            pending_spawn_peers: HashMap::new(),
            query_tx: None,
        }
    }

    /// Build an authoritative-read substrate bound to one exact resident.
    #[doc(hidden)]
    pub fn with_query_and_resident(
        effects: ResidentHostEffects,
        query_tx: Sender<SubstrateQuery>,
        pid_gen: Arc<PidGenerator>,
        atom_table: Arc<AtomTable>,
    ) -> Self {
        let mut substrate = Self::with_resident(effects, pid_gen, atom_table);
        substrate.query_tx = Some(query_tx);
        substrate
    }

    /// Retain the distribution peer that carried one erpc spawn request.
    ///
    /// The erly host's reply callback carries the semantic requester and
    /// request reference, but neither is transport authority. The host-runtime
    /// adapter records the admitted connection here immediately before
    /// dispatch and removes any unconsumed entry after dispatch returns.
    #[doc(hidden)]
    pub fn remember_spawn_request_peer(&mut self, request_ref: Ref, peer_node: NodeName) {
        self.pending_spawn_peers.insert(request_ref, peer_node);
    }

    /// Drop an unconsumed carrying-peer entry after dispatch fails or the
    /// connection that admitted it is pruned.
    #[doc(hidden)]
    pub fn forget_spawn_request_peer(&mut self, request_ref: &Ref) {
        self.pending_spawn_peers.remove(request_ref);
    }

    /// Route exit requests for `pid` through a composite native host.
    ///
    /// The supervisor bridge uses this for nested supervisors so a parent
    /// cannot publish the nested supervisor's DOWN before its descendants have
    /// been released.
    ///
    /// # Panics
    ///
    /// Panics if the internal `controlled_exits` mutex is poisoned, i.e.
    /// another thread holding it panicked earlier. This method never
    /// panics while holding the lock itself.
    pub fn register_controlled_exit(&self, pid: Pid, control: Arc<dyn HostExitControl>) {
        let pid = self.import_source_erased_pid(pid);
        self.controlled_exits
            .lock()
            .expect("controlled_exits mutex poisoned")
            .insert(pid, control);
    }

    /// Remove a composite exit route after the process's DOWN is observed.
    ///
    /// # Panics
    ///
    /// Panics if the internal `controlled_exits` mutex is poisoned, i.e.
    /// another thread holding it panicked earlier. This method never
    /// panics while holding the lock itself.
    pub fn unregister_controlled_exit(&self, pid: &Pid) {
        let pid = self.import_source_erased_pid(pid.clone());
        self.controlled_exits
            .lock()
            .expect("controlled_exits mutex poisoned")
            .remove(&pid);
    }

    /// Record the host's self-pid when it is still unbound, for outbound
    /// [`HostOp::Send`] and [`HostOp::Reply`] effects. Idempotent on repeat:
    /// scheduler-installed hosts retain their explicitly bound pid, while
    /// substrate-created hosts retain their first spawn; later child spawns do
    /// not reassign it.
    fn record_self_pid(&self, pid: &DreamPid) {
        let mut slot = self.self_pid.lock().expect("self_pid mutex poisoned");
        if slot.is_none() {
            *slot = Some(pid.clone());
        }
    }

    /// The sender for an outbound host effect: the host's recorded self-pid,
    /// or a node-local sentinel if the host has not spawned yet.
    fn send_from(&self) -> DreamPid {
        self.self_pid
            .lock()
            .expect("self_pid mutex poisoned")
            .clone()
            .unwrap_or_else(|| {
                self.identity_domain
                    .mint_pid(0, 0)
                    .expect("a live substrate mints its local sentinel")
            })
    }

    /// Reconstitute a canonical identity at this deliberately source-erased,
    /// trusted host seam. Exact current-node values regain local provenance;
    /// every other value remains external.
    fn import_source_erased_pid(&self, pid: Pid) -> DreamPid {
        self.identity_domain
            .classify_pid(pid, None)
            .expect("a trusted source-erased substrate pid must satisfy DREAM identity bounds")
    }

    /// Reconstitute a reference returned through the source-erased erly seam.
    fn import_source_erased_ref(&self, reference: Ref) -> DreamRef {
        self.identity_domain.classify_ref(reference, None).expect(
            "a trusted source-erased substrate reference must satisfy DREAM identity bounds",
        )
    }

    fn mint_host_pid(&self) -> Result<DreamPid, SubstrateError> {
        let number = self.pid_gen.next();
        self.identity_domain
            .mint_pid(number.id, number.serial)
            .map_err(|error| match error {
                VmIdentityError::Terminal => SubstrateError::ChannelClosed,
                other => {
                    panic!("the shared pid generator produced an invalid host pid: {other}")
                }
            })
    }

    fn reserve_host_pid(&self) -> Result<(DreamPid, HostMailbox), SubstrateError> {
        if let Some(pid) = self
            .resident_bootstrap_pid
            .lock()
            .expect("resident_bootstrap_pid mutex poisoned")
            .take()
        {
            return Ok((pid, HostMailbox::resident()));
        }
        if self.resident_spawn_restricted {
            return Err(SubstrateError::ResidentSpawnRequiresAdmission);
        }
        let Some(directory) = &self.pid_directory else {
            return self
                .mint_host_pid()
                .map(|pid| (pid, HostMailbox::resident()));
        };
        let reservation = directory
            .reserve_fresh()
            .map_err(|_| SubstrateError::ProcessLimitReached)?;
        let pid = reservation.pid().clone();
        Ok((pid, HostMailbox::reserved(reservation)))
    }

    /// Queue a [`HostOp`] for the scheduler drain, mapping a closed channel to
    /// [`SubstrateError::ChannelClosed`].
    fn push(&self, op: HostOp) -> Result<(), SubstrateError> {
        self.tx.send(op).map_err(|_| SubstrateError::ChannelClosed)
    }

    /// Compile and queue one selected semantic send without constructing a
    /// DREAM term away from the sender's resident scope.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn push_selected_send(&self, dest: SendDest, message: &EtfTerm) -> Result<(), SubstrateError> {
        let source = SelectedHostSendSource::from_etf(message, &self.identity_domain)
            .map_err(|error| SubstrateError::TermConversion(error.to_string()))?;
        self.tx
            .send_host_source(self.send_from(), dest, source)
            .map_err(|source| {
                drop(source);
                SubstrateError::ChannelClosed
            })
    }

    /// Reply to a parsed gen_call capability with an already encoded DREAM
    /// term, preserving its complete reply tag and alias route.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn reply_term(
        &mut self,
        reply_to: ReplyTo,
        reply: DreamTerm,
    ) -> Result<(), SubstrateError> {
        let (target, msg) = dreamvm_messaging::runtime::into_unscoped_reply_term(reply_to, reply)
            .map_err(|error| SubstrateError::TermConversion(error.to_string()))?;
        let msg = transfer_off_heap_term_to_vm(OffHeapTerm::detach(&msg), &self.identity_domain)?;
        if let Some(pid) = target.as_pid() {
            let pid = pid.clone();
            return if pid.local_parts(&self.identity_domain).is_some() {
                self.push(HostOp::Reply {
                    from: self.send_from(),
                    to: pid,
                    msg,
                })
            } else {
                self.push(HostOp::Send {
                    from: self.send_from(),
                    dest: SendDest::RemotePid(pid),
                    msg,
                })
            };
        }
        if let Some(alias) = target.as_reference() {
            let alias_ref = alias.clone();
            let dest = if alias_ref.local_parts(&self.identity_domain).is_some() {
                SendDest::LocalAliasRef { alias_ref }
            } else {
                SendDest::AliasRef { alias_ref }
            };
            return self.push(HostOp::Send {
                from: self.send_from(),
                dest,
                msg,
            });
        }
        Err(SubstrateError::TermConversion(
            "gen_call reply target was neither a pid nor an alias".to_owned(),
        ))
    }

    /// Seal and enqueue one selected resident reply without constructing a
    /// DREAM term off-slot.
    #[doc(hidden)]
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn reply_term<T: dreamvm_messaging::runtime::Encode + Send + 'static>(
        &mut self,
        reply_to: ReplyTo,
        reply: T,
    ) -> Result<(), SelectedSubstrateReplyFailure<T>> {
        let (target, source) =
            dreamvm_messaging::runtime::into_unscoped_node_reply_source(reply_to, reply)
                .map_err(SelectedSubstrateReplyFailure::Prepare)?;
        self.tx
            .send_reply_source(self.send_from(), target, source)
            .map_err(|(target, source)| SelectedSubstrateReplyFailure::Submit { target, source })
    }

    /// Queue one raw-facade ETF reply through the selected semantic send
    /// transaction without rebuilding a DREAM term on the host task.
    #[doc(hidden)]
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn reply_etf(&mut self, reply_to: ReplyTo, reply: EtfTerm) -> Result<(), SubstrateError> {
        let (target, reply_tag) = reply_to.into_unscoped_etf_parts().map_err(|capability| {
            drop(capability);
            SubstrateError::TermConversion("raw ETF reply capability was VM-scoped".to_owned())
        })?;
        let reply_tag = dreamvm_etf::owned_to_etf(reply_tag)
            .map_err(|error| SubstrateError::TermConversion(error.to_string()))?;
        let message = EtfTerm::Tuple(vec![reply_tag, reply]);
        let dest = match target {
            dreamvm_messaging::runtime::ReplyTarget::Pid(pid)
                if pid.local_parts(&self.identity_domain).is_some() =>
            {
                SendDest::LocalPid(pid)
            }
            dreamvm_messaging::runtime::ReplyTarget::Pid(pid) => SendDest::RemotePid(pid),
            dreamvm_messaging::runtime::ReplyTarget::Alias(alias_ref)
                if alias_ref.local_parts(&self.identity_domain).is_some() =>
            {
                SendDest::LocalAliasRef { alias_ref }
            }
            dreamvm_messaging::runtime::ReplyTarget::Alias(alias_ref) => {
                SendDest::AliasRef { alias_ref }
            }
        };
        self.push_selected_send(dest, &message)
    }

    /// Exit a process with an already encoded DREAM reason.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn exit_term(&mut self, to: Pid, reason: DreamTerm) -> Result<(), SubstrateError> {
        let to = self.import_source_erased_pid(to);
        let reason =
            transfer_off_heap_term_to_vm(OffHeapTerm::detach(&reason), &self.identity_domain)?;
        self.push(HostOp::Exit {
            from: self.send_from(),
            to,
            reason,
            ack: None,
        })
    }

    /// Inverse hosted-exit entry point retained until feature-tree removal.
    ///
    /// # Errors
    ///
    /// Returns [`SubstrateError::HostedExitUnavailable`].
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn begin_hosted_exit(&mut self, _pid: Pid, _reason: DreamTerm) -> Result<(), SubstrateError> {
        Err(SubstrateError::HostedExitUnavailable)
    }

    /// Inverse ETF hosted-exit entry point retained until feature-tree removal.
    ///
    /// # Errors
    ///
    /// Returns [`SubstrateError::HostedExitUnavailable`].
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn begin_hosted_exit_etf(
        &mut self,
        _pid: Pid,
        _reason: EtfTerm,
    ) -> Result<(), SubstrateError> {
        Err(SubstrateError::HostedExitUnavailable)
    }

    /// Selected ETF-boundary hosted exit without constructing a DREAM term on
    /// the callback task.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn begin_hosted_exit_etf(
        &mut self,
        pid: Pid,
        reason: EtfTerm,
    ) -> Result<(), SubstrateError> {
        let pid = self.import_source_erased_pid(pid);
        let source = SelectedHostedExitSource::from_etf(&reason, &self.identity_domain)
            .map_err(|error| SubstrateError::TermConversion(error.to_string()))?;
        self.tx
            .send_hosted_exit_source(pid, source, None)
            .map_err(|source| {
                drop(source);
                SubstrateError::ChannelClosed
            })
    }

    /// Begin a selected hosted exit with the typed callback's exact owner.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn begin_hosted_exit_owned(
        &mut self,
        pid: Pid,
        reason: dreamvm_term::OwnedTerm,
    ) -> Result<(), SubstrateError> {
        let pid = self.import_source_erased_pid(pid);
        let source = SelectedHostedExitSource::from_owned(reason);
        self.tx
            .send_hosted_exit_source(pid, source, None)
            .map_err(|source| {
                drop(source);
                SubstrateError::ChannelClosed
            })
    }

    /// Build and park one typed selected hosted-exit reason, returning the
    /// exact canonical owner used by the termination callback.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub async fn begin_hosted_exit_typed<T>(
        &mut self,
        pid: Pid,
        reason: T,
    ) -> Result<SelectedHostedExitReady, SubstrateError>
    where
        T: dreamvm_messaging::runtime::Encode + Send + 'static,
    {
        let pid = self.import_source_erased_pid(pid);
        let source = SelectedHostedExitSource::from_typed(reason);
        let (ack, reply) = SelectedHostedExitAck::channel();
        self.tx
            .send_hosted_exit_source(pid.clone(), source, Some(ack))
            .map_err(|source| {
                drop(source);
                SubstrateError::ChannelClosed
            })?;
        match reply.await {
            Ok(SelectedHostedExitBuildOutcome::Ready(reason)) => Ok(SelectedHostedExitReady {
                reason: Some(reason),
                lane: Some(self.tx.clone()),
                pid,
            }),
            Ok(SelectedHostedExitBuildOutcome::Rejected) | Err(_) => {
                Err(SubstrateError::ChannelClosed)
            }
        }
    }

    /// Inverse hosted-exit completion retained until feature-tree removal.
    ///
    /// # Errors
    ///
    /// Returns [`SubstrateError::HostedExitUnavailable`].
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn complete_hosted_exit(
        &mut self,
        _pid: Pid,
        _reason: DreamTerm,
    ) -> Result<(), SubstrateError> {
        Err(SubstrateError::HostedExitUnavailable)
    }

    /// Complete a selected hosted exit after consuming its callback-owned
    /// reason at the host task.
    ///
    /// The scheduler retains the complete prepared owner-exit transaction, so
    /// this operation is only the ordered rootless completion fence.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn complete_hosted_exit_owned(&mut self, pid: Pid) -> Result<(), SubstrateError> {
        let pid = self.import_source_erased_pid(pid);
        self.push(HostOp::CompleteHostedExitOwned { pid })
    }

    /// Inverse ETF completion retained until feature-tree removal.
    ///
    /// # Errors
    ///
    /// Returns [`SubstrateError::HostedExitUnavailable`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[doc(hidden)]
    pub fn complete_hosted_exit_etf(
        &mut self,
        _pid: Pid,
        _reason: EtfTerm,
    ) -> Result<(), SubstrateError> {
        Err(SubstrateError::HostedExitUnavailable)
    }

    fn wait_for_timer(
        reply: std::sync::mpsc::Receiver<SubstrateTimerOutcome>,
    ) -> Result<SubstrateTimerOutcome, SubstrateError> {
        let receive = || reply.recv().map_err(|_| SubstrateError::ChannelClosed);
        match tokio::runtime::Handle::try_current() {
            Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                // NodeSubstrate is synchronous, but its erly hosts normally run
                // in Tokio tasks. Tell the multithreaded executor this task is
                // blocking so another worker can continue polling host work.
                tokio::task::block_in_place(receive)
            }
            // A plain host thread blocks here directly. A borrowed current-thread
            // Tokio runtime cannot use block_in_place, but the scheduler that
            // completes this reply runs on a separate OS thread and needs no
            // Tokio progress, so the acknowledgement cannot deadlock.
            _ => receive(),
        }
    }

    /// Convert an `erly_etf::Term` into a VM-bound `dreamvm_term::Term`,
    /// interning atoms into the shared node table and recovering exact-current
    /// identities anywhere in the term tree.
    ///
    /// The erly trait erases the source provenance of canonical pid, port, and
    /// reference values. Re-entering through the VM domain here restores local
    /// authority only for the exact current node incarnation; stale and foreign
    /// identities remain external.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn to_dream(&self, term: &EtfTerm) -> Result<DreamTerm, SubstrateError> {
        etf_to_dream_in_domain(term, &self.atom_table, &self.identity_domain, None)
            .map_err(|e| SubstrateError::TermConversion(e.to_string()))
    }

    /// Build the `'$gen_call'` wire reply term for a decoded tag.
    ///
    /// Matches OTP `gen.erl:240-282` and erly's own `reply_gen_call` byte for
    /// byte:
    ///
    /// - [`GenCallTag::Mref`] -> `{Mref, Reply}` (a bare reference as the first
    ///   tuple element), matching the local caller's `receive {Mref, Reply}`.
    /// - [`GenCallTag::Alias`] -> `{Tag, Reply}`, preserving the complete
    ///   received alias tag. Ordinary calls use `[alias | AliasRef]`;
    ///   `gen_server:multi_call/4` uses
    ///   `[[alias | AliasRef] | MonitorRef]`.
    ///
    /// The built term is identical whether the caller is local or remote; only
    /// the *delivery* differs (see [`Self::reply_gen_call`]): a local caller
    /// gets a direct mailbox enqueue, a remote caller gets the same term routed
    /// back over dist. The tag is preserved verbatim because OTP callers
    /// pattern-match the complete term, including `multi_call`'s outer monitor.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn build_gen_reply(
        &self,
        tag: &GenCallTag,
        reply: DreamTerm,
    ) -> Result<DreamTerm, SubstrateError> {
        let tag = match tag {
            GenCallTag::Mref(mref) => DreamTerm::reference(DreamRef::external(mref.clone())),
            GenCallTag::Alias { reply_tag, .. } => self.to_dream(reply_tag)?,
        };
        Ok(DreamTerm::tuple(vec![tag, reply]))
    }

    // --- typed off-VM introspection reads --------------------------------
    //
    // Direct, typed reads of the BEAM side from off-VM Rust with no eval hop.
    // Each is a stated `SubstrateQuery` round-trip to the scheduler drain (an
    // off-VM caller is not on the scheduler thread, so it cannot read the
    // authoritative ProcessState or resident Store in place). They require the
    // authoritative-read channel
    // (`Self::with_query`); a push-only host (no channel) safe-degrades to an
    // empty / `None` result. The on-scheduler counterpart of each is a direct
    // read on `dreamvm_bif_traits::Env`.

    /// The node-global registered names (`erlang:registered/0`).
    pub fn registered(&self) -> Vec<Atom> {
        match &self.query_tx {
            Some(tx) => query::query_registered(tx),
            None => Vec::new(),
        }
    }

    /// The currently connected nodes (`erlang:nodes/0`).
    pub fn nodes(&self) -> Vec<erly_symbols::NodeName> {
        match &self.query_tx {
            Some(tx) => query::query_nodes(tx),
            None => Vec::new(),
        }
    }

    /// A typed `process_info`-shaped summary of `pid`, or `None` if it is not
    /// live (or no authoritative channel is wired).
    pub fn process_summary(&self, pid: &Pid) -> Option<dreamvm_bif_traits::ProcessSummary> {
        let pid = self.identity_domain.classify_pid(pid.clone(), None).ok()?;
        match &self.query_tx {
            Some(tx) => query::query_process_summary(tx, &pid),
            None => None,
        }
    }

    /// Node-wide process-tier memory aggregates.
    pub fn memory(&self) -> dreamvm_bif_traits::MemoryStats {
        match &self.query_tx {
            Some(tx) => query::query_memory(tx),
            None => dreamvm_bif_traits::MemoryStats {
                process_count: 0,
                total_heap_words: 0,
                total_message_queue_len: 0,
            },
        }
    }
}

impl NodeSubstrate for DreamSubstrateTx {
    type Mailbox = HostMailbox;
    type Error = SubstrateError;

    fn local_pid(&mut self) -> Pid {
        let number = self.pid_gen.next();
        self.identity_domain
            .mint_pid(number.id, number.serial)
            .expect("a live substrate mints a valid pid")
            .to_erly()
    }

    fn local_ref(&mut self) -> Ref {
        let counter = next_ref_counter();
        let words = ref_counter_words(counter);
        self.identity_domain
            .mint_ref(words)
            .expect("a live substrate mints a valid ordinary reference")
            .to_erly()
    }

    fn spawn_local(&mut self, _options: SpawnOptions) -> Result<(Pid, Self::Mailbox), Self::Error> {
        let (pid, mailbox) = self.reserve_host_pid()?;
        // The host's first spawn is its own self-pid; record it for the
        // HostOp::Send needs the native host's real distribution origin.
        self.record_self_pid(&pid);
        Ok((pid.to_erly(), mailbox))
    }

    fn spawn_local_named(
        &mut self,
        name: Atom,
        _options: SpawnOptions,
    ) -> Result<(Pid, Self::Mailbox), Self::Error> {
        let (pid, mailbox) = self.reserve_host_pid()?;
        // The host's first spawn is its own self-pid; record it for the
        // HostOp::Send needs the native host's real distribution origin.
        self.record_self_pid(&pid);
        // Record the name locally so push-only whereis answers it, and queue
        // the authoritative table binding for the scheduler drain.
        self.own_names
            .lock()
            .expect("own_names mutex poisoned")
            .insert(name.clone(), pid.clone());
        self.push(HostOp::Register {
            name,
            pid: pid.clone(),
        })?;
        Ok((pid.to_erly(), mailbox))
    }

    fn terminate_local(&mut self, pid: &Pid) {
        let pid = self.import_source_erased_pid(pid.clone());
        // Drop any name this pid held from the snapshot, then queue the
        // table-side teardown. Infallible per the trait: a closed channel on
        // shutdown is a no-op (nothing left to reclaim).
        self.own_names
            .lock()
            .expect("own_names mutex poisoned")
            .retain(|_, retained| retained != &pid);
        // The trait-driven teardown is an orderly shutdown: `None` reason -> a
        // clean `Normal` exit. The abnormal `{rust_panic, Msg}` exit-to-peers
        // path is minted by the host-runtime supervisor's watcher, not
        // here.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _ = self.push(HostOp::TerminateLocal { pid, reason: None });
        #[cfg(feature = "term-heap-kernel-migration")]
        if let Err(source) = self
            .tx
            .send_native_exit_source(pid, SelectedNativeExitSource::normal())
        {
            let _ = source.retire_with_incident();
        }
    }

    fn send(&mut self, target: SendTarget, message: EtfTerm) -> Result<(), Self::Error> {
        let dest = match target {
            SendTarget::LocalPid(pid) => SendDest::LocalPid(self.import_source_erased_pid(pid)),
            SendTarget::LocalName(name) => SendDest::LocalName(name),
            SendTarget::RemotePid(pid) => SendDest::RemotePid(DreamPid::external(pid)),
            SendTarget::RemoteName { node, name } => SendDest::RemoteName { node, name },
            SendTarget::AliasRef {
                peer_node: _,
                alias_ref,
            } => {
                let alias_ref = self.import_source_erased_ref(alias_ref);
                if alias_ref.local_parts(&self.identity_domain).is_some() {
                    SendDest::LocalAliasRef { alias_ref }
                } else {
                    SendDest::AliasRef { alias_ref }
                }
            }
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            self.push_selected_send(dest, &message)
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let msg = self.to_dream(&message)?;
            // Carry the host's own pid as the distribution `From`
            // (the drain uses it for the remote send arms; local delivery
            // ignores it, because `!` carries no sender in the mailbox).
            self.push(HostOp::Send {
                from: self.send_from(),
                dest,
                msg: OffHeapTerm::detach(&msg),
            })
        }
    }

    fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, Self::Error> {
        // Mint the monitor ref here so the host has it synchronously; the
        // table-side bookkeeping is queued.
        let counter = next_ref_counter();
        let words = ref_counter_words(counter);
        let ref_ = self
            .identity_domain
            .mint_ref(words)
            .expect("a live substrate mints a valid monitor reference");
        let host_target = match target {
            MonitorTarget::Pid(pid) => HostMonitorTarget::Pid(self.import_source_erased_pid(pid)),
            MonitorTarget::Name(name) => HostMonitorTarget::Name(name),
        };
        self.push(HostOp::Monitor {
            from: self.import_source_erased_pid(from),
            target: host_target,
            ref_: ref_.clone(),
            deferred: false,
            ack: None,
        })?;
        Ok(ref_.to_erly())
    }

    fn demonitor(&mut self, from: Pid, ref_: Ref) -> Result<(), Self::Error> {
        self.push(HostOp::Demonitor {
            from: self.import_source_erased_pid(from),
            ref_: self.import_source_erased_ref(ref_),
            ack: None,
        })
    }

    fn link(&mut self, from: Pid, to: LinkTarget) -> Result<(), Self::Error> {
        let to = match to {
            LinkTarget::LocalPid(pid) => self.import_source_erased_pid(pid),
            LinkTarget::RemotePid(pid) => DreamPid::external(pid),
        };
        self.push(HostOp::Link {
            from: self.import_source_erased_pid(from),
            to,
            deferred: false,
            ack: None,
        })
    }

    fn unlink(&mut self, from: Pid, to: LinkTarget) -> Result<(), Self::Error> {
        let to = match to {
            LinkTarget::LocalPid(pid) => self.import_source_erased_pid(pid),
            LinkTarget::RemotePid(pid) => DreamPid::external(pid),
        };
        self.push(HostOp::Unlink {
            from: self.import_source_erased_pid(from),
            to,
            ack: None,
        })
    }

    fn exit(&mut self, to: Pid, reason: EtfTerm) -> Result<(), Self::Error> {
        let dream_to = self.import_source_erased_pid(to.clone());
        let control = self
            .controlled_exits
            .lock()
            .expect("controlled_exits mutex poisoned")
            .get(&dream_to)
            .cloned();
        if let Some(control) = control
            && control.request_exit(reason.clone())
        {
            return Ok(());
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let source = SelectedHostSendSource::from_etf(&reason, &self.identity_domain)
                .map_err(|error| SubstrateError::TermConversion(error.to_string()))?;
            self.tx
                .send_exit_source(self.send_from(), dream_to, source, None)
                .map_err(|source| {
                    drop(source);
                    SubstrateError::ChannelClosed
                })
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let reason = self.to_dream(&reason)?;
            self.push(HostOp::Exit {
                from: self.send_from(),
                to: dream_to,
                reason: OffHeapTerm::detach(&reason),
                ack: None,
            })
        }
    }

    fn register(&mut self, name: Atom, pid: Pid) -> Result<(), Self::Error> {
        let pid = self.import_source_erased_pid(pid);
        self.own_names
            .lock()
            .expect("own_names mutex poisoned")
            .insert(name.clone(), pid.clone());
        self.push(HostOp::Register { name, pid })
    }

    fn unregister(&mut self, name: Atom) -> Result<(), Self::Error> {
        self.own_names
            .lock()
            .expect("own_names mutex poisoned")
            .remove(&name);
        self.push(HostOp::Unregister { name })
    }

    fn whereis(&self, name: &Atom) -> Option<Pid> {
        // A host wired with the query channel
        // (global) round-trips to the scheduler drain so `whereis` sees names
        // outside this host's own snapshot. Sibling schedulers share one
        // node-global name registry, so the receiving scheduler does not affect
        // this answer. The snapshot-only path (file / code / io) answers from
        // `own_names`.
        if let Some(query_tx) = &self.query_tx {
            return query::query_whereis(query_tx, name).map(|pid| pid.to_erly());
        }
        self.own_names
            .lock()
            .expect("own_names mutex poisoned")
            .get(name)
            .map(DreamPid::to_erly)
    }

    fn is_process_alive(&self, pid: &Pid) -> bool {
        // A host wired with the query channel
        // (global) round-trips a `SubstrateQuery::IsProcessAlive` to the
        // scheduler drain and blocks on the reply, reading the live process
        // authority. This is `global:where/1`'s liveness gate
        // (`global.erl:2070-2082`): a name registered to a since-dead pid must
        // read as free, which the snapshot cannot detect.
        if let Some(query_tx) = &self.query_tx {
            // A non-local pid is the owning node's responsibility (the
            // `global:where/1` remote-pid contract); only a local pid is asked
            // of this table. Defer the local/remote split to the scheduler drain,
            // which returns `true` for a non-local pid -- keeping the routing in
            // one place.
            let pid = self.import_source_erased_pid(pid.clone());
            return query::query_is_process_alive(query_tx, &pid);
        }
        // Push-only fallback for hosts that never query arbitrary liveness:
        //
        // - A non-local pid: the owning node is authoritative for remote
        //   liveness, so the substrate does not claim it dead.
        // - A local pid: an authoritative read needs the scheduler-owned state
        //   the tokio side cannot hold; the conservative `true` is correct for a
        //   host that never gates on liveness.
        //
        // Both arms returning `true`, this is an unconditional `true` -- written
        // so without a dead branch.
        let _ = pid;
        true
    }

    fn is_local_pid(&self, pid: &Pid) -> bool {
        // `erly_substrate::Tx` source-erases identity authority. Re-enter
        // through the domain classifier so current-node bounds and marker
        // rules stay centralized rather than comparing visible wire fields.
        self.identity_domain
            .classify_pid(pid.clone(), None)
            .is_ok_and(|pid| pid.local_parts(&self.identity_domain).is_some())
    }

    fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: EtfTerm,
    ) -> Result<(), Self::Error> {
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let tag = match &envelope.tag {
                GenCallTag::Mref(reference) => EtfTerm::Reference(reference.clone()),
                GenCallTag::Alias { reply_tag, .. } => reply_tag.clone(),
            };
            let message = EtfTerm::Tuple(vec![tag, reply]);
            let dest = match &envelope.tag {
                GenCallTag::Alias { alias_ref, .. } => {
                    let alias_ref = self.import_source_erased_ref(alias_ref.clone());
                    if alias_ref.local_parts(&self.identity_domain).is_some() {
                        SendDest::LocalAliasRef { alias_ref }
                    } else {
                        SendDest::AliasRef { alias_ref }
                    }
                }
                GenCallTag::Mref(_) if self.is_local_pid(&envelope.from_pid) => {
                    SendDest::LocalPid(self.import_source_erased_pid(envelope.from_pid.clone()))
                }
                GenCallTag::Mref(_) => {
                    SendDest::RemotePid(DreamPid::external(envelope.from_pid.clone()))
                }
            };
            self.push_selected_send(dest, &message)
        }

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let reply = self.to_dream(&reply)?;
            let reply = self.build_gen_reply(&envelope.tag, reply)?;
            let msg =
                transfer_off_heap_term_to_vm(OffHeapTerm::detach(&reply), &self.identity_domain)?;

            // Route the reply the way OTP `gen:reply/2` does
            // (`lib/stdlib/src/gen.erl`), keyed on the tag shape, not on caller
            // locality:
            //
            //   reply({_To, [alias | Alias]}, R) -> Alias ! {Tag, R};   % alias tag
            //   reply({To,   Tag},           R) -> To ! {Tag, R}.       % bare Mref
            //
            // The alias arm sends to the alias ref regardless of whether the caller
            // is local or remote. A local alias reply must not shortcut to the caller
            // pid's mailbox: `[alias | Ref]` is the timeout-cancellable route, and
            // the alias registry's resolution (a live pid alias -> its owner; a
            // channel alias -> the off-VM caller's channel; an unregistered alias ->
            // silent drop) preserves OTP's deactivate-on-timeout behavior. A local
            // shortcut would deliver a late reply as mailbox garbage where OTP
            // drops it, and would bypass the channel-alias route used by off-VM
            // `Node::call`. The bare-Mref arm keeps its pid
            // delivery: a plain monitor-ref reply is a `To ! {Tag, R}` to the caller.
            match &envelope.tag {
                GenCallTag::Alias { alias_ref, .. } => {
                    let alias_ref = self.import_source_erased_ref(alias_ref.clone());
                    let dest = if alias_ref.local_parts(&self.identity_domain).is_some() {
                        // Local alias -> the local alias registry (pid / channel /
                        // drop), via `deliver_send_prio`.
                        SendDest::LocalAliasRef { alias_ref }
                    } else {
                        // Remote alias -> DOP_ALIAS_SEND to the Mref alias on the
                        // caller's node. `alias_ref.node()` names the peer the daemon
                        // dials.
                        SendDest::AliasRef { alias_ref }
                    };
                    self.push(HostOp::Send {
                        from: self.send_from(),
                        dest,
                        msg,
                    })
                }
                GenCallTag::Mref(_) => {
                    // Bare-Mref reply -> `To ! {Mref, Reply}`: a direct mailbox
                    // enqueue for a local caller (the in-scheduler `gen_server:call`
                    // shape), a DOP_SEND to the caller pid for a remote one.
                    if self.is_local_pid(&envelope.from_pid) {
                        let to = self.import_source_erased_pid(envelope.from_pid.clone());
                        self.push(HostOp::Reply {
                            from: self.send_from(),
                            to,
                            msg,
                        })
                    } else {
                        self.push(HostOp::Send {
                            from: self.send_from(),
                            dest: SendDest::RemotePid(DreamPid::external(
                                envelope.from_pid.clone(),
                            )),
                            msg,
                        })
                    }
                }
            }
        }
    }

    fn reply_spawn_request(
        &mut self,
        request_ref: &Ref,
        requester: &Pid,
        response: SpawnResponse,
    ) -> Result<(), Self::Error> {
        let Some(peer_node) = self.pending_spawn_peers.remove(request_ref) else {
            // The erly substrate contract makes replies infallible. An unknown
            // reference can be a duplicate reply or a request whose carrying
            // connection was pruned; either way there is no remaining
            // transport authority and therefore no effect to publish.
            return Ok(());
        };
        let response = match response {
            SpawnResponse::Accepted { pid } => SpawnReplyResponse::Accepted {
                pid: self.import_source_erased_pid(pid),
            },
            SpawnResponse::Refused { reason } => SpawnReplyResponse::Refused { reason },
        };
        self.push(HostOp::SpawnReply {
            peer_node,
            request_ref: DreamRef::external(request_ref.clone()),
            requester: DreamPid::external(requester.clone()),
            response,
        })
    }

    fn request_apply(
        &mut self,
        device: Pid,
        token: u64,
        module: Atom,
        function: Atom,
        args: Vec<EtfTerm>,
    ) -> Result<(), Self::Error> {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            // Convert the etf args to DREAM terms here (next to the host, off the
            // scheduler thread), as `send` converts its payload; the
            // drain then spawns the transient applier with no further conversion.
            let args = args
                .iter()
                .map(|arg| self.to_dream(arg).map(|term| OffHeapTerm::detach(&term)))
                .collect::<Result<Vec<_>, _>>()?;
            self.push(HostOp::ApplyMfa {
                device_pid: self.import_source_erased_pid(device),
                token,
                module,
                function,
                args,
            })
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let source =
                SelectedApplyMfaSource::from_etf(module, function, &args, &self.identity_domain)
                    .map_err(|error| SubstrateError::TermConversion(error.to_string()))?;
            self.push(HostOp::ApplyMfa {
                device_pid: self.import_source_erased_pid(device),
                token,
                source,
            })
        }
    }

    fn start_timer(
        &mut self,
        owner: Pid,
        dest: Pid,
        after_ms: u64,
        msg: EtfTerm,
        wrapped: bool,
    ) -> Result<Ref, TimerError<Self::Error>> {
        if !self.is_local_pid(&owner) {
            return Err(TimerError::Substrate(SubstrateError::InvalidTimerOwner));
        }
        if !self.is_local_pid(&dest) {
            return Err(TimerError::Substrate(
                SubstrateError::InvalidTimerDestination,
            ));
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let msg = OffHeapTerm::detach(&self.to_dream(&msg).map_err(TimerError::Substrate)?);
        #[cfg(feature = "term-heap-kernel-migration")]
        let msg = match &msg {
            EtfTerm::Atom(atom) => dreamvm_term::OwnedTerm::portable_atom(atom.clone()),
            EtfTerm::Nil => dreamvm_term::OwnedTerm::portable_nil(),
            EtfTerm::Integer(value) => dreamvm_term::OwnedTerm::portable_small(i64::from(*value))
                .map_err(|_| TimerError::Unsupported)?,
            _ => return Err(TimerError::Unsupported),
        };
        let (ack, reply) = SubstrateTimerAck::channel();
        self.push(HostOp::ArmSubstrateTimer {
            owner: self.import_source_erased_pid(owner),
            dest: self.import_source_erased_pid(dest),
            after_ms,
            msg,
            wrapped,
            ack,
        })
        .map_err(TimerError::Substrate)?;
        match Self::wait_for_timer(reply).map_err(TimerError::Substrate)? {
            SubstrateTimerOutcome::Armed(ref_) => Ok(ref_.to_erly()),
            SubstrateTimerOutcome::Cancelled(_) => {
                unreachable!("timer arm acknowledgement carried cancellation result")
            }
            SubstrateTimerOutcome::Rejected => Err(TimerError::Substrate(
                SubstrateError::InvalidTimerDestination,
            )),
        }
    }

    fn cancel_timer(
        &mut self,
        owner: Pid,
        r: &Ref,
    ) -> Result<Option<u64>, TimerError<Self::Error>> {
        if !self.is_local_pid(&owner) {
            return Err(TimerError::Substrate(SubstrateError::InvalidTimerOwner));
        }
        let (ack, reply) = SubstrateTimerAck::channel();
        self.push(HostOp::CancelSubstrateTimer {
            owner: self.import_source_erased_pid(owner),
            ref_: self.import_source_erased_ref(r.clone()),
            ack,
        })
        .map_err(TimerError::Substrate)?;
        match Self::wait_for_timer(reply).map_err(TimerError::Substrate)? {
            SubstrateTimerOutcome::Cancelled(remaining) => Ok(remaining),
            SubstrateTimerOutcome::Armed(_) => {
                unreachable!("timer cancellation acknowledgement carried armed ref")
            }
            SubstrateTimerOutcome::Rejected => {
                unreachable!("timer cancellation acknowledgement was rejected")
            }
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(feature = "term-heap-kernel-migration")]
pub use query::SchedulerBindingControlResult;
