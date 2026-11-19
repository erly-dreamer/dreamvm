#![forbid(unsafe_code)]

//! Assembled virtual machine over the generational `dreamvm-core-*` runtime.
//!
//! [`CoreVm`] pairs a multi-scheduler [`SimCluster`] with the two-generation
//! `dreamvm-core-code` [`CodeServer`], lazy `.beam`
//! autoloading from [`CodePath`] (including embedded OTP and Elixir archives),
//! non-interactive kernel I/O (`user`, `standard_error`, `init`, `user_drv`),
//! and optional native compilation via [`CoreJitBackend`].

use std::path::Path;
use std::sync::{Arc, RwLock};

use dreamvm_code_server::{CodePath, EmbeddedFileType};
use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{CodeServer, HostWriteFn};
use dreamvm_core_exec::{MultiSchedulerPool, SimCluster};
use dreamvm_core_heap::TurnRead;
use dreamvm_core_heap::binary::{
    alloc_binary_raw, read_binary, read_bits_be_u64, sub_bitstring_slice_raw,
};
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::hamt::map_put_raw;
use dreamvm_core_heap::origin_alloc::{AllocCategory, Binary, Code, Ets, Processes};
use dreamvm_core_heap::region::{HeapMut, RegionOwner, compute_key_tuple_flags};
use dreamvm_core_heap::term_cmp::collect_map_pairs;
use dreamvm_core_word::{
    ATOM_ERROR, AtomTable, BIG_INT_FLAG_NEGATIVE, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_WIRE_FUN,
    EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_CLOSURE, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN,
    HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HeaderWord, RawWord, SMALL_MAX,
    SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use erly_etf::{BigInt, BitBinary, EtfFloat, Export, NativeRecord, NewFun, Sign, Term as EtfTerm};
use erly_symbols::{Atom, Pid as EtfPid, Port as EtfPort, Ref as EtfRef};

const DREAMVM_USER_IO_BEAM: &[u8] =
    include_bytes!("../../dreamvm-sched/fixtures/dreamvm_user_io.beam");
const DREAMVM_BOOT_DRIVER_BEAM: &[u8] =
    include_bytes!("../../dreamvm-sched/fixtures/dreamvm_boot_driver.beam");
const DREAMVM_DIST_AC_BEAM: &[u8] =
    include_bytes!("../../dreamvm-sched/fixtures/dreamvm_dist_ac.beam");
const DREAMVM_NET_KERNEL_BEAM: &[u8] =
    include_bytes!("../../dreamvm-sched/fixtures/dreamvm_net_kernel.beam");

/// Retains all linked `CoreBifRegistration` slices across peripheral BIF crates.
pub fn retain_core_bif_registrations() -> usize {
    dreamvm_persistent_term::core_bif_link_anchor()
        + dreamvm_logging::core_bif_link_anchor()
        + dreamvm_bif_os_mon::core_bif_link_anchor()
        + dreamvm_bif_lists::core_bif_link_anchor()
        + dreamvm_bif_maps::core_bif_link_anchor()
        + dreamvm_bif_asn1::core_bif_link_anchor()
        + dreamvm_bif_password::core_bif_link_anchor()
        + dreamvm_bif_zstd::core_bif_link_anchor()
        + dreamvm_bif_jiffy::core_bif_link_anchor()
        + dreamvm_bif_crypto::core_bif_link_anchor()
        + dreamvm_bif_erlang::core_bif_link_anchor()
        + dreamvm_ets::core_bif_link_anchor()
        + dreamvm_bif_file::core_bif_link_anchor()
        + dreamvm_bif_inet::core_bif_link_anchor()
        + core_spawn_native_bif_link_anchor()
}

/// Optional native execution backend injected by upper-layer consumers (such as `dreamvm-cli`).
pub trait CoreJitBackend: Send + Sync {
    /// Drives `cluster` until quiescence, `target_actor` completion, or VM halt.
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
}

/// Live and peak byte counts reported by `OriginAlloc` across runtime categories.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CoreMemorySnapshot {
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

impl CoreMemorySnapshot {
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

/// Runtime configuration for [`CoreVm`].
#[derive(Clone, Debug)]
pub struct CoreVmConfig {
    /// Number of scheduler shards (`>= 1`).
    pub schedulers: usize,
    /// When `true` and `schedulers > 1`, spawns real OS worker threads (`MultiSchedulerPool`).
    pub multi_threaded: bool,
    /// Reduction budget per actor turn.
    pub reduction_budget: u32,
    /// Hard turn bound per top-level invocation.
    pub max_turns: usize,
    /// Whether `io:printable_range/0` and default `user` encoding use `unicode`.
    pub unicode_io: bool,
    /// Deterministic scheduler PRNG seed.
    pub seed: u64,
}

impl Default for CoreVmConfig {
    fn default() -> Self {
        let schedulers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 8));
        Self {
            schedulers,
            multi_threaded: false,
            reduction_budget: 2_000,
            max_turns: 2_000_000,
            unicode_io: host_locale_is_utf8(),
            seed: 0xC0DE_2905_2026,
        }
    }
}

fn host_locale_is_utf8() -> bool {
    for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Ok(val) = std::env::var(var)
            && !val.is_empty()
        {
            let upper = val.to_ascii_uppercase();
            return upper.contains("UTF-8") || upper.contains("UTF8");
        }
    }
    true
}

/// Outcome of executing an entry call or boot action on [`CoreVm`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoreExecOutcome {
    /// The entry process returned normally with an Erlang term.
    Value(EtfTerm),
    /// The VM halted explicitly via `erlang:halt` or `init:stop` with `status`.
    Halted(i32),
    /// The entry process exited with an uncaught BEAM exception.
    Exception {
        /// Exception class (`"error"`, `"exit"`, or `"throw"`).
        class: String,
        /// Raised reason term.
        reason: EtfTerm,
    },
}

/// Errors produced when loading bytecode or driving [`CoreVm`].
#[derive(Debug, thiserror::Error)]
pub enum CoreVmError {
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
    /// An invocation exceeded the configured turn cap without completing.
    #[error("execution of {mfa} exceeded max_turns ({max_turns})")]
    TurnLimitExceeded {
        /// `M:F/A` label of the root call.
        mfa: String,
        /// Configured turn cap.
        max_turns: usize,
    },
}

/// Ordered boot step for `erl`-style command-line execution (`-eval`, `-s`, `-run`, `-S`).
#[derive(Clone, Debug)]
pub enum CoreBootAction {
    /// Evaluate an Erlang expression string (`erl -eval "..."`).
    Eval(String),
    /// Call `module:function(args...)` (`-s`, `-run`, `-S`).
    Apply {
        /// Target module name.
        module: String,
        /// Target function name.
        function: String,
        /// Evaluated arguments.
        args: Vec<EtfTerm>,
    },
}

enum CoreClusterBackend {
    Single(SimCluster),
    Multi(MultiSchedulerPool),
}

/// Assembled virtual machine backed by `dreamvm-core-*`.
pub struct CoreVm {
    cluster: CoreClusterBackend,
    dir: Arc<dreamvm_core_actor::PidSlotDirectory>,
    atoms: Arc<AtomTable>,
    shared_cs: Arc<CodeServer>,
    code_path: Arc<RwLock<CodePath>>,
    ets_registry: Arc<dreamvm_ets::core_rehost::CoreEtsRegistry>,
    _ets_guard: dreamvm_ets::core_rehost::CoreEtsBindingGuard,
    file_registry: Arc<dreamvm_bif_file::core_file::CoreFileRegistry>,
    socket_registry: Arc<dreamvm_bif_inet::core_inet::CoreSocketRegistry>,
    port_host: Arc<dreamvm_port::core_port_host::CorePortHost>,
    rustler_host: Arc<dreamvm_code_server::nif_interception::CoreRustlerVmHost>,
    _rustler_guard: dreamvm_code_server::nif_interception::CoreRustlerHostGuard,
    subsystems: Arc<CoreVmSubsystems>,
    jit_backend: Option<Box<dyn CoreJitBackend>>,
    config: CoreVmConfig,
    kernel_io_ready: bool,
}

impl Default for CoreVm {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreVm {
    /// Creates a new [`CoreVm`] with default configuration and interpreted execution.
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(CoreVmConfig::default())
    }

