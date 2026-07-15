//! Typed Rust counter called by the Gleam half of the example.

use dreamvm_native::prelude::*;
use dreamvm_native::process::{EtfTerm, register_native_typed_gen_server};

/// The Gleam tuple `{increment, By}`.
#[derive(Clone, Decode, Encode, Request)]
#[reply(CounterReply)]
enum CounterCall {
    Increment(i64),
}

/// The Gleam tuple `{count, Value}`.
#[derive(Clone, Decode, Encode)]
enum CounterReply {
    Count(i64),
}

struct Counter {
    value: i64,
}

impl Counter {
    fn from_beam_args(_args: EtfTerm) -> Result<Self, EtfTerm> {
        Ok(Self { value: 0 })
    }
}

impl TypedGenServer for Counter {
    type Calls = CounterCall;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

impl HandleCall<CounterCall> for Counter {
    fn handle_call(&mut self, request: CounterCall) -> TypedCallReply<CounterReply> {
        let CounterCall::Increment(by) = request;
        self.value += by;
        TypedCallReply::Reply(CounterReply::Count(self.value))
    }
}

// The Gleam constructor `GleamCounter` is the atom `gleam_counter`, so the
// application can start this service without a second bridge protocol.
register_native_typed_gen_server!(gleam_counter, Counter, Counter::from_beam_args);
