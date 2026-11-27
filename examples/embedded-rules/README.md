# Embed a BEAM application in a Rust binary

**Why this matters.** You can ship an Erlang module inside a standalone Rust
binary with no Erlang installation needed at runtime. Cargo compiles the Erlang
code at build time and packages it into the executable. This is useful for
embedding business rules, configuration logic, or validation in Erlang so the
rules can change without editing Rust source; rerun `cargo build` to compile
updated rules into the embedded bundle.

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`beam/order_rules.erl`](beam/order_rules.erl) | **BEAM Domain Code** | Erlang pricing and discount rules calling back into the Rust service and linked fee BIF |
| [`beam/embedded_rules.app`](beam/embedded_rules.app) | **BEAM App Metadata** | Minimal OTP `.app` resource descriptor for the embedded Erlang module |
| [`src/main.rs`](src/main.rs) | **DREAM / Rust Domain Code & Entrypoint** | Linked `#[bif]` fee helper, `DiscountRules` Rust service, typed imports, and same-pid call walkthrough |
| [`build.rs`](build.rs) | **Build Scaffolding** | Invokes `erlc` and packs `beam/` into an embedded bundle with `dreamvm-build` |
| [`tests/smoke.rs`](tests/smoke.rs) | **Test Scaffolding** | Runs the built binary in a clean directory with a cleared environment to prove zero runtime Erlang dependency |
| [`Cargo.toml`](Cargo.toml) | **Build Scaffolding** | Manifest depending on `dreamvm` (runtime) and `dreamvm-build` (build-time only) |

This example keeps a small Erlang rules application beside its Rust host. Cargo
compiles the Erlang module, packages its `ebin` directory with the same
deterministic packer used by `dreamvm build`, and includes the archive in the
Rust executable. At runtime, Rust calls `order_rules:quote/2` through a typed
import. The Erlang function calls a registered typed Rust service and returns a
`Quote` value. The service queues its discount request to its own mailbox,
then returns `TypedCallReply::import` with its generated prepared call to
suspend that callback. BEAM receives
that request as the same service pid, calls the linked application Rust
`#[bif]` fee helper, and retains the discount in the process dictionary.
The one-shot Rust continuation checks the pid and replies to the original
caller. Other service callbacks wait until that continuation finishes.

An isolated typed `last_quote` query reads a fresh process's dictionary. The
service starts from `ServiceSpec::typed` and initializes on its first call:
that callback returns `TypedCallReply::import` with a generated
`#[import(process)]` call to `initialize_discount/0`, so BEAM seeds the
service's own dictionary and invokes the same linked Rust fee helper. Its
continuation checks the pid, marks the service initialized, and chains the
discount import the call came for. The caller waits for that reply, and later
callbacks wait until both imports finish.

The executable uses DREAM's `minimal` runtime profile because this application
needs only modules and BIFs implemented by the VM. It does not carry OTP's
library applications. An application that calls `gen_server`, `application`, or
another OTP module should supply an OTP runtime archive with
`RuntimeBundle::otp`, or use `dreamvm build` to assemble the runtime and
application together.

There are two DREAM dependencies, each with one job:

- `dreamvm` is the runtime SDK used by the application.
- `dreamvm-build` is a build dependency that compiles and packages the Erlang
  application via `dreamvm_build::ErlangApp`. It does not enter the runtime
  dependency graph.

`build.rs` resolves `erlc` through `dreamvm_build::ErlangApp` while Cargo builds
the project (`DREAMVM_OTP_ROOT` overrides the Erlang installation when needed).
The compiler is a build prerequisite, not a runtime dependency.

## Run it

Install the Rust and OTP versions pinned by DREAM, then run the example from
the repository root:

```console
mise install
mise exec -- cargo run --manifest-path examples/embedded-rules/Cargo.toml
```

Expected output:

```text
quote: net=100 service_fee=10 total=110
async: same_pid=true dictionary=true unread=7 total=110
thread: same_pid=true dictionary=true unread=7 total=110
```

The smoke test copies only the built executable to a clean directory, clears
its environment, and checks the exact output. No Erlang installation or loose
application file is available to that process:

```console
mise exec -- cargo test --frozen \
  --manifest-path examples/embedded-rules/Cargo.toml
```

Read [`build.rs`](build.rs) for the build-time path, then
[`src/main.rs`](src/main.rs) and [`beam/order_rules.erl`](beam/order_rules.erl)
for the runtime call in each direction. The BEAM rule bounds its wait for the
registered Rust service and raises `discount_rules_timeout` before the host
call deadline if no reply arrives.

## Keep the original process across a BEAM call

An isolated `last_quote` query loads the bundled module before service
initialization. The first quote then uses a plain typed import and its
isolated BEAM process.

`async_quote` and `thread_quote` send two messages to their own pid: an unrelated
`left` message and a `quote_request`. Each then calls `quote_in_process/0`
through its generated process import. Erlang selectively receives the request,
calls the Rust service, which runs its own BEAM discount and linked fee helper,
stores the quote in the process
dictionary, and sends `quote_ready` to itself.

The generated wrapper decodes the Erlang caller's pid and quote. Rust checks
the original pid and dictionary, and receives the untouched `left` message
before `quote_ready`. The thread version also checks that it returns on its original OS thread. Both catch a negative quote's
`function_clause` with `apply_caught`, then continue using the same context.
The output test checks every observed value.

This embedded runtime explicitly loads the application modules. Linking a
Rust helper provides its implementation; loading its BEAM module makes the
call available. The helper's Erlang stub raises `nif_not_loaded`, so a successful quote also
proves that the linked Rust implementation ran. This synchronous native
callback computes a fee and returns; it does not suspend or enter BEAM again.

The Async and Thread quote callers use `#[import(process)]` as well. Generated
functions take an exclusive context instead of a Node and timeout, decode their
success value, and preserve the caller's PID, unread mail and dictionary. A
Thread caller uses the generated `_blocking` sibling and returns on its original
OS thread. Borrowed arguments encode and retire before the async wrapper returns
its future. Dropping an active call cancels that original process.

The discount callback uses `discount_in_process_prepare(context)` and
`TypedCallReply::import`. Preparation ends its borrowed callback scope; the
owned action retains the original state and reply capability until BEAM
returns the decoded discount. Other callbacks wait during that call.

An uncaught BEAM exception terminates the applying process. Dropping a
dispatched async apply future before it returns also terminates that process,
including when its result was published concurrently. Later context operations
refuse. Use `apply_caught` to handle exceptions and keep running; use an isolated
`Node::eval` or typed import when a separate caller is what you need.

## What to read next

- [Embedded Elixir](../embedded-elixir/) for the Elixir version with hot reload
- [Calling BEAM](../calling-beam/) for isolated typed imports and eval
- [Call BEAM code from Rust](../../docs/guides/calling-beam-from-rust.md) for the
  process-owned and isolated call choices
- [Process homes](../../docs/reference/rust-sdk/process-homes.md) for apply,
  receive, exception and cancellation contracts
