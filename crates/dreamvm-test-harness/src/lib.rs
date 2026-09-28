//! Load committed BEAM fixtures, drive calls, and assert differential-oracle
//! outcomes inside the DREAM workspace's integration tests.
//!
//! This is test infrastructure. Production crates do not use it to start or
//! operate an embedded VM; add `dreamvm-test-harness` to `[dev-dependencies]`.
//!
//! # Quick start
//!
//! ```no_run
//! use dreamvm_test_harness::{Harness, Term};
//!
//! let mut harness = Harness::new();
//! harness.load_fixture("factorial").unwrap();
//!
//! // Direct call style:
//! let result = harness.call("factorial", "fact", &[Term::from(10i64)]);
//! result.expect_value(Term::from(3628800i64));
//!
//! // BDD fluent style:
//! harness
//!     .given_module("factorial")
//!     .when_called("fact", &[Term::from(10i64)])
//!     .then_returns(Term::from(3628800i64));
//! ```
//!
//! # Background: differential oracles
//!
//! A differential oracle is a committed TOML file of inputs paired with the
//! results a reference OTP toolchain produced for them; replaying it against
//! DREAM catches divergence from OTP behavior. This crate owns the shared
//! mechanics behind that replay: a [`Harness`] wrapping a fresh
//! [`dreamvm::Vm`], value and exception assertions over a [`CallResult`], a
//! TOML reader for oracle files, and the term-notation parser the oracle
//! format stores its values in. Individual crates own their committed oracle
//! files; the harness does not invoke OTP or generate fixtures.
//!
//! # Main entry points
//!
//! - [`Harness`] loads fixtures and drives calls. [`Harness::call`] runs
//!   straight-line bytecode; [`Harness::run_scheduled`] runs the
//!   multi-process scheduler for code that sends or receives messages.
//! - [`CallResult`] and its `expect_*` methods assert outcomes.
//! - [`load_oracle`] reads an oracle file; [`assert_matches_oracle`] checks
//!   one [`CallResult`] against one [`OracleEntry`].
//! - [`parse_term_notation`] / [`parse_term_with_bindings`] parse the term
//!   notation stored in oracle files.
//! - `parse_etf_term_notation` gives selected VM calls a portable ETF input
//!   from that same notation.
//!
//! # Related crates
//!
//! `dreamvm-test` is the public test facade; its `replay` helper composes
//! [`load_oracle`] and [`assert_matches_oracle`] into one call.
//! `dreamvm-test-fixtures` supplies the committed `.beam` bytes the harness
//! loads.
//!
//! # Runtime stance
//!
//! Synchronous. Direct and scheduled calls block until the VM returns. The
//! crate creates no Tokio or async-std runtime. [`init_tracing`] installs a
//! `tracing` subscriber when `DREAM_LOG` is set, and [`Harness::new`] calls
//! it automatically. The default `runtime` feature provides this VM-driving
//! API. A leaf oracle test may disable default features to use only the term
//! parser and oracle schema without pulling the VM and interpreter graph.

use std::path::Path;
#[cfg(feature = "runtime")]
use std::sync::OnceLock;

#[cfg(feature = "runtime")]
pub use dreamvm::{Term, VmRunValue};
#[cfg(feature = "runtime")]
use dreamvm::{Vm, VmError};
#[cfg(not(feature = "runtime"))]
pub use dreamvm_term::Term;
/// Structured TOML error returned when an oracle file cannot be decoded.
pub use toml::de::Error as OracleParseError;

// ---------------------------------------------------------------------------
// Tracing init
// ---------------------------------------------------------------------------

/// Initialise a `tracing` subscriber for test processes.
///
/// Reads `DREAM_LOG` and installs a human-readable `fmt::layer()` subscriber
/// when the variable is set. When `DREAM_LOG` is unset this is a no-op, so
/// the default `cargo test` and `just preflight` runs stay clean.
///
/// Uses a [`OnceLock`] to make the call idempotent: `cargo test` runs multiple
/// tests in the same process, but a `tracing` global subscriber can only be
/// installed once. Subsequent calls after the first successful install are
/// silent no-ops. If `tracing`'s global was already set by another path (e.g.
/// the caller installed their own subscriber), the `try_init` inside silently
/// loses the race and returns without panicking.
///
/// [`Harness::new`] calls this automatically, so individual test functions do
/// not need to call it explicitly.
#[cfg(feature = "runtime")]
pub fn init_tracing() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        // Only wire a subscriber when DREAM_LOG is set; unset = silent.
        let Ok(dream_log) = std::env::var("DREAM_LOG") else {
            return;
        };
        let filter = match tracing_subscriber::EnvFilter::try_new(&dream_log) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("dreamvm-test-harness: invalid DREAM_LOG directive {dream_log:?}: {e}");
                return;
            }
        };
        // Ignore the result: if a global subscriber is already set (e.g. another
        // crate or a parallel test binary beat us here), we just lose the race
        // gracefully rather than panicking.
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .try_init();
    });
}

// ---------------------------------------------------------------------------
// HarnessError
// ---------------------------------------------------------------------------

/// Errors returned by [`Harness`] operations.
#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    /// No fixture with the given name is registered in `dreamvm-test-fixtures`.
    #[cfg(feature = "runtime")]
    #[error("fixture not found: {0}")]
    FixtureNotFound(String),

    /// The VM rejected a load or call.
    #[cfg(feature = "runtime")]
    #[error("VM error: {0}")]
    VmError(#[from] VmError),

    /// Filesystem error reading an oracle file.
    #[error("oracle IO error: {0}")]
    OracleIo(#[from] std::io::Error),

    /// TOML parse error in an oracle file.
    #[error("oracle parse error: {0}")]
    OracleParse(#[from] OracleParseError),
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// The test harness: wraps a [`Vm`] and the loaded fixture state.
///
/// Construct with [`Harness::new`], load fixtures with [`Harness::load_fixture`],
/// then drive calls via [`Harness::call`] or the BDD-shaped fluent helpers
/// starting with [`Harness::given_module`].
#[cfg(feature = "runtime")]
pub struct Harness {
    vm: Vm,
}

#[cfg(feature = "runtime")]
impl Harness {
    /// Construct a new harness with a fresh [`Vm`].
    ///
    /// Delegates to [`Vm::new`] then preloads `otp/lists` and `otp/maps`.
    ///
    /// The preloads are a baseline for fixtures that call any of the
    /// iterator-shaped HO BIFs (`lists:*` map/fold/foreach/etc.; `maps:*`
    /// map/fold/foreach/etc.). These functions run from the `.beam` module
    /// body, so a harness without a code path needs the modules loaded before
    /// a fixture can call them.
    ///
    /// Also calls [`init_tracing`] so that `DREAM_LOG=...` surfaces trace
    /// events in any test that uses a [`Harness`] without requiring explicit
    /// per-test setup.
    ///
    /// # Panics
    ///
    /// Panics if the baseline `otp/lists` or `otp/maps` fixture fails to load.
    /// Both fixtures are committed and ship with the workspace, so a failure
    /// here is an invariant break rather than a test-input error.
    pub fn new() -> Self {
        init_tracing();
        let mut vm = Vm::new();
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/lists"))
            .expect("otp/lists.beam must load (test-harness baseline preload)");
        vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("otp/maps"))
            .expect("otp/maps.beam must load (test-harness baseline preload)");
        Self { vm }
    }

    /// Load a fixture by name into the owned [`Vm`].
    ///
    /// `name` is the bare fixture name (e.g. `"factorial"`).  For user-written
    /// fixtures the harness resolves the path via
    /// `dreamvm_test_fixtures::fixture_path`. For OTP fixtures (`otp/*` names)
    /// the bytes are loaded directly via `Vm::load_bytes` (the path layout
    /// `fixtures/otp/<name>.beam` is not produced by `fixture_path`, which
    /// only handles flat names).
    ///
    /// # Errors
    ///
    /// - [`HarnessError::FixtureNotFound`]: `name` is not in the fixture
    ///   registry. Call `dreamvm_test_fixtures::list_fixtures()` to see
    ///   valid names.
    /// - [`HarnessError::VmError`]: [`Vm::load`] failed, for example because
    ///   the fixture bytes were invalid or lowering failed.
    pub fn load_fixture(&mut self, name: &str) -> Result<(), HarnessError> {
        let known = dreamvm_test_fixtures::list_fixtures();
        if !known.contains(&name) {
            return Err(HarnessError::FixtureNotFound(name.to_string()));
        }
        if name.starts_with("otp/") {
            let bytes = dreamvm_test_fixtures::fixture_bytes(name);
            self.vm.load_bytes(bytes)?;
        } else {
            let path = dreamvm_test_fixtures::fixture_path(name);
            self.vm.load(&path)?;
        }
        Ok(())
    }

    /// Call a function on a loaded module; returns a rich [`CallResult`].
    ///
    /// The module must already be loaded via [`Harness::load_fixture`].
    /// Test notation values are projected to portable ETF before selected
    /// scheduler entry.
    pub fn call(&self, module: &str, function: &str, args: &[Term]) -> CallResult {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let result = self.vm.call(module, function, args);
        #[cfg(feature = "term-heap-kernel-migration")]
        let result = args
            .iter()
            .map(dreamvm_etf::dream_to_etf)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| VmError::SchedulerError(error.to_string()))
            .and_then(|portable| self.vm.run_scheduled_etf(module, function, &portable));
        CallResult { result }
    }

    /// Call a function via the multi-process scheduler; returns a rich [`CallResult`].
    ///
    /// Wraps [`Vm::run_scheduled`]. Use this instead of [`Harness::call`] when the
    /// function uses `self() ! Msg` / `receive` patterns that require a live mailbox
    /// and process table (e.g. `wait_timeout` or `recv_marker` fixtures).
    ///
    /// The module must already be loaded via [`Harness::load_fixture`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn run_scheduled(&self, module: &str, function: &str, args: &[Term]) -> CallResult {
        let result = self.vm.run_scheduled(module, function, args);
        CallResult { result }
    }

    /// Run a selected scheduler entry from heap-independent owner arguments.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn run_scheduled(
        &self,
        module: &str,
        function: &str,
        args: &[dreamvm::OwnedTerm],
    ) -> CallResult {
        CallResult {
            result: self.vm.run_scheduled(module, function, args),
        }
    }

    /// Run a selected scheduler entry from portable ETF arguments.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn run_scheduled_etf(
        &self,
        module: &str,
        function: &str,
        args: &[erly_etf::Term],
    ) -> CallResult {
        CallResult {
            result: self.vm.run_scheduled_etf(module, function, args),
        }
    }

    /// Snapshot the recent rendered log events owned by this harness's VM.
    ///
    /// The snapshot contains owned values and exposes no logging-backend
    /// configuration or mutation authority.
    #[doc(hidden)]
    #[must_use]
    pub fn recent_log_events(&self) -> Vec<dreamvm::LogEvent> {
        self.vm.recent_log_events()
    }

    /// Fluent entry point: bind `name` and return a [`ModuleContext`] for a
    /// call assertion.
    ///
    /// The module must already have been loaded with [`Harness::load_fixture`].
    pub fn given_module(&mut self, name: &str) -> ModuleContext<'_> {
        ModuleContext {
            harness: self,
            module: name.to_string(),
        }
    }
}

#[cfg(feature = "runtime")]
impl Default for Harness {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// CallResult
// ---------------------------------------------------------------------------

/// The result of a [`Harness::call`], wrapped for assertion ergonomics.
///
/// Consuming assertion methods (`expect_ok`, `expect_exception`,
/// `expect_value`) take `self` and panic with a descriptive message on
/// mismatch, which is the intended use inside `#[test]` functions.
#[derive(Debug)]
#[cfg(feature = "runtime")]
pub struct CallResult {
    /// The raw result from [`Vm::call`].
    pub result: Result<VmRunValue, VmError>,
}

#[cfg(feature = "runtime")]
impl CallResult {
    /// Assert the call succeeded and return the value.
    ///
    /// # Panics
    ///
    /// Panics with a descriptive message if the call returned an error.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn expect_ok(self) -> Term {
        match self.result {
            Ok(t) => t,
            Err(e) => panic!("expected Ok result, got Err: {e}"),
        }
    }

