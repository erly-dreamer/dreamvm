//! Public types for the `rizer-anchor` crate.

use rizer_etf::Term;
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// CleanupAction
// ---------------------------------------------------------------------------

/// A typed cleanup action to be run on the peer when the dist channel drops.
///
/// The five variants cover the recurring shapes tool builders need. `Apply`
/// is the escape valve for actions not covered by the named variants. The
/// companion's `run_actions/1` interpreter is closed over this set; arbitrary
/// Erlang code cannot be injected.
///
/// Wire encoding per `docs/crates/rizer-anchor.md` Wire-shape protocol:
/// - `UncoverModule(m)` -> `{uncover, m}`
/// - `StopTracer` -> `stop_tracer`
/// - `UnregisterName(n)` -> `{unregister_name, n}`
/// - `DeleteEtsTable(t)` -> `{delete_ets, t}`
/// - `Apply { module, function, args }` -> `{apply, module, function, args_list}`
#[derive(Debug, Clone)]
pub enum CleanupAction {
    /// `cover:uncover/1` or `cover:stop/1` for the named module.
    /// Reverts cover instrumentation for the given module atom.
    UncoverModule(Atom),

    /// `dbg:stop/0` plus `erlang:trace(all, false, [...])`. Tears down
    /// any tracer state regardless of which API installed it.
    StopTracer,

    /// `erlang:unregister/1` for the named registration. A no-op if the
    /// name is not registered (companion catches `badarg` and continues).
    UnregisterName(Atom),

    /// `ets:delete/1` for the named table. A no-op if the table does
    /// not exist (companion catches `badarg` and continues).
    DeleteEtsTable(Atom),

    /// Generic last-resort MFA. The companion validates shape but not
    /// semantics; consumers using `Apply` own the safety of what they
    /// invoke.
    Apply {
        /// Module atom.
        module: Atom,
        /// Function atom.
        function: Atom,
        /// Argument list, encoded as a proper Erlang list by the crate.
        args: Vec<Term>,
    },
}
