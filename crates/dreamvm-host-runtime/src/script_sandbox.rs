#![forbid(unsafe_code)]

//! Synchronous, Tokio-free embedded script sandbox over `beam-core` and [`SandboxSurface`].

use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use dreamvm_core_actor::{DetachedTerm, ProcessLimit};
pub use dreamvm_core_bif::{
    AllowedModules, BifVisibilityMask, CoreBifRegistry, SandboxPolicy, SandboxPolicyError,
    SandboxSurface, required_surface_for_mfa,
};
use dreamvm_core_bif::{ExtensionError, InitialExtensions};
use dreamvm_core_code::beam_loader::load_beam_module_with;
use dreamvm_core_code::{
    ApplicationBundle, ApplicationBundleError, CodePath, EmbeddedApplication, EmbeddedArchive,
};
use dreamvm_core_exec::cluster::{ClusterFuelStep, SimCluster};
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::quota::IsolateQuotaKind;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::erly_bridge::resolve_erly_atom;
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_EXIT, AtomLimit, AtomTable, FrozenAtomBase, NodeIdentityTable, RawWord,
};
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, HeapMutSink, OwnedTerm,
    TurnByteScratch, TurnDecoder,
};
use erly_symbols::Atom;

#[cfg(feature = "jit")]
use crate::core_vm::CoreJitBackend;
use crate::core_vm::{IsolateBootError, VmIsolate, VmIsolateConfig, retain_core_bif_registrations};
use crate::isolate::{
    AuditEvent, AuditRecord, AuditSink, ClockEntropyProvider, CodeLoadPolicy, ExhaustionPolicy,
    IsolateConfig, IsolateId, IsolateMemoryQuota, IsolateMemorySnapshot, SignedCodeVerifier,
    VirtualIoRealm, build_isolate_atoms_and_state,
};
use crate::snapshot::{PrevalidatedBootImage, SnapshotDecodeError, fresh_os_csprng_u64};

/// Default per-sandbox total memory quota (`16 MiB`) with per-call `system_limit` on exhaustion.
pub const DEFAULT_SCRIPT_MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// Default per-sandbox dynamic atom delta ceiling (`4,096` new atoms beyond the frozen base).
pub const DEFAULT_SCRIPT_ATOM_DELTA_LIMIT: u32 = 4_096;

/// Default coarsened clock quantum (`100 us`) for [`SandboxSurface::PureScript`] sandboxes.
pub const DEFAULT_SCRIPT_CLOCK_RESOLUTION_NS: u64 = 100_000;

/// Reductions an `on_load` function may use when [`SandboxPolicy::max_fuel`] sets no limit.
const DEFAULT_ON_LOAD_FUEL: u64 = 1_000_000_000;

static NEXT_SANDBOX_ID: AtomicU64 = AtomicU64::new(1);
static BASE_FROZEN_ATOMS: OnceLock<Result<Arc<FrozenAtomBase>, String>> = OnceLock::new();

fn cached_base_frozen_atoms() -> Result<Arc<FrozenAtomBase>, ScriptSandboxError> {
    let res = BASE_FROZEN_ATOMS.get_or_init(|| {
        let _ = retain_core_bif_registrations();
        // The VM's own startup and boot-support modules intern their atoms
        // into the frozen base, so they take nothing from a guest's atom budget.
        let base = AtomTable::with_limit(AtomLimit::DEFAULT)
            .seal_to_frozen_base()
            .map_err(|e| e.to_string())?;
        VmIsolate::preintern_support_and_host_beams(base, AtomLimit::DEFAULT, true, &[])
            .map_err(|e| e.to_string())
    });
    match res {
        Ok(base) => Ok(Arc::clone(base)),
        Err(detail) => Err(ScriptSandboxError::Vm(IsolateBootError::BeamLoad {
            label: "frozen_atoms".to_owned(),
            detail: detail.clone(),
        })),
    }
}

/// Kill-and-drain rounds a retirement may take. Each round retires the processes the
/// previous one revealed, such as spawns that were still queued when it began.
const RETIRE_ROUNDS: usize = 16;

/// The pids of every actor the cluster still holds.
fn live_actor_pids(sim: &SimCluster) -> Vec<RawWord> {
    let mut pids = Vec::new();
    for shard in &sim.shards {
        for &slot_idx in &shard.active_slot_indices {
            if let Some(Some(actor)) = shard.slots.get(slot_idx as usize) {
                pids.push(actor.hot.pid);
            }
        }
    }
    pids
}

/// Whether any scheduler still holds a spawn that has not yet become an actor.
fn has_queued_spawns(sim: &SimCluster) -> bool {
    sim.dir
        .shards
        .iter()
        .any(|shard| shard.has_pending_spawns())
}

