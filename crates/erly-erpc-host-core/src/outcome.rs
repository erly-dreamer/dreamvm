//! The outcome a handler produces for an inbound `erpc:call`.

use erly_etf::Term;

/// The result class a handler reports for an inbound `erpc:call`.
///
/// OTP's `erpc:execute_call/4` wraps the invoked function in a `try` that maps
/// each Erlang result class to a distinct exit-reason shape
/// (`erpc.erl::execute_call/4` lines 1260-1277):
///
/// - a normal return -> `{Ref, return, Value}` (line 1262);
/// - `throw:Reason` -> `{Ref, throw, Reason}` (line 1265);
/// - `exit:Reason` -> `{Ref, exit, Reason}` (line 1267);
/// - an erpc protocol error -> `{Ref, error, {erpc, Reason}}` (line 1271);
/// - `error:Reason` -> `{Ref, error, Reason, Stack}` (line 1274).
///
/// The caller's `erpc:call` re-raises the class faithfully: a `throw` outcome
/// is re-thrown, an `exit` outcome becomes `exit({exception, Reason})`, and an
/// `error` outcome becomes `error({exception, Reason, Stack})`
/// (`erpc.erl::result/4` lines 1373-1380). A Rust handler expresses the class
/// it wants the caller to observe by returning the matching variant.
///
/// A handler that returns a bare [`Term`] is taken as [`ErpcOutcome::Return`]
/// via the [`From<Term>`](ErpcOutcome::from) conversion, so the common
/// success-only handler needs no change.
#[derive(Debug, Clone)]
pub enum ErpcOutcome {
    /// Normal return: encodes `{Ref, return, Value}`.
    Return(Term),
    /// The handler asks the caller to observe `throw:Reason`: encodes
    /// `{Ref, throw, Reason}`.
    Throw(Term),
    /// The handler asks the caller to observe `exit:Reason`: encodes
    /// `{Ref, exit, Reason}`. The caller re-raises `exit({exception, Reason})`.
    Exit(Term),
    /// The handler reports an erpc protocol error: encodes
    /// `{Ref, error, {erpc, Reason}}`. The caller raises
    /// `error({erpc, Reason})` directly, without an `exception` wrapper.
    ///
    /// Use this for failures in the erpc request itself, such as OTP's
    /// `system_limit` argument error. Use [`ErpcOutcome::Error`] for an
    /// application exception raised while executing the requested function.
    ErpcError(Term),
    /// The handler asks the caller to observe `error:Reason`: encodes
    /// `{Ref, error, Reason, [{M, F, A, []}]}` with the single synthetic stack
    /// frame OTP's `trim_stack/4` guarantees. The caller re-raises
    /// `error({exception, Reason, Stack})`.
    Error(Term),
}

impl From<Term> for ErpcOutcome {
    /// A bare return value is a `return` outcome. Lets a `Fn(ErpcCall) -> Term`
    /// handler stay a success-only handler with no ceremony.
    fn from(value: Term) -> Self {
        ErpcOutcome::Return(value)
    }
}
