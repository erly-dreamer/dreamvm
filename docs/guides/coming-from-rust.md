# Coming from Rust

DREAM adds BEAM-compatible processes to a Rust application: pids, mailboxes,
links, monitors, registered names, exit reasons, and supervision. It also lets
those processes run Erlang, Elixir, or Gleam modules in the same VM.

DREAM uses Tokio for async Rust work. It does not replace Tokio's I/O
ecosystem. Use ordinary tasks and channels when they already express the
application's ownership and failure policy.

## Run the smallest service

From the DREAM source tree:

```console
cargo run --manifest-path examples/native-counter/Cargo.toml
```

The program prints:

```text
count: 50
shutdown: Drained
```

It needs no Erlang or Elixir installation. The example starts a native-only VM,
spawns a typed counter, calls it through a VM-scoped handle, and performs a
bounded graceful shutdown.

The service follows this shape:

```rust
use dreamvm::prelude::*;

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

struct Counter {
    value: u64,
}

impl TypedGenServer for Counter {
    type Calls = Increment;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Increment> for Counter {
    fn handle_call(
        &mut self,
        request: Increment,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Count, Self> {
        self.value += request.by;
        TypedCallReply::Reply(Count { value: self.value })
    }
}
```

The host starts the VM and service:

```rust
# use dreamvm::prelude::*;
# #[derive(Clone, Decode, Encode, Request)]
# #[term(tuple)]
# #[reply(Count)]
# struct Increment { by: u64 }
# #[derive(Clone, Decode, Encode)]
# #[term(tuple)]
# struct Count { value: u64 }
# struct Counter { value: u64 }
# impl TypedGenServer for Counter {
#     type Calls = Increment;
#     type Cast = NoMessage;
#     type Info = NoMessage;
# }
# impl HandleCall<Increment> for Counter {
#     fn handle_call(&mut self, request: Increment, _: &mut ServiceContext<'_>) -> TypedCallReply<Count, Self> {
#         self.value += request.by;
#         TypedCallReply::Reply(Count { value: self.value })
#     }
# }
let vm = Vm::start_blocking(VmConfig::new())?;
let counter = vm
    .node()
    .spawn_service_blocking(ServiceSpec::typed(|| Counter { value: 0 }))?;

let count = counter.call_blocking(
    Increment { by: 42 },
    std::time::Duration::from_secs(2),
)?;
assert_eq!(count.value, 42);
assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# Ok::<(), Box<dyn std::error::Error>>(())
```

Most Rust code addresses the service through the returned handle. When BEAM
code needs a registered name, add `.registered(atom("counter"))` (an atom is an
interned name, like a symbol) to the `ServiceSpec`. If the service value is
already constructed and cannot be rebuilt, pass it directly to
`spawn_service_once_blocking` (or `spawn_named_service_once_blocking`). `atom` accepts a fixed `&'static str`; for a
name supplied at runtime, use
`vm.node().intern_atom(name)`. That method applies this VM's atom quota and
returns `AtomInternError`. `VmStopped` means a retained node no longer has a
running VM; `NameTooLong` and `TableFull { limit }` report a name over 255
characters and a full atom table.

When a short Rust operation should be callable directly from BEAM, follow
[Writing native functions](../reference/rust-sdk/native-functions.md). It introduces the
`dreamvm` BIF surface, typed resources, reductions, and the alternative
Rustler compatibility path.

The [complete native-counter example](../../examples/native-counter/) splits
the counter protocol (`src/counter.rs`) from VM startup (`src/main.rs`), and
adds a second request, a typed cast, and an automated test.

After [installing `dreamvm`](install.md), create a standalone Rust project:

```console
dreamvm new --native sample-service
cd sample-service
cargo test
```

The generated test boots a live VM and makes a typed call. Until DREAM's crates
are published, `.dreamvm/source` contains the SDK sources that match the
generator.

## Know the pieces

The host-facing API has four main pieces:

- `Vm` owns one running VM, its runtime resources, and its shutdown.
- `VmConfig` chooses Tokio ownership, scheduler count, thread-home admission,
  process and atom limits, and shutdown policy. BEAM-capable builds also
  configure code paths, runtime contents, and command-line flags there. By
  default a VM starts two scheduler threads; `schedulers(n)` changes the total,
  and `SchedulerTopology::with_online(total, online)` reserves `total` workers
  while starting with `online` active (see
  [VM tuning](../reference/operations/vm-tuning.md)).
- `Node` is the cloneable handle host tasks and threads use to spawn, call,
  send, and evaluate within the VM.
- `ProcessHandle` identifies a process together with the VM that created it.
  Its `pid()` is the BEAM pid to put in protocols and diagnostics.

One OS process may host several `Vm` instances. Their process tables,
registered names, code state, and lifecycle are separate. They still share the
address space, allocator, native code, and process-wide host facilities, so
they are not security sandboxes or independent crash domains.

