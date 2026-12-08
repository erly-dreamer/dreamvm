# Run untrusted BEAM scripts in `ScriptSandbox`

Evaluate compiled Erlang or Elixir rules synchronously on the calling Rust
thread with strict capability, CPU fuel, atom, and memory bounds.

## Why use `ScriptSandbox`

When a Rust service evaluates user-supplied formulas, pricing rules, or
data transforms, full node capabilities are unnecessary and risky.
`ScriptSandbox` boots an isolated single-scheduler VM on DREAM's `beam-core`
profile, defaults to [`SandboxSurface::PureScript`](../reference/rust-sdk/sandbox.md),
and executes calls directly inside [`ScriptSandbox::eval_call`](../reference/rust-sdk/sandbox.md)
with deterministic preemption and cleanup.

## Minimal Cargo setup

Add `dreamvm` with default features disabled and `beam-core` enabled. Until
DREAM's crates are published to crates.io, point `path` at your checkout:

```toml
[dependencies]
dreamvm = { path = "../dreamvm/crates/dreamvm", default-features = false, features = ["beam-core"] }
```

This profile compiles the synchronous BEAM bytecode interpreter and sandbox
surface on pure Rust, running calls directly on the caller's thread.

## Compile rules at build time and evaluate them safely

Start with a small Erlang rule module at `rules/pricing_rules.erl`:

```erlang
-module(pricing_rules).
-export([quote/2, spin/1, try_forbidden_self/0, try_binary_bomb/1]).

quote(Subtotal, Credits) when is_integer(Subtotal), is_integer(Credits), Subtotal >= 0, Credits >= 0 ->
    Net = max(Subtotal - Credits, 0),
    Fee = Net div 10,
    {ok, Net, Fee, Net + Fee}.

spin(N) ->
    spin(N + 1).

try_forbidden_self() ->
    erlang:self().

try_binary_bomb(Bytes) when is_integer(Bytes), Bytes > 0 ->
    binary:copy(<<1>>, Bytes).
```

Pack your Erlang rules into a deterministic `.zip` archive in `OUT_DIR` with a
5-line `build.rs` using `dreamvm_build::ErlangApp` (in `[build-dependencies]`):

```rust,ignore
fn main() -> Result<(), Box<dyn std::error::Error>> {
    dreamvm_build::ErlangApp::new("pricing_rules", "0.1.0")
        .sources(["rules/pricing_rules.erl"])
        .pack_to_out_dir("pricing_rules.zip")?;
    Ok(())
}
```

Embed that archive at compile time via `include_bytes!`, load it with
`ScriptSandbox::builder().with_app_zip_bytes(...)`, attach a structured
`CborVecAuditSink` via `with_audit_sink`, and evaluate calls under fuel,
capability, and memory bounds:

```rust,ignore
use dreamvm::codec::Bytes;
use dreamvm::prelude::Atom;
use dreamvm::sandbox::{
    CborVecAuditSink, ExhaustionPolicy, IsolateMemoryQuota, SandboxSurface,
    ScriptEvalError, ScriptSandbox,
};

const PRICING_RULES_ZIP: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/pricing_rules.zip"));

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let audit = CborVecAuditSink::new();
    let mut sandbox = ScriptSandbox::builder()
        .with_surface(SandboxSurface::PureScript)
        .with_memory_quota(IsolateMemoryQuota {
            max_total_bytes: 2 * 1024 * 1024,
            max_binary_bytes: 256 * 1024,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
            ..IsolateMemoryQuota::default()
        })
        .with_app_zip_bytes(PRICING_RULES_ZIP)
        .with_audit_sink(audit.clone())
        .build()?;

    let (tag, net, fee, total): (Atom, i64, i64, i64) =
        sandbox.eval_call("pricing_rules", "quote", (120_i64, 20_i64), 50_000)?;
    assert_eq!((tag.as_str(), net, fee, total), ("ok", 100, 10, 110));

    // Infinite loops stop at the fuel budget without leaking the actor.
    let fuel_hit = sandbox.eval_call::<(i64,), i64>("pricing_rules", "spin", (0_i64,), 2_000);
    assert!(matches!(fuel_hit, Err(ScriptEvalError::FuelExhausted { budget_reds: 2_000 })));

    // Capabilities outside PureScript fail immediately as Undef.
    let blocked = sandbox.eval_call::<(), Atom>("erlang", "self", (), 50_000);
    assert!(matches!(blocked, Err(ScriptEvalError::Undef { .. })));

    // Exceeding the memory quota stops execution and writes an audit record.
    let mem_hit = sandbox.eval_call::<(i64,), Bytes>(
        "pricing_rules",
        "try_binary_bomb",
        (1_048_576_i64,),
        50_000,
    );
    assert!(matches!(mem_hit, Err(ScriptEvalError::MemoryQuotaExceeded)));

    let records = audit.decode_records()?;
    assert!(!records.is_empty());
    println!("captured {} audit record(s)", records.len());
    Ok(())
}
```

