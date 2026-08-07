# Coming from Erlang or Elixir

A Rust service hosted by DREAM is addressed like any other BEAM process. It
has a pid and mailbox, can be linked or monitored, and can be owned by an OTP
supervisor. Its messages and replies are ordinary BEAM terms.

Start with [Testing Erlang and Rust together](../../examples/interop-testing/)
when you are designing a protocol. The
[Erlang interop example](../../examples/erlang-interop/) puts that protocol in
a rebar3 application and assembles it into one executable. Use the
[supervised counter](../../examples/supervised-counter/) for the corresponding
Mix application and OTP supervision path.

## Call a typed Rust service

An Elixir caller uses the normal `GenServer` protocol:

```elixir
{:count, 42} = GenServer.call(:counter, {:increment, 42})
```

The Rust request type declares the same tuple shape and its reply type:

```rust
use dreamvm_native::prelude::*;

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Count)]
struct Increment {
    by: u64,
}

#[derive(Clone, Decode, Encode)]
#[term(tuple)]
struct Count {
    value: u64,
}
```

Derives define a BEAM protocol, not a DREAM-specific wire format. Keep the
Elixir or Erlang pattern beside the Rust type in a test so a shape change
fails on both sides.

Some Rust defaults are worth calling out:

- `String` encodes as a UTF-8 binary.
- `Vec<T>` encodes as a BEAM list, including `Vec<u8>`.
- `ByteList` explicitly encodes as a BEAM list of byte integers.
- `Bytes` encodes as a BEAM binary.
- A typed mailbox stays open to other terms. `TypedGenServer` stops on an
  unknown call and drops unknown casts or info by default; its channel-specific
  foreign callbacks can choose another policy. A `ProcessSpec` receive loop
  gets `Delivery::Foreign` and decides explicitly.

A `Vec<u8>` field inside a derived protocol needs `#[term(byte_list)]`. This
confirms that an Erlang integer list is intended. Typed BIF, import, and
application-environment signatures use `ByteList` for the same list shape;
use `Bytes` for `binary()`.

See [Terms and codecs](../reference/rust-sdk/terms-and-codec.md) for maps, structs, enums,
borrowed values, large integers, and error paths.

## Put the service under an OTP supervisor

The Rust crate registers a native child type in the executable:

```rust
use dreamvm_native::prelude::*;
use dreamvm_native::process::register_native_typed_gen_server;

#[derive(Decode)]
struct CounterInit {
    value: i64,
}

#[derive(Encode)]
enum CounterInitError {
    NegativeValue,
}

struct Counter {
    value: i64,
}

impl Counter {
    fn from_beam_args(args: CounterInit) -> Result<Self, CounterInitError> {
        if args.value < 0 {
            Err(CounterInitError::NegativeValue)
        } else {
            Ok(Self { value: args.value })
        }
    }
}

// Implement TypedGenServer and HandleCall for Counter first.
register_native_typed_gen_server!(counter, Counter, Counter::from_beam_args);
```

An Elixir supervisor can then use `dreamvm:spawn_native/3` as its child start
function:

```elixir
children = [
  %{
    id: :counter,
    start: {:dreamvm, :spawn_native, [:counter, %{value: 0}, :counter]},
    restart: :permanent
  }
]

Supervisor.start_link(children, strategy: :one_for_one)
```

The arguments are the registered native type, the initialization term passed
to the Rust constructor, and the optional local registered name. The child is
linked to its caller, so the OTP supervisor owns its restart policy in the
usual way. The Rust registration chooses the implementation; the child
specification does not expose its callback details.

The macro infers the constructor as `FnOnce(I) -> Result<Counter, E>`, with
`I: Decode` and `E: Encode`. A constructor error returns its encoded term
unchanged as `{:error, reason}`. If the initialization term does not decode as
`I`, DREAM returns
`{:error, {:native_init_decode_error, path, detail}}`. `path` is either a
binary codec path or `:undefined`; `detail` is a tagged tuple such as
`{:wrong_type, expected, got}`. Failed starts remove the provisional process
and registered name, so a supervisor can retry normally.

The [supervised counter source](../../examples/supervised-counter/) contains
the complete Rust service, child specification, crash test, and build
manifest.

## Test both sides without a mock

For a small protocol module, add `dreamvm-test` as a Rust development
dependency. `LiveVm` keeps registered processes alive while inline BEAM code
runs against them. A typed stub can stand in for the Rust service:

