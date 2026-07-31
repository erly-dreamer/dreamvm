//! Error type for [`GlobalHost`](crate::GlobalHost).

use erly_etf::Term;
use erly_symbols::Pid;

/// Errors returned by [`GlobalHost`](crate::GlobalHost) operations.
///
/// Names are arbitrary Erlang terms (`Name :: term()` in OTP), carried as
/// [`erly_etf::Term`] -- atoms in the common case, but tuples, integers, and
/// binaries are equally legal.
///
/// Generic over the substrate's error `E` (`NodeSubstrate::Error`): the
/// blocking and tokio bridges both reach `S = Node` so each gets
/// `GlobalHostError<NodeError>`; a foreign substrate gets
/// `GlobalHostError<its own error>`. The typed substrate error is preserved
/// as the source, not stringified.
#[derive(Debug, thiserror::Error)]
pub enum GlobalHostError<E> {
    /// The underlying substrate operation failed (e.g. a `send`). The typed
    /// substrate error is the source.
    #[error("substrate error")]
    Substrate(#[source] E),

    /// `register_name` was called for a name that is already registered to a
    /// live pid.
    ///
    /// Mirrors OTP `global:register_name/2` returning `no` when the name is
    /// already taken (`where(Name) =/= undefined`). A name whose registered
    /// local pid has died is treated as free and does not raise this error
    /// (OTP `where/1` filters dead local pids via `is_process_alive`).
    ///
    /// Reference: `global.erl:454-456`, `global.erl:2070-2082` (`where/1`).
    #[error("global name already registered: {name:?}")]
    AlreadyRegistered {
        /// The conflicting name. Boxed: an Erlang `Term` is large and recursive,
        /// and would otherwise inflate every `Result<_, GlobalHostError>`.
        name: Box<Term>,
    },

    /// `send` was called for a name with no live registered pid.
    ///
    /// Mirrors OTP `global:send/2` exiting with `{badarg, {Name, Msg}}` when
    /// `whereis_name/1` returns `undefined` (the name is absent, or its local
    /// pid is dead). We surface this as a typed error rather than routing a
    /// message to a dead or absent pid.
    ///
    /// Note: `unregister_name` is idempotent and never raises this error (it
    /// is a no-op for unknown names, matching OTP).
    ///
    /// Reference: `global.erl:366-373` (`send/2`).
    #[error("global name not found or not alive: {name:?}")]
    NotRegistered {
        /// The name that was not found (or whose local pid is dead). Boxed for
        /// the same reason as `AlreadyRegistered::name`.
        name: Box<Term>,
    },

    /// `register_name` was called for a pid that is already registered under
    /// a different name.
    ///
    /// OTP `global:register_name/2` performs a `check_dupname` before
    /// accepting a new registration (`global.erl:468-482`). The default
    /// `global_multi_name_action` is `error`, which causes registration to
    /// fail when the pid already owns a name. The `allow` escape hatch is
    /// modelled via [`GlobalHost::with_substrate_allowing_multi_name`] and its
    /// caller-supplied-identity counterpart
    /// [`GlobalHost::with_pid_allowing_multi_name`].
    ///
    /// [`GlobalHost::with_substrate_allowing_multi_name`]: crate::GlobalHost::with_substrate_allowing_multi_name
    /// [`GlobalHost::with_pid_allowing_multi_name`]: crate::GlobalHost::with_pid_allowing_multi_name
    ///
    /// Reference: `global.erl:468-482` (`check_dupname`).
    #[error("pid {pid:?} already registered under name {existing_name:?}")]
    PidAlreadyRegistered {
        /// The pid that is already registered.
        pid: Pid,
        /// The existing name the pid is registered under. Boxed for the same
        /// reason as `AlreadyRegistered::name`.
        existing_name: Box<Term>,
    },
}
