# Coming from Rust

DREAM lets Rust code join the BEAM process model without becoming a C NIF or a
separate sidecar. Rust processes have ordinary pids and mailboxes. Erlang and
Elixir code can link, monitor, supervise, and call them with the protocols they
already use.

Start with the [native counter example](../../examples/native-counter/). It is
a complete external-shaped Rust application with one production dependency:
`dreamvm-native`.

## The basic model

A BEAM process is a small sequential program with an identity and a mailbox.
It handles one message at a time. Other processes communicate by sending terms,
and links or monitors report when a process exits.

The closest Rust comparison is a task plus a channel, but the pid and failure
relationships are part of the runtime rather than conventions added by each
application. A supervisor can restart a Rust process in the same way it
restarts an Erlang or Elixir process.

From a Rust application, [`Dream`](14-embedding.md) owns a running VM and
[`Node`](04-messaging.md) is the off-VM handle used to spawn processes,
evaluate BEAM functions, and route messages. Spawn operations return a
`ProcessHandle` scoped to that VM:

```rust
let dream = Dream::start(DreamConfig::new())?;
let counter = dream
    .node()
    .spawn_typed_gen_server(name, Counter { value: 0 })?;

let count: Count = counter.call_blocking(Increment { by: 1 })?;
dream.stop();
```

The handle can expose its canonical BEAM pid for encoding and diagnostics, but
host-side routing stays attached to the VM that created it. This matters when a
process hosts more than one local VM: their canonical local pid values may be
equal.

## Choose where the Rust process runs

DREAM offers several process homes because Rust libraries have different
execution needs. Choose per service, not per application.

| Home | API | Good fit | Important tradeoff |
| --- | --- | --- | --- |
| Typed service | `spawn_typed_gen_server` | Request/reply services supervised from Rust or Elixir | Callback-shaped service API |
| Async task | `ProcessSpec::async_task` | Tokio-native I/O and async libraries | Async coloring and off-scheduler message hops |
| OS thread | `ProcessSpec::thread` | Blocking libraries, FFI, or thread-affine state | A real thread per process; admission is bounded |
| Scheduler fiber | `ProcessSpec::fiber` | Sequential code that needs blocking-looking mailbox operations | Experimental surface; pinned to one scheduler |

The [process homes guide](01-tiers.md) describes the detailed contracts.

Do not block a scheduler thread. Blocking system calls and libraries belong on
the thread home. Async libraries belong on the async home. A fiber may wait
through its provided suspension operations, which park the fiber while the
scheduler runs other work.

## Terms and Rust types

`Encode` and `Decode` translate ordinary Rust values to ordinary BEAM terms.
There is no second wire protocol.

| Rust | BEAM term |
| --- | --- |
| `Vec<T>` | list |
| `Bytes` or borrowed byte slice | binary |
| `String` or `&str` | UTF-8 binary |
| tuples | tuples |
| `HashMap` / `BTreeMap` | map |
| integer types and `BigInt` | integer |
| derived structs | map or tuple, as selected by `#[term(...)]` |
| derived enums | tagged or untagged shapes, as selected by `#[term(...)]` |

`Vec<u8>` follows the generic `Vec<T>` rule and encodes as a list of integers.
Use `Bytes` for binary data. See [terms and codecs](02-terms-and-codec.md) for
derive attributes, borrowed decoding, and ownership across a suspend point.

## Requests, messages, and the open mailbox

A request type names its reply:

```rust
#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(Count)]
struct Increment {
    by: u64,
}
```

The same encoded request can be sent by Rust, Erlang, or Elixir. A typed Rust
receiver still has an open BEAM mailbox, so it must account for terms outside
its typed protocol. `Delivery::Foreign` preserves an unexpected term instead
of pretending the mailbox is closed to other senders.

Sending to a dead pid normally succeeds, matching BEAM semantics. Use a monitor
when the application needs a liveness result. Calls add a reply capability and
a timeout; they are not a stronger form of process identity.

Avoid synchronous call cycles. A process waiting for a reply is not handling
new mailbox messages, so A calling B while B calls A can deadlock just as it can
with ordinary `gen_server` code. Split the work or defer the reply when a
protocol can be re-entrant.

## Failure and shutdown

Rust `Result` remains useful for local, recoverable errors. A process exit is a
separate runtime event: links propagate exits, monitors deliver `DOWN`, and a
supervisor may restart the process.

Panics at supported native boundaries are caught and converted into process
failure when the binary uses `panic = "unwind"`. Unsafe code, aborting panics,
out-of-memory conditions, and faults in native libraries still share the host
process failure domain. Multiple embedded VMs provide state and lifecycle
isolation, not a security sandbox.

`Dream::stop` performs bounded VM shutdown and joins its scheduler. Dropping a
process handle does not stop the process; process lifetime remains a VM concern.

## When BEAM code is the simpler choice

Rust is a good fit for existing Rust libraries, CPU-heavy work, strict typed
state machines, and code that benefits from Rust's ownership model. Erlang or
Elixir is often simpler for supervision trees, frequently reloaded business
logic, interactive operations, and orchestration built around OTP behaviors.

Crossing the boundary has a real cost, so keep tight data-plane loops on one
side when measurements say the hop matters. Use process boundaries where they
improve ownership, failure handling, or concurrency rather than scattering
them through a hot loop.

## Continue from here

- [Embedding DREAM](14-embedding.md)
- [Process homes](01-tiers.md)
- [Messaging](04-messaging.md)
- [Terms and codecs](02-terms-and-codec.md)
- [Calling Erlang and Elixir from Rust](06-imports.md)
- [Assembly](07-assembly.md)
