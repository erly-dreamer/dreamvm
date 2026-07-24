//! Typed Rust counter assembled with an Erlang (rebar3) application into one
//! `dreamvm build` executable. The Erlang module starts this service with
//! `dreamvm:spawn_native/3` and calls it over the ordinary `gen_server`
//! protocol; both sides share the same tagged tuples.
//!
//! `dream.build.toml` selects the `otp` runtime profile, compiles the rebar3
//! application, and links this crate. See the example `README.md` for the
//! clean-directory run, plus `docs/rust-interop/07-assembly.md` and
//! `docs/rust-interop/12-coming-from-erlang.md`.

use dreamvm_native::prelude::*;
use dreamvm_native::process::register_native_typed_gen_server;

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

// Registration makes the native type available to
// dreamvm:spawn_native(erlang_counter, ..., ...). Calls still use the standard
// gen_server request envelope and the pid returned to Erlang.
register_native_typed_gen_server!(erlang_counter, Counter, Counter::from_beam_args);
