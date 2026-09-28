//! Test BEAM modules and native services inside an embedded DREAM VM.
//!
//! Add `dreamvm-test` to `[dev-dependencies]` to load BEAM fixtures, call
//! exported functions, exercise native services through a BEAM protocol, and
//! replay committed compatibility oracles against the production runtime.
//!
//! # Quick start
//!
//! Load a committed `.beam` fixture and call one of its exports:
//!
//! ```no_run
//! use dreamvm_test::{OwnedTerm, Vm};
//!
//! let mut vm = Vm::new();
//! let beam = std::fs::read("tests/fixtures/calculator.beam")?;
//! vm.load_beam(&beam)?;
//! let result = vm.call(
//!     "calculator",
//!     "add",
//!     &[
//!         OwnedTerm::portable_small(20).unwrap(),
//!         OwnedTerm::portable_small(22).unwrap(),
//!     ],
//! )?;
//! assert_eq!(vm.decode::<i64>(&result)?, 42);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! A self-contained fixture needs no installed OTP at test time. Commit the
//! source, `.beam` file, and compiler provenance together so a compatibility
//! test does not ask the VM under test to produce its own reference bytecode.
//!
//! # Background: an embedded test VM
//!
//! DREAM can run as a library inside another process rather than as a
//! standalone BEAM. `dreamvm-test` wraps that embedded VM with what a test
//! needs: loading `.beam` modules, applying an exported function and driving it
//! to completion, evaluating short Erlang or Elixir snippets, starting typed
//! test servers, and asserting on delivered messages. It runs the production
//! scheduler, mailbox, registration, messaging, and codec paths, so a green
//! test exercises the same runtime an application embeds. There is no mock VM
//! and no second wire format.
//!
//! # Main entry points
//!
//! - [`Vm`] loads modules and completes one `module:function/arity` call at a
//!   time. Each call receives a fresh scheduler, so processes spawned during one
//!   call do not survive to the next.
//! - [`LiveVm`] keeps one scheduler alive across operations, for tests that need
//!   persistent processes, registered names, message assertions, or inline code
//!   that calls a native service.
//! - [`stub_server`] installs a typed closure as a registered gen-server using
//!   the normal runtime paths.
//! - [`Vm::call`] / [`Vm::decode`] drive an exported function and decode its
//!   result; [`Vm::load_beam`] / [`Vm::load_erl`] add a module from committed
//!   bytes or inline Erlang source.
//! - [`replay`] applies a committed TOML oracle to one loaded function.
//! - [`TestCluster`] boots a hermetic in-process full mesh of DREAM VMs for
//!   distribution and failover tests.
//!
//! # Compile short Erlang test glue
//!
//! ```no_run
//! use dreamvm_test::{OwnedTerm, Vm};
//!
//! let mut vm = Vm::with_otp()?;
//! vm.load_erl(
//!     "-module(adder).\n-export([add/2]).\nadd(A, B) -> A + B.\n",
//! )?;
//! let result = vm.call(
//!     "adder",
//!     "add",
//!     &[
//!         OwnedTerm::portable_small(20).unwrap(),
//!         OwnedTerm::portable_small(22).unwrap(),
//!     ],
//! )?;
//! assert_eq!(vm.decode::<i64>(&result)?, 42);
//! # Ok::<(), dreamvm_test::TestVmError>(())
//! ```
//!
//! The OTP compiler modules run inside DREAM. This is convenient for a small
//! protocol module or test helper, but the resulting bytes are not an
//! independent compatibility reference.
//!
//! # Replay reference results
//!
//! [`replay`] applies every entry in a committed TOML oracle to one loaded
//! function and compares the result or exception:
//!
//! ```no_run
//! use dreamvm_test::{Vm, replay};
//!
//! let mut vm = Vm::new();
//! let beam = std::fs::read("tests/fixtures/calculator.beam")?;
//! vm.load_beam(&beam)?;
//! replay(
//!     &vm,
//!     "calculator",
//!     "normalize",
//!     "tests/oracles/calculator-normalize.toml",
//! )?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! `replay` does not start C BEAM or verify the oracle's recorded OTP version.
//! Generate the expected results with the project-selected OTP toolchain,
//! review them, and check their provenance in CI.
//!
//! # Related crates
//!
//! - `dreamvm-native` is the public embedding facade an application depends on
//!   at runtime; `dreamvm-test` wraps the same VM for the test side.
//! - [`test`] (from `dreamvm-test-macro`) supplies the `#[dreamvm_test::test]`
//!   attribute for the no-OTP stateless case.
//! - [`OwnedTerm`] carries call inputs and results independently of the
//!   process heap. The [`Encode`] /
//!   [`Decode`] / [`Request`] derives use the same conversion as application
//!   code.
//!
//! # Runtime stance and limitations
//!
//! [`Vm::new`] and [`LiveVm::new`] have no OTP code path. The `with_otp`
//! constructors discover an OTP installation from `DREAM_OTP_ROOT` or `erl` on
//! `PATH`; [`Vm::with_otp_root`] and [`LiveVm::with_otp_root`] select one
//! explicitly. The `with_elixir` constructors also use `DREAM_ELIXIR_ROOT` or
//! `elixir` on `PATH`; [`Vm::with_elixir_roots`] and
//! [`LiveVm::with_elixir_roots`] accept both installations explicitly. These
//! modes make modules available but do not boot the OTP application controller
//! or supervision trees.
//!
//! Call deadlines are cooperative. [`Vm::call_with_timeout`] cannot preempt a
//! native operation that blocks inside one scheduler slot; keep a test-runner
//! timeout as a final bound for native code under test. [`Vm`] has no
//! deterministic virtual clock; use [`LiveVm::start_with_virtual_clock`] to
//! drive time deterministically.
//!
//! The default feature selects DREAM's production term authority. Installed
//! OTP and Elixir trees are runtime test inputs, and the explicit-root
//! constructors make that choice local to a VM.

