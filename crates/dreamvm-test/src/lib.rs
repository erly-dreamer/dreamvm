//! `dreamvm-test`: a public embedded-VM facade for out-of-tree tests.
//!
//! Add this crate to your `[dev-dependencies]` to boot a headless DREAM VM
//! inside your own tests, apply an MFA against a `.beam` module, and replay a
//! committed differential oracle against the result -- without wiring up the
//! CLI, a daemon, or a distribution stack.
//!
//! It is a thin wrapper over [`dreamvm::Vm`]: every execution path delegates to
//! the existing VM machinery, and the oracle-replay helper reuses
//! [`dreamvm_test_harness`]'s committed-TOML parser and assertion primitives
//! verbatim. No new execution path, no second copy of the oracle format.
//!
//! # Two boot modes
//!
//! ```no_run
//! use dreamvm_test::{Term, Vm};
//!
//! // Minimal: no OTP. Good for a self-contained module or a native surface
//! // whose bytecode does not reach into the standard library.
//! let mut vm = Vm::headless();
//! vm.load("factorial.beam").unwrap();
//! let n = vm.call("factorial", "fact", &[Term::from(10i64)]).unwrap();
//!
//! // With OTP: `lists` / `maps` / `gen_server` / `proc_lib` lazy-load on first
//! // reference. Resolves an OTP root from `DREAM_OTP_ROOT` or the `erl` on PATH.
//! if let Ok(vm) = Vm::headless_with_otp() {
//!     let xs = vm.call("lists", "seq", &[Term::from(1i64), Term::from(5i64)]).unwrap();
//!     let _ = xs;
//! }
//! ```

use std::path::{Path, PathBuf};

use dreamvm_code_server::{CodePath, CodePathSources};

pub use dreamvm::{Term, VmError};

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Errors returned by the facade.
///
/// Note that [`replay_oracle`] returns this only for *setup* failures (file IO,
/// TOML parse, an unparseable arg). An actual value/class mismatch panics with
/// the harness's diff-shaped message -- the assertion contract every in-tree
/// oracle test relies on.
#[derive(Debug, thiserror::Error)]
pub enum TestVmError {
    /// The wrapped VM rejected a load or call.
    #[error("VM error: {0}")]
    Vm(#[from] VmError),

    /// [`Vm::headless_with_otp`] found no OTP install: `DREAM_OTP_ROOT` is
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

    /// Filesystem error reading an oracle file.
    #[error("oracle IO error: {0}")]
    OracleIo(#[from] std::io::Error),

    /// The oracle file failed to parse as the committed TOML format.
    #[error("oracle parse error: {0}")]
    OracleParse(String),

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

/// A headless embedded DREAM VM.
///
/// Wraps a [`dreamvm::Vm`]. Construct with [`Vm::headless`] (no OTP) or
/// [`Vm::headless_with_otp`] / [`Vm::with_otp_root`] (OTP modules resolvable),
/// load `.beam` modules, then drive calls with [`Vm::call`].
pub struct Vm {
    inner: dreamvm::Vm,
}

impl Vm {
    /// Boot a minimal VM: empty module registry, the standard BIF inventory,
    /// no shell, no distribution, no code path.
    ///
    /// **No OTP is loaded and none is resolvable.** A `gen_server` / `lists:*`
    /// / `proc_lib` call `undef`s. Use this for a self-contained module (or a
    /// native/NIF surface) whose bytecode does not reach into OTP. For OTP
    /// module resolution use [`Vm::headless_with_otp`].
    pub fn headless() -> Self {
        Self {
            inner: dreamvm::Vm::new(),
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
    pub fn headless_with_otp() -> Result<Self, TestVmError> {
        let root = resolve_otp_root().ok_or(TestVmError::NoOtpRoot)?;
        Self::with_otp_root(root)
    }

    /// Boot a minimal VM with the OTP code path pointed at an explicit `root`'s
    /// `lib/*/ebin` set, skipping discovery.
    ///
    /// [`Vm::headless_with_otp`] is this composed with root discovery. Same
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
        inner.configure_code_path(path);
        Ok(Self { inner })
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
    /// # Errors
    ///
    /// [`TestVmError::Vm`] wrapping the underlying [`VmError`].
    pub fn load_bytes(&mut self, bytes: &[u8]) -> Result<(), TestVmError> {
        self.inner.load_bytes(bytes).map_err(TestVmError::from)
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
    /// [`Vm::load_bytes`]); lazy-load from the OTP code path covers *callees*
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
/// The base `OracleFile` format pins one function per file, so `module` and
/// `function` are supplied by the caller. Richer per-entry-`function` oracles
/// (e.g. `lists`) are a crate-local extension of the format and out of this
/// helper's scope (see the scope doc).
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
pub fn replay_oracle(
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

/// Resolve an OTP root: `DREAM_OTP_ROOT` first, else the `erl` on `PATH`.
fn resolve_otp_root() -> Option<PathBuf> {
    if let Ok(root) = std::env::var("DREAM_OTP_ROOT") {
        let path = PathBuf::from(root);
        if path.is_dir() {
            return Some(path);
        }
    }
    discover_otp_root_from_erl()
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
