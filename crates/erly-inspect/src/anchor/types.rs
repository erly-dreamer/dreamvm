//! Public types for the `erly-anchor` crate.

use erly_etf::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// CleanupAction
// ---------------------------------------------------------------------------

/// A typed cleanup action to be run on the peer when the dist channel drops.
///
/// The typed variants cover the recurring shapes tool builders need. `Apply`
/// is the escape valve for actions not covered by the named variants. The
/// companion's `run_actions/1` interpreter is closed over this set; arbitrary
/// Erlang code cannot be injected.
///
/// Wire encoding:
/// - `CoverUncover { module, original_beam }` -> `{cover_uncover, module, original_beam}`
/// - `SetCoverageModeNone` -> `set_coverage_mode_none`
/// - `StopTracer` -> `stop_tracer`
/// - `UnregisterName(n)` -> `{unregister_name, n}`
/// - `DeleteEtsTable(t)` -> `{delete_ets, t}`
/// - `Apply { module, function, args }` -> `{apply, module, function, args_list}`
#[derive(Debug, Clone)]
pub enum CleanupAction {
    /// Revert erly's *form-patch* coverage instrumentation for one module,
    /// via `erly_companion:cover_uncover(Module, OriginalBeam)`: the
    /// companion reloads the captured original `.beam` bytes and erases the
    /// module's `{cover, Module}` `persistent_term` counter ref.
    ///
    /// This is deliberately not a call into OTP's `cover` module. `cover`
    /// exports no per-module uncover at any arity, and `cover:stop/1` takes
    /// a *node*, not a module — an atom argument type-checks either way, so
    /// the wrong call reverts nothing and reports success. See
    /// `docs/process/upstream-footguns.md`.
    CoverUncover {
        /// Module whose instrumentation is reverted.
        module: Atom,
        /// Original `.beam` bytes, captured via `code:get_object_code/1`
        /// before instrumentation. Sent to the peer as a binary; on the
        /// peer side it is a refc binary, not a per-action copy.
        original_beam: Vec<u8>,
    },

    /// `code:set_coverage_mode(none)` — turn off OTP's *native* coverage
    /// (OTP 27+) on the peer.
    ///
    /// Native coverage mode is node-global rather than per-module, so a
    /// single action reverts every instrumented module and the variant
    /// carries no module atom. On a peer older than OTP 27 the BIF does
    /// not exist; the companion degrades that one case to a no-op so the
    /// rest of the cleanup list still runs.
    SetCoverageModeNone,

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
    /// semantics; callers using `Apply` own the safety of what they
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
