# Interactive development and hot reload

`dreamvm dev` runs a mixed BEAM and Rust project in one persistent development
session and reloads code, configuration, and dependencies as you save files.
Elixir, Erlang, Gleam, Phoenix LiveView templates, Rustler NIFs, and
`dreamvm` functions and services update in place while open sockets,
ETS tables, and interactive shell history stay alive.

## Start a development session

From a Mix, Gleam, rebar3, or Cargo project directory, run:

```console
$ dreamvm dev
[dreamvm dev] Polyglot Dev Error Overlay listening on http://127.0.0.1:41923/overlay.js
[dreamvm dev] keys: [r] reload  [k] clear old-code PIDs  [R] zero-drop rebuild  [f] force-build NIFs  [s] code_info  [w] verdict  [o] editor
```

`dreamvm dev` inspects the project root and chooses the matching loop:

- **BEAM-outer projects** (`mix.exs`, `gleam.toml`, `rebar.config`, or
  `dream.toml`): `dreamvm` hosts the persistent VM, starts `phx.server`
  or an interactive shell, intercepts `:erlang.load_nif/2` for local Rust
  crates without needing a `dream.toml` first, and watches BEAM and Rust
  sources together.
- **Rust-outer projects** (`Cargo.toml` with `src/main.rs` or `[[bin]]`):
  `dreamvm` supervises your binary, reloads embedded BEAM modules and leaf
  crates in process, and hands listening TCP sockets across background host
  rebuilds when `src/main.rs` changes.

Running `dreamvm iex -S mix` inside a Mix project activates the same
zero-config Rustler source builder for `:erlang.load_nif/2`.

## Edit Elixir and Rustler together

Consider a Mix project with a Rustler NIF under `native/pricing_nif/src/lib.rs`
and an Elixir wrapper module:

```elixir
defmodule MyApp.PricingNif do
  use Rustler, otp_app: :my_app, crate: "pricing_nif"

  def quote_cents(_units), do: :erlang.nif_error(:nif_not_loaded)
end
```

```rust,ignore
#[rustler::nif]
fn quote_cents(units: i64) -> i64 {
    units * 125
}

rustler::init!("Elixir.MyApp.PricingNif");
```

In a BEAM runtime, a NIF is a native function called directly by a lightweight
BEAM process, and `@on_load` is the module hook that attaches native functions
when a `.beam` file loads. Standard Rustler registers no upgrade callback, so
reloading the Elixir wrapper normally fails with `{:error, {:upgrade, ...}}`.

Under `dreamvm dev`:

1. Saving `native/pricing_nif/src/lib.rs` compiles a new shared-library
   generation in the background, verifies its compiler and word-layout stamp,
   and rebinds `MyApp.PricingNif.quote_cents/1` for the next call.
2. Saving `lib/my_app/pricing_nif.ex` reloads the wrapper module and rebinds
   the active native generation idempotently without raising an upgrade error.

Production and standard `dreamvm erl` or `dreamvm elixir` runs keep strict OTP
upgrade rejection so behavior matches standard Erlang/OTP outside development
mode.

## Keep state across Rust edits

When you edit logic inside a `#[bif]`, `#[rustler::nif]`, or `TypedGenServer`
handler without changing the fields of your state structs, live resource
handles and running services continue across the reload without restarting.

DREAM computes a compile-time `LAYOUT_HASH` over each derived `Resource` and
`Service` struct's type path, size, alignment, and field names, types, and byte
offsets. On reload, DREAM compares the new generation's `LAYOUT_HASH` against
live instances:

| What changed | Runtime action |
| --- | --- |
| Function body changed, struct fields unchanged | Live `Resource` / `ResourceArc` handles and running `TypedGenServer` instances stay in place with zero state loss. |
| `Service` struct fields changed (`#[service(migrate = true)]`) | State encodes at the next quiescent turn boundary and decodes into the new generation. |
| Opaque `Service` struct fields changed | Only that supervised child terminates and restarts cleanly under its supervisor. |
| `Resource` struct fields changed | Existing handles from the old generation are quarantined and raise `{:stale_dev_resource, TypeName, OldGen, NewGen}` instead of reading mismatched memory. |

To opt a `dreamvm` service or resource into compile-time layout tracking:

```no_run
use std::sync::atomic::AtomicU64;
use dreamvm::prelude::*;
use dreamvm::process::Service;
use dreamvm::resources::resource;

#[resource(name = "rate_counter")]
struct RateCounter {
    hits: AtomicU64,
}

#[derive(Encode, Decode, Service)]
#[service(name = "quote_cache", migrate = true)]
struct QuoteCache {
    version: u32,
    default_cents: i64,
}
# fn main() {}
```

## Reload configuration and dependencies without restarting

Saving `config/config.exs`, `config/dev.exs`, or `config/runtime.exs` parses
the updated configuration in a throwaway sandbox and applies only the minimum
required action:

1. **Live `config_change/3`:** applications that implement OTP's
   `config_change(Changed, New, Removed)` callback (such as `logger` and
   Phoenix endpoints) receive updated `application:set_env/3` values in place.
2. **Targeted application bounce:** if an application reads the changed key
   only during startup, `dreamvm dev` stops and restarts just that OTP
   application while leaving `iex`, unrelated applications, and open sockets
   running.
