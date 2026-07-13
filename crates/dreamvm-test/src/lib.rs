//! `dreamvm-test`: a public embedded-VM facade for out-of-tree tests.
//!
//! Add this crate to your `[dev-dependencies]` to boot a minimal DREAM VM
//! inside your own tests, apply an MFA against a `.beam` module, and replay a
//! committed differential oracle against the result -- without wiring up the
//! CLI, a daemon, or a distribution stack.
//!
//! It is a thin wrapper over [`dreamvm::Vm`]: every execution path delegates to
//! the existing VM machinery, and the oracle-replay helper reuses
//! [`dreamvm_test_harness`]'s committed-TOML parser and assertion primitives
//! verbatim. No new execution path, no second copy of the oracle format.
//!
//! Use [`LiveVm`] when the test needs running processes. [`stub_server`] starts
//! a typed callback under a registered name using DREAM's ordinary gen-server
//! path, so Rust and BEAM callers exercise the same request and reply terms as
//! the application.
//!
//! # Two boot modes
//!
//! ```no_run
//! use dreamvm_test::{Term, Vm};
//!
//! // Minimal: no OTP. Good for a self-contained module or a native surface
//! // whose bytecode does not reach into the standard library.
//! let mut vm = Vm::new();
//! vm.load("factorial.beam").unwrap();
//! let n = vm.call("factorial", "fact", &[Term::from(10i64)]).unwrap();
//!
//! // With OTP: `lists` / `maps` / `gen_server` / `proc_lib` lazy-load on first
//! // reference. Resolves an OTP root from `DREAM_OTP_ROOT` or the `erl` on PATH.
//! if let Ok(vm) = Vm::with_otp() {
//!     let xs = vm.call("lists", "seq", &[Term::from(1i64), Term::from(5i64)]).unwrap();
//!     let _ = xs;
//! }
//! ```

use std::path::{Path, PathBuf};

use dreamvm_code_server::{CodePath, CodePathSources};

mod live;
pub mod source;
mod stub;