/// Errors returned when building a [`ScriptSandbox`] or loading a module into one.
#[derive(Debug, thiserror::Error)]
pub enum ScriptSandboxError {
    /// The configured [`SandboxPolicy`] is incompatible with finite-fuel execution.
    #[error("invalid sandbox policy: {0}")]
    InvalidPolicy(#[from] SandboxPolicyError),
    /// An [`EmbeddedApplication`] bundle failed validation.
    #[error("invalid embedded application bundle: {0}")]
    InvalidBundle(#[from] ApplicationBundleError),
    /// Raw application ZIP bytes could not be parsed as a valid archive.
    #[error("invalid application ZIP archive: {0}")]
    InvalidArchive(String),
    /// Restoring a shared [`PrevalidatedBootImage`] failed.
    #[error("failed to restore boot image: {0}")]
    Snapshot(#[from] SnapshotDecodeError),
    /// Loading `.beam` bytecode or creating the underlying isolate failed.
    #[error("sandbox VM error: {0}")]
    Vm(#[from] IsolateBootError),
    /// [`ScriptSandbox::load_beam`] or [`ScriptSandbox::load_signed_beam`] ran into one of
    /// the sandbox's limits: its memory or atom quota, or the fuel of the module's
    /// `on_load` function. The module is not loaded.
    #[error("module load stopped: {0}")]
    LoadStopped(#[source] ScriptEvalError),
    /// Cranelift JIT execution was requested without the `jit` Cargo feature enabled.
    #[error("Cranelift JIT execution requires the `jit` feature on `dreamvm`")]
    JitUnavailable,
    /// Cranelift JIT compilation of a loaded module failed.
    #[error("JIT compilation error: {0}")]
    JitCompile(String),
}

/// Errors returned by [`ScriptSandbox::eval_call`] and [`ScriptSandbox::eval_call_raw`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScriptEvalError {
    /// The target `{module, function, arity}` is undefined or blocked by the active [`SandboxPolicy`].
    #[error("undefined or disallowed call {module}:{function}/{arity}")]
    Undef {
        /// Module name.
        module: String,
        /// Function name.
        function: String,
        /// Call arity.
        arity: usize,
    },
    /// Evaluation exhausted `max_fuel_reds` reductions without completing.
    #[error("script evaluation exhausted {budget_reds} reduction fuel")]
    FuelExhausted {
        /// Effective reduction budget applied to the call (clamped by `SandboxPolicy::max_fuel`).
        budget_reds: u64,
    },
    /// Evaluation became quiescent without completing (for example, blocked in an unbounded `receive`).
    #[error("script evaluation blocked (quiescent without completing)")]
    Blocked,
    /// Evaluation exceeded the sandbox's [`IsolateMemoryQuota`]. This includes
    /// a script that raises a reason too large to copy out within the memory
    /// the quota has left.
    #[error("script evaluation exceeded memory quota")]
    MemoryQuotaExceeded,
    /// Evaluation exceeded the sandbox's dynamic atom delta limit.
    #[error("script evaluation exceeded atom delta limit")]
    AtomLimitExceeded,
    /// The called BEAM function terminated with an uncaught exception (`error`, `exit`, or `throw`),
    /// or another process's exit signal ended it (`exit`, with the signal's reason).
    ///
    /// Displays as `script raised Class:Reason` with the reason in Erlang term
    /// syntax, for example `script raised error:{badmatch,3}`, cut to 1 KiB by
    /// [`OwnedTerm::display_limited`]. The whole term stays in `reason`.
    #[error("script raised {class}:{}", .reason.display_limited(1024))]
    Exception {
        /// Erlang exception class (`"error"`, `"exit"`, or `"throw"`).
        class: String,
        /// Exception reason as an owned BEAM term.
        reason: OwnedTerm,
    },
    /// Encoding Rust arguments into BEAM terms failed.
    #[error("failed to encode script arguments: {0}")]
    Encode(#[from] CoreEncodeError),
    /// Decoding the BEAM return value into the target Rust type failed.
    #[error("failed to decode script return value: {0}")]
    Decode(#[from] CoreDecodeError),
    /// Call input metadata (such as arity `> 255` or an empty/oversized module or function name) is invalid.
    #[error("invalid script call input: {0}")]
    InvalidInput(String),
}

#[derive(Default)]
struct SandboxAuditCounters {
    memory_refusals: AtomicU64,
    atom_exhaustions: AtomicU64,
}

struct SandboxAuditBridge {
    counters: Arc<SandboxAuditCounters>,
    downstream: Option<Arc<dyn AuditSink>>,
}

impl AuditSink for SandboxAuditBridge {
    fn record(&self, record: AuditRecord) {
        match &record.event {
            AuditEvent::MemoryHardRefusal { .. } => {
                self.counters
                    .memory_refusals
                    .fetch_add(1, Ordering::Relaxed);
            }
            AuditEvent::AtomDeltaExhausted { .. } => {
                self.counters
                    .atom_exhaustions
                    .fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
        if let Some(sink) = &self.downstream {
            sink.record(record);
        }
    }
}

#[cfg(feature = "jit")]
struct SyncScriptJitBackend {
    shared: dreamvm_core_jit::SharedJitEngine,
}

#[cfg(feature = "jit")]
impl SyncScriptJitBackend {
    fn new(surface: SandboxSurface) -> Result<Self, String> {
        let shared = dreamvm_core_jit::SharedJitEngine::new_with_sandbox(false, true, surface)
            .map_err(|e| e.to_string())?;
        Ok(Self { shared })
    }
}

#[cfg(feature = "jit")]
impl CoreJitBackend for SyncScriptJitBackend {
    fn run_cluster_until_quiescent(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, String> {
        self.shared
            .run_sim_cluster_tiered_until_quiescent(cluster, reduction_budget, max_turns)
            .map_err(|e| e.to_string())
    }

    fn park_cluster_until_halt_or_stop(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        stop_flag: &core::sync::atomic::AtomicBool,
    ) -> Result<Option<i32>, String> {
        Ok(self
            .shared
            .park_sim_cluster_until_halt_or_stop(cluster, reduction_budget, stop_flag))
    }

    fn multi_pool_beam_factory(
        &self,
        reduction_budget: u32,
    ) -> Option<dreamvm_core_exec::cluster::CustomBeamFactory> {
        Some(self.shared.custom_beam_factory(reduction_budget))
    }
}

#[derive(Clone)]
struct PendingBeamModule {
    label: Option<String>,
    bytes: Vec<u8>,
}

/// Builder for a synchronous, Tokio-free [`ScriptSandbox`].
///
/// Defaults to [`SandboxSurface::PureScript`], a `16 MiB` [`IsolateMemoryQuota`]
/// with [`ExhaustionPolicy::RaiseSystemLimit`], a `4,096`-atom dynamic delta
/// ceiling, and a `100 us` [`ClockEntropyProvider::CoarsenedClock`].
#[derive(Clone)]
pub struct ScriptSandboxBuilder {
    policy: SandboxPolicy,
    memory_quota: IsolateMemoryQuota,
    atom_delta_limit: u32,
    clock_entropy: ClockEntropyProvider,
    use_jit: bool,
    boot_image: Option<Arc<PrevalidatedBootImage>>,
    beam_modules: Vec<PendingBeamModule>,
    app_zips: Vec<Vec<u8>>,
    embedded_apps: Vec<EmbeddedApplication>,
    audit_sink: Option<Arc<dyn AuditSink>>,
    code_load: CodeLoadPolicy,
    extensions: InitialExtensions,
}

impl Default for ScriptSandboxBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for ScriptSandboxBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptSandboxBuilder")
            .field("policy", &self.policy)
            .field("memory_quota", &self.memory_quota)
            .field("atom_delta_limit", &self.atom_delta_limit)
            .field("use_jit", &self.use_jit)
            .field("has_boot_image", &self.boot_image.is_some())
            .field("beam_modules", &self.beam_modules.len())
            .field("app_zips", &self.app_zips.len())
            .field("embedded_apps", &self.embedded_apps.len())
            .finish_non_exhaustive()
    }
}

impl ScriptSandboxBuilder {
    /// Creates a new builder with strict [`SandboxSurface::PureScript`] defaults.
    #[must_use]
    pub fn new() -> Self {
        Self {
            policy: SandboxPolicy::pure_script(),
            memory_quota: IsolateMemoryQuota {
                max_total_bytes: DEFAULT_SCRIPT_MAX_TOTAL_BYTES,
                on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                ..IsolateMemoryQuota::default()
            },
            atom_delta_limit: DEFAULT_SCRIPT_ATOM_DELTA_LIMIT,
            clock_entropy: ClockEntropyProvider::CoarsenedClock {
                resolution_ns: DEFAULT_SCRIPT_CLOCK_RESOLUTION_NS,
            },
            use_jit: false,
            boot_image: None,
            beam_modules: Vec::new(),
            app_zips: Vec::new(),
            embedded_apps: Vec::new(),
            audit_sink: None,
            code_load: CodeLoadPolicy::default(),
            extensions: InitialExtensions::default(),
        }
    }

    /// Adds a compiled `.beam` module payload to be validated and loaded into the sandbox.
    #[must_use]
    pub fn with_beam_module(mut self, bytes: impl AsRef<[u8]>) -> Self {
        self.beam_modules.push(PendingBeamModule {
            label: None,
            bytes: bytes.as_ref().to_vec(),
        });
        self
    }

    /// Adds a compiled `.beam` module payload with an explicit diagnostic label.
    #[must_use]
    pub fn with_beam_module_named(
        mut self,
        label: impl Into<String>,
        bytes: impl AsRef<[u8]>,
    ) -> Self {
        self.beam_modules.push(PendingBeamModule {
            label: Some(label.into()),
            bytes: bytes.as_ref().to_vec(),
        });
        self
    }

    /// Adds multiple compiled `.beam` module payloads to be validated and loaded into the sandbox.
    #[must_use]
    pub fn with_beam_modules<I, B>(mut self, modules: I) -> Self
    where
        I: IntoIterator<Item = B>,
        B: AsRef<[u8]>,
    {
        for bytes in modules {
            self = self.with_beam_module(bytes);
        }
        self
    }

    /// Adds a `.zip` archive containing `.beam` modules to be extracted and loaded into the sandbox.
    #[must_use]
    pub fn with_app_zip_bytes(mut self, bytes: impl AsRef<[u8]>) -> Self {
        self.app_zips.push(bytes.as_ref().to_vec());
        self
    }

    /// Adds an assembled [`EmbeddedApplication`] whose `ebin/*.beam` modules are loaded into the sandbox.
    #[must_use]
    pub fn with_embedded_application(mut self, app: EmbeddedApplication) -> Self {
        self.embedded_apps.push(app);
        self
    }

    /// Shares a read-only [`PrevalidatedBootImage`] (`FrozenAtomBase`, bytecode, and literal pool)
    /// across sandbox instances while keeping per-sandbox heap, atom delta, and quota state private.
    #[must_use]
    pub fn with_boot_image(mut self, image: Arc<PrevalidatedBootImage>) -> Self {
        self.boot_image = Some(image);
        self
    }

    /// Sets the active [`SandboxSurface`] and resets the [`BifVisibilityMask`] and
    /// reentrant-BIF defaults to that surface's canonical settings while preserving
    /// any configured [`AllowedModules`] filter.
    #[must_use]
    pub fn with_surface(mut self, surface: SandboxSurface) -> Self {
        let trusted = surface == SandboxSurface::TrustedNode;
        self.policy.surface = surface;
        self.policy.bif_mask = *BifVisibilityMask::for_surface(surface);
        self.policy.allow_reentrant_bifs = trusted;
        self.policy.allow_reentrant_thread_bifs = trusted;
        self
    }

    /// Sets the [`AllowedModules`] filter layered on top of the active [`SandboxSurface`].
    #[must_use]
    pub fn with_allowed_modules(mut self, allowed: AllowedModules) -> Self {
        self.policy.allowed_modules = allowed;
        self
    }

    /// Customizes the active [`BifVisibilityMask`] inside the configured [`SandboxPolicy`].
    #[must_use]
    pub fn with_mask_override(mut self, f: impl FnOnce(&mut BifVisibilityMask)) -> Self {
        f(&mut self.policy.bif_mask);
        self
    }

    /// Replaces the complete [`SandboxPolicy`] (`surface`, `bif_mask`, `allowed_modules`, `max_fuel`).
    #[must_use]
    pub fn with_policy(mut self, policy: SandboxPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Enables or disables same-pid reentrant `#[bif(typed)]` (`Async` / `Fiber`),
    /// captured async functions, and reentrant `call_fun` inside this sandbox.
    ///
    /// Defaults to `false` below [`SandboxSurface::TrustedNode`].
    #[must_use]
    pub const fn with_allow_reentrant_bifs(mut self, allow: bool) -> Self {
        self.policy.allow_reentrant_bifs = allow;
        self
    }

    /// Sets [`SandboxPolicy::allow_reentrant_thread_bifs`] on this builder.
    ///
    /// Synchronous [`ScriptSandbox`] instances execute on `SimCluster`'s virtual
    /// clock, so `schedule = "thread"` reentrant BIFs are always rejected at
    /// admission with `error:notsup` because raw OS threads wait outside the
    /// virtual clock.
    #[must_use]
    pub const fn with_allow_reentrant_thread_bifs(mut self, allow: bool) -> Self {
        self.policy.allow_reentrant_thread_bifs = allow;
        self
    }

    /// Sets the sandbox's [`IsolateMemoryQuota`].
    #[must_use]
    pub fn with_memory_quota(mut self, quota: IsolateMemoryQuota) -> Self {
        self.memory_quota = quota;
        self
    }

    /// Sets the maximum number of dynamic atoms this sandbox may intern beyond its frozen base.
    #[must_use]
    pub fn with_atom_delta_limit(mut self, limit: u32) -> Self {
        self.atom_delta_limit = limit;
        self
    }

    /// Sets the [`ClockEntropyProvider`] governing guest time and PRNG entropy.
    #[must_use]
    pub fn with_clock_entropy(mut self, provider: ClockEntropyProvider) -> Self {
        self.clock_entropy = provider;
        self
    }

    /// Enables or disables eager Cranelift JIT compilation (`requires` the `jit` Cargo feature).
    #[must_use]
    pub fn with_jit(mut self, enabled: bool) -> Self {
        self.use_jit = enabled;
        self
    }

    /// Attaches an optional structured [`AuditSink`] alongside internal quota tracking.
    #[must_use]
    pub fn with_audit_sink(mut self, sink: Arc<dyn AuditSink>) -> Self {
        self.audit_sink = Some(sink);
        self
    }

    /// Sets which modules may be loaded once the sandbox is built, by
    /// [`ScriptSandbox::load_signed_beam`] or by a script that can reach
    /// `code:load_binary/3`. The default, [`CodeLoadPolicy::FrozenBootOnly`], refuses all
    /// of them. [`ScriptSandbox::load_beam`] is not affected.
    #[must_use]
    pub fn with_code_load_policy(mut self, policy: CodeLoadPolicy) -> Self {
        self.code_load = policy;
        self
    }

    /// Admits modules that `verifier` finds signed by a trusted key
    /// ([`CodeLoadPolicy::Ed25519Signed`]). Verifying needs the `crypto` Cargo feature;
    /// without it every signature is refused.
    #[must_use]
    pub fn with_signed_code_verifier(self, verifier: Arc<SignedCodeVerifier>) -> Self {
        self.with_code_load_policy(CodeLoadPolicy::Ed25519Signed { verifier })
    }

    /// Gives the sandbox's native functions `value`, replacing an earlier one of the same
    /// type. They read it with `env.extension::<T>()`; scripts cannot reach it.
    #[must_use]
    pub fn with_extension<T: std::any::Any + Send + Sync>(mut self, value: Arc<T>) -> Self {
        self.extensions.insert(value);
        self
    }

    /// Validates configuration, loads configured BEAM modules, enforces [`SandboxPolicy`], and
    /// returns a ready synchronous [`ScriptSandbox`].
    ///
    /// # Errors
    ///
    /// Returns [`ScriptSandboxError`] if `use_jit` is enabled without the `jit` feature, if any
    /// archive or module fails validation, if policy validation fails, or if snapshot restoration
    /// fails.
    pub fn build(self) -> Result<ScriptSandbox, ScriptSandboxError> {
        #[cfg(not(feature = "jit"))]
        if self.use_jit {
            return Err(ScriptSandboxError::JitUnavailable);
        }

        self.policy.validate_preemption(false, true)?;

        let counters = Arc::new(SandboxAuditCounters::default());
        let audit_bridge: Arc<dyn AuditSink> = Arc::new(SandboxAuditBridge {
            counters: Arc::clone(&counters),
            downstream: self.audit_sink,
        });

        let io_realm = VirtualIoRealm {
            clock_entropy: self.clock_entropy,
            code_load: self.code_load,
            ..VirtualIoRealm::strict_pure()
        };
        let isolate_id = IsolateId(NEXT_SANDBOX_ID.fetch_add(1, Ordering::Relaxed));
        let iso_cfg = IsolateConfig::new(isolate_id)
            .with_max_delta_atoms(self.atom_delta_limit as usize)
            .with_memory_quota(self.memory_quota)
            .with_io_realm(io_realm)
            .with_audit_sink(audit_bridge);

        let mut vm = if let Some(image) = &self.boot_image {
            VmIsolate::isolate_from_snapshot(image, iso_cfg)?
        } else {
            let _ = retain_core_bif_registrations();
            let frozen_base = cached_base_frozen_atoms()?;
            let seed = match iso_cfg.io_realm.clock_entropy {
                ClockEntropyProvider::DeterministicSim { entropy_seed, .. } => entropy_seed,
                _ => fresh_os_csprng_u64(),
            };
            let proc_limit = ProcessLimit::from_request(
                iso_cfg.memory_quota.max_processes.clamp(1_024, 1_048_576) as u64,
            )
            .unwrap_or(ProcessLimit::DEFAULT);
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
                slice_policy: iso_cfg.slice_policy,
            };
            let (atoms, st) = build_isolate_atoms_and_state(frozen_base, iso_cfg);
            let mut vm = st.enter_scope(|| {
                VmIsolate::with_config_and_atoms(vm_cfg, atoms, Some(Arc::clone(&st)))
            });
            if self.policy.surface >= SandboxSurface::VirtualNode {
                st.enter_scope(|| vm.preload_boot_support_modules())?;
            }
            st.apply_realm_policies(&mut vm)?;
            vm
        };

        // Synchronous `ScriptSandbox` runs on `SimCluster`'s virtual clock, so
        // `schedule = "thread"` reentrant BIFs are always rejected with `error:notsup`.
        vm.disable_reentrant_thread_workers();
        vm.extensions().insert_initial(self.extensions);

        let mut pending_loads: Vec<(String, Vec<u8>)> = Vec::new();
        let mut code_path = CodePath::new();
        let mut has_custom_code_path = false;

        if !self.embedded_apps.is_empty() {
            has_custom_code_path = true;
            let bundle = ApplicationBundle::new(self.embedded_apps.clone())?;
            bundle.install(&mut code_path);
            for app in bundle.applications() {
                let ebin = app.ebin_dir();
                for archive in code_path.embedded_archives() {
                    for stem in archive.module_stems_in_dir(&ebin) {
                        if let Some(bytes) = archive.read_module_bytes(&ebin, &stem) {
                            pending_loads.push((format!("{stem}.beam"), bytes));
                        }
                    }
                }
            }
        }

        for (zip_idx, zip_bytes) in self.app_zips.into_iter().enumerate() {
            has_custom_code_path = true;
            let root = format!("/__dream_script_zip__/{zip_idx}");
            let archive = EmbeddedArchive::from_zip_bytes(zip_bytes, root.clone());
            // Trigger central-directory validation immediately so corrupt archives fail at build().
            if archive.list_dir(Path::new(&root)).is_none() {
                return Err(ScriptSandboxError::InvalidArchive(
                    "corrupt or unsupported ZIP archive".to_owned(),
                ));
            }
            let archive_modules = collect_zip_beam_modules(&archive, Path::new(&root))?;
            for dir in &archive_modules.beam_dirs {
                code_path.add_pathz(dir.clone());
            }
            code_path.add_embedded_archive(archive);
            pending_loads.extend(archive_modules.modules);
        }

        if has_custom_code_path {
            vm.configure_code_path(code_path);
        }

        for (idx, pending) in self.beam_modules.into_iter().enumerate() {
            let label = pending
                .label
                .unwrap_or_else(|| format!("script_module_{idx}.beam"));
            pending_loads.push((label, pending.bytes));
        }

        // Enforce SandboxPolicy before loading any user `.beam` modules so `-on_load` hooks run sandboxed.
        vm.code_server().set_sandbox_policy(self.policy.clone());

        let mut loaded_mod_names = Vec::with_capacity(pending_loads.len());
        for (label, bytes) in pending_loads {
            let mod_name = vm.load_bytes(&bytes, &label)?;
            loaded_mod_names.push(mod_name);
        }

        #[cfg(feature = "jit")]
        if self.use_jit {
            let surface = self.policy.surface;
            let mut compiler = new_jit_compiler(surface)?;
            for mod_name in &loaded_mod_names {
                if let Some(mod_atom) = vm.atoms().lookup(mod_name) {
                    compile_current_module(&mut compiler, &vm, mod_atom)?;
                }
            }
            let backend =
                SyncScriptJitBackend::new(surface).map_err(ScriptSandboxError::JitCompile)?;
            vm.set_jit_backend(Some(Box::new(backend)));
        }

        Ok(ScriptSandbox {
            vm,
            use_jit: self.use_jit,
            counters,
        })
    }
}

#[cfg(feature = "jit")]
fn new_jit_compiler(
    surface: SandboxSurface,
) -> Result<dreamvm_core_jit::JitEngine, ScriptSandboxError> {
    dreamvm_core_jit::JitEngine::new_with_sandbox(false, true, surface)
        .map_err(|e| ScriptSandboxError::JitCompile(e.to_string()))
}

/// Compiles the current generation of `mod_atom`, except for what only the interpreter runs.
#[cfg(feature = "jit")]
fn compile_current_module(
    compiler: &mut dreamvm_core_jit::JitEngine,
    vm: &VmIsolate,
    mod_atom: u32,
) -> Result<(), ScriptSandboxError> {
    let cs = vm.code_server();
    let atoms = Some(&**vm.atoms());
    let Some(mod_id) = cs.active_id_of(mod_atom) else {
        return Ok(());
    };
    let Some(code_mod) = cs.get_by_id(mod_id) else {
        return Ok(());
    };
    if code_mod.uses_whole_module_jit() {
        if let Err(err) = compiler.get_or_compile_with_atoms(&cs, mod_id, atoms)
            && !err.leaves_interpreted()
        {
            return Err(ScriptSandboxError::JitCompile(err.to_string()));
        }
        return Ok(());
    }
    for fi in 0..code_mod.func_jit_slots().len() {
        if let Err(err) = compiler.get_or_compile_function_with_atoms(&cs, mod_id, fi, atoms)
            && !err.leaves_interpreted()
        {
            return Err(ScriptSandboxError::JitCompile(err.to_string()));
        }
    }
    Ok(())
}

fn load_failure(label: &str, err: &impl std::fmt::Debug) -> IsolateBootError {
    IsolateBootError::BeamLoad {
        label: label.to_owned(),
        detail: format!("{err:?}"),
    }
}

struct ExtractedZipModules {
    beam_dirs: Vec<PathBuf>,
    modules: Vec<(String, Vec<u8>)>,
}

fn collect_zip_beam_modules(
    archive: &EmbeddedArchive,
    root: &Path,
) -> Result<ExtractedZipModules, ScriptSandboxError> {
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    let mut beam_dirs = Vec::new();
    let mut modules = Vec::new();

    queue.push_back(root.to_path_buf());
    while let Some(dir) = queue.pop_front() {
        if !visited.insert(dir.clone()) {
            continue;
        }
        let stems = archive.module_stems_in_dir(&dir);
        if !stems.is_empty() {
            beam_dirs.push(dir.clone());
            for stem in stems {
                let bytes = archive.read_module_bytes(&dir, &stem).ok_or_else(|| {
                    ScriptSandboxError::InvalidArchive(format!(
                        "failed to inflate {stem}.beam from {}",
                        dir.display()
                    ))
                })?;
                modules.push((format!("{stem}.beam"), bytes));
            }
        }
        if let Some(children) = archive.list_dir(&dir) {
            for child in children {
                let child_path = dir.join(&child);
                if archive.list_dir(&child_path).is_some() {
                    queue.push_back(child_path);
                }
            }
        }
    }

    Ok(ExtractedZipModules { beam_dirs, modules })
}

mod sealed {
    use dreamvm_nif::core_codec::{BeamEncode, OwnedTerm};

    pub trait Sealed {}

    impl Sealed for () {}
    impl Sealed for Vec<OwnedTerm> {}
    impl Sealed for &Vec<OwnedTerm> {}
    impl Sealed for &[OwnedTerm] {}
    impl<const N: usize> Sealed for [OwnedTerm; N] {}
    impl<const N: usize> Sealed for &[OwnedTerm; N] {}

    macro_rules! impl_sealed_tuples {
        ($($name:ident),+ $(,)?) => {
            impl<$($name: BeamEncode),+> Sealed for ($($name,)+) {}
            impl<$($name: BeamEncode),+> Sealed for &($($name,)+) {}
        };
    }

    impl_sealed_tuples!(T0);
    impl_sealed_tuples!(T0, T1);
    impl_sealed_tuples!(T0, T1, T2);
    impl_sealed_tuples!(T0, T1, T2, T3);
    impl_sealed_tuples!(T0, T1, T2, T3, T4);
    impl_sealed_tuples!(T0, T1, T2, T3, T4, T5);
    impl_sealed_tuples!(T0, T1, T2, T3, T4, T5, T6);
    impl_sealed_tuples!(T0, T1, T2, T3, T4, T5, T6, T7);
}

/// Argument pack accepted by [`ScriptSandbox::eval_call`].
///
/// Implemented for `()`, Rust tuples `(T0,)` through `(T0, ..., T7)` (and references to them)
/// where each element implements [`BeamEncode`], and dynamic slices/arrays/vectors of
/// [`OwnedTerm`].
pub trait ScriptCallArgs: sealed::Sealed {
    /// Returns the number of BEAM arguments in this pack.
    fn arity(&self) -> usize;

    /// Encodes all arguments directly into `sink`.
    #[doc(hidden)]
    fn encode_all(&self, sink: &mut HeapMutSink<'_, '_>) -> Result<Vec<RawWord>, CoreEncodeError>;
}

impl ScriptCallArgs for () {
    fn arity(&self) -> usize {
        0
    }

    fn encode_all(&self, _sink: &mut HeapMutSink<'_, '_>) -> Result<Vec<RawWord>, CoreEncodeError> {
        Ok(Vec::new())
    }
}

impl ScriptCallArgs for &[OwnedTerm] {
    fn arity(&self) -> usize {
        self.len()
    }

    fn encode_all(&self, sink: &mut HeapMutSink<'_, '_>) -> Result<Vec<RawWord>, CoreEncodeError> {
        let mut out = Vec::with_capacity(self.len());
        for arg in *self {
            out.push(arg.encode_beam(sink)?);
        }
        Ok(out)
    }
}

impl ScriptCallArgs for Vec<OwnedTerm> {
    fn arity(&self) -> usize {
        self.len()
    }

    fn encode_all(&self, sink: &mut HeapMutSink<'_, '_>) -> Result<Vec<RawWord>, CoreEncodeError> {
        self.as_slice().encode_all(sink)
    }
}

impl ScriptCallArgs for &Vec<OwnedTerm> {
    fn arity(&self) -> usize {
        self.len()
    }

    fn encode_all(&self, sink: &mut HeapMutSink<'_, '_>) -> Result<Vec<RawWord>, CoreEncodeError> {
        self.as_slice().encode_all(sink)
    }
}

impl<const N: usize> ScriptCallArgs for [OwnedTerm; N] {
    fn arity(&self) -> usize {
        N
    }

    fn encode_all(&self, sink: &mut HeapMutSink<'_, '_>) -> Result<Vec<RawWord>, CoreEncodeError> {
        self.as_slice().encode_all(sink)
    }
}

impl<const N: usize> ScriptCallArgs for &[OwnedTerm; N] {
    fn arity(&self) -> usize {
        N
    }

    fn encode_all(&self, sink: &mut HeapMutSink<'_, '_>) -> Result<Vec<RawWord>, CoreEncodeError> {
        self.as_slice().encode_all(sink)
    }
}

macro_rules! impl_script_call_args_tuple {
    ($count:expr => $(($idx:tt, $name:ident)),+ $(,)?) => {
        impl<$($name: BeamEncode),+> ScriptCallArgs for ($($name,)+) {
            fn arity(&self) -> usize {
                $count
            }

            fn encode_all(
                &self,
                sink: &mut HeapMutSink<'_, '_>,
            ) -> Result<Vec<RawWord>, CoreEncodeError> {
                Ok(vec![$(self.$idx.encode_beam(sink)?),+])
            }
        }

        impl<$($name: BeamEncode),+> ScriptCallArgs for &($($name,)+) {
            fn arity(&self) -> usize {
                $count
            }

            fn encode_all(
                &self,
                sink: &mut HeapMutSink<'_, '_>,
            ) -> Result<Vec<RawWord>, CoreEncodeError> {
                Ok(vec![$(self.$idx.encode_beam(sink)?),+])
            }
        }
    };
}

impl_script_call_args_tuple!(1 => (0, T0));
impl_script_call_args_tuple!(2 => (0, T0), (1, T1));
impl_script_call_args_tuple!(3 => (0, T0), (1, T1), (2, T2));
impl_script_call_args_tuple!(4 => (0, T0), (1, T1), (2, T2), (3, T3));
impl_script_call_args_tuple!(5 => (0, T0), (1, T1), (2, T2), (3, T3), (4, T4));
impl_script_call_args_tuple!(6 => (0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5));
impl_script_call_args_tuple!(7 => (0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6));
impl_script_call_args_tuple!(8 => (0, T0), (1, T1), (2, T2), (3, T3), (4, T4), (5, T5), (6, T6), (7, T7));

/// Synchronous, Tokio-free BEAM script sandbox executing on the calling Rust thread.
///
/// A `ScriptSandbox` owns one isolated single-scheduler [`VmIsolate`] configured with a
/// capability-bounded [`SandboxPolicy`], [`IsolateMemoryQuota`], and split atom table,
/// requiring zero Tokio runtime and spawning zero background VM threads.
pub struct ScriptSandbox {
    vm: VmIsolate,
    /// Whether [`Self::load_beam`] compiles what it loads.
    use_jit: bool,
    counters: Arc<SandboxAuditCounters>,
}

impl std::fmt::Debug for ScriptSandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptSandbox")
            .field("isolate_id", &self.vm.isolate_id())
            .field("policy", &self.vm.code_server().sandbox_policy())
            .field("memory", &self.memory_snapshot())
            .field("remaining_atom_delta", &self.remaining_atom_delta())
            .finish()
    }
}

impl Drop for ScriptSandbox {
    fn drop(&mut self) {
        self.reset_heap();
    }
}

impl ScriptSandbox {
    /// Creates a new [`ScriptSandboxBuilder`] with default [`SandboxSurface::PureScript`] settings.
    #[must_use]
    pub fn builder() -> ScriptSandboxBuilder {
        ScriptSandboxBuilder::new()
    }

    /// Returns the active [`SandboxPolicy`] enforced by this sandbox.
    #[must_use]
    pub fn policy(&self) -> SandboxPolicy {
        self.vm.code_server().sandbox_policy()
    }

    /// Stores `value` for the sandbox's native functions, replacing an earlier one of the
    /// same type.
    ///
    /// # Errors
    ///
    /// None while the sandbox exists: its extensions close when it is dropped.
    pub fn insert_extension<T: std::any::Any + Send + Sync>(
        &self,
        value: T,
    ) -> Result<(), ExtensionError> {
        self.vm.insert_extension(value)
    }

    /// The `T` the sandbox's native functions read, if there is one.
    #[must_use]
    pub fn extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.vm.extension()
    }

    /// Loads a `.beam` module the host trusts, and returns its name.
    ///
    /// The bytes need no signature, and the module replaces a loaded one of the same name.
    /// Its code still runs under the [`SandboxPolicy`], and counts against the sandbox's
    /// memory and atom quotas. An `on_load` function may use [`SandboxPolicy::max_fuel`]
    /// reductions. With [`ScriptSandboxBuilder::with_jit`], the module is compiled to
    /// native code before this returns.
    ///
    /// For modules from elsewhere, use [`Self::load_signed_beam`].
    ///
    /// # Errors
    ///
    /// - [`ScriptSandboxError::Vm`] for invalid bytes, an `on_load` function that did not
    ///   return `ok`, or a module whose previous version a process still runs after a
    ///   second replacement ([`Self::reset_heap`] ends such processes).
    /// - [`ScriptSandboxError::LoadStopped`] when the load reaches a limit of the sandbox.
    /// - [`ScriptSandboxError::JitCompile`] if compiling fails. The module stays loaded.
    pub fn load_beam(&mut self, beam_bytes: &[u8]) -> Result<Atom, ScriptSandboxError> {
        self.load_module(beam_bytes, "script_module.beam")
    }

    /// Loads a signed `.beam` module if the sandbox's [`CodeLoadPolicy`] admits it, and
    /// returns its name.
    ///
    /// `envelope` is either the output of
    /// [`attach_signed_beam_envelope`](crate::attach_signed_beam_envelope), or plain `.beam`
    /// bytes whose signature was registered with
    /// [`SignedCodeVerifier::register_detached_signature`]. A refused module is never
    /// decoded, so it uses none of the sandbox's atoms. A module the VM itself started with
    /// cannot be replaced. Otherwise this behaves like [`Self::load_beam`].
    ///
    /// # Errors
    ///
    /// [`ScriptSandboxError::Vm`] when the policy refuses the module, as it always does
    /// without [`ScriptSandboxBuilder::with_signed_code_verifier`], and as
    /// [`Self::load_beam`].
    pub fn load_signed_beam(&mut self, envelope: &[u8]) -> Result<Atom, ScriptSandboxError> {
        let (name, beam_bytes) = self.vm.verify_signed_beam_envelope(envelope)?;
        self.load_module(beam_bytes, &name)
    }

    fn load_module(&mut self, beam_bytes: &[u8], label: &str) -> Result<Atom, ScriptSandboxError> {
        if let Some(err) = self.terminated_error() {
            return Err(ScriptSandboxError::LoadStopped(err));
        }
        let memory_refusals = self.counters.memory_refusals.load(Ordering::Relaxed);
        let atom_exhaustions = self.counters.atom_exhaustions.load(Ordering::Relaxed);
        let mod_atom = self.install_module(beam_bytes, label).map_err(|err| {
            let stopped = if let Some(stopped) = self.terminated_error() {
                stopped
            } else if self.counters.atom_exhaustions.load(Ordering::Relaxed) > atom_exhaustions {
                ScriptEvalError::AtomLimitExceeded
            } else if self.counters.memory_refusals.load(Ordering::Relaxed) > memory_refusals {
                ScriptEvalError::MemoryQuotaExceeded
            } else {
                return err;
            };
            ScriptSandboxError::LoadStopped(stopped)
        })?;
        if self.use_jit {
            self.compile_module_for_jit(mod_atom)?;
        }
        resolve_erly_atom(self.vm.atoms(), RawWord::atom(mod_atom))
            .map_err(|err| load_failure(label, &err).into())
    }

    /// Makes the module current, after its `on_load` function if it has one.
    fn install_module(
        &mut self,
        beam_bytes: &[u8],
        label: &str,
    ) -> Result<u32, ScriptSandboxError> {
        let cs = self.vm.code_server();
        let load_options = cs.load_options();
        // Decode the module inside the quota scope so its OriginAlloc memory
        // is charged against the isolate's code budget. Without this, a module
        // without `-on_load` could become current with no admission check.
        let iso_state = self.vm.isolate_state().cloned();
        let decode = || load_beam_module_with(beam_bytes, self.vm.atoms(), load_options);
        let module = match &iso_state {
            Some(st) => st.enter_scope(|| {
                let before_total = st.quota_account.total_live_bytes();
                let module = decode().map_err(|err| load_failure(label, &err))?;
                let after_total = st.quota_account.total_live_bytes();
                if !st.quota_account.would_fit_total_bytes(0) {
                    st.quota_account.record_total_bytes_refusal(
                        after_total.saturating_sub(before_total),
                        after_total,
                    );
                    drop(module);
                    return Err(ScriptSandboxError::LoadStopped(
                        ScriptEvalError::MemoryQuotaExceeded,
                    ));
                }
                Ok(module)
            })?,
            None => decode().map_err(|err| load_failure(label, &err))?,
        };
        let mod_atom = module.name_atom;
        let owner = self
            .with_sim_in_scope(|sim| {
                sim.clear_halt_status();
                if cs.needs_purge(mod_atom) {
                    sim.soft_purge_atom(mod_atom);
                }
                sim.stage_beam_on_load(module)
            })
            .map_err(|err| load_failure(label, &err))?;
        let Some(owner) = owner else {
            return Ok(mod_atom);
        };

        let budget_reds = self.policy().max_fuel.unwrap_or(DEFAULT_ON_LOAD_FUEL);
        self.with_sim_in_scope(|sim| sim.set_target_actor(Some(owner)));
        let step = self.vm.drive_cluster_with_fuel(budget_reds);
        // This also ends an `on_load` function that is still running.
        let loaded = self.with_sim_in_scope(|sim| {
            sim.set_target_actor(None);
            let loaded = sim.finish_staged_on_load(mod_atom, owner);
            sim.clear_halt_status();
            loaded.map(drop).map_err(|err| load_failure(label, &err))
        });
        self.vm.drain_resource_finalizers();
        match (loaded, step?) {
            (Ok(()), _) => Ok(mod_atom),
            (Err(_), ClusterFuelStep::FuelExhausted { .. }) => Err(
                ScriptSandboxError::LoadStopped(ScriptEvalError::FuelExhausted { budget_reds }),
            ),
            (Err(err), _) => Err(err.into()),
        }
    }

    /// Runs `f` on the sandbox's scheduler, charged to its quotas.
    fn with_sim_in_scope<R>(&mut self, f: impl FnOnce(&mut SimCluster) -> R) -> R {
        let st = self.vm.isolate_state().cloned();
        let sim = self
            .vm
            .sim_cluster_mut()
            .expect("ScriptSandbox always runs in single-scheduler mode");
        match st {
            Some(st) => st.enter_scope(|| f(sim)),
            None => f(sim),
        }
    }

    /// Compiles the module's current generation to native code. Functions the compiler does
    /// not support stay interpreted.
    #[cfg_attr(not(feature = "jit"), allow(clippy::unused_self))]
    fn compile_module_for_jit(&mut self, mod_atom: u32) -> Result<(), ScriptSandboxError> {
        #[cfg(feature = "jit")]
        {
            let mut compiler = new_jit_compiler(self.policy().surface)?;
            compile_current_module(&mut compiler, &self.vm, mod_atom)
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = mod_atom;
            Err(ScriptSandboxError::JitUnavailable)
        }
    }

    /// Returns a point-in-time [`IsolateMemorySnapshot`] of live and peak isolate allocations.
    #[must_use]
    pub fn memory_snapshot(&self) -> IsolateMemorySnapshot {
        self.vm.isolate_quota_snapshot().unwrap_or_default()
    }

    /// Returns how many additional dynamic atoms this sandbox may intern before hitting its limit.
    #[must_use]
    pub fn remaining_atom_delta(&self) -> usize {
        let atoms = self.vm.atoms();
        match atoms.delta_cap() {
            Some(cap) => (cap as usize).saturating_sub(atoms.delta_len()),
            None => usize::MAX,
        }
    }

    /// Returns `true` when Cranelift JIT execution is attached to this sandbox.
    #[must_use]
    pub fn has_jit(&self) -> bool {
        self.vm.has_jit_backend()
    }

    /// Evaluates `module:function(args...)` synchronously on the calling Rust thread under a strict
    /// `max_fuel_reds` reduction budget, decoding the return value into `Out`.
    ///
    /// # Errors
    ///
    /// Returns [`ScriptEvalError`] if arguments fail to encode, the target MFA is undefined or
    /// disallowed by [`SandboxPolicy`], fuel or memory/atom quotas are exceeded, the script raises
    /// an uncaught exception, or the return term does not decode as `Out`.
    pub fn eval_call<Args, Out>(
        &mut self,
        module: &str,
        function: &str,
        args: Args,
        max_fuel_reds: u64,
    ) -> Result<Out, ScriptEvalError>
    where
        Args: ScriptCallArgs,
        Out: for<'a> BeamDecode<'a>,
    {
        let detached = self.eval_call_detached(module, function, &args, max_fuel_reds)?;
        let cs = self.vm.code_server();
        let atoms = self.vm.atoms();
        // The result leaves the sandbox as a host-owned copy; the sandbox's own
        // copy, binaries included, is released under its quota.
        let exported = detached.with_own_binaries();
        self.vm.release_in_scope(detached);
        let mut owner = RegionOwner::with_literals(64, 16, cs.global_literals());
        let word = exported.materialize_into(&mut owner);
        let scratch = TurnByteScratch::new();
        owner
            .with_turn_read(word, |read, bw| {
                let dec = TurnDecoder::new(read, atoms, &scratch)
                    .with_vm_arcs(atoms, None, Some(&cs.nodes))
                    .with_shared_cold_table(&cs.resources)
                    .with_node_table(&cs.nodes);
                Out::decode_beam(&dec, bw)
            })
            .ok_or(ScriptEvalError::Decode(CoreDecodeError::WrongType {
                expected: "valid BEAM term",
                actual: "unreadable term",
            }))?
            .map_err(ScriptEvalError::Decode)
    }

    /// Evaluates `module:function(args...)` synchronously and returns the raw [`OwnedTerm`].
    ///
    /// # Errors
    ///
    /// Returns [`ScriptEvalError`] on encoding, policy/undef, fuel, quota, or BEAM exception errors.
    pub fn eval_call_raw(
        &mut self,
        module: &str,
        function: &str,
        args: &[OwnedTerm],
        max_fuel_reds: u64,
    ) -> Result<OwnedTerm, ScriptEvalError> {
        self.eval_call(module, function, args, max_fuel_reds)
    }

    /// Kills and reaps any residual BEAM processes and drains cold resource finalizers so live
    /// actor heaps and off-heap binaries are reclaimed immediately.
    ///
    /// Returns `true` once every process and queued spawn is gone. Retirement delivers
    /// kill signals without running guest code, so it also succeeds on a sandbox the
    /// memory quota has terminated; every further call there is refused without
    /// starting a process.
    pub fn reset_heap(&mut self) -> bool {
        self.retire(None)
    }

    fn eval_call_detached<Args: ScriptCallArgs>(
        &mut self,
        module: &str,
        function: &str,
        args: &Args,
        max_fuel_reds: u64,
    ) -> Result<DetachedTerm, ScriptEvalError> {
        // A terminated sandbox schedules nothing, so every call is refused with the
        // reason that terminated it, ahead of any other check.
        if let Some(err) = self.terminated_error() {
            return Err(err);
        }
        if module.is_empty() || module.chars().count() > 255 {
            return Err(ScriptEvalError::InvalidInput(format!(
                "invalid BEAM module name {module:?}"
            )));
        }
        if function.is_empty() || function.chars().count() > 255 {
            return Err(ScriptEvalError::InvalidInput(format!(
                "invalid BEAM function name {function:?}"
            )));
        }
        let arity = args.arity();
        let Ok(arity_u8) = u8::try_from(arity) else {
            return Err(ScriptEvalError::InvalidInput(format!(
                "BEAM call arity {arity} exceeds 255"
            )));
        };
        let cs = self.vm.code_server();
        let effective_fuel_reds = match cs.sandbox_policy().max_fuel {
            Some(cap) => max_fuel_reds.min(cap),
            None => max_fuel_reds,
        };
        if effective_fuel_reds == 0 {
            return Err(ScriptEvalError::FuelExhausted { budget_reds: 0 });
        }

        match self.check_top_level_mfa(module, function, arity_u8) {
            TopLevelMfaCheck::Allowed => {}
            TopLevelMfaCheck::PolicyDenied => {
                if let Some(st) = self.vm.isolate_state() {
                    st.quota_account
                        .notify_mfa_denied(module, function, arity_u8);
                }
                return Err(ScriptEvalError::Undef {
                    module: module.to_owned(),
                    function: function.to_owned(),
                    arity,
                });
            }
            TopLevelMfaCheck::Undef => {
                return Err(ScriptEvalError::Undef {
                    module: module.to_owned(),
                    function: function.to_owned(),
                    arity,
                });
            }
        }

        let atoms = Arc::clone(self.vm.atoms());
        let before_refusals = self.counters.memory_refusals.load(Ordering::Relaxed);
        let before_atom_exhaustions = self.counters.atom_exhaustions.load(Ordering::Relaxed);

        let det_args = match self.encode_args_detached(args, &cs, &atoms) {
            Ok(det) => det,
            Err(err) => {
                if let Some(term_err) = self.terminated_error() {
                    return Err(term_err);
                }
                return Err(err);
            }
        };

        let pid = if let Some(st) = self.vm.isolate_state().cloned() {
            st.enter_scope(|| {
                let sim = self
                    .vm
                    .sim_cluster_mut()
                    .expect("ScriptSandbox always runs in single-scheduler mode");
                let pid = sim.spawn_beam_mfa(module, function, &det_args);
                drop(det_args);
                pid
            })
        } else {
            let sim = self
                .vm
                .sim_cluster_mut()
                .expect("ScriptSandbox always runs in single-scheduler mode");
            let pid = sim.spawn_beam_mfa(module, function, &det_args);
            drop(det_args);
            pid
        };

        if let Some(sim) = self.vm.sim_cluster_mut() {
            sim.clear_halt_status();
            sim.set_target_actor(Some(pid));
        }

        let step = self
            .vm
            .drive_cluster_with_fuel(effective_fuel_reds)
            .map_err(|err| ScriptEvalError::InvalidInput(err.to_string()))?;

        if let Some(sim) = self.vm.sim_cluster_mut() {
            sim.set_target_actor(None);
        }

        let after_refusals = self.counters.memory_refusals.load(Ordering::Relaxed);
        let after_atom_exhaustions = self.counters.atom_exhaustions.load(Ordering::Relaxed);
        let hit_mem_refusal = after_refusals > before_refusals;
        let hit_atom_exhaust = after_atom_exhaustions > before_atom_exhaustions;

        match step {
            ClusterFuelStep::FuelExhausted { .. } => {
                self.cleanup_failed_call(pid);
                Err(ScriptEvalError::FuelExhausted {
                    budget_reds: effective_fuel_reds,
                })
            }
            ClusterFuelStep::QuotaTerminated { .. } => {
                self.cleanup_failed_call(pid);
                // The latched reason, so the next call reports the same one.
                Err(self
                    .terminated_error()
                    .unwrap_or(ScriptEvalError::MemoryQuotaExceeded))
            }
            ClusterFuelStep::Halted { status, .. } => {
                self.cleanup_failed_call(pid);
                let mut owner = RegionOwner::with_literals(32, 0, cs.global_literals());
                let halt_atom = RawWord::atom(atoms.intern("halt"));
                let code_word = RawWord::small(i64::from(status));
                let tup = owner
                    .try_alloc_tuple(&[halt_atom, code_word])
                    .unwrap_or(halt_atom);
                let scratch = TurnByteScratch::new();
                let reason = owner
                    .with_turn_read(tup, |read, bw| {
                        let dec = TurnDecoder::new(read, &atoms, &scratch).with_vm_arcs(
                            &atoms,
                            None,
                            Some(&cs.nodes),
                        );
                        OwnedTerm::decode_beam(&dec, bw)
                    })
                    .ok_or(ScriptEvalError::Decode(CoreDecodeError::WrongType {
                        expected: "valid BEAM term",
                        actual: "unreadable term",
                    }))?
                    .map_err(ScriptEvalError::Decode)?;
                Err(ScriptEvalError::Exception {
                    class: "exit".to_owned(),
                    reason,
                })
            }
            ClusterFuelStep::TargetCompleted { .. } | ClusterFuelStep::Quiescent { .. } => {
                let rec = self
                    .vm
                    .sim_cluster_mut()
                    .and_then(|sim| sim.take_completed_record(pid));
                let Some(mut rec) = rec else {
                    self.cleanup_failed_call(pid);
                    return Err(ScriptEvalError::Blocked);
                };

                if let Some(ret) = rec.normal_return.take() {
                    self.vm.release_in_scope(rec);
                    return Ok(ret);
                }

                // With no raise recorded, an exit signal ended the process.
                let (cls_atom, rsn_det) = rec.uncaught_exception.take().unwrap_or_else(|| {
                    let reason = core::mem::replace(
                        &mut rec.exit_reason,
                        DetachedTerm::immediate(RawWord::nil()),
                    );
                    (ATOM_EXIT, reason)
                });
                let class = atoms
                    .resolve(cls_atom)
                    .unwrap_or_else(|| "error".to_owned());

                let exported = rsn_det.with_own_binaries();
                self.vm.release_in_scope((rec, rsn_det));
                let mut owner = RegionOwner::with_literals(64, 16, cs.global_literals());
                let word = exported.materialize_into(&mut owner);
                let system_limit_atom = atoms.lookup("system_limit");

                // A call that ended because the quota terminated the sandbox reports
                // the reason every later call will.
                let quota_killed = cls_atom == ATOM_EXIT
                    && word
                        .as_atom()
                        .is_some_and(|a| atoms.lookup("killed") == Some(a));
                let system_limit = cls_atom == ATOM_ERROR
                    && atoms
                        .lookup("system_limit")
                        .is_some_and(|sys| word.as_atom() == Some(sys));
                if (quota_killed || system_limit)
                    && let Some(err) = self.terminated_error()
                {
                    return Err(err);
                }

                // A raised reason too large for the quota kills the process.
                if hit_mem_refusal
                    && cls_atom == ATOM_EXIT
                    && word
                        .as_atom()
                        .is_some_and(|a| atoms.lookup("killed") == Some(a))
                {
                    return Err(ScriptEvalError::MemoryQuotaExceeded);
                }
                if cls_atom == ATOM_ERROR
                    && system_limit_atom.is_some_and(|sys| word.as_atom() == Some(sys))
                {
                    if hit_atom_exhaust
                        || (hit_mem_refusal
                            && self
                                .vm
                                .isolate_state()
                                .and_then(|st| st.quota_account.last_refusal_kind())
                                == Some(IsolateQuotaKind::AtomBytes))
                    {
                        return Err(ScriptEvalError::AtomLimitExceeded);
                    }
                    if hit_mem_refusal
                        || self
                            .vm
                            .isolate_state()
                            .is_some_and(|st| st.quota_account.is_terminated_by_quota())
                    {
                        return Err(ScriptEvalError::MemoryQuotaExceeded);
                    }
                }

                let scratch = TurnByteScratch::new();
                let reason = owner
                    .with_turn_read(word, |read, bw| {
                        let dec = TurnDecoder::new(read, &atoms, &scratch)
                            .with_vm_arcs(&atoms, None, Some(&cs.nodes))
                            .with_shared_cold_table(&cs.resources)
                            .with_node_table(&cs.nodes);
                        OwnedTerm::decode_beam(&dec, bw)
                    })
                    .ok_or(ScriptEvalError::Decode(CoreDecodeError::WrongType {
                        expected: "valid BEAM term",
                        actual: "unreadable term",
                    }))?
                    .map_err(ScriptEvalError::Decode)?;

                Err(ScriptEvalError::Exception { class, reason })
            }
        }
    }

    fn encode_args_detached<Args: ScriptCallArgs>(
        &self,
        args: &Args,
        cs: &Arc<dreamvm_core_code::CodeServer>,
        atoms: &Arc<AtomTable>,
    ) -> Result<Vec<DetachedTerm>, ScriptEvalError> {
        let encode_and_detach = || -> Result<Vec<DetachedTerm>, ScriptEvalError> {
            let mut owner = RegionOwner::with_literals(256, 64, cs.global_literals());
            let mut encode_err: Option<CoreEncodeError> = None;
            let result = owner.with_heap_mut(|heap| {
                let mut sink = HeapMutSink::new(heap, atoms)
                    .with_shared_cold_table(&cs.resources)
                    .with_node_table(&cs.nodes);
                match args.encode_all(&mut sink) {
                    Ok(words) => words,
                    Err(err) => {
                        encode_err = Some(err);
                        Vec::new()
                    }
                }
            });
            if let Some(err) = encode_err {
                return Err(ScriptEvalError::Encode(err));
            }
            let (mut words, ov) =
                result.ok_or(ScriptEvalError::Encode(CoreEncodeError::SystemLimit))?;
            if let Some(overflow) = ov {
                owner.absorb_overflow(overflow, 0, &mut words);
            }
            let mut det_args = Vec::with_capacity(words.len());
            for w in words {
                det_args.push(DetachedTerm::from_owner(&mut owner, w));
            }
            drop(owner);
            Ok(det_args)
        };

        if let Some(st) = self.vm.isolate_state() {
            st.enter_scope(encode_and_detach)
        } else {
            encode_and_detach()
        }
    }

    fn cleanup_failed_call(&mut self, pid: RawWord) {
        let retired = self.retire(Some(pid));
        debug_assert!(retired, "a failed call's process must be retired");
        if self.policy().surface != SandboxSurface::PureScript {
            let reset = self.reset_heap();
            debug_assert!(reset, "a failed call's children must be retired");
        }
    }

    /// Kills `only`, or every process when `None`, and drops every completion record.
    ///
    /// The kills are serviced by draining signals and queued spawns, never by
    /// scheduling, so no guest code runs and a quota-terminated sandbox retires too.
    /// Returns whether the targets, and every spawn still queued, are gone.
    fn retire(&mut self, only: Option<RawWord>) -> bool {
        let iso_st = self.vm.isolate_state().cloned();
        let mut run_retire = || {
            let retired = self.vm.sim_cluster_mut().is_none_or(|sim| {
                sim.set_target_actor(None);
                let settled = |sim: &SimCluster| {
                    !has_queued_spawns(sim)
                        && live_actor_pids(sim)
                            .iter()
                            .all(|pid| only.is_some_and(|only| only != *pid))
                };
                for _ in 0..RETIRE_ROUNDS {
                    // Queued spawns become actors first, so the kill reaches them.
                    for shard in &mut sim.shards {
                        shard.drain_spawns_and_signals();
                    }
                    if settled(sim) {
                        break;
                    }
                    let targets = match only {
                        Some(pid) => vec![pid],
                        None => live_actor_pids(sim),
                    };
                    for pid in targets {
                        sim.abort_call_actor(pid);
                    }
                }
                sim.clear_completed_records();
                sim.clear_halt_status();
                settled(sim)
            });
            self.vm.drain_resource_finalizers();
            retired
        };
        if let Some(st) = iso_st {
            st.enter_scope(run_retire)
        } else {
            run_retire()
        }
    }

    /// The error every call returns once the memory quota has terminated the sandbox.
    fn terminated_error(&self) -> Option<ScriptEvalError> {
        let account = &self.vm.isolate_state()?.quota_account;
        account.is_terminated_by_quota().then(|| {
            if account.last_refusal_kind() == Some(IsolateQuotaKind::AtomBytes) {
                ScriptEvalError::AtomLimitExceeded
            } else {
                ScriptEvalError::MemoryQuotaExceeded
            }
        })
    }

    fn check_top_level_mfa(&self, module: &str, function: &str, arity: u8) -> TopLevelMfaCheck {
        let cs = self.vm.code_server();
        let atoms = self.vm.atoms();
        let policy = cs.sandbox_policy();

        if !policy
            .allowed_modules
            .allows_module_call(policy.surface, module)
            || (required_surface_for_mfa(module, function, arity) as u8) > (policy.surface as u8)
        {
            return TopLevelMfaCheck::PolicyDenied;
        }

        if let Some(slot) = CoreBifRegistry::resolve_by_names(module, function, arity) {
            return if policy.bif_mask.is_slot_allowed(slot) {
                TopLevelMfaCheck::Allowed
            } else {
                TopLevelMfaCheck::PolicyDenied
            };
        }

        if let (Some(mod_atom), Some(fun_atom)) = (atoms.lookup(module), atoms.lookup(function))
            && cs.resolve_export(mod_atom, fun_atom, arity).is_some()
        {
            return if cs.is_mfa_surface_allowed(atoms, mod_atom, fun_atom, arity) {
                TopLevelMfaCheck::Allowed
            } else {
                TopLevelMfaCheck::PolicyDenied
            };
        }

        if dreamvm_bif_stdlib::is_canonical_bif(module, function, u32::from(arity))
            || dreamvm_core_exec::beam_ops::is_standalone_erlang_export(
                module,
                function,
                usize::from(arity),
            )
        {
            TopLevelMfaCheck::Allowed
        } else {
            TopLevelMfaCheck::Undef
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TopLevelMfaCheck {
    Allowed,
    PolicyDenied,
    Undef,
}

/// Type-level proof helper ensuring `NodeIdentityTable` / `SharedColdResourceTable` imports
/// stay aligned with [`VmIsolate`].
const _: fn(&NodeIdentityTable, &SharedColdResourceTable) = |_, _| {};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct VecAuditSink(Mutex<Vec<AuditEvent>>);
    impl AuditSink for VecAuditSink {
        fn record(&self, record: AuditRecord) {
            self.0.lock().unwrap().push(record.event);
        }
    }

    fn compile_erl(mod_name: &str, src: &str) -> Vec<u8> {
        let dir = std::env::temp_dir().join(format!(
            "dreamvm_script_sandbox_test_{}_{mod_name}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let erl = dir.join(format!("{mod_name}.erl"));
        std::fs::write(&erl, src).unwrap();
        let otp = dreamvm_test_toolchain::OtpInstallation::discover()
            .expect("pinned OTP installation required");
        let erlc = otp.executable("erlc").expect("erlc");
        let out = dreamvm_test_toolchain::output_bounded(
            std::process::Command::new(erlc)
                .args(["-o", dir.to_str().unwrap(), erl.to_str().unwrap()])
                .env("ERL_CRASH_DUMP", "/dev/null"),
            std::time::Duration::from_secs(20),
        );
        assert!(out.status.success(), "erlc failed: {out:?}");
        let bytes = std::fs::read(dir.join(format!("{mod_name}.beam"))).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        bytes
    }

    #[test]
    fn script_sandbox_repeated_calls_do_not_drift_quota_bytes_and_audit_blocked_mfas() {
        let probe_src = r#"-module(sb_audit_drift_probe).
-export([echo_bin/1, try_blocked_mfas/0]).

echo_bin(Bin) when is_binary(Bin) ->
    <<Bin/binary, Bin/binary>>.

expect_undef(F) ->
    try F() of
        V -> {unexpected, V}
    catch
        error:undef -> undef
    end.

try_blocked_mfas() ->
    undef = expect_undef(fun() -> os:cmd("echo hi") end),
    undef = expect_undef(fun() -> erlang:open_port({spawn, "echo"}, []) end),
    undef = expect_undef(fun() -> file:read_file("/etc/hostname") end),
    undef = expect_undef(fun() -> gen_tcp:connect("127.0.0.1", 1, []) end),
    42.
"#;
        let beam = compile_erl("sb_audit_drift_probe", probe_src);
        let sink = Arc::new(VecAuditSink(Mutex::new(Vec::new())));

        let mut sb = ScriptSandbox::builder()
            .with_beam_module_named("sb_audit_drift_probe", beam)
            .with_audit_sink(Arc::clone(&sink) as Arc<dyn AuditSink>)
            .build()
            .expect("build ScriptSandbox");

        // 1. Repeated calls with binary arguments must not drift `IsolateQuotaAccount` bytes
        //    once the single-slot recycled heap pool is warmed up.
        let payload = "a".repeat(1024);
        let expected = "a".repeat(2048);
        for _ in 0..2 {
            let _: String = sb
                .eval_call(
                    "sb_audit_drift_probe",
                    "echo_bin",
                    (payload.clone(),),
                    50_000,
                )
                .expect("warmup call");
        }
        let baseline_snap = sb.memory_snapshot();
        assert_eq!(baseline_snap.binary_bytes, 0);
        let baseline = baseline_snap.total_bytes();

        for _ in 0..25 {
            let out: String = sb
                .eval_call(
                    "sb_audit_drift_probe",
                    "echo_bin",
                    (payload.clone(),),
                    50_000,
                )
                .expect("echo_bin call");
            assert_eq!(out, expected);
        }
        let after_snap = sb.memory_snapshot();
        assert_eq!(after_snap.binary_bytes, 0);
        let after = after_snap.total_bytes();
        assert_eq!(
            after, baseline,
            "IsolateQuotaAccount live bytes drifted across repeated ScriptSandbox calls: baseline={baseline_snap:?}, after={after_snap:?}"
        );

        // 2. Blocked external MFAs in PureScript must emit structured AuditEvents before raising `undef`.
        let res: i64 = sb
            .eval_call("sb_audit_drift_probe", "try_blocked_mfas", (), 50_000)
            .expect("try_blocked_mfas");
        assert_eq!(res, 42);

        let events = sink.0.lock().unwrap().clone();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AuditEvent::PortDenied { kind, .. } if kind == "os:cmd/1")),
            "expected PortDenied audit for os:cmd/1, got {events:?}"
        );
        assert!(
            events.iter().any(
                |e| matches!(e, AuditEvent::PortDenied { kind, .. } if kind == "erlang:open_port/2")
            ),
            "expected PortDenied audit for erlang:open_port/2, got {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AuditEvent::VfsDenied { op, .. } if op == "file:read_file/1")),
            "expected VfsDenied audit for file:read_file/1, got {events:?}"
        );
        assert!(
            events.iter().any(
                |e| matches!(e, AuditEvent::NetEgressDenied { op, .. } if op == "gen_tcp:connect/3")
            ),
            "expected NetEgressDenied audit for gen_tcp:connect/3, got {events:?}"
        );
    }

    const OUTCOME_PROBE: &str = r#"-module(sb_outcome_probe).
-export([spin/0, wait_forever/0, bomb/0, noop/0, leave_child/0, atom_bomb/1]).

spin() -> spin().
wait_forever() -> receive never_sent -> ok end.
bomb() -> binary:copy(<<0>>, 4 * 1024 * 1024).
noop() -> 1.
leave_child() ->
    _ = spawn(fun() -> receive never_sent -> ok end end),
    ok.
atom_bomb(N) -> atom_bomb(N, <<0:(200 * 8)>>).
atom_bomb(0, _) -> ok;
atom_bomb(N, Pad) ->
    _ = binary_to_atom(<<Pad/binary, N:32>>, latin1),
    atom_bomb(N - 1, Pad).
"#;

    fn live(sb: &mut ScriptSandbox) -> usize {
        live_actor_pids(sb.vm.sim_cluster_mut().expect("single-scheduler sandbox")).len()
    }

    #[test]
    fn fuel_exhaustion_reports_the_budget_the_policy_enforced() {
        let beam = compile_erl("sb_outcome_probe", OUTCOME_PROBE);
        let mut sb = ScriptSandbox::builder()
            .with_beam_module_named("sb_outcome_probe", beam)
            .with_policy(SandboxPolicy {
                max_fuel: Some(2_000),
                ..SandboxPolicy::pure_script()
            })
            .build()
            .expect("build");
        // Asking for more than the policy allows spends, and reports, the policy's cap.
        assert_eq!(
            sb.eval_call::<_, OwnedTerm>("sb_outcome_probe", "spin", (), 1_000_000),
            Err(ScriptEvalError::FuelExhausted { budget_reds: 2_000 })
        );
        // Asking for less keeps the smaller budget.
        assert_eq!(
            sb.eval_call::<_, OwnedTerm>("sb_outcome_probe", "spin", (), 500),
            Err(ScriptEvalError::FuelExhausted { budget_reds: 500 })
        );
        assert_eq!(live(&mut sb), 0, "an exhausted call's process is retired");
    }

    #[test]
    fn a_call_that_goes_quiescent_with_fuel_left_is_blocked_not_fuel_exhausted() {
        let beam = compile_erl("sb_outcome_probe", OUTCOME_PROBE);
        let mut sb = ScriptSandbox::builder()
            .with_beam_module_named("sb_outcome_probe", beam)
            .build()
            .expect("build");
        assert_eq!(
            sb.eval_call::<_, OwnedTerm>("sb_outcome_probe", "wait_forever", (), 1_000_000),
            Err(ScriptEvalError::Blocked)
        );
        assert_eq!(live(&mut sb), 0, "a blocked call's process is retired");
    }

    #[test]
    fn reset_heap_reports_that_it_retired_the_processes_it_found() {
        let beam = compile_erl("sb_outcome_probe", OUTCOME_PROBE);
        let mut sb = ScriptSandbox::builder()
            .with_surface(SandboxSurface::SupervisedActors)
            .with_beam_module_named("sb_outcome_probe", beam)
            .build()
            .expect("build");
        let ok: erly_symbols::Atom = sb
            .eval_call("sb_outcome_probe", "leave_child", (), 50_000)
            .expect("leave_child");
        assert_eq!(ok.as_str(), "ok");
        assert_eq!(
            live(&mut sb),
            1,
            "the child outlives the call that spawned it"
        );
        assert!(sb.reset_heap(), "the child was retired");
        assert_eq!(live(&mut sb), 0);
        assert!(sb.reset_heap(), "nothing left to retire is retired");
    }

    #[test]
    fn a_sandbox_the_quota_terminated_refuses_calls_without_spawning_processes() {
        let beam = compile_erl("sb_outcome_probe", OUTCOME_PROBE);
        let mut sb = ScriptSandbox::builder()
            .with_beam_module_named("sb_outcome_probe", beam)
            .with_memory_quota(IsolateMemoryQuota {
                max_total_bytes: 512 * 1024,
                max_binary_bytes: 128 * 1024,
                on_exhaustion: ExhaustionPolicy::TerminateIsolate,
                ..IsolateMemoryQuota::default()
            })
            .build()
            .expect("build");
        assert_eq!(
            sb.eval_call::<_, OwnedTerm>("sb_outcome_probe", "bomb", (), 100_000),
            Err(ScriptEvalError::MemoryQuotaExceeded)
        );
        // Counts spawned processes, including any still queued to start.
        let spawned = |sb: &mut ScriptSandbox| {
            sb.vm
                .sim_cluster_mut()
                .expect("single-scheduler sandbox")
                .dir
                .live_actors
                .load(Ordering::Acquire)
        };
        assert_eq!(
            spawned(&mut sb),
            0,
            "the terminating call's process is retired"
        );
        for _ in 0..8 {
            assert_eq!(
                sb.eval_call::<_, i64>("sb_outcome_probe", "noop", (), 100_000),
                Err(ScriptEvalError::MemoryQuotaExceeded)
            );
        }
        assert_eq!(
            spawned(&mut sb),
            0,
            "refused calls must not leave processes behind"
        );
        // Every call is refused, whatever else is wrong with it.
        assert_eq!(
            sb.eval_call::<_, i64>("sb_outcome_probe", "no_such_fun", (), 100_000),
            Err(ScriptEvalError::MemoryQuotaExceeded)
        );
        assert_eq!(
            sb.eval_call::<_, i64>("sb_outcome_probe", "noop", (), 0),
            Err(ScriptEvalError::MemoryQuotaExceeded)
        );
        assert!(sb.reset_heap(), "retirement needs no guest code to run");
    }

    #[test]
    fn a_quota_terminated_sandbox_reports_the_same_reason_on_every_call() {
        let beam = compile_erl("sb_outcome_probe", OUTCOME_PROBE);
        let mut sb = ScriptSandbox::builder()
            .with_surface(SandboxSurface::SupervisedActors)
            .with_beam_module_named("sb_outcome_probe", beam)
            .with_atom_delta_limit(1_000_000)
            .with_memory_quota(IsolateMemoryQuota {
                max_total_bytes: 512 * 1024,
                max_binary_bytes: 128 * 1024,
                on_exhaustion: ExhaustionPolicy::TerminateIsolate,
                ..IsolateMemoryQuota::default()
            })
            .build()
            .expect("build");
        let terminating = sb.eval_call::<_, OwnedTerm>(
            "sb_outcome_probe",
            "atom_bomb",
            (100_000_i64,),
            5_000_000,
        );
        assert_eq!(terminating, Err(ScriptEvalError::AtomLimitExceeded));
        assert_eq!(
            sb.eval_call::<_, OwnedTerm>("sb_outcome_probe", "noop", (), 100_000),
            terminating,
            "the call after termination reports the terminating call's reason"
        );
    }

    #[test]
    fn retirement_releases_spawns_that_are_still_queued() {
        let beam = compile_erl("sb_outcome_probe", OUTCOME_PROBE);
        let mut sb = ScriptSandbox::builder()
            .with_surface(SandboxSurface::SupervisedActors)
            .with_beam_module_named("sb_outcome_probe", beam)
            .build()
            .expect("build");
        let sim = sb.vm.sim_cluster_mut().expect("single-scheduler sandbox");
        // Reserve spawns the cluster has not yet turned into actors.
        for _ in 0..3 {
            sim.spawn_beam_mfa("sb_outcome_probe", "wait_forever", &[]);
        }
        assert!(has_queued_spawns(sim), "the spawns are queued");
        assert!(sb.reset_heap());
        let sim = sb.vm.sim_cluster_mut().expect("single-scheduler sandbox");
        assert!(!has_queued_spawns(sim));
        assert_eq!(sim.dir.live_actors.load(Ordering::Acquire), 0);
    }

    #[test]
    fn load_beam_adds_and_replaces_modules() {
        let version = |n: u32| {
            compile_erl(
                "sb_load_version",
                &format!("-module(sb_load_version).\n-export([v/0]).\nv() -> {n}.\n"),
            )
        };
        let mut sb = ScriptSandbox::builder().build().unwrap();
        for n in 1..=4 {
            let module = sb.load_beam(&version(n)).unwrap();
            assert_eq!(module.as_str(), "sb_load_version");
            let v: u32 = sb
                .eval_call("sb_load_version", "v", (), 10_000)
                .expect("the new version runs");
            assert_eq!(v, n);
        }
        assert!(matches!(
            sb.load_beam(b"no beam"),
            Err(ScriptSandboxError::Vm(_))
        ));
    }

    #[test]
    fn load_beam_runs_on_load_under_the_policy_and_its_fuel() {
        let on_load = |name: &str, body: &str| {
            compile_erl(
                name,
                &format!(
                    "-module({name}).\n-on_load(init/0).\n-export([v/0]).\nv() -> 1.\n{body}\n"
                ),
            )
        };
        let mut sb = ScriptSandbox::builder()
            .with_policy(SandboxPolicy::pure_script().with_max_fuel(Some(50_000)))
            .build()
            .unwrap();

        let good = on_load(
            "sb_on_load_ok",
            "init() -> 10 = length(lists:seq(1, 10)), ok.",
        );
        sb.load_beam(&good).expect("on_load returns ok");
        let spins = on_load("sb_on_load_spins", "init() -> init().");
        assert!(matches!(
            sb.load_beam(&spins),
            Err(ScriptSandboxError::LoadStopped(
                ScriptEvalError::FuelExhausted {
                    budget_reds: 50_000
                }
            ))
        ));
        let escapes = on_load("sb_on_load_escapes", "init() -> os:cmd(\"true\"), ok.");
        assert!(matches!(
            sb.load_beam(&escapes),
            Err(ScriptSandboxError::Vm(_))
        ));

        for refused in ["sb_on_load_spins", "sb_on_load_escapes"] {
            assert!(matches!(
                sb.eval_call::<_, u32>(refused, "v", (), 10_000),
                Err(ScriptEvalError::Undef { .. })
            ));
        }
        assert_eq!(
            sb.eval_call::<_, u32>("sb_on_load_ok", "v", (), 10_000),
            Ok(1)
        );
        assert_eq!(live_actor_pids(sb.vm.sim_cluster_mut().unwrap()), []);
    }

    #[test]
    fn load_beam_stops_at_the_atom_and_memory_quotas() {
        let atoms: Vec<String> = (0..64).map(|i| format!("sb_quota_atom_{i}")).collect();
        let many_atoms = compile_erl(
            "sb_quota_atoms",
            &format!(
                "-module(sb_quota_atoms).\n-export([v/0]).\nv() -> [{}].\n",
                atoms.join(",")
            ),
        );
        let mut sb = ScriptSandbox::builder()
            .with_atom_delta_limit(16)
            .build()
            .unwrap();
        let refused = sb.load_beam(&many_atoms);
        assert!(
            matches!(
                refused,
                Err(ScriptSandboxError::LoadStopped(
                    ScriptEvalError::AtomLimitExceeded
                ))
            ),
            "{refused:?}"
        );

        let hungry = compile_erl(
            "sb_quota_memory",
            "-module(sb_quota_memory).\n-on_load(init/0).\n\
             init() -> grow([]).\ngrow(L) -> grow([L, L, L, L | L]).\n",
        );
        for on_exhaustion in [
            ExhaustionPolicy::RaiseSystemLimit,
            ExhaustionPolicy::TerminateIsolate,
        ] {
            let mut sb = ScriptSandbox::builder()
                .with_memory_quota(IsolateMemoryQuota {
                    max_total_bytes: 4 * 1024 * 1024,
                    on_exhaustion,
                    ..IsolateMemoryQuota::default()
                })
                .build()
                .unwrap();
            let refused = sb.load_beam(&hungry);
            assert!(
                matches!(
                    refused,
                    Err(ScriptSandboxError::LoadStopped(
                        ScriptEvalError::MemoryQuotaExceeded
                    ))
                ),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn load_beam_without_on_load_charges_code_memory_to_quota() {
        let beam = compile_erl(
            "sb_code_quota_no_on_load",
            "-module(sb_code_quota_no_on_load).\n-export([v/0]).\nv() -> 42.\n",
        );
        let mut sb = ScriptSandbox::builder()
            .with_memory_quota(IsolateMemoryQuota {
                max_total_bytes: 64 * 1024 * 1024,
                on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                ..IsolateMemoryQuota::default()
            })
            .build()
            .unwrap();
        let before = sb.memory_snapshot().code_bytes;
        sb.load_beam(&beam)
            .expect("load succeeds under a generous quota");
        let after = sb.memory_snapshot().code_bytes;
        assert!(
            after > before,
            "loading a module without -on_load must charge code bytes \
             to the isolate quota (before={before}, after={after})"
        );
    }

    #[test]
    fn load_beam_without_on_load_refuses_above_quota_and_preserves_code_bytes() {
        let kept = compile_erl(
            "sb_quota_kept",
            "-module(sb_quota_kept).\n-export([v/0]).\nv() -> kept.\n",
        );
        // Make the module large enough that its CodeModule dominates atom interning,
        // so a ceiling right above the pre-load footprint + atom cost exercises the
        // post-decode CodeModule hard-cap refusal and scoped deallocation path.
        let mut src = String::from("-module(sb_quota_no_onload).\n-export([v/0]).\nv() -> [");
        for i in 0..256 {
            if i > 0 {
                src.push(',');
            }
            src.push_str(&i.to_string());
        }
        src.push_str("].\n");
        let beam = compile_erl("sb_quota_no_onload", &src);

        let mut probe = ScriptSandbox::builder()
            .with_beam_module(&kept)
            .with_memory_quota(IsolateMemoryQuota {
                max_total_bytes: 64 * 1024 * 1024,
                on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                ..IsolateMemoryQuota::default()
            })
            .build()
            .unwrap();
        let probe_before = probe.memory_snapshot();
        probe.load_beam(&beam).unwrap();
        let probe_after = probe.memory_snapshot();
        let atom_delta = probe_after
            .atom_bytes
            .saturating_sub(probe_before.atom_bytes);
        let code_delta = probe_after
            .code_bytes
            .saturating_sub(probe_before.code_bytes);
        assert!(
            code_delta > 256,
            "expected measurable code_delta, got {code_delta}"
        );
        let tight_cap = probe_before.total_bytes() + atom_delta + (code_delta / 2);

        let mut sb = ScriptSandbox::builder()
            .with_beam_module(&kept)
            .with_memory_quota(IsolateMemoryQuota {
                max_total_bytes: tight_cap,
                on_exhaustion: ExhaustionPolicy::TerminateIsolate,
                ..IsolateMemoryQuota::default()
            })
            .build()
            .unwrap();
        let before = sb.memory_snapshot();
        let refused = sb.load_beam(&beam);
        assert!(
            matches!(
                refused,
                Err(ScriptSandboxError::LoadStopped(
                    ScriptEvalError::MemoryQuotaExceeded
                ))
            ),
            "load_beam must refuse a module without -on_load above max_total_bytes: {refused:?}"
        );
        let after = sb.memory_snapshot();
        assert_eq!(
            before.code_bytes, after.code_bytes,
            "code_bytes must return to pre-load level after refusal"
        );
        assert!(
            sb.vm
                .isolate_state()
                .expect("quota isolate state")
                .quota_account
                .is_terminated_by_quota(),
            "TerminateIsolate refusal must trip is_terminated_by_quota"
        );
        assert_eq!(
            sb.vm.code_server().active_id_of(
                sb.vm
                    .atoms()
                    .lookup("sb_quota_no_onload")
                    .unwrap_or(u32::MAX)
            ),
            None,
            "refused module must not be published"
        );
        assert!(
            sb.vm
                .code_server()
                .active_id_of(sb.vm.atoms().lookup("sb_quota_kept").unwrap())
                .is_some(),
            "previously loaded module must remain in the code view"
        );
    }

    #[cfg(feature = "crypto")]
    #[test]
    fn load_signed_beam_refuses_above_quota_and_preserves_code_bytes() {
        use crate::{attach_signed_beam_envelope, sign_beam_ed25519};
        use ring::signature::{Ed25519KeyPair, KeyPair as _};

        let key = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap();
        let kept = compile_erl(
            "sb_signed_kept",
            "-module(sb_signed_kept).\n-export([v/0]).\nv() -> kept.\n",
        );
        let name = "sb_signed_quota";
        let mut src = format!("-module({name}).\n-export([v/0]).\nv() -> [");
        for i in 0..256 {
            if i > 0 {
                src.push(',');
            }
            src.push_str(&i.to_string());
        }
        src.push_str("].\n");
        let beam = compile_erl(name, &src);
        let signed = attach_signed_beam_envelope(&beam, &sign_beam_ed25519(&key, name, &beam));
        let verifier = SignedCodeVerifier::new(vec![key.public_key().as_ref().try_into().unwrap()]);

        let mut probe = ScriptSandbox::builder()
            .with_beam_module(&kept)
            .with_signed_code_verifier(Arc::clone(&verifier))
            .with_memory_quota(IsolateMemoryQuota {
                max_total_bytes: 64 * 1024 * 1024,
                on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                ..IsolateMemoryQuota::default()
            })
            .build()
            .unwrap();
        let probe_before = probe.memory_snapshot();
        probe.load_signed_beam(&signed).unwrap();
        let probe_after = probe.memory_snapshot();
        let atom_delta = probe_after
            .atom_bytes
            .saturating_sub(probe_before.atom_bytes);
        let code_delta = probe_after
            .code_bytes
            .saturating_sub(probe_before.code_bytes);
        assert!(code_delta > 256);
        let tight_cap = probe_before.total_bytes() + atom_delta + (code_delta / 2);

        let mut sb = ScriptSandbox::builder()
            .with_beam_module(&kept)
            .with_signed_code_verifier(Arc::clone(&verifier))
            .with_memory_quota(IsolateMemoryQuota {
                max_total_bytes: tight_cap,
                on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                ..IsolateMemoryQuota::default()
            })
            .build()
            .unwrap();
        let before = sb.memory_snapshot();
        let refused = sb.load_signed_beam(&signed);
        assert!(
            matches!(
                refused,
                Err(ScriptSandboxError::LoadStopped(
                    ScriptEvalError::MemoryQuotaExceeded
                ))
            ),
            "load_signed_beam must refuse above max_total_bytes: {refused:?}"
        );
        let after = sb.memory_snapshot();
        assert_eq!(
            before.code_bytes, after.code_bytes,
            "code_bytes must return to pre-load level after signed refusal"
        );
        let kept_val: Atom = sb
            .eval_call("sb_signed_kept", "v", (), 10_000)
            .expect("prior code view must remain callable after refusal");
        assert_eq!(kept_val.as_str(), "kept");
        assert_eq!(
            sb.vm
                .code_server()
                .active_id_of(sb.vm.atoms().lookup(name).unwrap_or(u32::MAX)),
            None,
            "refused signed module must not be published"
        );

        let mut sb_term = ScriptSandbox::builder()
            .with_beam_module(&kept)
            .with_signed_code_verifier(Arc::clone(&verifier))
            .with_memory_quota(IsolateMemoryQuota {
                max_total_bytes: tight_cap,
                on_exhaustion: ExhaustionPolicy::TerminateIsolate,
                ..IsolateMemoryQuota::default()
            })
            .build()
            .unwrap();
        let before_term = sb_term.memory_snapshot();
        assert!(matches!(
            sb_term.load_signed_beam(&signed),
            Err(ScriptSandboxError::LoadStopped(
                ScriptEvalError::MemoryQuotaExceeded
            ))
        ));
        assert_eq!(before_term.code_bytes, sb_term.memory_snapshot().code_bytes);
        assert!(
            sb_term
                .vm
                .isolate_state()
                .expect("quota isolate state")
                .quota_account
                .is_terminated_by_quota(),
            "TerminateIsolate signed refusal must trip is_terminated_by_quota"
        );
        assert!(
            sb_term
                .vm
                .code_server()
                .active_id_of(sb_term.vm.atoms().lookup("sb_signed_kept").unwrap())
                .is_some(),
            "previously loaded module must remain in code view after signed TerminateIsolate refusal"
        );
    }

    #[cfg(feature = "crypto")]
    #[test]
    fn load_signed_beam_refuses_untrusted_modules_before_interning_atoms() {
        use crate::{attach_signed_beam_envelope, sign_beam_ed25519};
        use ring::signature::{Ed25519KeyPair, KeyPair as _};

        let key = || {
            let pkcs8 = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
            Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
        };
        let (trusted, stranger) = (key(), key());
        let name = "sb_signed_plugin";
        let beam = compile_erl(
            name,
            "-module(sb_signed_plugin).\n-export([v/0]).\nv() -> sb_signed_answer.\n",
        );
        let signed = |key| attach_signed_beam_envelope(&beam, &sign_beam_ed25519(key, name, &beam));

        let verifier =
            SignedCodeVerifier::new(vec![trusted.public_key().as_ref().try_into().unwrap()]);
        let mut sb = ScriptSandbox::builder()
            .with_signed_code_verifier(Arc::clone(&verifier))
            .build()
            .unwrap();
        let mut closed = ScriptSandbox::builder().build().unwrap();
        let free = sb.remaining_atom_delta();
        let closed_free = closed.remaining_atom_delta();
        for envelope in [beam.clone(), signed(&stranger)] {
            assert!(matches!(
                sb.load_signed_beam(&envelope),
                Err(ScriptSandboxError::Vm(_))
            ));
        }
        // Without a verifier even the trusted signature is refused.
        assert!(matches!(
            closed.load_signed_beam(&signed(&trusted)),
            Err(ScriptSandboxError::Vm(_))
        ));
        assert_eq!(sb.remaining_atom_delta(), free);
        assert_eq!(closed.remaining_atom_delta(), closed_free);
        assert_eq!(sb.vm.atoms().lookup(name), None);

        assert_eq!(
            sb.load_signed_beam(&signed(&trusted)).unwrap().as_str(),
            name
        );
        verifier.register_detached_signature(name, &beam, sign_beam_ed25519(&trusted, name, &beam));
        assert_eq!(sb.load_signed_beam(&beam).unwrap().as_str(), name);
        let answer: Atom = sb.eval_call(name, "v", (), 10_000).unwrap();
        assert_eq!(answer.as_str(), "sb_signed_answer");
    }

    #[cfg(feature = "jit")]
    #[test]
    fn load_beam_compiles_the_new_generation_with_jit() {
        let beam = compile_erl(
            "sb_load_jit",
            "-module(sb_load_jit).\n-export([add/2]).\nadd(A, B) -> A + B.\n",
        );
        for use_jit in [false, true] {
            let mut sb = ScriptSandbox::builder().with_jit(use_jit).build().unwrap();
            for _generation in 0..2 {
                let module = sb.load_beam(&beam).unwrap();
                let cs = sb.vm.code_server();
                let mod_atom = sb.vm.atoms().lookup(module.as_str()).unwrap();
                let compiled = cs
                    .get_active(mod_atom)
                    .unwrap()
                    .func_jit_slots()
                    .iter()
                    .any(|slot| {
                        slot.state(Ordering::Acquire) == dreamvm_core_code::JIT_STATE_READY
                    });
                assert_eq!(compiled, use_jit);
                let sum: i64 = sb.eval_call("sb_load_jit", "add", (2, 3), 10_000).unwrap();
                assert_eq!(sum, 5);
            }
        }
    }
}
