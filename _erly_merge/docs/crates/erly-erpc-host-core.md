# erly-erpc-host-core

Status: ready
Release: v0.1
Layer: 8

The runtime-neutral, substrate-generic core of the `erly-erpc-host`
family: the decode path that classifies an inbound `SPAWN_REQUEST`
into a [`DecodedRequest`], and the envelope-build family that turns
a handler [`ErpcOutcome`] into the OTP erpc exit-reason tuple.

**Dependencies:** `erly-node-substrate` (the `SpawnRequest` value
type, ADR 0034), `erly-symbols` (`Atom`, `Ref`, `Pid`),
`erly-etf` (`Term`). No concrete-Node dependency; no runtime.

## What this crate is

The blocking and tokio erpc host bridges share the same decode and
envelope logic: `decode_erpc_request` classifies a `SPAWN_REQUEST`
whose MFA is `erpc:execute_call/4` or `erpc:execute_cast/3`, and the
`build_outcome_term` family constructs the `{Ref, Class, Reason}`
tuple OTP's `erpc:execute_call/4` produces for each Erlang result
class. This crate holds that shared half so a fix to the decode or
envelope path lands in one place.

The runtime-specific dispatch (crossbeam thread pool in blocking,
`tokio::spawn` in tokio) stays in the bridge crates. The bridges
depend on this crate and call its functions from their `handle_event`
drive loops.

## Public surface

- [`ErpcCall`] - the decoded inbound request handed to a handler.
- [`ErpcOutcome`] - the result class a handler reports (return, throw,
  exit, erpc error, error).
- [`DecodedRequest`] - the classified outcome of decoding a
  `SPAWN_REQUEST` (Call, Cast, or Refuse).
- [`decode_erpc_request`] - decode and classify a `SPAWN_REQUEST`.
- [`build_outcome_term`] - build the exit-reason tuple for a handler
  outcome.
- [`build_panic_term`] - build the `erpc_panic` error tuple for a
  panicking handler.

The per-class envelope builders (`build_return_term`,
`build_class_term`, `build_erpc_error_term`, `build_error_term`) and
the per-arity argument-list decoders (`decode_call_args`,
`decode_cast_args`, `arg_decode_failure`) are private: the bridges
reach the whole family through `decode_erpc_request` and
`build_outcome_term`, so exporting the internals would be public
surface with no consumer.

## Why a `-core` crate

The `erly-erpc-host` family ships as three crates, matching the
established host-family pattern (ADR 0031): this crate holds the
substrate-generic decode and envelope logic; `erly-erpc-host-blocking`
and `erly-erpc-host-tokio` hold the runtime-specific dispatch loops.
Unlike the supervisor or pg host families, the erpc host struct itself
cannot be substrate-generic: the blocking variant owns a crossbeam
thread pool and the tokio variant owns a tokio mpsc channel, so the
`ErpcHost` struct lives in each bridge. The decode and envelope
functions, which are pure and runtime-neutral, live here.

## Runtime stance

Runtime-neutral by construction. This crate has no runtime
dependency (no `tokio`, no thread pool): it holds only pure
functions over `SpawnRequest` and `Term`. The blocking and tokio
bridges supply the runtime and call into this crate from their
drive loops. Same posture as the other `-host-core` crates
(ADR 0031).

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `SpawnRequest` (from `erly-node-substrate`) -- the substrate trait and
  event types this crate's public methods are generic over.
- `Atom`, `Pid`, `Ref` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

### Out of domain

- **The `ErpcHost` dispatch struct.** The blocking bridge owns a
  crossbeam thread pool and the tokio bridge owns a tokio mpsc
  channel; the struct cannot be substrate-generic, so it lives in
  each bridge. This crate holds only the pure decode and
  envelope-build functions.
- **Runtime dispatch.** Crossbeam vs `tokio::spawn` is the bridges'
  concern; this crate is called, never drives a loop.
- **Concrete-Node dependency.** Depends only on
  `erly-node-substrate` (the `NodeSubstrate` trait and the
  `SpawnRequest` value type), never on `erly-node-blocking` or
  `erly-node-tokio`.

### Deferred (with engineering reason)

None.

## Performance budget

Workload: classify one inbound `SPAWN_REQUEST` and build one
exit-reason tuple per handler outcome. Both are single-pass `Term`
construction with no I/O; the args tree is shared by `Arc`
refcount, not deep-cloned. Benchmarks deferred per ADR 0015;
trigger: a caller with a measured erpc-host dispatch latency
concern.

## Test strategy

Unit tests live in this crate, next to the code they cover:
`decode.rs` runs the `decode_erpc_request` classification cases
(Call / Cast / Refuse, wrong arity, wrong argument-list length,
non-list args, non-`Ref` correlation element) and the
`build_outcome_term` envelope cases (return / throw / exit / error /
erpc-error / panic), including the one-frame stack shape
`trim_stack/4` guarantees. `call.rs` pins that cloning an
[`ErpcCall`] shares the argument tree by `Arc` refcount rather than
deep-cloning it.

The bridge crates' `tests/dispatch.rs` suites cover the same paths
end-to-end through their runtime-specific dispatch loops (accept /
refuse replies, handler dispatch, panic capture, cast fire-and-
forget), so a regression here fails in three places.

No differential oracle (ADR 0008): there is no wire format to
differential against. The decode classifies an in-memory
`SpawnRequest` and the envelope builders construct `Term` values;
both are validated against `erpc.erl` source citations rather than
a captured oracle.

## Definition of done

v0.1 ships:

- **Decode surface:** `decode_erpc_request` and `DecodedRequest`.
- **Envelope-build surface:** `build_outcome_term` and
  `build_panic_term`.
- **Shared types:** `ErpcCall` and `ErpcOutcome`, re-exported by
  both bridges.
- **Faithful extraction:** the decode and envelope logic was
  identical between the two bridges before extraction, so the move
  changes no behaviour.
- **Unit tests** for every decode classification and envelope shape,
  moved here from the bridges along with the code they cover.
- **Layer registration** in xtask; `check-layers` passes (layer 8,
  same-layer DAG with the bridges per ADR 0009).
- **Scope doc** (this file).

## Open questions

None.

## Related crates

- `erly-erpc-host-blocking` - the blocking bridge.
- `erly-erpc-host-tokio` - the tokio bridge.
- `erly-node-substrate` - the `NodeSubstrate` trait and `SpawnRequest`.