use std::path::{Path, PathBuf};

use dreamvm_code_server::{CodePath, CodePathSources};

mod cluster;
mod live;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod source;
#[cfg(feature = "term-heap-kernel-migration")]
#[path = "source_selected.rs"]
mod source;
mod stub;

pub use cluster::{TestCapability, TestCluster, TestClusterConfig, TestClusterError};
/// Legacy heap terms remain available only in the old feature composition.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dreamvm::Term;
pub use dreamvm::VmError;
/// Register a legacy Rust double callable from BEAM as
/// `DreamVM.Test.rust/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dreamvm_error::register_rust_double;
/// A raised exception and the erased signature of a registered Rust double
/// (`fn(&[Term]) -> Result<Term, Exception>`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dreamvm_error::{Exception, RustDoubleFn};
/// Structured failure from an eval performed through [`LiveVm`].
pub use dreamvm_host_runtime::EvalError;
/// Per-member VM configuration for [`TestClusterConfig::node_with`].
pub use dreamvm_host_runtime::VmConfig;
/// Host handles exposed by [`LiveVm`] and [`stub_server`].
pub use dreamvm_host_runtime::{Node, ProcessHandle};
/// Associate a typed request with the reply its server returns.
pub use dreamvm_messaging::traits::Request;
/// Process-independent value returned by selected VM calls.
pub use dreamvm_nif::OwnedTerm;
/// The selected destination-neutral encode recipe.
#[cfg(feature = "term-heap-kernel-migration")]
pub use dreamvm_nif::SelectedEncodeRecipe;
/// Codec traits used by the test facade.
pub use dreamvm_nif::{ConvError, Decode, Encode};
/// Borrowed legacy term views for the old non-selected composition.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dreamvm_nif::{DecodeRef, TermBuilder, TermRef};
/// VM-bound process identity returned by [`LiveVm::sink_pid`].
pub use dreamvm_term::Pid;
/// Structured TOML error returned when an oracle file cannot be decoded.
pub use dreamvm_test_harness::OracleParseError;
/// The `#[dreamvm_test::test]` attribute (see [`Vm::boot_test`]).
pub use dreamvm_test_macro::test;
/// Atom and node-name identities used by the test facade.
pub use erly_symbols::{Atom, NodeName, Pid as ErlPid};
/// A persistent VM for process and message tests.
pub use live::LiveVm;
/// A module compiled from inline Erlang source.
pub use source::Compiled;
pub use stub::{StubServerError, stub_server};

/// The `DreamVM.Test.Clock` Elixir companion source. Committed alongside its
/// compiled fixture; every call is a runtime remote call to the `dreamvm_test`
/// native module, so it compiles with the pinned `elixirc` alone (no Hex
/// dependency).
pub const CLOCK_COMPANION_EX: &str = include_str!("../sources/dream_vm_test_clock.ex");

/// The compiled `DreamVM.Test.Clock` companion module. Load it into a
/// clock-capable VM (`erlang:load_module/2` / `code:load_binary/3`) to drive
/// virtual time from BEAM-side tests through `'Elixir.DreamVM.Test.Clock'`.
pub const CLOCK_COMPANION_BEAM: &[u8] =
    include_bytes!("../fixtures/Elixir.DreamVM.Test.Clock.beam");

/// The companion's module name as BEAM code addresses it.
pub const CLOCK_COMPANION_MODULE: &str = "Elixir.DreamVM.Test.Clock";

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Errors returned while preparing or running a test VM.
///
/// [`replay`] returns these errors for setup failures. A replayed result that
/// differs from its oracle is an assertion failure and panics.
#[derive(Debug, thiserror::Error)]
pub enum TestVmError {
    /// The wrapped VM rejected a load or call.
    #[error("VM error: {0}")]
    Vm(#[from] VmError),

    /// A term did not match the requested Rust type.
    #[error("decode error: {0}")]
    Decode(#[from] ConvError),

    /// A selected owned term could not be projected or decoded.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[error("owned term decode error: {0:?}")]
    OwnedDecode(dreamvm_nif::OwnedDecodeRejection),

    /// A portable term could not be projected from a selected owner.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[error("portable term conversion: {0}")]
    Etf(#[from] dreamvm_etf::EtfError),

    /// No message reached a [`LiveVm`] sink before the caller's deadline.
    #[error("no sink message arrived within {timeout:?}")]
    ReceiveTimeout {
        /// The deadline supplied to [`LiveVm::receive`].
        timeout: std::time::Duration,
    },

    /// The [`LiveVm`] message sink has stopped.
    #[error("the LiveVm message sink has stopped")]
    SinkStopped,

    /// A deadline-bearing VM call did not finish in time.
    #[error("VM call did not finish within {timeout:?}")]
    CallTimeout {
        /// The deadline supplied to [`Vm::call_with_timeout`].
        timeout: std::time::Duration,
    },

    /// A scheduler stopped before accepting or completing an operation.
    #[error("the VM scheduler has stopped")]
    SchedulerStopped,

    /// The persistent scheduler runtime could not start.
    #[error("the VM scheduler runtime could not start: {0}")]
    RuntimeStart(#[from] dreamvm_host_runtime::SchedulerRuntimeError),

    /// [`Vm::with_otp`] found no OTP install: `DREAM_OTP_ROOT` is
    /// unset and no usable `erl` answered `code:root_dir()` on `PATH`.
    #[error(
        "no OTP installation found: set DREAM_OTP_ROOT=<path> to an OTP root, \
         or put a working `erl` on PATH"
    )]
    NoOtpRoot,

    /// The named OTP root exists but has no `lib/*/ebin` directories.
    #[error("OTP root {0} has no lib/*/ebin directories")]
    EmptyOtpRoot(PathBuf),

    /// [`otp_app_ebin`] could not find the named application under the
    /// selected OTP installation.
    #[error("OTP application {app} is not installed under {root}")]
    NoOtpApplication {
        /// Application name, without a version suffix.
        app: String,
        /// Selected OTP installation root.
        root: PathBuf,
    },

    /// [`Vm::with_elixir`] found no Elixir install: `DREAM_ELIXIR_ROOT`
    /// is unset and no usable `elixir` answered on `PATH`.
    #[error(
        "no Elixir installation found: set DREAM_ELIXIR_ROOT=<path> to an Elixir \
         root, or put a working `elixir` on PATH"
    )]
    NoElixirRoot,