Independent VMs can produce equal pid values. Prefer a `ProcessHandle` for
host-side calls and sends because it keeps the VM association. Use
`Node::try_assume_pid_scope` when a protocol gives you a pid that should be
routed through that node. It does not check liveness; a pid of another node or
another incarnation of this one returns `PidScopeError::NotLocal`.

Use `atom("name")` for fixed names written in the program. For a name
chosen at runtime, call `node.intern_atom(name)` so it is admitted through that
VM's atom quota.

## Choose a compilation profile

Start with the default `full` profile when the application runs Erlang, Elixir,
or Gleam modules alongside Rust:

```toml
[dependencies]
dreamvm = { path = "../dreamvm/crates/dreamvm" }
```

When your application uses only Rust processes, select the `actors` profile
(add `fiber` if you also use `ProcessSpec::fiber`, `cluster` for multi-node
Erlang distribution, or `grains` for durable virtual actors):

```toml
[dependencies]
dreamvm = { path = "../dreamvm/crates/dreamvm", default-features = false, features = ["actors"] }
```

The four profiles on `dreamvm` are additive:

- `actors`: local pids, mailboxes, links, monitors, registered names,
  supervision, and Tokio async and OS-thread process homes (add `fiber` for
  coroutine fibers). `actors` does not include bytecode execution, ETS, ports,
  or code loading; choose `beam-core` or `full` for those.
- `actors, cluster`: adds multi-node Erlang distribution over TCP (`tls` and
  `quic` opt-in).
- `beam-core`: synchronous, Tokio-free BEAM bytecode execution and
  `ScriptSandbox`.
- `full` (default): includes `actors`, `fiber`, `cluster`, `grains`, full OTP
  29 and Elixir execution, Cranelift JIT/AOT, mTLS, and Rustler compatibility.

If any dependency in your Cargo graph enables `full`, normal Cargo feature
unification produces a full BEAM-capable build.

This Cargo choice and the VM's runtime contents are separate:

- the feature says what the binary is capable of running;
- `VmConfig` says what this VM actually loads.

`VmConfig::new()` begins with an empty BEAM code path even in a
BEAM-capable build. Add a `RuntimeBundle` or filesystem library directories
when the VM should load Erlang, Elixir, Gleam, or application modules.

## Choose a process API

A *process home* is the execution context for a native process. Every home
still produces a process with a pid, mailbox, links, monitors, name, exit
reason, and supervision behavior.

| Start with | Execution home | Good fit |
| --- | --- | --- |
| `TypedGenServer` | Tokio task managed by DREAM | Stateful callback-shaped services with typed calls, casts, and info messages |
| `ProcessSpec::async_task` | Tokio task | Receive loops using async libraries or I/O |
| `ProcessSpec::thread` | Dedicated, admission-controlled OS thread | Blocking libraries, FFI, or thread-affine work |
| `ProcessSpec::fiber` | Coroutine stack on a DREAM scheduler thread | Short sequential receive loops using cooperative VM operations |

`TypedGenServer` is the easiest default for a stateful service. Use
`ProcessSpec` when the body reads more naturally as a receive loop.

Set `VmConfig::thread_ceiling` before using thread homes. A spawn beyond the
ceiling returns `SpawnError::ThreadPoolSaturated { ceiling }` instead of
queuing work or creating an unbounded thread.

Fibers cooperate only through `Fiber` operations such as `recv`, `send`,
`call`, and `sleep`. An ordinary blocking call inside a fiber blocks its
scheduler thread. Use a thread process for blocking libraries and an async
process for async I/O.

[Choose where native Rust runs](../reference/rust-sdk/process-homes.md) gives the detailed contracts and
links to the process-home examples.

## Define protocols as BEAM terms

`Encode` and `Decode` convert Rust values to the terms BEAM callers already
use. There is no second transport format.

| Rust value | BEAM term |
| --- | --- |
| `Vec<T>` | Proper list |
| `Vec<u8>` | Proper list of byte integers |
| `Bytes` | Binary |
| `String` | UTF-8 binary |
| Tuple | Tuple |
| `HashMap` | Map |
| Fixed-width integer types | Integer |
| `BigInt` (encoding only) | Integer |
| Derived struct | Map by default, or a tuple with `#[term(tuple)]` |

`Vec<u8>` follows the generic list rule. Use `Bytes` when the protocol expects
a binary. A derived field with an intentional byte list can declare
`#[term(byte_list)]`. The codec accepts owned Rust values as sources
and returns owned decoded values; an arbitrary BEAM result remains an
`OwnedTerm` until the caller chooses how to inspect or decode it.

`#[reply(T)]` associates a request with its reply type. Typed receivers still
have open mailboxes. A `TypedGenServer` stops with `{bad_call, Request}` on an
unknown call and drops unknown casts and info by default; override the matching
foreign callback when the service needs another policy. A `ProcessSpec`
receive loop gets terms outside its protocol as `Delivery::Foreign`.

See [Terms and codecs](../reference/rust-sdk/terms-and-codec.md) for supported shapes and
[Messaging](../reference/rust-sdk/messaging.md) for destinations, calls, replies, and mailbox
behavior.

## Use async and blocking APIs in the right place

