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
use dreamvm_core_code::{
    ApplicationBundle, ApplicationBundleError, CodePath, EmbeddedApplication, EmbeddedArchive,
};
use dreamvm_core_exec::cluster::ClusterFuelStep;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::quota::IsolateQuotaKind;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_EXIT, ATOM_UNDEF, AtomLimit, AtomTable, FrozenAtomBase, NodeIdentityTable,
    RawWord,
};
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, HeapMutSink, OwnedTerm,
    TurnByteScratch, TurnDecoder,
};

#[cfg(feature = "jit")]
use crate::core_vm::CoreJitBackend;
use crate::core_vm::{IsolateBootError, VmIsolate, VmIsolateConfig, retain_core_bif_registrations};
use crate::isolate::{
    AuditEvent, AuditRecord, AuditSink, ClockEntropyProvider, ExhaustionPolicy, IsolateConfig,
    IsolateId, IsolateMemoryQuota, IsolateMemorySnapshot, VirtualIoRealm,
    build_isolate_atoms_and_state,
};
use crate::snapshot::{PrevalidatedBootImage, SnapshotDecodeError, fresh_os_csprng_u64};

/// Default per-sandbox total memory quota (`16 MiB`) with per-call `system_limit` on exhaustion.
pub const DEFAULT_SCRIPT_MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// Default per-sandbox dynamic atom delta ceiling (`4,096` new atoms beyond the frozen base).
pub const DEFAULT_SCRIPT_ATOM_DELTA_LIMIT: u32 = 4_096;

/// Default coarsened clock quantum (`100 us`) for [`SandboxSurface::PureScript`] sandboxes.
pub const DEFAULT_SCRIPT_CLOCK_RESOLUTION_NS: u64 = 100_000;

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

