//! `dreamvm`: top-level embeddable VM facade.
//!
//! Provides a unified, non-generic public API -- [`Vm::new()`], [`Vm::load()`],
//! [`Vm::call()`], [`Vm::run_scheduled()`], [`Vm::configure_code_path`] -- that
//! wires together `dreamvm-loader`, `dreamvm-ir`, `dreamvm-interp`,
//! `dreamvm-bif-erlang`, `dreamvm-sched`, `dreamvm-atom-table`,
//! `dreamvm-code-server`, and `dreamvm-term` into a single usable handle.
//!
//! v0.1 is `Vm::call()`: one process per call, synchronous execution on the
//! calling thread, no scheduler. v0.2 adds `Vm::run_scheduled()`: spawns the
//! entry function as a process, drives the full multi-process scheduler until
//! all processes exit, and returns the entry process's result. The non-generic
//! surface is a forward-compat commitment: per-pool and per-policy machinery
//! lives entirely behind the `Vm` handle.
//!
//! # Cross-module calls and lazy code loading
//!
//! When the entry MFA calls into other modules (e.g. a `gen_server` callback
//! calling `gen_server:start_link/3`), those modules must be resolvable at
//! runtime. `Vm::run_scheduled` uses the scheduler's D1b lazy code-loading
//! path: on a cross-module `call_ext` miss, the scheduler calls
//! [`dreamvm_sched::Scheduler::ensure_module_loaded`], which resolves the
//! module's `.beam` from the configured code path, loads it, and re-runs the
//! call.
//!
//! To enable this, call [`Vm::configure_code_path`] before `run_scheduled`,
//! passing the directories to search. The `dreamvm-cli` `run` subcommand wires
//! `--pa`/`--pz`/`ERL_LIBS` into this call automatically.
//!
//! # Example
//!
//! ```rust,no_run
//! use dreamvm::{Vm, Term};
//!
//! let mut vm = Vm::new();
//! vm.load("factorial.beam").unwrap();
//! // v0.1 synchronous path:
//! let result = vm.call("factorial", "fact", &[Term::from(20i64)]).unwrap();
//! // result == Term::from(2_432_902_008_176_640_000i64)
//!
//! // v0.2 scheduled path (supports spawn/send/receive):
//! vm.load("ring.beam").unwrap();
//! let result = vm.run_scheduled("ring", "run", &[Term::from(100i64), Term::from(1000i64)]).unwrap();
//! // result == Term::from(10i64)
//! ```
//!
//! See `docs/crates/dreamvm.md` for scope and design rationale.

use std::collections::HashMap;
use std::path::Path;

pub use dreamvm_code_server::CodePath;
pub use dreamvm_error::{Class, Exception};
pub use dreamvm_term::{AtomIndex, ReprView, Term};

// ---------------------------------------------------------------------------
// Public: build_bif_table
// ---------------------------------------------------------------------------

/// Build the full merged BIF dispatch table.
///
/// Starts from `BifTable::new()` which collects all `erlang:*` BIFs (and others
/// from `dreamvm-bif-erlang`) via `inventory::iter::<dreamvm_error::BifRegistration>()`.
/// Each `#[bif]`-annotated function emits an `inventory::submit!` at link time.
///
/// The non-erlang BIF crates are explicitly extended via their `BIF_REGISTRY`
/// static slices. The `extend()` call uses insert-or-skip semantics: BIFs
/// already in the table (collected via inventory because the crate's object
/// files were included by the linker) are silently skipped. BIFs not yet in
/// the table are added explicitly. This makes `build_bif_table()` correct
/// regardless of linker dead-stripping behaviour.
///
/// - `lists:*`           (`dreamvm-bif-lists`)
/// - `maps:*`            (`dreamvm-bif-maps`)
/// - `crypto:*`          (`dreamvm-bif-crypto`)
/// - `persistent_term:*` (`dreamvm-persistent-term`)
/// - `asn1rt_nif:*`      (`dreamvm-bif-asn1`)
/// - `gen_tcp:*` / `inet:*` (`dreamvm-bif-inet`)
/// - `ssl:*`             (`dreamvm-bif-ssl`)
/// - `jiffy:*`           (`dreamvm-bif-jiffy`)
/// - `logger:*` / `error_logger:*` (`dreamvm-logging`)
/// - `prim_file:*` / `erl_prim_loader:read_file/1` (`dreamvm-bif-file`)
///
/// **What is not here (and why).**
///
/// - **ETS BIFs (`ets:*`).** Process-context: need `&mut EtsRegistry`.
///   Owned by `dreamvm-ets::EtsBifTable`, dispatched via the interpreter's
///   `EtsBifCtx` fallback chain.
/// - **`pg:*`.** Stateful, host-runtime-backed: needs a `PgHostHandle`
///   that does not exist until the daemon attaches the supervised pg
///   scope. The `PgBifDispatch` / `PgHostBifDispatch` shape is trait-based
///   rather than a `BifFn` static table, so it cannot live here; wiring it
///   into the scheduler is a follow-up (its own context slot, parallel to
///   `ProcessBifCtx`).
/// - **`code:*`.** Needs a `CodeServer` + `CodePath` + module loader;
///   intercepted in the dispatch loop ahead of the BIF table.
/// - **`application_controller:*`.** ADR 0012: the Rust intercept is removed;
///   the real OTP `application_controller.beam` runs in the interpreter.
/// - **Native crates' BIFs** (v0.8). A native crate is linked at the ASSEMBLY
///   layer, not by the VM library: `dreamvm build` emits a bin crate that
///   depends on `dreamvm-cli` plus the native crates and does nothing else, and
///   `BifTable::new()`'s inventory walk collects their `#[bif]`s from there.
///   `dreamvm` cannot name them even in principle -- a native crate carrying
///   services depends on `dreamvm-host-runtime`, which sits ABOVE this crate.
///   The shipped daemon's own native crate (`dreamvm-tokenboard`, the
///   acceptance demo) is therefore linked by `dreamvm_cli::build_bif_table`.
pub fn build_bif_table() -> dreamvm_bif_erlang::BifTable {
    // BifTable::new() walks inventory::iter() to collect erlang:* BIFs and all
    // other BIFs submitted by #[bif] in linked crates. extend() silently skips
    // any BIF already registered; explicitly extends with any that aren't yet.
    let mut table = dreamvm_bif_erlang::BifTable::new();

    // --- lists:* ---
    table.extend(dreamvm_bif_lists::BIF_REGISTRY.iter().map(|e| {
        (
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func as dreamvm_bif_erlang::BifFn,
        )
    }));

    // --- maps:* ---
    table.extend(dreamvm_bif_maps::BIF_REGISTRY.iter().map(|e| {
        (
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func as dreamvm_bif_erlang::BifFn,
        )
    }));

    // --- crypto:* ---
    table.extend(dreamvm_bif_crypto::BIF_REGISTRY.iter().map(|e| {
        (
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func as dreamvm_bif_erlang::BifFn,
        )
    }));

    // --- zstd:* (NIF-5, dirty_cpu) ---
    table.extend(dreamvm_bif_zstd::BIF_REGISTRY.iter().map(|e| {
        (
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func as dreamvm_bif_erlang::BifFn,
        )
    }));

    // --- persistent_term:* ---
    table.extend(dreamvm_persistent_term::BIF_REGISTRY.iter().map(|e| {
        (
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func as dreamvm_bif_erlang::BifFn,
        )
    }));

    // --- asn1rt_nif:* ---
    table.extend(dreamvm_bif_asn1::BIF_REGISTRY.iter().map(|e| {
        (
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func as dreamvm_bif_erlang::BifFn,
        )
    }));

    // --- gen_tcp:* and inet:* ---
    table.extend(dreamvm_bif_inet::BIF_REGISTRY.iter().map(|e| {
        (
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func as dreamvm_bif_erlang::BifFn,
        )
    }));

    // --- ssl:* ---
    table.extend(dreamvm_bif_ssl::BIF_REGISTRY.iter().map(|e| {
        (
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func as dreamvm_bif_erlang::BifFn,
        )
    }));

    // --- jiffy:* (Phase 0, task #71) ---
    table.extend(dreamvm_bif_jiffy::BIF_REGISTRY.iter().map(|e| {
        (
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func as dreamvm_bif_erlang::BifFn,
        )
    }));

    // --- dreamvm-logging BIF registry (option-a refactor) ---
    // All `logger:*` chain-bypassing BIFs removed. OTP's `logger.beam` drives
    // the handler chain. `dreamvm_internal:emit_log_event/1` bridges events from
    // `dreamvm_log_handler:log/2` into the ring buffer + tracing bridge.
    // `error_logger:*` SASL shims remain for legacy OTP behaviour crash reports.
    // `Scheduler::init_otp_logger_ets` ensures the logger ETS table exists when
    // `logger.beam`'s `log_allowed` runs without a live `logger_server`.
    table.extend(dreamvm_logging::BIF_REGISTRY.iter().map(|e| {
        (
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func as dreamvm_bif_erlang::BifFn,
        )
    }));

    // --- prim_file:* + erl_prim_loader:read_file/1 (v0.5 Phase 1, task #70) ---
    // The boot-path file BIFs: application:load/1 reads its .app through
    // `application_controller:prim_consult` -> `erl_prim_loader:read_file` ->
    // `prim_file:read_file`, all wired here. Backed by erly-file-host-core's
    // pub fs_ops + posix modules per the erly-first boundary.
    table.extend(dreamvm_bif_file::BIF_REGISTRY.iter().map(|e| {
        (
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func as dreamvm_bif_erlang::BifFn,
        )
    }));

    // --- Elixir.Bcrypt.Base:* + Elixir.Argon2.Base:* (v0.6 no-C-NIF-ABI
    // password hashing). The community wrappers' NIF-stub MFAs are registered
    // here so the interp's `try_intercept_password_nif` routes them to the
    // native Argon2id/bcrypt kernels. Pure-Elixir wrapper bytecode runs
    // unchanged; only the C kernel is replaced. ---
    table.extend(dreamvm_bif_password::BIF_REGISTRY.iter().map(|e| {
        (
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func as dreamvm_bif_erlang::BifFn,
        )
    }));

    // --- cpu_sup:* + memsup:* (v0.6 observability os_mon backend). The
    // native-Rust /proc readers are registered here so the interp's
    // `try_intercept_os_mon` routes the os_mon public-API MFAs to them; the
    // os_mon gen_servers need not boot. LiveDashboard + Prometheus unblock. ---
    table.extend(dreamvm_bif_os_mon::BIF_REGISTRY.iter().map(|e| {
        (
            e.module,
            e.function,
            e.arity,
            e.cost,
            e.func as dreamvm_bif_erlang::BifFn,
        )
    }));

    // Populate the resolver-only index so that BifTable::resolve_bif
    // (called at IR-lowering time) returns Some(BifRef) for every
    // PROCESS_BIF_REGISTRY MFA.
    table.extend_process_bif_resolver();

    table
}
// ---------------------------------------------------------------------------
// Internal: AtomLowerer adapter
// ---------------------------------------------------------------------------

/// Adapter that makes [`dreamvm_atom_table::AtomTable`] implement
/// [`dreamvm_ir::AtomLowerer`].
///
/// `lower_atom` panics on cap-exceeded (the by-construction runtime entry).
/// `try_lower_atom` -- the entry the IR-lowering pass uses on the loader /
/// user-bytecode path -- surfaces the table's interning error as
/// [`dreamvm_ir::IrError::AtomLowering`] so a malformed `.beam` degrades to a
/// typed error rather than crashing the VM (see `docs/stewardship/
/// resilience.md`).
struct TableLowerer<'a>(&'a dreamvm_atom_table::AtomTable);

impl<'a> dreamvm_ir::AtomLowerer for TableLowerer<'a> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0
            .intern(atom.as_str())
            .expect("atom table cap exceeded in IR lowering")
    }

    fn try_lower_atom(&self, atom: &erly_symbols::Atom) -> Result<AtomIndex, dreamvm_ir::IrError> {
        self.0
            .intern(atom.as_str())
            .map_err(|e| dreamvm_ir::IrError::AtomLowering {
                atom: atom.as_str().to_string(),
                reason: e.to_string(),
            })
    }
}

// ---------------------------------------------------------------------------
// ModuleStore
// ---------------------------------------------------------------------------

/// Internal: stores both the raw `ModuleRepr` (for inspection) and the
/// lowered `DreamModule` (for execution), keyed by module-name `AtomIndex`.
struct ModuleStore {
    by_name: HashMap<AtomIndex, (dreamvm_loader::ModuleRepr, dreamvm_ir::DreamModule)>,
}