`Vm::start`, `Node::spawn_*`, calls, sends, and `Vm::stop` have async
forms for Tokio tasks. Their `*_blocking` twins run directly on ordinary OS
threads and in `tokio::task::spawn_blocking`. A direct multi-thread Tokio call
hands its worker off, but the rest of that task remains paused, so prefer the
async form. A direct current-thread-runtime call panics. DREAM scheduler slots
and fibers must use their scheduler-aware operations instead.

By default DREAM owns a Tokio runtime for typed services and async process
homes. An async application can lend its existing runtime:

```rust
# use dreamvm::prelude::*;
# #[tokio::main]
# async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
let vm = Vm::start(
    VmConfig::new().tokio_handle(tokio::runtime::Handle::current()),
)
.await?;
# assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
# Ok(())
# }
```

The application must keep a lent runtime alive until every VM using it has
stopped. Stopping DREAM does not stop the borrowed runtime. The
[Tokio host](../../examples/tokio-host/) shows startup, a typed call, and
graceful async shutdown.

## Test the boundary in a live VM

Add `dreamvm-test` as a development dependency. `LiveVm` keeps registered
processes and mailbox state alive across operations. `stub_server` replaces a
service callback while retaining the normal process, registration, gen-call,
and reply paths. [Test from Rust](testing-from-rust.md) shows a stub service
with its complete setup.

Use `LiveVm::with_otp()` or `LiveVm::with_elixir()` when inline BEAM code
should call the same service. Explicit `*_root` constructors let a test select
toolchain-managed installations without discovering them from `PATH`.

Inline compilation is convenient for protocol tests, but code compiled inside
DREAM is not an independent compatibility reference. When behavior must match
C BEAM, use committed `.beam` fixtures built by the pinned OTP toolchain and
replay an oracle captured from that same toolchain.

The [interop testing](../../examples/interop-testing/) example shows
both paths and the missing-toolchain diagnostic.

## Add BEAM code deliberately

With the default `full` profile (or `beam-core`), choose how the VM receives
its modules:

- add filesystem library directories for development;
- install an immutable `RuntimeBundle` for an embedded application; or
- use `dreamvm build` to assemble Rust crates and locked Mix, rebar3, or Gleam
  projects into a redistributed executable.

Making an application available on the code path does not necessarily start
it. Configure application startup when the service should be running before
`Vm::start` returns.

Start with [Embedded rules](../../examples/embedded-rules/) for a Rust-owned
Erlang application or [Embedded Elixir](../../examples/embedded-elixir/) for a
host-owned Elixir VM. BEAM callers can start runtime-installed compiled Rust
service factories; see [Use Erlang and Rust](erlang-with-rust.md). The
[embedding guide](../reference/rust-sdk/embedding.md) and [assembly guide](../reference/rust-sdk/assembly.md) cover
the configuration choices.

## Plan for failure and shutdown

A Rust `Result` describes an operation inside a process. Process exits, links,
monitors, and supervisor restarts are VM lifecycle events.

Dropping a `ProcessHandle` does not stop its process. A process normally stops
by returning from its body, returning a stop action, receiving an application
stop message, following a link, or participating in VM shutdown.

Await `ProcessHandle::wait` when host code needs the exact exit reason. It is a
BEAM monitor wait rather than Rust join ownership: an already-gone process
returns `noproc`, and dropping the wait future removes the monitor without
stopping the target.

Call `Vm::stop` for bounded graceful shutdown; dropping `Vm` performs immediate
teardown instead. When an async future is dropped before completing, the
effect depends on what owns the call:

| Operation dropped | What happens to the caller | What happens to the target |
| --- | --- | --- |
| Host-side `Node::call` | Reply wait is removed cleanly | Target keeps running accepted work |
| Process-side `AsyncCtx::call` | Request monitor and alias are cleaned up; caller stays alive | Target keeps running accepted work |
| Dispatched `apply` or `#[import(process)]` | Cancels the calling process | In-flight BEAM work ends with the calling process |

Use caught BEAM calls (`apply_caught`) when the caller should handle a BEAM
exception and continue instead of exiting.

DREAM catches unwinding panics at supported native boundaries and converts
them into a BEAM exception or process exit. The final binary must use
`panic = "unwind"`. Unsafe memory errors, fatal signals, out-of-memory
termination, and faults in linked native libraries can still terminate the OS
process.

See [Failures and cancellation](../reference/rust-sdk/lifecycle.md) and
[Known limitations](../reference/known-limitations.md) before choosing an isolation or
upgrade strategy.

## Continue from here

- [Choose where native Rust runs](../reference/rust-sdk/process-homes.md)
- [Rust process recipes](../guides/cookbook.md)
- [Embedding DREAM](../reference/rust-sdk/embedding.md)
- [Building a mixed application](../reference/rust-sdk/assembly.md)
- [Calling BEAM from Rust](../reference/rust-sdk/imports.md)
- [Writing native functions](../reference/rust-sdk/native-functions.md)
- [Performance at the boundary](../reference/rust-sdk/performance.md)
