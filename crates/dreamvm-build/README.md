# dreamvm-build

Compile Erlang, Elixir, or Gleam modules alongside a Rust crate and put the
result in your executable. Cargo runs a file called `build.rs` before it
compiles your Rust code. If you already build with Mix or Rebar3, that script
can hand your existing project to its usual build tool.

## Bundle an Erlang module

In a Rust binary crate, add this section to `Cargo.toml`.

```toml
[build-dependencies]
dreamvm-build = "0.1"
```

Install the Erlang compiler on your build machine. You can point
`DREAMVM_OTP_ROOT` at its installation. Create `beam/trail.erl` with a
function that returns the name of a trail as a binary.

```erlang
-module(trail).
-export([name/0]).

name() -> <<"ridge">>.
```

Place `build.rs` beside `Cargo.toml`. Here `trails` is the application name
and `trail` is the module it contains.

```rust
use dreamvm_build::ErlangApp;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    ErlangApp::new("trails", "1.0.0")
        .source("beam/trail.erl")
        .pack_to_out_dir("trails.zip")?;
    Ok(())
}
```

In `src/main.rs`, include the archive from Cargo's build output directory.

```rust
fn main() {
    let trails = include_bytes!(concat!(env!("OUT_DIR"), "/trails.zip"));
    println!("Bundled {} bytes of trail code", trails.len());
}
```

Run `cargo run` to see the size of the archive inside your binary. It contains
the compiled module and an application descriptor, so the Erlang compiler is
only needed at build time. Editing `beam/trail.erl` tells Cargo to rebuild it.

## Package an existing project

| What you have | Build helper |
| --- | --- |
| Erlang source files | `ErlangApp::new(name, version)` accepts individual sources and header directories. |
| A Rebar3 project | `RebarApp::new(project_dir)` builds the project containing `rebar.config`. |
| A Gleam project targeting Erlang | `GleamApp::new(name, version).project_dir(dir)` builds from `gleam.toml`. |
| An Elixir Mix project | `MixApp::new(name, version).project_dir(dir)` builds from `mix.exs`. |
| A compiled OTP application | `pack_application(name, version, root)` returns archive bytes from `ebin/` and optional `priv/` data. |

Use the [application assembly guide](https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/build-and-ops/01-single-binary-and-snapshots.md)
to run packaged modules with DREAM. The [build API reference](https://docs.rs/dreamvm-build/0.1)
covers compiler discovery, archive validation, and build errors.