pub use dreamvm::{Term, VmError};
/// Structured failure from an eval performed through [`LiveVm`].
pub use dreamvm_host_runtime::EvalError;
/// The VM-scoped handle returned by [`stub_server`].
pub use dreamvm_host_runtime::ProcessHandle;
/// Associate a typed request with the reply its server returns.
pub use dreamvm_messaging::traits::Request;
/// The shipped codec traits, re-exported so an out-of-tree consumer depends
/// only on `dreamvm-test` to build args and decode results.
pub use dreamvm_nif::{ConvError, Decode, DecodeRef, Encode, TermBuilder, TermRef};
/// The `#[dreamvm_test::test]` attribute (see [`Vm::boot_test`]).
pub use dreamvm_test_macro::test;
/// The persistent-VM facade cluster (v0.8 C3): `LiveVm` + `assert_received` /
/// `assert_no_message` / `drain` / `kill` over a running scheduler.
pub use live::LiveVm;
/// A module compiled from inline Erlang source by DREAM's own hosted OTP
/// compiler (v0.8 QoL rung 4).
pub use source::Compiled;
pub use stub::{StubServerError, stub_server};

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Errors returned by the facade.
///
/// Note that [`replay`] returns this only for *setup* failures (file IO,
/// TOML parse, an unparseable arg). An actual value/class mismatch panics with
/// the harness's diff-shaped message -- the assertion contract every in-tree
/// oracle test relies on.
#[derive(Debug, thiserror::Error)]
pub enum TestVmError {
    /// The wrapped VM rejected a load or call.
    #[error("VM error: {0}")]
    Vm(#[from] VmError),

    /// [`Vm::decode`] could not decode a term into the requested Rust type
    /// (the shipped `Decode` codec reported a shape mismatch). The message is
    /// the codec's own `ConvError` rendering.
    #[error("decode error: {0}")]
    Decode(String),

    /// [`Vm::with_otp`] found no OTP install: `DREAM_OTP_ROOT` is
    /// unset and no usable `erl` answered `code:root_dir()` on `PATH`. A
    /// consumer without an OTP toolchain can match this variant to self-skip
    /// its OTP-dependent tests.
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
    /// is unset and no usable `elixir` answered on `PATH`. Match this variant to
    /// self-skip Elixir-dependent tests.
    #[error(
        "no Elixir installation found: set DREAM_ELIXIR_ROOT=<path> to an Elixir \
         root, or put a working `elixir` on PATH"
    )]
    NoElixirRoot,

    /// Filesystem error reading an oracle file.
    #[error("oracle IO error: {0}")]
    OracleIo(#[from] std::io::Error),

    /// The oracle file failed to parse as the committed TOML format.
    #[error("oracle parse error: {0}")]
    OracleParse(String),

    /// An eval against a running [`LiveVm`] failed. The structured error keeps
    /// raised exception class, reason, and stacktrace available to the test.
    #[error("eval error: {0}")]
    Eval(#[from] EvalError),

    /// Inline Erlang source did not scan / parse. The message is the reporting
    /// OTP module's own `format_error/1` text, prefixed with the location.
    #[error("erlang syntax error: {0}")]
    ErlSyntax(String),

    /// `compile:forms/2` rejected the inline module. The message is `erlc`'s own
    /// diagnostic text (one line per error).
    #[error("erlang compile error:\n{0}")]
    ErlCompile(String),

    /// `erl_eval:exprs/2` returned an unexpected shape.
    #[error("erlang eval error: {0}")]
    ErlEval(String),

    /// An OTP module the inline-source pipeline needs (`erl_scan`, `erl_parse`,
    /// `compile`, `erl_eval`) is not reachable on this VM's code path. Boot with
    /// [`Vm::with_otp`] / [`Vm::with_otp_root`] rather than [`Vm::new`].
    #[error(
        "module {0} is not on the VM's code path: the inline-source helpers need \
         an OTP code path (boot with Vm::with_otp / Vm::with_otp_root)"
    )]
    ModuleNotOnCodePath(String),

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

/// An embedded DREAM VM for tests.
///
/// Wraps a [`dreamvm::Vm`]. Construct with [`Vm::new`] (no OTP) or
/// [`Vm::with_otp`] / [`Vm::with_otp_root`] (OTP modules resolvable),
/// load `.beam` modules, then drive calls with [`Vm::call`].
pub struct Vm {
    inner: dreamvm::Vm,
    /// The code path the VM was booted with, kept so the inline-source helpers
    /// can pull their OTP entry modules (`erl_scan`, `compile`, ...) off it.
    /// `CodePath::read_module_bytes` is the ONE owner of module-byte lookup:
    /// this crate does not fork a second discovery path.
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
    /// Boot a minimal VM: empty module registry, the standard BIF inventory,
    /// no shell, no distribution, no code path.
    ///
    /// **No OTP is loaded and none is resolvable.** A `gen_server` / `lists:*`
    /// / `proc_lib` call `undef`s. Use this for a self-contained module (or a
    /// native/NIF surface) whose bytecode does not reach into OTP. For OTP
    /// module resolution use [`Vm::with_otp`]. [`Default::default`] is equivalent.
    pub fn new() -> Self {
        Self {
            inner: dreamvm::Vm::new(),
            code_path: CodePath::default(),
            entry_modules: std::collections::HashSet::new(),
        }
    }

