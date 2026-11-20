# Call Erlang and Elixir functions from Rust

This example is a Rust program that calls into BEAM code and gets values back.
It walks through four things in order:

1. calling library functions that already exist in the runtime;
2. calling a module of your own through a typed import, so the call site has an
   ordinary Rust signature;
3. making that same call from each of the three Rust process homes, then
   using `AsyncCtx::call` and a service that forwards a request with a
   deferred reply;
4. seeing what each kind of failure looks like as a typed Rust value.

The `Enum.join/2` call combines a Rust list and a string separator. Arguments
of different Rust types are each encoded to an `OwnedTerm` first, so one
`eval_blocking` call can carry both, and the reply decodes straight into a
`String`.

[Embedded rules](../embedded-rules/) also shows BEAM code calling a linked
Rust function while Async and Thread callers keep their original pid, mailbox
and dictionary. Most real applications do both; it and
[embedded Elixir](../embedded-elixir/) show the round trip.

The process-owned service call uses the caller's pid and mailbox with a
monitor-alias request. The retained service forwards the same request without
blocking its mailbox: it takes the caller's reply handle, returns
`TypedCallReply::NoReply`, and answers through `Node::reply` once the counter
has replied. This is OTP's `gen_server` idiom of returning `{noreply, State}`
and answering later with `gen_server:reply/2`. Both operations use the same
request contract. Their timeouts
start after registry resolution and cover admission, send, and reply waiting.
Timeout or dropping an admitted wait cleans up the request while keeping the
caller alive; the target service continues accepted work. Thread bodies use
the same context method without `.await`.

The same example returns an open BEAM value beside a Rust `Resource` in a
typed service reply. The value is a large map with binary payloads and an
anonymous fun. The reply keeps it as `OwnedTerm`, sends that owner back to
`maps:size/1`, extracts the fun, and invokes it through `erlang:apply/2`
without projecting the map's children into Rust types.

## Run it

OTP and Elixir come from filesystem roots, so there is no build step of its
own. From the repository root:

```console
mise install
DREAM_OTP_ROOT="$(mise where erlang)" \
DREAM_ELIXIR_ROOT="$(mise where elixir)" \
cargo run --manifest-path examples/calling-beam/Cargo.toml
```

Expected output:

```text
1. call code you did not write
   erlang:is_atom(native_target) = true
   lists:seq(1, 5) = [1, 2, 3, 4, 5]
   Elixir.String.upcase("dream") = "DREAM"
   Elixir.Enum.join([1,2,3], "-") = "1-2-3"
42
   Elixir.IO.inspect(42) wrote the line above and returned 42
2. call a module you compiled into this VM
   Orders.total(1000, 150) = Total { cents: 850 }
3. the same import from three process homes
   host thread      = Total { cents: 850 }
   async process    = Total { cents: 850 }
   scheduler fiber  = Total { cents: 850 }
   Node::eval_mfa   = Total { cents: 850 }
   process service call = 42, same pid = true
   deferred service reply = 42
   nested retained reply = session 7, opaque map size 41, retained fun = true
4. what failure looks like
   raised     -> ImportError::Raised(error)
   timed out  -> EvalError::Timeout
   bad name   -> EvalError::InvalidModuleName
   the Rust program is still running
shutdown: Drained
```

The bare `42` is Elixir writing to this program's stdout. `IO.inspect/1` writes
through its group leader, which is the host process's stdout, and returns its
argument, so a BEAM function's side effects are as real as its return value.

The same walkthrough is an automated test that checks the output above exactly:

```console
mise exec -- cargo test --manifest-path examples/calling-beam/Cargo.toml
```

The isolated calls and typed service request take explicit deadlines, sized
for a release build on an idle machine. Section 2 runs the Elixir compiler inside the VM, so an unoptimized
build makes it seconds of work rather than milliseconds; the example already
scales its deadlines for a debug build. If you are sharing a machine with other
heavy jobs, buy more headroom without editing anything:

```console
DREAM_EXAMPLE_TIMEOUT_SCALE=10 \
mise exec -- cargo run --manifest-path examples/calling-beam/Cargo.toml
```

The package has one dependency, `dreamvm-native`, with its default `beam`
feature. Nothing else is needed to call BEAM code from Rust.

## What to read

Read [`src/main.rs`](src/main.rs) top to bottom; it is one file, and each
section is a function named after what it teaches.

Two details are worth pausing on:

- `VmConfig::new()` starts with an **empty BEAM code path**. It can execute
  bytecode but has no modules to execute. `library_dir` is what makes `lists`,
  `Elixir.String`, and the rest reachable. A distributable binary swaps the
  filesystem roots for `RuntimeBundle::elixir` or is assembled with
  `dreamvm build`; the call sites do not change.
- Plain typed imports and eval run in a temporary BEAM process. Their raises
  arrive as Rust errors and their deadlines cancel that helper. The
  `AsyncCtx::call` service request uses its original Rust process and a
  cancellable alias-backed request. Use explicit `ctx.apply` when ordinary
  `gen_server:call/3` exception behavior is required.

Section 2 compiles its Elixir module at runtime with `Code.compile_string/1`
only so this example stays self-contained. A real application ships
already-compiled `.beam` files and skips that step.

## Built-in targets

`Node::eval`, `Fiber::eval`, and typed imports can directly target functions
implemented by the VM, including most of the `erlang` module. They use the
same precedence as a call from BEAM code, so a registered native built-in such
as `erlang:atom_to_list/1` wins over the `nif_error` stub in `erlang.beam`.

## Next

- [Calling BEAM from Rust](../../docs/guides/calling-beam-from-rust.md) is the
  guide this example belongs to.
- [Calling Rust from BEAM](../../docs/guides/calling-rust-from-beam.md) covers
  the other direction.
- [Calling BEAM functions from Rust](../../docs/reference/rust-sdk/imports.md) is
  the complete API reference for imports, eval, and their error contracts.
