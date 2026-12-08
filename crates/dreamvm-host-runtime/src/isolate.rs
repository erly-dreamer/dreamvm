#![forbid(unsafe_code)]

//! Multi-tenant sandboxed [`VmIsolate`] isolates, memory quotas, reduction fuel preemption,
//! default-deny [`VirtualIoRealm`], Ed25519-signed code admission, append-only CBOR
//! [`AuditSink`], explicit [`IsolateBridge`] channels, [`IsolateSchedulerPool`], and
//! partitioned redacted isolate crashdumps.

use std::collections::{HashMap, VecDeque};
#[cfg(feature = "fs")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

#[cfg(all(feature = "logging", feature = "ets"))]
use crate::logging::crashdump::EtsTableInfo;
#[cfg(feature = "logging")]
use crate::logging::crashdump::{
    CrashDump, IsolateForensicsSection, IsolateProcessForensics, MemoryStats, ModuleInfo,
    POOLED_PROCESS_LISTING_UNAVAILABLE, ProcessInfo, SchedulerInfo, TruncationMarker,
};
#[cfg(feature = "fs")]
pub use dreamvm_bif_io::core_file::BoundedMemFs;
#[cfg(feature = "fs")]
use dreamvm_bif_io::core_file::CoreVfsPolicy;
#[cfg(feature = "net")]
use dreamvm_bif_io::core_inet::CoreNetPolicy;
#[cfg(feature = "net")]
pub use dreamvm_bif_io::core_inet::IpCidr;
#[cfg(feature = "ports")]
use dreamvm_bif_io::core_port_host::CorePortPolicy;
use dreamvm_core_actor::SignalEnvelope;
use dreamvm_core_actor::io_port_driver::{PortDriver, SyncWriteOutcome};
#[cfg(feature = "logging")]
use dreamvm_core_actor::{ActorStatus, ExecutionHome};
use dreamvm_core_exec::cluster::ClusterFuelStep;
use dreamvm_core_heap::clock::{
    ClockEntropyRealm, ClockRealmMode, EntropyRealmMode, with_clock_entropy_realm,
};
use dreamvm_core_heap::quota::with_isolate_quota;
pub use dreamvm_core_heap::quota::{
    ExhaustionPolicy, IsolateMemoryQuota, IsolateMemorySnapshot, IsolateQuotaAccount,
    IsolateQuotaAuditEvent, IsolateQuotaKind,
};
use dreamvm_core_word::{
    ATOM_BADARG, AtomLimit, AtomTable, FrozenAtomBase, IsolateAtomDeltaPolicy, RawWord,
};
use dreamvm_nif::{Decode, DecodeError, Encode, EncodeError, OwnedTerm};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
#[cfg(feature = "crypto")]
use ring::signature::{ED25519, Ed25519KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::core_host::SlicePolicyError;
use crate::core_vm::{ExecOutcome, IsolateBootError, SlicePolicy, VmIsolate, VmIsolateConfig};
use crate::extensions::InitialExtensions;
use crate::snapshot::{PrevalidatedBootImage, SnapshotDecodeError, fresh_os_csprng_u64};

/// Ephemeral in-memory virtual filesystem capacity container when feature `fs` is disabled.
#[cfg(not(feature = "fs"))]
#[derive(Debug)]
pub struct BoundedMemFs {
    max_bytes: usize,
}

#[cfg(not(feature = "fs"))]
impl BoundedMemFs {
    /// Creates an empty in-memory filesystem capacity handle.
    #[must_use]
    pub fn new(max_bytes: usize) -> Arc<Self> {
        Arc::new(Self { max_bytes })
    }

    /// Current live file payload bytes stored in this virtual filesystem.
    #[must_use]
    pub const fn used_bytes(&self) -> usize {
        0
    }

    /// Configured maximum byte capacity.
    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.max_bytes
    }
}

/// IPv4 or IPv6 CIDR network prefix used by [`SocketProvider::EgressAllowlist`].
#[cfg(not(feature = "net"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpCidr {
    /// IPv4 network and prefix length (`0..=32`).
    V4 {
        /// Base IPv4 network address.
        network: std::net::Ipv4Addr,
        /// Prefix bit length (`0..=32`).
        prefix_len: u8,
    },
    /// IPv6 network and prefix length (`0..=128`).
    V6 {
        /// Base IPv6 network address.
        network: std::net::Ipv6Addr,
        /// Prefix bit length (`0..=128`).
        prefix_len: u8,
    },
}

#[cfg(not(feature = "net"))]
impl IpCidr {
    /// Parses `"A.B.C.D/P"` or `"ADDR6/P"` (or a bare IP address as `/32` or `/128`).
    #[must_use]
    pub fn parse(spec: &str) -> Option<Self> {
        let s = spec.trim();
        if let Some((ip_part, p_part)) = s.split_once('/') {
            let prefix_len: u8 = p_part.parse().ok()?;
            if let Ok(v4) = ip_part.parse::<std::net::Ipv4Addr>() {
                return (prefix_len <= 32).then_some(Self::V4 {
                    network: v4,
                    prefix_len,
                });
            }
            if let Ok(v6) = ip_part.parse::<std::net::Ipv6Addr>() {
                return (prefix_len <= 128).then_some(Self::V6 {
                    network: v6,
                    prefix_len,
                });
            }
            None
        } else if let Ok(v4) = s.parse::<std::net::Ipv4Addr>() {
            Some(Self::V4 {
                network: v4,
                prefix_len: 32,
            })
        } else if let Ok(v6) = s.parse::<std::net::Ipv6Addr>() {
            Some(Self::V6 {
                network: v6,
                prefix_len: 128,
            })
        } else {
            None
        }
    }

    /// Prefix length in bits.
    #[must_use]
    pub const fn prefix_len(&self) -> u8 {
        match self {
            Self::V4 { prefix_len, .. } | Self::V6 { prefix_len, .. } => *prefix_len,
        }
    }

    /// Returns `true` when `ip` falls inside this CIDR prefix.
    #[must_use]
    pub fn contains(&self, ip: std::net::IpAddr) -> bool {
        match (*self, ip) {
            (
                Self::V4 {
                    network,
                    prefix_len,
                },
                std::net::IpAddr::V4(v4),
            ) => {
                if prefix_len == 0 {
                    return true;
                }
                let mask = u32::MAX << (32 - u32::from(prefix_len.min(32)));
                (u32::from(network) & mask) == (u32::from(v4) & mask)
            }
            (
                Self::V6 {
                    network,
                    prefix_len,
                },
                std::net::IpAddr::V6(v6),
            ) => {
                if prefix_len == 0 {
                    return true;
                }
                let mask = u128::MAX << (128 - u32::from(prefix_len.min(128)));
                (u128::from(network) & mask) == (u128::from(v6) & mask)
            }
            (
                Self::V4 {
                    network,
                    prefix_len,
                },
                std::net::IpAddr::V6(v6),
            ) => v6.to_ipv4_mapped().is_some_and(|v4| {
                Self::V4 {
                    network,
                    prefix_len,
                }
                .contains(std::net::IpAddr::V4(v4))
            }),
            _ => false,
        }
    }
}

/// Domain-separated prefix bound into Ed25519 `.beam` module signatures.
pub const ED25519_BEAM_SIG_DOMAIN: &[u8] = b"DREAMVM_ISO_BEAM_ED25519_V1\0";
/// Optional trailing trailer magic (`"DRMSIG01" || [u8; 64]`) permitting inline signed `.beam` blobs.
pub const ED25519_BEAM_TRAILER_MAGIC: &[u8; 8] = b"DRMSIG01";

/// Unique numeric tenant/isolate identifier stamped on audit events and partitioned crashdumps.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
pub struct IsolateId(pub u64);

/// Execution trust profile for a [`VmIsolate`] instance.
#[derive(Clone, Debug, Default)]
pub enum VmProfile {
    /// Standard unrestricted host node (`dreamvm run`, `erl`, `elixir`, `daemon`).
    #[default]
    TrustedNode,
    /// Multi-tenant sandboxed isolate governed by memory quotas, fuel budgets, and a default-deny [`VirtualIoRealm`].
    SandboxedIsolate(Box<IsolateConfig>),
}

/// Preemptive CPU reduction fuel configuration for a sandboxed isolate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IsolateFuelBudget {
    /// Reductions granted per scheduler turn slice (`<= 4_000` recommended).
    pub reds_per_slice: u32,
    /// Maximum reductions replenished per scheduling window in [`IsolateSchedulerPool`].
    pub max_reds_per_window: u64,
    /// Replenishment window duration for [`IsolateSchedulerPool`].
    pub window: Duration,
}

impl IsolateFuelBudget {
    /// Creates a fuel budget granting up to `max_reds` reductions per call or window.
    #[must_use]
    pub fn new(max_reds: u64) -> Self {
        Self {
            reds_per_slice: max_reds.clamp(1, 4_000) as u32,
            max_reds_per_window: max_reds,
            window: Duration::from_millis(10),
        }
    }
}

impl Default for IsolateFuelBudget {
    fn default() -> Self {
        Self {
            reds_per_slice: 4_000,
            max_reds_per_window: 200_000,
            window: Duration::from_millis(10),
        }
    }
}

/// Errors returned when evaluating a BEAM call inside a sandboxed isolate.
#[derive(Debug, thiserror::Error)]
pub enum IsolateEvalError {
    /// Underlying isolate execution or fuel-stepping error.
    #[error("isolate execution failed: {0}")]
    Boot(#[from] IsolateBootError),
    /// Another call is awaiting completion.
    #[error("an isolate call is already in progress; resume or cancel it first")]
    CallInProgress,
    /// Call metadata (module/function name or arity) is invalid.
    #[error("invalid isolate call input: {0}")]
    InvalidInput(String),
    /// Encoding Rust call arguments into BEAM terms failed.
    #[error("failed to encode isolate call arguments: {0}")]
    Encode(#[from] dreamvm_nif::core_codec::CoreEncodeError),
    /// Decoding the BEAM return value into the target Rust type failed.
    #[error("failed to decode isolate return value: {0}")]
    Decode(#[from] dreamvm_nif::core_codec::CoreDecodeError),
    /// The called BEAM function terminated with an uncaught exception or exit signal.
    #[error("isolate call raised {class}:{reason:?}")]
    Exception {
        /// Erlang exception class (`"error"`, `"exit"`, or `"throw"`).
        class: String,
        /// Exception reason term.
        reason: EtfTerm,
    },
}

#[derive(Clone, Debug)]
enum CompletionError {
    Decode(DecodeError),
    Exception { class: String, reason: EtfTerm },
}

impl From<CompletionError> for IsolateEvalError {
    fn from(error: CompletionError) -> Self {
        match error {
            CompletionError::Decode(error) => Self::Decode(error),
            CompletionError::Exception { class, reason } => Self::Exception { class, reason },
        }
    }
}

impl From<DecodeError> for CompletionError {
    fn from(error: DecodeError) -> Self {
        Self::Decode(error)
    }
}

/// Typed result of stepping a sandboxed isolate under a finite reduction fuel budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypedIsolateOutcome<T = OwnedTerm> {
    /// The watched entry call returned a value before exhausting fuel.
    Completed(T),
    /// All runnable processes inside the isolate reached quiescence.
    Idle {
        /// Reductions consumed during this tranche.
        consumed_reds: u64,
    },
    /// Preempted cleanly at a turn boundary after exhausting fuel.
    FuelExhausted {
        /// Reductions consumed before preemption.
        consumed_reds: u64,
    },
    /// Isolate terminated due to `erlang:halt` or memory quota policy.
    Terminated(IsolateExitReason),
}

impl<T> TypedIsolateOutcome<T> {
    fn try_map<U, E>(
        self,
        convert: impl FnOnce(T) -> Result<U, E>,
    ) -> Result<TypedIsolateOutcome<U>, E> {
        Ok(match self {
            Self::Completed(value) => TypedIsolateOutcome::Completed(convert(value)?),
            Self::Idle { consumed_reds } => TypedIsolateOutcome::Idle { consumed_reds },
            Self::FuelExhausted { consumed_reds } => {
                TypedIsolateOutcome::FuelExhausted { consumed_reds }
            }
            Self::Terminated(reason) => TypedIsolateOutcome::Terminated(reason),
        })
    }
}

/// Terminal reason when a sandboxed isolate exits or is killed by its resource policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IsolateExitReason {
    /// Clean exit.
    Normal,
    /// Explicit `erlang:halt(Status)` inside the isolate (confined to the isolate, never `std::process::exit`).
    Halted(i32),
    /// Hard [`IsolateMemoryQuota`] limit tripped under [`ExhaustionPolicy::TerminateIsolate`].
    MemoryQuotaExceeded(Option<IsolateQuotaKind>),
    /// Uncaught root actor exception.
    UncaughtException {
        /// Exception class (`"error"`, `"exit"`, `"throw"`).
        class: String,
        /// Exception reason term.
        reason: EtfTerm,
    },
}

/// Structured result of stepping a sandboxed [`VmIsolate`] under a finite reduction fuel budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IsolateOutcome {
    /// The watched entry call completed before exhausting `max_reds`.
    Completed(ExecOutcome),
    /// All runnable processes inside the isolate reached quiescence (`WaitingRecv` / `WaitingTimer` / exited).
    Idle {
        /// Reductions consumed during this tranche.
        consumed_reds: u64,
    },
    /// Preempted cleanly at a turn boundary after exhausting `max_reds`; call [`VmIsolate::resume_with_fuel`]
    /// or [`VmIsolate::run_with_fuel`] to grant another fuel tranche.
    FuelExhausted {
        /// Reductions consumed before preemption.
        consumed_reds: u64,
    },
    /// Isolate terminated due to `erlang:halt` or [`ExhaustionPolicy::TerminateIsolate`].
    Terminated(IsolateExitReason),
}

// ============================================================================
// Structured CBOR Audit Sink
// ============================================================================

/// Structured security and quota event emitted by a sandboxed isolate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuditEvent {
    /// Dynamic atom delta table (`N_frozen..N_cap`) reached `N_cap`.
    AtomDeltaExhausted {
        /// Number of delta atoms currently interned.
        delta_len: usize,
        /// Configured `max_delta_atoms` cap.
        max_delta_atoms: usize,
    },
    /// Isolate memory crossed 90% of `max_total_bytes`.
    MemorySoftWatermark {
        /// Live total bytes.
        used_bytes: usize,
        /// Configured `max_total_bytes`.
        max_total_bytes: usize,
    },
    /// Hard memory or count limit refused an allocation/spawn/table.
    MemoryHardRefusal {
        /// Category name (`"total_bytes"`, `"binary_bytes"`, `"ets_bytes"`, `"ets_tables"`, `"processes"`, `"atom_bytes"`).
        category: String,
        /// Requested increment.
        requested: usize,
        /// Live value prior to refusal.
        current: usize,
        /// Configured ceiling.
        limit: usize,
    },
    /// Excess inbound ordinary message dropped (or isolate terminated) at
    /// `max_mailbox_messages`. Exit messages a trapping receiver gets and
    /// monitor `'DOWN'` messages always deliver and do not count against this
    /// limit.
    MailboxOverflow {
        /// Receiver raw PID word.
        target_pid_raw: u64,
        /// Unread queue length.
        unread_len: usize,
        /// Configured `max_mailbox_messages`.
        limit: u32,
    },
    /// Filesystem operation denied by [`VfsProvider`].
    VfsDenied {
        /// Operation name (`"open"`, `"read_file"`, `"make_dir"`, etc.).
        op: String,
        /// Requested path.
        path: String,
    },
    /// Socket / network operation denied by [`SocketProvider`].
    NetEgressDenied {
        /// Operation name (`"open"`, `"bind"`, `"connect"`, `"sendto"`).
        op: String,
        /// Target address or family description.
        target: String,
    },
    /// Port / subprocess operation denied by [`PortCapability`].
    PortDenied {
        /// Port kind (`"spawn"`, `"spawn_executable"`, `"fd"`, etc.).
        kind: String,
        /// Target command or descriptor string.
        target: String,
    },
    /// Dynamic code load (`code:load_binary`, `prepare_loading`) denied by [`CodeLoadPolicy`].
    CodeLoadRejected {
        /// Module name.
        module: String,
        /// Rejection reason (`"frozen_boot_only"`, `"boot_module_shadow"`, `"invalid_ed25519_signature"`).
        reason: String,
    },
    /// Dynamic native library load (`erlang:load_nif/2`) denied inside a sandboxed isolate.
    NifLoadRejected {
        /// Requested NIF library path.
        path: String,
    },
    /// Cross-isolate [`IsolateBridge`] message transfer or size refusal.
    BridgeTransfer {
        /// Source isolate ID.
        from_isolate: u64,
        /// Destination isolate ID.
        to_isolate: u64,
        /// Encoded ETF byte size.
        encoded_bytes: usize,
        /// `true` if delivered, `false` if refused (`max_message_bytes` or closed/quota).
        accepted: bool,
    },
}

