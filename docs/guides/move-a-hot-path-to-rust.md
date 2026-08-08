# Move a hot path to Rust

You have an Erlang, Elixir, or Gleam application, one function is too slow, and
you want to reimplement it in Rust without disturbing anything that calls it.
This page is the order of operations for that job.

The end state: callers keep calling the same module and function, the tests
that covered it still pass unchanged, and you have evidence that the Rust
version returns the same values as the one it replaced.

Before starting, be sure the hot path is where the time goes. Rewriting a
function that accounts for 3% of a request costs you a boundary crossing and
buys 3%. [Profiling on DREAM](../reference/operations/profiling.md) covers the
OTP profiling modules that work here.

## 1. Measure the current cost

Record a baseline you can compare against later: throughput and tail latency
for the operation as the application performs it, on a release build, with
realistic payloads. Keep the numbers.

[Performance and scheduling](performance.md#measuring) has the method. The part
people skip is measuring the *whole* operation rather than the function body —
after the port, the codec and scheduling costs at the boundary are yours too,
and a body-only baseline hides them.

## 2. Choose the shape

Two shapes, and the choice follows from the work rather than from taste.

A **native function** replaces a call. It runs synchronously on the caller's
process, keeps nothing between calls, and suits pure computation: parsing,
codecs, checksums, numeric kernels, lookups.

A **typed service** replaces a process. It owns state, has a pid, and can be
supervised — the right shape when the work holds a connection, caches
something, or needs to survive between calls.

Most hot-path ports are the first. [Native functions](native-functions.md#native-function-or-typed-service)
has the full comparison table if the answer is not obvious.

## 3. Write the Rust behind the same module name

Publish the Rust under the module and function name the callers already use, so
the call sites do not change:

```rust
use dreamvm_native::bif::{bif, bif_module};

bif_module!("fast_codec");

#[bif(cost = "len(arg1) / 16 + 1")]
fn checksum(payload: &[u8]) -> u64 {
    // ...
}
```

Two details carry most of the risk:

**Declare a cost when the work scales with the input.** Every BIF is charged 1
reduction by default. A function whose cost grows with an argument and does not
say so starves the scheduler, which shows up as unrelated processes getting
slow — a symptom that is hard to trace back here. The `cost` expression is
authoritative.

**Send heavy or blocking work to a dirty scheduler.** A `#[bif]` runs on a BEAM
scheduler thread shared with many processes, so it has to stay short and
bounded. When the work is CPU-heavy or blocks, use `schedule = "dirty_cpu"` or
`schedule = "dirty_io"`:

```rust
#[bif(schedule = "dirty_cpu")]
fn compress(input: Bytes) -> Bytes {
    // ...
}
```

Dirty arguments and returns must be owned, and a dirty BIF cannot take
`wants_env` or `wants_process`.

If the original function had a wrapper — an Elixir module with a friendlier
signature, argument validation, a default — keep the wrapper and point it at
the native module. Callers and their tests stay untouched, and you keep a
single place to fall back to the old implementation while you are still
comparing the two.

## 4. Prove it returns the same answers

This is the step that makes the port trustworthy, and the one worth doing
before the benchmark rather than after.

Keep the original implementation available, build a corpus of realistic inputs
including the ugly ones, and assert that both produce identical results. Run
the corpus through the old path and the new one and compare encoded output
rather than eyeballing a few cases.

The [ported-NIF example](../../examples/ported-nif/) is this pattern worked
through: one unchanged Elixir wrapper and one corpus run three ways — on stock
BEAM with a Rustler `.so`, as a hand-written DREAM `#[bif]` port, and as the
same Rustler crate through DREAM's compatibility shim — asserting byte-identical
ETF across all three, with the stock BEAM leg as the reference.
[Compare DREAM against standard Erlang/OTP](testing-from-beam.md#compare-dream-against-standard-erlangotp)
generalizes it.

Pay attention to the edges, which is where reimplementations diverge: empty
inputs, values at integer boundaries, invalid UTF-8, and the error cases. A
decode failure at the boundary raises `badarg` before your body runs, so a
Rust function that is stricter than the Erlang one it replaced will reject
input the old code accepted.

## 5. Measure again, against step 1

Compare like with like: release build, same payloads, same shape of load, tail
latency rather than averages.

Expect the boundary to take some of the win back. Arguments are decoded on the
way in and results encoded on the way out, so a function that was already cheap
per call can come out slower once it is crossing that boundary — the wins are
in functions that do enough work per call to dwarf the crossing. If the numbers
disappoint, [message shape](performance.md#message-shape) is usually the reason
before the Rust is.

A microbenchmark of the Rust function tells you about the function. Only the
application-shaped measurement tells you about the application, and a debug
build inverts conclusions outright.

## What the port actually buys

Rust gives you control over allocation and data layout, real threads for
CPU-bound work through the dirty schedulers, and access to the Rust ecosystem.

Everything around the function stays as it was. Message passing costs what it
cost before, and the scheduler still decides when your code runs — which is why
the reduction accounting in step 3 is doing real work rather than paperwork. A
native function that overstays its budget makes the whole node slower. For
anything long-lived, [process homes](process-homes.md) covers what each kind of
process may block on.

If your port needs to keep running on standard Erlang/OTP as well as DREAM, the
shape is different — see
[Rustler or DREAM-native?](rustler-vs-native.md).

## Where to go next

- [Native functions](native-functions.md) — the full `#[bif]` surface,
  resources, and application configuration.
- [Messages and terms](messages-and-terms.md) — what the codec does at the
  boundary you just added.
- [Performance and scheduling](performance.md) — reductions, blocking costs,
  and measurement.
- [Native functions reference](../reference/rust-sdk/native-functions.md) —
  errors and edge cases in full.
