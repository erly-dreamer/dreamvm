# Coming from Erlang, Elixir, or Gleam

DREAM runs your Erlang, Elixir, and Gleam bytecode on a safe-Rust BEAM virtual
machine and lets Rust services join your supervision trees as ordinary PIDs.
You keep `GenServer`, OTP supervisors, distribution, live code reload, and Mix,
Gleam, or `rebar3` workflows, while adding statically linked Rust functions or
stateful Rust workers without C NIF segfaults or sidecar network hops.

## Run existing BEAM code on DREAM

DREAM provides drop-in compatibility launchers (`dreamvm erl`, `dreamvm iex`,
`dreamvm elixir`, `dreamvm mix`, and `dreamvm link`) plus zero-argument project
commands (`dreamvm run`, `dreamvm dev`, `dreamvm test`, `dreamvm check`, and
`dreamvm build`) driven by `dreamvm.toml`.

Once `dreamvm` is installed on `PATH` (see [Install DREAM](install.md)), you can
run existing projects or one-liners before writing any Rust:

```console
dreamvm mix test
dreamvm erl -noshell -eval 'io:format("~p~n", [lists:seq(1, 5)]), halt(0).'
```

Inside any project or example directory with a `dreamvm.toml` manifest:

```console
dreamvm run
dreamvm test
```

To scaffold a new mixed-language project pairing Elixir, Erlang, or Gleam with a
typed Rust service:

```console
dreamvm new --elixir my_elixir_app
dreamvm new --erlang my_erlang_app
dreamvm new --gleam my_gleam_app
```

## What stays familiar

Your `.beam` modules, OTP applications, mailboxes, links, monitors, supervisors,
and `GenServer.call/2` messages keep standard OTP 29 behavior. DREAM is tested
continuously against the OTP release pinned in `mise.toml` on identical bytecode
and inputs. Check the
[BEAM compatibility matrix](../reference/beam-compat-matrix.md) and
[known limitations](../reference/known-limitations.md) for current module
coverage and boundaries (for example, DREAM statically links Rust extensions
rather than loading arbitrary C `.so` NIFs via `dlopen`).

## Supervise and call a Rust service from BEAM

A Rust `TypedGenServer` registered with `dreamvm::register_service!` starts
under an OTP supervisor via `DreamVM.Native.spawn_link/2,3` (or Erlang
`dreamvm_native:spawn_link/2,3`) and speaks the standard `$gen_call` and
`$gen_cast` protocol:

```elixir
# Start linked under a supervisor or directly as a named PID:
{:ok, pid} = DreamVM.Native.spawn_link(:price_engine, %{factor: 2}, :price_engine)

# Call it with standard GenServer.call/2:
{:scaled, total} = GenServer.call(:price_engine, {:scale, 100})

# Inspect live Rust state (honoring #[inspect(redact)] on secret fields):
{:ok, state_map} = DreamVM.Native.inspect_state(pid)
```

On the Rust side, `#[derive(Decode, Encode, Request)]` maps BEAM terms onto
Rust structs and enums, `#[derive(Inspect, ReloadableService)]` enables live
state inspection and reload tracking, and `dreamvm::register_service!` exposes
the factory to `DreamVM.Native.spawn_link/2,3`:

```rust
use dreamvm::prelude::*;
use dreamvm::dev::ReloadableService;

#[derive(Decode)]
struct PricingInit {
    factor: i64,
}

#[derive(Clone, Decode, Encode, Request)]
#[reply(PricingReply)]
enum PricingCall {
    Scale(i64),
}

#[derive(Clone, Decode, Encode)]
enum PricingReply {
    Scaled(i64),
}

#[derive(Inspect, ReloadableService)]
struct PriceEngine {
    factor: i64,
}

impl TypedGenServer for PriceEngine {
    type Calls = PricingCall;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<PricingCall> for PriceEngine {
    fn handle_call(
        &mut self,
        PricingCall::Scale(value): PricingCall,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<PricingReply, Self> {
        TypedCallReply::Reply(PricingReply::Scaled(value * self.factor))
    }
}

fn start_price_engine(init: PricingInit) -> ServiceSpec {
    let factor = init.factor;
    ServiceSpec::builder(move || PriceEngine { factor }).inspectable().build()
}

dreamvm::register_service!("price_engine", start_price_engine);
```

