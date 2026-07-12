# dreamvm-native

Status: building (v0.8 C3b -- the SDK assembly crate: ONE dependency
giving a native author the whole Erlang/OTP interop surface through a
curated prelude, with a rustdoc onboarding front page and a stability
tier per re-export module).
Milestone: v0.8 C3b (`docs/rust-interop/10-increments.md`,
`docs/rust-interop/11-coming-from-rust.md`).
Layer: 10 (a new TOP assembly layer; see
`crates/xtask/src/main.rs::layer_map`).

## What this crate is

The author's front door. Everything the v0.8 interop design builds IS
an Erlang/OTP interop SDK, so it ships as one: a THIN assembly crate
that re-exports the landed author surface behind a single dependency.
There is NO logic here -- no type is defined, no behaviour lives here,
so it can never fork behaviour. A missing upstream piece is a bug in
the increment that owns it, never a shim added here.

An author adds `dreamvm-native` to `[dependencies]` (and
`dreamvm-test` to `[dev-dependencies]`) and reaches the whole surface
through `dreamvm_native::prelude::*`:

- **codec** (from `dreamvm-nif`): `TermRef`, `Decode` / `DecodeRef` /
  `Encode` (traits + the same-named derive macros), `Bytes`,
  `ConvError`, `BigInt`, `IoData`.
- **messaging** (from `dreamvm-messaging`): `Delivery` + `classify`,
  `ReplyTo`, `Request` (trait + derive), `Dest` / `IntoDest`, and the
  `DestError` / `ReplyError` an author matches on.
- **env** (from `dreamvm-bif-traits`): `Env`, `BifEnv`, and the
  suspend poles (`CanSuspend` / `NoSuspend`, and the governing `Pole`
  / `IsSuspendable` traits).
- **process homes** (from `dreamvm-host-runtime`): `Node`,
  `TypedGenServer`, `calls!`, `HandleCall`, `TypedCallReply`, and
  `TypedAction`, plus the async, fiber, and bounded-thread process APIs.
  Scheduler-level gen_server and supervisor integration is available through
  the explicit `dreamvm_native::host` namespace, not the prelude.
- **resources** (via `dreamvm-nif`'s re-exports): `Resource`, the
  `#[resource]` attribute macro, `OnOwnerDown`.

## Stability tiers

Every re-export module carries a stability tier in its rustdoc header
(the convention E3b later enforces mechanically). The whole v0.8
interop surface is pre-1.0 and unshipped, so no module is `stable`
yet:

- `candidate` -- settled B-phase substrate unlikely to move in shape:
  `codec`, `env`.
- `experimental` -- C/D-phase surfaces still growing:
  `messaging`, `process`, `resources`.

The tiers are documentation today; E3b turns them into the reference
page + the sealed-trait / marker enforcement.

## The prelude is CURATED

`prelude` re-exports only the author-facing surface. It deliberately
does NOT glob upstream internals: the codec's `EncodeExt` /
`encode_to_term` / `__private` (VM-internal, `#[doc(hidden)]`), the
messaging `gen_call_send` / `GenCallRefs` wire helpers, and the
runtime-implementor traits (`BifProcess`, `SchedulingPolicy`,
`ExportLookup`) stay out -- they are seams for the runtime and the
`#[bif]` macro, not for a service author.

## The low-level host boundary

Normal applications spawn services through `Node`. Free spawn functions that
take `&mut Scheduler` and a Tokio runtime handle live under
`dreamvm_native::host`, alongside the complete callback and supervisor
vocabulary their signatures require. This keeps runtime-host machinery
available without suggesting it is the ordinary application path.

## Typed and raw services

`TypedGenServer` speaks the codec. Its callbacks receive decoded protocol
values, update the service through `&mut self`, and return a typed reply or
action. `calls![Get, Put]` and one `HandleCall<R>` implementation per request
preserve each request's associated reply type. Rust callers pass a constructed
service value to `Node::spawn_typed_gen_server`. BEAM-spawnable services instead
provide an explicit fallible init-term constructor when invoking
`register_native_typed_gen_server!`. A call-only service uses `NoMessage` for
its cast and info protocols and omits those callbacks.

The `host::GenServer` layer remains available for direct `EtfTerm` and
`GenCallEnvelope` access. Both layers use the same gen_server lifecycle and wire
protocol.

## Layering

Deps (all downward from L10): `dreamvm-nif` (L5, `derive` on),
`dreamvm-messaging` (L5), `dreamvm-bif-traits` (L5),
`dreamvm-host-runtime` (L8), `dreamvm-sched` (L7, for `Scheduler` +
`ChildSpawnError`), and the erly cores the host API's signatures
reference (`erly-genserver-core`, `erly-node-substrate`, `erly-etf`,
`erly-symbols`, `erly-supervisor-host-core`; erly crates are external
to the layer map). Pure assembly: no runtime edge it does not
re-export, and nothing depends on it -- it is the top of the stack.

## Testing

`dreamvm-test` is the dev-dependency companion (the out-of-tree
embedded-VM facade). The crate's own smoke test proves one-dependency
sufficiency: a `GenServer` service defined + spawned + driven through
a real `gen_server:call` round trip where every AUTHOR-facing type is
named only from `dreamvm_native::prelude`. The scheduler bootstrap +
`$gen_call` wire construction is the existing test machinery (the same
harness `dreamvm-host-runtime`'s `gen_server_roundtrip` uses), pending
the persistent-Vm seam above.
