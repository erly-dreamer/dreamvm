//! OTP supervisor child-spec vocabulary shared by DREAM's supervisors.
//!
//! These enums mirror the flags of OTP's `supervisor` child specs and
//! supervisor flags: how a child restarts, what kind of child it is, which
//! modules it uses, and when the supervisor shuts itself down.

use erly_symbols::Atom;

/// The restart type for a child process.
///
/// Maps to OTP `supervisor:restart()`: `permanent | transient | temporary`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartType {
    /// Always restarted regardless of exit reason.
    Permanent,
    /// Restarted only on abnormal exit (reason other than `normal` or
    /// `shutdown` or `{shutdown, _}`).
    Transient,
    /// Never restarted; the spec is removed when the child exits.
    Temporary,
}

/// Whether a child is a `worker` or a `supervisor`.
///
/// Maps to OTP `supervisor:child_type()`: `worker | supervisor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildType {
    /// A regular worker process.
    Worker,
    /// A nested supervisor (receives shutdown-reason with timeout semantics).
    Supervisor,
}

/// The set of modules a child uses.
///
/// Maps to OTP `supervisor:modules()`: `[module()] | dynamic`
/// (`supervisor.erl:351`). Surfaced as the fourth element of
/// `which_children` entries (`supervisor.erl:1169-1180`).
///
/// OTP derives a default `[M]` from the start MFA's module when `modules` is
/// omitted (`supervisor.erl:2182-2184`). A child started from a Rust closure
/// has no start MFA, so that derivation cannot apply and the caller supplies
/// `modules` explicitly.
///
/// - Use [`Modules::Dynamic`] when the child's module set is not statically
///   known. If you are unsure, `Dynamic` is the correct default.
/// - Use [`Modules::List`] only when you know the exact module(s) the child
///   uses and want the release handler to be able to suspend and resume it
///   during a hot-code upgrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Modules {
    /// The explicit list of modules the child uses.
    List(Vec<Atom>),
    /// The child has a dynamic or opaque set of callback modules (OTP atom
    /// `dynamic`). The default for closure-started children, matching OTP.
    Dynamic,
}

/// The supervisor-level automatic-shutdown policy.
///
/// Maps to OTP `supervisor:auto_shutdown()`:
/// `never | any_significant | all_significant` (`supervisor.erl:340`),
/// introduced in OTP 24. When not [`AutoShutdown::Never`], the supervisor
/// terminates itself when significant children terminate (and are not
/// restarted), per `do_auto_shutdown/2` (`supervisor.erl:1446-1470`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AutoShutdown {
    /// Never self-shut-down. The OTP default. Significant children are
    /// rejected under this policy (`supervisor.erl:2207-2208`).
    #[default]
    Never,
    /// Shut down when ANY significant child terminates without being
    /// restarted (`supervisor.erl:1450-1451`).
    AnySignificant,
    /// Shut down when the last significant child with a process or a pending
    /// restart terminates without being restarted (`supervisor.erl:1452-1470`).
    AllSignificant,
}