Blocked BIF calls (such as `erlang:self/0`) are rejected immediately with
`ScriptEvalError::Undef`, while quota breaches (such as `MemoryQuotaExceeded`
or `AtomLimitExceeded`) and virtual I/O denials write structured CBOR
`AuditRecord` entries into the attached `AuditSink` for host inspection or
security logging. For a complete runnable project, see
[`examples/05-sandboxed-tenant-rules/`](../../examples/05-sandboxed-tenant-rules/README.md).

## Load bundles or share a boot image

`ScriptSandboxBuilder` supports several payload sources:

- `with_beam_module` and `with_beam_modules`: load raw `.beam` payloads directly.
- `with_app_zip_bytes`: unpack all `.beam` files from an in-memory `.zip` archive.
- `with_embedded_application`: install an `EmbeddedApplication` assembled at build time.
- `with_boot_image`: reuse a `PrevalidatedBootImage` (a pre-checked, read-only
  module bundle loaded once and shared across many sandboxes) while keeping
  each sandbox's heap, atom delta, and quotas isolated.

## Load modules into a running sandbox

`load_beam` adds or replaces a module after `build()`, for rules your own
program supplies:

```rust
use dreamvm::sandbox::ScriptSandbox;

let path = "priv/beam/factorial.beam";
# let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
#     .join("../dreamvm-test-support/fixtures/factorial.beam");
let mut sandbox = ScriptSandbox::builder().build()?;
let module = sandbox.load_beam(&std::fs::read(path)?)?;
let result: i64 = sandbox.eval_call(module.as_str(), "fact", (5_i64,), 50_000)?;
assert_eq!(result, 120);
# Ok::<(), Box<dyn std::error::Error>>(())
```

`load_beam` trusts the bytes to be the module you meant. For modules that reach
you over a network or from a plugin store, configure the keys you trust with
`with_signed_code_verifier(SignedCodeVerifier::new(keys))` (`crypto` feature) and
call `load_signed_beam`. It checks the Ed25519 signature before it reads the
module, and without a verifier it refuses everything. Either way, the module's
code runs under the sandbox's policy and quotas.

## Grant selective capabilities

`SandboxSurface::PureScript` blocks process creation (`spawn`), messaging (`!`),
self/node identity (`self/0`, `node/0`), mutable state (`ets`, `persistent_term`,
process dictionary), host I/O (`os`, `file`, `inet`, `io`), and unsafe
`binary_to_term` atom creation.

When a workload requires more capabilities:

- Escalate to `SandboxSurface::SupervisedActors` or `SandboxSurface::StatefulIsolate`
  via `with_surface(...)`.
- Restrict callable module names via `with_allowed_modules(AllowedModules::allow_only(...))`
  or `AllowedModules::deny(...)`.
- Fine-tune individual BIF slots via `with_mask_override(...)` or supply a full
  `SandboxPolicy` with `with_policy(...)`.
- Enable eager Cranelift JIT compilation (when the `jit` Cargo feature is active)
  via `with_jit(true)`.

When you need multi-process isolates, custom `VirtualIoRealm` providers
(in-memory filesystems or virtual sockets), or cross-isolate bridges, step up
to `VmIsolate` in the [sandbox SDK reference](../reference/rust-sdk/sandbox.md).

## Next steps

- [Sandboxed tenant rules example](../../examples/05-sandboxed-tenant-rules/README.md):
  runnable `beam-core` example with `ErlangApp`, fuel/memory caps, and
  `CborVecAuditSink`.
- [Sandbox SDK reference](../reference/rust-sdk/sandbox.md): all `ScriptSandbox`
  and `VmIsolate` types, defaults, and error semantics.
- [Trust and isolation boundaries](../concepts/trust-and-isolation.md): what
  in-process BEAM isolates contain and when OS process boundaries are required.
