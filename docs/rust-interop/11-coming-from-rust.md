# Coming from Rust

DREAM is useful when a Rust application needs BEAM processes and protocols, not
when it merely needs an async runtime. It lets Rust services use ordinary BEAM
pids, mailboxes, links, monitors, and supervision while staying in the same
executable as Erlang, Elixir, or Gleam code.

Tokio remains part of the picture. DREAM uses it for async process homes and
host-runtime work; it does not replace Tokio's I/O ecosystem. The choice is
whether the application benefits from the BEAM process model and language
boundary enough to add a VM.

## Decide whether DREAM fits

An ordinary Tokio service is usually the simpler choice when:

- all participants are Rust tasks and Rust channels already describe the
  required ownership;
- task failure is handled adequately by the application's existing
  `JoinHandle`, cancellation, and restart policy;
- no Erlang, Elixir, or Gleam code needs to call the service; or
- dependency count, compile time, and executable size matter more than BEAM
  compatibility.

DREAM becomes useful when the application needs one or more of these:

- Rust and BEAM code exchange the same terms and address the same pids;
- an Elixir or Erlang supervisor should restart a Rust service;
- links and monitors should carry failure without an application-specific
  sidecar protocol;
- Rust should call existing BEAM modules without a separate network service;
  or
- several services should share BEAM naming, mailboxes, and lifecycle while
  using the Rust libraries best suited to each service.

The rough correspondence is a task plus a channel plus lifecycle policy, but a
BEAM process is not a Tokio task wrapper. Its pid, mailbox, links, monitors,
registered name, and exit reason belong to the VM and are visible to both
languages.

## Run the smallest Rust-only example

DREAM's crates are not published to crates.io yet, so the supported evaluation
path starts from this source workspace. From the repository root, run:

```console
cargo run --manifest-path examples/native-counter/Cargo.toml
```

Expected output:

```text
count: 42
```

The example has one direct production dependency, `dreamvm-native`, and uses
only its public prelude. Its checked test runs the same path:

```console
cargo test --manifest-path examples/native-counter/Cargo.toml
```

The example defines a request and reply once, implements a typed service, then
starts and calls it:

```rust
use dreamvm_native::prelude::*;

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(Count)]
struct Increment {
    by: u64,
}

#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
#[term(tuple)]
struct Count {
    value: u64,
}

struct Counter {
    value: u64,
}

impl TypedGenServer for Counter {
    type Calls = calls![Increment];
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

impl HandleCall<Increment> for Counter {
    fn handle_call(&mut self, request: Increment) -> TypedCallReply<Count> {
        self.value += request.by;
        TypedCallReply::Reply(Count { value: self.value })
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dream = Dream::start(DreamConfig::new())?;
    let name = Atom::from_utf8(b"counter").expect("counter is a valid atom");
    let counter = dream
        .node()
        .spawn_typed_gen_server(name, Counter { value: 0 })?;

    let count = counter.call_blocking(Increment { by: 42 })?;
    assert_eq!(count, Count { value: 42 });
    let _ = dream.stop();
    Ok(())
}
```

See the [complete source](../../examples/native-counter/src/main.rs) for a
second request that reads the service state. The source is compiled and tested
by `just gate`.

The counter intentionally proves the smallest typed call, not a reason to add
a VM. For the smallest example where the process model does useful work, run:

```console
cargo run --manifest-path examples/native-supervision/Cargo.toml
```

The [native supervision example](../../examples/native-supervision/) lets one
async Rust worker fail after replying. A Rust-authored supervisor starts a new
worker, and the next typed call reaches it through the same registered name.
Tokio still executes the async body; DREAM supplies the mailbox identity,
failure reason, restart policy, restart intensity, and shutdown behavior.

## Know what the handles own

`Dream` owns one running local VM. By default it creates a Tokio runtime for
native services and asynchronous VM work. `DreamConfig::tokio_handle` lets an
async application lend its existing runtime instead.

`Dream::node()` returns the off-VM `Node` handle. Clone it into host threads or
tasks that need to spawn processes, send messages, make calls, or evaluate a
BEAM function. Spawns return a `ProcessHandle` scoped to the VM that created it.
Call or send through that handle when possible.

The canonical pid from `handle.pid()` is still the identity encoded on the
BEAM wire. The extra VM scope prevents a host mistake: two independent local
VMs may mint equal pid values, so passing a handle to the wrong VM is rejected
instead of silently misrouting it.

Do not call `Node::*_blocking` methods from a Tokio worker. Use the async
methods, or move blocking calls and `Dream::stop` to
`tokio::task::spawn_blocking`. See [Embedding DREAM](14-embedding.md) for
runtime ownership and multiple local VMs.

## Choose a Rust process home

Choose per service. A single application can use several homes.

| API | Runs on | Start here when |
| --- | --- | --- |
| `TypedGenServer` | Tokio host task | The service owns state and handles typed calls, casts, or info messages |
| `ProcessSpec::async_task` | Tokio task | The implementation already uses async Rust libraries or I/O |
| `ProcessSpec::thread` | Dedicated OS thread | A library blocks or requires thread affinity |
| `ProcessSpec::fiber` | VM scheduler coroutine | A sequential receive loop benefits from blocking-looking control flow |

