# Coming from Erlang or Elixir

A DREAM native process is still a BEAM process. It has a pid and mailbox, can
be linked or monitored, and can sit under an ordinary OTP supervisor. The code
inside that process happens to be Rust.

For a small first test, start with
[testing Erlang and Rust together](../../examples/interop-testing/). It loads an
Erlang module in a running DREAM test, starts the real typed Rust service, and
checks the ordinary `gen_server:call/2` protocol without a mock or an assembled
application.

When the protocol is ready to live in an application, continue with the
[supervised counter example](../../examples/supervised-counter/). It is a
normal Mix application whose Elixir supervisor starts a typed Rust service.
The test crashes the service, observes a new pid, and calls the restarted
process with `GenServer.call/2`.

## What stays familiar

Elixir and Erlang callers send ordinary terms. They do not use a Rust-specific
transport or generated client:

```elixir
{:count, 42} = GenServer.call(:counter, {:increment, 42})
```

The Rust service decodes the same tagged tuple into its request type. Replies,
casts, links, monitors, and exit signals keep their BEAM shapes.

Supervision design also stays on the OTP side when an Elixir or Erlang
application owns the service. In the supervised example the child spec names a
native service registered in the executable:

```elixir
%{
  id: :counter,
  start: {:dreamvm, :spawn_native, [:supervised_counter, [], :counter]}
}
```

The supervisor does not need to know whether that service runs as an async
task, OS thread, scheduler fiber, or typed host service. The executable's Rust
registration selects the implementation.

## Protocols become Rust types

A Rust request type declares its encoded shape and reply type:

```rust
#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(Count)]
struct Increment {
    by: u64,
}
```

Derived structs and enums are protocol definitions, not a new wire format.
Choose tuple, map, tagged, or untagged shapes that are natural for both
languages. Keep the Elixir or Erlang pattern beside the Rust derive in tests so
a protocol change fails on both sides.

Some useful defaults differ from Elixir conventions:

- Rust `String` encodes as a UTF-8 binary.
- `Vec<T>` encodes as a BEAM list, including `Vec<u8>`.
- Use `Bytes` for a BEAM binary.
- A typed receiver still has an open mailbox. Unexpected terms arrive as
  `Delivery::Foreign`, rather than being discarded.

See [terms and codecs](02-terms-and-codec.md) for the complete mapping.

## Test the protocol without mocking either side

Add `dreamvm-native` to the native library and `dreamvm-test` to its development
dependencies. A `LiveVm` can run the Rust process and compile a small Erlang
module with OTP's compiler modules inside DREAM:

```rust
let vm = LiveVm::with_otp()?;
vm.node().spawn_typed_gen_server(name, Service)?;
vm.load_erl(include_str!("../beam/client.erl"))?;

let result = vm.eval_erl("client:run().")?;
```

This is useful for a few lines of protocol glue. Compatibility tests and larger
modules should use committed `.beam` fixtures produced by the pinned OTP
toolchain, plus a differential oracle when behavior must match C BEAM. The
[interop testing example](../../examples/interop-testing/) demonstrates both
paths and runs in `just gate`.

## State and control flow inside the process

Rust uses mutable locals and `loop` where Erlang uses recursive state
arguments. A small state machine usually becomes an enum and one exhaustive
`match`:

```rust
loop {
    state = match (state, event) {
        (State::Idle, Event::Start(job)) => State::Running(job),
        (State::Running(job), Event::Finish) => State::Idle,
        (state, _) => state,
    };
}
```

This is a translation, not a claim that OTP behavior modules are obsolete.
`gen_statem` supplies timeout, postpone, state-enter, code-change, and system
message semantics. A Rust port must model every behavior it still needs. For a
service already expressed clearly as `gen_statem`, leaving its orchestration in
BEAM code may be the simpler design.

## Waiting and blocking

Native processes have several homes:

- typed services for callback-shaped request/reply work;
- async tasks for Tokio libraries and async I/O;
- bounded OS threads for blocking libraries and FFI; and
- scheduler fibers for sequential, blocking-looking mailbox code.

A blocking function must not run on a scheduler thread. Put it on the thread
home, or use an async library on the async home. Fiber waits use DREAM's
suspension operations; arbitrary blocking calls inside a fiber still block its
scheduler.

The [process homes guide](01-tiers.md) describes the current contracts and
limitations.

## Failure semantics

A normal Rust error remains a `Result` inside the service. A process exit is a
BEAM lifecycle event. Linked processes receive exits according to their
`trap_exit` setting, monitors receive `DOWN`, and supervisors may restart the
failed child.

With `panic = "unwind"`, supported native boundaries convert a Rust panic into
a process failure. Unsafe code, aborting panics, out-of-memory conditions, and
faults in native libraries can still terminate the shared OS process. Native
code linked into a DREAM executable is trusted application code, not a sandbox.

Standard pid operations and message tracing apply to native processes. Deeper
state inspection depends on the process home and the service's explicit
inspection support; do not assume every Rust local is automatically available
through `sys:get_state/1`.

## Code loading and upgrades

Compiled-in Rust does not use BEAM hot code loading. Updating it means building
and deploying a new executable. Keep frequently changed rules and orchestration
in Erlang or Elixir when in-place module loading is valuable, and call that code
from Rust through typed imports.

Ordinary BEAM modules in the same application retain normal DREAM code-loading
semantics. A rolling deployment may coordinate old and new nodes, but arbitrary
Rust or BEAM process stacks are not transparently moved between nodes.

## Assembly

`dreamvm build` can compile a locked Mix production graph and combine it with
native Rust crates in one executable. The application modules, dependencies,
and `priv` resources pass through the same canonical packer. The resulting
binary does not need a system Elixir or OTP runtime for those embedded
contents.

An assembled application can inspect its build provenance with ordinary map
matching. Names, versions, profiles, and hashes are binaries; each native entry
is a map rather than an atom:

```erlang
#{
    generated := true,
    runtime_profile := <<"elixir">>,
    applications := Applications,
    natives := NativeCrates
} = dreamvm:build_info(),

[#{name := <<"my_app">>, version := _AppVersion} | _] = Applications,
[#{name := <<"my_app_native">>} | _] = NativeCrates.
```

Use this for diagnostics and rollout visibility. Application behavior should
still be negotiated through protocol versions or feature flags rather than a
build hash.

DREAM does not load arbitrary C NIF binaries. Existing NIF packages need a
curated DREAM-native implementation or another supported backend. See
[assembly](07-assembly.md) and [known limitations](../known-limitations.md).

## Continue from here

- [Testing Erlang and Rust together](../../examples/interop-testing/)
- [Supervised counter example](../../examples/supervised-counter/)
- [Process homes](01-tiers.md)
- [Messaging](04-messaging.md)
- [Calling Erlang and Elixir from Rust](06-imports.md)
- [Assembly](07-assembly.md)
- [Embedding DREAM](14-embedding.md)
