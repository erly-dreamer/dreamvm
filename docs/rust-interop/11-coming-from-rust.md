# Coming from Rust

DREAM is useful when a Rust application needs the BEAM process model or needs
to run Erlang, Elixir, or Gleam code in the same executable. It is not a
replacement for Tokio's I/O ecosystem: DREAM uses Tokio for async Rust process
homes and adds pids, mailboxes, links, monitors, naming, and supervision.

## Decide whether DREAM fits

Stay with ordinary Rust tasks and channels when they already express the
application's ownership and failure policy. Adding a VM is unlikely to help a
service that neither runs BEAM code nor needs BEAM-compatible process
semantics.

DREAM becomes useful when the application needs one or more of these:

- Rust and BEAM code exchange the same terms and address the same processes.
- An Erlang or Elixir supervisor should own a Rust service.
- Links and monitors should propagate process failure across the language
  boundary.
- Rust should call BEAM modules without introducing a separate network
  service.
- Rust services need registered names, mailbox protocols, and restart policy
  that BEAM code can use later.

A DREAM process is not just a Tokio task with a channel. Its pid, mailbox,
links, monitors, registered name, and exit reason are VM state visible through
the same protocols on both sides.

## Run the smallest service

From the DREAM source tree, run the checked native-only example:

```console
cargo run --manifest-path examples/native-counter/Cargo.toml
```

It prints:

```text
count: 42
shutdown: Drained
```