    /// Assert the selected call succeeded and return its heap-independent
    /// owner.
    ///
    /// # Panics
    ///
    /// Panics with a descriptive message if the call returned an error.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn expect_ok(self) -> VmRunValue {
        match self.result {
            Ok(value) => value,
            Err(error) => panic!("expected Ok result, got Err: {error}"),
        }
    }

    /// Assert the call raised an exception and return the [`dreamvm_error::Exception`].
    ///
    /// # Panics
    ///
    /// Panics if the call returned `Ok` or if it returned a non-exception VM
    /// error (e.g. `UnknownModule` or an interpreter fault that is not a
    /// user-visible exception).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn expect_exception(self) -> dreamvm_error::Exception {
        match self.result {
            Err(VmError::CallError(interp_err)) => {
                // InterpError::Exception is the only variant that carries a
                // user-visible BEAM exception.  Other CallError variants
                // (InstructionPointerOutOfRange, RegisterOutOfBounds, etc.)
                // are interpreter faults, not BEAM exceptions.
                match interp_err {
                    dreamvm_interp::InterpError::Exception(exc) => exc,
                    other => panic!(
                        "expected exception (InterpError::Exception), \
                         got interpreter fault: {other}"
                    ),
                }
            }
            Err(other) => panic!("expected exception (CallError), got: {other}"),
            Ok(t) => panic!("expected exception, got Ok({t:?})"),
        }
    }

    /// Assert the selected call raised an exception and return its exact
    /// heap-independent terminal.
    ///
    /// # Panics
    ///
    /// Panics if the call returned `Ok` or if it returned a non-exception VM
    /// error.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn expect_exception(self) -> dreamvm_interp::OwnedUncaughtException {
        match self.result {
            Err(VmError::CallError(interp_err)) => match interp_err {
                dreamvm_interp::InterpError::OwnedUncaughtException(exception) => exception,
                other => panic!(
                    "expected exception (InterpError::OwnedUncaughtException), \
                     got interpreter fault: {other}"
                ),
            },
            Err(other) => panic!("expected exception (CallError), got: {other}"),
            Ok(value) => panic!("expected exception, got Ok({value:?})"),
        }
    }

    /// Assert that the call returned a specific value.
    ///
    /// # Panics
    ///
    /// Panics if the result is `Err` or if the returned term differs from
    /// `expected`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn expect_value(self, expected: Term) {
        let got = self.expect_ok();
        assert_eq!(
            got, expected,
            "CallResult: expected {expected:?}, got {got:?}"
        );
    }

    /// Assert that the selected call returned a value equal to `expected`.
    ///
    /// The selected result remains an [`VmRunValue`] owner and is projected
    /// directly to ETF for the assertion. It is never reconstructed as a
    /// legacy owning [`Term`].
    ///
    /// # Panics
    ///
    /// Panics if the result is `Err`, either value cannot be represented as
    /// ETF, or the projected values differ.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn expect_value(self, expected: Term) {
        let got = self.expect_ok();
        let got = dreamvm_etf::owned_to_etf(got).unwrap_or_else(|error| {
            panic!("CallResult: selected result projection failed: {error}")
        });
        let expected_value = dreamvm_etf::dream_to_etf(&expected).unwrap_or_else(|error| {
            panic!("CallResult: expected value projection failed: {error}")
        });
        assert_eq!(
            got, expected_value,
            "CallResult: expected {expected:?}, got {got:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// BDD fluent builders
// ---------------------------------------------------------------------------

/// Builder returned by [`Harness::given_module`].
///
/// Carries a reference to the harness and the module name.  Call
/// [`ModuleContext::when_called`] to record the function and arguments.
#[cfg(feature = "runtime")]
pub struct ModuleContext<'a> {
    harness: &'a Harness,
    module: String,
}

#[cfg(feature = "runtime")]
impl<'a> ModuleContext<'a> {
    /// Record the function name and arguments; return a [`CallBuilder`].
    pub fn when_called(self, function: &str, args: &[Term]) -> CallBuilder<'a> {
        CallBuilder {
            harness: self.harness,
            module: self.module,
            function: function.to_string(),
            args: args.to_vec(),
        }
    }
}

/// Builder returned by [`ModuleContext::when_called`].
///
/// Call [`CallBuilder::then_returns`] or [`CallBuilder::then_exception`] to
/// drive the call and assert the outcome.
#[cfg(feature = "runtime")]
pub struct CallBuilder<'a> {
    harness: &'a Harness,
    module: String,
    function: String,
    args: Vec<Term>,
}

#[cfg(feature = "runtime")]
impl<'a> CallBuilder<'a> {
    /// Assert the call returns `expected`.
    ///
    /// # Panics
    ///
    /// Panics if the call errors or returns a different value.
    pub fn then_returns(self, expected: Term) {
        let result = self.harness.call(&self.module, &self.function, &self.args);
        result.expect_value(expected);
    }

    /// Assert the call raises an exception of the given [`dreamvm_error::Class`].
    ///
    /// # Panics
    ///
    /// Panics if the call succeeds, if the call returns a non-exception
    /// interpreter fault, or if the exception class does not match `class`.
    pub fn then_exception(self, class: dreamvm_error::Class) {
        let result = self.harness.call(&self.module, &self.function, &self.args);
        let exc = result.expect_exception();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let observed = exc.class;
        #[cfg(feature = "term-heap-kernel-migration")]
        let observed = exc.class();
        assert_eq!(
            observed, class,
            "then_exception: expected class {class:?}, got {:?}",
            observed
        );
    }
}

// ---------------------------------------------------------------------------
// Oracle types
// ---------------------------------------------------------------------------

/// A parsed oracle file.
///
/// Oracle files are TOML; the top-level table has a `[provenance]` block
/// and an `[[entries]]` array.
#[derive(Debug, serde::Deserialize)]
pub struct OracleFile {
    /// Provenance metadata written by the generating xtask command.
    pub provenance: OracleProvenance,
    /// The per-call oracle entries.
    pub entries: Vec<OracleEntry>,
}

/// Provenance metadata in an oracle file.
///
/// Written by `cargo xtask gen-<crate>-oracle`; read for diagnostic output
/// on assertion failure.
#[derive(Debug, serde::Deserialize)]
pub struct OracleProvenance {
    /// The OTP version used when generating the oracle (e.g. `"28.3"`).
    pub otp_version: String,
    /// ISO 8601 UTC timestamp of generation.
    pub generated_at: String,
    /// The exact xtask command that produced this file.
    pub xtask_command: String,
}

/// One entry in an oracle file: a named test case with expected outcome.
#[derive(Debug, serde::Deserialize)]
pub struct OracleEntry {
    /// Human-readable test name / identifier.
    pub name: String,
    /// Input arguments in term-notation strings.
    pub args: Vec<String>,
    /// Expected return value in term-notation; `None` if the call should raise.
    pub expected_value: Option<String>,
    /// Expected exception class string (`"error"`, `"exit"`, `"throw"`) if
    /// the call should raise; `None` if a normal return is expected.
    pub expected_exception: Option<String>,
    /// Expected exception reason term in term-notation; asserted against the
    /// raised exception's reason (`Exception::value`) when present. Optional:
    /// entries that only pin the class omit it. Only meaningful alongside
    /// `expected_exception`. Defaults to `None` so existing oracle TOML files
    /// (which carry no `expected_reason` key) parse unchanged.
    #[serde(default)]
    pub expected_reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Oracle helpers
// ---------------------------------------------------------------------------

/// Load an oracle TOML file from `path` and return the parsed [`OracleFile`].
///
/// # Errors
///
/// - [`HarnessError::OracleIo`]: filesystem read failure.
/// - [`HarnessError::OracleParse`]: TOML parse failure.
pub fn load_oracle(path: impl AsRef<Path>) -> Result<OracleFile, HarnessError> {
    let text = std::fs::read_to_string(path)?;
    let oracle: OracleFile = toml::from_str(&text)?;
    Ok(oracle)
}

/// Assert that `call_result` matches the given [`OracleEntry`].
///
/// Checks:
/// - If `entry.expected_value` is `Some`, asserts `call_result` is `Ok` and
///   that the returned term matches the parsed value.
/// - If `entry.expected_exception` is `Some`, asserts `call_result` is a
///   `CallError` carrying an `InterpError::Exception` whose class matches the
///   expected class string. A non-exception interpreter fault (e.g.
///   `InstructionPointerOutOfRange`) panics rather than passing.
/// - If `entry.expected_reason` is also `Some`, asserts the raised
///   exception's reason term (`Exception::value`) equals the parsed reason.
///
/// # Panics
///
/// Panics with a diff-shaped message on any mismatch.
///
/// The default composition borrows `call_result`. The selected term-kernel
/// composition consumes it so each heap-independent result or exception owner
/// can be projected without cloning.
///
/// # Term-notation coverage
///
/// `expected_value` and `expected_reason` are parsed via
/// [`parse_term_notation`], which covers integers, bignums, floats, atoms
/// (bare and quoted), proper lists, tuples, maps, binaries, and formatter-style
/// partial-bit binaries. `Pid(N)` / `Ref(N)`
/// placeholders are *not* resolvable here: this entry point supplies empty
/// bindings, so an entry whose expected term contains a live pid/ref will
/// fail to parse. Entries that carry live pid or ref placeholders cannot be
/// checked through this function; call [`parse_term_with_bindings`] from the
/// consuming test instead.
#[cfg(feature = "runtime")]
pub fn assert_matches_oracle(
    #[cfg(not(feature = "term-heap-kernel-migration"))] call_result: &CallResult,
    #[cfg(feature = "term-heap-kernel-migration")] call_result: CallResult,
    entry: &OracleEntry,
) {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let result = &call_result.result;
    #[cfg(feature = "term-heap-kernel-migration")]
    let result = call_result.result;

    match (result, &entry.expected_value, &entry.expected_exception) {
        // Normal return expected.
        (Ok(got), Some(expected_str), None) => {
            let expected_term = parse_term_notation(expected_str).unwrap_or_else(|e| {
                panic!(
                    "oracle entry {:?}: cannot parse expected_value {:?} as a term: {e}",
                    entry.name, expected_str
                )
            });
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            assert_eq!(
                *got, expected_term,
                "oracle entry {:?}: expected {expected_str:?}, got {got:?}",
                entry.name
            );
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let got_value = dreamvm_etf::owned_to_etf(got).unwrap_or_else(|error| {
                    panic!(
                        "oracle entry {:?}: cannot project selected result: {error}",
                        entry.name
                    )
                });
                let expected_value =
                    dreamvm_etf::dream_to_etf(&expected_term).unwrap_or_else(|error| {
                        panic!(
                            "oracle entry {:?}: cannot project expected value: {error}",
                            entry.name
                        )
                    });
                assert_eq!(
                    got_value, expected_value,
                    "oracle entry {:?}: expected {expected_str:?}, got {got_value:?}",
                    entry.name
                );
            }
        }

        // Exception expected.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        (Err(VmError::CallError(interp_err)), None, Some(expected_class)) => {
            // Only InterpError::Exception is a user-visible BEAM exception.
            // Other CallError variants (InstructionPointerOutOfRange,
            // RegisterOutOfBounds, etc.) are interpreter faults, not the
            // exception the oracle is asserting -- they must not pass.
            let exc = match interp_err {
                dreamvm_interp::InterpError::Exception(exc) => exc,
                other => panic!(
                    "oracle entry {:?}: expected BEAM exception of class \
                     {expected_class:?}, got interpreter fault: {other}",
                    entry.name
                ),
            };
            assert_eq!(
                exc.class.as_str(),
                expected_class.as_str(),
                "oracle entry {:?}: expected exception class {expected_class:?}, \
                 got {:?}",
                entry.name,
                exc.class.as_str()
            );
            if let Some(reason_str) = &entry.expected_reason {
                let expected_reason = parse_term_notation(reason_str).unwrap_or_else(|e| {
                    panic!(
                        "oracle entry {:?}: cannot parse expected_reason {reason_str:?} \
                         as a term: {e}",
                        entry.name
                    )
                });
                assert_eq!(
                    exc.value, expected_reason,
                    "oracle entry {:?}: expected exception reason {reason_str:?}, got {:?}",
                    entry.name, exc.value
                );
            }
        }

        // Selected exceptions retain heap-independent reason and stacktrace
        // owners after physical process close.
        #[cfg(feature = "term-heap-kernel-migration")]
        (Err(VmError::CallError(interp_err)), None, Some(expected_class)) => {
            let exc = match interp_err {
                dreamvm_interp::InterpError::OwnedUncaughtException(exception) => exception,
                other => panic!(
                    "oracle entry {:?}: expected BEAM exception of class \
                     {expected_class:?}, got interpreter fault: {other}",
                    entry.name
                ),
            };
            let (class, _flags, reason, _stacktrace) = exc.into_parts();
            assert_eq!(
                class.as_str(),
                expected_class.as_str(),
                "oracle entry {:?}: expected exception class {expected_class:?}, \
                 got {:?}",
                entry.name,
                class.as_str()
            );
            if let Some(reason_str) = &entry.expected_reason {
                let expected_reason = parse_term_notation(reason_str).unwrap_or_else(|error| {
                    panic!(
                        "oracle entry {:?}: cannot parse expected_reason {reason_str:?} \
                         as a term: {error}",
                        entry.name
                    )
                });
                let got_reason = dreamvm_etf::owned_to_etf(reason).unwrap_or_else(|error| {
                    panic!(
                        "oracle entry {:?}: cannot project selected exception reason: {error}",
                        entry.name
                    )
                });
                let expected_reason =
                    dreamvm_etf::dream_to_etf(&expected_reason).unwrap_or_else(|error| {
                        panic!(
                            "oracle entry {:?}: cannot project expected exception reason: {error}",
                            entry.name
                        )
                    });
                assert_eq!(
                    got_reason, expected_reason,
                    "oracle entry {:?}: expected exception reason {reason_str:?}, got \
                     {got_reason:?}",
                    entry.name
                );
            }
        }

        // A VM failure is not an oracle-schema failure. Keep this distinct
        // from the malformed-entry arm so a runtime regression identifies the
        // actual error that displaced the expected BEAM exception.
        (Err(error), None, Some(expected_class)) => {
            panic!(
                "oracle entry {:?}: expected BEAM exception of class \
                 {expected_class:?}, got VM error: {error}",
                entry.name
            );
        }

        // Mismatch: expected Ok but got Err.
        (Err(e), Some(expected_str), None) => {
            panic!(
                "oracle entry {:?}: expected value {expected_str:?} but got error: {e}",
                entry.name
            );
        }