    /// Boot a minimal VM plus an OTP code path, so standard-library and OTP
    /// behaviour modules (`lists`, `maps`, `gen_server`, `proc_lib`, ...)
    /// lazy-load on first cross-module reference.
    ///
    /// The OTP root is resolved in precedence order:
    /// 1. the `DREAM_OTP_ROOT` environment variable (an on-disk OTP root), then
    /// 2. the `erl` on `PATH`, queried for `code:root_dir()`.
    ///
    /// # Errors
    ///
    /// - [`TestVmError::NoOtpRoot`] -- neither source resolved an OTP root.
    ///   Match this to self-skip OTP-dependent tests on a box without a
    ///   toolchain.
    /// - [`TestVmError::EmptyOtpRoot`] -- a root was resolved but has no
    ///   `lib/*/ebin` directories.
    ///
    /// # Contract
    ///
    /// This makes OTP *modules* resolvable via the scheduler's lazy-load hook.
    /// It does **not** boot the application controller, the kernel supervision
    /// tree, or a `.boot` script -- to test against a *running* `gen_server`,
    /// start it inside your own test process.
    pub fn with_otp() -> Result<Self, TestVmError> {
        let root = otp_root()?;
        Self::with_otp_root(root)
    }

    /// [`Vm::with_otp`] plus Elixir's `lib/*/ebin` set, so `Elixir.*`
    /// modules resolve and [`Vm::eval_ex`] works.
    ///
    /// The Elixir root is resolved from `DREAM_ELIXIR_ROOT` (an Elixir install
    /// root containing `lib/elixir/ebin`), else the `elixir` on `PATH`, asked
    /// for `:code.lib_dir(:elixir)`. One owner, same shape as the OTP discovery.
    ///
    /// # Errors
    ///
    /// [`TestVmError::NoOtpRoot`] (no OTP) or [`TestVmError::NoElixirRoot`]
    /// (OTP but no Elixir). Match either to self-skip.
    pub fn with_elixir() -> Result<Self, TestVmError> {
        let otp = otp_root()?;
        let elixir_libs = resolve_elixir_libs().ok_or(TestVmError::NoElixirRoot)?;
        // ERL_LIBS is a `:`-separated list of LIBRARY dirs (each holding
        // `<app>/ebin` children) -- the code server's own rule, so OTP and Elixir
        // ride the same path with no second lookup rule.
        let erl_libs = format!(
            "{}:{}",
            otp.join("lib").to_string_lossy(),
            elixir_libs.to_string_lossy()
        );
        let sources = CodePathSources {
            erl_libs: Some(erl_libs),
            ..Default::default()
        };
        let path = CodePath::from_sources(&sources);
        if path.is_empty() {
            return Err(TestVmError::EmptyOtpRoot(otp));
        }
        let mut inner = dreamvm::Vm::new();
        inner.configure_code_path(path.clone());
        Ok(Self {
            inner,
            code_path: path,
            entry_modules: std::collections::HashSet::new(),
        })
    }