/// Envelope stamping an [`AuditEvent`] with the [`IsolateId`] that raised it.
///
/// Records carry no sequence number. [`CborVecAuditSink`] keeps them in the
/// order they are appended; when several isolates or bridges share a sink,
/// that order can differ from the order the events were raised.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditRecord {
    /// Owning isolate ID.
    pub isolate_id: u64,
    /// Structured event payload.
    pub event: AuditEvent,
}

/// Trait implemented by host audit sinks receiving structured [`AuditRecord`]s.
/// A watermark crossed by an allocator is delivered after the allocating quota
/// scope returns.
pub trait AuditSink: Send + Sync {
    /// Records `record` into the audit log.
    fn record(&self, record: AuditRecord);
}

/// Append-only CBOR (RFC 8949) byte-stream [`AuditSink`] backed by `ciborium`.
#[derive(Default)]
pub struct CborVecAuditSink {
    cbor_stream: Mutex<Vec<u8>>,
}

impl core::fmt::Debug for CborVecAuditSink {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let len = self
            .cbor_stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("CborVecAuditSink")
            .field("encoded_bytes", &len)
            .finish()
    }
}

impl CborVecAuditSink {
    /// Creates an empty append-only CBOR audit sink.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Returns a snapshot of the raw concatenated RFC 8949 CBOR byte stream.
    #[must_use]
    pub fn to_cbor_bytes(&self) -> Vec<u8> {
        self.cbor_stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Decodes all appended [`AuditRecord`] frames from the CBOR byte stream, in
    /// append order.
    ///
    /// # Errors
    /// Returns a diagnostic string if any CBOR frame is malformed.
    pub fn decode_records(&self) -> Result<Vec<AuditRecord>, String> {
        let bytes = self.to_cbor_bytes();
        let mut cursor = std::io::Cursor::new(bytes.as_slice());
        let mut out = Vec::new();
        while (cursor.position() as usize) < bytes.len() {
            let rec: AuditRecord = ciborium::from_reader(&mut cursor)
                .map_err(|e| format!("CBOR audit decode error: {e}"))?;
            out.push(rec);
        }
        Ok(out)
    }
}

impl AuditSink for CborVecAuditSink {
    fn record(&self, record: AuditRecord) {
        let mut guard = self
            .cbor_stream
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = ciborium::into_writer(&record, &mut *guard);
    }
}

// ============================================================================
// Capability-Gated `VirtualIoRealm` Providers
// ============================================================================

/// Filesystem capability provider inside a [`VirtualIoRealm`].
#[derive(Clone, Debug, Default)]
pub enum VfsProvider {
    /// Reject every filesystem operation with `{error, eacces}` (default).
    #[default]
    DenyAll,
    /// Read-only access strictly to embedded virtual bundle archives; all host paths & writes fail with `eacces`.
    ReadOnlyBundle,
    /// Ephemeral per-isolate in-memory filesystem bounded by `fs.max_bytes()` (`enospc` when full).
    BoundedMemFs {
        /// Backing bounded in-memory filesystem.
        fs: Arc<BoundedMemFs>,
        /// Whether embedded read-only OTP/app bundle files remain visible.
        allow_bundle_reads: bool,
    },
    /// Confine host filesystem access strictly inside `root` (`..` and symlink escape rejected with `eacces`).
    PreopenDir {
        /// Host root directory, canonicalized and opened when the isolate is
        /// built; a root that cannot be resolved or is not a directory fails
        /// the build.
        root: PathBuf,
        /// Disallow all mutations when `true`.
        read_only: bool,
    },
}

/// Bounded in-memory host<->isolate duplex byte pipe (`SocketProvider::VirtualPipes`).
#[derive(Default)]
pub struct VirtualDuplexPipe {
    max_buffer_bytes: usize,
    host_to_guest: Mutex<VecDeque<u8>>,
    guest_to_host: Mutex<VecDeque<u8>>,
    closed: AtomicBool,
}

impl core::fmt::Debug for VirtualDuplexPipe {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("VirtualDuplexPipe")
            .field("max_buffer_bytes", &self.max_buffer_bytes)
            .field("closed", &self.closed.load(Ordering::Relaxed))
            .finish()
    }
}

impl VirtualDuplexPipe {
    /// Creates a bounded in-memory duplex byte pipe.
    #[must_use]
    pub fn new(max_buffer_bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            max_buffer_bytes: max_buffer_bytes.max(64),
            host_to_guest: Mutex::new(VecDeque::new()),
            guest_to_host: Mutex::new(VecDeque::new()),
            closed: AtomicBool::new(false),
        })
    }

    /// Writes bytes from the Rust host to the isolate's readable side (`false` if full or closed).
    #[must_use]
    pub fn host_write(&self, data: &[u8]) -> bool {
        self.enqueue(&self.host_to_guest, data)
    }

    /// Drains up to `max_bytes` written by the isolate to the Rust host.
    #[must_use]
    pub fn host_read(&self, max_bytes: usize) -> Vec<u8> {
        let mut q = self
            .guest_to_host
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let n = q.len().min(max_bytes);
        q.drain(..n).collect()
    }

    /// Writes bytes from inside the isolate to the host (`false` if full or closed).
    #[must_use]
    pub fn guest_write(&self, data: &[u8]) -> bool {
        self.enqueue(&self.guest_to_host, data)
    }

    /// Drains up to `max_bytes` sent by the host to the isolate.
    #[must_use]
    pub fn guest_read(&self, max_bytes: usize) -> Vec<u8> {
        let mut q = self
            .host_to_guest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let n = q.len().min(max_bytes);
        q.drain(..n).collect()
    }

    /// Closes both directions of the pipe. Bytes already queued stay
    /// readable; every write that starts after `close` returns is refused.
    pub fn close(&self) {
        // Holding both queues orders the close after any write in progress.
        let _host_to_guest = self
            .host_to_guest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _guest_to_host = self
            .guest_to_host
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.closed.store(true, Ordering::Release);
    }

    /// Appends `data` to `queue` unless the pipe is closed or `data` does not
    /// fit, checking closure under the queue lock that [`Self::close`] takes.
    fn enqueue(&self, queue: &Mutex<VecDeque<u8>>, data: &[u8]) -> bool {
        let mut q = queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.closed.load(Ordering::Acquire)
            || q.len().saturating_add(data.len()) > self.max_buffer_bytes
        {
            return false;
        }
        q.extend(data);
        true
    }
}

/// Named registry of [`VirtualDuplexPipe`]s exposed inside a sandboxed isolate.
#[derive(Default, Debug)]
pub struct VirtualPipeRegistry {
    pipes: RwLock<HashMap<String, Arc<VirtualDuplexPipe>>>,
}

impl VirtualPipeRegistry {
    /// Creates an empty virtual pipe registry.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Registers a named [`VirtualDuplexPipe`].
    pub fn insert(&self, name: impl Into<String>, pipe: Arc<VirtualDuplexPipe>) {
        self.pipes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(name.into(), pipe);
    }

    /// Looks up a named [`VirtualDuplexPipe`].
    #[must_use]
    pub fn get(&self, name: &str) -> Option<Arc<VirtualDuplexPipe>> {
        self.pipes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(name)
            .cloned()
    }
}

/// Network / socket capability provider inside a [`VirtualIoRealm`].
#[derive(Clone, Debug, Default)]
pub enum SocketProvider {
    /// Reject all OS socket operations (`socket:open`, `gen_tcp`, `gen_udp`) with `eacces` (default).
    #[default]
    DenyAll,
    /// Deny all OS sockets while exposing in-memory [`VirtualDuplexPipe`]s (accessible from Rust and [`VirtualPortRegistry`]).
    VirtualPipes {
        /// Registry of host<->isolate pipes.
        pipes: Arc<VirtualPipeRegistry>,
    },
    /// Permit outbound IP sockets strictly to allowlisted CIDRs/ports, blocking loopback, RFC1918,
    /// and cloud metadata (`169.254.169.254`) prior to `connect` / `sendto` unless explicitly matched by a non-`/0` CIDR.
    EgressAllowlist {
        /// Allowlisted destination CIDRs.
        cidrs: Vec<IpCidr>,
        /// Optional destination port allowlist (empty = all ports).
        allow_ports: Vec<u16>,
        /// Allow ephemeral loopback binds when needed for local testing.
        allow_loopback_bind: bool,
        /// Maximum outbound connect/sendto checks (`u64::MAX` = unlimited).
        max_connects: u64,
    },
}

type VirtualControlHandler = Arc<dyn Fn(u32, &[u8]) -> Result<Vec<u8>, ()> + Send + Sync>;

struct VirtualRustPortDriver {
    control_fn: Option<VirtualControlHandler>,
    pipe: Option<Arc<VirtualDuplexPipe>>,
}

impl PortDriver for VirtualRustPortDriver {
    fn driver_name(&self) -> &'static str {
        "virtual_rust_port"
    }

    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
        // A pipe has no writable notification, so a full pipe ends the port
        // as a closed one does. Without a pipe, data is discarded.
        if let Some(ref pipe) = self.pipe {
            return if pipe.guest_write(data) {
                SyncWriteOutcome::Completed
            } else {
                SyncWriteOutcome::Closed(0)
            };
        }
        SyncWriteOutcome::Completed
    }

    fn control(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        if let Some(ref cb) = self.control_fn {
            return cb(command, data).map_err(|()| ATOM_BADARG);
        }
        if let Some(ref pipe) = self.pipe {
            // Command 1 = write `data` to pipe, Command 2 = read up to 64 KiB from pipe.
            return match command {
                1 => {
                    if pipe.guest_write(data) {
                        Ok(Vec::new())
                    } else {
                        Err(ATOM_BADARG)
                    }
                }
                2 => Ok(pipe.guest_read(65_536)),
                _ => Err(ATOM_BADARG),
            };
        }
        Err(ATOM_BADARG)
    }

    fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.control(command, data)
    }

    fn close(&self) {
        if let Some(ref pipe) = self.pipe {
            pipe.close();
        }
    }

    fn control_returns_binary(&self) -> bool {
        true
    }
}

type VirtualPortHandler = Arc<dyn Fn() -> Box<dyn PortDriver> + Send + Sync>;

/// Registry of safe in-process Rust port drivers permitted via `open_port({spawn, Name}, [binary])`
/// inside a sandboxed isolate (`0` OS subprocesses).
#[derive(Default)]
pub struct VirtualPortRegistry {
    handlers: RwLock<HashMap<String, VirtualPortHandler>>,
}

impl core::fmt::Debug for VirtualPortRegistry {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let count = self
            .handlers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("VirtualPortRegistry")
            .field("registered_ports", &count)
            .finish()
    }
}

impl VirtualPortRegistry {
    /// Creates an empty [`VirtualPortRegistry`].
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Registers a stateless synchronous request/response handler invoked via `erlang:port_control(Port, Cmd, Data)`.
    ///
    /// The port has no output destination: `port_command/2` data is accepted
    /// and discarded, as for an OTP driver without an output callback.
    pub fn register_control_fn(
        &self,
        spawn_name: impl Into<String>,
        handler: impl Fn(u32, &[u8]) -> Result<Vec<u8>, ()> + Send + Sync + 'static,
    ) {
        let h: VirtualControlHandler = Arc::new(handler);
        self.handlers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                spawn_name.into(),
                Arc::new(move || {
                    Box::new(VirtualRustPortDriver {
                        control_fn: Some(Arc::clone(&h)),
                        pipe: None,
                    })
                }),
            );
    }

    /// Binds `{spawn, spawn_name}` directly onto a [`VirtualDuplexPipe`] (`port_command` writes to host;
    /// `port_control(Port, 2, <<>>)` reads from host).
    ///
    /// A `port_command` that does not fit in the pipe's free buffer, or that
    /// reaches a closed pipe, ends the port with reason `closed`; drain the
    /// guest's output with [`VirtualDuplexPipe::host_read`] to keep room.
    /// Every port opened on `spawn_name` shares this one pipe, so closing any
    /// of them closes the pipe for the host and for the other ports.
    pub fn register_pipe(&self, spawn_name: impl Into<String>, pipe: Arc<VirtualDuplexPipe>) {
        self.handlers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                spawn_name.into(),
                Arc::new(move || {
                    Box::new(VirtualRustPortDriver {
                        control_fn: None,
                        pipe: Some(Arc::clone(&pipe)),
                    })
                }),
            );
    }

    #[cfg(feature = "ports")]
    pub(crate) fn instantiate(&self, cmd_str: &str) -> Option<Box<dyn PortDriver>> {
        let f = self
            .handlers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(cmd_str)
            .cloned()?;
        Some(f())
    }
}

/// Port / subprocess capability policy inside a [`VirtualIoRealm`].
#[derive(Clone, Debug, Default)]
pub enum PortCapability {
    /// Reject all OS subprocesses (`spawn`, `spawn_executable`, `fd`) with `eperm` (default).
    #[default]
    DenySubprocess,
    /// Reject all OS subprocesses while allowing registered in-process [`VirtualPortRegistry`] drivers.
    VirtualRustPorts {
        /// Registered in-process virtual ports.
        registry: Arc<VirtualPortRegistry>,
    },
}

/// Clock and entropy capability policy inside a [`VirtualIoRealm`].
#[derive(Clone, Copy, Debug)]
pub enum ClockEntropyProvider {
    /// Unmodified host clock and OS CSPRNG.
    HostDefault,
    /// Quantize `monotonic_time` and `system_time` to `resolution_ns` (e.g. `100_000` = `100 µs`
    /// to mitigate microarchitectural timing side-channels) with fresh OS CSPRNG entropy.
    CoarsenedClock {
        /// Clock quantization step in nanoseconds.
        resolution_ns: u64,
    },
    /// Deterministic virtual monotonic/system clock and seeded `SplitMix64` entropy for reproducible simulation.
    DeterministicSim {
        /// Initial clock reading in nanoseconds.
        initial_ns: i64,
        /// Nanoseconds advanced on each clock query.
        step_ns: u64,
        /// Seed for deterministic `crypto:strong_rand_bytes/1` and scheduler PRNG.
        entropy_seed: u64,
    },
}

impl Default for ClockEntropyProvider {
    fn default() -> Self {
        Self::CoarsenedClock {
            resolution_ns: 100_000,
        }
    }
}

/// Signs `(mod_name, beam_bytes)` with an Ed25519 keypair for [`CodeLoadPolicy::Ed25519Signed`].
#[must_use]
#[cfg(feature = "crypto")]
pub fn sign_beam_ed25519(keypair: &Ed25519KeyPair, mod_name: &str, beam_bytes: &[u8]) -> [u8; 64] {
    let msg = ed25519_signing_message(mod_name, beam_bytes);
    let sig = keypair.sign(&msg);
    let mut out = [0u8; 64];
    out.copy_from_slice(sig.as_ref());
    out
}

