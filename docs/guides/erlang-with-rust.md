# Use Erlang and Rust with DREAM

DREAM runs Erlang modules from Rust and assembles BEAM applications into a
single executable. Erlang can start a linked Rust service supplied by a
compiled factory in the runtime.

## Call Erlang from Rust

[Calling BEAM](../../examples/calling-beam/) shows typed imports and dynamic
calls from Rust into a loaded Erlang module. [Embedded rules](../../examples/embedded-rules/)
compiles and packages Erlang source from a Rust build. Both keep ordinary
BEAM calls on the selected runtime.

For an existing rebar3 project, add a `[[beam_projects]]` entry to
`dream.build.toml`:

```toml
[runtime]
profile = "otp"

[[beam_projects]]
kind = "rebar3"
project = "services/catalog"
```

`dreamvm build` runs the producer and bundles its application graph. See
[Application assembly](assembly.md) for lock handling, source paths, and
compatibility commands.

## Start a compiled Rust service from Erlang

Use the factory type supplied by your runtime and an atom for the registered
process name:

```erlang
{ok, Pid} = dreamvm:spawn_native(dreamvm_os_mon_disksup, [], my_disk_monitor).
```

`spawn_native/3` takes `(Type, Arguments, Name)`. The two-argument form uses
`Type` as the name. Arguments remain Erlang terms, including nested resources
and closures; the factory decides which arguments it accepts. The child links
to the caller, and success is returned after initialization and readiness.
Initialization and admission failures return `{error, Reason}`. An occupied
name returns `{error, {already_started, Owner}}`; an unknown factory type
raises `{unknown_native_type, Type, KnownTypes}`.

This starts compiled Rust process factories installed by the runtime. It does
not enable BEAM-callable Rust function, BIF, or Rustler registration. Rust
callers can continue to start services through `Node` and `ServiceSpec`.

## Compare with OTP

Run the same committed `.beam` and input under DREAM and the `mise.toml`
pinned C BEAM. [Test from Rust](testing-from-rust.md) explains the fixture
pattern. The former Erlang interop example with a BEAM-started Rust server is
retained in Git history; it is not a current selected runtime example.