The program defines a typed request and reply, starts an embedded process
runtime, calls the service through its VM-scoped handle, and checks that
shutdown drains cleanly:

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
    type Calls = Increment;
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
    let dream = Dream::start_blocking(DreamConfig::new())?;
    let name = Atom::known("counter");
    let counter = dream
        .node()
        .spawn_typed_gen_server_blocking(name, Counter { value: 0 })?;

    let count = counter.call_blocking(
        Increment { by: 42 },
        std::time::Duration::from_secs(2),
    )?;
    assert_eq!(count, Count { value: 42 });
    assert_eq!(dream.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

Use `Atom::known` for fixed names written in the program. For a name supplied
at runtime, use `dream.node().intern_atom(name)`. That constructor applies this
VM's atom quota and returns `AtomTableError` when the name cannot be admitted.
Inside a `#[bif]` body, use `env.intern_atom(name)`; capacity failures become
the BEAM `system_limit` exception.

The [complete example](../../examples/native-counter/src/main.rs) adds a
second request that reads the state. Its manifest enables only the
`native-processes` feature.

After [installing `dreamvm`](../install.md), generate a standalone project with
the same capability:

```console
dreamvm new --native sample-service
cd sample-service
cargo test
```

The generated test boots a live VM and makes a typed call. Its
`.dreamvm/source` directory carries the SDK sources until DREAM's crates are
published.

## Choose the dependency features

The default dependency includes the complete BEAM-capable SDK:

```toml
[dependencies]
dreamvm-native = { path = "../dreamvm/crates/dreamvm-native" }
```

Use the Rust-only process kernel when the application does not load or execute
BEAM code:

```toml
[dependencies]
dreamvm-native = {
  path = "../dreamvm/crates/dreamvm-native",
  default-features = false,
  features = ["native-processes"]
}
```

`native-processes` retains local pids, mailboxes, links, monitors,
supervision, embedding, and the async, thread, and fiber process homes. It
omits bytecode execution, BIF implementations, ETS, ports, distribution, and
code loading. The checked [process homes example](../../examples/process-homes/)
uses this configuration.

The default `beam` feature adds those BEAM facilities and includes
`native-processes`. If any dependency in the final Cargo graph enables `beam`,
Cargo feature unification produces the BEAM-capable build.

## Choose a process API

Choose a home per service. One application can use several:

| API | Execution home | Use it for |
| --- | --- | --- |
| `TypedGenServer` | Tokio task managed by the host runtime | Stateful callback-shaped services with typed calls, casts, and info messages |
| `ProcessSpec::async_task` | Tokio task | Receive loops that use async Rust libraries or I/O |
| `ProcessSpec::thread` | Dedicated, admission-controlled OS thread | Blocking libraries, FFI, or thread-affine work |
| `ProcessSpec::fiber` | Stackful coroutine on the DREAM scheduler thread | Short, sequential mailbox loops that benefit from blocking-looking control flow |

Set `DreamConfig::thread_ceiling` when using thread homes. A spawn beyond the
ceiling returns `SpawnProcessError::PoolSaturated`; DREAM does not silently
create another thread or queue the process.

Fibers have fixed stacks and cooperate with the scheduler only through their
`recv`, `call`, `send`, and sleep operations. An ordinary blocking call inside
a fiber blocks its scheduler thread. Use a thread home for blocking libraries
and an async home for async I/O.

The [native supervision example](../../examples/native-supervision/) shows a
Rust-authored supervisor restarting an async worker. The
[process homes example](../../examples/process-homes/) runs one protocol
through all three receive-loop homes and a Rust supervision tree.

## Keep process handles with their VM

`Dream` owns one running local VM. `Dream::node()` returns the cloneable `Node`
handle used by host threads and tasks. Spawn operations return a
`ProcessHandle` that remembers which VM created it.

Use the handle for calls and sends when possible. `handle.pid()` exposes the
ordinary BEAM pid for encoded protocols and diagnostics. Independent local VMs
can produce equal pid values, so a `Node` rejects a process handle from another
VM instead of routing by the colliding value. `Node::bind_pid` is an explicit
assertion that a raw pid belongs to that node; it is not a liveness check.

Do not call `Dream::*_blocking` or `Node::*_blocking` from a Tokio worker. The
async start, spawn, and stop methods can be awaited directly. See
[Embedding DREAM](14-embedding.md).

## Define protocols as ordinary BEAM terms

`Encode` and `Decode` convert Rust values to the terms BEAM callers already
use. There is no second transport format.

| Rust value | BEAM term |
| --- | --- |
| `Vec<T>` | Proper list |
| `Bytes` | Binary |
| `String` | UTF-8 binary |
| Tuple | Tuple |
| `HashMap` or `BTreeMap` | Map |
| Integer types and `BigInt` | Integer |
| Derived struct | Map by default, or a tuple with `#[term(tuple)]` |

`Vec<u8>` follows the generic list rule. Use `Bytes` when the protocol expects
a binary. Borrowed `&[u8]` and `&str` decodes remain tied to the source term;
use owned values across suspension or thread boundaries.

`#[reply(T)]` associates a request with its reply type. Typed receivers still
have open BEAM mailboxes. A term outside the declared protocol reaches the
service as `Delivery::Foreign`, and `handle_foreign` decides what to do with
it. See [Terms and codecs](02-terms-and-codec.md) and
[Messaging](04-messaging.md) for the supported shapes and destination rules.

## Test the boundary in a real VM

Add `dreamvm-test` as a development dependency. Choose `Vm` for a loaded module
and one completed MFA at a time. Choose `LiveVm` when registered processes,
mailboxes, or state must survive across operations.

`stub_server` is useful when the code under test expects another process that
speaks an application protocol. Using the `Increment` request defined above:

```rust
use dreamvm_test::{LiveVm, stub_server};

let vm = LiveVm::new();
let counter = stub_server::<Increment>(&vm, "counter", |request| Count {
    value: request.by,
})?;

assert_eq!(
    counter.call_blocking(
        Increment { by: 42 },
        std::time::Duration::from_secs(2),
    )?,
    Count { value: 42 }
);
# Ok::<(), Box<dyn std::error::Error>>(())
```

This is a registered DREAM process using the normal gen-server mailbox and
reply path. The closure only replaces the service callback. It can capture
mutable state when a test needs responses to depend on earlier calls. Start a
`LiveVm::with_otp()` or `LiveVm::with_elixir()` when inline BEAM code should
call the same stub through `gen_server:call` or `GenServer.call`.

```rust
let vm = LiveVm::with_otp()?;
let _counter = stub_server::<Increment>(&vm, "counter", |request| Count {
    value: request.by,
})?;

let result = vm.eval_erl(
    "gen_server:call(counter, {increment, 42}).",
    std::time::Duration::from_secs(2),
)?;
let count = Count::decode(TermRef::new(&result))?;
assert_eq!(count, Count { value: 42 });
# Ok::<(), Box<dyn std::error::Error>>(())
```

The `with_otp` and `with_elixir` constructors discover installed language
modules. They do not boot the application controller or supervision trees.
Use `LiveVm::with_otp_root(path)` when a test should use a toolchain-managed
OTP installation without consulting environment variables or `PATH`. For
Elixir, pass both pinned installations to
`LiveVm::with_elixir_roots(otp_root, elixir_root)`. The explicit constructors
do not run `erl` or `elixir` to discover paths. An already configured
`dreamvm_test::Vm` can also be handed to `LiveVm::start(vm)` without adding the
lower-level `dreamvm` crate to the test project.
Inline compilation is appropriate for short protocol modules, but it is not an
independent compatibility reference because the compiler runs inside DREAM.
Use committed `.beam` fixtures produced by the pinned OTP toolchain and
`dreamvm_test::replay` when the result must be compared with C BEAM.

The checked [interop testing example](../../examples/interop-testing/) shows
both workflows, including the missing-toolchain error.

## Add BEAM code deliberately

With the default `beam` feature, `DreamConfig::new()` starts with an empty code
path and no OTP application boot. Add an OTP-style filesystem code path for
development, or install an immutable `RuntimeBundle` when the executable
carries its runtime. OTP and Elixir bundle profiles start their base
applications. For a filesystem path or application payload, add
`DreamConfig::start_application("my_app")` when the application should be
running before `Dream::start` returns.

Continue with [Embedding DREAM](14-embedding.md) for host-owned VMs or
[Building a mixed application](07-assembly.md) for a redistributed executable.
The [supervised counter](../../examples/supervised-counter/) is the smallest
checked Mix application whose Elixir supervisor owns a Rust service.

## Plan for process failure

A Rust `Result` describes an operation inside a process. Process exits, links,
monitors, and supervisor restarts are lifecycle events in the VM.

DREAM catches unwinding panics at supported native boundaries and converts
them into a BEAM exception or process exit. The final binary must use
`panic = "unwind"`; `Dream::start` rejects an aborting panic strategy. Unsafe
memory errors, fatal signals, out-of-memory termination, and faults in linked
native libraries can still terminate the OS process.

Call `Dream::stop` for bounded graceful shutdown. Dropping a process handle
does not stop its process. Dropping `Dream` is an immediate teardown fallback,
not the application-master drain performed by `stop`.

Multiple local VMs isolate their VM state and lifecycle, but share an address
space, allocator, native code, and process-wide host facilities. They are not
security sandboxes or separate crash domains. See
[Failures and cancellation](05-lifecycle.md) and
[Known limitations](../known-limitations.md) before choosing an isolation or
upgrade strategy.