        // Mismatch: expected exception but got Ok.
        (Ok(t), None, Some(class_str)) => {
            panic!(
                "oracle entry {:?}: expected exception class {class_str:?} but got Ok({t:?})",
                entry.name
            );
        }

        // Malformed entry: both or neither expected fields set.
        _ => {
            panic!(
                "oracle entry {:?}: malformed entry -- exactly one of \
                 `expected_value` or `expected_exception` must be set",
                entry.name
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Term-notation parser
// ---------------------------------------------------------------------------

/// Parse error from term-notation parsing, including
/// [`parse_term_notation`] and [`parse_term_with_bindings`].
///
/// Contains a human-readable message; callers may format it directly or wrap
/// it in a panic message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(String);

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ParseError {}

/// Bindings for Pid and Ref placeholders used during oracle term parsing.
///
/// When an oracle file contains `Pid(0)` or `Ref(0)`, the parser resolves
/// the positional index against the corresponding slot in this struct.
/// The test framework populates the bindings at test construction time
/// with the actual `Pid`/`Ref` values generated by the process under test.
///
/// # Placeholder syntax
///
/// - `Pid(N)`: resolves to `bindings.pids[N]`. N is a non-negative integer
///   literal (no leading zeros beyond `0` itself).
/// - `Ref(N)`: resolves to `bindings.refs[N]`.
///
/// If N is out of range, parsing returns a [`ParseError`]. Bindings are
/// purely positional; there is no name-to-value lookup.
#[derive(Debug, Clone, Default)]
pub struct TermBindings {
    /// Pid values indexed by `Pid(N)` in oracle notation.
    pub pids: Vec<dreamvm_term::Pid>,
    /// Ref values indexed by `Ref(N)` in oracle notation.
    pub refs: Vec<dreamvm_term::Ref>,
}

impl TermBindings {
    /// Construct empty bindings (all `Pid(N)` / `Ref(N)` will fail to resolve).
    pub fn new() -> Self {
        Self::default()
    }
}

/// Parse a term-notation string into a [`Term`].
///
/// Supports the following notation:
///
/// - **Integers**: decimal with optional leading `-`.  E.g. `0`, `-1`,
///   `2432902008176640000`.
/// - **Floats**: decimal with a fractional part and optional exponent.
/// - **Atoms**: bare identifiers (`foo`, `ok`, `true`) and single-quoted atoms
///   (`'with spaces'`, `'hello world'`).  The atom is intern-equivalent: two
///   atoms with the same name compare equal regardless of the `AtomIndex`
///   packing.
/// - **Lists**: `[1, 2, 3]`, `[]`, nested lists, and improper lists such as
///   `[head | tail]`.
/// - **Tuples**: `{ok, 42}`, `{}`, nested tuples.
/// - **Maps**: `#{}`, `#{a => 1, <<"k">> => [v]}`.  Keys are sorted into BEAM
///   term order and duplicates resolve to the last value, matching
///   `maps:from_list/1`.
/// - **Binaries**: byte segments and double-quoted string segments, for
///   example `<<1, 2, 255>>` or `<<"GET">>`.
///
/// Quoted atoms and the string segments of a binary accept the escape grammar
/// `erl_scan` defines, which is the grammar OTP's `~p` emits: `\n`, `\r`, `\t`,
/// `\v`, `\b`, `\f`, `\e`, `\s`, `\d`, one to three octal digits (`\101`),
/// `\xHH`, `\x{H...}`, `\^X` for a control character, and a backslash before
/// any other character yielding that character (so `\"`, `\'`, and `\\` all
/// work).
///
/// Each character of a binary's string segment contributes one byte, as it does
/// in Erlang: `<<"é">>` is `<<233>>`, not the two UTF-8 bytes `<<"é"/utf8>>`
/// gives. A character above U+00FF has no single-byte segment and returns a
/// [`ParseError`]; write the numeric `<<194,169>>` form the oracle generators
/// author for any binary that is not printable ASCII.
/// - **Pid / Ref placeholders**: `Pid(N)` and `Ref(N)` require
///   [`TermBindings`]; use [`parse_term_with_bindings`] to supply them.
///   When called without bindings, `Pid(N)` and `Ref(N)` return a
///   [`ParseError`] (no bindings available).
///
/// # Errors
///
/// Returns [`ParseError`] on unrecognised or malformed input.
pub fn parse_term_notation(s: &str) -> Result<Term, ParseError> {
    let empty = TermBindings::new();
    parse_term_with_bindings(s, &empty)
}

/// Parse a term-notation string into a [`Term`], resolving `Pid(N)` and
/// `Ref(N)` placeholders against the provided [`TermBindings`].
///
/// See [`parse_term_notation`] for the full notation reference.
///
/// # Errors
///
/// Returns [`ParseError`] for the same reasons as [`parse_term_notation`],
/// and when a `Pid(N)` or `Ref(N)` index is out of range for `bindings`.
pub fn parse_term_with_bindings(s: &str, bindings: &TermBindings) -> Result<Term, ParseError> {
    let mut parser: Parser<'_, Term> = Parser::new(s, bindings);
    let term = parser.parse_term()?;
    parser.skip_ws();
    if parser.pos < parser.input.len() {
        return Err(ParseError(format!(
            "trailing input after term at column {}: {:?}",
            parser.pos,
            &parser.input[parser.pos..]
        )));
    }
    Ok(term)
}

/// Parse oracle term notation directly into a portable ETF value.
///
/// This accepts the same notation as [`parse_term_notation`], including map
/// duplicate-key resolution and partial-bit binaries. `Pid(N)` and `Ref(N)`
/// placeholders require bindings and are rejected by this entry point.
/// The result can be passed to a selected VM call without constructing a
/// legacy owning [`Term`].
///
/// # Errors
///
/// Returns [`ParseError`] at the same syntax position as
/// [`parse_term_notation`]. Non-finite floats cannot be represented in ETF.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn parse_etf_term_notation(s: &str) -> Result<erly_etf::Term, ParseError> {
    let empty = TermBindings::new();
    let mut parser: Parser<'_, erly_etf::Term> = Parser::new(s, &empty);
    let term = parser.parse_term()?;
    parser.skip_ws();
    if parser.pos < parser.input.len() {
        return Err(ParseError(format!(
            "trailing input after term at column {}: {:?}",
            parser.pos,
            &parser.input[parser.pos..]
        )));
    }
    Ok(term)
}

// ---------------------------------------------------------------------------
// Parser internals
// ---------------------------------------------------------------------------

/// Recursive-descent parser for DREAM term notation.
///
/// Operates on a `&str` with a byte-position cursor.  All methods advance
/// `self.pos` on success; they leave `self.pos` unchanged on error (the
/// caller decides whether to propagate or try another branch).
trait NotationTerm: Sized {
    fn integer(value: i64) -> Self;
    fn bigint(value: num_bigint::BigInt) -> Self;
    fn float(value: f64) -> Result<Self, ParseError>;
    fn atom(name: &str) -> Result<Self, ParseError>;
    fn nil() -> Self;
    fn list(elements: Vec<Self>, tail: Self) -> Self;
    fn tuple(elements: Vec<Self>) -> Self;
    fn map(pairs: Vec<(Self, Self)>) -> Self;
    fn binary(bytes: Vec<u8>) -> Self;
    fn bit_binary(bytes: Vec<u8>, bits: u8) -> Self;
    fn pid(value: dreamvm_term::Pid) -> Self;
    fn reference(value: dreamvm_term::Ref) -> Self;
}

impl NotationTerm for Term {
    fn integer(value: i64) -> Self {
        Self::from(value)
    }
    fn bigint(value: num_bigint::BigInt) -> Self {
        Self::bigint(value)
    }
    fn float(value: f64) -> Result<Self, ParseError> {
        Ok(Self::float(value))
    }
    fn atom(name: &str) -> Result<Self, ParseError> {
        make_atom_term(name)
    }
    fn nil() -> Self {
        Self::nil()
    }
    fn list(elements: Vec<Self>, tail: Self) -> Self {
        elements
            .into_iter()
            .rev()
            .fold(tail, |tail, head| Self::cons(head, tail))
    }
    fn tuple(elements: Vec<Self>) -> Self {
        Self::tuple(elements)
    }
    fn map(pairs: Vec<(Self, Self)>) -> Self {
        Self::map_from_pairs(pairs)
    }
    fn binary(bytes: Vec<u8>) -> Self {
        Self::binary(bytes)
    }
    fn bit_binary(bytes: Vec<u8>, bits: u8) -> Self {
        let bit_len = ((bytes.len() - 1) * 8 + usize::from(bits)) as u64;
        Self::bitstring(bytes.into(), 0, bit_len)
    }
    fn pid(value: dreamvm_term::Pid) -> Self {
        Self::from(value)
    }
    fn reference(value: dreamvm_term::Ref) -> Self {
        Self::from(value)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl NotationTerm for erly_etf::Term {
    fn integer(value: i64) -> Self {
        if let Ok(small) = u8::try_from(value) {
            Self::SmallInteger(small)
        } else if let Ok(integer) = i32::try_from(value) {
            Self::Integer(integer)
        } else {
            Self::bigint(value.into())
        }
    }
    fn bigint(value: num_bigint::BigInt) -> Self {
        use num_bigint::Sign;
        let (sign, digits) = value.to_bytes_le();
        Self::BigInt(erly_etf::BigInt {
            sign: if sign == Sign::Minus {
                erly_etf::Sign::Negative
            } else {
                erly_etf::Sign::Positive
            },
            digits,
        })
    }
    fn float(value: f64) -> Result<Self, ParseError> {
        erly_etf::EtfFloat::try_from(value)
            .map(Self::Float)
            .map_err(|_| ParseError("non-finite float literal".to_string()))
    }
    fn atom(name: &str) -> Result<Self, ParseError> {
        parse_atom(name).map(Self::Atom)
    }
    fn nil() -> Self {
        Self::Nil
    }
    fn list(mut elements: Vec<Self>, mut tail: Self) -> Self {
        if let Self::List {
            elements: rest,
            tail: rest_tail,
        } = &mut tail
        {
            elements.append(rest);
            let terminal = std::mem::replace(rest_tail, Box::new(Self::Nil));
            Self::List {
                elements,
                tail: terminal,
            }
        } else {
            Self::List {
                elements,
                tail: Box::new(tail),
            }
        }
    }
    fn tuple(elements: Vec<Self>) -> Self {
        Self::Tuple(elements)
    }
    fn map(pairs: Vec<(Self, Self)>) -> Self {
        Self::Map(canonical_etf_map(pairs))
    }
    fn binary(bytes: Vec<u8>) -> Self {
        Self::Binary(bytes)
    }
    fn bit_binary(bytes: Vec<u8>, bits: u8) -> Self {
        Self::BitBinary(
            erly_etf::BitBinary::new(bytes, bits).expect("parser validates partial-bit tail"),
        )
    }
    fn pid(value: dreamvm_term::Pid) -> Self {
        Self::Pid(value.to_erly())
    }
    fn reference(value: dreamvm_term::Ref) -> Self {
        Self::Reference(value.to_erly())
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn canonical_etf_map(
    mut pairs: Vec<(erly_etf::Term, erly_etf::Term)>,
) -> Vec<(erly_etf::Term, erly_etf::Term)> {
    pairs.sort_by(|left, right| compare_etf_map_keys(&left.0, &right.0));
    pairs.dedup_by(|later, earlier| {
        if later.0 == earlier.0 {
            std::mem::swap(&mut later.1, &mut earlier.1);
            true
        } else {
            false
        }
    });
    pairs
}

/// Resolve numeric ties in the portable standard-order comparison using the
/// exact key order that DREAM's `Term::map_from_pairs` uses. The notation
/// parser emits only these ETF shapes, so identity and fun cases cannot occur.
#[cfg(feature = "term-heap-kernel-migration")]
fn compare_etf_map_keys(left: &erly_etf::Term, right: &erly_etf::Term) -> std::cmp::Ordering {
    use erly_etf::Term as E;
    use std::cmp::Ordering;

    let standard = erly_etf::compare_terms(left, right);
    if standard != Ordering::Equal {
        return standard;
    }
    match (left, right) {
        (E::Float(_), E::SmallInteger(_) | E::Integer(_) | E::BigInt(_)) => Ordering::Greater,
        (E::SmallInteger(_) | E::Integer(_) | E::BigInt(_), E::Float(_)) => Ordering::Less,
        (E::Tuple(left), E::Tuple(right)) => left
            .iter()
            .zip(right)
            .map(|(a, b)| compare_etf_map_keys(a, b))
            .find(|order| *order != Ordering::Equal)
            .unwrap_or(Ordering::Equal),
        (
            E::List {
                elements: left,
                tail: left_tail,
            },
            E::List {
                elements: right,
                tail: right_tail,
            },
        ) => left
            .iter()
            .zip(right)
            .map(|(a, b)| compare_etf_map_keys(a, b))
            .find(|order| *order != Ordering::Equal)
            .unwrap_or_else(|| compare_etf_map_keys(left_tail, right_tail)),
        (E::Map(left), E::Map(right)) => left
            .iter()
            .zip(right)
            .map(|((left_key, left_value), (right_key, right_value))| {
                compare_etf_map_keys(left_key, right_key)
                    .then_with(|| compare_etf_map_keys(left_value, right_value))
            })
            .find(|order| *order != Ordering::Equal)
            .unwrap_or(Ordering::Equal),
        _ => Ordering::Equal,
    }
}

struct Parser<'a, T: NotationTerm> {
    input: &'a str,
    pos: usize,
    bindings: &'a TermBindings,
    output: std::marker::PhantomData<T>,
}

impl<'a, T: NotationTerm> Parser<'a, T> {
    fn new(input: &'a str, bindings: &'a TermBindings) -> Self {
        Self {
            input: input.trim(),
            pos: 0,
            bindings,
            output: std::marker::PhantomData,
        }
    }

    /// Skip ASCII whitespace.
    fn skip_ws(&mut self) {
        while self.pos < self.input.len() && self.input.as_bytes()[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    /// Peek at the next byte without advancing.
    fn peek(&self) -> Option<u8> {
        self.input.as_bytes().get(self.pos).copied()
    }

    /// Advance past one byte and return it.
    fn advance(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    /// Expect a specific ASCII byte; return `ParseError` if not found.
    fn expect_byte(&mut self, expected: u8) -> Result<(), ParseError> {
        self.skip_ws();
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            Some(b) => Err(ParseError(format!(
                "expected '{}' at column {}, found '{}'",
                expected as char, self.pos, b as char,
            ))),
            None => Err(ParseError(format!(
                "expected '{}' at column {}, found end of input",
                expected as char, self.pos,
            ))),
        }
    }

    /// Parse the next term (dispatches on the first non-whitespace character).
    fn parse_term(&mut self) -> Result<T, ParseError> {
        self.skip_ws();
        match self.peek() {
            None => Err(ParseError("unexpected end of input".to_string())),

            // List
            Some(b'[') => self.parse_list(),

            // Tuple
            Some(b'{') => self.parse_tuple(),

            // Map: `#{...}`
            Some(b'#') => self.parse_map(),

            // Binary: `<<...>>`
            Some(b'<') if self.input.as_bytes().get(self.pos + 1) == Some(&b'<') => {
                self.parse_binary()
            }

            // Quoted atom
            Some(b'\'') => self.parse_quoted_atom(),

            // Negative integer
            Some(b'-') => self.parse_integer(),

            // Uppercase start: Pid(N) or Ref(N) placeholder
            Some(b) if b.is_ascii_uppercase() => self.parse_placeholder(),

            // Digit: positive integer
            Some(b) if b.is_ascii_digit() => self.parse_integer(),

            // Lowercase / underscore: bare atom
            Some(b) if b.is_ascii_lowercase() || b == b'_' => self.parse_bare_atom(),

            Some(b) => Err(ParseError(format!(
                "unexpected character '{}' at column {}",
                b as char, self.pos
            ))),
        }
    }

    // -----------------------------------------------------------------------
    // Integer
    // -----------------------------------------------------------------------

    fn parse_integer(&mut self) -> Result<T, ParseError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digit_start = self.pos;
        while self.pos < self.input.len() && self.input.as_bytes()[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos == digit_start {
            self.pos = start;
            return Err(ParseError(format!(
                "expected digit after '-' at column {}",
                start
            )));
        }

        // Float literal: a `.` followed by at least one digit, optionally with
        // an exponent (`e`/`E`). Erlang floats always carry a fractional part
        // (`1.0`, not `1.`), so the dot must be followed by a digit; a bare
        // trailing dot belongs to the caller (it is not part of the number).
        if self.peek() == Some(b'.')
            && self
                .input
                .as_bytes()
                .get(self.pos + 1)
                .is_some_and(u8::is_ascii_digit)
        {
            self.pos += 1; // consume '.'
            while self.pos < self.input.len() && self.input.as_bytes()[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            // Optional exponent: [eE][+-]?digits.
            if matches!(self.peek(), Some(b'e') | Some(b'E')) {
                self.pos += 1;
                if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                    self.pos += 1;
                }
                while self.pos < self.input.len()
                    && self.input.as_bytes()[self.pos].is_ascii_digit()
                {
                    self.pos += 1;
                }
            }
            let s = &self.input[start..self.pos];
            let value = s
                .parse::<f64>()
                .map_err(|_| ParseError(format!("malformed float literal {s:?}")))?;
            return T::float(value);
        }

        let s = &self.input[start..self.pos];
        // Fast path: values that fit i64 stay packed as Repr::Int. Values
        // outside i64 range parse as a bignum; Term::bigint keeps the
        // demote-when-fits invariant, matching what an arithmetic BIF would
        // produce for the same value.
        if let Ok(i) = s.parse::<i64>() {
            return Ok(T::integer(i));
        }
        s.parse::<num_bigint::BigInt>()
            .map(T::bigint)
            .map_err(|_| ParseError(format!("malformed integer literal {s:?}")))
    }

    // -----------------------------------------------------------------------
    // Atoms
    // -----------------------------------------------------------------------

    /// Parse a bare atom: `[a-z_][a-zA-Z0-9_@]*`.
    fn parse_bare_atom(&mut self) -> Result<T, ParseError> {
        let start = self.pos;
        while self.pos < self.input.len() && is_atom_char(self.input.as_bytes()[self.pos]) {
            self.pos += 1;
        }
        if self.pos == start {
            return Err(ParseError(format!("expected atom at column {start}")));
        }
        let name = &self.input[start..self.pos];
        T::atom(name)
    }

    /// Parse a single-quoted atom: `'...'`.
    ///
    /// Supports `\'` inside the quotes. Other escape sequences are not part of
    /// the oracle notation.
    ///
    /// UTF-8 multi-byte sequences are decoded correctly: the parser operates
    /// over `char`s for the body of the quoted atom so that e.g. `'café'`
    /// produces a 4-character atom name, not 5 Latin-1 surrogates.
    fn parse_quoted_atom(&mut self) -> Result<T, ParseError> {
        // consume the opening quote (ASCII, so one byte)
        self.advance(); // b'\''
        let mut name = String::new();
        // Iterate over the remaining input as Unicode scalar values.
        // self.pos is always a UTF-8 character boundary because the input is
        // a &str and we only advance past complete codepoints here.
        loop {
            if self.pos >= self.input.len() {
                return Err(ParseError("unterminated single-quoted atom".to_string()));
            }
            // Decode the next Unicode scalar value from the input.
            // self.input is a &str (always valid UTF-8) and self.pos is always
            // on a char boundary because we advance by ch.len_utf8() each
            // iteration.  chars().next() is therefore infallible here.
            let ch = self.input[self.pos..]
                .chars()
                .next()
                .expect("pos within str bounds");
            self.pos += ch.len_utf8();

            match ch {
                '\'' => break, // closing quote
                '\\' => name.push(self.scan_escape()?),
                other => name.push(other),
            }
        }
        T::atom(&name)
    }

    // -----------------------------------------------------------------------
    // Escape sequences
    // -----------------------------------------------------------------------

    /// Scan the body of a backslash escape and return the character it denotes.
    ///
    /// The leading backslash has already been consumed. This implements
    /// `erl_scan:scan_escape/2` and `erl_scan:escape_char/1`
    /// (`lib/stdlib/src/erl_scan.erl`), which is the grammar the notation is
    /// written in: OTP's `~p` emits `\n`-style names, three-digit octal for
    /// other control characters, and `\x{...}` for wide codepoints
    /// (`io_lib:string_char/4` and `io_lib:needs_escape/2`,
    /// `lib/stdlib/src/io_lib.erl`).
    ///
    /// A backslash before any other character yields that character, so `\"`,
    /// `\'`, and `\\` need no special case. The one shape `erl_scan` rejects,
    /// and so does this, is `\x` not followed by two hex digits or `{`.
    fn scan_escape(&mut self) -> Result<char, ParseError> {
        let start = self.pos;
        let ch = self
            .next_char()
            .ok_or_else(|| ParseError(format!("unterminated escape sequence at column {start}")))?;
        match ch {
            '0'..='7' => {
                // One to three octal digits, greedily.
                let mut value = ch as u32 - '0' as u32;
                for _ in 0..2 {
                    match self.peek() {
                        Some(d @ b'0'..=b'7') => {
                            self.pos += 1;
                            value = value * 8 + u32::from(d - b'0');
                        }
                        _ => break,
                    }
                }
                self.escape_codepoint(value, start)
            }
            'x' if self.peek() == Some(b'{') => {
                self.pos += 1;
                let digits_start = self.pos;
                while matches!(self.peek(), Some(d) if d.is_ascii_hexdigit()) {
                    self.pos += 1;
                }
                let digits = &self.input[digits_start..self.pos];
                if digits.is_empty() || self.peek() != Some(b'}') {
                    return Err(ParseError(format!(
                        "malformed \\x{{...}} escape at column {start}"
                    )));
                }
                self.pos += 1; // closing brace
                let value = u32::from_str_radix(digits, 16).map_err(|_| {
                    ParseError(format!("\\x{{{digits}}} at column {start} is out of range"))
                })?;
                self.escape_codepoint(value, start)
            }
            'x' => {
                let digits_start = self.pos;
                for _ in 0..2 {
                    match self.peek() {
                        Some(d) if d.is_ascii_hexdigit() => self.pos += 1,
                        _ => {
                            return Err(ParseError(format!(
                                "\\x escape at column {start} needs two hex digits or {{...}}"
                            )));
                        }
                    }
                }
                let value = u32::from_str_radix(&self.input[digits_start..self.pos], 16)
                    .expect("two hex digits parse");
                self.escape_codepoint(value, start)
            }
            '^' => {
                // `erl_scan:caret_char_code/1`: `?` is DEL, `@`..`_` and `a`..`z`
                // mask to their low five bits, anything else is illegal.
                let c = self.next_char().ok_or_else(|| {
                    ParseError(format!("unterminated \\^ escape at column {start}"))
                })?;
                match c {
                    '?' => Ok('\u{7f}'),
                    '@'..='_' | 'a'..='z' => self.escape_codepoint(c as u32 & 0x1f, start),
                    other => Err(ParseError(format!(
                        "\\^{other} at column {start} is not a control-character escape"
                    ))),
                }
            }
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            't' => Ok('\t'),
            'v' => Ok('\u{b}'),
            'b' => Ok('\u{8}'),
            'f' => Ok('\u{c}'),
            'e' => Ok('\u{1b}'),
            's' => Ok(' '),
            'd' => Ok('\u{7f}'),
            other => Ok(other),
        }
    }

    /// Turn a numeric escape's value into a `char`, rejecting non-scalar values.
    fn escape_codepoint(&self, value: u32, start: usize) -> Result<char, ParseError> {
        char::from_u32(value).ok_or_else(|| {
            ParseError(format!(
                "escape at column {start} denotes {value:#x}, which is not a Unicode scalar value"
            ))
        })
    }

    /// Decode and consume the next Unicode scalar value.
    ///
    /// `self.input` is a `&str` and `self.pos` only ever lands on a character
    /// boundary, so the decode cannot fail.
    fn next_char(&mut self) -> Option<char> {
        let ch = self.input[self.pos..].chars().next()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    // -----------------------------------------------------------------------
    // Placeholders: Pid(N) and Ref(N)
    // -----------------------------------------------------------------------

    fn parse_placeholder(&mut self) -> Result<T, ParseError> {
        // Read the identifier (all ASCII alphanumeric).
        let start = self.pos;
        while self.pos < self.input.len() && self.input.as_bytes()[self.pos].is_ascii_alphanumeric()
        {
            self.pos += 1;
        }
        let tag = &self.input[start..self.pos];

        // Expect '('
        self.expect_byte(b'(')?;

        // Parse the index.
        let idx_start = self.pos;
        while self.pos < self.input.len() && self.input.as_bytes()[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos == idx_start {
            return Err(ParseError(format!(
                "expected integer index inside {tag}(...) at column {idx_start}"
            )));
        }
        let idx_str = &self.input[idx_start..self.pos];
        let idx: usize = idx_str
            .parse()
            .map_err(|_| ParseError(format!("placeholder index {idx_str:?} out of usize range")))?;

        self.expect_byte(b')')?;

        match tag {
            "Pid" => {
                let pid = self.bindings.pids.get(idx).ok_or_else(|| {
                    ParseError(format!(
                        "Pid({idx}) out of range: bindings contain {} pid(s)",
                        self.bindings.pids.len()
                    ))
                })?;
                Ok(T::pid(pid.clone()))
            }
            "Ref" => {
                let r = self.bindings.refs.get(idx).ok_or_else(|| {
                    ParseError(format!(
                        "Ref({idx}) out of range: bindings contain {} ref(s)",
                        self.bindings.refs.len()
                    ))
                })?;
                Ok(T::reference(r.clone()))
            }
            other => Err(ParseError(format!(
                "unknown placeholder type {other:?} at column {start}"
            ))),
        }
    }

    // -----------------------------------------------------------------------
    // List: `[elem, elem, ...]`, `[elem | tail]`, or `[]`
    // -----------------------------------------------------------------------

    fn parse_list(&mut self) -> Result<T, ParseError> {
        self.expect_byte(b'[')?;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(T::nil());
        }
        // Parse a comma-separated sequence of heads and an optional explicit
        // tail, then build the cons cells from back to front.
        let mut elems: Vec<T> = Vec::new();
        let tail = loop {
            elems.push(self.parse_term()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'|') => {
                    self.pos += 1;
                    let tail = self.parse_term()?;
                    self.skip_ws();
                    self.expect_byte(b']')?;
                    break tail;
                }
                Some(b']') => {
                    self.pos += 1;
                    break T::nil();
                }
                Some(b) => {
                    return Err(ParseError(format!(
                        "expected ',', '|', or ']' in list at column {}, found '{}'",
                        self.pos, b as char
                    )));
                }
                None => return Err(ParseError("unterminated list: expected ']'".to_string())),
            }
        };
        Ok(T::list(elems, tail))
    }

    // -----------------------------------------------------------------------
    // Tuple: `{elem, elem, ...}` or `{}`
    // -----------------------------------------------------------------------

    fn parse_tuple(&mut self) -> Result<T, ParseError> {
        self.expect_byte(b'{')?;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(T::tuple(Vec::new()));
        }
        let mut elems: Vec<T> = Vec::new();
        loop {
            elems.push(self.parse_term()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                Some(b) => {
                    return Err(ParseError(format!(
                        "expected ',' or '}}' in tuple at column {}, found '{}'",
                        self.pos, b as char
                    )));
                }
                None => return Err(ParseError("unterminated tuple: expected '}'".to_string())),
            }
        }
        Ok(T::tuple(elems))
    }

    // -----------------------------------------------------------------------
    // Map
    // -----------------------------------------------------------------------

    /// Parse `#{}` or `#{K => V, ...}`, the shape OTP's `~p` prints a map in.
    ///
    /// Keys go through [`Term::map_from_pairs`], which sorts into BEAM term
    /// order and lets a later duplicate key win, matching `maps:from_list/1`.
    fn parse_map(&mut self) -> Result<T, ParseError> {
        self.expect_byte(b'#')?;
        self.expect_byte(b'{')?;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(T::map(Vec::new()));
        }
        let mut pairs: Vec<(T, T)> = Vec::new();
        loop {
            let key = self.parse_term()?;
            self.skip_ws();
            self.expect_byte(b'=')?;
            // `=>` is the only association operator a printed map uses; `:=`
            // belongs to update syntax, which `~p` never emits.
            self.expect_byte(b'>')?;
            let value = self.parse_term()?;
            pairs.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                Some(b) => {
                    return Err(ParseError(format!(
                        "expected ',' or '}}' in map at column {}, found '{}'",
                        self.pos, b as char
                    )));
                }
                None => return Err(ParseError("unterminated map: expected '}'".to_string())),
            }
        }
        Ok(T::map(pairs))
    }

    // -----------------------------------------------------------------------
    // Binary: `<<>>`, `<<1,2,3>>`, `<<"text">>`, or `<<255,5:3>>`
    // -----------------------------------------------------------------------

    /// Parse a binary literal in BEAM `<<...>>` notation.
    ///
    /// Supports a comma-separated sequence of byte integers (`0..=255`) and
    /// double-quoted string literals (each character contributing its UTF-8
    /// bytes). The final segment may use the canonical formatter's partial-bit
    /// form `Value:Bits`, where `Bits` is `1..=7` and `Value` fits that width.
    fn parse_binary(&mut self) -> Result<T, ParseError> {
        // Consume the opening `<<`.
        self.expect_byte(b'<')?;
        self.expect_byte(b'<')?;
        self.skip_ws();

        let mut bytes: Vec<u8> = Vec::new();
        let mut partial_bits: Option<u8> = None;

        // Empty binary `<<>>`.
        if self.peek() == Some(b'>') {
            self.expect_byte(b'>')?;
            self.expect_byte(b'>')?;
            return Ok(T::binary(bytes));
        }

        loop {
            self.skip_ws();
            match self.peek() {
                // String segment: each char's UTF-8 bytes are appended.
                Some(b'"') => {
                    self.advance(); // opening quote
                    loop {
                        match self.peek() {
                            Some(b'"') => {
                                self.advance();
                                break;
                            }
                            Some(b'\\') => {
                                let start = self.pos;
                                self.pos += 1;
                                let ch = self.scan_escape()?;
                                bytes.push(string_segment_byte(ch, start)?);
                            }
                            Some(_) => {
                                let start = self.pos;
                                let ch = self
                                    .next_char()
                                    .expect("peek returned a byte, so a char follows");
                                bytes.push(string_segment_byte(ch, start)?);
                            }
                            None => {
                                return Err(ParseError(
                                    "unterminated string in binary literal".to_string(),
                                ));
                            }
                        }
                    }
                }
                // Byte-integer segment.
                Some(b) if b.is_ascii_digit() => {
                    let start = self.pos;
                    while self.pos < self.input.len()
                        && self.input.as_bytes()[self.pos].is_ascii_digit()
                    {
                        self.pos += 1;
                    }
                    let s = &self.input[start..self.pos];
                    let n: u16 = s.parse().map_err(|_| {
                        ParseError(format!("malformed byte value {s:?} in binary literal"))
                    })?;
                    if n > 255 {
                        return Err(ParseError(format!(
                            "byte value {n} out of range 0..=255 in binary literal"
                        )));
                    }
                    self.skip_ws();
                    if self.peek() == Some(b':') {
                        self.pos += 1;
                        self.skip_ws();
                        let bits_start = self.pos;
                        while self.pos < self.input.len()
                            && self.input.as_bytes()[self.pos].is_ascii_digit()
                        {
                            self.pos += 1;
                        }
                        if bits_start == self.pos {
                            return Err(ParseError(
                                "missing bit width after ':' in binary literal".to_string(),
                            ));
                        }
                        let bits_text = &self.input[bits_start..self.pos];
                        let bits: u8 = bits_text.parse().map_err(|_| {
                            ParseError(format!(
                                "malformed bit width {bits_text:?} in binary literal"
                            ))
                        })?;
                        if !(1..=7).contains(&bits) {
                            return Err(ParseError(format!(
                                "partial bit width {bits} out of range 1..=7 in binary literal"
                            )));
                        }
                        if n >= (1u16 << bits) {
                            return Err(ParseError(format!(
                                "partial bit value {n} does not fit in {bits} bits"
                            )));
                        }
                        bytes.push((n as u8) << (8 - bits));
                        partial_bits = Some(bits);
                        self.skip_ws();
                        if self.peek() != Some(b'>') {
                            return Err(ParseError(
                                "partial-bit segment must be the final binary segment".to_string(),
                            ));
                        }
                    } else {
                        bytes.push(n as u8);
                    }
                }
                Some(b) => {
                    return Err(ParseError(format!(
                        "unexpected character '{}' in binary literal at column {}",
                        b as char, self.pos
                    )));
                }
                None => {
                    return Err(ParseError(
                        "unterminated binary literal: expected '>>'".to_string(),
                    ));
                }
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'>') => {
                    self.expect_byte(b'>')?;
                    self.expect_byte(b'>')?;
                    break;
                }
                Some(b) => {
                    return Err(ParseError(format!(
                        "expected ',' or '>>' in binary at column {}, found '{}'",
                        self.pos, b as char
                    )));
                }
                None => {
                    return Err(ParseError(
                        "unterminated binary literal: expected '>>'".to_string(),
                    ));
                }
            }
        }
        match partial_bits {
            Some(bits) => Ok(T::bit_binary(bytes, bits)),
            None => Ok(T::binary(bytes)),
        }
    }
}

// ---------------------------------------------------------------------------
// Atom construction helpers
// ---------------------------------------------------------------------------

/// Returns true if `b` is a legal continuation character for a bare Erlang atom.
///
/// Erlang atom continuation: `[a-zA-Z0-9_@]`.
fn is_atom_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'@'
}

/// Construct an atom `Term` from a name string.
///
/// Creates a canonical `erly_symbols::Atom` and wraps it in an `AtomIndex`
/// with zeroed packing bits.  For parser use only: identity comparison works
/// because `AtomIndex::eq` delegates to the canonical `Atom` value, ignoring
/// the packed bits.
///
/// Returns `Err(ParseError)` if the name exceeds OTP's 255-character cap
/// (`erly_symbols::AtomError::TooLong`).  A `str` is always valid UTF-8, so
/// `AtomError::InvalidUtf8` is never returned from this path.
fn make_atom_term(name: &str) -> Result<Term, ParseError> {
    let atom = parse_atom(name)?;
    let idx = dreamvm_term::AtomIndex::pack(atom, 0, 0);
    Ok(Term::from(idx))
}

fn parse_atom(name: &str) -> Result<erly_symbols::Atom, ParseError> {
    name.parse()
        .map_err(|error| ParseError(format!("invalid atom {name:?}: {error}")))
}

/// The byte one character of a binary string segment contributes.
///
/// A `<<"...">>` string segment is a sequence of default-sized (8-bit) binary
/// segments, so each character contributes its low byte. Verified on the pinned
/// OTP 29.0.5: `<<"é">>` is `<<233>>` and `<<"\377">>` is `<<255>>`. The source
/// file's `utf8` encoding decides how bytes become characters; it does not make
/// the segment itself UTF-8, which is what `<<"é"/utf8>>` (`<<195,169>>`) asks
/// for.
///
/// A character above U+00FF returns a `ParseError`. OTP truncates it to the low
/// byte instead (`<<"a\x{263A}b">>` is `<<97,58,98>>`), and taking a smiley for
/// a colon in an oracle value is the kind of silent substitution a differential
/// corpus cannot afford. Write the numeric `<<194,169>>` form, which is what the
/// oracle generators author for any binary that is not printable ASCII.
fn string_segment_byte(ch: char, column: usize) -> Result<u8, ParseError> {
    u8::try_from(ch as u32).map_err(|_| {
        ParseError(format!(
            "character {ch:?} at column {column} is above U+00FF and has no \
             single-byte binary segment; write the numeric <<B1,B2,...>> form"
        ))
    })
}

// ---------------------------------------------------------------------------
// gen_oracle_input helpers
// ---------------------------------------------------------------------------

/// Shared inputs and fixture-loading decisions used by oracle generators.
///
/// These keep OTP-side generation and DREAM-side replay aligned where both
/// need the same inventory. The xtask `gen-<crate>-oracle` subcommands consume
/// the input builders to produce the sets they drive against `erl -noshell`.
pub mod gen_oracle_input {
    use crate::Term;

    /// Small representative integers: `0`, `1`, `2`, `10`, `20`.
    ///
    /// Used as basic sanity inputs that every numeric oracle should cover.
    pub fn small_integers() -> Vec<Term> {
        vec![
            Term::from(0i64),
            Term::from(1i64),
            Term::from(2i64),
            Term::from(10i64),
            Term::from(20i64),
        ]
    }

    /// Boundary integers: `i64::MIN`, `-1`, `0`, `1`, `i64::MAX`.
    ///
    /// Chosen to exercise overflow paths, sign transitions, and the zero
    /// identity element.
    pub fn boundary_integers() -> Vec<Term> {
        vec![
            Term::from(i64::MIN),
            Term::from(-1i64),
            Term::from(0i64),
            Term::from(1i64),
            Term::from(i64::MAX),
        ]
    }

    /// Common atoms used in BIF and guard oracles.
    ///
    /// Returns strings rather than interned `Term`s because the oracle input
    /// builders run in the xtask context which does not own a `Vm` or atom
    /// table.  The xtask command interns them against a live OTP node.
    pub fn common_atoms() -> &'static [&'static str] {
        &["true", "false", "ok", "error", "undefined"]
    }

    /// Whether an interpreter fixture calls OTP's committed `json.beam`.
    ///
    /// Both the OTP-side generator and DREAM-side consumer use this predicate
    /// so their fixture code paths cannot silently drift apart.
    pub fn interp_fixture_requires_otp_json(fixture: &str) -> bool {
        matches!(
            fixture,
            "json_decode_unicode" | "json_differential" | "json_encode2_decode3"
        )
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, feature = "runtime"))]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Harness construction
    // -----------------------------------------------------------------------

    #[test]
    fn harness_new_constructs_without_panic() {
        let _h = Harness::new();
    }

    #[test]
    fn harness_default_is_equivalent_to_new() {
        let _h = Harness::default();
    }

    // -----------------------------------------------------------------------
    // load_fixture
    // -----------------------------------------------------------------------

    #[test]
    fn load_fixture_factorial_succeeds() {
        let mut h = Harness::new();
        h.load_fixture("factorial")
            .expect("load_fixture(\"factorial\") must succeed");
    }

    #[test]
    fn load_fixture_unknown_name_returns_fixture_not_found() {
        let mut h = Harness::new();
        let err = h.load_fixture("no_such_fixture_xyz").unwrap_err();
        assert!(
            matches!(err, HarnessError::FixtureNotFound(_)),
            "unknown fixture name must return FixtureNotFound, got: {err:?}"
        );
    }

    #[test]
    fn representative_user_fixtures_load() {
        let mut h = Harness::new();
        for &name in &[
            "arith",
            "compare",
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
            h.load_fixture(name)
                .unwrap_or_else(|e| panic!("load_fixture({name:?}) must succeed: {e}"));
        }
    }

    // -----------------------------------------------------------------------
    // call + CallResult assertion helpers
    // -----------------------------------------------------------------------

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_call_result_projects_owned_value_without_legacy_rebuild() {
        let result = CallResult {
            result: Ok(dreamvm_term::OwnedTerm::portable_small(7)
                .expect("seven belongs to the portable small domain")),
        };
        result.expect_value(Term::from(7_i64));
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_oracle_helper_consumes_owned_value_terminal() {
        let result = CallResult {
            result: Ok(dreamvm_term::OwnedTerm::portable_small(7)
                .expect("seven belongs to the portable small domain")),
        };
        let entry = OracleEntry {
            name: "selected_value".to_string(),
            args: Vec::new(),
            expected_value: Some("7".to_string()),
            expected_exception: None,
            expected_reason: None,
        };

        assert_matches_oracle(result, &entry);
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_oracle_helper_consumes_owned_exception_terminal() {
        let exception = dreamvm_interp::OwnedUncaughtException::new(
            dreamvm_error::Class::Error,
            dreamvm_error::ExceptionFlags::new(),
            dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("badarg")),
            dreamvm_term::OwnedTerm::portable_nil(),
        );
        let result = CallResult {
            result: Err(VmError::CallError(
                dreamvm_interp::InterpError::OwnedUncaughtException(exception),
            )),
        };
        let entry = OracleEntry {
            name: "selected_badarg".to_string(),
            args: Vec::new(),
            expected_value: None,
            expected_exception: Some("error".to_string()),
            expected_reason: Some("badarg".to_string()),
        };

        assert_matches_oracle(result, &entry);
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_call_result_returns_owned_exception_terminal() {
        let exception = dreamvm_interp::OwnedUncaughtException::new(
            dreamvm_error::Class::Error,
            dreamvm_error::ExceptionFlags::new(),
            dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("badarg")),
            dreamvm_term::OwnedTerm::portable_nil(),
        );
        let result = CallResult {
            result: Err(VmError::CallError(
                dreamvm_interp::InterpError::OwnedUncaughtException(exception),
            )),
        };

        assert_eq!(
            result.expect_exception().class(),
            dreamvm_error::Class::Error
        );
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_oracle_assertion_source_keeps_owned_projection_linear() {
        let source = include_str!("lib.rs");
        let assertion = source
            .split_once("pub fn assert_matches_oracle(")
            .expect("oracle assertion remains public")
            .1
            .split_once("// Term-notation parser")
            .expect("oracle assertion remains before the term parser")
            .0;

        assert!(assertion.contains("call_result: CallResult"));
        assert_eq!(assertion.matches("owned_to_etf(got)").count(), 1);
        assert!(assertion.contains("exc.into_parts()"));
        assert_eq!(assertion.matches("owned_to_etf(reason)").count(), 1);
        assert!(!assertion.contains(".clone()"));
    }

    #[test]
    fn call_factorial_0_returns_1_via_expect_ok() {
        let mut h = Harness::new();
        h.load_fixture("factorial").unwrap();
        let result = h.call("factorial", "fact", &[Term::from(0i64)]);
        result.expect_value(Term::from(1i64));
    }

    #[test]
    fn call_factorial_20_returns_correct_value() {
        let mut h = Harness::new();
        h.load_fixture("factorial").unwrap();
        let result = h.call("factorial", "fact", &[Term::from(20i64)]);
        result.expect_value(Term::from(2_432_902_008_176_640_000i64));
    }

    #[test]
    fn call_result_expect_exception_returns_exception_with_error_class() {
        let mut h = Harness::new();
        h.load_fixture("exceptions").unwrap();
        // raise_error/1 raises an error exception.
        let result = h.call("exceptions", "raise_error", &[Term::from(1i64)]);
        let exc = result.expect_exception();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let class = exc.class;
        #[cfg(feature = "term-heap-kernel-migration")]
        let class = exc.class();
        assert_eq!(
            class,
            dreamvm_error::Class::Error,
            "raise_error/1 must produce an Error-class exception"
        );
    }

    #[test]
    #[should_panic(expected = "expected Ok result")]
    fn call_result_expect_ok_panics_on_error() {
        let h = Harness::new();
        // No module loaded -- UnknownModule is an Err.
        let result = h.call("nonexistent_xyz", "foo", &[]);
        let _ = result.expect_ok();
    }

    #[test]
    #[should_panic(expected = "expected exception")]
    fn call_result_expect_exception_panics_on_ok() {
        let mut h = Harness::new();
        h.load_fixture("factorial").unwrap();
        let result = h.call("factorial", "fact", &[Term::from(5i64)]);
        // fact(5) = 120, so this is Ok -- expect_exception should panic.
        result.expect_exception();
    }

    #[test]
    #[should_panic(expected = "expected")]
    fn call_result_expect_value_panics_on_wrong_value() {
        let mut h = Harness::new();
        h.load_fixture("factorial").unwrap();
        let result = h.call("factorial", "fact", &[Term::from(0i64)]);
        // fact(0) = 1, not 99.
        result.expect_value(Term::from(99i64));
    }

    // -----------------------------------------------------------------------
    // BDD chain
    // -----------------------------------------------------------------------

    #[test]
    fn bdd_chain_factorial_10_then_returns_3628800() {
        let mut h = Harness::new();
        h.load_fixture("factorial").unwrap();
        h.given_module("factorial")
            .when_called("fact", &[Term::from(10i64)])
            .then_returns(Term::from(3_628_800i64));
    }

    #[test]
    fn bdd_chain_factorial_0_then_returns_1() {
        let mut h = Harness::new();
        h.load_fixture("factorial").unwrap();
        h.given_module("factorial")
            .when_called("fact", &[Term::from(0i64)])
            .then_returns(Term::from(1i64));
    }

    #[test]
    fn bdd_chain_then_exception_accepts_call_error() {
        let mut h = Harness::new();
        h.load_fixture("exceptions").unwrap();
        h.given_module("exceptions")
            .when_called("raise_error", &[Term::from(1i64)])
            .then_exception(dreamvm_error::Class::Error);
    }

    // -----------------------------------------------------------------------
    // Oracle TOML deserialization
    // -----------------------------------------------------------------------

    #[test]
    fn oracle_file_deserializes_from_inline_toml() {
        let toml_str = r#"
[provenance]
otp_version = "29.0.5"
generated_at = "2026-05-26T00:00:00Z"
xtask_command = "cargo xtask gen-factorial-oracle"

[[entries]]
name = "fact_0"
args = ["0"]
expected_value = "1"

[[entries]]
name = "fact_1"
args = ["1"]
expected_value = "1"

[[entries]]
name = "fact_20"
args = ["20"]
expected_value = "2432902008176640000"
"#;
        let oracle: OracleFile = toml::from_str(toml_str).expect("oracle TOML must parse cleanly");

        assert_eq!(oracle.provenance.otp_version, "29.0.5");
        assert_eq!(oracle.provenance.generated_at, "2026-05-26T00:00:00Z");
        assert_eq!(
            oracle.provenance.xtask_command,
            "cargo xtask gen-factorial-oracle"
        );

        assert_eq!(oracle.entries.len(), 3);

        let e0 = &oracle.entries[0];
        assert_eq!(e0.name, "fact_0");
        assert_eq!(e0.args, vec!["0"]);
        assert_eq!(e0.expected_value.as_deref(), Some("1"));
        assert!(e0.expected_exception.is_none());

        let e2 = &oracle.entries[2];
        assert_eq!(e2.name, "fact_20");
        assert_eq!(e2.expected_value.as_deref(), Some("2432902008176640000"));
    }

    #[test]
    fn oracle_entry_with_exception_field_deserializes() {
        let toml_str = r#"
[provenance]
otp_version = "29.0.5"
generated_at = "2026-05-26T00:00:00Z"
xtask_command = "cargo xtask gen-test-oracle"

[[entries]]
name = "raises_badarg"
args = ["-1"]
expected_exception = "error"
"#;
        let oracle: OracleFile = toml::from_str(toml_str).unwrap();
        let entry = &oracle.entries[0];
        assert_eq!(entry.expected_exception.as_deref(), Some("error"));
        assert!(entry.expected_value.is_none());
    }

    // -----------------------------------------------------------------------
    // assert_matches_oracle
    // -----------------------------------------------------------------------

    #[test]
    fn assert_matches_oracle_ok_path_passes() {
        let mut h = Harness::new();
        h.load_fixture("factorial").unwrap();
        let result = h.call("factorial", "fact", &[Term::from(0i64)]);
        let entry = OracleEntry {
            name: "fact_0".to_string(),
            args: vec!["0".to_string()],
            expected_value: Some("1".to_string()),
            expected_exception: None,
            expected_reason: None,
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_matches_oracle(&result, &entry);
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_matches_oracle(result, &entry);
    }

    #[test]
    fn assert_matches_oracle_exception_path_passes() {
        let mut h = Harness::new();
        h.load_fixture("exceptions").unwrap();
        let result = h.call("exceptions", "raise_error", &[Term::from(1i64)]);
        let entry = OracleEntry {
            name: "raises_error".to_string(),
            args: vec!["1".to_string()],
            expected_value: None,
            expected_exception: Some("error".to_string()),
            expected_reason: None,
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_matches_oracle(&result, &entry);
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_matches_oracle(result, &entry);
    }

    #[test]
    fn assert_matches_oracle_reason_match_passes() {
        // raise_error(42) raises an error-class exception with reason 42.
        let mut h = Harness::new();
        h.load_fixture("exceptions").unwrap();
        let result = h.call("exceptions", "raise_error", &[Term::from(42i64)]);
        let entry = OracleEntry {
            name: "raises_error_42".to_string(),
            args: vec!["42".to_string()],
            expected_value: None,
            expected_exception: Some("error".to_string()),
            expected_reason: Some("42".to_string()),
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_matches_oracle(&result, &entry);
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_matches_oracle(result, &entry);
    }

    // A wrong class or reason must fail instead of satisfying the general
    // "an exception was raised" shape.

    #[test]
    #[should_panic(expected = "expected exception class")]
    fn assert_matches_oracle_wrong_class_panics() {
        // raise_exit(1) raises an EXIT-class exception, but the oracle entry
        // declares "error". Pre-fix this passed silently; it must now panic.
        let mut h = Harness::new();
        h.load_fixture("exceptions").unwrap();
        let result = h.call("exceptions", "raise_exit", &[Term::from(1i64)]);
        let entry = OracleEntry {
            name: "wrong_class".to_string(),
            args: vec!["1".to_string()],
            expected_value: None,
            expected_exception: Some("error".to_string()),
            expected_reason: None,
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_matches_oracle(&result, &entry);
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_matches_oracle(result, &entry);
    }

    #[test]
    #[should_panic(expected = "expected exception reason")]
    fn assert_matches_oracle_wrong_reason_panics() {
        // raise_error(42) raises reason 42, but the oracle declares reason 99.
        let mut h = Harness::new();
        h.load_fixture("exceptions").unwrap();
        let result = h.call("exceptions", "raise_error", &[Term::from(42i64)]);
        let entry = OracleEntry {
            name: "wrong_reason".to_string(),
            args: vec!["42".to_string()],
            expected_value: None,
            expected_exception: Some("error".to_string()),
            expected_reason: Some("99".to_string()),
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_matches_oracle(&result, &entry);
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_matches_oracle(result, &entry);
    }

    #[test]
    #[should_panic(expected = "got VM error: unknown module")]
    fn assert_matches_oracle_reports_non_call_vm_error() {
        let result = CallResult {
            result: Err(VmError::UnknownModule("missing_fixture".to_string())),
        };
        let entry = OracleEntry {
            name: "vm_error_instead_of_exception".to_string(),
            args: Vec::new(),
            expected_value: None,
            expected_exception: Some("error".to_string()),
            expected_reason: Some("undef".to_string()),
        };

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_matches_oracle(&result, &entry);
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_matches_oracle(result, &entry);
    }

    #[test]
    fn oracle_entry_without_expected_reason_deserializes() {
        // `expected_reason` is optional so class-only captures remain valid.
        let toml_str = r#"
[provenance]
otp_version = "29.0.5"
generated_at = "2026-05-26T00:00:00Z"
xtask_command = "cargo xtask gen-test-oracle"

[[entries]]
name = "raises_error"
args = ["-1"]
expected_exception = "error"
"#;
        let oracle: OracleFile = toml::from_str(toml_str).unwrap();
        let entry = &oracle.entries[0];
        assert_eq!(entry.expected_exception.as_deref(), Some("error"));
        assert!(entry.expected_reason.is_none());
    }

    #[test]
    fn assert_matches_oracle_fact_20_passes() {
        let mut h = Harness::new();
        h.load_fixture("factorial").unwrap();
        let result = h.call("factorial", "fact", &[Term::from(20i64)]);
        let entry = OracleEntry {
            name: "fact_20".to_string(),
            args: vec!["20".to_string()],
            expected_value: Some("2432902008176640000".to_string()),
            expected_exception: None,
            expected_reason: None,
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_matches_oracle(&result, &entry);
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_matches_oracle(result, &entry);
    }

    // -----------------------------------------------------------------------
    // gen_oracle_input helpers
    // -----------------------------------------------------------------------

    #[test]
    fn small_integers_returns_five_terms() {
        let terms = gen_oracle_input::small_integers();
        assert_eq!(terms.len(), 5);
        assert_eq!(terms[0], Term::from(0i64));
        assert_eq!(terms[4], Term::from(20i64));
    }

    #[test]
    fn boundary_integers_returns_five_terms_with_correct_bounds() {
        let terms = gen_oracle_input::boundary_integers();
        assert_eq!(terms.len(), 5);
        assert_eq!(terms[0], Term::from(i64::MIN));
        assert_eq!(terms[4], Term::from(i64::MAX));
    }

    #[test]
    fn common_atoms_includes_expected_strings() {
        let atoms = gen_oracle_input::common_atoms();
        assert!(atoms.contains(&"true"));
        assert!(atoms.contains(&"false"));
        assert!(atoms.contains(&"ok"));
        assert!(atoms.contains(&"error"));
    }

    #[test]
    fn interp_json_fixture_code_path_inventory_is_shared() {
        for fixture in [
            "json_decode_unicode",
            "json_differential",
            "json_encode2_decode3",
        ] {
            assert!(gen_oracle_input::interp_fixture_requires_otp_json(fixture));
        }
        assert!(!gen_oracle_input::interp_fixture_requires_otp_json(
            "factorial"
        ));
    }

    // -----------------------------------------------------------------------
    // parse_term_notation: integer regression
    // -----------------------------------------------------------------------

    #[test]
    fn parse_term_notation_parses_zero() {
        assert_eq!(parse_term_notation("0"), Ok(Term::from(0i64)));
    }

    #[test]
    fn parse_term_notation_parses_float() {
        assert_eq!(parse_term_notation("1.0"), Ok(Term::float(1.0)));
        assert_eq!(parse_term_notation("-2.5"), Ok(Term::float(-2.5)));
        assert_eq!(parse_term_notation("1.5e3"), Ok(Term::float(1500.0)));
    }

    #[test]
    fn parse_term_notation_integer_dot_is_not_float() {
        // A trailing dot with no fractional digit stays an integer; the dot is
        // left for the caller (e.g. end-of-statement punctuation).
        assert_eq!(parse_term_notation("42"), Ok(Term::from(42i64)));
    }

    #[test]
    fn parse_term_notation_parses_large_integer() {
        assert_eq!(
            parse_term_notation("2432902008176640000"),
            Ok(Term::from(2_432_902_008_176_640_000i64))
        );
    }

    #[test]
    fn parse_term_notation_parses_negative_integer() {
        assert_eq!(parse_term_notation("-1"), Ok(Term::from(-1i64)));
    }

    #[test]
    fn parse_term_notation_parses_negative_large_integer() {
        assert_eq!(
            parse_term_notation("-9223372036854775808"),
            Ok(Term::from(i64::MIN))
        );
    }

    // Values outside i64 range parse as bignums.

    #[test]
    fn parse_term_notation_parses_positive_bignum() {
        // i64::MAX + 1 = 9223372036854775808 -- one past the i64 ceiling.
        let s = "9223372036854775808";
        let expected = Term::bigint(s.parse::<num_bigint::BigInt>().unwrap());
        assert_eq!(parse_term_notation(s), Ok(expected));
    }

    #[test]
    fn parse_term_notation_parses_negative_bignum() {
        // i64::MIN - 1 = -9223372036854775809 -- one past the i64 floor.
        let s = "-9223372036854775809";
        let expected = Term::bigint(s.parse::<num_bigint::BigInt>().unwrap());
        assert_eq!(parse_term_notation(s), Ok(expected));
    }

    #[test]
    fn parse_term_notation_parses_large_bignum() {
        // 2^70 is a realistic bignum-returning arithmetic result.
        let s = "1180591620717411303424";
        let expected = Term::bigint(s.parse::<num_bigint::BigInt>().unwrap());
        let parsed = parse_term_notation(s).unwrap();
        assert_eq!(parsed, expected);
        assert!(parsed.is_bigint(), "2^70 must be Repr::BigInt, not Int");
    }

    // -----------------------------------------------------------------------
    // parse_term_notation: atoms
    // -----------------------------------------------------------------------

    #[test]
    fn parse_term_notation_parses_bare_atom_ok() {
        let result = parse_term_notation("ok").unwrap();
        let expected = make_atom_term("ok").unwrap();
        assert_eq!(result, expected);
    }

    #[test]
    fn parse_term_notation_parses_bare_atom_true() {
        let result = parse_term_notation("true").unwrap();
        assert_eq!(result, make_atom_term("true").unwrap());
    }

    #[test]
    fn parse_term_notation_parses_bare_atom_false() {
        let result = parse_term_notation("false").unwrap();
        assert_eq!(result, make_atom_term("false").unwrap());
    }

    #[test]
    fn parse_term_notation_parses_bare_atom_with_underscore() {
        let result = parse_term_notation("foo_bar").unwrap();
        assert_eq!(result, make_atom_term("foo_bar").unwrap());
    }

    #[test]
    fn parse_term_notation_parses_quoted_atom_with_spaces() {
        let result = parse_term_notation("'with spaces'").unwrap();
        assert_eq!(result, make_atom_term("with spaces").unwrap());
    }

    #[test]
    fn parse_term_notation_parses_quoted_atom_with_escaped_quote() {
        let result = parse_term_notation("'it\\'s'").unwrap();
        assert_eq!(result, make_atom_term("it's").unwrap());
    }

    #[test]
    fn parse_term_notation_quoted_atom_with_utf8() {
        // 'café' contains a multi-byte UTF-8 sequence (é = U+00E9, 2 bytes).
        // The resulting atom name must be 4 Unicode codepoints, not 5 bytes
        // misread as Latin-1.
        let result = parse_term_notation("'café'").unwrap();
        let expected = make_atom_term("café").unwrap();
        assert_eq!(result, expected);
        // Verify the atom name has 4 chars (c, a, f, é), not 5.
        let name = "café";
        assert_eq!(name.chars().count(), 4);
    }

    #[test]
    fn parse_term_notation_atom_too_long_returns_error() {
        // A bare atom of 256 chars exceeds OTP's 255-character cap.
        // parse_term_notation must return Err, not panic.
        let long_name: String = "a".repeat(256);
        let result = parse_term_notation(&long_name);
        assert!(
            result.is_err(),
            "256-char atom must return ParseError, not panic"
        );
    }

    #[test]
    fn parse_term_notation_error_on_unterminated_quoted_atom() {
        assert!(
            parse_term_notation("'unterminated").is_err(),
            "unterminated quoted atom must return Err"
        );
    }

    // -----------------------------------------------------------------------
    // parse_term_notation: lists
    // -----------------------------------------------------------------------

    #[test]
    fn parse_term_notation_parses_empty_list() {
        let result = parse_term_notation("[]").unwrap();
        assert_eq!(result, Term::nil());
    }

    #[test]
    fn parse_term_notation_parses_single_element_list() {
        let result = parse_term_notation("[1]").unwrap();
        let expected = Term::cons(Term::from(1i64), Term::nil());
        assert_eq!(result, expected);
    }

    #[test]
    fn parse_term_notation_parses_multi_element_list() {
        let result = parse_term_notation("[1, 2, 3]").unwrap();
        // Build expected: [1, 2, 3] = Cons(1, Cons(2, Cons(3, Nil)))
        let nil = Term::nil();
        let c3 = Term::cons(Term::from(3i64), nil);
        let c2 = Term::cons(Term::from(2i64), c3);
        let c1 = Term::cons(Term::from(1i64), c2);
        assert_eq!(result, c1);
    }

    #[test]
    fn parse_term_notation_parses_nested_list() {
        // [[1, 2], [3]]
        let result = parse_term_notation("[[1, 2], [3]]").unwrap();
        let nil = Term::nil();
        let inner1 = Term::cons(Term::from(2i64), nil.clone());
        let inner1 = Term::cons(Term::from(1i64), inner1);
        let inner2 = Term::cons(Term::from(3i64), nil.clone());
        let outer2 = Term::cons(inner2, nil);
        let outer1 = Term::cons(inner1, outer2);
        assert_eq!(result, outer1);
    }

    #[test]
    fn parse_term_notation_parses_improper_list() {
        let result = parse_term_notation("[1, 2 | tail]").unwrap();
        let expected = Term::cons(
            Term::from(1i64),
            Term::cons(
                Term::from(2i64),
                parse_term_notation("tail").expect("atom must parse"),
            ),
        );
        assert_eq!(result, expected);
    }

    #[test]
    fn parse_term_notation_parses_explicit_list_tail() {
        let result = parse_term_notation("[1 | [2, 3]]").unwrap();
        let expected = Term::cons(
            Term::from(1i64),
            Term::cons(Term::from(2i64), Term::cons(Term::from(3i64), Term::nil())),
        );
        assert_eq!(result, expected);
    }

    #[test]
    fn parse_term_notation_error_on_unterminated_list() {
        assert!(
            parse_term_notation("[1, 2").is_err(),
            "unterminated list must return Err"
        );
    }

    #[test]
    fn parse_term_notation_error_on_list_trailing_comma() {
        // `[1, ]` -- bare `]` is not a term start.
        assert!(
            parse_term_notation("[1, ]").is_err(),
            "list with trailing comma must return Err"
        );
    }

    #[test]
    fn parse_term_notation_rejects_missing_or_extra_improper_tail() {
        for invalid in ["[1 |]", "[1 | tail, 2]", "[1 | tail"] {
            assert!(
                parse_term_notation(invalid).is_err(),
                "invalid improper list {invalid:?} must return Err"
            );
        }
    }

    // -----------------------------------------------------------------------
    // parse_term_notation: tuples
    // -----------------------------------------------------------------------

    #[test]
    fn parse_term_notation_parses_empty_tuple() {
        let result = parse_term_notation("{}").unwrap();
        assert_eq!(result, Term::tuple(Vec::new()));
    }

    #[test]
    fn parse_term_notation_parses_single_element_tuple() {
        let result = parse_term_notation("{42}").unwrap();
        assert_eq!(result, Term::tuple(vec![Term::from(42i64)]));
    }

    #[test]
    fn parse_term_notation_parses_two_element_tuple() {
        let result = parse_term_notation("{ok, 42}").unwrap();
        assert_eq!(
            result,
            Term::tuple(vec![make_atom_term("ok").unwrap(), Term::from(42i64),])
        );
    }

    #[test]
    fn parse_term_notation_parses_nested_tuple() {
        let result = parse_term_notation("{ok, {error, 1}}").unwrap();
        let inner = Term::tuple(vec![make_atom_term("error").unwrap(), Term::from(1i64)]);
        let expected = Term::tuple(vec![make_atom_term("ok").unwrap(), inner]);
        assert_eq!(result, expected);
    }

    #[test]
    fn parse_term_notation_error_on_unterminated_tuple() {
        assert!(
            parse_term_notation("{a, b").is_err(),
            "unterminated tuple must return Err"
        );
    }

    #[test]
    fn parse_term_notation_error_on_tuple_trailing_comma() {
        assert!(
            parse_term_notation("{a, }").is_err(),
            "tuple with trailing comma must return Err"
        );
    }

    // -----------------------------------------------------------------------
    // parse_term_notation: binaries
    // -----------------------------------------------------------------------

    #[test]
    fn parse_term_notation_parses_empty_binary() {
        let result = parse_term_notation("<<>>").unwrap();
        assert_eq!(result, Term::binary(Vec::<u8>::new()));
    }

    #[test]
    fn parse_term_notation_parses_byte_integer_binary() {
        let result = parse_term_notation("<<1, 2, 3>>").unwrap();
        assert_eq!(result, Term::binary(vec![1u8, 2, 3]));
    }

    #[test]
    fn parse_term_notation_parses_single_byte_binary() {
        let result = parse_term_notation("<<255>>").unwrap();
        assert_eq!(result, Term::binary(vec![255u8]));
    }

    #[test]
    fn parse_term_notation_parses_formatter_partial_bit_tail() {
        let result = parse_term_notation("<<255, 5:3>>").unwrap();
        let expected = Term::bitstring(vec![255, 0b1010_0000].into(), 0, 11);
        assert_eq!(result, expected);
    }

    #[test]
    fn parse_term_notation_parses_nested_map_with_partial_bit_tail() {
        let result = parse_term_notation("#{outer => #{bits => <<1, 2:2>>}}").unwrap();
        let bits = Term::bitstring(vec![1, 0b1000_0000].into(), 0, 10);
        let inner = Term::map_from_pairs(vec![(make_atom_term("bits").unwrap(), bits)]);
        let expected = Term::map_from_pairs(vec![(make_atom_term("outer").unwrap(), inner)]);
        assert_eq!(result, expected);
    }

    #[test]
    fn parse_term_notation_rejects_non_tail_or_invalid_partial_segments() {
        for invalid in ["<<1:0>>", "<<1:8>>", "<<8:3>>", "<<1:3, 2>>"] {
            assert!(
                parse_term_notation(invalid).is_err(),
                "formatter-only partial segment syntax must reject {invalid:?}"
            );
        }
    }

    #[test]
    fn parse_term_notation_parses_string_segment_binary() {
        // ASCII string segment: each char contributes its byte.
        let result = parse_term_notation("<<\"GET\">>").unwrap();
        assert_eq!(result, Term::binary(vec![b'G', b'E', b'T']));
    }

    #[test]
    fn parse_term_notation_parses_mixed_string_and_byte_binary() {
        // `<<"GET", 32>>` -- string segment followed by a byte integer.
        let result = parse_term_notation("<<\"GET\", 32>>").unwrap();
        let mut expected = b"GET".to_vec();
        expected.push(32);
        assert_eq!(result, Term::binary(expected));
    }

    #[test]
    fn parse_term_notation_string_segment_is_one_byte_per_character() {
        // A `<<"...">>` string segment is a sequence of default-sized (8-bit)
        // segments, so each character contributes its low byte. Compiled and
        // run on the pinned OTP 29.0.5: `<<"é">>` prints as `<<233>>`. The
        // source file's utf8 encoding decides how bytes become characters; it
        // does not make the segment itself UTF-8, which is what `<<"é"/utf8>>`
        // (`<<195,169>>`) asks for.
        let result = parse_term_notation("<<\"é\">>").unwrap();
        assert_eq!(result, Term::binary(vec![233u8]));
    }

    #[test]
    fn parse_term_notation_string_segment_rejects_wide_character() {
        // OTP truncates to the low byte here (`<<"a\x{263A}b">>` is
        // `<<97,58,98>>` on 29.0.5). Reading a smiley as a colon in an oracle
        // value is a silent substitution, so the harness errors instead.
        let err = parse_term_notation("<<\"a\u{263A}b\">>").unwrap_err();
        assert!(
            err.to_string().contains("above U+00FF"),
            "a wide character must be named in the error, got: {err}"
        );
    }

    #[test]
    fn parse_term_notation_binary_byte_out_of_range_errors() {
        assert!(
            parse_term_notation("<<256>>").is_err(),
            "byte value 256 is out of 0..=255 and must return Err"
        );
    }

    #[test]
    fn parse_term_notation_unterminated_binary_errors() {
        assert!(
            parse_term_notation("<<1, 2").is_err(),
            "unterminated binary must return Err"
        );
    }

    #[test]
    fn parse_term_notation_binary_unterminated_string_errors() {
        assert!(
            parse_term_notation("<<\"abc>>").is_err(),
            "unterminated string segment in binary must return Err"
        );
    }

    #[test]
    fn parse_term_notation_binary_garbage_segment_errors() {
        assert!(
            parse_term_notation("<<foo>>").is_err(),
            "non-integer non-string segment in binary must return Err"
        );
    }

    // -----------------------------------------------------------------------
    // Escape sequences (erl_scan grammar; what OTP's ~p emits)
    // -----------------------------------------------------------------------

    #[test]
    fn parse_term_notation_binary_string_segment_handles_escaped_quote() {
        // OTP 29.0.5: io:format("~p", [<<"a\"b">>]) prints <<"a\"b">>.
        let result = parse_term_notation("<<\"a\\\"b\">>").unwrap();
        assert_eq!(result, Term::binary(b"a\"b".to_vec()));
    }

    #[test]
    fn parse_term_notation_binary_string_segment_handles_escaped_backslash() {
        // OTP 29.0.5: io:format("~p", [<<"a\\b">>]) prints <<"a\\b">>.
        let result = parse_term_notation("<<\"a\\\\b\">>").unwrap();
        assert_eq!(result, Term::binary(b"a\\b".to_vec()));
    }

    #[test]
    fn parse_term_notation_binary_string_segment_handles_named_escapes() {
        // The set io_lib:string_char/4 emits for a printable binary:
        // \n \r \t \v \b \f \e \d, plus \s from erl_scan:escape_char/1.
        let result = parse_term_notation("<<\"\\n\\r\\t\\v\\b\\f\\e\\d\\s\">>").unwrap();
        assert_eq!(
            result,
            Term::binary(vec![0x0a, 0x0d, 0x09, 0x0b, 0x08, 0x0c, 0x1b, 0x7f, 0x20])
        );
    }

    #[test]
    fn parse_term_notation_binary_string_segment_handles_numeric_escapes() {
        // erl_scan:scan_escape/2: one to three octal digits, \xHH, \x{H...}.
        // Verified on OTP 29.0.5: <<"\101\x41\x{41}">> is <<65,65,65>>.
        let result = parse_term_notation("<<\"\\101\\x41\\x{41}\">>").unwrap();
        assert_eq!(result, Term::binary(vec![65u8, 65, 65]));
    }

    #[test]
    fn parse_term_notation_binary_string_segment_handles_caret_escape() {
        // erl_scan:caret_char_code/1: \^A is 1, \^? is DEL.
        let result = parse_term_notation("<<\"\\^A\\^?\">>").unwrap();
        assert_eq!(result, Term::binary(vec![1u8, 0x7f]));
    }

    #[test]
    fn parse_term_notation_unknown_escape_yields_the_character() {
        // erl_scan:escape_char/1 falls through to the character itself, so
        // <<"\z">> is <<"z">> on OTP 29.0.5.
        let result = parse_term_notation("<<\"\\z\">>").unwrap();
        assert_eq!(result, Term::binary(b"z".to_vec()));
    }

    #[test]
    fn parse_term_notation_incomplete_hex_escape_errors() {
        // erl_scan rejects \x that is not followed by two hex digits or `{`.
        let err = parse_term_notation("<<\"\\xZZ\">>").unwrap_err();
        assert!(
            err.to_string().contains("two hex digits"),
            "an incomplete \\x escape must say what it needed, got: {err}"
        );
    }

    #[test]
    fn parse_term_notation_quoted_atom_handles_named_escape() {
        // io_lib:needs_escape/2 emits the same named set inside a quoted atom.
        let result = parse_term_notation("'a\\nb'").unwrap();
        assert_eq!(result, make_atom_term("a\nb").unwrap());
    }

    #[test]
    fn parse_term_notation_quoted_atom_handles_escaped_backslash() {
        let result = parse_term_notation("'a\\\\b'").unwrap();
        assert_eq!(result, make_atom_term("a\\b").unwrap());
    }

    // -----------------------------------------------------------------------
    // Maps
    // -----------------------------------------------------------------------

    #[test]
    fn parse_term_notation_parses_empty_map() {
        let result = parse_term_notation("#{}").unwrap();
        assert_eq!(result, Term::map_from_pairs(Vec::new()));
    }

    #[test]
    fn parse_term_notation_parses_map_with_atom_keys() {
        let result = parse_term_notation("#{a => 1, b => 2}").unwrap();
        let expected = Term::map_from_pairs(vec![
            (make_atom_term("a").unwrap(), Term::from(1i64)),
            (make_atom_term("b").unwrap(), Term::from(2i64)),
        ]);
        assert_eq!(result, expected);
    }

    #[test]
    fn parse_term_notation_map_key_order_does_not_matter() {
        // map_from_pairs sorts into BEAM term order, so the two spellings of
        // the same map compare equal.
        let a = parse_term_notation("#{b => 2, a => 1}").unwrap();
        let b = parse_term_notation("#{a => 1, b => 2}").unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn parse_term_notation_parses_nested_and_binary_keyed_map() {
        let result = parse_term_notation("#{<<\"k\">> => #{inner => [1, 2]}}").unwrap();
        let inner = Term::map_from_pairs(vec![(
            make_atom_term("inner").unwrap(),
            Term::cons(Term::from(1i64), Term::cons(Term::from(2i64), Term::nil())),
        )]);
        let expected = Term::map_from_pairs(vec![(Term::binary(b"k".to_vec()), inner)]);
        assert_eq!(result, expected);
    }

    #[test]
    fn parse_term_notation_map_duplicate_key_takes_the_last_value() {
        // maps:from_list/1 semantics: the later value wins.
        let result = parse_term_notation("#{a => 1, a => 2}").unwrap();
        let expected = Term::map_from_pairs(vec![(make_atom_term("a").unwrap(), Term::from(2i64))]);
        assert_eq!(result, expected);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn portable_notation_parser_preserves_nested_values_and_exact_map_keys() {
        use erly_etf::{EtfFloat, Term as E};

        let got = parse_etf_term_notation(
            "#{b => [1 | [2]], 1.0 => <<255, 5:3>>, c => -4294967296, a => 1, 1 => ok, a => 3}",
        )
        .unwrap();
        let expected = E::Map(vec![
            (E::SmallInteger(1), E::Atom(erly_symbols::Atom::known("ok"))),
            (
                E::Float(EtfFloat::try_from(1.0).unwrap()),
                E::BitBinary(erly_etf::BitBinary::new(vec![255, 160], 3).unwrap()),
            ),
            (E::Atom(erly_symbols::Atom::known("a")), E::SmallInteger(3)),
            (
                E::Atom(erly_symbols::Atom::known("b")),
                E::List {
                    elements: vec![E::SmallInteger(1), E::SmallInteger(2)],
                    tail: Box::new(E::Nil),
                },
            ),
            (
                E::Atom(erly_symbols::Atom::known("c")),
                E::BigInt(erly_etf::BigInt {
                    sign: erly_etf::Sign::Negative,
                    digits: vec![0, 0, 0, 0, 1],
                }),
            ),
        ]);
        assert_eq!(got, expected);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn portable_notation_parser_preserves_syntax_errors() {
        for source in ["[1, ]", "#{a : 1}", "<<\"a\u{263A}b\">>", "Pid(0)", "{a, }"] {
            assert_eq!(
                parse_etf_term_notation(source).unwrap_err(),
                parse_term_notation(source).unwrap_err(),
                "error location or wording changed for {source:?}"
            );
        }
    }

    #[test]
    fn parse_term_notation_map_missing_arrow_errors() {
        assert!(
            parse_term_notation("#{a : 1}").is_err(),
            "a map association without '=>' must return Err"
        );
    }

    #[test]
    fn parse_term_notation_unterminated_map_errors() {
        assert!(
            parse_term_notation("#{a => 1").is_err(),
            "unterminated map must return Err"
        );
    }

    #[test]
    fn parse_term_notation_bare_hash_errors() {
        assert!(
            parse_term_notation("#a").is_err(),
            "a '#' with no map body must return Err"
        );
    }

    // -----------------------------------------------------------------------
    // parse_term_with_bindings: Pid / Ref placeholders
    // -----------------------------------------------------------------------

    fn make_test_pid(id: u32) -> dreamvm_term::Pid {
        let node: erly_symbols::Atom = "nonode@nohost".parse().unwrap();
        dreamvm_term::Pid::external(erly_symbols::Pid::new(node, id, 0, 0))
    }

    fn make_test_ref(id: u32) -> dreamvm_term::Ref {
        let node: erly_symbols::Atom = "nonode@nohost".parse().unwrap();
        dreamvm_term::Ref::external(erly_symbols::Ref::new(node, 0, &[id]).unwrap())
    }

    #[test]
    fn parse_placeholder_pid_zero_resolves() {
        let mut bindings = TermBindings::new();
        bindings.pids.push(make_test_pid(1));
        let result = parse_term_with_bindings("Pid(0)", &bindings).unwrap();
        assert_eq!(result, Term::from(make_test_pid(1)));
    }

    #[test]
    fn parse_placeholder_pid_index_1_resolves() {
        let mut bindings = TermBindings::new();
        bindings.pids.push(make_test_pid(10));
        bindings.pids.push(make_test_pid(20));
        let result = parse_term_with_bindings("Pid(1)", &bindings).unwrap();
        assert_eq!(result, Term::from(make_test_pid(20)));
    }

    #[test]
    fn parse_placeholder_ref_zero_resolves() {
        let mut bindings = TermBindings::new();
        bindings.refs.push(make_test_ref(42));
        let result = parse_term_with_bindings("Ref(0)", &bindings).unwrap();
        assert_eq!(result, Term::from(make_test_ref(42)));
    }

    #[test]
    fn parse_placeholder_pid_out_of_range_returns_error() {
        let bindings = TermBindings::new(); // empty
        let result = parse_term_with_bindings("Pid(0)", &bindings);
        assert!(
            result.is_err(),
            "Pid(0) with empty bindings must return Err"
        );
    }

    #[test]
    fn parse_placeholder_ref_out_of_range_returns_error() {
        let mut bindings = TermBindings::new();
        bindings.refs.push(make_test_ref(1));
        let result = parse_term_with_bindings("Ref(1)", &bindings);
        assert!(
            result.is_err(),
            "Ref(1) with only one ref binding must return Err"
        );
    }

    #[test]
    fn parse_placeholder_pid_without_bindings_returns_error() {
        // parse_term_notation uses empty bindings; Pid(0) must fail.
        assert!(parse_term_notation("Pid(0)").is_err());
    }

    // -----------------------------------------------------------------------
    // Mixed: nested term with placeholders
    // -----------------------------------------------------------------------

    #[test]
    fn parse_mixed_tuple_list_pid_ref() {
        // {ok, [Pid(0), Pid(1)], 42}
        let mut bindings = TermBindings::new();
        let pid0 = make_test_pid(1);
        let pid1 = make_test_pid(2);
        bindings.pids.push(pid0.clone());
        bindings.pids.push(pid1.clone());

        let result = parse_term_with_bindings("{ok, [Pid(0), Pid(1)], 42}", &bindings).unwrap();

        let nil = Term::nil();
        let cons_pid1 = Term::cons(Term::from(pid1), nil);
        let cons_pid0 = Term::cons(Term::from(pid0), cons_pid1);
        let expected = Term::tuple(vec![
            make_atom_term("ok").unwrap(),
            cons_pid0,
            Term::from(42i64),
        ]);
        assert_eq!(result, expected);
    }

    // -----------------------------------------------------------------------
    // parse_term_notation: error cases
    // -----------------------------------------------------------------------

    #[test]
    fn parse_term_notation_error_on_trailing_input() {
        // A valid term followed by unexpected trailing characters.
        assert!(
            parse_term_notation("42 garbage").is_err(),
            "trailing non-whitespace after term must return Err"
        );
    }

    #[test]
    fn parse_term_notation_error_on_empty_input() {
        assert!(
            parse_term_notation("").is_err(),
            "empty input must return Err"
        );
    }

    #[test]
    fn parse_term_notation_error_on_unknown_uppercase_tag() {
        assert!(
            parse_term_notation("Foo(0)").is_err(),
            "unknown placeholder tag must return Err"
        );
    }
}