/// Appends an inline `"DRMSIG01" || sig[64]` trailer onto `beam_bytes` (`IFF` `FOR1` parsers ignore
/// trailing bytes past the `FOR1` chunk length while `Ed25519Signed` verifies the stripped `.beam`!).
#[must_use]
pub fn attach_signed_beam_envelope(beam_bytes: &[u8], sig: &[u8; 64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(beam_bytes.len() + 8 + 64);
    out.extend_from_slice(beam_bytes);
    out.extend_from_slice(ED25519_BEAM_TRAILER_MAGIC);
    out.extend_from_slice(sig);
    out
}

#[cfg(feature = "crypto")]
fn ed25519_signing_message(mod_name: &str, raw_beam: &[u8]) -> Vec<u8> {
    let digest = Sha256::digest(raw_beam);
    let mut msg = Vec::with_capacity(ED25519_BEAM_SIG_DOMAIN.len() + 4 + mod_name.len() + 32);
    msg.extend_from_slice(ED25519_BEAM_SIG_DOMAIN);
    msg.extend_from_slice(&(mod_name.len() as u32).to_le_bytes());
    msg.extend_from_slice(mod_name.as_bytes());
    msg.extend_from_slice(&digest);
    msg
}

type DetachedSigTable = HashMap<(String, [u8; 32]), [u8; 64]>;

/// Registry of detached Ed25519 signatures + trusted public keys for [`CodeLoadPolicy::Ed25519Signed`].
#[derive(Default)]
pub struct SignedCodeVerifier {
    trusted_public_keys: Vec<[u8; 32]>,
    detached_sigs: RwLock<DetachedSigTable>,
}

impl core::fmt::Debug for SignedCodeVerifier {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SignedCodeVerifier")
            .field("trusted_key_count", &self.trusted_public_keys.len())
            .finish()
    }
}

impl SignedCodeVerifier {
    /// Creates a verifier trusting the given 32-byte Ed25519 public keys.
    #[must_use]
    pub fn new(trusted_public_keys: Vec<[u8; 32]>) -> Arc<Self> {
        Arc::new(Self {
            trusted_public_keys,
            detached_sigs: RwLock::new(HashMap::new()),
        })
    }

    /// Registers a detached 64-byte Ed25519 signature for `(mod_name, beam_bytes)` so unmodified
    /// `code:load_binary(Mod, File, BeamBytes)` calls can be verified without altering `BeamBytes`.
    pub fn register_detached_signature(
        &self,
        mod_name: &str,
        beam_bytes: &[u8],
        signature: [u8; 64],
    ) {
        let digest: [u8; 32] = Sha256::digest(beam_bytes).into();
        self.detached_sigs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((mod_name.to_owned(), digest), signature);
    }

    pub(crate) fn verify(&self, mod_name: &str, candidate_bytes: &[u8]) -> bool {
        #[cfg(not(feature = "crypto"))]
        {
            let _ = (mod_name, candidate_bytes);
            false
        }
        #[cfg(feature = "crypto")]
        {
            if self.trusted_public_keys.is_empty() {
                return false;
            }
            // Check inline `"DRMSIG01" || sig[64]` trailer first, then detached registry.
            if candidate_bytes.len() > 72 {
                let trailer_start = candidate_bytes.len() - 72;
                if &candidate_bytes[trailer_start..trailer_start + 8] == ED25519_BEAM_TRAILER_MAGIC
                {
                    let raw_beam = &candidate_bytes[..trailer_start];
                    let sig = &candidate_bytes[trailer_start + 8..];
                    let msg = ed25519_signing_message(mod_name, raw_beam);
                    for pk in &self.trusted_public_keys {
                        if UnparsedPublicKey::new(&ED25519, pk)
                            .verify(&msg, sig)
                            .is_ok()
                        {
                            return true;
                        }
                    }
                }
            }
            let digest: [u8; 32] = Sha256::digest(candidate_bytes).into();
            let sig_opt = self
                .detached_sigs
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&(mod_name.to_owned(), digest))
                .copied();
            if let Some(sig) = sig_opt {
                let msg = ed25519_signing_message(mod_name, candidate_bytes);
                for pk in &self.trusted_public_keys {
                    if UnparsedPublicKey::new(&ED25519, pk)
                        .verify(&msg, &sig)
                        .is_ok()
                    {
                        return true;
                    }
                }
            }
            false
        }
    }
}

/// Dynamic code-loading policy inside a [`VirtualIoRealm`].
///
/// Dynamic NIF loading (`erlang:load_nif/2`) is unconditionally denied (`{error, capability_denied}`)
/// across all sandboxed isolates regardless of [`CodeLoadPolicy`].
#[derive(Clone, Debug, Default)]
pub enum CodeLoadPolicy {
    /// Reject all runtime `code:load_binary/3`, `erlang:load_module/2`, and `erlang:prepare_loading/2` calls (default).
    #[default]
    FrozenBootOnly,
    /// Allow loading non-boot `.beam` modules signed by a trusted Ed25519 key; shadowing any boot
    /// module (`0..N_boot`) is always rejected with `{error, boot_module_shadow}`.
    Ed25519Signed {
        /// Ed25519 public-key verifier and optional detached signature table.
        verifier: Arc<SignedCodeVerifier>,
    },
}

/// Complete capability-based I/O, clock, and code-loading realm for a sandboxed [`VmIsolate`] isolate.
#[derive(Clone, Debug, Default)]
pub struct VirtualIoRealm {
    /// Filesystem capability policy (`DenyAll` default).
    pub vfs: VfsProvider,
    /// Socket / network capability policy (`DenyAll` default).
    pub net: SocketProvider,
    /// Port / subprocess capability policy (`DenySubprocess` default).
    pub ports: PortCapability,
    /// Clock quantization and CSPRNG / simulation policy (`CoarsenedClock(100 µs)` default).
    pub clock_entropy: ClockEntropyProvider,
    /// Dynamic `.beam` loading policy (`FrozenBootOnly` default; dynamic NIFs always denied).
    pub code_load: CodeLoadPolicy,
}

impl VirtualIoRealm {
    /// Default-deny pure computation realm (`DenyAll` VFS/sockets, `DenySubprocess` ports,
    /// `100 µs` `CoarsenedClock`, `FrozenBootOnly` code loading, dynamic NIFs denied).
    #[must_use]
    pub fn strict_pure() -> Self {
        Self::default()
    }
}

/// Full configuration for [`VmIsolate::new_sandboxed_isolate`] and [`VmIsolate::isolate_from_snapshot`].
#[derive(Clone)]
pub struct IsolateConfig {
    /// Unique tenant/isolate ID.
    pub id: IsolateId,
    /// Maximum private delta atoms (`N_frozen..N_frozen + max_delta_atoms`) before `BifErr::SystemLimit`.
    pub max_delta_atoms: usize,
    /// Per-isolate byte and object-count ceilings.
    pub memory_quota: IsolateMemoryQuota,
    /// Per-turn and per-window reduction fuel budget.
    pub fuel: IsolateFuelBudget,
    /// Per-turn scheduler slice preemption policy (`Preemptive(4000)` by default).
    ///
    /// [`SlicePolicy::Cooperative`] is rejected when combined with a finite-fuel isolate.
    pub slice_policy: SlicePolicy,
    /// Default-deny capability realm.
    pub io_realm: VirtualIoRealm,
    /// Optional structured CBOR / host [`AuditSink`].
    pub audit_sink: Option<Arc<dyn AuditSink>>,
    pub(crate) extensions: InitialExtensions,
}

impl IsolateConfig {
    /// Creates a sandboxed isolate configuration with `id` and strict default-deny capabilities.
    #[must_use]
    pub fn new(id: IsolateId) -> Self {
        Self {
            id,
            ..Self::default()
        }
    }

    /// Register a value under its Rust type. Passing an `Arc<T>` registers
    /// it under `Arc<T>`.
    #[must_use]
    pub fn with_extension<T: std::any::Any + Send + Sync>(self, value: T) -> Self {
        self.with_extension_arc(Arc::new(value))
    }

    /// Register a shared extension under `T`.
    #[must_use]
    pub fn with_extension_arc<T: std::any::Any + Send + Sync>(mut self, value: Arc<T>) -> Self {
        self.extensions.insert(value);
        self
    }

    /// Sets the private dynamic atom delta cap (`N_frozen + 1 ..= N_frozen + max_delta_atoms`).
    #[must_use]
    pub fn with_max_delta_atoms(mut self, max_delta_atoms: usize) -> Self {
        self.max_delta_atoms = max_delta_atoms;
        self
    }

    /// Sets the per-isolate [`IsolateMemoryQuota`].
    #[must_use]
    pub fn with_memory_quota(mut self, memory_quota: IsolateMemoryQuota) -> Self {
        self.memory_quota = memory_quota;
        self
    }

    /// Sets the per-isolate [`IsolateFuelBudget`].
    #[must_use]
    pub fn with_fuel(mut self, fuel: IsolateFuelBudget) -> Self {
        self.fuel = fuel;
        self
    }

    /// Sets the per-turn [`SlicePolicy`].
    #[must_use]
    pub const fn with_slice_policy(mut self, slice_policy: SlicePolicy) -> Self {
        self.slice_policy = slice_policy;
        self
    }

    /// Sets the capability-gated [`VirtualIoRealm`].
    #[must_use]
    pub fn with_io_realm(mut self, io_realm: VirtualIoRealm) -> Self {
        self.io_realm = io_realm;
        self
    }

    /// Attaches a structured [`AuditSink`] (such as [`CborVecAuditSink`]).
    #[must_use]
    pub fn with_audit_sink(mut self, sink: Arc<dyn AuditSink>) -> Self {
        self.audit_sink = Some(sink);
        self
    }
}

impl Default for IsolateConfig {
    fn default() -> Self {
        Self {
            id: IsolateId(1),
            max_delta_atoms: 4_096,
            memory_quota: IsolateMemoryQuota::default(),
            fuel: IsolateFuelBudget::default(),
            slice_policy: SlicePolicy::default(),
            io_realm: VirtualIoRealm::default(),
            audit_sink: None,
            extensions: InitialExtensions::default(),
        }
    }
}

impl core::fmt::Debug for IsolateConfig {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("IsolateConfig")
            .field("id", &self.id)
            .field("max_delta_atoms", &self.max_delta_atoms)
            .field("memory_quota", &self.memory_quota)
            .field("fuel", &self.fuel)
            .field("io_realm", &self.io_realm)
            .field("has_audit_sink", &self.audit_sink.is_some())
            .finish()
    }
}

// ============================================================================
// Internal Active Isolate State Bound onto `CoreVm`
// ============================================================================

/// The boot error for a [`VfsProvider::PreopenDir`] root that cannot be
/// resolved or opened as a directory.
#[cfg(feature = "fs")]
fn preopen_error(root: &Path, error: &std::io::Error) -> IsolateBootError {
    IsolateBootError::InvalidConfig(format!("preopened directory {}: {error}", root.display()))
}

pub(crate) struct ActiveIsolateState {
    pub(crate) config: IsolateConfig,
    pub(crate) quota_account: Arc<IsolateQuotaAccount>,
    pub(crate) clock_realm: Arc<ClockEntropyRealm>,
    pending_call_pid: Mutex<Option<RawWord>>,
}

impl ActiveIsolateState {
    fn emit_audit(&self, event: AuditEvent) {
        if let Some(ref sink) = self.config.audit_sink {
            sink.record(AuditRecord {
                isolate_id: self.config.id.0,
                event,
            });
        }
    }

    fn emit_audit_if_active(state: &Weak<Self>, event: impl FnOnce() -> AuditEvent) {
        if let Some(state) = state.upgrade() {
            state.emit_audit(event());
        }
    }

    pub(crate) fn enter_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        with_isolate_quota(Some(&self.quota_account), || {
            with_clock_entropy_realm(Some(&self.clock_realm), f)
        })
    }

    /// Installs the isolate's filesystem, socket, port, and code-load policies
    /// on `vm`.
    ///
    /// # Errors
    /// Returns [`IsolateBootError::InvalidConfig`] when a preopened directory
    /// root cannot be resolved.
    pub(crate) fn apply_realm_policies(
        self: &Arc<Self>,
        vm: &mut VmIsolate,
    ) -> Result<(), IsolateBootError> {
        // Registries and code views can outlive the isolate that installed them.
        let this = Arc::downgrade(self);

        // 1. VFS policy
        #[cfg(feature = "fs")]
        {
            let vfs_audit = {
                let st = this.clone();
                Some(Arc::new(move |op: &str, path: &Path| {
                    Self::emit_audit_if_active(&st, || AuditEvent::VfsDenied {
                        op: op.to_owned(),
                        path: path.to_string_lossy().into_owned(),
                    });
                })
                    as dreamvm_bif_io::core_file::VfsAuditCallback)
            };
            let vfs_policy = match &self.config.io_realm.vfs {
                VfsProvider::DenyAll => CoreVfsPolicy::DenyAll { audit: vfs_audit },
                VfsProvider::ReadOnlyBundle => CoreVfsPolicy::ReadOnlyBundle { audit: vfs_audit },
                VfsProvider::BoundedMemFs {
                    fs,
                    allow_bundle_reads,
                } => CoreVfsPolicy::BoundedMemFs {
                    fs: Arc::clone(fs),
                    allow_bundle_reads: *allow_bundle_reads,
                    audit: vfs_audit,
                },
                VfsProvider::PreopenDir { root, read_only } => {
                    let canonical_root =
                        std::fs::canonicalize(root).map_err(|error| preopen_error(root, &error))?;
                    CoreVfsPolicy::PreopenDir {
                        canonical_root,
                        read_only: *read_only,
                        audit: vfs_audit,
                    }
                }
            };
            // Only a preopened root can fail to install.
            vm.file_registry()
                .set_vfs_policy(vfs_policy)
                .map_err(|error| match &self.config.io_realm.vfs {
                    VfsProvider::PreopenDir { root, .. } => preopen_error(root, &error),
                    _ => IsolateBootError::InvalidConfig(error.to_string()),
                })?;
        }

        // 2. Socket / Net policy
        #[cfg(feature = "net")]
        {
            let net_audit = {
                let st = this.clone();
                Some(Arc::new(move |op: &str, target: &str| {
                    Self::emit_audit_if_active(&st, || AuditEvent::NetEgressDenied {
                        op: op.to_owned(),
                        target: target.to_owned(),
                    });
                })
                    as dreamvm_bif_io::core_inet::NetAuditCallback)
            };
            let net_policy = match &self.config.io_realm.net {
                SocketProvider::DenyAll | SocketProvider::VirtualPipes { .. } => {
                    CoreNetPolicy::DenyAll { audit: net_audit }
                }
                SocketProvider::EgressAllowlist {
                    cidrs,
                    allow_ports,
                    allow_loopback_bind,
                    max_connects,
                } => CoreNetPolicy::EgressAllowlist {
                    cidrs: Arc::from(cidrs.as_slice()),
                    allow_ports: Arc::from(allow_ports.as_slice()),
                    allow_loopback_bind: *allow_loopback_bind,
                    max_connects: *max_connects,
                    connect_count: Arc::new(AtomicU64::new(0)),
                    audit: net_audit,
                },
            };
            vm.socket_registry().set_net_policy(net_policy);
        }

        // 3. Port / Subprocess policy
        #[cfg(feature = "ports")]
        {
            let port_audit = {
                let st = this.clone();
                Some(Arc::new(move |kind: &str, target: &str| {
                    Self::emit_audit_if_active(&st, || AuditEvent::PortDenied {
                        kind: kind.to_owned(),
                        target: target.to_owned(),
                    });
                })
                    as dreamvm_bif_io::core_port_host::PortAuditCallback)
            };
            let virtual_ports = match &self.config.io_realm.ports {
                PortCapability::DenySubprocess => None,
                PortCapability::VirtualRustPorts { registry } => {
                    let reg = Arc::clone(registry);
                    Some(Arc::new(move |cmd: &str| reg.instantiate(cmd))
                        as dreamvm_bif_io::core_port_host::VirtualPortFactory)
                }
            };
            vm.port_host().set_port_policy(CorePortPolicy::Sandboxed {
                allow_ram_file: true,
                virtual_ports,
                audit: port_audit,
            });
        }

        // 4. Dynamic Code Load & Dynamic NIF Denial Policy
        let cs = vm.code_server();
        let boot_atoms: std::collections::HashSet<u32> =
            cs.loaded_module_atoms().into_iter().collect();
        let nif_st = this.clone();
        cs.set_deny_dynamic_nifs(
            true,
            Some(Arc::new(move |_mod_name: &str, path: &str| {
                Self::emit_audit_if_active(&nif_st, || AuditEvent::NifLoadRejected {
                    path: path.to_owned(),
                });
            })),
        );
        let code_policy = self.config.io_realm.code_load.clone();
        let atoms_for_code = Arc::clone(vm.atoms());
        let code_st = this;
        cs.set_code_load_policy(Some(Arc::new(
            move |mod_name: &str, bytes: &[u8], _already_loaded: bool| {
                if let Some(ma) = atoms_for_code.lookup(mod_name)
                    && boot_atoms.contains(&ma)
                {
                    Self::emit_audit_if_active(&code_st, || AuditEvent::CodeLoadRejected {
                        module: mod_name.to_owned(),
                        reason: "boot_module_shadow".to_owned(),
                    });
                    return Err("boot_module_shadow");
                }
                match &code_policy {
                    CodeLoadPolicy::FrozenBootOnly => {
                        Self::emit_audit_if_active(&code_st, || AuditEvent::CodeLoadRejected {
                            module: mod_name.to_owned(),
                            reason: "frozen_boot_only".to_owned(),
                        });
                        Err("frozen_boot_only")
                    }
                    CodeLoadPolicy::Ed25519Signed { verifier } => {
                        if verifier.verify(mod_name, bytes) {
                            Ok(())
                        } else {
                            Self::emit_audit_if_active(&code_st, || AuditEvent::CodeLoadRejected {
                                module: mod_name.to_owned(),
                                reason: "invalid_ed25519_signature".to_owned(),
                            });
                            Err("bad_signature")
                        }
                    }
                }
            },
        )));
        Ok(())
    }
}

