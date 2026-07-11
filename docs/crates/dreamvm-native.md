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
- **process homes** (from `dreamvm-host-runtime` + the erly cores):
  the TYPED callback surface (`TypedGenServer` + `spawn_typed_gen_server`,
  the `TypedCallReply` / `ForeignReply` reply enums -- C2b, the surface
  most authors reach for), the raw `GenServer` behaviour trait and its
  reply enums (`CallReply` / `CastReply` / `InfoReply` / `ContinueReply`
  / `SysReply`) with `spawn_gen_server` underneath, `spawn_supervisor`,
  `GenServerError`, the receive-timeout leg (`Timeout` / `TimeoutTimer` /
  `TimerVerdict`), `SystemMessage`, `GenCallEnvelope`, the supervisor
  spec vocabulary (`ChildSpec` / `RestartStrategy` / `ChildFactory` /
  `SupervisedChildSpec` / `ChildSpawnError`), and the identity + term
  types the C1 host API speaks (`Atom`, `Pid`, `EtfTerm`).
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

## The embedding boundary (a deliberate curation edge)

`spawn_gen_server` / `spawn_supervisor` are the C1-era spawn API, and
they take a raw `&mut Scheduler` (the supervisor's `ChildFactory` is
literally `Fn(&mut Scheduler) -> Result<Pid, ChildSpawnError>`). That
scheduler/runtime bootstrap is the EMBEDDER's surface, not the
service author's: in a test it comes from `dreamvm-test`, and in
production it will come from the `Node` handle (C3) once the
persistent-headless-boot seam lands (`docs/rust-interop/07-assembly.md`,
"protocol assertions ... land WITH the persistent-headless-boot
seam"). `Scheduler` and `ChildSpawnError` are re-exported (a
`ChildFactory`'s signature cannot be NAMED without them), but the SDK
does not pretend to own VM construction; the one-dependency story is
about the AUTHORING surface (define your service + protocol types +
codec), which is complete.

## Two term worlds (closed by C2b)

The C2b typed callback boundary unified the two worlds. `TypedGenServer`
speaks the codec: `handle_call` receives a decoded `Request`, returns a
typed reply the layer encodes back through the envelope; `handle_cast`
/ `handle_info` receive decoded protocol values; a decode miss routes to
the REQUIRED `handle_foreign` arm (the `Delivery::Foreign` open-world
philosophy, server-side -- an undecodable message never crashes the
service). One protocol definition serves an Elixir caller, a native
`Node::call`, and the service impl end to end.

The raw `GenServer` layer (over `EtfTerm` / `GenCallEnvelope`) remains,
ADDITIVE underneath: `spawn_typed_gen_server` is a thin adapter over
`spawn_gen_server`, and a first-party host that wants zero-conversion
term access uses the raw callbacks directly. The prelude re-exports both
tiers honestly; the typed tier is the one an SDK author reaches for
first.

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
