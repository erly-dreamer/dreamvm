# Sandboxed tenant promotion rules

## The Everyday Problem

A multi-tenant store lets each customer write their own checkout discounts.
The Rust checkout service has to run those rules on every request, quickly and
on the request's own thread, without adding an async runtime or a sidecar
process. It also has to make sure that one tenant's rule cannot run shell
commands, read host files, allocate enough memory to hurt other tenants, or
loop forever and tie up a worker thread.

This example compiles tenant rules written in Erlang, loads them into a
`ScriptSandbox`, and calls them from plain synchronous Rust. Each call has a
work budget and the sandbox has a memory quota. Blocked calls and exhausted
budgets come back as typed errors. A refused memory allocation also writes a
record to an audit log; blocked shell and process calls do not.

## New Concepts in Plain English

- **`ScriptSandbox`.** A small BEAM interpreter that runs inside your Rust
  program and executes one function call at a time on the calling thread.
  `eval_call` encodes Rust arguments as BEAM terms, runs the function, and
  decodes the result into a Rust type. Erlang readers can think of it as
  `apply(Module, Function, Args)` with no scheduler and no other processes.
- **Pure script surface.** `SandboxSurface::PureScript` makes only pure
  functions visible: lists, maps, binaries, and math. A rule that calls
  `os:cmd/1` fails with `error:undef`, exactly as if the module were missing.
- **Reduction budget.** A reduction is one unit of BEAM work, roughly a
  function call. Every `eval_call` takes a budget; when it runs out, the call
  stops with `ScriptEvalError::FuelExhausted` and the thread is free again.
- **Memory quota and audit log.** `IsolateMemoryQuota` caps the bytes the
  sandbox may use. An allocation over the cap fails the call with
  `ScriptEvalError::MemoryQuotaExceeded`, and the refusal is written as a
  structured record to the `CborVecAuditSink` attached with `with_audit_sink`.

The sandbox limits what BEAM bytecode can do inside your process. It does not
protect against hostile native code; for that, run the work in a separate
process with operating system isolation, as described in
[Trust and isolation](../../docs/concepts/trust-and-isolation.md#hardware-and-os-boundaries)
and the [sandbox reference](../../docs/reference/rust-sdk/sandbox.md).

## Step-by-Step Walkthrough

`dreamvm run` builds the rules, then runs these steps in `src/main.rs`.

- **Step 1 - Apply a tenant promotion.** Calls
  `tenant_promo:apply_promo(12000, 3, gold)` within a 20,000 reduction budget
  and decodes the `{promo, Discount, Total, Rule}` reply into `PromoQuote`:
  1,800 cents off a 12,000 cent cart.
- **Step 2 - Block host access.** `rogue_tenant:try_shell/0` calls
  `os:cmd("id")` and fails with `error:undef`. Calling `erlang:self/0` directly
  from Rust is refused with `ScriptEvalError::Undef`.
- **Step 3 - Stop runaway rules.** `rogue_tenant:spin_forever/1` stops after its
  2,000 reduction budget, and `rogue_tenant:binary_bomb/1` is refused when it
  asks for a 1 MiB binary under a 256 KiB quota. The next promotion call works
  normally.
- **Step 4 - Read the audit log.** Prints the records the sandbox wrote, here
  the refused 1 MiB binary allocation.

## File Map

| File | Role | What It Does |
| :--- | :--- | :--- |
| `rules/tenant_promo.erl` | **DREAM (Erlang)** | The tenant's discount rule, `apply_promo/3` |
| `rules/rogue_tenant.erl` | **DREAM (Erlang)** | Rules that try a shell command, an endless loop, and a huge binary |
| `src/sandbox_runner.rs` | **DREAM (Rust)** | Builds the `ScriptSandbox` with its surface, quota, and audit log, and decodes `PromoQuote` |
| `src/main.rs` | **Entrypoint & Tests** | Runs Steps 1 to 4 and tests each outcome |
| `build.rs` | **Build Script** | Compiles `rules/*.erl` with `dreamvm_build::ErlangApp` into an archive the binary embeds |
| `dreamvm.toml` | **Config** | Marks this directory as a DREAM project with a Rust entry point |
| `Cargo.toml` | **Build Manifest** | Depends on `dreamvm` with only the `beam-core` feature, and on `dreamvm-build` for `build.rs` |

This project uses the `beam-core` feature of `dreamvm`: the BEAM interpreter
and sandbox with no async runtime and no background threads.

## Run and Test

```bash
cd examples/05-sandboxed-tenant-rules
dreamvm run
dreamvm test
cargo run
cargo test
```

Building needs an Erlang compiler: either `erlc` on `PATH` or the `dreamvm`
command, which provides `dreamvm erlc`. The built program does not need
Erlang. `dreamvm run` prints:

```text
Step 1: gold member, 3 items, cart 12000: discount 1800, total 10200 (rule gold_member)
Step 2: try_shell(): script raised error:undef; erlang:self(): undefined or disallowed call erlang:self/0
Step 3: spin_forever(0): script evaluation exhausted 2000 reduction fuel; binary_bomb(1 MiB): script evaluation exceeded memory quota
Step 3: the sandbox still works: standard member, 12 items, cart 15000: discount 1500, total 13500 (rule bulk_order)
Step 4: audit event MemoryHardRefusal { category: "binary_bytes", requested: 1048576, current: 0, limit: 262144 }
```

After editing a file in `rules/`, run `dreamvm run` or `cargo run` again;
`build.rs` recompiles the rules.
