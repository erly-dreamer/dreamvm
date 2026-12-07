//! Run untrusted or multi-tenant BEAM workloads inside capability-gated isolates and synchronous script sandboxes.
//!
//! **Stability: experimental.** Capability policies, quota fields, and bridge types may
//! change before 1.0.
//!
//! ## Synchronous script sandbox (`ScriptSandbox`)
//!
//! [`ScriptSandbox`](crate::sandbox::ScriptSandbox) evaluates pure or capability-gated `.beam` modules synchronously on the
//! calling Rust thread under the minimal `beam-core` feature profile (zero Tokio runtime, zero
//! background scheduler threads):
//!
//! ```no_run
//! use dreamvm::sandbox::{ScriptSandbox, SandboxSurface};
//!
//! let beam_bytes: &[u8] = &[]; // compiled `.beam` module bytes
//! let mut sandbox = ScriptSandbox::builder()
//!     .with_surface(SandboxSurface::PureScript)
//!     .with_beam_module(beam_bytes)
//!     .build()?;
//!
//! let result: i64 = sandbox.eval_call("pricing_rules", "discount", (100_i64, 15_i64), 50_000)?;
//! assert_eq!(result, 85);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! ## Capability-gated VM isolates (`VmIsolate`)
//!
//! A [`VmIsolate`](crate::sandbox::VmIsolate) configured with [`IsolateConfig`](crate::sandbox::IsolateConfig) runs multi-process
//! BEAM workloads under capability-gated isolation:
//! - **Immutable shared boot state:** multiple isolates share one [`PrevalidatedBootImage`](crate::sandbox::PrevalidatedBootImage)
//!   zero-copy via [`VmIsolate::from_snapshot`](crate::sandbox::VmIsolate::from_snapshot) while keeping private inline-cache tables and a
//!   bounded per-isolate atom delta.
//! - **Hard memory and CPU fuel bounds:** [`IsolateMemoryQuota`](crate::sandbox::IsolateMemoryQuota) bounds heap, off-heap
//!   binaries, ETS tables/bytes, live processes, and mailbox depth without aborting the
//!   host process, and [`IsolateFuelBudget`](crate::sandbox::IsolateFuelBudget) / [`IsolateSchedulerPool`](crate::sandbox::IsolateSchedulerPool) preempt execution at
//!   reduction boundaries ([`IsolateOutcome::FuelExhausted`](crate::sandbox::IsolateOutcome::FuelExhausted)).
//! - **Default-deny I/O realm:** [`VirtualIoRealm`](crate::sandbox::VirtualIoRealm) blocks host filesystem, network, OS
//!   subprocess ports, and dynamic NIF loading unless explicitly granted via [`VfsProvider`](crate::sandbox::VfsProvider),
//!   [`SocketProvider`](crate::sandbox::SocketProvider), [`PortCapability`](crate::sandbox::PortCapability), [`ClockEntropyProvider`](crate::sandbox::ClockEntropyProvider), and [`CodeLoadPolicy`](crate::sandbox::CodeLoadPolicy),
//!   recording structured CBOR events to an [`AuditSink`](crate::sandbox::AuditSink).
//! - **Cross-isolate value channels:** [`IsolateBridge`](crate::sandbox::IsolateBridge) transfers terms strictly by value
//!   between [`IsolateEndpoint`](crate::sandbox::IsolateEndpoint) handles under an explicit byte ceiling, resolving private
//!   delta atoms by UTF-8 name on the receiver.
//!
//! ```
//! use std::time::Duration;
//! use dreamvm::sandbox::{
//!     CborVecAuditSink, ExhaustionPolicy, IsolateConfig, IsolateFuelBudget, IsolateId,
//!     IsolateMemoryQuota, IsolateOutcome, VirtualIoRealm, VmIsolate,
//! };
//!
//! let audit = CborVecAuditSink::new();
//! let cfg = IsolateConfig::new(IsolateId(1))
//!     .with_memory_quota(IsolateMemoryQuota {
//!         max_total_bytes: 16 * 1024 * 1024,
//!         on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
//!         ..IsolateMemoryQuota::default()
//!     })
//!     .with_io_realm(VirtualIoRealm::strict_pure())
//!     .with_audit_sink(audit);
//! let isolate = VmIsolate::new(cfg)?;
//! assert_eq!(isolate.isolate_id(), IsolateId(1));
//! let outcome: IsolateOutcome<i64> =
//!     isolate.eval_call("erlang", "abs", (-7_i64,), IsolateFuelBudget::new(10_000))?;
//! assert_eq!(outcome, IsolateOutcome::Completed(7));
//! let _ = isolate.shutdown(Duration::from_secs(1));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use dreamvm_host_runtime::TypedIsolateOutcome;
pub use dreamvm_host_runtime::raw_gen_server::EtfTerm;
pub use dreamvm_host_runtime::script_sandbox::{
    AllowedModules, BifVisibilityMask, DEFAULT_SCRIPT_ATOM_DELTA_LIMIT,
    DEFAULT_SCRIPT_CLOCK_RESOLUTION_NS, DEFAULT_SCRIPT_MAX_TOTAL_BYTES, SandboxPolicy,
    SandboxPolicyError, SandboxSurface, ScriptCallArgs, ScriptEvalError, ScriptSandbox,
    ScriptSandboxBuilder, ScriptSandboxError,
};
#[cfg(feature = "crypto")]
pub use dreamvm_host_runtime::sign_beam_ed25519;
pub use dreamvm_host_runtime::{
    AuditEvent, AuditRecord, AuditSink, BoundedMemFs, CborVecAuditSink, ClockEntropyProvider,
    CodeLoadPolicy, ExhaustionPolicy, IpCidr, IsolateBootError, IsolateBridge, IsolateBridgeError,
    IsolateConfig, IsolateEndpoint, IsolateEvalError, IsolateExitReason, IsolateFuelBudget,
    IsolateId, IsolateMemoryQuota, IsolateMemorySnapshot, PortCapability, PrevalidatedBootImage,
    SignedCodeVerifier, SnapshotCaptureError, SnapshotDecodeError, SocketProvider, VfsProvider,
    VirtualDuplexPipe, VirtualIoRealm, VirtualPipeRegistry, VirtualPortRegistry,
    VmIsolateShutdownOutcome, attach_signed_beam_envelope,
};
use erly_symbols::Atom;