Thread-home processes are admission controlled. Set
`DreamConfig::thread_ceiling`; a spawn beyond the ceiling returns
`SpawnProcessError::PoolSaturated` instead of creating an unbounded thread.

Fibers are experimental. They are pinned to one scheduler thread and use a
fixed stack. Their `recv`, `call`, `send`, and `sleep` methods cooperate with
the scheduler, but an ordinary blocking Rust call does not. Put blocking work
on a thread home and async work on an async home.

Run the checked [process-homes example](../../examples/process-homes/) to see
async, thread, and fiber processes use one typed protocol and one Rust-authored
supervision tree:

```console
cargo run --manifest-path examples/process-homes/Cargo.toml
cargo test --manifest-path examples/process-homes/Cargo.toml
```

The [process-home guide](01-tiers.md) covers stack, initialization, runtime,
and supervision details.

## Share protocols with BEAM code

`Encode` and `Decode` translate Rust values into ordinary BEAM terms. There is
no DREAM-specific bridge object or second wire format:

| Rust value | BEAM term |
| --- | --- |
| `Vec<T>` | proper list |
| `Bytes` | binary |
| `String` | UTF-8 binary |
| tuples | tuple |
| `HashMap` or `BTreeMap` | map |
| integer types and `BigInt` | integer |
| derived struct | map, or a tuple selected with `#[term(tuple)]` |
| derived enum | atom or tagged term selected by its variant shape |

`Vec<u8>` follows the generic list rule. Use `Bytes` when the BEAM protocol
expects a binary. Borrowed `&[u8]` and `&str` decodes avoid a payload copy while
their source term remains alive; use owned values across suspension or thread
boundaries.

A request type associates the message with its reply through `#[reply(T)]`.
The same encoded request can be sent by Rust, Erlang, Elixir, or Gleam. Typed
receivers still have open BEAM mailboxes: unexpected messages arrive as
`Delivery::Foreign`, and the service must choose whether to ignore, log, or
stop.

See [Terms and the codec](02-terms-and-codec.md) and
[Messaging](04-messaging.md) for the supported shapes, destinations, timeouts,
and reply rules.

## Understand the minimal configuration

`DreamConfig::new()` starts a local VM with no BEAM code path. It does not find
OTP from the host, start distribution, contact EPMD, or make modules such as
`lists`, `gen_server`, and `erl_eval` available. Native typed services,
async/thread/fiber processes, Rust-authored supervisors, links, and monitors do
work in this configuration.

This is a runtime-content choice, not yet a native-only compile mode. The
current `dreamvm-native` dependency still links the BEAM interpreter, loader,
code server, distribution, and BIF implementation graph even when the VM loads
no OTP modules. A minimal runtime therefore avoids an OTP or Elixir payload but
does not currently produce a minimal executable or dependency graph.

The planned `native-processes` Cargo capability that removes those BEAM engine
families is not implemented. The current boundary and acceptance requirements
are recorded in the
[native-process compile design](../design/native-process-capability-boundary.md)
and the [interop backlog](../process/backlog.md#1-the-interop-buildout). Do not
configure the unshipped feature from that design document.

When Rust needs BEAM modules, add an explicit filesystem code path or an
immutable runtime bundle. Making modules loadable does not by itself boot the
OTP application controller or start applications. Continue with
[Embedding DREAM](14-embedding.md) and [Assembly](07-assembly.md) for those
choices.

## Treat failure as part of the protocol

Rust `Result` describes a local operation. A process exit is a VM event with a
reason. Links propagate exits, monitors deliver `DOWN`, and supervisors decide
whether to restart a child.

DREAM catches unwinding panics at supported native boundaries and turns them
into a BEAM exception or process exit. The host binary must use
`panic = "unwind"`; `Dream::start` rejects `panic = "abort"`. Unsafe memory
errors, fatal signals, out-of-memory termination, and faults in native
libraries can still terminate the whole OS process.

Multiple embedded VMs isolate process tables, code paths, environments, and
shutdown. They still share an address space, allocator, native code, and
process-wide facilities. They are not security sandboxes or independent crash
domains.

Call `Dream::stop` for bounded graceful shutdown. Dropping a `ProcessHandle`
does not stop its process, and dropping `Dream` is an immediate teardown
fallback rather than the graceful application drain.

See [Failures, exits, and cancellation](05-lifecycle.md) before designing a
restart or cancellation policy.

## Evaluate the mixed-language path

After the Rust-only examples, the
[supervised counter](../../examples/supervised-counter/) is the smallest
mixed-language step. An Elixir supervisor starts a Rust typed service through
an ordinary child specification, calls it with `GenServer.call/2`, observes a
crash, and restarts it.

Use that example to decide whether a shared process model removes real
application plumbing. If the application would still keep Rust and BEAM behind
an HTTP or RPC boundary for deployment or security reasons, an ordinary Rust
service may remain the clearer architecture.

Before choosing a hot-path boundary, read
[Performance at the Rust and BEAM boundary](15-performance.md) and measure the
application's actual request shapes and concurrency.
