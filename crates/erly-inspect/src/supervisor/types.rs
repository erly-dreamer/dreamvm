//! Typed reply shapes for the `supervisor` BIF family.
//!
//! - [`ChildInfo`] -- one element of the `which_children/1` reply list.
//! - [`ChildState`] -- the `Child` field of a `ChildInfo`.
//! - [`ChildType`] -- the `Type` field of a `ChildInfo` (`worker | supervisor`).
//! - [`ChildModules`] -- the `Modules` field of a `ChildInfo` (`[module()] | dynamic`).
//! - [`ChildCounts`] -- the four-counter struct from `count_children/1`.
//!
//! These types live in their own module so the codec (encoding.rs) and decoder
//! (decoding.rs) can both import them without a circular dependency.

use erly_etf::Term;
use erly_symbols::{Atom, Pid};

/// The timeout accepted by `supervisor:stop/3`.
///
/// OTP accepts a non-negative millisecond count or `infinity`. Milliseconds
/// use `u64` so callers can represent the full non-negative range commonly
/// used by erly capability clients without integer wrapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorTimeout {
    /// Wait at most this many milliseconds for the supervisor to stop.
    Millis(u64),
    /// Wait without a deadline.
    Infinity,
}

/// The `auto_shutdown` mode accepted by `supervisor:check_childspecs/2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoShutdown {
    /// Do not apply an auto-shutdown constraint (`undefined`).
    Undefined,
    /// Never shut down automatically.
    Never,
    /// Shut down when any significant child exits.
    AnySignificant,
    /// Shut down when all significant children exit.
    AllSignificant,
}

impl AutoShutdown {
    pub(crate) fn atom_name(self) -> &'static str {
        match self {
            Self::Undefined => "undefined",
            Self::Never => "never",
            Self::AnySignificant => "any_significant",
            Self::AllSignificant => "all_significant",
        }
    }
}

/// The result of syntactic child-spec validation.
#[derive(Debug, Clone, PartialEq)]
pub enum ChildSpecValidation {
    /// Every child specification is valid.
    Valid,
    /// OTP rejected a child specification or option.
    Invalid {
        /// The validation reason returned by OTP.
        reason: Term,
    },
}

// ---------------------------------------------------------------------------
// ChildInfo
// ---------------------------------------------------------------------------

/// One child entry from `supervisor:which_children/1`.
///
/// OTP returns `{Id, Child, Type, Modules}` tuples in a list
/// (`supervisor.erl` lines 1162-1180 for the `simple_one_for_one` shape;
/// lines 1182-1191 for the standard case). The four fields map directly.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildInfo {
    /// The child specification id, preserved verbatim from the wire.
    ///
    /// OTP's `child_id() :: term()` (`supervisor.erl:343`) allows any term.
    /// The atom `undefined` appears in two cases: `simple_one_for_one`
    /// supervisors use it automatically as a sentinel (all dynamic children
    /// share one spec), and standard supervisors may use it when a child
    /// spec sets `id := undefined`. From the wire alone these are
    /// indistinguishable; callers needing to distinguish them should query
    /// the supervisor's `restart_strategy` separately.
    pub id: Term,
    /// Current state of the child process.
    pub child: ChildState,
    /// Whether this child is a worker or a supervisor.
    pub child_type: ChildType,
    /// Modules declared in the child spec, or `Dynamic` for the open set.
    pub modules: ChildModules,
}

// ---------------------------------------------------------------------------
// ChildState
// ---------------------------------------------------------------------------

/// The `Child` field in a `which_children` reply tuple.
///
/// Reference: `supervisor.erl` type `child() :: 'undefined' | pid()`;
/// the `'restarting'` atom is also used when a restart is in progress
/// (per the `handle_call(which_children, ...)` impl at lines 1162-1180).
#[derive(Debug, Clone, PartialEq)]
pub enum ChildState {
    /// The child is running; its pid is known.
    Pid(Pid),
    /// The child is about to be restarted (`restarting` atom on the wire).
    Restarting,
    /// No running child process (`undefined` atom on the wire).
    Undefined,
}

// ---------------------------------------------------------------------------
// ChildType
// ---------------------------------------------------------------------------

/// The `Type` field in a `which_children` reply tuple.
///
/// Reference: `supervisor.erl` `-type worker() :: 'worker' | 'supervisor'`
/// line 355.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildType {
    /// A plain worker process (`worker` atom on the wire).
    Worker,
    /// A nested supervisor process (`supervisor` atom on the wire).
    Supervisor,
}

// ---------------------------------------------------------------------------
// ChildModules
// ---------------------------------------------------------------------------

/// The `Modules` field in a `which_children` reply tuple.
///
/// Reference: `supervisor.erl` `-type modules() :: 'dynamic' | [module()]`
/// (implicit in the `child_spec()` type definition around line 171).
#[derive(Debug, Clone, PartialEq)]
pub enum ChildModules {
    /// A static list of module atoms (`[module()]` on the wire).
    Static(Vec<Atom>),
    /// The open set (`dynamic` atom on the wire); used for e.g. `gen_event`
    /// handlers where the module list is not known statically.
    Dynamic,
}

// ---------------------------------------------------------------------------
// ChildCounts
// ---------------------------------------------------------------------------

