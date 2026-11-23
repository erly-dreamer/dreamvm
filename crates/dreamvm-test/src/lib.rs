#![forbid(unsafe_code)]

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
//! use dreamvm_test::Vm;
//!
//! let mut vm = Vm::new();
//! let beam = std::fs::read("tests/fixtures/calculator.beam")?;
//! vm.load_beam(&beam)?;
//! let sum: i64 = vm.call_typed("calculator", "add", (20_i64, 22_i64))?;
//! assert_eq!(sum, 42);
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
//! scheduler, mailbox, registration, and codec paths, so a green test exercises
//! the same runtime an application embeds. There is no mock VM and no second
//! wire format.
//!
//! # Main entry points
//!
//! - [`Vm`] collects modules and a code path, then completes one
//!   `module:function/arity` call at a time. Each call starts a fresh runtime,
//!   so processes spawned during one call do not survive to the next.
//! - [`LiveVm`] keeps one runtime alive across operations, for tests that need
//!   persistent processes, registered names, message assertions, or inline code
//!   that calls a native service.
//! - [`stub_server`] installs a typed closure as a registered gen-server using
//!   the normal runtime paths.
//! - [`SimVm`] runs modules on seed-deterministic simulated schedulers with
//!   virtual time; [`assert_deterministic_across_seeds`] checks that a scenario
//!   does not depend on scheduling.
//! - [`replay`] applies a committed TOML oracle to one loaded function;
//!   [`OtpOracle`] and [`Vm::assert_matches_otp`] run live differential checks
//!   against a warm canonical C-BEAM worker pool.
//! - [`TestCluster`] boots a hermetic in-process full mesh of distribution
//!   nodes for membership, partition, and message-fault tests.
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
//! function and compares the exact result or exception:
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
//!   at runtime; `dreamvm-test` wraps the same runtime for the test side.
//! - [`test`] (from `dreamvm-test-macro`) supplies the `#[dreamvm_test::test]`
//!   attribute for minimal, `otp`, `elixir`, and deterministic `sim` tests
//!   across [`Vm`], [`LiveVm`], and [`SimVm`].
//! - [`OwnedTerm`] carries call inputs and results independently of any process
//!   heap. The [`Encode`] / [`Decode`] / [`Request`] derives use the same
//!   conversion as application code.
//!
//! # Runtime stance and limitations
//!
//! [`Vm::new`] and [`LiveVm::new`] have no OTP code path. The `with_otp`
//! constructors discover an OTP installation from `DREAM_OTP_ROOT` or `erl` on
//! `PATH`; [`Vm::with_otp_root`] and [`LiveVm::with_otp_root`] select one
//! explicitly. The `with_elixir` constructors also use `DREAM_ELIXIR_ROOT` or
//! `elixir` on `PATH`; [`Vm::with_elixir_roots`] and
//! [`LiveVm::with_elixir_roots`] accept both installations explicitly. These
//! modes make modules available; [`Vm::start_application`] starts an
//! application at boot, and the `LiveVm` Elixir constructors start `elixir`.
//!
//! Call deadlines are cooperative. A native operation that blocks inside one
//! scheduler slot cannot be preempted; keep a test-runner timeout as a final
//! bound for native code under test. Only [`SimVm`] has virtual time.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use dreamvm_core_code::{CodePath, CodePathSources};

mod cluster;
mod live;
mod oracle;
mod sim;
mod source;

pub use cluster::{TestCapability, TestCluster, TestClusterConfig, TestClusterError};
/// Embedded archive handle accepted by [`Vm::with_embedded_archives`].
pub use dreamvm_core_code::EmbeddedArchive;
/// Cluster members and their configuration, as [`TestCluster`] exposes them.
pub use dreamvm_node::{CoreDreamNode, CoreNodesKind, LocalClusterNodeConfig};
pub use live::{LiveVm, StubServerError, stub_server};
pub use oracle::{DifferentialOutcome, OracleCallOutcome, OtpOracle};
pub use sim::{
    SimVm, assert_deterministic_across_seeds, assert_resource_live_count,
    assert_resource_live_delta, live_resource_count,
};
pub use source::Compiled;

/// Why the embedded runtime refused to start.
pub use dreamvm_host_runtime::BootError;
/// Structured failure from evaluating a function on a running VM.
pub use dreamvm_host_runtime::EvalError;
/// Outcome of stopping a [`LiveVm`].
pub use dreamvm_host_runtime::ShutdownOutcome;
/// Host handles exposed by [`LiveVm`] and [`stub_server`].
pub use dreamvm_host_runtime::{Node, ProcessHandle};
/// Exception class carried by [`OracleCallOutcome::Raised`] and [`EvalError::Raised`].
pub use dreamvm_nif::ExceptionClass;
/// Process-independent BEAM value used for call inputs and results.
pub use dreamvm_nif::OwnedTerm;
/// Codec traits and derives, and the request-to-reply association used by
/// typed servers.
pub use dreamvm_nif::{Decode, DecodeError, Encode, EncodeError, Request};
/// Structured TOML error returned when an oracle file cannot be decoded.
pub use dreamvm_test_harness::OracleParseError;
/// The `#[dreamvm_test::test]` attribute (see [`Vm::boot_test`]).
pub use dreamvm_test_macro::test;
/// Failure communicating with the canonical C-BEAM oracle pool.
pub use dreamvm_test_toolchain::{OtpOracleError, OtpToolchainError};
/// Atom, pid, and node-name identities used by the test facade.
pub use erly_symbols::{Atom, NodeName, Pid};