    /// Boot a minimal VM with the OTP code path pointed at an explicit `root`'s
    /// `lib/*/ebin` set, skipping discovery.
    ///
    /// [`Vm::with_otp`] is this composed with root discovery. Same
    /// module-resolution contract; see its docs.
    ///
    /// # Errors
    ///
    /// - [`TestVmError::EmptyOtpRoot`] -- `root` has no `lib/*/ebin`
    ///   directories.
    pub fn with_otp_root(root: impl AsRef<Path>) -> Result<Self, TestVmError> {
        let root = root.as_ref();
        // Reuse the code server's ERL_LIBS rule: each library dir's `<app>/ebin`
        // children that exist on disk are added (code_server's
        // get_user_lib_dirs_1/1). `<root>/lib` is exactly such a library dir.
        let sources = CodePathSources {
            erl_libs: Some(root.join("lib").to_string_lossy().into_owned()),
            ..Default::default()
        };
        let path = CodePath::from_sources(&sources);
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
    /// This accepts an ordinary module OR a NIF wrapper module (one whose
    /// `on_load` calls `erlang:load_nif/2`), so Tier-0 interception is testable
    /// end to end: the wrapper loads, its `.so` `load_nif` is fake-ok'd, and its
    /// stub MFAs route to the compiled-in Rust kernels at dispatch (07-assembly).
    ///
    /// # Errors
    ///
    /// [`TestVmError::Vm`] wrapping the underlying [`VmError`].
    pub fn load_beam(&mut self, bytes: &[u8]) -> Result<(), TestVmError> {
        self.inner.load_bytes(bytes).map_err(TestVmError::from)
    }

    /// **Experimental (E3b tier).** Decode a [`Term`] into a Rust value `T`
    /// through the shipped `dreamvm-nif` codec ([`Decode`]) -- the SAME
    /// conversion a native `#[bif]` / import body uses, so a test decodes a
    /// VM-produced term exactly as production native code would.
    ///
    /// A thin convenience over [`Decode::decode`], surfaced on the VM so a
    /// consumer depends only on `dreamvm-test` for the round trip:
    /// `let p: Point = vm.decode(&vm.call("m", "f", &args)?)?;`.
    ///
    /// # Errors
    ///
    /// [`TestVmError::Decode`] when `term` does not match `T`'s shape.
    pub fn decode<T: Decode>(&self, term: &Term) -> Result<T, TestVmError> {
        T::decode(TermRef::new(term)).map_err(|e| TestVmError::Decode(e.to_string()))
    }

    /// **Experimental (E3b tier).** Boot a minimal VM, hand it to `f`, and
    /// return `f`'s result.
    ///
    /// This is the expansion target of the [`macro@test`] attribute:
    /// `#[dreamvm_test::test] fn t(vm: &mut Vm) { .. }` becomes a plain
    /// `#[test]` wrapping `Vm::boot_test(|vm| { .. })`, killing the per-test
    /// `let mut vm = Vm::new();` boilerplate.
    ///
    /// The VM is [`Vm::new`] (no OTP). A body that needs OTP modules boots its
    /// own via [`Vm::with_otp`] and does not use the attribute.
    pub fn boot_test<R>(f: impl FnOnce(&mut Vm) -> R) -> R {
        let mut vm = Vm::new();
        f(&mut vm)
    }

    /// Apply an exported `module:function` with `Term` arguments, drive it to
    /// completion, and return the result term.
    ///
    /// Delegates to [`dreamvm::Vm::run_scheduled`]: the scheduler path handles
    /// both straight-line functions (`factorial:fact/1`) and process-bearing
    /// ones (`spawn`/`send`/`receive`), and -- in `_with_otp` mode -- is the
    /// path that lazy-loads cross-module callees from the configured code path.
    ///
    /// The entry `module` must already be loaded (via [`Vm::load`] /
    /// [`Vm::load_beam`]); lazy-load from the OTP code path covers *callees*
    /// reached during execution, not the entry module itself. So the shape is
    /// "load your module, call it, and its OTP callees resolve" -- not "call a
    /// bare OTP module directly".
    ///
    /// # Errors
    ///
    /// [`TestVmError::Vm`] wrapping [`VmError::UnknownModule`],
    /// [`VmError::UnknownFunction`], or [`VmError::CallError`] (an uncaught
    /// exception).
    pub fn call(&self, module: &str, function: &str, args: &[Term]) -> Result<Term, TestVmError> {
        self.inner
            .run_scheduled(module, function, args)
            .map_err(TestVmError::from)
    }

    // -----------------------------------------------------------------------
    // Inline Erlang source (v0.8 QoL rungs 1/3/4)
    // -----------------------------------------------------------------------

    /// Compile inline Erlang **module** source with DREAM's own hosted OTP
    /// compiler -- no `erlc`, no tempfile -- and return the `.beam` image.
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
    /// **Read [`source`](crate::source)'s module docs before using this for
    /// anything but interop glue.** In particular: bytes DREAM compiled are NOT
    /// an independent reference, so they never feed a differential oracle
    /// (ADR 0008) or the committed `.beam` fixture spine -- those keep coming
    /// from the real pinned `erlc`.
    ///
    /// Requires an OTP code path ([`Vm::with_otp`] /
    /// [`Vm::with_otp_root`]).
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlSyntax`] (scan/parse), [`TestVmError::ErlCompile`]
    /// (the compiler's own diagnostics), or
    /// [`TestVmError::ModuleNotOnCodePath`] on a VM booted without OTP.
    pub fn compile_erl(&mut self, src: &str) -> Result<Compiled, TestVmError> {
        source::compile_erl(self, src)
    }

    /// [`Vm::compile_erl`] + [`Vm::load_beam`]: compile inline Erlang module
    /// source and load it into this VM, ready to [`call`](Vm::call).
    ///
    /// ```no_run
    /// # use dreamvm_test::{Term, Vm};
    /// let mut vm = Vm::with_otp().unwrap();
    /// vm.load_erl("-module(adder).\n-export([add/2]).\nadd(A, B) -> A + B.\n").unwrap();
    /// let sum = vm.call("adder", "add", &[Term::int(2), Term::int(3)]).unwrap();
    /// assert_eq!(sum, Term::int(5));
    /// ```
    ///
    /// # Errors
    ///
    /// As [`Vm::compile_erl`], plus [`TestVmError::Vm`] if the freshly compiled
    /// image fails to load (a DREAM loader bug -- report it).
    pub fn load_erl(&mut self, src: &str) -> Result<Compiled, TestVmError> {
        let compiled = self.compile_erl(src)?;
        self.inner.load_bytes(&compiled.bytes)?;
        Ok(compiled)
    }

    /// Evaluate an inline Erlang **expression sequence** against this VM through
    /// DREAM's hosted `erl_eval` -- the `erl -eval` shape, terminated by `.`.
    ///
    /// ```no_run
    /// # use dreamvm_test::{Term, Vm};
    /// let mut vm = Vm::with_otp().unwrap();
    /// let v = vm.eval_erl("lists:sum([1, 2, 3]).").unwrap();
    /// assert_eq!(v, Term::int(6));
    /// ```
    ///
    /// **Eval is a test-ergonomics tool, never a perf path**: it is a
    /// tree-walking interpreter running on the interpreter (DREAM measures a
    /// ~33x double-interp tax on the raw eval path against ~2x on OTP). Any
    /// *benchmark* fixture must stay COMPILED -- use [`Vm::load_erl`].
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlSyntax`], [`TestVmError::ErlEval`], or
    /// [`TestVmError::Vm`] if the expression raised.
    pub fn eval_erl(&mut self, src: &str) -> Result<Term, TestVmError> {
        source::eval_erl(self, src, &[])
    }

    /// [`Vm::eval_erl`] with Rust-supplied variables pre-bound, so a test can
    /// hand a term it already holds (a pid, a big payload) straight to the
    /// inline snippet instead of spelling it as source text.
    ///
    /// ```no_run
    /// # use dreamvm_test::{Term, Vm};
    /// let mut vm = Vm::with_otp().unwrap();
    /// let v = vm
    ///     .eval_erl_with("lists:sum(Xs).", &[("Xs", Term::cons(Term::int(41), Term::cons(Term::int(1), Term::nil())))])
    ///     .unwrap();
    /// assert_eq!(v, Term::int(42));
    /// ```
    ///
    /// # Errors
    ///
    /// As [`Vm::eval_erl`].
    pub fn eval_erl_with(
        &mut self,
        src: &str,
        bindings: &[(&str, Term)],
    ) -> Result<Term, TestVmError> {
        source::eval_erl(self, src, bindings)
    }

    /// Evaluate an inline **Elixir** expression against this VM through DREAM's
    /// hosted `Code.eval_string/2`. Requires [`Vm::with_elixir`].
    ///
    /// ```no_run
    /// # use dreamvm_test::{Term, Vm};
    /// let mut vm = Vm::with_elixir().unwrap();
    /// assert_eq!(vm.eval_ex("Enum.sum([1, 2, 3])").unwrap(), Term::int(6));
    /// ```
    ///
    /// # What works, and what does not (measured, not assumed)
    ///
    /// EXPRESSIONS work: remote calls (`Enum.sum/1`), bindings, string
    /// interpolation, pids. **Module definition does not**: `defmodule` /
    /// `Code.compile_string` reach the `:elixir` application's `elixir_config`
    /// ETS table, which only exists once the `:elixir` **application** is
    /// started -- and this boot profile runs no application controller (no
    /// `.boot` script, no kernel supervision tree), so that `badarg`s. There is
    /// no Elixir `compile_ex` twin of [`Vm::load_erl`] for that reason; the
    /// unblock is a boot profile that starts the OTP kernel + `:elixir`
    /// applications, not anything about the Elixir compiler itself.
    ///
    /// Same test-ergonomics-only caveat as [`Vm::eval_erl`].
    ///
    /// # Errors
    ///
    /// [`TestVmError::ErlEval`] on an unexpected shape, [`TestVmError::Vm`] if
    /// the snippet raised (Elixir's own `CompileError` for bad syntax).
    pub fn eval_ex(&mut self, src: &str) -> Result<Term, TestVmError> {
        source::eval_ex(self, src, &[])
    }

    /// [`Vm::eval_ex`] with Rust-supplied variables pre-bound (the `Code.eval_string/2`
    /// binding keyword list).
    ///
    /// ```no_run
    /// # use dreamvm_test::{Term, Vm};
    /// let mut vm = Vm::with_elixir().unwrap();
    /// let v = vm.eval_ex_with("x + 2", &[("x", Term::int(40))]).unwrap();
    /// assert_eq!(v, Term::int(42));
    /// ```
    ///
    /// # Errors
    ///
    /// As [`Vm::eval_ex`].
    pub fn eval_ex_with(
        &mut self,
        src: &str,
        bindings: &[(&str, Term)],
    ) -> Result<Term, TestVmError> {
        source::eval_ex(self, src, bindings)
    }

    /// The wrapped VM, for the persistent-boot handoff
    /// ([`LiveVm::with_otp`](crate::LiveVm::with_otp) reuses this crate's OTP
    /// discovery, then boots the scheduler from the configured `dreamvm::Vm`).
    pub(crate) fn into_inner(self) -> dreamvm::Vm {
        self.inner
    }

    /// Pre-load an OTP module so it can be a `run_scheduled` ENTRY module.
    ///
    /// The scheduler's lazy code-load covers CALLEES, not the entry module, so
    /// the inline-source pipeline (whose entries are `erl_scan` / `erl_parse` /
    /// `compile` / `erl_eval`) must put them in the registry itself. Bytes come
    /// from [`CodePath::read_module_bytes`] -- the code server's own lookup, not
    /// a second discovery path.
    fn ensure_entry_module(&mut self, module: &str) -> Result<(), TestVmError> {
        if self.entry_modules.contains(module) {
            return Ok(());
        }
        let atom: erly_symbols::Atom = module
            .parse()
            .map_err(|_| TestVmError::ModuleNotOnCodePath(module.to_string()))?;
        let bytes = self
            .code_path
            .read_module_bytes(&atom)
            .ok_or_else(|| TestVmError::ModuleNotOnCodePath(module.to_string()))?;
        self.inner.load_bytes(&bytes)?;
        self.entry_modules.insert(module.to_string());
        Ok(())
    }
}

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

// ---------------------------------------------------------------------------
// Oracle replay
// ---------------------------------------------------------------------------

/// Replay a committed differential-oracle file against a running [`Vm`],
/// asserting term-for-term.
///
/// The file is the ADR 0008 [`OracleFile`](dreamvm_test_harness::OracleFile)
/// TOML format: a `[provenance]` block plus `[[entries]]`, each carrying `args`
/// and an `expected_value` or `expected_exception`. Every entry's `args` are
/// parsed with the harness's `parse_term_notation`, applied via
/// `module:function`, and checked with the harness's `assert_matches_oracle`.
///
/// **Experimental (E3b tier).** The `module` and `function` are supplied by the
/// caller because the committed `OracleFile` format pins one function per file
/// and carries neither the module nor the function in its `[provenance]` block
/// or its entries -- so the design doc's 2-arg `replay(vm, oracle.toml)` spelling
/// cannot be honored without a harness-format change (out of this increment's
/// scope; noted in the scope doc). Richer per-entry-`function` oracles (e.g.
/// `lists`) are likewise a crate-local extension of the base format and out of
/// this helper's scope.
///
/// # Errors
///
/// Returns [`TestVmError`] for *setup* failures only: [`TestVmError::OracleIo`]
/// (file read), [`TestVmError::OracleParse`] (TOML), [`TestVmError::OracleArg`]
/// (an unparseable arg).
///
/// # Panics
///
/// An actual value/class **mismatch panics** with the harness's diff-shaped
/// message -- the assertion contract used by every in-tree oracle test. Call
/// this from a `#[test]`.
pub fn replay(
    vm: &Vm,
    module: &str,
    function: &str,
    oracle_path: impl AsRef<Path>,
) -> Result<(), TestVmError> {
    let oracle = dreamvm_test_harness::load_oracle(oracle_path).map_err(|e| match e {
        dreamvm_test_harness::HarnessError::OracleIo(io) => TestVmError::OracleIo(io),
        other => TestVmError::OracleParse(other.to_string()),
    })?;

    for entry in &oracle.entries {
        let mut args: Vec<Term> = Vec::with_capacity(entry.args.len());
        for raw in &entry.args {
            let term = dreamvm_test_harness::parse_term_notation(raw).map_err(|e| {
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
        let result = vm.inner.run_scheduled(module, function, &args);
        let call_result = dreamvm_test_harness::CallResult { result };
        dreamvm_test_harness::assert_matches_oracle(&call_result, entry);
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
/// **Experimental.** This helper may move before DREAM 1.0 as the test facade
/// and bundled-toolchain APIs settle.
pub fn otp_root() -> Result<PathBuf, TestVmError> {
    if let Ok(root) = std::env::var("DREAM_OTP_ROOT") {
        let path = PathBuf::from(root);
        if path.is_dir() {
            return Ok(path);
        }
    }
    discover_otp_root_from_erl().ok_or(TestVmError::NoOtpRoot)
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
/// **Experimental.** This helper may move before DREAM 1.0 as the test facade
/// and bundled-toolchain APIs settle.
pub fn otp_app_ebin(app: &str) -> Result<PathBuf, TestVmError> {
    let root = otp_root()?;
    let lib = root.join("lib");
    let ebin = std::fs::read_dir(&lib).ok().and_then(|entries| {
        entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name == app || name.starts_with(&format!("{app}-")))
                    && path.join("ebin").is_dir()
            })
            .map(|path| path.join("ebin"))
    });
    ebin.ok_or_else(|| TestVmError::NoOtpApplication {
        app: app.to_owned(),
        root,
    })
}

/// Resolve Elixir's ERL_LIBS *library* dir (the parent of `elixir/ebin`):
/// `DREAM_ELIXIR_ROOT` first, else the `elixir` on `PATH`.
fn resolve_elixir_libs() -> Option<PathBuf> {
    if let Ok(root) = std::env::var("DREAM_ELIXIR_ROOT") {
        let libs = PathBuf::from(root).join("lib");
        if libs.join("elixir").join("ebin").is_dir() {
            return Some(libs);
        }
    }
    // `:code.lib_dir(:elixir)` is `<libs>/elixir`; its parent is the library dir
    // ERL_LIBS wants.
    let out = std::process::Command::new("elixir")
        .args(["-e", "IO.puts(:code.lib_dir(:elixir))"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let ebin_parent = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
    let libs = ebin_parent.parent()?.to_path_buf();
    libs.is_dir().then_some(libs)
}

/// Ask the `erl` on `PATH` for `code:root_dir()`.
///
/// One subprocess against the first `erl` that answers. `-boot no_dot_erlang`
/// keeps startup minimal (no `~/.erlang` evaluation).
fn discover_otp_root_from_erl() -> Option<PathBuf> {
    let out = std::process::Command::new("erl")
        .args([
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            r#"io:format("~s", [code:root_dir()]), halt(0)."#,
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let root = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
    root.is_dir().then_some(root)
}
