# Example 13: Single Binary and Operations

## The Everyday Problem

A token service has an Elixir application in front and a Rust component that
keeps a signing key and issues API tokens. Shipping it usually means a
container image with matching Erlang and Elixir packages, a Rust shared
library copied into `priv/`, a release start script, and two sets of
diagnostic tools: BEAM's `:observer` cannot see Rust memory, and Rust
profilers cannot see BEAM processes or mailboxes. During an incident someone
also has to make sure the signing key does not show up when an operator
inspects the Rust component's state.

This example builds the service into one executable with `dreamvm build`,
then inspects it with one set of tools that sees Elixir processes, grains,
and Rust services together. Inspecting the vault's state shows its counters
but not its key.

## New Concepts in Plain English

- **One executable (`dreamvm build` -> `build/ops_demo`):** The build packs the
  Elixir runtime, the compiled Mix application, and the Rust crate into a
  single file. `snapshot = true` adds a boot image prepared at build time, so
  start-up skips loading and checking every module. `shake = "modules"`
  leaves out modules the application can never call, and `codegen =
  "aot-only"` compiles BEAM code ahead of time so the executable carries no
  runtime code generator. Elixir developers can
  think of it as a Mix release plus the runtime in one file; Rust developers
  as a statically linked binary that happens to run Elixir.
- **Profiles, targets, and where a setting came from (`[profiles.prod]`,
  `[targets.linux-musl.build]`, `config effective`):** `dreamvm.toml` holds
  base settings, a `prod` profile that `dreamvm build` uses by default, and
  per-target overrides. `config effective` prints every setting with the
  layer it came from, such as `base:dreamvm.toml` or `profile:prod`.
- **Live inspection with redaction (`DreamVM.top/1`,
  `DreamVM.Native.inspect_state/1`):** `DreamVM.top/1` reports BEAM memory,
  memory used by Rust code, native Rust processes, and live grains in one map.
  `inspect_state/1` shows a Rust service's fields, the way `:sys.get_state/1`
  shows a `GenServer`'s state, except that fields marked
  `#[inspect(redact)]` come back as `:"$redacted"`. Redaction covers this
  native state inspection (and the native state in snapshots); keeping the
  key out of other places is ordinary code, such as the vault's child spec,
  which starts it through a function that reads the key itself.
- **Snapshots for later triage (`DreamVM.snapshot/1`, `dreamvm top --dump`,
  `dreamvm inspect crashdump query`):** A snapshot writes the running VM's
  processes, schedulers, memory, and native services to a CBOR file. The same
  `dreamvm top` and `dreamvm inspect crashdump` commands that read crash dumps
  read it later, on another machine, without the VM.

## Step-by-Step Walkthrough

`dreamvm run` builds the Rust crate, compiles the Mix project, starts the
`ops_demo` application (which starts the vault and registers the session
grain), and calls `OpsDemo.Walkthrough.run/0`:

1. **Step 1 - Sessions and tokens:** Three users make a request, which starts
   one `SessionGrain` each, and the Rust `TokenVault` issues each user a token.
2. **Step 2 - Redacted live state:** `DreamVM.Native.inspect_state/1` on the
   vault returns its counters and last tenant, and `:"$redacted"` for the
   signing key.
3. **Step 3 - One view of BEAM and Rust:** `DreamVM.top(%{grains: true,
   native_only: true})` reports VM memory, Rust memory, the native
   `token_vault` process, and the three live sessions.
4. **Step 4 - A summary snapshot:** `DreamVM.snapshot(%{tier: :summary, path:
   path})` writes `live_sample.dump.cbor` next to `dreamvm.toml`.

## File Map

Read the files in this order:

