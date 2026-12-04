//! Typed value shapes for the `application` module's RPC surface.
//!
//! All public types derive `Debug + Clone`. `AppKeys` also derives `Default`
//! (all fields are `Option` or `Vec`, so the default is a fully absent key
//! set).

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::{Atom, Pid};

// ---------------------------------------------------------------------------
// AppTimeout
// ---------------------------------------------------------------------------

/// The `timeout()` type accepted by `application:which_applications/1`.
///
/// OTP spec: `timeout() :: non_neg_integer() | infinity`.
///
/// `AppTimeout::Millis(n)` maps to a non-negative integer on the wire;
/// `AppTimeout::Infinity` maps to the atom `infinity`.  This is the timeout
/// passed to the `application_controller` gen_server call, **not** to the
/// underlying RPC wire layer.  See `application.erl:729-738`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppTimeout {
    /// A finite timeout in milliseconds (non-negative integer on the wire).
    Millis(u32),
    /// The atom `infinity` (no internal AC deadline).
    Infinity,
}

impl AppTimeout {
    /// Convert to the ETF `Term` expected by the call argument list.
    ///
    /// Values that fit in `i32` encode as `Term::Integer`; values above
    /// `i32::MAX` (i.e. > ~24.9 days in milliseconds) encode as
    /// `Term::BigInt` so the unsigned value is preserved without wrapping
    /// to a negative integer that OTP's gen_server would reject.
    pub fn to_term(self) -> Term {
        match self {
            AppTimeout::Millis(n) => {
                if n <= i32::MAX as u32 {
                    Term::Integer(n as i32)
                } else {
                    // Encode as a little-endian base-256 positive BigInt.
                    // u32 fits in at most 4 bytes; trailing zero bytes are
                    // not emitted (OTP canonical form).
                    let mut digits: Vec<u8> = n.to_le_bytes().to_vec();
                    while digits.last() == Some(&0) {
                        digits.pop();
                    }
                    Term::BigInt(BigInt {
                        sign: Sign::Positive,
                        digits,
                    })
                }
            }
            AppTimeout::Infinity => Term::Atom(Atom::known("infinity")),
        }
    }
}

// ---------------------------------------------------------------------------
// PidOrModule
// ---------------------------------------------------------------------------

/// The argument to `application:get_application/1`.
///
/// OTP accepts either a `pid()` (the application a process belongs to, via its
/// group leader) or a `module()` atom (the application that declared `Module`
/// in its `.app` resource).
///
/// Reference: `lib/kernel/src/application.erl::get_application/1` spec,
/// lines 1017-1024; two distinct clauses, one `when is_pid(Pid)` and one
/// `when is_atom(Module)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PidOrModule {
    /// A process identifier. OTP looks up the group leader and delegates to
    /// `application_controller:get_application/1`.
    Pid(Pid),
    /// A module atom. OTP delegates to
    /// `application_controller:get_application_module/1`.
    Module(Atom),
}

// ---------------------------------------------------------------------------
// ApplicationEntry
// ---------------------------------------------------------------------------

/// One entry from `application:which_applications/0` or
/// `application:loaded_applications/0` (the two queries share the wire
/// shape, but select different controller state: running vs loaded).
///
/// Wire shape: `{Name, Description, Vsn}` where `Description` and `Vsn`
/// arrive as charlists (list of integers) or binaries.
///
/// Reference: `lib/kernel/src/application.erl::which_applications/0` spec,
/// lines 710-716; `loaded_applications/0` spec, lines 746-752.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationEntry {
    /// Application name atom.
    pub name: Atom,
    /// Human-readable description string.
    pub description: String,
    /// Version string.
    pub version: String,
}

// ---------------------------------------------------------------------------
// IntegerOrInfinity
// ---------------------------------------------------------------------------

/// An integer or the atom `infinity`.
///
/// Used for `max_p` and `max_t` application spec keys, where the OTP spec
/// permits a positive integer or the literal atom `infinity`
/// (`application.erl:88-93`). OTP stores the value verbatim with no width
/// check; the decoder surfaces the controller's value, so [`Integer`]
/// carries an `i64` bound: a finite reply outside that range surfaces a
/// typed `DecodeKey` error for the key rather than a truncated value.
///
/// [`Integer`]: IntegerOrInfinity::Integer
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntegerOrInfinity {
    /// A finite integer value.
    Integer(i64),
    /// The atom `infinity`.
    Infinity,
}

