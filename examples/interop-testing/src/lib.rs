//! Native risk engine used by the interop test.

use dreamvm_native::prelude::*;

/// The Erlang tuple `{score, Amount, FailedAttempts}`.
#[derive(Clone, Decode, Encode, Request)]
#[reply(RiskReply)]
pub enum RiskCall {
    Score(u64, u64),
}

/// The Erlang tuple `{risk, Score}`.
#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
pub enum RiskReply {
    Risk(u64),
}

/// A stateless service kept deliberately small so the test focuses on the
/// Erlang/Rust protocol rather than application machinery.
pub struct RiskEngine;

impl TypedGenServer for RiskEngine {
    type Calls = RiskCall;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

impl HandleCall<RiskCall> for RiskEngine {
    fn handle_call(&mut self, request: RiskCall) -> TypedCallReply<RiskReply> {
        let RiskCall::Score(amount, failed_attempts) = request;
        let score = (amount / 10 + failed_attempts * 25).min(100);
        TypedCallReply::Reply(RiskReply::Risk(score))
    }
}
