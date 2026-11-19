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
use dreamvm_core_exec::SimCluster;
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

/// Assembled virtual machine backed by `dreamvm-core-*`.
pub struct CoreVm {
    cluster: SimCluster,
    code_path: Arc<RwLock<CodePath>>,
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
        let cluster = SimCluster::with_code_and_atoms(
            config.schedulers.max(1),
            config.seed,
            Arc::new(cs),
            atoms,
        );
        Self {
            cluster,
            code_path,
            jit_backend: None,
            config,
            kernel_io_ready: false,
        }
    }

    /// Installs an optional [`CoreJitBackend`] (such as Cranelift) for native execution.
    pub fn set_jit_backend(&mut self, backend: Option<Box<dyn CoreJitBackend>>) {
        self.jit_backend = backend;
    }

    /// Returns `true` when a native [`CoreJitBackend`] is attached.
    #[must_use]
    pub fn has_jit_backend(&self) -> bool {
        self.jit_backend.is_some()
    }

    /// Installs a custom host output sink for `user` (`stdout`) and `standard_error` (`stderr`).
    pub fn set_host_writer(&self, writer: HostWriteFn) {
        self.cluster.code_server.set_host_writer(writer);
    }

    /// Configures `init:get_argument/1`, `init:get_arguments/0`, and `init:get_plain_arguments/0`.
    pub fn set_init_args(&self, flags: Vec<(String, Vec<Vec<String>>)>, plain_args: Vec<String>) {
        self.cluster.code_server.set_init_args(flags, plain_args);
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
            self.cluster.code_server.add_dynamic_code_path(dir, false);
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
        let code_mod =
            load_beam_module(bytes, &self.cluster.atoms).map_err(|e| CoreVmError::BeamLoad {
                label: label.to_owned(),
                detail: format!("{e:?}"),
            })?;
        let mod_name = self
            .cluster
            .atoms
            .resolve(code_mod.name_atom)
            .unwrap_or_else(|| label.to_owned());
        self.cluster
            .load_beam_module(
                code_mod,
                self.config.reduction_budget,
                self.config.max_turns,
            )
            .map_err(|e| CoreVmError::BeamLoad {
                label: mod_name.clone(),
                detail: format!("{e:?}"),
            })?;
        Ok(mod_name)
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
        self.load_bytes(DREAMVM_USER_IO_BEAM, "dreamvm_user_io.beam")?;
        self.load_bytes(DREAMVM_BOOT_DRIVER_BEAM, "dreamvm_boot_driver.beam")?;

        // Seed `{dreamvm_user_io, encoding} => unicode | latin1` into `persistent_term`
        // so `dreamvm_user_io:default_opts/0` selects the configured stream encoding.
        let atoms = &self.cluster.atoms;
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
        let mut owner = RegionOwner::with_literals(
            128,
            32,
            Arc::clone(self.cluster.code_server.global_literals()),
        );
        let kw = etf_to_raw_word_on_owner(&mut owner, atoms, &key_etf);
        let vw = etf_to_raw_word_on_owner(&mut owner, atoms, &val_etf);
        let _ = owner.with_heap_mut(|h| self.cluster.code_server.persistent_terms.put(h, kw, vw));

        for app in ["kernel", "stdlib"] {
            let a = self.cluster.atoms.intern(app);
            let _ = self.cluster.code_server.mark_app_started(a);
        }

        match self.run_scheduled_etf("dreamvm_user_io", "ensure_kernel_io", &[])? {
            CoreExecOutcome::Value(_) | CoreExecOutcome::Halted(_) => {
                self.kernel_io_ready = true;
                Ok(())
            }
            CoreExecOutcome::Exception { class, reason } => Err(CoreVmError::BeamLoad {
                label: "dreamvm_user_io:ensure_kernel_io/0".to_owned(),
                detail: format!("{class}:{reason:?}"),
            }),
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
        self.cluster.clear_halt_status();
        let det_args: Vec<DetachedTerm> = args
            .iter()
            .map(|t| {
                etf_to_detached(
                    &self.cluster.atoms,
                    self.cluster.code_server.global_literals(),
                    t,
                )
            })
            .collect();
        let root_pid = self.cluster.spawn_beam_mfa(module, function, &det_args);
        self.cluster.set_target_actor(Some(root_pid));
        let turns = self.drive_cluster()?;
        self.cluster.set_target_actor(None);

        if let Some(status) = self.cluster.halt_status() {
            return Ok(CoreExecOutcome::Halted(status));
        }
        if turns >= self.config.max_turns && self.cluster.completed_record(root_pid).is_none() {
            return Err(CoreVmError::TurnLimitExceeded {
                mfa: format!("{module}:{function}/{}", args.len()),
                max_turns: self.config.max_turns,
            });
        }
        Ok(self.project_completed_actor(root_pid))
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
        let m_atom = self.cluster.atoms.intern(module);
        if self.cluster.code_server.active_id_of(m_atom).is_none() {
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
        let Some(id) = self.cluster.code_server.active_id_of(m_atom) else {
            return Err(false);
        };
        let Some(cm) = self.cluster.code_server.get_by_id(id) else {
            return Err(false);
        };
        let f_atom = self.cluster.atoms.intern(function);
        if cm.find_export(f_atom, arity).is_some()
            || dreamvm_core_exec::beam_ops::is_native_bif_mfa(
                Some(&self.cluster.atoms),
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
            let a = self.cluster.atoms.intern(app);
            let _ = self.cluster.code_server.mark_app_started(a);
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
        if let Some(jit) = &mut self.jit_backend {
            jit.run_cluster_until_quiescent(
                &mut self.cluster,
                self.config.reduction_budget,
                self.config.max_turns,
            )
            .map_err(CoreVmError::Jit)
        } else {
            Ok(self
                .cluster
                .run_until_quiescent(self.config.reduction_budget, self.config.max_turns))
        }
    }

    fn project_completed_actor(&self, pid: RawWord) -> CoreExecOutcome {
        let Some(rec) = self.cluster.completed_record(pid) else {
            return CoreExecOutcome::Exception {
                class: "exit".to_owned(),
                reason: EtfTerm::Atom(Atom::known("noproc")),
            };
        };
        let lits = self.cluster.code_server.global_literals();
        let atoms = &self.cluster.atoms;
        let cs = Some(&*self.cluster.code_server);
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
            assert_eq!(out, CoreExecOutcome::Halted(0), "use_jit={use_jit}");
            let text = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
            assert_eq!(text, "elixir=385\n", "use_jit={use_jit}");
            if use_jit {
                assert!(
                    jit_count.load(core::sync::atomic::Ordering::Acquire) > 0,
                    "Cranelift tiered JIT must compile hot Elixir/OTP modules"
                );
            }
        }
    }
}
