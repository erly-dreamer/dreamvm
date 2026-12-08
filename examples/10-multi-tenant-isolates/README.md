# Multi-tenant isolates

## The Everyday Problem

Run two tenants' Erlang rules in one Rust process. A long-running score must
yield so another tenant can run, and each tenant needs its own memory cap.
When the score is ready, Rust passes it to the other tenant for review.

## New Concepts

- **`VmIsolate`** gives a tenant its own BEAM processes, mailboxes, and quotas.
  This builds on the single-call sandbox in
  [Sandboxed tenant rules](../05-sandboxed-tenant-rules/README.md).
- **Reduction fuel** measures BEAM work. `FuelExhausted` gives control back to
  Rust. `resume_with_fuel` gives the same call another turn.
- **`IsolateMemoryQuota`** caps tracked memory. With `RaiseSystemLimit`, a
  refused allocation raises the Erlang error `system_limit`.
- **`IsolateBridge`** copies a value between isolates as bytes in Erlang
  External Term Format (ETF). Rust chooses which registered BEAM mailbox
  receives the value.

These isolates run inside the Rust process. Use a separate process and an OS
sandbox for hostile workloads. [Trust and isolation](../../docs/concepts/trust-and-isolation.md)

## Step-by-Step Walkthrough

1. Load the same Erlang module into both tenants. Give the scorer 4,000
   reductions per turn and a 256 KiB binary cap. Give the reviewer 1,000
   reductions per turn and a 64 KiB binary cap. Both have a 16 MiB total
   memory cap.
2. Start the scorer on 25,000 items. It yields with `FuelExhausted`. While it
   waits, the reviewer tries to allocate a 128 KiB binary, catches
   `system_limit`, then starts waiting for a message in `score_inbox`.
3. Give the scorer more bounded turns until it returns `{score, 312512500}`.
   Send that value across the bridge, with a 128-byte message limit.
4. Deliver the value to `score_inbox` and resume the reviewer. Its Erlang
   `receive` picks up the tuple and returns `312512510`.

## File Map

| File | Role | What It Does |
| :--- | :--- | :--- |
| `src/main.rs` | Entrypoint and test | Alternates tenant turns and delivers the score |
| `src/tenant_pool.rs` | Rust host | Loads the rules and sets each tenant's limits |
| `beam/tenant_rules.erl` | Erlang rules | Computes, receives, and reviews the score |
| `build.rs` | Build script | Compiles the Erlang module for the binary to embed |
| `dreamvm.toml` | Project manifest | Gives the DREAM CLI the Rust entry point |
| `Cargo.toml` | Build manifest | Selects the `beam-core` feature and the compiler helper |

## Run and Test

With DREAM and an Erlang compiler on `PATH`, run:

```bash
cd examples/10-multi-tenant-isolates
dreamvm run
dreamvm test
```

You can also use `cargo run` and `cargo test`. The built program embeds the
compiled Erlang module and runs without an Erlang installation.

For your own project, add the published SDK and build helper to `Cargo.toml`:

```toml
[dependencies]
dreamvm = { version = "0.1", default-features = false, features = ["beam-core"] }

[build-dependencies]
dreamvm-build = "0.1"
```
