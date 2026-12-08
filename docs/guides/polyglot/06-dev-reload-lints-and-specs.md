# Reload a mixed project and check its boundaries

Edit a Rust function and call it again from the same Elixir or Erlang shell to see
which version is running. Before you ship the change, check the Rust code
for operations that can block a scheduler and the compiled BEAM modules
for mismatched types and missing callbacks.

## Watch a Rust edit reach IEx or the Erlang shell

You'll need DREAM, Rust, and OTP (Erlang's runtime and standard libraries)
on a Unix development machine. Choose the shell you want to keep open.

**Elixir.** From a clone of the DREAM repository, start the
[webhook application](../../../examples/07-rust-bifs-and-rustler-nifs/README.md).
Install Elixir for Mix, its build tool. In a Mix app, `dreamvm dev` opens
IEx.

```sh
cd examples/07-rust-bifs-and-rustler-nifs
dreamvm dev
```

Save the current digest in IEx, Elixir's interactive shell.

```elixir
[before] = :webhook_fast_bif.digest_batch(["mug"])
```

**Erlang.** To try the same function with rebar3 (Erlang's build tool),
start in the root of a DREAM clone. Create a new `webhook` app beside the
clone and give it the example's Rust source and dependencies.

```sh
webhook_src="$PWD/examples/07-rust-bifs-and-rustler-nifs/native/webhook_bifs/src/lib.rs"
cd ..
rebar3 new app webhook
cd webhook
cargo new --lib native/webhook_bifs
cp "$webhook_src" native/webhook_bifs/src/lib.rs
cargo add --manifest-path native/webhook_bifs/Cargo.toml dreamvm@0.1 hex@0.4 hmac@0.12 sha2@0.10
dreamvm init
dreamvm dev
```

Save the digest in the Erlang shell.

```erlang
[Before] = webhook_fast_bif:digest_batch([<<"mug">>]).
```

**In either project**, open `native/webhook_bifs/src/lib.rs` in your editor
and change `hex::encode` to `hex::encode_upper` inside `digest_batch`.
Save the file. Once the terminal reports the reload, compare the two
digests and inspect the loaded generation in the shell you kept open.

```elixir
[updated] = :webhook_fast_bif.digest_batch(["mug"])
updated == String.upcase(before) and updated != before
# true
DreamVM.code_info("webhook_bifs")
```

```erlang
[Updated] = webhook_fast_bif:digest_batch([<<"mug">>]),
true = (Updated =:= string:uppercase(Before) andalso Updated =/= Before).
dreamvm:code_info(<<"webhook_bifs">>).
```

The shell still holds the first digest, while the second call ran the new
Rust code. Restore `hex::encode` and save to get the lowercase result back.

Edits to the Mix project's Elixir source also reload in this session.
`dreamvm dev` recognizes rebar3 and Gleam projects too. In a project where
the Rust executable starts the VM, the command runs the binary and watches
its sources. Editing the host itself requires a new process.

## Describe what can survive a Rust reload

A *leaf* is a Rust library the dev session can rebuild separately from the
host executable. Collect the service's state in a Rust `struct` (a record
with named fields). Use `#[derive(...)]` to generate the implementations
that encode, decode, and describe that state for migration. The service
name must match the one you registered.

```rust
use dreamvm::dev::ReloadableService;
use dreamvm::prelude::*;

#[derive(Encode, Decode, ReloadableService)]
#[reload_service(name = "quote_cache", migrate = true)]
struct QuoteCache {
    default_cents: i64,
}
```

When the layout stays the same, the reload report calls for keeping the
service in place. If the layout changes, `migrate = true` selects migration
between requests. The default selects a supervised child restart. The dev
session currently reports that decision. To carry live state into a new
layout, provide a way to restore the previous value and test it by reading
that value back through the service after the edit.

### Handle a host extension lookup in a leaf