// ---------------------------------------------------------------------------
// ModCallback
// ---------------------------------------------------------------------------

/// The application callback module and its start arguments.
///
/// Represents the non-library form of the `mod` spec key:
/// `{Module, StartArgs}`.
///
/// Reference: OTP `.app` resource spec: `{mod, {Module, StartArgs}}`;
/// `application.erl:88-93` types `StartArgs` as `term()`, not `[term()]`.
#[derive(Debug, Clone, PartialEq)]
pub struct ModCallback {
    /// The callback module atom.
    pub module: Atom,
    /// Start arguments: any Erlang term (`term()`).
    pub args: Term,
}

// ---------------------------------------------------------------------------
// StartPhase
// ---------------------------------------------------------------------------

/// One phase in a `start_phases` list: `{Phase, PhaseArgs}`.
///
/// Reference: OTP `.app` resource spec: `{start_phases, [{Phase, PhaseArgs}]}`;
/// `application.erl:88-93` types `PhaseArgs` as `term()`, not `[term()]`.
#[derive(Debug, Clone, PartialEq)]
pub struct StartPhase {
    /// Phase name atom.
    pub phase: Atom,
    /// Phase arguments: any Erlang term (`term()`).
    pub args: Term,
}

// ---------------------------------------------------------------------------
// ApplicationKeyValue
// ---------------------------------------------------------------------------

/// A typed application-spec key value.
///
/// Each `ApplicationKey` yields one variant when decoded from the reply.
/// Callers pattern-match on the arm matching their key.
#[derive(Debug, Clone, PartialEq)]
pub enum ApplicationKeyValue {
    /// String value: `description`, `vsn`, `id`.
    String(String),
    /// Atom list: `modules`, `registered`, `included_applications`,
    /// `optional_applications`, `applications`.
    AtomList(Vec<Atom>),
    /// Integer or infinity: `max_p`, `max_t`.
    IntegerOrInfinity(IntegerOrInfinity),
    /// Environment proplist: `env`.
    Env(Vec<(Atom, Term)>),
    /// Callback module: `mod`. `None` = library application (`{mod, []}`).
    Mod(Option<ModCallback>),
    /// Start phases: `start_phases`.
    /// `None` = atom `undefined` in the spec value.
    StartPhases(Option<Vec<StartPhase>>),
}

// ---------------------------------------------------------------------------
// AppKeys
// ---------------------------------------------------------------------------

/// The controller's fixed spec key row from `application:get_all_key/1`.
///
/// Every key in the controller's row surfaces as a typed `Option`; keys
/// outside the typed set that a peer nevertheless returns go into `other`.
/// All fields are `Option` or `Vec` so `Default` is derivable.
///
/// OTP's controller returns one row per named key from its own fixed list
/// (`application_controller.erl:426-442`); the `.app` resource file's other
/// keys are metadata the controller never reports. If a peer repeats a
/// known key, the last accepted value wins; extension entries are never
/// deduplicated and keep every occurrence in `other`.
///
/// `mod_callback` and `start_phases` carry `Option<Option<...>>`: the outer
/// `Option` distinguishes "key not present in the reply" from the inner
/// `Option`'s "present but degenerate" form:
/// - `mod_callback`: `{mod, []}` -> `Some(None)` (library application).
/// - `start_phases`: literal atom `undefined` -> `Some(None)`.
#[derive(Debug, Clone, Default)]
pub struct AppKeys {
    /// `description`: `string()`.
    pub description: Option<String>,
    /// `vsn`: `string()`.
    pub vsn: Option<String>,
    /// `id`: `string()`.
    pub id: Option<String>,
    /// `modules`: `[atom()]`.
    pub modules: Option<Vec<Atom>>,
    /// `max_p`: `pos_integer() | infinity`. Configured value; OTP reports
    /// it but enforces nothing.
    pub max_p: Option<IntegerOrInfinity>,
    /// `max_t`: `timeout()` (a non-negative integer or `infinity`), in
    /// milliseconds.
    pub max_t: Option<IntegerOrInfinity>,
    /// `registered`: `[atom()]`.
    pub registered: Option<Vec<Atom>>,
    /// `included_applications`: `[atom()]`.
    pub included_applications: Option<Vec<Atom>>,
    /// `optional_applications`: `[atom()]`. Present in OTP 24+ controllers
    /// (absent in 23.x); an older peer surfaces it as a missing key, not
    /// an error.
    pub optional_applications: Option<Vec<Atom>>,
    /// `applications`: `[atom()]`.
    pub applications: Option<Vec<Atom>>,
    /// `env`: `[{atom(), term()}]`.
    pub env: Option<Vec<(Atom, Term)>>,
    /// `mod` callback. `Some(None)` = library application; `Some(Some(_))` = active.
    pub mod_callback: Option<Option<ModCallback>>,
    /// `start_phases`. `Some(None)` = atom `undefined`; `Some(Some(_))` = list.
    pub start_phases: Option<Option<Vec<StartPhase>>>,
    /// Keys outside the typed set that the controller nevertheless
    /// returned (OTP-version drift, vendor controller patches). The
    /// `.app` resource file's other keys (`runtime_dependencies` and
    /// friends) are resource metadata the controller never reports.
    /// Order preserved.
    pub other: Vec<(Atom, Term)>,
}