| File | Role | What It Does |
| :--- | :--- | :--- |
| `dreamvm.toml` | **Config (start here)** | The project, the Rust crate, `[build]` (`snapshot`, `shake`), `[observability]`, the `prod` profile (`aot-only`), and the `linux-musl` target |
| `native/vault_worker/src/lib.rs` | **DREAM (Rust)** | `TokenVault`, a typed service with `#[derive(Inspect)]` and a redacted signing key, registered as `token_vault` |
| `lib/ops_demo/session_grain.ex` | **DREAM (Elixir)** | `SessionGrain`, one journaled grain per signed-in user |
| `lib/ops_demo/application.ex` | **Host Support** | Starts the vault under a supervisor through `start_vault/0` (`DreamVM.Native.spawn_link/3`) and registers the grain with its `storage_dir` |
| `lib/ops_demo/health.ex` | **Host Support** | Turns `DreamVM.top/1` into a small health sample |
| `lib/ops_demo/walkthrough.ex` | **Entrypoint** | Runs Steps 1-4; `start_sessions/0` is Step 1 without output, for calling on a running node |
| `test/ops_demo_test.exs` | **Tests** | Checks redaction, the key-free child spec, the health sample, and the snapshot file |
| `mix.exs`, `native/vault_worker/Cargo.toml` | **Build Manifest** | The Mix project, and the Rust crate with its `dreamvm` features |
| `.cargo/config.toml` | **Build Manifest** | Points Cargo at this repository's `dreamvm` crate for `dreamvm test` and `cargo test` |

The project uses the `elixir` runtime. DREAM links the Rust crate into every
VM the project starts: `dreamvm run` and `dreamvm test` load it into the full
development runtime (its `dev-runtime` default feature), and `dreamvm build`
links it without that feature (`[profiles.prod.rust] default_features =
false`), so the `aot-only` executable gets no code generator back through
the crate's `dreamvm` dependency.

## Run and Test

```bash
cd examples/13-single-binary-and-ops
dreamvm config check
dreamvm run
dreamvm test
```

Expected output from `dreamvm run` (the memory figures vary):

```text
Step 1: 3 sessions started; first token ana.9cac6483a7b6192e
Step 2: vault state %{signing_key: :"$redacted", last_tenant: "cy", tokens_issued: 3}
Step 3: VM memory 9318972 B, Rust memory 1828 B, native processes [:token_vault], live sessions 3
Step 4: wrote live_sample.dump.cbor (93839 bytes)
```

`dreamvm test` runs the ExUnit suite with the Rust vault loaded, then
`cargo test` for the vault crate.

### Try It Live

Build the `aot-only` executable with the `prod` profile and the committed
lockfiles, run the walkthrough from it, and check what it contains:

```bash
dreamvm build --locked --profile prod
./build/ops_demo run
./build/ops_demo doctor --compat
./build/ops_demo config effective --profile prod
./build/ops_demo config effective --profile prod --target x86_64-unknown-linux-musl
```

`doctor --compat` reports `jit: false` and `aot: true`. `config effective`
shows, for example, `build.codegen aot-only profile:prod`,
`build.snapshot true base:dreamvm.toml`, and, for the musl target,
`build.allocator system target:linux-musl`.

Read the snapshot that the walkthrough wrote, without a running VM:

```bash
dreamvm top --dump ./live_sample.dump.cbor
dreamvm inspect crashdump query --tier summary --section native_actors ./live_sample.dump.cbor
```

The second command lists the `token_vault` service with its Rust and VM
memory.

Run the service as a long-lived node. The `prod` profile also serves
`GET http://127.0.0.1:9090/readyz`:

```bash
./build/ops_demo daemon --name ops_demo@127.0.0.1 --cookie demo-cookie
```

From another terminal, start the demo sessions on that node over Erlang
distribution, then watch it:

```bash
dreamvm cluster rpc ops_demo@127.0.0.1 Elixir.OpsDemo.Walkthrough start_sessions --cookie demo-cookie
dreamvm top --grains --node ops_demo@127.0.0.1 --cookie demo-cookie
```

`dreamvm top` shows the `token_vault` native process and
`grains: types=1  active=3`.
