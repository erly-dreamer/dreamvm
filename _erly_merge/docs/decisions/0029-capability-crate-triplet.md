# 0029: Capability crate triplet (codec + sync + async client)

Status: Proposed
Date: 2026-05-24

## Context

ADR 0017 established the phase-9.5 sans-io / live split: BIF-
wrapper crates ship as `rizer-X` (codec) + `rizer-X-live` (live
client). The split was motivated by the `rizer-cluster`
consolidation, where a sans-io consumer needed the codec
without inheriting the live client's blocking-I/O dep stack.

ADR 0028 introduces first-class async support at the I/O
adapter, pool, client, and node tiers. That forces a decision
about how the per-capability `-live` crates accommodate both
sync and async clients without duplicating the wire shape.

Three options were evaluated:

1. **Duplicate per runtime.** `rizer-X-live` (sync) and
   `rizer-X-live-tokio` (async), each a complete client with
   its own codec. ~2x crate count, full code duplication of
   encoders / decoders / typed shapes.
2. **Driver-generic single client.** `LiveClient<D: Driver, E>`
   parameterised over a `Driver` trait that abstracts sync vs
   async. Hits Rust's function-color barrier: `Result<T, E>` vs
   `impl Future<Output = Result<T, E>>` cannot be unified by a
   single trait that consumers consume idiomatically. Either
   forces sync consumers to bring a runtime (block_on
   internally) or requires a two-method Driver trait that is
   awkward to use.
3. **Codec + thin clients.** Three crates per capability:
   `rizer-X` (sans-io codec), `rizer-X-blocking` (sync client),
   `rizer-X-tokio` (async client). Codec is shared; clients are
   thin wrappers over their respective drivers.

Option 3 matches the existing ADR 0017 discipline (already
applied to `rizer-supervisor`, `rizer-pg`, `rizer-global`,
`rizer-net-kernel`), broadened from "phase-9.5 BIF wrappers" to
all capability crates across the workspace.

Option 3 also serves the BYO-scheduler consumer (pattern F)
naturally: the codec IS the public wire-shape API, usable from
any runtime without bringing in either client.

Cargo feature flags were also considered (single crate with
`blocking` / `tokio` features). Rejected: mutually-exclusive
features are a Cargo anti-pattern; features are additive by
convention, so transitive deps requesting both runtimes in the
same workspace produce a compile error or undefined behaviour.

## Decision

### The triplet is the canonical capability shape

For every capability that talks to a remote OTP module over the
distribution protocol, ship three crates:

```
rizer-<capability>            sans-io codec
                              encoders + decoders + typed shapes + codec error
                              pure functions over `rizer_etf::Term`
                              no `Adapter`, no I/O, no runtime

rizer-<capability>-blocking   blocking client
                              wraps `rizer-rpc-blocking`
                              imports codec for wire shape

rizer-<capability>-tokio      async client
                              wraps `rizer-rpc-tokio`
                              imports codec for wire shape
```

### What goes in the codec

- All `encode_*_call` functions producing `RpcEnvelope`.
- All `parse_*_reply` functions consuming `Term`.
- All typed shapes used in the wire encoding or in decoded
  replies (`ChildInfo`, `ChildCounts`, ...).
- The crate-local codec error type (decoding errors,
  unexpected wire shapes, BadRpc detection).
- Helper functions for building common term shapes (`sup_local`,
  `sup_pid`, ...).

### What goes in the `-blocking` client

- The connection-owning struct (e.g. `SupervisorClient<A: Adapter>`)
  wrapping a `LiveClient<A, SupervisorClientError>`.
- Connect entry points (`connect`, `with_adapter`).
- Typed method bodies that:
  1. Call the codec's `encode_X_call` for the envelope.
  2. Drive via `rizer-rpc-blocking::drive`.
  3. Call the codec's `parse_X_reply` to decode.
  4. Map codec / drive / adapter errors into the client's
     wrapping error type.

### What goes in the `-tokio` client

Symmetric with `-blocking` but using `AsyncAdapter` and the
tokio RPC driver. The method bodies are mechanically similar:

