# dreamvm-native

Layer: 10 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

`dreamvm-native` is the public Rust SDK for native services and embedded DREAM
applications. It is an assembly crate: behavior lives in the lower-level owner
crates and this crate presents a curated, one-dependency API.

The default `beam` feature exposes the complete VM and implies
`native-processes`. A Rust-only application can disable default features and
enable `native-processes` to retain local process identity, mailboxes, links,
monitors, supervision, embedding, and all three process homes without linking
bytecode execution, BIFs, ETS, ports, distribution, code loading, or runtime
bundles. These are deliberately the only two public capability choices;
language payload profiles remain runtime assembly concerns.

`Dream::start` may be called more than once to host independent local VMs in
one application. Each returned `Dream` has its own `Node`, services, and
shutdown lifecycle. This is local composition, not Erlang distribution or a
security boundary.

An author adds `dreamvm-native` to `[dependencies]` (and
`dreamvm-test` to `[dev-dependencies]`) and reaches the whole surface
through `dreamvm_native::prelude::*`:

- **codec** (from `dreamvm-nif`): `TermRef`, `Decode` / `DecodeRef` /
  `Encode` (traits + the same-named derive macros), `Bytes`,
  `ConvError`, `BigInt`, `IoData`.
- **messaging** (from `dreamvm-messaging`): `Delivery` + `classify`,
  `ReplyTo`, `Request` (trait + derive), `Dest` / `IntoDest`, and the
  `DestError` / `ReplyError` used inside VM processes.
- **BIF authoring**: `#[bif]`, raw `Term` and `Exception` values, dirty-work
  cancellation, and the object-safe `EnvOps` argument. Macro-generated paths
  stay behind this facade, including when the Cargo dependency is renamed.
- **env** (from `dreamvm-bif-traits`): `Env`, `BifEnv`, `EnvOps`, and the
  suspend poles (`CanSuspend` / `NoSuspend`, and the governing `Pole`
  / `IsSuspendable` traits).
- **process homes** (from `dreamvm-host-runtime`): `Node`,
  VM-scoped `ProcessHandle`, host-side `NodeDest` / `IntoNodeDest`,
  `TypedGenServer`, `calls!`, `HandleCall`, `TypedCallReply`, and
  `TypedAction`, plus the async, fiber, and bounded-thread process APIs.
  `SupervisorSpec` / `Child` and `Node::spawn_supervisor` supervise those
  services without exposing the scheduler. Lower-level host integration stays
  in the explicit `dreamvm_native::host` namespace.
- **imports**: `#[beam_module]` generates blocking and timeout-bounded async
  wrappers for plain imports. `#[import(inline)]` wrappers use
  `EnvImportHost` from a native BIF context. `DreamConfig::strict_imports`
  selects reload validation per VM.
- **resources** (via `dreamvm-nif`'s re-exports): `Resource`, the
  `#[resource]` attribute macro, `OnOwnerDown`.

BIF authoring and call environments are present only with `beam`. The same is
true of typed BEAM imports, application environment access, NIF interception,
runtime bundles, and native registration reached from BEAM code. An
`#[app_env]` accessor takes the `&mut dyn EnvOps` supplied to a
`#[bif(wants_env = true)]` body and reads OTP's live application environment.
Its error distinguishes an unset key, a value that does not decode, and a VM
lookup failure.
Native-only rustdoc therefore describes the API the executable can actually
use.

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
`ExportLookup`) stay out. They are runtime implementation seams, not service
author APIs. The BIF surface exposes the smaller `EnvOps` contract instead.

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
`dreamvm-bif-macro` (proc macro), `dreamvm-error`, `dreamvm-term`,
`dreamvm-resources`, and `dreamvm-process`,
`dreamvm-host-runtime` (L8), `dreamvm-sched` (L7, for `Scheduler` +
`ChildSpawnError`), and the erly cores the host API's signatures
reference (`erly-genserver-core`, `erly-node-substrate`, `erly-etf`,
`erly-symbols`, `erly-supervisor-host-core`; erly crates are external
to the layer map). Pure assembly: no runtime edge it does not
re-export, and nothing depends on it -- it is the top of the stack.

## Testing

`dreamvm-test` is the dev-dependency companion (the out-of-tree
embedded-VM facade). The crate's own smoke test proves one-dependency
sufficiency. The standalone external consumer uses a renamed facade dependency
to compile regular, environment-aware, and dirty BIFs alongside unchanged NIF
wrapper interception. It also defines and drives a typed service through a real
`gen_server:call` round trip.

The maintained native-boundary benchmark exercises codec-only and concurrent
resident-service round trips through this facade:

```bash
just native-boundary-bench
```

It runs with Cargo's optimized bench profile. Its request shapes, concurrency,
and excluded costs are documented in
`docs/rust-interop/15-performance.md`.
