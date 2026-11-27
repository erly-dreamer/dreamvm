# Use Erlang and Rust with DREAM

DREAM runs Erlang modules directly, embeds Erlang inside Rust binaries, and
assembles rebar3 applications alongside linked Rust crates into one standalone
executable. Erlang code can call Rust directly through `#[bif]` functions or
supported Rustler NIFs, and can start and supervise Rust services through
`dreamvm_native:spawn_link/2,3`.

## Package a rebar3 project with `dream.toml`

Add a unified `dream.toml` at your rebar3 project root (or run `dreamvm init`
to generate one):

```toml
[project]
name = "catalog"
runtime = "otp"
beam = { kind = "rebar3", project = "services/catalog" }
start_apps = ["catalog"]

[rust]
manifest = "native/Cargo.toml"
companion_modules = ["catalog_native"]
```

Build and run the assembled executable:

```console
dreamvm build --locked --output dist/catalog
./dist/catalog daemon --start catalog
```

`dreamvm build` invokes rebar3, bundles the resolved OTP application graph and
`priv` assets, links your Rust crates, and synthesizes companion `.beam` stubs
for modules listed in `[rust] companion_modules` so `code:which/1` and
`erlang:function_exported/3` find them like ordinary BEAM modules. See
[Application assembly](assembly.md) and
[Configuring DREAM with `dream.toml`](configuration.md).

## Call Erlang from Rust

[Calling BEAM](../../examples/calling-beam/) shows typed imports and dynamic
calls from Rust into a loaded Erlang module.
[Embedded rules](../../examples/embedded-rules/) compiles and packages Erlang
source from a Rust build and calls back into a linked Rust `#[bif]` helper. See
[Call BEAM code from Rust](calling-beam-from-rust.md) and
[Typed imports](imports.md) for the full Rust-to-BEAM call patterns.

## Call Rust functions from Erlang

Link a Rust crate defining `#[bif]` or `#[bif(typed)]` callbacks (or supported
Rustler 0.37.4 NIFs) and call them as ordinary `Module:Function(Args)` calls
from Erlang:

```erlang
{ok, Fee} = order_rules:service_fee(1000, gold).
```

Use `#[bif]` for short bounded operations, `#[bif(..., typed, schedule = "dirty_cpu" | "dirty_io")]`
for bounded heavy CPU or blocking I/O helpers, and a Rust service when Rust
needs owned state, a mailbox, or async tasks. See
[Call Rust from BEAM code](calling-rust-from-beam.md) and
[Native functions](native-functions.md).

## Start a compiled Rust service from Erlang

Register a service factory in Rust with `dreamvm::register_service!` and start
it from an Erlang process or OTP supervisor with `dreamvm_native:spawn_link/2,3`:

```erlang
{ok, Pid} = dreamvm_native:spawn_link(my_worker_factory, {init, 0}, my_worker),
{ok, Reply} = gen_server:call(my_worker, {compute, 42}).
```

`spawn_link/3` takes `(Type, Arguments, Name)`. The two-argument form uses
`Type` as the registered name. Arguments remain Erlang terms, including nested
resources and closures; the factory decides which arguments it accepts. The
child links to the caller, and `{ok, Pid}` is returned after initialization and
readiness. Initialization and admission failures return `{error, Reason}`. An
occupied name returns `{error, {already_started, Owner}}`; an unknown factory
type raises `{unknown_native_type, Type, KnownTypes}`.

From Rust, you can also start supervised services directly through `Node`,
`ServiceSpec`, and `SupervisorSpec`; see [Supervision](supervision.md).

## Develop and compare with OTP

Run `dreamvm dev` inside your rebar3 project to watch `.erl` and Rust files
together with live code reload; see
[Interactive development and hot reload](dev-workflow-and-hot-reload.md).

To verify BEAM compatibility, run the same compiled `.beam` files and inputs on
both DREAM and the `mise.toml`-pinned C BEAM. See
[Test from BEAM](testing-from-beam.md) and
[Test from Rust](testing-from-rust.md) for EUnit, Common Test, and differential
oracle workflows.