    /// An explicit Elixir root has no `lib/elixir/ebin` directory.
    #[error("Elixir root {0} has no lib/elixir/ebin directory")]
    EmptyElixirRoot(PathBuf),

    /// Filesystem error reading an oracle file.
    #[error("oracle IO error: {0}")]
    OracleIo(#[from] std::io::Error),

    /// The oracle file failed to parse as the committed TOML format.
    #[error("oracle parse error: {0}")]
    OracleParse(#[from] OracleParseError),

    /// An eval against a running VM failed. The structured error keeps raised
    /// exception class, reason, and stacktrace available to the test.
    #[error("eval error: {0}")]
    Eval(#[from] EvalError),

    /// Inline Erlang source did not scan / parse. The message is the reporting
    /// OTP module's own `format_error/1` text, prefixed with the location.
    #[error("erlang syntax error: {0}")]
    ErlSyntax(String),

    /// `compile:forms/2` rejected the inline module. The message uses each OTP
    /// reporting module's `format_error/1` text, one error per line.
    #[error("erlang compile error:\n{0}")]
    ErlCompile(String),

    /// `erl_eval:exprs/2` returned an unexpected shape.
    #[error("erlang eval error: {0}")]
    ErlEval(String),

    /// An OTP module the inline-source pipeline needs (`erl_scan`, `erl_parse`,
    /// `compile`, `erl_eval`) is not reachable on this VM's code path. Use
    /// [`Vm::with_otp`] / [`Vm::with_otp_root`] rather than [`Vm::new`].
    #[error(
        "module {0} is not on the VM's code path: the inline-source helpers need \
         an OTP code path (use Vm::with_otp / Vm::with_otp_root)"
    )]
    ModuleNotOnCodePath(String),

    /// A module source existed on the code path but could not be read.
    #[error("could not read module source: {0}")]
    ModuleSourceRead(#[from] dreamvm_code_server::ModuleReadError),

    /// An oracle entry's argument could not be parsed as a term.
    #[error("oracle entry {entry:?}: cannot parse argument {arg:?}: {msg}")]
    OracleArg {
        /// The offending entry's `name`.
        entry: String,
        /// The raw arg string that failed to parse.
        arg: String,
        /// The parser's message.
        msg: String,
    },
}

// ---------------------------------------------------------------------------
// Vm facade
// ---------------------------------------------------------------------------

/// An embedded VM for module calls and inline source tests.
///
/// Load a `.beam` module or inline Erlang source, then call one of its exported
/// functions. Each [`Vm::call`] uses a fresh scheduler; use [`LiveVm`] when
/// processes must remain alive between operations.
pub struct Vm {
    inner: dreamvm::Vm,
    /// The configured code path, kept so the inline-source helpers
    /// can pull their OTP entry modules (`erl_scan`, `compile`, ...) off it.
    /// Module bytes and their source filename are resolved together through
    /// `CodePath::resolve_module`.
    code_path: CodePath,
    /// Entry modules already pre-loaded by [`Vm::ensure_entry_module`].
    entry_modules: std::collections::HashSet<String>,
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl Vm {
    /// Create a VM with an empty module registry and no OTP code path.
    ///
    /// Use this for self-contained bytecode. Calls into modules such as
    /// `lists`, `gen_server`, or `proc_lib` fail because they cannot be
    /// resolved. Use [`Vm::with_otp`] when the module under test calls OTP.
    /// [`Default::default`] is equivalent.
    pub fn new() -> Self {
        Self {
            inner: dreamvm::Vm::new(),
            code_path: CodePath::default(),
            entry_modules: std::collections::HashSet::new(),
        }
    }

    /// Create a VM whose code path can resolve installed OTP modules.
    ///
    /// The OTP root is discovered in this order:
    ///
    /// 1. the `DREAM_OTP_ROOT` environment variable (an on-disk OTP root), then
    /// 2. the `erl` on `PATH`, queried for `code:root_dir()`.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::NoOtpRoot`] when discovery fails and
    /// [`TestVmError::EmptyOtpRoot`] when the selected root has no
    /// `lib/*/ebin` directories.
    ///
    /// # Runtime behavior
    ///
    /// This configures module resolution. It does not boot the application
    /// controller, kernel supervision tree, or a boot script. Tests must start
    /// any OTP process they expect to be running.
    pub fn with_otp() -> Result<Self, TestVmError> {
        let root = otp_root()?;
        Self::with_otp_root(root)
    }

    /// Create a VM whose code path can resolve installed OTP and Elixir modules.
    ///
    /// The Elixir root is resolved from `DREAM_ELIXIR_ROOT` (an Elixir install
    /// root containing `lib/elixir/ebin`), then from the `elixir` on `PATH` by
    /// querying `:code.lib_dir(:elixir)`.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::NoOtpRoot`] when OTP discovery fails,
    /// [`TestVmError::NoElixirRoot`] when Elixir discovery fails,
    /// [`TestVmError::EmptyOtpRoot`] when the selected OTP root has no usable
    /// code directories, or [`TestVmError::EmptyElixirRoot`] when the selected
    /// Elixir root has no `lib/elixir/ebin` directory.
    pub fn with_elixir() -> Result<Self, TestVmError> {
        let otp = otp_root()?;
        let elixir = resolve_elixir_root().ok_or(TestVmError::NoElixirRoot)?;
        Self::with_elixir_roots(otp, elixir)
    }

    /// Create a VM using explicit OTP and Elixir installation roots.
    ///
    /// `otp_root` must contain OTP applications below `lib`, and `elixir_root`
    /// must contain `lib/elixir/ebin`. No environment variables, executable
    /// lookup, or subprocesses are used. This makes the selected toolchain
    /// stable when tests run in parallel or under a build-system sandbox.
    ///
    /// This configures module resolution only. It does not start the
    /// application controller or the `:elixir` application.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use dreamvm_test::Vm;
    ///
    /// let mut vm = Vm::with_elixir_roots("/opt/otp", "/opt/elixir")?;
    /// let value = vm.eval_ex("Enum.sum([20, 22])")?;
    /// assert_eq!(vm.decode::<i64>(&value).unwrap(), 42);
    /// # Ok::<(), dreamvm_test::TestVmError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::EmptyOtpRoot`] when `otp_root` contains no usable
    /// application directories, or [`TestVmError::EmptyElixirRoot`] when
    /// `elixir_root` has no `lib/elixir/ebin` directory.
    pub fn with_elixir_roots(
        otp_root: impl AsRef<Path>,
        elixir_root: impl AsRef<Path>,
    ) -> Result<Self, TestVmError> {
        let otp_root = otp_root.as_ref();
        let elixir_root = elixir_root.as_ref();
        let otp_path = code_path_from_library_dirs(&[otp_root.join("lib")]);
        if otp_path.is_empty() {
            return Err(TestVmError::EmptyOtpRoot(otp_root.to_path_buf()));
        }
        if !elixir_root.join("lib/elixir/ebin").is_dir() {
            return Err(TestVmError::EmptyElixirRoot(elixir_root.to_path_buf()));
        }

        // ERL_LIBS is a `:`-separated list of LIBRARY dirs (each holding
        // `<app>/ebin` children) -- the code server's own rule, so OTP and Elixir
        // ride the same path with no second lookup rule.
        let path = code_path_from_library_dirs(&[otp_root.join("lib"), elixir_root.join("lib")]);
        let mut inner = dreamvm::Vm::new();
        inner.configure_code_path(path.clone());
        Ok(Self {
            inner,
            code_path: path,
            entry_modules: std::collections::HashSet::new(),
        })
    }

    /// Create a VM whose OTP code path comes from an explicit `root`'s
    /// `lib/*/ebin` directories.
    ///
    /// This has the same module-resolution behavior as [`Vm::with_otp`] but
    /// skips environment and `PATH` discovery.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::EmptyOtpRoot`] when `root` has no
    /// `lib/*/ebin` directories.
    pub fn with_otp_root(root: impl AsRef<Path>) -> Result<Self, TestVmError> {
        let root = root.as_ref();
        // Reuse the code server's ERL_LIBS rule: each library dir's `<app>/ebin`
        // children that exist on disk are added (code_server's
        // get_user_lib_dirs_1/1). `<root>/lib` is exactly such a library dir.
        let path = code_path_from_library_dirs(&[root.join("lib")]);
        if path.is_empty() {
            return Err(TestVmError::EmptyOtpRoot(root.to_path_buf()));
        }
        let mut inner = dreamvm::Vm::new();
        inner.configure_code_path(path.clone());
        Ok(Self {
            inner,
            code_path: path,
            entry_modules: std::collections::HashSet::new(),
        })
    }

    /// Load a `.beam` file from the filesystem into the module registry.
    ///
    /// # Errors
    ///
    /// [`TestVmError::Vm`] wrapping the underlying [`VmError`] (bad bytes, IR
    /// lowering failure).
    pub fn load(&mut self, path: impl AsRef<Path>) -> Result<(), TestVmError> {
        self.inner.load(path).map_err(TestVmError::from)
    }

    /// Load a `.beam` image from raw bytes (e.g. `include_bytes!` or a committed
    /// fixture) into the module registry.
    ///
    /// NIF wrapper modules are accepted. Their `load_nif/2` call is handled by
    /// DREAM and exported wrapper functions can dispatch to registered native
    /// implementations.
    ///
    /// # Errors
    ///
    /// [`TestVmError::Vm`] wrapping the underlying [`VmError`].
    pub fn load_beam(&mut self, bytes: &[u8]) -> Result<(), TestVmError> {
        self.inner.load_bytes(bytes).map_err(TestVmError::from)
    }

    /// Grant a construction-time test capability to the persistent scheduler
    /// this VM seeds. Empty by default, so a plain VM carries no
    /// capability-gated surface. `"clock"` admits the `dreamvm_test` clock verbs
    /// and installs the virtual clock; `"doubles"` admits `dreamvm_test:rust/2`.
    /// Call before [`LiveVm::start`]; [`LiveVm::start_with_virtual_clock`]
    /// enables `"clock"` for you.
    pub fn enable_test_capability(&mut self, tag: &'static str) {
        self.inner.enable_test_capability(tag);
    }

    /// Decode an owned result into a Rust value through the production
    /// [`Decode`] codec.
    ///
    /// This uses the same conversion as native application code.
    ///
    /// # Errors
    ///
    /// [`TestVmError::Decode`] when `term` does not match `T`'s shape.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn decode<T: Decode>(&self, term: &Term) -> Result<T, TestVmError> {
        T::decode(TermRef::new(term)).map_err(TestVmError::Decode)
    }

    /// Decode one selected process-independent owned result.
    ///
    /// The bounded decoder retains the exact owner until conversion finishes.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Decode`] for a typed shape mismatch or
    /// [`TestVmError::OwnedDecode`] for projection and capacity failures.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn decode<T: Decode>(&self, term: &OwnedTerm) -> Result<T, TestVmError> {
        live::decode_sink_message(term.clone())
    }

    /// Create a minimal VM, pass it to `f`, and return the closure's result.
    ///
    /// This is the expansion target of the [`macro@test`] attribute:
    /// `#[dreamvm_test::test] fn t(vm: &mut Vm) { .. }` expands to a plain
    /// `#[test]` that calls `Vm::boot_test`.
    ///
    /// The generated VM uses [`Vm::new`] and therefore has no OTP code path.
    /// Write a normal `#[test]` and call [`Vm::with_otp`] when OTP is required.
    pub fn boot_test<R>(f: impl FnOnce(&mut Vm) -> R) -> R {
        let mut vm = Vm::new();
        f(&mut vm)
    }

    /// Apply an exported `module:function` with owned arguments and return a
    /// process-independent owned result.
    ///
    /// The call may spawn processes, send messages, and receive. DREAM drives
    /// the scheduler until the entry process returns or fails.
    ///
    /// This method has no per-call deadline. A non-returning entry keeps the
    /// call running until the test runner stops it. Use
    /// [`Vm::call_with_timeout`] when the test needs a bounded call.
    ///
    /// The entry `module` must already be loaded (via [`Vm::load`] /
    /// [`Vm::load_beam`]); lazy-load from the OTP code path covers *callees*
    /// reached during execution, not the entry module itself. To evaluate a
    /// bare OTP expression, use [`Vm::eval_erl`].
    ///
    /// # Errors
    ///
    /// [`TestVmError::Vm`] wrapping [`VmError::UnknownModule`],
    /// [`VmError::UnknownFunction`], or [`VmError::CallError`] (an uncaught
    /// exception).
    pub fn call(
        &self,
        module: &str,
        function: &str,
        #[cfg(not(feature = "term-heap-kernel-migration"))] args: &[Term],
        #[cfg(feature = "term-heap-kernel-migration")] args: &[OwnedTerm],
    ) -> Result<dreamvm::VmRunValue, TestVmError> {
        self.inner
            .run_scheduled(module, function, args)
            .map_err(TestVmError::from)
    }

    /// Apply a loaded entry with portable ETF values as arguments.
    ///
    /// This is useful for fixture tests that construct binaries, tuples, or
    /// lists in Rust. The selected scheduler validates each portable value and
    /// installs it into the entry process before execution. The result is an
    /// exact [`OwnedTerm`].
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Vm`] when the entry or an argument cannot be
    /// admitted, or when the BEAM process raises.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn call_etf(
        &self,
        module: &str,
        function: &str,
        args: &[erly_etf::Term],
    ) -> Result<OwnedTerm, TestVmError> {
        self.inner
            .run_scheduled_etf(module, function, args)
            .map_err(TestVmError::from)
    }

    /// Apply an exported `module:function` with a deadline.
    ///
    /// The call runs on a fresh scheduler runtime. `timeout` starts before that
    /// runtime is constructed and covers eval ingress, execution, and the reply
    /// wait. When the budget elapses, DREAM cancels the transient eval process,
    /// stops and joins the scheduler, and begins releasing its owned async
    /// runtime before returning [`TestVmError::CallTimeout`]. The scheduler and
    /// its VM process state cannot continue behind a later assertion on this
    /// `Vm`.
    ///
    /// The deadline is cooperative. BEAM code is checked at scheduler slot
    /// boundaries, but scheduler startup, a native operation that blocks inside
    /// one slot, and teardown can delay the return beyond `timeout`. Native work
    /// already handed to an OS thread or an uncancellable blocking pool follows
    /// that facility's cancellation contract. This method never detaches a
    /// still-running scheduler to make the deadline appear exact.
    ///
    /// Unlike [`Vm::call`], the deadline-bearing path uses the persistent eval
    /// boundary internally. A module available on the configured code path may
    /// therefore be loaded as the entry module; modules loaded explicitly on
    /// this `Vm` remain available as usual.
    /// The selected runtime accepts and returns [`OwnedTerm`] values at this
    /// boundary.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::CallTimeout`] when the deadline elapses,
    /// [`TestVmError::Eval`] when the entry raises or cannot be dispatched, or
    /// [`TestVmError::SchedulerStopped`] if the fresh scheduler stops before it
    /// can report an outcome.
    ///
    /// # Panics
    ///
    /// Panics when called from a Tokio async execution context. This is a
    /// blocking test helper; call it from an ordinary test thread or move it to
    /// `tokio::task::spawn_blocking`.
    pub fn call_with_timeout(
        &self,
        module: &str,
        function: &str,
        #[cfg(not(feature = "term-heap-kernel-migration"))] args: &[Term],
        #[cfg(feature = "term-heap-kernel-migration")] args: &[OwnedTerm],
        timeout: std::time::Duration,
    ) -> Result<dreamvm::VmRunValue, TestVmError> {
        let started = std::time::Instant::now();
        let runtime = dreamvm_host_runtime::SchedulerRuntime::spawn(
            self.inner.build_persistent_scheduler()?,
        )?;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let args = args.iter().map(dreamvm_nif::OwnedTerm::from_raw).collect();
        #[cfg(feature = "term-heap-kernel-migration")]
        let args = args.to_vec();
        let remaining = timeout.saturating_sub(started.elapsed());
        let result = runtime
            .node()
            .eval_terms_blocking(module, function, args, remaining);

        // `SchedulerRuntime::drop` sets the stop flag and joins the scheduler
        // thread before releasing its owned Tokio runtime. Do this before
        // exposing the outcome so a timeout never leaves this scheduler or its
        // VM process table executing behind the next assertion. Work already
        // handed to an external thread follows that thread's own cancellation
        // contract; stopping the VM cannot preempt arbitrary host code.
        drop(runtime);

        match result {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Ok(term) => Ok(term.into_raw()),
            #[cfg(feature = "term-heap-kernel-migration")]
            Ok(term) => Ok(term),
            Err(EvalError::Timeout) => Err(TestVmError::CallTimeout { timeout }),
            Err(EvalError::VmStopped) => Err(TestVmError::SchedulerStopped),
            Err(error) => Err(TestVmError::Eval(error)),
        }
    }

