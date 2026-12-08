# Ship an application as one executable

If you've deployed a Mix release, you've copied a directory of application
code, libraries, and runtime files to a server. If you've shipped a Rust
command, you've probably copied a single executable. With DREAM you can ship
an Elixir application that second way, even when it needs a directory of
templates or a Rust service.

Let's give a Mix application called Parcel a message to carry. You'll copy
one file into an empty directory, then ask Parcel to read the message there.
You'll need [DREAM](install.md), Mix, and the Rust toolchain on your build
machine. Cargo links the executable even if all your code is Elixir. A
compatible deployment host can run it without installing those tools.

## Give Parcel something to deliver

From a shell on the build machine, create the application and its message.

```sh
mix new parcel
cd parcel
mkdir -p lib/parcel priv
printf 'Delivered by Parcel.\n' > priv/message.txt
```

An OTP application is a named group of compiled modules, dependencies, and
assets. It keeps private assets such as templates in `priv/`. Give Parcel a
function that looks up that directory by application name, so it can find its
message from any working directory. Save this as `lib/parcel/delivery.ex`.

```elixir
defmodule Parcel.Delivery do
  def run do
    path = Path.join(:code.priv_dir(:parcel), "message.txt")
    IO.write(File.read!(path))
  end
end
```

## Describe the application in `dreamvm.toml`

Create `dreamvm.toml` beside `mix.exs` with these settings.

```toml
[project]
name = "parcel"
runtime = "elixir"
beam = { kind = "mix" }
start_apps = ["parcel"]
entry = "Elixir.Parcel.Delivery:run/0"
```

Mix compiles the modules and DREAM packs them with their assets and the Erlang
and Elixir libraries. When you invoke `run`, the executable starts
`parcel` and its OTP dependencies, then calls `Parcel.Delivery.run()`. The
`Elixir.` prefix is part of the compiled module name, and `/0` means the
function takes no arguments.

```sh
dreamvm build
release_dir=$(mktemp -d)
cp build/parcel "$release_dir/"
(cd "$release_dir" && ./parcel run)
```

```text
Delivered by Parcel.
```

The only file you copied was `parcel`, yet it found the message you wrote
before the build. The same `File.read!` call that reads a file during
development can read it straight from the bundled archive. You can ship a
directory of templates this way and keep files that change, such as uploads,
in writable storage on the host.

## What a boot snapshot carries

The archive gives Parcel its files. The VM also has to turn compiled
`.beam` modules into instructions it can execute. A **boot snapshot** lets
DREAM do some of that work on the build machine and embed the prepared code,
constants, and boot heap in read-only pages of the executable. The operating
system can share those pages across instances while each instance keeps its
own processes and mailboxes.

Boot snapshots are enabled by default for this build. If capture fails, DREAM
can still build Parcel from its bundled modules. Set `[build] snapshot = true`
or pass `--snapshot` when you want a capture failure to stop the build.
`dreamvm init` writes that explicit setting in its generated manifest. Omit
the setting to keep the default fallback.

A snapshot can carry the code that opens a connection. The connection itself
belongs to the host where Parcel runs, so open listening sockets, files, and
database pools at application startup. A module load hook that leaves a live
OS resource open can prevent capture.

### Measure startup on your host

Build a copy with capture required and another with it disabled. Run the same
entry in both so you can compare the cost of starting the VM and delivering a
message on your machine.

```sh
dreamvm build --snapshot --output build/parcel-snapshot
dreamvm build --no-snapshot --output build/parcel-no-snapshot
ls -lh build/parcel-snapshot build/parcel-no-snapshot
time ./build/parcel-snapshot run
time ./build/parcel-no-snapshot run
```

Both deliver the same message. Compare the sizes and the elapsed (`real`)
times, then reverse the order and try again. For a service, time the first
successful request on the target host to include work such as opening the
database pool.

## Choose codegen, tree-shaking, and feature presets

| When you need to... | Set this in `dreamvm.toml` |
| --- | --- |
| Compile hot functions as a service runs | Under `[build]`, use `codegen = "jit"` (the default). The `runtime_features = ["server"]` preset includes distribution, TLS, and ports. |
| Ship to a host that restricts runtime code generation | Use `codegen = "aot-only"` for ahead-of-time native code. The `mobile-aot` preset and `allocator = "system"` suit hosts with a system allocator. Use `aot` to retain the JIT for newly loaded code, or `aot-closed` for direct calls across a fixed module set. |
| Reduce the download | Set `shake = "modules"` to follow references from roots such as start applications and the entry module. List modules selected by name at runtime in `keep_modules`. The `deep` mode also removes debug and documentation chunks. |
| Ship a Rust-only actor service | Set `runtime = "none"` under `[project]`. DREAM stages your Cargo binary with the SDK features you chose in `Cargo.toml`. |

For a one-off comparison, try `dreamvm build --shake modules --output
build/parcel-small`. To keep settings for one target, put them in
`[targets.<triple>.build]` as described in the
[configuration reference](../reference/configuration.md).

## Package OTP applications and boot order

For an existing repository, `dreamvm init` detects Mix, rebar3, Gleam, or
Cargo. List the top-level OTP applications in `start_apps`. Each application's
`.app` file names its prerequisites, so DREAM can start them in order.
Use `[[project.beam_projects]]` for multiple source projects, or
`[[project.applications]]` with a name and path for an already compiled
application containing `ebin/` and optional `priv/` files.

If a Rust binary owns the build, you can invoke `ErlangApp`, `RebarApp`,
`GleamApp`, or `MixApp` from its `build.rs`. These builders from
`dreamvm-build` compile and package the application when Cargo builds the
binary. For an already compiled OTP application, the [build script example](../reference/rust-sdk/assembly.md#explicit-otp-application-trees-and-archive-limits)
shows how to produce the archive. For a Mix application with Rust services
or native functions, follow the [native crate linking rules](../reference/rust-sdk/assembly.md#link-native-rust-crates).

## Build for another host

Build with `--locked` in CI to enforce the project's Rust and BEAM lockfiles.
Once you've installed the target's Rust libraries and linker, select the
target explicitly, for example on a build machine set up for Linux musl.

```sh
dreamvm build --locked --target x86_64-unknown-linux-musl
```

To inspect or rebuild the generated Cargo project, run
`dreamvm build --eject build/assembled`. The
[build command reference](../reference/cli/project-and-dev.md#assemble-an-executable-dreamvm-build)
covers output paths, compiler options, and dependency caches.

## Run and inspect the assembled binary

Parcel's `run` command exits after delivery. For a service manager, start the
application explicitly from the directory where you copied the executable.

```sh
(cd "$release_dir" && ./parcel daemon --start parcel)
```

The daemon keeps Parcel running in the foreground. Press Ctrl-C to stop it.
Use `daemon --healthz-addr 127.0.0.1:9090` alongside `--start parcel` to
expose `/healthz` and `/readyz`. The [deployment reference](../reference/operations/deployment.md)
covers shutdown deadlines and supplying configuration on the target host.

## Worked examples

- [Single-binary packaging and operations](../../examples/13-single-binary-and-ops/README.md) ships a Rust service alongside an Elixir supervision tree.
- [Rust functions in Mix](../../examples/07-rust-bifs-and-rustler-nifs/README.md) links native functions and a Rustler crate into the application.
- [Rust and Elixir services](../../examples/06-rust-and-elixir-services/README.md) starts from a Rust binary that embeds a Mix project.
