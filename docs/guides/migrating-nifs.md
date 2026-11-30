# Migrating Rustler NIFs

DREAM provides both a typed DREAM-native `#[bif]` surface and a bounded
Rustler 0.37.4 compatibility shim. Both paths statically link Rust crates into
your application executable rather than loading dynamic `.so` files in
production; Rustler wrappers still activate their callbacks through
`erlang:load_nif/2` for the exact loaded module generation.

## Minimal Rustler crate and `dreamvm.toml`

Keep your existing Rustler source and BEAM `@on_load` wrapper intact. On the
Rust side (`native/webhook_nif/src/lib.rs`):

```rust,ignore
#[rustler::nif]
fn fnv1a_hex(payload: String) -> String {
    // Same Rustler 0.37.4 source compiles for both stock OTP and DREAM.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in payload.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

rustler::init!("Elixir.WebhookHmac.RustlerNif");
```

On the Elixir side (`lib/webhook_hmac/rustler_nif.ex`), keep the standard
`@on_load` hook that calls `:erlang.load_nif/2`:

```elixir
defmodule WebhookHmac.RustlerNif do
  @on_load :load_nif

  def load_nif do
    path = :filename.join(:code.priv_dir(:webhook_hmac), ~c"native/libwebhook_nif")
    :erlang.load_nif(path, 0)
  end

  def fnv1a_hex(_payload), do: :erlang.nif_error(:nif_not_loaded)
end
```

Once loaded, call it like any ordinary Elixir function:

```elixir
WebhookHmac.RustlerNif.fnv1a_hex("hello")
# => "a430d84680aabd0b"
```

Point `dreamvm.toml` at the Mix project and native crate:

```toml
[project]
name = "webhook_hmac"
runtime = "elixir"
beam = { kind = "mix" }
start_apps = ["webhook_hmac"]

[rust]
manifest = "native/Cargo.toml"
```

When `dreamvm build`, `dreamvm run`, `dreamvm test`, or `dreamvm dev` sees a
workspace crate depending on `rustler`, it patches in DREAM's safe-Rust Rustler
compatibility shim automatically. See the
[Rust BIFs and Rustler NIFs example](../../examples/07-rust-bifs-and-rustler-nifs/README.md)
for a side-by-side runnable project comparing `#[bif(typed)]` and
`#[rustler::nif]`.

## Choose between Rustler and DREAM-native functions

Use DREAM-native `#[bif(typed)]` functions for new DREAM-specific code. Use the
Rustler 0.37.4 compatibility shim when keeping the same Rust source building
and running on standard Erlang/OTP is a concrete requirement.

| Need | Choose | Reason |
| --- | --- | --- |
| One Rust crate must also run on standard Erlang/OTP | Rustler 0.37.4 compatibility shim | Keeps the upstream Rust source and BEAM `@on_load` wrapper unchanged within the supported shim subset. |
| DREAM-specific typed values and process context | DREAM-native `#[bif(typed)]` / `#[bif]` | Uses DREAM's typed codec, adaptive reduction accounting, and scoped VM environment directly. |
| A long-lived Rust service with a pid and mailbox | Native process home | A function call cannot own state across turns or wait for messages. |
| Raw C `erl_nif.h` ABI or dynamic `.so` loading | Separate OS process or stock OTP | DREAM does not load arbitrary C NIF shared objects. |

### Path isolation and scheduling behavior

Normal and dirty Rustler callbacks use separate execution paths so neither
degrades the other:

- **Normal callbacks (`#[rustler::nif]`):** execute directly on the calling
  BEAM process's scheduler thread using a temporary per-call arena, avoiding
  off-scheduler staging overhead. Keep normal bodies short and non-blocking,
  and report long loops with `rustler::schedule::consume_timeslice(env, percent)`
  where appropriate.
- **Dirty callbacks (`schedule = "DirtyCpu"` or `"DirtyIo"`):** detach owned
  inputs from the calling process heap and run to completion under a bounded
  dirty-pool permit off the normal scheduler threads, parking only the calling
  process until the result returns.
- **Shared address space:** both DREAM-native functions and the Rustler shim
  run inside the VM's OS process. Unwinding Rust panics are caught and turned
  into BEAM exceptions, while hard fault isolation against unsafe native code
  still requires a separate OS process.

## Keep a stock OTP oracle and compare against DREAM

Run the unchanged Rustler source and Elixir wrapper on both the `mise.toml`
pinned C BEAM and your assembled DREAM executable. Record probes covering
ordinary terms, errors, dirty work, resource ownership, and cancellation.

For a full differential verification harness, `acceptance/rustler_oracle/`
compiles one shared Rustler 0.37.4 crate for stock OTP (as a `cdylib`) and for
DREAM (statically linked via `dreamvm.toml`), then compares every probe against
pinned OTP:

```console
dreamvm build --manifest acceptance/rustler_oracle/dreamvm.toml --output build/rustler_oracle
cargo xtask check-rustler-oracle --dream-executable ./build/rustler_oracle
```

In the DREAM workspace, `just rustler-oracle` runs the stock OTP oracle check
on its own; pass `--dream-executable ./build/rustler_oracle` to
`cargo xtask check-rustler-oracle` (as shown above) for the full differential
comparison against DREAM.

Compiling the source alone is not a behavioral proof; compare return values,
raised exceptions, resource lifetimes, and tracer events against the pinned OTP
oracle.

See [Interactive development and hot reload](dev-workflow-and-hot-reload.md)
for `dreamvm dev` iteration on `native/*` Rustler crates and
`RustlerPrecompiled` `:force_build` settings,
[Call Rust from BEAM code](calling-rust-from-beam.md) and the
[native functions SDK reference](../reference/rust-sdk/native-functions.md) for
the DREAM-native `#[bif]` surface,
[Rustler compatibility report](../reference/rustler-compatibility-report.md)
for the supported API subset, and
[Known limitations](../reference/known-limitations.md#native-extension-compatibility)
for current deployment boundaries.

## Use a Rustler module as a tracer

A loaded, registered tracer module must provide registered NIFs `enabled/3` and
`trace/5`. BEAM functions with the same names do not qualify. Enable it with
`{tracer, Module, State}` in the options to `erlang:trace/3` or a trace
session. State may be any term and is returned unchanged in the custom module's
tracer readback. The built-in `erl_tracer` module instead returns its process
or port destination directly.

DREAM invokes tracer NIFs without an associated BEAM caller, matching OTP.
Callbacks can use their State and send messages through the Rustler
environment, but cannot obtain a caller PID or consume a caller's timeslice;
do not call `Env::pid()` from these callbacks.

Optional callback pairs specialize event families: `enabled_send/3` and
`trace_send/5`, and corresponding `receive`, `call`, `procs`,
`garbage_collection`, and `running_procs` families. An absent optional callback
uses the mandatory callback; a declared callback must be a valid NIF in the
same loaded module generation.

`enabled/3` receives the event tag, State, and tracee. `trace/5` receives those
arguments plus the event term and options map. For association status,
`discard` still reports an enabled tracer: replacing that association while its
flags are active raises `badarg` and retains the old tracer. Disable the flags
before replacing it with a different tracer.

The Rustler oracle suite (`acceptance/rustler_oracle/`) includes a shared-source
custom tracer that sends its event to a process stored in State, verifying
callback selection, event arguments, readback, and replacement against pinned
OTP.