A VM extension is a Rust value the host makes available by type, such as a
connection pool. In an async, fiber (suspendable stack), or thread BIF
(native built-in function), `cx.try_extension::<T>()` looks up the Rust
type named by `::<T>`. In a `Result<Option<T>, ...>`, success can mean
`Ok(Some(value))` for a registered handle or `Ok(None)` for a missing one. The shorter
`cx.extension::<T>()` returns `None` in each case below.

| Lookup result | What the caller can do |
| --- | --- |
| `Ok(None)` | The VM has no value of type `T`. Apply your normal missing-configuration policy. |
| `Err(ExtensionError::UnsupportedInDevReload)` | This call is in a separately loaded leaf. Pass the needed data as a BEAM argument, or link the code that uses the extension into the host. |
| `Err(ExtensionError::VmStopped)` | The VM released its extensions. Let the operation end. |

The error type is `dreamvm::embed::ExtensionError`. A rebuilt library and
its host can give the same Rust type different memory layouts, so a leaf
can't borrow the host value (take a temporary reference without copying it).

### Hand a listening socket to the new host

In a Rust-owned server, bind each listening address through
`take_or_bind_listener`. Call `dreamvm::dev::mark_ready()` once the new
host has claimed **all** its listeners, including any administrative port.

```rust
use std::io;
use std::net::TcpListener;

fn open_listeners() -> io::Result<(TcpListener, TcpListener)> {
    let app = dreamvm::dev::take_or_bind_listener("127.0.0.1:4000")?;
    let admin = dreamvm::dev::take_or_bind_listener("127.0.0.1:4001")?;
    dreamvm::dev::mark_ready();
    Ok((app, admin))
}
```

If a later edit removes the admin port, the new host claims only the app
socket. The ready signal lets the supervisor release the unused listener.
Outside a dev session the helper binds an ordinary socket. The
[dev reload reference](../../reference/rust-sdk/dev-reload.md) covers
listener handoff and stale resource handles.

## Find blocking calls and handle intentional exceptions

From a project with `dreamvm.toml`, run the first command to scan native
Rust sources and run Cargo's type checker. To scan the webhook example's
Rust sources alone and fail on findings, give the checker an explicit path.

```sh
dreamvm check --lint
dreamvm check --lint --deny-lints native/
```

For example, `DVM-L001` flags a blocking sleep inside a fiber, where it
would tie up the scheduler thread. Run `dreamvm check --explain-lint DVM-L001`
for the suggested fix. If a specific operation is intentional, put its
suppression on the flagged line. For an audit timestamp that really needs
the host's wall clock, suppress just the clock lint in a Rust comment.

```rust
let observed_at = std::time::SystemTime::now(); // dreamvm-allow(l021)
```

The rest of the file stays in scope for the check. Read the scan summary
for skipped files, and use the [native lint catalog](../../reference/native-lints.md)
to look up another finding.

## Check specs and behaviours across modules

Run the spec check after editing a callback or its implementation.

```sh
dreamvm check --specs
```

DREAM compiles the BEAM project and checks declarations across its compiled
modules. For instance, if a behaviour (a callback interface) requires
`quote/1`, the implementing module must export it. If both sides declare
types, a callback that promises an integer price and an implementation spec
that promises a binary give the checker a mismatch to report.

| Declaration | Erlang | Elixir |
| --- | --- | --- |
| Required callback | `-callback quote(binary()) -> integer().` | `@callback quote(binary()) :: integer()` |
| Implementation | `-behaviour(pricing).` | `@behaviour :pricing` |
| Implementation's return type | `-spec quote(binary()) -> integer().` | `@spec quote(binary()) :: integer()` |

The verifier resolves remote types by looking up types defined in another
module. To check a particular build, pass its `ebin` directory (the folder
containing the compiled `.beam` modules) to `dreamvm check --specs`. An
explicit path skips compilation, so rebuild after editing a spec. Use a
test call to check the actual value your Rust or BEAM function returns.