/// Errors returned when building a [`ScriptSandbox`].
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
    #[error("failed to initialize sandbox VM: {0}")]
    Vm(#[from] IsolateBootError),
    /// Cranelift JIT execution was requested without the `jit` Cargo feature enabled.
    #[error("Cranelift JIT execution requires the `jit` feature on `dreamvm`")]
    JitUnavailable,
    /// Cranelift JIT compilation failed during sandbox initialization.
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
        /// Reduction budget supplied to the call.
        budget_reds: u64,
    },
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

    /// Sets the active [`SandboxSurface`] and resets the [`BifVisibilityMask`] to that surface's default
    /// while preserving any configured [`AllowedModules`] filter.
    #[must_use]
    pub fn with_surface(mut self, surface: SandboxSurface) -> Self {
        self.policy.surface = surface;
        self.policy.bif_mask = *BifVisibilityMask::for_surface(surface);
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
            ..VirtualIoRealm::strict_pure()
        };
        let isolate_id = IsolateId(NEXT_SANDBOX_ID.fetch_add(1, Ordering::Relaxed));
        let mfa_audit_sink = Arc::clone(&audit_bridge);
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

        if let Some(st) = vm.isolate_state() {
            let sink = Arc::clone(&mfa_audit_sink);
            let id_raw = isolate_id.0;
            st.quota_account.set_mfa_deny_audit_hook(Some(Arc::new(
                move |module, function, arity| {
                    let event = match (module, function, arity) {
                        (
                            "file" | "prim_file" | "filelib" | "file_io_server" | "disk_log",
                            _,
                            _,
                        ) => AuditEvent::VfsDenied {
                            op: format!("{module}:{function}/{arity}"),
                            path: String::new(),
                        },
                        (
                            "gen_tcp" | "gen_udp" | "gen_sctp" | "inet" | "prim_inet" | "socket"
                            | "prim_socket" | "net" | "prim_net" | "ssl" | "httpc" | "erl_epmd"
                            | "net_kernel" | "net_adm",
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
                        ("erlang", f, _) if f.starts_with("port_") || f == "ports" => {
                            AuditEvent::PortDenied {
                                kind: format!("{module}:{function}/{arity}"),
                                target: String::new(),
                            }
                        }
                        ("erlang", "load_nif", _) => AuditEvent::NifLoadRejected {
                            path: format!("{module}:{function}/{arity}"),
                        },
                        _ => AuditEvent::CodeLoadRejected {
                            module: module.to_owned(),
                            reason: format!("sandbox_surface_denied:{module}:{function}/{arity}"),
                        },
                    };
                    sink.record(AuditRecord {
                        isolate_id: id_raw,
                        event,
                    });
                },
            )));
        }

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
            {
                let mut compiler =
                    dreamvm_core_jit::JitEngine::new_with_sandbox(false, true, surface)
                        .map_err(|e| ScriptSandboxError::JitCompile(e.to_string()))?;
                let cs = vm.code_server();
                let atoms = Arc::clone(vm.atoms());
                for mod_name in &loaded_mod_names {
                    let Some(mod_atom) = atoms.lookup(mod_name) else {
                        continue;
                    };
                    let Some(mod_id) = cs.active_id_of(mod_atom) else {
                        continue;
                    };
                    let Some(code_mod) = cs.get_by_id(mod_id) else {
                        continue;
                    };
                    if code_mod.uses_whole_module_jit() {
                        if let Err(err) =
                            compiler.get_or_compile_with_atoms(&cs, mod_id, Some(&atoms))
                            && !matches!(err, dreamvm_core_jit::JitCompileError::NotAdmitted { .. })
                        {
                            return Err(ScriptSandboxError::JitCompile(err.to_string()));
                        }
                    } else {
                        for fi in 0..code_mod.func_jit_slots().len() {
                            if let Err(err) = compiler.get_or_compile_function_with_atoms(
                                &cs,
                                mod_id,
                                fi,
                                Some(&atoms),
                            ) && !matches!(
                                err,
                                dreamvm_core_jit::JitCompileError::NotAdmitted { .. }
                            ) {
                                return Err(ScriptSandboxError::JitCompile(err.to_string()));
                            }
                        }
                    }
                }
            }
            let backend =
                SyncScriptJitBackend::new(surface).map_err(ScriptSandboxError::JitCompile)?;
            vm.set_jit_backend(Some(Box::new(backend)));
        }

        Ok(ScriptSandbox { vm, counters })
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
    pub fn reset_heap(&mut self) {
        let iso_st = self.vm.isolate_state().cloned();
        let kill_atom = self.vm.atoms().intern("kill");
        let kill_term = DetachedTerm::immediate(RawWord::atom(kill_atom));
        let mut run_reset = || {
            if let Some(sim) = self.vm.sim_cluster_mut() {
                let mut live_pids = Vec::new();
                for shard in &sim.shards {
                    for &slot_idx in &shard.active_slot_indices {
                        if let Some(Some(actor)) = shard.slots.get(slot_idx as usize) {
                            live_pids.push(actor.hot.pid);
                        }
                    }
                }
                for pid in live_pids {
                    let _ = sim.exit_external(pid, kill_term.clone());
                }
                sim.set_target_actor(None);
                let _ = sim.run_with_fuel_and_quota(10_000, None);
                sim.clear_completed_records();
                sim.clear_halt_status();
            }
            self.vm.drain_resource_finalizers();
        };
        if let Some(st) = iso_st {
            st.enter_scope(run_reset);
        } else {
            run_reset();
        }
    }

    fn eval_call_detached<Args: ScriptCallArgs>(
        &mut self,
        module: &str,
        function: &str,
        args: &Args,
        max_fuel_reds: u64,
    ) -> Result<DetachedTerm, ScriptEvalError> {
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
        if max_fuel_reds == 0 {
            return Err(ScriptEvalError::FuelExhausted { budget_reds: 0 });
        }

        let cs = self.vm.code_server();
        let policy = cs.sandbox_policy();
        if !policy
            .allowed_modules
            .allows_module_call(policy.surface, module)
        {
            return Err(ScriptEvalError::Undef {
                module: module.to_owned(),
                function: function.to_owned(),
                arity,
            });
        }

        let top_level_callable = self.is_top_level_mfa_callable(module, function, arity_u8);
        if !top_level_callable {
            return Err(ScriptEvalError::Undef {
                module: module.to_owned(),
                function: function.to_owned(),
                arity,
            });
        }

        let atoms = Arc::clone(self.vm.atoms());
        let before_refusals = self.counters.memory_refusals.load(Ordering::Relaxed);
        let before_atom_exhaustions = self.counters.atom_exhaustions.load(Ordering::Relaxed);

        let det_args = self.encode_args_detached(args, &cs, &atoms)?;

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
            .drive_cluster_with_fuel(max_fuel_reds)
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
                    budget_reds: max_fuel_reds,
                })
            }
            ClusterFuelStep::QuotaTerminated { .. } => {
                self.cleanup_failed_call(pid);
                if hit_atom_exhaust {
                    Err(ScriptEvalError::AtomLimitExceeded)
                } else {
                    Err(ScriptEvalError::MemoryQuotaExceeded)
                }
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
                    return Err(ScriptEvalError::FuelExhausted {
                        budget_reds: max_fuel_reds,
                    });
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

                // A raised reason too large for the quota kills the process.
                if hit_mem_refusal
                    && cls_atom == ATOM_EXIT
                    && word
                        .as_atom()
                        .is_some_and(|a| atoms.lookup("killed") == Some(a))
                {
                    return Err(ScriptEvalError::MemoryQuotaExceeded);
                }
                if cls_atom == ATOM_ERROR && word.as_atom() == Some(ATOM_UNDEF) {
                    if !top_level_callable {
                        return Err(ScriptEvalError::Undef {
                            module: module.to_owned(),
                            function: function.to_owned(),
                            arity,
                        });
                    }
                } else if cls_atom == ATOM_ERROR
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
        self.reap_actor(pid);
        if self.policy().surface != SandboxSurface::PureScript {
            self.reset_heap();
        }
    }

    fn reap_actor(&mut self, pid: RawWord) {
        let iso_st = self.vm.isolate_state().cloned();
        let kill_term = DetachedTerm::immediate(RawWord::atom(self.vm.atoms().intern("kill")));
        let run_reap = || {
            if let Some(sim) = self.vm.sim_cluster_mut() {
                let _ = sim.exit_external(pid, kill_term);
                sim.set_target_actor(None);
                let _ = sim.run_with_fuel_and_quota(1_000, None);
                sim.discard_completed_record(pid);
            }
            self.vm.drain_resource_finalizers();
        };
        if let Some(st) = iso_st {
            st.enter_scope(run_reap);
        } else {
            run_reap();
        }
    }

    fn is_top_level_mfa_callable(&self, module: &str, function: &str, arity: u8) -> bool {
        let cs = self.vm.code_server();
        let atoms = self.vm.atoms();
        let policy = cs.sandbox_policy();

        if !policy
            .allowed_modules
            .allows_module_call(policy.surface, module)
            || (required_surface_for_mfa(module, function, arity) as u8) > (policy.surface as u8)
        {
            return false;
        }

        if let Some(slot) = CoreBifRegistry::resolve_by_names(module, function, arity) {
            return policy.bif_mask.is_slot_allowed(slot);
        }

        if let (Some(mod_atom), Some(fun_atom)) = (atoms.lookup(module), atoms.lookup(function))
            && cs.resolve_export(mod_atom, fun_atom, arity).is_some()
        {
            return cs.is_mfa_surface_allowed(atoms, mod_atom, fun_atom, arity);
        }

        dreamvm_bif_stdlib::is_canonical_bif(module, function, u32::from(arity))
            || dreamvm_core_exec::beam_ops::is_standalone_erlang_export(
                module,
                function,
                usize::from(arity),
            )
    }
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
        let otp = dreamvm_test::toolchain::OtpInstallation::discover()
            .expect("pinned OTP installation required");
        let erlc = otp.executable("erlc").expect("erlc");
        let out = dreamvm_test::toolchain::output_bounded(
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
}
