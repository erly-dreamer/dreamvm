//! A typed Rust counter that `dream_build_beam_projects` links into one
//! `dreamvm build` executable beside rebar3, Gleam and Mix applications. BEAM
//! code starts it with `dreamvm:spawn_native(supervised_counter, [], Name)` and
//! calls it through `gen_server:call/2`.
use dreamvm_native::prelude::*;

#[derive(Decode, Encode, Request)]
#[reply(CounterReply)]
enum CounterCall {
    Increment(i64),
    Get,
}

#[derive(Decode, Encode)]
enum CounterReply {
    Count(i64),
}

struct Counter {
    value: i64,
}

impl TypedGenServer for Counter {
    type Calls = CounterCall;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<CounterCall> for Counter {
    fn handle_call(
        &mut self,
        request: CounterCall,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<CounterReply, Self> {
        if let CounterCall::Increment(by) = request {
            self.value += by;
        }
        TypedCallReply::Reply(CounterReply::Count(self.value))
    }
}

/// The start arguments are an empty list.
fn counter(_args: &Vec<i64>) -> ServiceSpec {
    ServiceSpec::typed(|| Counter { value: 0 })
}

dreamvm_native::register_service!("supervised_counter", counter);
