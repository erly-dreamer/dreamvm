# Single binaries and boot snapshots

Use `dreamvm build` to ship an Elixir or Erlang application and its data
files as one executable. You'll run Parcel from an empty directory to check
that it can read its bundled message, then measure how a boot snapshot
changes startup time and file size.

Choose Mix for Elixir or rebar3 for Erlang. On the build machine you'll
need Erlang/OTP, your chosen project tool, the Rust toolchain, and the
distribution CLI from the [DREAM installation guide](../start/01-install.md).
Cargo links the native executable even when all your code runs on the BEAM. A
compatible target host can run it without installing those tools.

## Give Parcel something to deliver

**Elixir (Mix).** Create the application and its message file.

```sh
mix new parcel
cd parcel
dreamvm init
mkdir -p lib/parcel priv
printf 'Delivered by Parcel.\n' > priv/message.txt
```

An OTP application is a named group of modules and their resources. Parcel
keeps private files such as templates in `priv/`. Save this function in
`lib/parcel/delivery.ex` so it can find the message wherever you launch it.

```elixir
defmodule Parcel.Delivery do
  def run do
    file = Path.join(:code.priv_dir(:parcel), "message.txt")
    IO.write(File.read!(file))
  end
end
```

The atom `:parcel` names the application. By looking up its asset directory
by name, you've given Parcel a way to find the file even when its working
directory is empty.

Open the `dreamvm.toml` that `dreamvm init` created beside `mix.exs`. Add
`entry` under the existing `[project]` heading. The relevant settings
together should read like this.

```toml
[project]
name = "parcel"
runtime = "elixir"
beam = { kind = "mix" }
start_apps = ["parcel"]
entry = "Elixir.Parcel.Delivery:run/0"

[build]
snapshot = true
```

When you ask the executable to `run`, it starts `parcel` and its OTP
dependencies, then calls `Parcel.Delivery.run()`. The manifest uses the
compiled module name, `Elixir.Parcel.Delivery`, and `/0` means the function
takes no arguments.

**Erlang (rebar3).** For the same delivery in Erlang, start from a separate
directory and create an OTP application with its own message file.

```sh
rebar3 new app parcel
cd parcel
mkdir -p priv
printf 'Delivered by Parcel.\n' > priv/message.txt
```

Save the entry function in `src/parcel.erl`. Like the Elixir function, it
looks up the application's `priv/` directory by name.

```erlang
-module(parcel).
-export([deliver/0]).

deliver() ->
    Path = filename:join(code:priv_dir(parcel), "message.txt"),
    {ok, Message} = file:read_file(Path),
    io:put_chars(Message).
```

Save this `dreamvm.toml` beside `rebar.config`. The `entry` belongs to the
project, and the `beam_projects` table tells DREAM to compile it with rebar3.

```toml
[project]
name = "parcel"
runtime = "otp"
start_apps = ["parcel"]
entry = "parcel:deliver/0"

[[project.beam_projects]]
kind = "rebar3"

[build]
snapshot = true
```

**Build either version.** From the project directory, copy the executable
to a fresh directory and ask it to deliver the message.

```sh
dreamvm build
release_dir=$(mktemp -d)
cp build/parcel "$release_dir/"
(cd "$release_dir" && ./parcel run)
```

```text
Delivered by Parcel.
```

The only file you put in that directory was `parcel`, yet it found the message
you wrote before the build. The application's ordinary file read found the
copy in the embedded archive. You can ship a whole directory of templates
this way and keep files that change, such as uploads, in writable storage
on the host.

## What travels in the executable

```mermaid
flowchart LR
    build["dreamvm build"] --> bin["build/parcel (native executable)"]
    bin --> runtime["DREAM runtime and OTP / Elixir libraries"]
    bin --> app["Embedded app archive: .beam modules, .app metadata, priv/"]
    bin --> snap["Optional boot snapshot: prepared code and heap data"]
    build --> notices["Generated project: .dreamvm/notices/"]
    notices --> files["NOTICE and THIRD-PARTY-NOTICES"]
```

Cargo links any native Rust components into the executable as well. You can
see that arrangement in the [token service example](../../../examples/13-single-binary-and-ops/README.md),
where an Elixir supervisor starts a Rust worker. If you're collecting notices
for a release, run `dreamvm build --eject build/assembled` to keep the
generated project. Its `.dreamvm/notices/` directory holds the attribution
files separately from the executable you copied.

## What the boot snapshot saves

The archive gives Parcel its files. Before it can call the entry function,
the VM also needs to turn compiled `.beam` modules into instructions it can execute.
A **boot snapshot** lets each instance reuse module preparation that DREAM
did once on the build machine. It carries prepared instructions, constants,
and boot heap data in read-only pages that the operating system can share
between instances. Each instance still owns its processes and mailboxes.

Think of a database pool. The code that opens a connection can travel in
the snapshot, while the connection belongs to the host where the application
runs. Open the pool at application startup, along with any listening sockets
the service needs. A module load hook that leaves a live OS resource open can
prevent capture.

Parcel's explicit `snapshot = true` makes a capture error fail the build,
as does passing `--snapshot`. If you omit the setting and leave capture at
its default, DREAM tries to prepare a snapshot and can fall back to bundling
the modules alone. You can also disable capture for a single build.

## Measure the difference yourself

From the project directory, build a second copy with only the snapshot setting
changed, then time a delivery with each one.

```sh
dreamvm build --no-snapshot --output build/parcel-no-snapshot
ls -lh build/parcel build/parcel-no-snapshot
time ./build/parcel run
time ./build/parcel-no-snapshot run
```

Both copies should deliver the same message. Compare the elapsed times, then
swap the order and try again. You're timing a whole invocation, from launching
the VM to reading the asset and exiting. For a service, time the first
successful request on the deployment host so the measurement includes work
such as opening the database pool.

Keep the original executable for comparison as you
[choose code generation and trim the bundle](02-codegen-shaking-and-cross-builds.md).
If your next destination is a service manager, take the copied binary straight
to [production daemons and releases](03-production-daemons-and-releases.md).