pub(crate) fn mfa_denied_audit_event(module: &str, function: &str, arity: u8) -> AuditEvent {
    match (module, function, arity) {
        ("file" | "prim_file" | "filelib" | "file_io_server" | "disk_log", _, _) => {
            AuditEvent::VfsDenied {
                op: format!("{module}:{function}/{arity}"),
                path: String::new(),
            }
        }
        (
            "gen_tcp" | "gen_udp" | "gen_sctp" | "inet" | "prim_inet" | "socket" | "prim_socket"
            | "net" | "prim_net" | "ssl" | "httpc" | "erl_epmd" | "net_kernel" | "net_adm",
            _,
            _,
        ) => AuditEvent::NetEgressDenied {
            op: format!("{module}:{function}/{arity}"),
            target: String::new(),
        },
        ("os", "cmd", _) | ("erlang", "open_port", _) => AuditEvent::PortDenied {
            kind: format!("{module}:{function}/{arity}"),
            target: String::new(),
        },
        ("erlang", f, _) if f.starts_with("port_") || f == "ports" => AuditEvent::PortDenied {
            kind: format!("{module}:{function}/{arity}"),
            target: String::new(),
        },
        ("erlang", "load_nif", _) => AuditEvent::NifLoadRejected {
            path: format!("{module}:{function}/{arity}"),
        },
        _ => AuditEvent::CodeLoadRejected {
            module: module.to_owned(),
            reason: format!("sandbox_surface_denied:{module}:{function}/{arity}"),
        },
    }
}

pub(crate) fn build_isolate_atoms_and_state(
    frozen_base: Arc<FrozenAtomBase>,
    config: IsolateConfig,
) -> (Arc<AtomTable>, Arc<ActiveIsolateState>) {
    let quota_account = IsolateQuotaAccount::new(config.memory_quota);
    let clock_realm = Arc::new(match config.io_realm.clock_entropy {
        ClockEntropyProvider::HostDefault => {
            ClockEntropyRealm::new(ClockRealmMode::Host, EntropyRealmMode::HostOsRng)
        }
        ClockEntropyProvider::CoarsenedClock { resolution_ns } => ClockEntropyRealm::new(
            ClockRealmMode::Coarsened {
                quantum_ns: resolution_ns.max(1_000) as i64,
            },
            EntropyRealmMode::HostOsRng,
        ),
        ClockEntropyProvider::DeterministicSim {
            initial_ns,
            step_ns,
            entropy_seed,
        } => ClockEntropyRealm::new(
            ClockRealmMode::DeterministicSim {
                current_ns: Arc::new(std::sync::atomic::AtomicI64::new(initial_ns)),
                epoch_offset_ns: 1_700_000_000_000_000_000,
                step_ns: step_ns as i64,
            },
            EntropyRealmMode::DeterministicSim(Arc::new(AtomicU64::new(
                entropy_seed ^ 0x9E37_79B9_7F4A_7C15,
            ))),
        ),
    });
    let state = Arc::new(ActiveIsolateState {
        config: config.clone(),
        quota_account: Arc::clone(&quota_account),
        clock_realm,
        pending_call_pid: Mutex::new(None),
    });

    if config.audit_sink.is_some() {
        let audit_state = Arc::downgrade(&state);
        quota_account.set_audit_hook(Some(Arc::new(move |ev| {
            let Some(state) = audit_state.upgrade() else {
                return;
            };
            state.emit_audit(match ev {
                IsolateQuotaAuditEvent::MemorySoftWatermark {
                    used_bytes,
                    max_total_bytes,
                } => AuditEvent::MemorySoftWatermark {
                    used_bytes,
                    max_total_bytes,
                },
                IsolateQuotaAuditEvent::MemoryHardRefusal {
                    kind,
                    requested,
                    current,
                    limit,
                } => AuditEvent::MemoryHardRefusal {
                    category: kind.as_str().to_owned(),
                    requested,
                    current,
                    limit,
                },
                IsolateQuotaAuditEvent::MailboxOverflow {
                    target_pid_raw,
                    unread_len,
                    limit,
                } => AuditEvent::MailboxOverflow {
                    target_pid_raw,
                    unread_len,
                    limit,
                },
            });
        })));
        let mfa_state = Arc::downgrade(&state);
        quota_account.set_mfa_deny_audit_hook(Some(Arc::new(move |module, function, arity| {
            let Some(state) = mfa_state.upgrade() else {
                return;
            };
            state.emit_audit(mfa_denied_audit_event(module, function, arity));
        })));
    }

    let charge_acct = Arc::clone(&quota_account);
    let exhaust_st = Arc::downgrade(&state);
    let max_delta = config.max_delta_atoms.min(u32::MAX as usize) as u32;
    let policy = IsolateAtomDeltaPolicy {
        max_delta_atoms: max_delta,
        charge_bytes: Some(Arc::new(move |bytes| {
            charge_acct.try_charge_atom_bytes(bytes)
        })),
        on_exhausted: Some(Arc::new(move |cap_u32, _rejected_name| {
            ActiveIsolateState::emit_audit_if_active(&exhaust_st, || {
                AuditEvent::AtomDeltaExhausted {
                    delta_len: cap_u32 as usize,
                    max_delta_atoms: cap_u32 as usize,
                }
            });
        })),
    };
    let atoms = Arc::new(AtomTable::with_split_isolate(frozen_base, policy));
    (atoms, state)
}

/// Objects a table holds. A fixed table's deleted keys also travel as anchor
/// rows, which are not objects.
#[cfg(feature = "ets")]
fn live_object_count(rows: &[dreamvm_core_heap::ets_full::DetachedRow]) -> u64 {
    rows.iter()
        .filter(|row| !dreamvm_core_heap::ets_full::EtsTable::is_fixed_anchor_row(row))
        .count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixed table lists its deleted keys beside its rows, as `[Key]` anchors.
    #[cfg(feature = "ets")]
    #[test]
    fn crashdump_object_count_skips_fixed_anchor_rows() {
        use dreamvm_core_heap::ets_full::DetachedRow;
        use dreamvm_core_heap::origin_alloc::OriginAlloc;
        use dreamvm_core_word::{RawWord, SPACE_DETACHED, TAG_CONS, TAG_TUPLE};

        let row = |tag| {
            DetachedRow::from_parts(
                Vec::new_in(OriginAlloc::new()),
                Vec::new_in(OriginAlloc::new()),
                Vec::new_in(OriginAlloc::new()),
                RawWord::direct(tag, SPACE_DETACHED, 0),
            )
        };
        let rows = [row(TAG_TUPLE), row(TAG_CONS), row(TAG_TUPLE), row(TAG_CONS)];
        assert_eq!(live_object_count(&rows), 2);
        assert_eq!(live_object_count(&[]), 0);
    }

    #[test]
    fn isolate_quota_hook_releases_its_state_and_sink() {
        let sink = CborVecAuditSink::new();
        let weak_sink = Arc::downgrade(&sink);
        let config = IsolateConfig::default().with_audit_sink(sink.clone());
        let vm = VmIsolate::new_sandboxed_isolate(config).unwrap();
        let state = vm.isolate_state().unwrap();
        let weak_state = Arc::downgrade(state);
        let quota = Arc::clone(&state.quota_account);

        let records_before = sink.decode_records().unwrap().len();
        assert!(!quota.try_charge_atom_bytes(usize::MAX));
        assert_eq!(sink.decode_records().unwrap().len(), records_before + 1);
        drop(sink);
        drop(vm);
        assert!(weak_state.upgrade().is_none());
        assert!(weak_sink.upgrade().is_none());
        assert!(!quota.try_charge_atom_bytes(usize::MAX));
    }

    #[test]
    fn audit_sink_can_query_atom_table_during_try_intern_refusal_without_deadlock() {
        use std::sync::OnceLock;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct ReentrantAtomSink {
            atoms: OnceLock<Arc<AtomTable>>,
            observed_count: AtomicUsize,
        }

        impl AuditSink for ReentrantAtomSink {
            fn record(&self, _record: AuditRecord) {
                if let Some(atoms) = self.atoms.get() {
                    let ok_id = atoms.lookup("ok").expect("ok atom exists");
                    assert_eq!(atoms.resolve(ok_id).as_deref(), Some("ok"));
                    let c = atoms.count();
                    assert!(c >= atoms.frozen_len());
                    self.observed_count.store(c, Ordering::SeqCst);
                }
            }
        }

        let sink = Arc::new(ReentrantAtomSink {
            atoms: OnceLock::new(),
            observed_count: AtomicUsize::new(0),
        });
        let mut config =
            IsolateConfig::default().with_audit_sink(Arc::clone(&sink) as Arc<dyn AuditSink>);
        config.memory_quota.max_total_bytes = 64;
        let vm = VmIsolate::new_sandboxed_isolate(config).unwrap();
        let atoms = Arc::clone(vm.atoms());
        let _ = sink.atoms.set(Arc::clone(&atoms));

        // Exceed `max_total_bytes` via `try_intern` so `try_charge_atom_bytes` emits
        // `MemoryHardRefusal` synchronously into `ReentrantAtomSink::record`.
        let long_name = "a".repeat(200);
        assert!(atoms.try_intern(&long_name).is_err());
        assert!(
            sink.observed_count.load(Ordering::SeqCst) >= atoms.frozen_len(),
            "audit sink must observe AtomTable reads without deadlocking"
        );
    }

    #[test]
    fn a_cbor_audit_frame_holds_only_the_isolate_and_the_event() {
        let sink = CborVecAuditSink::new();
        let record = AuditRecord {
            isolate_id: 7,
            event: AuditEvent::AtomDeltaExhausted {
                delta_len: 3,
                max_delta_atoms: 3,
            },
        };
        sink.record(record.clone());
        let bytes = sink.to_cbor_bytes();
        let frame: ciborium::Value = ciborium::from_reader(bytes.as_slice()).unwrap();
        let fields: Vec<(String, ciborium::Value)> = frame
            .into_map()
            .unwrap()
            .into_iter()
            .map(|(key, value)| (key.into_text().unwrap(), value))
            .collect();
        let keys: Vec<&str> = fields.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(keys, ["isolate_id", "event"]);
        assert_eq!(fields[0].1, ciborium::Value::Integer(7.into()));
        assert_eq!(sink.decode_records().unwrap(), vec![record]);
    }

    /// A pool holding one isolate whose call `erlang:function(args)` is
    /// spawned but not yet run, granting `reds_per_slice` per slice.
    fn pool_with_pending_call(
        function: &str,
        args: &[EtfTerm],
        reds_per_slice: u32,
    ) -> IsolateSchedulerPool {
        let config = IsolateConfig::default().with_fuel(IsolateFuelBudget {
            reds_per_slice,
            ..IsolateFuelBudget::default()
        });
        let mut vm = VmIsolate::new_sandboxed_isolate(config).unwrap();
        let first = vm.call_with_fuel("erlang", function, args, 0).unwrap();
        assert_eq!(first, IsolateOutcome::FuelExhausted { consumed_reds: 0 });
        let mut pool = IsolateSchedulerPool::new();
        pool.add_isolate(vm);
        pool
    }

    fn window_spent(pool: &IsolateSchedulerPool) -> u64 {
        IsolateFuelBudget::default().max_reds_per_window - pool.slots[0].remaining_window_reds
    }

    #[test]
    fn the_pool_charges_and_counts_a_completing_slice() {
        let mut pool = pool_with_pending_call("abs", &[EtfTerm::Integer(-7)], 4_000);
        assert_eq!(pool.step_round().unwrap(), 1);
        assert_eq!(
            pool.last_outcome(0).unwrap().unwrap(),
            TypedIsolateOutcome::Completed(OwnedTerm::from(7_i64))
        );
        assert!(window_spent(&pool) > 0, "the completing slice is charged");
    }

    #[test]
    fn the_pool_charges_and_counts_a_terminating_slice() {
        let mut pool = pool_with_pending_call("halt", &[EtfTerm::SmallInteger(0)], 4_000);
        assert_eq!(pool.step_round().unwrap(), 1);
        assert_eq!(
            pool.last_outcome(0).unwrap().unwrap(),
            TypedIsolateOutcome::Terminated(IsolateExitReason::Halted(0))
        );
        assert!(window_spent(&pool) > 0, "the terminating slice is charged");
        assert_eq!(pool.step_round().unwrap(), 0, "a halted isolate sits out");
    }

    #[test]
    fn isolate_bridge_refuses_nested_closures_and_records() {
        use erly_etf::{NativeRecord, NewFun};
        use erly_symbols::Pid;

        let (a, b) = IsolateBridge::pair(IsolateId(1), IsolateId(2), 1024, None);
        let module = Atom::known("sample");
        let pid = Pid::new(Atom::known("node@host"), 1, 0, 0);
        let fun = EtfTerm::new_fun(NewFun {
            size: 0,
            arity: 0,
            uniq: [0; 16],
            index: 0,
            module: module.clone(),
            old_index: 0,
            old_uniq: 0,
            pid: pid.clone(),
            free_vars: vec![],
        });
        let record = EtfTerm::native_record(NativeRecord {
            module,
            name: Atom::known("sample"),
            is_exported: false,
            fields: vec![(Atom::known("pid"), EtfTerm::Pid(pid))],
        });
        for (term, kind) in [(fun, "closures"), (record, "native records")] {
            assert_eq!(
                a.send_etf(&EtfTerm::Tuple(vec![term])),
                Err(IsolateBridgeError::UnsupportedTerm(kind))
            );
        }
        assert!(b.rx.lock().messages.is_empty());
    }

    #[test]
    fn a_closed_bridge_refuses_sends_but_keeps_earlier_messages() {
        let (a, b) = IsolateBridge::pair(IsolateId(1), IsolateId(2), 1024, None);
        a.send_etf(&EtfTerm::SmallInteger(1)).unwrap();
        b.close();
        assert_eq!(
            a.send_etf(&EtfTerm::SmallInteger(2)),
            Err(IsolateBridgeError::Closed)
        );
        assert_eq!(
            b.send_etf(&EtfTerm::SmallInteger(3)),
            Err(IsolateBridgeError::Closed)
        );
        assert_eq!(a.tx.lock().messages.len(), 1, "only the pre-close message");
    }

    /// Admission and closure share one lock, so once `close` returns the
    /// queue can no longer grow, however many senders were mid-send.
    #[test]
    fn no_message_is_admitted_after_close_returns() {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        for _ in 0..200 {
            let (a, b) = IsolateBridge::pair(IsolateId(1), IsolateId(2), 1024, None);
            let stop = Arc::new(AtomicBool::new(false));
            let (started, ready) = std::sync::mpsc::channel();
            let senders: Vec<_> = (0..4)
                .map(|_| {
                    let a = a.clone();
                    let stop = Arc::clone(&stop);
                    let started = started.clone();
                    std::thread::spawn(move || {
                        let value = EtfTerm::SmallInteger(7);
                        let _ = started.send(a.send_etf(&value));
                        while !stop.load(Ordering::Relaxed) && a.send_etf(&value).is_ok() {}
                    })
                })
                .collect();
            let first =
                ready.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()));
            b.close();
            let at_close = a.tx.lock().messages.len();
            stop.store(true, Ordering::Relaxed);
            for sender in senders {
                sender.join().unwrap();
            }
            first
                .expect("sender reached the bridge")
                .expect("first admitted message");
            assert_eq!(a.tx.lock().messages.len(), at_close);
        }
    }

    /// The pooled backend cannot list its processes, but a dump of it still
    /// names its schedulers and says how many processes it leaves out.
    #[cfg(feature = "logging")]
    #[test]
    fn a_pooled_vm_crashdump_reports_schedulers_and_process_count() {
        let vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 3,
            multi_threaded: true,
            ..VmIsolateConfig::default()
        });
        assert!(vm.sim_cluster_ref().is_none(), "the backend is pooled");
        let dump = vm.capture_crashdump("pooled");
        let ids: Vec<u32> = dump.schedulers.iter().map(|s| s.id).collect();
        assert_eq!(ids, [1, 2, 3]);
        assert!(dump.schedulers.iter().all(|s| s.run_queue_len.is_none()));
        assert_eq!(dump.process_count, Some(vm.dir().process_count() as u64));
        let marker = dump
            .truncations
            .iter()
            .find(|m| m.reason == POOLED_PROCESS_LISTING_UNAVAILABLE)
            .expect("an unavailable-listing marker");
        assert_eq!(marker.omitted_bytes, vm.dir().process_count() as u64);
    }

    #[test]
    fn the_pool_does_not_count_a_slice_that_ran_nothing() {
        let mut pool = pool_with_pending_call("abs", &[EtfTerm::Integer(-7)], 0);
        assert_eq!(pool.step_round().unwrap(), 0);
        assert_eq!(
            pool.last_outcome(0).unwrap().unwrap(),
            TypedIsolateOutcome::FuelExhausted { consumed_reds: 0 }
        );
        assert_eq!(window_spent(&pool), 0);
    }
}

