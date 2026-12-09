#![forbid(unsafe_code)]

//! Assembled virtual machine over the generational `dreamvm-core-*` runtime.
//!
//! [`VmIsolate`] pairs an execution backend (a [`SimCluster`], or with
//! `multi_threaded` a [`MultiSchedulerPool`] of worker schedulers) with the
//! two-generation `dreamvm-core-code` [`CodeServer`], lazy `.beam`
//! autoloading from [`CodePath`] (including embedded OTP and Elixir archives),
//! non-interactive kernel I/O (`user`, `standard_error`, `init`, `user_drv`),
//! and optional native compilation via [`CoreJitBackend`].

pub use crate::core_host::SlicePolicyError;
use std::ffi::{OsStr, OsString};
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use crate::extensions::{ExtensionInitError, InitialExtensions};
use dreamvm_core_actor::DetachedTerm;
#[cfg(feature = "ports")]
use dreamvm_core_actor::port_trace::{AlreadyTraced, PortTraceSink, PortTracer};
use dreamvm_core_bif::{ExtensionError, VmExtensions};
use dreamvm_core_code::beam_loader::load_beam_module_with;
use dreamvm_core_code::{CodeServer, EmbeddedFileType, HostWriteFn};
use dreamvm_core_exec::{MultiSchedulerPool, SimCluster};
use dreamvm_core_heap::TurnRead;
use dreamvm_core_heap::binary::{
    alloc_binary_raw, read_binary, read_binary_bytes_any_offset, read_bits_be_u64,
    sub_bitstring_slice_raw,
};
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::hamt::map_put_raw;
use dreamvm_core_heap::origin_alloc::{AllocCategory, Binary, Code, Ets, OriginAlloc, Processes};
use dreamvm_core_heap::region::{HeapMut, RegionOwner};
use dreamvm_core_heap::term_cmp::collect_map_pairs;
use dreamvm_core_word::erly_bridge::{
    EXT_ID_KIND_PID, EXT_ID_KIND_PORT, erly_pid_to_identity, erly_port_to_identity,
    identity_to_erly_pid, identity_to_erly_port, identity_to_erly_ref, local_raw_word_to_erly_pid,
    local_raw_word_to_erly_port,
};
use dreamvm_core_word::{
    AtomTable, BIG_INT_FLAG_NEGATIVE, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_WIRE_FUN, EMPTY_TUPLE_RAW,
    HDR_BIG_INT, HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT,
    HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN,
    HeaderWord, RawWord, SMALL_MAX, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use erly_etf::{BigInt, BitBinary, EtfFloat, Export, NativeRecord, NewFun, Sign, Term as EtfTerm};
use erly_symbols::{Atom, Pid as EtfPid};

use dreamvm_core_exec::DREAMVM_USER_IO_BEAM;
use sha2::{Digest as _, Sha256};
const DREAMVM_BOOT_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm_boot.beam");
const DREAMVM_DIST_AC_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm_dist_ac.beam");
const DREAMVM_NET_KERNEL_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm_net_kernel.beam");

/// The embedded boot-support modules [`VmIsolate::preload_boot_support_modules`]
/// loads, in load order.
const BOOT_SUPPORT_MODULES: &[(&str, &[u8])] = &[
    ("dreamvm_user_io", DREAMVM_USER_IO_BEAM),
    ("dreamvm_boot", DREAMVM_BOOT_BEAM),
    #[cfg(feature = "logging")]
    (
        "dreamvm_log_handler",
        crate::logging::DREAMVM_LOG_HANDLER_BEAM,
    ),
    ("dreamvm_dist_ac", DREAMVM_DIST_AC_BEAM),
    ("dreamvm_net_kernel", DREAMVM_NET_KERNEL_BEAM),
    (
        "dreamvm_grain",
        crate::support_modules::DREAMVM_GRAIN_MODULE_BEAM,
    ),
];

/// Returns a deterministic SHA-256 fingerprint over all embedded boot-support `.beam` blobs
/// preloaded by [`VmIsolate::preload_boot_support_modules`] and the dirty-job park module
/// every VM loads when it is created, so a boot image that holds an older copy of either is
/// not reused.
#[doc(hidden)]
#[must_use]
pub fn boot_support_modules_fingerprint() -> [u8; 32] {
    let mut hasher = Sha256::new();
    let blobs = BOOT_SUPPORT_MODULES
        .iter()
        .map(|&(_, blob)| blob)
        .chain([crate::support_modules::DIRTY_TYPED_PARK_BEAM]);
    for blob in blobs {
        hasher.update((blob.len() as u64).to_le_bytes());
        hasher.update(blob);
    }
    hasher.finalize().into()
}

/// Retains all linked `CoreBifRegistration` slices across peripheral BIF crates.
pub fn retain_core_bif_registrations() -> usize {
    dreamvm_bif_stdlib::ensure_compiled_pattern_serializer_registered();
    #[allow(unused_mut)]
    let mut total = dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
        + dreamvm_bif_stdlib::core_bif_link_anchor();
    #[cfg(feature = "logging")]
    {
        total += crate::logging::core_bif_link_anchor();
    }
    #[cfg(any(feature = "crypto", feature = "password", feature = "zstd"))]
    {
        total += dreamvm_bif_crypto::core_bif_link_anchor();
    }
    #[cfg(feature = "ets")]
    {
        total += dreamvm_ets::core_bif_link_anchor();
    }
    #[cfg(any(feature = "fs", feature = "net", feature = "os-mon"))]
    {
        total += dreamvm_bif_io::core_bif_link_anchor();
    }
    #[cfg(feature = "grains")]
    {
        total += crate::grain_beam::link_anchor();
    }
    total
}

/// Optional native execution backend injected by upper-layer consumers (such as `dreamvm-cli`).
pub trait CoreJitBackend: Send + Sync {
    /// Drives `cluster` until quiescence, completion of the target actor the
    /// caller set on it ([`SimCluster::set_target_actor`]), or VM halt.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic message if native compilation or execution fails.
    fn run_cluster_until_quiescent(
        &mut self,
        cluster: &mut SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, String>;

    /// Parks `cluster` in single-thread daemon mode until `erlang:halt` (`Some(code)`) or `stop_flag` (`None`).
    ///
    /// # Errors
    ///
    /// Returns a diagnostic message if native compilation fails.
    fn park_cluster_until_halt_or_stop(
        &mut self,
        cluster: &mut SimCluster,
        reduction_budget: u32,
        stop_flag: &core::sync::atomic::AtomicBool,
    ) -> Result<Option<i32>, String> {
        Ok(cluster.park_until_halt_or_stop(reduction_budget, stop_flag, None))
    }

    /// Returns a per-worker BEAM runner factory for `MultiSchedulerPool` (`+S > 1`), if supported.
    fn multi_pool_beam_factory(
        &self,
        reduction_budget: u32,
    ) -> Option<dreamvm_core_exec::cluster::CustomBeamFactory> {
        let _ = reduction_budget;
        None
    }

    /// Returns a per-worker BEAM runner factory backed by a live [`SliceBudgetHandle`].
    ///
    /// Defaults to [`Self::multi_pool_beam_factory`] with the handle's current budget.
    fn multi_pool_beam_factory_with_handle(
        &self,
        slice_budget: SliceBudgetHandle,
    ) -> Option<dreamvm_core_exec::cluster::CustomBeamFactory> {
        self.multi_pool_beam_factory(slice_budget.load_turn_budget())
    }
}

/// Default preemption slice reduction budget per scheduler turn (`4000`).
pub const DEFAULT_SLICE_REDUCTIONS: u32 = dreamvm_core_actor::CONTEXT_REDS;

/// Per-VM scheduler preemption slice policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlicePolicy {
    /// Preempt BEAM processes after `N` reductions per turn (default `4000`).
    Preemptive(NonZeroU32),
    /// Run cooperatively until yield, wait, exit, or halt (`u32::MAX` turn budget).
    Cooperative,
}

impl Default for SlicePolicy {
    fn default() -> Self {
        Self::Preemptive(NonZeroU32::new(DEFAULT_SLICE_REDUCTIONS).expect("4000 is non-zero"))
    }
}

impl SlicePolicy {
    /// Returns `true` when cooperative scheduling is selected.
    #[must_use]
    pub const fn is_cooperative(self) -> bool {
        matches!(self, Self::Cooperative)
    }

    /// Returns the turn reduction budget (`u32::MAX` for cooperative scheduling).
    #[must_use]
    pub const fn turn_budget_or_max(self) -> u32 {
        match self {
            Self::Preemptive(n) => n.get(),
            Self::Cooperative => u32::MAX,
        }
    }

    #[inline]
    const fn as_encoded_u32(self) -> u32 {
        match self {
            Self::Preemptive(n) => n.get(),
            Self::Cooperative => 0,
        }
    }
}

/// Thread-safe read-only view of a VM's live scheduler slice policy.
///
/// Change the policy through the VM's `set_slice_policy` or
/// `set_slice_reductions`; every clone of the handle sees the update.
#[derive(Clone, Debug)]
pub struct SliceBudgetHandle {
    raw: Arc<AtomicU32>,
}

impl Default for SliceBudgetHandle {
    fn default() -> Self {
        Self::new(SlicePolicy::default())
    }
}

impl SliceBudgetHandle {
    /// Creates a new handle initialized from `policy`.
    #[must_use]
    pub fn new(policy: SlicePolicy) -> Self {
        Self {
            raw: Arc::new(AtomicU32::new(policy.as_encoded_u32())),
        }
    }

    /// Loads the effective reduction budget for a single scheduler turn (`u32::MAX` when cooperative).
    #[inline]
    #[must_use]
    pub fn load_turn_budget(&self) -> u32 {
        let v = self.raw.load(Ordering::Relaxed);
        if v == 0 { u32::MAX } else { v }
    }

    /// Returns the active [`SlicePolicy`].
    #[inline]
    #[must_use]
    pub fn policy(&self) -> SlicePolicy {
        NonZeroU32::new(self.raw.load(Ordering::Relaxed))
            .map_or(SlicePolicy::Cooperative, SlicePolicy::Preemptive)
    }

    /// Updates the live slice policy. Only the owning VM's `set_slice_policy`
    /// calls this, because the schedulers also take the change from there.
    #[inline]
    pub(crate) fn store_policy(&self, policy: SlicePolicy) {
        self.raw.store(policy.as_encoded_u32(), Ordering::Relaxed);
    }
}

/// Builds a `MultiSchedulerPool` interpreter runner that reads `slice_budget` live on every turn.
#[doc(hidden)]
#[must_use]
pub fn make_live_interp_beam_factory(
    slice_budget: SliceBudgetHandle,
    initial_pool_budget: u32,
) -> dreamvm_core_exec::cluster::CustomBeamFactory {
    Arc::new(move || {
        use dreamvm_core_actor::{
            Actor, ExecutionHome, LocalTimerWheel, OutboundMsg, PidSlotDirectory, TurnOutcome,
            XRegFile,
        };
        use dreamvm_core_code::{CodeServer, FAULT_BAD_PC, NUM_F_REGS};
        use dreamvm_core_exec::cluster::KernelTurnCtx;
        use dreamvm_core_exec::interp::{InterpTurnEnv, run_turn_with_kernel_osr_tracked};

        let slice_budget = slice_budget.clone();
        Box::new(
            move |actor: &mut Actor,
                  cs: &CodeServer,
                  atoms: &AtomTable,
                  dir: &PidSlotDirectory,
                  xregs: &mut XRegFile,
                  fregs: &mut [f64; NUM_F_REGS],
                  timer_wheel: &mut LocalTimerWheel,
                  outbox: &mut Vec<OutboundMsg>,
                  events: &mut Vec<dreamvm_core_exec::cluster::KernelTurnEvent>,
                  terminate_self: &mut Option<DetachedTerm>,
                  default_young_cap: usize,
                  default_old_cap: usize|
                  -> TurnOutcome {
                let current_budget = slice_budget.load_turn_budget();
                let billed_before = initial_pool_budget.saturating_sub(actor.hot.reds);
                actor.hot.reds = current_budget.saturating_sub(billed_before);
                let start_reds = actor.hot.reds;

                let mut osr_yielded = false;
                let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
                    return TurnOutcome::fault(FAULT_BAD_PC);
                };
                let Some(active_mod) = cs.get_by_id(beam.active_mod_id) else {
                    return TurnOutcome::fault(FAULT_BAD_PC);
                };
                let x_window = xregs.load(&actor.hot.x, &actor.exec.x_ext);
                let mut active_id = beam.active_mod_id;
                let mut env = InterpTurnEnv {
                    raising_bif: None,
                    self_pid: actor.hot.pid,
                    regs: xregs.regs(),
                    x_window,
                    fregs,
                    pc: &mut actor.hot.pc,
                    reductions_left: &mut actor.hot.reds,
                    msg_head: &mut actor.hot.msg_head,
                    save_cursor: &mut actor.hot.save_cursor,
                    heap: &mut actor.exec.heap,
                    gc_reductions: &mut actor.exec.gc_reductions,
                    mailbox: &mut actor.exec.mailbox,
                    cold_suspended: &mut actor.exec.cold_suspended,
                    call_frames: &mut beam.call_frames,
                    catch_frames: &mut beam.catch_frames,
                    saved_words: &mut beam.saved_words,
                    young_stack_watermark: &mut beam.young_stack_watermark,
                    ic_table: &mut beam.ic_table,
                    module: active_mod,
                    active_mod_id: &mut active_id,
                    code_server: Some(cs),
                    atoms: Some(atoms),
                    timer_wheel,
                    outbox,
                };
                let mut kctx = KernelTurnCtx {
                    dir,
                    gates: &mut actor.hot.gates,
                    trap_exit: &mut actor.hot.trap_exit,
                    links: &mut actor.exec.links,
                    monitored_by: &actor.exec.monitors,
                    events,
                    terminate_self: None,
                    default_young_cap,
                    default_old_cap,
                    total_reds_base: actor.hot.total_reds,
                    turn_budget: current_budget,
                    answering_for_rust_home: false,
                };
                let out = run_turn_with_kernel_osr_tracked(
                    &mut env,
                    Some(&mut kctx),
                    false,
                    &mut osr_yielded,
                );
                let x_window = env.x_window;
                *terminate_self = kctx.terminate_self;
                beam.active_mod_id = active_id;
                if let Some(cur_arc) = cs.get_arc_by_id(active_id)
                    && !Arc::ptr_eq(&beam.module, cur_arc)
                {
                    beam.module = Arc::clone(cur_arc);
                }
                xregs.save(x_window, &mut actor.hot.x, &mut actor.exec.x_ext);
                actor.hot.young_top = actor.exec.heap.young_top as u32;
                actor.hot.y_top = beam.saved_words.len() as u32;
                let used = start_reds.saturating_sub(actor.hot.reds);
                actor.hot.reds =
                    initial_pool_budget.saturating_sub(billed_before.saturating_add(used));
                out
            },
        )
    })
}

/// Live and peak byte counts reported by `OriginAlloc` across runtime categories.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VmMemorySnapshot {
    /// Live bytes held by actor heaps, mailboxes, and signal queues.
    pub processes_bytes: usize,
    /// Peak bytes held by actor heaps, mailboxes, and signal queues.
    pub processes_peak_bytes: usize,
    /// Live bytes held by off-heap reference-counted binaries.
    pub binary_bytes: usize,
    /// Peak bytes held by off-heap reference-counted binaries.
    pub binary_peak_bytes: usize,
    /// Live bytes held by loaded bytecode streams and side tables.
    pub code_bytes: usize,
    /// Peak bytes held by loaded bytecode streams and side tables.
    pub code_peak_bytes: usize,
    /// Live bytes held by ETS and persistent-term tables.
    pub ets_bytes: usize,
    /// Peak bytes held by ETS and persistent-term tables.
    pub ets_peak_bytes: usize,
}

impl VmMemorySnapshot {
    /// Reads the current process-wide `OriginAlloc` counters.
    #[must_use]
    pub fn capture() -> Self {
        Self {
            processes_bytes: Processes::live_bytes(),
            processes_peak_bytes: Processes::peak_bytes(),
            binary_bytes: Binary::live_bytes(),
            binary_peak_bytes: Binary::peak_bytes(),
            code_bytes: Code::live_bytes(),
            code_peak_bytes: Code::peak_bytes(),
            ets_bytes: Ets::live_bytes(),
            ets_peak_bytes: Ets::peak_bytes(),
        }
    }

    /// Sum of live bytes across `processes`, `binary`, `code`, and `ets`.
    #[must_use]
    pub const fn total_bytes(&self) -> usize {
        self.processes_bytes
            .saturating_add(self.binary_bytes)
            .saturating_add(self.code_bytes)
            .saturating_add(self.ets_bytes)
    }
}

/// Runtime configuration for [`VmIsolate`].
#[derive(Clone, Debug)]
pub struct VmIsolateConfig {
    /// Number of scheduler shards (`>= 1`).
    pub schedulers: usize,
    /// When `true` and `schedulers > 1`, spawns real OS worker threads (`MultiSchedulerPool`).
    pub multi_threaded: bool,
    /// Turn limit for each top-level call, counted across all schedulers.
    /// `usize::MAX` means no limit.
    pub max_turns: usize,
    /// Whether the standard I/O devices default to `unicode` encoding, which
    /// OTP derives from the locale ([`host_locale_is_utf8`]).
    /// `io:printable_range/0` is separate: it stays `latin1` unless the VM's
    /// settings select `unicode`, as `erl +pc unicode` does.
    pub unicode_stdio: bool,
    /// Deterministic scheduler PRNG seed.
    pub seed: u64,
    /// Process-table capacity (`erl +P`). Spawning past it raises `system_limit`.
    pub process_limit: crate::sdk::ProcessLimit,
    /// Atom-table capacity (`erl +t`). A new atom past it stops the VM with status 1.
    pub atom_limit: crate::sdk::AtomLimit,
    /// The VM's environment table: what `os:getenv/1` reads, `os:putenv/2`
    /// writes, and every child process starts from.
    ///
    /// [`VmIsolateConfig::default`] starts with an empty environment so isolates do not
    /// inherit host OS environment variables unless configured explicitly.
    pub environment: Arc<dreamvm_resources::env_store::EnvStore>,
    /// Per-VM scheduler preemption slice policy (`Preemptive(4000)` by default).
    pub slice_policy: SlicePolicy,
}

impl VmIsolateConfig {
    /// Default deterministic scheduler PRNG seed when none is specified.
    pub const DEFAULT_SEED: u64 = 0xC0DE_2905_2026;

    /// Returns [`Self::default`] populated with a snapshot of the host OS environment.
    #[must_use]
    pub fn with_host_env() -> Self {
        Self::default().inherit_host_env()
    }

    /// Replaces `self.environment` with a snapshot of the host OS environment.
    #[must_use]
    pub fn inherit_host_env(mut self) -> Self {
        self.environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_host());
        self
    }
}

impl Default for VmIsolateConfig {
    fn default() -> Self {
        let schedulers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 8));
        Self {
            schedulers,
            multi_threaded: false,
            max_turns: 2_000_000,
            unicode_stdio: host_locale_is_utf8(),
            seed: Self::DEFAULT_SEED,
            process_limit: crate::sdk::ProcessLimit::DEFAULT,
            atom_limit: crate::sdk::AtomLimit::DEFAULT,
            environment: Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
                core::iter::empty::<(&str, &str)>(),
            )),
            slice_policy: SlicePolicy::default(),
        }
    }
}

/// Whether the host locale's character encoding is UTF-8: the first non-empty
/// of `LC_ALL`, `LC_CTYPE`, or `LANG` (the variables `setlocale(LC_CTYPE, "")`
/// consults) contains a `UTF-8` or `UTF8` marker, case-insensitively. With
/// none set, or a value without the marker (including the `C`/`POSIX`
/// locale, whose encoding OTP reports as `latin1`), this returns `false`.
#[must_use]
pub fn host_locale_is_utf8() -> bool {
    for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Ok(val) = std::env::var(var)
            && !val.is_empty()
        {
            let upper = val.to_ascii_uppercase();
            return upper.contains("UTF-8") || upper.contains("UTF8");
        }
    }
    false
}

/// Outcome of executing an entry call or boot action on [`VmIsolate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecOutcome {
    /// The entry process returned normally with an Erlang term.
    Value(EtfTerm),
    /// The VM halted explicitly via `erlang:halt` or `init:stop` with `status`.
    Halted(i32),
    /// The entry process ended without returning: it raised an uncaught
    /// exception, or another process's exit signal ended it.
    Exception {
        /// Exception class (`"error"`, `"exit"`, or `"throw"`); `"exit"` for
        /// an exit signal.
        class: String,
        /// The raised reason, or the exit signal's reason.
        reason: EtfTerm,
    },
}

/// Errors produced when configuring, booting, loading bytecode into, or driving a [`VmIsolate`].
#[derive(Debug, thiserror::Error)]
pub enum IsolateBootError {
    /// Reading a `.beam` file from disk failed.
    #[error("failed to read {path}: {source}")]
    Io {
        /// Path that failed to read.
        path: String,
        /// Underlying OS I/O error.
        source: std::io::Error,
    },
    /// Parsing or lowering a `.beam` binary failed.
    #[error("failed to load BEAM module ({label}): {detail}")]
    BeamLoad {
        /// Module name or file label.
        label: String,
        /// Diagnostic detail from the bytecode loader or `on_load` hook.
        detail: String,
    },
    /// Driving the native JIT backend failed.
    #[error("JIT execution failed: {0}")]
    Jit(String),
    /// Another VM in this process already owns the process's OS signals.
    #[error("another VM in this process already owns OS signals")]
    OsSignalsOwned,
    /// The OS signal dispatcher could not start.
    #[error("cannot start the OS signal dispatcher: {0}")]
    OsSignalDispatcher(std::io::Error),
    /// An invocation exceeded the configured turn cap without completing.
    #[error("execution of {mfa} exceeded max_turns ({max_turns})")]
    TurnLimitExceeded {
        /// `M:F/A` label of the root call.
        mfa: String,
        /// Configured turn cap.
        max_turns: usize,
    },
    /// Invalid or incompatible slice preemption policy configuration.
    #[error(transparent)]
    SlicePolicy(#[from] SlicePolicyError),
    /// Decoding or rehydrating a [`crate::snapshot::PrevalidatedBootImage`] failed.
    #[error(transparent)]
    SnapshotDecode(#[from] crate::snapshot::SnapshotDecodeError),
    /// A configured extension failed during startup.
    #[error(transparent)]
    ExtensionInit(#[from] ExtensionInitError),
    /// Incompatible builder or isolate configuration options were combined.
    #[error("invalid isolate configuration: {0}")]
    InvalidConfig(String),
    /// Guest code halted the VM, through `erlang:halt` or `init:stop`, before the
    /// operation finished.
    #[error("the VM halted with status {status}")]
    Halted {
        /// Exit status passed to `erlang:halt` or `init:stop`.
        status: i32,
    },
}

/// Builder for configuring and booting a [`VmIsolate`].
#[derive(Debug, Default)]
#[must_use = "a VM isolate builder does nothing until `.build()` is called"]
pub struct VmIsolateBuilder {
    vm_config_override: Option<VmIsolateConfig>,
    schedulers: Option<usize>,
    multi_threaded: Option<bool>,
    max_turns: Option<usize>,
    seed: Option<u64>,
    process_limit: Option<crate::sdk::ProcessLimit>,
    atom_limit: Option<crate::sdk::AtomLimit>,
    slice_policy: Option<SlicePolicy>,
    inherit_host_env: bool,
    isolate_config: Option<crate::isolate::IsolateConfig>,
    boot_image: Option<Arc<crate::snapshot::PrevalidatedBootImage>>,
    beam_modules: Vec<(Vec<u8>, String)>,
    preload_boot_support: Option<bool>,
    extensions: InitialExtensions,
}

impl VmIsolateBuilder {
    /// Creates a new builder with [`VmIsolateConfig::default`] (empty guest environment).
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts the VM with an extension registered under the value's Rust type.
    ///
    /// Extensions are installed before host modules from [`Self::with_beam_module`] load,
    /// so an `on_load` function can read them on both fresh isolates and
    /// [`Self::boot_image`] restores.
    pub fn with_extension<T: std::any::Any + Send + Sync>(self, value: T) -> Self {
        self.with_extension_arc(Arc::new(value))
    }

    /// Register a shared extension under `T`. Passing `Arc<T>` to
    /// [`Self::with_extension`] registers it under `Arc<T>`.
    pub fn with_extension_arc<T: std::any::Any + Send + Sync>(mut self, value: Arc<T>) -> Self {
        self.extensions.insert(value);
        self
    }

    /// Replaces the base [`VmIsolateConfig`].
    ///
    /// Any per-field setter called after [`Self::vm_config`] overrides the corresponding field
    /// on `config`; calling [`Self::vm_config`] resets earlier per-field overrides to `config`.
    pub fn vm_config(mut self, config: VmIsolateConfig) -> Self {
        self.vm_config_override = Some(config);
        self.schedulers = None;
        self.multi_threaded = None;
        self.max_turns = None;
        self.seed = None;
        self.process_limit = None;
        self.atom_limit = None;
        self.slice_policy = None;
        self.inherit_host_env = false;
        self
    }

    /// Snapshots the host OS environment into the non-sandboxed [`VmIsolate`] environment store.
    ///
    /// Unsupported when [`Self::isolate_config`] is active (`SandboxedIsolate` keeps guest
    /// environment empty unless explicitly populated via [`VmIsolateConfig::environment`]).
    pub fn inherit_host_env(mut self) -> Self {
        self.inherit_host_env = true;
        self
    }

    /// Configures capability-gated [`crate::isolate::VmProfile::SandboxedIsolate`] execution.
    pub fn isolate_config(mut self, config: crate::isolate::IsolateConfig) -> Self {
        self.isolate_config = Some(config);
        self
    }

    /// Rehydrates the isolate zero-copy from a shared [`crate::snapshot::PrevalidatedBootImage`].
    pub fn boot_image(mut self, image: Arc<crate::snapshot::PrevalidatedBootImage>) -> Self {
        self.boot_image = Some(image);
        self
    }

    /// Loads an additional host-trusted compiled `.beam` module during `.build()`.
    ///
    /// When [`Self::isolate_config`] is active, module atoms are sealed into the shared
    /// [`dreamvm_core_word::FrozenAtomBase`] before the tenant atom delta starts (burning zero
    /// tenant `max_delta_atoms`), and the module is recorded in the non-shadowable boot module
    /// set before tenant `CodeLoadPolicy` hooks attach.
    pub fn with_beam_module(mut self, bytes: impl Into<Vec<u8>>, label: impl Into<String>) -> Self {
        self.beam_modules.push((bytes.into(), label.into()));
        self
    }

    /// Controls whether embedded boot-support `.beam` modules are preloaded during `.build()`.
    pub fn preload_boot_support(mut self, preload: bool) -> Self {
        self.preload_boot_support = Some(preload);
        self
    }

    /// Sets the number of scheduler shards (`>= 1`).
    pub fn schedulers(mut self, schedulers: usize) -> Self {
        self.schedulers = Some(schedulers);
        self
    }

    /// Enables OS worker threads when `schedulers > 1` (unsupported in sandboxed isolates and
    /// snapshot rehydration).
    pub fn multi_threaded(mut self, multi_threaded: bool) -> Self {
        self.multi_threaded = Some(multi_threaded);
        self
    }

    /// Sets the hard turn ceiling per top-level invocation.
    pub fn max_turns(mut self, max_turns: usize) -> Self {
        self.max_turns = Some(max_turns);
        self
    }

    /// Sets the deterministic scheduler PRNG seed.
    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Sets the live process-table capacity (`erl +P`).
    pub fn process_limit(mut self, limit: impl Into<crate::sdk::ProcessLimit>) -> Self {
        self.process_limit = Some(limit.into());
        self
    }

    /// Sets the atom-table capacity (`erl +t`).
    pub fn atom_limit(mut self, limit: impl Into<crate::sdk::AtomLimit>) -> Self {
        self.atom_limit = Some(limit.into());
        self
    }

    /// Sets the per-turn reduction preemption slice policy.
    pub fn slice_policy(mut self, policy: SlicePolicy) -> Self {
        self.slice_policy = Some(policy);
        self
    }

    /// Builds and initializes the configured [`VmIsolate`].
    ///
    /// # Errors
    ///
    /// Returns [`IsolateBootError`] if snapshot rehydration, slice policy or configuration
    /// validation, boot-support preloading, or `.beam` module loading fails.
    pub fn build(self) -> Result<VmIsolate, IsolateBootError> {
        let base_override = self.vm_config_override.as_ref();
        let raw_schedulers = self
            .schedulers
            .or_else(|| base_override.map(|c| c.schedulers));
        if raw_schedulers == Some(0) {
            return Err(IsolateBootError::InvalidConfig(
                "schedulers must be >= 1".to_owned(),
            ));
        }
        let effective_mt = self
            .multi_threaded
            .or_else(|| base_override.map(|c| c.multi_threaded))
            .unwrap_or(false);
        let effective_max_turns = self
            .max_turns
            .or_else(|| base_override.map(|c| c.max_turns));
        let explicit_seed = self.seed.or_else(|| {
            base_override.and_then(|c| (c.seed != VmIsolateConfig::DEFAULT_SEED).then_some(c.seed))
        });
        let effective_process_limit = self
            .process_limit
            .or_else(|| base_override.map(|c| c.process_limit));
        let effective_atom_limit = self
            .atom_limit
            .or_else(|| base_override.map(|c| c.atom_limit));
        let effective_slice_override = self
            .slice_policy
            .or_else(|| base_override.map(|c| c.slice_policy));

        if self.inherit_host_env && self.isolate_config.is_some() {
            return Err(IsolateBootError::InvalidConfig(
                "inherit_host_env is unsupported in SandboxedIsolate".to_owned(),
            ));
        }

        let empty_env = || {
            Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
                core::iter::empty::<(&str, &str)>(),
            ))
        };

        match (self.boot_image, self.isolate_config) {
            (Some(image), Some(mut iso_cfg)) => {
                let effective_slice = effective_slice_override.unwrap_or(iso_cfg.slice_policy);
                if effective_slice.is_cooperative() || iso_cfg.slice_policy.is_cooperative() {
                    return Err(IsolateBootError::SlicePolicy(
                        SlicePolicyError::CooperativeUnsupportedInIsolate,
                    ));
                }
                iso_cfg.slice_policy = effective_slice;

                if effective_mt {
                    return Err(IsolateBootError::InvalidConfig(
                        "multi_threaded execution is unsupported in SandboxedIsolate".to_owned(),
                    ));
                }

                let default_seed = match iso_cfg.io_realm.clock_entropy {
                    crate::isolate::ClockEntropyProvider::DeterministicSim {
                        entropy_seed, ..
                    } => entropy_seed,
                    _ => crate::snapshot::fresh_os_csprng_u64(),
                };
                let default_proc_limit = crate::sdk::ProcessLimit::from(
                    dreamvm_core_actor::ProcessLimit::from_request(
                        iso_cfg.memory_quota.max_processes.clamp(1_024, 1_048_576) as u64,
                    )
                    .unwrap_or(dreamvm_core_actor::ProcessLimit::DEFAULT),
                );

                let vm_cfg = VmIsolateConfig {
                    schedulers: raw_schedulers.unwrap_or(1).max(1),
                    multi_threaded: false,
                    max_turns: effective_max_turns.unwrap_or(2_000_000),
                    unicode_stdio: base_override.map_or(image.unicode_stdio, |c| c.unicode_stdio),
                    seed: explicit_seed.unwrap_or(default_seed),
                    process_limit: effective_process_limit.unwrap_or(default_proc_limit),
                    atom_limit: effective_atom_limit.unwrap_or(crate::sdk::AtomLimit::DEFAULT),
                    environment: base_override
                        .map_or_else(empty_env, |c| Arc::clone(&c.environment)),
                    slice_policy: effective_slice,
                };
                let preload = self.preload_boot_support.unwrap_or(false);
                VmIsolate::restore_from_snapshot_with_host_modules(
                    &image,
                    vm_cfg,
                    Some(iso_cfg),
                    effective_atom_limit.map(|l| l.0),
                    preload,
                    &self.beam_modules,
                    self.extensions,
                )
            }
            (Some(image), None) => {
                if effective_mt {
                    return Err(IsolateBootError::InvalidConfig(
                        "multi_threaded execution is unsupported when restoring from PrevalidatedBootImage"
                            .to_owned(),
                    ));
                }
                let environment = if self.inherit_host_env {
                    Arc::new(dreamvm_resources::env_store::EnvStore::from_host())
                } else {
                    base_override.map_or_else(empty_env, |c| Arc::clone(&c.environment))
                };
                let vm_cfg = VmIsolateConfig {
                    schedulers: raw_schedulers.unwrap_or(1).max(1),
                    multi_threaded: false,
                    max_turns: effective_max_turns.unwrap_or(2_000_000),
                    unicode_stdio: base_override.map_or(image.unicode_stdio, |c| c.unicode_stdio),
                    seed: explicit_seed.unwrap_or_else(crate::snapshot::fresh_os_csprng_u64),
                    process_limit: effective_process_limit
                        .unwrap_or(crate::sdk::ProcessLimit::DEFAULT),
                    atom_limit: effective_atom_limit.unwrap_or(crate::sdk::AtomLimit::DEFAULT),
                    environment,
                    slice_policy: effective_slice_override.unwrap_or_default(),
                };
                let preload = self.preload_boot_support.unwrap_or(false);
                VmIsolate::restore_from_snapshot_with_host_modules(
                    &image,
                    vm_cfg,
                    None,
                    effective_atom_limit.map(|l| l.0),
                    preload,
                    &self.beam_modules,
                    self.extensions,
                )
            }
            (None, Some(mut iso_cfg)) => {
                let effective_slice = effective_slice_override.unwrap_or(iso_cfg.slice_policy);
                if effective_slice.is_cooperative() || iso_cfg.slice_policy.is_cooperative() {
                    return Err(IsolateBootError::SlicePolicy(
                        SlicePolicyError::CooperativeUnsupportedInIsolate,
                    ));
                }
                iso_cfg.slice_policy = effective_slice;

                if effective_mt {
                    return Err(IsolateBootError::InvalidConfig(
                        "multi_threaded execution is unsupported in SandboxedIsolate".to_owned(),
                    ));
                }

                let default_seed = match iso_cfg.io_realm.clock_entropy {
                    crate::isolate::ClockEntropyProvider::DeterministicSim {
                        entropy_seed, ..
                    } => entropy_seed,
                    _ => crate::snapshot::fresh_os_csprng_u64(),
                };
                let default_proc_limit = crate::sdk::ProcessLimit::from(
                    dreamvm_core_actor::ProcessLimit::from_request(
                        iso_cfg.memory_quota.max_processes.clamp(1_024, 1_048_576) as u64,
                    )
                    .unwrap_or(dreamvm_core_actor::ProcessLimit::DEFAULT),
                );

                let vm_cfg = VmIsolateConfig {
                    schedulers: raw_schedulers.unwrap_or(1).max(1),
                    multi_threaded: false,
                    max_turns: effective_max_turns.unwrap_or(2_000_000),
                    unicode_stdio: base_override.is_none_or(|c| c.unicode_stdio),
                    seed: explicit_seed.unwrap_or(default_seed),
                    process_limit: effective_process_limit.unwrap_or(default_proc_limit),
                    atom_limit: effective_atom_limit.unwrap_or(crate::sdk::AtomLimit::DEFAULT),
                    environment: base_override
                        .map_or_else(empty_env, |c| Arc::clone(&c.environment)),
                    slice_policy: effective_slice,
                };
                let preload = self.preload_boot_support.unwrap_or(true);
                VmIsolate::build_sandboxed_isolate_with(
                    vm_cfg,
                    iso_cfg,
                    effective_atom_limit.map(|l| l.0),
                    preload,
                    &self.beam_modules,
                    self.extensions,
                )
            }
            (None, None) => {
                let mut vm_cfg = self.vm_config_override.unwrap_or_default();
                if let Some(s) = self.schedulers {
                    vm_cfg.schedulers = s.max(1);
                }
                if let Some(mt) = self.multi_threaded {
                    vm_cfg.multi_threaded = mt;
                }
                if let Some(turns) = self.max_turns {
                    vm_cfg.max_turns = turns;
                }
                if let Some(seed) = self.seed {
                    vm_cfg.seed = seed;
                }
                if let Some(pl) = self.process_limit {
                    vm_cfg.process_limit = pl;
                }
                if let Some(al) = self.atom_limit {
                    vm_cfg.atom_limit = al;
                }
                if let Some(sp) = self.slice_policy {
                    vm_cfg.slice_policy = sp;
                }
                if self.inherit_host_env {
                    vm_cfg.environment =
                        Arc::new(dreamvm_resources::env_store::EnvStore::from_host());
                }
                let mut vm = VmIsolate::with_config(vm_cfg);
                vm.install_initial_extensions(self.extensions)?;
                if self.preload_boot_support.unwrap_or(false) {
                    vm.preload_boot_support_modules()?;
                }
                for (bytes, label) in self.beam_modules {
                    vm.load_bytes(&bytes, &label)?;
                }
                Ok(vm)
            }
        }
    }
}

pub use crate::sdk::EntryBudget;

/// Why [`VmIsolate::run_scheduled_etf_bounded`] ended without returning an [`ExecOutcome`].
#[derive(Debug, thiserror::Error)]
pub enum BoundedRunError {
    /// What [`VmIsolate::run_scheduled_etf`] would have returned.
    #[error(transparent)]
    Vm(#[from] IsolateBootError),
    /// The run consumed more reductions than `budget.max_reductions`.
    #[error("the run used {used} reductions, more than its budget allows")]
    ReductionLimit {
        /// Reductions consumed when the run stopped.
        used: u64,
    },
    /// Nothing was runnable for longer than `budget.max_idle`.
    #[error("the run would have waited longer than its idle budget")]
    IdleLimit,
}

const BOUNDED_IDLE_POLL: std::time::Duration = std::time::Duration::from_millis(10);
const BOUNDED_MULTI_IDLE_POLL: std::time::Duration = std::time::Duration::from_millis(1);

fn total_dir_reductions(dir: &dreamvm_core_actor::PidSlotDirectory) -> u64 {
    dir.shards
        .iter()
        .map(|s| s.stats.reductions())
        .fold(0u64, u64::wrapping_add)
}

/// Checks import declarations against linked BIFs and, when `cs` is given, the
/// modules it has loaded or can autoload. An autoloadable module's exports are
/// read from its `.beam` without installing it; a file that does not parse or
/// defines another module is reported as invalid, with its path.
pub(crate) fn verify_beam_imports<'a>(
    cs: Option<&CodeServer>,
    atoms: &AtomTable,
    declarations: impl IntoIterator<Item = (&'a str, &'a str, u32)>,
) -> Result<(), dreamvm_nif::BeamExportVerificationError> {
    use dreamvm_core_bif::CoreBifRegistration;
    use dreamvm_nif::BeamExportMismatch;

    let linked = || dreamvm_core_code::inventory::iter::<CoreBifRegistration>.into_iter();
    let mut mismatches = Vec::new();
    for (module, function, arity) in declarations {
        if dreamvm_bif_stdlib::is_canonical_bif(module, function, arity)
            || usize::try_from(arity).is_ok_and(|ar| {
                dreamvm_core_exec::beam_ops::is_standalone_erlang_export(module, function, ar)
            })
            || linked().any(|r| {
                r.is_public && r.module == module && r.function == function && r.arity == arity
            })
        {
            continue;
        }

        let mut available_arities: Vec<u32> = Vec::new();
        if dreamvm_core_exec::beam_ops::is_standalone_erlang_export(module, function, 0) {
            available_arities.push(0);
        }
        for reg in linked() {
            if reg.is_public && reg.module == module && reg.function == function {
                available_arities.push(reg.arity);
            }
        }
        let mut module_exists = linked().any(|r| r.is_public && r.module == module);

        if let Some(cs) = cs {
            let mod_atom = atoms.intern(module);
            let fun_atom = atoms.intern(function);
            if let Ok(arity_u8) = u8::try_from(arity)
                && cs.resolve_export(mod_atom, fun_atom, arity_u8).is_some()
            {
                continue;
            }
            let exports_of = |table: &[dreamvm_core_code::FunLabelDesc]| {
                table
                    .iter()
                    .filter(|exp| exp.fun_atom == fun_atom)
                    .map(|exp| exp.arity)
                    .collect::<Vec<_>>()
            };
            if let Some(code_mod) = cs.get_active(mod_atom) {
                module_exists = true;
                available_arities.extend(exports_of(&code_mod.exports_table));
            } else if let Some((bytes, origin)) = cs.read_autoload(module) {
                let parsed = load_beam_module_with(&bytes, atoms, cs.load_options())
                    .map_err(|e| format!("{e:?}"));
                let detail = match parsed {
                    Ok(parsed) if parsed.name_atom == mod_atom => {
                        module_exists = true;
                        available_arities.extend(exports_of(&parsed.exports_table));
                        if available_arities.contains(&arity) {
                            continue;
                        }
                        None
                    }
                    Ok(parsed) => Some(format!(
                        "the file defines module `{}`",
                        atoms.resolve(parsed.name_atom).unwrap_or_default()
                    )),
                    Err(err) => Some(err),
                };
                // Autoload would refuse this file, so the module is not available.
                if let Some(detail) = detail {
                    mismatches.push(BeamExportMismatch::InvalidModule {
                        module: module.to_owned(),
                        function: function.to_owned(),
                        arity,
                        path: match origin {
                            dreamvm_core_code::LoadOrigin::File(path) => path,
                            _ => String::new(),
                        },
                        detail,
                    });
                    continue;
                }
            }
        }

        available_arities.sort_unstable();
        available_arities.dedup();
        let (module, function) = (module.to_owned(), function.to_owned());
        mismatches.push(if !available_arities.is_empty() {
            BeamExportMismatch::ArityMismatch {
                module,
                function,
                expected_arity: arity,
                available_arities,
            }
        } else if module_exists {
            BeamExportMismatch::MissingExport {
                module,
                function,
                arity,
            }
        } else {
            BeamExportMismatch::MissingModule {
                module,
                function,
                arity,
            }
        });
    }
    if mismatches.is_empty() {
        Ok(())
    } else {
        Err(dreamvm_nif::BeamExportVerificationError::new(mismatches))
    }
}

/// How often a threaded call checks its turn limit while it waits.
const MULTI_TURN_LIMIT_POLL: std::time::Duration = std::time::Duration::from_millis(20);

fn total_dir_turns(dir: &dreamvm_core_actor::PidSlotDirectory) -> u64 {
    dir.shards
        .iter()
        .map(|s| s.stats.turns())
        .fold(0u64, u64::wrapping_add)
}

fn dir_has_active_work(dir: &dreamvm_core_actor::PidSlotDirectory) -> bool {
    dir.shards.iter().any(|s| {
        s.stats.active_tasks() > 0 || s.has_pending_dirty_signals() || s.has_pending_spawns()
    })
}

enum CoreClusterBackend {
    Single(SimCluster),
    Multi(MultiSchedulerPool),
}

/// Isolated BEAM virtual machine supporting snapshot capture/restore, finite-fuel stepping,
/// and capability-gated [`crate::isolate::VmProfile::SandboxedIsolate`] execution.
pub struct VmIsolate {
    cluster: CoreClusterBackend,
    dir: Arc<dreamvm_core_actor::PidSlotDirectory>,
    atoms: Arc<AtomTable>,
    shared_cs: Arc<CodeServer>,
    code_path: Arc<RwLock<CodePath>>,
    #[cfg(feature = "ets")]
    ets_registry: Arc<dreamvm_ets::registry::CoreEtsRegistry>,
    #[cfg(feature = "ets")]
    _ets_guard: dreamvm_ets::registry::CoreEtsBindingGuard,
    #[cfg(feature = "fs")]
    file_registry: Arc<dreamvm_bif_io::core_file::CoreFileRegistry>,
    #[cfg(feature = "net")]
    socket_registry: Arc<dreamvm_bif_io::core_inet::CoreSocketRegistry>,
    #[cfg(feature = "ports")]
    port_host: Arc<dreamvm_bif_io::core_port_host::CorePortHost>,
    rustler_lease: Option<Arc<dyn dreamvm_core_bif::nif_rustler_bridge::CoreVmRustlerLease>>,
    nif_upgrade_bypass: Arc<AtomicBool>,
    subsystems: Arc<CoreVmSubsystems>,
    jit_backend: Option<Box<dyn CoreJitBackend>>,
    config: VmIsolateConfig,
    slice_budget: SliceBudgetHandle,
    initial_multi_slice_budget: u32,
    kernel_io_ready: bool,
    os_signals: Option<dreamvm_resources::os_signal::OsSignalOwner>,
    isolate_state: Option<Arc<crate::isolate::ActiveIsolateState>>,
    owners: Arc<dreamvm_resources::core_resource::CoreResourceOwnerRegistry>,
    #[allow(dead_code)]
    pub(crate) thread_pool: Arc<dreamvm_core_actor::ThreadTierPool>,
    thread_joins: Arc<Mutex<Vec<crate::core_host::homes::ThreadJoinEntry>>>,
    stopped: Arc<AtomicBool>,
    stopped_done: bool,
}

impl Default for VmIsolate {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for VmIsolate {
    fn drop(&mut self) {
        self.release_vm_custody();
    }
}

/// Shutdown summary produced when [`VmIsolate::stop`], [`VmIsolate::stop_with_timeout`],
/// or [`VmIsolate::run`] tears down a [`VmIsolate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmIsolateShutdownOutcome {
    /// The VM had not halted; teardown ran to completion.
    Drained,
    /// VM had already halted explicitly with `status` via `erlang:halt` or `init:stop`.
    Halted {
        /// Exit status passed to `erlang:halt` or `init:stop`.
        status: i32,
    },
    /// The bounded shutdown deadline expired before idle drain or all OS worker threads joined.
    ///
    /// Any still-running worker threads are detached cleanly while retaining their
    /// `Arc`-owned VM state and pool permits until physical thread exit.
    TimedOut,
}

impl VmIsolate {
    /// The logging backend this VM records OTP logger events into: its ring of
    /// recent events, level thresholds, and Rust handlers. Any thread can read it.
    ///
    /// # Panics
    ///
    /// Never: every `VmIsolate` installs its backend when it is built.
    #[cfg(feature = "logging")]
    #[must_use]
    pub fn logging_backend(&self) -> Arc<crate::logging::Backend> {
        self.vm_context()
            .services()
            .logging_arc()
            .expect("every VmIsolate installs a logging backend")
    }

    /// The settings, services, accounting, and environment this VM's code reads.
    #[doc(hidden)]
    #[must_use]
    pub fn vm_context(&self) -> &Arc<dreamvm_resources::vm_settings::VmContext> {
        &self.subsystems.vm_context
    }

    /// Returns a [`VmIsolateBuilder`] for configuring and booting a [`VmIsolate`].
    pub fn builder() -> VmIsolateBuilder {
        VmIsolateBuilder::new()
    }

    pub(crate) fn cached_vm_boot_frozen_atoms()
    -> Result<Arc<dreamvm_core_word::FrozenAtomBase>, IsolateBootError> {
        static BOOT_BASE: std::sync::OnceLock<
            Result<Arc<dreamvm_core_word::FrozenAtomBase>, String>,
        > = std::sync::OnceLock::new();
        let res = BOOT_BASE.get_or_init(|| {
            let vm = Self::new();
            vm.atoms().seal_to_frozen_base().map_err(|e| e.to_string())
        });
        match res {
            Ok(base) => Ok(Arc::clone(base)),
            Err(detail) => Err(IsolateBootError::BeamLoad {
                label: "frozen_atoms".to_owned(),
                detail: detail.clone(),
            }),
        }
    }

    pub(crate) fn preintern_support_and_host_beams(
        base: Arc<dreamvm_core_word::FrozenAtomBase>,
        atom_limit: dreamvm_core_word::AtomLimit,
        preload_boot_support: bool,
        beam_modules: &[(Vec<u8>, String)],
    ) -> Result<Arc<dreamvm_core_word::FrozenAtomBase>, IsolateBootError> {
        let vm_boot_base = Self::cached_vm_boot_frozen_atoms()?;
        let staging = AtomTable::with_frozen_base_and_limit(base, atom_limit);
        for (_, boot_atom) in vm_boot_base.iter() {
            staging.try_intern(boot_atom).map_err(|e| {
                IsolateBootError::InvalidConfig(format!("boot atom limit exceeded: {e:?}"))
            })?;
        }
        let opts = dreamvm_core_code::beam_loader::LoadOptions::default();
        if preload_boot_support {
            for &name in dreamvm_core_code::OTP_PRELOADED_MODULES {
                staging.try_intern(name).map_err(|e| {
                    IsolateBootError::InvalidConfig(format!("boot atom limit exceeded: {e:?}"))
                })?;
            }
            let support: &[(&[u8], &str)] = &[
                (DREAMVM_USER_IO_BEAM, "dreamvm_user_io.beam"),
                (DREAMVM_BOOT_BEAM, "dreamvm_boot.beam"),
                #[cfg(feature = "logging")]
                (
                    crate::logging::DREAMVM_LOG_HANDLER_BEAM,
                    "dreamvm_log_handler.beam",
                ),
                (DREAMVM_DIST_AC_BEAM, "dreamvm_dist_ac.beam"),
                (DREAMVM_NET_KERNEL_BEAM, "dreamvm_net_kernel.beam"),
                (
                    crate::support_modules::DREAMVM_GRAIN_MODULE_BEAM,
                    "dreamvm_grain.beam",
                ),
            ];
            for &(bytes, label) in support {
                load_beam_module_with(bytes, &staging, opts).map_err(|e| {
                    IsolateBootError::BeamLoad {
                        label: label.to_owned(),
                        detail: format!("{e:?}"),
                    }
                })?;
            }
            for extra in [
                "init",
                "handle_call",
                "handle_cast",
                "handle_info",
                "terminate",
                "code_change",
                "net_kernel",
                "dreamvm_net_kernel",
                "dreamvm_user_io",
                "encoding",
                "unicode",
                "latin1",
            ] {
                staging.try_intern(extra).map_err(|e| {
                    IsolateBootError::InvalidConfig(format!("boot atom limit exceeded: {e:?}"))
                })?;
            }
        }
        for (bytes, label) in beam_modules {
            load_beam_module_with(bytes, &staging, opts).map_err(|e| {
                IsolateBootError::BeamLoad {
                    label: label.clone(),
                    detail: format!("{e:?}"),
                }
            })?;
        }
        staging
            .seal_to_frozen_base()
            .map_err(|e| IsolateBootError::BeamLoad {
                label: "frozen_atoms".to_owned(),
                detail: e.to_string(),
            })
    }

    /// Creates a new [`VmIsolate`] with [`VmIsolateConfig::default`] and interpreted execution.
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(VmIsolateConfig::default())
    }

    /// Creates a new [`VmIsolate`] with explicit [`VmIsolateConfig`].
    #[must_use]
    pub fn with_config(config: VmIsolateConfig) -> Self {
        Self::with_config_and_memory_limit(config, None)
    }

    /// Creates a new [`VmIsolate`] with explicit [`VmIsolateConfig`] and an optional byte ceiling.
    #[doc(hidden)]
    #[must_use]
    pub fn with_config_and_memory_limit(config: VmIsolateConfig, max_memory: Option<u64>) -> Self {
        let vm_quota =
            max_memory.map(dreamvm_core_heap::quota::IsolateQuotaAccount::with_max_total_bytes);
        let atoms = dreamvm_core_heap::quota::with_isolate_quota(vm_quota.as_ref(), || {
            Arc::new(AtomTable::with_limit(config.atom_limit.0))
        });
        Self::with_config_atoms_isolate_and_memory(config, atoms, None, vm_quota)
    }

    /// Creates a new [`VmIsolate`] with explicit [`VmIsolateConfig`] and pre-indexed [`dreamvm_core_word::FrozenAtomBase`].
    #[doc(hidden)]
    #[must_use]
    pub fn with_config_and_frozen_atoms(
        config: VmIsolateConfig,
        frozen_atoms: Arc<dreamvm_core_word::FrozenAtomBase>,
    ) -> Self {
        Self::with_config_frozen_atoms_and_memory_limit(config, frozen_atoms, None)
    }

    /// Creates a new [`VmIsolate`] with explicit [`VmIsolateConfig`], [`dreamvm_core_word::FrozenAtomBase`],
    /// and an optional byte ceiling.
    #[doc(hidden)]
    #[must_use]
    pub fn with_config_frozen_atoms_and_memory_limit(
        config: VmIsolateConfig,
        frozen_atoms: Arc<dreamvm_core_word::FrozenAtomBase>,
        max_memory: Option<u64>,
    ) -> Self {
        let vm_quota =
            max_memory.map(dreamvm_core_heap::quota::IsolateQuotaAccount::with_max_total_bytes);
        let atoms = dreamvm_core_heap::quota::with_isolate_quota(vm_quota.as_ref(), || {
            Arc::new(AtomTable::with_frozen_base_and_limit(
                frozen_atoms,
                config.atom_limit.0,
            ))
        });
        Self::with_config_atoms_isolate_and_memory(config, atoms, None, vm_quota)
    }

    pub(crate) fn with_config_and_atoms(
        config: VmIsolateConfig,
        atoms: Arc<AtomTable>,
        isolate_state: Option<Arc<crate::isolate::ActiveIsolateState>>,
    ) -> Self {
        Self::with_config_atoms_isolate_and_memory(config, atoms, isolate_state, None)
    }

    pub(crate) fn with_config_atoms_isolate_and_memory(
        config: VmIsolateConfig,
        atoms: Arc<AtomTable>,
        isolate_state: Option<Arc<crate::isolate::ActiveIsolateState>>,
        vm_quota: Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
    ) -> Self {
        dreamvm_core_heap::quota::with_isolate_quota(vm_quota.as_ref(), || {
            Self::build_with_config_atoms_isolate_and_memory(
                config,
                atoms,
                isolate_state,
                vm_quota.clone(),
            )
        })
    }

    fn build_with_config_atoms_isolate_and_memory(
        config: VmIsolateConfig,
        atoms: Arc<AtomTable>,
        isolate_state: Option<Arc<crate::isolate::ActiveIsolateState>>,
        vm_quota: Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
    ) -> Self {
        let _ = retain_core_bif_registrations();
        let code_path = Arc::new(RwLock::new(CodePath::new()));
        let mut cs = CodeServer::new();
        atoms.attach_node_table(Arc::clone(&cs.nodes));
        atoms.attach_fun_table(Arc::clone(&cs.fun_identities));
        install_code_path_hooks(&mut cs, &code_path);
        seed_core_boot_persistent_terms(&cs, &atoms);
        // Every quota'd VM stages the park's atoms into its frozen base, so only
        // a table already full refuses it; its dirty calls then raise `undef`.
        let _ = crate::support_modules::register_dirty_typed_park(&mut cs, &atoms);
        let pooled = config.multi_threaded && config.schedulers > 1;

        let shared_resources = cs.resources.clone();
        let res_key = shared_resources.table_id();

        let cs = Arc::new(cs);
        let shared_cs = Arc::clone(&cs);
        let shared_lits = cs.global_literals();
        #[cfg(feature = "ets")]
        let ets_registry = Arc::new(dreamvm_ets::registry::CoreEtsRegistry::with_atoms(
            Arc::clone(&atoms),
        ));
        #[cfg(feature = "ets")]
        let ets_guard =
            dreamvm_ets::registry::bind_core_ets_registry(&cs.ets, Arc::clone(&ets_registry));
        let slice_budget = SliceBudgetHandle::new(config.slice_policy);
        let initial_multi_slice_budget = slice_budget.load_turn_budget();
        let sched_count = config.schedulers.max(1);
        let (cluster, dir) = if pooled {
            let pool = MultiSchedulerPool::new(
                sched_count,
                cs,
                Arc::clone(&atoms),
                initial_multi_slice_budget,
            );
            let d = Arc::clone(&pool.dir);
            (CoreClusterBackend::Multi(pool), d)
        } else {
            let sim =
                SimCluster::with_code_and_atoms(sched_count, config.seed, cs, Arc::clone(&atoms));
            let d = Arc::clone(&sim.dir);
            (CoreClusterBackend::Single(sim), d)
        };
        dir.set_process_limit(config.process_limit.0);
        dir.context_reductions
            .store(initial_multi_slice_budget, Ordering::Relaxed);
        #[cfg(feature = "ets")]
        install_ets_host_hooks(&ets_registry, &dir, &atoms, &shared_lits, sched_count);

        let live = wire_live_io_registries(&code_path, &dir, &atoms, &shared_lits, res_key);
        #[cfg(feature = "fs")]
        let file_registry = live.file_registry;
        #[cfg(feature = "net")]
        let socket_registry = live.socket_registry;
        #[cfg(feature = "ports")]
        let fd_custody = live.fd_custody;

        let owners = Arc::new(dreamvm_resources::core_resource::CoreResourceOwnerRegistry::new());
        let local_id = shared_cs.local_vm_identity();
        if let Ok(node_atom) = Atom::from_utf8(local_id.node_name.as_bytes()) {
            owners.set_node_identity(node_atom, local_id.creation);
        }
        let thread_pool = dreamvm_core_actor::ThreadTierPool::new(
            crate::reentrant_bif::DEFAULT_ISOLATE_MAX_REENTRANT_THREADS,
        );
        let thread_joins = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(AtomicBool::new(false));
        let vm_context = dreamvm_resources::vm_settings::VmContext::with_owners(
            Arc::clone(&config.environment),
            Arc::clone(&owners),
        );
        #[cfg(feature = "logging")]
        crate::logging::backend::install_vm_backend(&vm_context);
        let code_view = match &cluster {
            CoreClusterBackend::Single(sim) => sim.code_server_view(),
            CoreClusterBackend::Multi(pool) => pool.code_server_view(),
        };
        let reentrant_code_view = code_view.clone();
        #[cfg(feature = "grains")]
        let grain_exits = crate::grain_beam::register_beam_vm_attachment(
            &atoms,
            &dir,
            code_view.clone(),
            &shared_cs.nodes,
            &shared_cs.extensions,
        );
        #[cfg(feature = "ports")]
        let port_host = {
            let port_code = code_view.clone();
            let host = dreamvm_bif_io::core_port_host::CorePortHost::with_fd_custody(
                Arc::clone(&dir),
                &atoms,
                Arc::new(move || port_code.current()),
                dreamvm_core_exec::beam_ops::default_port_limit(),
                64 * 1024 * 1024,
                fd_custody,
            )
            .with_environment(Arc::clone(vm_context.env()));
            #[cfg(feature = "fs")]
            let host = {
                let port_files = Arc::clone(&file_registry);
                host.with_sendfile_source_lookup(Arc::new(move |file| {
                    port_files.duplicate_sendfile_source(file)
                }))
            };
            Arc::new(host)
        };
        let nif_upgrade_bypass = Arc::new(AtomicBool::new(false));
        let rustler_lease = attach_rustler_lease_to_core_vm(
            res_key,
            &nif_upgrade_bypass,
            &shared_cs,
            code_view,
            &dir,
            &atoms,
            &shared_resources,
            &shared_lits,
        );

        let initial_atom_bytes = if let Some(ref q) = vm_quota {
            let proc_table = dir.process_table_bytes().0;
            let atom_alloc = atoms.memory().allocated;
            q.record_cat_alloc(
                dreamvm_core_heap::quota::QuotaCategory::Processes,
                proc_table,
            );
            q.record_cat_alloc(dreamvm_core_heap::quota::QuotaCategory::Atom, atom_alloc);
            atom_alloc
        } else {
            0
        };

        let reentrant_quota = isolate_state
            .as_ref()
            .map(|st| Arc::clone(&st.quota_account))
            .or_else(|| vm_quota.clone());
        let reentrant_host = crate::reentrant_bif::ReentrantBifHost::new(
            Arc::clone(&dir),
            Arc::clone(&atoms),
            Arc::new(shared_resources.clone()),
            Arc::clone(&shared_cs.nodes),
            reentrant_code_view,
            Arc::clone(&owners),
            Arc::clone(&thread_pool),
            Arc::clone(&thread_joins),
            Arc::clone(&stopped),
            reentrant_quota,
            true,
            None,
            None,
            #[cfg(feature = "tokio")]
            None,
        );

        let subsystems = Arc::new(CoreVmSubsystems {
            tty_select: live.tty_select,
            #[cfg(feature = "ports")]
            dir: Arc::downgrade(&dir),
            #[cfg(feature = "ets")]
            ets_registry: Arc::clone(&ets_registry),
            #[cfg(feature = "fs")]
            file_registry: Arc::clone(&file_registry),
            #[cfg(feature = "net")]
            socket_registry: Arc::clone(&socket_registry),
            #[cfg(feature = "ports")]
            port_host: Arc::clone(&port_host),
            rustler_lease: rustler_lease.clone(),
            // A scheduler pool runs in real time from the start.
            dirty_bif_waker: match pooled {
                true => std::sync::OnceLock::from(register_core_vm_dirty_waker(
                    res_key,
                    &dir,
                    &atoms,
                    &shared_resources,
                )),
                false => std::sync::OnceLock::new(),
            },
            atoms: Arc::clone(&atoms),
            resources: shared_resources,
            owners: Arc::clone(&owners),
            ext_hooks: std::sync::OnceLock::new(),
            #[cfg(feature = "grains")]
            grain_exits,
            os_signal_scope: RwLock::new(None),
            vm_context,
            memory_quota: vm_quota,
            charged_atom_bytes: core::sync::atomic::AtomicUsize::new(initial_atom_bytes),
            tty_output: {
                let cs = Arc::clone(&shared_cs);
                Arc::new(move |is_stderr, bytes: &[u8]| cs.write_host_output(is_stderr, bytes))
            },
            reentrant_host,
        });
        dir.set_subsystems(Some(
            Arc::clone(&subsystems) as Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>
        ));

        Self {
            cluster,
            dir,
            atoms,
            shared_cs,
            code_path,
            #[cfg(feature = "ets")]
            ets_registry,
            #[cfg(feature = "ets")]
            _ets_guard: ets_guard,
            #[cfg(feature = "fs")]
            file_registry,
            #[cfg(feature = "net")]
            socket_registry,
            #[cfg(feature = "ports")]
            port_host,
            rustler_lease,
            nif_upgrade_bypass,
            subsystems,
            jit_backend: None,
            config,
            slice_budget,
            initial_multi_slice_budget,
            kernel_io_ready: false,
            os_signals: None,
            isolate_state,
            owners,
            thread_pool,
            thread_joins,
            stopped,
            stopped_done: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn assemble_from_restored_parts(
        sim: SimCluster,
        atoms: Arc<AtomTable>,
        shared_cs: Arc<CodeServer>,
        code_path: Arc<RwLock<CodePath>>,
        #[cfg(feature = "ets")] ets_registry: Arc<dreamvm_ets::registry::CoreEtsRegistry>,
        config: VmIsolateConfig,
        kernel_io_ready: bool,
        isolate_state: Option<Arc<crate::isolate::ActiveIsolateState>>,
        vm_quota: Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
    ) -> Self {
        let shared_resources = shared_cs.resources.clone();
        let res_key = shared_resources.table_id();
        let shared_lits = shared_cs.global_literals();
        #[cfg(feature = "ets")]
        let ets_guard = dreamvm_ets::registry::bind_core_ets_registry(
            &shared_cs.ets,
            Arc::clone(&ets_registry),
        );
        let sched_count = config.schedulers.max(1);
        let pooled = config.multi_threaded && sched_count > 1;
        let slice_budget = SliceBudgetHandle::new(config.slice_policy);
        let initial_multi_slice_budget = slice_budget.load_turn_budget();
        let dir = Arc::clone(&sim.dir);
        dir.set_process_limit(config.process_limit.0);
        dir.context_reductions
            .store(initial_multi_slice_budget, Ordering::Relaxed);
        let (cluster, code_view) = if pooled {
            let pool = MultiSchedulerPool::from_sim_cluster(sim, initial_multi_slice_budget);
            let cv = pool.code_server_view();
            (CoreClusterBackend::Multi(pool), cv)
        } else {
            let cv = sim.code_server_view();
            (CoreClusterBackend::Single(sim), cv)
        };
        #[cfg(feature = "grains")]
        let grain_exits = crate::grain_beam::register_beam_vm_attachment(
            &atoms,
            &dir,
            code_view.clone(),
            &shared_cs.nodes,
            &shared_cs.extensions,
        );
        #[cfg(feature = "ets")]
        install_ets_host_hooks(&ets_registry, &dir, &atoms, &shared_lits, sched_count);

        let live = wire_live_io_registries(&code_path, &dir, &atoms, &shared_lits, res_key);
        #[cfg(feature = "fs")]
        let file_registry = live.file_registry;
        #[cfg(feature = "net")]
        let socket_registry = live.socket_registry;
        #[cfg(feature = "ports")]
        let fd_custody = live.fd_custody;

        let owners = Arc::new(dreamvm_resources::core_resource::CoreResourceOwnerRegistry::new());
        let local_id = shared_cs.local_vm_identity();
        if let Ok(node_atom) = Atom::from_utf8(local_id.node_name.as_bytes()) {
            owners.set_node_identity(node_atom, local_id.creation);
        }
        let thread_pool = dreamvm_core_actor::ThreadTierPool::new(
            crate::reentrant_bif::DEFAULT_ISOLATE_MAX_REENTRANT_THREADS,
        );
        let thread_joins = Arc::new(Mutex::new(Vec::new()));
        let stopped = Arc::new(AtomicBool::new(false));
        let reentrant_code_view = code_view.clone();
        let vm_context = dreamvm_resources::vm_settings::VmContext::with_owners(
            Arc::clone(&config.environment),
            Arc::clone(&owners),
        );
        #[cfg(feature = "logging")]
        crate::logging::backend::install_vm_backend(&vm_context);
        #[cfg(feature = "ports")]
        let port_host = {
            let port_code = code_view.clone();
            let host = dreamvm_bif_io::core_port_host::CorePortHost::with_fd_custody(
                Arc::clone(&dir),
                &atoms,
                Arc::new(move || port_code.current()),
                dreamvm_core_exec::beam_ops::default_port_limit(),
                64 * 1024 * 1024,
                fd_custody,
            )
            .with_environment(Arc::clone(vm_context.env()));
            #[cfg(feature = "fs")]
            let host = {
                let port_files = Arc::clone(&file_registry);
                host.with_sendfile_source_lookup(Arc::new(move |file| {
                    port_files.duplicate_sendfile_source(file)
                }))
            };
            Arc::new(host)
        };
        let nif_upgrade_bypass = Arc::new(AtomicBool::new(false));
        let rustler_lease = attach_rustler_lease_to_core_vm(
            res_key,
            &nif_upgrade_bypass,
            &shared_cs,
            code_view,
            &dir,
            &atoms,
            &shared_resources,
            &shared_lits,
        );

        let reentrant_quota = isolate_state
            .as_ref()
            .map(|st| Arc::clone(&st.quota_account))
            .or_else(|| vm_quota.clone());
        let reentrant_host = crate::reentrant_bif::ReentrantBifHost::new(
            Arc::clone(&dir),
            Arc::clone(&atoms),
            Arc::new(shared_resources.clone()),
            Arc::clone(&shared_cs.nodes),
            reentrant_code_view,
            Arc::clone(&owners),
            Arc::clone(&thread_pool),
            Arc::clone(&thread_joins),
            Arc::clone(&stopped),
            reentrant_quota,
            true,
            None,
            None,
            #[cfg(feature = "tokio")]
            None,
        );

        let subsystems = Arc::new(CoreVmSubsystems {
            tty_select: live.tty_select,
            #[cfg(feature = "ports")]
            dir: Arc::downgrade(&dir),
            #[cfg(feature = "ets")]
            ets_registry: Arc::clone(&ets_registry),
            #[cfg(feature = "fs")]
            file_registry: Arc::clone(&file_registry),
            #[cfg(feature = "net")]
            socket_registry: Arc::clone(&socket_registry),
            #[cfg(feature = "ports")]
            port_host: Arc::clone(&port_host),
            rustler_lease: rustler_lease.clone(),
            dirty_bif_waker: match pooled {
                true => std::sync::OnceLock::from(register_core_vm_dirty_waker(
                    res_key,
                    &dir,
                    &atoms,
                    &shared_resources,
                )),
                false => std::sync::OnceLock::new(),
            },
            atoms: Arc::clone(&atoms),
            resources: shared_resources,
            owners: Arc::clone(&owners),
            ext_hooks: std::sync::OnceLock::new(),
            #[cfg(feature = "grains")]
            grain_exits,
            os_signal_scope: RwLock::new(None),
            vm_context,
            memory_quota: vm_quota.clone(),
            charged_atom_bytes: core::sync::atomic::AtomicUsize::new(if vm_quota.is_some() {
                atoms.memory().allocated
            } else {
                0
            }),
            tty_output: {
                let cs = Arc::clone(&shared_cs);
                Arc::new(move |is_stderr, bytes: &[u8]| cs.write_host_output(is_stderr, bytes))
            },
            reentrant_host,
        });
        dir.set_subsystems(Some(
            Arc::clone(&subsystems) as Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>
        ));
        if pooled {
            for shard in &dir.shards {
                shard.doorbell.notify();
            }
        }
        Self {
            cluster,
            dir,
            atoms,
            shared_cs,
            code_path,
            #[cfg(feature = "ets")]
            ets_registry,
            #[cfg(feature = "ets")]
            _ets_guard: ets_guard,
            #[cfg(feature = "fs")]
            file_registry,
            #[cfg(feature = "net")]
            socket_registry,
            #[cfg(feature = "ports")]
            port_host,
            rustler_lease,
            nif_upgrade_bypass,
            subsystems,
            jit_backend: None,
            config,
            slice_budget,
            initial_multi_slice_budget,
            kernel_io_ready,
            os_signals: None,
            isolate_state,
            owners,
            thread_pool,
            thread_joins,
            stopped,
            stopped_done: false,
        }
    }

    /// Borrows the [`SimCluster`] behind the VM's non-pooled (`Single`)
    /// backend. That backend may still own several scheduler shards; the
    /// pooled multi-scheduler backend returns `None`.
    #[doc(hidden)]
    pub fn sim_cluster_mut(&mut self) -> Option<&mut SimCluster> {
        match &mut self.cluster {
            CoreClusterBackend::Single(sim) => Some(sim),
            CoreClusterBackend::Multi(_) => None,
        }
    }

    /// Borrows the [`SimCluster`] behind the VM's non-pooled (`Single`)
    /// backend. That backend may still own several scheduler shards; the
    /// pooled multi-scheduler backend returns `None`.
    #[doc(hidden)]
    pub fn sim_cluster_ref(&self) -> Option<&SimCluster> {
        match &self.cluster {
            CoreClusterBackend::Single(sim) => Some(sim),
            CoreClusterBackend::Multi(_) => None,
        }
    }

    pub(crate) fn isolate_state(&self) -> Option<&Arc<crate::isolate::ActiveIsolateState>> {
        self.isolate_state.as_ref()
    }

    /// Drops `value`, which a process run under this isolate's memory quota
    /// allocated (a result or an exit reason), under that quota again, so the
    /// account sees the release. Dropped outside the quota it stays charged
    /// for good, and the isolate eventually refuses every allocation.
    pub(crate) fn release_in_scope<T>(&self, value: T) {
        match &self.isolate_state {
            Some(st) => st.enter_scope(|| drop(value)),
            None => drop(value),
        }
    }

    /// Returns whether kernel I/O servers (`user`, `init`) were started in this VM.
    #[doc(hidden)]
    #[must_use]
    pub const fn is_kernel_io_ready(&self) -> bool {
        self.kernel_io_ready
    }

    /// Active [`VmIsolateConfig`] for this instance.
    #[must_use]
    pub const fn config(&self) -> &VmIsolateConfig {
        &self.config
    }

    /// Returns the shared process directory (`PidSlotDirectory`).
    #[doc(hidden)]
    #[must_use]
    pub fn dir(&self) -> &Arc<dreamvm_core_actor::PidSlotDirectory> {
        &self.dir
    }

    /// Returns the shared [`AtomTable`].
    #[doc(hidden)]
    #[must_use]
    pub fn atoms(&self) -> &Arc<AtomTable> {
        &self.atoms
    }

    /// Returns or initializes the VM-scoped [`crate::grain_host::GrainHost`] attached to this
    /// [`VmIsolate`] (`feature = "grains"`, zero `tokio` required).
    #[doc(hidden)]
    #[cfg(feature = "grains")]
    #[must_use]
    pub fn grain_host(&self) -> Arc<crate::grain_host::GrainHost> {
        crate::grain_host::GrainHost::get_or_init_for_isolate(
            &self.atoms,
            Arc::clone(&self.shared_cs.extensions),
        )
    }

    /// Returns the attached Rustler runtime lease, if installed.
    #[doc(hidden)]
    #[must_use]
    pub fn rustler_lease(
        &self,
    ) -> Option<Arc<dyn dreamvm_core_bif::nif_rustler_bridge::CoreVmRustlerLease>> {
        self.rustler_lease.clone()
    }

    /// Lets a reloaded NIF module rebind its library instead of failing with
    /// OTP's `{error, {upgrade, _}}`, for an interactive `dreamvm dev` session.
    /// `CodeServer::set_dev_reload_enabled` alone does not allow this.
    #[doc(hidden)]
    pub fn allow_nif_upgrade_bypass(&self) {
        self.nif_upgrade_bypass.store(true, Ordering::Release);
    }

    /// Returns the latest [`CodeServer`] snapshot.
    #[doc(hidden)]
    #[must_use]
    pub fn code_server(&self) -> Arc<CodeServer> {
        match &self.cluster {
            CoreClusterBackend::Single(sim) => Arc::clone(&sim.code_server),
            CoreClusterBackend::Multi(pool) => pool.latest_code_server(),
        }
    }

    /// A view of the current [`CodeServer`] that a thread other than the
    /// VM's driver can read as modules load.
    #[doc(hidden)]
    #[must_use]
    pub fn code_server_view(&self) -> dreamvm_core_exec::CodeServerView {
        match &self.cluster {
            CoreClusterBackend::Single(sim) => sim.code_server_view(),
            CoreClusterBackend::Multi(pool) => pool.code_server_view(),
        }
    }

    /// Returns the shared [`CodePath`] lock used for lazy `.beam` autoloading.
    #[doc(hidden)]
    #[must_use]
    pub fn code_path_handle(&self) -> &Arc<RwLock<CodePath>> {
        &self.code_path
    }

    /// Returns the per-VM [`dreamvm_ets::registry::CoreEtsRegistry`].
    #[doc(hidden)]
    #[cfg(feature = "ets")]
    #[must_use]
    pub fn ets_registry(&self) -> &Arc<dreamvm_ets::registry::CoreEtsRegistry> {
        &self.ets_registry
    }

    /// Returns the per-VM [`dreamvm_bif_io::core_file::CoreFileRegistry`].
    #[doc(hidden)]
    #[cfg(feature = "fs")]
    #[must_use]
    pub fn file_registry(&self) -> &Arc<dreamvm_bif_io::core_file::CoreFileRegistry> {
        &self.file_registry
    }

    /// Returns the per-VM [`dreamvm_bif_io::core_inet::CoreSocketRegistry`].
    #[doc(hidden)]
    #[cfg(feature = "net")]
    #[must_use]
    pub fn socket_registry(&self) -> &Arc<dreamvm_bif_io::core_inet::CoreSocketRegistry> {
        &self.socket_registry
    }

    /// Returns the per-VM [`dreamvm_bif_io::core_port_host::CorePortHost`].
    #[doc(hidden)]
    #[cfg(feature = "ports")]
    #[must_use]
    pub fn port_host(&self) -> &Arc<dreamvm_bif_io::core_port_host::CorePortHost> {
        &self.port_host
    }

    /// Installs upper-layer subsystem hooks (such as `CoreDreamNode`'s
    /// distribution hooks) for the rest of this VM's life.
    ///
    /// # Errors
    ///
    /// Returns `hooks` unchanged when hooks are already installed.
    #[doc(hidden)]
    pub fn install_external_subsystem_hooks(
        &self,
        hooks: Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>,
    ) -> Result<(), Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>> {
        self.subsystems.ext_hooks.set(hooks)?;
        self.dir.bump_subsystems_epoch();
        Ok(())
    }

    /// Makes this VM the owner of the process's OS signals; see
    /// [`Self::os_signals`]. Claiming again is a no-op.
    ///
    /// Each handled signal goes to `route` on the signal dispatcher thread,
    /// together with a `notify` function that sends `{notify, Signal}` to
    /// `erl_signal_server` and returns whether a process by that name received
    /// it. `route` decides whether to call it.
    ///
    /// # Errors
    ///
    /// [`IsolateBootError::OsSignalsOwned`] when another VM in the process holds the
    /// claim, and [`IsolateBootError::OsSignalDispatcher`] when the dispatcher
    /// thread cannot start.
    #[doc(hidden)]
    pub fn claim_os_signals(
        &mut self,
        route: impl Fn(dreamvm_resources::os_signal::OsSignal, &dyn Fn() -> bool)
        + Send
        + Sync
        + 'static,
    ) -> Result<(), IsolateBootError> {
        if self.os_signals.is_none() {
            let dir = Arc::downgrade(&self.dir);
            let atoms = Arc::clone(&self.atoms);
            let owner = dreamvm_resources::os_signal::claim(move |signal| {
                route(signal, &|| {
                    dir.upgrade()
                        .is_some_and(|dir| notify_erl_signal_server(&dir, &atoms, signal))
                });
            })
            .map_err(|error| match error {
                dreamvm_resources::os_signal::ClaimError::AlreadyOwned => {
                    IsolateBootError::OsSignalsOwned
                }
                dreamvm_resources::os_signal::ClaimError::Dispatcher(error) => {
                    IsolateBootError::OsSignalDispatcher(error)
                }
            })?;
            *self
                .subsystems
                .os_signal_scope
                .write()
                .unwrap_or_else(|e| e.into_inner()) = Some(owner.scope());
            self.dir.bump_subsystems_epoch();
            self.os_signals = Some(owner);
        }
        Ok(())
    }

    /// The OS signal claim, when [`Self::claim_os_signals`] has succeeded.
    #[doc(hidden)]
    #[must_use]
    pub fn os_signals(&self) -> Option<&dreamvm_resources::os_signal::OsSignalOwner> {
        self.os_signals.as_ref()
    }

    /// Enables monotonic wall-clock timer evaluation and doorbell parking for live CLI/daemon runs.
    #[doc(hidden)]
    pub fn enable_real_time_clock(&self) {
        self.dir.enable_real_time_clock();
        let subs = &self.subsystems;
        subs.dirty_bif_waker.get_or_init(|| {
            register_core_vm_dirty_waker(
                subs.resources.table_id(),
                &self.dir,
                &self.atoms,
                &subs.resources,
            )
        });
    }

    /// Updates `erlang:system_info(schedulers_online)`.
    #[doc(hidden)]
    pub fn set_online_schedulers(&self, online: usize) {
        self.dir.set_online_schedulers(online);
    }

    /// Publishes the VM's local node name and creation across `PidSlotDirectory`, `CodeServer`,
    /// and the NIF `local_node` callback (`erlang:node/0` and ETF wire encoding).
    #[doc(hidden)]
    pub fn set_local_node_identity(&self, node_name: &str, creation: u32) {
        let node_atom = self.atoms.intern(node_name);
        self.dir.set_local_node_atom(node_atom);
        let vm_id = dreamvm_core_heap::etf_wire::VmIdentity::new(&self.atoms, node_name, creation);
        self.shared_cs.set_local_vm_identity(vm_id);
        if let Ok(erly_node) = Atom::from_utf8(node_name.as_bytes()) {
            self.owners.set_node_identity(erly_node, creation);
        }
    }

    /// Returns the shared live slice-budget handle for this VM.
    #[must_use]
    pub fn slice_budget_handle(&self) -> SliceBudgetHandle {
        self.slice_budget.clone()
    }

    /// Returns the active preemption slice policy for this VM.
    #[must_use]
    pub fn slice_policy(&self) -> SlicePolicy {
        self.slice_budget.policy()
    }

    /// Dynamically updates the preemptive slice reduction budget for subsequent scheduler turns.
    ///
    /// # Errors
    ///
    /// Returns [`SlicePolicyError`] if the update is incompatible with the VM profile.
    pub fn set_slice_reductions(&self, reds: NonZeroU32) -> Result<(), SlicePolicyError> {
        self.set_slice_policy(SlicePolicy::Preemptive(reds))
    }

    /// Dynamically updates the scheduler slice policy (`Preemptive(N)` or `Cooperative`).
    ///
    /// # Errors
    ///
    /// Returns [`SlicePolicyError::CooperativeUnsupportedInIsolate`] when attempting to enable
    /// cooperative scheduling on a finite-fuel sandboxed isolate.
    pub fn set_slice_policy(&self, policy: SlicePolicy) -> Result<(), SlicePolicyError> {
        if self.isolate_state.is_some() && policy.is_cooperative() {
            return Err(SlicePolicyError::CooperativeUnsupportedInIsolate);
        }
        self.slice_budget.store_policy(policy);
        self.dir
            .context_reductions
            .store(self.slice_budget.load_turn_budget(), Ordering::Relaxed);
        if let CoreClusterBackend::Multi(pool) = &self.cluster
            && self.jit_backend.is_none()
        {
            let factory = (self.slice_budget.load_turn_budget() != self.initial_multi_slice_budget)
                .then(|| {
                    make_live_interp_beam_factory(
                        self.slice_budget.clone(),
                        self.initial_multi_slice_budget,
                    )
                });
            pool.set_custom_beam_factory(factory);
        }
        Ok(())
    }

    /// Installs an optional [`CoreJitBackend`] (such as Cranelift) for native execution.
    #[doc(hidden)]
    pub fn set_jit_backend(&mut self, backend: Option<Box<dyn CoreJitBackend>>) {
        if let CoreClusterBackend::Multi(pool) = &self.cluster {
            let factory = match backend.as_ref() {
                Some(b) => b.multi_pool_beam_factory_with_handle(self.slice_budget.clone()),
                None => (self.slice_budget.load_turn_budget() != self.initial_multi_slice_budget)
                    .then(|| {
                        make_live_interp_beam_factory(
                            self.slice_budget.clone(),
                            self.initial_multi_slice_budget,
                        )
                    }),
            };
            pool.set_custom_beam_factory(factory);
        }
        self.jit_backend = backend;
    }

    /// Returns `true` when a native [`CoreJitBackend`] is attached.
    #[must_use]
    pub fn has_jit_backend(&self) -> bool {
        self.jit_backend.is_some()
    }

    /// Installs a custom host output sink for `user` (`stdout`) and `standard_error` (`stderr`).
    #[doc(hidden)]
    pub fn set_host_writer(&self, writer: HostWriteFn) {
        self.shared_cs.set_host_writer(writer);
    }

    /// Configures `init:get_argument/1`, `init:get_arguments/0`, and `init:get_plain_arguments/0`.
    #[doc(hidden)]
    pub fn set_init_args(
        &self,
        mut flags: Vec<(String, Vec<Vec<String>>)>,
        plain_args: Vec<String>,
    ) {
        if !flags.iter().any(|(name, _)| name == "bindir")
            && let Some(at) = flags.iter().position(|(name, _)| name == "root")
            && let Some(root) = flags[at].1.first().and_then(|values| values.first())
        {
            let code_path = self.code_path.read().unwrap_or_else(|e| e.into_inner());
            if let Some(bindir) =
                dreamvm_core_code::otp_bindir(Path::new(root), code_path.embedded_otp_archive())
            {
                flags.insert(
                    at + 1,
                    (
                        "bindir".to_owned(),
                        vec![vec![bindir.to_string_lossy().into_owned()]],
                    ),
                );
            }
        }
        self.shared_cs.set_init_args(flags, plain_args);
    }

    /// Replaces the [`CodePath`] used for lazy `.beam` autoloading and virtual archive reads.
    ///
    /// The directories of an earlier call leave the guest-visible code path;
    /// directories guest code added stay. If OTP's code server rejects an
    /// update, the previous path stays in effect and the VM logs the refusal.
    pub fn configure_code_path(&mut self, path: CodePath) {
        if self.shared_cs.code_server_started() {
            if let Err(reason) = self.replace_booted_code_path(path) {
                tracing::warn!(%reason, "code path update failed");
            }
            return;
        }
        let dirs = path
            .get_path()
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let mut current = self.code_path.write().unwrap_or_else(|e| e.into_inner());
        self.shared_cs.replace_host_code_paths(dirs);
        *current = path;
    }

    fn replace_booted_code_path(&mut self, path: CodePath) -> Result<(), String> {
        let loader_path = match self.run_scheduled_etf("erl_prim_loader", "get_path", &[]) {
            Ok(ExecOutcome::Value(EtfTerm::Tuple(ref mut fields)))
                if fields.len() == 2 && fields[0] == EtfTerm::Atom(Atom::known("ok")) =>
            {
                fields.pop().expect("checked tuple arity")
            }
            other => return Err(format!("erl_prim_loader:get_path/0 returned {other:?}")),
        };
        let guest_path = match self.run_scheduled_etf("code", "get_path", &[]) {
            Ok(ExecOutcome::Value(path)) => erly_etf::into_list(path)
                .map_err(|shape| format!("invalid code:get_path/0 result: {shape:?}"))?,
            other => return Err(format!("code:get_path/0 returned {other:?}")),
        };

        let mut current = self.code_path.write().unwrap_or_else(|e| e.into_inner());
        let mut next = Vec::new();
        let host_dirs = path.get_path().iter().map(|dir| EtfTerm::List {
            elements: dir
                .to_string_lossy()
                .chars()
                .map(|c| EtfTerm::from_u64(u64::from(c)))
                .collect(),
            tail: Box::new(EtfTerm::Nil),
        });
        let mut host_dirs = Some(host_dirs);
        for dir in guest_path {
            let text = erly_etf::decode_string(&dir)
                .map_err(|shape| format!("invalid code path entry: {shape:?}"))?;
            if current.get_path().iter().any(|old| old == Path::new(&text)) {
                if let Some(dirs) = host_dirs.take() {
                    next.extend(dirs);
                }
            } else {
                next.push(dir);
            }
        }
        if let Some(dirs) = host_dirs {
            next.extend(dirs);
        }
        let next = EtfTerm::List {
            elements: next,
            tail: Box::new(EtfTerm::Nil),
        };
        // OTP validates the new path through the VFS, so the candidate's
        // archives must be visible while code:set_path/1 runs.
        let previous = std::mem::replace(&mut *current, path);
        drop(current);
        let update = self.set_prim_loader_path(&next).and_then(|()| {
            match self.run_scheduled_etf("code", "set_path", &[next]) {
                Ok(ExecOutcome::Value(EtfTerm::Atom(ref tag))) if tag.as_str() == "true" => Ok(()),
                other => Err(format!("code:set_path/1 returned {other:?}")),
            }
        });
        if let Err(reason) = update {
            *self.code_path.write().unwrap_or_else(|e| e.into_inner()) = previous;
            if let Err(rollback) = self.set_prim_loader_path(&loader_path) {
                return Err(format!(
                    "{reason}. Restoring the loader path failed: {rollback}"
                ));
            }
            return Err(reason);
        }
        Ok(())
    }

    fn set_prim_loader_path(&mut self, path: &EtfTerm) -> Result<(), String> {
        match self.run_scheduled_etf("erl_prim_loader", "set_path", std::slice::from_ref(path)) {
            Ok(ExecOutcome::Value(EtfTerm::Atom(ref tag))) if tag.as_str() == "ok" => Ok(()),
            other => Err(format!("erl_prim_loader:set_path/1 returned {other:?}")),
        }
    }

    /// Captures live and peak `OriginAlloc` counters for the process-wide
    /// Processes, Binary, Code, and ETS categories.
    #[doc(hidden)]
    #[must_use]
    pub fn memory_snapshot(&self) -> VmMemorySnapshot {
        VmMemorySnapshot::capture()
    }

    /// Returns the VM-wide [`dreamvm_core_heap::quota::IsolateQuotaAccount`]
    /// when configured with `max_memory`.
    #[doc(hidden)]
    #[must_use]
    pub fn memory_quota(&self) -> Option<&Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>> {
        self.subsystems.memory_quota.as_ref()
    }

    fn run_with_vm_quota<R>(&self, f: impl FnOnce() -> R) -> R {
        if let Some(ref quota) = self.subsystems.memory_quota
            && !dreamvm_core_heap::quota::has_active_isolate_quota()
        {
            dreamvm_core_heap::quota::with_isolate_quota(Some(quota), f)
        } else {
            f()
        }
    }

    /// Refreshes atom-table byte growth into any configured `max_memory` quota and checks
    /// whether total live bytes fit within the ceiling.
    ///
    /// # Errors
    ///
    /// Returns `Err((used_bytes, limit_bytes))` when sampled VM memory exceeds `max_memory`.
    #[doc(hidden)]
    pub fn check_memory_limit(&self) -> Result<(), (u64, u64)> {
        let Some(ref q) = self.subsystems.memory_quota else {
            return Ok(());
        };
        let cur_atom = self.atoms.memory().allocated;
        let mut prev_atom = self.subsystems.charged_atom_bytes.load(Ordering::Relaxed);
        while cur_atom > prev_atom {
            match self.subsystems.charged_atom_bytes.compare_exchange_weak(
                prev_atom,
                cur_atom,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    q.record_cat_alloc(
                        dreamvm_core_heap::quota::QuotaCategory::Atom,
                        cur_atom - prev_atom,
                    );
                    break;
                }
                Err(actual) => prev_atom = actual,
            }
        }
        let used = q.total_live_bytes();
        let limit = q.quota().max_total_bytes;
        if used > limit {
            Err((used as u64, limit as u64))
        } else {
            Ok(())
        }
    }

    /// Loads a `.beam` file from `path`, running its `-on_load` hook if present.
    ///
    /// # Errors
    ///
    /// Returns [`IsolateBootError`] if the file cannot be read, fails bytecode validation,
    /// or its `-on_load` function does not return `ok`.
    pub fn load_file(&mut self, path: impl AsRef<Path>) -> Result<String, IsolateBootError> {
        let p = path.as_ref();
        let bytes = std::fs::read(p).map_err(|source| IsolateBootError::Io {
            path: p.display().to_string(),
            source,
        })?;
        let filename = p.display().to_string();
        let origin = dreamvm_core_code::LoadOrigin::File(filename.clone());
        self.load_bytes_with_origin(&bytes, &filename, Some(origin))
    }

    /// Parses and registers raw `.beam` bytes, executing any `-on_load` hook before returning.
    ///
    /// # Errors
    ///
    /// Returns [`IsolateBootError`] if bytecode validation or `-on_load` execution fails.
    pub fn load_bytes(&mut self, bytes: &[u8], label: &str) -> Result<String, IsolateBootError> {
        self.load_bytes_with_origin(bytes, label, None)
    }

    fn load_bytes_with_origin(
        &mut self,
        bytes: &[u8],
        label: &str,
        origin: Option<dreamvm_core_code::LoadOrigin>,
    ) -> Result<String, IsolateBootError> {
        let options = self.code_server().load_options();
        let atoms = Arc::clone(&self.atoms);
        let code_mod = self
            .run_with_vm_quota(|| load_beam_module_with(bytes, &atoms, options))
            .map_err(|e| IsolateBootError::BeamLoad {
                label: label.to_owned(),
                detail: format!("{e:?}"),
            })?;
        let mod_name = self
            .atoms
            .resolve(code_mod.name_atom)
            .unwrap_or_else(|| label.to_owned());
        tracing::trace!(
            target: "dreamvm_code_server::load",
            module = %mod_name,
            "module prepared"
        );
        let subs = Arc::clone(&self.subsystems);
        let _vm_context =
            dreamvm_resources::vm_settings::enter(Arc::clone(&self.subsystems.vm_context));
        let budget = self.slice_budget.load_turn_budget();
        let max_turns = self.config.max_turns;
        let iso_st = self.isolate_state.clone();
        match &mut self.cluster {
            CoreClusterBackend::Single(sim) => {
                let run_load = || {
                    subs.enter_turn_scopes(|| {
                        sim.load_beam_module_with_origin(code_mod, budget, max_turns, origin)
                            .map_err(|e| IsolateBootError::BeamLoad {
                                label: mod_name.clone(),
                                detail: format!("{e:?}"),
                            })
                    })
                };
                if let Some(st) = iso_st {
                    st.enter_scope(run_load)?;
                } else {
                    run_load()?;
                }
            }
            CoreClusterBackend::Multi(pool) => {
                let quota = subs.memory_quota.clone();
                let run_multi_load = || {
                    pool.load_beam_module_with_origin(
                        code_mod,
                        std::time::Duration::from_secs(30),
                        origin,
                    )
                    .map_err(|e| IsolateBootError::BeamLoad {
                        label: mod_name.clone(),
                        detail: format!("{e:?}"),
                    })
                };
                if quota.is_some() && !dreamvm_core_heap::quota::has_active_isolate_quota() {
                    dreamvm_core_heap::quota::with_isolate_quota(quota.as_ref(), run_multi_load)?;
                } else {
                    run_multi_load()?;
                }
            }
        }
        self.drain_resource_finalizers();
        Ok(mod_name)
    }

    /// Disables `schedule = "thread"` reentrant BIF admission on this isolate
    /// (used by synchronous [`crate::script_sandbox::ScriptSandbox`], whose virtual
    /// clock does not govern raw OS worker threads).
    pub(crate) fn disable_reentrant_thread_workers(&self) {
        self.subsystems
            .reentrant_host
            .set_allow_thread_workers(false);
    }

    /// Stops the VM: joins any scheduler worker threads, closes ports, fences native
    /// callables, and runs pending resource finalizers.
    ///
    /// The call is synchronous and has no time limit; it returns once every step
    /// has finished. The outcome reports whether the VM had halted before it stopped.
    pub fn stop(mut self) -> VmIsolateShutdownOutcome {
        self.stop_in_place()
    }

    /// Stops the VM under a single monotonic `timeout` covering idle scheduler drain,
    /// actor and bridge teardown, resource owner-down hooks, and joining any spawned
    /// OS worker threads.
    ///
    /// Returns [`VmIsolateShutdownOutcome::TimedOut`] if the drain or worker joins
    /// exceed `timeout`; any still-running worker threads are detached cleanly while
    /// retaining their `Arc`-owned VM state and pool permits until physical exit.
    #[must_use]
    pub fn stop_with_timeout(mut self, timeout: std::time::Duration) -> VmIsolateShutdownOutcome {
        let deadline = crate::core_host::homes::ShutdownDeadline::from_timeout(Some(timeout));
        self.stop_in_place_with_deadline(Some(timeout), deadline)
    }

    fn stop_in_place(&mut self) -> VmIsolateShutdownOutcome {
        self.stop_in_place_with_deadline(None, crate::core_host::homes::ShutdownDeadline::Unbounded)
    }

    fn stop_in_place_with_deadline(
        &mut self,
        timeout: Option<std::time::Duration>,
        deadline: crate::core_host::homes::ShutdownDeadline,
    ) -> VmIsolateShutdownOutcome {
        self.stopped.store(true, Ordering::Release);
        let drained = match (&mut self.cluster, timeout) {
            (CoreClusterBackend::Multi(pool), Some(dur)) => {
                pool.wait_until_idle(deadline.remaining().unwrap_or(dur))
            }
            _ => true,
        };
        let halted = match &mut self.cluster {
            CoreClusterBackend::Single(sim) => sim.halt_status(),
            CoreClusterBackend::Multi(pool) => pool.halt_status(),
        };
        let all_joined = self.release_vm_custody_with_deadline(deadline);
        self.os_signals.take();
        if !all_joined {
            VmIsolateShutdownOutcome::TimedOut
        } else if let Some(status) = halted {
            VmIsolateShutdownOutcome::Halted { status }
        } else if drained {
            VmIsolateShutdownOutcome::Drained
        } else {
            VmIsolateShutdownOutcome::TimedOut
        }
    }

    fn release_vm_custody(&mut self) {
        let _ = self
            .release_vm_custody_with_deadline(crate::core_host::homes::ShutdownDeadline::Unbounded);
    }

    fn release_vm_custody_with_deadline(
        &mut self,
        deadline: crate::core_host::homes::ShutdownDeadline,
    ) -> bool {
        if self.stopped_done {
            return true;
        }
        self.stopped_done = true;
        self.stopped.store(true, Ordering::Release);
        let shutdown_det = DetachedTerm::immediate(RawWord::atom(self.atoms.intern("shutdown")));
        match &mut self.cluster {
            CoreClusterBackend::Single(sim) => {
                // Fire resource owner-down hooks before dropping actor heaps, matching
                // normal `terminate_actor` ordering (`MultiSchedulerPool` does the same
                // on each shard thread right before `drop_contained(actor)`).
                {
                    use dreamvm_core_actor::CoreSubsystemHooks as _;
                    for raw in self.dir.all_live_pids() {
                        self.subsystems.on_exit_owner_resources(raw, &shutdown_det);
                    }
                }
                // Drop every actor's heap, mailbox, process dictionary, timer wheel,
                // and completed result records before draining resource finalizers.
                sim.shards.clear();
                sim.clear_completed_records();
            }
            CoreClusterBackend::Multi(pool) => {
                pool.shutdown_and_join();
                pool.clear_completed_records();
            }
        }
        #[cfg(any(feature = "fs", feature = "net"))]
        for raw in self.dir.all_live_pids() {
            #[cfg(feature = "fs")]
            let _ = self.file_registry.on_process_exit(raw);
            #[cfg(feature = "net")]
            let _ = self.socket_registry.on_process_exit(raw);
            #[cfg(feature = "ports")]
            let _ = self.port_host.on_linked_process_exit(
                raw,
                &DetachedTerm::immediate(RawWord::atom(dreamvm_core_word::ATOM_NORMAL)),
            );
        }
        #[cfg(feature = "ports")]
        {
            let mut traces = Vec::new();
            for port in self.port_host.live_ports() {
                if let Some(info) = self.port_host.port_info(port) {
                    let _ = self
                        .port_host
                        .port_close(port, info.connected_owner, &mut traces);
                    self.dir.release_port_name(port);
                }
            }
        }
        #[cfg(feature = "ets")]
        for table in self.ets_registry.tables() {
            let _ = self
                .ets_registry
                .shutdown_owner_without_heir(table.owner_pid());
        }
        // Sweep any remaining registered PIDs (for example queued spawns never admitted to a
        // shard) via the idempotent owner registry without re-firing external subsystem hooks.
        for raw in self.dir.all_live_pids() {
            if let Some(cpid) = dreamvm_resources::core_resource::CorePid::from_raw(raw) {
                let _ = self
                    .owners
                    .fire_owner_down_with_reason(cpid, Some("shutdown"));
            }
        }
        self.owners.stop_vm();
        let joins = {
            let mut guard = self
                .thread_joins
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.stopped.store(true, Ordering::Release);
            core::mem::take(&mut *guard)
        };
        let all_joined = crate::core_host::homes::join_threads_with_deadline(
            joins,
            std::thread::current().id(),
            deadline,
        );
        for raw in self.dir.all_live_pids() {
            let _ = self.dir.begin_exit(raw);
            self.dir.release_pid(raw);
        }
        let _ = self.dir.clear_bif_timers(None);
        for shard in &self.dir.shards {
            let mut spawns = Vec::new_in(OriginAlloc::new());
            shard.drain_spawns(&mut spawns);
            drop(spawns);
            drop(shard.take_immigrants());
        }
        self.shared_cs.persistent_terms.erase_all();
        while self.shared_cs.literals.switch_area() {}
        self.shared_cs.app_env.restore_boot_snapshot(Vec::new());
        #[cfg(feature = "grains")]
        {
            crate::grain_host::GrainHost::shutdown_standalone_for_atoms(
                Arc::as_ptr(&self.atoms),
                None,
            );
            crate::grain_beam::unregister_beam_vm_attachment(&self.atoms);
        }
        self.subsystems.tty_select.retire();
        // No process runs any more. The subsystems own the Rustler lease,
        // whose callbacks own the directory, so the directory lets go of them.
        self.dir.set_subsystems(None);
        self.shared_cs.resources.fence_all_native_callables();
        self.drain_resource_finalizers();
        if let Some(lease) = self.rustler_lease.take() {
            lease.drain_finalizers(usize::MAX);
        }
        let _ = self.shared_cs.resources.close();
        // A port holds its host, so only this ends the inet threads.
        #[cfg(feature = "ports")]
        self.port_host.stop();
        self.extensions().close();
        all_joined
    }

    pub(crate) fn extensions(&self) -> &VmExtensions {
        &self.shared_cs.extensions
    }

    pub(crate) fn install_initial_extensions(
        &self,
        extensions: InitialExtensions,
    ) -> Result<(), ExtensionInitError> {
        extensions.install(
            self.extensions(),
            &self.atoms,
            Some(&self.shared_cs.literals),
        )
    }

    /// Stores `value` for this VM's native functions, replacing an earlier one of the same
    /// type.
    ///
    /// # Errors
    ///
    /// [`ExtensionError::VmStopped`] once the VM has stopped; `value` is dropped.
    pub fn insert_extension<T: std::any::Any + Send + Sync>(
        &self,
        value: T,
    ) -> Result<(), ExtensionError> {
        self.extensions().insert(value)
    }

    /// The VM's `T`, if it has one and has not stopped.
    #[must_use]
    pub fn extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.extensions().get()
    }

    /// Stores an existing shared extension under `T`.
    ///
    /// # Errors
    ///
    /// Returns [`ExtensionError::VmStopped`] once this isolate stops.
    pub fn insert_extension_arc<T: std::any::Any + Send + Sync>(
        &self,
        value: Arc<T>,
    ) -> Result<(), ExtensionError> {
        self.extensions().insert_arc(value)
    }

    /// Install a value and return this handle. Passing `Arc<T>` registers
    /// it under `Arc<T>`.
    ///
    /// # Errors
    ///
    /// Returns [`ExtensionError::VmStopped`] if the store has closed.
    pub fn with_extension<T: std::any::Any + Send + Sync>(
        self,
        value: T,
    ) -> Result<Self, ExtensionError> {
        self.insert_extension(value)?;
        Ok(self)
    }

    /// Install a shared value under `T` and return this handle.
    ///
    /// # Errors
    ///
    /// Returns [`ExtensionError::VmStopped`] if the store has closed.
    pub fn with_extension_arc<T: std::any::Any + Send + Sync>(
        self,
        value: Arc<T>,
    ) -> Result<Self, ExtensionError> {
        self.insert_extension_arc(value)?;
        Ok(self)
    }

    /// Reads the extension registered under `T`.
    ///
    /// # Errors
    ///
    /// Returns [`ExtensionError::VmStopped`] once this isolate stops.
    pub fn try_extension<T: std::any::Any + Send + Sync>(
        &self,
    ) -> Result<Option<Arc<T>>, ExtensionError> {
        self.extensions().try_get()
    }

    /// Boots a [`VmIsolate`] from `config`, runs `body(&mut vm)`, then calls
    /// [`Self::stop`] whatever `body` returned, and returns both results.
    pub fn run<F, R>(config: VmIsolateConfig, body: F) -> (R, VmIsolateShutdownOutcome)
    where
        F: FnOnce(&mut Self) -> R,
    {
        let mut vm = Self::with_config(config);
        let out = body(&mut vm);
        let shutdown = vm.stop();
        (out, shutdown)
    }

    /// Verifies that every `(module, function, arity)` import declaration is exported
    /// by a loaded module, an autoloadable `.beam` module on [`CodePath`], or a linked BIF.
    /// It reads an autoloadable module's exports without loading it.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_nif::BeamExportVerificationError`] listing all missing modules, missing
    /// exports, and arity mismatches.
    pub fn verify_beam_module_exports<'a>(
        &self,
        declarations: impl IntoIterator<Item = (&'a str, &'a str, u32)>,
    ) -> Result<(), dreamvm_nif::BeamExportVerificationError> {
        verify_beam_imports(Some(&self.code_server()), &self.atoms, declarations)
    }

    /// Preloads DREAM's embedded boot/kernel support `.beam` modules (`dreamvm_user_io`,
    /// `dreamvm_boot`, `dreamvm_log_handler` when the `logging` feature is on,
    /// `dreamvm_dist_ac`, `dreamvm_net_kernel`, `dreamvm_grain`), skipping any module
    /// already loaded, and seeds `{dreamvm_user_io, encoding}` in `persistent_term`.
    ///
    /// # Errors
    ///
    /// Returns [`IsolateBootError`] if any embedded `.beam` fails validation.
    pub fn preload_boot_support_modules(&mut self) -> Result<(), IsolateBootError> {
        // OTP's preloaded modules come first, as in the emulator, so the atoms they
        // introduce precede DREAM's own support modules' atoms.
        self.preload_otp_modules()?;
        let cs_now = self.code_server();
        for &(mod_name, bytes) in BOOT_SUPPORT_MODULES {
            let ma = self.atoms.intern(mod_name);
            if cs_now.active_id_of(ma).is_none() {
                self.load_bytes(bytes, &format!("{mod_name}.beam"))?;
            }
        }
        // OTP's own `net_kernel:start_link/1` starts `net_sup`'s `net_kernel` child
        // (`erl_distribution.erl:98`, `net_kernel.erl:911`), completing its options
        // and calling `gen_server:start_link({local, net_kernel}, net_kernel, ...)`.
        // DREAM owns the handshake and every connection in Rust, so the server's
        // `gen_server` callbacks are `dreamvm_net_kernel`'s: its `init/1` runs OTP's
        // listen sequence through the `epmd_module` and hands the bound listener to
        // the native node, and the rest answer the calls OTP code makes of a
        // `net_kernel` whose connections it does not hold. Every other `net_kernel`
        // export stays OTP code.
        let functions = [
            ("init", 1),
            ("handle_call", 3),
            ("handle_cast", 2),
            ("handle_info", 2),
            ("terminate", 2),
            ("code_change", 3),
        ]
        .map(|(name, arity)| (self.atoms.intern(name), arity))
        .to_vec();
        self.code_server()
            .set_export_redirect(dreamvm_core_code::ExportRedirect {
                module: self.atoms.intern("net_kernel"),
                functions,
                target_module: self.atoms.intern("dreamvm_net_kernel"),
            });

        // Seed `{dreamvm_user_io, encoding} => unicode | latin1` into `persistent_term`
        // so `dreamvm_user_io:default_opts/0` selects the configured stream encoding.
        let cs = self.code_server();
        let atoms = &self.atoms;
        let enc_str = if self.config.unicode_stdio {
            "unicode"
        } else {
            "latin1"
        };
        let key_etf = EtfTerm::Tuple(vec![
            EtfTerm::Atom(
                Atom::from_utf8(b"dreamvm_user_io").unwrap_or_else(|_| Atom::known("undefined")),
            ),
            EtfTerm::Atom(Atom::known("encoding")),
        ]);
        let val_etf = EtfTerm::Atom(
            Atom::from_utf8(enc_str.as_bytes()).unwrap_or_else(|_| Atom::known("unicode")),
        );
        let mut owner = RegionOwner::with_literals(128, 32, cs.global_literals());
        let kw = etf_to_raw_word_on_owner(&mut owner, atoms, &key_etf);
        let vw = etf_to_raw_word_on_owner(&mut owner, atoms, &val_etf);
        let _ = owner.with_heap_mut(|h| self.shared_cs.persistent_terms.put(h, atoms, kw, vw));
        Ok(())
    }

    /// Loads OTP's preloaded modules from the code path before any BEAM code runs.
    /// Lazy loading would park the first caller of each module on an autoload trap and
    /// reorder scheduling around it. A module already loaded, or missing from the code
    /// path, is skipped and left to autoload; a module on the path whose load fails
    /// propagates that error.
    fn preload_otp_modules(&mut self) -> Result<(), IsolateBootError> {
        let cs = self.code_server();
        for &name in dreamvm_core_code::OTP_PRELOADED_MODULES {
            let mod_atom = self.atoms.intern(name);
            if cs.active_id_of(mod_atom).is_some() {
                continue;
            }
            let Some((bytes, _)) = cs.read_autoload(name) else {
                continue;
            };
            let origin = dreamvm_core_code::LoadOrigin::Preloaded;
            self.load_bytes_with_origin(&bytes, &format!("{name}.beam"), Some(origin))?;
        }
        Ok(())
    }

    /// Boots the VM the way ERTS does (`erl_start` in `erl_init.c`).
    #[doc(hidden)]
    pub fn boot_through_init(
        &mut self,
        boot_args: &[InitArg],
    ) -> Result<RawWord, IsolateBootError> {
        use dreamvm_core_actor::ProcessPriority::{High, Normal};

        self.preload_boot_support_modules()?;
        self.shared_cs.arm_boot_handoff();
        if boot_args_invoke_dreamvm_boot_start(boot_args) {
            self.shared_cs.set_boot_in_progress();
        }
        let args = EtfTerm::List {
            elements: boot_args.iter().map(InitArg::to_term).collect(),
            tail: Box::new(EtfTerm::Nil),
        };
        // `erl_first_process_otp`: the first process, which becomes `init`.
        let init = self.spawn_init_process(&[EtfTerm::Atom(Atom::known("init")), args]);
        // `erl_system_process_otp`, in `erl_start`'s order.
        let _ = self.spawn_system_process("erts_code_purger", High);
        // The collector that releases retired literal areas.
        let collector = self.spawn_system_process("erts_literal_area_collector", High);
        let _ = self.shared_cs.literal_area_collector.set(collector);
        // The cleaner that finishes destroyed trace sessions.
        let cleaner = self.spawn_system_process("erts_trace_cleaner", Normal);
        self.dir()
            .trace_cleaner
            .store(cleaner.0, std::sync::atomic::Ordering::Release);
        Ok(init)
    }

    /// `erl_first_process_otp`: `erl_init:start/2` with `args`, as the system
    /// process `erts_internal:is_system_process/1` reports `init` to be.
    fn spawn_init_process(&mut self, args: &[EtfTerm]) -> RawWord {
        self.spawn_background_mfa(
            "erl_init",
            "start",
            args,
            Some(dreamvm_core_actor::ProcessPriority::Normal),
        )
    }
}

/// One argument of OTP's `init:boot/1`.
///
/// It has no `Debug`: an argument can be a cookie.
#[doc(hidden)]
#[derive(Clone, PartialEq, Eq)]
pub enum InitArg {
    /// A command-line argument, which `init` reads as a flag when it starts
    /// with `-`.
    Token(OsString),
    /// A flag's value that starts with `-`. `init` looks for flags only among
    /// binaries, so this one reaches it as an atom.
    Value(Atom),
}

impl InitArg {
    /// `text` as the value of the flag before it, however it is spelled.
    #[must_use]
    pub fn value(text: &str) -> Self {
        match text.parse() {
            Ok(atom) if text.starts_with('-') => Self::Value(atom),
            _ => Self::from(text),
        }
    }

    /// The argument's text, in the platform's encoding.
    #[must_use]
    pub fn as_os_str(&self) -> &OsStr {
        match self {
            Self::Token(token) => token,
            Self::Value(atom) => OsStr::new(atom.as_str()),
        }
    }

    /// Whether `init` reads the argument as a flag.
    #[must_use]
    pub fn is_flag(&self) -> bool {
        matches!(self, Self::Token(token) if token.as_encoded_bytes().starts_with(b"-"))
    }

    fn to_term(&self) -> EtfTerm {
        match self {
            Self::Token(token) => EtfTerm::Binary(token.as_encoded_bytes().to_vec()),
            Self::Value(atom) => EtfTerm::Atom(atom.clone()),
        }
    }
}

impl<T: Into<OsString>> From<T> for InitArg {
    fn from(token: T) -> Self {
        Self::Token(token.into())
    }
}

/// Returns `true` when `boot_args` (before `-extra`) contains an OTP `-s` flag group
/// invoking `dreamvm_boot:start`, `dreamvm_boot:daemon`, or
/// `dreamvm_boot:snapshot_barrier` (each calls `dreamvm_internal:boot_script_done/0`
/// once boot applications finish starting).
fn boot_args_invoke_dreamvm_boot_start(boot_args: &[InitArg]) -> bool {
    let end = boot_args
        .iter()
        .position(|arg| arg.is_flag() && arg.as_os_str() == "-extra")
        .unwrap_or(boot_args.len());
    let boot_args = &boot_args[..end];
    boot_args.iter().enumerate().any(|(index, flag)| {
        let mut words = boot_args[index + 1..]
            .iter()
            .take_while(|arg| !arg.is_flag())
            .map(InitArg::as_os_str);
        flag.is_flag()
            && flag.as_os_str() == "-s"
            && words.next().is_some_and(|module| module == "dreamvm_boot")
            && words.next().is_none_or(|function| {
                ["start", "daemon", "snapshot_barrier"]
                    .iter()
                    .any(|name| function == *name)
            })
    })
}

#[cfg(test)]
mod boot_in_progress_arg_tests {
    use super::{InitArg, boot_args_invoke_dreamvm_boot_start};

    fn s(args: &[&str]) -> Vec<InitArg> {
        args.iter().copied().map(InitArg::from).collect()
    }

    #[test]
    fn matches_only_pre_extra_dreamvm_boot_start_or_daemon() {
        assert!(boot_args_invoke_dreamvm_boot_start(&s(&[
            "-noshell",
            "-s",
            "dreamvm_boot",
            "start",
        ])));
        assert!(boot_args_invoke_dreamvm_boot_start(&s(&[
            "-s",
            "dreamvm_boot",
            "daemon",
            "kernel",
        ])));
        assert!(boot_args_invoke_dreamvm_boot_start(&s(&[
            "-s",
            "dreamvm_boot",
            "snapshot_barrier",
        ])));
        assert!(boot_args_invoke_dreamvm_boot_start(&s(&[
            "-s",
            "dreamvm_boot",
            "-eval",
            "ok.",
        ])));
        assert!(!boot_args_invoke_dreamvm_boot_start(&s(&[
            "-s",
            "dreamvm_boot",
            "run_entry",
        ])));
        assert!(!boot_args_invoke_dreamvm_boot_start(&s(&[
            "-noshell",
            "-extra",
            "-s",
            "dreamvm_boot",
            "start",
        ])));
        assert!(!boot_args_invoke_dreamvm_boot_start(&s(&[
            "-eval",
            "dreamvm_boot",
        ])));
    }
}

impl VmIsolate {
    /// `erl_system_process_otp`: `module:start()` as a system process at `priority`.
    fn spawn_system_process(
        &mut self,
        module: &str,
        priority: dreamvm_core_actor::ProcessPriority,
    ) -> RawWord {
        match &mut self.cluster {
            CoreClusterBackend::Single(sim) => {
                sim.spawn_system_beam_mfa(module, "start", &[], priority)
            }
            CoreClusterBackend::Multi(pool) => {
                pool.spawn_system_beam_mfa(module, "start", &[], priority)
            }
        }
    }

    /// Ensures the headless OTP kernel I/O and boot servers (`user`, `standard_error`,
    /// `init`, `user_drv`, `erl_prim_loader`, `erts_code_purger`) are running in this VM.
    ///
    /// # Errors
    ///
    /// Returns [`IsolateBootError`] if loading or starting `dreamvm_user_io` fails, or
    /// [`IsolateBootError::Halted`] if a startup step halts the VM.
    pub fn ensure_kernel_io(&mut self) -> Result<(), IsolateBootError> {
        if self.kernel_io_ready {
            return Ok(());
        }
        self.preload_boot_support_modules()?;

        for app in ["kernel", "stdlib"] {
            let a = self.atoms.intern(app);
            let _ = self.shared_cs.mark_app_started(a);
        }

        match self.run_scheduled_etf("dreamvm_user_io", "ensure_kernel_io", &[])? {
            ExecOutcome::Value(_) => {}
            ExecOutcome::Halted(status) => return Err(IsolateBootError::Halted { status }),
            ExecOutcome::Exception { class, reason } => {
                return Err(IsolateBootError::BeamLoad {
                    label: "dreamvm_user_io:ensure_kernel_io/0".to_owned(),
                    detail: format!("{class}:{reason:?}"),
                });
            }
        }
        // The remaining initializers are best effort, but one that halts the VM
        // ends startup with that status.
        let run_initializer = |vm: &mut Self, module: &str, function: &str| match vm
            .run_scheduled_etf(module, function, &[])
        {
            Ok(ExecOutcome::Halted(status)) => Err(IsolateBootError::Halted { status }),
            _ => Ok(()),
        };
        let fs2 = self.atoms.intern("file_server_2");
        if self.dir.whereis_name(fs2).is_none()
            && self.check_module_export("file_server", "start", 0).is_ok()
        {
            run_initializer(self, "file_server", "start")?;
        }
        // `kernel:start` initializes the shell os:cmd/1,2 runs before user
        // code; this headless kernel does not start `kernel`, so run its
        // real initializer rather than synthesizing the persistent term.
        if self
            .check_module_export("os", "internal_init_cmd_shell", 0)
            .is_ok()
        {
            run_initializer(self, "os", "internal_init_cmd_shell")?;
        }
        if self.check_module_export("prim_socket", "init", 0).is_ok() {
            run_initializer(self, "prim_socket", "init")?;
        }
        self.kernel_io_ready = true;
        Ok(())
    }

    /// Spawns `module:function(args...)` asynchronously onto the cluster without waiting for exit.
    #[doc(hidden)]
    pub fn spawn_background_beam_mfa(
        &mut self,
        module: &str,
        function: &str,
        args: &[EtfTerm],
    ) -> RawWord {
        self.spawn_background_mfa(module, function, args, None)
    }

    /// [`Self::spawn_background_beam_mfa`], as a system process at the given
    /// priority when `system_priority` is set.
    fn spawn_background_mfa(
        &mut self,
        module: &str,
        function: &str,
        args: &[EtfTerm],
        system_priority: Option<dreamvm_core_actor::ProcessPriority>,
    ) -> RawWord {
        let cs = self.code_server();
        let atoms = Arc::clone(&self.atoms);
        let quota = self.subsystems.memory_quota.clone();
        let det_args: Vec<DetachedTerm> =
            if quota.is_some() && !dreamvm_core_heap::quota::has_active_isolate_quota() {
                dreamvm_core_heap::quota::with_isolate_quota(quota.as_ref(), || {
                    args.iter()
                        .map(|t| {
                            etf_to_detached_with_resources(
                                &atoms,
                                &cs.global_literals(),
                                Some(&self.shared_cs.resources),
                                t,
                            )
                        })
                        .collect()
                })
            } else {
                args.iter()
                    .map(|t| {
                        etf_to_detached_with_resources(
                            &atoms,
                            &cs.global_literals(),
                            Some(&self.shared_cs.resources),
                            t,
                        )
                    })
                    .collect()
            };
        let spawn = |cluster: &mut CoreClusterBackend| match (cluster, system_priority) {
            (CoreClusterBackend::Single(sim), None) => {
                sim.spawn_beam_mfa(module, function, &det_args)
            }
            (CoreClusterBackend::Multi(pool), None) => {
                pool.spawn_beam_mfa(module, function, &det_args)
            }
            (CoreClusterBackend::Single(sim), Some(priority)) => {
                sim.spawn_system_beam_mfa(module, function, &det_args, priority)
            }
            (CoreClusterBackend::Multi(pool), Some(priority)) => {
                pool.spawn_system_beam_mfa(module, function, &det_args, priority)
            }
        };
        if quota.is_some() && !dreamvm_core_heap::quota::has_active_isolate_quota() {
            dreamvm_core_heap::quota::with_isolate_quota(quota.as_ref(), || {
                spawn(&mut self.cluster)
            })
        } else {
            spawn(&mut self.cluster)
        }
    }

    /// Spawns `module:function(args...)` on the cluster and drives it
    /// until completion or VM halt.
    ///
    /// Pids, ports, and references keep their identity across this boundary
    /// in both directions, including a fun's creator pid: one naming this
    /// VM's node and creation is local, any other stays foreign, and every
    /// number is preserved.
    ///
    /// # Errors
    ///
    /// Returns [`IsolateBootError`] if native compilation fails or the call needs more
    /// than `max_turns` turns. Either way the call's process is stopped, so it never
    /// runs later.
    pub fn run_scheduled_etf(
        &mut self,
        module: &str,
        function: &str,
        args: &[EtfTerm],
    ) -> Result<ExecOutcome, IsolateBootError> {
        let cs = self.code_server();
        let det_args: Vec<DetachedTerm> = args
            .iter()
            .map(|t| {
                etf_to_detached_with_resources(
                    &self.atoms,
                    &cs.global_literals(),
                    Some(&self.shared_cs.resources),
                    t,
                )
            })
            .collect();
        let max_turns = self.config.max_turns;
        let limit_exceeded = || IsolateBootError::TurnLimitExceeded {
            mfa: format!("{module}:{function}/{}", args.len()),
            max_turns,
        };
        // A call with no turns to run is refused before it is dispatched.
        if max_turns == 0 {
            return Err(limit_exceeded());
        }
        match &mut self.cluster {
            CoreClusterBackend::Single(sim) => {
                sim.clear_halt_status();
                let root_pid = sim.spawn_beam_mfa(module, function, &det_args);
                sim.set_target_actor(Some(root_pid));
                let driven = self.drive_cluster();
                let CoreClusterBackend::Single(sim) = &mut self.cluster else {
                    unreachable!("the scheduler backend does not change during a call");
                };
                sim.set_target_actor(None);
                let turns = match driven {
                    Ok(turns) => turns,
                    Err(err) => {
                        sim.abort_call_actor(root_pid);
                        return Err(err);
                    }
                };
                if let Some(status) = sim.halt_status() {
                    return Ok(ExecOutcome::Halted(status));
                }
                if turns >= max_turns && !sim.has_completed_record(root_pid) {
                    sim.abort_call_actor(root_pid);
                    return Err(limit_exceeded());
                }
                Ok(self.project_completed_actor(root_pid))
            }
            CoreClusterBackend::Multi(pool) => {
                pool.clear_halt_status();
                // Scheduler threads run the call. Wake on its completion or a halt,
                // and apply the turn limit to every scheduler's turns since dispatch,
                // as the single-threaded driver does.
                let start_turns = total_dir_turns(&self.dir);
                let used_turns = |dir: &dreamvm_core_actor::PidSlotDirectory| {
                    total_dir_turns(dir).saturating_sub(start_turns)
                };
                let root_pid = pool.spawn_beam_mfa(module, function, &det_args);
                let CoreClusterBackend::Multi(pool) = &self.cluster else {
                    unreachable!("the scheduler backend does not change during a call");
                };
                while !pool.wait_for_target_or_halt(root_pid, MULTI_TURN_LIMIT_POLL)
                    && used_turns(&self.dir) < max_turns as u64
                {}
                if let Some(status) = pool.halt_status() {
                    pool.discard_completed_record(root_pid);
                    self.drain_resource_finalizers();
                    return Ok(ExecOutcome::Halted(status));
                }
                // A call that finished between checks still had to fit the limit.
                if !pool.has_completed_record(root_pid) || used_turns(&self.dir) > max_turns as u64
                {
                    self.retire_multi_runner_bounded(root_pid);
                    self.drain_resource_finalizers();
                    return Err(limit_exceeded());
                }
                self.drain_resource_finalizers();
                Ok(self.project_completed_actor(root_pid))
            }
        }
    }

    /// [`Self::run_scheduled_etf`] bounded by an [`EntryBudget`] of reductions
    /// and idle wait time.
    ///
    /// # Errors
    ///
    /// Returns [`BoundedRunError::Vm`] with what [`Self::run_scheduled_etf`]
    /// would return, [`BoundedRunError::ReductionLimit`] once cumulative
    /// reductions exceed `budget.max_reductions`, or
    /// [`BoundedRunError::IdleLimit`] once the run has spent `budget.max_idle`
    /// with nothing runnable. A single-scheduler isolate, which advances its own
    /// timers, reports it as soon as the next timer falls outside the budget.
    pub fn run_scheduled_etf_bounded(
        &mut self,
        module: &str,
        function: &str,
        args: &[EtfTerm],
        budget: EntryBudget,
    ) -> Result<ExecOutcome, BoundedRunError> {
        let cs = self.code_server();
        let det_args: Vec<DetachedTerm> = args
            .iter()
            .map(|t| {
                etf_to_detached_with_resources(
                    &self.atoms,
                    &cs.global_literals(),
                    Some(&self.shared_cs.resources),
                    t,
                )
            })
            .collect();
        // A call with no turns to run is refused before it is dispatched.
        if self.config.max_turns == 0 {
            return Err(BoundedRunError::Vm(IsolateBootError::TurnLimitExceeded {
                mfa: format!("{module}:{function}/{}", args.len()),
                max_turns: 0,
            }));
        }
        let start_reds = total_dir_reductions(&self.dir);
        let start_turns = total_dir_turns(&self.dir);
        let mut idle_left = budget.max_idle;
        let mut paid_until_ms: Option<u64> = None;

        match &mut self.cluster {
            CoreClusterBackend::Single(sim) => {
                sim.clear_halt_status();
                let root_pid = sim.spawn_beam_mfa(module, function, &det_args);
                let subs = Arc::clone(&self.subsystems);
                let _vm_context =
                    dreamvm_resources::vm_settings::enter(Arc::clone(&self.subsystems.vm_context));
                let slice_budget = self.slice_budget.load_turn_budget();
                let max_turns = self.config.max_turns;
                let jit_backend = &mut self.jit_backend;

                let run_res: Result<(), BoundedRunError> = if let CoreClusterBackend::Single(sim) =
                    &mut self.cluster
                {
                    sim.set_target_actor(Some(root_pid));
                    let out = subs.enter_turn_scopes(|| {
                        let mut turns = 0usize;
                        loop {
                            if sim.dir.is_real_time_clock() {
                                let now_ms = sim.dir.current_clock_ms();
                                sim.virtual_ms = now_ms;
                                let _ = sim.dir.advance_bif_timers_to(now_ms);
                                for shard in &mut sim.shards {
                                    shard.advance_timers_to(now_ms);
                                }
                            }
                            for _ in 0..64 {
                                for shard in &mut sim.shards {
                                    shard.drain_spawns_and_signals();
                                }
                                let code_progressed = sim.service_code_traps();
                                if sim.halt_status().is_some()
                                    || sim.has_completed_record(root_pid)
                                {
                                    return Ok(());
                                }
                                if !code_progressed
                                    && !sim.shards.iter().any(
                                        dreamvm_core_exec::cluster::SchedulerShard::has_pending_inbox_work,
                                    )
                                {
                                    break;
                                }
                            }
                            if turns >= max_turns {
                                return Err(BoundedRunError::Vm(IsolateBootError::TurnLimitExceeded {
                                    mfa: format!("{module}:{function}/{}", args.len()),
                                    max_turns,
                                }));
                            }
                            let used = total_dir_reductions(&sim.dir).saturating_sub(start_reds);
                            if used > budget.max_reductions {
                                return Err(BoundedRunError::ReductionLimit { used });
                            }
                            let has_ready = sim.shards.iter().any(|s| !s.run_queue.is_empty());
                            if has_ready {
                                if let Some(jit) = jit_backend.as_mut() {
                                    turns += jit
                                        .run_cluster_until_quiescent(sim, slice_budget, 1)
                                        .map_err(|e| BoundedRunError::Vm(IsolateBootError::Jit(e)))?;
                                } else {
                                    turns += sim.run_until_quiescent(slice_budget, 1);
                                }
                                continue;
                            }
                            let shard_min = sim
                                .shards
                                .iter()
                                .filter_map(|s| s.timer_wheel.earliest_active_deadline())
                                .min();
                            let earliest = match (shard_min, sim.dir.earliest_bif_timer_deadline())
                            {
                                (Some(a), Some(b)) => Some(a.min(b)),
                                (Some(a), None) => Some(a),
                                (None, Some(b)) => Some(b),
                                (None, None) => None,
                            };
                            if let Some(deadline) = earliest {
                                let now_ms = if sim.dir.is_real_time_clock() {
                                    sim.dir.current_clock_ms()
                                } else {
                                    sim.virtual_ms
                                };
                                let unpaid_from = now_ms.max(paid_until_ms.unwrap_or(now_ms));
                                let charge = std::time::Duration::from_millis(
                                    deadline.saturating_sub(unpaid_from),
                                );
                                idle_left = idle_left
                                    .checked_sub(charge)
                                    .ok_or(BoundedRunError::IdleLimit)?;
                                paid_until_ms =
                                    Some(paid_until_ms.map_or(deadline, |p| p.max(deadline)));
                                if sim.dir.is_real_time_clock() {
                                    if deadline > now_ms {
                                        let step_ms = deadline.saturating_sub(now_ms).clamp(1, 10);
                                        sim.dir.shards[0].park(
                                            std::time::Duration::from_millis(step_ms),
                                            sim.dir.statistics.msacc_enabled(),
                                        );
                                    }
                                } else {
                                    let target_ms = deadline.max(sim.virtual_ms);
                                    sim.virtual_ms = target_ms;
                                    sim.wake_epochs_ms.push(target_ms);
                                    let _ = sim.dir.advance_bif_timers_to(target_ms);
                                    for shard in &mut sim.shards {
                                        shard.advance_timers_to(target_ms);
                                    }
                                }
                            } else {
                                idle_left = idle_left
                                    .checked_sub(BOUNDED_IDLE_POLL)
                                    .ok_or(BoundedRunError::IdleLimit)?;
                                if sim.dir.is_real_time_clock() {
                                    sim.dir.shards[0]
                                        .park(BOUNDED_IDLE_POLL, sim.dir.statistics.msacc_enabled());
                                }
                            }
                        }
                    });
                    sim.set_target_actor(None);
                    if out.is_err() {
                        let _ = sim.dir.send_signal(
                            root_pid,
                            dreamvm_core_actor::SignalEnvelope::Exit {
                                from: RawWord::nil(),
                                reason: DetachedTerm::immediate(RawWord::atom(
                                    self.atoms.intern("kill"),
                                )),
                                linked: false,
                                direct_kill: true,
                                seq_token: None,
                            },
                        );
                        for shard in &mut sim.shards {
                            shard.drain_spawns_and_signals();
                        }
                        sim.discard_completed_record(root_pid);
                    }
                    out
                } else {
                    Ok(())
                };
                self.drain_resource_finalizers();
                run_res?;
                if let CoreClusterBackend::Single(sim2) = &self.cluster
                    && let Some(status) = sim2.halt_status()
                {
                    return Ok(ExecOutcome::Halted(status));
                }
                Ok(self.project_completed_actor(root_pid))
            }
            CoreClusterBackend::Multi(pool) => {
                pool.clear_halt_status();
                let root_pid = pool.spawn_beam_mfa(module, function, &det_args);
                let spawned_at = std::time::Instant::now();
                let max_turns = self.config.max_turns as u64;
                let res = loop {
                    let (done, halt_opt) = match &self.cluster {
                        CoreClusterBackend::Multi(pool) => {
                            (pool.has_completed_record(root_pid), pool.halt_status())
                        }
                        CoreClusterBackend::Single(sim) => {
                            (sim.has_completed_record(root_pid), sim.halt_status())
                        }
                    };
                    // Every scheduler's turns since dispatch count against the
                    // configured turn limit, as in the single-threaded loop. A
                    // call that finished or halted between polls still had to
                    // fit within `max_turns` (strictly exceeding `max_turns`
                    // fails, while completing on the final permitted turn passes).
                    let used_turns = total_dir_turns(&self.dir).saturating_sub(start_turns);
                    if used_turns > max_turns {
                        self.retire_multi_runner_bounded(root_pid);
                        break Err(BoundedRunError::Vm(IsolateBootError::TurnLimitExceeded {
                            mfa: format!("{module}:{function}/{}", args.len()),
                            max_turns: self.config.max_turns,
                        }));
                    }
                    if let Some(status) = halt_opt {
                        break Ok(Some(status));
                    }
                    if done {
                        break Ok(None);
                    }
                    let used = total_dir_reductions(&self.dir).saturating_sub(start_reds);
                    if used > budget.max_reductions {
                        self.retire_multi_runner_bounded(root_pid);
                        break Err(BoundedRunError::ReductionLimit { used });
                    }
                    let started_running = total_dir_turns(&self.dir) > start_turns
                        || spawned_at.elapsed() >= std::time::Duration::from_millis(5);
                    // Scheduler threads run this pool, so this loop measures idle
                    // time: the counters it reads can show a just-woken process
                    // as idle for a moment, while the earliest timer may belong
                    // to another process.
                    if started_running && !dir_has_active_work(&self.dir) {
                        let step = idle_left.min(BOUNDED_MULTI_IDLE_POLL);
                        if step.is_zero() {
                            self.retire_multi_runner_bounded(root_pid);
                            break Err(BoundedRunError::IdleLimit);
                        }
                        let t0 = std::time::Instant::now();
                        std::thread::sleep(step);
                        idle_left = idle_left.saturating_sub(t0.elapsed());
                        continue;
                    }
                    std::thread::sleep(std::time::Duration::from_micros(250));
                };
                self.drain_resource_finalizers();
                match res? {
                    Some(status) => {
                        if let CoreClusterBackend::Multi(pool) = &self.cluster {
                            pool.discard_completed_record(root_pid);
                        }
                        Ok(ExecOutcome::Halted(status))
                    }
                    None => Ok(self.project_completed_actor(root_pid)),
                }
            }
        }
    }

    /// Asks the bounded runner to exit and best-effort waits for it to die,
    /// discarding its completion record either way. Termination is not
    /// confirmed: the 50 ms grace can elapse first, and the caller still owns
    /// the typed budget error it is about to report.
    fn retire_multi_runner_bounded(&self, root_pid: RawWord) {
        let _ = self.dir.send_signal(
            root_pid,
            dreamvm_core_actor::SignalEnvelope::Exit {
                from: RawWord::nil(),
                reason: DetachedTerm::immediate(RawWord::atom(self.atoms.intern("kill"))),
                linked: false,
                direct_kill: true,
                seq_token: None,
            },
        );
        let retire_deadline = std::time::Instant::now() + std::time::Duration::from_millis(50);
        while self.dir.is_alive(root_pid) && std::time::Instant::now() < retire_deadline {
            std::thread::sleep(std::time::Duration::from_micros(100));
        }
        if let CoreClusterBackend::Multi(pool) = &self.cluster {
            pool.discard_completed_record(root_pid);
        }
    }

    /// Parks a long-lived daemon VM until `erlang:halt` (`Ok(Some(code))`) or `stop_flag` (`Ok(None)`).
    #[doc(hidden)]
    pub fn park_daemon_until_halt_or_stop(
        &mut self,
        stop_flag: &core::sync::atomic::AtomicBool,
    ) -> Result<Option<i32>, IsolateBootError> {
        self.enable_real_time_clock();
        let subs = Arc::clone(&self.subsystems);
        let _vm_context =
            dreamvm_resources::vm_settings::enter(Arc::clone(&self.subsystems.vm_context));
        let budget = self.slice_budget.load_turn_budget();
        let out = match &mut self.cluster {
            CoreClusterBackend::Single(sim) => subs.enter_turn_scopes(|| {
                if let Some(jit) = &mut self.jit_backend {
                    jit.park_cluster_until_halt_or_stop(sim, budget, stop_flag)
                        .map_err(IsolateBootError::Jit)
                } else {
                    Ok(sim.park_until_halt_or_stop(budget, stop_flag, None))
                }
            }),
            CoreClusterBackend::Multi(pool) => Ok(pool.park_until_halt_or_stop(stop_flag)),
        };
        self.drain_resource_finalizers();
        out
    }

    /// Verifies that `module` is loaded (or autoloadable on `CodePath`) and exports `function/arity`.
    #[doc(hidden)]
    pub fn check_module_export(
        &mut self,
        module: &str,
        function: &str,
        arity: u8,
    ) -> Result<(), bool> {
        let m_atom = self.atoms.intern(module);
        if self.code_server().active_id_of(m_atom).is_none() {
            let bytes_opt = {
                let cp = self.code_path.read().unwrap_or_else(|e| e.into_inner());
                Atom::from_utf8(module.as_bytes())
                    .ok()
                    .and_then(|a| cp.resolve_module(&a).ok().flatten())
                    .map(|r| r.bytes)
            };
            if let Some(bytes) = bytes_opt {
                let _ = self.load_bytes(&bytes, module);
            }
        }
        let cs = self.code_server();
        let Some(id) = cs.active_id_of(m_atom) else {
            return Err(false);
        };
        let Some(cm) = cs.get_by_id(id) else {
            return Err(false);
        };
        let f_atom = self.atoms.intern(function);
        if cm.find_export(f_atom, arity).is_some()
            || dreamvm_core_exec::beam_ops::is_native_bif_mfa_with_cs(
                Some(&self.atoms),
                Some(&cs),
                m_atom,
                f_atom,
                arity,
            )
        {
            Ok(())
        } else {
            Err(true)
        }
    }

    /// Formats an [`EtfTerm`] using OTP's `io_lib:format("~p", [Term])` and `iolist_to_binary`
    /// when `io_lib` is available on the code path.
    ///
    /// Returns `Ok(None)` — telling the caller to use its own display fallback —
    /// when `io_lib` (or its `format/2` export) is absent, for the trivial terms
    /// this host prints directly (integers and `nil`), or when either scheduled
    /// call does not produce the expected value shape (a non-`Value` outcome, or
    /// a non-binary result).
    #[doc(hidden)]
    pub fn format_term_pretty(
        &mut self,
        term: &EtfTerm,
    ) -> Result<Option<String>, IsolateBootError> {
        if matches!(
            term,
            EtfTerm::SmallInteger(_) | EtfTerm::Integer(_) | EtfTerm::BigInt(_) | EtfTerm::Nil
        ) {
            return Ok(None);
        }
        if self.check_module_export("io_lib", "format", 2).is_err() {
            return Ok(None);
        }
        let fmt_str = EtfTerm::List {
            elements: vec![EtfTerm::SmallInteger(b'~'), EtfTerm::SmallInteger(b'p')],
            tail: Box::new(EtfTerm::Nil),
        };
        let args_list = EtfTerm::List {
            elements: vec![term.clone()],
            tail: Box::new(EtfTerm::Nil),
        };
        let chars = match self.run_scheduled_etf("io_lib", "format", &[fmt_str, args_list])? {
            ExecOutcome::Value(v) => v,
            _ => return Ok(None),
        };
        match self.run_scheduled_etf("erlang", "iolist_to_binary", &[chars])? {
            ExecOutcome::Value(EtfTerm::Binary(ref bytes)) => {
                Ok(Some(String::from_utf8_lossy(bytes).into_owned()))
            }
            _ => Ok(None),
        }
    }

    fn drive_cluster(&mut self) -> Result<usize, IsolateBootError> {
        let subs = Arc::clone(&self.subsystems);
        let _vm_context =
            dreamvm_resources::vm_settings::enter(Arc::clone(&self.subsystems.vm_context));
        let budget = self.slice_budget.load_turn_budget();
        let max_turns = self.config.max_turns;
        let iso_st = self.isolate_state.clone();
        let res = match &mut self.cluster {
            CoreClusterBackend::Single(sim) => {
                let mut run_drive = || {
                    subs.enter_turn_scopes(|| {
                        if let Some(jit) = &mut self.jit_backend {
                            jit.run_cluster_until_quiescent(sim, budget, max_turns)
                                .map_err(IsolateBootError::Jit)
                        } else {
                            Ok(sim.run_until_quiescent(budget, max_turns))
                        }
                    })
                };
                if let Some(st) = iso_st {
                    st.enter_scope(run_drive)
                } else {
                    run_drive()
                }
            }
            CoreClusterBackend::Multi(_) => Ok(0),
        };
        self.drain_resource_finalizers();
        res
    }

    pub(crate) fn drive_cluster_with_fuel(
        &mut self,
        max_reds: u64,
    ) -> Result<dreamvm_core_exec::cluster::ClusterFuelStep, IsolateBootError> {
        let subs = Arc::clone(&self.subsystems);
        let _vm_context =
            dreamvm_resources::vm_settings::enter(Arc::clone(&self.subsystems.vm_context));
        let handle_budget = u64::from(self.slice_budget.load_turn_budget());
        let remaining_fuel = max_reds.max(1);
        let slice_budget = if let Some(st) = self.isolate_state.as_ref() {
            let cap = u64::from(st.config.fuel.reds_per_slice.clamp(1, 4_000));
            remaining_fuel.min(handle_budget).min(cap) as u32
        } else {
            remaining_fuel.min(handle_budget) as u32
        };
        let iso_st = self.isolate_state.clone();
        let jit_factory = self
            .jit_backend
            .as_ref()
            .and_then(|j| j.multi_pool_beam_factory(slice_budget));
        let res = match &mut self.cluster {
            CoreClusterBackend::Single(sim) => {
                let run_step = || {
                    subs.enter_turn_scopes(|| {
                        if let Some(factory) = jit_factory {
                            let mut runner = factory();
                            Ok(sim.run_with_fuel_and_quota(
                                max_reds,
                                Some(
                                    &mut *runner
                                        as &mut dreamvm_core_exec::cluster::CustomBeamFn<'_>,
                                ),
                            ))
                        } else {
                            Ok(sim.run_with_fuel_and_quota(max_reds, None))
                        }
                    })
                };
                if let Some(st) = iso_st {
                    st.enter_scope(run_step)
                } else {
                    run_step()
                }
            }
            CoreClusterBackend::Multi(_) => {
                Ok(dreamvm_core_exec::cluster::ClusterFuelStep::Quiescent { consumed_reds: 0 })
            }
        };
        self.drain_resource_finalizers();
        res
    }

    /// Sweeps unreferenced `HDR_COLD_HANDLE` slots and runs pending Rustler destructors/`down` callbacks.
    #[doc(hidden)]
    pub fn drain_resource_finalizers(&self) {
        let _ = dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(
            &self.shared_cs.resources,
        );
        if let Some(lease) = &self.rustler_lease {
            lease.drain_finalizers(1_024);
        }
    }

    pub(crate) fn project_completed_actor_pub(&self, pid: RawWord) -> ExecOutcome {
        self.project_completed_actor(pid)
    }

    fn project_completed_actor(&self, pid: RawWord) -> ExecOutcome {
        let rec_opt = match &self.cluster {
            CoreClusterBackend::Single(sim) => sim.take_completed_record(pid),
            CoreClusterBackend::Multi(pool) => pool.take_completed_record(pid),
        };
        let Some(rec) = rec_opt else {
            return ExecOutcome::Exception {
                class: "exit".to_owned(),
                reason: EtfTerm::Atom(Atom::known("noproc")),
            };
        };
        let cs_arc = self.code_server();
        let lits = &cs_arc.global_literals();
        let atoms = &self.atoms;
        let cs = Some(&*cs_arc);
        let outcome = if let Some(ret) = &rec.normal_return {
            ExecOutcome::Value(detached_to_etf_with_code(ret, atoms, lits, cs))
        } else if let Some((cls_atom, rsn_det)) = &rec.uncaught_exception {
            let class = atoms
                .resolve(*cls_atom)
                .unwrap_or_else(|| "error".to_owned());
            let reason = detached_to_etf_with_code(rsn_det, atoms, lits, cs);
            ExecOutcome::Exception { class, reason }
        } else {
            // No raise: an exit signal ended the process.
            let reason = detached_to_etf_with_code(&rec.exit_reason, atoms, lits, cs);
            ExecOutcome::Exception {
                class: "exit".to_owned(),
                reason,
            }
        };
        self.release_in_scope(rec);
        outcome
    }
}

pub(crate) fn install_code_path_hooks(cs: &mut CodeServer, code_path: &Arc<RwLock<CodePath>>) {
    let cp_loader = Arc::clone(code_path);
    cs.set_autoloader(Arc::new(move |mod_name: &str, dyn_paths: &[String]| {
        let cp = cp_loader.read().unwrap_or_else(|e| e.into_inner());
        // 1. Check runtime-added `code:add_path*` / `-pa` / `-pz` directories first, except
        // for a module OTP preloads, which no search path can replace.
        for dir_str in dyn_paths.iter().filter(|_| !cp.is_preloaded(mod_name)) {
            let dir = Path::new(dir_str);
            for archive in cp.embedded_archives() {
                if let Some(bytes) = archive.read_module_bytes(dir, mod_name) {
                    let path = dir.join(format!("{mod_name}.beam"));
                    tracing::trace!(
                        target: "dreamvm_code_server::load",
                        module = %mod_name,
                        "module prepared"
                    );
                    return Some((bytes, path.to_string_lossy().into_owned()));
                }
            }
            if !cp.embedded_owns(dir) {
                let candidate = dir.join(format!("{mod_name}.beam"));
                if let Ok(bytes) = std::fs::read(&candidate) {
                    tracing::trace!(
                        target: "dreamvm_code_server::load",
                        module = %mod_name,
                        "module prepared"
                    );
                    return Some((bytes, candidate.to_string_lossy().into_owned()));
                }
            }
        }
        // 2. Fall back to full `CodePath::resolve_module` (including `.ez` and primary archives).
        let atom = Atom::from_utf8(mod_name.as_bytes()).ok()?;
        cp.resolve_module(&atom).ok().flatten().map(|resolved| {
            tracing::trace!(
                target: "dreamvm_code_server::load",
                module = %mod_name,
                "module prepared"
            );
            (
                resolved.bytes,
                resolved.filename.to_string_lossy().into_owned(),
            )
        })
    }));

    let cp_read = Arc::clone(code_path);
    let cp_stat = Arc::clone(code_path);
    cs.set_virtual_fs(
        Arc::new(move |path_str: &str| {
            let cp = cp_read.read().unwrap_or_else(|e| e.into_inner());
            cp.read_loader_virtual_file(Path::new(path_str))
        }),
        Arc::new(move |path_str: &str| {
            let cp = cp_stat.read().unwrap_or_else(|e| e.into_inner());
            let meta = cp.embedded_metadata(Path::new(path_str))?;
            let is_dir = meta.file_type == EmbeddedFileType::Directory;
            Some((meta.size, is_dir, meta.mode))
        }),
    );
}

// ============================================================================
// `erly_etf::Term` <-> `RawWord` / `DetachedTerm` Conversion
// ============================================================================

fn etf_to_raw_word_in_fresh_owner(
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    cold_table: Option<&SharedColdResourceTable>,
    term: &EtfTerm,
) -> RawWord {
    let (mut root, ov) = owner
        .with_heap_mut(|heap| alloc_etf_in_heap(heap, atoms, cold_table, term))
        .expect("valid RegionOwner");
    if ov.is_some() {
        owner.collect_minor(core::slice::from_mut(&mut root), ov.as_ref());
    }
    root
}

pub(crate) fn etf_to_detached(
    atoms: &AtomTable,
    lit_pool: &dreamvm_core_heap::literal_pool::LiteralSnapshot,
    term: &EtfTerm,
) -> DetachedTerm {
    etf_to_detached_with_resources(atoms, lit_pool, None, term)
}

fn etf_to_detached_with_resources(
    atoms: &AtomTable,
    lit_pool: &dreamvm_core_heap::literal_pool::LiteralSnapshot,
    cold_table: Option<&SharedColdResourceTable>,
    term: &EtfTerm,
) -> DetachedTerm {
    let mut owner = RegionOwner::with_literals(256, 64, lit_pool.clone());
    let w = etf_to_raw_word_in_fresh_owner(&mut owner, atoms, cold_table, term);
    DetachedTerm::from_owner(&mut owner, w)
}

/// A port's byte count, which OTP keeps in 64 bits: an integer, or a bignum
/// past the 32-bit range.
#[cfg(feature = "ports")]
fn port_counter_etf(count: u64) -> EtfTerm {
    match i32::try_from(count) {
        Ok(small) => EtfTerm::Integer(small),
        Err(_) => EtfTerm::BigInt(BigInt {
            sign: Sign::Positive,
            digits: count.to_le_bytes().to_vec(),
        }),
    }
}

/// Materializes `term` onto `owner` without running `collect_minor` on `owner`
/// (preserving all unpassed live roots in `owner` such as `regs`, `saved_words`, and `mailbox`).
fn etf_to_raw_word_on_owner(owner: &mut RegionOwner, atoms: &AtomTable, term: &EtfTerm) -> RawWord {
    let det = etf_to_detached(atoms, &owner.lit, term);
    det.materialize_into(owner)
}

fn detached_to_etf_with_code(
    det: &DetachedTerm,
    atoms: &AtomTable,
    lit_pool: &dreamvm_core_heap::literal_pool::LiteralSnapshot,
    cs: Option<&CodeServer>,
) -> EtfTerm {
    let mut owner = RegionOwner::with_literals(256, 64, lit_pool.clone());
    let w = det.materialize_into(&mut owner);
    owner
        .with_turn_read(w, |read, _| raw_word_to_etf_with_code(read, atoms, cs, w))
        .expect("TurnRead over DetachedTerm copy")
}

fn alloc_etf_in_heap(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    cold_table: Option<&SharedColdResourceTable>,
    term: &EtfTerm,
) -> RawWord {
    match term {
        EtfTerm::SmallInteger(u) => RawWord::small(i64::from(*u)),
        EtfTerm::Integer(i) => RawWord::small(i64::from(*i)),
        EtfTerm::BigInt(b) => alloc_bigint_in_heap(heap, b.sign == Sign::Negative, &b.digits),
        EtfTerm::Float(f) => alloc_float_in_heap(heap, f.value()),
        EtfTerm::Atom(a) => RawWord::atom(atoms.intern(a.as_str())),
        EtfTerm::Nil => RawWord::nil(),
        EtfTerm::Tuple(elems) => {
            if elems.is_empty() {
                return RawWord::EMPTY_TUPLE;
            }
            let words: Vec<RawWord> = elems
                .iter()
                .map(|e| alloc_etf_in_heap(heap, atoms, cold_table, e))
                .collect();
            let need = 1 + words.len();
            let top = heap.young_top;
            if words.iter().all(|w| w.as_overflow_ref().is_none())
                && let Some(end) = top.checked_add(need)
                && let Some(dst) = heap.young.get_mut(top..end)
            {
                dst[0] = RawWord::tuple_header(words.len());
                dst[1..].copy_from_slice(&words);
                heap.young_top = end;
                RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)
            } else {
                heap.overflow_mut().alloc_tuple(&words)
            }
        }
        EtfTerm::List { elements, tail } => {
            let mut cur = alloc_etf_in_heap(heap, atoms, cold_table, tail);
            for elem in elements.iter().rev() {
                let h = alloc_etf_in_heap(heap, atoms, cold_table, elem);
                let top = heap.young_top;
                if h.as_overflow_ref().is_none()
                    && cur.as_overflow_ref().is_none()
                    && let Some(end) = top.checked_add(2)
                    && let Some(dst) = heap.young.get_mut(top..end)
                {
                    dst[0] = h;
                    dst[1] = cur;
                    heap.young_top = end;
                    cur = RawWord::direct(TAG_CONS, SPACE_YOUNG, top);
                } else {
                    cur = heap.overflow_mut().alloc_cons(h, cur);
                }
            }
            cur
        }
        EtfTerm::Binary(bytes) => alloc_binary_raw(heap, bytes),
        EtfTerm::BitBinary(bb) => {
            let bytes = bb.bytes();
            let rem_bits = bb.bits_in_last_byte();
            let orig = alloc_binary_raw(heap, bytes);
            if bytes.is_empty() || rem_bits == 8 {
                orig
            } else {
                let total_bits = (bytes.len() - 1) * 8 + usize::from(rem_bits);
                sub_bitstring_slice_raw(heap, orig, 0, total_bits).unwrap_or(orig)
            }
        }
        EtfTerm::Map(pairs) => {
            let mut acc = alloc_flatmap_pairs_raw(heap, &[]).unwrap_or(RawWord::nil());
            for (k, v) in pairs {
                let kw = alloc_etf_in_heap(heap, atoms, cold_table, k);
                let vw = alloc_etf_in_heap(heap, atoms, cold_table, v);
                if let Ok(next) = map_put_raw(heap, None, acc, kw, vw) {
                    acc = next;
                }
            }
            acc
        }
        // A pid or port naming this VM's node and creation is local; any other
        // stays foreign, so a remote identity never aliases a local one.
        EtfTerm::Pid(p) => match atoms.node_table() {
            Some(nodes) => {
                let (node, creation) = local_node_identity(nodes);
                alloc_identity_in_heap(heap, erly_pid_to_identity(nodes, &node, creation, p))
            }
            None => RawWord::atom(atoms.intern("undefined")),
        },
        EtfTerm::Port(p) => match atoms.node_table() {
            Some(nodes) => {
                let (node, creation) = local_node_identity(nodes);
                alloc_identity_in_heap(heap, erly_port_to_identity(nodes, &node, creation, p))
            }
            None => RawWord::atom(atoms.intern("undefined")),
        },
        EtfTerm::Reference(r) => match atoms.node_table() {
            Some(nodes) => {
                let (node, creation) = local_node_identity(nodes);
                if r.node().as_str() == node
                    && r.creation() == creation
                    && r.ids().iter().skip(3).all(|&number| number == 0)
                {
                    let numbers = [
                        r.ids().first().copied().unwrap_or(0),
                        r.ids().get(1).copied().unwrap_or(0),
                        r.ids().get(2).copied().unwrap_or(0),
                    ];
                    if let Some(word) = dreamvm_core_heap::etf_wire::alloc_local_ref_from_numbers(
                        heap, numbers, cold_table,
                    ) {
                        return word;
                    }
                }
                match dreamvm_core_word::erly_bridge::erly_ref_to_external_identity(nodes, r) {
                    Ok(identity) => alloc_identity_in_heap(heap, identity),
                    Err(_) => RawWord::atom(atoms.intern("undefined")),
                }
            }
            None => RawWord::atom(atoms.intern("undefined")),
        },
        EtfTerm::Export(exp) => {
            let m = atoms.intern(exp.module.as_str());
            let f = atoms.intern(exp.function.as_str());
            let packed = (u64::from(m) << 32) | u64::from(f);
            let top = heap.young_top;
            if let Some(end) = top.checked_add(3)
                && let Some(dst) = heap.young.get_mut(top..end)
            {
                dst[0] = RawWord::closure_header(1, CLOSURE_FLAG_EXT_FUN);
                dst[1] = RawWord(packed);
                dst[2] = RawWord::small(i64::from(exp.arity));
                heap.young_top = end;
                RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
            } else {
                heap.overflow_mut().alloc_closure(
                    CLOSURE_FLAG_EXT_FUN,
                    packed,
                    &[RawWord::small(i64::from(exp.arity))],
                )
            }
        }
        EtfTerm::NewFun(nf) => {
            let m = atoms.intern(nf.module.as_str());
            let uniq_bin = alloc_binary_raw(heap, &nf.uniq);
            // The creator imports as any other pid does, keeping its node.
            let cpid = alloc_etf_in_heap(heap, atoms, cold_table, &EtfTerm::Pid(nf.pid.clone()));
            let packed = (u64::from(nf.index) << 32) | u64::from(m);
            let meta0 =
                RawWord::small((i64::from(nf.arity) << 32) | i64::from(nf.old_index as u32));
            let meta1 = RawWord::small(i64::from(nf.old_uniq));
            let mut payload = Vec::with_capacity(4 + nf.free_vars.len());
            payload.extend([meta0, meta1, uniq_bin, cpid]);
            for fv in &nf.free_vars {
                payload.push(alloc_etf_in_heap(heap, atoms, cold_table, fv));
            }
            heap.alloc_closure(CLOSURE_FLAG_WIRE_FUN, packed, &payload)
        }
        EtfTerm::NativeRecord(rec) => {
            let m = atoms.intern(rec.module.as_str());
            let n = atoms.intern(rec.name.as_str());
            let keys: Vec<RawWord> = rec
                .fields
                .iter()
                .map(|(k, _)| RawWord::atom(atoms.intern(k.as_str())))
                .collect();
            let mut vals = Vec::with_capacity(rec.fields.len());
            for (_, v) in &rec.fields {
                vals.push(alloc_etf_in_heap(heap, atoms, cold_table, v));
            }
            let kt_w = if keys.is_empty() {
                RawWord::EMPTY_TUPLE
            } else {
                heap.overflow_mut().alloc_tuple(&keys)
            };
            let packed = (u64::from(m) << 32) | u64::from(n);
            let ov = heap.overflow_mut();
            let idx = ov.words.len();
            ov.words
                .push(RawWord::native_rec_header(vals.len(), rec.is_exported));
            ov.words.push(RawWord(packed));
            ov.words.push(kt_w);
            ov.words.extend_from_slice(&vals);
            RawWord::overflow_ref(TAG_BOXED, idx)
        }
    }
}

/// This VM's node name and creation as its node table records them, or
/// `nonode@nohost` with creation `0` before the VM is named.
fn local_node_identity(nodes: &dreamvm_core_word::NodeIdentityTable) -> (String, u32) {
    nodes
        .local()
        .unwrap_or_else(|| ("nonode@nohost".to_owned(), 0))
}

/// [`local_node_identity`] as the node atom an exported identity carries,
/// `nonode@nohost` with creation `0` when no node table is attached.
fn local_node_atom(atoms: &AtomTable) -> (Atom, u32) {
    let (node, creation) = atoms
        .node_table()
        .map_or_else(|| ("nonode@nohost".to_owned(), 0), local_node_identity);
    let node = Atom::from_utf8(node.as_bytes()).unwrap_or_else(|_| Atom::known("nonode@nohost"));
    (node, creation)
}

/// The VM term for `identity`: its immediate word, or its boxed words copied
/// onto `heap`.
fn alloc_identity_in_heap(
    heap: &mut HeapMut<'_>,
    identity: dreamvm_core_word::erly_bridge::EncodedIdentity,
) -> RawWord {
    if let Some(word) = identity.as_immediate() {
        return word;
    }
    let words = identity.as_words();
    let top = heap.young_top;
    if let Some(end) = top.checked_add(words.len())
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst.copy_from_slice(words);
        heap.young_top = end;
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
    } else {
        let ov = heap.overflow_mut();
        let idx = ov.words.len();
        ov.words.extend_from_slice(words);
        RawWord::overflow_ref(TAG_BOXED, idx)
    }
}

fn alloc_float_in_heap(heap: &mut HeapMut<'_>, v: f64) -> RawWord {
    let top = heap.young_top;
    if let Some(end) = top.checked_add(2)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst[0] = RawWord::float_header();
        dst[1] = RawWord(v.to_bits());
        heap.young_top = end;
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
    } else {
        heap.overflow_mut().alloc_float(v)
    }
}

fn alloc_bigint_in_heap(heap: &mut HeapMut<'_>, is_neg: bool, digits_le: &[u8]) -> RawWord {
    let mut active = digits_le.len();
    while active > 0 && digits_le[active - 1] == 0 {
        active -= 1;
    }
    if active == 0 {
        return RawWord::small(0);
    }
    let trimmed = &digits_le[..active];
    let (chunks, rem) = trimmed.as_chunks::<8>();
    let mut limbs: Vec<u64> = Vec::with_capacity(chunks.len() + usize::from(!rem.is_empty()));
    for c in chunks {
        limbs.push(u64::from_le_bytes(*c));
    }
    if !rem.is_empty() {
        let mut buf = [0u8; 8];
        buf[..rem.len()].copy_from_slice(rem);
        limbs.push(u64::from_le_bytes(buf));
    }
    while limbs.last() == Some(&0) {
        limbs.pop();
    }
    if limbs.is_empty() {
        return RawWord::small(0);
    }
    if limbs.len() == 1 {
        let mag = limbs[0];
        if !is_neg && mag <= SMALL_MAX as u64 {
            return RawWord::small(mag as i64);
        }
        if is_neg && mag <= dreamvm_core_word::SMALL_MIN.unsigned_abs() {
            return RawWord::small((mag as i64).wrapping_neg());
        }
    }
    let need = 1 + limbs.len();
    let top = heap.young_top;
    if let Some(end) = top.checked_add(need)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst[0] = RawWord::big_int_header(is_neg, limbs.len());
        for (i, &l) in limbs.iter().enumerate() {
            dst[1 + i] = RawWord(l);
        }
        heap.young_top = end;
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
    } else {
        heap.overflow_mut().alloc_big_int(is_neg, &limbs)
    }
}

fn integer_etf(v: i64) -> EtfTerm {
    if let Ok(u) = u8::try_from(v) {
        EtfTerm::SmallInteger(u)
    } else if let Ok(i) = i32::try_from(v) {
        EtfTerm::Integer(i)
    } else {
        let sign = if v < 0 {
            Sign::Negative
        } else {
            Sign::Positive
        };
        let mut digits = v.unsigned_abs().to_le_bytes().to_vec();
        while digits.last() == Some(&0) {
            digits.pop();
        }
        EtfTerm::BigInt(BigInt { sign, digits })
    }
}

fn normalize_bigint_etf(is_neg: bool, digits: Vec<u8>) -> EtfTerm {
    if digits.is_empty() {
        return EtfTerm::SmallInteger(0);
    }
    if digits.len() <= 8 {
        let mut buf = [0u8; 8];
        buf[..digits.len()].copy_from_slice(&digits);
        let mag = u64::from_le_bytes(buf);
        if !is_neg && mag <= i64::MAX as u64 {
            return integer_etf(mag as i64);
        }
        if is_neg && mag <= (i64::MAX as u64) + 1 {
            if mag == (i64::MAX as u64) + 1 {
                return integer_etf(i64::MIN);
            }
            return integer_etf(-(mag as i64));
        }
    }
    let sign = if is_neg {
        Sign::Negative
    } else {
        Sign::Positive
    };
    EtfTerm::BigInt(BigInt { sign, digits })
}

pub(crate) fn raw_word_to_etf_with_code(
    read: &TurnRead<'_, '_>,
    atoms: &AtomTable,
    cs: Option<&CodeServer>,
    w: RawWord,
) -> EtfTerm {
    if w.is_nil() {
        return EtfTerm::Nil;
    }
    if w.0 == EMPTY_TUPLE_RAW {
        return EtfTerm::Tuple(Vec::new());
    }
    if let Some(sm) = w.as_small() {
        return integer_etf(sm);
    }
    if let Some(a_id) = w.as_atom() {
        let s = atoms.resolve(a_id).unwrap_or_default();
        return EtfTerm::Atom(
            Atom::from_utf8(s.as_bytes()).unwrap_or_else(|_| Atom::known("undefined")),
        );
    }
    if w.as_pid().is_some() || w.as_port().is_some() {
        let (node, creation) = local_node_atom(atoms);
        if let Ok(pid) = local_raw_word_to_erly_pid(w, &node, creation) {
            return EtfTerm::Pid(pid);
        }
        if let Ok(port) = local_raw_word_to_erly_port(w, &node, creation) {
            return EtfTerm::Port(port);
        }
    }
    if w.tag() == TAG_CONS {
        let mut elems = Vec::new();
        let mut cur = w;
        while cur.tag() == TAG_CONS {
            let Some((h, t)) = read.as_cons(read.brand(cur)) else {
                break;
            };
            elems.push(raw_word_to_etf_with_code(read, atoms, cs, h.raw()));
            cur = t.raw();
        }
        let tail = raw_word_to_etf_with_code(read, atoms, cs, cur);
        if elems.is_empty() && tail == EtfTerm::Nil {
            return EtfTerm::Nil;
        }
        return EtfTerm::List {
            elements: elems,
            tail: Box::new(tail),
        };
    }
    if w.tag() == TAG_TUPLE {
        let s = read.space_slice(w.0);
        let idx = w.ptr_index();
        let arity = RawWord::header_payload(s[idx].0);
        let elems = (0..arity)
            .map(|i| raw_word_to_etf_with_code(read, atoms, cs, s[idx + 1 + i]))
            .collect();
        return EtfTerm::Tuple(elems);
    }
    if w.tag() == TAG_BOXED {
        let s = read.space_slice(w.0);
        let idx = w.ptr_index();
        let hdr = HeaderWord(s[idx].0);
        match hdr.subtag_raw() {
            HDR_BIG_INT => {
                let is_neg = (hdr.flags() & BIG_INT_FLAG_NEGATIVE) != 0;
                let n_limbs = hdr.payload();
                let mut digits = Vec::with_capacity(n_limbs * 8);
                for l in 0..n_limbs {
                    digits.extend_from_slice(&s[idx + 1 + l].0.to_le_bytes());
                }
                while digits.last() == Some(&0) {
                    digits.pop();
                }
                return normalize_bigint_etf(is_neg, digits);
            }
            HDR_FLOAT => {
                let f = f64::from_bits(s[idx + 1].0);
                if let Ok(ef) = EtfFloat::try_from(f) {
                    return EtfTerm::Float(ef);
                }
                return EtfTerm::SmallInteger(0);
            }
            HDR_HEAP_BIN | HDR_REFC_BIN => {
                if let Some(bv) = read_binary(read, read.brand(w)) {
                    return EtfTerm::Binary(bv.as_slice().to_vec());
                }
            }
            HDR_SUB_BIN => {
                // Whole bytes at any bit offset are a binary.
                if let Some(bytes) = read_binary_bytes_any_offset(read, read.brand(w)) {
                    return EtfTerm::Binary(bytes);
                }
                let (bit_len_rem, _) = RawWord::sub_bin_rem_bits(hdr.0);
                let byte_len = s[idx + 3].0 as usize;
                let total_bits = byte_len * 8 + usize::from(bit_len_rem);
                let mut bytes = Vec::with_capacity(byte_len + 1);
                let mut pos = 0usize;
                while pos + 8 <= total_bits {
                    let b = read_bits_be_u64(read, read.brand(w), pos, 8).unwrap_or(0) as u8;
                    bytes.push(b);
                    pos += 8;
                }
                let rem = (total_bits - pos) as u8;
                if rem > 0 {
                    let last = read_bits_be_u64(read, read.brand(w), pos, usize::from(rem))
                        .unwrap_or(0) as u8;
                    bytes.push(last << (8 - rem));
                    if let Ok(bb) = BitBinary::new(bytes, rem) {
                        return EtfTerm::BitBinary(bb);
                    }
                }
            }
            HDR_FLATMAP | HDR_HAMT_NODE => {
                let raw_pairs = collect_map_pairs(read, w);
                let mut pairs: Vec<(EtfTerm, EtfTerm)> = raw_pairs
                    .into_iter()
                    .map(|(k, v)| {
                        (
                            raw_word_to_etf_with_code(read, atoms, cs, k),
                            raw_word_to_etf_with_code(read, atoms, cs, v),
                        )
                    })
                    .collect();
                pairs.sort_by(|(ka, _), (kb, _)| erly_etf::compare_terms_exact(ka, kb));
                return EtfTerm::Map(pairs);
            }
            HDR_LOCAL_REF | HDR_EXTERNAL_ID => {
                if let Some(nodes) = atoms.node_table()
                    && let Some(words) = s.get(idx..)
                {
                    let (node, creation) = local_node_atom(atoms);
                    let term = match (hdr.subtag_raw(), hdr.flags()) {
                        (HDR_EXTERNAL_ID, EXT_ID_KIND_PID) => {
                            identity_to_erly_pid(nodes, &node, creation, words).map(EtfTerm::Pid)
                        }
                        (HDR_EXTERNAL_ID, EXT_ID_KIND_PORT) => {
                            identity_to_erly_port(nodes, &node, creation, words).map(EtfTerm::Port)
                        }
                        _ => identity_to_erly_ref(nodes, &node, creation, words)
                            .map(EtfTerm::Reference),
                    };
                    if let Ok(term) = term {
                        return term;
                    }
                }
            }
            // A magic reference (atomics, counters, a compiled match spec, a
            // NIF resource) is a local reference with the numbers its external
            // form carries.
            HDR_COLD_HANDLE => {
                let (node, creation) = local_node_atom(atoms);
                let numbers =
                    dreamvm_core_heap::etf_wire::local_ref_wire_numbers(hdr.0, s[idx + 1].0);
                if let Ok(r) = erly_symbols::Ref::new(node, creation, &numbers) {
                    return EtfTerm::Reference(r);
                }
            }
            HDR_CLOSURE => {
                let flags = hdr.flags();
                if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
                    let packed = s[idx + 1].0;
                    let m = atoms.resolve((packed >> 32) as u32).unwrap_or_default();
                    let f = atoms.resolve(packed as u32).unwrap_or_default();
                    let ar = s[idx + 2].as_small().unwrap_or(0) as u8;
                    return EtfTerm::Export(Export {
                        module: Atom::from_utf8(m.as_bytes())
                            .unwrap_or_else(|_| Atom::known("erlang")),
                        function: Atom::from_utf8(f.as_bytes())
                            .unwrap_or_else(|_| Atom::known("undef")),
                        arity: ar,
                    });
                }
                if (flags & CLOSURE_FLAG_WIRE_FUN) != 0 {
                    let payload = hdr.payload();
                    let packed = s[idx + 1].0;
                    let new_idx = (packed >> 32) as u32;
                    let m_str = atoms.resolve(packed as u32).unwrap_or_default();
                    let meta0 = s[idx + 2].as_small().unwrap_or(0);
                    let arity = ((meta0 >> 32) & 0xFF) as u8;
                    let old_index = (meta0 as u32) as i32;
                    let old_uniq = s[idx + 3].as_small().unwrap_or(0) as i32;
                    let mut uniq = [0u8; 16];
                    if let Some(bv) = read_binary(read, read.brand(s[idx + 4]))
                        && bv.as_slice().len() == 16
                    {
                        uniq.copy_from_slice(bv.as_slice());
                    }
                    let cpid = match &raw_word_to_etf_with_code(read, atoms, cs, s[idx + 5]) {
                        EtfTerm::Pid(p) => p.clone(),
                        _ => EtfPid::new(Atom::known("nonode@nohost"), 0, 0, 0),
                    };
                    let env_len = payload.saturating_sub(4);
                    let free_vars = (0..env_len)
                        .map(|i| raw_word_to_etf_with_code(read, atoms, cs, s[idx + 6 + i]))
                        .collect();
                    return EtfTerm::new_fun(NewFun {
                        size: 0,
                        arity,
                        uniq,
                        index: new_idx,
                        module: Atom::from_utf8(m_str.as_bytes())
                            .unwrap_or_else(|_| Atom::known("erlang")),
                        old_index,
                        old_uniq,
                        pid: cpid,
                        free_vars,
                    });
                }
                let payload = hdr.payload();
                let packed = s[idx + 1].0;
                let lam_idx = (packed >> 32) as usize;
                let has_mod_id = (flags & dreamvm_core_code::CLOSURE_FLAG_HAS_MOD_ID) != 0;
                let tmod = if has_mod_id {
                    cs.and_then(|c| c.fun_code(packed as u32))
                } else {
                    cs.and_then(|c| c.active_id_of(packed as u32))
                        .and_then(|id| cs?.get_by_id(id))
                        .map(dreamvm_core_code::FunCode::Loaded)
                };
                if let Some(tm) = tmod
                    && let Some(lam) = tm.lambdas().get(lam_idx).copied()
                {
                    let m_str = atoms.resolve(tm.module()).unwrap_or_default();
                    let (node, creation) = local_node_atom(atoms);
                    let free_vars = (0..payload)
                        .map(|i| raw_word_to_etf_with_code(read, atoms, cs, s[idx + 2 + i]))
                        .collect();
                    return EtfTerm::new_fun(NewFun {
                        size: 0,
                        arity: lam.arity,
                        uniq: tm.md5(),
                        index: lam.index,
                        module: Atom::from_utf8(m_str.as_bytes())
                            .unwrap_or_else(|_| Atom::known("erlang")),
                        old_index: lam.old_index as i32,
                        old_uniq: lam.old_uniq as i32,
                        pid: EtfPid::new(node, 1, 0, creation),
                        free_vars,
                    });
                }
            }
            HDR_NATIVE_REC => {
                let arity = hdr.payload();
                let is_exported = (hdr.flags() & 1) != 0;
                let packed = s[idx + 1].0;
                let m_str = atoms.resolve((packed >> 32) as u32).unwrap_or_default();
                let n_str = atoms.resolve(packed as u32).unwrap_or_default();
                // The field names are a tuple of atoms, one per value.
                let keys = read.brand(s[idx + 2]);
                let fields: Option<Vec<_>> = (0..arity)
                    .map(|i| {
                        let key = read.tuple_element_1based(keys, i + 1)?.raw().as_atom()?;
                        let key = Atom::from_utf8(atoms.resolve(key)?.as_bytes()).ok()?;
                        let value = raw_word_to_etf_with_code(read, atoms, cs, s[idx + 3 + i]);
                        Some((key, value))
                    })
                    .collect();
                if let (Some(fields), Ok(module), Ok(name)) = (
                    fields,
                    Atom::from_utf8(m_str.as_bytes()),
                    Atom::from_utf8(n_str.as_bytes()),
                ) {
                    return EtfTerm::native_record(NativeRecord {
                        module,
                        name,
                        is_exported,
                        fields,
                    });
                }
            }
            _ => {}
        }
    }
    EtfTerm::Atom(Atom::known("undefined"))
}

// ============================================================================
// Merged Wave 4.2 Subsystem Wiring (`ETS`, `File`, `Socket`, `Port`, `Rustler`, `Dist`)
// ============================================================================

fn seed_core_boot_persistent_terms(cs: &CodeServer, atoms: &AtomTable) {
    let mut owner = RegionOwner::with_literals(128, 32, cs.global_literals());
    let pairs = [(
        EtfTerm::Atom(
            Atom::from_utf8(b"erl_prim_loader").unwrap_or_else(|_| Atom::known("undefined")),
        ),
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::from_utf8(b"efile").unwrap_or_else(|_| Atom::known("undefined"))),
            EtfTerm::Atom(Atom::known("undefined")),
        ]),
    )];
    for (k_etf, v_etf) in pairs {
        let kw = etf_to_raw_word_on_owner(&mut owner, atoms, &k_etf);
        let vw = etf_to_raw_word_on_owner(&mut owner, atoms, &v_etf);
        let _ = owner.with_heap_mut(|h| cs.persistent_terms.put(h, atoms, kw, vw));
    }
}

#[cfg(feature = "ets")]
fn install_ets_host_hooks(
    ets_registry: &Arc<dreamvm_ets::registry::CoreEtsRegistry>,
    dir: &Arc<dreamvm_core_actor::PidSlotDirectory>,
    atoms: &Arc<AtomTable>,
    shared_lits: &dreamvm_core_heap::literal_pool::LiteralSnapshot,
    scheduler_count: usize,
) {
    let dir_alive = Arc::clone(dir);
    let dir_transfer = Arc::clone(dir);
    let atoms_transfer = Arc::clone(atoms);
    let lits_transfer = shared_lits.clone();
    let dir_self = Arc::clone(dir);
    let lits_self = shared_lits.clone();

    ets_registry.set_host_hooks(dreamvm_ets::registry::CoreEtsHostHooks {
        is_alive: Some(Arc::new(move |pid| dir_alive.is_alive(pid))),
        on_transfer: Some(Arc::new(move |transfer| {
            let mut owner = RegionOwner::with_literals(256, 64, lits_transfer.clone());
            let Some((mut msg_w, ov)) = owner.with_heap_mut(|heap| {
                transfer.build_transfer_message_in_heap(heap, &atoms_transfer)
            }) else {
                return;
            };
            if ov.is_some() {
                owner.collect_minor(core::slice::from_mut(&mut msg_w), ov.as_ref());
            }
            let payload = DetachedTerm::from_owner(&mut owner, msg_w);
            let _ = dir_transfer.send_signal(
                transfer.recipient,
                dreamvm_core_actor::SignalEnvelope::Message {
                    from: transfer.previous_owner,
                    payload,
                },
            );
        })),
        on_self_message: Some(Arc::new(move |target_pid, row| {
            let mut owner = RegionOwner::with_literals(256, 64, lits_self.clone());
            let Some((mut msg_w, ov)) =
                owner.with_heap_mut(|heap| row.copy_to_heap(heap, row.root))
            else {
                return;
            };
            if ov.is_some() {
                owner.collect_minor(core::slice::from_mut(&mut msg_w), ov.as_ref());
            }
            let payload = DetachedTerm::from_owner(&mut owner, msg_w);
            let _ = dir_self.send_signal(
                target_pid,
                dreamvm_core_actor::SignalEnvelope::Message {
                    from: target_pid,
                    payload,
                },
            );
        })),
        scheduler_count,
    });
}

/// The live per-VM registries both fresh and restored assembly install over
/// their own code path and process directory. Fields follow the `fs` / `net`
/// features; the tty select target is installed unconditionally.
fn wire_live_io_registries(
    code_path: &Arc<RwLock<CodePath>>,
    dir: &Arc<dreamvm_core_actor::PidSlotDirectory>,
    atoms: &Arc<AtomTable>,
    shared_lits: &dreamvm_core_heap::literal_pool::LiteralSnapshot,
    res_key: usize,
) -> LiveIoRegistries {
    // Each registry consumes only its own feature's parameter.
    #[cfg(not(feature = "fs"))]
    let _ = code_path;
    #[cfg(not(feature = "net"))]
    let _ = shared_lits;
    #[cfg(feature = "fs")]
    let file_registry = {
        let reg = Arc::new(dreamvm_bif_io::core_file::CoreFileRegistry::new());
        install_file_virtual_fs_hooks(&reg, code_path);
        reg
    };
    #[cfg(feature = "net")]
    let fd_custody = Arc::<dreamvm_bif_io::net::FdCustodyTable>::default();
    #[cfg(feature = "net")]
    let socket_registry = {
        let reg = Arc::new(
            dreamvm_bif_io::core_inet::CoreSocketRegistry::with_fd_custody(Arc::clone(&fd_custody)),
        );
        install_socket_notification_sink(&reg, dir, atoms, shared_lits);
        #[cfg(feature = "fs")]
        {
            let files = Arc::clone(&file_registry);
            reg.set_sendfile_source_lookup(Some(Arc::new(move |file| {
                files.duplicate_sendfile_source(file)
            })));
        }
        reg
    };
    LiveIoRegistries {
        tty_select: crate::core_host::homes::install_tty_select_target(dir, atoms, res_key),
        #[cfg(feature = "fs")]
        file_registry,
        #[cfg(feature = "net")]
        socket_registry,
        #[cfg(feature = "ports")]
        fd_custody,
    }
}

struct LiveIoRegistries {
    tty_select: crate::core_host::homes::TtySelectTargetGuard,
    #[cfg(feature = "fs")]
    file_registry: Arc<dreamvm_bif_io::core_file::CoreFileRegistry>,
    #[cfg(feature = "net")]
    socket_registry: Arc<dreamvm_bif_io::core_inet::CoreSocketRegistry>,
    /// The VM's descriptor table, for its port host to share.
    #[cfg(feature = "ports")]
    fd_custody: Arc<dreamvm_bif_io::net::FdCustodyTable>,
}

#[cfg(feature = "fs")]
pub(crate) fn install_file_virtual_fs_hooks(
    file_registry: &Arc<dreamvm_bif_io::core_file::CoreFileRegistry>,
    code_path: &Arc<RwLock<CodePath>>,
) {
    let cp1 = Arc::clone(code_path);
    let cp2 = Arc::clone(code_path);
    let cp3 = Arc::clone(code_path);
    let cp4 = Arc::clone(code_path);
    let cp5 = Arc::clone(code_path);
    let cp6 = Arc::clone(code_path);
    file_registry.set_virtual_fs(dreamvm_bif_io::core_file::CoreVirtualFsHooks {
        owns: Some(Arc::new(move |path| {
            cp1.read()
                .unwrap_or_else(|e| e.into_inner())
                .embedded_owns(path)
        })),
        read_file: Some(Arc::new(move |path| {
            cp2.read()
                .unwrap_or_else(|e| e.into_inner())
                .read_loader_virtual_file(path)
        })),
        stat_file: Some(Arc::new(move |path| {
            let meta = cp3
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .embedded_metadata(path)?;
            Some((
                meta.size,
                meta.file_type == EmbeddedFileType::Directory,
                meta.mode,
            ))
        })),
        list_dir: Some(Arc::new(move |path| {
            cp4.read()
                .unwrap_or_else(|e| e.into_inner())
                .loader_virtual_list_dir(path)
        })),
        supplemental_dir_entries: Some(Arc::new(move |path| {
            cp6.read()
                .unwrap_or_else(|e| e.into_inner())
                .supplemental_dir_entries(path)
        })),
        materialize_file: Some(Arc::new(move |path| {
            cp5.read()
                .unwrap_or_else(|e| e.into_inner())
                .materialize_embedded_file(path)
        })),
    });
}

#[cfg(feature = "net")]
pub(crate) fn install_socket_notification_sink(
    socket_registry: &Arc<dreamvm_bif_io::core_inet::CoreSocketRegistry>,
    dir: &Arc<dreamvm_core_actor::PidSlotDirectory>,
    atoms: &Arc<AtomTable>,
    shared_lits: &dreamvm_core_heap::literal_pool::LiteralSnapshot,
) {
    let dir_live = Arc::clone(dir);
    socket_registry.set_process_liveness(Some(Arc::new(move |pid| dir_live.is_alive(pid))));
    let dir_sink = Arc::clone(dir);
    let atoms_sink = Arc::clone(atoms);
    let lits_sink = shared_lits.clone();
    let socket_table = socket_registry.cold_table().clone();
    dir.set_atom_socket(atoms.intern("socket"));
    socket_registry.set_notification_sink(Some(Arc::new(move |note| {
        let (target_pid, from_pid) = match note {
            dreamvm_bif_io::core_inet::CoreSocketNotification::Select { target_pid, .. }
            | dreamvm_bif_io::core_inet::CoreSocketNotification::Abort { target_pid, .. } => {
                (target_pid, RawWord::nil())
            }
            dreamvm_bif_io::core_inet::CoreSocketNotification::Down {
                target_pid,
                mon_ref,
                sock,
                reason,
            } => {
                let mut owner = RegionOwner::with_literals(128, 32, lits_sink.clone());
                let socket = dreamvm_bif_io::core_inet::build_socket_term_on_owner(
                    &mut owner,
                    &atoms_sink,
                    &socket_table,
                    sock,
                );
                let down = dreamvm_core_actor::SignalEnvelope::SocketDown {
                    monitor_ref: mon_ref,
                    socket: DetachedTerm::from_owner(&mut owner, socket),
                    reason: DetachedTerm::immediate(RawWord::atom(atoms_sink.intern(reason))),
                };
                let _ = dir_sink.send_signal(target_pid, down);
                return;
            }
            dreamvm_bif_io::core_inet::CoreSocketNotification::Registry { from_pid, .. } => {
                let reg_atom = atoms_sink.intern("socket_registry");
                let Some(reg_pid) = dir_sink.whereis_name(reg_atom) else {
                    return;
                };
                (reg_pid, from_pid)
            }
        };
        let mut owner = RegionOwner::with_literals(128, 32, lits_sink.clone());
        let msg_w = dreamvm_bif_io::core_inet::build_socket_notification_on_owner(
            &mut owner,
            &atoms_sink,
            &socket_table,
            note,
        );
        if msg_w != RawWord::NIL {
            let payload = DetachedTerm::from_owner(&mut owner, msg_w);
            let _ = dir_sink.send_signal(
                target_pid,
                dreamvm_core_actor::SignalEnvelope::Message {
                    from: from_pid,
                    payload,
                },
            );
        }
    })));
}

/// Lets a process parked on an off-scheduler native job (a dirty
/// `#[bif]` function, or a file or socket call that can wait on the
/// host) resume when the job finishes.
fn register_core_vm_dirty_waker(
    res_key: usize,
    dir: &Arc<dreamvm_core_actor::PidSlotDirectory>,
    atoms: &Arc<AtomTable>,
    shared_resources: &dreamvm_core_heap::cold_resources::SharedColdResourceTable,
) -> dreamvm_nif::typed_bif::DirtyBifWakerGuard {
    let running = Arc::clone(&dir.native_jobs_running);
    // The directory owns these subsystems, so the waker holds it weakly.
    let dir = Arc::downgrade(dir);
    dreamvm_nif::typed_bif::register_dirty_bif_waker(
        res_key,
        Arc::clone(atoms),
        Arc::new(shared_resources.clone()),
        Arc::new(move |pid| {
            dir.upgrade().is_some_and(|dir| {
                dir.send_signal(pid, dreamvm_core_actor::SignalEnvelope::DirtyNifDone)
            })
        }),
        running,
    )
}

/// Local funs travel as `NEW_FUN_EXT` with their defining module's lambda
/// metadata and, since OTP 27, the sending node's `init` process as creator.
#[must_use]
pub fn local_fun_resolver(
    code: dreamvm_core_exec::CodeServerView,
) -> dreamvm_core_heap::etf_wire::SharedLocalFunResolver {
    Arc::new(VmLocalFuns {
        code,
        creator_without_init: Some(RawWord::pid(0, 0)),
    })
}

/// [`local_fun_resolver`] for NIFs, which names no creator in a VM without an
/// `init` process: there the fun's creator is the process calling the NIF.
pub(crate) fn rustler_local_fun_resolver(
    code: dreamvm_core_exec::CodeServerView,
) -> dreamvm_core_heap::etf_wire::SharedLocalFunResolver {
    Arc::new(VmLocalFuns {
        code,
        creator_without_init: None,
    })
}

struct VmLocalFuns {
    code: dreamvm_core_exec::CodeServerView,
    creator_without_init: Option<RawWord>,
}

impl dreamvm_core_heap::etf_wire::LocalFunEncoder for VmLocalFuns {
    fn lambda(
        &self,
        flags: u8,
        packed: u64,
    ) -> Option<dreamvm_core_heap::etf_wire::LocalFunWireMeta> {
        use dreamvm_core_code::{CLOSURE_FLAG_HAS_MOD_ID, FunCode};

        let code_server = self.code.current();
        let lam_idx = (packed >> 32) as usize;
        let code = if (flags & CLOSURE_FLAG_HAS_MOD_ID) != 0 {
            code_server.fun_code(packed as u32)?
        } else {
            FunCode::Loaded(code_server.get_by_id(code_server.active_id_of(packed as u32)?)?)
        };
        let lam = code.lambdas().get(lam_idx).copied()?;
        Some(dreamvm_core_heap::etf_wire::LocalFunWireMeta {
            mod_atom: code.module(),
            arity: lam.arity,
            uniq: code.md5(),
            index: lam.index,
            old_index: lam.old_index as i32,
            old_uniq: lam.old_uniq as i32,
        })
    }

    fn creator(&self) -> Option<RawWord> {
        self.code
            .current()
            .boot_init
            .get()
            .copied()
            .or(self.creator_without_init)
    }
}

/// The Rustler export policy shared by the embedded and in-process VM
/// attachments: whether `m:f/arity` resolves in the current code view or the
/// linked BIF registry, and staging an export stub when the registry does not
/// already own it.
pub(crate) fn rustler_export_policy(
    view: dreamvm_core_exec::CodeServerView,
    atoms: &Arc<AtomTable>,
) -> (
    dreamvm_core_bif::nif_rustler_bridge::ActiveExportFn,
    dreamvm_core_bif::nif_rustler_bridge::MakeExportStubFn,
) {
    let export_view = view.clone();
    let stub_view = view;
    let atoms_export = Arc::clone(atoms);
    let atoms_stub = Arc::clone(atoms);
    let active_export = Arc::new(move |m, f, arity| {
        u8::try_from(arity).is_ok_and(|arity| {
            let cs_curr = export_view.current();
            cs_curr.export_entry_active(m, f, arity)
                || dreamvm_core_bif::registry::CoreBifRegistry::resolve_atoms_checked(
                    &atoms_export,
                    m,
                    f,
                    arity,
                    cs_curr.is_dev_reload_enabled(),
                )
                .is_some()
        })
    });
    let make_export_stub = Arc::new(move |m, f, arity| {
        let cs_curr = stub_view.current();
        if let Ok(arity) = u8::try_from(arity)
            && dreamvm_core_bif::registry::CoreBifRegistry::resolve_atoms_checked(
                &atoms_stub,
                m,
                f,
                arity,
                cs_curr.is_dev_reload_enabled(),
            )
            .is_none()
        {
            cs_curr.make_export_stub(m, f, arity);
        }
    });
    (active_export, make_export_stub)
}

#[allow(clippy::too_many_arguments)]
fn attach_rustler_lease_to_core_vm(
    res_key: usize,
    nif_upgrade_bypass: &Arc<AtomicBool>,
    cs: &Arc<CodeServer>,
    code_view: dreamvm_core_exec::CodeServerView,
    dir: &Arc<dreamvm_core_actor::PidSlotDirectory>,
    atoms: &Arc<AtomTable>,
    shared_resources: &dreamvm_core_heap::cold_resources::SharedColdResourceTable,
    shared_lits: &dreamvm_core_heap::literal_pool::LiteralSnapshot,
) -> Option<Arc<dyn dreamvm_core_bif::nif_rustler_bridge::CoreVmRustlerLease>> {
    use dreamvm_core_bif::nif_rustler_bridge::{
        CoreVmRustlerCallbacks, CoreVmRustlerLease, DetachedTermSlab, ResourceTableRef,
        attach_core_rustler_vm, with_nif_env,
    };

    let dir_alive = Arc::clone(dir);
    let dir_whereis = Arc::clone(dir);
    let atoms_whereis = Arc::clone(atoms);
    let dir_send = Arc::clone(dir);
    let atoms_send = Arc::clone(atoms);
    let res_send = shared_resources.clone();
    let lits_send = shared_lits.clone();
    let dir_node = Arc::clone(dir);
    let atoms_node = Arc::clone(atoms);
    let dir_dirty = Arc::clone(dir);
    let nodes = Arc::clone(&code_view.current().nodes);
    let local_funs = Some(rustler_local_fun_resolver(code_view.clone()));
    let (active_export, make_export_stub) = rustler_export_policy(code_view, atoms);

    let callbacks = CoreVmRustlerCallbacks {
        nodes,
        atoms: Arc::clone(atoms),
        resources: shared_resources.clone(),
        // A local pid word names its exact scheduler, slot, and generation.
        is_alive: Arc::new(move |pid| dir_alive.is_alive(pid)),
        whereis: Arc::new(move |name| dir_whereis.whereis_name(atoms_whereis.lookup(name)?)),
        send_slab: Arc::new(move |target_pid, slab: DetachedTermSlab| {
            if !dir_send.is_alive(target_pid) {
                return false;
            }
            use dreamvm_core_bif::RegionOwnerBifExt as _;
            let mut owner = RegionOwner::with_literals(256, 64, lits_send.clone());
            let Some((copied_opt, overflow_opt)) = owner.with_bif_ctx(|cctx| {
                with_nif_env(
                    cctx,
                    &atoms_send,
                    ResourceTableRef::Shared(&res_send),
                    None,
                    |bridge_env| slab.copy_into_env(bridge_env).ok().map(|t| t.raw()),
                )
            }) else {
                return false;
            };
            let Some(mut msg_w) = copied_opt else {
                return false;
            };
            if let Some(scratch) = overflow_opt {
                let _ = owner.collect_minor(core::slice::from_mut(&mut msg_w), Some(&scratch));
            }
            let payload = DetachedTerm::from_owner(&mut owner, msg_w);
            dir_send.send_signal(
                target_pid,
                dreamvm_core_actor::SignalEnvelope::Message {
                    from: RawWord::nil(),
                    payload,
                },
            )
        }),
        active_export,
        make_export_stub,
        local_funs,
        dirty_done: Arc::new(move |pid| {
            dir_dirty.send_signal(pid, dreamvm_core_actor::SignalEnvelope::DirtyNifDone)
        }),
        local_node: Arc::new(move || {
            atoms_node
                .resolve(dir_node.local_node_atom())
                .unwrap_or_else(|| "nonode@nohost".to_owned())
        }),
        dev_reload_enabled: {
            let cs_dev = Arc::clone(cs);
            Arc::new(move || cs_dev.is_dev_reload_enabled())
        },
        allow_nif_upgrade_bypass: {
            let bypass = Arc::clone(nif_upgrade_bypass);
            Arc::new(move || bypass.load(Ordering::Acquire))
        },
    };

    let lease_box = attach_core_rustler_vm(res_key, callbacks)?;
    let lease: Arc<dyn CoreVmRustlerLease> = Arc::from(lease_box);
    // The lease's callbacks own the code server, so the hook the code server
    // keeps holds the lease weakly; the VM owns it and drops it at stop.
    let lease_on_load = Arc::downgrade(&lease);
    cs.set_nif_on_load(Arc::new(
        move |module_name, caller_pid, owner, load_info_raw, predecessor_has_nif| {
            lease_on_load.upgrade()?.on_module_load(
                module_name,
                caller_pid,
                owner,
                load_info_raw,
                predecessor_has_nif,
            )
        },
    ));
    Some(lease)
}

/// Sends `{notify, Signal}` to `erl_signal_server`, as
/// `signal_notify_requested` does in OTP. Returns `false` when no process has
/// that name.
///
/// Runs on the signal dispatcher thread; queueing a message never waits for
/// a scheduler.
fn notify_erl_signal_server(
    dir: &dreamvm_core_actor::PidSlotDirectory,
    atoms: &AtomTable,
    signal: dreamvm_resources::os_signal::OsSignal,
) -> bool {
    let Some(server) = dir.whereis_name(atoms.intern("erl_signal_server")) else {
        return false;
    };
    let mut owner = RegionOwner::with_capacity(4, 0);
    let Some(message) = owner.try_alloc_tuple2(
        RawWord::atom(atoms.intern("notify")),
        RawWord::atom(atoms.intern(signal.name())),
    ) else {
        return false;
    };
    let payload = DetachedTerm::from_owner(&mut owner, message);
    dir.send_signal(
        server,
        dreamvm_core_actor::SignalEnvelope::Message {
            from: RawWord::nil(),
            payload,
        },
    )
}

struct CoreVmSubsystems {
    /// Routes terminal readiness here. First, so it drops before `resources`.
    tty_select: crate::core_host::homes::TtySelectTargetGuard,
    #[cfg(feature = "ports")]
    dir: std::sync::Weak<dreamvm_core_actor::PidSlotDirectory>,
    #[cfg(feature = "ets")]
    ets_registry: Arc<dreamvm_ets::registry::CoreEtsRegistry>,
    #[cfg(feature = "fs")]
    file_registry: Arc<dreamvm_bif_io::core_file::CoreFileRegistry>,
    #[cfg(feature = "net")]
    socket_registry: Arc<dreamvm_bif_io::core_inet::CoreSocketRegistry>,
    #[cfg(feature = "ports")]
    port_host: Arc<dreamvm_bif_io::core_port_host::CorePortHost>,
    rustler_lease: Option<Arc<dyn dreamvm_core_bif::nif_rustler_bridge::CoreVmRustlerLease>>,
    /// Keeps processes that wait on an off-scheduler native job parked until
    /// it finishes. Set once the VM runs in real time; until then (a stepped,
    /// deterministic run) such jobs run inline, since a job finishing on
    /// wall-clock time would make the schedule nondeterministic.
    dirty_bif_waker: std::sync::OnceLock<dreamvm_nif::typed_bif::DirtyBifWakerGuard>,
    atoms: Arc<AtomTable>,
    resources: dreamvm_core_heap::cold_resources::SharedColdResourceTable,
    owners: Arc<dreamvm_resources::core_resource::CoreResourceOwnerRegistry>,
    /// Upper-layer hooks, such as distribution, installed at most once
    /// so every process exit reads them without a lock.
    ext_hooks: std::sync::OnceLock<Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>>,
    /// Retires the grain activation of a BEAM process that exits.
    #[cfg(feature = "grains")]
    grain_exits: Arc<crate::grain_beam::GrainExitWatch>,
    /// Set once this VM claims the process's OS signals.
    os_signal_scope: RwLock<Option<dreamvm_resources::os_signal::OsSignalScope>>,
    /// Settings, services, accounting, and environment this VM's code reads.
    vm_context: Arc<dreamvm_resources::vm_settings::VmContext>,
    /// Optional VM-wide byte ceiling (`[limits] max_memory` / `DREAMVM_MAX_MEMORY`).
    memory_quota: Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
    /// Atom-table bytes already charged into `memory_quota`.
    charged_atom_bytes: core::sync::atomic::AtomicUsize,
    /// Where `prim_tty:write_nif/2` sends this VM's output: its host writer.
    tty_output: dreamvm_bif_stdlib::prim_tty_nif::TtyOutput,
    /// Shared same-pid reentrant `#[bif]` admission and commit authority.
    reentrant_host: Arc<crate::reentrant_bif::ReentrantBifHost>,
}

impl CoreVmSubsystems {
    fn os_signal_scope(&self) -> Option<dreamvm_resources::os_signal::OsSignalScope> {
        self.os_signal_scope
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn enter_turn_scopes<R>(&self, f: impl FnOnce() -> R) -> R {
        if let Some(ref quota) = self.memory_quota
            && !dreamvm_core_heap::quota::has_active_isolate_quota()
        {
            return dreamvm_core_heap::quota::with_isolate_quota(Some(quota), || {
                self.enter_turn_scopes_inner(f)
            });
        }
        self.enter_turn_scopes_inner(f)
    }

    fn enter_turn_scopes_inner<R>(&self, f: impl FnOnce() -> R) -> R {
        let with_net = || {
            #[cfg(feature = "net")]
            {
                dreamvm_bif_io::core_inet::with_core_socket_registry(
                    Arc::clone(&self.socket_registry),
                    f,
                )
            }
            #[cfg(not(feature = "net"))]
            {
                f()
            }
        };
        let with_fs = || {
            #[cfg(feature = "fs")]
            {
                dreamvm_bif_io::core_file::with_core_file_registry(
                    Arc::clone(&self.file_registry),
                    with_net,
                )
            }
            #[cfg(not(feature = "fs"))]
            {
                with_net()
            }
        };
        let with_ets = || {
            #[cfg(feature = "ets")]
            {
                dreamvm_ets::registry::with_active_core_ets_registry(&self.ets_registry, with_fs)
            }
            #[cfg(not(feature = "ets"))]
            {
                with_fs()
            }
        };
        dreamvm_resources::os_signal::with_thread_scope(self.os_signal_scope(), || {
            dreamvm_bif_stdlib::prim_tty_nif::with_thread_output(
                Some(Arc::clone(&self.tty_output)),
                with_ets,
            )
        })
    }

    #[cfg(feature = "ports")]
    fn map_port_err(&self, err: dreamvm_bif_io::core_port_host::CorePortErr) -> u32 {
        use dreamvm_bif_io::core_port_host::CorePortErr;
        match err {
            CorePortErr::BadArg | CorePortErr::NotOwner | CorePortErr::Closed => {
                dreamvm_core_word::ATOM_BADARG
            }
            CorePortErr::NoProc => self.atoms.intern("noproc"),
            CorePortErr::BadOpt => self.atoms.intern("badopt"),
            CorePortErr::SystemLimit => self.atoms.intern("system_limit"),
            CorePortErr::Io(io_err) => {
                let name = match io_err.kind() {
                    std::io::ErrorKind::NotFound => "enoent",
                    std::io::ErrorKind::PermissionDenied => "eacces",
                    _ => "einval",
                };
                self.atoms.intern(name)
            }
        }
    }

    fn with_ext<R>(
        &self,
        default: R,
        f: impl FnOnce(&dyn dreamvm_core_actor::CoreSubsystemHooks) -> R,
    ) -> R {
        match self.ext_hooks.get() {
            Some(ext) => f(ext.as_ref()),
            None => default,
        }
    }
}

impl dreamvm_core_actor::CoreSubsystemHooks for CoreVmSubsystems {
    fn on_scheduler_thread_start(&self, sched_id: u16) {
        #[cfg(feature = "fs")]
        dreamvm_bif_io::core_file::set_thread_core_file_registry(Some(Arc::clone(
            &self.file_registry,
        )));
        #[cfg(feature = "net")]
        dreamvm_bif_io::core_inet::set_thread_core_socket_registry(Some(Arc::clone(
            &self.socket_registry,
        )));
        dreamvm_resources::os_signal::bind_thread_scope(self.os_signal_scope());
        dreamvm_resources::vm_settings::install(Some(Arc::clone(&self.vm_context)));
        dreamvm_bif_stdlib::prim_tty_nif::bind_thread_output(Some(Arc::clone(&self.tty_output)));
        if let Some(ref quota) = self.memory_quota {
            dreamvm_core_heap::quota::install_thread_isolate_quota(Some(Arc::clone(quota)));
        }
        self.with_ext((), |ext| ext.on_scheduler_thread_start(sched_id));
    }

    fn on_scheduler_thread_stop(&self, sched_id: u16) {
        self.with_ext((), |ext| ext.on_scheduler_thread_stop(sched_id));
        if self.memory_quota.is_some() {
            dreamvm_core_heap::quota::install_thread_isolate_quota(None);
        }
        #[cfg(feature = "fs")]
        dreamvm_bif_io::core_file::set_thread_core_file_registry(None);
        #[cfg(feature = "net")]
        dreamvm_bif_io::core_inet::set_thread_core_socket_registry(None);
        dreamvm_resources::os_signal::bind_thread_scope(None);
        dreamvm_resources::vm_settings::install(None);
        dreamvm_bif_stdlib::prim_tty_nif::bind_thread_output(None);
    }

    fn on_exit_close_ports(
        &self,
        dead_pid: RawWord,
        reason: &DetachedTerm,
    ) -> Vec<dreamvm_core_actor::io_port_driver::PortNotice> {
        #[cfg(feature = "ports")]
        {
            self.port_host.close_ports_of_exited(dead_pid, reason)
        }
        #[cfg(not(feature = "ports"))]
        {
            let _ = (dead_pid, reason);
            Vec::new()
        }
    }

    fn deliver_port_notices(&self, notices: Vec<dreamvm_core_actor::io_port_driver::PortNotice>) {
        #[cfg(feature = "ports")]
        self.port_host.deliver_port_notices(notices);
        #[cfg(not(feature = "ports"))]
        let _ = notices;
    }

    fn on_exit_release_tables(&self, dead_pid: RawWord) {
        #[cfg(feature = "ets")]
        let _ = self.ets_registry.notify_owner_exit(dead_pid);
        #[cfg(not(feature = "ets"))]
        let _ = dead_pid;
    }

    fn on_exit_owner_resources(&self, dead_pid: RawWord, reason: &DetachedTerm) {
        if let Some(cpid) = dreamvm_resources::core_resource::CorePid::from_raw(dead_pid) {
            let reason_str = reason
                .as_atom()
                .and_then(|a| self.atoms.resolve(a))
                .unwrap_or_else(|| format!("{reason:?}"));
            let _ = self
                .owners
                .fire_owner_down_with_reason(cpid, Some(&reason_str));
        }
        self.with_ext((), |ext| ext.on_exit_owner_resources(dead_pid, reason));
    }

    fn drain_resource_finalizers(
        &self,
        table: &dreamvm_core_heap::cold_resources::SharedColdResourceTable,
    ) {
        // The Rustler domain drains the same table, then runs the destructor callbacks the
        // finalized holders queued.
        if let Some(lease) = &self.rustler_lease {
            lease.drain_finalizers(usize::MAX);
        }
        let _ = table.drain_finalizers();
    }

    fn on_actor_exit(
        &self,
        dead_pid: RawWord,
        reason_atom: u32,
        reason: &DetachedTerm,
        seq_token: Option<&dreamvm_core_actor::DetachedSeqTraceToken>,
    ) {
        #[cfg(feature = "fs")]
        let _ = self.file_registry.on_process_exit(dead_pid);
        #[cfg(feature = "net")]
        let _ = self.socket_registry.on_process_exit(dead_pid);
        #[cfg(feature = "ports")]
        self.port_host.on_process_exit(dead_pid);
        if let Some(lease) = &self.rustler_lease {
            lease.on_actor_exit(dead_pid);
        }
        #[cfg(feature = "grains")]
        self.grain_exits.on_process_exit(dead_pid);
        dreamvm_nif::typed_bif::on_actor_exit_dirty_bif(self.resources.table_id(), dead_pid);
        let _ =
            dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(&self.resources);
        self.with_ext((), |ext| {
            ext.on_actor_exit(dead_pid, reason_atom, reason, seq_token)
        });
    }

    #[cfg(feature = "ports")]
    fn open_port(
        &self,
        sched_home: u16,
        caller_pid: RawWord,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
        name_w: RawWord,
        opts_w: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<RawWord, u32> {
        let res = heap
            .with_turn_read(name_w, |read, _| {
                self.port_host
                    .open_port_raw(sched_home, caller_pid, read, name_w, opts_w, atoms, traces)
            })
            .ok_or(dreamvm_core_word::ATOM_BADARG)?;
        res.map_err(|e| self.map_port_err(e))
    }

    #[cfg(feature = "ports")]
    fn port_command(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        data: Option<&[u8]>,
        flags: u32,
        traces: &mut dyn PortTraceSink,
    ) -> Result<dreamvm_core_actor::io_port_driver::PortCmdResult, u32> {
        self.port_host
            .port_command(port, caller_pid, data, flags, traces)
            .map_err(|e| self.map_port_err(e))
    }

    #[cfg(feature = "ports")]
    fn port_close(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        via_msg: bool,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        let res = if via_msg {
            self.port_host
                .port_close_msg(port, caller_pid, traces)
                .map_err(|e| self.map_port_err(e))
        } else {
            self.port_host
                .port_close(port, caller_pid, traces)
                .map_err(|e| self.map_port_err(e))
        };
        if res.is_ok()
            && let Some(dir) = self.dir.upgrade()
        {
            dir.release_port_name(port);
        }
        res
    }

    #[cfg(feature = "ports")]
    fn port_exit(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        reason: &DetachedTerm,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        // The port terminates at once, so its name goes with it, and before
        // the exit and monitor signals are published (`io.c` unregisters
        // first): a `DOWN` receiver must find `whereis(Name)` empty. A refused
        // exit leaves the port open under its name.
        let dir = self.dir.upgrade();
        let name = dir.as_ref().and_then(|dir| dir.registered_name_of(port));
        if let Some(dir) = &dir {
            dir.release_port_name(port);
        }
        let res = self
            .port_host
            .exit_port(port, caller_pid, reason, traces)
            .map_err(|e| self.map_port_err(e));
        if let Some(dir) = &dir {
            if res.is_ok() {
                // Close any window where another thread re-registered the port
                // between the pre-exit release and `exit_port` marking it dead.
                dir.release_port_name(port);
            } else if let Some(name) = name {
                dir.register_name(name, port);
            }
        }
        res
    }

    #[cfg(feature = "ports")]
    fn port_connect(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        new_owner: RawWord,
        via_msg: bool,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        if via_msg {
            self.port_host
                .port_connect_msg(port, caller_pid, new_owner, traces)
                .map_err(|e| self.map_port_err(e))
        } else {
            self.port_host
                .connect_owner(port, caller_pid, new_owner, traces)
                .map_err(|e| self.map_port_err(e))
        }
    }

    #[cfg(feature = "ports")]
    fn port_control_start(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        cmd: u32,
        data: &[u8],
        traces: &mut dyn PortTraceSink,
    ) -> Result<dreamvm_core_actor::io_port_driver::PortControlStart, u32> {
        self.port_host
            .port_control_start(port, caller_pid, cmd, data, traces)
            .map_err(|e| self.map_port_err(e))
    }

    #[cfg(feature = "ports")]
    fn port_supports_force(&self, port: RawWord) -> bool {
        self.port_host.port_supports_force(port)
    }

    #[cfg(feature = "ports")]
    fn port_call(&self, port: RawWord, cmd: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.port_host
            .port_call(port, cmd, data)
            .map_err(|e| self.map_port_err(e))
    }

    #[cfg(feature = "ports")]
    fn port_info(
        &self,
        port: RawWord,
        item_atom: Option<u32>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<RawWord, u32> {
        let Some(info) = self.port_host.port_info(port) else {
            return Ok(RawWord::atom(dreamvm_core_word::ATOM_UNDEFINED));
        };
        let (name_label, os_pid) = self
            .port_host
            .port_name_and_os_pid(port)
            .unwrap_or_else(|| (b"port".to_vec(), None));
        let charlist = |s: &[u8]| -> EtfTerm {
            EtfTerm::List {
                elements: s.iter().copied().map(EtfTerm::SmallInteger).collect(),
                tail: Box::new(EtfTerm::Nil),
            }
        };
        let (local_node, local_creation) = local_node_atom(atoms);
        let pid_etf = |p: RawWord| -> Option<EtfTerm> {
            local_raw_word_to_erly_pid(p, &local_node, local_creation)
                .ok()
                .map(EtfTerm::Pid)
        };
        let links_etf =
            || -> Vec<EtfTerm> { info.links.iter().filter_map(|&p| pid_etf(p)).collect() };
        let monitored_by_etf = || -> Vec<EtfTerm> {
            info.monitored_by
                .iter()
                .filter_map(|&p| pid_etf(p))
                .collect()
        };
        let owner_etf = || {
            pid_etf(info.connected_owner).unwrap_or_else(|| EtfTerm::Atom(Atom::known("undefined")))
        };
        let tup2 = |k: &str, v: EtfTerm| -> EtfTerm {
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::from_utf8(k.as_bytes()).unwrap_or_else(|_| Atom::known("ok"))),
                v,
            ])
        };

        let reg_name_etf = self
            .dir
            .upgrade()
            .and_then(|d| d.registered_name_of(port))
            .and_then(|a| atoms.resolve(a))
            .and_then(|s| Atom::from_utf8(s.as_bytes()).ok())
            .map(EtfTerm::Atom);

        if let Some(ia) = item_atom {
            let item_str = atoms.resolve(ia).ok_or(dreamvm_core_word::ATOM_BADARG)?;
            let etf_out = match item_str.as_str() {
                "name" => tup2("name", charlist(&name_label)),
                "id" => tup2("id", EtfTerm::Integer(info.local_id as i32)),
                "connected" => tup2("connected", owner_etf()),
                "links" => tup2(
                    "links",
                    EtfTerm::List {
                        elements: links_etf(),
                        tail: Box::new(EtfTerm::Nil),
                    },
                ),
                "registered_name" => match reg_name_etf {
                    Some(na) => tup2("registered_name", na),
                    None => EtfTerm::Nil,
                },
                "input" => tup2("input", port_counter_etf(info.input_bytes)),
                "output" => tup2("output", port_counter_etf(info.output_bytes)),
                "queue_size" => tup2(
                    "queue_size",
                    port_counter_etf(info.pending_output_bytes as u64),
                ),
                "os_pid" => tup2(
                    "os_pid",
                    match os_pid {
                        Some(pid) => EtfTerm::Integer(pid as i32),
                        None => EtfTerm::Atom(Atom::known("undefined")),
                    },
                ),
                "memory" => tup2("memory", EtfTerm::SmallInteger(64)),
                "monitors" => {
                    let monitors = info.monitors.iter().filter_map(|&p| pid_etf(p));
                    tup2(
                        "monitors",
                        EtfTerm::List {
                            elements: monitors.map(|pid| tup2("process", pid)).collect(),
                            tail: Box::new(EtfTerm::Nil),
                        },
                    )
                }
                "monitored_by" => tup2(
                    "monitored_by",
                    EtfTerm::List {
                        elements: monitored_by_etf(),
                        tail: Box::new(EtfTerm::Nil),
                    },
                ),
                "parallelism" => tup2(
                    "parallelism",
                    EtfTerm::Atom(Atom::known(if self.port_host.port_parallelism(port) {
                        "true"
                    } else {
                        "false"
                    })),
                ),
                "locking" => tup2("locking", EtfTerm::Atom(Atom::known("false"))),
                _ => return Err(dreamvm_core_word::ATOM_BADARG),
            };
            let w = etf_to_raw_word_on_owner(heap, atoms, &etf_out);
            return Ok(w);
        }

        let mut elements = Vec::with_capacity(8);
        if let Some(na) = reg_name_etf {
            elements.push(tup2("registered_name", na));
        }
        elements.extend([
            tup2("name", charlist(&name_label)),
            tup2(
                "links",
                EtfTerm::List {
                    elements: links_etf(),
                    tail: Box::new(EtfTerm::Nil),
                },
            ),
            tup2("id", EtfTerm::Integer(info.local_id as i32)),
            tup2("connected", owner_etf()),
            tup2("input", port_counter_etf(info.input_bytes)),
            tup2("output", port_counter_etf(info.output_bytes)),
            tup2(
                "os_pid",
                match os_pid {
                    Some(pid) => EtfTerm::Integer(pid as i32),
                    None => EtfTerm::Atom(Atom::known("undefined")),
                },
            ),
        ]);
        let all_items = EtfTerm::List {
            elements,
            tail: Box::new(EtfTerm::Nil),
        };
        Ok(etf_to_raw_word_on_owner(heap, atoms, &all_items))
    }

    #[cfg(feature = "ports")]
    fn live_ports(&self) -> Vec<RawWord> {
        self.port_host.live_ports()
    }

    #[cfg(feature = "ports")]
    fn port_set_data(&self, port: RawWord, data: DetachedTerm) -> Result<(), u32> {
        if self.port_host.set_port_data(port, data) {
            Ok(())
        } else {
            Err(dreamvm_core_word::ATOM_BADARG)
        }
    }

    #[cfg(feature = "ports")]
    fn port_get_data(&self, port: RawWord, heap: &mut RegionOwner) -> Result<RawWord, u32> {
        self.port_host
            .with_port_data(port, |cell| match cell {
                Some(data) => data.materialize_into(heap),
                None => RawWord::atom(dreamvm_core_word::ATOM_UNDEFINED),
            })
            .ok_or(dreamvm_core_word::ATOM_BADARG)
    }

    #[cfg(feature = "ports")]
    fn is_port_alive(&self, port: RawWord) -> bool {
        self.port_host.port_info(port).is_some()
    }

    #[cfg(feature = "ports")]
    fn port_connected_owner(&self, port: RawWord) -> Option<RawWord> {
        self.port_host.port_info(port).map(|i| i.connected_owner)
    }

    #[cfg(feature = "ports")]
    fn link_port(
        &self,
        port: RawWord,
        pid: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        self.port_host
            .link_port(port, pid, traces)
            .map_err(|e| self.map_port_err(e))
    }

    #[cfg(feature = "ports")]
    fn unlink_port(
        &self,
        port: RawWord,
        pid: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        self.port_host
            .unlink_port(port, pid, traces)
            .map_err(|e| self.map_port_err(e))
    }

    #[cfg(feature = "ports")]
    fn set_port_tracing(
        &self,
        port: RawWord,
        session: Option<i64>,
        on: bool,
        mask: u32,
        tracer: RawWord,
    ) -> Option<Result<(), AlreadyTraced>> {
        self.port_host.set_tracing(port, session, on, mask, tracer)
    }

    #[cfg(feature = "ports")]
    fn port_tracing(&self, port: RawWord) -> Option<Vec<PortTracer>> {
        self.port_host.tracing(port)
    }

    #[cfg(feature = "ports")]
    fn clear_port_session_tracing(&self, session: i64) {
        self.port_host.clear_session_tracing(session);
    }

    #[cfg(feature = "ports")]
    fn monitor_port(
        &self,
        port: RawWord,
        watcher_pid: RawWord,
        mon_ref_id: u64,
        name: u32,
    ) -> bool {
        self.port_host
            .monitor_port(port, watcher_pid, mon_ref_id, name)
    }

    #[cfg(feature = "ports")]
    fn demonitor_port(&self, port: RawWord, watcher_pid: RawWord, mon_ref_id: u64) -> bool {
        self.port_host.demonitor_port(port, watcher_pid, mon_ref_id)
    }

    #[cfg(feature = "net")]
    fn monitor_socket(
        &self,
        sock_word: RawWord,
        watcher_pid: RawWord,
        mon_ref_id: u64,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<dreamvm_core_actor::SocketMonitorAttach, u32> {
        crate::core_host::homes::attach_socket_monitor(
            &self.socket_registry,
            sock_word,
            watcher_pid,
            mon_ref_id,
            heap,
            atoms,
        )
    }

    #[cfg(feature = "net")]
    fn demonitor_socket(&self, sock_handle: (u32, u32), mon_ref_id: u64) {
        let id = dreamvm_core_heap::cold_resources::ColdHandleId {
            kind: dreamvm_core_heap::cold_resources::ColdKind::Resource,
            slot_idx: sock_handle.0,
            generation: sock_handle.1,
        };
        let _ = self.socket_registry.demonitor_socket(id, mon_ref_id);
    }

    fn dist_delegate(&self) -> Option<&dyn dreamvm_core_actor::CoreSubsystemHooks> {
        self.ext_hooks.get().map(|ext| ext.as_ref())
    }

    fn reserve_reentrant_bif(
        &self,
        caller_pid: RawWord,
        schedule: dreamvm_core_bif::ReentrantBifSchedule,
    ) -> Result<
        dreamvm_core_actor::ReentrantReservationGuard,
        dreamvm_core_actor::ReentrantBifReserveErr,
    > {
        self.reentrant_host.reserve(caller_pid, schedule)
    }

    fn commit_reentrant_bif(
        &self,
        caller_pid: RawWord,
        activation_id: u64,
        schedule: dreamvm_core_bif::ReentrantBifSchedule,
        reservation: dreamvm_core_actor::ReentrantReservationGuard,
        prepared: dreamvm_core_bif::PreparedReentrantBox,
        mfa: (u32, u32, u8),
    ) -> Result<dreamvm_core_actor::NativeEntryPayload, dreamvm_core_actor::ReentrantBifReserveErr>
    {
        self.reentrant_host.commit(
            caller_pid,
            activation_id,
            schedule,
            reservation,
            prepared,
            mfa,
        )
    }
}

// ============================================================================
// Native `os_mon` workers (`cpu_sup`, `memsup`, `disksup`) for `dreamvm_native:spawn_link/2,3`
// ============================================================================

/// Native child types for the `os_mon` workers this VM implements in Rust.
///
/// `dreamvm_native:spawn_link/2,3` starts each type through [`os_mon_native_child`];
/// `os_mon:init/1` names them in its supervisor child specifications.
pub const OS_MON_NATIVE_CHILD_TYPES: [&str; 3] = [
    "dreamvm_os_mon_cpu_sup",
    "dreamvm_os_mon_memsup",
    "dreamvm_os_mon_disksup",
];

/// Builds the native `os_mon` worker for `type_name`.
///
/// Returns `None` when `type_name` is not one of [`OS_MON_NATIVE_CHILD_TYPES`]
/// or when feature `os-mon` is disabled.
#[must_use]
pub fn os_mon_native_child(
    type_name: &str,
    atoms: &Arc<AtomTable>,
    dir: &Arc<dreamvm_core_actor::PidSlotDirectory>,
) -> Option<Box<dyn dreamvm_core_actor::ServiceHomeObj>> {
    #[cfg(feature = "os-mon")]
    {
        let kind = match type_name {
            "dreamvm_os_mon_cpu_sup" => CoreOsMonKind::Cpu,
            "dreamvm_os_mon_memsup" => CoreOsMonKind::Mem,
            "dreamvm_os_mon_disksup" => CoreOsMonKind::Disk,
            _ => return None,
        };
        Some(Box::new(CoreOsMonService::new(
            kind,
            Arc::clone(atoms),
            Arc::downgrade(dir),
        )))
    }
    #[cfg(not(feature = "os-mon"))]
    {
        let _ = (type_name, atoms, dir);
        None
    }
}

#[cfg(feature = "os-mon")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CoreOsMonKind {
    Cpu,
    Mem,
    Disk,
}

#[cfg(feature = "os-mon")]
struct CoreOsMonService {
    kind: CoreOsMonKind,
    atoms: Arc<AtomTable>,
    /// Where this worker monitors its `cpu_sup:util` callers. Weak, because the
    /// directory owns this service's process.
    dir: std::sync::Weak<dreamvm_core_actor::PidSlotDirectory>,
    /// Each monitored local caller's previous CPU sample, keyed by its pid,
    /// dropped on its monitor's `DOWN` as `cpu_sup`'s measurement loop does.
    cpu_clients: std::collections::HashMap<u64, CpuClient>,
    /// This worker's pid, once it monitors a caller.
    observer: Option<RawWord>,
    /// The `disksup` worker's last disk sample: empty until its first check,
    /// then replaced by each periodic check. `get_disk_data` returns it as is.
    disk_data: EtfTerm,
    /// Whether the `disksup` worker has taken its first check, which it does
    /// on its first turn, before any request.
    disk_check_started: bool,
    #[cfg(target_vendor = "apple")]
    disk_work: Option<DiskWork>,
    /// While `sys:suspend` is in effect the worker takes only system messages.
    suspended: bool,
}

#[cfg(feature = "os-mon")]
struct OsMonReplyTo {
    client: RawWord,
    tag: DetachedTerm,
    alias_ref: Option<u64>,
}

#[cfg(feature = "os-mon")]
impl OsMonReplyTo {
    fn send(
        self,
        reply: &EtfTerm,
        atoms: &AtomTable,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) {
        let reply = etf_to_raw_word_on_owner(heap, atoms, reply);
        let tag = self.tag.materialize_into(heap);
        heap.reserve_young(3);
        let tuple = heap
            .try_alloc_tuple2(tag, reply)
            .expect("reserved 3 young words for 2-tuple reply");
        let payload = DetachedTerm::from_owner(heap, tuple);
        if let Some(alias) = self
            .alias_ref
            .filter(|r| (r & dreamvm_core_actor::ALIAS_REF_FLAG) != 0)
        {
            alias_outbound.push((alias, payload));
        } else {
            outbound.push((self.client, payload));
        }
    }
}

#[cfg(all(feature = "os-mon", target_vendor = "apple"))]
struct DiskWork {
    sample: std::sync::mpsc::Receiver<Vec<dreamvm_bif_io::os_mon::DiskUsage>>,
    request: Option<(OsMonReplyTo, Option<String>)>,
    _cancel: dreamvm_resources::cancel::CancelOnDrop,
}

/// Why a native worker stops: an atom reason it interned, or the reason term
/// of a `sys:terminate/2,3` request.
#[cfg(feature = "os-mon")]
enum WorkerStop {
    Atom(u32),
    Term(EtfTerm),
}

/// What `cpu_sup`'s measurement server answers for the load averages (scaled
/// by 256) and the process count.
#[cfg(feature = "os-mon")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LoadSample {
    avg1: i64,
    avg5: i64,
    avg15: i64,
    nprocs: u64,
}

#[cfg(feature = "os-mon")]
impl LoadSample {
    /// Reads `/proc/loadavg` on Linux. Returns `None` when the file is
    /// unavailable or malformed so `cpu_sup` reports `{error, timeout}` rather
    /// than a synthetic zero or calling an infallible syscall wrapper.
    fn read() -> Option<Self> {
        let load = dreamvm_bif_io::os_mon::read_loadavg().ok()?;
        Some(Self {
            avg1: dreamvm_bif_io::os_mon::sunify(load.load1),
            avg5: dreamvm_bif_io::os_mon::sunify(load.load5),
            avg15: dreamvm_bif_io::os_mon::sunify(load.load15),
            nprocs: load.total,
        })
    }
}

/// A monitored `cpu_sup:util` caller: its monitor and previous CPU sample.
#[cfg(feature = "os-mon")]
struct CpuClient {
    monitor_ref: u64,
    previous: Arc<[dreamvm_bif_io::os_mon::CpuStat]>,
}

/// A worker that stops demonitors the callers it still watches.
#[cfg(feature = "os-mon")]
impl Drop for CoreOsMonService {
    fn drop(&mut self) {
        let (Some(observer), Some(dir)) = (self.observer, self.dir.upgrade()) else {
            return;
        };
        for (client, entry) in self.cpu_clients.drain() {
            let _ = dir.send_signal(
                RawWord(client),
                dreamvm_core_actor::SignalEnvelope::Demonitor {
                    observer,
                    monitor_ref: entry.monitor_ref,
                },
            );
        }
    }
}

#[cfg(feature = "os-mon")]
impl CoreOsMonService {
    fn new(
        kind: CoreOsMonKind,
        atoms: Arc<AtomTable>,
        dir: std::sync::Weak<dreamvm_core_actor::PidSlotDirectory>,
    ) -> Self {
        Self {
            kind,
            atoms,
            dir,
            cpu_clients: std::collections::HashMap::new(),
            observer: None,
            disk_data: EtfTerm::Nil,
            disk_check_started: false,
            #[cfg(target_vendor = "apple")]
            disk_work: None,
            suspended: false,
        }
    }

    /// `disksup`'s check interval in milliseconds.
    fn disk_check_interval_ms() -> u64 {
        dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
            u64::try_from(&s.disksup_check_interval_ms()).unwrap_or(1_800_000)
        })
    }

    /// One `disksup` check (`handle_info(timeout)`): stores the sample from
    /// `sample` and arms the `timeout` message for the next check. Requests
    /// never scan; they read what the last check stored.
    fn check_disk_space(&mut self, self_pid: RawWord, sample: impl FnOnce() -> EtfTerm) {
        self.disk_check_started = true;
        self.disk_data = sample();
        if let Some(dir) = self.dir.upgrade() {
            let timeout = DetachedTerm::immediate(RawWord::atom(self.atoms.intern("timeout")));
            dir.schedule_bif_timer(
                dreamvm_core_actor::alloc_kernel_ref_id(),
                Self::disk_check_interval_ms(),
                false,
                self_pid,
                timeout,
            );
        }
    }

    fn start_disk_check(&mut self, self_pid: RawWord) {
        #[cfg(not(target_vendor = "apple"))]
        self.check_disk_space(self_pid, dreamvm_bif_io::os_mon::disksup_disk_data);
        #[cfg(target_vendor = "apple")]
        if self.disk_work.is_none() {
            self.disk_check_started = true;
            self.start_disk_work(self_pid, None);
        }
    }

    #[cfg(target_vendor = "apple")]
    fn disk_ready_atom(&self) -> RawWord {
        RawWord::atom(self.atoms.intern("$dreamvm_disksup_ready"))
    }

    #[cfg(target_vendor = "apple")]
    fn start_disk_work(
        &mut self,
        self_pid: RawWord,
        request: Option<(OsMonReplyTo, Option<String>)>,
    ) {
        use dreamvm_bif_io::os_mon::disksup;
        use dreamvm_core_actor::SignalEnvelope;
        use dreamvm_resources::cancel::{CancelOnDrop, CancelToken};

        let cancel = CancelToken::new();
        let guard = CancelOnDrop::new(cancel.clone());
        let (tx, sample) = std::sync::mpsc::channel();
        let path = request.as_ref().and_then(|(_, path)| path.clone());
        let dir = self.dir.clone();
        let ready = self.disk_ready_atom();
        let wake = move || {
            if let Some(dir) = dir.upgrade() {
                let _ = dir.send_signal(
                    self_pid,
                    SignalEnvelope::Message {
                        from: self_pid,
                        payload: DetachedTerm::immediate(ready),
                    },
                );
            }
        };
        self.disk_work = Some(DiskWork {
            sample,
            request,
            _cancel: guard,
        });
        let worker_wake = wake.clone();
        if std::thread::Builder::new()
            .name("dreamvm-disksup".into())
            .spawn(move || {
                let disks = match path {
                    Some(path) => {
                        disksup::disk_info_for_path_cancellable(Path::new(&path), &cancel)
                            .into_iter()
                            .collect()
                    }
                    None => disksup::enumerate_local_disks_cancellable(&cancel),
                };
                if tx.send(disks).is_ok() {
                    worker_wake();
                }
            })
            .is_err()
        {
            // The sender was dropped. Wake the service to deliver the fallback.
            wake();
        }
    }

    #[cfg(target_vendor = "apple")]
    fn finish_disk_work(
        &mut self,
        self_pid: RawWord,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) {
        use dreamvm_bif_io::os_mon;
        use std::sync::mpsc::TryRecvError;

        let Some(work) = &self.disk_work else {
            return;
        };
        let disks = match work.sample.try_recv() {
            Ok(disks) => disks,
            Err(TryRecvError::Disconnected) => Vec::new(),
            Err(TryRecvError::Empty) => return,
        };
        let work = self.disk_work.take().expect("completed disk work");
        if let Some((reply_to, path)) = work.request {
            let reply = match path {
                Some(path) => os_mon::disksup_disk_info_path_from(&path, disks.first()),
                None => os_mon::disksup_disk_info_from(&disks),
            };
            reply_to.send(&reply, &self.atoms, heap, outbound, alias_outbound);
        } else {
            self.check_disk_space(self_pid, || os_mon::disksup_disk_data_from(&disks));
        }
    }

    /// The previous CPU sample of local caller `client`, monitoring it on its
    /// first call so its entry goes with it; `None` when it cannot be
    /// monitored, and its utilization then starts from an empty sample.
    fn cpu_baseline(
        &mut self,
        self_pid: RawWord,
        client: RawWord,
    ) -> Option<&mut Arc<[dreamvm_bif_io::os_mon::CpuStat]>> {
        if client.as_pid().is_some() && !self.cpu_clients.contains_key(&client.0) {
            let monitor_ref = dreamvm_core_actor::alloc_kernel_ref_id();
            let monitored = self.dir.upgrade().is_some_and(|dir| {
                dir.send_signal(
                    client,
                    dreamvm_core_actor::SignalEnvelope::Monitor {
                        observer: self_pid,
                        monitor_ref,
                        named_target_atom: 0,
                    },
                )
            });
            if monitored {
                self.observer = Some(self_pid);
                self.cpu_clients.insert(
                    client.0,
                    CpuClient {
                        monitor_ref,
                        previous: Arc::from([]),
                    },
                );
            }
        }
        self.cpu_clients
            .get_mut(&client.0)
            .map(|entry| &mut entry.previous)
    }

    /// Drops the CPU sample of `client` when its monitor `monitor_ref` reported `DOWN`.
    fn forget_monitor(&mut self, client: RawWord, monitor_ref: u64) {
        if self
            .cpu_clients
            .get(&client.0)
            .is_some_and(|entry| entry.monitor_ref == monitor_ref)
        {
            self.cpu_clients.remove(&client.0);
        }
    }

    /// The reply for a load or process-count request: the measurement, or
    /// `{error, timeout}` when the host read failed. OTP's measurement server
    /// leaves a failed measurement unanswered, so its caller's 5 s wait ends
    /// as `{error, timeout}`; a failed read is never a measured zero.
    fn load_reply(
        load: Option<LoadSample>,
        project: impl FnOnce(&LoadSample) -> EtfTerm,
    ) -> EtfTerm {
        match load {
            Some(load) => project(&load),
            None => EtfTerm::Tuple(vec![Self::atom_etf("error"), Self::atom_etf("timeout")]),
        }
    }

    fn atom_etf(name: &str) -> EtfTerm {
        let atom =
            Atom::from_utf8(name.as_bytes()).expect("os_mon protocol atoms are fixed valid names");
        EtfTerm::Atom(atom)
    }

    /// A magnitude too wide for `Integer` as a `BigInt` with `sign`, trimmed to
    /// its last nonzero little-endian byte.
    fn big_int_etf(sign: Sign, magnitude: u64) -> EtfTerm {
        let bytes = magnitude.to_le_bytes();
        let used = bytes.iter().rposition(|&b| b != 0).map_or(0, |idx| idx + 1);
        EtfTerm::BigInt(BigInt {
            sign,
            digits: bytes[..used].to_vec(),
        })
    }

    fn uint_etf(value: u64) -> EtfTerm {
        if let Ok(v) = u8::try_from(value) {
            EtfTerm::SmallInteger(v)
        } else if let Ok(v) = i32::try_from(value) {
            EtfTerm::Integer(v)
        } else {
            Self::big_int_etf(Sign::Positive, value)
        }
    }

    fn sint_etf(value: i64) -> EtfTerm {
        if value >= 0 {
            Self::uint_etf(value as u64)
        } else if let Ok(v) = i32::try_from(value) {
            EtfTerm::Integer(v)
        } else {
            Self::big_int_etf(Sign::Negative, value.unsigned_abs())
        }
    }

    fn as_f64(term: &EtfTerm) -> Option<f64> {
        match term {
            EtfTerm::SmallInteger(v) => Some(f64::from(*v)),
            EtfTerm::Integer(v) => Some(f64::from(*v)),
            EtfTerm::Float(v) => Some(v.value()),
            _ => None,
        }
    }

    /// A non-negative integer of up to 128 bits, however it is encoded.
    fn unsigned_128(term: &EtfTerm) -> Option<u128> {
        match term {
            EtfTerm::BigInt(big) if big.sign == Sign::Positive => {
                let significant = big
                    .digits
                    .iter()
                    .rposition(|&d| d != 0)
                    .map_or(0, |i| i + 1);
                let digits = big.digits.get(..significant).filter(|d| d.len() <= 16)?;
                Some(
                    digits
                        .iter()
                        .rev()
                        .fold(0_u128, |value, &byte| value << 8 | u128::from(byte)),
                )
            }
            _ => erly_etf::term_to_u64(term).map(u128::from),
        }
    }

    /// The `disk_space_check_interval` in milliseconds: minutes, or a
    /// `{Unit, Time}` pair, whose operands may be any size the result is not.
    fn disk_interval_ms(term: &EtfTerm) -> Option<u64> {
        if let Some(minutes) = Self::unsigned_128(term) {
            return minutes
                .checked_mul(60_000)
                .and_then(|ms| u64::try_from(ms).ok())
                .filter(|&v| v > 0);
        }
        let EtfTerm::Tuple(parts) = term else {
            return None;
        };
        let [unit, time] = parts.as_slice() else {
            return None;
        };
        let t = Self::unsigned_128(time)?;
        let per_sec = match unit {
            EtfTerm::Atom(u) => match u.as_str() {
                "native" | "perf_counter" | "nanosecond" | "nano_seconds" => 1_000_000_000,
                "second" | "seconds" => 1,
                "millisecond" | "milli_seconds" => 1_000,
                "microsecond" | "micro_seconds" => 1_000_000,
                _ => return None,
            },
            _ => Self::unsigned_128(unit).filter(|&v| v > 0)?,
        };
        // The product can exceed `u64` while the quotient fits, so only the
        // final millisecond count is range-checked.
        let whole = (t / per_sec).checked_mul(1_000)?;
        let part = (t % per_sec).checked_mul(1_000)? / per_sec;
        u64::try_from(whole.checked_add(part)?)
            .ok()
            .filter(|&v| v > 0)
    }

    /// A list term: `[]` when empty.
    fn list_etf(elements: Vec<EtfTerm>) -> EtfTerm {
        if elements.is_empty() {
            EtfTerm::Nil
        } else {
            EtfTerm::List {
                elements,
                tail: Box::new(EtfTerm::Nil),
            }
        }
    }

    fn charlist_etf(text: &str) -> EtfTerm {
        Self::list_etf(text.bytes().map(EtfTerm::SmallInteger).collect())
    }

    /// The `sys:get_status/1` answer of a `gen_server` (`sys.erl` `get_status/5`
    /// with `gen_server:format_status/1`), listing what this worker keeps.
    fn status(&self, self_pid: RawWord) -> EtfTerm {
        let (node, creation) = local_node_atom(&self.atoms);
        let pid_term = |pid: RawWord| match local_raw_word_to_erly_pid(pid, &node, creation) {
            Ok(pid) => EtfTerm::Pid(pid),
            Err(_) => Self::atom_etf("undefined"),
        };
        let parent = self
            .dir
            .upgrade()
            .and_then(|dir| dir.slot_for_pid(self_pid))
            .and_then(|slot| slot.parent_pid())
            .unwrap_or(self_pid);
        let sys_state = Self::atom_etf(if self.suspended {
            "suspended"
        } else {
            "running"
        });
        let (module, mut state) = match self.kind {
            CoreOsMonKind::Cpu => ("cpu_sup", Vec::new()),
            CoreOsMonKind::Mem => {
                let ms = dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                    u64::try_from(&s.memsup_check_interval_ms()).unwrap_or(60_000)
                });
                ("memsup", vec![("Timeout", Self::uint_etf(ms))])
            }
            CoreOsMonKind::Disk => {
                let threshold = dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                    s.disksup_almost_full_percent()
                });
                (
                    "disksup",
                    vec![
                        ("Timeout", Self::uint_etf(Self::disk_check_interval_ms())),
                        ("Threshold", Self::sint_etf(threshold)),
                        ("DiskData", self.disk_data.clone()),
                    ],
                )
            }
        };
        let name = self
            .dir
            .upgrade()
            .and_then(|dir| dir.registered_name_of(self_pid))
            .and_then(|id| self.atoms.resolve(id))
            .unwrap_or_else(|| module.to_owned());
        let pair = |key: &str, value: EtfTerm| EtfTerm::Tuple(vec![Self::charlist_etf(key), value]);
        let data = |entries: Vec<EtfTerm>| {
            EtfTerm::Tuple(vec![Self::atom_etf("data"), Self::list_etf(entries)])
        };
        let mut misc = vec![
            EtfTerm::Tuple(vec![
                Self::atom_etf("header"),
                Self::charlist_etf(&format!("Status for generic server {name}")),
            ]),
            data(vec![
                pair("Status", sys_state.clone()),
                pair("Parent", pid_term(parent)),
                pair("Logged events", EtfTerm::Nil),
            ]),
        ];
        if !state.is_empty() {
            misc.push(data(vec![pair(
                "State",
                Self::list_etf(
                    state
                        .drain(..)
                        .map(|(key, value)| pair(key, value))
                        .collect(),
                ),
            )]));
        }
        let initial_call = EtfTerm::Tuple(vec![
            Self::atom_etf("$initial_call"),
            EtfTerm::Tuple(vec![
                Self::atom_etf(module),
                Self::atom_etf("init"),
                EtfTerm::SmallInteger(1),
            ]),
        ]);
        EtfTerm::Tuple(vec![
            Self::atom_etf("status"),
            pid_term(self_pid),
            EtfTerm::Tuple(vec![Self::atom_etf("module"), Self::atom_etf("gen_server")]),
            Self::list_etf(vec![
                Self::list_etf(vec![initial_call]),
                sys_state,
                pid_term(parent),
                EtfTerm::Nil,
                Self::list_etf(misc),
            ]),
        ])
    }

    /// The reply to a `{system, From, Request}` message, as `sys:handle_system_msg/8`
    /// answers it for a `gen_server`, and the reason the worker stops with.
    ///
    /// `suspend`, `resume`, `get_status` and `{terminate, Reason}` for any
    /// `Reason` behave as in `sys.erl`. A native worker has no Erlang state to
    /// read, replace or debug, so those requests are refused with `{error,
    /// {unsupported_system_msg, Request}}`; anything `sys` does not define gets
    /// its `{error, {unknown_system_msg, Request}}`.
    fn system_reply(&mut self, self_pid: RawWord, request: &EtfTerm) -> (EtfTerm, Option<EtfTerm>) {
        let command = match request {
            EtfTerm::Atom(name) => name.as_str(),
            EtfTerm::Tuple(parts) => match parts.first() {
                Some(EtfTerm::Atom(name)) => name.as_str(),
                _ => "",
            },
            _ => "",
        };
        let arity = match request {
            EtfTerm::Tuple(parts) => parts.len(),
            _ => 0,
        };
        let refusal = |tag: &str| {
            EtfTerm::Tuple(vec![
                Self::atom_etf("error"),
                EtfTerm::Tuple(vec![Self::atom_etf(tag), request.clone()]),
            ])
        };
        match (command, arity, request) {
            ("terminate", 2, EtfTerm::Tuple(parts)) => {
                (Self::atom_etf("ok"), Some(parts[1].clone()))
            }
            ("suspend", 0, _) => {
                self.suspended = true;
                (Self::atom_etf("ok"), None)
            }
            ("resume", 0, _) => {
                self.suspended = false;
                (Self::atom_etf("ok"), None)
            }
            ("get_status", 0, _) => (self.status(self_pid), None),
            ("get_state", 0, _)
            | ("replace_state", 2, _)
            | ("debug", 2, _)
            | ("change_code", 4, _) => (refusal("unsupported_system_msg"), None),
            _ => (refusal("unknown_system_msg"), None),
        }
    }

    fn handle_call(
        &mut self,
        self_pid: RawWord,
        client_pid: RawWord,
        request: EtfTerm,
    ) -> (EtfTerm, Option<u32>) {
        match self.kind {
            CoreOsMonKind::Cpu => {
                if let Ok(cmd) = erly_etf::decode_string(&request) {
                    let load = LoadSample::read;
                    return match cmd.as_str() {
                        "n" => (Self::load_reply(load(), |s| Self::uint_etf(s.nprocs)), None),
                        "1" => (Self::load_reply(load(), |s| Self::sint_etf(s.avg1)), None),
                        "5" => (Self::load_reply(load(), |s| Self::sint_etf(s.avg5)), None),
                        "f" => (Self::load_reply(load(), |s| Self::sint_etf(s.avg15)), None),
                        "p" => (Self::sint_etf(4711), None),
                        "q" => (Self::atom_etf("ok"), Some(self.atoms.intern("normal"))),
                        _ => (Self::atom_etf("ok"), Some(self.atoms.intern("badarg"))),
                    };
                }
                if let EtfTerm::Tuple(parts) = &request
                    && let [cmd, det_w, per_w] = parts.as_slice()
                    && erly_etf::decode_string(cmd).as_deref() == Ok("u")
                {
                    let detailed = matches!(det_w, EtfTerm::Atom(a) if a.as_str() == "true");
                    let per_cpu = matches!(per_w, EtfTerm::Atom(a) if a.as_str() == "true");
                    let mut unmonitored = Arc::from([]);
                    let prev = match self.cpu_baseline(self_pid, client_pid) {
                        Some(prev) => prev,
                        None => &mut unmonitored,
                    };
                    let reply =
                        dreamvm_bif_io::os_mon::cpu_sup_util_for_process(detailed, per_cpu, prev);
                    return (reply, None);
                }
                (Self::atom_etf("ok"), Some(self.atoms.intern("badarg")))
            }
            CoreOsMonKind::Disk => match &request {
                EtfTerm::Atom(a) if a.as_str() == "get_disk_data" => (self.disk_data.clone(), None),
                #[cfg(not(target_vendor = "apple"))]
                EtfTerm::Atom(a) if a.as_str() == "get_disk_info" => {
                    (dreamvm_bif_io::os_mon::disksup_disk_info(), None)
                }
                EtfTerm::Atom(a) if a.as_str() == "get_check_interval" => {
                    (Self::uint_etf(Self::disk_check_interval_ms()), None)
                }
                EtfTerm::Atom(a) if a.as_str() == "get_almost_full_threshold" => {
                    let pct = dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        s.disksup_almost_full_percent()
                    });
                    (Self::sint_etf(pct), None)
                }
                #[cfg(not(target_vendor = "apple"))]
                EtfTerm::Tuple(parts)
                    if parts.len() == 2
                        && matches!(&parts[0], EtfTerm::Atom(a) if a.as_str() == "get_disk_info") =>
                {
                    let Ok(path) = erly_etf::decode_string(&parts[1]) else {
                        return (Self::atom_etf("ok"), Some(self.atoms.intern("badarg")));
                    };
                    (dreamvm_bif_io::os_mon::disksup_disk_info_path(&path), None)
                }
                EtfTerm::Tuple(parts)
                    if parts.len() == 2
                        && matches!(&parts[0], EtfTerm::Atom(a) if a.as_str() == "set_check_interval") =>
                {
                    let Some(ms) = Self::disk_interval_ms(&parts[1]) else {
                        return (Self::atom_etf("ok"), Some(self.atoms.intern("badarg")));
                    };
                    dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        s.set_disksup_check_interval_ms(ms.into());
                    });
                    (Self::atom_etf("ok"), None)
                }
                EtfTerm::Tuple(parts)
                    if parts.len() == 2
                        && matches!(&parts[0], EtfTerm::Atom(a) if a.as_str() == "set_almost_full_threshold") =>
                {
                    let Some(v) = Self::as_f64(&parts[1]).filter(|v| (0.0..=1.0).contains(v))
                    else {
                        return (Self::atom_etf("ok"), Some(self.atoms.intern("badarg")));
                    };
                    let pct = (v * 100.0).round() as i64;
                    dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        s.set_disksup_almost_full_percent(pct);
                    });
                    (Self::atom_etf("ok"), None)
                }
                EtfTerm::Tuple(parts)
                    if parts.len() == 2
                        && matches!(&parts[0], EtfTerm::Atom(a) if a.as_str() == "set_threshold") =>
                {
                    let Some(pct) =
                        erly_etf::term_to_u64(&parts[1]).and_then(|v| i64::try_from(v).ok())
                    else {
                        return (Self::atom_etf("ok"), Some(self.atoms.intern("badarg")));
                    };
                    dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        s.set_disksup_almost_full_percent(pct);
                    });
                    (Self::atom_etf("ok"), None)
                }
                _ => (Self::atom_etf("ok"), Some(self.atoms.intern("badarg"))),
            },
            CoreOsMonKind::Mem => match &request {
                EtfTerm::Atom(a) if a.as_str() == "get_system_memory_data" => {
                    (dreamvm_bif_io::os_mon::memsup_system_memory_data(), None)
                }
                EtfTerm::Atom(a) if a.as_str() == "get_memory_data" => {
                    let (node, creation) = local_node_atom(&self.atoms);
                    let worker = local_raw_word_to_erly_pid(self_pid, &node, creation)
                        .unwrap_or_else(|_| EtfPid::new(node, 0, 0, creation));
                    // memsup's third element is `{Pid, Bytes}` for the one
                    // process holding the most memory. This worker does not
                    // sample individual processes, and a VM-wide byte count is
                    // not one process's allocation, so it reports `undefined`.
                    (
                        dreamvm_bif_io::os_mon::memsup_memory_data_tuple(
                            None,
                            EtfTerm::Pid(worker),
                        ),
                        None,
                    )
                }
                EtfTerm::Atom(a) if a.as_str() == "get_os_wordsize" => {
                    (Self::uint_etf(u64::from(usize::BITS)), None)
                }
                EtfTerm::Atom(a) if a.as_str() == "get_check_interval" => {
                    let ms = dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        u64::try_from(&s.memsup_check_interval_ms()).unwrap_or(60_000)
                    });
                    (Self::uint_etf(ms), None)
                }
                EtfTerm::Atom(a) if a.as_str() == "get_helper_timeout" => {
                    let sec = dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        u64::try_from(&s.memsup_helper_timeout_seconds()).unwrap_or(30)
                    });
                    (Self::uint_etf(sec), None)
                }
                EtfTerm::Atom(a) if a.as_str() == "get_sysmem_high_watermark" => {
                    let pct = dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        s.sysmem_high_watermark_percent()
                    });
                    (Self::sint_etf(pct), None)
                }
                EtfTerm::Atom(a) if a.as_str() == "get_procmem_high_watermark" => {
                    let pct = dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        s.procmem_high_watermark_percent()
                    });
                    (Self::sint_etf(pct), None)
                }
                EtfTerm::Tuple(parts)
                    if parts.len() == 2
                        && matches!(&parts[0], EtfTerm::Atom(a) if a.as_str() == "set_check_interval") =>
                {
                    let Some(ms) = erly_etf::term_to_u64(&parts[1]).filter(|&v| v > 0) else {
                        return (Self::atom_etf("ok"), Some(self.atoms.intern("badarg")));
                    };
                    dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        s.set_memsup_check_interval_ms(ms.into());
                    });
                    (Self::atom_etf("ok"), None)
                }
                EtfTerm::Tuple(parts)
                    if parts.len() == 2
                        && matches!(&parts[0], EtfTerm::Atom(a) if a.as_str() == "set_helper_timeout") =>
                {
                    let Some(sec) = erly_etf::term_to_u64(&parts[1]).filter(|&v| v > 0) else {
                        return (Self::atom_etf("ok"), Some(self.atoms.intern("badarg")));
                    };
                    dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        s.set_memsup_helper_timeout_seconds(sec.into());
                    });
                    (Self::atom_etf("ok"), None)
                }
                EtfTerm::Tuple(parts)
                    if parts.len() == 2
                        && matches!(&parts[0], EtfTerm::Atom(a) if a.as_str() == "set_sysmem_high_watermark" || a.as_str() == "set_sys_hw") =>
                {
                    let Some(v) = Self::as_f64(&parts[1]).filter(|v| (0.0..=1.0).contains(v))
                    else {
                        return (Self::atom_etf("ok"), Some(self.atoms.intern("badarg")));
                    };
                    dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        s.set_sysmem_high_watermark(v);
                    });
                    (Self::atom_etf("ok"), None)
                }
                EtfTerm::Tuple(parts)
                    if parts.len() == 2
                        && matches!(&parts[0], EtfTerm::Atom(a) if a.as_str() == "set_procmem_high_watermark" || a.as_str() == "set_pid_hw") =>
                {
                    let Some(v) = Self::as_f64(&parts[1]).filter(|v| (0.0..=1.0).contains(v))
                    else {
                        return (Self::atom_etf("ok"), Some(self.atoms.intern("badarg")));
                    };
                    dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        s.set_procmem_high_watermark(v);
                    });
                    (Self::atom_etf("ok"), None)
                }
                _ => (Self::atom_etf("ok"), Some(self.atoms.intern("badarg"))),
            },
        }
    }
}

#[cfg(feature = "os-mon")]
fn extract_gen_reply_alias_ref(read: &TurnRead<'_, '_>, raw_tag: RawWord) -> Option<u64> {
    let read_ref = |w: RawWord| -> Option<u64> {
        if w.tag() != TAG_BOXED {
            return None;
        }
        let s = read.space_slice(w.0);
        let i = w.ptr_index();
        dreamvm_core_word::decode_vm_local_ref_id(s.get(i)?.0, s.get(i + 1)?.0)
    };
    if let Some(id) = read_ref(raw_tag) {
        return Some(id);
    }
    if raw_tag.tag() == TAG_CONS {
        let s = read.space_slice(raw_tag.0);
        let i = raw_tag.ptr_index();
        let head = *s.get(i)?;
        let tail = *s.get(i + 1)?;
        if let Some(id) = read_ref(tail) {
            return Some(id);
        }
        if head.tag() == TAG_CONS {
            let hs = read.space_slice(head.0);
            let hi = head.ptr_index();
            let inner_tail = *hs.get(hi + 1)?;
            if let Some(id) = read_ref(inner_tail) {
                return Some(id);
            }
        }
    }
    None
}

/// The pid and monitor in a process monitor's `{'DOWN', Ref, process, Pid, Reason}`.
#[cfg(feature = "os-mon")]
fn process_down(heap: &RegionOwner, msg: RawWord) -> Option<(RawWord, u64)> {
    if msg.tag() != TAG_TUPLE {
        return None;
    }
    let (reference, pid) = heap
        .with_turn_read(msg, |read, _| {
            let s = read.space_slice(msg.0);
            let idx = msg.ptr_index();
            (RawWord::header_payload(s.get(idx)?.0) == 5
                && *s.get(idx + 1)? == RawWord::atom(dreamvm_core_word::ATOM_DOWN)
                && *s.get(idx + 3)? == RawWord::atom(dreamvm_core_word::ATOM_PROCESS))
            .then_some((*s.get(idx + 2)?, *s.get(idx + 4)?))
        })
        .flatten()?;
    Some((pid, dreamvm_core_actor::read_local_ref_id(heap, reference)?))
}

#[cfg(feature = "os-mon")]
impl dreamvm_core_actor::homes::ServiceHomeObj for CoreOsMonService {
    fn step_message(
        &mut self,
        self_pid: RawWord,
        msg: RawWord,
        atom_gen_call: u32,
        _atom_gen_cast: u32,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> dreamvm_core_actor::homes::ServiceTurnStep {
        use dreamvm_core_actor::homes::ServiceTurnStep;

        if let Some((client, monitor_ref)) = process_down(heap, msg) {
            self.forget_monitor(client, monitor_ref);
            return ServiceTurnStep::YieldMore;
        }
        #[cfg(target_vendor = "apple")]
        if self.kind == CoreOsMonKind::Disk && msg == self.disk_ready_atom() {
            self.finish_disk_work(self_pid, heap, outbound, alias_outbound);
            return ServiceTurnStep::YieldMore;
        }
        if self.kind == CoreOsMonKind::Disk && msg == RawWord::atom(self.atoms.intern("timeout")) {
            self.start_disk_check(self_pid);
            return ServiceTurnStep::YieldMore;
        }
        let atom_system = self.atoms.intern("system");
        let parsed = heap.with_turn_read(msg, |read, bw| {
            if msg.tag() != TAG_TUPLE {
                return None;
            }
            let s = read.space_slice(msg.0);
            let idx = msg.ptr_index();
            let hdr = s.get(idx)?.0;
            if RawWord::header_payload(hdr) != 3 {
                return None;
            }
            let tag_atom = s.get(idx + 1)?.as_atom()?;
            if tag_atom != atom_gen_call && tag_atom != atom_system {
                return None;
            }
            // `From` is exactly `{Client, Tag}` and the reply goes to a pid.
            let from_bw = read.tuple_element_1based(bw, 2)?;
            let from = from_bw.raw();
            if from.tag() != TAG_TUPLE
                || RawWord::header_payload(read.space_slice(from.0).get(from.ptr_index())?.0) != 2
            {
                return None;
            }
            let client_bw = read.tuple_element_1based(from_bw, 1)?;
            client_bw.raw().as_pid()?;
            let tag_bw = read.tuple_element_1based(from_bw, 2)?;
            let req_bw = read.tuple_element_1based(bw, 3)?;
            let alias_ref = extract_gen_reply_alias_ref(read, tag_bw.raw());
            let req_etf = raw_word_to_etf_with_code(read, &self.atoms, None, req_bw.raw());
            Some((
                tag_atom == atom_system,
                client_bw.raw(),
                tag_bw.raw(),
                alias_ref,
                req_etf,
            ))
        });

        let Some(Some((is_system, client_pid, raw_tag_w, alias_ref, req_etf))) = parsed else {
            return ServiceTurnStep::YieldMore;
        };

        let reply_to = OsMonReplyTo {
            client: client_pid,
            tag: DetachedTerm::from_owner(heap, raw_tag_w),
            alias_ref,
        };
        #[cfg(target_vendor = "apple")]
        if !is_system && self.kind == CoreOsMonKind::Disk {
            let path = match &req_etf {
                EtfTerm::Atom(a) if a.as_str() == "get_disk_info" => Some(Ok(None)),
                EtfTerm::Tuple(parts)
                    if parts.len() == 2
                        && matches!(&parts[0], EtfTerm::Atom(a) if a.as_str() == "get_disk_info") =>
                {
                    Some(
                        erly_etf::decode_string(&parts[1])
                            .map(|path| (!path.is_empty()).then_some(path)),
                    )
                }
                _ => None,
            };
            match path {
                Some(Ok(path)) => {
                    self.start_disk_work(self_pid, Some((reply_to, path)));
                    return ServiceTurnStep::YieldMore;
                }
                Some(Err(_)) => {
                    reply_to.send(
                        &Self::atom_etf("ok"),
                        &self.atoms,
                        heap,
                        outbound,
                        alias_outbound,
                    );
                    return ServiceTurnStep::stop_atom(self.atoms.intern("badarg"));
                }
                None => {}
            }
        }
        let (reply_etf, stop_reason) = if is_system {
            let (reply, stop) = self.system_reply(self_pid, &req_etf);
            (reply, stop.map(WorkerStop::Term))
        } else {
            let (reply, stop) = self.handle_call(self_pid, client_pid, req_etf);
            (reply, stop.map(WorkerStop::Atom))
        };
        reply_to.send(&reply_etf, &self.atoms, heap, outbound, alias_outbound);

        match stop_reason {
            Some(WorkerStop::Atom(reason)) => ServiceTurnStep::stop_atom(reason),
            Some(WorkerStop::Term(reason)) => {
                let reason = etf_to_raw_word_on_owner(heap, &self.atoms, &reason);
                ServiceTurnStep::Stop {
                    reason: DetachedTerm::from_owner(heap, reason),
                }
            }
            None => ServiceTurnStep::YieldMore,
        }
    }

    fn has_pending_work(&self) -> bool {
        self.kind == CoreOsMonKind::Disk && !self.disk_check_started
    }

    /// `disksup`'s first check, as `init/1` queues it: before any request.
    fn step_pending(
        &mut self,
        self_pid: RawWord,
        _heap: &mut RegionOwner,
        _outbound: &mut Vec<(RawWord, DetachedTerm)>,
        _alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> Option<dreamvm_core_actor::homes::ServiceTurnStep> {
        if !self.has_pending_work() {
            return None;
        }
        self.start_disk_check(self_pid);
        Some(dreamvm_core_actor::homes::ServiceTurnStep::YieldMore)
    }

    fn accepts_message(&self, heap: &RegionOwner, msg: RawWord) -> bool {
        #[cfg(target_vendor = "apple")]
        let available = if self.disk_work.is_some() {
            !self.suspended && msg == self.disk_ready_atom()
        } else {
            !self.suspended
        };
        #[cfg(not(target_vendor = "apple"))]
        let available = !self.suspended;
        available
            || dreamvm_core_actor::is_sys_or_parent_exit_word(
                heap,
                msg,
                None,
                self.atoms.intern("system"),
                self.atoms.intern("EXIT"),
            )
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "jit")]
    use std::sync::Mutex;

    use super::*;
    use erly_symbols::Ref as EtfRef;

    /// `port_info` counters keep their 64 bits: a count past the 32-bit range
    /// is a bignum, and one that fits a small integer is small.
    #[cfg(feature = "ports")]
    #[test]
    fn port_counters_keep_their_64_bits() {
        let cs = CodeServer::new();
        let atoms = AtomTable::with_bootstrap();
        let lits = cs.global_literals();
        let word = |count: u64| {
            let mut owner = RegionOwner::with_literals(64, 8, lits.clone());
            let det = etf_to_detached(&atoms, &lits, &port_counter_etf(count));
            let word = det.materialize_into(&mut owner);
            let small = word.as_small();
            let back = detached_to_etf_with_code(
                &DetachedTerm::from_owner(&mut owner, word),
                &atoms,
                &lits,
                None,
            );
            (small, back)
        };
        assert_eq!(word(7), (Some(7), EtfTerm::SmallInteger(7)));
        assert_eq!(word(1 << 40).0, Some(1 << 40));
        assert_eq!(word(1 << 60).0, None, "2^60 is past the 61-bit small range");
        let (_, wide) = word(1 << 60);
        assert_eq!(wide, port_counter_etf(1 << 60));
        let (_, widest) = word(u64::MAX);
        assert_eq!(widest, port_counter_etf(u64::MAX));
    }

    /// Host references cross into VM terms and back unchanged, so no two
    /// distinct references can become the same VM reference: the third number's
    /// high bits, a first number past OTP's local range, a fourth number, and
    /// another node all survive. A short local reference reads as zero-filled,
    /// as OTP's decoder reads it.
    #[test]
    fn host_references_round_trip_through_vm_terms_exactly() {
        let cs = CodeServer::new();
        let atoms = AtomTable::with_bootstrap();
        atoms.attach_node_table(Arc::clone(&cs.nodes));
        let lits = cs.global_literals();
        let reference = |node: &'static str, creation: u32, ids: &[u32]| {
            EtfTerm::Reference(EtfRef::new(Atom::known(node), creation, ids).expect("ref"))
        };
        let round_trip = |term: &EtfTerm| {
            detached_to_etf_with_code(&etf_to_detached(&atoms, &lits, term), &atoms, &lits, None)
        };
        for term in [
            reference("nonode@nohost", 0, &[1, 0, 0]),
            reference("nonode@nohost", 0, &[1, 0, 16_384]),
            reference("nonode@nohost", 0, &[4096, 16_385, 0]),
            reference("nonode@nohost", 0, &[4096, 16_385, 16_384]),
            reference("nonode@nohost", 0, &[1 << 18, 0, 0]),
            reference("nonode@nohost", 0, &[1, 2, 3, 4]),
            reference("nonode@nohost", 0, &[1, 2, 3, 0]),
            reference("peer@host", 3, &[1, 0, 0]),
        ] {
            assert_eq!(round_trip(&term), term);
        }
        assert_eq!(
            round_trip(&reference("nonode@nohost", 0, &[7])),
            reference("nonode@nohost", 0, &[7, 0, 0])
        );
    }

    /// On a named VM, a reference naming that node and creation imports as a
    /// local reference term and a local reference term exports with that
    /// identity, while a `nonode@nohost` reference stays foreign.
    #[test]
    fn named_vm_references_carry_its_node_identity() {
        let cs = CodeServer::new();
        let atoms = AtomTable::with_bootstrap();
        atoms.attach_node_table(Arc::clone(&cs.nodes));
        cs.set_local_vm_identity(dreamvm_core_heap::etf_wire::VmIdentity::new(
            &atoms, "vm@host", 7,
        ));
        let lits = cs.global_literals();
        let reference = |node: &'static str, creation: u32, ids: &[u32]| {
            EtfTerm::Reference(EtfRef::new(Atom::known(node), creation, ids).expect("ref"))
        };
        let subtag = |term: &EtfTerm| {
            let mut owner = RegionOwner::with_literals(256, 64, lits.clone());
            let w = etf_to_raw_word_in_fresh_owner(&mut owner, &atoms, None, term);
            owner
                .with_turn_read(w, |read, _| {
                    HeaderWord(read.space_slice(w.0)[w.ptr_index()].0).subtag_raw()
                })
                .expect("turn read")
        };
        let round_trip = |term: &EtfTerm| {
            detached_to_etf_with_code(&etf_to_detached(&atoms, &lits, term), &atoms, &lits, None)
        };

        let own = reference("vm@host", 7, &[5, 0, 16_384]);
        assert_eq!(
            subtag(&own),
            HDR_LOCAL_REF,
            "this node's reference is local"
        );
        assert_eq!(
            round_trip(&own),
            own,
            "a local reference exports as vm@host/7"
        );

        let unnamed = reference("nonode@nohost", 0, &[5, 0, 16_384]);
        assert_eq!(
            subtag(&unnamed),
            HDR_EXTERNAL_ID,
            "another identity stays foreign"
        );
        assert_eq!(round_trip(&unnamed), unnamed);
    }

    /// On a named VM, a pid or port naming that node and creation imports as
    /// this VM's immediate and exports with that identity, while one naming
    /// any other node or creation stays foreign, so equal numbers on two
    /// nodes never become the same VM term. A fun's creator pid crosses the
    /// same way.
    #[test]
    fn named_vm_pids_and_ports_carry_its_node_identity() {
        let cs = CodeServer::new();
        let atoms = AtomTable::with_bootstrap();
        atoms.attach_node_table(Arc::clone(&cs.nodes));
        cs.set_local_vm_identity(dreamvm_core_heap::etf_wire::VmIdentity::new(
            &atoms, "vm@host", 7,
        ));
        let lits = cs.global_literals();
        let import = |term: &EtfTerm| {
            let mut owner = RegionOwner::with_literals(256, 64, lits.clone());
            let w = etf_to_raw_word_in_fresh_owner(&mut owner, &atoms, None, term);
            let foreign = w.tag() == TAG_BOXED
                && owner
                    .with_turn_read(w, |read, _| {
                        HeaderWord(read.space_slice(w.0)[w.ptr_index()].0).subtag_raw()
                    })
                    .expect("turn read")
                    == HDR_EXTERNAL_ID;
            (w.as_pid().is_some() || w.as_port().is_some(), foreign)
        };
        let round_trip = |term: &EtfTerm| {
            detached_to_etf_with_code(&etf_to_detached(&atoms, &lits, term), &atoms, &lits, None)
        };
        let pid = |node: &'static str, creation: u32| {
            EtfTerm::Pid(EtfPid::new(Atom::known(node), 5, 3 << 14 | 2, creation))
        };
        let port = |node: &'static str, creation: u32| {
            EtfTerm::Port(erly_symbols::Port::new(
                Atom::known(node),
                2 << 32 | 5,
                creation,
            ))
        };

        for own in [pid("vm@host", 7), port("vm@host", 7)] {
            assert_eq!(import(&own), (true, false), "{own:?} is local");
            assert_eq!(
                round_trip(&own),
                own,
                "a local identity exports as vm@host/7"
            );
        }
        for other in [
            pid("nonode@nohost", 0),
            pid("vm@host", 8),
            pid("peer@host", 7),
            port("nonode@nohost", 0),
            port("vm@host", 8),
            port("peer@host", 7),
        ] {
            assert_eq!(import(&other), (false, true), "{other:?} stays foreign");
            assert_eq!(round_trip(&other), other);
        }

        // A fun's creator pid crosses as a standalone pid does.
        for (node, creation) in [("vm@host", 7), ("peer@host", 9)] {
            let creator = EtfPid::new(Atom::known(node), 5, 3 << 14 | 2, creation);
            let fun = EtfTerm::new_fun(NewFun {
                size: 0,
                arity: 1,
                uniq: [7; 16],
                index: 2,
                module: Atom::known("m"),
                old_index: 2,
                old_uniq: 3,
                pid: creator.clone(),
                free_vars: vec![EtfTerm::SmallInteger(1)],
            });
            let back = round_trip(&fun);
            let EtfTerm::NewFun(back) = &back else {
                panic!("a fun reads back as a fun");
            };
            assert_eq!(back.pid, creator, "the creator keeps {node}/{creation}");
        }
    }

    fn otp_code_path() -> CodePath {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP required");
        otp.require_canonical_beam().expect("canonical C BEAM");
        let mut dirs = Vec::new();
        for app in [
            "erts",
            "kernel",
            "stdlib",
            "compiler",
            "crypto",
            "syntax_tools",
        ] {
            if let Ok(ebin) = otp.app_ebin(app) {
                dirs.push(ebin);
            }
        }
        CodePath::from_dirs(dirs)
    }

    #[cfg(feature = "jit")]
    /// Boots `vm` through OTP's `init:boot/1` with `erl`'s leading flags, the
    /// `no_dot_erlang` boot script, `-noshell`, and `args`, then runs it to its halt.
    fn boot_erl_until_halt(vm: &mut VmIsolate, otp_root: &Path, args: &[String]) -> Option<i32> {
        let root = otp_root.to_string_lossy().into_owned();
        let bindir = otp_root
            .join(format!("erts-{}", crate::config_pins::PINNED_ERTS_VERSION))
            .join("bin");
        let mut boot_args = vec![
            "-root".to_owned(),
            root.clone(),
            "-bindir".to_owned(),
            bindir.to_string_lossy().into_owned(),
            "-progname".to_owned(),
            "erl".to_owned(),
            "-boot".to_owned(),
            format!("{root}/bin/no_dot_erlang"),
            "-noshell".to_owned(),
        ];
        boot_args.extend_from_slice(args);
        let boot_args: Vec<InitArg> = boot_args.into_iter().map(Into::into).collect();
        vm.set_init_args(vec![("root".to_owned(), vec![vec![root]])], Vec::new());
        vm.boot_through_init(&boot_args).expect("boot through init");
        vm.park_daemon_until_halt_or_stop(&core::sync::atomic::AtomicBool::new(false))
            .expect("run to halt")
    }

    #[cfg(feature = "jit")]
    #[test]
    fn code_get_mode_reports_embedded_after_otp_boot() {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP required");
        let mut vm = VmIsolate::new();
        vm.configure_code_path(otp_code_path());
        let halted = boot_erl_until_halt(
            &mut vm,
            otp.root(),
            &[
                "-mode".to_owned(),
                "embedded".to_owned(),
                "-eval".to_owned(),
                "halt(case code:get_mode() of embedded -> 0; interactive -> 1 end).".to_owned(),
            ],
        );
        assert_eq!(halted, Some(0));
    }

    #[cfg(feature = "jit")]
    /// `erl -s elixir start_cli -extra -e Code`, as the `elixir` script runs it.
    fn elixir_cli_args(
        elixir: &dreamvm_test_toolchain::ElixirInstallation,
        code: &str,
    ) -> Vec<String> {
        let ebins = elixir.ebin_dirs().expect("elixir ebin dirs");
        let lib = ebins
            .first()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .expect("elixir lib dir")
            .to_string_lossy()
            .into_owned();
        let mut args = vec!["-elixir_root".to_owned(), lib, "-pa".to_owned()];
        args.extend(ebins.iter().map(|p| p.to_string_lossy().into_owned()));
        args.extend(
            ["-s", "elixir", "start_cli", "-extra", "-e", code]
                .into_iter()
                .map(str::to_owned),
        );
        args
    }

    #[cfg(feature = "jit")]
    #[test]
    fn boot_starts_init_as_a_normal_priority_system_process() {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP required");
        otp.require_canonical_beam().expect("canonical C BEAM");
        let mut vm = VmIsolate::new();
        vm.configure_code_path(otp_code_path());
        let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
        let sink = Arc::clone(&captured);
        vm.set_host_writer(Arc::new(move |_is_stderr, bytes| {
            sink.lock().unwrap().extend_from_slice(bytes);
            Ok(())
        }));
        // Stock OTP 29.1.2: `erl_init.c` starts `erl_init:start/2` with its
        // system-process constructor at normal priority.
        let halted = boot_erl_until_halt(
            &mut vm,
            otp.root(),
            &[
                "-eval".to_owned(),
                "Init = whereis(init), \
                 io:format(\"~p ~p~n\", [erts_internal:is_system_process(Init), \
                                         process_info(Init, priority)]), \
                 halt(0)"
                    .to_owned(),
            ],
        );
        let text = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
        assert_eq!(halted, Some(0), "output={text}");
        assert_eq!(text, "true {priority,normal}\n");
    }

    #[cfg(feature = "jit")]
    #[test]
    fn core_vm_evals_otp29_expressions_and_io_across_interp_and_jit() {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP required");
        otp.require_canonical_beam().expect("canonical C BEAM");
        for use_jit in [false, true] {
            let mut vm = VmIsolate::new();
            vm.configure_code_path(otp_code_path());
            if use_jit {
                let engine =
                    dreamvm_core_jit::SharedJitEngine::new(false).expect("SharedJitEngine");
                vm.set_jit_backend(Some(Box::new(TestSharedCraneliftJit { engine })));
            }
            let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
            let sink = Arc::clone(&captured);
            vm.set_host_writer(Arc::new(move |_is_stderr, bytes| {
                sink.lock().unwrap().extend_from_slice(bytes);
                Ok(())
            }));

            let halted = boot_erl_until_halt(
                &mut vm,
                otp.root(),
                &[
                    "-eval".to_owned(),
                    "S = lists:sum(lists:seq(1, 20)), io:format(\"sum=~p~n\", [S]), halt(0)"
                        .to_owned(),
                ],
            );
            let text = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
            assert_eq!(halted, Some(0), "output={text}");
            assert_eq!(text, "sum=210\n", "mismatch with use_jit={use_jit}");
            assert!(vm.memory_snapshot().total_bytes() > 0);
        }
    }

    #[cfg(feature = "jit")]
    #[test]
    fn core_vm_boots_elixir_1_20_3_and_compiles_defmodule_across_interp_and_jit() {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP required");
        otp.require_canonical_beam().expect("canonical C BEAM");
        let elixir = dreamvm_test_toolchain::ElixirInstallation::discover()
            .expect("pinned Elixir 1.20.3 required");
        let mut dirs = elixir.ebin_dirs().expect("elixir ebin dirs");
        dirs.extend(otp_code_path().get_path().iter().cloned());

        let code_expr = "defmodule Wave4Mod do \
                           def sq(x), do: x * x; \
                           def fib(0), do: 0; \
                           def fib(1), do: 1; \
                           def fib(n), do: fib(n - 1) + fib(n - 2) \
                         end; \
                         vals = Enum.map(1..10, &Wave4Mod.sq/1); \
                         t = Task.async(fn -> Enum.sum(vals) + Wave4Mod.fib(18) end); \
                         IO.puts(\"elixir=#{Task.await(t)}\")";

        for use_jit in [false, true] {
            let mut vm = VmIsolate::with_config(VmIsolateConfig {
                max_turns: 100_000,
                ..VmIsolateConfig::default()
            });
            vm.configure_code_path(CodePath::from_dirs(dirs.clone()));
            let engine = dreamvm_core_jit::SharedJitEngine::new(false).expect("SharedJitEngine");
            if use_jit {
                vm.set_jit_backend(Some(Box::new(TestSharedCraneliftJit {
                    engine: engine.clone(),
                })));
            }
            let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
            let sink = Arc::clone(&captured);
            vm.set_host_writer(Arc::new(move |_is_stderr, bytes| {
                sink.lock().unwrap().extend_from_slice(bytes);
                Ok(())
            }));

            let halted =
                boot_erl_until_halt(&mut vm, otp.root(), &elixir_cli_args(&elixir, code_expr));
            let text = String::from_utf8_lossy(&captured.lock().unwrap()).into_owned();
            assert_eq!(halted, Some(0), "use_jit={use_jit}, output={text}");
            assert_eq!(text, "elixir=2969\n", "use_jit={use_jit}");
            if use_jit {
                assert!(
                    engine.compiled_module_count() > 0,
                    "Cranelift tiered JIT must compile hot Elixir/OTP modules"
                );
            }
        }
    }

    #[cfg(feature = "jit")]
    struct TestSharedCraneliftJit {
        engine: dreamvm_core_jit::SharedJitEngine,
    }

    #[cfg(feature = "jit")]
    impl CoreJitBackend for TestSharedCraneliftJit {
        fn run_cluster_until_quiescent(
            &mut self,
            cluster: &mut SimCluster,
            reduction_budget: u32,
            max_turns: usize,
        ) -> Result<usize, String> {
            self.engine
                .run_sim_cluster_tiered_until_quiescent(cluster, reduction_budget, max_turns)
                .map_err(|e| e.to_string())
        }

        fn park_cluster_until_halt_or_stop(
            &mut self,
            cluster: &mut SimCluster,
            reduction_budget: u32,
            stop_flag: &core::sync::atomic::AtomicBool,
        ) -> Result<Option<i32>, String> {
            Ok(self.engine.park_sim_cluster_until_halt_or_stop(
                cluster,
                reduction_budget,
                stop_flag,
            ))
        }

        fn multi_pool_beam_factory(
            &self,
            reduction_budget: u32,
        ) -> Option<dreamvm_core_exec::cluster::CustomBeamFactory> {
            Some(self.engine.custom_beam_factory(reduction_budget))
        }
    }

    #[cfg(all(feature = "jit", feature = "fs"))]
    #[test]
    fn warm_code_intercepts_follow_generation_and_sandbox_changes() {
        use dreamvm_core_code::{AllowedModules, SandboxPolicy};
        use dreamvm_core_exec::beam_ops::BeamExecResult;
        use dreamvm_core_jit::JitEngine;
        use dreamvm_test_toolchain::{OtpInstallation, output_bounded};

        let otp = OtpInstallation::discover().expect("pinned OTP");
        otp.require_canonical_beam().expect("canonical OTP");
        let scratch = tempfile::tempdir().unwrap();
        let erlc = otp.executable("erlc").unwrap();
        let compile = |name, source| {
            let path = scratch.path().join(format!("{name}.erl"));
            std::fs::write(&path, source).unwrap();
            let out = output_bounded(
                std::process::Command::new(&erlc)
                    .arg("-o")
                    .arg(scratch.path())
                    .arg(path),
                std::time::Duration::from_secs(3),
            );
            assert!(out.status.success(), "{out:?}");
        };
        compile(
            "file",
            "-module(file). -export([get_cwd/0]). get_cwd() -> beam.",
        );
        compile(
            "prim_file",
            "-module(prim_file). -export([open/2]). open(_, _) -> beam.",
        );
        compile(
            "code",
            "-module(code). -export([all_loaded/0]). all_loaded() -> [{prim_file, beam}].",
        );
        compile(
            "warm_code_probe",
            r#"
-module(warm_code_probe).
-export([io/0, visible/0]).
io() ->
    case {file:get_cwd(), prim_file:open("", [read])} of
        {beam, beam} -> beam;
        {{ok, _}, {error, enoent}} -> host
    end.
visible() -> lists:keymember(prim_file, 1, code:all_loaded()).
"#,
        );

        let atom = |name| EtfTerm::Atom(Atom::known(name));
        let yes = atom("true");
        for use_jit in [false, true] {
            let mut vm = VmIsolate::new();
            for name in ["file", "prim_file", "code", "warm_code_probe"] {
                vm.load_file(scratch.path().join(format!("{name}.beam")))
                    .unwrap();
            }
            let cs = vm.code_server();
            cs.arm_boot_handoff();
            assert!(cs.hand_off_autoload());
            let mut jit = use_jit.then(|| JitEngine::new(false).unwrap());
            let mut probe = |vm: &mut VmIsolate, fun, result: &'static str| {
                if let Some(jit) = &mut jit {
                    let (out, stats) = jit
                        .execute_beam_mfa_with_stats(
                            &vm.code_server(),
                            vm.atoms(),
                            "warm_code_probe",
                            fun,
                            &[],
                            128,
                            0,
                        )
                        .unwrap();
                    assert!(
                        stats.native_turns > 0,
                        "{fun} returned {result} in the interpreter"
                    );
                    assert!(
                        matches!(out, Some(BeamExecResult::Ok { value, .. })
                        if value == RawWord::atom(vm.atoms().intern(result))),
                        "{fun}: {out:?}"
                    );
                } else {
                    assert_eq!(
                        vm.run_scheduled_etf("warm_code_probe", fun, &[]).unwrap(),
                        ExecOutcome::Value(atom(result))
                    );
                }
            };
            probe(&mut vm, "io", "beam");
            probe(&mut vm, "visible", "true");
            for name in ["file", "prim_file"] {
                assert_eq!(
                    vm.run_scheduled_etf("erlang", "delete_module", &[atom(name)])
                        .unwrap(),
                    ExecOutcome::Value(yes.clone())
                );
            }
            probe(&mut vm, "io", "host");
            for name in ["file", "prim_file"] {
                assert!(vm.sim_cluster_mut().unwrap().soft_purge(name));
                vm.load_file(scratch.path().join(format!("{name}.beam")))
                    .unwrap();
            }
            probe(&mut vm, "io", "beam");
            let policy = SandboxPolicy {
                allowed_modules: AllowedModules::DenyList(
                    ["prim_file".to_owned()].into_iter().collect(),
                ),
                ..SandboxPolicy::trusted_node()
            };
            let cs = vm.code_server();
            let caller = cs.get_active(vm.atoms().intern("warm_code_probe")).unwrap();
            let ext = caller
                .ext_calls
                .iter()
                .find(|ext| ext.fun_atom == vm.atoms().intern("all_loaded"))
                .unwrap();
            assert_eq!(
                caller.bif_ics[ext.bif_ic_idx as usize].raw_state(),
                dreamvm_core_code::BIF_IC_NOT_FOUND
            );
            vm.sim_cluster_mut().unwrap().mutate_code_server(|cs| {
                cs.set_sandbox_policy_mut(policy);
            });
            probe(&mut vm, "visible", "false");
        }
    }

    #[cfg(feature = "jit")]
    #[test]
    fn core_vm_multi_os_thread_pool_runs_parallel_actors_and_elixir_jit() {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP required");
        otp.require_canonical_beam().expect("canonical C BEAM");
        let elixir = dreamvm_test_toolchain::ElixirInstallation::discover()
            .expect("pinned Elixir 1.20.3 required");
        let mut dirs = elixir.ebin_dirs().expect("elixir ebin dirs");
        for app in [
            "erts",
            "kernel",
            "stdlib",
            "compiler",
            "crypto",
            "syntax_tools",
        ] {
            if let Ok(ebin) = otp.app_ebin(app) {
                dirs.push(ebin);
            }
        }
        let mut vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 4,
            multi_threaded: true,
            ..VmIsolateConfig::default()
        });
        vm.configure_code_path(CodePath::from_dirs(dirs));
        let shared_jit = dreamvm_core_jit::SharedJitEngine::new(false).expect("SharedJitEngine");
        vm.set_jit_backend(Some(Box::new(TestSharedCraneliftJit {
            engine: shared_jit.clone(),
        })));

        let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
        let sink = Arc::clone(&captured);
        vm.set_host_writer(Arc::new(move |_is_stderr, bytes| {
            sink.lock().unwrap().extend_from_slice(bytes);
            Ok(())
        }));

        let code_expr = "defmodule MultiPar do \
                           def fib(0), do: 0; \
                           def fib(1), do: 1; \
                           def fib(n), do: fib(n - 1) + fib(n - 2) \
                         end; \
                         tasks = for i <- 1..16, do: Task.async(fn -> MultiPar.fib(18) + i end); \
                         total = tasks |> Enum.map(&Task.await/1) |> Enum.sum(); \
                         scheds = :erlang.system_info(:schedulers_online); \
                         IO.puts(\"multi=#{total}:#{scheds}\")";
        let halted = boot_erl_until_halt(&mut vm, otp.root(), &elixir_cli_args(&elixir, code_expr));
        let text = String::from_utf8_lossy(&captured.lock().unwrap()).into_owned();
        assert_eq!(halted, Some(0), "output={text}");
        // fib(18) = 2584; 16 * 2584 + sum(1..16) = 41344 + 136 = 41480
        assert_eq!(text, "multi=41480:4\n");
        assert!(
            shared_jit.compiled_module_count() > 0,
            "SharedJitEngine must compile hot modules across 4 OS threads"
        );
    }

    #[cfg(feature = "jit")]
    #[test]
    fn core_vm_boot_noshell_io_format_jit() {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP required");
        otp.require_canonical_beam().expect("canonical C BEAM");

        let mut vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 1,
            multi_threaded: false,
            max_turns: 20_000,
            unicode_stdio: true,
            seed: 0xC0DE_2905_2026,
            ..VmIsolateConfig::default()
        });
        vm.enable_real_time_clock();
        vm.configure_code_path(otp_code_path());
        let shared_jit = dreamvm_core_jit::SharedJitEngine::new(false).expect("SharedJitEngine");
        vm.set_jit_backend(Some(Box::new(TestSharedCraneliftJit {
            engine: shared_jit,
        })));

        let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
        let sink = Arc::clone(&captured);
        vm.set_host_writer(Arc::new(move |_is_stderr, bytes| {
            sink.lock().unwrap().extend_from_slice(bytes);
            Ok(())
        }));

        let halted = boot_erl_until_halt(
            &mut vm,
            otp.root(),
            &[
                "-eval".to_owned(),
                "io:format(\"apps=~p~n\", [[A || {A,_,_} <- application:which_applications()]]), halt(0)."
                    .to_owned(),
            ],
        );
        let text = String::from_utf8_lossy(&captured.lock().unwrap()).into_owned();
        assert_eq!(halted, Some(0), "output={text}");
        assert_eq!(text, "apps=[stdlib,kernel]\n");
    }

    /// OTP's preloaded modules are resident before any BEAM code runs, as with the
    /// emulator's `erts/preloaded/ebin`, rather than waiting for a first caller to
    /// trap on autoload.
    #[test]
    fn boot_support_preloads_every_otp_preloaded_module() {
        let mut vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 1,
            ..VmIsolateConfig::default()
        });
        vm.configure_code_path(otp_code_path());
        vm.preload_boot_support_modules()
            .expect("boot support modules load");
        let cs = vm.code_server();
        let missing: Vec<&str> = dreamvm_core_code::OTP_PRELOADED_MODULES
            .iter()
            .copied()
            .filter(|name| cs.active_id_of(vm.atoms().intern(name)).is_none())
            .collect();
        assert!(missing.is_empty(), "not preloaded: {missing:?}");
    }

    #[test]
    fn bounded_entry_enforces_reduction_and_idle_limits_and_records_initial_call() {
        let Ok(otp) = dreamvm_test_toolchain::OtpInstallation::discover() else {
            return;
        };
        let erlc = otp.executable("erlc").expect("pinned erlc");
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("bounded_vm_probe.erl");
        std::fs::write(
            &src,
            "\
-module(bounded_vm_probe).
-export([sum/1, self_ic/2, spin/0, bare_wait/0, distant_timer/0, short_timer/0]).
sum(0) -> 0;
sum(N) -> N + sum(N - 1).
self_ic(_A, _B) -> erlang:process_info(self(), initial_call).
spin() -> spin().
bare_wait() -> receive never -> ok end.
distant_timer() -> receive never -> ok after 60000 -> timeout end.
short_timer() -> receive never -> ok after 5 -> 7 end.
",
        )
        .expect("write probe source");
        let status = std::process::Command::new(&erlc)
            .arg("-o")
            .arg(dir.path())
            .arg(&src)
            .stdin(std::process::Stdio::null())
            .status()
            .expect("compile bounded_vm_probe");
        assert!(status.success(), "erlc failed");

        let mut vm = VmIsolate::new();
        vm.load_file(dir.path().join("bounded_vm_probe.beam"))
            .expect("load bounded_vm_probe");

        let roomy = EntryBudget {
            max_reductions: 500_000,
            max_idle: std::time::Duration::from_millis(100),
        };
        let args = [EtfTerm::SmallInteger(20)];
        let unbounded = vm
            .run_scheduled_etf("bounded_vm_probe", "sum", &args)
            .expect("unbounded sum");
        let bounded = vm
            .run_scheduled_etf_bounded("bounded_vm_probe", "sum", &args, roomy)
            .expect("bounded sum");
        assert_eq!(bounded, unbounded);
        assert_eq!(bounded, ExecOutcome::Value(EtfTerm::SmallInteger(210)));

        let ic = vm
            .run_scheduled_etf_bounded(
                "bounded_vm_probe",
                "self_ic",
                &[EtfTerm::SmallInteger(1), EtfTerm::SmallInteger(2)],
                roomy,
            )
            .expect("self_ic");
        assert_eq!(
            ic,
            ExecOutcome::Value(EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("initial_call")),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(Atom::known("bounded_vm_probe")),
                    EtfTerm::Atom(Atom::known("self_ic")),
                    EtfTerm::SmallInteger(2),
                ]),
            ]))
        );

        let tight_reds = EntryBudget {
            max_reductions: 20_000,
            max_idle: std::time::Duration::from_secs(1),
        };
        let looping = vm.run_scheduled_etf_bounded("bounded_vm_probe", "spin", &[], tight_reds);
        assert!(
            matches!(looping, Err(BoundedRunError::ReductionLimit { used }) if used > 20_000),
            "expected ReductionLimit, got {looping:?}"
        );

        let tight_idle = EntryBudget {
            max_reductions: 500_000,
            max_idle: std::time::Duration::from_millis(25),
        };
        let bare = vm.run_scheduled_etf_bounded("bounded_vm_probe", "bare_wait", &[], tight_idle);
        assert!(
            matches!(bare, Err(BoundedRunError::IdleLimit)),
            "expected IdleLimit on bare receive, got {bare:?}"
        );

        let t0 = std::time::Instant::now();
        let distant =
            vm.run_scheduled_etf_bounded("bounded_vm_probe", "distant_timer", &[], tight_idle);
        assert!(
            matches!(distant, Err(BoundedRunError::IdleLimit)),
            "expected IdleLimit on distant timer, got {distant:?}"
        );
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(500),
            "distant timer should fail without sleeping"
        );

        let short = vm
            .run_scheduled_etf_bounded("bounded_vm_probe", "short_timer", &[], roomy)
            .expect("short timer fits in roomy idle budget");
        assert_eq!(short, ExecOutcome::Value(EtfTerm::SmallInteger(7)));

        let mut mt_vm = VmIsolate::with_config(VmIsolateConfig {
            multi_threaded: true,
            schedulers: 2,
            ..VmIsolateConfig::default()
        });
        mt_vm
            .load_file(dir.path().join("bounded_vm_probe.beam"))
            .expect("load bounded_vm_probe into multi-scheduler VmIsolate");
        let mt_spin = mt_vm.run_scheduled_etf_bounded("bounded_vm_probe", "spin", &[], tight_reds);
        assert!(
            matches!(mt_spin, Err(BoundedRunError::ReductionLimit { used }) if used > 20_000),
            "expected Multi ReductionLimit, got {mt_spin:?}"
        );
        let mt_clean = mt_vm
            .run_scheduled_etf_bounded(
                "bounded_vm_probe",
                "sum",
                &[EtfTerm::SmallInteger(5)],
                EntryBudget {
                    max_reductions: 200,
                    max_idle: std::time::Duration::from_millis(100),
                },
            )
            .expect("killed Multi runner must not bleed reductions into next bounded run");
        assert_eq!(mt_clean, ExecOutcome::Value(EtfTerm::SmallInteger(15)));

        let mt_t0 = std::time::Instant::now();
        let mt_distant =
            mt_vm.run_scheduled_etf_bounded("bounded_vm_probe", "distant_timer", &[], tight_idle);
        assert!(
            matches!(mt_distant, Err(BoundedRunError::IdleLimit)),
            "expected Multi IdleLimit on distant receive-after timer, got {mt_distant:?}"
        );
        assert!(
            mt_t0.elapsed() < std::time::Duration::from_millis(500),
            "Multi distant timer should fail once the budget is spent, without waiting for it"
        );
    }

    /// Compiles the turn-limit probe module and returns the directory holding
    /// its `.beam`, or `None` when no pinned OTP is installed.
    fn compile_bounded_turns_probe() -> Option<tempfile::TempDir> {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().ok()?;
        let erlc = otp.executable("erlc").expect("pinned erlc");
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("bounded_turns_probe.erl");
        std::fs::write(
            &src,
            "-module(bounded_turns_probe).\n-export([spin/0, yields/1]).\n\
             spin() -> spin().\n\
             yields(0) -> done;\n\
             yields(N) -> erlang:yield(), yields(N - 1).\n",
        )
        .expect("write probe source");
        let status = std::process::Command::new(&erlc)
            .arg("-o")
            .arg(dir.path())
            .arg(&src)
            .stdin(std::process::Stdio::null())
            .status()
            .expect("compile bounded_turns_probe");
        assert!(status.success(), "erlc failed");
        Some(dir)
    }

    fn threaded_turns_probe_vm(dir: &tempfile::TempDir, max_turns: usize) -> VmIsolate {
        let mut vm = VmIsolate::with_config(VmIsolateConfig {
            multi_threaded: true,
            schedulers: 2,
            max_turns,
            ..VmIsolateConfig::default()
        });
        vm.load_file(dir.path().join("bounded_turns_probe.beam"))
            .expect("load bounded_turns_probe");
        vm
    }

    /// Reductions and idle time are effectively unlimited, so only the
    /// configured turn limit can end a call.
    fn unlimited_entry_budget() -> EntryBudget {
        EntryBudget {
            max_reductions: u64::MAX / 2,
            max_idle: std::time::Duration::from_secs(60),
        }
    }

    #[test]
    fn threaded_bounded_entry_stops_at_the_configured_turn_limit() {
        let Some(dir) = compile_bounded_turns_probe() else {
            return;
        };
        let mut vm = threaded_turns_probe_vm(&dir, 20);
        let spin = vm.run_scheduled_etf_bounded(
            "bounded_turns_probe",
            "spin",
            &[],
            unlimited_entry_budget(),
        );
        assert!(
            matches!(
                spin,
                Err(BoundedRunError::Vm(IsolateBootError::TurnLimitExceeded {
                    max_turns: 20,
                    ..
                }))
            ),
            "expected TurnLimitExceeded, got {spin:?}"
        );
    }

    #[test]
    fn threaded_bounded_entry_rejects_a_finite_call_that_exceeds_the_turn_limit() {
        let Some(dir) = compile_bounded_turns_probe() else {
            return;
        };
        // The call finishes within microseconds, so soon that the caller's next
        // poll finds it done, but each yield costs a turn: success must not be
        // reported for a call that needed more turns than the limit allows.
        let mut vm = threaded_turns_probe_vm(&dir, 2);
        let args = [EtfTerm::SmallInteger(16)];
        let finite = vm.run_scheduled_etf_bounded(
            "bounded_turns_probe",
            "yields",
            &args,
            unlimited_entry_budget(),
        );
        assert!(
            matches!(
                finite,
                Err(BoundedRunError::Vm(IsolateBootError::TurnLimitExceeded {
                    max_turns: 2,
                    ..
                }))
            ),
            "expected TurnLimitExceeded, got {finite:?}"
        );
    }

    #[test]
    fn bounded_entry_rejects_zero_max_turns_before_dispatch() {
        let Some(dir) = compile_bounded_turns_probe() else {
            return;
        };
        for multi_threaded in [true, false] {
            let mut vm = VmIsolate::with_config(VmIsolateConfig {
                multi_threaded,
                schedulers: if multi_threaded { 2 } else { 1 },
                max_turns: 0,
                ..VmIsolateConfig::default()
            });
            vm.load_file(dir.path().join("bounded_turns_probe.beam"))
                .expect("load bounded_turns_probe");
            // A call that would finish at once is still refused with no turns to run.
            let args = [EtfTerm::SmallInteger(0)];
            let refused = vm.run_scheduled_etf_bounded(
                "bounded_turns_probe",
                "yields",
                &args,
                unlimited_entry_budget(),
            );
            assert!(
                matches!(
                    refused,
                    Err(BoundedRunError::Vm(IsolateBootError::TurnLimitExceeded {
                        max_turns: 0,
                        ..
                    }))
                ),
                "multi_threaded={multi_threaded}: expected TurnLimitExceeded, got {refused:?}"
            );
        }
    }

    #[test]
    fn dropping_an_isolate_closes_its_resource_table() {
        struct CountsDrops(Arc<core::sync::atomic::AtomicUsize>);
        impl Drop for CountsDrops {
            fn drop(&mut self) {
                self.0.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
            }
        }

        let drops = Arc::new(core::sync::atomic::AtomicUsize::new(0));
        let resource = dreamvm_resources::core_resource::CoreResource::new_unregistered(
            CountsDrops(Arc::clone(&drops)),
        );
        let vm = VmIsolate::new();
        // Someone else keeps the table alive past the isolate.
        let table = vm.shared_cs.resources.clone();
        drop(resource.shared_cold_ref(&table));
        drop(vm);
        drop(resource);
        assert_eq!(drops.load(core::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(table.pending_count(), 0);
    }

    #[test]
    fn configure_code_path_replaces_the_previous_host_directories() {
        let mut vm = VmIsolate::new();
        vm.code_server()
            .add_dynamic_code_path("/guest/ebin".to_owned(), false);
        vm.configure_code_path(CodePath::from_dirs(vec![
            "/a/ebin".into(),
            "/b/ebin".into(),
        ]));
        // Guest code adds a directory the host also configured.
        vm.code_server()
            .add_dynamic_code_path("/a/ebin".to_owned(), false);
        vm.configure_code_path(CodePath::from_dirs(vec![
            "/b/ebin".into(),
            "/c/ebin".into(),
        ]));
        assert_eq!(
            vm.code_server().dynamic_code_paths(),
            ["/guest/ebin", "/a/ebin", "/b/ebin", "/c/ebin"]
        );
        vm.configure_code_path(CodePath::from_dirs(vec!["/guest/ebin".into()]));
        assert_eq!(
            vm.code_server().dynamic_code_paths(),
            ["/guest/ebin", "/a/ebin"]
        );
    }

    #[test]
    fn standalone_erlang_is_alive_is_accepted_by_export_verifier_and_virtual_node_sandbox() {
        use crate::script_sandbox::{SandboxSurface, ScriptEvalError, ScriptSandboxBuilder};

        let vm = VmIsolate::new();
        assert!(
            vm.verify_beam_module_exports([("erlang", "is_alive", 0)])
                .is_ok(),
            "standalone VmIsolate::verify_beam_module_exports must accept erlang:is_alive/0"
        );
        let bad_arity = vm
            .verify_beam_module_exports([("erlang", "is_alive", 1)])
            .expect_err("erlang:is_alive/1 must fail export verification");
        assert_eq!(
            bad_arity.mismatches,
            vec![dreamvm_nif::BeamExportMismatch::ArityMismatch {
                module: "erlang".to_owned(),
                function: "is_alive".to_owned(),
                expected_arity: 1,
                available_arities: vec![0],
            }]
        );

        let mut pure_sb = ScriptSandboxBuilder::new().build().expect("PureScript");
        assert!(
            matches!(
                pure_sb.eval_call::<bool>("erlang", "is_alive", (), 10_000),
                Err(ScriptEvalError::Undef { .. })
            ),
            "PureScript (Ring 0) must still gate erlang:is_alive/0"
        );

        let mut vnode_sb = ScriptSandboxBuilder::new()
            .with_surface(SandboxSurface::VirtualNode)
            .build()
            .expect("VirtualNode sandbox");
        let alive: bool = vnode_sb
            .eval_call("erlang", "is_alive", (), 10_000)
            .expect("Ring 3+ ScriptSandbox top-level erlang:is_alive/0 must succeed");
        assert!(!alive);
    }

    #[test]
    fn host_etf_magic_reference_round_trip_preserves_live_cold_handle() {
        let mut vm = VmIsolate::new();
        let drops = Arc::new(core::sync::atomic::AtomicUsize::new(0));
        struct DropCounter(Arc<core::sync::atomic::AtomicUsize>);
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let cold = vm
            .shared_cs
            .resources
            .alloc_resource(DropCounter(Arc::clone(&drops)));
        let id = cold.id();
        let hdr = dreamvm_core_heap::cold_resources::cold_handle_header(id.kind, id.generation);
        let nums =
            dreamvm_core_heap::etf_wire::local_ref_wire_numbers(hdr.0, u64::from(id.slot_idx));
        let (local_node, creation) = local_node_atom(&vm.atoms);
        let res_etf = EtfTerm::Reference(
            erly_symbols::Ref::new(local_node, creation, &nums).expect("valid ref"),
        );

        // Pass `res_etf` into `persistent_term:put/2`: `alloc_etf_in_heap` must re-bind it
        // to the live `HDR_COLD_HANDLE` custody so `persistent_term` keeps the resource alive
        // even after Rust drops its own `cold` handle!
        assert_eq!(
            vm.run_scheduled_etf(
                "persistent_term",
                "put",
                &[EtfTerm::Atom(Atom::known("etf_roundtrip_key")), res_etf],
            )
            .expect("persistent_term:put/2"),
            ExecOutcome::Value(EtfTerm::Atom(Atom::known("ok")))
        );
        drop(cold);
        vm.drain_resource_finalizers();
        assert_eq!(
            drops.load(Ordering::SeqCst),
            0,
            "persistent_term must hold live ColdRef custody from round-tripped ETF Reference"
        );

        // Round-trip `persistent_term:get/1` back to host ETF and confirm it matches `nums`.
        let fetched = vm
            .run_scheduled_etf(
                "persistent_term",
                "get",
                &[EtfTerm::Atom(Atom::known("etf_roundtrip_key"))],
            )
            .expect("persistent_term:get/1");
        assert!(
            matches!(fetched, ExecOutcome::Value(EtfTerm::Reference(ref r)) if r.ids() == nums)
        );

        // Stopping `VmIsolate` must release `persistent_term` / literal custody BEFORE
        // draining finalizers, so the destructor runs inside `vm.stop()`.
        assert_eq!(vm.stop(), VmIsolateShutdownOutcome::Drained);
        assert_eq!(
            drops.load(Ordering::SeqCst),
            1,
            "VmIsolate::stop must drop VM-held ColdRefs before draining finalizers"
        );
    }
}

pub use crate::isolate::*;
pub use crate::snapshot::*;
pub use dreamvm_core_code::CodePath;

#[cfg(all(test, feature = "os-mon"))]
mod os_mon_caller_tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;
    use crate::core_host::{CoreProcessSpec, CoreVm, CoreVmConfig};
    use dreamvm_core_actor::homes::ServiceHomeObj as _;

    /// `cpu_sup:util/0`'s request from `client`.
    fn util_call(heap: &mut RegionOwner, atoms: &AtomTable, client: RawWord) -> RawWord {
        let atom = |name: &str| RawWord::atom(atoms.intern(name));
        let u = etf_to_raw_word_on_owner(
            heap,
            atoms,
            &EtfTerm::List {
                elements: vec![EtfTerm::SmallInteger(b'u')],
                tail: Box::new(EtfTerm::Nil),
            },
        );
        heap.reserve_young(4 + 3 + 4);
        let request = heap
            .try_alloc_tuple(&[u, atom("false"), atom("false")])
            .expect("reserved");
        let from = heap
            .try_alloc_tuple2(client, RawWord::small(1))
            .expect("reserved");
        heap.try_alloc_tuple(&[atom("$gen_call"), from, request])
            .expect("reserved")
    }

    /// A request whose origin is not exactly `{Pid, Tag}` is dropped: no
    /// worker state changes and nothing is sent to the claimed client.
    #[test]
    fn the_cpu_worker_drops_a_request_with_a_malformed_origin() {
        let vm = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = &vm.node().inner;
        let (client, _) = vm
            .node()
            .spawn_process_monitored(CoreProcessSpec::async_fn(|ctx| async move {
                let _ = ctx.recv_raw().await;
            }))
            .unwrap();
        let mut service = CoreOsMonService::new(
            CoreOsMonKind::Cpu,
            Arc::clone(&inner.atoms),
            Arc::downgrade(&inner.dir),
        );
        let mut heap = RegionOwner::with_capacity(256, 16);
        let gen_call = inner.atoms.intern("$gen_call");
        let atoms = &inner.atoms;
        let ping = etf_to_raw_word_on_owner(
            &mut heap,
            atoms,
            &EtfTerm::List {
                elements: vec![EtfTerm::SmallInteger(b'p')],
                tail: Box::new(EtfTerm::Nil),
            },
        );
        heap.reserve_young(4 + 4 + 4 + 4);
        let wrong_arity = heap
            .try_alloc_tuple(&[client.raw_pid(), RawWord::small(1), RawWord::small(2)])
            .expect("reserved");
        let not_a_pid = heap
            .try_alloc_tuple2(RawWord::small(7), RawWord::small(1))
            .expect("reserved");
        let good = heap
            .try_alloc_tuple2(client.raw_pid(), RawWord::small(1))
            .expect("reserved");
        let mut replies = Vec::new();
        for from in [wrong_arity, not_a_pid, good] {
            heap.reserve_young(4);
            let call = heap
                .try_alloc_tuple(&[RawWord::atom(gen_call), from, ping])
                .expect("reserved");
            let (mut outbound, mut alias_outbound) = (Vec::new(), Vec::new());
            let _ = service.step_message(
                client.raw_pid(),
                call,
                gen_call,
                0,
                &mut heap,
                &mut outbound,
                &mut alias_outbound,
            );
            replies.push(outbound.len() + alias_outbound.len());
        }
        assert_eq!(replies, [0, 0, 1], "only a well-formed origin is answered");
        let _ = vm.stop();
    }

    #[test]
    fn a_failed_load_read_is_an_error_reply_not_a_zero() {
        let reply =
            CoreOsMonService::load_reply(None, |_| unreachable!("no measurement to project"));
        assert_eq!(
            reply,
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("error")),
                EtfTerm::Atom(Atom::known("timeout")),
            ])
        );
    }

    #[test]
    fn the_disk_interval_converts_when_only_the_product_exceeds_u64() {
        let unit = |name: &str| EtfTerm::Atom(Atom::known(name));
        let interval = |unit: EtfTerm, time: u64| {
            CoreOsMonService::disk_interval_ms(&EtfTerm::Tuple(vec![
                unit,
                CoreOsMonService::uint_etf(time),
            ]))
        };
        // `t * 1000` overflows `u64`, but the millisecond result fits.
        assert_eq!(interval(unit("millisecond"), u64::MAX), Some(u64::MAX),);
        assert_eq!(
            interval(unit("microsecond"), u64::MAX),
            Some(u64::MAX / 1_000)
        );
        assert_eq!(interval(unit("second"), 3), Some(3_000));
        // A second count whose millisecond value exceeds `u64` is refused.
        assert_eq!(interval(unit("second"), u64::MAX), None);
        // An operand wider than `u64` converts when the millisecond count fits.
        let two_pow_64 = EtfTerm::BigInt(BigInt {
            sign: Sign::Positive,
            digits: vec![0, 0, 0, 0, 0, 0, 0, 0, 1],
        });
        assert_eq!(
            CoreOsMonService::disk_interval_ms(&EtfTerm::Tuple(vec![
                unit("microsecond"),
                two_pow_64.clone(),
            ])),
            Some(18_446_744_073_709_551)
        );
        assert_eq!(
            CoreOsMonService::disk_interval_ms(&EtfTerm::Tuple(vec![unit("second"), two_pow_64])),
            None
        );
        // A result that rounds to zero is not a positive interval.
        assert_eq!(interval(unit("nanosecond"), 999_999), None);
    }

    /// A `cpu_sup` caller's sample lives until the caller's monitor reports it
    /// down, as `cpu_sup` drops a client on `DOWN`.
    #[test]
    fn the_cpu_worker_forgets_a_caller_when_it_exits() {
        let vm = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = &vm.node().inner;
        let (down_tx, down_rx) = mpsc::channel();
        // Stands in for the worker's process: its mailbox gets the monitor's DOWN.
        let (observer, _) = vm
            .node()
            .spawn_process_monitored(CoreProcessSpec::async_fn(move |ctx| async move {
                let _ = down_tx.send(ctx.recv_raw().await);
            }))
            .unwrap();
        let (client, _) = vm
            .node()
            .spawn_process_monitored(CoreProcessSpec::async_fn(|ctx| async move {
                let _ = ctx.recv_raw().await;
            }))
            .unwrap();

        let mut service = CoreOsMonService::new(
            CoreOsMonKind::Cpu,
            Arc::clone(&inner.atoms),
            Arc::downgrade(&inner.dir),
        );
        let mut heap = RegionOwner::with_capacity(256, 16);
        let (mut outbound, mut alias_outbound) = (Vec::new(), Vec::new());
        let gen_call = inner.atoms.intern("$gen_call");
        for _ in 0..2 {
            let call = util_call(&mut heap, &inner.atoms, client.raw_pid());
            let _ = service.step_message(
                observer.raw_pid(),
                call,
                gen_call,
                0,
                &mut heap,
                &mut outbound,
                &mut alias_outbound,
            );
        }
        assert_eq!(outbound.len(), 2, "both calls are answered");
        assert_eq!(service.cpu_clients.len(), 1, "one entry per caller");

        let _ = vm.node().exit_raw(client.raw_pid(), "kill");
        let down = down_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the monitor reports the caller down");
        let down = down.materialize_into(&mut heap);
        let _ = service.step_message(
            observer.raw_pid(),
            down,
            gen_call,
            0,
            &mut heap,
            &mut outbound,
            &mut alias_outbound,
        );
        assert!(service.cpu_clients.is_empty(), "the caller's entry is gone");
        let _ = vm.stop();
    }

    /// A worker that stops demonitors its callers, so a surviving caller no
    /// longer lists it in `monitored_by` and never sends it a `DOWN`.
    #[test]
    fn a_stopped_cpu_worker_releases_its_caller_monitors() {
        let vm = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = &vm.node().inner;
        let (down_tx, down_rx) = mpsc::channel();
        let (observer, _) = vm
            .node()
            .spawn_process_monitored(CoreProcessSpec::async_fn(move |ctx| async move {
                let _ = down_tx.send(ctx.recv_raw().await);
            }))
            .unwrap();
        let (client, _) = vm
            .node()
            .spawn_process_monitored(CoreProcessSpec::async_fn(|ctx| async move {
                let _ = ctx.recv_raw().await;
            }))
            .unwrap();

        let mut service = CoreOsMonService::new(
            CoreOsMonKind::Cpu,
            Arc::clone(&inner.atoms),
            Arc::downgrade(&inner.dir),
        );
        let mut heap = RegionOwner::with_capacity(256, 16);
        let (mut outbound, mut alias_outbound) = (Vec::new(), Vec::new());
        let gen_call = inner.atoms.intern("$gen_call");
        let call = util_call(&mut heap, &inner.atoms, client.raw_pid());
        let _ = service.step_message(
            observer.raw_pid(),
            call,
            gen_call,
            0,
            &mut heap,
            &mut outbound,
            &mut alias_outbound,
        );
        assert_eq!(service.cpu_clients.len(), 1, "the caller is monitored");

        drop(service);
        let _ = vm.node().exit_raw(client.raw_pid(), "kill");
        assert!(
            down_rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "no DOWN reaches a stopped worker"
        );
        let _ = vm.stop();
    }

    #[test]
    fn a_native_worker_answers_system_messages_per_request() {
        let vm = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = &vm.node().inner;
        let (observer, _) = vm
            .node()
            .spawn_process_monitored(CoreProcessSpec::async_fn(|ctx| async move {
                let _ = ctx.recv_raw().await;
            }))
            .unwrap();
        let pid = observer.raw_pid();
        let mut service = CoreOsMonService::new(
            CoreOsMonKind::Mem,
            Arc::clone(&inner.atoms),
            Arc::downgrade(&inner.dir),
        );
        let atom = |name: &str| EtfTerm::Atom(Atom::known(name));
        let error = |tag: &str, request: EtfTerm| {
            EtfTerm::Tuple(vec![
                atom("error"),
                EtfTerm::Tuple(vec![atom(tag), request]),
            ])
        };
        // State, replacement, debugging and code change need Erlang state.
        for request in [
            atom("get_state"),
            EtfTerm::Tuple(vec![atom("debug"), atom("log")]),
        ] {
            assert_eq!(
                service.system_reply(pid, &request),
                (error("unsupported_system_msg", request), None)
            );
        }
        // `sys` itself rejects a request it does not define.
        assert_eq!(
            service.system_reply(pid, &atom("bogus")),
            (error("unknown_system_msg", atom("bogus")), None)
        );
        // `suspend` and `resume` answer `ok` and switch the worker's state.
        assert_eq!(
            service.system_reply(pid, &atom("suspend")),
            (atom("ok"), None)
        );
        assert!(service.suspended);
        assert_eq!(
            service.system_reply(pid, &atom("resume")),
            (atom("ok"), None)
        );
        assert!(!service.suspended);
        // `{terminate, Reason}` takes any reason term.
        for reason in [
            atom("shutdown"),
            EtfTerm::SmallInteger(1),
            EtfTerm::Tuple(vec![atom("my"), atom("reason")]),
        ] {
            let terminate = EtfTerm::Tuple(vec![atom("terminate"), reason.clone()]);
            assert_eq!(
                service.system_reply(pid, &terminate),
                (atom("ok"), Some(reason))
            );
        }
        let _ = vm.stop();
    }

    /// `sys:get_status/1` answers `{status, Pid, {module, gen_server}, [PDict,
    /// SysState, Parent, Debug, Misc]}`, with the state `suspend` set.
    #[test]
    fn a_native_worker_reports_its_status_as_a_gen_server_does() {
        let vm = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = &vm.node().inner;
        let (observer, _) = vm
            .node()
            .spawn_process_monitored(CoreProcessSpec::async_fn(|ctx| async move {
                let _ = ctx.recv_raw().await;
            }))
            .unwrap();
        let mut service = CoreOsMonService::new(
            CoreOsMonKind::Disk,
            Arc::clone(&inner.atoms),
            Arc::downgrade(&inner.dir),
        );
        let status = |service: &mut CoreOsMonService| {
            let (reply, stop) = service.system_reply(
                observer.raw_pid(),
                &EtfTerm::Atom(Atom::known("get_status")),
            );
            assert_eq!(stop, None);
            let EtfTerm::Tuple(parts) = &reply else {
                panic!("a status is a tuple: {reply:?}");
            };
            parts.clone()
        };
        let parts = status(&mut service);
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0], EtfTerm::Atom(Atom::known("status")));
        assert!(matches!(parts[1], EtfTerm::Pid(_)));
        assert_eq!(
            parts[2],
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("module")),
                EtfTerm::Atom(Atom::known("gen_server"))
            ])
        );
        let EtfTerm::List { elements, .. } = &parts[3] else {
            panic!("status details are a list: {:?}", parts[3]);
        };
        assert_eq!(elements.len(), 5, "PDict, SysState, Parent, Debug, Misc");
        assert_eq!(elements[1], EtfTerm::Atom(Atom::known("running")));
        service.suspended = true;
        let parts = status(&mut service);
        let EtfTerm::List { elements, .. } = &parts[3] else {
            panic!("status details are a list");
        };
        assert_eq!(elements[1], EtfTerm::Atom(Atom::known("suspended")));
        let _ = vm.stop();
    }

    /// While suspended a worker leaves every message but `{system, From, Msg}`
    /// in its mailbox.
    #[test]
    fn a_suspended_native_worker_takes_only_system_messages() {
        let vm = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = &vm.node().inner;
        let mut service = CoreOsMonService::new(
            CoreOsMonKind::Disk,
            Arc::clone(&inner.atoms),
            Arc::downgrade(&inner.dir),
        );
        let mut heap = RegionOwner::with_capacity(256, 16);
        let atom = |name: &str| EtfTerm::Atom(Atom::known(name));
        let system = etf_to_raw_word_on_owner(
            &mut heap,
            &inner.atoms,
            &EtfTerm::Tuple(vec![
                atom("system"),
                EtfTerm::Tuple(vec![EtfTerm::SmallInteger(1), EtfTerm::SmallInteger(2)]),
                atom("resume"),
            ]),
        );
        let timeout = RawWord::atom(inner.atoms.intern("timeout"));
        assert!(service.accepts_message(&heap, timeout));
        service.suspended = true;
        assert!(!service.accepts_message(&heap, timeout));
        assert!(service.accepts_message(&heap, system));
        let _ = vm.stop();
    }

    #[test]
    fn memsup_does_not_attribute_a_vm_wide_byte_count_to_one_process() {
        let vm = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = &vm.node().inner;
        let mut service = CoreOsMonService::new(
            CoreOsMonKind::Mem,
            Arc::clone(&inner.atoms),
            Arc::downgrade(&inner.dir),
        );
        let (reply, stop) = service.handle_call(
            RawWord::NIL,
            RawWord::NIL,
            EtfTerm::Atom(Atom::known("get_memory_data")),
        );
        assert_eq!(stop, None);
        let EtfTerm::Tuple(ref parts) = reply else {
            panic!("memory data is a tuple: {reply:?}");
        };
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[2], EtfTerm::Atom(Atom::known("undefined")));
        let _ = vm.stop();
    }

    /// `disksup` takes its first check before any request, answers
    /// `get_disk_data` from what the last check stored, and arms the next one.
    #[test]
    fn disksup_serves_requests_from_the_sample_its_checks_store() {
        let vm = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = &vm.node().inner;
        let (observer, _) = vm
            .node()
            .spawn_process_monitored(CoreProcessSpec::async_fn(|ctx| async move {
                let _ = ctx.recv_raw().await;
            }))
            .unwrap();
        let pid = observer.raw_pid();
        let mut service = CoreOsMonService::new(
            CoreOsMonKind::Disk,
            Arc::clone(&inner.atoms),
            Arc::downgrade(&inner.dir),
        );
        let get_disk_data = EtfTerm::Atom(Atom::known("get_disk_data"));
        let request = |service: &mut CoreOsMonService| {
            service
                .handle_call(pid, RawWord::NIL, get_disk_data.clone())
                .0
        };

        // Before its first check the stored sample is empty, as in `init/1`;
        // a request does not scan.
        assert!(service.has_pending_work());
        assert_eq!(request(&mut service), EtfTerm::Nil);
        assert!(inner.dir.earliest_bif_timer_deadline().is_none());

        // The first turn takes the check and arms the next.
        let mut heap = RegionOwner::with_capacity(256, 16);
        let (mut outbound, mut alias_outbound) = (Vec::new(), Vec::new());
        assert!(
            service
                .step_pending(pid, &mut heap, &mut outbound, &mut alias_outbound)
                .is_some()
        );
        #[cfg(target_vendor = "apple")]
        let finish_check = |service: &mut CoreOsMonService,
                            heap: &mut RegionOwner,
                            outbound: &mut Vec<_>,
                            alias_outbound: &mut Vec<_>| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while service.disk_work.is_some() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "disk check did not finish"
                );
                service.finish_disk_work(pid, heap, outbound, alias_outbound);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        #[cfg(target_vendor = "apple")]
        finish_check(&mut service, &mut heap, &mut outbound, &mut alias_outbound);
        assert!(!service.has_pending_work());
        assert!(inner.dir.earliest_bif_timer_deadline().is_some());
        let first = request(&mut service);
        assert_ne!(first, EtfTerm::Nil, "a sample is never empty");
        assert_eq!(request(&mut service), first, "requests reuse the sample");

        // A `timeout` message is the next check: it replaces the sample.
        service.check_disk_space(pid, || EtfTerm::SmallInteger(7));
        assert_eq!(request(&mut service), EtfTerm::SmallInteger(7));
        let timeout = RawWord::atom(inner.atoms.intern("timeout"));
        let gen_call = inner.atoms.intern("$gen_call");
        let _ = service.step_message(
            pid,
            timeout,
            gen_call,
            0,
            &mut heap,
            &mut outbound,
            &mut alias_outbound,
        );
        #[cfg(target_vendor = "apple")]
        finish_check(&mut service, &mut heap, &mut outbound, &mut alias_outbound);
        let rescanned = request(&mut service);
        assert_ne!(
            rescanned,
            EtfTerm::SmallInteger(7),
            "the check scanned again"
        );
        assert!(outbound.is_empty() && alias_outbound.is_empty());
        let _ = vm.stop();
    }

    #[cfg(all(feature = "ports", unix))]
    #[test]
    fn an_exited_port_releases_its_registered_name() {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP required");
        let dir =
            std::env::temp_dir().join(format!("dreamvm_port_exit_name_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("port_exit_name_probe.erl");
        std::fs::write(
            &source,
            "-module(port_exit_name_probe).\n-export([run/0]).\n\
             run() ->\n\
                 Port = open_port({spawn, \"cat\"}, []),\n\
                 true = register(port_exit_name_probe_port, Port),\n\
                 true = exit(Port, kill),\n\
                 ok.\n",
        )
        .unwrap();
        let compiled = dreamvm_test_toolchain::output_bounded(
            std::process::Command::new(otp.executable("erlc").expect("erlc"))
                .args(["-o", dir.to_str().unwrap(), source.to_str().unwrap()])
                .env("ERL_CRASH_DUMP", "/dev/null"),
            std::time::Duration::from_secs(30),
        );
        assert!(compiled.status.success(), "erlc failed: {compiled:?}");
        let beam = std::fs::read(dir.join("port_exit_name_probe.beam")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        let mut vm = VmIsolate::new();
        vm.configure_code_path(CodePath::from_dirs(
            ["erts", "kernel", "stdlib"]
                .iter()
                .filter_map(|app| otp.app_ebin(app).ok()),
        ));
        vm.load_bytes(&beam, "port_exit_name_probe.beam").unwrap();
        vm.ensure_kernel_io().unwrap();
        let outcome = vm
            .run_scheduled_etf("port_exit_name_probe", "run", &[])
            .unwrap();
        assert!(matches!(outcome, ExecOutcome::Value(_)), "{outcome:?}");
        let name = vm.atoms.intern("port_exit_name_probe_port");
        assert!(
            vm.dir()
                .export_registered_names()
                .iter()
                .all(|&(registered, _)| registered != name),
            "the exited port's name leaves the directory"
        );
    }
}