    // -----------------------------------------------------------------------
    // Inline Erlang source
    // -----------------------------------------------------------------------

    /// Compile an Erlang module with OTP compiler modules running inside DREAM.
    ///
    /// ```no_run
    /// # use dreamvm_test::Vm;
    /// let mut vm = Vm::with_otp().unwrap();
    /// let m = vm.compile_erl("-module(probe).\n-export([go/0]).\ngo() -> ok.\n").unwrap();
    /// assert_eq!(m.module, "probe");
    /// ```
    ///
    /// Use [`Vm::load_erl`] when you want it loaded as well (the usual case).
    ///
    /// Code compiled by the VM under test is not an independent compatibility
    /// reference. Do not use these bytes as a differential oracle or as a
    /// replacement for committed `.beam` fixtures produced by the pinned OTP
    /// toolchain.
    ///
    /// Requires an OTP code path ([`Vm::with_otp`] /
    /// [`Vm::with_otp_root`]).
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlSyntax`] (scan/parse), [`TestVmError::ErlCompile`]
    /// (the compiler's own diagnostics), or
    /// [`TestVmError::ModuleNotOnCodePath`] on a VM without an OTP code path.
    pub fn compile_erl(&mut self, src: &str) -> Result<Compiled, TestVmError> {
        source::compile_erl(self, src)
    }

    /// [`Vm::compile_erl`] + [`Vm::load_beam`]: compile inline Erlang module
    /// source and load it into this VM, ready to [`call`](Vm::call).
    ///
    /// ```no_run
    /// # use dreamvm_test::{OwnedTerm, Vm};
    /// let mut vm = Vm::with_otp().unwrap();
    /// vm.load_erl("-module(adder).\n-export([add/2]).\nadd(A, B) -> A + B.\n").unwrap();
    /// let sum = vm.call(
    ///     "adder",
    ///     "add",
    ///     &[OwnedTerm::portable_small(2).unwrap(), OwnedTerm::portable_small(3).unwrap()],
    /// ).unwrap();
    /// assert_eq!(vm.decode::<i64>(&sum).unwrap(), 5);
    /// ```
    ///
    /// # Errors
    ///
    /// As [`Vm::compile_erl`], plus [`TestVmError::Vm`] if the freshly compiled
    /// image fails to load.
    pub fn load_erl(&mut self, src: &str) -> Result<Compiled, TestVmError> {
        let compiled = self.compile_erl(src)?;
        self.inner.load_bytes(&compiled.bytes)?;
        Ok(compiled)
    }