// ============================================================================
// `VmIsolate` Sandboxed Isolate Constructors, Fuel Stepper, & Redacted Crashdumps
// ============================================================================

impl VmIsolate {
    /// Creates a fresh sandboxed [`crate::VmIsolate`] from `config` (sealing bootstrap atoms into
    /// a `FrozenAtomBase` and enforcing `SplitAtomTable`, `IsolateMemoryQuota`, and `VirtualIoRealm`).
    ///
    /// # Errors
    /// Returns [`crate::IsolateBootError`] if slice policy validation or boot support module
    /// loading fails, or if a [`VfsProvider::PreopenDir`] root cannot be resolved or opened as
    /// a directory.
    pub fn new_sandboxed_isolate(config: IsolateConfig) -> Result<Self, IsolateBootError> {
        if config.slice_policy.is_cooperative() {
            return Err(IsolateBootError::SlicePolicy(
                SlicePolicyError::CooperativeUnsupportedInIsolate,
            ));
        }
        let seed = match config.io_realm.clock_entropy {
            ClockEntropyProvider::DeterministicSim { entropy_seed, .. } => entropy_seed,
            _ => fresh_os_csprng_u64(),
        };
        let proc_limit = dreamvm_core_actor::ProcessLimit::from_request(
            config.memory_quota.max_processes.clamp(1_024, 1_048_576) as u64,
        )
        .unwrap_or(dreamvm_core_actor::ProcessLimit::DEFAULT);
        let vm_cfg = VmIsolateConfig {
            schedulers: 1,
            multi_threaded: false,
            max_turns: 2_000_000,
            unicode_stdio: true,
            seed,
            process_limit: proc_limit.into(),
            atom_limit: crate::sdk::AtomLimit::DEFAULT,
            environment: Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
                core::iter::empty::<(&str, &str)>(),
            )),
            slice_policy: config.slice_policy,
        };
        Self::build_sandboxed_isolate_with(
            vm_cfg,
            config,
            None,
            true,
            &[],
            InitialExtensions::default(),
        )
    }

    pub(crate) fn build_sandboxed_isolate_with(
        vm_cfg: VmIsolateConfig,
        mut config: IsolateConfig,
        explicit_atom_limit: Option<AtomLimit>,
        preload_boot_support: bool,
        host_beam_modules: &[(Vec<u8>, String)],
        extensions: InitialExtensions,
    ) -> Result<Self, IsolateBootError> {
        if vm_cfg.slice_policy.is_cooperative() || config.slice_policy.is_cooperative() {
            return Err(IsolateBootError::SlicePolicy(
                SlicePolicyError::CooperativeUnsupportedInIsolate,
            ));
        }
        let _ = crate::core_vm::retain_core_bif_registrations();
        let frozen_base = Self::preintern_support_and_host_beams(
            Self::cached_vm_boot_frozen_atoms()?,
            vm_cfg.atom_limit.0,
            preload_boot_support,
            host_beam_modules,
        )?;
        if let Some(limit) = explicit_atom_limit {
            let cap = limit.capacity() as usize;
            if frozen_base.len() > cap {
                return Err(IsolateBootError::InvalidConfig(format!(
                    "boot frozen atoms ({}) exceed atom_limit ({cap})",
                    frozen_base.len()
                )));
            }
            config.max_delta_atoms = config.max_delta_atoms.min(cap - frozen_base.len());
        }
        let mut initial = std::mem::take(&mut config.extensions);
        initial.append(extensions);
        let (atoms, st) = build_isolate_atoms_and_state(frozen_base, config);
        let mut vm =
            st.enter_scope(|| Self::with_config_and_atoms(vm_cfg, atoms, Some(Arc::clone(&st))));
        vm.install_initial_extensions(initial)?;
        if preload_boot_support {
            st.enter_scope(|| vm.preload_boot_support_modules())?;
        }
        for (bytes, label) in host_beam_modules {
            st.enter_scope(|| vm.load_bytes(bytes, label))?;
        }
        // Apply realm policies AFTER preloaded support and builder-supplied host `.beam` modules
        // are registered so all host modules are non-shadowable in `boot_atoms`.
        st.apply_realm_policies(&mut vm)?;
        Ok(vm)
    }

    /// Instantiates a lightweight sandboxed [`crate::VmIsolate`] sharing `image`'s `.rodata`
    /// `FrozenAtomBase`, `BytecodeStream`, `LiteralPool`, and `OldSpace` slices zero-copy,
    /// while giving this isolate private mutable `ExportIC`/`MapKeyIC`/`BifIC` side-tables,
    /// a private `SplitAtomTable` delta, `IsolateMemoryQuota`, and default-deny `VirtualIoRealm`.
    ///
    /// # Errors
    /// Returns [`SnapshotDecodeError`] if snapshot validation or rehydration fails.
    pub fn isolate_from_snapshot(
        image: &PrevalidatedBootImage,
        config: IsolateConfig,
    ) -> Result<Self, SnapshotDecodeError> {
        if config.slice_policy.is_cooperative() {
            return Err(SnapshotDecodeError::RehydrateFailed(
                SlicePolicyError::CooperativeUnsupportedInIsolate.to_string(),
            ));
        }
        let seed = match config.io_realm.clock_entropy {
            ClockEntropyProvider::DeterministicSim { entropy_seed, .. } => entropy_seed,
            _ => fresh_os_csprng_u64(),
        };
        let proc_limit = dreamvm_core_actor::ProcessLimit::from_request(
            config.memory_quota.max_processes.clamp(1_024, 1_048_576) as u64,
        )
        .unwrap_or(dreamvm_core_actor::ProcessLimit::DEFAULT);
        let vm_cfg = VmIsolateConfig {
            schedulers: 1,
            multi_threaded: false,
            max_turns: 2_000_000,
            unicode_stdio: image.unicode_stdio,
            seed,
            process_limit: proc_limit.into(),
            atom_limit: crate::sdk::AtomLimit::DEFAULT,
            environment: Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
                core::iter::empty::<(&str, &str)>(),
            )),
            slice_policy: config.slice_policy,
        };
        Self::restore_from_snapshot_inner(image, vm_cfg, Some(config))
    }

    /// Returns the isolate's live and peak memory accounting snapshot when running as a `SandboxedIsolate`.
    #[must_use]
    pub fn isolate_quota_snapshot(&self) -> Option<IsolateMemorySnapshot> {
        self.isolate_state().map(|st| st.quota_account.snapshot())
    }

    /// Returns the isolate's [`IsolateId`] if this VM is a `SandboxedIsolate`.
    #[must_use]
    pub fn isolate_id(&self) -> Option<IsolateId> {
        self.isolate_state().map(|st| st.config.id)
    }

    /// Validates a signed `.beam` envelope (inline `"DRMSIG01" || sig[64]` trailer or detached
    /// signature) against this isolate's active [`CodeLoadPolicy`] before interning atoms or
    /// loading the module.
    ///
    /// # Errors
    /// Returns [`IsolateBootError`] if the envelope is malformed, rejected by [`CodeLoadPolicy`],
    /// or fails bytecode validation / `-on_load`.
    pub fn load_signed_beam_envelope(
        &mut self,
        envelope: &[u8],
    ) -> Result<String, IsolateBootError> {
        let (mod_name, raw_beam) = self.verify_signed_beam_envelope(envelope)?;
        self.load_bytes(raw_beam, &mod_name)
    }

    /// The module name and `.beam` bytes in `envelope`, if this isolate's [`CodeLoadPolicy`]
    /// admits them. Interns no atoms.
    pub(crate) fn verify_signed_beam_envelope<'a>(
        &self,
        envelope: &'a [u8],
    ) -> Result<(String, &'a [u8]), IsolateBootError> {
        let raw_beam = if envelope.len() > 72
            && &envelope[envelope.len() - 72..envelope.len() - 64] == ED25519_BEAM_TRAILER_MAGIC
        {
            &envelope[..envelope.len() - 72]
        } else {
            envelope
        };
        let (mod_name, _md5) = dreamvm_core_code::beam_loader::probe_beam_module_meta(raw_beam)
            .map_err(|e| IsolateBootError::BeamLoad {
                label: "<signed_beam>".to_owned(),
                detail: format!("{e:?}"),
            })?;
        let mod_atom = self.atoms().lookup(&mod_name).unwrap_or(u32::MAX);
        if let Err(reason) = self
            .code_server()
            .check_code_load_policy(mod_atom, &mod_name, envelope)
        {
            return Err(IsolateBootError::BeamLoad {
                label: mod_name,
                detail: reason.to_owned(),
            });
        }
        Ok((mod_name, raw_beam))
    }

    /// Spawns `module:function(args...)` using [`dreamvm_nif::EvalArgs`] and decodes the return value
    /// directly via `BeamDecode`, enforcing `max_reds` reduction fuel.
    ///
    /// # Errors
    /// Returns [`IsolateEvalError`] on invalid inputs, argument encode failure, return decode
    /// failure, uncaught BEAM exception, or internal execution failure.
    pub fn eval_typed_with_fuel<R>(
        &mut self,
        module: &str,
        function: &str,
        args: &impl dreamvm_nif::EvalArgs,
        max_reds: u64,
    ) -> Result<TypedIsolateOutcome<R>, IsolateEvalError>
    where
        R: for<'a> dreamvm_nif::core_codec::BeamDecode<'a>,
    {
        if self.pending_call().is_some() {
            return Err(IsolateEvalError::CallInProgress);
        }
        if module.is_empty() || module.chars().count() > 255 {
            return Err(IsolateEvalError::InvalidInput(format!(
                "invalid module atom {module:?}"
            )));
        }
        if function.is_empty() || function.chars().count() > 255 {
            return Err(IsolateEvalError::InvalidInput(format!(
                "invalid function atom {function:?}"
            )));
        }
        let cs = self.code_server();
        let atoms = Arc::clone(self.atoms());
        let encode_and_detach =
            || -> Result<Vec<dreamvm_core_actor::DetachedTerm>, IsolateEvalError> {
                atoms.try_intern(module).map_err(|_| {
                    IsolateEvalError::Encode(dreamvm_nif::core_codec::CoreEncodeError::SystemLimit)
                })?;
                atoms.try_intern(function).map_err(|_| {
                    IsolateEvalError::Encode(dreamvm_nif::core_codec::CoreEncodeError::SystemLimit)
                })?;
                let mut owner = dreamvm_core_heap::region::RegionOwner::with_literals(
                    256,
                    64,
                    cs.global_literals(),
                );
                dreamvm_nif::with_encoded_eval_args(
                    args,
                    &mut owner,
                    &atoms,
                    Some(&cs.resources),
                    Some(&cs.nodes),
                    "nonode@nohost",
                    0,
                    |owner, roots| {
                        Ok(roots
                            .iter()
                            .map(|&w| dreamvm_core_actor::DetachedTerm::from_owner(owner, w))
                            .collect())
                    },
                )
                .map_err(IsolateEvalError::Encode)
            };
        let det_args = if let Some(st) = self.isolate_state().cloned() {
            match st.enter_scope(encode_and_detach) {
                Ok(det_args) => {
                    if st.quota_account.is_terminated_by_quota() {
                        st.enter_scope(|| drop(det_args));
                        return Ok(TypedIsolateOutcome::Terminated(
                            IsolateExitReason::MemoryQuotaExceeded(
                                st.quota_account.last_refusal_kind(),
                            ),
                        ));
                    }
                    det_args
                }
                Err(err) => {
                    if st.quota_account.is_terminated_by_quota() {
                        return Ok(TypedIsolateOutcome::Terminated(
                            IsolateExitReason::MemoryQuotaExceeded(
                                st.quota_account.last_refusal_kind(),
                            ),
                        ));
                    }
                    return Err(err);
                }
            }
        } else {
            encode_and_detach()?
        };

        let pid = if let Some(st) = self.isolate_state().cloned() {
            let p =
                st.enter_scope(|| -> Result<dreamvm_core_word::RawWord, IsolateEvalError> {
                    let sim = self.sim_cluster_mut().ok_or_else(|| {
                        IsolateEvalError::InvalidInput(
                            "sandboxed isolate requires single-scheduler mode".to_owned(),
                        )
                    })?;
                    let pid = sim.spawn_beam_mfa(module, function, &det_args);
                    drop(det_args);
                    Ok(pid)
                })?;
            *st.pending_call_pid
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(p);
            p
        } else {
            let sim = self.sim_cluster_mut().ok_or_else(|| {
                IsolateEvalError::InvalidInput(
                    "sandboxed isolate requires single-scheduler mode".to_owned(),
                )
            })?;
            let pid = sim.spawn_beam_mfa(module, function, &det_args);
            drop(det_args);
            pid
        };
        if let Some(sim) = self.sim_cluster_mut() {
            sim.clear_halt_status();
        }

        self.step_typed(max_reds, Some(pid))
    }

    /// Resume or step the isolate and decode the completed call directly from its BEAM term.
    ///
    /// # Errors
    ///
    /// Returns an execution, decode, or BEAM exception error.
    pub fn resume_typed_with_fuel<R: for<'a> Decode<'a>>(
        &mut self,
        max_reds: u64,
    ) -> Result<TypedIsolateOutcome<R>, IsolateEvalError> {
        self.step_typed(max_reds, self.pending_call())
    }

    fn step_typed<R: for<'a> Decode<'a>>(
        &mut self,
        max_reds: u64,
        target: Option<RawWord>,
    ) -> Result<TypedIsolateOutcome<R>, IsolateEvalError> {
        let (outcome, _) = self.step_watched(max_reds, target, Self::decode_completed::<R>)?;
        outcome.try_map(|value| value.map_err(IsolateEvalError::from))
    }

    fn decode_completed<R: for<'a> Decode<'a>>(&self, pid: RawWord) -> Result<R, CompletionError> {
        let cs = self.code_server();
        let atoms = self.atoms();
        let rec = self
            .sim_cluster_ref()
            .and_then(|sim| sim.take_completed_record(pid));
        let Some(mut rec) = rec else {
            return Err(CompletionError::Decode(DecodeError::WrongType {
                expected: "BEAM completion record",
                actual: "missing completion record",
            }));
        };
        if let Some(ret) = rec.normal_return.take() {
            let exported = ret.with_own_binaries();
            self.release_in_scope((rec, ret));
            let mut owner =
                dreamvm_core_heap::region::RegionOwner::with_literals(64, 16, cs.global_literals());
            let word = exported.materialize_into(&mut owner);
            let scratch = dreamvm_nif::core_codec::TurnByteScratch::new();
            let decoded = owner
                .with_turn_read(word, |read, bw| {
                    let dec = dreamvm_nif::core_codec::TurnDecoder::new(read, atoms, &scratch)
                        .with_vm_arcs(atoms, None, Some(&cs.nodes))
                        .with_shared_cold_table(&cs.resources)
                        .with_node_table(&cs.nodes);
                    R::decode_beam(&dec, bw)
                })
                .ok_or(CompletionError::Decode(
                    dreamvm_nif::core_codec::CoreDecodeError::WrongType {
                        expected: "valid BEAM term",
                        actual: "unreadable term",
                    },
                ))??;
            return Ok(decoded);
        }
        let (cls_atom, rsn_det) = rec.uncaught_exception.take().unwrap_or_else(|| {
            let reason = core::mem::replace(
                &mut rec.exit_reason,
                dreamvm_core_actor::DetachedTerm::immediate(RawWord::nil()),
            );
            (dreamvm_core_word::ATOM_EXIT, reason)
        });
        let class = atoms
            .resolve(cls_atom)
            .unwrap_or_else(|| "error".to_owned());
        let exported = rsn_det.with_own_binaries();
        self.release_in_scope((rec, rsn_det));
        let mut owner =
            dreamvm_core_heap::region::RegionOwner::with_literals(64, 16, cs.global_literals());
        let word = exported.materialize_into(&mut owner);
        let reason = owner
            .with_turn_read(word, |read, _| {
                crate::core_vm::raw_word_to_etf_with_code(read, atoms, Some(&cs), word)
            })
            .unwrap_or_else(|| EtfTerm::Atom(Atom::known("undefined")));
        Err(CompletionError::Exception { class, reason })
    }

    /// Spawns `module:function(args...)` with dynamic [`EtfTerm`] arguments and runs up to
    /// `max_reds` reductions, validating module/function/argument atom-delta and memory quotas
    /// inside the isolate scope before spawning.
    ///
    /// # Errors
    /// Returns [`IsolateEvalError`] on invalid inputs, atom/memory quota rejection during
    /// argument encoding, or internal execution failure.
    pub fn eval_etf_with_fuel(
        &mut self,
        module: &str,
        function: &str,
        args: &[EtfTerm],
        max_reds: u64,
    ) -> Result<IsolateOutcome, IsolateEvalError> {
        if self.pending_call().is_some() {
            return Err(IsolateEvalError::CallInProgress);
        }
        if module.is_empty() || module.chars().count() > 255 {
            return Err(IsolateEvalError::InvalidInput(format!(
                "invalid module atom {module:?}"
            )));
        }
        if function.is_empty() || function.chars().count() > 255 {
            return Err(IsolateEvalError::InvalidInput(format!(
                "invalid function atom {function:?}"
            )));
        }
        let atoms = Arc::clone(self.atoms());
        let lits = self.code_server().global_literals();
        let prepare_args = || -> Result<Vec<dreamvm_core_actor::DetachedTerm>, IsolateEvalError> {
            atoms.try_intern(module).map_err(|_| {
                IsolateEvalError::Encode(dreamvm_nif::core_codec::CoreEncodeError::SystemLimit)
            })?;
            atoms.try_intern(function).map_err(|_| {
                IsolateEvalError::Encode(dreamvm_nif::core_codec::CoreEncodeError::SystemLimit)
            })?;
            let mut det_args = Vec::with_capacity(args.len());
            for arg in args {
                let det = try_etf_to_detached_checked(&atoms, &lits, arg).ok_or(
                    IsolateEvalError::Encode(dreamvm_nif::core_codec::CoreEncodeError::SystemLimit),
                )?;
                det_args.push(det);
            }
            Ok(det_args)
        };
        let det_args = if let Some(st) = self.isolate_state().cloned() {
            match st.enter_scope(prepare_args) {
                Ok(det_args) => {
                    if st.quota_account.is_terminated_by_quota() {
                        st.enter_scope(|| drop(det_args));
                        return Ok(IsolateOutcome::Terminated(
                            IsolateExitReason::MemoryQuotaExceeded(
                                st.quota_account.last_refusal_kind(),
                            ),
                        ));
                    }
                    det_args
                }
                Err(err) => {
                    if st.quota_account.is_terminated_by_quota() {
                        return Ok(IsolateOutcome::Terminated(
                            IsolateExitReason::MemoryQuotaExceeded(
                                st.quota_account.last_refusal_kind(),
                            ),
                        ));
                    }
                    return Err(err);
                }
            }
        } else {
            prepare_args()?
        };

        let pid = if let Some(st) = self.isolate_state().cloned() {
            let p =
                st.enter_scope(|| -> Result<dreamvm_core_word::RawWord, IsolateEvalError> {
                    let sim = self.sim_cluster_mut().ok_or_else(|| {
                        IsolateEvalError::InvalidInput(
                            "sandboxed isolate requires single-scheduler mode".to_owned(),
                        )
                    })?;
                    let pid = sim.spawn_beam_mfa(module, function, &det_args);
                    drop(det_args);
                    Ok(pid)
                })?;
            *st.pending_call_pid
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(p);
            p
        } else {
            let sim = self.sim_cluster_mut().ok_or_else(|| {
                IsolateEvalError::InvalidInput(
                    "sandboxed isolate requires single-scheduler mode".to_owned(),
                )
            })?;
            let pid = sim.spawn_beam_mfa(module, function, &det_args);
            drop(det_args);
            pid
        };
        if let Some(sim) = self.sim_cluster_mut() {
            sim.clear_halt_status();
        }
        self.step_fuel_internal(max_reds, Some(pid))
            .map(|(outcome, _)| outcome)
            .map_err(IsolateEvalError::from)
    }

    /// Spawns `module:function(args...)` and runs up to `max_reds` reductions, preempting cleanly
    /// with [`IsolateOutcome::FuelExhausted`] if `max_reds` is exhausted before completion.
    ///
    /// When [`IsolateOutcome::FuelExhausted`] is returned, call [`Self::resume_with_fuel`] to grant
    /// additional reduction tranches until [`IsolateOutcome::Completed`] or [`IsolateOutcome::Terminated`].
    ///
    /// # Errors
    /// Returns [`IsolateBootError`] if cluster execution fails.
    pub fn call_with_fuel(
        &mut self,
        module: &str,
        function: &str,
        args: &[EtfTerm],
        max_reds: u64,
    ) -> Result<IsolateOutcome, IsolateBootError> {
        if self.pending_call().is_some() {
            return Err(IsolateBootError::InvalidConfig(
                IsolateEvalError::CallInProgress.to_string(),
            ));
        }
        let atoms = Arc::clone(self.atoms());
        let check_atoms = || {
            atoms.try_intern(module).is_ok()
                && atoms.try_intern(function).is_ok()
                && args.iter().all(|arg| check_atoms_internable(&atoms, arg))
        };
        let pid = if let Some(st) = self.isolate_state().cloned() {
            let atoms_ok = st.enter_scope(check_atoms);
            if !atoms_ok {
                if st.quota_account.is_terminated_by_quota() {
                    return Ok(IsolateOutcome::Terminated(
                        IsolateExitReason::MemoryQuotaExceeded(
                            st.quota_account.last_refusal_kind(),
                        ),
                    ));
                }
                return Ok(IsolateOutcome::Completed(ExecOutcome::Exception {
                    class: "error".to_owned(),
                    reason: EtfTerm::Atom(erly_symbols::Atom::known("system_limit")),
                }));
            }
            let p = st.enter_scope(|| self.spawn_background_beam_mfa(module, function, args));
            *st.pending_call_pid
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(p);
            p
        } else {
            if !check_atoms() {
                return Ok(IsolateOutcome::Completed(ExecOutcome::Exception {
                    class: "error".to_owned(),
                    reason: EtfTerm::Atom(erly_symbols::Atom::known("system_limit")),
                }));
            }
            self.spawn_background_beam_mfa(module, function, args)
        };
        if let Some(sim) = self.sim_cluster_mut() {
            sim.clear_halt_status();
        }
        self.step_fuel_internal(max_reds, Some(pid))
            .map(|(outcome, _)| outcome)
    }

    /// Resumes a previously preempted [`Self::call_with_fuel`] invocation (or steps runnable
    /// background processes) for up to `max_reds` additional reductions.
    ///
    /// # Errors
    /// Returns [`IsolateBootError`] if cluster execution fails.
    pub fn resume_with_fuel(&mut self, max_reds: u64) -> Result<IsolateOutcome, IsolateBootError> {
        self.run_with_fuel(max_reds)
    }

    /// Steps all runnable processes in this VM/isolate for up to `max_reds` reductions.
    ///
    /// # Errors
    /// Returns [`IsolateBootError`] if cluster execution fails.
    pub fn run_with_fuel(&mut self, max_reds: u64) -> Result<IsolateOutcome, IsolateBootError> {
        self.run_with_fuel_counted(max_reds)
            .map(|(outcome, _)| outcome)
    }

    /// [`Self::run_with_fuel`], also returning the reductions the step consumed,
    /// whatever its outcome.
    pub(crate) fn run_with_fuel_counted(
        &mut self,
        max_reds: u64,
    ) -> Result<(IsolateOutcome, u64), IsolateBootError> {
        self.step_fuel_internal(max_reds, self.pending_call())
    }

    fn pending_call(&self) -> Option<RawWord> {
        self.isolate_state().and_then(|st| {
            *st.pending_call_pid
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        })
    }

    fn clear_pending_call(&mut self) {
        if let Some(st) = self.isolate_state() {
            *st.pending_call_pid
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
        if let Some(sim) = self.sim_cluster_mut() {
            sim.set_target_actor(None);
        }
    }

    /// Cancel the watched call and reap its actor, if present.
    pub fn cancel_call(&mut self) -> bool {
        let Some(pid) = self.pending_call() else {
            return false;
        };
        let state = self.isolate_state().cloned();
        if let Some(state) = state
            && let Some(sim) = self.sim_cluster_mut()
        {
            state.enter_scope(|| sim.abort_call_actor(pid));
        }
        self.clear_pending_call();
        true
    }

    fn step_fuel_internal(
        &mut self,
        max_reds: u64,
        target: Option<RawWord>,
    ) -> Result<(IsolateOutcome, u64), IsolateBootError> {
        let (outcome, consumed_reds) = self.step_watched(max_reds, target, |vm, pid| {
            vm.project_completed_actor_pub(pid)
        })?;
        let outcome = match outcome {
            TypedIsolateOutcome::Completed(value) => IsolateOutcome::Completed(value),
            TypedIsolateOutcome::Idle { consumed_reds } => IsolateOutcome::Idle { consumed_reds },
            TypedIsolateOutcome::FuelExhausted { consumed_reds } => {
                IsolateOutcome::FuelExhausted { consumed_reds }
            }
            TypedIsolateOutcome::Terminated(reason) => IsolateOutcome::Terminated(reason),
        };
        Ok((outcome, consumed_reds))
    }

    fn step_watched<T>(
        &mut self,
        max_reds: u64,
        target: Option<RawWord>,
        project: impl FnOnce(&Self, RawWord) -> T,
    ) -> Result<(TypedIsolateOutcome<T>, u64), IsolateBootError> {
        if let Some(sim) = self.sim_cluster_mut() {
            sim.set_target_actor(target);
        }
        let outcome = match self.drive_cluster_with_fuel(max_reds)? {
            ClusterFuelStep::QuotaTerminated { consumed_reds } => {
                self.clear_pending_call();
                let kind = self
                    .isolate_state()
                    .and_then(|st| st.quota_account.last_refusal_kind());
                (
                    TypedIsolateOutcome::Terminated(IsolateExitReason::MemoryQuotaExceeded(kind)),
                    consumed_reds,
                )
            }
            ClusterFuelStep::Halted {
                status,
                consumed_reds,
            } => {
                self.clear_pending_call();
                (
                    TypedIsolateOutcome::Terminated(IsolateExitReason::Halted(status)),
                    consumed_reds,
                )
            }
            ClusterFuelStep::FuelExhausted { consumed_reds } => (
                TypedIsolateOutcome::FuelExhausted { consumed_reds },
                consumed_reds,
            ),
            ClusterFuelStep::TargetCompleted { consumed_reds }
            | ClusterFuelStep::Quiescent { consumed_reds } => {
                let completed = target.filter(|&pid| {
                    self.sim_cluster_ref()
                        .is_some_and(|sim| sim.has_completed_record(pid))
                });
                let outcome = if let Some(pid) = completed {
                    self.clear_pending_call();
                    TypedIsolateOutcome::Completed(project(self, pid))
                } else {
                    TypedIsolateOutcome::Idle { consumed_reds }
                };
                (outcome, consumed_reds)
            }
        };
        Ok(outcome)
    }

    /// Captures a forensic [`CrashDump`] strictly partitioned to this VM/isolate's own processes,
    /// atoms (`FrozenAtomBase` + private `delta_atoms`), modules, and ETS tables, redacting
    /// stack, dictionary, and mailbox dumps to `"<redacted>"` for any process with
    /// `process_flag(sensitive, true)`.
    ///
    /// A VM on the pooled multi-scheduler backend lists its schedulers and
    /// reports `process_count`, but its per-process and run-queue sections stay
    /// empty: those live on the worker threads. A
    /// [`POOLED_PROCESS_LISTING_UNAVAILABLE`] truncation marker, whose count is
    /// the live processes left out, tells a reader the empty listing is
    /// unavailable rather than a system without processes.
    #[cfg(feature = "logging")]
    #[must_use]
    pub fn capture_crashdump(&self, slogan: &str) -> CrashDump {
        let mut dump = CrashDump::new(
            slogan,
            "1970-01-01T00:00:00Z",
            concat!("DREAM ", env!("CARGO_PKG_VERSION"), " [64-bit]"),
        );
        let atoms = self.atoms();
        dump.atom_count = Some(atoms.len() as u64);
        let mut all_atom_names = Vec::with_capacity(atoms.len());
        for idx in 1..=atoms.len() {
            if let Some(s) = atoms.resolve(idx as u32) {
                all_atom_names.push(s);
            }
        }
        dump.atoms = all_atom_names;

        let cs = self.code_server();
        for mod_atom in cs.loaded_module_atoms() {
            if let Some(name) = atoms.resolve(mod_atom) {
                let sz = cs
                    .active_id_of(mod_atom)
                    .and_then(|id| cs.get_by_id(id))
                    .map(|m| (m.insns.len() * 8) as u64);
                dump.modules.push(ModuleInfo {
                    name,
                    current_size_bytes: sz,
                    old_size_bytes: None,
                });
            }
        }

        #[cfg(feature = "ets")]
        {
            let (_, ets_snaps) = self.ets_registry().export_boot_snapshot();
            for t in &ets_snaps {
                let owner = if let Some((_, _, slot_idx)) = t.owner_pid.as_pid() {
                    format!("<0.{slot_idx}.0>")
                } else {
                    "<0.0.0>".to_owned()
                };
                let name = atoms
                    .resolve(t.name_atom)
                    .unwrap_or_else(|| format!("ets_{}", t.id_num));
                let table_type = match t.table_type {
                    dreamvm_ets::registry::TableType::Set => "set",
                    dreamvm_ets::registry::TableType::OrderedSet => "ordered_set",
                    dreamvm_ets::registry::TableType::Bag => "bag",
                    dreamvm_ets::registry::TableType::DuplicateBag => "duplicate_bag",
                }
                .to_owned();
                dump.ets_tables.push(EtsTableInfo {
                    owner,
                    name,
                    table_type,
                    object_count: Some(live_object_count(&t.rows)),
                    words: None,
                });
            }
        }

        let reg_map: HashMap<u64, String> = self
            .dir()
            .export_registered_names()
            .into_iter()
            .filter_map(|(a, p)| atoms.resolve(a).map(|s| (p.0, s)))
            .collect();

        let mut isolate_procs = Vec::new();
        if let Some(sim) = self.sim_cluster_ref() {
            for shard in &sim.shards {
                dump.schedulers.push(SchedulerInfo {
                    id: u32::from(shard.sched_id) + 1,
                    current_process: None,
                    run_queue_len: Some(shard.run_queue.len() as u64),
                    reductions: None,
                    turns: None,
                });
                let mut active = shard.active_slot_indices.clone();
                active.sort_unstable();
                for slot_idx in active {
                    let Some(Some(actor)) = shard.slots.get(slot_idx as usize) else {
                        continue;
                    };
                    if matches!(
                        actor.hot.status,
                        ActorStatus::Completed | ActorStatus::Faulted
                    ) {
                        continue;
                    }
                    let pid_str = format!("<0.{slot_idx}.0>");
                    let state = match actor.hot.status {
                        ActorStatus::Runnable => "Scheduled",
                        ActorStatus::WaitingRecv
                        | ActorStatus::WaitingTimer
                        | ActorStatus::WaitingNative => "Waiting",
                        ActorStatus::Suspended => "Suspended",
                        ActorStatus::Completed | ActorStatus::Faulted => "Exiting",
                    }
                    .to_owned();
                    let spawned_as = self
                        .dir()
                        .slot_for_pid(actor.hot.pid)
                        .and_then(|s| s.initial_call())
                        .and_then(|(m, f, a)| {
                            Some(format!("{}:{}/{a}", atoms.resolve(m)?, atoms.resolve(f)?))
                        });
                    let current_function = match &actor.exec.home {
                        ExecutionHome::Beam(beam) => {
                            let m = cs.get_by_id(beam.active_mod_id).unwrap_or(&beam.module);
                            m.function_containing_pc(actor.hot.pc).and_then(|fn_e| {
                                Some(format!(
                                    "{}:{}/{}",
                                    atoms.resolve(m.name_atom)?,
                                    atoms.resolve(fn_e.fun_atom)?,
                                    fn_e.arity
                                ))
                            })
                        }
                        _ => None,
                    };
                    let stack_words = match &actor.exec.home {
                        ExecutionHome::Beam(beam) => beam.saved_words.len(),
                        _ => 0,
                    };
                    let heap_words =
                        actor.exec.heap.young_top + actor.exec.heap.old_top + stack_words;
                    let mq_len = actor.exec.mailbox.unread_len(actor.hot.msg_head) as u64;
                    dump.processes.push(ProcessInfo {
                        pid: pid_str.clone(),
                        registered_name: reg_map.get(&actor.hot.pid.0).cloned(),
                        state,
                        spawned_as,
                        current_function: current_function.clone(),
                        reductions: Some(actor.hot.total_reds),
                        stack_heap_words: Some(heap_words as u64),
                        message_queue_len: Some(mq_len),
                    });

                    let is_sensitive = actor
                        .exec
                        .cold_suspended
                        .as_ref()
                        .is_some_and(|c| c.sensitive);
                    if is_sensitive {
                        isolate_procs.push(IsolateProcessForensics {
                            pid: pid_str,
                            sensitive_redacted: true,
                            stack_dump: "<<\"<redacted>\">>".to_owned(),
                            dictionary_dump: "<<\"<redacted>\">>".to_owned(),
                            messages_dump: "<<\"<redacted>\">>".to_owned(),
                        });
                    } else {
                        let stack_dump = current_function.unwrap_or_else(|| "[]".to_owned());
                        let dict_entries: Vec<String> = actor
                            .exec
                            .heap
                            .process_dict_slice()
                            .iter()
                            .map(|&(k, v)| {
                                let ks = actor
                                    .exec
                                    .heap
                                    .with_turn_read(k, |r, _| {
                                        format_forensic_etf(
                                            &crate::core_vm::raw_word_to_etf_with_code(
                                                r,
                                                atoms,
                                                Some(&cs),
                                                k,
                                            ),
                                        )
                                    })
                                    .unwrap_or_else(|| format!("{:#x}", k.0));
                                let vs = actor
                                    .exec
                                    .heap
                                    .with_turn_read(v, |r, _| {
                                        format_forensic_etf(
                                            &crate::core_vm::raw_word_to_etf_with_code(
                                                r,
                                                atoms,
                                                Some(&cs),
                                                v,
                                            ),
                                        )
                                    })
                                    .unwrap_or_else(|| format!("{:#x}", v.0));
                                format!("{ks}=>{vs}")
                            })
                            .collect();
                        let msg_entries: Vec<String> = actor
                            .exec
                            .mailbox
                            .entries
                            .iter()
                            .skip(actor.hot.msg_head as usize)
                            .filter(|&&w| w != RawWord(dreamvm_core_word::ERR_SENTINEL_TAG))
                            .map(|&w| {
                                actor
                                    .exec
                                    .heap
                                    .with_turn_read(w, |r, _| {
                                        format_forensic_etf(
                                            &crate::core_vm::raw_word_to_etf_with_code(
                                                r,
                                                atoms,
                                                Some(&cs),
                                                w,
                                            ),
                                        )
                                    })
                                    .unwrap_or_else(|| format!("{:#x}", w.0))
                            })
                            .collect();
                        isolate_procs.push(IsolateProcessForensics {
                            pid: pid_str,
                            sensitive_redacted: false,
                            stack_dump,
                            dictionary_dump: format!("[{}]", dict_entries.join(", ")),
                            messages_dump: format!("[{}]", msg_entries.join(", ")),
                        });
                    }
                }
            }
        } else {
            // The pooled backend's shards live on their worker threads, so
            // neither run queues nor per-process state can be read from here.
            // Report the scheduler set and leave the rest unavailable instead
            // of presenting an empty system; `process_count` below says how
            // many live processes the empty listing leaves out, and the marker
            // says the listing is unavailable rather than empty.
            dump.schedulers = (1..=self.dir().num_schedulers())
                .map(|id| SchedulerInfo {
                    id: id as u32,
                    current_process: None,
                    run_queue_len: None,
                    reductions: None,
                    turns: None,
                })
                .collect();
            dump.truncations.push(TruncationMarker {
                reason: POOLED_PROCESS_LISTING_UNAVAILABLE.to_owned(),
                omitted_bytes: self.dir().process_count() as u64,
            });
        }
        dump.process_count = Some(self.dir().process_count() as u64);

        if let Some(snap) = self.isolate_quota_snapshot() {
            dump.memory = Some(MemoryStats {
                total: Some(snap.total_bytes() as u64),
                processes: Some(snap.processes_bytes as u64),
                processes_used: Some(snap.processes_bytes as u64),
                system: None,
                atom: Some(snap.atom_bytes as u64),
                atom_used: Some(snap.atom_bytes as u64),
                binary: Some(snap.binary_bytes as u64),
                code: Some(snap.code_bytes as u64),
                ets: Some(snap.ets_bytes as u64),
            });
        }

        let delta_atoms: Vec<String> = atoms.delta_atoms().into_iter().map(|(_, s)| s).collect();
        dump.isolate_forensics = Some(IsolateForensicsSection {
            isolate_id: self.isolate_id().map(|i| i.0),
            frozen_atom_count: atoms.frozen_len(),
            delta_atoms,
            processes: isolate_procs,
        });
        dump
    }
}