/// The four-counter struct returned by `supervisor:count_children/1`.
///
/// OTP returns a proplist `[{specs,N}, {active,N}, {supervisors,N}, {workers,N}]`
/// (per `supervisor.erl` lines 1213-1235). All four keys are guaranteed by the
/// OTP source; any unknown extra keys are tolerated (future OTP versions
/// could add new counters, and rejecting them would be brittle).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildCounts {
    /// Total count of child specifications, dead or alive.
    pub specs: u64,
    /// Count of all actively running child processes.
    pub active: u64,
    /// Count of all children marked `child_type = supervisor` regardless of
    /// whether their process is alive.
    pub supervisors: u64,
    /// Count of all children marked `child_type = worker` regardless of
    /// whether their process is alive.
    pub workers: u64,
}

// ---------------------------------------------------------------------------
// Restart-child success
// ---------------------------------------------------------------------------

/// Typed result of a successful `supervisor:restart_child(SupRef, Id)`.
///
/// OTP returns `{ok, Child}` for the 2-tuple form and `{ok, Child, Info}`
/// for the 3-tuple form, where `Child :: 'undefined' | pid()`
/// (`supervisor.erl::child/0` at line 341). `undefined` surfaces when the
/// child's start function returns `ignore` -- the supervisor reuses
/// `handle_do_start_child_i_result` for restart (`supervisor.erl:1049-1054`),
/// and the `handle_call({restart_child, ...}, ...)` arm propagates the
/// `{ok, Pid}` / `{ok, Pid, Extra}` reply without an `is_pid` guard
/// (`supervisor.erl:1116-1122`). We collapse both wire shapes into one
/// struct with an `Option<Pid>` child field (mirroring
/// [`StartChildResult::Started`]) and an `Option<Term>` info field.
///
/// Reference: `supervisor.erl::restart_child/2`, spec at lines 677-685.
#[derive(Debug, Clone, PartialEq)]
pub struct RestartChildOk {
    /// Pid of the (re)started child, or `None` when the start function
    /// returned `ignore` (`undefined` atom on the wire).
    pub child: Option<Pid>,
    /// Optional info term from the 3-tuple `{ok, Child, Info}` form.
    pub info: Option<Term>,
}

// ---------------------------------------------------------------------------
// Start-child success shapes
// ---------------------------------------------------------------------------

/// Typed result of a successful `supervisor:start_child(SupRef, ChildSpecOrArgs)`.
///
/// OTP's `startchild_ret()` is:
/// ```text
/// {ok, Child}           -- started; Child is pid() | 'undefined' (ignore case)
/// {ok, Child, Info}     -- started with extra info term
/// {error, already_present}            -- child id known but not running
/// {error, {already_started, Child}}   -- child already running
/// {error, Reason :: term()}           -- start function failed
/// ```
///
/// `child` is `Option<Pid>` because `undefined` is a valid return when the
/// child's start function returned `ignore` (`supervisor.erl:1049-1053`).
///
/// Reference: `supervisor.erl::startchild_ret/0`, lines 607-608.
#[derive(Debug, Clone, PartialEq)]
pub enum StartChildResult {
    /// Child started successfully (`{ok, Child}` on the wire).
    Started {
        /// Pid of the new process, or `None` when the start function returned
        /// `ignore` (`undefined` atom on the wire).
        child: Option<Pid>,
    },
    /// Child started successfully with an extra info term (`{ok, Child, Info}`).
    StartedWithInfo {
        /// Pid of the new process, or `None` when the start returned `ignore`.
        child: Option<Pid>,
        /// The extra info term from the 3-tuple OTP reply.
        info: Term,
    },
    /// Child specification is already present in the supervisor but the
    /// corresponding process is not running (`{error, already_present}` on the wire).
    AlreadyPresent,
    /// The child is already running (`{error, {already_started, Child}}`).
    AlreadyStarted {
        /// Pid of the existing running child, or `None` when OTP reports
        /// `undefined` in the `already_started` tuple.
        child: Option<Pid>,
    },
    /// The child's start function returned an error or failed
    /// (`{error, Reason}` where `Reason` is not one of the typed atoms above).
    StartError {
        /// The arbitrary failure reason term returned by OTP.
        reason: Term,
    },
}

// ---------------------------------------------------------------------------
// Child-mutation failure reasons
// ---------------------------------------------------------------------------

/// Documented `{error, Reason}` reasons returned by the three mutating
/// `supervisor` BIFs (`restart_child/2`, `terminate_child/2`,
/// `delete_child/2`). The union of all reasons each BIF can return per
/// its spec; per-verb subsets are documented in the live methods.
///
/// `Other(Term)` carries any forward-compatible reason or a verb-specific
/// term-shaped reason (e.g. `restart_child`'s start-link failure).
#[derive(Debug, Clone, PartialEq)]
pub enum ChildMutationReason {
    /// Child is currently running (`restart_child`, `delete_child`).
    Running,
    /// Child is in the middle of a restart (`restart_child`, `delete_child`).
    Restarting,
    /// Child id not found in the supervisor's spec list.
    NotFound,
    /// Verb does not apply to `simple_one_for_one` supervisors
    /// (`terminate_child`, `delete_child`).
    SimpleOneForOne,
    /// Forward-compatible / verb-specific reason. For `restart_child`
    /// this carries arbitrary start-link error terms; for the other
    /// two verbs this is an OTP extension we have not modelled yet.
    Other(Box<Term>),
}