/// Deadline applied by [`Vm::call`] and the stateless inline-source helpers.
const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Errors returned while preparing or running a test VM.
///
/// [`replay`] returns these errors for setup failures. A replayed result that
/// differs from its oracle is an assertion failure and panics.
#[derive(Debug, thiserror::Error)]
pub enum TestVmError {
    /// The embedded runtime could not start.
    #[error("the test VM could not start: {0}")]
    Boot(#[source] Box<BootError>),

    /// A `.beam` file could not be read.
    #[error("could not read a .beam file: {0}")]
    BeamRead(#[source] std::io::Error),

    /// A `.beam` image failed validation or its `-on_load` hook failed.
    #[error("could not load a .beam module: {0}")]
    BeamLoad(String),

    /// A call raised, named a missing function, or could not cross the codec.
    #[error("eval error: {0}")]
    Eval(#[from] EvalError),

    /// A deadline-bearing call did not finish in time.
    #[error("VM call did not finish within {timeout:?}")]
    CallTimeout {
        /// The deadline the caller supplied.
        timeout: Duration,
    },

    /// A [`SimVm`] entry raised an exception.
    #[error("simulated call raised {class}:{reason}")]
    Raised {
        /// Exception class: `error`, `exit`, or `throw`.
        class: String,
        /// The reason atom, or a rendering of a compound reason.
        reason: String,
    },

    /// A [`SimVm`] entry had not returned within its turn budget.
    #[error("simulated call {module}:{function} did not finish within {max_turns} turns")]
    SimDidNotFinish {
        /// Entry module.
        module: String,
        /// Entry function.
        function: String,
        /// The caller's turn budget.
        max_turns: usize,
    },

    /// A process the facade needs could not start.
    #[error("could not start test process {0}")]
    Spawn(String),

    /// A Rust value could not be encoded as a BEAM term.
    #[error("encode error: {0}")]
    Encode(#[from] EncodeError),

    /// A term did not match the requested Rust type.
    #[error("decode error: {0}")]
    Decode(#[from] DecodeError),

    /// A name is not a valid BEAM atom.
    #[error("invalid atom name: {0}")]
    InvalidAtomName(#[from] erly_symbols::AtomError),

    /// No message reached the [`LiveVm`] sink before the caller's deadline.
    #[error("no sink message arrived within {timeout:?}")]
    ReceiveTimeout {
        /// The deadline supplied to [`LiveVm::receive`].
        timeout: Duration,
    },

    /// The [`LiveVm`] message sink has stopped.
    #[error("the LiveVm message sink has stopped")]
    SinkStopped,

    /// The pid does not belong to this VM.
    #[error("{0:?} is not a local process of this VM")]
    NotLocalPid(Pid),

    /// The VM stopped before accepting an operation.
    #[error("the VM scheduler has stopped")]
    SchedulerStopped,

    /// [`Vm::with_otp`] found no OTP install: `DREAM_OTP_ROOT` is unset and no
    /// usable `erl` answered `code:root_dir()` on `PATH`.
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

    /// [`Vm::with_elixir`] found no Elixir install: `DREAM_ELIXIR_ROOT` is
    /// unset and no usable `elixir` answered on `PATH`.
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
    OracleIo(#[source] std::io::Error),

    /// The oracle file failed to parse as the committed TOML format.
    #[error("oracle parse error: {0}")]
    OracleParse(#[from] OracleParseError),

    /// An oracle entry's argument could not be parsed as a term.
    #[error("oracle entry {entry:?}: cannot parse argument {arg:?}: {msg}")]
    OracleArg {
        /// The offending entry's `name`.
        entry: String,
        /// The raw argument text that failed to parse.
        arg: String,
        /// The parser's message.
        msg: String,
    },

    /// Inline Erlang source did not scan or parse. The message is the reporting
    /// OTP module's own `format_error/1` text, prefixed with the location.
    #[error("erlang syntax error: {0}")]
    ErlSyntax(String),

    /// `compile:forms/2` rejected the inline module. The message uses each OTP
    /// reporting module's `format_error/1` text, one error per line.
    #[error("erlang compile error:\n{0}")]
    ErlCompile(String),

    /// An evaluation returned an unexpected shape.
    #[error("erlang eval error: {0}")]
    ErlEval(String),

    /// An OTP module the inline-source helpers need (`erl_scan`, `erl_parse`,
    /// `compile`, `erl_eval`, or `'Elixir.Code'`) is not on this VM's code
    /// path. Use [`Vm::with_otp`] or [`Vm::with_elixir`] rather than
    /// [`Vm::new`].
    #[error(
        "module {0} is not on the VM's code path: the inline-source helpers need \
         an OTP code path (use Vm::with_otp / Vm::with_otp_root)"
    )]
    ModuleNotOnCodePath(String),

    /// Failure from the live canonical C-BEAM differential oracle pool.
    #[error("live OTP oracle error: {0}")]
    Oracle(#[from] OtpOracleError),
}

impl From<BootError> for TestVmError {
    fn from(error: BootError) -> Self {
        Self::Boot(Box::new(error))
    }
}

// ---------------------------------------------------------------------------
// Vm facade
// ---------------------------------------------------------------------------

/// An embedded VM for module calls and inline source tests.
///
/// A `Vm` holds the modules and code path a test configures. Each
/// [`Vm::call`] starts a fresh runtime with those modules, applies one function,
/// and stops the runtime again, so calls cannot observe each other's processes.
/// Use [`LiveVm`] when processes must remain alive between operations, and
/// [`LiveVm::start`] to carry this configuration into one.
#[derive(Clone, Default)]
pub struct Vm {
    modules: Vec<(String, Vec<u8>)>,
    library_dirs: Vec<PathBuf>,
    embedded_archives: Vec<EmbeddedArchive>,
    applications: Vec<String>,
}

impl Vm {
    /// Create a VM with no modules and no OTP code path.
    ///
    /// Use this for self-contained bytecode. Calls into modules such as
    /// `lists`, `gen_server`, or `proc_lib` fail because they cannot be
    /// resolved. Use [`Vm::with_otp`] when the module under test calls OTP.
    /// [`Default::default`] is equivalent.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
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
        Self::with_otp_root(otp_root()?)
    }

    /// Create a VM whose OTP code path comes from an explicit `root`'s
    /// `lib/*/ebin` directories.
    ///
    /// This has the same module-resolution behavior as [`Vm::with_otp`] but
    /// skips environment and `PATH` discovery.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::EmptyOtpRoot`] when `root` has no `lib/*/ebin`
    /// directories.
    pub fn with_otp_root(root: impl AsRef<Path>) -> Result<Self, TestVmError> {
        let root = root.as_ref();
        let otp_lib = root.join("lib");
        if code_path(std::slice::from_ref(&otp_lib), &[]).is_empty() {
            return Err(TestVmError::EmptyOtpRoot(root.to_path_buf()));
        }
        Ok(Self {
            modules: Vec::new(),
            library_dirs: vec![otp_lib],
            embedded_archives: Vec::new(),
            applications: Vec::new(),
        })
    }

    /// Create a VM whose code path serves modules from one or more in-memory
    /// [`EmbeddedArchive`]s (such as embedded OTP or Elixir runtime archives).
    ///
    /// Archives are installed onto [`Vm::call`], [`LiveVm::start`], and
    /// [`replay`] code paths without auto-starting `kernel` or `stdlib`, and are
    /// hashed into the inline-source compilation cache fingerprint.
    #[must_use]
    pub fn with_embedded_archives(archives: impl IntoIterator<Item = EmbeddedArchive>) -> Self {
        Self {
            modules: Vec::new(),
            library_dirs: Vec::new(),
            embedded_archives: archives.into_iter().collect(),
            applications: Vec::new(),
        }
    }

    /// Create a hermetic VM backed by the build-time embedded OTP archive
    /// (`feature = "embedded-otp"`), requiring no on-disk Erlang installation.
    ///
    /// # Panics
    ///
    /// Panics if the `embedded-otp` archive is empty.
    #[cfg(feature = "embedded-otp")]
    #[must_use]
    pub fn with_embedded_otp() -> Self {
        let otp = dreamvm_embedded_bundles::embedded_otp()
            .expect("`embedded-otp` feature must provide a non-empty OTP archive");
        Self::with_embedded_archives([otp])
    }

    /// Create a hermetic VM backed by the build-time embedded OTP and Elixir
    /// archives (`feature = "embedded-elixir"`), requiring no on-disk Erlang or
    /// Elixir installation.
    ///
    /// # Panics
    ///
    /// Panics if either embedded archive is empty.
    #[cfg(feature = "embedded-elixir")]
    #[must_use]
    pub fn with_embedded_elixir() -> Self {
        let otp = dreamvm_embedded_bundles::embedded_otp()
            .expect("`embedded-elixir` feature must provide a non-empty OTP archive");
        let elixir = dreamvm_embedded_bundles::embedded_elixir()
            .expect("`embedded-elixir` feature must provide a non-empty Elixir archive");
        Self::with_embedded_archives([otp, elixir])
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
    /// [`TestVmError::NoElixirRoot`] when Elixir discovery fails, or the errors
    /// of [`Vm::with_elixir_roots`].
    pub fn with_elixir() -> Result<Self, TestVmError> {
        Self::with_elixir_roots(otp_root()?, elixir_root()?)
    }

    /// Create a VM using explicit OTP and Elixir installation roots.
    ///
    /// `otp_root` must contain OTP applications below `lib`, and `elixir_root`
    /// must contain `lib/elixir/ebin`. No environment variables, executable
    /// lookup, or subprocesses are used. This keeps the selected toolchain
    /// stable when tests run in parallel or under a build-system sandbox.
    ///
    /// This configures module resolution only. Add
    /// [`Vm::start_application`]`("elixir")` to define modules from source.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use dreamvm_test::Vm;
    ///
    /// let vm = Vm::with_elixir_roots("/opt/otp", "/opt/elixir")?;
    /// let value = vm.eval_ex("Enum.sum([20, 22])")?;
    /// assert_eq!(vm.decode::<i64>(&value)?, 42);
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
        let mut vm = Self::with_otp_root(otp_root)?;
        let elixir_root = elixir_root.as_ref();
        if !elixir_root.join("lib/elixir/ebin").is_dir() {
            return Err(TestVmError::EmptyElixirRoot(elixir_root.to_path_buf()));
        }
        vm.library_dirs.push(elixir_root.join("lib"));
        Ok(vm)
    }

    /// Read a `.beam` file and add it to the modules every call starts with.
    ///
    /// # Errors
    ///
    /// [`TestVmError::BeamRead`] when the file cannot be read and
    /// [`TestVmError::BeamLoad`] when it is not a valid module.
    pub fn load(&mut self, path: impl AsRef<Path>) -> Result<(), TestVmError> {
        let bytes = std::fs::read(path).map_err(TestVmError::BeamRead)?;
        self.load_beam(&bytes)
    }

    /// Validate a `.beam` image and add it to the modules every call starts
    /// with.
    ///
    /// NIF wrapper modules are accepted. Their `load_nif/2` call is handled by
    /// DREAM and exported wrapper functions dispatch to registered native
    /// implementations.
    ///
    /// # Errors
    ///
    /// [`TestVmError::BeamLoad`] when `bytes` is not a valid module.
    pub fn load_beam(&mut self, bytes: &[u8]) -> Result<(), TestVmError> {
        let name = validate_and_extract_beam_module_name(bytes)?;
        self.modules.push((name, bytes.to_vec()));
        Ok(())
    }

    /// Start `application` and its dependencies when the runtime boots, as
    /// `application:ensure_all_started/1` does.
    ///
    /// The application must be on the code path. [`LiveVm::with_elixir`]
    /// uses this to start `elixir`, which `defmodule` needs.
    #[must_use]
    pub fn start_application(mut self, application: impl Into<String>) -> Self {
        let application = application.into();
        if !self.applications.contains(&application) {
            self.applications.push(application);
        }
        self
    }

    /// Decode a call result as a Rust value.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Decode`] when the term does not match `T`.
    pub fn decode<T>(&self, term: &OwnedTerm) -> Result<T, TestVmError>
    where
        T: for<'a> Decode<'a>,
    {
        Ok(term.decode()?)
    }

    /// Create a minimal VM, pass it to `f`, and return the closure's result.
    ///
    /// This is the expansion target of `#[dreamvm_test::test]` on `&mut Vm`.
    pub fn boot_test<R>(f: impl FnOnce(&mut Vm) -> R) -> R {
        f(&mut Vm::new())
    }

    /// Create an OTP-backed VM via [`Vm::with_otp`], pass it to `f`, and return
    /// the closure's result.
    ///
    /// This is the expansion target of `#[dreamvm_test::test(otp)]` on `&mut Vm`.
    ///
    /// # Panics
    ///
    /// Panics if [`Vm::with_otp`] cannot locate a usable OTP installation.
    pub fn boot_test_otp<R>(f: impl FnOnce(&mut Vm) -> R) -> R {
        let mut vm = Vm::with_otp().unwrap_or_else(|error| panic!("boot test VM: {error}"));
        f(&mut vm)
    }

    /// Create an OTP + Elixir-backed VM via [`Vm::with_elixir`], pass it to
    /// `f`, and return the closure's result.
    ///
    /// This is the expansion target of `#[dreamvm_test::test(elixir)]` on
    /// `&mut Vm`.
    ///
    /// # Panics
    ///
    /// Panics if [`Vm::with_elixir`] cannot locate usable OTP and Elixir
    /// installations.
    pub fn boot_test_elixir<R>(f: impl FnOnce(&mut Vm) -> R) -> R {
        let mut vm = Vm::with_elixir().unwrap_or_else(|error| panic!("boot test VM: {error}"));
        f(&mut vm)
    }

    /// Create a hermetic OTP-backed VM via [`Vm::with_embedded_otp`], pass it to
    /// `f`, and return the closure's result (`feature = "embedded-otp"`).
    ///
    /// This is the expansion target of `#[dreamvm_test::test(embedded_otp)]` on
    /// `&mut Vm`.
    #[cfg(feature = "embedded-otp")]
    pub fn boot_test_embedded_otp<R>(f: impl FnOnce(&mut Vm) -> R) -> R {
        f(&mut Vm::with_embedded_otp())
    }

    /// Create a hermetic OTP + Elixir-backed VM via [`Vm::with_embedded_elixir`],
    /// pass it to `f`, and return the closure's result
    /// (`feature = "embedded-elixir"`).
    ///
    /// This is the expansion target of `#[dreamvm_test::test(embedded_elixir)]`
    /// on `&mut Vm`.
    #[cfg(feature = "embedded-elixir")]
    pub fn boot_test_embedded_elixir<R>(f: impl FnOnce(&mut Vm) -> R) -> R {
        f(&mut Vm::with_embedded_elixir())
    }

    /// Construct `count` independent `Vm` configurations in one step.
    ///
    /// Useful for parallel multi-VM isolation tests where each index configures
    /// its own modules or applications without sharing mutable VM state.
    #[must_use]
    pub fn boot_many<F>(count: usize, mut configure: F) -> Vec<Self>
    where
        F: FnMut(usize) -> Self,
    {
        (0..count).map(&mut configure).collect()
    }

    /// Apply an exported `module:function` and return its result.
    ///
    /// The call runs in a fresh runtime with this VM's modules and code path.
    /// It may spawn processes, send messages, and receive; the runtime stops
    /// when the entry returns. The call is bounded by a 60 second deadline;
    /// use [`Vm::call_with_timeout`] to choose another.
    ///
    /// A module on the code path is loaded on first reference, including the
    /// entry module itself.
    ///
    /// # Errors
    ///
    /// [`TestVmError::Eval`] when the entry is undefined, raises, or a value
    /// cannot cross the codec; [`TestVmError::CallTimeout`] when the deadline
    /// elapses; [`TestVmError::Boot`] when the runtime cannot start.
    pub fn call(
        &self,
        module: &str,
        function: &str,
        args: &[OwnedTerm],
    ) -> Result<OwnedTerm, TestVmError> {
        self.call_with_timeout(module, function, args, DEFAULT_CALL_TIMEOUT)
    }

    /// Apply an exported `module:function` with a deadline.
    ///
    /// `timeout` starts before the runtime is constructed and covers startup,
    /// execution, and the reply wait. When it elapses, DREAM cancels the call,
    /// stops the runtime, and returns [`TestVmError::CallTimeout`]. Nothing
    /// from the call keeps running behind a later assertion.
    ///
    /// The deadline is cooperative: BEAM code is checked at scheduler slot
    /// boundaries, but a native operation that blocks inside one slot and
    /// runtime teardown can delay the return beyond `timeout`.
    ///
    /// # Errors
    ///
    /// As [`Vm::call`].
    pub fn call_with_timeout(
        &self,
        module: &str,
        function: &str,
        args: &[OwnedTerm],
        timeout: Duration,
    ) -> Result<OwnedTerm, TestVmError> {
        let deadline = Instant::now() + timeout;
        self.with_runtime(|node| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            node.eval_blocking(module, function, args, remaining)
                .map_err(|error| match error {
                    EvalError::Timeout => TestVmError::CallTimeout { timeout },
                    other => TestVmError::Eval(other),
                })
        })
    }

    /// Apply an exported `module:function` with typed [`CallArgs`] (such as
    /// `()`, `(arg,)`, `(a, b)`, or `&[OwnedTerm]`) and decode its return value
    /// directly as `R`.
    ///
    /// ```no_run
    /// # use dreamvm_test::Vm;
    /// let mut vm = Vm::new();
    /// vm.load("tests/fixtures/calculator.beam")?;
    /// let sum: i64 = vm.call_typed("calculator", "add", (20_i64, 22_i64))?;
    /// assert_eq!(sum, 42);
    /// # Ok::<(), dreamvm_test::TestVmError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Encode`] if any argument fails validation,
    /// [`TestVmError::Decode`] if the returned term does not match `R`, or any
    /// runtime error from [`Vm::call`].
    pub fn call_typed<Args, R>(
        &self,
        module: &str,
        function: &str,
        args: Args,
    ) -> Result<R, TestVmError>
    where
        Args: CallArgs,
        R: for<'a> Decode<'a>,
    {
        self.call_typed_with_timeout(module, function, args, DEFAULT_CALL_TIMEOUT)
    }

    /// [`Vm::call_typed`] with an explicit deadline.
    ///
    /// # Errors
    ///
    /// As [`Vm::call_typed`].
    pub fn call_typed_with_timeout<Args, R>(
        &self,
        module: &str,
        function: &str,
        args: Args,
        timeout: Duration,
    ) -> Result<R, TestVmError>
    where
        Args: CallArgs,
        R: for<'a> Decode<'a>,
    {
        let encoded = args.into_owned_terms()?;
        let out = self.call_with_timeout(module, function, &encoded, timeout)?;
        self.decode(&out)
    }

    // -----------------------------------------------------------------------
    // Inline source
    // -----------------------------------------------------------------------

    /// Compile an Erlang module with OTP compiler modules running inside DREAM.
    ///
    /// ```no_run
    /// # use dreamvm_test::Vm;
    /// let vm = Vm::with_otp()?;
    /// let compiled = vm.compile_erl("-module(probe).\n-export([go/0]).\ngo() -> ok.\n")?;
    /// assert_eq!(compiled.module, "probe");
    /// # Ok::<(), dreamvm_test::TestVmError>(())
    /// ```
    ///
    /// Use [`Vm::load_erl`] to compile and add the module in one step.
    ///
    /// Code compiled by the VM under test is not an independent compatibility
    /// reference. Do not use these bytes as a differential oracle or as a
    /// replacement for committed `.beam` fixtures produced by the pinned OTP
    /// toolchain.
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlSyntax`] (scan or parse), [`TestVmError::ErlCompile`]
    /// (the compiler's own diagnostics), or [`TestVmError::ModuleNotOnCodePath`]
    /// on a VM without an OTP code path.
    pub fn compile_erl(&self, source: &str) -> Result<Compiled, TestVmError> {
        if let Some(fp) = self.code_path_fingerprint() {
            let key = compile_erl_cache_key(fp, source);
            if let Some(cached) = compile_erl_cache_get(&key) {
                return Ok(cached);
            }
            let compiled = self.with_runtime(|node| {
                source::SourceCall::new(node, DEFAULT_CALL_TIMEOUT).compile_erl(source)
            })?;
            compile_erl_cache_insert(key, compiled.clone());
            return Ok(compiled);
        }
        self.with_runtime(|node| {
            source::SourceCall::new(node, DEFAULT_CALL_TIMEOUT).compile_erl(source)
        })
    }

    /// Compile inline Erlang module source and add it to this VM's modules,
    /// ready to [`call`](Vm::call).
    ///
    /// # Errors
    ///
    /// As [`Vm::compile_erl`], plus [`TestVmError::BeamLoad`] if the compiled
    /// image fails validation.
    pub fn load_erl(&mut self, source: &str) -> Result<Compiled, TestVmError> {
        let compiled = self.compile_erl(source)?;
        self.load_beam(&compiled.bytes)?;
        Ok(compiled)
    }

    /// Evaluate an Erlang expression sequence through the installed `erl_eval`
    /// module. The source uses the `erl -eval` shape and ends with a period.
    ///
    /// ```no_run
    /// # use dreamvm_test::Vm;
    /// let vm = Vm::with_otp()?;
    /// let sum = vm.eval_erl("lists:sum([1, 2, 3]).")?;
    /// assert_eq!(vm.decode::<i64>(&sum)?, 6);
    /// # Ok::<(), dreamvm_test::TestVmError>(())
    /// ```
    ///
    /// Eval runs a tree-walking interpreter on top of the VM and is intended
    /// for short test expressions. Use compiled modules for benchmarks.
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlSyntax`], [`TestVmError::ErlEval`], or
    /// [`TestVmError::Eval`] if the expression raised.
    pub fn eval_erl(&self, source: &str) -> Result<OwnedTerm, TestVmError> {
        self.eval_erl_with(source, &[])
    }

    /// [`Vm::eval_erl`] with Rust-supplied variables bound, so a test can hand
    /// a value it already holds straight to the snippet.
    ///
    /// ```no_run
    /// # use dreamvm_test::{OwnedTerm, Vm};
    /// let vm = Vm::with_otp()?;
    /// let value = vm.eval_erl_with("X + 1.", &[("X", OwnedTerm::portable_small(41).unwrap())])?;
    /// assert_eq!(vm.decode::<i64>(&value)?, 42);
    /// # Ok::<(), dreamvm_test::TestVmError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// As [`Vm::eval_erl`].
    pub fn eval_erl_with(
        &self,
        source: &str,
        bindings: &[(&str, OwnedTerm)],
    ) -> Result<OwnedTerm, TestVmError> {
        self.with_runtime(|node| {
            source::SourceCall::new(node, DEFAULT_CALL_TIMEOUT).eval_erl(source, bindings)
        })
    }

    /// Evaluate an Elixir expression through the installed
    /// `Code.eval_string/2`. Requires an Elixir code path.
    ///
    /// ```no_run
    /// # use dreamvm_test::Vm;
    /// let vm = Vm::with_elixir()?;
    /// let value = vm.eval_ex("Enum.sum([1, 2, 3])")?;
    /// assert_eq!(vm.decode::<i64>(&value)?, 6);
    /// # Ok::<(), dreamvm_test::TestVmError>(())
    /// ```
    ///
    /// # Limitations
    ///
    /// Calls, bindings, interpolation, and other expressions work. Module
    /// definitions with `defmodule` and `Code.compile_string/1` need the
    /// `elixir` application started, through [`Vm::start_application`] or
    /// [`LiveVm::with_elixir`]. A stateless `Vm` starts a fresh runtime per
    /// call, so a module defined in one call is gone by the next.
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlEval`] on an unexpected shape, [`TestVmError::Eval`] if
    /// the snippet raised (Elixir's own `CompileError` for bad syntax).
    pub fn eval_ex(&self, source: &str) -> Result<OwnedTerm, TestVmError> {
        self.eval_ex_with(source, &[])
    }

    /// [`Vm::eval_ex`] with Rust-supplied variables bound (the
    /// `Code.eval_string/2` binding keyword list).
    ///
    /// # Errors
    ///
    /// As [`Vm::eval_ex`].
    pub fn eval_ex_with(
        &self,
        source: &str,
        bindings: &[(&str, OwnedTerm)],
    ) -> Result<OwnedTerm, TestVmError> {
        self.with_runtime(|node| {
            source::SourceCall::new(node, DEFAULT_CALL_TIMEOUT).eval_ex(source, bindings)
        })
    }

    /// Deterministic fingerprint of this VM's configured code path, or `None`
    /// when neither library directories nor embedded archives are configured.
    pub(crate) fn code_path_fingerprint(&self) -> Option<[u8; 32]> {
        if self.library_dirs.is_empty() && self.embedded_archives.is_empty() {
            return None;
        }
        let mut buf = Vec::new();
        buf.extend_from_slice(b"dirs\0");
        for dir in &self.library_dirs {
            buf.extend_from_slice(dir.as_os_str().as_encoded_bytes());
            buf.push(0);
        }
        buf.extend_from_slice(b"archives\0");
        for archive in &self.embedded_archives {
            buf.extend_from_slice(archive.root().as_bytes());
            buf.push(0);
            buf.extend_from_slice(archive.sha256().as_bytes());
            buf.push(0);
        }
        Some(dreamvm_test_toolchain::sha256_chunks(&[&buf]))
    }

    /// The runtime configuration this VM's modules and code path describe.
    pub(crate) fn runtime_config(&self) -> dreamvm_host_runtime::VmConfig {
        let mut config = dreamvm_host_runtime::VmConfig::new();
        for archive in &self.embedded_archives {
            config = config.embedded_archive(archive.clone());
        }
        for dir in &self.library_dirs {
            config = config.library_dir(dir);
        }
        for (_name, bytes) in &self.modules {
            config = config.with_beam_bytes(bytes.clone());
        }
        config.start_applications(&self.applications)
    }

    /// Run `f` against a fresh runtime, then stop the runtime.
    pub(crate) fn with_runtime<T>(
        &self,
        f: impl FnOnce(&Node) -> Result<T, TestVmError>,
    ) -> Result<T, TestVmError> {
        let runtime = dreamvm_host_runtime::Vm::start_blocking(self.runtime_config())?;
        let result = f(runtime.node());
        let _ = runtime.stop_blocking();
        result
    }
}

/// Argument lists accepted by [`Vm::call_typed`] and [`LiveVm::call_typed`].
///
/// Implemented for `()` (0-arity), 1- through 12-element tuples of [`Encode`]
/// values, and slices, arrays, or vectors of [`OwnedTerm`].
pub trait CallArgs {
    /// Encode this argument list into process-independent [`OwnedTerm`] values.
    ///
    /// # Errors
    ///
    /// Returns [`EncodeError`] when an argument value fails validation (such as
    /// a non-finite float).
    fn into_owned_terms(self) -> Result<Vec<OwnedTerm>, EncodeError>;
}

impl CallArgs for () {
    #[inline]
    fn into_owned_terms(self) -> Result<Vec<OwnedTerm>, EncodeError> {
        Ok(Vec::new())
    }
}

impl CallArgs for &[OwnedTerm] {
    #[inline]
    fn into_owned_terms(self) -> Result<Vec<OwnedTerm>, EncodeError> {
        Ok(self.to_vec())
    }
}

impl CallArgs for Vec<OwnedTerm> {
    #[inline]
    fn into_owned_terms(self) -> Result<Vec<OwnedTerm>, EncodeError> {
        Ok(self)
    }
}

impl CallArgs for &Vec<OwnedTerm> {
    #[inline]
    fn into_owned_terms(self) -> Result<Vec<OwnedTerm>, EncodeError> {
        Ok(self.clone())
    }
}

impl<const N: usize> CallArgs for [OwnedTerm; N] {
    #[inline]
    fn into_owned_terms(self) -> Result<Vec<OwnedTerm>, EncodeError> {
        Ok(Vec::from(self))
    }
}

impl<const N: usize> CallArgs for &[OwnedTerm; N] {
    #[inline]
    fn into_owned_terms(self) -> Result<Vec<OwnedTerm>, EncodeError> {
        Ok(self.to_vec())
    }
}

macro_rules! impl_call_args_tuples {
    ($(($cap:literal: $($idx:tt => $T:ident),+)),+ $(,)?) => {
        $(
            impl<$($T: Encode),+> CallArgs for ($($T,)+) {
                fn into_owned_terms(self) -> Result<Vec<OwnedTerm>, EncodeError> {
                    let mut out = Vec::with_capacity($cap);
                    $(out.push(OwnedTerm::encode(&self.$idx)?);)+
                    Ok(out)
                }
            }
        )+
    };
}

impl_call_args_tuples!(
    (1: 0 => T0),
    (2: 0 => T0, 1 => T1),
    (3: 0 => T0, 1 => T1, 2 => T2),
    (4: 0 => T0, 1 => T1, 2 => T2, 3 => T3),
    (5: 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4),
    (6: 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5),
    (7: 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6),
    (8: 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7),
    (9: 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7, 8 => T8),
    (10: 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7, 8 => T8, 9 => T9),
    (11: 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7, 8 => T8, 9 => T9, 10 => T10),
    (12: 0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7, 8 => T8, 9 => T9, 10 => T10, 11 => T11),
);

/// Validates the `.beam` executable container (`FOR1`/`BEAM`, `AtU8`, `Code`,
/// `ExpT`, `ImpT`, `StrT`, and optional `LocT`) and extracts its module name
/// without lowering bytecode or literals into a discarded `CodeModule` (`CoreVm`
/// lowers each module once when the runtime boots).
fn validate_and_extract_beam_module_name(bytes: &[u8]) -> Result<String, TestVmError> {
    if bytes.starts_with(b"\x1f\x8b") {
        use std::sync::{Arc, RwLock};
        static GZIP_ATOMS: OnceLock<RwLock<Arc<dreamvm_core_word::AtomTable>>> = OnceLock::new();
        let lock = GZIP_ATOMS
            .get_or_init(|| RwLock::new(Arc::new(dreamvm_core_word::AtomTable::with_bootstrap())));
        let atoms = {
            let guard = lock.read().unwrap_or_else(|e| e.into_inner());
            if guard.len() <= 32_768 {
                Arc::clone(&guard)
            } else {
                drop(guard);
                let mut wguard = lock.write().unwrap_or_else(|e| e.into_inner());
                if wguard.len() > 32_768 {
                    *wguard = Arc::new(dreamvm_core_word::AtomTable::with_bootstrap());
                }
                Arc::clone(&wguard)
            }
        };
        let loaded = dreamvm_core_code::beam_loader::load_beam_module(bytes, &atoms)
            .map_err(|error| TestVmError::BeamLoad(format!("{error:?}")))?;
        return Ok(atoms.resolve(loaded.name_atom).unwrap_or_default());
    }
    let Some((hdr, after_hdr)) = bytes.split_first_chunk::<12>() else {
        return Err(TestVmError::BeamLoad(
            "truncated BEAM IFF header".to_owned(),
        ));
    };
    if &hdr[0..4] != b"FOR1" || &hdr[8..12] != b"BEAM" {
        return Err(TestVmError::BeamLoad("invalid FOR1/BEAM magic".to_owned()));
    }
    let form_size = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
    if form_size < 4 || form_size.saturating_add(8) > bytes.len() {
        return Err(TestVmError::BeamLoad("truncated BEAM form body".to_owned()));
    }
    let chunks_body = &after_hdr[..form_size - 4];

    let mut pos = 0usize;
    let mut atu8: Option<&[u8]> = None;
    let mut has_obsolete_atom = false;
    let mut has_code = false;
    let mut has_expt = false;
    let mut has_impt = false;
    let mut has_strt = false;

    while pos < chunks_body.len() {
        let Some((chdr, rest)) = chunks_body[pos..].split_first_chunk::<8>() else {
            return Err(TestVmError::BeamLoad(
                "truncated BEAM chunk header".to_owned(),
            ));
        };
        let id = &chdr[0..4];
        let clen = u32::from_be_bytes([chdr[4], chdr[5], chdr[6], chdr[7]]) as usize;
        let Some(payload) = rest.get(..clen) else {
            return Err(TestVmError::BeamLoad(
                "truncated BEAM chunk payload".to_owned(),
            ));
        };
        match id {
            b"AtU8" => atu8 = Some(payload),
            b"Atom" => has_obsolete_atom = true,
            b"Code" => {
                if clen < 20 {
                    return Err(TestVmError::BeamLoad("truncated Code chunk".to_owned()));
                }
                has_code = true;
            }
            b"ExpT" | b"ImpT" | b"LocT" => {
                let Some((cnt_b, entries)) = payload.split_first_chunk::<4>() else {
                    return Err(TestVmError::BeamLoad("truncated index table".to_owned()));
                };
                let cnt = u32::from_be_bytes(*cnt_b) as usize;
                if cnt.checked_mul(12).is_none_or(|need| need > entries.len()) {
                    return Err(TestVmError::BeamLoad("malformed index table".to_owned()));
                }
                if id == b"ExpT" {
                    has_expt = true;
                } else if id == b"ImpT" {
                    has_impt = true;
                }
            }
            b"StrT" => has_strt = true,
            _ => {}
        }
        let aligned = (clen + 3) & !3;
        pos = pos.saturating_add(8).saturating_add(aligned);
    }

    if atu8.is_none() && has_obsolete_atom {
        return Err(TestVmError::BeamLoad("ObsoleteAtomTable".to_owned()));
    }
    let Some(atu8_bytes) = atu8 else {
        return Err(TestVmError::BeamLoad("missing AtU8 chunk".to_owned()));
    };
    if !(has_code && has_expt && has_impt && has_strt) {
        return Err(TestVmError::BeamLoad(
            "missing mandatory BEAM chunk".to_owned(),
        ));
    }

    let Some((cnt_bytes, mut cursor)) = atu8_bytes.split_first_chunk::<4>() else {
        return Err(TestVmError::BeamLoad("truncated AtU8 count".to_owned()));
    };
    let signed_count = i32::from_be_bytes(*cnt_bytes);
    let (atom_count, compact_lens) = if signed_count < 0 {
        (signed_count.unsigned_abs() as usize, true)
    } else {
        (signed_count as usize, false)
    };
    if atom_count == 0 {
        return Err(TestVmError::BeamLoad("missing module atom".to_owned()));
    }

    let mut module_name: Option<String> = None;
    for idx in 0..atom_count {
        let alen = if compact_lens {
            let Some((&b0, rest)) = cursor.split_first() else {
                return Err(TestVmError::BeamLoad(
                    "truncated AtU8 compact length".to_owned(),
                ));
            };
            cursor = rest;
            if (b0 & 0x08) == 0 {
                usize::from(b0 >> 4)
            } else if (b0 & 0x10) == 0 {
                let Some((&b1, rest2)) = cursor.split_first() else {
                    return Err(TestVmError::BeamLoad(
                        "truncated AtU8 extended length".to_owned(),
                    ));
                };
                cursor = rest2;
                ((usize::from(b0 >> 5)) << 8) | usize::from(b1)
            } else {
                return Err(TestVmError::BeamLoad(
                    "unsupported AtU8 compact length".to_owned(),
                ));
            }
        } else {
            let Some((&len_b, rest)) = cursor.split_first() else {
                return Err(TestVmError::BeamLoad("truncated AtU8 length".to_owned()));
            };
            cursor = rest;
            usize::from(len_b)
        };
        let Some((name_bytes, rest)) = cursor.split_at_checked(alen) else {
            return Err(TestVmError::BeamLoad("truncated AtU8 atom text".to_owned()));
        };
        cursor = rest;
        let text = core::str::from_utf8(name_bytes)
            .map_err(|_| TestVmError::BeamLoad("invalid UTF-8 in AtU8".to_owned()))?;
        if text.chars().count() > 255 {
            return Err(TestVmError::BeamLoad(
                "AtU8 atom exceeds 255 characters".to_owned(),
            ));
        }
        if idx == 0 {
            if text.is_empty() {
                return Err(TestVmError::BeamLoad("empty module atom".to_owned()));
            }
            module_name = Some(text.to_owned());
        }
    }
    module_name.ok_or_else(|| TestVmError::BeamLoad("missing module atom".to_owned()))
}

#[derive(Hash, PartialEq, Eq)]
struct CodePathCacheKey {
    library_dirs: Vec<(PathBuf, Option<SystemTime>)>,
    archives: Vec<(String, String)>,
}

fn code_path_cache() -> &'static Mutex<HashMap<CodePathCacheKey, CodePath>> {
    static CACHE: OnceLock<Mutex<HashMap<CodePathCacheKey, CodePath>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn compile_erl_cache_key(code_path_fingerprint: [u8; 32], source: &str) -> [u8; 32] {
    dreamvm_test_toolchain::sha256_chunks(&[
        env!("CARGO_PKG_VERSION").as_bytes(),
        b"\0",
        &code_path_fingerprint,
        b"\0",
        source.as_bytes(),
    ])
}

fn compile_erl_cache() -> &'static Mutex<HashMap<[u8; 32], Compiled>> {
    static CACHE: OnceLock<Mutex<HashMap<[u8; 32], Compiled>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn compile_erl_cache_get(key: &[u8; 32]) -> Option<Compiled> {
    compile_erl_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(key)
        .cloned()
}

pub(crate) fn compile_erl_cache_insert(key: [u8; 32], compiled: Compiled) {
    compile_erl_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key, compiled);
}

/// The code path the OTP library directories in `library_dirs` and any
/// [`EmbeddedArchive`]s produce, cached per `(library_dirs, mtimes, archives)`.
fn code_path(library_dirs: &[PathBuf], embedded_archives: &[EmbeddedArchive]) -> CodePath {
    if library_dirs.is_empty() && embedded_archives.is_empty() {
        return CodePath::default();
    }
    let key = CodePathCacheKey {
        library_dirs: library_dirs
            .iter()
            .map(|dir| {
                let mtime = std::fs::metadata(dir).and_then(|m| m.modified()).ok();
                (dir.clone(), mtime)
            })
            .collect(),
        archives: embedded_archives
            .iter()
            .map(|archive| (archive.root().to_owned(), archive.sha256()))
            .collect(),
    };
    if let Some(cached) = code_path_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .cloned()
    {
        return cached;
    }

    let mut cp = CodePath::from_sources(&CodePathSources {
        library_dirs: library_dirs.to_vec(),
        ..Default::default()
    });
    for archive in embedded_archives {
        for ebin in archive.lib_ebin_dirs() {
            cp.add_pathz(ebin);
        }
        cp.add_embedded_archive(archive.clone());
    }

    code_path_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key, cp.clone());
    cp
}

// ---------------------------------------------------------------------------
// Oracle replay
// ---------------------------------------------------------------------------

/// Replay a committed differential oracle against a [`Vm`]'s modules.
///
/// The TOML file contains a `[provenance]` table and `[[entries]]`. Each entry
/// provides `args` plus either `expected_value` or `expected_exception`.
/// Arguments are applied to the supplied `module:function` and the exact result
/// term, or the exception class and reason, is compared with the entry.
///
/// The oracle format does not store its module or function, so callers provide
/// both once for the entire file. All entries run in one VM with `vm`'s
/// modules and code path.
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
/// [`TestVmError::OracleParse`] when its TOML is invalid,
/// [`TestVmError::OracleArg`] when an argument cannot be parsed, or
/// [`TestVmError::BeamLoad`] when a module cannot be loaded.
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
    use dreamvm_test_harness::HarnessError;

    let oracle = dreamvm_test_harness::load_oracle(oracle_path).map_err(|error| match error {
        HarnessError::OracleIo(source) => TestVmError::OracleIo(source),
        HarnessError::OracleParse(source) => TestVmError::OracleParse(source),
        HarnessError::FixtureNotFound(_) | HarnessError::VmError(_) => {
            unreachable!("load_oracle only reads and decodes an oracle file")
        }
    })?;

    let mut replay_vm = dreamvm::Vm::new();
    replay_vm.configure_code_path(code_path(&vm.library_dirs, &vm.embedded_archives));
    for (_name, bytes) in &vm.modules {
        replay_vm
            .load_bytes(bytes, "staged module")
            .map_err(|error| TestVmError::BeamLoad(error.to_string()))?;
    }

    for entry in &oracle.entries {
        let args = entry
            .args
            .iter()
            .map(|raw| {
                dreamvm_test_harness::parse_term_notation(raw).map_err(|error| {
                    TestVmError::OracleArg {
                        entry: entry.name.clone(),
                        arg: raw.clone(),
                        msg: error.to_string(),
                    }
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let result = replay_vm.run_scheduled_etf(module, function, &args);
        dreamvm_test_harness::assert_matches_oracle(
            dreamvm_test_harness::CallResult { result },
            entry,
        );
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
pub fn otp_root() -> Result<PathBuf, TestVmError> {
    dreamvm_test_toolchain::OtpInstallation::discover()
        .map(|installation| installation.root().to_path_buf())
        .map_err(|_| TestVmError::NoOtpRoot)
}

/// Find the Elixir installation used by the test facade.
///
/// Discovery checks `DREAM_ELIXIR_ROOT` (an Elixir install root containing
/// `lib/elixir/ebin`) first, then asks the `elixir` on `PATH` for
/// `:code.lib_dir(:elixir)`. Pass the result, with [`otp_root`], to
/// [`Vm::with_elixir_roots`] or [`LiveVm::with_elixir_roots`] to pin both
/// installations once and reuse them.
///
/// # Errors
///
/// Returns [`TestVmError::NoElixirRoot`] when neither source identifies a
/// usable Elixir installation.
pub fn elixir_root() -> Result<PathBuf, TestVmError> {
    dreamvm_test_toolchain::ElixirInstallation::discover()
        .map(|installation| installation.root().to_path_buf())
        .map_err(|_| TestVmError::NoElixirRoot)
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

/// Compiles the Rust snippets in the Rust testing guide.
///
/// The page becomes one item whose documentation is the page, so rustdoc runs
/// every `rust` block as a doctest. Filter it with
/// `cargo test -p dreamvm-test --doc doc_pages`.
#[cfg(doctest)]
mod doc_pages {
    #[doc = include_str!("../../../docs/guides/testing-from-rust.md")]
    pub struct GuideTestingFromRust;
}