    /// Creates a new [`CoreVm`] with explicit [`CoreVmConfig`].
    #[must_use]
    pub fn with_config(config: CoreVmConfig) -> Self {
        let _ = retain_core_bif_registrations();
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let code_path = Arc::new(RwLock::new(CodePath::new()));
        let mut cs = CodeServer::new();
        cs.printable_range_unicode
            .store(config.unicode_io, core::sync::atomic::Ordering::Release);
        install_code_path_hooks(&mut cs, &code_path);
        seed_core_boot_persistent_terms(&cs, &atoms);

        let rustler_host = dreamvm_code_server::nif_interception::CoreRustlerVmHost::new_arc();
        let shared_resources = cs.resources.clone();
        let res_key = shared_resources.table_id();
        let rustler_guard = dreamvm_code_server::nif_interception::bind_core_rustler_vm_host(
            res_key,
            &rustler_host,
        );

        let cs = Arc::new(cs);
        let shared_cs = Arc::clone(&cs);
        install_rustler_on_load_hook(&cs, &atoms, &rustler_host);
        let shared_lits = Arc::clone(cs.global_literals());
        let ets_registry = Arc::new(dreamvm_ets::core_rehost::CoreEtsRegistry::with_atoms(
            Arc::clone(&atoms),
        ));
        let ets_guard =
            dreamvm_ets::core_rehost::bind_core_ets_registry(&cs.ets, Arc::clone(&ets_registry));
        let sched_count = config.schedulers.max(1);
        let (cluster, dir) = if config.multi_threaded && sched_count > 1 {
            let pool = MultiSchedulerPool::new(
                sched_count,
                cs,
                Arc::clone(&atoms),
                config.reduction_budget,
            );
            let d = Arc::clone(&pool.dir);
            (CoreClusterBackend::Multi(pool), d)
        } else {
            let sim =
                SimCluster::with_code_and_atoms(sched_count, config.seed, cs, Arc::clone(&atoms));
            let d = Arc::clone(&sim.dir);
            (CoreClusterBackend::Single(sim), d)
        };
        install_ets_host_hooks(&ets_registry, &dir, &atoms, &shared_lits, sched_count);

        let file_registry = Arc::new(dreamvm_bif_file::core_file::CoreFileRegistry::new());
        install_file_virtual_fs_hooks(&file_registry, &code_path);

        let socket_registry = Arc::new(dreamvm_bif_inet::core_inet::CoreSocketRegistry::new());
        install_socket_notification_sink(&socket_registry, &dir, &atoms, &shared_lits);

        let port_host = Arc::new(dreamvm_port::core_port_host::CorePortHost::new(
            Arc::clone(&dir),
            &atoms,
            65_536,
            64 * 1024 * 1024,
        ));

        install_rustler_vm_callbacks(&rustler_host, &dir, &atoms, &shared_resources, &shared_lits);

        let subsystems = Arc::new(CoreVmSubsystems {
            dir: Arc::downgrade(&dir),
            ets_registry: Arc::clone(&ets_registry),
            file_registry: Arc::clone(&file_registry),
            socket_registry: Arc::clone(&socket_registry),
            port_host: Arc::clone(&port_host),
            rustler_host: Arc::clone(&rustler_host),
            atoms: Arc::clone(&atoms),
            resources: shared_resources,
            ext_hooks: RwLock::new(None),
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
            ets_registry,
            _ets_guard: ets_guard,
            file_registry,
            socket_registry,
            port_host,
            rustler_host,
            _rustler_guard: rustler_guard,
            subsystems,
            jit_backend: None,
            config,
            kernel_io_ready: false,
        }
    }

    /// Returns the shared process directory (`PidSlotDirectory`).
    #[must_use]
    pub fn dir(&self) -> &Arc<dreamvm_core_actor::PidSlotDirectory> {
        &self.dir
    }

    /// Returns the shared [`AtomTable`].
    #[must_use]
    pub fn atoms(&self) -> &Arc<AtomTable> {
        &self.atoms
    }

    /// Returns the latest [`CodeServer`] snapshot.
    #[must_use]
    pub fn code_server(&self) -> Arc<CodeServer> {
        match &self.cluster {
            CoreClusterBackend::Single(sim) => Arc::clone(&sim.code_server),
            CoreClusterBackend::Multi(pool) => pool.latest_code_server(),
        }
    }

    /// Returns the per-VM [`dreamvm_ets::core_rehost::CoreEtsRegistry`].
    #[must_use]
    pub fn ets_registry(&self) -> &Arc<dreamvm_ets::core_rehost::CoreEtsRegistry> {
        &self.ets_registry
    }

    /// Returns the per-VM [`dreamvm_bif_file::core_file::CoreFileRegistry`].
    #[must_use]
    pub fn file_registry(&self) -> &Arc<dreamvm_bif_file::core_file::CoreFileRegistry> {
        &self.file_registry
    }

    /// Returns the per-VM [`dreamvm_bif_inet::core_inet::CoreSocketRegistry`].
    #[must_use]
    pub fn socket_registry(&self) -> &Arc<dreamvm_bif_inet::core_inet::CoreSocketRegistry> {
        &self.socket_registry
    }

    /// Returns the per-VM [`dreamvm_port::core_port_host::CorePortHost`].
    #[must_use]
    pub fn port_host(&self) -> &Arc<dreamvm_port::core_port_host::CorePortHost> {
        &self.port_host
    }

    /// Installs or clears optional upper-layer subsystem hooks (such as `CorePgService` and `CoreDreamNode`).
    pub fn set_external_subsystem_hooks(
        &self,
        hooks: Option<Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>>,
    ) {
        *self
            .subsystems
            .ext_hooks
            .write()
            .unwrap_or_else(|e| e.into_inner()) = hooks;
        self.dir.bump_subsystems_epoch();
    }

    /// Enables monotonic wall-clock timer evaluation and doorbell parking for live CLI/daemon runs.
    pub fn enable_real_time_clock(&self) {
        self.dir.enable_real_time_clock();
    }

    /// Updates `erlang:system_info(schedulers_online)`.
    pub fn set_online_schedulers(&self, online: usize) {
        self.dir.set_online_schedulers(online);
    }

    /// Publishes the VM's local node name and creation across `PidSlotDirectory`, `CodeServer`,
    /// and the NIF `local_node` callback (`erlang:node/0` and ETF wire encoding).
    pub fn set_local_node_identity(&self, node_name: &str, creation: u32) {
        let node_atom = self.atoms.intern(node_name);
        self.dir.set_local_node_atom(node_atom);
        let vm_id = dreamvm_core_heap::etf_wire::VmIdentity::new(&self.atoms, node_name, creation);
        self.shared_cs.set_local_vm_identity(vm_id);
    }

    /// Installs an optional [`CoreJitBackend`] (such as Cranelift) for native execution.
    pub fn set_jit_backend(&mut self, backend: Option<Box<dyn CoreJitBackend>>) {
        if let CoreClusterBackend::Multi(pool) = &self.cluster {
            let factory = backend
                .as_ref()
                .and_then(|b| b.multi_pool_beam_factory(self.config.reduction_budget));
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
    pub fn set_host_writer(&self, writer: HostWriteFn) {
        self.shared_cs.set_host_writer(writer);
    }

    /// Configures `init:get_argument/1`, `init:get_arguments/0`, and `init:get_plain_arguments/0`.
    pub fn set_init_args(&self, flags: Vec<(String, Vec<Vec<String>>)>, plain_args: Vec<String>) {
        self.shared_cs.set_init_args(flags, plain_args);
    }

    /// Replaces the [`CodePath`] used for lazy `.beam` autoloading and virtual archive reads.
    pub fn configure_code_path(&mut self, path: CodePath) {
        let initial_dirs: Vec<String> = path
            .get_path()
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        *self.code_path.write().unwrap_or_else(|e| e.into_inner()) = path;
        for dir in initial_dirs {
            self.shared_cs.add_dynamic_code_path(dir, false);
        }
    }

    /// Captures live and peak `OriginAlloc` memory counters across all runtime categories.
    #[must_use]
    pub fn memory_snapshot(&self) -> CoreMemorySnapshot {
        CoreMemorySnapshot::capture()
    }

    /// Loads a `.beam` file from `path`, running its `-on_load` hook if present.
    ///
    /// # Errors
    ///
    /// Returns [`CoreVmError`] if the file cannot be read, fails bytecode validation,
    /// or its `-on_load` function does not return `ok`.
    pub fn load_file(&mut self, path: impl AsRef<Path>) -> Result<String, CoreVmError> {
        let p = path.as_ref();
        let bytes = std::fs::read(p).map_err(|source| CoreVmError::Io {
            path: p.display().to_string(),
            source,
        })?;
        self.load_bytes(&bytes, &p.display().to_string())
    }

    /// Parses and registers raw `.beam` bytes, executing any `-on_load` hook before returning.
    ///
    /// # Errors
    ///
    /// Returns [`CoreVmError`] if bytecode validation or `-on_load` execution fails.
    pub fn load_bytes(&mut self, bytes: &[u8], label: &str) -> Result<String, CoreVmError> {
        let code_mod = load_beam_module(bytes, &self.atoms).map_err(|e| CoreVmError::BeamLoad {
            label: label.to_owned(),
            detail: format!("{e:?}"),
        })?;
        let mod_name = self
            .atoms
            .resolve(code_mod.name_atom)
            .unwrap_or_else(|| label.to_owned());
        let file_reg = Arc::clone(&self.file_registry);
        let sock_reg = Arc::clone(&self.socket_registry);
        let ets_reg = Arc::clone(&self.ets_registry);
        let dir_ref = Arc::clone(&self.dir);
        let atoms_ref = Arc::clone(&self.atoms);
        let budget = self.config.reduction_budget;
        let max_turns = self.config.max_turns;
        match &mut self.cluster {
            CoreClusterBackend::Single(sim) => {
                with_core_spawn_host(&dir_ref, &atoms_ref, || {
                    dreamvm_ets::core_rehost::with_active_core_ets_registry(&ets_reg, || {
                        dreamvm_bif_file::core_file::with_core_file_registry(file_reg, || {
                            dreamvm_bif_inet::core_inet::with_core_socket_registry(sock_reg, || {
                                sim.load_beam_module(code_mod, budget, max_turns)
                                    .map_err(|e| CoreVmError::BeamLoad {
                                        label: mod_name.clone(),
                                        detail: format!("{e:?}"),
                                    })
                            })
                        })
                    })
                })?;
            }
            CoreClusterBackend::Multi(pool) => {
                pool.load_beam_module(code_mod, std::time::Duration::from_secs(30))
                    .map_err(|e| CoreVmError::BeamLoad {
                        label: mod_name.clone(),
                        detail: format!("{e:?}"),
                    })?;
            }
        }
        self.drain_resource_finalizers();
        Ok(mod_name)
    }

    /// Preloads DREAM's embedded boot/kernel support `.beam` modules (`dreamvm_user_io`,
    /// `dreamvm_boot_driver`, `dreamvm_log_handler`, `dreamvm_dist_ac`, `dreamvm_net_kernel`)
    /// and seeds `{dreamvm_user_io, encoding}` in `persistent_term`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreVmError`] if any embedded `.beam` fails validation.
    pub fn preload_boot_support_modules(&mut self) -> Result<(), CoreVmError> {
        let needed = [
            (
                "dreamvm_user_io",
                DREAMVM_USER_IO_BEAM,
                "dreamvm_user_io.beam",
            ),
            (
                "dreamvm_boot_driver",
                DREAMVM_BOOT_DRIVER_BEAM,
                "dreamvm_boot_driver.beam",
            ),
            (
                "dreamvm_log_handler",
                dreamvm_logging::DREAMVM_LOG_HANDLER_BEAM,
                "dreamvm_log_handler.beam",
            ),
            (
                "dreamvm_dist_ac",
                DREAMVM_DIST_AC_BEAM,
                "dreamvm_dist_ac.beam",
            ),
            (
                "dreamvm_net_kernel",
                DREAMVM_NET_KERNEL_BEAM,
                "dreamvm_net_kernel.beam",
            ),
        ];
        let cs_now = self.code_server();
        for (mod_name, bytes, label) in needed {
            let ma = self.atoms.intern(mod_name);
            if cs_now.active_id_of(ma).is_none() {
                self.load_bytes(bytes, label)?;
            }
        }

        // Seed `{dreamvm_user_io, encoding} => unicode | latin1` into `persistent_term`
        // so `dreamvm_user_io:default_opts/0` selects the configured stream encoding.
        let cs = self.code_server();
        let atoms = &self.atoms;
        let enc_str = if self.config.unicode_io {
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
        let mut owner = RegionOwner::with_literals(128, 32, Arc::clone(cs.global_literals()));
        let kw = etf_to_raw_word_on_owner(&mut owner, atoms, &key_etf);
        let vw = etf_to_raw_word_on_owner(&mut owner, atoms, &val_etf);
        let _ = owner.with_heap_mut(|h| self.shared_cs.persistent_terms.put(h, kw, vw));
        Ok(())
    }

    /// Starts the primordial `init` relay and preloaded sinks (`erl_prim_loader`,
    /// `erts_code_purger`, `inet_gethost_native`) without claiming `user`, `standard_error`, or
    /// `user_drv`, which OTP's `.boot` script (`kernel_sup`) owns.
    ///
    /// # Errors
    ///
    /// Returns [`CoreVmError`] if starting `dreamvm_user_io:ensure_init_relay/0` fails.
    pub fn ensure_init_relay_before_boot(&mut self) -> Result<(), CoreVmError> {
        self.preload_boot_support_modules()?;
        match self.run_scheduled_etf("dreamvm_user_io", "ensure_init_relay", &[])? {
            CoreExecOutcome::Value(_) | CoreExecOutcome::Halted(_) => Ok(()),
            CoreExecOutcome::Exception { class, reason } => Err(CoreVmError::BeamLoad {
                label: "dreamvm_user_io:ensure_init_relay/0".to_owned(),
                detail: format!("{class}:{reason:?}"),
            }),
        }
    }

    /// Ensures the headless OTP kernel I/O and boot servers (`user`, `standard_error`,
    /// `init`, `user_drv`, `erl_prim_loader`, `erts_code_purger`) are running in this VM.
    ///
    /// # Errors
    ///
    /// Returns [`CoreVmError`] if loading or starting `dreamvm_user_io` fails.
    pub fn ensure_kernel_io(&mut self) -> Result<(), CoreVmError> {
        if self.kernel_io_ready {
            return Ok(());
        }
        self.preload_boot_support_modules()?;

        for app in ["kernel", "stdlib"] {
            let a = self.atoms.intern(app);
            let _ = self.shared_cs.mark_app_started(a);
        }

        match self.run_scheduled_etf("dreamvm_user_io", "ensure_kernel_io", &[])? {
            CoreExecOutcome::Value(_) | CoreExecOutcome::Halted(_) => {
                let fs2 = self.atoms.intern("file_server_2");
                if self.dir.whereis_name(fs2).is_none()
                    && self.check_module_export("file_server", "start", 0).is_ok()
                {
                    let _ = self.run_scheduled_etf("file_server", "start", &[]);
                }
                self.kernel_io_ready = true;
                Ok(())
            }
            CoreExecOutcome::Exception { class, reason } => Err(CoreVmError::BeamLoad {
                label: "dreamvm_user_io:ensure_kernel_io/0".to_owned(),
                detail: format!("{class}:{reason:?}"),
            }),
        }
    }

    /// Executes a parsed OTP [`dreamvm_code_server::BootScript`] on `dreamvm_boot_driver:run/1`,
    /// applying `{path, [Dir]}` directives (`$ROOT` and `-boot_var` expansion) beforehand.
    ///
    /// `publish_init_status`:
    /// - `None`: leave `init:get_status/0` untouched.
    /// - `Some(false)`: deferred (`boot_status_begin_deferred` — startup stays `starting`).
    /// - `Some(true)`: completing (`boot_status_begin` — startup transitions to `started`).
    ///
    /// # Errors
    ///
    /// Returns [`CoreVmError`] if `dreamvm_boot_driver` cannot load or execution exceeds `max_turns`.
    pub fn run_boot_script(
        &mut self,
        script: &dreamvm_code_server::BootScript,
        root_dir: Option<&Path>,
        boot_vars: &std::collections::HashMap<String, std::path::PathBuf>,
        embedded_mode: bool,
        publish_init_status: Option<bool>,
    ) -> Result<CoreExecOutcome, CoreVmError> {
        self.preload_boot_support_modules()?;

        let mut vars: std::collections::HashMap<&str, std::borrow::Cow<'_, str>> =
            std::collections::HashMap::new();
        if let Some(root) = root_dir {
            vars.insert("ROOT", root.to_string_lossy());
        }
        for (name, dir) in boot_vars {
            vars.insert(name.as_str(), dir.to_string_lossy());
        }
        if let Ok(dirs) = script.resolved_path_dirs(|v| vars.get(v).map(|s| s.as_ref()))
            && !dirs.is_empty()
        {
            let mut cp = self.code_path.write().unwrap_or_else(|e| e.into_inner());
            for dir in dirs {
                let dir_str = dir.to_string_lossy().into_owned();
                cp.add_pathz(dir);
                self.shared_cs.add_dynamic_code_path(dir_str, false);
            }
        }

        let script_etf = build_core_boot_script_etf(script, embedded_mode, publish_init_status);
        self.run_scheduled_etf("dreamvm_boot_driver", "run", &[script_etf])
    }

    /// Spawns `module:function(args...)` asynchronously onto the cluster without waiting for exit.
    pub fn spawn_background_beam_mfa(
        &mut self,
        module: &str,
        function: &str,
        args: &[EtfTerm],
    ) -> RawWord {
        let cs = self.code_server();
        let det_args: Vec<DetachedTerm> = args
            .iter()
            .map(|t| etf_to_detached(&self.atoms, cs.global_literals(), t))
            .collect();
        match &mut self.cluster {
            CoreClusterBackend::Single(sim) => sim.spawn_beam_mfa(module, function, &det_args),
            CoreClusterBackend::Multi(pool) => pool.spawn_beam_mfa(module, function, &det_args),
        }
    }

    /// Spawns `module:function(args...)` on the multi-scheduler cluster and drives it
    /// until `pid` completes or the VM halts.
    ///
    /// # Errors
    ///
    /// Returns [`CoreVmError`] if native compilation fails or `max_turns` is exceeded.
    pub fn run_scheduled_etf(
        &mut self,
        module: &str,
        function: &str,
        args: &[EtfTerm],
    ) -> Result<CoreExecOutcome, CoreVmError> {
        let cs = self.code_server();
        let det_args: Vec<DetachedTerm> = args
            .iter()
            .map(|t| etf_to_detached(&self.atoms, cs.global_literals(), t))
            .collect();
        match &mut self.cluster {
            CoreClusterBackend::Single(sim) => {
                sim.clear_halt_status();
                let root_pid = sim.spawn_beam_mfa(module, function, &det_args);
                sim.set_target_actor(Some(root_pid));
                let turns = self.drive_cluster()?;
                if let CoreClusterBackend::Single(sim2) = &mut self.cluster {
                    sim2.set_target_actor(None);
                    if let Some(status) = sim2.halt_status() {
                        return Ok(CoreExecOutcome::Halted(status));
                    }
                    if turns >= self.config.max_turns && sim2.completed_record(root_pid).is_none() {
                        return Err(CoreVmError::TurnLimitExceeded {
                            mfa: format!("{module}:{function}/{}", args.len()),
                            max_turns: self.config.max_turns,
                        });
                    }
                }
                Ok(self.project_completed_actor(root_pid))
            }
            CoreClusterBackend::Multi(pool) => {
                pool.clear_halt_status();
                let root_pid = pool.spawn_beam_mfa(module, function, &det_args);
                let finished = if self.config.max_turns == usize::MAX {
                    loop {
                        if pool.wait_for_target_or_halt(root_pid, std::time::Duration::from_secs(5))
                            || pool.halt_status().is_some()
                        {
                            break true;
                        }
                    }
                } else {
                    pool.wait_for_target_or_halt(root_pid, std::time::Duration::from_secs(300))
                };
                let halt_opt = pool.halt_status();
                self.drain_resource_finalizers();
                if let Some(status) = halt_opt {
                    return Ok(CoreExecOutcome::Halted(status));
                }
                if !finished {
                    return Err(CoreVmError::TurnLimitExceeded {
                        mfa: format!("{module}:{function}/{}", args.len()),
                        max_turns: self.config.max_turns,
                    });
                }
                Ok(self.project_completed_actor(root_pid))
            }
        }
    }

    /// Parks a long-lived daemon VM until `erlang:halt` (`Ok(Some(code))`) or `stop_flag` (`Ok(None)`).
    ///
    /// # Errors
    ///
    /// Returns [`CoreVmError`] if native JIT execution faults.
    pub fn park_daemon_until_halt_or_stop(
        &mut self,
        stop_flag: &core::sync::atomic::AtomicBool,
    ) -> Result<Option<i32>, CoreVmError> {
        let ets_reg = Arc::clone(&self.ets_registry);
        let file_reg = Arc::clone(&self.file_registry);
        let sock_reg = Arc::clone(&self.socket_registry);
        let dir_ref = Arc::clone(&self.dir);
        let atoms_ref = Arc::clone(&self.atoms);
        let budget = self.config.reduction_budget;
        let out = match &mut self.cluster {
            CoreClusterBackend::Single(sim) => with_core_spawn_host(&dir_ref, &atoms_ref, || {
                dreamvm_ets::core_rehost::with_active_core_ets_registry(&ets_reg, || {
                    dreamvm_bif_file::core_file::with_core_file_registry(file_reg, || {
                        dreamvm_bif_inet::core_inet::with_core_socket_registry(sock_reg, || {
                            if let Some(jit) = &mut self.jit_backend {
                                jit.park_cluster_until_halt_or_stop(sim, budget, stop_flag)
                                    .map_err(CoreVmError::Jit)
                            } else {
                                Ok(sim.park_until_halt_or_stop(budget, stop_flag, None))
                            }
                        })
                    })
                })
            }),
            CoreClusterBackend::Multi(pool) => Ok(pool.park_until_halt_or_stop(stop_flag)),
        };
        self.drain_resource_finalizers();
        out
    }

    /// Verifies that `module` is loaded (or autoloadable on `CodePath`) and exports `function/arity`.
    ///
    /// # Errors
    ///
    /// Returns `Err(false)` when `module` does not exist, and `Err(true)` when `module` is loaded
    /// but `function/arity` is not exported.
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
    /// when `io_lib` is available on the code path, or returns `Ok(None)` when `io_lib` is absent.
    ///
    /// # Errors
    ///
    /// Returns [`CoreVmError`] if cluster execution faults.
    pub fn format_term_pretty(&mut self, term: &EtfTerm) -> Result<Option<String>, CoreVmError> {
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
            CoreExecOutcome::Value(v) => v,
            _ => return Ok(None),
        };
        match self.run_scheduled_etf("erlang", "iolist_to_binary", &[chars])? {
            CoreExecOutcome::Value(EtfTerm::Binary(ref bytes)) => {
                Ok(Some(String::from_utf8_lossy(bytes).into_owned()))
            }
            _ => Ok(None),
        }
    }

    /// Evaluates an Erlang expression string (`erl -eval`) with OTP's optional trailing-dot rule.
    ///
    /// # Errors
    ///
    /// Returns [`CoreVmError`] if kernel I/O setup or cluster execution fails.
    pub fn eval_erlang_expr(&mut self, expr: &str) -> Result<CoreExecOutcome, CoreVmError> {
        self.ensure_kernel_io()?;
        let bin = EtfTerm::Binary(expr.as_bytes().to_vec());
        self.run_scheduled_etf("dreamvm_boot_driver", "eval", &[bin])
    }

    /// Executes an ordered sequence of `erl` command-line boot actions (`-eval`, `-s`, `-run`, `-S`).
    ///
    /// Stops early if any action calls `erlang:halt` / `init:stop` or raises an uncaught exception.
    ///
    /// # Errors
    ///
    /// Returns [`CoreVmError`] if kernel I/O setup or cluster execution fails.
    pub fn run_erl_boot_actions(
        &mut self,
        actions: &[CoreBootAction],
    ) -> Result<CoreExecOutcome, CoreVmError> {
        self.ensure_kernel_io()?;
        let mut last = CoreExecOutcome::Value(EtfTerm::Atom(Atom::known("ok")));
        for action in actions {
            last = match action {
                CoreBootAction::Eval(expr) => self.eval_erlang_expr(expr)?,
                CoreBootAction::Apply {
                    module,
                    function,
                    args,
                } => self.run_scheduled_etf(module, function, args)?,
            };
            if matches!(
                last,
                CoreExecOutcome::Halted(_) | CoreExecOutcome::Exception { .. }
            ) {
                return Ok(last);
            }
        }
        Ok(last)
    }

    /// Boots the Elixir application (`elixir:start/2`) and runs `elixir:start_cli/0` with `plain_args`.
    ///
    /// # Errors
    ///
    /// Returns [`CoreVmError`] if kernel I/O setup, `elixir:start/2`, or `elixir:start_cli/0` fails.
    pub fn run_elixir_cli(
        &mut self,
        plain_args: &[String],
        elixir_lib_root: Option<&str>,
    ) -> Result<CoreExecOutcome, CoreVmError> {
        let mut init_flags = vec![(
            "root".to_owned(),
            vec![vec![dreamvm_code_server::EMBEDDED_OTP_ROOT.to_owned()]],
        )];
        if let Some(home) = std::env::var_os("HOME") {
            init_flags.push((
                "home".to_owned(),
                vec![vec![home.to_string_lossy().into_owned()]],
            ));
        }
        if let Some(ex_root) = elixir_lib_root {
            init_flags.push(("elixir_root".to_owned(), vec![vec![ex_root.to_owned()]]));
        }
        init_flags.push(("noshell".to_owned(), vec![vec![]]));
        self.set_init_args(init_flags, plain_args.to_vec());
        self.ensure_kernel_io()?;

        for app in ["compiler", "crypto", "syntax_tools", "elixir", "logger"] {
            let a = self.atoms.intern(app);
            let _ = self.shared_cs.mark_app_started(a);
        }

        self.eval_erlang_expr(
            "process_flag(trap_exit, true), \
             case ets:whereis(ac_tab) of \
                 undefined -> _ = ets:new(ac_tab, [set, public, named_table]); \
                 _ -> ok \
             end, \
             case ets:whereis(logger) of \
                 undefined -> \
                     _ = ets:new(logger, [set, public, named_table]), \
                     _ = ets:insert(logger, {'$primary_config$', #{level => notice, filter_default => log, filters => [], handlers => [], metadata => #{}}}), \
                     _ = persistent_term:put({logger_config, '$primary_config$'}, 5); \
                 _ -> ok \
             end, \
             _ = elixir:start(normal, []), \
             elixir:start_cli().",
        )
    }

    fn drive_cluster(&mut self) -> Result<usize, CoreVmError> {
        let ets_reg = Arc::clone(&self.ets_registry);
        let file_reg = Arc::clone(&self.file_registry);
        let sock_reg = Arc::clone(&self.socket_registry);
        let dir_ref = Arc::clone(&self.dir);
        let atoms_ref = Arc::clone(&self.atoms);
        let budget = self.config.reduction_budget;
        let max_turns = self.config.max_turns;
        let res = match &mut self.cluster {
            CoreClusterBackend::Single(sim) => with_core_spawn_host(&dir_ref, &atoms_ref, || {
                dreamvm_ets::core_rehost::with_active_core_ets_registry(&ets_reg, || {
                    dreamvm_bif_file::core_file::with_core_file_registry(file_reg, || {
                        dreamvm_bif_inet::core_inet::with_core_socket_registry(sock_reg, || {
                            if let Some(jit) = &mut self.jit_backend {
                                jit.run_cluster_until_quiescent(sim, budget, max_turns)
                                    .map_err(CoreVmError::Jit)
                            } else {
                                Ok(sim.run_until_quiescent(budget, max_turns))
                            }
                        })
                    })
                })
            }),
            CoreClusterBackend::Multi(_) => Ok(0),
        };
        self.drain_resource_finalizers();
        res
    }

    /// Sweeps unreferenced `HDR_COLD_HANDLE` slots and runs pending Rustler destructors/`down` callbacks.
    pub fn drain_resource_finalizers(&self) {
        let _ = dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(
            &self.shared_cs.resources,
        );
        if self.rustler_host.native_domain.has_pending_finalizers() {
            let mut cb_env = CoreVmRustlerEnv::new(
                Arc::clone(&self.atoms),
                Arc::clone(&self.rustler_host),
                RawWord::nil(),
            );
            let _ = self.rustler_host.drain_finalizers(&mut cb_env, 1_024);
        }
    }

    fn project_completed_actor(&self, pid: RawWord) -> CoreExecOutcome {
        let rec_opt = match &self.cluster {
            CoreClusterBackend::Single(sim) => sim.completed_record(pid),
            CoreClusterBackend::Multi(pool) => pool.completed_record(pid),
        };
        let Some(rec) = rec_opt else {
            return CoreExecOutcome::Exception {
                class: "exit".to_owned(),
                reason: EtfTerm::Atom(Atom::known("noproc")),
            };
        };
        let cs_arc = self.code_server();
        let lits = cs_arc.global_literals();
        let atoms = &self.atoms;
        let cs = Some(&*cs_arc);
        if let Some(ret) = &rec.normal_return {
            CoreExecOutcome::Value(detached_to_etf_with_code(ret, atoms, lits, cs))
        } else if let Some((cls_atom, rsn_det)) = &rec.uncaught_exception {
            let class = atoms
                .resolve(*cls_atom)
                .unwrap_or_else(|| "error".to_owned());
            let reason = detached_to_etf_with_code(rsn_det, atoms, lits, cs);
            CoreExecOutcome::Exception { class, reason }
        } else {
            let reason = detached_to_etf_with_code(&rec.exit_reason, atoms, lits, cs);
            let class = atoms
                .resolve(ATOM_ERROR)
                .unwrap_or_else(|| "error".to_owned());
            CoreExecOutcome::Exception { class, reason }
        }
    }
}

fn install_code_path_hooks(cs: &mut CodeServer, code_path: &Arc<RwLock<CodePath>>) {
    let cp_loader = Arc::clone(code_path);
    cs.set_autoloader(Arc::new(move |mod_name: &str, dyn_paths: &[String]| {
        let cp = cp_loader.read().unwrap_or_else(|e| e.into_inner());
        // 1. Check runtime-added `code:add_path*` / `-pa` / `-pz` directories first.
        for dir_str in dyn_paths {
            let dir = Path::new(dir_str);
            for archive in cp.embedded_archives() {
                if let Some(bytes) = archive.read_module_bytes(dir, mod_name) {
                    return Some(bytes);
                }
            }
            if !cp.embedded_owns(dir) {
                let candidate = dir.join(format!("{mod_name}.beam"));
                if let Ok(bytes) = std::fs::read(&candidate) {
                    return Some(bytes);
                }
            }
        }
        // 2. Fall back to full `CodePath::resolve_module` (including `.ez` and primary archives).
        let atom = Atom::from_utf8(mod_name.as_bytes()).ok()?;
        cp.resolve_module(&atom)
            .ok()
            .flatten()
            .map(|resolved| resolved.bytes)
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

fn etf_to_raw_word_on_owner(owner: &mut RegionOwner, atoms: &AtomTable, term: &EtfTerm) -> RawWord {
    let (mut root, ov) = owner
        .with_heap_mut(|heap| alloc_etf_in_heap(heap, atoms, term))
        .expect("valid RegionOwner");
    if ov.is_some() {
        owner.collect_minor(core::slice::from_mut(&mut root), ov.as_ref());
    }
    root
}

fn etf_to_detached(atoms: &AtomTable, lit_pool: &Arc<[RawWord]>, term: &EtfTerm) -> DetachedTerm {
    let mut owner = RegionOwner::with_literals(256, 64, Arc::clone(lit_pool));
    let w = etf_to_raw_word_on_owner(&mut owner, atoms, term);
    DetachedTerm::from_owner(&mut owner, w)
}

fn detached_to_etf_with_code(
    det: &DetachedTerm,
    atoms: &AtomTable,
    lit_pool: &Arc<[RawWord]>,
    cs: Option<&CodeServer>,
) -> EtfTerm {
    let mut owner = RegionOwner::with_literals(256, 64, Arc::clone(lit_pool));
    let w = det.materialize_into(&mut owner);
    owner
        .with_turn_read(w, |read, _| raw_word_to_etf_with_code(read, atoms, cs, w))
        .expect("TurnRead over DetachedTerm copy")
}

fn alloc_etf_in_heap(heap: &mut HeapMut<'_>, atoms: &AtomTable, term: &EtfTerm) -> RawWord {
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
                .map(|e| alloc_etf_in_heap(heap, atoms, e))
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
            let mut cur = alloc_etf_in_heap(heap, atoms, tail);
            for elem in elements.iter().rev() {
                let h = alloc_etf_in_heap(heap, atoms, elem);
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
                let kw = alloc_etf_in_heap(heap, atoms, k);
                let vw = alloc_etf_in_heap(heap, atoms, v);
                if let Ok(next) = map_put_raw(heap, acc, kw, vw) {
                    acc = next;
                }
            }
            acc
        }
        EtfTerm::Pid(p) => RawWord::local_pid(0, (p.serial() & 0x3FFF) as u16, p.id()),
        EtfTerm::Port(p) => RawWord::port(p.id() as u32, (p.creation() & 0x3FFF) as u16),
        EtfTerm::Reference(r) => {
            let id0 = u64::from(r.ids().first().copied().unwrap_or(1));
            let top = heap.young_top;
            if let Some(end) = top.checked_add(2)
                && let Some(dst) = heap.young.get_mut(top..end)
            {
                dst[0] = RawWord::local_ref_header();
                dst[1] = RawWord(id0);
                heap.young_top = end;
                RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
            } else {
                heap.overflow_mut().alloc_local_ref(id0)
            }
        }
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
            let cpid = RawWord::local_pid(0, (nf.pid.serial() & 0x3FFF) as u16, nf.pid.id());
            let mut fvs = Vec::with_capacity(nf.free_vars.len());
            for fv in &nf.free_vars {
                fvs.push(alloc_etf_in_heap(heap, atoms, fv));
            }
            let packed = (u64::from(nf.index) << 32) | u64::from(m);
            let meta0 =
                RawWord::small((i64::from(nf.arity) << 32) | i64::from(nf.old_index as u32));
            let meta1 = RawWord::small(i64::from(nf.old_uniq));
            let mut payload = Vec::with_capacity(4 + fvs.len());
            payload.push(meta0);
            payload.push(meta1);
            payload.push(uniq_bin);
            payload.push(cpid);
            payload.extend_from_slice(&fvs);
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
                vals.push(alloc_etf_in_heap(heap, atoms, v));
            }
            let kt_w = if keys.is_empty() {
                RawWord::EMPTY_TUPLE
            } else {
                let flags = compute_key_tuple_flags(&keys);
                heap.overflow_mut().alloc_key_tuple(flags, &keys)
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
        if is_neg && mag <= (1u64 << 60) {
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

fn raw_word_to_etf_with_code(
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
    if let Some((sched, r#gen, id)) = w.as_pid() {
        return EtfTerm::Pid(EtfPid::new(
            Atom::known("nonode@nohost"),
            id,
            (u32::from(sched) << 14) | u32::from(r#gen),
            0,
        ));
    }
    if let Some((id, r#gen)) = w.as_port() {
        return EtfTerm::Port(EtfPort::new(
            Atom::known("nonode@nohost"),
            u64::from(id),
            u32::from(r#gen),
        ));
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
                if let Some(bv) = read_binary(read, read.brand(w)) {
                    return EtfTerm::Binary(bv.as_slice().to_vec());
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
                let last =
                    read_bits_be_u64(read, read.brand(w), pos, usize::from(rem)).unwrap_or(0) as u8;
                bytes.push(last << (8 - rem));
                if let Ok(bb) = BitBinary::new(bytes, rem) {
                    return EtfTerm::BitBinary(bb);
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
            HDR_LOCAL_REF => {
                let ref_id = s[idx + 1].0;
                if let Ok(r) = EtfRef::new(
                    Atom::known("nonode@nohost"),
                    0,
                    &[ref_id as u32, (ref_id >> 32) as u32],
                ) {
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
                    cs.and_then(|c| c.get_by_id(packed as u32))
                } else {
                    cs.and_then(|c| c.active_id_of(packed as u32))
                        .and_then(|id| cs?.get_by_id(id))
                };
                if let Some(tm) = tmod
                    && let Some(lam) = tm.lambdas.get(lam_idx)
                {
                    let m_str = atoms.resolve(tm.name_atom).unwrap_or_default();
                    let free_vars = (0..payload)
                        .map(|i| raw_word_to_etf_with_code(read, atoms, cs, s[idx + 2 + i]))
                        .collect();
                    return EtfTerm::new_fun(NewFun {
                        size: 0,
                        arity: lam.arity,
                        uniq: tm.md5,
                        index: lam.index,
                        module: Atom::from_utf8(m_str.as_bytes())
                            .unwrap_or_else(|_| Atom::known("erlang")),
                        old_index: lam.old_index as i32,
                        old_uniq: lam.old_uniq as i32,
                        pid: EtfPid::new(Atom::known("nonode@nohost"), 1, 0, 0),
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
                let kt_w = s[idx + 2];
                let mut fields = Vec::with_capacity(arity);
                if kt_w.tag() == TAG_BOXED {
                    let ks = read.space_slice(kt_w.0);
                    let kidx = kt_w.ptr_index();
                    for i in 0..arity {
                        let fa = ks[kidx + 1 + i].as_atom().unwrap_or(0);
                        let fname = atoms.resolve(fa).unwrap_or_default();
                        let fval = raw_word_to_etf_with_code(read, atoms, cs, s[idx + 3 + i]);
                        if let Ok(fatom) = Atom::from_utf8(fname.as_bytes()) {
                            fields.push((fatom, fval));
                        }
                    }
                }
                if let (Ok(module), Ok(name)) = (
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
    let mut owner = RegionOwner::with_literals(128, 32, Arc::clone(cs.global_literals()));
    let pairs = [
        (
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("kernel")),
                EtfTerm::Atom(
                    Atom::from_utf8(b"inet_backend").unwrap_or_else(|_| Atom::known("undefined")),
                ),
            ]),
            EtfTerm::Atom(Atom::from_utf8(b"socket").unwrap_or_else(|_| Atom::known("undefined"))),
        ),
        (
            EtfTerm::Atom(
                Atom::from_utf8(b"erl_prim_loader").unwrap_or_else(|_| Atom::known("undefined")),
            ),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(
                    Atom::from_utf8(b"efile").unwrap_or_else(|_| Atom::known("undefined")),
                ),
                EtfTerm::Atom(Atom::known("undefined")),
            ]),
        ),
    ];
    for (k_etf, v_etf) in pairs {
        let kw = etf_to_raw_word_on_owner(&mut owner, atoms, &k_etf);
        let vw = etf_to_raw_word_on_owner(&mut owner, atoms, &v_etf);
        let _ = owner.with_heap_mut(|h| cs.persistent_terms.put(h, kw, vw));
    }
}

fn install_ets_host_hooks(
    ets_registry: &Arc<dreamvm_ets::core_rehost::CoreEtsRegistry>,
    dir: &Arc<dreamvm_core_actor::PidSlotDirectory>,
    atoms: &Arc<AtomTable>,
    shared_lits: &Arc<[RawWord]>,
    scheduler_count: usize,
) {
    let dir_alive = Arc::clone(dir);
    let dir_transfer = Arc::clone(dir);
    let atoms_transfer = Arc::clone(atoms);
    let lits_transfer = Arc::clone(shared_lits);
    let dir_self = Arc::clone(dir);
    let lits_self = Arc::clone(shared_lits);

    ets_registry.set_host_hooks(dreamvm_ets::core_rehost::CoreEtsHostHooks {
        is_alive: Some(Arc::new(move |pid| dir_alive.is_alive(pid))),
        on_transfer: Some(Arc::new(move |transfer| {
            let mut owner = RegionOwner::with_literals(256, 64, Arc::clone(&lits_transfer));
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
            let mut owner = RegionOwner::with_literals(256, 64, Arc::clone(&lits_self));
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

fn install_file_virtual_fs_hooks(
    file_registry: &Arc<dreamvm_bif_file::core_file::CoreFileRegistry>,
    code_path: &Arc<RwLock<CodePath>>,
) {
    let cp1 = Arc::clone(code_path);
    let cp2 = Arc::clone(code_path);
    let cp3 = Arc::clone(code_path);
    let cp4 = Arc::clone(code_path);
    let cp5 = Arc::clone(code_path);
    file_registry.set_virtual_fs(dreamvm_bif_file::core_file::CoreVirtualFsHooks {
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
        materialize_file: Some(Arc::new(move |path| {
            cp5.read()
                .unwrap_or_else(|e| e.into_inner())
                .materialize_embedded_file(path)
        })),
    });
}

fn install_socket_notification_sink(
    socket_registry: &Arc<dreamvm_bif_inet::core_inet::CoreSocketRegistry>,
    dir: &Arc<dreamvm_core_actor::PidSlotDirectory>,
    atoms: &Arc<AtomTable>,
    shared_lits: &Arc<[RawWord]>,
) {
    let dir_sink = Arc::clone(dir);
    let atoms_sink = Arc::clone(atoms);
    let lits_sink = Arc::clone(shared_lits);
    socket_registry.set_notification_sink(Some(Arc::new(move |note| {
        let (target_pid, from_pid) = match note {
            dreamvm_bif_inet::core_inet::CoreSocketNotification::Select { target_pid, .. }
            | dreamvm_bif_inet::core_inet::CoreSocketNotification::Abort { target_pid, .. }
            | dreamvm_bif_inet::core_inet::CoreSocketNotification::Down { target_pid, .. } => {
                (target_pid, RawWord::nil())
            }
            dreamvm_bif_inet::core_inet::CoreSocketNotification::Registry { from_pid, .. } => {
                let reg_atom = atoms_sink.intern("socket_registry");
                let Some(reg_pid) = dir_sink.whereis_name(reg_atom) else {
                    return;
                };
                (reg_pid, from_pid)
            }
        };
        let mut owner = RegionOwner::with_literals(128, 32, Arc::clone(&lits_sink));
        let msg_w = dreamvm_bif_inet::core_inet::build_socket_notification_on_owner(
            &mut owner,
            &atoms_sink,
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

struct CoreVmRustlerEnv {
    atoms: Arc<AtomTable>,
    host: Arc<dreamvm_code_server::nif_interception::CoreRustlerVmHost>,
    pid_domain: dreamvm_bif_traits::LocalPidDomain,
    caller_pid: Option<dreamvm_term::Pid>,
    ref_seq: u32,
}

impl CoreVmRustlerEnv {
    fn new(
        atoms: Arc<AtomTable>,
        host: Arc<dreamvm_code_server::nif_interception::CoreRustlerVmHost>,
        self_pid: RawWord,
    ) -> Self {
        let pid_domain =
            dreamvm_bif_traits::LocalPidDomain::from_vm_domain(host.identity_domain.clone());
        let caller_pid = self_pid.as_pid().and_then(|(_, generation, local_id)| {
            host.identity_domain
                .mint_pid(local_id, u32::from(generation))
                .ok()
        });
        Self {
            atoms,
            host,
            pid_domain,
            caller_pid,
            ref_seq: 1,
        }
    }
}

impl dreamvm_resources::NativeLoadTimeslice for CoreVmRustlerEnv {
    fn consume_timeslice(&mut self, _percent: i32) -> bool {
        false
    }
}

impl dreamvm_bif_traits::NifCallProcessEnv for CoreVmRustlerEnv {
    fn make_ref(&mut self) -> dreamvm_term::Ref {
        let id = self.ref_seq;
        self.ref_seq = self.ref_seq.wrapping_add(1);
        self.host
            .identity_domain
            .mint_ref([id, 0, 0])
            .expect("mint local callback ref")
    }

    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<dreamvm_bif_traits::NifCallTermDocument>, usize)> {
        if data.len() >= 2 && data[0] == 131 && data[1] == 80 {
            return None;
        }
        let nodes = dreamvm_core_word::NodeIdentityTable::new();
        let vm_id = dreamvm_core_heap::etf_wire::VmIdentity::new(&self.atoms, "nonode@nohost", 0);
        let opts = dreamvm_core_heap::etf_wire::EtfDecodeOpts {
            safe,
            used: true,
            ..Default::default()
        };
        let mut owner = RegionOwner::with_capacity(256, 64);
        let (decoded_res, ov) = owner.with_heap_mut(|heap| {
            dreamvm_core_heap::etf_wire::decode_etf_v131_to_heap(
                data,
                heap,
                &self.atoms,
                &nodes,
                &vm_id,
                opts,
            )
        })?;
        let decoded = decoded_res.ok()?;
        let mut w = decoded.root;
        if ov.is_some() {
            owner.collect_minor(core::slice::from_mut(&mut w), ov.as_ref());
        }
        let etf_term = owner.with_turn_read(w, |read, _| {
            raw_word_to_etf_with_code(read, &self.atoms, None, w)
        })?;
        let doc = etf_term_to_call_doc(&etf_term, &self.host.identity_domain)?;
        Some((doc, decoded.bytes_consumed))
    }

    fn self_pid(&self) -> Option<dreamvm_term::Pid> {
        self.caller_pid.clone()
    }

    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        self.pid_domain.clone()
    }

    fn intern_atom_utf8(
        &mut self,
        name: &str,
    ) -> Result<Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        if name.chars().count() > 255 {
            return Err(dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit);
        }
        let _ = self.atoms.intern(name);
        Atom::from_utf8(name.as_bytes())
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
    }

    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        if bytes.len() > 255 {
            return Err(dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit);
        }
        let mut s = String::with_capacity(bytes.len());
        for &b in bytes {
            s.push(b as char);
        }
        self.intern_atom_utf8(&s)
    }

    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<Atom> {
        if bytes.len() > 255 {
            return None;
        }
        let mut s = String::with_capacity(bytes.len());
        for &b in bytes {
            s.push(b as char);
        }
        let found = self
            .atoms
            .with_read_slice(|slice| slice.iter().skip(1).any(|entry| entry == &s));
        if !found {
            return None;
        }
        Atom::from_utf8(s.as_bytes()).ok()
    }

    fn canonical_local_pid(&mut self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        self.pid_domain.contains(pid).then(|| pid.clone())
    }

    fn is_process_alive(&mut self, pid: &dreamvm_term::Pid) -> bool {
        self.pid_domain.contains(pid) && self.host.is_pid_alive(pid)
    }

    fn whereis(&mut self, name: &Atom) -> Option<dreamvm_term::Pid> {
        self.host.whereis_pid(name)
    }

    fn nif_send_selected(
        &mut self,
        target: &dreamvm_term::Pid,
        msg: Arc<dreamvm_bif_traits::NifCallTermDocument>,
    ) -> bool {
        self.pid_domain.contains(target) && self.host.send_selected(target, msg)
    }
}

impl dreamvm_bif_traits::NifResourceCallbackEnv for CoreVmRustlerEnv {
    fn make_ref(&mut self) -> dreamvm_term::Ref {
        dreamvm_bif_traits::NifCallProcessEnv::make_ref(self)
    }

    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<dreamvm_bif_traits::NifCallTermDocument>, usize)> {
        dreamvm_bif_traits::NifCallProcessEnv::decode_nif_external_term_selected(self, data, safe)
    }

    fn local_node(&self) -> Atom {
        self.host.local_node()
    }

    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        dreamvm_bif_traits::NifCallProcessEnv::local_pid_domain(self)
    }

    fn resource_identity_domain(&mut self) -> dreamvm_term::VmIdentityDomain {
        self.host.identity_domain.clone()
    }

    fn intern_atom_utf8(
        &mut self,
        name: &str,
    ) -> Result<Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        dreamvm_bif_traits::NifCallProcessEnv::intern_atom_utf8(self, name)
    }

    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        dreamvm_bif_traits::NifCallProcessEnv::intern_atom_latin1(self, bytes)
    }

    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<Atom> {
        dreamvm_bif_traits::NifCallProcessEnv::existing_atom_latin1(self, bytes)
    }

    fn canonical_local_pid(&mut self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        dreamvm_bif_traits::NifCallProcessEnv::canonical_local_pid(self, pid)
    }

    fn is_process_alive(&mut self, pid: &dreamvm_term::Pid) -> bool {
        dreamvm_bif_traits::NifCallProcessEnv::is_process_alive(self, pid)
    }

    fn whereis(&mut self, name: &Atom) -> Option<dreamvm_term::Pid> {
        dreamvm_bif_traits::NifCallProcessEnv::whereis(self, name)
    }

    fn nif_send_selected(
        &mut self,
        target: &dreamvm_term::Pid,
        msg: Arc<dreamvm_bif_traits::NifCallTermDocument>,
    ) -> bool {
        dreamvm_bif_traits::NifCallProcessEnv::nif_send_selected(self, target, msg)
    }
}

fn install_rustler_on_load_hook(
    cs: &CodeServer,
    atoms: &Arc<AtomTable>,
    rustler_host: &Arc<dreamvm_code_server::nif_interception::CoreRustlerVmHost>,
) {
    let atoms_ref = Arc::clone(atoms);
    let host_ref = Arc::clone(rustler_host);
    cs.set_nif_on_load(Arc::new(
        move |module_name: &str,
              caller_pid: RawWord,
              owner: &mut RegionOwner,
              load_info_raw: RawWord|
              -> Option<Result<(), RawWord>> {
            let mut ts =
                CoreVmRustlerEnv::new(Arc::clone(&atoms_ref), Arc::clone(&host_ref), caller_pid);
            let mut proc_env =
                CoreVmRustlerEnv::new(Arc::clone(&atoms_ref), Arc::clone(&host_ref), caller_pid);
            let outcome =
                host_ref.activate_module_on_load(module_name, &mut ts, &mut proc_env, || {
                    let etf_term = owner.with_turn_read(load_info_raw, |read, _| {
                        raw_word_to_etf_with_code(read, &atoms_ref, None, load_info_raw)
                    })?;
                    etf_term_to_term_document(&etf_term, &host_ref.identity_domain)
                })?;
            if outcome {
                Some(Ok(()))
            } else {
                Some(Err(RawWord::atom(atoms_ref.intern("load_failed"))))
            }
        },
    ));
}

fn install_rustler_vm_callbacks(
    rustler_host: &Arc<dreamvm_code_server::nif_interception::CoreRustlerVmHost>,
    dir: &Arc<dreamvm_core_actor::PidSlotDirectory>,
    atoms: &Arc<AtomTable>,
    shared_resources: &dreamvm_core_heap::cold_resources::SharedColdResourceTable,
    shared_lits: &Arc<[RawWord]>,
) {
    let dir_alive = Arc::clone(dir);
    let dir_whereis = Arc::clone(dir);
    let atoms_whereis = Arc::clone(atoms);
    let dom_whereis = rustler_host.identity_domain.clone();
    let dir_send = Arc::clone(dir);
    let atoms_send = Arc::clone(atoms);
    let res_send = shared_resources.clone();
    let lits_send = Arc::clone(shared_lits);
    let dir_node = Arc::clone(dir);
    let atoms_node = Arc::clone(atoms);

    rustler_host.set_callbacks(
        dreamvm_code_server::nif_interception::CoreRustlerVmCallbacks {
            is_alive: Arc::new(move |pid| {
                let ep = pid.to_erly();
                let raw = RawWord::local_pid(0, (ep.serial() & 0x3FFF) as u16, ep.id());
                // Check across all shards when `sched_id` is encoded in `local_id` or `0`:
                if dir_alive.is_alive(raw) {
                    return true;
                }
                for sched_idx in 1..dir_alive.num_schedulers() {
                    let alt = RawWord::local_pid(
                        sched_idx as u16,
                        (ep.serial() & 0x3FFF) as u16,
                        ep.id(),
                    );
                    if dir_alive.is_alive(alt) {
                        return true;
                    }
                }
                false
            }),
            whereis: Arc::new(move |name| {
                let atom_id = atoms_whereis.intern(name.as_str());
                let raw = dir_whereis.whereis_name(atom_id)?;
                let (_, generation, local_id) = raw.as_pid()?;
                dom_whereis.mint_pid(local_id, u32::from(generation)).ok()
            }),
            send_selected: Arc::new(move |target, doc| {
                let ep = target.to_erly();
                let mut resolved_pid = None;
                for sched_idx in 0..dir_send.num_schedulers() {
                    let candidate = RawWord::local_pid(
                        sched_idx as u16,
                        (ep.serial() & 0x3FFF) as u16,
                        ep.id(),
                    );
                    if dir_send.is_alive(candidate) {
                        resolved_pid = Some(candidate);
                        break;
                    }
                }
                let Some(target_pid) = resolved_pid else {
                    return true;
                };
                let mut owner = RegionOwner::with_literals(256, 64, Arc::clone(&lits_send));
                let Some(msg_w) = alloc_nif_doc_on_owner(&mut owner, &atoms_send, &res_send, &doc)
                else {
                    return false;
                };
                let payload = DetachedTerm::from_owner(&mut owner, msg_w);
                let _ = dir_send.send_signal(
                    target_pid,
                    dreamvm_core_actor::SignalEnvelope::Message {
                        from: RawWord::nil(),
                        payload,
                    },
                );
                true
            }),
            local_node: Arc::new(move || {
                let node_str = atoms_node
                    .resolve(dir_node.local_node_atom())
                    .unwrap_or_else(|| "nonode@nohost".to_owned());
                Atom::from_utf8(node_str.as_bytes())
                    .unwrap_or_else(|_| Atom::known("nonode@nohost"))
            }),
        },
    );
}

fn alloc_nif_doc_on_owner(
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    resources: &dreamvm_core_heap::cold_resources::SharedColdResourceTable,
    doc: &Arc<dreamvm_bif_traits::NifCallTermDocument>,
) -> Option<RawWord> {
    let (opt_root, ov) =
        owner.with_heap_mut(|heap| alloc_nif_doc_in_heap(heap, atoms, resources, doc))?;
    let mut root = opt_root?;
    if ov.is_some() {
        owner.collect_minor(core::slice::from_mut(&mut root), ov.as_ref());
    }
    Some(root)
}

fn alloc_nif_doc_in_heap(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    resources: &dreamvm_core_heap::cold_resources::SharedColdResourceTable,
    doc: &dreamvm_bif_traits::NifCallTermDocument,
) -> Option<RawWord> {
    use dreamvm_bif_traits::NifCallTermDocument as Doc;
    use dreamvm_code_server::nif_interception::RetainedMagicRefCold;
    use dreamvm_core_heap::cold_resources::alloc_cold_handle_in_heap;

    match doc {
        Doc::Nil => Some(RawWord::nil()),
        Doc::Atom(a) => Some(RawWord::atom(atoms.intern(a.as_str()))),
        Doc::Integer(bi) => {
            if let Ok(small) = i64::try_from(bi)
                && (-SMALL_MAX - 1..=SMALL_MAX).contains(&small)
            {
                return Some(RawWord::small(small));
            }
            let is_neg = bi
                .to_signed_bytes_le()
                .last()
                .is_some_and(|b| (*b & 0x80) != 0);
            let (_, bytes_le) = bi.to_bytes_le();
            Some(alloc_bigint_in_heap(heap, is_neg, &bytes_le))
        }
        Doc::Float(bits) => Some(alloc_float_in_heap(heap, f64::from_bits(*bits))),
        Doc::Binary(bytes) => Some(alloc_binary_raw(heap, bytes)),
        Doc::NativeResourceBinary(lease) => Some(alloc_binary_raw(heap, lease.as_slice())),
        Doc::RetainedBinary(range) => Some(alloc_binary_raw(heap, range.bytes())),
        Doc::Pid(p) => {
            let ep = p.to_erly();
            Some(RawWord::local_pid(
                0,
                (ep.serial() & 0x3FFF) as u16,
                ep.id(),
            ))
        }
        Doc::Port(p) => {
            let ep = p.to_erly();
            Some(RawWord::port(
                ep.id() as u32,
                (ep.creation() & 0x3FFF) as u16,
            ))
        }
        Doc::Reference(r) => {
            let er = r.to_erly();
            let id0 = u64::from(er.ids().first().copied().unwrap_or(1));
            Some(heap.overflow_mut().alloc_local_ref(id0))
        }
        Doc::MagicReference { identity, payload } => {
            let _ = payload.save_reference(identity);
            let (id, _arc) = resources.alloc_resource_arc(
                Arc::new(RetainedMagicRefCold {
                    identity: identity.clone(),
                    payload: payload.clone(),
                }),
                None,
            );
            Some(alloc_cold_handle_in_heap(heap, id))
        }
        Doc::Tuple(fields) => {
            if fields.is_empty() {
                return Some(RawWord::EMPTY_TUPLE);
            }
            let mut words = Vec::with_capacity(fields.len());
            for f in fields {
                words.push(alloc_nif_doc_in_heap(heap, atoms, resources, f)?);
            }
            Some(heap.overflow_mut().alloc_tuple(&words))
        }
        Doc::Cons(h, t) => {
            let hw = alloc_nif_doc_in_heap(heap, atoms, resources, h)?;
            let tw = alloc_nif_doc_in_heap(heap, atoms, resources, t)?;
            Some(heap.overflow_mut().alloc_cons(hw, tw))
        }
        Doc::FlatList(list) => {
            let mut cur = alloc_nif_doc_in_heap(heap, atoms, resources, list.final_tail())?;
            for h in list.remaining_heads().iter().rev() {
                let hw = alloc_nif_doc_in_heap(heap, atoms, resources, h)?;
                cur = heap.overflow_mut().alloc_cons(hw, cur);
            }
            Some(cur)
        }
        Doc::Map(pairs) => {
            let mut acc = alloc_flatmap_pairs_raw(heap, &[]).unwrap_or(RawWord::nil());
            for (k, v) in pairs {
                let kw = alloc_nif_doc_in_heap(heap, atoms, resources, k)?;
                let vw = alloc_nif_doc_in_heap(heap, atoms, resources, v)?;
                if let Ok(next) = map_put_raw(heap, acc, kw, vw) {
                    acc = next;
                }
            }
            Some(acc)
        }
        Doc::Bounded { document, node } => term_doc_node_to_heap(heap, atoms, document, *node),
    }
}

fn etf_term_to_call_doc(
    term: &EtfTerm,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Option<Arc<dreamvm_bif_traits::NifCallTermDocument>> {
    use dreamvm_bif_traits::NifCallTermDocument as Doc;
    match term {
        EtfTerm::Nil => Some(Arc::new(Doc::Nil)),
        EtfTerm::Atom(a) => Some(Arc::new(Doc::Atom(a.clone()))),
        EtfTerm::SmallInteger(u) => Some(Arc::new(Doc::Integer(i64::from(*u).into()))),
        EtfTerm::Integer(i) => Some(Arc::new(Doc::Integer(i64::from(*i).into()))),
        EtfTerm::BigInt(b) => {
            let mut acc: i128 = 0;
            if b.digits.len() <= 15 {
                for (idx, &byte) in b.digits.iter().enumerate() {
                    acc |= i128::from(byte) << (idx * 8);
                }
                if b.sign == Sign::Negative {
                    acc = -acc;
                }
                Some(Arc::new(Doc::Integer(acc.into())))
            } else {
                None
            }
        }
        EtfTerm::Float(f) => Some(Arc::new(Doc::Float(f.value().to_bits()))),
        EtfTerm::Binary(bytes) => Some(Arc::new(Doc::Binary(Arc::from(bytes.as_slice())))),
        EtfTerm::BitBinary(bb) => Some(Arc::new(Doc::Binary(Arc::from(bb.bytes())))),
        EtfTerm::Tuple(elems) => {
            let mut out = Vec::with_capacity(elems.len());
            for e in elems {
                out.push(etf_term_to_call_doc(e, domain)?);
            }
            Some(Arc::new(Doc::Tuple(out)))
        }
        EtfTerm::List { elements, tail } => {
            let mut cur = etf_term_to_call_doc(tail, domain)?;
            for e in elements.iter().rev() {
                let h = etf_term_to_call_doc(e, domain)?;
                cur = Arc::new(Doc::Cons(h, cur));
            }
            Some(cur)
        }
        EtfTerm::Map(pairs) => {
            let mut out = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                out.push((
                    etf_term_to_call_doc(k, domain)?,
                    etf_term_to_call_doc(v, domain)?,
                ));
            }
            Some(Arc::new(Doc::map(out)))
        }
        EtfTerm::Pid(p) => {
            let pid = domain.mint_pid(p.id(), p.serial()).ok()?;
            Some(Arc::new(Doc::Pid(pid)))
        }
        EtfTerm::Port(p) => {
            let port = domain.mint_port(p.id()).ok()?;
            Some(Arc::new(Doc::Port(port)))
        }
        EtfTerm::Reference(r) => {
            let id0 = r.ids().first().copied().unwrap_or(1);
            let rf = domain.mint_ref([id0, 0, 0]).ok()?;
            Some(Arc::new(Doc::Reference(rf)))
        }
        _ => None,
    }
}

fn etf_term_to_term_document(
    term: &EtfTerm,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Option<dreamvm_bif_traits::TermDocument> {
    use dreamvm_bif_traits::{
        FragmentBigIntSign, TermDocument, TermDocumentParts, TermNode, TermNodeId, TermNodeKind,
        TermRange,
    };

    struct Builder<'a> {
        nodes: Vec<TermNode>,
        limbs: Vec<u64>,
        bytes: Vec<u8>,
        domain: &'a dreamvm_term::VmIdentityDomain,
    }

    impl Builder<'_> {
        fn push(&mut self, parent: Option<TermNodeId>, kind: TermNodeKind) -> TermNodeId {
            let id = TermNodeId(self.nodes.len());
            self.nodes.push(TermNode {
                kind,
                parent,
                first_child: None,
                last_child: None,
                next_sibling: None,
            });
            if let Some(p) = parent {
                if let Some(prev) = self.nodes[p.0].last_child {
                    self.nodes[prev.0].next_sibling = Some(id);
                } else {
                    self.nodes[p.0].first_child = Some(id);
                }
                self.nodes[p.0].last_child = Some(id);
            }
            id
        }

        fn emit(&mut self, parent: Option<TermNodeId>, t: &EtfTerm) -> Option<TermNodeId> {
            match t {
                EtfTerm::Nil => Some(self.push(parent, TermNodeKind::Nil)),
                EtfTerm::Atom(a) => Some(self.push(parent, TermNodeKind::Atom(a.clone()))),
                EtfTerm::SmallInteger(u) => {
                    Some(self.push(parent, TermNodeKind::Small(i64::from(*u))))
                }
                EtfTerm::Integer(i) => Some(self.push(parent, TermNodeKind::Small(i64::from(*i)))),
                EtfTerm::BigInt(b) => {
                    let start = self.limbs.len();
                    for chunk in b.digits.chunks(8) {
                        let mut buf = [0u8; 8];
                        buf[..chunk.len()].copy_from_slice(chunk);
                        self.limbs.push(u64::from_le_bytes(buf));
                    }
                    let end = self.limbs.len();
                    let sign = if b.sign == Sign::Negative {
                        FragmentBigIntSign::Negative
                    } else {
                        FragmentBigIntSign::Positive
                    };
                    Some(self.push(
                        parent,
                        TermNodeKind::BigInt {
                            sign,
                            limbs: TermRange::new(start, end),
                        },
                    ))
                }
                EtfTerm::Float(f) => {
                    Some(self.push(parent, TermNodeKind::Float(f.value().to_bits())))
                }
                EtfTerm::Binary(bs) => {
                    let start = self.bytes.len();
                    self.bytes.extend_from_slice(bs);
                    let end = self.bytes.len();
                    let bit_len = (bs.len() as u64).checked_mul(8)?;
                    Some(self.push(
                        parent,
                        TermNodeKind::Binary {
                            bytes: TermRange::new(start, end),
                            bit_len,
                        },
                    ))
                }
                EtfTerm::BitBinary(bb) => {
                    let bs = bb.bytes();
                    let start = self.bytes.len();
                    self.bytes.extend_from_slice(bs);
                    let end = self.bytes.len();
                    let bit_len = if bs.is_empty() {
                        0
                    } else {
                        ((bs.len() - 1) as u64) * 8 + u64::from(bb.bits_in_last_byte())
                    };
                    Some(self.push(
                        parent,
                        TermNodeKind::Binary {
                            bytes: TermRange::new(start, end),
                            bit_len,
                        },
                    ))
                }
                EtfTerm::Tuple(elems) => {
                    let me = self.push(parent, TermNodeKind::Tuple { arity: elems.len() });
                    for e in elems {
                        self.emit(Some(me), e)?;
                    }
                    Some(me)
                }
                EtfTerm::List { elements, tail } => {
                    if elements.is_empty() {
                        return self.emit(parent, tail);
                    }
                    let mut cur_parent = parent;
                    for (idx, e) in elements.iter().enumerate() {
                        let cons = self.push(cur_parent, TermNodeKind::Cons);
                        self.emit(Some(cons), e)?;
                        if idx + 1 == elements.len() {
                            self.emit(Some(cons), tail)?;
                        } else {
                            cur_parent = Some(cons);
                        }
                    }
                    self.nodes
                        .iter()
                        .enumerate()
                        .find(|(_, n)| n.parent == parent)
                        .map(|(i, _)| TermNodeId(i))
                }
                EtfTerm::Map(pairs) => {
                    let me = self.push(
                        parent,
                        TermNodeKind::Map {
                            pair_count: pairs.len(),
                        },
                    );
                    for (k, v) in pairs {
                        self.emit(Some(me), k)?;
                        self.emit(Some(me), v)?;
                    }
                    Some(me)
                }
                EtfTerm::Pid(p) => {
                    let pid = self.domain.mint_pid(p.id(), p.serial()).ok()?;
                    Some(self.push(parent, TermNodeKind::Pid(pid)))
                }
                EtfTerm::Port(p) => {
                    let port = self.domain.mint_port(p.id()).ok()?;
                    Some(self.push(parent, TermNodeKind::Port(port)))
                }
                EtfTerm::Reference(r) => {
                    let id0 = r.ids().first().copied().unwrap_or(1);
                    let rf = self.domain.mint_ref([id0, 0, 0]).ok()?;
                    Some(self.push(parent, TermNodeKind::Reference(rf)))
                }
                _ => None,
            }
        }
    }

    let mut b = Builder {
        nodes: Vec::new(),
        limbs: Vec::new(),
        bytes: Vec::new(),
        domain,
    };
    let root = b.emit(None, term)?;
    Some(TermDocument::from_bounded_visit(TermDocumentParts {
        nodes: b.nodes,
        root,
        limbs: b.limbs,
        bytes: b.bytes,
        native_field_names: Vec::new(),
    }))
}

fn term_doc_node_to_heap(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    doc: &dreamvm_bif_traits::TermDocument,
    node: dreamvm_bif_traits::TermNodeId,
) -> Option<RawWord> {
    use dreamvm_bif_traits::{FragmentBigIntSign, TermNodeKind};
    match doc.kind(node)? {
        TermNodeKind::Small(v) => Some(RawWord::small(*v)),
        TermNodeKind::Atom(a) => Some(RawWord::atom(atoms.intern(a.as_str()))),
        TermNodeKind::Nil => Some(RawWord::nil()),
        TermNodeKind::Float(bits) => Some(alloc_float_in_heap(heap, f64::from_bits(*bits))),
        TermNodeKind::BigInt { sign, limbs } => {
            let ls = doc.limbs(*limbs)?;
            let mut bytes = Vec::with_capacity(ls.len() * 8);
            for &l in ls {
                bytes.extend_from_slice(&l.to_le_bytes());
            }
            Some(alloc_bigint_in_heap(
                heap,
                matches!(sign, FragmentBigIntSign::Negative),
                &bytes,
            ))
        }
        TermNodeKind::Binary { .. } | TermNodeKind::RetainedBinary(_) => {
            let (bs, _) = doc.binary_parts(node)?;
            Some(alloc_binary_raw(heap, bs))
        }
        TermNodeKind::Pid(p) => {
            let ep = p.to_erly();
            Some(RawWord::local_pid(
                0,
                (ep.serial() & 0x3FFF) as u16,
                ep.id(),
            ))
        }
        TermNodeKind::Port(p) => {
            let ep = p.to_erly();
            Some(RawWord::port(
                ep.id() as u32,
                (ep.creation() & 0x3FFF) as u16,
            ))
        }
        TermNodeKind::Reference(r) => {
            let er = r.to_erly();
            let id0 = u64::from(er.ids().first().copied().unwrap_or(1));
            Some(heap.overflow_mut().alloc_local_ref(id0))
        }
        TermNodeKind::Tuple { arity } => {
            if *arity == 0 {
                return Some(RawWord::EMPTY_TUPLE);
            }
            let mut children = Vec::with_capacity(*arity);
            let mut ok = true;
            doc.for_each_child(node, |child| {
                if let Some(w) = term_doc_node_to_heap(heap, atoms, doc, child) {
                    children.push(w);
                } else {
                    ok = false;
                }
            });
            if !ok {
                return None;
            }
            Some(heap.overflow_mut().alloc_tuple(&children))
        }
        TermNodeKind::Cons => {
            let mut children = Vec::with_capacity(2);
            doc.for_each_child(node, |child| children.push(child));
            if children.len() != 2 {
                return None;
            }
            let hw = term_doc_node_to_heap(heap, atoms, doc, children[0])?;
            let tw = term_doc_node_to_heap(heap, atoms, doc, children[1])?;
            Some(heap.overflow_mut().alloc_cons(hw, tw))
        }
        TermNodeKind::Map { pair_count } => {
            let mut children = Vec::with_capacity(*pair_count * 2);
            doc.for_each_child(node, |child| children.push(child));
            let mut acc = alloc_flatmap_pairs_raw(heap, &[]).unwrap_or(RawWord::nil());
            for [k_node, v_node] in children.as_chunks::<2>().0 {
                let kw = term_doc_node_to_heap(heap, atoms, doc, *k_node)?;
                let vw = term_doc_node_to_heap(heap, atoms, doc, *v_node)?;
                if let Ok(next) = map_put_raw(heap, acc, kw, vw) {
                    acc = next;
                }
            }
            Some(acc)
        }
        _ => None,
    }
}

struct CoreVmSubsystems {
    dir: std::sync::Weak<dreamvm_core_actor::PidSlotDirectory>,
    ets_registry: Arc<dreamvm_ets::core_rehost::CoreEtsRegistry>,
    file_registry: Arc<dreamvm_bif_file::core_file::CoreFileRegistry>,
    socket_registry: Arc<dreamvm_bif_inet::core_inet::CoreSocketRegistry>,
    port_host: Arc<dreamvm_port::core_port_host::CorePortHost>,
    rustler_host: Arc<dreamvm_code_server::nif_interception::CoreRustlerVmHost>,
    atoms: Arc<AtomTable>,
    resources: dreamvm_core_heap::cold_resources::SharedColdResourceTable,
    ext_hooks: RwLock<Option<Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>>>,
}

impl CoreVmSubsystems {
    fn map_port_err(&self, err: dreamvm_port::core_port_host::CorePortErr) -> u32 {
        use dreamvm_port::core_port_host::CorePortErr;
        match err {
            CorePortErr::BadArg
            | CorePortErr::NotOwner
            | CorePortErr::Closed
            | CorePortErr::NoProc => dreamvm_core_word::ATOM_BADARG,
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
        let guard = self.ext_hooks.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => f(ext),
            None => default,
        }
    }
}

impl dreamvm_core_actor::CoreSubsystemHooks for CoreVmSubsystems {
    fn on_scheduler_thread_start(&self, sched_id: u16) {
        set_thread_core_spawn_host(Some((
            std::sync::Weak::clone(&self.dir),
            Arc::clone(&self.atoms),
        )));
        dreamvm_bif_file::core_file::set_thread_core_file_registry(Some(Arc::clone(
            &self.file_registry,
        )));
        dreamvm_bif_inet::core_inet::set_thread_core_socket_registry(Some(Arc::clone(
            &self.socket_registry,
        )));
        self.with_ext((), |ext| ext.on_scheduler_thread_start(sched_id));
    }

    fn on_scheduler_thread_stop(&self, sched_id: u16) {
        self.with_ext((), |ext| ext.on_scheduler_thread_stop(sched_id));
        dreamvm_bif_file::core_file::set_thread_core_file_registry(None);
        dreamvm_bif_inet::core_inet::set_thread_core_socket_registry(None);
        set_thread_core_spawn_host(None);
    }

    fn on_actor_exit(&self, dead_pid: RawWord, reason_atom: u32, reason: &DetachedTerm) {
        let _ = self.ets_registry.notify_owner_exit(dead_pid);
        let _ = self.file_registry.on_process_exit(dead_pid);
        let _ = self.socket_registry.on_process_exit(dead_pid);
        let _ = self.port_host.on_linked_process_exit(dead_pid, reason_atom);
        if let Some((_, generation, local_id)) = dead_pid.as_pid() {
            self.rustler_host
                .notify_process_exited(local_id, generation);
            if self.rustler_host.native_domain.has_pending_finalizers() {
                let mut cb_env = CoreVmRustlerEnv::new(
                    Arc::clone(&self.atoms),
                    Arc::clone(&self.rustler_host),
                    RawWord::nil(),
                );
                let _ = self.rustler_host.drain_finalizers(&mut cb_env, 256);
            }
        }
        let _ =
            dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(&self.resources);
        self.with_ext((), |ext| ext.on_actor_exit(dead_pid, reason_atom, reason));
    }

    fn open_port(
        &self,
        sched_home: u16,
        caller_pid: RawWord,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
        name_w: RawWord,
        opts_w: RawWord,
    ) -> Result<RawWord, u32> {
        let res = heap
            .with_turn_read(name_w, |read, _| {
                self.port_host
                    .open_port_raw(sched_home, caller_pid, read, name_w, opts_w, atoms)
            })
            .ok_or(dreamvm_core_word::ATOM_BADARG)?;
        res.map_err(|e| self.map_port_err(e))
    }

    fn port_command(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        data: &[u8],
        flags: u32,
    ) -> Result<bool, u32> {
        use dreamvm_core_actor::io_port_driver::PortCmdResult;
        match self.port_host.port_command(port, caller_pid, data, flags) {
            Ok(
                PortCmdResult::SyncOk
                | PortCmdResult::QueuedAsync { .. }
                | PortCmdResult::BusySuspend,
            ) => Ok(true),
            Ok(PortCmdResult::BusyFalse) => Ok(false),
            Err(e) => Err(self.map_port_err(e)),
        }
    }

    fn port_close(&self, port: RawWord, caller_pid: RawWord, via_msg: bool) -> Result<(), u32> {
        if via_msg {
            self.port_host
                .port_close_msg(port, caller_pid)
                .map_err(|e| self.map_port_err(e))
        } else {
            self.port_host
                .close_port(port, dreamvm_core_word::ATOM_NORMAL)
                .map_err(|e| self.map_port_err(e))
        }
    }

    fn port_connect(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        new_owner: RawWord,
        _via_msg: bool,
    ) -> Result<(), u32> {
        self.port_host
            .connect_owner(port, caller_pid, new_owner)
            .map_err(|e| self.map_port_err(e))
    }

    fn port_control(&self, port: RawWord, cmd: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.port_host
            .port_control(port, cmd, data)
            .map_err(|e| self.map_port_err(e))
    }

    fn port_call(&self, port: RawWord, cmd: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.port_host
            .port_call(port, cmd, data)
            .map_err(|e| self.map_port_err(e))
    }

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
            .unwrap_or_else(|| ("port".to_owned(), None));
        let charlist = |s: &str| -> EtfTerm {
            EtfTerm::List {
                elements: s.bytes().map(EtfTerm::SmallInteger).collect(),
                tail: Box::new(EtfTerm::Nil),
            }
        };
        let links_etf: Vec<EtfTerm> = info
            .links
            .iter()
            .filter_map(|p| {
                let (_, gen_u16, id) = p.as_pid()?;
                let node = Atom::known("nonode@nohost");
                Some(EtfTerm::Pid(EtfPid::new(node, id, u32::from(gen_u16), 0)))
            })
            .collect();
        let (_, owner_gen, owner_id) = info.connected_owner.as_pid().unwrap_or((0, 0, 0));
        let owner_etf = EtfTerm::Pid(EtfPid::new(
            Atom::known("nonode@nohost"),
            owner_id,
            u32::from(owner_gen),
            0,
        ));
        let tup2 = |k: &str, v: EtfTerm| -> EtfTerm {
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::from_utf8(k.as_bytes()).unwrap_or_else(|_| Atom::known("ok"))),
                v,
            ])
        };

        if let Some(ia) = item_atom {
            let item_str = atoms.resolve(ia).ok_or(dreamvm_core_word::ATOM_BADARG)?;
            let etf_out = match item_str.as_str() {
                "name" => tup2("name", charlist(&name_label)),
                "id" => tup2("id", EtfTerm::Integer(info.local_id as i32)),
                "connected" => tup2("connected", owner_etf),
                "links" => tup2(
                    "links",
                    EtfTerm::List {
                        elements: links_etf,
                        tail: Box::new(EtfTerm::Nil),
                    },
                ),
                "registered_name" => EtfTerm::Nil,
                "input" => tup2("input", EtfTerm::Integer(info.input_bytes as i32)),
                "output" => tup2("output", EtfTerm::Integer(info.output_bytes as i32)),
                "queue_size" => tup2(
                    "queue_size",
                    EtfTerm::Integer(info.pending_output_bytes as i32),
                ),
                "os_pid" => tup2(
                    "os_pid",
                    match os_pid {
                        Some(pid) => EtfTerm::Integer(pid as i32),
                        None => EtfTerm::Atom(Atom::known("undefined")),
                    },
                ),
                "memory" => tup2("memory", EtfTerm::SmallInteger(64)),
                "monitors" => tup2("monitors", EtfTerm::Nil),
                "locking" => tup2("locking", EtfTerm::Atom(Atom::known("false"))),
                _ => return Err(dreamvm_core_word::ATOM_BADARG),
            };
            let mut w = etf_to_raw_word_on_owner(heap, atoms, &etf_out);
            if item_str == "connected" {
                // Preserve exact `sched_home` bits in `connected` PID!
                let conn_tup = EtfTerm::Atom(
                    Atom::from_utf8(b"connected").unwrap_or_else(|_| Atom::known("ok")),
                );
                let kw = etf_to_raw_word_on_owner(heap, atoms, &conn_tup);
                let owner_w = info.connected_owner;
                if let Some((tw, ov)) =
                    heap.with_heap_mut(|h| h.overflow_mut().alloc_tuple(&[kw, owner_w]))
                {
                    w = tw;
                    if ov.is_some() {
                        heap.collect_minor(core::slice::from_mut(&mut w), ov.as_ref());
                    }
                }
            }
            return Ok(w);
        }

        let all_items = EtfTerm::List {
            elements: vec![
                tup2("name", charlist(&name_label)),
                tup2(
                    "links",
                    EtfTerm::List {
                        elements: links_etf,
                        tail: Box::new(EtfTerm::Nil),
                    },
                ),
                tup2("id", EtfTerm::Integer(info.local_id as i32)),
                tup2("connected", owner_etf),
                tup2("input", EtfTerm::Integer(info.input_bytes as i32)),
                tup2("output", EtfTerm::Integer(info.output_bytes as i32)),
                tup2(
                    "os_pid",
                    match os_pid {
                        Some(pid) => EtfTerm::Integer(pid as i32),
                        None => EtfTerm::Atom(Atom::known("undefined")),
                    },
                ),
            ],
            tail: Box::new(EtfTerm::Nil),
        };
        Ok(etf_to_raw_word_on_owner(heap, atoms, &all_items))
    }

    fn live_ports(&self) -> Vec<RawWord> {
        self.port_host.live_ports()
    }

    fn link_port(&self, port: RawWord, pid: RawWord) -> Result<(), u32> {
        self.port_host
            .link_port(port, pid)
            .map_err(|e| self.map_port_err(e))
    }

    fn unlink_port(&self, port: RawWord, pid: RawWord) -> Result<(), u32> {
        self.port_host
            .unlink_port(port, pid)
            .map_err(|e| self.map_port_err(e))
    }

    fn monitor_port(&self, port: RawWord, watcher_pid: RawWord, mon_ref_id: u64) -> bool {
        self.port_host.monitor_port(port, watcher_pid, mon_ref_id)
    }

    fn demonitor_port(&self, port: RawWord, watcher_pid: RawWord, mon_ref_id: u64) -> bool {
        self.port_host.demonitor_port(port, watcher_pid, mon_ref_id)
    }

    fn monitor_socket(
        &self,
        sock_word: RawWord,
        watcher_pid: RawWord,
        mon_ref_id: u64,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(u32, u32), u32> {
        let dollar_socket = atoms.intern("$socket");
        let id = heap
            .with_turn_read(sock_word, |read, _| {
                let handle_w = if sock_word.tag() == TAG_TUPLE {
                    let s = read.space_slice(sock_word.0);
                    let idx = sock_word.ptr_index();
                    let hdr = HeaderWord(s.get(idx)?.0);
                    if hdr.payload() != 2 || s.get(idx + 1)?.as_atom() != Some(dollar_socket) {
                        return None;
                    }
                    *s.get(idx + 2)?
                } else {
                    sock_word
                };
                dreamvm_core_heap::cold_resources::read_cold_handle(read, read.brand(handle_w))
            })
            .flatten()
            .ok_or(dreamvm_core_word::ATOM_BADARG)?;
        let _ = self
            .socket_registry
            .monitor_socket(id, watcher_pid, mon_ref_id);
        Ok((id.slot_idx, id.generation))
    }

    fn demonitor_socket(&self, sock_handle: (u32, u32), mon_ref_id: u64) {
        let id = dreamvm_core_heap::cold_resources::ColdHandleId {
            kind: dreamvm_core_heap::cold_resources::ColdKind::Resource,
            slot_idx: sock_handle.0,
            generation: sock_handle.1,
        };
        let _ = self.socket_registry.demonitor_socket(id, mon_ref_id);
    }

    fn dist_is_alive(&self) -> bool {
        self.with_ext(false, |ext| ext.dist_is_alive())
    }

    fn dist_longnames(&self) -> Option<bool> {
        self.with_ext(None, |ext| ext.dist_longnames())
    }

    fn dist_get_net_ticktime(&self) -> u64 {
        self.with_ext(60, |ext| ext.dist_get_net_ticktime())
    }

    fn dist_set_net_ticktime(&self, secs: u64) -> &'static str {
        self.with_ext("ignored", |ext| ext.dist_set_net_ticktime(secs))
    }

    fn dist_nodes(
        &self,
        filter_words: Option<&[RawWord]>,
        atoms: &AtomTable,
    ) -> Result<Vec<u32>, u32> {
        self.with_ext(Ok(Vec::new()), |ext| ext.dist_nodes(filter_words, atoms))
    }

    fn dist_connect_node(&self, node_atom: u32, atoms: &AtomTable) -> Result<u32, u32> {
        self.with_ext(Ok(atoms.intern("ignored")), |ext| {
            ext.dist_connect_node(node_atom, atoms)
        })
    }

    fn dist_disconnect_node(&self, node_atom: u32, atoms: &AtomTable) -> Result<u32, u32> {
        self.with_ext(Ok(atoms.intern("ignored")), |ext| {
            ext.dist_disconnect_node(node_atom, atoms)
        })
    }

    fn dist_monitor_nodes(
        &self,
        caller_pid: RawWord,
        flag: bool,
        opts: &[RawWord],
        heap: &RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        self.with_ext(Ok(()), |ext| {
            ext.dist_monitor_nodes(caller_pid, flag, opts, heap, atoms)
        })
    }

    fn dist_monitor_node(
        &self,
        caller_pid: RawWord,
        node_atom: u32,
        flag: bool,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        self.with_ext(Err(atoms.intern("notalive")), |ext| {
            ext.dist_monitor_node(caller_pid, node_atom, flag, atoms)
        })
    }

    fn dist_monitor_node_opts(
        &self,
        caller_pid: RawWord,
        node_atom: u32,
        flag: bool,
        allow_passive_connect: bool,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        self.with_ext(Err(atoms.intern("notalive")), |ext| {
            ext.dist_monitor_node_opts(caller_pid, node_atom, flag, allow_passive_connect, atoms)
        })
    }

    fn dist_send_remote_pid(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        let guard = self.ext_hooks.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => ext.dist_send_remote_pid(
                caller_pid,
                remote_pid_word,
                msg_word,
                noconnect,
                nosuspend,
                heap,
                atoms,
            ),
            None => Ok("ok"),
        }
    }

    fn dist_send_remote_alias(
        &self,
        caller_pid: RawWord,
        remote_alias_ref_word: RawWord,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        let guard = self.ext_hooks.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => ext.dist_send_remote_alias(
                caller_pid,
                remote_alias_ref_word,
                msg_word,
                noconnect,
                nosuspend,
                heap,
                atoms,
            ),
            None => Ok("ok"),
        }
    }

    fn dist_send_remote_reg(
        &self,
        caller_pid: RawWord,
        reg_atom: u32,
        node_atom: u32,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        let guard = self.ext_hooks.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => ext.dist_send_remote_reg(
                caller_pid, reg_atom, node_atom, msg_word, noconnect, nosuspend, heap, atoms,
            ),
            None => Ok("ok"),
        }
    }

    fn dist_link_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        trap_exit: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let guard = self.ext_hooks.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => ext.dist_link_remote(caller_pid, remote_pid_word, trap_exit, heap, atoms),
            None => Ok(()),
        }
    }

    fn dist_unlink_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        heap: &RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        self.with_ext(Ok(()), |ext| {
            ext.dist_unlink_remote(caller_pid, remote_pid_word, heap, atoms)
        })
    }

    fn dist_monitor_remote(
        &self,
        caller_pid: RawWord,
        target_word: RawWord,
        mon_ref_id: u64,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let guard = self.ext_hooks.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => ext.dist_monitor_remote(caller_pid, target_word, mon_ref_id, heap, atoms),
            None => Ok(()),
        }
    }

    fn dist_demonitor_remote(&self, caller_pid: RawWord, mon_ref_id: u64) {
        self.with_ext((), |ext| ext.dist_demonitor_remote(caller_pid, mon_ref_id));
    }

    fn dist_exit_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        reason_word: RawWord,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let guard = self.ext_hooks.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => {
                ext.dist_exit_remote(caller_pid, remote_pid_word, reason_word, heap, atoms)
            }
            None => Ok(()),
        }
    }

    fn dist_get_cookie(&self, peer_node_atom: Option<u32>, atoms: &AtomTable) -> Result<u32, u32> {
        self.with_ext(Ok(atoms.intern("nocookie")), |ext| {
            ext.dist_get_cookie(peer_node_atom, atoms)
        })
    }

    fn dist_set_cookie(
        &self,
        peer_node_atom: Option<u32>,
        cookie_atom: u32,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        self.with_ext(Err(atoms.intern("distribution_not_started")), |ext| {
            ext.dist_set_cookie(peer_node_atom, cookie_atom, atoms)
        })
    }

    fn dist_spawn_request(
        &self,
        caller_pid: RawWord,
        group_leader: RawWord,
        node_atom: u32,
        mod_atom: u32,
        fun_atom: u32,
        arg_list_word: RawWord,
        opts_list_word: RawWord,
        is_spawn_opt: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(u64, bool), u32> {
        let guard = self.ext_hooks.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => ext.dist_spawn_request(
                caller_pid,
                group_leader,
                node_atom,
                mod_atom,
                fun_atom,
                arg_list_word,
                opts_list_word,
                is_spawn_opt,
                heap,
                atoms,
            ),
            None => Err(dreamvm_core_word::ATOM_BADARG),
        }
    }
}

// ============================================================================
// `dreamvm:spawn_native/2,3` & Native `os_mon` (`cpu_sup`, `memsup`, `disksup`)
// ============================================================================

thread_local! {
    static THREAD_CORE_SPAWN_HOST: core::cell::RefCell<
        Option<(std::sync::Weak<dreamvm_core_actor::PidSlotDirectory>, Arc<AtomTable>)>,
    > = const { core::cell::RefCell::new(None) };
}

fn set_thread_core_spawn_host(
    host: Option<(
        std::sync::Weak<dreamvm_core_actor::PidSlotDirectory>,
        Arc<AtomTable>,
    )>,
) {
    THREAD_CORE_SPAWN_HOST.with(|cell| {
        *cell.borrow_mut() = host;
    });
}

fn with_core_spawn_host<R>(
    dir: &Arc<dreamvm_core_actor::PidSlotDirectory>,
    atoms: &Arc<AtomTable>,
    f: impl FnOnce() -> R,
) -> R {
    struct RestoreGuard(
        Option<(
            std::sync::Weak<dreamvm_core_actor::PidSlotDirectory>,
            Arc<AtomTable>,
        )>,
    );
    impl Drop for RestoreGuard {
        fn drop(&mut self) {
            set_thread_core_spawn_host(self.0.take());
        }
    }
    let prev = THREAD_CORE_SPAWN_HOST.with(|cell| {
        cell.borrow_mut()
            .replace((Arc::downgrade(dir), Arc::clone(atoms)))
    });
    let _guard = RestoreGuard(prev);
    f()
}

fn current_core_spawn_host() -> Option<(Arc<dreamvm_core_actor::PidSlotDirectory>, Arc<AtomTable>)>
{
    THREAD_CORE_SPAWN_HOST.with(|cell| {
        let borrow = cell.borrow();
        let (weak, atoms) = borrow.as_ref()?;
        Some((weak.upgrade()?, Arc::clone(atoms)))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CoreOsMonKind {
    Cpu,
    Mem,
    Disk,
}

struct CoreOsMonService {
    kind: CoreOsMonKind,
    atoms: Arc<AtomTable>,
    cpu_clients: std::collections::HashMap<u64, Arc<[dreamvm_bif_os_mon::CpuStat]>>,
}

impl CoreOsMonService {
    fn new(kind: CoreOsMonKind, atoms: Arc<AtomTable>) -> Self {
        Self {
            kind,
            atoms,
            cpu_clients: std::collections::HashMap::new(),
        }
    }

    fn atom_etf(name: &str) -> EtfTerm {
        EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).unwrap_or_else(|_| Atom::known("undefined")))
    }

    fn uint_etf(value: u64) -> EtfTerm {
        if let Ok(v) = u8::try_from(value) {
            EtfTerm::SmallInteger(v)
        } else if let Ok(v) = i32::try_from(value) {
            EtfTerm::Integer(v)
        } else {
            let bytes = value.to_le_bytes();
            let used = bytes.iter().rposition(|&b| b != 0).map_or(0, |idx| idx + 1);
            EtfTerm::BigInt(BigInt {
                sign: Sign::Positive,
                digits: bytes[..used].to_vec(),
            })
        }
    }

    fn sint_etf(value: i64) -> EtfTerm {
        if value >= 0 {
            Self::uint_etf(value as u64)
        } else if let Ok(v) = i32::try_from(value) {
            EtfTerm::Integer(v)
        } else {
            let mag = value.unsigned_abs();
            let bytes = mag.to_le_bytes();
            let used = bytes.iter().rposition(|&b| b != 0).map_or(0, |idx| idx + 1);
            EtfTerm::BigInt(BigInt {
                sign: Sign::Negative,
                digits: bytes[..used].to_vec(),
            })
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

    fn disk_interval_ms(term: &EtfTerm) -> Option<u64> {
        if let Some(minutes) = erly_etf::term_to_u64(term) {
            return minutes.checked_mul(60_000).filter(|&v| v > 0);
        }
        let EtfTerm::Tuple(parts) = term else {
            return None;
        };
        let [unit, time] = parts.as_slice() else {
            return None;
        };
        let t = erly_etf::term_to_u64(time)?;
        let per_sec = match unit {
            EtfTerm::Atom(u) => match u.as_str() {
                "native" | "perf_counter" | "nanosecond" | "nano_seconds" => 1_000_000_000,
                "second" | "seconds" => 1,
                "millisecond" | "milli_seconds" => 1_000,
                "microsecond" | "micro_seconds" => 1_000_000,
                _ => return None,
            },
            _ => erly_etf::term_to_u64(unit).filter(|&v| v > 0)?,
        };
        t.checked_mul(1_000)?
            .checked_div(per_sec)
            .filter(|&v| v > 0)
    }

    fn handle_call(&mut self, client_pid: RawWord, request: EtfTerm) -> (EtfTerm, Option<u32>) {
        match self.kind {
            CoreOsMonKind::Cpu => {
                if let Ok(cmd) = erly_etf::decode_string(&request) {
                    let load = || dreamvm_bif_os_mon::read_loadavg().ok();
                    return match cmd.as_str() {
                        "n" => (Self::uint_etf(load().map_or(0, |s| s.total)), None),
                        "1" => (
                            Self::sint_etf(
                                load().map_or(0, |s| dreamvm_bif_os_mon::sunify(s.load1)),
                            ),
                            None,
                        ),
                        "5" => (
                            Self::sint_etf(
                                load().map_or(0, |s| dreamvm_bif_os_mon::sunify(s.load5)),
                            ),
                            None,
                        ),
                        "f" => (
                            Self::sint_etf(
                                load().map_or(0, |s| dreamvm_bif_os_mon::sunify(s.load15)),
                            ),
                            None,
                        ),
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
                    let mut opts_vec = Vec::new();
                    if detailed {
                        opts_vec.push(Self::atom_etf("detailed"));
                    }
                    if per_cpu {
                        opts_vec.push(Self::atom_etf("per_cpu"));
                    }
                    let opts_etf = if opts_vec.is_empty() {
                        EtfTerm::Nil
                    } else {
                        EtfTerm::List {
                            elements: opts_vec,
                            tail: Box::new(EtfTerm::Nil),
                        }
                    };
                    let prev = self
                        .cpu_clients
                        .entry(client_pid.0)
                        .or_insert_with(|| Arc::from([]));
                    let reply = dreamvm_bif_os_mon::cpu_sup_util_for_process(Some(&opts_etf), prev)
                        .unwrap_or_else(|_| {
                            EtfTerm::Tuple(vec![
                                Self::atom_etf("all"),
                                EtfTerm::SmallInteger(0),
                                EtfTerm::SmallInteger(0),
                                EtfTerm::Nil,
                            ])
                        });
                    return (reply, None);
                }
                (Self::atom_etf("ok"), Some(self.atoms.intern("badarg")))
            }
            CoreOsMonKind::Disk => match &request {
                EtfTerm::Atom(a) if a.as_str() == "get_disk_data" => {
                    (dreamvm_bif_os_mon::disksup_disk_data(), None)
                }
                EtfTerm::Atom(a) if a.as_str() == "get_disk_info" => {
                    (dreamvm_bif_os_mon::disksup_disk_info(), None)
                }
                EtfTerm::Atom(a) if a.as_str() == "get_check_interval" => {
                    let ms = dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        u64::try_from(&s.disksup_check_interval_ms()).unwrap_or(1_800_000)
                    });
                    (Self::uint_etf(ms), None)
                }
                EtfTerm::Atom(a) if a.as_str() == "get_almost_full_threshold" => {
                    let pct = dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        s.disksup_almost_full_percent()
                    });
                    (Self::sint_etf(pct), None)
                }
                EtfTerm::Tuple(parts)
                    if parts.len() == 2
                        && matches!(&parts[0], EtfTerm::Atom(a) if a.as_str() == "get_disk_info") =>
                {
                    let Ok(path) = erly_etf::decode_string(&parts[1]) else {
                        return (Self::atom_etf("ok"), Some(self.atoms.intern("badarg")));
                    };
                    (dreamvm_bif_os_mon::disksup_disk_info_path(&path), None)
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
                    (dreamvm_bif_os_mon::memsup_system_memory_data(), None)
                }
                EtfTerm::Atom(a) if a.as_str() == "get_memory_data" => {
                    let sys_only = dreamvm_resources::vm_settings::with_current_os_monitor(|s| {
                        s.memsup_system_only()
                    });
                    let worst = if sys_only {
                        Self::atom_etf("undefined")
                    } else {
                        EtfTerm::Tuple(vec![
                            EtfTerm::Pid(EtfPid::new(Atom::known("nonode@nohost"), 0, 0, 0)),
                            Self::uint_etf(Processes::live_bytes() as u64),
                        ])
                    };
                    (dreamvm_bif_os_mon::memsup_memory_data_tuple(worst), None)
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

fn extract_gen_reply_alias_ref(read: &TurnRead<'_, '_>, raw_tag: RawWord) -> Option<u64> {
    let read_ref = |w: RawWord| -> Option<u64> {
        if w.tag() != TAG_BOXED {
            return None;
        }
        let s = read.space_slice(w.0);
        let i = w.ptr_index();
        if (s.get(i)?.0 & dreamvm_core_word::HDR_SUBTAG_MASK) == HDR_LOCAL_REF {
            s.get(i + 1).map(|v| v.0)
        } else {
            None
        }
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

impl dreamvm_core_actor::homes::ServiceHomeObj for CoreOsMonService {
    fn step_message(
        &mut self,
        _self_pid: RawWord,
        msg: RawWord,
        atom_gen_call: u32,
        _atom_gen_cast: u32,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> dreamvm_core_actor::homes::ServiceTurnStep {
        use dreamvm_core_actor::homes::ServiceTurnStep;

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
            let from_bw = read.tuple_element_1based(bw, 2)?;
            let client_bw = read.tuple_element_1based(from_bw, 1)?;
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
            heap.young_top = 0;
            return ServiceTurnStep::YieldMore;
        };

        let raw_tag_det = DetachedTerm::from_owner(heap, raw_tag_w);
        let (reply_etf, stop_reason) = if is_system {
            (EtfTerm::Nil, None)
        } else {
            self.handle_call(client_pid, req_etf)
        };

        let mut reply_w = etf_to_raw_word_on_owner(heap, &self.atoms, &reply_etf);
        let tag_w = raw_tag_det.materialize_into(heap);
        let (mut tup, ov) = heap
            .with_heap_mut(|h| h.overflow_mut().alloc_tuple(&[tag_w, reply_w]))
            .expect("valid RegionOwner");
        if ov.is_some() {
            let mut roots = [tup, reply_w];
            heap.collect_minor(&mut roots, ov.as_ref());
            tup = roots[0];
            let _ = &mut reply_w;
        }
        let det = DetachedTerm::from_owner(heap, tup);
        heap.young_top = 0;

        if let Some(ref_id) = alias_ref
            && (ref_id & dreamvm_core_actor::ALIAS_REF_FLAG) != 0
        {
            alias_outbound.push((ref_id, det));
        } else {
            outbound.push((client_pid, det));
        }

        if let Some(reason_atom) = stop_reason {
            ServiceTurnStep::Stop { reason_atom }
        } else {
            ServiceTurnStep::YieldMore
        }
    }

    fn resume_after_apply(
        &mut self,
        _self_pid: RawWord,
        _outcome: dreamvm_core_actor::BoundaryOutcome,
        _heap: &mut RegionOwner,
        _outbound: &mut Vec<(RawWord, DetachedTerm)>,
        _alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> Option<(String, String, Vec<RawWord>, bool)> {
        None
    }
}

fn spawn_core_native_child<'call>(
    env: &mut dreamvm_core_bif::registry::CoreBifEnv<'_, 'call, '_>,
    type_raw: RawWord,
    _args_raw: RawWord,
    name_raw: RawWord,
) -> dreamvm_core_bif::BifRet<'call> {
    use dreamvm_core_bif::{BifErr, BifRet};
    let (Some(type_atom), Some(name_atom)) = (type_raw.as_atom(), name_raw.as_atom()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(type_name) = env.atoms.resolve(type_atom) else {
        return BifRet::err(BifErr::BadArg);
    };
    let kind = match type_name.as_str() {
        "dreamvm_os_mon_cpu_sup" => CoreOsMonKind::Cpu,
        "dreamvm_os_mon_memsup" => CoreOsMonKind::Mem,
        "dreamvm_os_mon_disksup" => CoreOsMonKind::Disk,
        _ => {
            let unk = env
                .ctx
                .brand_raw(RawWord::atom(env.atoms.intern("unknown_native_child")));
            let inner = env.ctx.tuple2(unk, env.ctx.brand_raw(type_raw));
            let err_a = env.ctx.brand_raw(RawWord::atom(ATOM_ERROR));
            return BifRet::ok(env.ctx.tuple2(err_a, inner));
        }
    };
    let Some((dir, atoms)) = current_core_spawn_host() else {
        return BifRet::err(BifErr::SystemLimit);
    };
    if let Some(existing_pid) = dir.whereis_name(name_atom) {
        let alr = env
            .ctx
            .brand_raw(RawWord::atom(env.atoms.intern("already_started")));
        let inner = env.ctx.tuple2(alr, env.ctx.brand_raw(existing_pid));
        let err_a = env.ctx.brand_raw(RawWord::atom(ATOM_ERROR));
        return BifRet::ok(env.ctx.tuple2(err_a, inner));
    }
    let (sched_id, child_pid, slot_idx) = dir.reserve_pid_round_robin();
    if !dir.register_name(name_atom, child_pid) {
        dir.release_pid(child_pid);
        if let Some(existing_pid) = dir.whereis_name(name_atom) {
            let alr = env
                .ctx
                .brand_raw(RawWord::atom(env.atoms.intern("already_started")));
            let inner = env.ctx.tuple2(alr, env.ctx.brand_raw(existing_pid));
            let err_a = env.ctx.brand_raw(RawWord::atom(ATOM_ERROR));
            return BifRet::ok(env.ctx.tuple2(err_a, inner));
        }
        return BifRet::err(BifErr::BadArg);
    }
    let initial_link = if env.self_pid.as_pid().is_some() {
        let _ = dir.send_signal(
            env.self_pid,
            dreamvm_core_actor::SignalEnvelope::Link { from: child_pid },
        );
        Some(env.self_pid)
    } else {
        None
    };
    dir.shards[sched_id as usize].enqueue_spawn(dreamvm_core_actor::PendingSpawn {
        pid: child_pid,
        slot_idx,
        target: dreamvm_core_actor::SpawnTarget::RustService(Box::new(CoreOsMonService::new(
            kind, atoms,
        ))),
        initial_link,
        initial_monitor: None,
        young_cap: 256,
        old_cap: 256,
        mem_opts: dreamvm_core_actor::SpawnMemOpts::default(),
    });
    let ok_a = env.ctx.brand_raw(RawWord::atom(dreamvm_core_word::ATOM_OK));
    BifRet::ok(env.ctx.tuple2(ok_a, env.ctx.brand_raw(child_pid)))
}

fn cbif_dreamvm_spawn_native_2<'call>(
    env: &mut dreamvm_core_bif::registry::CoreBifEnv<'_, 'call, '_>,
    args: &[dreamvm_core_bif::BifVal<'call>],
) -> dreamvm_core_bif::BifRet<'call> {
    let [type_v, args_v] = args else {
        return dreamvm_core_bif::BifRet::err(dreamvm_core_bif::BifErr::BadArity);
    };
    spawn_core_native_child(env, type_v.raw(), args_v.raw(), type_v.raw())
}

fn cbif_dreamvm_spawn_native_3<'call>(
    env: &mut dreamvm_core_bif::registry::CoreBifEnv<'_, 'call, '_>,
    args: &[dreamvm_core_bif::BifVal<'call>],
) -> dreamvm_core_bif::BifRet<'call> {
    let [type_v, args_v, name_v] = args else {
        return dreamvm_core_bif::BifRet::err(dreamvm_core_bif::BifErr::BadArity);
    };
    spawn_core_native_child(env, type_v.raw(), args_v.raw(), name_v.raw())
}

inventory::submit! {
    dreamvm_core_bif::registry::CoreBifRegistration {
        module: "dreamvm",
        function: "spawn_native",
        arity: 2,
        base_cost: 5,
        capability: None,
        is_public: true,
        wants_process: true,
        func: cbif_dreamvm_spawn_native_2,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_dreamvm_spawn_native_2"),
    }
}

inventory::submit! {
    dreamvm_core_bif::registry::CoreBifRegistration {
        module: "dreamvm",
        function: "spawn_native",
        arity: 3,
        base_cost: 5,
        capability: None,
        is_public: true,
        wants_process: true,
        func: cbif_dreamvm_spawn_native_3,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_dreamvm_spawn_native_3"),
    }
}

fn core_spawn_native_bif_link_anchor() -> usize {
    let fns = [
        cbif_dreamvm_spawn_native_2 as *const (),
        cbif_dreamvm_spawn_native_3 as *const (),
    ];
    core::hint::black_box(fns).len()
}

fn build_core_boot_script_etf(
    script: &dreamvm_code_server::BootScript,
    embedded_mode: bool,
    publish_init_status: Option<bool>,
) -> EtfTerm {
    use dreamvm_code_server::BootInstruction;
    let atom = |name: &str| {
        EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).unwrap_or_else(|_| Atom::known("undefined")))
    };
    let list = |elements: Vec<EtfTerm>| EtfTerm::List {
        elements,
        tail: Box::new(EtfTerm::Nil),
    };
    let build_mfa = |m: &Atom, f: &Atom, args: &[EtfTerm]| {
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(m.clone()),
            EtfTerm::Atom(f.clone()),
            list(args.to_vec()),
        ])
    };
    let mut items = Vec::with_capacity(script.instructions.len() + 1);
    match publish_init_status {
        None => {}
        Some(true) => items.push(atom("boot_status_begin")),
        Some(false) => items.push(atom("boot_status_begin_deferred")),
    }
    let mut prim_load = true;
    for instruction in &script.instructions {
        match instruction {
            BootInstruction::PrimLoad(modules) => {
                if prim_load {
                    items.push(EtfTerm::Tuple(vec![
                        atom("prim_load"),
                        list(modules.iter().cloned().map(EtfTerm::Atom).collect()),
                    ]));
                }
            }
            BootInstruction::KernelLoadCompleted => prim_load = embedded_mode,
            BootInstruction::KernelProcess(entry) => {
                items.push(EtfTerm::Tuple(vec![
                    atom("kernel_process"),
                    EtfTerm::Atom(entry.name.clone()),
                    build_mfa(&entry.module, &entry.function, &entry.args),
                ]));
            }
            BootInstruction::Apply(entry) => {
                items.push(EtfTerm::Tuple(vec![
                    atom("apply"),
                    build_mfa(&entry.module, &entry.function, &entry.args),
                ]));
            }
            BootInstruction::Progress(info) => {
                if publish_init_status.is_some() {
                    items.push(EtfTerm::Tuple(vec![atom("progress"), info.clone()]));
                }
            }
            BootInstruction::PreLoaded(_) | BootInstruction::Path(_) => {}
        }
    }
    list(items)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct TestCraneliftJit {
        engine: dreamvm_core_jit::JitEngine,
        compiled_counter: Option<Arc<core::sync::atomic::AtomicUsize>>,
    }

    impl CoreJitBackend for TestCraneliftJit {
        fn run_cluster_until_quiescent(
            &mut self,
            cluster: &mut SimCluster,
            reduction_budget: u32,
            max_turns: usize,
        ) -> Result<usize, String> {
            let turns = self
                .engine
                .run_sim_cluster_tiered_until_quiescent(cluster, reduction_budget, max_turns)
                .map_err(|e| e.to_string())?;
            if let Some(c) = &self.compiled_counter {
                c.store(
                    self.engine.compiled_module_count(),
                    core::sync::atomic::Ordering::Release,
                );
            }
            Ok(turns)
        }
    }

    fn otp_code_path() -> CodePath {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover()
            .expect("pinned OTP 29.0.5 required");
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

    #[test]
    fn core_vm_evals_otp29_expressions_and_io_across_interp_and_jit() {
        for use_jit in [false, true] {
            let mut vm = CoreVm::new();
            vm.configure_code_path(otp_code_path());
            if use_jit {
                let engine =
                    dreamvm_core_jit::JitEngine::new(false).expect("host Cranelift JitEngine");
                vm.set_jit_backend(Some(Box::new(TestCraneliftJit {
                    engine,
                    compiled_counter: None,
                })));
            }
            let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
            let sink = Arc::clone(&captured);
            vm.set_host_writer(Arc::new(move |_is_stderr, bytes| {
                sink.lock().unwrap().extend_from_slice(bytes);
            }));

            let out = vm
                .eval_erlang_expr(
                    "S = lists:sum(lists:seq(1, 20)), io:format(\"sum=~p~n\", [S]), halt(0)",
                )
                .expect("eval_erlang_expr");
            assert_eq!(out, CoreExecOutcome::Halted(0));
            let text = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
            assert_eq!(text, "sum=210\n", "mismatch with use_jit={use_jit}");
            assert!(vm.memory_snapshot().total_bytes() > 0);
        }
    }

    #[test]
    fn core_vm_boots_elixir_1_20_3_and_compiles_defmodule_across_interp_and_jit() {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover()
            .expect("pinned OTP 29.0.5 required");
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
        let ex_lib = elixir
            .ebin_dirs()
            .expect("elixir ebins")
            .first()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .expect("elixir lib dir")
            .to_string_lossy()
            .into_owned();

        let code_expr = "defmodule Wave4Mod do def sq(x), do: x * x end; \
                         vals = Enum.map(1..10, &Wave4Mod.sq/1); \
                         t = Task.async(fn -> Enum.sum(vals) end); \
                         IO.puts(\"elixir=#{Task.await(t)}\")";

        for use_jit in [false, true] {
            let mut vm = CoreVm::with_config(CoreVmConfig {
                max_turns: 100_000,
                ..CoreVmConfig::default()
            });
            vm.configure_code_path(CodePath::from_dirs(dirs.clone()));
            let jit_count = Arc::new(core::sync::atomic::AtomicUsize::new(0));
            if use_jit {
                let engine =
                    dreamvm_core_jit::JitEngine::new(false).expect("host Cranelift JitEngine");
                vm.set_jit_backend(Some(Box::new(TestCraneliftJit {
                    engine,
                    compiled_counter: Some(Arc::clone(&jit_count)),
                })));
            }
            let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
            let sink = Arc::clone(&captured);
            vm.set_host_writer(Arc::new(move |_is_stderr, bytes| {
                sink.lock().unwrap().extend_from_slice(bytes);
            }));

            let plain = vec!["-e".to_owned(), code_expr.to_owned()];
            let out = vm
                .run_elixir_cli(&plain, Some(&ex_lib))
                .expect("run_elixir_cli");
            let text = String::from_utf8_lossy(&captured.lock().unwrap()).into_owned();
            assert_eq!(
                out,
                CoreExecOutcome::Halted(0),
                "use_jit={use_jit}, output={text}"
            );
            assert_eq!(text, "elixir=385\n", "use_jit={use_jit}");
            if use_jit {
                assert!(
                    jit_count.load(core::sync::atomic::Ordering::Acquire) > 0,
                    "Cranelift tiered JIT must compile hot Elixir/OTP modules"
                );
            }
        }
    }

    struct TestSharedCraneliftJit {
        engine: dreamvm_core_jit::SharedJitEngine,
    }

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

    #[test]
    fn core_vm_multi_os_thread_pool_runs_parallel_actors_and_elixir_jit() {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover()
            .expect("pinned OTP 29.0.5 required");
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
        let ex_lib = elixir
            .ebin_dirs()
            .expect("elixir ebins")
            .first()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .expect("elixir lib dir")
            .to_string_lossy()
            .into_owned();

        let mut vm = CoreVm::with_config(CoreVmConfig {
            schedulers: 4,
            multi_threaded: true,
            ..CoreVmConfig::default()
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
        }));

        let code_expr = "defmodule MultiPar do \
                           def fib(0), do: 0; \
                           def fib(1), do: 1; \
                           def fib(n), do: fib(n - 1) + fib(n - 2) \
                         end; \
                         tasks = for i <- 1..16, do: Task.async(fn -> MultiPar.fib(14) + i end); \
                         total = tasks |> Enum.map(&Task.await/1) |> Enum.sum(); \
                         scheds = :erlang.system_info(:schedulers_online); \
                         IO.puts(\"multi=#{total}:#{scheds}\")";
        let plain = vec!["-e".to_owned(), code_expr.to_owned()];
        let out = vm
            .run_elixir_cli(&plain, Some(&ex_lib))
            .expect("run_elixir_cli");
        let text = String::from_utf8_lossy(&captured.lock().unwrap()).into_owned();
        assert_eq!(out, CoreExecOutcome::Halted(0), "output={text}");
        // fib(14) = 377; 16 * 377 + sum(1..16) = 6032 + 136 = 6168
        assert_eq!(text, "multi=6168:4\n");
        assert!(
            shared_jit.compiled_module_count() > 0,
            "SharedJitEngine must compile hot modules across 4 OS threads"
        );
    }

    #[test]
    fn core_vm_boot_noshell_io_format_jit() {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover()
            .expect("pinned OTP 29.0.5 required");
        otp.require_canonical_beam().expect("canonical C BEAM");
        let otp_root = otp.root().to_path_buf();
        let boot_path = otp_root.join("bin").join("start_clean.boot");
        let boot_bytes = std::fs::read(&boot_path).expect("read start_clean.boot");
        let script = dreamvm_code_server::parse_boot_script(&boot_bytes).expect("parse .boot");

        let mut vm = CoreVm::with_config(CoreVmConfig {
            schedulers: 1,
            multi_threaded: false,
            reduction_budget: 2_000,
            max_turns: 20_000,
            unicode_io: true,
            seed: 0xC0DE_2905_2026,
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
        }));

        vm.set_init_args(
            vec![
                (
                    "root".into(),
                    vec![vec![otp_root.to_string_lossy().into_owned()]],
                ),
                ("progname".into(), vec![vec!["dreamvm".into()]]),
                ("noshell".into(), vec![vec![]]),
            ],
            Vec::new(),
        );
        vm.ensure_init_relay_before_boot().expect("init relay");
        let boot_out = vm
            .run_boot_script(
                &script,
                Some(&otp_root),
                &std::collections::HashMap::new(),
                false,
                Some(false),
            )
            .expect("run_boot_script");
        assert!(
            matches!(boot_out, CoreExecOutcome::Value(_)),
            "boot_out={boot_out:?}"
        );

        let eval_out = vm
            .eval_erlang_expr(
                "io:format(\"apps=~p~n\", [[A || {A,_,_} <- application:which_applications()]]), halt(0).",
            )
            .expect("eval_erlang_expr");
        let text = String::from_utf8_lossy(&captured.lock().unwrap()).into_owned();
        assert_eq!(eval_out, CoreExecOutcome::Halted(0), "output={text}");
        assert_eq!(text, "apps=[stdlib,kernel]\n");
    }
}
