# Native functions: calling Rust from BEAM code

A native function is Rust that Erlang, Elixir, or Gleam code calls the way it
calls any other module function. It is DREAM's equivalent of a NIF, and it is
the right tool when the work is short, synchronous, and has no state to keep
between calls.

For work that is long-lived, stateful, or does I/O, a typed service is usually
the better shape — the last section explains how to tell them apart.

The runnable version is the
[native-extension example](../../examples/native-extension/).

## `#[bif]`

Name the BEAM module once with `bif_module!`, then mark the functions you want
to publish:

```rust
use dreamvm_native::bif::{bif, bif_module};

bif_module!("native_math");

#[bif]
fn scale(values: Vec<i64>, factor: i64) -> Vec<i64> {
    values
        .into_iter()
        .map(|value| value.saturating_mul(factor))
        .collect()
}
```

Erlang calls it directly:

```erlang
[6, 0, -8] = native_math:scale([-3, 0, 4], -2).
```

The BEAM function name comes from the Rust identifier and the arity from the
parameter count, so the two cannot drift apart. Arguments are decoded before
the body runs; a decode failure raises `badarg` without entering your code,
which is the same thing a badly-typed call to a built-in does.

`bif_module!` is a pre-processor, not a second way to declare BIFs. It stamps
the module name onto each `#[bif]` inside it and nothing else — a plain `fn`
never becomes callable from the BEAM by sitting nearby.

## Opaque resources

A resource gives BEAM code a reference-counted handle to Rust state without
exposing its contents. BEAM holds the handle and passes it back to other native
functions.

```rust
use dreamvm_native::resources::{Resource, resource};

#[resource(name = "native_extension_counter")]
struct Counter {
    value: u64,
}

#[bif(module = "native_extension", name = "new", arity = 1, cost = 5)]
fn new_counter(initial: u64) -> Resource<Counter> {
    Resource::new(Counter { value: initial })
}
```

From Erlang the result is an opaque term:

```erlang
Counter = native_extension:new(0).
```

Read or mutate the contents through `with_value` and `with_value_mut`:

```rust
#[bif(module = "native_extension", name = "value", arity = 1, cost = 2)]
fn value(counter: Resource<Counter>) -> Result<u64, Exception> {
    counter
        .with_value(|counter| counter.value)
        .map_err(|_| Exception::badarg_no_interner())
}
```

Resources are node-local. They cannot be sent over Erlang distribution, because
the handle refers to memory in this VM. Sending one to a remote process is a
design error the type system cannot catch for you.

## Reading application configuration

A BIF that needs VM services asks for them explicitly with `wants_env = true`,
which prepends a `&mut dyn EnvOps` parameter. `EnvOps` covers short,
non-suspending effects — reading the live OTP application environment is the
common one.

`#[app_env]` generates typed readers for a named application:

```rust
use dreamvm_native::config::{AppEnvError, app_env};
use dreamvm_native::env::EnvOps;

#[app_env("native_extension_demo")]
mod config {
    /// Read `increment_scale` from the application's live OTP environment.
    #[env]
    pub fn increment_scale() -> u64;
}

#[bif(
    module = "native_extension",
    name = "add",
    arity = 2,
    cost = 5,
    wants_env = true
)]
fn add(env: &mut dyn EnvOps, counter: Resource<Counter>, units: u64) -> Result<u64, Exception> {
    let scale = config::increment_scale(env).map_err(app_env_exception)?;
    // ...
}
```

The generated reader returns `Result<T, AppEnvError>`, distinguishing a missing
key from a value that would not decode. Configuration is read live rather than
captured at load time, so `application:set_env/3` from BEAM code takes effect
on the next call.

Note that the `env` parameter does not count toward the declared arity: `add/2`
is what Erlang calls.

## Reduction budgeting

A `#[bif]` runs synchronously on a BEAM scheduler thread, so the scheduler
needs to know roughly what it costs. Every BIF is charged 1 reduction by
default. When the work scales with an argument, declare it:

```rust
#[bif(cost = "len(arg1) / 16 + 1")]
fn checksum(binary: &[u8]) -> u64 {
    // ...
}
```

An explicit cost is authoritative. Declare one when the function does work
proportional to its input; leave it off when the function is genuinely constant
and cheap.

Keep normal BIFs short and bounded: no blocking, no waiting, no long-held
locks. A scheduler thread runs many processes, and a BIF that overstays delays
every one of them.

## Leaving the scheduler

For blocking or CPU-heavy work, use a dirty BIF instead:

```rust
#[bif(schedule = "dirty_cpu")]
fn compress(input: Bytes) -> Bytes {
    // ...
}
```

`schedule = "dirty_cpu"` and `schedule = "dirty_io"` decode owned arguments and
run the body through the dirty scheduler contract, off the ordinary scheduler
threads. Dirty arguments and returns must be owned, and a dirty BIF cannot also
take `wants_env` or `wants_process` — it does not run where those contexts are
valid.

## Native function or typed service?

Both expose Rust to BEAM callers, but they answer different questions.

| | Native function (`#[bif]`) | Typed service (`ServiceSpec`) |
| --- | --- | --- |
| Lifetime | One call | Long-lived process |
| State | Per-call, or in a `Resource` | Owned by the process |
| Has a pid | No — runs on the caller's process | Yes |
| Supervised | No | Yes |
| Best for | Pure computation, codec work, fast lookups | Background work, connections, large state |

The clearest signal you have outgrown a BIF: you find yourself passing the same
`Resource` into every call to coordinate stateful work. At that point the state
wants an owner, and an owner with a pid gets supervision, links, and monitors
for free.

## What to read next

- [Rustler or DREAM-native?](rustler-vs-native.md) — which native surface to
  write against.
- [Checking native Rust code](../reference/native-lints.md) — what `dreamvm
  lint` catches in a native crate.
- [Migrating Rustler NIFs](migrating-nifs.md) — bringing an existing crate
  over.
- [Performance and scheduling](performance.md) — reductions in context.
- [Native extension example](../../examples/native-extension/) — this guide as
  a checked program.