/// Typed result of evaluating or stepping a capability-gated [`VmIsolate`] under a finite
/// reduction fuel budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IsolateOutcome<T = EtfTerm> {
    /// The watched entry call returned a value before exhausting fuel.
    Completed(T),
    /// All runnable processes inside the isolate reached quiescence without completing the call.
    Idle {
        /// Reductions consumed during this tranche.
        consumed_reds: u64,
    },
    /// Preempted cleanly at a turn boundary after exhausting fuel; call
    /// [`VmIsolate::resume_with_fuel`] to grant another tranche.
    FuelExhausted {
        /// Reductions consumed before preemption.
        consumed_reds: u64,
    },
    /// Isolate terminated due to `erlang:halt` or [`ExhaustionPolicy::TerminateIsolate`].
    Terminated(IsolateExitReason),
}

fn convert_host_outcome(
    outcome: dreamvm_host_runtime::IsolateOutcome,
) -> Result<IsolateOutcome<EtfTerm>, IsolateEvalError> {
    match outcome {
        dreamvm_host_runtime::IsolateOutcome::Completed(exec) => match exec {
            dreamvm_host_runtime::ExecOutcome::Value(val) => Ok(IsolateOutcome::Completed(val)),
            dreamvm_host_runtime::ExecOutcome::Halted(status) => Ok(IsolateOutcome::Terminated(
                IsolateExitReason::Halted(status),
            )),
            dreamvm_host_runtime::ExecOutcome::Exception { class, reason } => {
                Err(IsolateEvalError::Exception { class, reason })
            }
        },
        dreamvm_host_runtime::IsolateOutcome::Idle { consumed_reds } => {
            Ok(IsolateOutcome::Idle { consumed_reds })
        }
        dreamvm_host_runtime::IsolateOutcome::FuelExhausted { consumed_reds } => {
            Ok(IsolateOutcome::FuelExhausted { consumed_reds })
        }
        dreamvm_host_runtime::IsolateOutcome::Terminated(reason) => {
            Ok(IsolateOutcome::Terminated(reason))
        }
    }
}

fn convert_typed_outcome<T>(outcome: TypedIsolateOutcome<T>) -> IsolateOutcome<T> {
    match outcome {
        TypedIsolateOutcome::Completed(val) => IsolateOutcome::Completed(val),
        TypedIsolateOutcome::Idle { consumed_reds } => IsolateOutcome::Idle { consumed_reds },
        TypedIsolateOutcome::FuelExhausted { consumed_reds } => {
            IsolateOutcome::FuelExhausted { consumed_reds }
        }
        TypedIsolateOutcome::Terminated(reason) => IsolateOutcome::Terminated(reason),
    }
}