3. **Compile-time environment or boot parameters:** keys recorded in `.app`
   `compile_env` metadata or boot-only `:kernel` flags cannot be applied in
   place. `dreamvm dev` reports the affected `app.key` parameter so you can
   recompile affected modules (for example, `mix compile --force`) and restart
   `dreamvm dev` to pick up the new compile-time or boot configuration.

Saving `mix.exs`, `gleam.toml`, or `rebar.config` fetches and compiles new
dependencies in the background, appends newly built `ebin` directories to the
live code path, and starts newly added OTP applications when the build
succeeds.

## Keep sockets open in Rust-outer applications

When your Rust `main()` owns an HTTP server and embeds DREAM, editing
`src/main.rs` requires recompiling the outer executable. Bind your listener
through `dreamvm::dev::take_or_bind_listener` and enable dev reload on
`VmConfig`:

```no_run
use dreamvm::dev::take_or_bind_listener;
use dreamvm::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let listener = take_or_bind_listener("127.0.0.1:4000")?;
    let vm = Vm::start_blocking(VmConfig::new().enable_dev_reload())?;
    println!("serving {} on {}", vm.node().name(), listener.local_addr()?);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

Outside `dreamvm dev`, `take_or_bind_listener` calls `TcpListener::bind`
directly. Under `dreamvm dev`, the supervisor retains the open descriptor,
builds the next binary generation in the background while the current process
continues serving requests, transfers the descriptor over a Unix control
socket, and retires the old process only after the new one claims the listener.
Retirement sends `SIGTERM` with a bounded termination grace period during which
the application can finish in-flight requests, escalating to `SIGKILL` if it
does not exit in time.

Automatic Rust-outer rebuilds watch `Cargo.toml`, `Cargo.lock`, `build.rs`
(plus any custom `[package].build` script), `src/**/*.rs`, and custom
`[lib].path` or selected `[[bin]].path` targets (including shallow root-level
`*.rs` siblings when a target lives at the crate root). Changes outside that
scope, such as edits in local path-dependency crates or nested module
directories at the crate root, do not trigger automatic rebuilds; press
**`[R]`** in the `dreamvm dev` terminal to trigger a manual rebuild and
listener handoff.

## Recover calmly from broken saves and precompiled NIFs

A syntax error, type error, or failed Cargo build never stops the running
generation. `dreamvm dev` deduplicates compiler output to the first root cause
and publishes it to both the terminal and the dismissible browser overlay. The
overlay clears automatically on the next clean save.

To display the browser overlay inside a Phoenix or `dreamvm-liveview` layout
during development, include the loopback script printed at startup:

```html
<script src="http://127.0.0.1:41923/overlay.js" defer></script>
```

### `RustlerPrecompiled` dependencies

DREAM uses safe moving process heaps rather than C `ErlNifEnv` pointers, so
precompiled C-ABI `.so` artifacts downloaded by `RustlerPrecompiled` are
refused with a clear configuration hint:

```elixir
config :rustler_precompiled, :force_build, explorer: true
```

Press **`[f]`** in the `dreamvm dev` terminal (or pass `dreamvm dev --force-build`)
to force source compilation against DREAM's Rustler compatibility crate for the
current session.

### Inspecting live generations and lingering old code

Call `dreamvm:code_info/0` or `dreamvm:code_info/1` from `iex` or `erl` (or
press **`[s]`**) to inspect active reload state without blocking running
processes:

```erlang
Info = dreamvm:code_info(),
ModInfo = dreamvm:code_info('Elixir.MyApp.Worker').
```

`dreamvm dev` never kills processes running unpurged `old` module code behind
your back. If a rapid second edit hits a long-lived loop that called `loop(s)`
instead of `__MODULE__.loop(s)`, `dreamvm:code_info/1` lists the exact
`lingering_pids` and source lines, and pressing **`[k]`** restarts those
processes cleanly.

## Terminal shortcuts

When `dreamvm dev` owns standard input (Rust-outer supervisor sessions and
non-shell `-noshell` runs), type a single shortcut key followed by `Enter`:

| Key | Action |
| --- | --- |
| `r` | Recompile and reload changed modules and native crates |
| `k` | Restart processes holding unpurged `old` module code |
| `R` | Rebuild the outer host binary with zero-drop listener handoff |
| `f` | Enable `:force_build` for `RustlerPrecompiled` packages in this session |
| `s` | Print `dreamvm:code_info/0` generation and memory summary |
| `w` | Show the last reload verdict and toggle compiler warnings |
| `o` | Open the first root error location in `$EDITOR` |

When an interactive `iex` or `erl` shell owns standard input (such as Mix,
Gleam, or rebar3 interactive sessions), `dreamvm dev` leaves terminal input to
the shell and watches source, configuration, and dependency files automatically
in the background; run `recompile()` or `:dreamvm.code_info()` (`dreamvm:code_info()`
in `erl`) directly at the prompt whenever you want an explicit check.

## Next steps

- [Dev reload SDK contract](../reference/rust-sdk/dev-reload.md) for exact
  types, error tuples, ABI stamp verification, descriptor handoff, and
  production release rules.
- [Command-line guide](../reference/dreamvm-cli.md) for all `dreamvm dev` flags.
- [Embedding DREAM](embedding.md) for Tokio ownership and multi-VM hosts.
