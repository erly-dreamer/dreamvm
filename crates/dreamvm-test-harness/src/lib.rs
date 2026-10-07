//! Load committed BEAM fixtures, drive calls, and assert differential-oracle
//! outcomes inside the DREAM workspace's integration tests.
//!
//! This is test infrastructure. Production crates do not use it to start or
//! operate an embedded VM; add `dreamvm-test-harness` to `[dev-dependencies]`.
//!
//! # Quick start
//!
//! ```no_run
//! use dreamvm_test_harness::{Harness, parse_term_notation};
//!
//! let mut harness = Harness::new();
//! harness.load_fixture("factorial").unwrap();
//!
//! // Direct call style:
//! let result = harness.call("factorial", "fact", &[parse_term_notation("10").unwrap()]);
//! result.expect_value(parse_term_notation("3628800").unwrap());
//!
//! // BDD fluent style:
//! harness
//!     .given_module("factorial")
//!     .when_called("fact", &[parse_term_notation("10").unwrap()])
//!     .then_returns(parse_term_notation("3628800").unwrap());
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
//! - [`Harness`] loads fixtures and drives selected scheduler calls from
//!   portable ETF or exact owned arguments.
//! - [`CallResult`] and its `expect_*` methods assert outcomes.
//! - [`load_oracle`] reads an oracle file; [`assert_matches_oracle`] checks
//!   one [`CallResult`] against one [`OracleEntry`].
//! - [`parse_term_notation`] / [`parse_term_with_bindings`] parse the term
//!   notation stored in oracle files directly to portable ETF values.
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
pub use dreamvm::VmRunValue;
#[cfg(feature = "runtime")]
use dreamvm::{Vm, VmError};
pub use erly_etf::Term;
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
    /// Enable or disable Erlang debugger support for subsequent calls.
    ///
    /// Debugger support is disabled by default, matching OTP without `+D`.
    /// Configure it before building schedulers or running BEAM calls. Existing
    /// schedulers retain their own configured registry setting.
    ///
    pub fn configure_debugger(&mut self, enabled: bool) {
        self.vm.configure_debugger(enabled);
    }

    /// Construct a new harness with a fresh [`Vm`].
    ///
    /// Delegates to [`Vm::new`] then preloads OTP runtime wrappers and iterators.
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
    /// Panics if a baseline OTP fixture fails to load.
    /// These fixtures are committed and ship with the workspace, so a failure
    /// here is an invariant break rather than a test-input error.
    pub fn new() -> Self {
        init_tracing();
        let mut vm = Vm::new();
        for module in ["otp/erlang", "otp/erts_internal"] {
            vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(module))
                .unwrap_or_else(|error| panic!("{module}.beam must load: {error}"));
        }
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
    /// Portable ETF arguments enter the selected scheduler directly.
    pub fn call(&self, module: &str, function: &str, args: &[Term]) -> CallResult {
        self.run_scheduled_etf(module, function, args)
    }

    /// Call a function with exact owned arguments; returns a rich [`CallResult`].
    ///
    /// The module must already be loaded via [`Harness::load_fixture`].
    /// Run a selected scheduler entry from heap-independent owner arguments.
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
    /// The selected VM result or failure.
    pub result: Result<VmRunValue, VmError>,
}

#[cfg(feature = "runtime")]
impl CallResult {
    /// Assert the call succeeded and return the value.
    ///
    /// # Panics
    ///
    /// Panics with a descriptive message if the call returned an error.
    /// Assert the selected call succeeded and return its heap-independent
    /// owner.
    ///
    /// # Panics
    ///
    /// Panics with a descriptive message if the call returned an error.
    pub fn expect_ok(self) -> VmRunValue {
        match self.result {
            Ok(value) => value,
            Err(error) => panic!("expected Ok result, got Err: {error}"),
        }
    }