    /// Evaluate an Erlang expression sequence through the installed `erl_eval`
    /// module. The source uses the `erl -eval` shape and ends with a period.
    ///
    /// ```no_run
    /// # use dreamvm_test::Vm;
    /// let mut vm = Vm::with_otp().unwrap();
    /// let v = vm.eval_erl("lists:sum([1, 2, 3]).").unwrap();
    /// assert_eq!(vm.decode::<i64>(&v).unwrap(), 6);
    /// ```
    ///
    /// Eval runs a tree-walking interpreter on top of the VM and is intended
    /// for short test expressions. Use compiled modules for benchmarks.
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlSyntax`], [`TestVmError::ErlEval`], or
    /// [`TestVmError::Vm`] if the expression raised.
    pub fn eval_erl(&mut self, src: &str) -> Result<dreamvm::VmRunValue, TestVmError> {
        source::eval_erl(self, src, &[])
    }

    /// [`Vm::eval_erl`] with Rust-supplied variables pre-bound, so a test can
    /// hand a term it already holds (a pid, a big payload) straight to the
    /// inline snippet instead of spelling it as source text.
    ///
    /// ```no_run
    /// # use dreamvm_test::{OwnedTerm, Vm};
    /// let mut vm = Vm::with_otp().unwrap();
    /// let v = vm
    ///     .eval_erl_with("X + 1.", &[("X", OwnedTerm::portable_small(41).unwrap())])
    ///     .unwrap();
    /// assert_eq!(vm.decode::<i64>(&v).unwrap(), 42);
    /// ```
    ///
    /// # Errors
    ///
    /// As [`Vm::eval_erl`].
    pub fn eval_erl_with(
        &mut self,
        src: &str,
        #[cfg(not(feature = "term-heap-kernel-migration"))] bindings: &[(&str, Term)],
        #[cfg(feature = "term-heap-kernel-migration")] bindings: &[(&str, OwnedTerm)],
    ) -> Result<dreamvm::VmRunValue, TestVmError> {
        source::eval_erl(self, src, bindings)
    }

