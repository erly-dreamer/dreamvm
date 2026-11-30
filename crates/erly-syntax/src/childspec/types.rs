//! Public types for the child-spec extractor.

use erly_etf::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Top-level result
// ---------------------------------------------------------------------------

/// The result of extracting child specs from a supervisor's `init/1`.
///
/// Present when `init/1` exists and its return matches the supervisor
/// shape `{ok, {SupFlags, ChildList}}`. Absent (caller gets `None`)
/// when there is no `init/1` or its return is not that shape (e.g. a
/// `gen_server` whose `init/1` returns `{ok, State}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorChildSpecs {
    /// One entry per child spec found across all matching branches of
    /// `init/1`. A `case`/`if` whose branches each return the supervisor
    /// shape produces specs from all matching branches in clause order.
    pub children: Vec<ChildSpec>,
    /// Whether all return branches of `init/1` were fully resolved.
    pub completeness: Completeness,
}

/// Whether the extractor covered all branches of `init/1`.
///
/// `Complete` is the starting assumption; the extractor flips to
/// [`Partial`](Completeness::Partial) when any branch or child-list
/// element could not be fully resolved.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Completeness {
    /// All branches were analysed and all child-list elements resolved
    /// to typed values. Unknown field values are possible (individual
    /// fields set to `Resolved::Unknown`) but the structure itself was
    /// complete.
    #[default]
    Complete,
    /// One or more branches were not fully analysable. The reason
    /// string names the limitation.
    ///
    /// When multiple branches or elements in the same `init/1` are partial,
    /// the most recently set reason wins: each call to `mark_partial` overwrites
    /// the previous value. The presence of `Partial` is the signal a caller
    /// should branch on; the reason string is diagnostic only.
    Partial(&'static str),
}

// ---------------------------------------------------------------------------
// Per-child typed representation
// ---------------------------------------------------------------------------

/// One child specification as extracted from `init/1`.
///
/// Each field is wrapped in [`Resolved`] to distinguish a statically-known
/// literal value from a value that was non-literal (variable, call result,
/// or an unrecognised term shape). OTP defaults are applied for optional
/// map-form fields whose key is absent, encoded as `Known(default)`, only
/// when the whole key set is known: a map built by updating another map,
/// or with a computed key, leaves absent fields `Unknown`. The default
/// `shutdown` also depends on the child type, so it is `Unknown` while the
/// type is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildSpec {
    /// Child identifier. Any Erlang term; carried as [`Term`] because the
    /// id is a free term in the OTP spec (atom, integer, tuple, ...).
    pub id: Resolved<Term>,
    /// Start MFA: `{Module, Function, Args}` tuple in the source.
    pub start: Resolved<StartMfa>,
    /// Restart type.
    pub restart: Resolved<RestartType>,
    /// Shutdown strategy.
    pub shutdown: Resolved<Shutdown>,
    /// Child process type.
    pub child_type: Resolved<ChildType>,
    /// Callback module list (or `dynamic`).
    pub modules: Resolved<Modules>,
    /// Whether this child is "significant" for the supervisor's auto-shutdown
    /// behaviour. Defaults to `false` in OTP when the key is absent (map form)
    /// or always `false` for the legacy 6-tuple form, which has no slot for
    /// it. Cooperates with the supervisor's `auto_shutdown` flag
    /// (`any_significant` / `all_significant`); see
    /// `supervisor.erl::check_childspec/2`.
    pub significant: Resolved<bool>,
}

/// A resolved or unresolvable value.
///
/// `Known(v)` when the value was a static literal (or an OTP default for
/// an absent optional map key). `Unknown` when the value was a variable,
/// call result, or any non-literal expression that the static extractor
/// cannot evaluate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved<T> {
    /// The value was statically determined.
    Known(T),
    /// The value was not statically determinable (variable, call, etc.).
    Unknown,
}

// ---------------------------------------------------------------------------
// Field value types
// ---------------------------------------------------------------------------

/// The `{Module, Function, Args}` start MFA from a child spec.
///
/// `arity` is the statically-counted spine length of the `Args` list in
/// the child spec literal. Module and Function must be literal atoms, or
/// the whole `start` field is [`Resolved::Unknown`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartMfa {
    /// The module to call.
    pub module: Atom,
    /// The function to call.
    pub function: Atom,
    /// The argument count (spine length of the literal arg list).
    pub arity: usize,
}

/// OTP restart type for a child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartType {
    /// The child is always restarted.
    Permanent,
    /// The child is restarted only if it terminates abnormally.
    Transient,
    /// The child is never restarted.
    Temporary,
}

/// OTP shutdown strategy for a child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shutdown {
    /// `brutal_kill` -- the child is killed immediately with `exit(Pid, kill)`.
    BrutalKill,
    /// An integer timeout in milliseconds before the supervisor kills the child.
    Timeout(u64),
    /// `infinity` -- the supervisor waits indefinitely for the child to stop.
    Infinity,
}

/// OTP child type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildType {
    /// A regular worker process.
    Worker,
    /// A supervisor process (affects tree traversal and restart semantics).
    Supervisor,
}

/// The `modules` field of a child spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Modules {
    /// An explicit list of callback modules.
    List(Vec<Atom>),
    /// The atom `dynamic` -- used when the callback module is not known
    /// until runtime (e.g. `gen_event` handlers).
    Dynamic,
}
