//! `EprofScope` -- the rootset argument vocabulary for
//! `eprof:start_profiling/*` calls.

use rizer_symbols::Atom;

/// Rootset vocabulary for `eprof:start_profiling/*`.
///
/// eprof profiles by process, not by module or function. The rootset
/// is the list of processes to watch; eprof installs call-time tracing
/// on each listed process (and, with `set_on_spawn`, on any process
/// those processes spawn).
///
/// | Variant              | OTP call                              |
/// |----------------------|---------------------------------------|
/// | `All`                | `eprof:start_profiling([])` -- empty rootset |
/// | `Named(names)`       | `eprof:start_profiling(names)`        |
///
/// **Caveat on `All`.** Despite the name, an empty rootset traces *zero*
/// processes -- `eprof:set_process_trace(true, [], _)` hits its base case
/// immediately and no `erlang:trace/3` calls are issued. `set_on_spawn`
/// only inherits tracing from processes already in the rootset, so an
/// empty rootset cannot grow via spawn either. The variant survives as
/// the literal encoding of the OTP call shape; consumers wanting "every
/// currently-running process" must expand the list themselves via
/// `erlang:processes/0` and pass the result as `Named`. See the scope-doc
/// open question for a planned `AllProcesses` variant that performs this
/// expansion peer-side.
///
/// `Named` is the practical choice when you want to profile specific OTP
/// applications, gen_servers, or registered processes.
///
/// References (`~/github/erlang/otp/lib/tools/src/eprof.erl`):
/// - `start_profiling/1` (line 335): `Rootset :: [atom() | pid()]`,
///   returns `profiling` or `{error, Reason}`.
/// - `start_profiling/2` (line 345): adds `Pattern` arg.
/// - `set_process_trace/3` (line 633): empty-rootset base case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EprofScope {
    /// `eprof:start_profiling([])` -- the literal empty-rootset call.
    ///
    /// Traces no processes. The variant exists for completeness of the
    /// OTP-call mapping; in practice you almost always want `Named`. See
    /// the type-level docs above for the rationale.
    All,

    /// Profile specific registered names: `eprof:start_profiling(Names)`.
    ///
    /// Each atom in `names` must be a registered process name on the
    /// target node. Names that are not registered at the time
    /// `start_profiling` is called are silently skipped by OTP.
    Named(Vec<Atom>),
}
