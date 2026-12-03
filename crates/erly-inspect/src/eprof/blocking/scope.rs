//! `EprofScope` and `EprofPattern`: the rootset and trace-pattern
//! arguments for `eprof:start_profiling/*` calls.

use erly_symbols::{Atom, Pid};

/// Rootset vocabulary for `eprof:start_profiling/*`.
///
/// eprof profiles by process, not by module or function. The rootset
/// is the list of processes to watch; eprof installs call-time tracing
/// on each listed process (and, with `set_on_spawn`, on any process
/// those processes spawn).
///
/// | Variant          | OTP call                                        |
/// |------------------|-------------------------------------------------|
/// | `Empty`          | `eprof:start_profiling([])`: zero processes      |
/// | `Named(names)`   | `eprof:start_profiling(names, pattern)`         |
/// | `Pids(pids)`     | `eprof:start_profiling(pids, pattern)`          |
/// | `AllProcesses`   | pre-RPC `erlang:processes/0` then `start_profiling(pids, pattern)` |
///
/// **`Empty`** encodes a literal empty rootset (`start_profiling([])`),
/// which traces zero processes. It exists for completeness of the OTP-call
/// mapping; in practice you almost always want `Named` or `AllProcesses`.
/// See `eprof.erl` `set_process_trace/3` (line 633): the empty-rootset
/// base case exits immediately with no `erlang:trace/3` calls issued.
///
/// **`Named`** is the practical choice for profiling specific OTP
/// applications, gen_servers, or registered processes.
///
/// **`Pids`** profiles an explicit pid list, useful when callers already
/// hold pids (e.g. from `erlang:processes/0` or a supervision-tree walk)
/// and do not need the `AllProcesses` round-trip.
///
/// **`AllProcesses`** expands the rootset peer-side: the encoder issues
/// an `erlang:processes/0` RPC first, then passes the resulting pid list
/// as the rootset to `eprof:start_profiling/2`. This captures every
/// process alive at sample time, including un-registered ones.
///
/// References (OTP `tools/eprof.erl`):
/// - `start_profiling/1` (line 335): `Rootset :: [atom() | pid()]`.
/// - `start_profiling/2` (line 345): adds `Pattern :: trace_pattern_mfa()`.
/// - `set_process_trace/3` (line 633): empty-rootset base case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EprofScope {
    /// `eprof:start_profiling([])`: literal empty rootset.
    ///
    /// Traces no processes. Exists for completeness of the OTP-call
    /// mapping; in practice you almost always want `Named` or `AllProcesses`.
    Empty,

    /// Profile specific registered names or atoms:
    /// `eprof:start_profiling(names, pattern)`.
    ///
    /// Each atom in `names` must be a registered process name on the
    /// target node. Names that are not registered at the time
    /// `start_profiling` is called are silently skipped by OTP.
    Named(Vec<Atom>),

    /// Profile specific process identifiers:
    /// `eprof:start_profiling(pids, pattern)`.
    ///
    /// Pids that are no longer alive at the time `start_profiling` is
    /// called are silently skipped by OTP. Use this when the caller
    /// already holds pids and does not need the `AllProcesses` round-trip
    /// to `erlang:processes/0`.
    Pids(Vec<Pid>),

    /// Profile every currently-running process.
    ///
    /// The encoder issues an `erlang:processes/0` RPC before calling
    /// `eprof:start_profiling/2`, using the returned pid list as the rootset.
    /// This is the correct way to profile "everything on the node"; the
    /// `Empty` variant (empty rootset) traces nothing, despite the old
    /// variant name.
    AllProcesses,
}

/// A trace-pattern filter for `eprof:start_profiling/2`.
///
/// Maps to the `Pattern :: trace_pattern_mfa()` argument:
/// `{Module, Function, Arity}`. OTP accepts a *specified prefix* followed
/// by wildcard components (`{M,'_','_'}`, `{M,F,'_'}`, `{M,F,A}`,
/// `{'_','_','_'}`); a specified component after a wildcard (for example
/// `{'_', f, a}`) is rejected by the peer with `badarg` after eprof has
/// already changed tracing state. The clients refuse such patterns before
/// sending anything, so the `EprofClientError::BadRpc` claim does not
/// apply to them. The fields are public for structural completeness;
/// prefer the constructors below, which only build supported shapes.
///
/// Use [`EprofPattern::ANY`] to match all MFAs (OTP's default behaviour).
/// Use [`EprofPattern::module`] to restrict which functions accumulate
/// call-time data (a smaller report). Note the pattern does not shrink
/// `profile_stop`'s collection sweep, which visits every loaded module
/// regardless.
///
/// References (OTP `tools/eprof.erl`):
/// - `?default_pattern` (line 66): `{'_','_','_'}`.
/// - `start_profiling/2` (line 345): `Pattern :: trace_pattern_mfa()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EprofPattern {
    /// Module component: `'_'` matches any module, or a specific atom.
    pub module: PatternPart,
    /// Function component: `'_'` matches any function, or a specific atom.
    pub function: PatternPart,
    /// Arity component: `'_'` matches any arity, or an exact value.
    pub arity: PatternArity,
}