/// Capability-gated, quota-bounded BEAM VM isolate.
///
/// Wraps an isolated VM instance governed by [`IsolateConfig`], [`IsolateMemoryQuota`],
/// [`IsolateFuelBudget`], and [`VirtualIoRealm`].
pub struct VmIsolate {
    id: IsolateId,
    audit_sink: Option<std::sync::Arc<dyn AuditSink>>,
    inner: Mutex<dreamvm_host_runtime::VmIsolate>,
}

impl std::fmt::Debug for VmIsolate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VmIsolate")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl VmIsolate {
    /// Creates a fresh capability-gated isolate from `config`.
    ///
    /// # Errors
    ///
    /// Returns [`IsolateBootError`] if slice policy validation, virtual I/O realm setup,
    /// or boot support module loading fails.
    pub fn new(config: IsolateConfig) -> Result<Self, IsolateBootError> {
        let id = config.id;
        let audit_sink = config.audit_sink.clone();
        let inner = dreamvm_host_runtime::VmIsolate::new_sandboxed_isolate(config)?;
        Ok(Self {
            id,
            audit_sink,
            inner: Mutex::new(inner),
        })
    }

    /// Creates a capability-gated isolate sharing `image`'s read-only boot state zero-copy
    /// while isolating mutable caches, atom deltas, quotas, and I/O policies.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotDecodeError`] if snapshot validation or rehydration fails.
    pub fn from_snapshot(
        image: &PrevalidatedBootImage,
        config: IsolateConfig,
    ) -> Result<Self, SnapshotDecodeError> {
        let id = config.id;
        let audit_sink = config.audit_sink.clone();
        let inner = dreamvm_host_runtime::VmIsolate::isolate_from_snapshot(image, config)?;
        Ok(Self {
            id,
            audit_sink,
            inner: Mutex::new(inner),
        })
    }

    /// Returns this isolate's unique [`IsolateId`].
    #[must_use]
    pub const fn isolate_id(&self) -> IsolateId {
        self.id
    }

    /// Loads host-trusted `.beam` module bytes into this isolate and returns the loaded module [`Atom`].
    ///
    /// # Errors
    ///
    /// Returns [`IsolateBootError`] if bytecode validation or `-on_load` fails.
    pub fn load_beam(&self, beam_bytes: &[u8]) -> Result<Atom, IsolateBootError> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let mod_name = inner.load_bytes(beam_bytes, "<beam>")?;
        Atom::from_utf8(mod_name.as_bytes()).map_err(|err| IsolateBootError::BeamLoad {
            label: mod_name,
            detail: err.to_string(),
        })
    }

    /// Verifies and loads a signed `.beam` envelope (inline `"DRMSIG01"` trailer or registered
    /// detached signature) against this isolate's [`CodeLoadPolicy`] and returns the loaded module [`Atom`].
    ///
    /// # Errors
    ///
    /// Returns [`IsolateBootError`] if the envelope is rejected by [`CodeLoadPolicy`] or fails
    /// bytecode validation / `-on_load`.
    pub fn load_signed_beam(&self, envelope: &[u8]) -> Result<Atom, IsolateBootError> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let mod_name = inner.load_signed_beam_envelope(envelope)?;
        Atom::from_utf8(mod_name.as_bytes()).map_err(|err| IsolateBootError::BeamLoad {
            label: mod_name,
            detail: err.to_string(),
        })
    }

    /// Calls `module:function(args...)` with typed Rust arguments and return decoding under `budget`.
    ///
    /// # Errors
    ///
    /// Returns [`IsolateEvalError`] on invalid inputs, argument encode failure, return decode
    /// failure, uncaught BEAM exception, or internal execution failure.
    pub fn eval_call<Args, R>(
        &self,
        module: &str,
        function: &str,
        args: Args,
        budget: IsolateFuelBudget,
    ) -> Result<IsolateOutcome<R>, IsolateEvalError>
    where
        Args: ScriptCallArgs,
        R: for<'a> crate::codec::Decode<'a>,
    {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let out =
            inner.eval_typed_with_fuel(module, function, &args, budget.max_reds_per_window)?;
        Ok(convert_typed_outcome(out))
    }

    /// Calls `module:function(args...)` with dynamic [`EtfTerm`] arguments under `budget`.
    ///
    /// # Errors
    ///
    /// Returns [`IsolateEvalError`] on uncaught BEAM exception or internal execution failure.
    pub fn eval_etf(
        &self,
        module: &str,
        function: &str,
        args: &[EtfTerm],
        budget: IsolateFuelBudget,
    ) -> Result<IsolateOutcome<EtfTerm>, IsolateEvalError> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let out = inner.eval_etf_with_fuel(module, function, args, budget.max_reds_per_window)?;
        convert_host_outcome(out)
    }

    /// Resumes a previously preempted call (or steps runnable isolate processes) for up to
    /// `max_reds` additional reductions.
    ///
    /// # Errors
    ///
    /// Returns [`IsolateEvalError`] on uncaught BEAM exception or internal execution failure.
    pub fn resume_with_fuel(
        &self,
        max_reds: u64,
    ) -> Result<IsolateOutcome<EtfTerm>, IsolateEvalError> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let out = inner.resume_with_fuel(max_reds)?;
        convert_host_outcome(out)
    }

    /// Creates a bounded, value-copying [`IsolateBridge`] endpoint pair between this isolate
    /// and `peer_id`.
    #[must_use]
    pub fn connect_bridge(
        &self,
        peer_id: IsolateId,
        max_message_bytes: usize,
    ) -> (IsolateEndpoint, IsolateEndpoint) {
        IsolateBridge::pair(self.id, peer_id, max_message_bytes, self.audit_sink.clone())
    }

    /// Pops the next queued cross-isolate message from `endpoint` and delivers it to
    /// `registered_target` inside this isolate under this isolate's atom and memory quotas.
    ///
    /// Returns `Ok(true)` if a message was delivered, or `Ok(false)` if `endpoint` was empty.
    ///
    /// # Errors
    ///
    /// Returns [`IsolateBridgeError`] if `registered_target` is not alive or quota checks refuse
    /// materializing the message.
    pub fn deliver_bridge_message(
        &self,
        endpoint: &IsolateEndpoint,
        registered_target: &str,
    ) -> Result<bool, IsolateBridgeError> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        endpoint.deliver_next_to_registered(&mut inner, registered_target)
    }

    /// Returns this isolate's live and peak memory accounting snapshot.
    ///
    /// # Panics
    ///
    /// Cannot panic for a constructed `VmIsolate`, which always owns an active quota account.
    #[must_use]
    pub fn memory_snapshot(&self) -> IsolateMemorySnapshot {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner
            .isolate_quota_snapshot()
            .expect("VmIsolate always has an active quota account")
    }

    /// Captures this isolate's loaded modules, literals, and frozen atoms into a reusable
    /// [`PrevalidatedBootImage`] that other isolates can share zero-copy via [`Self::from_snapshot`].
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotCaptureError`] if snapshot capture fails.
    pub fn capture_boot_image(&self) -> Result<PrevalidatedBootImage, SnapshotCaptureError> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.capture_snapshot_before_listen()
    }

    /// Stops this isolate under a single monotonic `timeout`, draining active schedulers,
    /// closing resources, joining spawned worker threads, and running pending resource finalizers.
    ///
    /// Returns [`VmIsolateShutdownOutcome::TimedOut`] if the drain or worker joins exceed
    /// `timeout`, detaching any still-running worker threads cleanly until physical exit.
    #[must_use]
    pub fn shutdown(self, timeout: Duration) -> VmIsolateShutdownOutcome {
        let inner = self
            .inner
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        inner.stop_with_timeout(timeout)
    }
}

/// Multi-tenant turn-slicing scheduler multiplexing `N` sandboxed [`VmIsolate`] instances
/// fairly without allowing a runaway loop in one tenant to starve siblings.
#[derive(Debug, Default)]
pub struct IsolateSchedulerPool {
    inner: dreamvm_host_runtime::IsolateSchedulerPool,
}

impl IsolateSchedulerPool {
    /// Creates an empty [`IsolateSchedulerPool`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a sandboxed [`VmIsolate`] in the pool and returns its slot index.
    pub fn add_isolate(&mut self, isolate: VmIsolate) -> usize {
        let inner = isolate
            .inner
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        self.inner.add_isolate(inner)
    }

    /// Most recent outcome recorded for `slot_idx`.
    #[must_use]
    pub fn last_outcome(
        &self,
        slot_idx: usize,
    ) -> Option<Result<IsolateOutcome<EtfTerm>, IsolateEvalError>> {
        self.inner
            .last_outcome(slot_idx)
            .cloned()
            .map(convert_host_outcome)
    }

    /// Replenishes every non-terminated isolate's token-bucket window up to its configured
    /// `max_reds_per_window`.
    pub fn replenish_window(&mut self) {
        self.inner.replenish_window();
    }

    /// Steps one round-robin pass across all active isolates in the pool (`1` slice per isolate),
    /// returning the number of isolates that executed runnable work during this pass.
    ///
    /// # Errors
    ///
    /// Returns [`IsolateBootError`] if any isolate encounters an internal execution error.
    pub fn step_round(&mut self) -> Result<usize, IsolateBootError> {
        self.inner.step_round()
    }
}