```rust
impl<A: AsyncAdapter> SupervisorClient<A> {
    pub async fn which_children(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<ChildInfo>, SupervisorClientError> {
        let envelope = encode_which_children_call(...);
        let reply = self.driver.run(envelope, timeout).await?;
        parse_which_children_reply(reply, "which_children")
            .map_err(SupervisorClientError::from_codec)
    }
}
```

### Identity of the wrapping struct

All three crates use the same struct name (e.g.
`SupervisorClient`) -- the import path disambiguates. A
consumer writes `use rizer_supervisor_blocking::SupervisorClient`
or `use rizer_supervisor_tokio::SupervisorClient`, then uses
the identical method names. Switching between them is a
mechanical import-path change.

### The sweep is pure rename

Every `-live` crate in the workspace already has a sans-io
codec sibling (ADR 0017's discipline has been applied
workspace-wide, not just to phase-9.5 crates). The sweep for
this ADR is therefore a `-live` -> `-blocking` rename across
all capability clients; no codec extraction is required.

### Crates needing rename

Every `-live` crate gets renamed to `-blocking` per ADR 0032:

The full rename list lives in ADR 0032 (the naming-convention
ADR). The sweep doc (`sweep/rename-and-async-buildout.md`) is
the execution plan; verify against `crates/` at sweep time to
catch any crate not listed.

### Naming for non-paired crates (lifecycle wrappers)

ADR 0017 carved out lifecycle-oriented crates (e.g.
`rizer-trace-blocking`, `rizer-msacc-blocking`) as exempt from the
sans-io / live split -- they were single-crate by ADR-0017's
intent. Under ADR 0029 + 0032, those crates still get a tokio
sibling (`rizer-trace-tokio`, `rizer-msacc-tokio`) but the
"split off a codec" exemption stays: lifecycle wrappers may
hold integrated codec+client logic if the codec value-add is
small enough to not warrant a separate crate. The principle is
"split when the seam is load-bearing"; for some lifecycle
crates the codec is too thin to be its own crate. Judgement
call per crate; document the decision in the scope doc.

### Layer rule

The triplet sits at the same layer in `cargo xtask check-layers`:

- Codec: layer 4 (same as today's phase-9.5 codecs).
- `-blocking` client: layer 5 (depends on codec, on
  `rizer-rpc-blocking`, on `rizer-erldist-blocking`).
- `-tokio` client: layer 5 (depends on codec, on
  `rizer-rpc-tokio`, on `rizer-erldist-tokio`).

The two clients are siblings, not parent/child. The codec is
parent. Same-layer DAGs (ADR 0009) permit the two clients to
exist without a layering exception.

## Consequences

- The capability crate count is ~3x the existing `-live` count.
  Most additional code is mechanical (method wrappers).
- The BYO-scheduler consumer (pattern F) has a first-class
  surface: the codec.
- The `-live` rename sweep is mechanical per crate and can be
  parallelised across agents.
- ADR 0017's framing of "phase-9.5 BIF-wrapper sans-io / -live
  split" generalises to "the canonical capability crate
  pattern, applied workspace-wide." ADR 0017 is superseded in
  prose by this ADR but its underlying decision (split codec
  from client) is preserved and broadened.
- The `LiveClient<A, E>` type in `rizer-rpc-live` is renamed to
  `BlockingClient<A, E>` and re-homed in `rizer-rpc-blocking`.
  A symmetric `AsyncClient<A, E>` lands in `rizer-rpc-tokio`.

## Alternatives considered

See "Context" above. Three options were evaluated; option 3
wins on every axis.

## References

- ADR 0017 (phase-9.5 sans-io / -live split) -- superseded in
  prose; underlying decision broadened.
- ADR 0028 (async runtime strategy) -- the motivation for the
  triplet.
- ADR 0032 (naming convention) -- the `-blocking` / `-tokio`
  suffix is the canonical form.
- `docs/design/06-concurrency-direction.md` -- master strategy.
- `sweep/rename-and-async-buildout.md` -- execution
  plan.
