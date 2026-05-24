//! Typed value shapes for the application BIF family.
//!
//! All public types derive `Debug + Clone`. `AppKeys` also derives `Default`
//! (all fields are `Option` or `Vec`, so the default is meaningful -- a fully
//! absent key set).

use rizer_etf::Term;
use rizer_symbols::{Atom, Pid};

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
    /// The atom `infinity` -- no internal AC deadline.
    Infinity,
}

impl AppTimeout {
    /// Convert to the ETF `Term` expected by the BIF argument list.
    pub fn to_term(self) -> Term {
        match self {
            AppTimeout::Millis(n) => Term::Integer(n as i32),
            AppTimeout::Infinity => Term::Atom(crate::keys::known_atom("infinity")),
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

/// One entry from `application:which_applications/0`.
///
/// Wire shape: `{Name, Description, Vsn}` where `Description` and `Vsn`
/// arrive as charlists (list of integers) or binaries.
///
/// Reference: `lib/kernel/src/application.erl::which_applications/0` spec,
/// lines 710-716.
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
/// permits a positive integer or the literal atom `infinity`.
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
/// Each `ApplicationKey` yields one variant when decoded from the BIF reply.
/// Consumers pattern-match on the arm matching their key.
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

/// The full application-spec key set from `application:get_all_key/1`.
///
/// Every well-known key surfaces as a typed `Option`; the long tail goes into
/// `other`. All fields are `Option` or `Vec` so `Default` is derivable.
///
/// `mod_callback` and `start_phases` carry `Option<Option<...>>`: the outer
/// `Option` distinguishes "key not present in the reply" from the inner
/// `Option`'s "present but degenerate" form:
/// - `mod_callback`: `{mod, []}` -> `Some(None)` (library application).
/// - `start_phases`: literal atom `undefined` -> `Some(None)`.
#[derive(Debug, Clone, Default)]
pub struct AppKeys {
    /// `description` -- `string()`.
    pub description: Option<String>,
    /// `vsn` -- `string()`.
    pub vsn: Option<String>,
    /// `id` -- `string()`.
    pub id: Option<String>,
    /// `modules` -- `[atom()]`.
    pub modules: Option<Vec<Atom>>,
    /// `max_p` -- `integer() | infinity`.
    pub max_p: Option<IntegerOrInfinity>,
    /// `max_t` -- `integer() | infinity`.
    pub max_t: Option<IntegerOrInfinity>,
    /// `registered` -- `[atom()]`.
    pub registered: Option<Vec<Atom>>,
    /// `included_applications` -- `[atom()]`.
    pub included_applications: Option<Vec<Atom>>,
    /// `optional_applications` -- `[atom()]` (OTP-26+).
    pub optional_applications: Option<Vec<Atom>>,
    /// `applications` -- `[atom()]`.
    pub applications: Option<Vec<Atom>>,
    /// `env` -- `[{atom(), term()}]`.
    pub env: Option<Vec<(Atom, Term)>>,
    /// `mod` callback. `Some(None)` = library application; `Some(Some(_))` = active.
    pub mod_callback: Option<Option<ModCallback>>,
    /// `start_phases`. `Some(None)` = atom `undefined`; `Some(Some(_))` = list.
    pub start_phases: Option<Option<Vec<StartPhase>>>,
    /// Keys not in the typed set (vendor-specific, OTP-version drift,
    /// `runtime_dependencies`, etc.). Order preserved.
    pub other: Vec<(Atom, Term)>,
}
