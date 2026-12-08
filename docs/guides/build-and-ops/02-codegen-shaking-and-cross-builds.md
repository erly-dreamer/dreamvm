# Code generation, tree-shaking, and cross-builds

Build a Parcel executable for the CPU and operating system where you'll
deploy it. You'll compare just-in-time and ahead-of-time builds, keep
handlers that only production configuration names, and run the smaller
binary on its target.

Try the following builds from the [Parcel project](01-single-binary-and-snapshots.md).
If your entry point is a Rust `main`, you can also
[package an application from Cargo](#package-beam-code-from-cargo).

## Choose when functions become native code

```sh
dreamvm build --codegen jit --output build/parcel-jit
dreamvm build --codegen aot-only --output build/parcel-aot
./build/parcel-aot doctor --compat
./build/parcel-aot run
```

In the compatibility report, look for `jit` and `aot`. On an x86-64 or
AArch64 build with Parcel's default server features, the second binary reports
`jit: false` and `aot: true`. It can still deliver the message because the
build linked native code for eligible functions and the VM can interpret the
rest.

| Build option | When to use it |
| --- | --- |
| `--codegen jit` (default) | Start with the interpreter and let the just-in-time compiler compile hot functions while the service runs. The default `server` feature preset includes that compiler. |
| `--codegen aot` | Compile eligible functions ahead of time. With the server preset, code you load later can still use the JIT. |
| `--codegen aot-only` | Link ahead-of-time code and omit the runtime JIT. Use this when the target restricts executable memory allocation. |
| `--codegen aot-closed` | Allow direct native calls between modules in a fixed release. Rebuild and replace the executable when those modules change. |

For an interpreter-only comparison on Parcel, add
this profile to `dreamvm.toml`. Here `codegen = "jit"` skips ahead-of-time
compilation, while the explicit feature list leaves the runtime compiler out
of the binary. The interpreter is part of `beam-std`.

```toml
[profiles.interpreted.build]
codegen = "jit"
runtime_features = ["beam-std"]
```

```sh
dreamvm build --profile interpreted --output build/parcel-interpreted
./build/parcel-interpreted doctor --compat
./build/parcel-interpreted run
```

Check that both code-generation capabilities are false. This smaller feature
list also drops server facilities such as distribution, so use a workload
that both binaries can run. `--profile` selects DREAM settings (normally
`prod` for builds). Cargo's optimization profile has its own setting,
`[rust] cargo_profile`, which defaults to `"release"`.

## Keep a module that only production calls

Suppose Parcel chooses a delivery handler from a configuration file.
In Erlang, `apply(Module, deliver, [Parcel])` calls that handler. In
Elixir, the same call is `apply(module, :deliver, [parcel])`. Both pass the
module, function name, and argument list at runtime, so the build can't
tell which handler you'll need from a name that exists only in deployment
configuration.

Tree-shaking starts with roots such as the entry module, application start
callbacks, and the applications in `start_apps`. It follows imports and
module names present as atoms in the code and its literals. A call through
`apply/3` with a literal module name can therefore keep the module on its
own. For a name supplied from outside, edit the existing `[build]` table to
give the build another starting point.

```toml
[build]
shake = "modules"
keep_modules = ["Elixir.MyApp.Handlers.*", "my_app_handler_*"]
```

The first prefix keeps Elixir modules such as `MyApp.Handlers.Postal` under
their compiled names. The second keeps Erlang modules such as
`my_app_handler_postal`. Use the prefixes your application ships, or name
an individual module exactly. DREAM also follows its references.

```sh
dreamvm build --shake none --output build/parcel-full
dreamvm build --shake modules --output build/parcel-small
ls -lh build/parcel-full build/parcel-small
./build/parcel-small run
```

Parcel should still find its message. For a service with selectable adapters,
run a delivery through each configured carrier using the smaller executable.
If one fails with an undefined module or function, repeat the same call on
the full build before changing the keep list. The default `none` keeps all
modules. Try `deep` when you can also give up documentation and nonessential
debug chunks. Keep `modules` when you use that information for diagnosis.

## Build for the host that will run it

A Rust target triple identifies the CPU, operating system, and ABI (the
interface between native code and the host). For example,
`x86_64-unknown-linux-musl` selects 64-bit x86 Linux with the musl C
library. Keep a separate output name so you can still run the original
binary on your build machine.

```sh
rustup target add x86_64-unknown-linux-musl
dreamvm build --target x86_64-unknown-linux-musl --output build/parcel-linux-musl
```

`rustup target add` supplies Rust's target libraries. Install a linker and
any C compiler, target libraries, or SDK your native dependencies need, and
configure Cargo to use them. Mix or rebar3 still runs on the build machine.
Native AOT object emission supports x86-64 and AArch64. Check that the
application and each native dependency support your chosen target.

To keep a choice for Linux musl builds, add an overlay to the manifest. This
one selects the system allocator for that target family.

```toml
[targets.linux-musl.build]
allocator = "system"
```

Inspect the selection with
`dreamvm config effective --profile prod --target x86_64-unknown-linux-musl`.
In CI, pass `--locked` with your project's lockfiles in place. Copy the
result to a compatible host or container and run `./parcel-linux-musl run`
there. The same delivery now checks the native link and the packaged assets
on the machine that matters. For other target overlays and Cargo drivers,
use the [configuration reference](../../reference/configuration.md) and the
[build command reference](../../reference/cli/project-and-dev.md#assemble-an-executable-dreamvm-build).

## Package BEAM code from Cargo

When a Rust binary owns startup, Cargo can compile the BEAM part whenever its
sources change. Try this in a fresh `cargo new parcel-rules` project, with
Erlang's compiler (`erlc`) on the build machine. Add the SDK to the existing
dependency table in `Cargo.toml` and give the build script its own dependency.

```toml
[dependencies]
dreamvm = "0.1"

[build-dependencies]
dreamvm-build = "0.1"
```

Save a small Erlang module as `fee.erl` beside `Cargo.toml`. Its one exported
function charges two units per item.

```erlang
-module(fee).
-export([total/1]).
total(Items) -> 2 * Items.
```

In `build.rs`, name the OTP application and tell Cargo which source to
compile. `OUT_DIR` is Cargo's private output directory for this build.

```rust,no_run
fn main() -> Result<(), Box<dyn std::error::Error>> {
    dreamvm_build::ErlangApp::new("parcel_rules", "0.1.0")
        .source("fee.erl")
        .pack_to_out_dir("parcel_rules.zip")?;
    Ok(())
}
```

If you already have a project under `beam/parcel_rules/`, replace the
`ErlangApp` call inside `main` with the builder for that project's tool.
For a rebar3 application, put the same `fee.erl` in its `src/` directory.
If it's a fresh project, create its asset directory with
`mkdir -p beam/parcel_rules/priv` so rebar3's build has a valid `priv/` link.
Point `RebarApp` at the directory containing `rebar.config`.

```rust
# fn pack() -> Result<(), Box<dyn std::error::Error>> {
dreamvm_build::RebarApp::new("beam/parcel_rules")
    .name("parcel_rules")
    .pack_to_out_dir("parcel_rules.zip")?;
# Ok(())
# }
```

For a Mix application named `:parcel_rules` at version `0.1.0`, save the
equivalent rule in its `lib/fee.ex`.

```elixir
defmodule Fee do
  def total(items), do: 2 * items
end
```

Point `MixApp` at the directory containing `mix.exs`. Both builders write
the same archive filename, so the Rust embedding step works for either one.

```rust
# fn pack() -> Result<(), Box<dyn std::error::Error>> {
dreamvm_build::MixApp::new("parcel_rules", "0.1.0")
    .project_dir("beam/parcel_rules")
    .pack_to_out_dir("parcel_rules.zip")?;
# Ok(())
# }
```

Let `src/main.rs` embed the archive and call the rule in a script sandbox.
Use `"fee"` for the Erlang module or `"Elixir.Fee"` for the compiled Elixir
module. The one-element Rust tuple supplies the single argument.

```rust,ignore
use dreamvm::sandbox::ScriptSandbox;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rules = include_bytes!(concat!(env!("OUT_DIR"), "/parcel_rules.zip"));
    let mut vm = ScriptSandbox::builder().with_app_zip_bytes(rules).build()?;
    let fee: i64 = vm.eval_call("fee", "total", (3_i64,), 20_000)?;
    println!("{fee}");
    Ok(())
}
```

`cargo run` should print `6`, the fee for three items. Change the rate in
`fee.erl` or `fee.ex` and run it again. Cargo reruns the build script, so
the fee now comes from the updated rule inside your Rust executable.
For a Gleam project, `GleamApp` packages the compiled application as well.
The [tenant rules example](../../../examples/05-sandboxed-tenant-rules/README.md)
shows the same handoff with multiple modules.

For a CLI-assembled service, you can now take the binary you tested on its
target and [put it under a service manager](03-production-daemons-and-releases.md).
