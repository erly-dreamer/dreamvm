//// A small Gleam client for the example's typed Rust counter.

import gleam/erlang/process
import gleam/otp/actor

/// A request understood by the Rust counter.
///
/// The Rust derive uses the same lowercase constructor name and field order,
/// so `Increment(2)` crosses the boundary as `{increment, 2}`.
pub type CounterCall {
  Increment(Int)
}

/// A reply returned by the Rust counter as `{count, value}`.
pub type CounterReply {
  Count(Int)
}

type NativeModule {
  GleamCounter
}

type ServerName {
  Counter
  ActorCounter
}

type Pid

type SpawnError

@external(erlang, "dreamvm", "spawn_native")
fn spawn_native(
  module: NativeModule,
  arguments: List(Nil),
  name: ServerName,
) -> Result(Pid, SpawnError)

@external(erlang, "gen_server", "call")
fn call(server: Pid, request: CounterCall) -> CounterReply

@external(erlang, "gleam_interop_ffi", "read_priv")
fn read_priv() -> BitArray

/// Starts the Rust counter and calls it through the standard `gen_server`
/// protocol. The returned tuple makes the cross-language state change easy to
/// inspect from an Erlang shell or another Gleam module.
pub fn run() -> #(Int, Int) {
  let assert Ok(counter) = spawn_native(GleamCounter, [], Counter)
  let Count(first) = call(counter, Increment(40))
  let Count(second) = call(counter, Increment(2))
  #(first, second)
}

/// Returns a source marker and an application resource. The development
/// workflow uses both values to show that loose build output takes precedence
/// over the immutable application bundled into the executable.
pub fn development_snapshot() -> #(String, BitArray) {
  #("source-baseline", read_priv())
}

/// A message understood by the Gleam actor in front of the Rust counter.
pub type TallyMessage {
  Add(reply_with: process.Subject(Int), amount: Int)
}

/// Runs the Rust counter from inside a `gleam/otp` actor.
///
/// `run` above talks to the native process directly through `gen_server:call`.
/// This one puts a Gleam OTP actor in between: the actor owns the native
/// counter, and callers reach it only through the actor's typed subject. The
/// two answers must agree, which is the point -- a Rust process is a BEAM
/// process, so Gleam's own OTP layer supervises and calls it with nothing
/// special in between.
pub fn actor_run() -> #(Int, Int) {
  let assert Ok(counter) = spawn_native(GleamCounter, [], ActorCounter)
  let assert Ok(started) =
    actor.new(counter)
    |> actor.on_message(fn(counter, message) {
      let Add(reply_with:, amount:) = message
      let Count(total) = call(counter, Increment(amount))
      process.send(reply_with, total)
      actor.continue(counter)
    })
    |> actor.start
  let first = actor.call(started.data, 1000, Add(_, 40))
  let second = actor.call(started.data, 1000, Add(_, 2))
  #(first, second)
}