    /// Evaluate an Elixir expression through the installed
    /// `Code.eval_string/2`. Requires [`Vm::with_elixir`].
    ///
    /// ```no_run
    /// # use dreamvm_test::Vm;
    /// let mut vm = Vm::with_elixir().unwrap();
    /// let value = vm.eval_ex("Enum.sum([1, 2, 3])").unwrap();
    /// assert_eq!(vm.decode::<i64>(&value).unwrap(), 6);
    /// ```
    ///
    /// # Limitations
    ///
    /// Calls, bindings, interpolation, and other expressions work. Module
    /// definitions do not: `defmodule` and `Code.compile_string/1` require the
    /// `elixir_config` ETS table created when the `:elixir` application starts,
    /// while this constructor only configures a code path. There is therefore
    /// no Elixir equivalent of [`Vm::load_erl`] yet.
    ///
    /// Like [`Vm::eval_erl`], this is intended for short test expressions, not
    /// benchmarks.
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlEval`] on an unexpected shape, [`TestVmError::Vm`] if
    /// the snippet raised (Elixir's own `CompileError` for bad syntax).
    pub fn eval_ex(&mut self, src: &str) -> Result<dreamvm::VmRunValue, TestVmError> {
        source::eval_ex(self, src, &[])
    }

    /// [`Vm::eval_ex`] with Rust-supplied variables pre-bound (the `Code.eval_string/2`
    /// binding keyword list).
    ///
    /// ```no_run
    /// # use dreamvm_test::{OwnedTerm, Vm};
    /// let mut vm = Vm::with_elixir().unwrap();
    /// let v = vm.eval_ex_with("x + 2", &[("x", OwnedTerm::portable_small(40).unwrap())]).unwrap();
    /// assert_eq!(vm.decode::<i64>(&v).unwrap(), 42);
    /// ```
    ///
    /// # Errors
    ///
    /// As [`Vm::eval_ex`].
    pub fn eval_ex_with(
        &mut self,
        src: &str,
        #[cfg(not(feature = "term-heap-kernel-migration"))] bindings: &[(&str, Term)],
        #[cfg(feature = "term-heap-kernel-migration")] bindings: &[(&str, OwnedTerm)],
    ) -> Result<dreamvm::VmRunValue, TestVmError> {
        source::eval_ex(self, src, bindings)
    }

