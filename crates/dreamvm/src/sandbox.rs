//! Run untrusted or multi-tenant BEAM workloads inside capability-gated isolates and synchronous script sandboxes.
//!
//! **Stability: experimental.** Capability policies, quota fields, and bridge types may
//! change before 1.0.
//!
//! A [`SnapshotVm`] configured with [`IsolateConfig`] executes in [`VmProfile::SandboxedIsolate`]
//! mode:
//! - **Immutable shared boot state:** multiple isolates share one [`PrevalidatedBootImage`]
//!   (`FrozenAtomBase`, `BytecodeStream`, `SPACE_LITERAL`, and `.rodata` `OldSpace` actor
//!   slices) zero-copy while keeping private inline-cache side-tables and a bounded
//!   per-isolate atom delta.
//! - **Hard memory and CPU fuel bounds:** [`IsolateMemoryQuota`] bounds heap, off-heap
//!   binaries, ETS tables/bytes, live processes, and mailbox depth without aborting the
//!   host process, and [`IsolateFuelBudget`] / [`IsolateSchedulerPool`] preempt execution at
//!   reduction boundaries ([`IsolateOutcome::FuelExhausted`]).
//! - **Default-deny I/O realm:** [`VirtualIoRealm`] blocks host filesystem, network, OS
//!   subprocess ports, and dynamic NIF loading unless explicitly granted via [`VfsProvider`],
//!   [`SocketProvider`], [`PortCapability`], [`ClockEntropyProvider`], and [`CodeLoadPolicy`],
//!   recording structured CBOR events to an [`AuditSink`].
//! - **Cross-isolate value channels:** [`IsolateBridge`] transfers terms strictly by value
//!   between [`IsolateEndpoint`] handles under an explicit byte ceiling, resolving private
//!   delta atoms by UTF-8 name on the receiver.
//!
//! ```
//! use dreamvm::sandbox::{
//!     CborVecAuditSink, ExhaustionPolicy, IsolateConfig, IsolateId, IsolateMemoryQuota,
//!     SnapshotVm, VirtualIoRealm,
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
//! let isolate = SnapshotVm::new_sandboxed_isolate(cfg)?;
//! assert_eq!(isolate.isolate_id(), Some(IsolateId(1)));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#[cfg(feature = "crypto")]
pub use dreamvm_host_runtime::sign_beam_ed25519;
pub use dreamvm_host_runtime::script_sandbox::{
    AllowedModules, BifVisibilityMask, SandboxPolicy, SandboxSurface,
};
pub use dreamvm_host_runtime::{
    AuditEvent, AuditRecord, AuditSink, BoundedMemFs, CapabilityChannel, CborVecAuditSink,
    ClockEntropyProvider, CodeLoadPolicy, ExhaustionPolicy, IpCidr, IsolateBridge,
    IsolateBridgeError, IsolateConfig, IsolateEndpoint, IsolateExitReason, IsolateFuelBudget,
    IsolateId, IsolateMemoryQuota, IsolateMemorySnapshot, IsolateOutcome, IsolateSchedulerPool,
    PortCapability, PrevalidatedBootImage, SignedCodeVerifier, SnapshotCaptureError,
    SnapshotDecodeError, SnapshotVm, SocketProvider, VfsProvider, VirtualDuplexPipe,
    VirtualIoRealm, VirtualPipeRegistry, VirtualPortRegistry, VmProfile,
    attach_signed_beam_envelope,
};
