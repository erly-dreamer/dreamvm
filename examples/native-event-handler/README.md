# Implement an OTP event handler in Rust

**Why this matters.** Existing Erlang and Elixir applications already use OTP
behaviors like `gen_event` to fan out telemetry, audit logs, and system events.
DREAM lets you implement those callback modules directly in Rust so OTP's real
`gen_event` process owns the event loop, crash isolation, and handler
lifecycle, with no extra wrapper process or serialization hop.

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`src/main.rs`](src/main.rs) | **DREAM / Domain Code & Entrypoint** | Linked `#[bif]` callbacks (`init/1`, `handle_event/2`, `handle_call/2`, `terminate/2`) for `gen_event` plus the host driver |
| [`tests/otp_counterpart.rs`](tests/otp_counterpart.rs) | **Test Scaffolding** | Differential test comparing the Rust handler on DREAM against a committed Erlang fixture on stock OTP |
| [`Cargo.toml`](Cargo.toml) | **Build Scaffolding** | Manifest depending on `dreamvm` (`full` profile) and `dreamvm-test` for the OTP differential |

OTP's `gen_event` process owns the event loop and handler state. This example
supplies its callback functions as linked Rust `#[bif]` declarations under
`native_event_handler`. There is no Rust service process or BEAM wrapper for
the handler.

```console
DREAM_OTP_ROOT="$(mise where erlang)" \
cargo run --manifest-path examples/native-event-handler/Cargo.toml
```

The output includes:

```text
event state: same_pid=true count=1
normal removal: true
callback error: handler_removed=true manager_alive=true
shutdown: Drained
```

The handler stores its integer counter in the BEAM state argument. `init/1`
returns `{ok, State}`, `handle_event/2` returns `{ok, NewState}`, and
`handle_call/2` returns `{ok, Reply, State}`. Its inspection reply contains the
actual event-manager PID. Normal removal calls `terminate/2` and returns that
same PID and final count.

Note: this example intentionally exercises the low-level `CoreBifEnv` `#[bif]`
API (`BifVal`, `env.self_pid`, and `encode_to_bif_ctx`) to operate directly
inside the `gen_event` manager process. For higher-level typed Rust services
and native callbacks, start with [Native counter](../native-counter/) and the
[native functions guide](../../docs/guides/native-functions.md).

The second handler raises `error:badarg`. OTP removes only that handler,
passes its caught exception and original state to `terminate/2`, and keeps
the manager alive. A small Rust termination counter verifies that the error
hook actually runs; it does not hold handler state. OTP retains its ordinary
crash reporting, so an error report can accompany the output above.

Generated imports are isolated operator calls into the real OTP event manager.
The Rust callback itself runs inside that manager's original process. The
example depends only on `dreamvm`; filesystem OTP libraries supply
`gen_event` and its ordinary dependencies. The VM starts the `kernel`
application, so OTP's crash report for the failing handler goes through a
configured `logger`, as on a booted `erl`.

`erlang:function_exported/3` sees the linked public callbacks, including the
optional `terminate/2` hook. A BIF declaration does not make a complete loaded
BEAM module: this example does not claim `code:ensure_loaded/1` or
`module_info/0,1` support for its handler module.

Run its stock OTP differential:

```console
mise exec -- cargo test --manifest-path examples/native-event-handler/Cargo.toml
```

The stock handler is a committed real BEAM fixture loaded only by the OTP
counterpart. DREAM never loads that fixture, so it cannot substitute for the
Rust implementation.

See [Call Rust from BEAM code](../../docs/guides/calling-rust-from-beam.md) for
native callback authoring and [native functions](../../docs/guides/native-functions.md)
for the scoped argument and result APIs.