    /// Pass the configured VM into the persistent test runtime.
    pub(crate) fn into_inner(self) -> dreamvm::Vm {
        self.inner
    }

    /// Pre-load an OTP module so it can be a `run_scheduled` ENTRY module.
    ///
    /// The scheduler's lazy code-load covers CALLEES, not the entry module, so
    /// the inline-source pipeline (whose entries are `erl_scan` / `erl_parse` /
    /// `compile` / `erl_eval`) must put them in the registry itself. Bytes come
    /// from [`CodePath::resolve_module`] -- the code server's own lookup, not
    /// a second discovery path.
    fn ensure_entry_module(&mut self, module: &str) -> Result<(), TestVmError> {
        if self.entry_modules.contains(module) {
            return Ok(());
        }
        let atom: erly_symbols::Atom = module
            .parse()
            .map_err(|_| TestVmError::ModuleNotOnCodePath(module.to_string()))?;
        let resolved = self
            .code_path
            .resolve_module(&atom)?
            .ok_or_else(|| TestVmError::ModuleNotOnCodePath(module.to_string()))?;
        self.inner.load_bytes(&resolved.bytes)?;
        self.entry_modules.insert(module.to_string());
        Ok(())
    }
}

fn code_path_from_library_dirs(library_dirs: &[PathBuf]) -> CodePath {
    CodePath::from_sources(&CodePathSources {
        library_dirs: library_dirs.to_vec(),
        ..Default::default()
    })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl source::TermCall for Vm {
    fn call_terms(
        &mut self,
        module: &str,
        function: &str,
        args: Vec<Term>,
    ) -> Result<Term, TestVmError> {
        self.ensure_entry_module(module)?;
        self.call(module, function, &args)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl source::TermCall for Vm {
    fn call_terms(
        &mut self,
        module: &str,
        function: &str,
        args: Vec<source::SourceArg>,
    ) -> Result<OwnedTerm, TestVmError> {
        self.ensure_entry_module(module)?;
        let args = args
            .into_iter()
            .map(source::SourceArg::into_etf)
            .collect::<Result<Vec<_>, _>>()?;
        self.inner
            .run_scheduled_etf(module, function, &args)
            .map_err(TestVmError::from)
    }
}

// ---------------------------------------------------------------------------
// Oracle replay
// ---------------------------------------------------------------------------

/// Replay a committed differential oracle against a [`Vm`].
///
/// The TOML file contains a `[provenance]` table and `[[entries]]`. Each entry
/// provides `args` plus either `expected_value` or `expected_exception`.
/// Arguments are applied to the supplied `module:function` and compared with
/// the expected result.
///
/// The oracle format does not store its module or function, so callers provide
/// both once for the entire file.
///
/// This function reads and applies an existing oracle. It does not invoke OTP
/// or compare the recorded provenance with a toolchain pin; generation and
/// provenance checks belong to the project that commits the oracle.
///
/// # Examples
///
/// ```no_run
/// use dreamvm_test::{Vm, replay};
///
/// let mut vm = Vm::new();
/// let beam = std::fs::read("tests/fixtures/math.beam")?;
/// vm.load_beam(&beam)?;
/// replay(&vm, "math", "double", "tests/oracles/math-double.toml")?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns [`TestVmError::OracleIo`] when the file cannot be read,
/// [`TestVmError::OracleParse`] when its TOML is invalid, or
/// [`TestVmError::OracleArg`] when an argument cannot be parsed.
///
/// # Panics
///
/// Panics when an actual value or exception differs from the oracle. Call this
/// function from a test.
pub fn replay(
    vm: &Vm,
    module: &str,
    function: &str,
    oracle_path: impl AsRef<Path>,
) -> Result<(), TestVmError> {
    let oracle = dreamvm_test_harness::load_oracle(oracle_path).map_err(|error| match error {
        dreamvm_test_harness::HarnessError::OracleIo(source) => TestVmError::OracleIo(source),
        dreamvm_test_harness::HarnessError::OracleParse(source) => TestVmError::OracleParse(source),
        dreamvm_test_harness::HarnessError::FixtureNotFound(_)
        | dreamvm_test_harness::HarnessError::VmError(_) => {
            unreachable!("load_oracle only reads and decodes an oracle file")
        }
    })?;

    for entry in &oracle.entries {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let mut args: Vec<Term> = Vec::with_capacity(entry.args.len());
        #[cfg(feature = "term-heap-kernel-migration")]
        let mut args: Vec<erly_etf::Term> = Vec::with_capacity(entry.args.len());
        for raw in &entry.args {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let term = dreamvm_test_harness::parse_term_notation(raw).map_err(|e| {
                TestVmError::OracleArg {
                    entry: entry.name.clone(),
                    arg: raw.clone(),
                    msg: e.to_string(),
                }
            })?;
            #[cfg(feature = "term-heap-kernel-migration")]
            let term = dreamvm_test_harness::parse_etf_term_notation(raw).map_err(|e| {
                TestVmError::OracleArg {
                    entry: entry.name.clone(),
                    arg: raw.clone(),
                    msg: e.to_string(),
                }
            })?;
            args.push(term);
        }

        // Wrap the result in the harness's CallResult so the single canonical
        // assertion path (value / exception-class / reason) does the checking.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let result = vm.inner.run_scheduled(module, function, &args);
        #[cfg(feature = "term-heap-kernel-migration")]
        let result = vm.inner.run_scheduled_etf(module, function, &args);
        let call_result = dreamvm_test_harness::CallResult { result };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        dreamvm_test_harness::assert_matches_oracle(&call_result, entry);
        #[cfg(feature = "term-heap-kernel-migration")]
        dreamvm_test_harness::assert_matches_oracle(call_result, entry);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// OTP root discovery
// ---------------------------------------------------------------------------

/// Find the OTP installation used by the test facade.
///
/// Discovery checks `DREAM_OTP_ROOT` first, then asks the `erl` on `PATH` for
/// `code:root_dir()`. This is useful when a test needs an OTP resource that is
/// outside [`Vm`]'s code-loading surface, such as an application data file or
/// a reference-tool executable.
///
/// # Errors
///
/// Returns [`TestVmError::NoOtpRoot`] when neither source identifies a usable
/// OTP installation.
///
pub fn otp_root() -> Result<PathBuf, TestVmError> {
    dreamvm_test_toolchain::OtpInstallation::discover()
        .map(|installation| installation.root().to_path_buf())
        .map_err(|_| TestVmError::NoOtpRoot)
}

/// Find an OTP application's `ebin` directory.
///
/// `app` is the application name without a version suffix, such as `kernel`,
/// `stdlib`, or `xmerl`. Both `<app>/ebin` and `<app>-<version>/ebin` layouts
/// are accepted beneath the selected OTP root.
///
/// # Errors
///
/// Returns [`TestVmError::NoOtpRoot`] when no OTP installation is available,
/// or [`TestVmError::NoOtpApplication`] when the named application is absent.
///
pub fn otp_app_ebin(app: &str) -> Result<PathBuf, TestVmError> {
    let root = otp_root()?;
    let installation = dreamvm_test_toolchain::OtpInstallation::from_root(&root)
        .map_err(|_| TestVmError::NoOtpRoot)?;
    installation
        .app_ebin(app)
        .map_err(|_| TestVmError::NoOtpApplication {
            app: app.to_owned(),
            root,
        })
}

/// Resolve the Elixir installation root: `DREAM_ELIXIR_ROOT` first, else the
/// `elixir` on `PATH`.
fn resolve_elixir_root() -> Option<PathBuf> {
    dreamvm_test_toolchain::ElixirInstallation::discover()
        .ok()
        .map(|installation| installation.root().to_path_buf())
}