impl ModuleStore {
    fn new() -> Self {
        Self {
            by_name: HashMap::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// VmError
// ---------------------------------------------------------------------------

/// Top-level VM error type. Wraps errors from the lower layers.
///
/// Variants carry enough detail for `dreamvm-cli` to produce a clean error
/// message without further introspection.
#[derive(Debug, thiserror::Error)]
pub enum VmError {
    /// `.beam` parse or validation failure, wrapping `dreamvm-loader`'s error.
    #[error("load error: {0}")]
    LoadError(#[from] dreamvm_loader::LoaderError),

    /// IR lowering failure, wrapping `dreamvm-ir`'s error.
    #[error("IR lowering error: {0}")]
    IrError(#[from] dreamvm_ir::IrError),

    /// Interpreter fault or unhandled exception.
    #[error("call error: {0}")]
    CallError(#[from] dreamvm_interp::InterpError),

    /// No module with the given name has been loaded.
    #[error("unknown module: {0:?}")]
    UnknownModule(String),

    /// Module exists but exports no function matching the (module, function,
    /// arity) triple.
    #[error("unknown function: {module}:{function}/{arity}")]
    UnknownFunction {
        /// The module name.
        module: String,
        /// The function name.
        function: String,
        /// The arity.
        arity: u32,
    },

    /// Scheduler-level error from `run_scheduled` (e.g. the entry process
    /// exited abnormally or the pool drained before it returned).
    #[error("scheduler error: {0}")]
    SchedulerError(String),

    /// The atom table refused to intern a module or function name -- the
    /// table reached its `+t` cap, or the name exceeded BEAM's 255-byte
    /// limit. Surfaced as a typed error (not a panic) because the name is
    /// user-supplied (a loaded `.beam`'s module name, or a caller-supplied
    /// `function` string), and `resilience.md` forbids panicking the VM on
    /// user input. Matches OTP, which fails the operation and keeps running.
    #[error("atom table error: {0}")]
    AtomTableError(#[from] dreamvm_atom_table::AtomTableError),
}

// ---------------------------------------------------------------------------
// Vm
// ---------------------------------------------------------------------------

/// The top-level DREAM VM handle.
///
/// Owns the atom table, BIF registry, and module store. v0.1 is
/// single-threaded and synchronous: `call` runs on the calling thread with
/// no scheduler involvement.
///
/// # Lifecycle
///
/// Construct once with [`Vm::new()`]. Load `.beam` modules with
/// [`Vm::load()`]. Call exported functions with [`Vm::call()`]. Reuse the
/// `Vm` handle across multiple `load` and `call` invocations; no additional
/// construction cost per call beyond one `HashMap` lookup.
///
/// # Forward compatibility
///
/// The public API surface is deliberately non-generic. v0.2 adds
/// `Vm::spawn` returning an opaque `ProcessHandle`; v0.1 consumers using
/// `Vm::call` are unaffected.
pub struct Vm {
    atom_table: dreamvm_atom_table::AtomTable,
    bif_table: dreamvm_bif_erlang::BifTable,
    modules: ModuleStore,
    /// Current-thread tokio runtime kept alive for the VM's lifetime.
    ///
    /// The async BIFs (`gen_tcp:*`, `ssl:*`) resolve the ambient runtime via
    /// `tokio::runtime::Handle::current()` and `block_on` their futures. The
    /// scheduler loop runs synchronously on the calling thread (not as a
    /// runtime worker task), so we enter this runtime's handle around the
    /// execution paths (`call`, `run_scheduled`) with `handle().enter()`.
    /// That makes `Handle::current()` resolve while keeping the executing
    /// thread a non-worker thread, where `block_on` is valid.
    ///
    /// A `current_thread` runtime (not `multi_thread`) is deliberate: DREAM's
    /// scheduler is single-threaded cooperative, and every async BIF drives
    /// its own leaf future to completion via `block_on` on the scheduler
    /// thread. There is no `tokio::spawn` onto this runtime, so a worker pool
    /// would sit idle -- pure thread churn, and a CI thread-limit risk when
    /// dozens of `Vm`s exist (mostly in tests). `block_on` on a
    /// `current_thread` runtime entered via its `Handle` is valid on this
    /// non-worker thread and drives the future inline.
    runtime: tokio::runtime::Runtime,
    /// Code search path for lazy module loading in `run_scheduled`.
    ///
    /// When `run_scheduled` dispatches a cross-module call to a not-yet-loaded
    /// module, the scheduler's `ensure_module_loaded` hook resolves
    /// `<module>.beam` from these directories and loads it on the fly.
    /// Empty by default (no lazy loading); set via [`Vm::configure_code_path`].
    ///
    /// This is the `run` path's analogue of the daemon's `configure_code_path`
    /// call (`dreamvm-cli/src/daemon_cmd.rs`), which wires `--pa`/`--pz`/
    /// `ERL_LIBS`/`dream.toml [code] paths` into the same scheduler field.
    code_path: dreamvm_code_server::CodePath,
    /// Logging state shared by schedulers seeded from this VM facade.
    logging_backend: std::sync::Arc<dreamvm_logging::Backend>,
}

impl Vm {
    /// Construct a new VM with empty module registry and the standard BIF
    /// inventory pre-registered.
    ///
    /// No I/O is performed. No background threads are started. The atom
    /// table is initialised with OTP's default 1M-atom cap. The BIF
    /// inventory is the v0.1 static set from `dreamvm-bif-erlang`.
    ///
    /// Performance: under 100us cold (atom-table init + BIF inventory walk
    /// + empty registry allocation).
    pub fn new() -> Self {
        // NOTE: the leaf-JIT factory is NOT registered here. Wiring the concrete
        // `dreamvm-jit-cranelift` (layer 8) factory into the interpreter's
        // `LeafJitHook` seam is done at the COMPOSITION ROOT (the `dreamvm-cli`
        // binary, layer 9), so this VM library (layer 7) never depends upward on
        // the JIT crate. An embedder that wants the JIT calls
        // `dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory)`
        // itself once at startup. See `dreamvm-cli/src/main.rs`.

        // Build the runtime once at construction. A failure here is an
        // unrecoverable init fault (no OS threads / fd exhaustion), so
        // fail-fast is correct: there is no VM to run without it.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("failed to build tokio runtime for DREAM VM");
        Self {
            atom_table: dreamvm_atom_table::AtomTable::default(),
            bif_table: build_bif_table(),
            modules: ModuleStore::new(),
            runtime,
            code_path: dreamvm_code_server::CodePath::default(),
            logging_backend: std::sync::Arc::new(dreamvm_logging::Backend::default()),
        }
    }

    /// Configure the code search path for lazy module loading in `run_scheduled`.
    ///
    /// Sets the directories that the scheduler's D1b auto-load hook searches
    /// when a cross-module call targets a not-yet-loaded module. On a
    /// `ModuleNotLoaded` miss the scheduler calls `ensure_module_loaded`, which
    /// resolves `<module>.beam` on these directories, loads it, and re-runs the
    /// call -- matching the behaviour of `erl -pa <dir>` and the DREAM daemon.
    ///
    /// **When to call this**: before [`Vm::run_scheduled`] when the entry MFA
    /// calls into modules other than those already loaded with [`Vm::load`].
    /// Examples: a `gen_server` client that calls `gen_server:start_link/3`
    /// (which pulls in `gen` and `proc_lib`); a workload that calls helper
    /// modules in a sibling directory.
    ///
    /// The `dreamvm-cli` `run` subcommand calls this automatically, wiring the
    /// `--pa`/`--pz`/`ERL_LIBS`/`dream.toml [code] paths` flags into it.
    ///
    /// Replaces any previously-configured path in full.
    pub fn configure_code_path(&mut self, path: dreamvm_code_server::CodePath) {
        self.code_path = path;
    }

    /// Configure the backend of schedulers subsequently seeded by this VM.
    #[doc(hidden)]
    pub fn configure_logging(&mut self, capacity: usize, threshold: dreamvm_logging::Threshold) {
        self.logging_backend.configure(capacity, threshold);
    }

    /// Load a `.beam` file into the module registry.
    ///
    /// Delegates to `dreamvm-loader` for parsing and validation, then
    /// lowers the result through `dreamvm-ir` into a `DreamModule` ready
    /// for execution. Both the raw `ModuleRepr` (for inspection) and the
    /// lowered `DreamModule` (for execution) are stored.
    ///
    /// Idempotent: loading the same module twice replaces the prior entry
    /// (v0.1; hot-reload protocol is a v0.3 concern).
    ///
    /// # Errors
    ///
    /// - [`VmError::LoadError`] -- `.beam` I/O or parse failure.
    /// - [`VmError::IrError`] -- IR lowering failure (unsupported opcode,
    ///   unknown BIF, malformed operand).
    ///
    /// # Performance
    ///
    /// Under 500us for a `factorial.beam`-class module. Most of the budget
    /// is spent in `dreamvm-loader`'s parse pass.
    pub fn load(&mut self, path: impl AsRef<Path>) -> Result<(), VmError> {
        let module_repr = dreamvm_loader::load_beam(path)?;
        let lowerer = TableLowerer(&self.atom_table);
        let dream_module = dreamvm_ir::lower(&module_repr, &lowerer, &self.bif_table)?;
        // Intern the module name to get the AtomIndex key. The name comes from
        // a loaded `.beam`; a cap/length failure here is a typed error, never
        // a VM panic (resilience.md `unwrap` discipline).
        let name_idx = self.atom_table.intern(module_repr.name.as_str())?;
        self.modules
            .by_name
            .insert(name_idx, (module_repr, dream_module));
        Ok(())
    }

    /// Parse and load a `.beam` image from raw bytes.
    ///
    /// Equivalent to [`Vm::load()`] but consumes an in-memory byte slice
    /// instead of reading from the filesystem. Used by test infrastructure
    /// that embeds `.beam` bytes via `include_bytes!` and by the OTP
    /// fixture loader in `dreamvm-test-fixtures`.
    ///
    /// # Errors
    ///
    /// - [`VmError::LoadError`] -- byte parsing or validation failure.
    /// - [`VmError::IrError`] -- IR lowering failure (unsupported opcode,
    ///   unknown BIF, malformed operand).
    pub fn load_bytes(&mut self, bytes: &[u8]) -> Result<(), VmError> {
        let module_repr = dreamvm_loader::parse_beam(bytes)?;
        let lowerer = TableLowerer(&self.atom_table);
        let dream_module = dreamvm_ir::lower(&module_repr, &lowerer, &self.bif_table)?;
        let name_idx = self.atom_table.intern(module_repr.name.as_str())?;
        self.modules
            .by_name
            .insert(name_idx, (module_repr, dream_module));
        Ok(())
    }

    /// Call an exported function by module:function/arity.
    ///
    /// Looks up the module in the registry, interns the module and function
    /// name atoms, and runs the interpreter to completion on the calling
    /// thread. Returns the result term from `X[0]` on normal return.
    ///
    /// v0.1 runs synchronously on the calling thread; no scheduler
    /// involvement. A new `Process` is constructed per call (v0.1
    /// single-process model).
    ///
    /// # Errors
    ///
    /// - [`VmError::UnknownModule`] -- no module with the given name has
    ///   been loaded. Load the module with [`Vm::load()`] first.
    /// - [`VmError::UnknownFunction`] -- module exists but exports no
    ///   function matching `(function, args.len())`.
    /// - [`VmError::CallError`] -- uncaught exception or interpreter fault.
    ///
    /// # Performance
    ///
    /// Under 1us of dispatch overhead on top of interpreter execution.
    /// Covers: two atom interns, one `HashMap` lookup, one
    /// `call_function` entry.
    pub fn call(&self, module: &str, function: &str, args: &[Term]) -> Result<Term, VmError> {
        // Enter the VM runtime handle so async BIFs (gen_tcp/ssl) can resolve
        // `Handle::current()` and `block_on`. The interpreter runs on this
        // (non-worker) thread, so `block_on` is valid here. The guard is held
        // for the duration of the call.
        let _guard = self.runtime.handle().enter();

        // `module` and `function` are caller-supplied; a cap/length failure is
        // a typed error, never a VM panic (resilience.md `unwrap` discipline).
        let module_idx = self.atom_table.intern(module)?;

        let (_, dream_module) = self
            .modules
            .by_name
            .get(&module_idx)
            .ok_or_else(|| VmError::UnknownModule(module.to_string()))?;

        let function_idx = self.atom_table.intern(function)?;

        let arity = args.len() as u32;

        // Seed the cross-module resolution table so the called body can resolve
        // + apply CROSS-MODULE closures and make cross-module calls (e.g.
        // `lists:foldr(fun(X, A) -> ... end, 0, L)` where the closure is defined
        // in the caller's module). Without this `dreamvm_interp::call_function`
        // ran with an empty `module_table` and a cross-module closure apply
        // raised `undef` -- the bug the ssh-kexinit lane filed. This mirrors
        // `run_scheduled`'s `register_module` loop (the scheduler path); the
        // table is built lazily here so the scheduler hot path is untouched.
        let module_table = self.build_module_table();

        dreamvm_interp::call_function_with_modules::<dreamvm_interp::LatencyPolicy>(
            dream_module,
            function_idx,
            args,
            &self.bif_table,
            module_table,
        )
        .map_err(|e| match e {
            dreamvm_interp::InterpError::FunctionNotFound { .. } => VmError::UnknownFunction {
                module: module.to_string(),
                function: function.to_string(),
                arity,
            },
            other => VmError::CallError(other),
        })
    }

    /// Build the cross-module resolution table for the single-process
    /// [`Vm::call`] path.
    ///
    /// Maps each loaded module's name `AtomIndex` to an `Arc<DreamModule>`,
    /// matching the table the scheduler builds via `register_module` in
    /// [`Vm::run_scheduled`]. The `DreamModule` is stored by value in the
    /// registry, so each module is cloned into a fresh `Arc` here -- the same
    /// clone `run_scheduled` performs. Built lazily per `call` (no shared
    /// cached table), so the scheduler hot path is not touched.
    fn build_module_table(
        &self,
    ) -> std::sync::Arc<HashMap<AtomIndex, std::sync::Arc<dreamvm_ir::DreamModule>>> {
        let table: HashMap<AtomIndex, std::sync::Arc<dreamvm_ir::DreamModule>> = self
            .modules
            .by_name
            .iter()
            .map(|(name, (_, dream_mod))| (name.clone(), std::sync::Arc::new(dream_mod.clone())))
            .collect();
        std::sync::Arc::new(table)
    }

    /// Spawn an entry process and drive the multi-process scheduler to completion.
    ///
    /// Loads the named function as a process into the `dreamvm-sched` scheduler,
    /// drives all spawned processes (spawn/send/receive) until the pool drains,
    /// and returns the entry process's result (`X[0]` on normal return).
    ///
    /// Use this instead of [`Vm::call()`] when the function uses `spawn/3`,
    /// `send` (`!`), or `receive`. `Vm::call()` runs a single process without
    /// a scheduler and cannot service inter-process communication.
    ///
    /// v0.2 single-module limitation: all spawned processes must be in the same
    /// loaded module. Cross-module spawn (`spawn(OtherMod, F, A)` where
    /// `OtherMod != module`) is a v0.3 code-server concern.
    ///
    /// # Errors
    ///
    /// - [`VmError::UnknownModule`] -- no module with the given name loaded.
    /// - [`VmError::UnknownFunction`] -- module exists but no matching export.
    /// - [`VmError::CallError`] -- uncaught exception in the entry process.
    /// - [`VmError::SchedulerError`] -- pool drained without the entry process
    ///   returning (indicates a DREAM scheduler bug; fail-fast is correct here).
    pub fn run_scheduled(
        &self,
        module: &str,
        function: &str,
        args: &[Term],
    ) -> Result<Term, VmError> {
        // Enter the VM runtime handle so async BIFs (gen_tcp/ssl) invoked by
        // scheduled processes can resolve `Handle::current()` and `block_on`.
        // The scheduler drives processes synchronously on this (non-worker)
        // thread, so `block_on` is valid. The guard is held for the run.
        let _guard = self.runtime.handle().enter();

        // `module` and `function` are caller-supplied; a cap/length failure is
        // a typed error, never a VM panic (resilience.md `unwrap` discipline).
        let module_idx = self.atom_table.intern(module)?;

        let (_, dream_module) = self
            .modules
            .by_name
            .get(&module_idx)
            .ok_or_else(|| VmError::UnknownModule(module.to_string()))?;

        let function_idx = self.atom_table.intern(function)?;

        let arity = args.len() as u32;

        // Verify the function is exported before spawning.
        let found = dream_module
            .functions
            .iter()
            .any(|f| f.name == function_idx && f.arity == arity);
        if !found {
            return Err(VmError::UnknownFunction {
                module: module.to_string(),
                function: function.to_string(),
                arity,
            });
        }

        // Build a scheduler with a fresh atom table and merged BIF table.
        // `AtomIndex` equality is defined on the canonical atom string (not the
        // packed integer), so atom indices from `self.atom_table` (used in the
        // loaded `DreamModule`) compare correctly against atoms interned into the
        // scheduler's fresh table.
        let mut sched = dreamvm_sched::Scheduler::with_logging_backend(
            dreamvm_atom_table::AtomTable::default(),
            build_bif_table(),
            std::sync::Arc::clone(&self.logging_backend),
        );

        // Wire the code search path so the scheduler's D1b auto-load hook can
        // resolve cross-module calls at runtime.  When `configure_code_path` was
        // not called (the path is empty / default), auto-load falls back to the
        // already-registered modules only -- preserving the prior behaviour.
        //
        // Transfer the whole `CodePath`, not just its directory list: an embedded
        // OTP set (the in-memory stdlib blob registered as an embedded archive)
        // is the *byte source* for its virtual `<EMBEDDED_OTP_ROOT>/lib/*/ebin`
        // dirs. Copying only `get_path()` left those dirs on the scheduler with
        // no archive behind them, so callee auto-load found the virtual dir but
        // read `nofile` -- the embedded stdlib was unreachable from a scheduled
        // run (e.g. the `dreamvm run` result printer driving `io_lib:format`).
        if !self.code_path.is_empty() {
            *sched.code_path_mut() = self.code_path.clone();
        }

        // Register all loaded modules for cross-module dispatch (G1b).
        // This populates the module_table so CallExt/CallExtOnly can resolve
        // inter-module calls (e.g. gen_server -> gen -> proc_lib).
        for (_, dream_mod) in self.modules.by_name.values() {
            sched.register_module(std::sync::Arc::new(dream_mod.clone()));
        }

        // Initialize the OTP `logger` ETS table when `logger.beam` is loaded
        // but `logger_server` hasn't been started as a gen_server process.
        // This allows `proc_lib:crash_report` -> `logger:macro_log/4` ->
        // `logger.beam::log_allowed` -> `logger_config:get(Tid, primary)` to
        // succeed without a running `logger_server`. The initialisation is a
        // no-op when the table already exists (e.g., when the caller uses
        // `Vm` from a path that runs the OTP boot script -- logger_server
        // creates the table itself in that case). Required for the gen_server
        // / supervisor unit tests in `build_gen_server_vm` /
        // `build_supervisor_vm` (no boot script, no logger_server start) so
        // crash-report formatting on a child exit reaches a populated table
        // rather than badarg'ing on logger_config:get.
        sched.init_otp_logger_ets();

        let entry_pid = sched.spawn(
            dream_module.clone(),
            dreamvm_sched::EntryPoint {
                function: function_idx,
                args: args.to_vec(),
            },
            dreamvm_sched::SpawnOpts::default(),
        );

        sched.run_entry(&entry_pid).map_err(|e| match e {
            dreamvm_interp::InterpError::FunctionNotFound { .. } => VmError::UnknownFunction {
                module: module.to_string(),
                function: function.to_string(),
                arity,
            },
            dreamvm_interp::InterpError::Exception(_) => VmError::CallError(e),
            other => VmError::SchedulerError(other.to_string()),
        })
    }

    /// Build a scheduler seeded with this VM's boot state, ready to be driven
    /// PERSISTENTLY (v0.8 C3).
    ///
    /// The [`Vm::run_scheduled`] boot wiring WITHOUT the entry spawn / run: a
    /// fresh scheduler, this VM's code path (incl. the embedded-OTP byte source),
    /// every loaded module registered for cross-module dispatch, and the OTP
    /// logger ETS primed. The caller keeps the scheduler alive on a dedicated
    /// thread (a `run_one` + idle-park loop) and hands off a `Node` -- that
    /// persistent-boot wrapper lives in `dreamvm-host-runtime`
    /// (`SchedulerRuntime::spawn`, layer 8, where `Node` lives), since a `Node` cannot
    /// be named from this layer-7 crate. `&self` is untouched -- the scheduler is
    /// seeded from clones, so a `Vm` can still serve stateless [`Vm::call`] and
    /// can seed more than one persistent scheduler.
    ///
    /// The internal seam E7 (embedded mode) later promotes to `Dream::start`;
    /// `#[doc(hidden)]` because it is the mechanics, not the embedding API.
    #[doc(hidden)]
    pub fn build_persistent_scheduler(&self) -> dreamvm_sched::Scheduler {
        self.build_persistent_scheduler_with(None)
    }

    /// Build a persistent scheduler with an explicitly owned environment.
    #[doc(hidden)]
    pub fn build_persistent_scheduler_with_environment(
        &self,
        environment: std::sync::Arc<dreamvm_resources::env_store::EnvStore>,
    ) -> dreamvm_sched::Scheduler {
        self.build_persistent_scheduler_with(Some(environment))
    }

    fn build_persistent_scheduler_with(
        &self,
        environment: Option<std::sync::Arc<dreamvm_resources::env_store::EnvStore>>,
    ) -> dreamvm_sched::Scheduler {
        let mut sched = match environment {
            Some(environment) => dreamvm_sched::Scheduler::with_logging_backend_and_environment(
                dreamvm_atom_table::AtomTable::default(),
                build_bif_table(),
                std::sync::Arc::clone(&self.logging_backend),
                environment,
            ),
            None => dreamvm_sched::Scheduler::with_logging_backend(
                dreamvm_atom_table::AtomTable::default(),
                build_bif_table(),
                std::sync::Arc::clone(&self.logging_backend),
            ),
        };
        if !self.code_path.is_empty() {
            *sched.code_path_mut() = self.code_path.clone();
        }
        for (_, dream_mod) in self.modules.by_name.values() {
            sched.register_module(std::sync::Arc::new(dream_mod.clone()));
        }
        sched.init_otp_logger_ets();
        sched
    }
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Construction
    // -----------------------------------------------------------------------

    #[test]
    fn vm_new_returns_empty_vm() {
        let vm = Vm::new();
        // No modules loaded; any call should return UnknownModule.
        let err = vm
            .call("factorial", "fact", &[Term::from(0i64)])
            .unwrap_err();
        assert!(
            matches!(err, VmError::UnknownModule(_)),
            "expected UnknownModule before any load, got: {err:?}"
        );
    }

    /// The VM owns a live tokio runtime, and entering its handle (as the
    /// `call`/`run_scheduled` paths do) makes `Handle::current()` resolve on
    /// the executing thread without making that thread a runtime worker. This
    /// is the exact invariant the async `gen_tcp:*`/`ssl:*` BIFs rely on:
    /// `Handle::current().block_on(..)` is valid on a non-worker thread with
    /// an entered handle, and panics inside a worker task.
    #[test]
    fn vm_runtime_handle_resolves_when_entered() {
        let vm = Vm::new();
        // Before entering, this thread has no ambient runtime.
        assert!(tokio::runtime::Handle::try_current().is_err());

        let _guard = vm.runtime.handle().enter();
        let handle = tokio::runtime::Handle::try_current()
            .expect("entering the VM runtime handle must make Handle::current() resolve");

        // block_on is valid here: non-worker thread, entered handle. If the
        // entered thread were a worker task, this would panic.
        let sum = handle.block_on(async { 2 + 2 });
        assert_eq!(sum, 4);
    }

    #[test]
    fn vm_default_works() {
        let vm = Vm::default();
        let err = vm
            .call("factorial", "fact", &[Term::from(0i64)])
            .unwrap_err();
        assert!(matches!(err, VmError::UnknownModule(_)));
    }

    // -----------------------------------------------------------------------
    // Load
    // -----------------------------------------------------------------------

    #[test]
    fn load_factorial_beam_succeeds() {
        let mut vm = Vm::new();
        let path = dreamvm_test_fixtures::fixture_path("factorial");
        vm.load(&path).expect("factorial.beam must load cleanly");
    }

    #[test]
    fn load_nonexistent_beam_returns_load_error() {
        let mut vm = Vm::new();
        let err = vm.load("/tmp/does-not-exist-dream-test.beam").unwrap_err();
        assert!(
            matches!(err, VmError::LoadError(_)),
            "expected LoadError for nonexistent file, got: {err:?}"
        );
    }

    #[test]
    fn load_all_fixtures_succeed() {
        // Flat fixtures use fixture_path; OTP fixtures are loaded from bytes
        // (they share the same prefix-pathed include_bytes!).
        // OTP behaviour fixtures (otp/* names) use 30+ opcodes that are not
        // yet in dreamvm-ir; loading them via IR will fail. Those are covered
        // by separate parse-only tests below.
        let mut vm = Vm::new();
        for &name in &[
            "arith",
            "compare",
            "ets_basic_test",
            "exceptions",
            "factorial",
            "g1_app",
            "g1_counter",
            "g1_crasher",
            "g1_supervisor",
            "gc_stress",
            "guards",
            "ring",
        ] {
            let path = dreamvm_test_fixtures::fixture_path(name);
            vm.load(&path)
                .unwrap_or_else(|e| panic!("{name}.beam must load cleanly: {e}"));
        }
    }

    // -----------------------------------------------------------------------
    // Call: factorial correctness
    // -----------------------------------------------------------------------

    #[test]
    fn call_factorial_0_returns_1() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("factorial"))
            .unwrap();
        let result = vm
            .call("factorial", "fact", &[Term::from(0i64)])
            .expect("fact(0) must not error");
        assert_eq!(result, Term::from(1i64), "fact(0) must return 1");
    }

    #[test]
    fn call_factorial_20_returns_correct_value() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("factorial"))
            .unwrap();
        let result = vm
            .call("factorial", "fact", &[Term::from(20i64)])
            .expect("fact(20) must not error");
        assert_eq!(
            result,
            Term::from(2_432_902_008_176_640_000i64),
            "fact(20) must return 2_432_902_008_176_640_000"
        );
    }

    // -----------------------------------------------------------------------
    // Call: error paths
    // -----------------------------------------------------------------------

    #[test]
    fn call_unknown_module_returns_unknown_module_error() {
        let vm = Vm::new();
        let err = vm.call("nonexistent_module_xyz", "foo", &[]).unwrap_err();
        assert!(
            matches!(err, VmError::UnknownModule(_)),
            "expected UnknownModule, got: {err:?}"
        );
    }

    #[test]
    fn call_unknown_function_returns_unknown_function_error() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("factorial"))
            .unwrap();
        let err = vm
            .call("factorial", "nonexistent_fn_xyz", &[Term::from(1i64)])
            .unwrap_err();
        assert!(
            matches!(err, VmError::UnknownFunction { .. }),
            "expected UnknownFunction, got: {err:?}"
        );
    }

    #[test]
    fn call_wrong_arity_returns_unknown_function_error() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("factorial"))
            .unwrap();
        // fact/1 exists but fact/3 does not.
        let err = vm
            .call(
                "factorial",
                "fact",
                &[Term::from(1i64), Term::from(2i64), Term::from(3i64)],
            )
            .unwrap_err();
        assert!(
            matches!(err, VmError::UnknownFunction { arity: 3, .. }),
            "expected UnknownFunction with arity 3, got: {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Call: other fixtures
    // -----------------------------------------------------------------------

    #[test]
    fn call_arith_add_returns_correct_value() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("arith"))
            .unwrap();
        let result = vm
            .call("arith", "add", &[Term::from(3i64), Term::from(4i64)])
            .expect("arith:add/2 must not error");
        assert_eq!(result, Term::from(7i64), "add(3, 4) must return 7");
    }

    #[test]
    fn call_guards_is_int_returns_true_for_integer() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("guards"))
            .unwrap();
        let result = vm
            .call("guards", "is_int", &[Term::from(1i64)])
            .expect("guards:is_int/1 must not error");
        // Result should be the atom `true`.
        assert!(
            matches!(result.view(), ReprView::Atom(_)),
            "is_int(1) must return an atom"
        );
    }

    #[test]
    fn call_exceptions_raise_error_returns_call_error() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("exceptions"))
            .unwrap();
        let err = vm
            .call("exceptions", "raise_error", &[Term::from(1i64)])
            .unwrap_err();
        assert!(
            matches!(err, VmError::CallError(_)),
            "raise_error/1 must return CallError, got: {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Atom-table failure paths: user-supplied names that the table refuses
    // (cap exhaustion or the 255-byte BEAM limit) must surface as a typed
    // `VmError::AtomTableError`, never panic the VM. OTP fails the operation
    // and keeps running; resilience.md forbids `unwrap` on user input.
    //
    // An over-length name exercises the exact `intern` failure the cap path
    // hits, deterministically and cheaply (no need to fill a 1M-atom table).
    // -----------------------------------------------------------------------

    #[test]
    fn call_overlong_function_name_returns_atom_table_error() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("factorial"))
            .unwrap();
        // 256 chars exceeds BEAM's 255-byte atom limit; `intern` returns
        // Err(NameTooLong). Before the fix this `.expect()`'d and panicked.
        let overlong = "f".repeat(256);
        let err = vm
            .call("factorial", &overlong, &[Term::from(1i64)])
            .unwrap_err();
        assert!(
            matches!(err, VmError::AtomTableError(_)),
            "overlong function name must return AtomTableError, got: {err:?}"
        );
    }

    #[test]
    fn run_scheduled_overlong_function_name_returns_atom_table_error() {
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("ring"))
            .unwrap();
        let overlong = "f".repeat(256);
        let err = vm
            .run_scheduled("ring", &overlong, &[Term::from(1i64)])
            .unwrap_err();
        assert!(
            matches!(err, VmError::AtomTableError(_)),
            "overlong function name must return AtomTableError, got: {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Load idempotency: loading the same module twice replaces the entry.
    // -----------------------------------------------------------------------

    #[test]
    fn load_same_module_twice_replaces_silently() {
        let mut vm = Vm::new();
        let path = dreamvm_test_fixtures::fixture_path("factorial");
        vm.load(&path).unwrap();
        // Second load must not error.
        vm.load(&path).unwrap();
        // Calling must still work.
        let result = vm.call("factorial", "fact", &[Term::from(5i64)]).unwrap();
        assert_eq!(result, Term::from(120i64), "fact(5) must return 120");
    }

    // -----------------------------------------------------------------------
    // G1: OTP behaviour acceptance tests (v0.3 milestone criteria)
    //
    // C1 (gen_server): DEFERRED to v0.4.  gen_server.beam needs 31 opcodes
    //   not yet in dreamvm-interp (full list in docs/crates/dreamvm-interp.md
    //   "v0.4 opcode coverage" section).  What ships: g1_counter callback
    //   bodies verified directly (init/1, handle_call/3, etc.) -- callback-
    //   body verification, not the gen_server behaviour loop.
    //
    // C2 (supervisor restart): DEFERRED to v0.4 (same opcode gap as C1).
    //   What ships: g1_crasher and g1_supervisor load and lower to IR;
    //   callback bodies verified directly.
    //
    // C3 (distribution): DEFERRED to v0.4.  dreamvm-distribution +
    //   dreamvm-node ship the initiator client, dist handshake, and SEND-
    //   wakeup wiring.  Missing: a sibling-`erl`-spawn integration test
    //   that verifies round-trip message delivery end-to-end.
    //
    // C4 (crypto): PASS (B4 shipped; oracle in dreamvm-bif-crypto).
    //
    // C5 (jiffy): PASS (B5 shipped; oracle in dreamvm-bif-jiffy).
    //
    // C6 (application): DEFERRED to v0.4 (same opcode gap + ETS BIF surface).
    //   What ships: g1_app.beam loads and lowers to IR correctly.
    // -----------------------------------------------------------------------

    /// Build an atom term using the VM's own atom table.
    fn atom_term(vm: &Vm, name: &str) -> Term {
        let idx = vm.atom_table.intern(name).expect("atom table cap exceeded");
        Term::atom_indexed(idx)
    }

    // -----------------------------------------------------------------------
    // G1 fixture loading: verify all user-written callback modules parse and
    // lower to IR without error. This exercises the IR path for the callback
    // module opcodes (call_ext_only, func_info, gc_bif2, label, line, move,
    // put_tuple2, select_val, is_nil, test_heap), plus the new map literal
    // path in erly_etf_term_to_dream_term added in this G1 chunk.
    //
    // OTP citation: g1_counter.erl uses gen_server callbacks as defined in
    //   ~/github/erlang/otp/lib/stdlib/src/gen_server.erl (init/1,
    //   handle_call/3, handle_cast/2, terminate/2).
    // -----------------------------------------------------------------------

    #[test]
    fn g1_counter_loads_and_lowers_to_ir() {
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("g1_counter");
        vm.load_bytes(bytes)
            .expect("g1_counter.beam must parse and lower to IR without error");
    }

    #[test]
    fn g1_crasher_loads_and_lowers_to_ir() {
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("g1_crasher");
        vm.load_bytes(bytes)
            .expect("g1_crasher.beam must parse and lower to IR without error");
    }

    #[test]
    fn g1_supervisor_loads_and_lowers_to_ir() {
        // g1_supervisor.erl uses a map literal for SupFlags; this exercises
        // the Map literal path in erly_etf_term_to_dream_term added in G1.
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("g1_supervisor");
        vm.load_bytes(bytes)
            .expect("g1_supervisor.beam must parse and lower to IR without error");
    }

    #[test]
    fn g1_app_loads_and_lowers_to_ir() {
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("g1_app");
        vm.load_bytes(bytes)
            .expect("g1_app.beam must parse and lower to IR without error");
    }

    // -----------------------------------------------------------------------
    // C1 partial: g1_counter callback logic (direct invocation).
    //
    // The gen_server wrapper (gen_server:call, gen_server:start_link) is not
    // yet executable on DREAM's substrate (opcode gap). Instead, we verify
    // the callback functions individually, which is the unit-level behavioural
    // oracle: given the same inputs that gen_server.erl would supply, the
    // callback must return the expected shapes.
    //
    // OTP citation: gen_server.erl handle_msg/5 calls handle_call/3 with the
    //   raw Request, a {Pid, Tag} From tuple, and the current State. The
    //   callback must return {reply, Reply, NewState}.
    // -----------------------------------------------------------------------

    #[test]
    fn g1_counter_init_returns_ok_zero() {
        // C1 partial: init/1 called with [] must return {ok, 0}.
        // OTP: gen_server.erl init_it/6 calls Module:init(Args) and expects
        //   {ok, State} | {ok, State, ...} | {stop, Reason} | ignore.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .unwrap();

        let result = vm
            .call("g1_counter", "init", &[Term::nil()])
            .expect("g1_counter:init/1 must not error");

        // Expected: {ok, 0}
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(_)),
                    "first element of init/1 result must be an atom (ok)"
                );
                assert_eq!(
                    elems[1],
                    Term::from(0i64),
                    "second element of init/1 result must be 0 (initial state)"
                );
            }
            other => panic!("init/1 must return a 2-tuple, got: {:?}", other),
        }
    }

    #[test]
    fn g1_counter_handle_call_increment_returns_reply_ok_incremented() {
        // C1 partial: handle_call(increment, From, State) -> {reply, ok, State+1}.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .unwrap();

        let increment_atom = atom_term(&vm, "increment");
        let dummy_pid = Term::nil(); // simplified; From is ignored by the callback.
        let state = Term::from(5i64);

        let result = vm
            .call(
                "g1_counter",
                "handle_call",
                &[increment_atom, dummy_pid, state],
            )
            .expect("g1_counter:handle_call/3 must not error");

        // Expected: {reply, ok, 6}
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 3 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(_)),
                    "tag must be an atom (reply)"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Atom(_)),
                    "reply value must be an atom (ok)"
                );
                assert_eq!(elems[2], Term::from(6i64), "new state must be 6 (5+1)");
            }
            other => panic!(
                "handle_call(increment) must return a 3-tuple, got: {:?}",
                other
            ),
        }
    }

    #[test]
    fn g1_counter_handle_call_get_count_returns_reply_state_state() {
        // C1 partial: handle_call(get_count, From, State) -> {reply, State, State}.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .unwrap();

        let get_count_atom = atom_term(&vm, "get_count");
        let dummy_pid = Term::nil();
        let state = Term::from(42i64);

        let result = vm
            .call(
                "g1_counter",
                "handle_call",
                &[get_count_atom, dummy_pid, state],
            )
            .expect("g1_counter:handle_call(get_count) must not error");

        // Expected: {reply, 42, 42}
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 3 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(_)),
                    "tag must be an atom (reply)"
                );
                assert_eq!(elems[1], Term::from(42i64), "reply value must be 42");
                assert_eq!(elems[2], Term::from(42i64), "new state must be 42");
            }
            other => panic!(
                "handle_call(get_count, _, 42) must return a 3-tuple, got: {:?}",
                other
            ),
        }
    }

    #[test]
    fn g1_counter_handle_cast_noreply() {
        // C1 partial: handle_cast(_, State) -> {noreply, State}.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .unwrap();

        let some_msg = atom_term(&vm, "some_message");
        let state = Term::from(7i64);

        let result = vm
            .call("g1_counter", "handle_cast", &[some_msg, state])
            .expect("g1_counter:handle_cast/2 must not error");

        // Expected: {noreply, 7}
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(_)),
                    "tag must be an atom (noreply)"
                );
                assert_eq!(elems[1], Term::from(7i64), "state must be unchanged (7)");
            }
            other => panic!("handle_cast(_, 7) must return a 2-tuple, got: {:?}", other),
        }
    }

    #[test]
    fn g1_counter_terminate_returns_ok() {
        // C1 partial: terminate(Reason, State) -> ok.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .unwrap();

        let normal = atom_term(&vm, "normal");
        let state = Term::from(0i64);

        let result = vm
            .call("g1_counter", "terminate", &[normal, state])
            .expect("g1_counter:terminate/2 must not error");

        assert!(
            matches!(result.view(), ReprView::Atom(_)),
            "terminate/2 must return an atom (ok), got: {:?}",
            result
        );
    }

    // -----------------------------------------------------------------------
    // C2 partial: g1_crasher callback logic (direct invocation).
    //
    // OTP citation: supervisor.erl restart_child/2 restarts a child after
    //   an exit signal. The supervisor calls child_spec.start = {M, F, A}
    //   which eventually calls M:init/1 again.
    // -----------------------------------------------------------------------

    #[test]
    fn g1_crasher_init_returns_ok_alive() {
        // C2 partial: init/1 must return {ok, alive}.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_crasher"))
            .unwrap();

        let result = vm
            .call("g1_crasher", "init", &[Term::nil()])
            .expect("g1_crasher:init/1 must not error");

        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(_)),
                    "first element must be an atom (ok)"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Atom(_)),
                    "second element must be an atom (alive)"
                );
            }
            other => panic!("g1_crasher:init/1 must return a 2-tuple, got: {:?}", other),
        }
    }

    #[test]
    fn g1_crasher_ping_returns_pong() {
        // C2 partial: handle_call(ping, _, State) -> {reply, pong, State}.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_crasher"))
            .unwrap();

        let ping = atom_term(&vm, "ping");
        let dummy_from = Term::nil();
        let alive = atom_term(&vm, "alive");

        let result = vm
            .call("g1_crasher", "handle_call", &[ping, dummy_from, alive])
            .expect("g1_crasher:handle_call(ping) must not error");

        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 3 => {
                assert!(
                    matches!(elems[1].view(), ReprView::Atom(_)),
                    "reply must be an atom (pong)"
                );
            }
            other => panic!(
                "g1_crasher:handle_call(ping) must return a 3-tuple, got: {:?}",
                other
            ),
        }
    }

    // -----------------------------------------------------------------------
    // C6 partial: g1_app callback module surface.
    //
    // OTP citation: application.erl start/2 calls the application callback
    //   Module:start(Type, StartArgs) which must return {ok, Pid}.
    // -----------------------------------------------------------------------

    #[test]
    fn g1_app_start_callback_is_exported() {
        // C6 partial: g1_app:start/2 must exist in the loaded module.
        let bytes = dreamvm_test_fixtures::fixture_bytes("g1_app");
        let module_repr =
            dreamvm_loader::parse_beam(bytes).expect("g1_app.beam must parse without error");
        let exports: Vec<_> = module_repr
            .exports
            .iter()
            .filter(|e| e.name.as_str() == "start" && e.arity == 2)
            .collect();
        assert!(
            !exports.is_empty(),
            "g1_app must export start/2 (OTP application callback)"
        );
        let stop_exports: Vec<_> = module_repr
            .exports
            .iter()
            .filter(|e| e.name.as_str() == "stop" && e.arity == 1)
            .collect();
        assert!(
            !stop_exports.is_empty(),
            "g1_app must export stop/1 (OTP application callback)"
        );
    }

    // -----------------------------------------------------------------------
    // G1: OTP stdlib IR lowering (v0.4 G1 deliverable).
    //
    // All 6 core OTP behaviour modules (gen_server, gen, proc_lib, supervisor,
    // gen_statem, application) must lower to DREAM IR without error.  This
    // required adding the following opcode/literal support in this G1 chunk:
    //   - try_case_end (opcode 107), if_end (opcode 73)
    //   - has_map_fields (opcode 157), get_map_elements with register keys
    //   - DisasmOperand::String -> Repr::Binary literal
    //   - DisasmOperand::Lambda -> FunClosure literal
    //   - erly_etf::Term::Export + NewFun -> FunClosure literal
    //   - 15 stdlib BIFs: hd, tl, length, element, map_size, map_get,
    //     is_map_key, max, min, and, or, raise, node/1, get/1, put/2
    //
    // OTP citation: gen_server.erl, gen.erl, proc_lib.erl, supervisor.erl,
    //   gen_statem.erl, application.erl from ~/github/erlang/otp/lib/stdlib/.
    // -----------------------------------------------------------------------

    #[test]
    fn otp_gen_server_lowers_to_ir() {
        // G1 core: gen_server.beam must lower to DREAM IR without error.
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("gen_server")
            .expect("gen_server fixture must be registered");
        vm.load_bytes(bytes)
            .expect("otp/gen_server.beam must lower to IR without error");
    }

    #[test]
    fn otp_gen_lowers_to_ir() {
        // G1 core: gen.beam must lower to DREAM IR without error.
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("gen")
            .expect("gen fixture must be registered");
        vm.load_bytes(bytes)
            .expect("otp/gen.beam must lower to IR without error");
    }

    #[test]
    fn otp_proc_lib_lowers_to_ir() {
        // G1 core: proc_lib.beam must lower to DREAM IR without error.
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("proc_lib")
            .expect("proc_lib fixture must be registered");
        vm.load_bytes(bytes)
            .expect("otp/proc_lib.beam must lower to IR without error");
    }

    #[test]
    fn otp_supervisor_lowers_to_ir() {
        // G1 core: supervisor.beam must lower to DREAM IR without error.
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("supervisor")
            .expect("supervisor fixture must be registered");
        vm.load_bytes(bytes)
            .expect("otp/supervisor.beam must lower to IR without error");
    }

    #[test]
    fn otp_gen_statem_lowers_to_ir() {
        // G1 core: gen_statem.beam must lower to DREAM IR without error.
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("gen_statem")
            .expect("gen_statem fixture must be registered");
        vm.load_bytes(bytes)
            .expect("otp/gen_statem.beam must lower to IR without error");
    }

    #[test]
    fn otp_application_lowers_to_ir() {
        // G1 core: application.beam must lower to DREAM IR without error.
        let mut vm = Vm::new();
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("application")
            .expect("application fixture must be registered");
        vm.load_bytes(bytes)
            .expect("otp/application.beam must lower to IR without error");
    }

    // -----------------------------------------------------------------------
    // OTP fixture loading: verify all OTP .beam files parse without error.
    //
    // Note: some of the wider OTP modules (code, lists, maps, io, io_lib, etc.)
    // are not yet fully lowerable (pending additional opcode coverage); these
    // tests check parse-only (format validity) for the full 13-module set.
    // -----------------------------------------------------------------------

    #[test]
    fn otp_gen_server_beam_parses_as_valid_beam() {
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("gen_server")
            .expect("gen_server fixture must be registered");
        let module_repr = dreamvm_loader::parse_beam(bytes)
            .expect("otp/gen_server.beam must parse without error");
        assert_eq!(
            module_repr.name.as_str(),
            "gen_server",
            "module name must be gen_server"
        );
        assert!(
            !module_repr.functions.is_empty(),
            "gen_server.beam must have functions"
        );
    }

    #[test]
    fn otp_supervisor_beam_parses_as_valid_beam() {
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("supervisor")
            .expect("supervisor fixture must be registered");
        let module_repr = dreamvm_loader::parse_beam(bytes)
            .expect("otp/supervisor.beam must parse without error");
        assert_eq!(
            module_repr.name.as_str(),
            "supervisor",
            "module name must be supervisor"
        );
    }

    #[test]
    fn otp_all_behaviour_modules_parse_as_valid_beam() {
        // Verify all 13 OTP fixtures parse without format errors.
        for &name in dreamvm_test_fixtures::list_otp_fixtures() {
            let bytes = dreamvm_test_fixtures::otp_fixture_bytes(name)
                .unwrap_or_else(|| panic!("otp/{name} must be registered"));
            let module_repr = dreamvm_loader::parse_beam(bytes)
                .unwrap_or_else(|e| panic!("otp/{name}.beam must parse: {e}"));
            assert_eq!(
                module_repr.name.as_str(),
                name,
                "otp/{name}.beam module name must match"
            );
        }
    }

    #[test]
    fn otp_gen_server_exports_expected_callbacks() {
        // Verify that the gen_server module exports the entry points that
        // DREAM's user fixture modules depend on: start_link/3, call/2,
        // cast/2, stop/1.
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes("gen_server").unwrap();
        let module_repr = dreamvm_loader::parse_beam(bytes).unwrap();
        let exports: std::collections::HashSet<(&str, u32)> = module_repr
            .exports
            .iter()
            .map(|e| (e.name.as_str(), e.arity))
            .collect();
        for (f, a) in &[("start_link", 3u32), ("call", 2), ("cast", 2), ("stop", 1)] {
            assert!(
                exports.contains(&(*f, *a)),
                "gen_server must export {f}/{a}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // A5: BIF dispatch shim sweep -- merged table MFA resolution
    //
    // build_bif_table() merges erlang:*, lists:*, maps:*, crypto:*,
    // persistent_term:*, asn1rt_nif:*, and gen_tcp:*/inet:* into a single
    // BifTable. Each test here verifies that a representative MFA from each
    // wired crate resolves via the merged table.
    //
    // ETS BIFs (ets:*) are NOT in the pure BifTable; they route through
    // EtsBifTable in the interpreter's ProcessBifCtx fallback chain.
    // code:* BIFs are deferred pending CodeBifCtx design.
    // -----------------------------------------------------------------------

    #[test]
    fn merged_table_resolves_erlang_add() {
        // Baseline: the static erlang:+/2 must still be present after extending.
        let table = build_bif_table();
        assert!(
            table.lookup("erlang", "+", 2).is_some(),
            "erlang:+/2 must resolve in the merged BIF table"
        );
    }

    #[test]
    fn merged_table_resolves_lists_reverse() {
        // dreamvm-bif-lists wired via A5.
        let table = build_bif_table();
        assert!(
            table.lookup("lists", "reverse", 1).is_some(),
            "lists:reverse/1 must resolve in the merged BIF table"
        );
    }

    #[test]
    fn merged_table_resolves_maps_new() {
        // dreamvm-bif-maps wired via A5.
        let table = build_bif_table();
        assert!(
            table.lookup("maps", "new", 0).is_some(),
            "maps:new/0 must resolve in the merged BIF table"
        );
    }

    #[test]
    fn merged_table_resolves_crypto_hash() {
        // dreamvm-bif-crypto wired via A5.
        let table = build_bif_table();
        assert!(
            table.lookup("crypto", "hash", 2).is_some(),
            "crypto:hash/2 must resolve in the merged BIF table"
        );
    }

    #[test]
    fn merged_table_resolves_persistent_term_get() {
        // dreamvm-persistent-term wired via A5.
        let table = build_bif_table();
        assert!(
            table.lookup("persistent_term", "get", 1).is_some(),
            "persistent_term:get/1 must resolve in the merged BIF table"
        );
    }

    #[test]
    fn merged_table_resolves_asn1rt_nif_encode_per_complete() {
        // dreamvm-bif-asn1 wired via A5.
        let table = build_bif_table();
        assert!(
            table
                .lookup("asn1rt_nif", "encode_per_complete", 1)
                .is_some(),
            "asn1rt_nif:encode_per_complete/1 must resolve in the merged BIF table"
        );
    }

    #[test]
    fn merged_table_resolves_gen_tcp_listen() {
        // dreamvm-bif-inet wired via A5 (includes gen_tcp:*).
        let table = build_bif_table();
        assert!(
            table.lookup("gen_tcp", "listen", 2).is_some(),
            "gen_tcp:listen/2 must resolve in the merged BIF table"
        );
    }

    #[test]
    fn merged_table_does_not_resolve_ets_new() {
        // ets:new/2 is NOT in the pure BifTable; it routes via EtsBifTable.
        let table = build_bif_table();
        assert!(
            table.lookup("ets", "new", 2).is_none(),
            "ets:new/2 must NOT resolve in the pure BifTable (routes via EtsBifTable)"
        );
    }

    #[test]
    fn merged_table_resolves_ssl_listen() {
        // dreamvm-bif-ssl wired via A5 fix-pass.
        let table = build_bif_table();
        assert!(
            table.lookup("ssl", "listen", 2).is_some(),
            "ssl:listen/2 must resolve in the merged BIF table"
        );
    }

    #[test]
    fn merged_table_resolves_prim_file_read_file() {
        // dreamvm-bif-file wired at v0.5 Phase 1 (task #70). The boot-path
        // application:load/1 needs prim_file:read_file/1 reachable through
        // the canonical BIF builder, or `application_controller:prim_consult`
        // dies on undef before reading the first .app.
        let table = build_bif_table();
        assert!(
            table.lookup("prim_file", "read_file", 1).is_some(),
            "prim_file:read_file/1 must resolve in the merged BIF table"
        );
        assert!(
            table.lookup("erl_prim_loader", "read_file", 1).is_some(),
            "erl_prim_loader:read_file/1 must resolve in the merged BIF table"
        );
    }

    // -----------------------------------------------------------------------
    // Phase 1 DoD: prim_file:* + erl_prim_loader:read_file/1 reachable from
    // interpreted Erlang, returning OTP-shape reply terms against real
    // on-disk fixtures.
    //
    // The driver fixture `file_bif_test` calls each BIF directly and returns
    // the reply term verbatim, so the Rust side asserts on the actual
    // BEAM-level shape application_controller:prim_consult would see when it
    // does the `case erl_prim_loader:read_file(F) of {ok, B} -> ...` step.
    //
    // OTP citations:
    //   prim_file:read_file/1      -- erts/preloaded/src/prim_file.erl:564
    //   erl_prim_loader:read_file  -- erts/preloaded/src/erl_prim_loader.erl:298
    //   application_controller     -- lib/kernel/src/application_controller.erl:1533
    // -----------------------------------------------------------------------

    /// Stage a `.app` file under a fresh tempdir and return its path.
    fn write_demo_app_file(dir: &tempfile::TempDir) -> std::path::PathBuf {
        let path = dir.path().join("demo.app");
        std::fs::write(
            &path,
            b"{application, demo, [\
                {description, \"phase 1 file_bif_test fixture\"}, \
                {vsn, \"0.1.0\"}, \
                {modules, []}, \
                {applications, [kernel, stdlib]} \
              ]}.\n",
        )
        .expect("staging the demo .app file");
        path
    }

    /// Build a binary Term carrying a filesystem path.
    fn path_arg(p: &std::path::Path) -> Term {
        Term::binary(p.as_os_str().as_encoded_bytes().to_vec())
    }

    fn build_file_bif_vm() -> Vm {
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("file_bif_test"))
            .expect("file_bif_test.beam must load");
        vm
    }

    #[test]
    fn phase1_prim_file_read_file_returns_ok_binary_for_real_dot_app() {
        // The Phase 1 boot-path read: `prim_file:read_file/1` against a real
        // `.app` file on disk. Drives the equivalent of
        // `prim_consult/1`'s first step from interpreted Erlang and verifies
        // the reply term is `{ok, <binary containing 'application'>}`.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let app_path = write_demo_app_file(&dir);

        let vm = build_file_bif_vm();
        let result = vm
            .run_scheduled("file_bif_test", "read", &[path_arg(&app_path)])
            .expect("file_bif_test:read/1 must complete without error");

        // Expect `{ok, Bin}` where Bin includes "application" so we know the
        // BIF returned the actual file bytes (not a placeholder / empty
        // binary).
        let ReprView::Tuple(elems) = result.view() else {
            panic!("expected {{ok, Bin}} tuple, got {result:?}");
        };
        assert_eq!(elems.len(), 2);
        let ReprView::Atom(tag) = elems[0].view() else {
            panic!("expected `ok` atom tag, got {:?}", elems[0]);
        };
        assert_eq!(tag.atom().as_str(), "ok");
        let ReprView::Binary(bytes) = elems[1].view() else {
            panic!("expected binary payload, got {:?}", elems[1]);
        };
        assert!(
            std::str::from_utf8(bytes)
                .map(|s| s.contains("application") && s.contains("demo"))
                .unwrap_or(false),
            "binary should be the .app file contents, got {:?}",
            String::from_utf8_lossy(bytes)
        );
    }

    #[test]
    fn phase1_erl_prim_loader_read_file_collapses_failure_to_bare_error() {
        // Phase 1 DoD half 2: erl_prim_loader:read_file/1 is the actual
        // entry point application_controller:prim_consult calls. Its
        // gen_server contract is `{ok, Bin} | error` (no posix-tuple
        // shape); verify the bare-atom collapse holds end-to-end from
        // interpreted bytecode.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let missing = dir.path().join("no_such.app");

        let vm = build_file_bif_vm();
        let result = vm
            .run_scheduled("file_bif_test", "loader_read", &[path_arg(&missing)])
            .expect("file_bif_test:loader_read/1 must complete without error");

        let ReprView::Atom(tag) = result.view() else {
            panic!("expected bare `error` atom, got {result:?}");
        };
        assert_eq!(
            tag.atom().as_str(),
            "error",
            "erl_prim_loader:read_file/1 must collapse posix failure to bare `error`"
        );
    }

    #[test]
    fn phase1_erl_prim_loader_read_file_ok_path_returns_ok_binary() {
        // Counterpart to the bare-`error` test: the happy path must reach
        // `{ok, Bin}` so the tuple-matching arm in
        // application_controller:prim_consult/1 fires (which is what
        // makes application:load proceed beyond the read).
        let dir = tempfile::TempDir::new().expect("tempdir");
        let app_path = write_demo_app_file(&dir);

        let vm = build_file_bif_vm();
        let result = vm
            .run_scheduled("file_bif_test", "loader_read", &[path_arg(&app_path)])
            .expect("file_bif_test:loader_read/1 must complete without error");

        let ReprView::Tuple(elems) = result.view() else {
            panic!("expected {{ok, Bin}} tuple, got {result:?}");
        };
        assert_eq!(elems.len(), 2);
        let ReprView::Atom(tag) = elems[0].view() else {
            panic!("expected `ok` atom tag, got {:?}", elems[0]);
        };
        assert_eq!(tag.atom().as_str(), "ok");
        assert!(matches!(elems[1].view(), ReprView::Binary(_)));
    }

    // -----------------------------------------------------------------------
    // A5 fix-pass: EtsBifTable wired at Vm level
    //
    // Run ets_basic_test:run/0 via Vm::run_scheduled.  The fixture calls
    // ets:new/2, ets:insert/2, ets:lookup/2, ets:delete/1 from interpreted
    // bytecode. If EtsBifTable is wired correctly the result is Int(42).
    //
    // OTP citation: ets:new/2, ets:insert/2, ets:lookup/2 in
    //   erts/emulator/beam/erl_db.c (ets_new_2, ets_insert_2, ets_lookup_2).
    // -----------------------------------------------------------------------

    #[test]
    fn ets_basic_roundtrip_via_run_scheduled() {
        // A5 fix-pass (Fix 1): EtsBifTable must be wired at the Vm level so
        // interpreted bytecode can call ets:new, ets:insert, ets:lookup.
        //
        // ets_basic_test:run/0 does:
        //   Tid = ets:new(test_table, [set])
        //   ets:insert(Tid, {key, 42})
        //   [{key, Value}] = ets:lookup(Tid, key)
        //   ets:delete(Tid)
        //   Value   %% returns 42
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("ets_basic_test"))
            .expect("ets_basic_test.beam must load and lower to IR");

        let result = vm
            .run_scheduled("ets_basic_test", "run", &[])
            .expect("ets_basic_test:run/0 must complete without error");

        assert_eq!(
            result,
            Term::from(42i64),
            "ets_basic_test:run/0 must return 42 (the inserted value), got: {:?}",
            result
        );
    }

    // -----------------------------------------------------------------------
    // N5 (ADR 0013 section 3): magic-reference conformance
    //
    // ets:new/2 (unnamed) must return a reference tid (is_reference(T) =:= true).
    // ets:match_spec_compile/1 must return a reference (is_reference(MS) =:= true)
    // and ets:is_compiled_ms/1 must return true for the compiled form.
    // Both must still be usable for all the relevant ets:* operations.
    //
    // OTP source: `erts/emulator/beam/erl_db.c::make_tid` (tid as magic ref),
    // `erl_db.c::ets_match_spec_compile_1` (compiled MS as magic-binary ref).
    // OTP 29.0.1 verification:
    //   is_reference(ets:new(t, [])) =:= true
    //   is_reference(ets:match_spec_compile([{'_',[],[true]}])) =:= true
    //   ets:is_compiled_ms(ets:match_spec_compile([{'_',[],[true]}])) =:= true
    // -----------------------------------------------------------------------

    #[test]
    fn ets_magic_ref_n5_conformance() {
        // N5 (ADR 0013 section 3): unnamed tid is a reference; compiled
        // match-spec is a reference; both are operationally usable.
        //
        // The fixture `ets_magic_ref_test:run/0` asserts:
        //   true  = is_reference(Tid)          -- unnamed tid is a ref
        //   false = is_integer(Tid)             -- not an integer
        //   true  = is_reference(CompiledMS)    -- compiled MS is a ref
        //   true  = ets:is_compiled_ms(CompiledMS)
        //   false = ets:is_compiled_ms(raw_spec_list)
        //   [true,true,true] = ets:match_spec_run([1,2,3], CompiledMS)
        //   (plus insert/lookup/member/delete round-trips via the ref tid)
        // Returns `pass` on all assertions green; badmatch-crashes otherwise.
        //
        // Differential oracle: OTP 29.0.1 returns `pass` for the same source.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("ets_magic_ref_test"))
            .expect("ets_magic_ref_test.beam must load and lower to IR");

        let result = vm
            .run_scheduled("ets_magic_ref_test", "run", &[])
            .expect("ets_magic_ref_test:run/0 must complete without error");

        assert_eq!(
            result,
            atom_term(&vm, "pass"),
            "ets_magic_ref_test:run/0 must return `pass`, got: {:?}",
            result
        );
    }

    #[test]
    fn compiled_magic_ref_n5_conformance() {
        // N5 (ADR 0013 section 3): the compiled objects from re:compile/1 and
        // binary:compile_pattern/1 carry MAGIC references -- `is_reference/1`
        // true for the inner ref -- and still drive their consumer BIFs.
        //
        // The fixture `compiled_magic_ref_test:run/0` asserts (all probed
        // against OTP 29.0.1):
        //   re:compile(P)  -> {ok, {re_pattern, NSub, U, _, MagicRef}}
        //     false = is_reference(MP); true = is_reference(element(5, MP));
        //     re:run(Subj, MP) byte-matches OTP.
        //   binary:compile_pattern(B)   -> {bm, MagicRef}
        //   binary:compile_pattern([B]) -> {ac, MagicRef}
        //     true = is_reference(element(2, CP)); match/matches/split/replace
        //     all byte-match OTP.
        //   ets:match_spec_compile(MS) -> MagicRef (the ref itself)
        //     true = is_reference(MS); ets:match_spec_run byte-matches OTP.
        // Returns `pass` on all assertions green; badmatch-crashes otherwise.
        //
        // Before N5 these returned Resource terms (re/binary), so the inner
        // is_reference assertions and the OTP tuple shape both diverged.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "compiled_magic_ref_test",
        ))
        .expect("compiled_magic_ref_test.beam must load and lower to IR");

        let result = vm
            .run_scheduled("compiled_magic_ref_test", "run", &[])
            .expect("compiled_magic_ref_test:run/0 must complete without error");

        assert_eq!(
            result,
            atom_term(&vm, "pass"),
            "compiled_magic_ref_test:run/0 must return `pass`, got: {:?}",
            result
        );
    }

    // -----------------------------------------------------------------------
    // G1b: OTP behaviour end-to-end (gen_server start_link/call/cast/stop)
    //
    // These tests run the full gen_server lifecycle via `Vm::run_scheduled`.
    // `g1b_driver:run/0` is a committed `.beam` fixture that calls:
    //   1. g1_counter:start_link/0  -> {ok, Pid}
    //   2. g1_counter:get_count(Pid) -> 0
    //   3. g1_counter:increment(Pid) -> ok
    //   4. g1_counter:get_count(Pid) -> 1
    //   5. g1_counter:stop(Pid)      -> ok
    //   returns: pass
    //
    // All OTP behaviour modules (gen_server, gen, proc_lib) are loaded into
    // the VM before running, enabling cross-module CallExt dispatch.
    //
    // OTP citations:
    //   gen_server:start_link/3, gen_server:call/2, gen_server:stop/1
    //   gen.erl start/5, proc_lib:start_link/3, proc_lib:init_ack/2
    //   ~/github/erlang/otp/lib/stdlib/src/gen_server.erl
    //   ~/github/erlang/otp/lib/stdlib/src/gen.erl
    //   ~/github/erlang/otp/lib/stdlib/src/proc_lib.erl
    // -----------------------------------------------------------------------

    /// Load the full module set needed for gen_server end-to-end.
    ///
    /// Returns a Vm with g1b_driver, g1_counter, gen_server, gen, and proc_lib
    /// all loaded and cross-module-dispatch-registered.
    fn build_gen_server_vm() -> Vm {
        let mut vm = Vm::new();

        // Callback module and driver.
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1b_driver"))
            .expect("g1b_driver.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_counter"))
            .expect("g1_counter.beam must load");

        // OTP behaviour stack (gen_server -> gen -> proc_lib -> sys -> logger).
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("gen_server").unwrap())
            .expect("otp/gen_server.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("gen").unwrap())
            .expect("otp/gen.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("proc_lib").unwrap())
            .expect("otp/proc_lib.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("sys").unwrap())
            .expect("otp/sys.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("logger").unwrap())
            .expect("otp/logger.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("logger_config").unwrap())
            .expect("otp/logger_config.beam must load");
        // The logger dispatch chain (option-a): logger.beam -> logger_backend.beam
        // -> logger_filters.beam (for filter funs). These are autoloaded from the
        // code path in production; pre-load them here since the test VM has no code
        // path configured. error_logger.beam provides the legacy SASL report path.
        // `Vm::run_scheduled` calls `Scheduler::init_otp_logger_ets` to seed the
        // logger ETS table so `logger_config:get(Tid, primary)` succeeds even
        // without a live `logger_server` gen_server process.
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("logger_backend").unwrap())
            .expect("otp/logger_backend.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("logger_filters").unwrap())
            .expect("otp/logger_filters.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("error_logger").unwrap())
            .expect("otp/error_logger.beam must load");
        // maps.beam + lists.beam: gen_server + supervisor use the iterator
        // HO functions on both (maps:fold/3, maps:foreach/2, lists:foreach/2,
        // lists:foldl/3, etc.). All the iterator-shaped intercepts are now
        // dropped (the user-module body in each runs against either the
        // native erts_internal:map_next/3 for maps or just the obvious
        // cons-cell recursion for lists), and Fun calls go via regular
        // CallFun (no apply_fun barrier). Preload both so callers don't
        // trip autoload failures in this code-path-free test VM.
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("maps").unwrap())
            .expect("otp/maps.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("lists").unwrap())
            .expect("otp/lists.beam must load");

        vm
    }

    #[test]
    fn g1b_driver_loads_and_lowers_to_ir() {
        // Structural sanity: g1b_driver.beam must parse + lower to IR cleanly.
        // If this fails the whole G1b suite is moot.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1b_driver"))
            .expect("g1b_driver.beam must load and lower to IR");
    }

    /// Load the module set needed for the supervisor end-to-end test.
    ///
    /// Extends the gen_server VM with `supervisor` and the G1d driver
    /// + supervisor callback fixtures.
    fn build_supervisor_vm() -> Vm {
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1d_sup_driver"))
            .expect("g1d_sup_driver.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_supervisor_drv"))
            .expect("g1_supervisor_drv.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("supervisor").unwrap())
            .expect("otp/supervisor.beam must load");
        vm
    }

    /// Load the module set for the ADR 0015 C12 convergence proof.
    ///
    /// Extends [`build_supervisor_vm`] with the C12 driver, which reuses the
    /// already-loaded `g1_supervisor_drv` (one_for_one supervisor) +
    /// `g1_counter` (child gen_server) callbacks. No new callback modules: the
    /// C12 driver only adds the call-across-restart lifecycle.
    fn build_c12_supervisor_vm() -> Vm {
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "c12_sup_gen_server_driver",
        ))
        .expect("c12_sup_gen_server_driver.beam must load");
        vm
    }

    /// Smoke driver: just call `supervisor:start_link/2` and return `pass`.
    /// Used to isolate whether the supervisor reaches enter_loop, independent
    /// of which_children / restart machinery.
    fn build_supervisor_smoke_vm() -> Vm {
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1d_sup_smoke"))
            .expect("g1d_sup_smoke.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_supervisor_drv"))
            .expect("g1_supervisor_drv.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("supervisor").unwrap())
            .expect("otp/supervisor.beam must load");
        vm
    }

    #[test]
    fn g1d_supervisor_init_callback_returns_spec() {
        // Probe: invoke g1_supervisor_drv:init/1 directly, bypassing
        // supervisor/gen_server. Verifies the user's callback returns the
        // {ok, {SupFlags, ChildSpecs}} shape under DREAM (map literal,
        // tuple literal, atom literal).
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1_supervisor_drv"))
            .expect("g1_supervisor_drv.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1d_sup_probe"))
            .expect("g1d_sup_probe.beam must load");
        let result = vm
            .run_scheduled("g1d_sup_probe", "run", &[])
            .expect("g1d_sup_probe:run/0 must complete");
        if let ReprView::Atom(idx) = result.view() {
            assert_eq!(idx.atom().as_str(), "pass");
        } else {
            panic!("expected atom `pass`, got: {result:?}");
        }
    }

    #[test]
    fn g1d_supervisor_start_link_returns_ok() {
        let vm = build_supervisor_smoke_vm();
        let result = vm
            .run_scheduled("g1d_sup_smoke", "run", &[])
            .expect("g1d_sup_smoke:run/0 must complete");
        if let ReprView::Atom(idx) = result.view() {
            assert_eq!(idx.atom().as_str(), "pass");
        } else {
            panic!("expected atom `pass`, got: {result:?}");
        }
    }

    #[test]
    fn g1d_driver_loads_and_lowers_to_ir() {
        // Structural sanity: g1d_sup_driver.beam + g1_supervisor_drv.beam
        // must parse + lower to IR.
        let _vm = build_supervisor_vm();
    }

    #[test]
    fn g1d_gen_statem_loads_and_lowers_to_ir() {
        // Priority 2 (gen_statem) structural sanity: callback module loads
        // and lowers to IR alongside otp/gen_statem. Full state-transition
        // end-to-end depends on the same proc_lib spawn + cross-module
        // fun-from-BIF substrate as the supervisor smoke; that work is
        // routed to G1e (see commit message).
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g1d_statem"))
            .expect("g1d_statem.beam must load and lower to IR");
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("gen_statem").unwrap())
            .expect("otp/gen_statem.beam must load");
    }

    #[test]
    fn g1d_application_loads_and_lowers_to_ir() {
        // Priority 3 (application) structural sanity: the OTP application
        // module loads and lowers to IR. The application boot path runs via
        // the real OTP application_controller.beam in the interpreter (ADR 0012).
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("application").unwrap())
            .expect("otp/application.beam must load and lower to IR");
    }

    #[test]
    fn g1d_supervisor_restart_end_to_end() {
        // G1d DoD candidate:
        //   1. supervisor:start_link/2 -> {ok, SupPid}
        //   2. supervisor:which_children/1 -> [{counter, Pid1, worker, _}]
        //   3. exit(Pid1, kill)
        //   4. supervisor:which_children/1 -> [{counter, Pid2, worker, _}]
        //      where Pid2 =/= Pid1
        //   5. returns `pass`
        let vm = build_supervisor_vm();
        let result = vm
            .run_scheduled("g1d_sup_driver", "run", &[])
            .expect("g1d_sup_driver:run/0 must complete without error");

        assert!(
            matches!(result.view(), ReprView::Atom(_)),
            "g1d_sup_driver:run/0 must return an atom (`pass`), got: {result:?}",
        );
        if let ReprView::Atom(idx) = result.view() {
            let name = idx.atom().as_str();
            assert_eq!(
                name, "pass",
                "g1d_sup_driver:run/0 must return `pass`, got atom `{name}`"
            );
        }
    }

    #[test]
    fn c12_supervisor_gen_server_convergence_end_to_end() {
        // ADR 0015 C12 -- the convergence payoff, as a real-`.beam` differential
        // proof against OTP 29.0.1.
        //
        // C12's scope determination (docs/design/node-substrate-over-process-table.md):
        // `supervisor` and `gen_server` are pure-Erlang OTP *behaviours* that run
        // as loaded `.beam` on DREAM's interpreter (via spawn_link / monitor /
        // link / trap_exit BIFs), NOT erly `NodeSubstrate` service hosts. The
        // `NodeSubstrate` seam serves the Rust-native SERVICE hosts (file / code /
        // io / global / net_kernel / erpc); the convergence payoff is that DREAM
        // runs the OTP behaviours faithfully. This test is the proof of that
        // faithfulness for the deepest case: a supervisor supervising a child
        // gen_server through a full start / call / kill / restart / call cycle.
        //
        // Distinct from g1d_supervisor_restart_end_to_end (restart via pid
        // inequality only): this driver `gen_server:call`s the supervised child
        // BOTH before the kill (increment x2 -> get_count 2) AND after the restart
        // (get_count 0 = fresh init state -> increment -> get_count 1), proving the
        // restarted child is a working gen_server, not just a new pid.
        //
        // Differential anchor (ADR 0008): the identical scenario run on real OTP
        // 29.0.1 `erl` returns `pass` (after emitting the expected
        // child_terminated/killed SUPERVISOR REPORT). DREAM must match.
        let vm = build_c12_supervisor_vm();
        let result = vm
            .run_scheduled("c12_sup_gen_server_driver", "run", &[])
            .expect("c12_sup_gen_server_driver:run/0 must complete without error");

        if let ReprView::Atom(idx) = result.view() {
            let name = idx.atom().as_str();
            assert_eq!(
                name, "pass",
                "C12: supervisor + child gen_server call-across-restart must return \
                 `pass` (matching OTP 29.0.1), got atom `{name}`"
            );
        } else {
            panic!(
                "C12: c12_sup_gen_server_driver:run/0 must return the atom `pass`, \
                 got: {result:?}"
            );
        }
    }

    #[test]
    fn g1b_gen_server_full_lifecycle() {
        // C1 end-to-end (G1b DoD):
        //   start_link -> {ok, Pid}
        //   get_count  -> 0
        //   increment  -> ok
        //   get_count  -> 1
        //   stop       -> ok (gen_server exits normally)
        //   driver returns `pass`
        //
        // This test is the primary DoD gate for G1b. If it passes, the full
        // gen_server start_link/call/cast/stop cycle works end-to-end on DREAM.
        let vm = build_gen_server_vm();
        let result = vm
            .run_scheduled("g1b_driver", "run", &[])
            .expect("g1b_driver:run/0 must complete without error");

        assert!(
            matches!(result.view(), ReprView::Atom(_)),
            "g1b_driver:run/0 must return an atom (`pass`), got: {:?}",
            result
        );
        // Verify the atom string is actually "pass".
        if let ReprView::Atom(idx) = result.view() {
            let name = idx.atom().as_str();
            assert_eq!(
                name, "pass",
                "g1b_driver:run/0 must return `pass`, got atom `{name}`"
            );
        }
    }

    // -----------------------------------------------------------------------
    // G3: hot reload polish -- code_change/3 callback wiring.
    //
    // These tests verify the code_change/3 acceptance path:
    //   g3_code_change_test:run/0 exercises:
    //     gen_server:start_link/3
    //     sys:suspend/1         -- process must be suspended before change_code
    //     sys:change_code/4     -- triggers gen_server:system_code_change/4
    //                          -> Module:code_change/3 callback
    //     sys:resume/1          -- resumes after code change
    //     gen_server:call/2     -- verifies state was mutated by code_change/3
    //     gen_server:stop/1
    //
    // OTP citations:
    //   sys:change_code/4  -- lib/stdlib/src/sys.erl:change_code/4
    //   sys:suspend/1      -- lib/stdlib/src/sys.erl:suspend/1
    //   sys:resume/1       -- lib/stdlib/src/sys.erl:resume/1
    //   gen_server:system_code_change/4 -- lib/stdlib/src/gen_server.erl:2667
    //   sys:do_cmd/8 (suspended + change_code arm) -- lib/stdlib/src/sys.erl:948
    //   sys:do_change_code/5 -- lib/stdlib/src/sys.erl:1073
    //
    // Note on sys:change_code return value (OTP verified):
    //   do_change_code destructures system_code_change/4's {ok, NewMisc} as
    //   {Res=ok, NMisc=NewMisc}. handle_system_msg replies with Res=ok.
    //   sys:change_code/4 therefore returns ok on success.
    //
    // Note on sys:suspend requirement (OTP verified):
    //   sys:do_cmd only handles {change_code,...} when SysState =:= suspended.
    //   The fixture calls sys:suspend(Pid) first, then sys:change_code/4.
    // -----------------------------------------------------------------------

    #[test]
    fn g3_code_change_fixture_lowers_to_ir() {
        // Structural sanity: g3_code_change_test.beam must parse + lower
        // to DREAM IR without error. If this fails, the whole G3 suite is moot.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g3_code_change_test"))
            .expect("g3_code_change_test.beam must parse and lower to IR");
    }

    #[test]
    fn g3_code_change_full_lifecycle() {
        // G3 Item 2 DoD: code_change/3 callback chain works end-to-end.
        //
        // Loads the full OTP behaviour stack (same as G1b) plus
        // g3_code_change_test, then calls g3_code_change_test:run/0 via
        // run_scheduled. The driver exercises:
        //   1. gen_server:start_link -> {ok, Pid} (state = 1)
        //   2. gen_server:call(get) -> 1
        //   3. sys:suspend(Pid) -> ok
        //   4. sys:change_code(Pid, g3_code_change_test, undefined, double) -> ok
        //      (triggers code_change/3 which doubles state: 1 -> 2)
        //   5. sys:resume(Pid) -> ok
        //   6. gen_server:call(get) -> 2
        //   7. gen_server:stop -> ok
        //   returns: pass
        //
        // If this test fails with a specific error, the error message will
        // indicate which part of the chain is not yet implemented.
        // Prerequisites: G1b passes (gen_server lifecycle ok).
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g3_code_change_test"))
            .expect("g3_code_change_test.beam must load");

        let result = vm
            .run_scheduled("g3_code_change_test", "run", &[])
            .expect("g3_code_change_test:run/0 must complete without error");

        assert!(
            matches!(result.view(), ReprView::Atom(_)),
            "g3_code_change_test:run/0 must return an atom (`pass`), got: {:?}",
            result
        );
        if let ReprView::Atom(idx) = result.view() {
            let name = idx.atom().as_str();
            assert_eq!(
                name, "pass",
                "g3_code_change_test:run/0 must return `pass`, got atom `{name}`"
            );
        }
    }

    // -----------------------------------------------------------------------
    // C.3: code_change/3 failure paths.
    //
    // OTP defines three distinct error paths through the code_change/3 chain.
    // In all three cases sys:change_code/4 returns {error, ...} and the
    // gen_server stays alive with the OLD state.
    //
    // The chain (verified against OTP-28 source):
    //
    //   gen_server:system_code_change/4 (gen_server.erl:2667):
    //     case catch Mod:code_change(OldVsn, State, Extra) of
    //         {ok, NewState} -> {ok, [ServerData, NewState, Timer, Hib]};
    //         Else -> Else     %% error/exception caught by `catch`
    //     end.
    //
    //   sys:do_change_code/5 (sys.erl:1073):
    //     try Mod:system_code_change(Misc, ...) of
    //         {ok, _} = Res -> Res;
    //         Else -> {{error, Else}, Misc}  %% wraps once more
    //     catch ... (handles exception from system_code_change itself)
    //
    //   sys:do_cmd (sys.erl:948) returns {suspended, Res, Debug, OLD-Misc}.
    //   handle_system_msg replies Res to the caller and re-enters suspend_loop
    //   with the OLD Misc (state preserved).
    //
    // Error path 1 (g3_cc_error_test):
    //   code_change/3 returns {error, Reason}
    //   `catch` returns {error, Reason} unchanged as Else
    //   system_code_change returns {error, Reason}
    //   do_change_code wraps: {{error, {error, Reason}}, Misc}
    //   sys:change_code returns {error, {error, Reason}}
    //
    // Error path 2 (g3_cc_exception_test):
    //   code_change/3 raises error:badarg
    //   `catch` returns {'EXIT', {badarg, Stack}} as Else
    //   system_code_change returns {'EXIT', {badarg, Stack}}
    //   do_change_code wraps: {{error, {'EXIT', {badarg, Stack}}}, Misc}
    //   sys:change_code returns {error, {'EXIT', {badarg, _Stack}}}
    //
    // Error path 3 (g3_cc_undef_test):
    //   code_change/3 not exported; `catch` returns {'EXIT', {undef, Stack}}
    //   Same wrapping path as error path 2 with undef instead of badarg.
    //   sys:change_code returns {error, {'EXIT', {undef, _Stack}}}
    //
    // OTP citations:
    //   gen_server.erl:2668  -- `catch Mod:code_change(...)`
    //   sys.erl:1073         -- do_change_code/5 error wrapping
    //   sys.erl:948          -- do_cmd suspended + change_code arm
    //   sys.erl:833          -- handle_system_msg reply path
    // -----------------------------------------------------------------------

    #[test]
    fn c3_code_change_error_return() {
        // C.3 path 1: code_change/3 returns {error, Reason}.
        //
        // g3_cc_error_test:run/0 exercises:
        //   1. gen_server:start_link -> {ok, Pid}  (state = 10)
        //   2. gen_server:call(get) -> 10
        //   3. sys:suspend(Pid) -> ok
        //   4. sys:change_code(Pid, g3_cc_error_test, undefined, fail)
        //      -> code_change/3 returns {error, my_reason}
        //      -> sys:change_code returns {error, {error, my_reason}}
        //      -> pattern match on that shape in the fixture
        //   5. sys:resume(Pid) -> ok
        //   6. gen_server:call(get) -> 10  (OLD state preserved)
        //   7. gen_server:stop -> ok
        //   returns: pass
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g3_cc_error_test"))
            .expect("g3_cc_error_test.beam must load");

        let result = vm
            .run_scheduled("g3_cc_error_test", "run", &[])
            .expect("g3_cc_error_test:run/0 must complete without error");

        if let ReprView::Atom(idx) = result.view() {
            assert_eq!(
                idx.atom().as_str(),
                "pass",
                "g3_cc_error_test:run/0 must return `pass`"
            );
        } else {
            panic!(
                "g3_cc_error_test:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    #[test]
    fn c3_code_change_exception() {
        // C.3 path 2: code_change/3 raises error:badarg.
        //
        // g3_cc_exception_test:run/0 exercises:
        //   1. gen_server:start_link -> {ok, Pid}  (state = 10)
        //   2. gen_server:call(get) -> 10
        //   3. sys:suspend(Pid) -> ok
        //   4. sys:change_code(Pid, g3_cc_exception_test, undefined, crash)
        //      -> code_change/3 calls erlang:error(badarg)
        //      -> `catch` converts to {'EXIT', {badarg, Stack}}  (OTP shape)
        //      -> DREAM currently returns {'EXIT', badarg} (missing inner tuple)
        //      -> sys:change_code returns {error, {'EXIT', {badarg, _Stack}}}
        //      -> fixture matches {error, {'EXIT', {badarg, _}}}
        //   5. sys:resume(Pid) -> ok
        //   6. gen_server:call(get) -> 10  (OLD state preserved)
        //   7. gen_server:stop -> ok
        //   returns: pass
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g3_cc_exception_test"))
            .expect("g3_cc_exception_test.beam must load");

        let result = vm
            .run_scheduled("g3_cc_exception_test", "run", &[])
            .expect("g3_cc_exception_test:run/0 must complete without error");

        if let ReprView::Atom(idx) = result.view() {
            assert_eq!(
                idx.atom().as_str(),
                "pass",
                "g3_cc_exception_test:run/0 must return `pass`"
            );
        } else {
            panic!(
                "g3_cc_exception_test:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    #[test]
    fn c3_code_change_undef() {
        // C.3 path 3: code_change/3 not exported (undef).
        //
        // g3_cc_undef_test:run/0 exercises:
        //   1. gen_server:start_link -> {ok, Pid}  (state = 10)
        //   2. gen_server:call(get) -> 10
        //   3. sys:suspend(Pid) -> ok
        //   4. sys:change_code(Pid, g3_cc_undef_test, undefined, any_extra)
        //      -> code_change/3 not exported; `catch` returns {'EXIT', {undef, _}}
        //      -> DREAM currently returns {'EXIT', undef} (missing inner tuple)
        //      -> sys:change_code returns {error, {'EXIT', {undef, _Stack}}}
        //      -> fixture matches {error, {'EXIT', {undef, _}}}
        //   5. sys:resume(Pid) -> ok
        //   6. gen_server:call(get) -> 10  (OLD state preserved)
        //   7. gen_server:stop -> ok
        //   returns: pass
        //
        // OTP note: optional_callbacks lists code_change/3 in gen_server.erl:663.
        // When not implemented, `catch Mod:code_change(...)` yields
        // {'EXIT', {undef, [{Mod, code_change, [OldVsn, State, Extra], []}|...]}}
        // which propagates as {error, {'EXIT', {undef, _}}} to the caller.
        // The gen_server is NOT killed -- the error is returned, not raised.
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g3_cc_undef_test"))
            .expect("g3_cc_undef_test.beam must load");

        let result = vm
            .run_scheduled("g3_cc_undef_test", "run", &[])
            .expect("g3_cc_undef_test:run/0 must complete without error");

        if let ReprView::Atom(idx) = result.view() {
            assert_eq!(
                idx.atom().as_str(),
                "pass",
                "g3_cc_undef_test:run/0 must return `pass`"
            );
        } else {
            panic!(
                "g3_cc_undef_test:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    // -----------------------------------------------------------------------
    // G3b: gen_statem code_change/4 callback wiring.
    //
    // gen_statem uses arity 4 (not 3 like gen_server/gen_event):
    //   Module:code_change(OldVsn, OldState, OldData, Extra) -> {ok, NewState, NewData}
    //
    // gen_statem:system_code_change/4 (gen_statem.erl:3398) uses try...catch
    // (not `case catch` like gen_server) and expects a 3-tuple return.
    //
    // OTP citations:
    //   gen_statem:system_code_change/4 -- lib/stdlib/src/gen_statem.erl:3398
    //     try Module:code_change(OldVsn, State, Data, Extra)
    //     catch Result -> Result end
    //     -> {ok,NewState,NewData} -> update state_data field
    //   gen_statem -callback code_change/4 -- lib/stdlib/src/gen_statem.erl:1800
    //   sys:change_code/4 -- lib/stdlib/src/sys.erl:change_code/4
    //   sys:do_change_code/5 -- lib/stdlib/src/sys.erl:1073
    // -----------------------------------------------------------------------

    /// Load the module set needed for gen_statem end-to-end tests.
    ///
    /// Extends the gen_server VM (gen, proc_lib, sys, logger, lists, maps)
    /// with gen_statem.beam and the G3b fixture.
    fn build_gen_statem_vm() -> Vm {
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("gen_statem").unwrap())
            .expect("otp/gen_statem.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g3_statem_cc_test"))
            .expect("g3_statem_cc_test.beam must load");
        vm
    }

    #[test]
    fn g3b_statem_code_change_fixture_lowers_to_ir() {
        // Structural sanity: g3_statem_cc_test.beam must parse + lower to IR.
        // If this fails, the gen_statem code_change tests are moot.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g3_statem_cc_test"))
            .expect("g3_statem_cc_test.beam must parse and lower to IR");
    }

    #[test]
    fn g3b_statem_code_change_full_lifecycle() {
        // G3b DoD: gen_statem code_change/4 callback chain works end-to-end.
        //
        // g3_statem_cc_test:run/0 drives:
        //   1. gen_statem:start_link/3    -> {ok, Pid}  (state=off, data=0)
        //   2. sys:suspend(Pid)           -> ok
        //   3. sys:change_code(Pid, g3_statem_cc_test, 1, double) -> ok
        //      -> gen_statem:system_code_change/4
        //      -> Module:code_change(1, off, 0, double)
        //      -> {ok, off, 42}  (data changes 0->42)
        //   4. sys:resume(Pid)            -> ok
        //   5. gen_statem:call(get_data)  -> 42
        //   6. gen_statem:stop(Pid)       -> ok
        //   returns: pass
        //
        // The test pins the arity-4 contract and the 3-tuple return shape
        // that distinguish gen_statem from gen_server's arity-3 / 2-tuple.
        let vm = build_gen_statem_vm();
        let result = vm
            .run_scheduled("g3_statem_cc_test", "run", &[])
            .expect("g3_statem_cc_test:run/0 must complete without error");

        if let ReprView::Atom(idx) = result.view() {
            assert_eq!(
                idx.atom().as_str(),
                "pass",
                "g3_statem_cc_test:run/0 must return `pass`"
            );
        } else {
            panic!(
                "g3_statem_cc_test:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    // -----------------------------------------------------------------------
    // G6: gen_statem callback-mode + feature probes.
    //
    // Five probes cover the two callback modes and four advanced features:
    //
    //   handle_event_function mode  -- single handle_event/4 dispatcher with
    //     state as any term; contrasts with state_functions per-state callbacks.
    //   state_enter callbacks       -- [state_functions, state_enter] mode;
    //     enter event fires on every state entry including init.
    //   postpone action             -- deferred event retried when the next
    //     state is entered.
    //   next_event action           -- synthetic internal event injected before
    //     any queued external event.
    //   timeout actions             -- event_timeout (integer shorthand),
    //     state_timeout, generic_timeout; Time=0 fires immediately.
    //
    // Each probe exports run/0 -> pass, verified below.
    //
    // OTP citations:
    //   handle_event_function mode  -- gen_statem.erl:723
    //   state_enter flag            -- gen_statem.erl:728
    //   postpone action             -- gen_statem.erl:851
    //   next_event action           -- gen_statem.erl:1103
    //   timeout action shapes       -- gen_statem.erl:1180, 1188, 1196
    // -----------------------------------------------------------------------

    /// Build the shared VM for G6 gen_statem probes.
    ///
    /// The G6 probes depend on the full OTP gen_statem behaviour stack (gen,
    /// proc_lib, sys, logger, lists, maps, gen_statem) but do not need any
    /// G3b-specific fixture; each probe loads its own beam independently.
    fn build_g6_statem_vm(probe_name: &str) -> Vm {
        let mut vm = build_gen_server_vm();
        vm.load_bytes(dreamvm_test_fixtures::otp_fixture_bytes("gen_statem").unwrap())
            .expect("otp/gen_statem.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(probe_name))
            .unwrap_or_else(|_| panic!("{probe_name}.beam must load"));
        vm
    }

    /// Assert the `run/0` function of a named module returns atom `pass`.
    fn assert_probe_returns_pass(vm: &Vm, module: &str) {
        let result = vm
            .run_scheduled(module, "run", &[])
            .unwrap_or_else(|e| panic!("{module}:run/0 must complete without error: {e}"));
        if let ReprView::Atom(idx) = result.view() {
            assert_eq!(
                idx.atom().as_str(),
                "pass",
                "{module}:run/0 must return `pass`"
            );
        } else {
            panic!("{module}:run/0 must return atom `pass`, got: {:?}", result);
        }
    }

    #[test]
    fn g6_statem_hef_fixture_lowers_to_ir() {
        // Structural sanity: g6_statem_hef.beam must parse + lower to IR.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g6_statem_hef"))
            .expect("g6_statem_hef.beam must parse and lower to IR");
    }

    #[test]
    fn g6_statem_hef_handle_event_function_mode() {
        // G6: handle_event_function callback mode.
        //
        // Verifies the handle_event_function mode where a single handle_event/4
        // dispatcher receives all events with state as the third argument.
        //
        // g6_statem_hef:run/0 drives:
        //   1. gen_statem:start_link/3 -> {ok, Pid}  (state=off, data=0)
        //   2. call(get_state) -> off
        //   3. cast(toggle)    -> on, data=1
        //   4. call(get_state) -> on
        //   5. call(get_count) -> 1
        //   6. cast(toggle)    -> off, data=2
        //   7. call(get_count) -> 2
        //   8. stop -> ok
        //   returns: pass
        //
        // OTP: gen_statem.erl:723 -- callback_mode() -> handle_event_function.
        let vm = build_g6_statem_vm("g6_statem_hef");
        assert_probe_returns_pass(&vm, "g6_statem_hef");
    }

    #[test]
    fn g6_statem_state_enter_fixture_lowers_to_ir() {
        // Structural sanity: g6_statem_state_enter.beam must parse + lower to IR.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g6_statem_state_enter",
        ))
        .expect("g6_statem_state_enter.beam must parse and lower to IR");
    }

    #[test]
    fn g6_statem_state_enter_callbacks_fire_on_entry() {
        // G6: state_enter callbacks.
        //
        // Verifies that state enter calls fire when entering each state,
        // including the initial state from init.
        //
        // g6_statem_state_enter:run/0 drives:
        //   1. start_link -> {ok, Pid}  (state=idle, enter fires -> enters=1)
        //   2. call(get_enters) -> 1
        //   3. call(go) -> ok  (idle -> active; enter fires -> enters=2)
        //   4. call(get_enters) -> 2
        //   5. stop -> ok
        //   returns: pass
        //
        // OTP: gen_statem.erl:728 -- [state_functions, state_enter] callback mode.
        let vm = build_g6_statem_vm("g6_statem_state_enter");
        assert_probe_returns_pass(&vm, "g6_statem_state_enter");
    }

    #[test]
    fn g6_statem_postpone_fixture_lowers_to_ir() {
        // Structural sanity: g6_statem_postpone.beam must parse + lower to IR.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g6_statem_postpone"))
            .expect("g6_statem_postpone.beam must parse and lower to IR");
    }

    #[test]
    fn g6_statem_postpone_retried_on_state_transition() {
        // G6: postpone action.
        //
        // Verifies that a postponed event is retried when the next state is
        // entered. The probe sends `process` in `collecting` (postponed), then
        // `done` (transitions to `ready`); gen_statem retries `process` in
        // `ready`, incrementing the counter.
        //
        // g6_statem_postpone:run/0 drives:
        //   1. start_link -> {ok, Pid}  (state=collecting, data=0)
        //   2. cast(process)   -- postponed in collecting
        //   3. cast(done)      -- collecting -> ready; postponed `process` retried
        //   4. call(get_count) -> 1
        //   5. stop -> ok
        //   returns: pass
        //
        // OTP: gen_statem.erl:851 -- postpone action atom.
        let vm = build_g6_statem_vm("g6_statem_postpone");
        assert_probe_returns_pass(&vm, "g6_statem_postpone");
    }

    #[test]
    fn g6_statem_next_event_fixture_lowers_to_ir() {
        // Structural sanity: g6_statem_next_event.beam must parse + lower to IR.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g6_statem_next_event"))
            .expect("g6_statem_next_event.beam must parse and lower to IR");
    }

    #[test]
    fn g6_statem_next_event_internal_event_injected() {
        // G6: next_event action (synthetic internal events).
        //
        // Verifies that a {next_event, internal, Content} action injects a
        // synthetic internal event processed before any queued external event.
        //
        // g6_statem_next_event:run/0 drives:
        //   1. start_link -> {ok, Pid}  (state=init_state, data=0)
        //   2. cast(start)
        //      -> {next_event, internal, bootstrap} injected
        //      -> init_state(internal, bootstrap, Data) fires
        //      -> {next_state, running, 1}
        //   3. call(get_count) -> 1
        //   4. call(get_state_name) -> running
        //   5. stop -> ok
        //   returns: pass
        //
        // OTP: gen_statem.erl:1103 -- {next_event, EventType, EventContent}.
        let vm = build_g6_statem_vm("g6_statem_next_event");
        assert_probe_returns_pass(&vm, "g6_statem_next_event");
    }

    #[test]
    fn g6_statem_timeouts_fixture_lowers_to_ir() {
        // Structural sanity: g6_statem_timeouts.beam must parse + lower to IR.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g6_statem_timeouts"))
            .expect("g6_statem_timeouts.beam must parse and lower to IR");
    }

    #[test]
    fn g6_statem_timeouts_all_three_fire() {
        // G6: event_timeout, state_timeout, generic_timeout.
        //
        // Verifies that all three timeout action types fire correctly with
        // Time=0 (enqueued immediately, deterministic, no real timer wait).
        //
        // g6_statem_timeouts:run/0 drives three sub-probes:
        //   test_event_timeout():   arm via integer 0 shorthand -> `timeout` fires
        //   test_state_timeout():   arm via {state_timeout, 0, fired} -> fires
        //   test_generic_timeout(): arm via {{timeout, my_timer}, 0, fired} -> fires
        //   Each sub-probe: start -> arm -> call(get_count) -> 1 -> stop.
        //   run/0 returns: pass
        //
        // OTP: gen_statem.erl:1180 (event_timeout shorthand),
        //      gen_statem.erl:1196 (state_timeout action),
        //      gen_statem.erl:1188 (generic_timeout action).
        let vm = build_g6_statem_vm("g6_statem_timeouts");
        assert_probe_returns_pass(&vm, "g6_statem_timeouts");
    }

    // -----------------------------------------------------------------------
    // G6 advanced gen_statem semantics: differential sweep vs OTP 29.0.1.
    //
    // gen_statem runs as real OTP stdlib bytecode on DREAM, so any divergence
    // in these probes routes into the underlying DREAM BIFs (timer start /
    // cancel, message ordering, selective receive) -- NOT gen_statem.beam.
    // Each probe self-asserts the exact OTP-29 callback / timeout trace inside
    // its run/0 and returns `pass` only when the order matches; the trace is
    // pinned in each fixture's source header from an escript oracle.
    // -----------------------------------------------------------------------

    #[test]
    fn g6_statem_adv_postpone_order_fifo_before_later_events() {
        // Two events postponed in s1 are re-delivered FIFO (a then b) on
        // entering s2, ahead of an event `c` queued after the transition.
        // OTP-29: [{s1_recv,a},{s1_recv,b},{s2_recv,a},{s2_recv,b},{s2_recv,c}].
        let vm = build_g6_statem_vm("g6_statem_adv_postpone_order");
        assert_probe_returns_pass(&vm, "g6_statem_adv_postpone_order");
    }

    #[test]
    fn g6_statem_adv_state_timeout_lifecycle() {
        // state_timeout against the real timer wheel: survives an unrelated
        // keep_state event, honours {state_timeout, cancel}, and honours
        // {state_timeout, update, NewContent} (content swap, deadline kept).
        let vm = build_g6_statem_vm("g6_statem_adv_state_timeout");
        assert_probe_returns_pass(&vm, "g6_statem_adv_state_timeout");
    }

    #[test]
    fn g6_statem_adv_event_timeout_cancelled_by_event() {
        // An event_timeout armed for 40ms is cancelled by a poke at ~10ms and
        // never fires -- the cancel-on-any-event contrast vs state_timeout.
        // OTP-29: [poke].
        let vm = build_g6_statem_vm("g6_statem_adv_event_timeout");
        assert_probe_returns_pass(&vm, "g6_statem_adv_event_timeout");
    }

    #[test]
    fn g6_statem_adv_named_timeouts_independent_deadline_order() {
        // Two named timeouts t1=50 / t2=20 are independent and fire in deadline
        // order. OTP-29: [{named_fired,t2,t2c},{named_fired,t1,t1c}].
        let vm = build_g6_statem_vm("g6_statem_adv_named_timeouts");
        assert_probe_returns_pass(&vm, "g6_statem_adv_named_timeouts");
    }

    #[test]
    fn g6_statem_adv_next_event_order() {
        // Injected internals [a,b] process in list order after the already
        // queued external event. OTP-29:
        // [{ext_recv,ext},{internal_recv,a},{internal_recv,b}].
        let vm = build_g6_statem_vm("g6_statem_adv_next_event_order");
        assert_probe_returns_pass(&vm, "g6_statem_adv_next_event_order");
    }

    #[test]
    fn g6_statem_adv_state_enter_only_on_change() {
        // enter fires on init + state change only, not on keep_state. OTP-29:
        // [{enter,s1},{handled,s1,keep},{enter,s2},{handled,s2,keep}].
        let vm = build_g6_statem_vm("g6_statem_adv_state_enter");
        assert_probe_returns_pass(&vm, "g6_statem_adv_state_enter");
    }

    #[test]
    fn g6_statem_adv_repeat_state_reenters() {
        // repeat_state re-fires the enter callback. OTP-29:
        // [{enter,s1},{handled,s1,repeat},{enter,s1}].
        let vm = build_g6_statem_vm("g6_statem_adv_repeat_state");
        assert_probe_returns_pass(&vm, "g6_statem_adv_repeat_state");
    }

    #[test]
    fn g6_statem_adv_stop_and_reply_replies_then_terminates() {
        // {stop_and_reply, normal, [{reply, From, stopping}], Data} answers the
        // pending call AND terminates the state machine: the caller gets
        // `stopping`, terminate/3 runs with `normal`, and the server is gone.
        // OTP-29: Reply=stopping, terminate trace=[{terminate,normal}],
        // is_process_alive=false.
        let vm = build_g6_statem_vm("g6_statem_adv_stop_and_reply");
        assert_probe_returns_pass(&vm, "g6_statem_adv_stop_and_reply");
    }

    #[test]
    fn g6_statem_adv_enter_loop_anon_and_named() {
        // gen_statem:enter_loop/4,5 turns a proc_lib process into a live state
        // machine with NO init/1 call -- anonymous (enter_loop/4) and
        // {local, Name}-registered (enter_loop/5). Both answer
        // gen_statem:call(_, where) -> st_a. OTP-29: both legs return st_a.
        let vm = build_g6_statem_vm("g6_statem_adv_enter_loop");
        assert_probe_returns_pass(&vm, "g6_statem_adv_enter_loop");
    }

    #[test]
    fn g6_statem_adv_format_status_redacts_secret() {
        // Map-form format_status/1 scrubs a secret from the Data section of
        // sys:get_status/1: the report shows the 'GONE' marker, never the live
        // "TOPSECRET" value. OTP-29: status contains "GONE", not "TOPSECRET".
        let vm = build_g6_statem_vm("g6_statem_adv_format_status");
        assert_probe_returns_pass(&vm, "g6_statem_adv_format_status");
    }

    #[test]
    fn phx_channel_stress_composed_event_sequence_matches_otp() {
        // Phoenix-Channel-like gen_statem driven through ONE interleaved event
        // sequence that COMPOSES the advanced features (vs the single-feature
        // adv_* sweep): postponed pushes AND postponed await CALLS in handshake,
        // a handshake->joined transition carrying {next_event, internal, flush},
        // a state_enter that arms a generic {timeout, heartbeat}, and replies
        // delivered from a DIFFERENT state than the call was received in.
        //
        // The interaction ordering under test, on entering `joined`:
        //   state_enter callback -> transition next_event (flush) ->
        //   postponed events re-delivered FIFO (early1, await, await, early2) ->
        //   later, the heartbeat generic-timeout fires.
        //
        // The probe self-asserts the OTP-29.0.1 ground-truth trace inside
        // run/0 and returns `pass` only when DREAM's callback / transition /
        // timeout order matches byte-for-byte. gen_statem runs as OTP stdlib
        // bytecode, so a divergence here is a DREAM timer / message-ordering /
        // selective-receive BIF bug, not a gen_statem bug.
        let vm = build_g6_statem_vm("phx_channel_stress");
        assert_probe_returns_pass(&vm, "phx_channel_stress");
    }

    #[test]
    fn statem_hibernate_slots_multitimeout_and_hibernate_wakeup_match_otp() {
        // Same-slot multi-timeout ordering + hibernate-then-timeout, the two
        // surfaces flagged as the likeliest DREAM BIF interaction bugs.
        //
        // In one state, `arm` queues an immediate {next_event, internal, ne}
        // plus THREE distinct zero-deadline generic timeouts {timeout,t1|t2|t3}.
        // OTP fires the next_event first (front-inserted), then the three
        // zero-deadline timeouts in SET order t1, t2, t3 -- a same-slot ordering
        // a naive timer wheel could shuffle. Then `hib` arms a real-deadline
        // {timeout, late} (30ms) and returns `hibernate`; the process hibernates
        // and the late timeout must still wake it and fire (the just-landed
        // monitor/hibernate interaction on DREAM's timer path).
        //
        // OTP-29: [armed, {internal,ne}, {tmo,t1,t1c}, {tmo,t2,t2c},
        //          {tmo,t3,t3c}, hibernating, {tmo,late,latec}].
        let vm = build_g6_statem_vm("statem_hibernate_slots");
        assert_probe_returns_pass(&vm, "statem_hibernate_slots");
    }

    #[test]
    fn hibernate_reclaims_the_heap_and_never_wedges_on_a_queued_message() {
        // The two duties `erts_hibernate` (`beam_common.c:1568`) owes the caller,
        // for BOTH spellings -- `erlang:hibernate/3` (the BIF) and
        // `erlang:hibernate/0` (the OTP-28+ `i_hibernate` instruction, which
        // calls the very same `erts_hibernate`):
        //
        //   1. THE SHRINK -- the full-sweep through
        //      `erts_garbage_collect_hibernate` (`erl_gc.c:973`). DREAM's
        //      `hibernate/0` did not do it AT ALL, so an idle process reclaimed
        //      nothing. This is not a nicety: OTP 29's `gen_server:loop_hibernate`
        //      (`gen_server.erl:2337`) calls `erlang:hibernate/0`, so EVERY idle
        //      `{noreply, State, hibernate}` server -- every Phoenix channel,
        //      every idle LiveView -- held its whole working set forever.
        //
        //   2. THE NON-EMPTY-MAILBOX GUARD -- OTP shrinks only
        //      `if (!erts_proc_sig_fetch(c_p))` and otherwise stays runnable.
        //      DREAM parked unconditionally, and a park with a message ALREADY
        //      in the mailbox is a permanent wedge (the send that would have
        //      woken it has already happened). Both arities hung; both now
        //      resume.
        //
        // The fixture self-asserts against OTP 29.0.1 (verified green there) and
        // is deliberately OTP-module-free, so it runs on a bare VM.
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("hibernate_reclaim"))
            .expect("hibernate_reclaim.beam must load");
        let result = vm
            .run_scheduled("hibernate_reclaim", "probe", &[])
            .expect("hibernate_reclaim:probe/0 must complete without error");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "hibernate_reclaim:probe/0 must return `ok` (it returns `ok` only if the \
             shrink AND the non-empty-mailbox guard hold for hibernate/0 AND /3); got {result:?}"
        );
    }

    #[test]
    fn statem_call_timeout_async_call_timeout_and_req_resp_match_otp() {
        // call-timeout-mid-processing + the async request/response surface.
        //
        // A gen_statem:call(_, ping, 20) is issued while the server is parked in
        // a 100ms busy sleep; the 20ms caller timeout expires first, so the
        // caller gets exit:{timeout,_} and the server's LATE reply is dropped
        // via the deactivated alias-ref -- the caller mailbox must stay clean
        // (the monitor / alias / selective-receive path). Then send_request /
        // receive_response / check_response drive the async req-resp surface;
        // check_response on an unrelated message must return no_reply.
        //
        // OTP-29: [{call_timeout,{caught_exit,timeout}}, {mailbox,clean},
        //          {async_resp,{reply,{echoed,hello}}},
        //          {check_nomatch,consumed_unrelated},
        //          {async_resp2,{reply,{echoed,world}}}].
        let vm = build_g6_statem_vm("statem_call_timeout_async");
        assert_probe_returns_pass(&vm, "statem_call_timeout_async");
    }

    #[test]
    fn statem_state_timeout_postpone_survives_and_reorders_across_repeat_state() {
        // A state_timeout that fires WHILE events sit postponed, then those
        // events re-deliver across a repeat_state re-entry.
        //
        // On entering `waiting` a {state_timeout, 30, deadline} is armed; two
        // `{ev,_}` casts are postponed (keep_state, NOT a state change), so the
        // deadline SURVIVES the postpones and fires. The timeout drives
        // waiting -> active; the postponed `a` re-delivers and returns
        // repeat_state (re-firing enter), then `b` re-delivers after the
        // re-entry -- pinning the postpone-queue-across-repeat_state ordering.
        //
        // OTP-29: [{enter,waiting}, {wait_postpone,a}, {wait_postpone,b},
        //          deadline_fired, {enter,active},
        //          {active,a}, {enter,active}, {active,b}].
        let vm = build_g6_statem_vm("statem_state_timeout_postpone");
        assert_probe_returns_pass(&vm, "statem_state_timeout_postpone");
    }

    // -----------------------------------------------------------------------
    // A.4: receive-after timeout fires through the idle scheduler.
    //
    // `wait_timeout_test:block/0` enters `receive _Any -> got_message after 10
    // -> timed_out` with NO message ever sent. The process parks; the scheduler
    // run queue empties; the A4 idle-park loop sleeps until the receive-after
    // timer's deadline, then `expire_timers` resumes the process at the `after`
    // clause. The result must be `timed_out` -- if the timer never fired, the
    // scheduler would return `Drained` (a scheduler-invariant error from
    // `run_entry`) or hang.
    //
    // OTP: `receive ... after T` arms a proc timer (`wait.src`,
    // `emu/msg_instrs.tab`); the timer service resumes the process at the
    // `timeout` opcode (`erl_time_sup.c` / `time.c` `bump_timer`).
    // -----------------------------------------------------------------------
    #[test]
    fn a4_receive_after_timeout_fires_on_idle_scheduler() {
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("wait_timeout_test"))
            .expect("wait_timeout_test.beam must load");

        let result = vm
            .run_scheduled("wait_timeout_test", "block", &[])
            .expect("wait_timeout_test:block/0 must complete (timer must fire)");

        match result.view() {
            ReprView::Atom(idx) => assert_eq!(
                idx.atom().as_str(),
                "timed_out",
                "block/0 must take the `after` clause when no message arrives"
            ),
            other => panic!("block/0 must return atom `timed_out`, got: {other:?}"),
        }
    }

    // A.4: the message-present arm of `wait_timeout` still fires immediately.
    //
    // `wait_timeout_test:poll/0` sends `hello` to self before the receive, so
    // `wait_timeout` finds a message and matches it without arming a timer. The
    // result must be `got_hello` -- proving the new timer-arming path does not
    // regress the message-already-present case.
    #[test]
    fn a4_receive_after_message_present_takes_match_arm() {
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("wait_timeout_test"))
            .expect("wait_timeout_test.beam must load");

        let result = vm
            .run_scheduled("wait_timeout_test", "poll", &[])
            .expect("wait_timeout_test:poll/0 must complete");

        match result.view() {
            ReprView::Atom(idx) => assert_eq!(
                idx.atom().as_str(),
                "got_hello",
                "poll/0 must match the message before the timeout"
            ),
            other => panic!("poll/0 must return atom `got_hello`, got: {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // C.4: supervisor max_restarts exceeded.
    //
    // OTP supervisor.erl:add_restart/1: with intensity=MaxR, period=MaxT,
    // when more than MaxR restarts occur within MaxT seconds the supervisor
    // terminates all child processes and then itself with reason `shutdown`.
    //
    // Relevant source path (supervisor.erl):
    //   restart/2 calls add_restart(State)
    //   add_restart returns {terminate, NState} when intensity exceeded
    //   restart/2 returns {shutdown, del_child(Child, NState)}
    //   supervisor loop terminates the supervisor process with reason `shutdown`
    //
    // The g4_max_restart_driver fixture:
    //   1. Start g4_max_restart_sup (one_for_one, intensity=2, period=5).
    //   2. erlang:monitor(process, SupPid).
    //   3. Kill child 1 -> supervisor restarts it (restart count = 1).
    //      Wait for child 2 to appear (yield-poll).
    //   4. Kill child 2 -> supervisor restarts it (restart count = 2).
    //      Wait for child 3 to appear (yield-poll).
    //   5. Kill child 3 -> add_restart returns {terminate, _}.
    //      Supervisor terminates with reason `shutdown`.
    //   6. receive {'DOWN', Ref, process, SupPid, shutdown} -> pass.
    //
    // OTP citations:
    //   supervisor.erl:add_restart/1  -- intensity/period check
    //   supervisor.erl:restart/2      -- {terminate, _} -> {shutdown, _}
    //   OTP docs: supervisor(3) -- "Restart intensity"
    // -----------------------------------------------------------------------

    /// Helper: extend the supervisor VM with the C.4 fixtures.
    fn build_max_restart_vm() -> Vm {
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g4_max_restart_sup"))
            .expect("g4_max_restart_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g4_max_restart_driver",
        ))
        .expect("g4_max_restart_driver.beam must load");
        vm
    }

    #[test]
    fn c4_supervisor_max_restarts_fixtures_lower_to_ir() {
        // Structural sanity: g4_max_restart_sup.beam and
        // g4_max_restart_driver.beam must parse and lower to DREAM IR.
        // If this fails the whole C4 suite is moot.
        let _vm = build_max_restart_vm();
    }

    #[test]
    fn c4_supervisor_max_restarts_exceeded() {
        // C.4 DoD: supervisor terminates with reason `shutdown` when restart
        // intensity is exceeded.
        //
        // g4_max_restart_driver:run/0 drives 3 child kills against a supervisor
        // with intensity=2,period=5.  After the 3rd kill, supervisor:add_restart/1
        // returns {terminate, _} and the supervisor exits with reason `shutdown`.
        // The driver receives {'DOWN', Ref, process, SupPid, shutdown} and
        // returns `pass`.
        //
        // Un-ignored at A4: the driver's `receive ... after 5000` now arms a
        // real receive-after timer and the scheduler's idle-park loop advances
        // wall-clock time to fire it. In practice the supervisor delivers the
        // DOWN well before 5000ms (the kills/restarts run as fast as the
        // scheduler drives them), so the `after` branch is the safety net, not
        // the path the test exercises -- the DOWN arrives first and the timer
        // is cancelled.
        let vm = build_max_restart_vm();
        let result = vm
            .run_scheduled("g4_max_restart_driver", "run", &[])
            .expect("g4_max_restart_driver:run/0 must complete without error");

        if let ReprView::Atom(idx) = result.view() {
            assert_eq!(
                idx.atom().as_str(),
                "pass",
                "g4_max_restart_driver:run/0 must return `pass`"
            );
        } else {
            panic!(
                "g4_max_restart_driver:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    // -----------------------------------------------------------------------
    // G6: supervisor max-restart-intensity via a SELF-crashing child.
    //
    // C4 (above) kills the child with an EXTERNAL `exit(Pid, kill)`: a `kill`
    // is untrappable and bypasses proc_lib's crash-report builder entirely, so
    // C4 never exercises `proc_lib:my_info_1/3` ->
    // `process_info(self(), [registered_name, dictionary, ...])` /
    // `process_info(self(), messages)` while the dying child runs its OWN
    // termination code.
    //
    // G6 makes the child crash ITSELF (`error(deliberate)` inside its
    // gen_server callback). Each crash drives the proc_lib crash report, which
    // self-introspects during the child's termination. If that self-info
    // returns `undefined` (the supervisor-correctness bug -- a dying process
    // marked not-alive to ITSELF too early), the crash report crashes, the
    // restart is NOT counted toward intensity, and the supervisor never
    // reaches `reached_max_restart_intensity`: it stays ALIVE and the driver
    // times out instead of seeing the `shutdown` DOWN.
    //
    // OTP 29.0.1 oracle (verified live, escript): the driver returns `pass`
    // (supervisor terminates with `shutdown` on the 3rd self-crash).
    //
    // OTP citations:
    //   lib/stdlib/src/proc_lib.erl   my_info_1/3 -- process_info(self(), Keys)
    //   lib/stdlib/src/supervisor.erl add_restart/1, restart/2
    // -----------------------------------------------------------------------

    /// Helper: extend the supervisor VM with the G6 self-crashing fixtures.
    fn build_crash_intensity_vm() -> Vm {
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g6_crash_intensity_sup",
        ))
        .expect("g6_crash_intensity_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g6_self_crasher"))
            .expect("g6_self_crasher.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g6_crash_intensity_driver",
        ))
        .expect("g6_crash_intensity_driver.beam must load");
        vm
    }

    #[test]
    fn g6_self_crash_intensity_fixtures_lower_to_ir() {
        // Structural sanity: the G6 fixtures must parse + lower to DREAM IR.
        let _vm = build_crash_intensity_vm();
    }

    #[test]
    fn g6_self_crash_supervisor_reaches_max_intensity() {
        // A supervisor whose child crashes ITSELF (proc_lib crash-report path)
        // must reach max restart intensity and terminate with `shutdown` --
        // exactly as it does for an externally-killed child (C4). This fails
        // when a dying process reports `process_info(self(), _)` as `undefined`
        // too early, crashing the crash report and dropping the restart count.
        let vm = build_crash_intensity_vm();
        let result = vm
            .run_scheduled("g6_crash_intensity_driver", "run", &[])
            .expect("g6_crash_intensity_driver:run/0 must complete without error");

        if let ReprView::Atom(idx) = result.view() {
            assert_eq!(
                idx.atom().as_str(),
                "pass",
                "g6_crash_intensity_driver:run/0 must return `pass` (supervisor \
                 reaches max restart intensity and exits `shutdown`)"
            );
        } else {
            panic!(
                "g6_crash_intensity_driver:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    // -----------------------------------------------------------------------
    // G5: supervisor strategy probes.
    //
    // G1d covers one_for_one (single-child restart); G4 covers one_for_one
    // max-intensity. The remaining three OTP strategies have no end-to-end
    // test: one_for_all, rest_for_one, simple_one_for_one.
    //
    // G5 adds one fixture pair per missing strategy, each proving the
    // correct restart semantics via an empirical crash -> observe pattern.
    //
    // OTP citations:
    //   supervisor.erl:restart/4  lib/stdlib/src/supervisor.erl
    //     one_for_all arm: del_child + restart_multiple_children on all siblings
    //     rest_for_one arm: split_child + restart_multiple_children on successors
    //     simple_one_for_one arm: dyn_erase + do_start_child_i + dyn_store
    //   supervisor.erl:restart_multiple_children/3
    //   supervisor.erl:split_child/2
    // -----------------------------------------------------------------------

    /// Helper: extend the supervisor VM with the one_for_all probe fixtures.
    fn build_one_for_all_vm() -> Vm {
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g5_one_for_all_sup"))
            .expect("g5_one_for_all_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g5_one_for_all_driver",
        ))
        .expect("g5_one_for_all_driver.beam must load");
        vm
    }

    /// Helper: extend the supervisor VM with the rest_for_one probe fixtures.
    fn build_rest_for_one_vm() -> Vm {
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g5_rest_for_one_sup"))
            .expect("g5_rest_for_one_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g5_rest_for_one_driver",
        ))
        .expect("g5_rest_for_one_driver.beam must load");
        vm
    }

    /// Helper: extend the supervisor VM with the simple_one_for_one probe fixtures.
    fn build_simple_one_for_one_vm() -> Vm {
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g5_simple_one_for_one_sup",
        ))
        .expect("g5_simple_one_for_one_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g5_simple_one_for_one_driver",
        ))
        .expect("g5_simple_one_for_one_driver.beam must load");
        vm
    }

    #[test]
    fn g5_one_for_all_fixtures_lower_to_ir() {
        // Structural sanity: g5_one_for_all_sup.beam and
        // g5_one_for_all_driver.beam must parse and lower to DREAM IR.
        // If this fails the whole G5 one_for_all suite is moot.
        let _vm = build_one_for_all_vm();
    }

    #[test]
    fn g5_one_for_all_restart_strategy() {
        // G5 DoD: one_for_all -- when one child crashes, all children restart.
        //
        // g5_one_for_all_driver:run/0 drives:
        //   1. g5_one_for_all_sup:start_link/0 -> {ok, SupPid}
        //      (two children: counter_a, counter_b, both permanent)
        //   2. which_children -> record PidA1, PidB1
        //   3. exit(PidA1, kill) -- crash child A only
        //   4. Poll which_children until BOTH pids differ from originals:
        //      PidA2 =/= PidA1  AND  PidB2 =/= PidB1
        //   5. returns `pass`
        //
        // The key assertion is PidB2 =/= PidB1: if the strategy were
        // one_for_one, only child A would restart; B would keep its pid.
        //
        // OTP citation:
        //   supervisor.erl:restart/4 (one_for_all arm)
        //   supervisor.erl:restart_multiple_children/3
        let vm = build_one_for_all_vm();
        let result = vm
            .run_scheduled("g5_one_for_all_driver", "run", &[])
            .expect("g5_one_for_all_driver:run/0 must complete without error");

        if let ReprView::Atom(idx) = result.view() {
            assert_eq!(
                idx.atom().as_str(),
                "pass",
                "g5_one_for_all_driver:run/0 must return `pass`"
            );
        } else {
            panic!(
                "g5_one_for_all_driver:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    #[test]
    fn g5_rest_for_one_fixtures_lower_to_ir() {
        // Structural sanity: g5_rest_for_one_sup.beam and
        // g5_rest_for_one_driver.beam must parse and lower to DREAM IR.
        let _vm = build_rest_for_one_vm();
    }

    #[test]
    fn g5_rest_for_one_restart_strategy() {
        // G5 DoD: rest_for_one -- when the middle child crashes, it and all
        // successors restart; predecessors keep their pids.
        //
        // g5_rest_for_one_driver:run/0 drives:
        //   1. g5_rest_for_one_sup:start_link/0 -> {ok, SupPid}
        //      (three children in order: counter_a, counter_b, counter_c)
        //   2. which_children -> record PidA1, PidB1, PidC1
        //   3. exit(PidB1, kill) -- crash the middle child
        //   4. Poll until PidB2 =/= PidB1 AND PidC2 =/= PidC1
        //   5. Assert PidA2 =:= PidA1 (predecessor unchanged)
        //   6. returns `pass`
        //
        // OTP citation:
        //   supervisor.erl:restart/4 (rest_for_one arm)
        //   supervisor.erl:split_child/2
        //   supervisor.erl:restart_multiple_children/3
        let vm = build_rest_for_one_vm();
        let result = vm
            .run_scheduled("g5_rest_for_one_driver", "run", &[])
            .expect("g5_rest_for_one_driver:run/0 must complete without error");

        if let ReprView::Atom(idx) = result.view() {
            assert_eq!(
                idx.atom().as_str(),
                "pass",
                "g5_rest_for_one_driver:run/0 must return `pass`"
            );
        } else {
            panic!(
                "g5_rest_for_one_driver:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    #[test]
    fn g5_simple_one_for_one_fixtures_lower_to_ir() {
        // Structural sanity: g5_simple_one_for_one_sup.beam and
        // g5_simple_one_for_one_driver.beam must parse and lower to DREAM IR.
        let _vm = build_simple_one_for_one_vm();
    }

    #[test]
    fn g5_simple_one_for_one_restart_strategy() {
        // G5 DoD: simple_one_for_one -- dynamic worker pool.
        //
        // g5_simple_one_for_one_driver:run/0 drives:
        //   1. g5_simple_one_for_one_sup:start_link/0 -> {ok, SupPid}
        //      (template only; no pre-started children)
        //   2. which_children -> []  (no pre-started children)
        //   3. supervisor:start_child(SupPid, []) -> {ok, Pid1}
        //   4. exit(Pid1, kill)
        //   5. Poll which_children until a child with pid =/= Pid1 appears
        //   6. returns `pass`
        //
        // OTP citation:
        //   supervisor.erl:handle_call({start_child, EArgs}, ...)
        //     simple_one_for_one arm: appends EArgs to template MFArgs
        //   supervisor.erl:restart/4 (simple_one_for_one arm)
        //     dyn_erase + do_start_child_i + dyn_store
        let vm = build_simple_one_for_one_vm();
        let result = vm
            .run_scheduled("g5_simple_one_for_one_driver", "run", &[])
            .expect("g5_simple_one_for_one_driver:run/0 must complete without error");

        if let ReprView::Atom(idx) = result.view() {
            assert_eq!(
                idx.atom().as_str(),
                "pass",
                "g5_simple_one_for_one_driver:run/0 must return `pass`"
            );
        } else {
            panic!(
                "g5_simple_one_for_one_driver:run/0 must return atom `pass`, got: {:?}",
                result
            );
        }
    }

    // -----------------------------------------------------------------------
    // G7: supervisor ADVANCED semantics, differential against OTP 29.0.1.
    //
    // These probes drive the parts of supervisor.erl that depend most
    // heavily on DREAM's exit-signal classification, monitor, and
    // trap_exit BIFs: the restart-type matrix (transient/temporary),
    // auto_shutdown, and the introspection-API result shapes. Each driver
    // returns `pass` only when DREAM's observable behaviour matches the
    // OTP oracle; otherwise it crashes inside the fixture with a tagged
    // error naming the divergent step, surfacing as a `run_scheduled`
    // error here.
    //
    // OTP citations:
    //   supervisor.erl restart/2     -- transient/temporary classification
    //   supervisor.erl which_children/1, count_children/1
    //   supervisor.erl auto_shutdown / significant child / maybe_shutdown
    //   supervisor.erl get_childspec/2, check_childspecs/1
    // -----------------------------------------------------------------------

    /// Supervisor VM extended with the shared g7 exit-on-command worker.
    fn build_g7_vm() -> Vm {
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_exit_worker"))
            .expect("g7_exit_worker.beam must load");
        vm
    }

    /// Assert a `run_scheduled` result is the atom `pass`, else panic with
    /// the fixture/divergence detail.
    fn assert_pass(vm: &Vm, driver: &str) {
        let result = vm
            .run_scheduled(driver, "run", &[])
            .unwrap_or_else(|e| panic!("{driver}:run/0 must complete without error: {e:?}"));
        if let ReprView::Atom(idx) = result.view() {
            assert_eq!(
                idx.atom().as_str(),
                "pass",
                "{driver}:run/0 must return `pass`"
            );
        } else {
            panic!("{driver}:run/0 must return atom `pass`, got: {result:?}");
        }
    }

    #[test]
    fn g7_transient_restart_matrix() {
        // transient child: normal and shutdown exits leave an `undefined`
        // placeholder (spec retained, count active=0, workers=1); an
        // abnormal exit restarts with a fresh pid (active=1). restart_child/2
        // revives a stopped placeholder.
        //
        // OTP 29.0.1 oracle (erl -eval): g7_transient_driver:run/0 -> pass.
        // The likeliest DREAM divergence point: misclassifying `shutdown`
        // as abnormal (would restart instead of leaving a placeholder) or
        // `normal` as abnormal.
        let mut vm = build_g7_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_transient_sup"))
            .expect("g7_transient_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_transient_driver"))
            .expect("g7_transient_driver.beam must load");
        assert_pass(&vm, "g7_transient_driver");
    }

    #[test]
    fn g7_temporary_never_restarts_and_removes_spec() {
        // temporary child: abnormal exit is never restarted AND the spec is
        // removed entirely (which_children=[], count specs=0). Distinguishes
        // temporary from transient/permanent, which retain an `undefined`
        // placeholder.
        //
        // OTP 29.0.1 oracle (erl -eval): g7_temporary_driver:run/0 -> pass.
        let mut vm = build_g7_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_temporary_sup"))
            .expect("g7_temporary_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_temporary_driver"))
            .expect("g7_temporary_driver.beam must load");
        assert_pass(&vm, "g7_temporary_driver");
    }

    #[test]
    fn g7_auto_shutdown_any_significant() {
        // auto_shutdown=any_significant: a significant transient child that
        // exits normally (and so is not restarted) trips the supervisor's
        // self-shutdown with reason `shutdown`, taking siblings down too.
        // (OTP 24+ feature.)
        //
        // OTP 29.0.1 oracle (erl -eval): g7_auto_shutdown_driver:run/0 -> pass.
        let mut vm = build_g7_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_auto_shutdown_sup"))
            .expect("g7_auto_shutdown_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g7_auto_shutdown_driver",
        ))
        .expect("g7_auto_shutdown_driver.beam must load");
        assert_pass(&vm, "g7_auto_shutdown_driver");
    }

    #[test]
    fn g7_introspection_api_shapes() {
        // get_childspec/2 returns a normalized spec map with filled defaults
        // (modules => [CallbackModule], significant => false) on a present
        // id, and {error, not_found} on a missing one. check_childspecs/1
        // returns `ok` for a valid spec list and
        // {error, {invalid_child_spec, Bad}} for an invalid entry.
        //
        // OTP 29.0.1 oracle (erl -eval): g7_introspect_driver:run/0 -> pass.
        let mut vm = build_g7_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_transient_sup"))
            .expect("g7_transient_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_introspect_driver"))
            .expect("g7_introspect_driver.beam must load");
        assert_pass(&vm, "g7_introspect_driver");
    }

    #[test]
    fn g7_shutdown_order_and_brutal_kill() {
        // On supervisor shutdown, graceful (timeout) children run
        // terminate/2 in REVERSE start order: with children a, b, c the
        // terminate reports arrive [c, b, a]. brutal_kill children are
        // killed with an untrappable exit(kill) and never run terminate/2.
        //
        // This exercises the graceful-shutdown exit-signal path (monitor +
        // exit(shutdown), trapped by the child, terminate/2 runs) versus the
        // untrappable kill path -- both DREAM BIF surfaces.
        //
        // OTP 29.0.1 oracle (erl -eval): g7_shutdown_order_driver:run/0 -> pass.
        let mut vm = build_g7_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_order_worker"))
            .expect("g7_order_worker.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_order_sup"))
            .expect("g7_order_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("g7_brutal_sup"))
            .expect("g7_brutal_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "g7_shutdown_order_driver",
        ))
        .expect("g7_shutdown_order_driver.beam must load");
        assert_pass(&vm, "g7_shutdown_order_driver");
    }

    #[test]
    fn supervisor_stop_interrupts_infinity_child_parked_in_accept() {
        // Regression for the ThousandIsland/Bandit `application:stop/1` HANG: a
        // supervised `:infinity`-shutdown child that traps exits and is parked
        // inside a never-resolving `gen_tcp:accept` async-I/O BIF trap when the
        // supervisor stops it.
        //
        // The supervisor sends `exit(Child, shutdown)`; because the child traps
        // exits and is trap-parked in `accept` (no Erlang receive boundary to
        // absorb the signal, and the accept future never resolves -- no client
        // ever connects), DREAM must ABORT the blocking BIF so the child sees the
        // signal, runs `terminate/2`, and exits. With `shutdown => infinity` the
        // supervisor's `terminate_children` has no kill fallback, so a VM that
        // does not interrupt the trap-parked child hangs FOREVER and this test
        // wedges (or times out).
        //
        // OTP 29.0.1 oracle (erl -eval): sup_infinity_accept_driver:run/0 -> pass
        // (verified directly; an exit signal aborts a process blocked in a BIF).
        //
        // Pre-fix: the scheduler's `TrapWaiting` wakeup arms skipped trap-parked
        // processes for ALL signals (the K1 contract), so the exit never woke the
        // child -> deadlock. Fix: interrupt the trap on an OBSERVABLE exit signal.
        let mut vm = build_supervisor_vm();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "sup_infinity_accept_child",
        ))
        .expect("sup_infinity_accept_child.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "sup_infinity_accept_sup",
        ))
        .expect("sup_infinity_accept_sup.beam must load");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
            "sup_infinity_accept_driver",
        ))
        .expect("sup_infinity_accept_driver.beam must load");
        assert_pass(&vm, "sup_infinity_accept_driver");
    }

    // -----------------------------------------------------------------------
    // configure_code_path: lazy cross-module resolution via D1b auto-load.
    //
    // Verifies that `Vm::run_scheduled` with a configured code path resolves
    // cross-module calls lazily from disk, WITHOUT requiring all modules to be
    // pre-loaded with `Vm::load`.
    //
    // The canonical failing case was:
    //   `dreamvm run ping_pong_bench.beam 'ping_pong_bench:run/1' 5`
    //   -> undef on `g1_counter:start_link/0`
    // because `dreamvm run` did not wire its `--pa` code path into the scheduler.
    //
    // OTP citation: the auto-load hook mirrors `error_handler:undefined_function/3`
    // -> `code:ensure_loaded/1` in OTP's interactive mode
    // (`code_server.erl:ensure_loaded/2`).
    // -----------------------------------------------------------------------

    #[test]
    fn configure_code_path_enables_lazy_cross_module_resolution() {
        // This is the failing-test-first version of the persistent-runner fix.
        //
        // Load ONLY ping_pong_bench.beam (the entry module). Do NOT pre-load
        // g1_counter, gen_server, gen, proc_lib, or any OTP stack module.
        // The run must succeed via lazy loading from the code path.
        //
        // N=5: small enough to be fast; big enough to exercise the full
        // round-trip (start_link, 5 increment calls, get_count, stop).
        let mut vm = Vm::new();
        vm.load(dreamvm_test_fixtures::fixture_path("ping_pong_bench"))
            .expect("ping_pong_bench.beam must load into IR");

        // Build a code path that points at both the flat fixtures dir (which
        // has g1_counter.beam) and the otp/ subdir (gen_server, gen, proc_lib,
        // sys, logger, maps, lists, ...). Both dirs are needed because
        // g1_counter -> gen_server -> gen -> proc_lib -> logger -> maps/lists.
        let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        // dreamvm-test-fixtures is a sibling crate in the same crates/ dir.
        let fixture_root = manifest_dir
            .parent() // crates/
            .unwrap()
            .join("dreamvm-test-fixtures")
            .join("fixtures");
        let flat_dir = fixture_root.clone();
        let otp_dir = fixture_root.join("otp");

        // Both dirs must exist or the test environment is broken.
        assert!(
            flat_dir.is_dir(),
            "flat fixtures dir must exist: {}",
            flat_dir.display()
        );
        assert!(
            otp_dir.is_dir(),
            "otp fixtures dir must exist: {}",
            otp_dir.display()
        );

        use dreamvm_code_server::{CodePath, CodePathSources};
        let sources = CodePathSources {
            pa: vec![flat_dir, otp_dir],
            ..Default::default()
        };
        let path = CodePath::from_sources(&sources);
        vm.configure_code_path(path);

        let result = vm
            .run_scheduled("ping_pong_bench", "run", &[Term::from(5i64)])
            .expect(
                "ping_pong_bench:run(5) must complete without undef; \
                 cross-module modules must be lazily resolved from the code path",
            );

        // FinalCount must equal N=5: one increment per round-trip.
        assert_eq!(
            result,
            Term::from(5i64),
            "ping_pong_bench:run(5) must return 5 (final count equals N)"
        );
    }
}
