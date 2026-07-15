use dreamvm_native::prelude::*;
use dreamvm_native::process::{EtfTerm, register_native_typed_gen_server};

#[derive(Clone, Decode, Encode, Request)]
#[reply(CounterReply)]
enum CounterCall {
    Increment(i64),
    Get,
    Crash,
}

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
        match request {
            CounterCall::Increment(by) => {
                self.value += by;
                TypedCallReply::Reply(CounterReply::Count(self.value))
            }
            CounterCall::Get => TypedCallReply::Reply(CounterReply::Count(self.value)),
            CounterCall::Crash => panic!("crash requested by the example"),
        }
    }
}

// Registration makes this Rust type available to the ordinary Elixir child
// spec as `:supervised_counter`. The running service still receives a normal
// pid and speaks the normal gen_server wire protocol.
register_native_typed_gen_server!(supervised_counter, Counter, Counter::from_beam_args);