    /// Assert the selected call raised an exception and return its exact
    /// heap-independent terminal.
    ///
    /// # Panics
    ///
    /// Panics if the call returned `Ok` or if it returned a non-exception VM
    /// error.
    pub fn expect_exception(self) -> dreamvm_interp::OwnedUncaughtException {
        match self.result {
            Err(VmError::CallError(interp_err)) => match *interp_err {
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

    /// Assert that the selected call returned a value equal to `expected`.
    ///
    /// The selected result remains a [`VmRunValue`] owner and is projected
    /// directly to ETF for the assertion.
    ///
    /// # Panics
    ///
    /// Panics if the result is `Err`, either value cannot be represented as
    /// ETF, or the projected values differ.
    pub fn expect_value(self, expected: Term) {
        let got = self.expect_ok();
        let got = dreamvm_etf::owned_to_etf(got).unwrap_or_else(|error| {
            panic!("CallResult: selected result projection failed: {error}")
        });
        assert_eq!(
            got, expected,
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
///   `CallError` carrying an owned BEAM exception whose class matches the
///   expected class string. An interpreter fault panics rather than passing.
/// - If `entry.expected_reason` is also `Some`, asserts the raised
///   exception's reason equals the parsed ETF value.
///
/// # Panics
///
/// Panics with a diff-shaped message on any mismatch.
///
/// This consumes `call_result` so each result or exception owner can be
/// projected without cloning.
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
pub fn assert_matches_oracle(call_result: CallResult, entry: &OracleEntry) {
    match (
        call_result.result,
        &entry.expected_value,
        &entry.expected_exception,
    ) {
        (Ok(got), Some(expected_str), None) => {
            let expected = parse_term_notation(expected_str).unwrap_or_else(|error| {
                panic!(
                    "oracle entry {:?}: cannot parse expected_value {expected_str:?}: {error}",
                    entry.name
                )
            });
            let got = dreamvm_etf::owned_to_etf(got).unwrap_or_else(|error| {
                panic!(
                    "oracle entry {:?}: cannot project selected result: {error}",
                    entry.name
                )
            });
            assert_eq!(
                got, expected,
                "oracle entry {:?}: expected {expected_str:?}, got {got:?}",
                entry.name
            );
        }
        (Err(VmError::CallError(interp_err)), None, Some(expected_class)) => {
            let exc = match *interp_err {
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
                let expected = parse_term_notation(reason_str).unwrap_or_else(|error| {
                    panic!(
                        "oracle entry {:?}: cannot parse expected_reason {reason_str:?}: {error}",
                        entry.name
                    )
                });
                let got = dreamvm_etf::owned_to_etf(reason).unwrap_or_else(|error| {
                    panic!(
                        "oracle entry {:?}: cannot project selected exception reason: {error}",
                        entry.name
                    )
                });
                assert_eq!(
                    got, expected,
                    "oracle entry {:?}: expected exception reason {reason_str:?}, got {got:?}",
                    entry.name
                );
            }
        }
        (Err(error), None, Some(expected_class)) => {
            panic!(
                "oracle entry {:?}: expected BEAM exception of class \
                 {expected_class:?}, got VM error: {error}",
                entry.name
            );
        }
        (Err(error), Some(expected_str), None) => {
            panic!(
                "oracle entry {:?}: expected value {expected_str:?} but got error: {error}",
                entry.name
            );
        }
        (Ok(value), None, Some(class_str)) => {
            panic!(
                "oracle entry {:?}: expected exception class {class_str:?} but got Ok({value:?})",
                entry.name
            );
        }
        _ => {
            panic!(
                "oracle entry {:?}: malformed entry, exactly one of \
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
///   (`'with spaces'`, `'hello world'`).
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

/// Parse oracle term notation into a portable ETF value.
///
/// This name is retained for selected callers that spell the representation
/// explicitly. It has the same grammar and error positions as
/// [`parse_term_notation`].
///
/// # Errors
///
/// Returns [`ParseError`] on unrecognised or malformed input.
pub fn parse_etf_term_notation(s: &str) -> Result<Term, ParseError> {
    parse_term_notation(s)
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
/// exact key order required by the notation. The notation
/// parser emits only these ETF shapes, so identity and fun cases cannot occur.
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
        // Values in i64 use ETF's ordinary integer encoding; larger values
        // use the ETF bignum encoding.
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
    /// Keys are sorted into BEAM term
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

/// Fixture-loading decisions shared by oracle generators and consumers.
pub mod gen_oracle_input {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oracle_notation_parses_portable_values() {
        assert_eq!(parse_term_notation("0"), Ok(Term::SmallInteger(0)));
        assert_eq!(parse_term_notation("-1"), Ok(Term::Integer(-1)));
        assert!(matches!(
            parse_term_notation("18446744073709551616"),
            Ok(Term::BigInt(_))
        ));
        assert!(matches!(parse_term_notation("1.5e3"), Ok(Term::Float(_))));
        assert_eq!(
            parse_term_notation("[1, 2 | tail]"),
            Ok(Term::List {
                elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
                tail: Box::new(Term::Atom(parse_atom("tail").unwrap())),
            })
        );
        assert_eq!(
            parse_term_notation("{ok, <<1, 2>>}"),
            Ok(Term::Tuple(vec![
                Term::Atom(parse_atom("ok").unwrap()),
                Term::Binary(vec![1, 2]),
            ]))
        );
    }

    #[test]
    fn oracle_notation_preserves_map_and_binary_semantics() {
        assert_eq!(
            parse_term_notation("#{b => 1, a => 2, b => 3}"),
            parse_term_notation("#{a => 2, b => 3}")
        );
        assert_eq!(
            parse_term_notation("<<\"GET\", 32>>"),
            Ok(Term::Binary(b"GET ".to_vec()))
        );
        assert!(matches!(
            parse_term_notation("<<255, 5:3>>"),
            Ok(Term::BitBinary(_))
        ));
    }

    #[test]
    fn oracle_notation_rejects_malformed_input_without_panicking() {
        for source in [
            "",
            "42 garbage",
            "[1, ]",
            "{a, }",
            "#{a : 1}",
            "<<256>>",
            "<<1, 2",
            "Pid(0)",
            "Ref(0)",
            "Foo(0)",
        ] {
            assert!(parse_term_notation(source).is_err(), "{source:?}");
        }
        assert!(parse_term_notation("<<\"a\u{263a}b\">>").is_err());
    }

    #[test]
    fn selected_parser_name_uses_same_representation() {
        let source = "#{a => [1, <<2:2>>]}";
        assert_eq!(parse_etf_term_notation(source), parse_term_notation(source));
        assert!(gen_oracle_input::interp_fixture_requires_otp_json(
            "json_decode_unicode"
        ));
    }

    #[cfg(feature = "runtime")]
    #[test]
    fn fixture_call_and_oracle_use_selected_owners() {
        let mut harness = Harness::new();
        harness.load_fixture("factorial").unwrap();
        harness
            .call("factorial", "fact", &[parse_term_notation("5").unwrap()])
            .expect_value(parse_term_notation("120").unwrap());
        let entry = OracleEntry {
            name: "fact_5".to_string(),
            args: vec!["5".to_string()],
            expected_value: Some("120".to_string()),
            expected_exception: None,
            expected_reason: None,
        };
        assert_matches_oracle(
            harness.call("factorial", "fact", &[parse_term_notation("5").unwrap()]),
            &entry,
        );
    }

    #[cfg(feature = "runtime")]
    #[test]
    fn selected_exception_oracle_projects_reason() {
        let exception = dreamvm_interp::OwnedUncaughtException::new(
            dreamvm_error::Class::Error,
            dreamvm_error::ExceptionFlags::new(),
            dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("badarg")),
            dreamvm_term::OwnedTerm::portable_nil(),
        );
        let entry = OracleEntry {
            name: "badarg".to_string(),
            args: Vec::new(),
            expected_value: None,
            expected_exception: Some("error".to_string()),
            expected_reason: Some("badarg".to_string()),
        };
        assert_matches_oracle(
            CallResult {
                result: Err(VmError::from(
                    dreamvm_interp::InterpError::OwnedUncaughtException(exception),
                )),
            },
            &entry,
        );
    }
}