#[cfg(feature = "logging")]
fn format_forensic_etf(term: &EtfTerm) -> String {
    match term {
        EtfTerm::Atom(a) => a.as_str().to_owned(),
        EtfTerm::SmallInteger(n) => n.to_string(),
        EtfTerm::Integer(n) => n.to_string(),
        EtfTerm::Binary(bytes) => {
            if let Ok(s) = core::str::from_utf8(bytes)
                && !s.chars().any(char::is_control)
            {
                format!("<<{s:?}>>")
            } else {
                let preview = &bytes[..bytes.len().min(32)];
                format!("<<{} bytes: {preview:02x?}>>", bytes.len())
            }
        }
        EtfTerm::Tuple(elems) => {
            let parts: Vec<String> = elems.iter().map(format_forensic_etf).collect();
            format!("{{{}}}", parts.join(", "))
        }
        EtfTerm::Nil => "[]".to_owned(),
        EtfTerm::List { elements, tail } => {
            let parts: Vec<String> = elements.iter().map(format_forensic_etf).collect();
            if matches!(tail.as_ref(), EtfTerm::Nil) {
                format!("[{}]", parts.join(", "))
            } else {
                format!("[{} | {}]", parts.join(", "), format_forensic_etf(tail))
            }
        }
        EtfTerm::Map(pairs) => {
            let parts: Vec<String> = pairs
                .iter()
                .map(|(k, v)| format!("{}=>{}", format_forensic_etf(k), format_forensic_etf(v)))
                .collect();
            format!("#{{{}}}", parts.join(", "))
        }
        other => format!("{other:?}"),
    }
}