// ---------------------------------------------------------------------------
// RestartType
// ---------------------------------------------------------------------------

/// OTP's `restart_type()`: the application-restart classification passed to
/// `start/2`, `ensure_started/2`, and `ensure_all_started/2,3`.
///
/// Reference: `lib/kernel/src/application.erl` type export
/// `-export_type([start_type/0, restart_type/0])` at line 65; used in specs
/// throughout (e.g. `start/2` at lines 538-541).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartType {
    /// If the application terminates, this is reported but no other
    /// applications are terminated.
    Temporary,
    /// If the application terminates with `Reason == normal`, this is
    /// reported but no other applications are terminated. Terminating
    /// abnormally terminates the entire node.
    Transient,
    /// If the application terminates, all other applications and the
    /// entire node are also terminated.
    Permanent,
}

impl RestartType {
    /// The atom name OTP expects for this restart type on the wire.
    pub(crate) fn atom_name(self) -> &'static str {
        match self {
            Self::Temporary => "temporary",
            Self::Transient => "transient",
            Self::Permanent => "permanent",
        }
    }
}

// ---------------------------------------------------------------------------
// StartMode
// ---------------------------------------------------------------------------

/// The `Mode` argument to `ensure_all_started/3`: whether dependencies start
/// one at a time or concurrently.
///
/// OTP-26.0+. Reference: `lib/kernel/src/application.erl::ensure_all_started/3`
/// spec, lines 344-349.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartMode {
    /// Start dependencies one at a time (the default).
    Serial,
    /// Build a dependency graph and start the leaves concurrently.
    Concurrent,
}

impl StartMode {
    /// The atom name OTP expects for this mode on the wire.
    pub(crate) fn atom_name(self) -> &'static str {
        match self {
            Self::Serial => "serial",
            Self::Concurrent => "concurrent",
        }
    }
}

// ---------------------------------------------------------------------------
// AppsArg
// ---------------------------------------------------------------------------

/// The `Applications` argument to `ensure_all_started/1,2,3`.
///
/// OTP spec: `Applications :: atom() | [atom()]` (a single application name
/// or a list of names). Reference:
/// `lib/kernel/src/application.erl::ensure_all_started/1` spec, lines
/// 300-303.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppsArg {
    /// A single application name, sent as a bare atom on the wire.
    One(Atom),
    /// Multiple application names, sent as a proper list on the wire.
    Many(Vec<Atom>),
}

// ---------------------------------------------------------------------------
// SetEnvOpts
// ---------------------------------------------------------------------------