```rust
use dreamvm_test::{LiveVm, stub_server};

let vm = LiveVm::with_otp()?;
let _pricing = stub_server::<PriceRequest>(&vm, "pricing", |request| {
    Price { cents: request.quantity * 125 }
})?;
vm.load_erl(
    include_str!("../beam/client.erl"),
    std::time::Duration::from_secs(10),
)?;

let result = vm.eval_erl("client:run().", std::time::Duration::from_secs(2))?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

The stub is not a mock VM: registration, mailbox delivery, monitors, and the
gen-server reply envelope use the normal runtime paths. Only the service
callback is replaced by the closure.

`LiveVm::with_otp()` discovers an OTP installation from `DREAM_OTP_ROOT` or
`erl` on `PATH`, then runs that installation's compiler modules inside DREAM.
The DREAM repository selects its pinned OTP through `mise`; an external project
controls the installation it exposes. This path is convenient for a few lines
of protocol glue. It does not boot the OTP application controller or kernel
supervision tree.

Code compiled by the VM under test is not an independent reference.
Compatibility tests and larger modules should use committed `.beam` fixtures
produced by the selected reference OTP toolchain. When behavior must match C
BEAM, keep an oracle captured from that same toolchain and replay it through
`dreamvm_test::replay`.

The [interop testing example](../../examples/interop-testing/) demonstrates
both paths and includes the missing-toolchain diagnostic.

## Choose where the implementation runs

Native services have four useful shapes:

- `TypedGenServer` for callback-shaped state and typed calls, casts, and info
  messages;
- `ProcessSpec::async_task` for Tokio libraries and async I/O;
- `ProcessSpec::thread` for blocking libraries, FFI, and thread affinity; and
- `ProcessSpec::fiber` for short sequential receive loops on a DREAM scheduler
  thread.

Do not run an ordinary blocking function on a scheduler fiber. Fiber waits
cooperate with DREAM only through the fiber API; arbitrary blocking work holds
the scheduler thread. The [process homes guide](../reference/rust-sdk/process-homes.md) covers the
current contracts.

Rust state machines often use an enum and an exhaustive `match`, but that does
not make OTP behaviors obsolete. `gen_statem` also defines timeout, postpone,
state-enter, code-change, and system-message behavior. Keep orchestration in
BEAM code when those semantics already fit the service, and move only the work
that benefits from Rust.

## Assemble the application

`dreamvm build` can compile a locked Mix, rebar3, or Gleam project and link its
native Rust crates into one executable. Application modules, `.app` metadata,
dependencies, and `priv` resources are embedded together. The redistributed
binary does not require a system OTP, Elixir, or Gleam runtime for those
contents.

Assembly makes applications available on the code path; it does not start
them merely because they are bundled. Start them through the OTP application
controller using daemon configuration, `--start APP`, or application code.
See [Building a mixed application](../reference/rust-sdk/assembly.md) for the manifest and runtime
profiles.

Generated binaries route their embedded `erl`, `elixir`, `iex`, `mix`, `erlc`,
and `escript` entry points back through the same executable. This lets Mix
aliases and tasks spawn those language tools without a host installation.
External commands such as `git`, `make`, native compilers, and custom port
programs remain explicit application or build dependencies.

## Understand failures and upgrades

A normal Rust error stays a `Result` inside the service. A process exit is a
BEAM lifecycle event. Links, monitors, `trap_exit`, and supervisors retain
their usual protocol shapes.

With `panic = "unwind"`, supported native boundaries convert a Rust panic into
a process failure. Unsafe memory errors, aborting panics, out-of-memory
conditions, and faults in native libraries can still terminate the shared OS
process. Native crates linked into an executable are trusted application code,
not a sandbox.

Compiled-in Rust does not participate in BEAM hot code loading. Updating it
requires a new executable. BEAM modules in the application retain DREAM's
normal module-loading behavior, but arbitrary Rust or BEAM process stacks are
not transparently migrated between nodes.

DREAM does not load the general C NIF ABI or dynamic NIF shared libraries. A
high-level Rustler 0.37.4 crate that stays within DREAM's supported compatibility
subset can instead be linked into the application executable through the
Rustler shim, often without changing its Rust source. Unsupported Rustler
surfaces currently need a DREAM-native port. Raw C NIFs and designs built
around dynamic loading require a port or another process boundary.

The [ported-NIF example](../../examples/ported-nif/) keeps one Elixir wrapper
intact, runs its checked Rustler source subset through the shim, and compares a
hand-written DREAM implementation against the same corpus. Review [Known
limitations](../reference/known-limitations.md) before porting an application that
depends on native extensions, distribution, or deep runtime inspection.

[Writing native functions](../reference/rust-sdk/native-functions.md) shows both authoring doors,
including the `rustler_shim = true` manifest, supported Rustler subset, typed
DREAM-native alternative, and scheduler-cost rules.

## Continue from here

- [Testing Erlang and Rust together](../../examples/interop-testing/)
- [Erlang and Rust in one executable](../../examples/erlang-interop/)
- [Supervised counter](../../examples/supervised-counter/)
- [Write native functions or use the Rustler shim](../reference/rust-sdk/native-functions.md)
- [Messaging](../reference/rust-sdk/messaging.md)
- [Calling Erlang and Elixir from Rust](../reference/rust-sdk/imports.md)
- [Failures and cancellation](../reference/rust-sdk/lifecycle.md)
- [Building a mixed application](../reference/rust-sdk/assembly.md)