// ============================================================================
// Explicit Cross-Isolate `IsolateBridge`
// ============================================================================

/// Errors returned by [`IsolateEndpoint::send`] and [`IsolateEndpoint::deliver_next_to_registered`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum IsolateBridgeError {
    /// Serialized ETF payload exceeded `max_message_bytes`.
    #[error("cross-isolate message ({actual_bytes} B) exceeds max_message_bytes ({max_bytes} B)")]
    MessageTooLarge {
        /// Encoded payload size.
        actual_bytes: usize,
        /// Configured channel limit.
        max_bytes: usize,
    },
    /// Peer endpoint was closed.
    #[error("isolate bridge channel is closed")]
    Closed,
    /// The endpoint belongs to a different isolate.
    #[error("isolate bridge endpoint belongs to a different isolate")]
    EndpointMismatch,
    /// The bridge cannot transfer this kind of term.
    #[error("isolate bridge cannot transfer {0}")]
    UnsupportedTerm(&'static str),
    /// The Rust value could not be encoded.
    #[error("cannot encode bridge message: {0}")]
    Encode(#[from] EncodeError),
    /// The bridge message could not be decoded.
    #[error("cannot decode bridge message: {0}")]
    Decode(#[from] DecodeError),
    /// Target registered name or PID is not alive in the receiving isolate.
    #[error("target process or registered name `{0}` is not alive in destination isolate")]
    NoTarget(String),
    /// Receiver isolate atom or memory quota rejected materialization of the message.
    #[error("destination isolate quota rejected message materialization")]
    QuotaRejected,
}

/// One direction of a bridge. Closure lives under the same mutex as the queue
/// so that admission and closure are totally ordered: a message is either
/// queued before `close` returns or refused with [`IsolateBridgeError::Closed`].
struct BridgeQueue {
    max_message_bytes: usize,
    state: Mutex<BridgeQueueState>,
    audit: Option<Arc<dyn AuditSink>>,
}

#[derive(Default)]
struct BridgeQueueState {
    messages: VecDeque<(IsolateId, Vec<u8>)>,
    closed: bool,
}

impl BridgeQueue {
    fn lock(&self) -> std::sync::MutexGuard<'_, BridgeQueueState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// One directional/bidirectional endpoint of an explicit [`IsolateBridge`] capability channel.
///
/// Messages cross between isolates strictly by value via canonical ETF encoding (`erly_etf`),
/// ensuring that private delta atoms (`>= N_frozen`) are transmitted by their UTF-8 string names
/// and interned fresh against the destination isolate's own `SplitAtomTable` and quota (`0` raw
/// atom ID aliasing, `0` shared heap pointers, `0` forged PIDs/ColdHandles).
#[derive(Clone)]
pub struct IsolateEndpoint {
    owner_id: IsolateId,
    peer_id: IsolateId,
    tx: Arc<BridgeQueue>,
    rx: Arc<BridgeQueue>,
}

impl core::fmt::Debug for IsolateEndpoint {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("IsolateEndpoint")
            .field("owner_id", &self.owner_id)
            .field("peer_id", &self.peer_id)
            .finish()
    }
}

/// Factory for explicit host-mediated point-to-point channels between two sandboxed isolates.
pub struct IsolateBridge;

impl IsolateBridge {
    /// Creates a connected bidirectional pair `(endpoint_a, endpoint_b)` bounded by `max_message_bytes`.
    #[must_use]
    pub fn pair(
        isolate_a: IsolateId,
        isolate_b: IsolateId,
        max_message_bytes: usize,
        audit: Option<Arc<dyn AuditSink>>,
    ) -> (IsolateEndpoint, IsolateEndpoint) {
        let q_a_to_b = Arc::new(BridgeQueue {
            max_message_bytes,
            state: Mutex::default(),
            audit: audit.clone(),
        });
        let q_b_to_a = Arc::new(BridgeQueue {
            max_message_bytes,
            state: Mutex::default(),
            audit,
        });
        (
            IsolateEndpoint {
                owner_id: isolate_a,
                peer_id: isolate_b,
                tx: Arc::clone(&q_a_to_b),
                rx: Arc::clone(&q_b_to_a),
            },
            IsolateEndpoint {
                owner_id: isolate_b,
                peer_id: isolate_a,
                tx: q_b_to_a,
                rx: q_a_to_b,
            },
        )
    }
}

impl IsolateEndpoint {
    /// Encode, sanitize, and send a typed Rust value to this endpoint's peer.
    ///
    /// # Errors
    ///
    /// Returns an error if the value cannot cross the bridge, exceeds the byte
    /// limit, or the channel is closed.
    pub fn send<T: Encode>(&self, value: &T) -> Result<usize, IsolateBridgeError> {
        if self.tx.lock().closed {
            return Err(IsolateBridgeError::Closed);
        }
        let term = OwnedTerm::encode(value)?;
        self.send_term(term.to_etf()?)
    }

    /// Sanitize and send an ETF value to this endpoint's peer. Pids, ports
    /// and references become `undefined`. Closures and native records are refused.
    ///
    /// # Errors
    ///
    /// Returns an error if the term cannot cross the bridge, exceeds the byte
    /// limit, or the channel is closed.
    pub fn send_etf(&self, term: &EtfTerm) -> Result<usize, IsolateBridgeError> {
        if self.tx.lock().closed {
            return Err(IsolateBridgeError::Closed);
        }
        self.send_term(term.clone())
    }

    fn send_term(&self, term: EtfTerm) -> Result<usize, IsolateBridgeError> {
        let sanitized = sanitize_cross_isolate_etf(term)?;
        let encoded = erly_etf::encode_with_prefix(&sanitized);
        let actual_bytes = encoded.len();
        if actual_bytes > self.tx.max_message_bytes {
            self.record_audit(self.owner_id, self.peer_id, actual_bytes, false);
            return Err(IsolateBridgeError::MessageTooLarge {
                actual_bytes,
                max_bytes: self.tx.max_message_bytes,
            });
        }
        {
            // Re-check under the admission lock: `close` may have run while
            // the term was being encoded.
            let mut tx = self.tx.lock();
            if tx.closed {
                return Err(IsolateBridgeError::Closed);
            }
            tx.messages.push_back((self.owner_id, encoded));
        }
        self.record_audit(self.owner_id, self.peer_id, actual_bytes, true);
        Ok(actual_bytes)
    }

    fn pop(&self, vm: &VmIsolate) -> Result<Option<Vec<u8>>, IsolateBridgeError> {
        if vm.isolate_id() != Some(self.owner_id) {
            return Err(IsolateBridgeError::EndpointMismatch);
        }
        let mut rx = self.rx.lock();
        match rx.messages.pop_front() {
            Some((_, bytes)) => Ok(Some(bytes)),
            None if rx.closed => Err(IsolateBridgeError::Closed),
            None => Ok(None),
        }
    }

    fn decode_wire(bytes: &[u8]) -> Result<EtfTerm, IsolateBridgeError> {
        erly_etf::decode_with_prefix(bytes).map_err(|_| {
            DecodeError::WrongType {
                expected: "valid ETF bridge message",
                actual: "invalid ETF",
            }
            .into()
        })
    }

    /// Receive the next message as ETF after admission under the destination's quotas.
    ///
    /// # Errors
    ///
    /// Returns an error for an endpoint owned by another isolate, a drained
    /// closed channel, or a quota or decode failure.
    pub fn recv_etf(&self, vm: &VmIsolate) -> Result<Option<EtfTerm>, IsolateBridgeError> {
        let Some(bytes) = self.pop(vm)? else {
            return Ok(None);
        };
        let st = vm
            .isolate_state()
            .ok_or(IsolateBridgeError::EndpointMismatch)?;
        st.enter_scope(|| {
            if st.quota_account.is_terminated_by_quota() {
                return Err(IsolateBridgeError::QuotaRejected);
            }
            let wire = st
                .quota_account
                .try_reserve_total_bytes(bytes.len())
                .ok_or(IsolateBridgeError::QuotaRejected)?;
            let term = Self::decode_wire(&bytes)?;
            drop(wire);
            let slab = Self::materialize(vm, &term).map_err(|error| match error {
                EncodeError::SystemLimit => IsolateBridgeError::QuotaRejected,
                error => error.into(),
            })?;
            let admitted =
                !st.quota_account.is_terminated_by_quota() && st.quota_account.check_total_bytes(0);
            drop(slab);
            if !admitted {
                return Err(IsolateBridgeError::QuotaRejected);
            }
            Ok(Some(term))
        })
    }

    /// Receive the next message as a detached term after admitting it to the destination.
    ///
    /// # Errors
    ///
    /// Returns an error if the destination cannot receive or detach the message.
    pub fn recv_raw(&self, vm: &VmIsolate) -> Result<Option<OwnedTerm>, IsolateBridgeError> {
        let Some(term) = self.recv_etf(vm)? else {
            return Ok(None);
        };
        // The returned slab belongs to the Rust caller. Release the charged
        // admission copy inside the destination scope before exporting it.
        dreamvm_core_heap::quota::with_isolate_quota(None, || {
            let slab = Self::materialize(vm, &term)?;
            let cs = vm.code_server();
            Ok(Some(OwnedTerm::from_vm_slab(
                slab,
                Arc::clone(vm.atoms()),
                None,
                Some(Arc::clone(&cs.nodes)),
                Atom::known("nonode@nohost"),
                0,
            )))
        })
    }

    fn materialize(
        vm: &VmIsolate,
        term: &EtfTerm,
    ) -> Result<dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab, EncodeError> {
        let cs = vm.code_server();
        dreamvm_nif::encode_to_detached_slab_with_node(
            term,
            Arc::clone(vm.atoms()),
            None,
            Some(&cs.nodes),
            &Atom::known("nonode@nohost"),
            0,
        )
    }

    /// Pops the next queued message on this endpoint, decodes it inside `dest_vm`'s `SplitAtomTable`
    /// and `IsolateQuotaAccount` scope, and delivers it to `registered_target` inside `dest_vm`.
    ///
    /// # Errors
    /// Returns [`IsolateBridgeError`] if no target is registered under `registered_target` or if
    /// `dest_vm`'s atom/memory quota rejects materializing the message.
    #[doc(hidden)]
    pub fn deliver_next_to_registered(
        &self,
        dest_vm: &mut VmIsolate,
        registered_target: &str,
    ) -> Result<bool, IsolateBridgeError> {
        let Some(bytes) = self.pop(dest_vm)? else {
            return Ok(false);
        };
        let decoded = Self::decode_wire(&bytes)?;
        let Some(name_atom) = dest_vm.atoms().lookup(registered_target) else {
            return Err(IsolateBridgeError::NoTarget(registered_target.to_owned()));
        };
        let Some(target_pid) = dest_vm.dir().whereis_name(name_atom) else {
            return Err(IsolateBridgeError::NoTarget(registered_target.to_owned()));
        };

        // Check that all atoms in `decoded` can be interned within `dest_vm`'s `SplitAtomTable` delta cap!
        let atoms = Arc::clone(dest_vm.atoms());
        let lits = dest_vm.code_server().global_literals();
        let det_res = if let Some(st) = dest_vm.isolate_state().cloned() {
            st.enter_scope(|| try_etf_to_detached_checked(&atoms, &lits, &decoded))
        } else {
            try_etf_to_detached_checked(&atoms, &lits, &decoded)
        };
        let Some(payload) = det_res else {
            return Err(IsolateBridgeError::QuotaRejected);
        };
        let sent = dest_vm.dir().send_signal(
            target_pid,
            SignalEnvelope::Message {
                from: RawWord::nil(),
                payload,
            },
        );
        if !sent {
            return Err(IsolateBridgeError::NoTarget(registered_target.to_owned()));
        }
        Ok(true)
    }

    /// Closes this bridge channel in both directions. Later sends fail with
    /// [`IsolateBridgeError::Closed`]; messages queued before the close stay
    /// receivable.
    pub fn close(&self) {
        self.tx.lock().closed = true;
        self.rx.lock().closed = true;
    }

    fn record_audit(&self, from: IsolateId, to: IsolateId, encoded_bytes: usize, accepted: bool) {
        if let Some(ref sink) = self.tx.audit {
            sink.record(AuditRecord {
                isolate_id: from.0,
                event: AuditEvent::BridgeTransfer {
                    from_isolate: from.0,
                    to_isolate: to.0,
                    encoded_bytes,
                    accepted,
                },
            });
        }
    }
}

fn sanitize_cross_isolate_etf(mut term: EtfTerm) -> Result<EtfTerm, IsolateBridgeError> {
    let mut pending = vec![&mut term];
    while let Some(value) = pending.pop() {
        match value {
            EtfTerm::NewFun(_) => return Err(IsolateBridgeError::UnsupportedTerm("closures")),
            EtfTerm::NativeRecord(_) => {
                return Err(IsolateBridgeError::UnsupportedTerm("native records"));
            }
            EtfTerm::Pid(_) | EtfTerm::Port(_) | EtfTerm::Reference(_) => {
                *value = EtfTerm::Atom(Atom::known("undefined"));
            }
            EtfTerm::Tuple(elems) => pending.extend(elems),
            EtfTerm::List { elements, tail } => {
                pending.extend(elements);
                pending.push(tail);
            }
            EtfTerm::Map(pairs) => {
                for (key, value) in pairs {
                    pending.push(key);
                    pending.push(value);
                }
            }
            EtfTerm::Atom(_)
            | EtfTerm::Binary(_)
            | EtfTerm::BitBinary(_)
            | EtfTerm::BigInt(_)
            | EtfTerm::Integer(_)
            | EtfTerm::SmallInteger(_)
            | EtfTerm::Float(_)
            | EtfTerm::Nil
            | EtfTerm::Export(_) => {}
        }
    }
    Ok(term)
}

fn check_atoms_internable(atoms: &AtomTable, term: &EtfTerm) -> bool {
    match term {
        EtfTerm::Atom(a) => atoms.try_intern(a.as_str()).is_ok(),
        EtfTerm::Tuple(elems) => elems.iter().all(|e| check_atoms_internable(atoms, e)),
        EtfTerm::List { elements, tail } => {
            elements.iter().all(|e| check_atoms_internable(atoms, e))
                && check_atoms_internable(atoms, tail)
        }
        EtfTerm::Map(pairs) => pairs
            .iter()
            .all(|(k, v)| check_atoms_internable(atoms, k) && check_atoms_internable(atoms, v)),
        EtfTerm::Export(exp) => {
            atoms.try_intern(exp.module.as_str()).is_ok()
                && atoms.try_intern(exp.function.as_str()).is_ok()
        }
        EtfTerm::NewFun(nf) => {
            atoms.try_intern(nf.module.as_str()).is_ok()
                && nf
                    .free_vars
                    .iter()
                    .all(|fv| check_atoms_internable(atoms, fv))
        }
        EtfTerm::NativeRecord(rec) => {
            atoms.try_intern(rec.module.as_str()).is_ok()
                && atoms.try_intern(rec.name.as_str()).is_ok()
                && rec.fields.iter().all(|(k, v)| {
                    atoms.try_intern(k.as_str()).is_ok() && check_atoms_internable(atoms, v)
                })
        }
        _ => true,
    }
}

fn try_etf_to_detached_checked(
    atoms: &AtomTable,
    lits: &dreamvm_core_heap::literal_pool::LiteralSnapshot,
    term: &EtfTerm,
) -> Option<dreamvm_core_actor::DetachedTerm> {
    if !check_atoms_internable(atoms, term) {
        return None;
    }
    Some(crate::core_vm::etf_to_detached(atoms, lits, term))
}

// ============================================================================
// Multi-Tenant Fair `IsolateSchedulerPool`
// ============================================================================

struct PoolSlot {
    vm: VmIsolate,
    remaining_window_reds: u64,
    terminated: Option<IsolateExitReason>,
    last_outcome: Option<TypedIsolateOutcome<Result<OwnedTerm, CompletionError>>>,
}

/// Multi-tenant turn-slicing scheduler multiplexing `N` sandboxed [`VmIsolate`] isolates
/// fairly without allowing a runaway loop in one tenant to starve siblings.
#[derive(Default)]
pub struct IsolateSchedulerPool {
    slots: Vec<PoolSlot>,
    cursor: usize,
}

impl core::fmt::Debug for IsolateSchedulerPool {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("IsolateSchedulerPool")
            .field("isolate_count", &self.slots.len())
            .finish()
    }
}

impl IsolateSchedulerPool {
    /// Creates an empty [`IsolateSchedulerPool`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a sandboxed [`VmIsolate`] in the pool and returns its slot index.
    pub fn add_isolate(&mut self, vm: VmIsolate) -> usize {
        let max_win = vm
            .isolate_state()
            .map_or(200_000, |st| st.config.fuel.max_reds_per_window);
        let idx = self.slots.len();
        self.slots.push(PoolSlot {
            vm,
            remaining_window_reds: max_win,
            terminated: None,
            last_outcome: None,
        });
        idx
    }

    /// Borrows isolate at `slot_idx`.
    #[must_use]
    pub fn get(&self, slot_idx: usize) -> Option<&VmIsolate> {
        self.slots.get(slot_idx).map(|s| &s.vm)
    }

    /// Mutably borrows isolate at `slot_idx`.
    pub fn get_mut(&mut self, slot_idx: usize) -> Option<&mut VmIsolate> {
        self.slots.get_mut(slot_idx).map(|s| &mut s.vm)
    }

    /// Most recent outcome for `slot_idx`, with any completed value detached.
    #[must_use]
    pub fn last_outcome(
        &self,
        slot_idx: usize,
    ) -> Option<Result<TypedIsolateOutcome, IsolateEvalError>> {
        Some(
            self.slots
                .get(slot_idx)?
                .last_outcome
                .clone()?
                .try_map(|value| value.map_err(Into::into)),
        )
    }

    /// Most recent outcome for `slot_idx`, with any completed value converted to ETF.
    #[must_use]
    pub fn last_outcome_etf(
        &self,
        slot_idx: usize,
    ) -> Option<Result<TypedIsolateOutcome<EtfTerm>, IsolateEvalError>> {
        let vm = &self.slots.get(slot_idx)?.vm;
        self.last_outcome(slot_idx).map(|outcome| {
            outcome?.try_map(|value| match value.to_etf() {
                Err(DecodeError::WrongType {
                    actual: "local compiled fun",
                    ..
                }) => {
                    let cs = vm.code_server();
                    Ok(value.slab().with_turn_read(&[], |read, root| {
                        crate::core_vm::raw_word_to_etf_with_code(
                            read,
                            vm.atoms(),
                            Some(&cs),
                            root.raw(),
                        )
                    }))
                }
                result => result.map_err(IsolateEvalError::from),
            })
        })
    }

    /// Replenishes every non-terminated isolate's token-bucket window up to its configured `max_reds_per_window`.
    pub fn replenish_window(&mut self) {
        for slot in &mut self.slots {
            if slot.terminated.is_none() {
                slot.remaining_window_reds = slot
                    .vm
                    .isolate_state()
                    .map_or(200_000, |st| st.config.fuel.max_reds_per_window);
            }
        }
    }

    /// Steps one round-robin pass across all active isolates in the pool (`1` slice per isolate),
    /// returning the number of isolates that executed runnable work during this pass.
    ///
    /// # Errors
    /// Returns [`IsolateBootError`] if any isolate encounters an internal JIT/VM error.
    pub fn step_round(&mut self) -> Result<usize, IsolateBootError> {
        let n = self.slots.len();
        if n == 0 {
            return Ok(0);
        }
        let mut active_count = 0usize;
        for offset in 0..n {
            let idx = (self.cursor + offset) % n;
            let slot = &mut self.slots[idx];
            if slot.terminated.is_some() || slot.remaining_window_reds == 0 {
                continue;
            }
            let slice_reds = u64::from(
                slot.vm
                    .isolate_state()
                    .map_or(4_000, |st| st.config.fuel.reds_per_slice),
            )
            .min(slot.remaining_window_reds);
            let target = slot.vm.pending_call();
            let (outcome, consumed_reds) = slot.vm.step_watched(
                slice_reds,
                target,
                VmIsolate::decode_completed::<OwnedTerm>,
            )?;
            // Work done in this slice counts whatever the outcome, including the
            // slice that ends the isolate; a terminated isolate sits out later rounds.
            slot.remaining_window_reds = slot.remaining_window_reds.saturating_sub(consumed_reds);
            if consumed_reds > 0 {
                active_count += 1;
            }
            if let TypedIsolateOutcome::Terminated(reason) = &outcome {
                slot.terminated = Some(reason.clone());
            }
            slot.last_outcome = Some(outcome);
        }
        self.cursor = (self.cursor + 1) % n;
        Ok(active_count)
    }
}
