# Getting the source

DREAM is built from source. Crates are not published to crates.io yet and there
are no prebuilt archives, so the first step is always a checkout.

The one thing to get right up front: **DREAM needs a second repository, `erly`,
checked out beside it.** DREAM's workspace refers to erly's crates by relative
path, so a checkout in the wrong place produces a build failure that does not
obviously point at the cause.

## Clone both repositories

```console
git clone https://github.com/dreamvm/dreamvm.git
git clone https://github.com/dreamvm/erly.git
```

They must end up as siblings:

```text
parent/
├── dreamvm/     <- you build here
└── erly/        <- referenced as ../erly/
```

Cloning erly *inside* `dreamvm/` does not work.

## Install the toolchains

DREAM pins exact versions of Rust, Erlang, Elixir, and Gleam so that
differential tests and fixture generation run against a known reference.
[`mise`](https://mise.jdx.dev) is the version manager that installs them; it
reads `mise.toml` at the repository root.

```console
cd dreamvm
mise install
mise current
```

`mise current` prints what is actually active, which is the first thing to
check when a build fails in a way that suggests the wrong compiler.

Building the default CLI compiles the Erlang and Elixir standard libraries
*into* the binary, which is why those toolchains are needed at build time. The
resulting executable does not need them at run time.

You will also see `just` in build and test instructions. It is a command
runner, like `make` with better ergonomics; `justfile` at the repository root
holds the canonical recipes. Install it from your package manager if a `just`
command reports "command not found".

## Run something

The smallest useful check is the native counter example. It needs only Rust —
no Erlang or Elixir code is involved:

```console
cargo run --manifest-path examples/native-counter/Cargo.toml
```

```text
count: 50
shutdown: Drained
```

That output means a DREAM VM started inside a Rust program, ran a typed Rust
service as a real process, called it, and shut down cleanly.

To check the full build including the bundled BEAM stdlibs:

```console
cargo build --release -p dreamvm-cli
./target/release/dreamvm --version
./target/release/dreamvm doctor
```

`doctor` inspects the runtime embedded in the executable and your local node
prerequisites, and reports what it finds.

## If something goes wrong

[Troubleshooting](troubleshooting.md) covers the common build failures —
missing erly, toolchain mismatches, and the `RUSTUP_TOOLCHAIN` override that
can silently win over `rust-toolchain.toml`.

## Where to go next

Pick the door that matches what you already know:

- **You know Rust, not the BEAM** → [Coming from Rust](coming-from-rust.md),
  then [your first DREAM service](getting-started.md).
- **You know Erlang or Elixir, not Rust** →
  [Coming from Erlang or Elixir](coming-from-beam.md), then
  [Elixir with Rust](elixir-with-rust.md) or
  [Erlang with Rust](erlang-with-rust.md).
- **You are evaluating DREAM** → [Why DREAM](../concepts/why-dream.md) and
  [what works end-to-end today](../reference/what-works.md).

For putting `dreamvm` on your `PATH` and the release-tree layouts, continue to
[Installing DREAM](install.md).
