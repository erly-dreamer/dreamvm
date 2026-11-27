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
//! A [`VmIsolate`](crate::sandbox::VmIsolate) configured with [`IsolateConfig`](crate::sandbox::IsolateConfig) executes in [`VmProfile::SandboxedIsolate`](crate::sandbox::VmProfile::SandboxedIsolate)
//! mode:
//! - **Immutable shared boot state:** multiple isolates share one [`PrevalidatedBootImage`](crate::sandbox::PrevalidatedBootImage)
//!   (`FrozenAtomBase`, `BytecodeStream`, `SPACE_LITERAL`, and `.rodata` `OldSpace` actor
//!   slices) zero-copy while keeping private inline-cache side-tables and a bounded
//!   per-isolate atom delta.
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
//! use dreamvm::sandbox::{
//!     CborVecAuditSink, ExhaustionPolicy, IsolateConfig, IsolateId, IsolateMemoryQuota,
//!     VirtualIoRealm, VmIsolate,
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
//! let isolate = VmIsolate::new_sandboxed_isolate(cfg)?;
//! assert_eq!(isolate.isolate_id(), Some(IsolateId(1)));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

pub use dreamvm_host_runtime::script_sandbox::{
    AllowedModules, BifVisibilityMask, DEFAULT_SCRIPT_ATOM_DELTA_LIMIT,
    DEFAULT_SCRIPT_CLOCK_RESOLUTION_NS, DEFAULT_SCRIPT_MAX_TOTAL_BYTES, SandboxPolicy,
    SandboxPolicyError, SandboxSurface, ScriptCallArgs, ScriptEvalError, ScriptSandbox,
    ScriptSandboxBuilder, ScriptSandboxError,
};
#[cfg(feature = "crypto")]
pub use dreamvm_host_runtime::sign_beam_ed25519;
pub use dreamvm_host_runtime::{
    AuditEvent, AuditRecord, AuditSink, BeamExportVerificationError, BoundedMemFs, BoundedRunError,
    CapabilityChannel, CborVecAuditSink, ClockEntropyProvider, CodeLoadPolicy, EntryBudget,
    ExecOutcome, ExhaustionPolicy, IpCidr, IsolateBootError, IsolateBridge, IsolateBridgeError,
    IsolateConfig, IsolateEndpoint, IsolateExitReason, IsolateFuelBudget, IsolateId,
    IsolateMemoryQuota, IsolateMemorySnapshot, IsolateOutcome, IsolateSchedulerPool,
    PortCapability, PrevalidatedBootImage, SignedCodeVerifier, SnapshotCaptureError,
    SnapshotDecodeError, SocketProvider, VfsProvider, VirtualDuplexPipe, VirtualIoRealm,
    VirtualPipeRegistry, VirtualPortRegistry, VmIsolate, VmIsolateBuilder, VmIsolateConfig,
    VmIsolateShutdownOutcome, VmProfile, attach_signed_beam_envelope,
};
