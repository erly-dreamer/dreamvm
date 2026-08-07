//! Typed Rust counter assembled with a Mix (Elixir) application into one
//! `dreamvm build` executable and placed under ordinary OTP supervision. The
//! Elixir supervisor starts this service with `dreamvm:spawn_native/3` as a
//! `:permanent` child and calls it through `GenServer.call/2`; a crash
//! request panics the process, the supervisor restarts it, and its state
//! resets to zero.
//!
//! `dream.build.toml` selects the `elixir` runtime profile, compiles the Mix
//! application, and links this crate. See the example `README.md` and
//! `docs/reference/rust-sdk/assembly.md`.
use dreamvm_native::prelude::*;
use dreamvm_native::process::register_native_typed_gen_server;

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
    fn from_beam_args(_args: Vec<OwnedTerm>) -> Result<Self, String> {
        Ok(Self { value: 0 })
    }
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
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<CounterReply> {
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