If the Rust handler panics, DREAM catches the unwind and exits only that
process with `{:rust_panic, message}`, which links, monitors, and OTP
supervisors handle and restart like any crashed `GenServer`.

## Vocabulary bridge: BEAM to Rust

| BEAM concept | Rust / DREAM equivalent | Why it matters |
| --- | --- | --- |
| Process (`spawn`, `GenServer`) | `TypedGenServer`, `raw::GenServer`, or `ProcessSpec` | Same PID, mailbox, links, monitors, and supervision; Rust state is owned by one process without mutexes |
| Supervisor (`Supervisor`, `child_spec`) | `SupervisorSpec`, `Child`, `DreamVM.Native.spawn_link/2,3` | Same restart strategies (`OneForOne`, etc.), intensity budgets, and shutdown timeouts |
| Behaviour / Protocol | Rust `trait` (`TypedGenServer`, `Encode`, `Decode`) | Declares callbacks checked at compile time |
| Immutable BEAM term | Owned Rust value or borrow (`&T`, `&str`) | Compile-time ownership lets Rust borrow binary slices or mutate actor fields in place safely |
| C NIF / Rustler NIF | `#[bif]` or DREAM's Rustler `0.37.4` shim | Statically linked into the executable; panics become process exceptions rather than node crashes |
| Scheduler / dirty NIF pool | Process homes (`Async`, `Thread`, `Fiber`) and `schedule = "dirty_cpu"` | Polls async processes on DREAM schedulers (with Tokio timers and I/O), runs blocking calls on bounded OS threads, and cooperative steps on fibers |
| Registry + DynamicSupervisor + DB persistence | Virtual actors (`DreamVM.Grain`, `dreamvm_grain`, `dreamvm::grain`) | Addresses stateful entities by `{Type, Id}` with lazy wake, effect receipt replay, and idle passivation |
| Mix release / `rebar3 release` | `dreamvm build` (`build/<name>`) or `--release-root` | Packages BEAM apps, runtime stdlib, and linked Rust crates into one standalone binary |

## Pick your language landing page

Each language guide focuses on the idioms and examples for that ecosystem:

- **[Elixir with Rust](elixir-with-rust.md):** `DreamVM.Native.spawn_link/2,3`,
  `use DreamVM.Grain` (`08-elixir-durable-grains`), `Elixir.` module prefixes,
  and `dreamvm dev` (`06-rust-and-elixir-services`). The ecosystem crate
  provides `DreamVM.LiveView.Adapter`. [Rust LiveView SDK](https://github.com/erly-dreamer/dreamvm-liveview)
- **[Erlang with Rust](erlang-with-rust.md):** `dreamvm_native:spawn_link/2,3`,
  `-behaviour(dreamvm_grain)`, `raw::GenServer`, `rebar3`, `dreamvm check --specs`,
  and deterministic simulation (`05-sandboxed-tenant-rules`,
  `12-deterministic-sim-and-chaos`).
- **[Gleam with Rust](gleam-with-rust.md):** `@external(erlang, "dreamvm_native", "spawn_link")`,
  `#[term(tuple)]` record mapping, and `gleam_otp` supervision
  (`09-gleam-and-rust-workers`).

## Continue from here

- [Call Rust from BEAM code](calling-rust-from-beam.md) and
  [Migrating Rustler NIFs](migrating-nifs.md) (`07-rust-bifs-and-rustler-nifs`)
- [Interactive development and hot reload](dev-workflow-and-hot-reload.md)
- [Application assembly](assembly.md) (`13-single-binary-and-ops`)
- [Test from BEAM](testing-from-beam.md) and
  [Deterministic simulation](deterministic-simulation.md)