/// The `Opts` argument shared by `set_env/2`, `set_env/4`, `unset_env/3`.
///
/// OTP spec: `Opts :: [{timeout, timeout()} | {persistent, boolean()}]`.
/// Both fields are independently optional; a field left `None` is omitted
/// from the wire proplist so the peer applies its own internal default
/// (`timeout`: the standard 5000 ms gen_server call; `persistent`: `false`).
///
/// Reference: `lib/kernel/src/application.erl::set_env/4` spec, lines
/// 844-848.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SetEnvOpts {
    /// `{timeout, timeout()}`: the gen_server call deadline for the
    /// underlying `application_controller` request.
    pub timeout: Option<AppTimeout>,
    /// `{persistent, boolean()}`: whether the value survives an application
    /// reload / re-`load/1`.
    pub persistent: Option<bool>,
}

// ---------------------------------------------------------------------------
// AppEnv
// ---------------------------------------------------------------------------

/// One `{Application, Env}` entry in the `Config` list for `set_env/1,2`.
///
/// Reference: `lib/kernel/src/application.erl::set_env/1` spec, lines
/// 762-765.
#[derive(Debug, Clone, PartialEq)]
pub struct AppEnv {
    /// The application whose environment this entry configures.
    pub application: Atom,
    /// `[{Par, Val}]`: the key/value pairs to set for this application.
    pub env: Vec<(Atom, Term)>,
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::{BigInt, Sign};

    // ---- AppTimeout::to_term large-value encoding ----

    #[test]
    fn app_timeout_millis_large_value_is_positive_bigint() {
        // 3_000_000_000 ms > i32::MAX (~2_147_483_647); `n as i32` wraps
        // negative, which OTP's gen_server would reject as an invalid timeout.
        // The fix encodes values above i32::MAX as BigInt.
        let term = AppTimeout::Millis(3_000_000_000).to_term();
        match term {
            Term::BigInt(BigInt {
                sign: Sign::Positive,
                ref digits,
            }) => {
                // Reconstruct value from little-endian digits.
                let mut val: u64 = 0;
                for (i, &b) in digits.iter().enumerate() {
                    val |= u64::from(b) << (i * 8);
                }
                assert_eq!(val, 3_000_000_000_u64);
            }
            other => panic!("expected BigInt, got {other:?}"),
        }
    }

    #[test]
    fn app_timeout_millis_fits_i32_encodes_as_integer() {
        // Values <= i32::MAX stay as Term::Integer; no regression.
        assert_eq!(AppTimeout::Millis(5000).to_term(), Term::Integer(5000));
    }

    #[test]
    fn app_timeout_millis_i32_max_boundary() {
        // i32::MAX itself must encode as Term::Integer (still fits).
        assert_eq!(
            AppTimeout::Millis(i32::MAX as u32).to_term(),
            Term::Integer(i32::MAX)
        );
    }

    #[test]
    fn app_timeout_millis_i32_max_plus_one_is_bigint() {
        // i32::MAX + 1 is the first value that would wrap negative; must be BigInt.
        let term = AppTimeout::Millis(i32::MAX as u32 + 1).to_term();
        assert!(
            matches!(term, Term::BigInt(_)),
            "expected BigInt, got {term:?}"
        );
    }

    // ---- RestartType / StartMode atom names ----

    #[test]
    fn restart_type_atom_names() {
        assert_eq!(RestartType::Temporary.atom_name(), "temporary");
        assert_eq!(RestartType::Transient.atom_name(), "transient");
        assert_eq!(RestartType::Permanent.atom_name(), "permanent");
    }

    #[test]
    fn start_mode_atom_names() {
        assert_eq!(StartMode::Serial.atom_name(), "serial");
        assert_eq!(StartMode::Concurrent.atom_name(), "concurrent");
    }

    // ---- SetEnvOpts default ----

    #[test]
    fn set_env_opts_default_has_no_fields_set() {
        let opts = SetEnvOpts::default();
        assert_eq!(opts.timeout, None);
        assert_eq!(opts.persistent, None);
    }

    // ---- AppsArg ----

    #[test]
    fn apps_arg_variants_are_distinct() {
        let one = AppsArg::One(Atom::known("kernel"));
        let many = AppsArg::Many(vec![Atom::known("kernel"), Atom::known("stdlib")]);
        assert_ne!(one, AppsArg::One(Atom::known("stdlib")));
        assert_ne!(many, AppsArg::Many(vec![Atom::known("kernel")]));
    }
}
