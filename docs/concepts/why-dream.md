# Why DREAM

DREAM (Daniel's Rusty Erlang Abstract Machine) is a BEAM virtual machine
written in Rust. It runs Erlang, Elixir, and Gleam applications and brings the
BEAM process model (pids, mailboxes, links, monitors, and supervision) directly
to Rust.

## The problems DREAM solves

Four real-world scenarios motivate DREAM's design:

1. **A Rust service needs structured fault recovery, not ad-hoc channel wiring.**
   In ordinary async Rust, long-lived stateful workers are assembled manually
   from Tokio tasks, channels, shutdown tokens, and retry loops. When one task
   panics or leaks state, recovery has to be coded by hand. DREAM gives Rust
   code lightweight isolated processes, typed request/reply protocols, links,
   monitors, and OTP-style supervision trees while keeping Tokio for I/O.
2. **An Elixir, Erlang, or Gleam team wants Rust speed without leaving the
   process model.** Traditional NIFs share the VM's thread and crash the entire
   node on a fault, while ports and sidecars add serialization hops and separate
   deployment plumbing. DREAM lets Rust services run as real BEAM processes with
   pids and mailboxes, and compiles Rust functions and supported Rustler NIFs
   statically into the same binary.
3. **An application manages millions of keyed stateful entities.** Financial
   accounts, device twins, workflows, and user sessions need single-writer
   isolation without manual lock tables or registry races. DREAM's virtual
   actors (grains) wake lazily on first message, persist and replay side effects
   deterministically after crashes, and passivate when idle.
4. **A Rust host needs to run user-supplied business rules safely.** Embedding
   an entire language runtime just to run small pricing formulas or transforms
   is heavy and risky. DREAM's `ScriptSandbox` evaluates compiled Erlang or
   Elixir modules synchronously on the calling thread under strict capability
   allowlists plus hard CPU, memory, and atom caps.

## Choose only the profile you need

DREAM exposes four additive Cargo profiles on the `dreamvm` crate so your
binary includes only the runtime layers it uses:

- **`actors`** for local supervised Rust processes, typed services, links,
  monitors, and Tokio async/thread homes (add `fiber` for coroutine fibers, or
  `grains` for durable virtual actors).
- **`actors, cluster`** to connect pure-Rust actor nodes over Erlang
  distribution.
- **`beam-core`** for synchronous, Tokio-free BEAM execution and script
  sandboxing.
- **`full` (default)** for the complete OTP 29 and Elixir runtime, JIT and AOT
  compilation, clustering, grains, Rustler compatibility, and live reload.

## What DREAM provides today

| Need | DREAM path |
| --- | --- |
| Give Rust services pids, mailboxes, and restart policies | `actors` profile with `TypedGenServer`, async, thread, and optional `fiber` homes |
| Model keyed stateful entities that survive crashes | Durable virtual actors (`dreamvm::grain` and `:dreamvm_grain`) with lazy wake, idle passivation, and crash replay |
| Evaluate untrusted BEAM rules synchronously | `ScriptSandbox` (`beam-core`) with strict capability allowlists and CPU, memory, atom, and I/O limits |
| Call Erlang, Elixir, or Gleam from Rust | Embedded VM with typed imports, dynamic eval, and same-pid calls ([Calling BEAM](../../examples/calling-beam/)) |
| Run existing Erlang or Elixir applications | Tiered Cranelift JIT by default, plus ahead-of-time native binaries with `dreamvm build` |
| Start supervised Rust services and NIFs from BEAM | Compiled service factories, statically linked `#[bif]` functions, and the Rustler compatibility shim |
| Run Phoenix and LiveView | BEAM-only Phoenix applications and typed Rust LiveViews ([Tokenboard](../../examples/tokenboard/)) |
| Reproduce multi-node concurrency bugs | Single-threaded deterministic cluster simulation (`dreamvm test --sim`), time-travel debugging (`dreamvm debug dap`), and incident export |
| Iterate quickly across Rust and BEAM together | `dreamvm dev` live reload with layout-checked native state survival |

## When another approach is simpler

DREAM is not the right fit for every project. Consider a simpler tool first
when:

- **Plain Tokio tasks and channels already fit your Rust app.** If your
  application only needs async I/O, request-scoped tasks, and ordinary `Result`
  error propagation without supervision trees, remote mailboxes, or BEAM
  interop, standard Tokio has less surface area and fewer concepts to learn.
- **You run a pure Erlang or Elixir app with no Rust interop and depend on
  arbitrary third-party C NIF `.so` libraries.** Stock Erlang/OTP is mature,
  widely packaged, and loads dynamic C shared libraries natively. DREAM does not
  load arbitrary C NIF `.so` files.
- **You need kernel-enforced isolation against hostile native code.** DREAM's
  in-process `ScriptSandbox` and `SandboxedIsolate` bound accidental authority,
  CPU fuel, memory, and I/O for BEAM bytecode, not hostile native machine code
  or OS-level exploits. Run untrusted native workloads in separate OS processes,
  containers, or microVMs.

## Compatibility and status

DREAM is pre-1.0. BEAM-observable behavior is tested continuously against the
OTP release pinned in `mise.toml`; a divergence on the same bytecode and input
is a bug unless documented as an additive extension. Read
[What works today](../reference/what-works.md) and
[Known limitations](../reference/known-limitations.md) before adopting DREAM in
a real deployment.

## Try it

Supervised Rust processes across async, thread, and fiber homes:

```console
cargo run --manifest-path examples/process-homes/Cargo.toml
```

Rust calling Erlang and Elixir:

```console
cargo test --manifest-path examples/calling-beam/Cargo.toml
```

Synchronous script sandboxing:

```console
cargo test --manifest-path examples/script-sandbox/Cargo.toml
```

Durable virtual actors with crash replay and reminders:

```console
cargo test --manifest-path examples/durable-grains/Cargo.toml
```

The [guides](../guides/README.md) cover source setup, the Rust process model,
BEAM execution, testing, assembly, and operations.
