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
/// | `All`                | `eprof:start_profiling([])`           |
/// | `Named(names)`       | `eprof:start_profiling(names)`        |
///
/// `All` (empty rootset) profiles all currently-running processes
/// via the `set_on_spawn` default. `Named` restricts to specific
/// registered names, which is the typical use case when you want
/// to profile a known OTP application rather than the whole node.
///
/// References (`~/github/erlang/otp/lib/tools/src/eprof.erl`):
/// - `start_profiling/1` (line 335): `Rootset :: [atom() | pid()]`,
///   returns `profiling` or `{error, Reason}`.
/// - `start_profiling/2` (line 345): adds `Pattern` arg.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EprofScope {
    /// Profile all processes: `eprof:start_profiling([])`.
    ///
    /// With the default `{set_on_spawn, true}` option, call-time
    /// tracing is inherited by any process spawned during the
    /// measurement window.
    All,

    /// Profile specific registered names: `eprof:start_profiling(Names)`.
    ///
    /// Each atom in `names` must be a registered process name on the
    /// target node. Names that are not registered at the time
    /// `start_profiling` is called are silently skipped by OTP.
    Named(Vec<Atom>),
}
