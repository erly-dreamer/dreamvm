//! Typed Rust counter called by the Erlang half of the example.

use dreamvm_native::prelude::*;
use dreamvm_native::process::{EtfTerm, register_native_typed_gen_server};

/// The Erlang tuple `{increment, By}`.
#[derive(Clone, Decode, Encode, Request)]
#[reply(CounterReply)]
enum CounterCall {
    Increment(i64),
}

/// The Erlang tuple `{count, Value}`.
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

// Registration makes the native type available to
// dreamvm:spawn_native(erlang_counter, ..., ...). Calls still use the standard
// gen_server request envelope and the pid returned to Erlang.
register_native_typed_gen_server!(erlang_counter, Counter, Counter::from_beam_args);
