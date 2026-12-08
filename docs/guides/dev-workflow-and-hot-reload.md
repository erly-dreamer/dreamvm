# Interactive development and hot reload

`dreamvm dev` runs a mixed BEAM and Rust project in one persistent development
session and reloads code, configuration, and dependencies as you save files.
Elixir, Erlang, Gleam, Phoenix LiveView templates, and linked `[rust]` leaf
crates (Rustler NIFs, `#[bif]` modules, and `dreamvm` services) reload in place
inside the running VM while open sockets, ETS tables, migrated service state,
and interactive shell history stay alive. When you edit the host `src/main.rs`
in a Rust-outer binary, `dreamvm dev` rebuilds the host executable in the
background and transfers listening TCP sockets across the restart while the old
process drains within a bounded grace period.

Try it live in
[Rust and Elixir services](../../examples/06-rust-and-elixir-services/README.md)
(Rust-outer hot reload) or
[Phoenix and Rust LiveView](https://github.com/erly-dreamer/dreamvm-liveview/tree/main/examples/phoenix-rust-liveview)
(BEAM-outer Phoenix reload).

## Start a development session

From a Mix, Gleam, rebar3, or Cargo project directory, run:

```console
$ dreamvm dev
[dreamvm dev] Polyglot Dev Error Overlay listening on http://127.0.0.1:41923/overlay.js
[dreamvm dev] keys: [r] reload  [k] clear old-code PIDs  [R] zero-drop rebuild  [f] force-build NIFs  [s] code_info  [w] verdict  [o] editor
```

`dreamvm dev` inspects the project root and chooses the matching loop:

- **BEAM-outer projects** (`mix.exs`, `gleam.toml`, `rebar.config`, or
  `dreamvm.toml`): `dreamvm` hosts the persistent VM, preloads linked `[rust]`
  leaf crates and their companion modules, such as the adapter declared
  by `dreamvm-liveview = "0.1"`,
  starts `phx.server` or an interactive shell, intercepts `:erlang.load_nif/2`
  for local Rust crates, and watches BEAM and Rust sources together.
- **Rust-outer projects** (`Cargo.toml` with `src/main.rs` or `[[bin]]`):
  `dreamvm` supervises your binary, reloads embedded BEAM modules and leaf
  crates in process, and hands listening TCP sockets across background host
  rebuilds when `src/main.rs` changes. With several `[[bin]]` targets it runs
  the package's `default-run` binary, else the first `[[bin]]`. A virtual
  workspace root has no binary of its own: point `dreamvm dev` at the member
  crate's directory.

Running `dreamvm iex -S mix` inside a Mix project activates the same
source-building Rustler loader for `:erlang.load_nif/2`.

`dreamvm dev` checks the watched files every 200 ms by size and modification
time. Several saves between two checks start one build. It skips `target`,
`_build`, and `.git` directories and follows directory links, except a link
back to a directory it is already reading. If a watched directory or file
cannot be read, for example because of its permissions, `dreamvm dev` names it
once and keeps the last complete reading: changes there are picked up when it
can be read again instead of being treated as deleted files.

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
| `ReloadableService` struct fields changed (`#[reload_service(migrate = true)]`) | State encodes at the next quiescent turn boundary and decodes into the new generation. |
| Opaque `ReloadableService` struct fields changed | Only that supervised child terminates and restarts cleanly under its supervisor. |
| `Resource` struct fields changed | Existing handles from the old generation are quarantined and raise `{:stale_dev_resource, TypeName, OldGen, NewGen}` instead of reading mismatched memory. |

To opt a `dreamvm` service or resource into compile-time layout tracking:

```rust,no_run
use std::sync::atomic::AtomicU64;
use dreamvm::prelude::*;
use dreamvm::dev::ReloadableService;
use dreamvm::resources::resource;

#[resource(name = "rate_counter")]
struct RateCounter {
    hits: AtomicU64,
}

#[derive(Encode, Decode, ReloadableService)]
#[reload_service(name = "quote_cache", migrate = true)]
struct QuoteCache {
    version: u32,
    default_cents: i64,
}
# fn main() {}
```

## Reload configuration and dependencies without restarting

Saving a configuration file rereads the configuration the way Mix loads it at
boot and applies the minimum required action:

- `config/config.exs` is read first, and each `import_config` file is read
  where the statement appears, with `config_env()` in its path set to the
  `MIX_ENV` the VM booted with (`dev` when unset). A file nothing imports,
  such as `test.exs` in a `dev` session, is never applied. Imported files
  outside `config/` are watched too.
- `config/runtime.exs` is read on its own and then merged on top, as Mix
  merges it.
- Repeated keys merge as in Elixir's `Config`: when the old and new values
  are both keyword lists (`[a: 1]` or `[{:a, 1}]`), they merge key by key at
  every depth; any other value replaces the old one.
- A project without those Elixir files reads the Erlang `config/sys.config`.
  Its values are read as Erlang terms, so an atom stays an atom and a string
  stays a string.

Live reload needs every file it reads to contain only `import Config`,
`import_config` with a literal path, and `config` calls with literal values.
While a file also contains other code, such as an `if config_env() == :prod
do` block or a variable binding, `dreamvm dev` names it and pauses config
reload, because it cannot tell what that code configures; restart `dreamvm
dev` to apply config edits. Phoenix's generated `runtime.exs` contains such
blocks, so a Phoenix project reloads configuration by restarting. Once every
file is literal again, reload resumes from the files as they are then.

Each changed Elixir value is evaluated on the running node. If any changed
value of an application cannot be evaluated, `dreamvm dev` reports the key and
changes nothing for that application. A file that cannot be read or parsed is
reported on the terminal (and in the overlay when it is enabled), the previous
configuration stays in effect, and the read is retried every few seconds.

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

Saving `mix.exs`, `mix.lock`, `gleam.toml`, `manifest.toml`, `rebar.config`, or
`rebar.lock` fetches and compiles new
dependencies in the background, appends newly built `ebin` directories to the
live code path, and starts newly added OTP applications when the build
succeeds.

## Keep sockets open in Rust-outer applications

When your Rust `main()` owns an HTTP server and embeds DREAM, editing
`src/main.rs` requires recompiling the outer executable. Bind your listener
through `dreamvm::dev::take_or_bind_listener` and enable dev reload on
`VmConfig`:

```rust,no_run
use dreamvm::dev::take_or_bind_listener;
use dreamvm::prelude::*;
use tokio::signal::unix::{SignalKind, signal};

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let std_listener = take_or_bind_listener("127.0.0.1:4000")?;
    std_listener.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(std_listener)?;
    let vm = Vm::start(VmConfig::from_project()?.enable_dev_reload()).await?;
    println!("serving {} on {}", vm.node().name(), listener.local_addr()?);

    let mut sigterm = signal(SignalKind::terminate())?;
    loop {
        tokio::select! {
            _ = sigterm.recv() => break,
            accepted = listener.accept() => {
                let Ok((_stream, _peer)) = accepted else { break };
                // Handle each incoming connection cleanly.
            }
        }
    }

    assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
    Ok(())
}
```

Outside `dreamvm dev`, `take_or_bind_listener` calls `TcpListener::bind`
directly. Under `dreamvm dev`, the supervisor retains the open descriptor,
builds the next binary generation in the background while the current process
continues serving requests, transfers the listening descriptor over a Unix
control socket (`SCM_RIGHTS`) so new connections avoid `ECONNREFUSED` gaps, and
retires the old process after the new one claims the listener. Retirement sends
`SIGTERM` so the accept loop above exits cleanly and drains the VM within a
bounded grace period before escalating to `SIGKILL` if the process does not
exit in time.

Automatic Rust-outer rebuilds watch `Cargo.toml`, `Cargo.lock`, `build.rs`
(plus any custom `[package].build` script), `src/**/*.rs`, and custom
`[lib].path` or `[[bin]].path` targets (including shallow root-level `*.rs`
siblings when a target lives at the crate root). Changes outside that scope,
such as edits in local path-dependency crates or nested module directories at
the crate root, do not trigger automatic rebuilds; press **`[R]`** in the
`dreamvm dev` terminal to trigger a manual rebuild and listener handoff.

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

Call `dreamvm:code_info/0,1` from Erlang or `DreamVM.code_info/0,1` from Elixir
(or press **`[s]`**) to inspect active reload state without blocking running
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
| `R` | Rebuild the outer host binary with `SCM_RIGHTS` listener handoff and bounded drain |
| `f` | Enable `:force_build` for `RustlerPrecompiled` packages in this session |
| `s` | Print `dreamvm:code_info/0` generation and memory summary |
| `w` | Show the last reload verdict and toggle compiler warnings |
| `o` | Open the first root error location in `$EDITOR` |

When an interactive `iex` or `erl` shell owns standard input (such as Mix,
Gleam, or rebar3 interactive sessions), `dreamvm dev` leaves terminal input to
the shell and watches source, configuration, and dependency files automatically
in the background; run `recompile()` or `DreamVM.code_info()` (`dreamvm:code_info()`
in `erl`) directly at the prompt whenever you want an explicit check.

## Next steps

- [Rust and Elixir services example](../../examples/06-rust-and-elixir-services/README.md)
  and [Phoenix and Rust LiveView example](https://github.com/erly-dreamer/dreamvm-liveview/tree/main/examples/phoenix-rust-liveview).
- [Dev reload SDK contract](../reference/rust-sdk/dev-reload.md) for exact
  types, error tuples, ABI stamp verification, descriptor handoff, and
  production release rules.
- [CLI reference](../reference/dreamvm-cli.md) for all `dreamvm dev` flags.
- [Embedding DREAM](embedding.md) for Tokio ownership and multi-VM hosts.
