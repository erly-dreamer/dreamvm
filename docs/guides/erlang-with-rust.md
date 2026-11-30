# Use Erlang and Rust with DREAM

DREAM runs Erlang/OTP 29 applications and `rebar3` projects while letting Erlang
and Rust share processes, supervision trees, virtual actors, and deterministic
simulation in one binary. Erlang callers invoke statically linked Rust functions
or supervise Rust services without C NIF memory hazards.

For assembling a `rebar3` + Rust project into `build/<name>` with
`dreamvm.toml`, see [Application assembly](assembly.md) and the
[configuration reference](../reference/configuration.md).

## Start a compiled Rust service from Erlang

Register a service constructor in Rust with `dreamvm::register_service!` and
attach it to an OTP supervisor (or call it directly) with
`dreamvm_native:spawn_link/2,3`:

```erlang
ChildSpec = #{
    id => catalog_worker,
    start => {dreamvm_native, spawn_link, [catalog_worker, {init, 0}, catalog_worker]}
},
{ok, _Pid} = supervisor:start_child(my_sup, ChildSpec),
{ok, Reply} = gen_server:call(catalog_worker, {lookup, <<"sku-42">>}).
```

`dreamvm_native:spawn_link(Type, InitArg, RegisteredName)` (and the 2-argument
form using `Type` as the registered name) decodes `InitArg`, links the child to
its caller, and returns `{ok, Pid}` once initialized or `{error, Reason}` on
admission or decode failure. Each start runs its Rust constructor on a host
thread; while as many starts are in progress as the VM's thread ceiling
(`VmConfig::thread_ceiling`), another returns `{error, system_limit}`. See
[Supervision](supervision.md) for lifecycle and `trap_exit` details.

On the Rust side, add `#[term(tuple)]` on `#[derive(Encode, Decode)]` structs
when matching positional Erlang tuples such as `{lookup, Sku}`, or implement
`dreamvm::process::raw::GenServer` when porting an Erlang `gen_server` that
exchanges arbitrary terms, `{continue, Term}`, receive timeouts, and `sys`
status messages directly.

## Call between Erlang and Rust

- **Erlang calling Rust:** mark short functions with
  `#[bif(module = "catalog_native", typed)]` (or add `schedule = "dirty_cpu"` /
  `"dirty_io"` for heavier bounded work) and list `"catalog_native"` in
  `dreamvm.toml` under `[rust] companion_modules` so `code:which/1` and
  `erlang:function_exported/3` discover the module. See
  [Call Rust from BEAM code](calling-rust-from-beam.md).
- **Rust calling Erlang:** declare `#[beam_module("lists")]` or evaluate
  sandboxed tenant `.erl` rules synchronously on the calling Rust thread with
  `ScriptSandbox`. See [Call BEAM code from Rust](calling-beam-from-rust.md),
  [Run untrusted BEAM scripts in `ScriptSandbox`](script-sandbox.md), and
  [`05-sandboxed-tenant-rules`](../../examples/05-sandboxed-tenant-rules/).

## Durable grains in Erlang

Implement `-behaviour(dreamvm_grain)` (`activate/2`, `handle_call/3`, and
optional `handle_cast/2`, `handle_reminder/2`, `passivate/1`, `upcast/2`,
`merge/3`) and register the module with `dreamvm_grain:register_type/1,2`.
Callers address grains by `{Module, Key}` through `dreamvm_grain:call/2,3` and
record replayable side-effect receipts with `dreamvm_grain:effect/2`. See
[Durable virtual actors](durable-grains.md).

## `rebar3` workflow, spec checks, and simulation

Inside any `rebar3` project carrying `dreamvm.toml`, run `dreamvm dev` to live
reload `.erl` and Rust sources together, and verify `-spec` and `-behaviour`
contracts across BEAM and companion Rust modules:

```console
dreamvm check --specs
dreamvm test
dreamvm test --sim
```

`dreamvm test --sim` runs a multi-node Erlang cluster on a single deterministic
thread where seeded schedules control message delivery, `dreamvm_sim` injects
network splits and disk errors, and virtual timers advance without wall-clock
sleeps. When a seed triggers a failure, DREAM searches for a smaller failing
schedule and writes a `.sim.cbor` reproducer recording the deterministic
schedule and failure digest; `dreamvm test --sim --replay` loads the project's
compiled BEAM code alongside that trace to replay the failure with the matching
scenario code and runtime. See
[Deterministic simulation](deterministic-simulation.md),
[`12-deterministic-sim-and-chaos`](../../examples/12-deterministic-sim-and-chaos/),
and [Test from BEAM](testing-from-beam.md).