/// The module or function part of an [`EprofPattern`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatternPart {
    /// `'_'`: match any module or function name.
    Any,
    /// Match exactly this atom.
    Atom(Atom),
}

/// The arity part of an [`EprofPattern`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatternArity {
    /// `'_'`: match any arity.
    Any,
    /// Match exactly this arity value (0..=255, per OTP's `arity()` type).
    Exact(u8),
}

impl EprofPattern {
    /// Match all MFAs: `{'_', '_', '_'}`.
    ///
    /// This is OTP's default pattern (`?default_pattern` in `eprof.erl`).
    /// It instruments every MFA on the peer, so the report covers every
    /// function that ran. It does not change `profile_stop`'s sweep,
    /// which visits every loaded module for any pattern; prefer
    /// [`module`] or [`mfa`] to keep the report focused.
    ///
    /// [`module`]: EprofPattern::module
    /// [`mfa`]: EprofPattern::mfa
    pub const ANY: Self = Self {
        module: PatternPart::Any,
        function: PatternPart::Any,
        arity: PatternArity::Any,
    };

    /// Restrict tracing to all functions in a single module: `{Mod, '_', '_'}`.
    ///
    /// The pattern only narrows which functions accumulate call-time
    /// data (a smaller report). The `profile_stop` collection sweep is
    /// unaffected: OTP's `collect_bpd/0` walks every loaded module and
    /// queries `trace_info` per MFA regardless of pattern, and `analyze`
    /// then formats whichever functions were actually called. Prefer
    /// this pattern to keep the report focused; use the
    /// `stop_profiling_with_timeout` variants to budget the sweep on
    /// peers with many loaded modules.
    pub fn module(name: Atom) -> Self {
        Self {
            module: PatternPart::Atom(name),
            function: PatternPart::Any,
            arity: PatternArity::Any,
        }
    }

    /// Restrict tracing to all arities of a single function: `{Mod, Fun, '_'}`.
    pub fn module_function(module: Atom, function: Atom) -> Self {
        Self {
            module: PatternPart::Atom(module),
            function: PatternPart::Atom(function),
            arity: PatternArity::Any,
        }
    }

    /// Restrict tracing to an exact MFA: `{Mod, Fun, Arity}`.
    ///
    /// `arity` is a `u8` because OTP's `arity()` type spans 0..=255
    /// (erl_vm.h `MAX_ARG 255`). Values above 255 would be rejected by OTP
    /// with `badarg`; the type makes them unrepresentable.
    pub fn mfa(module: Atom, function: Atom, arity: u8) -> Self {
        Self {
            module: PatternPart::Atom(module),
            function: PatternPart::Atom(function),
            arity: PatternArity::Exact(arity),
        }
    }
}

/// OTP's `trace_pattern` constraint, checked before any RPC.
///
/// The peer accepts a *specified prefix* followed by wildcard components
/// (`{M,'_','_'}`, `{M,F,'_'}`, `{M,F,A}`, `{'_','_','_'}`) and rejects a
/// specified component after a wildcard with `badarg`. The rejection fires
/// inside the eprof server *after* it has already changed tracing state
/// (`eprof.erl` forwards the pattern to `trace_pattern` from its profiling
/// setup), so the clients refuse such patterns before sending anything.
///
/// Returns the static reason when `pattern` violates the prefix rule.
pub fn pattern_prefix_violation(pattern: &EprofPattern) -> Option<&'static str> {
    // On the wire, wildcard means the atom `'_'`; the `Any` variant and a
    // literal `_` atom are the same wildcard and are treated alike.
    let is_wildcard = |part: &PatternPart| match part {
        PatternPart::Any => true,
        PatternPart::Atom(a) => a.as_str() == "_",
    };
    let module_wild = is_wildcard(&pattern.module);
    let function_wild = is_wildcard(&pattern.function);
    match (module_wild, function_wild, &pattern.arity) {
        (true, false, _) => Some("function specified with a wildcard module"),
        (true, true, PatternArity::Exact(_)) => Some("arity specified with a wildcard module"),
        (false, true, PatternArity::Exact(_)) => Some("arity specified with a wildcard function"),
        _ => None,
    }
}
