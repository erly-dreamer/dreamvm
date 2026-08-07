//! Typed Rust counter assembled with a Gleam application into one
//! `dreamvm build` executable. The Gleam module starts this service with
//! `dreamvm:spawn_native/3` and calls it through `gen_server:call/2`; both
//! sides share the same tagged tuples, so there is no project-specific
//! bridge layer.
//!
//! `dream.build.toml` selects the `otp` runtime profile, compiles the Gleam
//! project, and links this crate. See the example `README.md` for the
//! clean-directory run and `docs/reference/rust-sdk/assembly.md`.

use dreamvm_native::prelude::*;
use dreamvm_native::process::register_native_typed_gen_server;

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
        let CounterCall::Increment(by) = request;
        self.value += by;
        TypedCallReply::Reply(CounterReply::Count(self.value))
    }
}

// The Gleam constructor `GleamCounter` is the atom `gleam_counter`, so the
// application can start this service without a second bridge protocol.
register_native_typed_gen_server!(gleam_counter, Counter, Counter::from_beam_args);
