# dreamvm-native

Layer: 10 (see `crates/xtask/src/check_layers.rs`)

## Purpose

`dreamvm-native` is the public Rust SDK for native services and embedded DREAM
applications. It owns the facade, feature boundary, prelude, and public macro
paths. Runtime behavior remains in the lower crates that define each
subsystem: `dreamvm-host-runtime` (VM owner, process homes, typed services,
supervision), `dreamvm-fiber` (stackful fiber handle), `dreamvm-nif` (codec and
typed imports), `dreamvm-resources` (resource handles), and `dreamvm-core-bif`
with `dreamvm-bif-macro` (BIF authoring).

Application code should normally depend on this crate alone. Add
`dreamvm-test` as a development dependency when a test needs inline source
compilation, committed `.beam` fixtures, or a differential oracle.

The smallest embedded application:

```rust
use dreamvm_native::prelude::*;

let vm = Vm::start_blocking(VmConfig::new())?;
let node = vm.node().clone();
// Give `node` to the host threads or tasks that need the VM.
assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
# drop(node);
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Feature boundary

| Feature selection | Available API |
| --- | --- |
| Default (`beam`, `distribution`, `dist-tls`) | Complete native process API, BEAM execution, code loading, runtime and application bundles, BIF authoring, NIF interception, typed imports, and TCP/TLS Erlang distribution |
| `default-features = false, features = ["native-processes"]` | Local pids, mailboxes, links, monitors, supervision, embedding, introspection, and the async, thread, and fiber process homes |
| `default-features = false, features = ["beam"]` | `native-processes` plus local BEAM execution, BIF authoring, and bundles without linking `dreamvm-node` or TLS |
| `features = ["dist-quic"]` | Adds multi-stream QUIC distribution (`NodeQuicConfig`, `QuicTransportTuning`, `QuicDistStats`) on top of `dist-tls` |

`beam` implies `native-processes`, `distribution` implies `beam`, `dist-tls`
implies `distribution`, and `dist-quic` implies `dist-tls`, so Cargo feature
unification only adds capabilities cleanly. `VmConfig::new()`
starts with an empty code path in all modes; `with_beam_bytes`,
`library_dir`, `runtime_bundle`, and `application_bundle` add code explicitly.
`VmConfig::native_only` forces the pure-Rust process pool even when `beam` is
unified in.

The facade depends on `dreamvm-host-runtime` with `default-features = false`
and forwards only the selected feature, so the native-only normal dependency
graph does not contain `dreamvm-core-{code,exec,jit}` or the BIF
implementation crates. `cargo xtask check-sdk-consumer` builds default,
native-only, and feature-unified external consumers.

`BootError` has the same variants in both modes; `BootError::Beam` carries an
opaque `BeamBootError` classified by `BeamBootStage`.

## Public API layout

```rust
use dreamvm_native::prelude::*;
```

The prelude holds the common vocabulary for typed protocols, services,
receive-loop processes, and embedding. Every prelude item has one named-module
home:

- `codec`: `Encode`/`Decode` traits and derives, `BeamCohortEncode`,
  `DecodeFailure` (retaining `raw_term` alongside a field/index path), `Bytes`,
  `ByteList`, `OwnedTerm`, `BigInt`, `BeamException` (retaining structured
  `OwnedTerm` reasons), `ExceptionClass`, `ConvError`,
  `EncodeError`/`DecodeError`, and the sink and decoder vocabulary a manual
  implementation uses (`TermSink`, `TurnDecoder`, `RawWord`, `BrandWord`, and
  `encode_to_bif_ctx`). Internal macro/scratch helpers (`BifCtxSink`,
  `CachedAtomKey`, `FlatMapFieldCache`, `TurnByteScratch`) live in
  `#[doc(hidden)] __private`.
- `messaging`: `Request` trait and derive, `Delivery`, `DownObject`,
  `NodeInfo`, `NodeType`, `NodeDownReason`, `ReplyTo`.
- `process`: `Node` (`eval_args`, `spawn_monitored`, `spawn_service_monitored`,
  `verify_beam_module_exports`), `BirthMonitorReceipt`, `ProcessHandle`,
  `ProcessSpec` and its home aliases, `AsyncCtx`, `ThreadCtx`, `Fiber`, typed
  services (`TypedGenServer`, `HandleCall`, `AsyncHandleCall`,
  `SerializedServiceContext`, `DeferredCallReply`, `calls!`, `async_calls!`,
  `ServiceSpec`, `ServiceStart`, `TypedCallReply`, `TypedAction`,
  `TypedHibernate`), supervision and `SpecError`, the destination vocabulary
  (`IntoNodeDest`, `NodeDest`, `RESOLVE_TIMEOUT`, `MultiCallOutcome`), `mfa!`,
  the call, send, wait, resolve, spawn, eval (`EvalError`, `BoundedEvalError`,
  `EntryBudget`), compile, effect, receive, pid-scope, atom, and reference
  errors, `ProcessMonitor`, the OS-signal trap vocabulary (`OsSignal`,
  `SignalTrap`, `SignalStream`, `TrapSignalError`), `CoreDest`, the canonical
  identity types, and the `atom` constructor.
- `process::raw`: the raw-term OTP `gen_server`
  callbacks behind `ServiceSpec::gen_server` and `hibernating_gen_server`.
- `process::core`: the lower `CoreNode` process layer reached through
  `Node::core`: `CoreProcessSpec`, `CoreProcessHandle`, `CoreTypedService`,
  their contexts and replies, and `GenCallFrom`.
- `embed`: `Vm`, `VmConfig`, `ShutdownOutcome`, `BootError` with its
  `SchedulerRuntimeError`, `BeamBootError`, and `BootExecError` sources,
  scheduler topology, `SlicePolicy`, `SliceBudgetHandle`, `SlicePolicyError`,
  `DEFAULT_SLICE_REDUCTIONS`, `ProcessLimit`,
  `AtomLimit`, `LimitError`, `BeamEnvironment`,
  child-command policy, and (with `beam`) the runtime and application bundle
  types.
- `embed::core`: the lower `CoreVm` owner, its config and builder,
  `CoreSlicePolicy`, `CoreSliceBudgetHandle`, `CoreSlicePolicyError`, and (with
  `beam`) `CoreSimVm`, `SnapshotVm`, `PrevalidatedBootImage`,
  `SnapshotCaptureError`, and `SnapshotDecodeError`.
- `sandbox` (with `beam`): capability-gated multi-tenant isolates and `.rodata`
  snapshot instantiation over `SnapshotVm`: `IsolateConfig`, `IsolateId`,
  `VmProfile`, `IsolateMemoryQuota`, `IsolateMemorySnapshot`,
  `ExhaustionPolicy`, `IsolateFuelBudget`, `IsolateOutcome`,
  `IsolateExitReason`, `IsolateSchedulerPool`, `VirtualIoRealm`, `VfsProvider`,
  `BoundedMemFs`, `SocketProvider`, `IpCidr`, `PortCapability`,
  `VirtualPortRegistry`, `VirtualPipeRegistry`, `VirtualDuplexPipe`,
  `CapabilityChannel`, `ClockEntropyProvider`, `CodeLoadPolicy`,
  `SignedCodeVerifier`, `sign_beam_ed25519`, `attach_signed_beam_envelope`,
  `IsolateBridge`, `IsolateEndpoint`, `IsolateBridgeError`, `AuditSink`,
  `AuditEvent`, `AuditRecord`, and `CborVecAuditSink`.
- `distribution` (with `distribution`, enabled by default): named-node embedding
  from `dreamvm-node`: `NamedVm`, `NamedNodeConfig`, `NamedNodeError`, `VmNodeExt`,
  `VmCluster`, `VmClusterConfig`, `VmClusterError`, `EpmdStrategy`,
  `EpmdOwnership`, `EpmdStartError`, and `CoreNodeError`, plus `NodeTlsConfig`,
  `CoreTlsConfig`, and `CoreTlsVerifyMode` (with `dist-tls`) and `NodeQuicConfig`,
  `CoreQuicConfig`, `QuicDistStats`, and `QuicTransportTuning` (with `dist-quic`).
  `VmNodeExt::named_node_epmd` reads the EPMD address a running `Vm` registered
  with and who owns that daemon.
- `bif` (with `beam`): `#[bif]` (including `#[bif(typed)]` and
  `schedule = "dirty_cpu" | "dirty_io"`), `bif_module!`, `BifCtx`, `BifVal`,
  `BifRet`, `BifErr`, `BifEnv` (`CoreBifEnv`), `BifEnvDecode` (`env.decode` and
  `env.encode`), `TypedBifRaiseError`, and `register_nif_interception!`.
- `imports`: `#[beam_module]` (`eval::`, `apply::`, and `fiber::` caller-honest
  submodules plus `Result<Out, DomainErr>`), `ImportError`, `ProcessImport`,
  `BeamModuleImportDeclaration`, `BeamExportMismatch`,
  `BeamExportVerificationError`, and `registered_beam_module_imports`.
- `resources`: `Resource` (handle type and derive), `#[resource]`, `NifResource`,
  `OnOwnerDown` (receiving canonical `Pid`), `OwnerDownCtx`, `ExitReasonView`,
  `ResourceOwner`, and their errors.
- `dev`: `take_or_bind_listener`, `ResourceReloadAction`, and
  `ServiceReloadAction` (plus `Service` derive in `process` and
  `VmConfig::enable_dev_reload` in `embed`).
- `introspection`: `MemoryStats`, `ProcessSummary`, `IntrospectionError`,
  `Inspect`, and `InspectField`.

`process` also re-exports first-class Captured Rust Fun types (`Fun`,
`FunControl`, `FunArgs`, `CallbackCtx`, `CallbackScope`, `CallbackError`,
`CallbackResult`, and `IntoCallbackReturn`).

Module docs label each group `candidate` or `experimental`. The generated
[surface inventory](../reference/rust-sdk/surface-inventory.md) lists every
export.

The `Core*` names in `process` appear in signatures of the typed API
(`AsyncCtx::send` and `ThreadCtx::send` take `impl Into<CoreDest>`,
`ProcessSpec::fiber_coroutine`
takes a `CoreFiberCoroutine`). `Node` sends and calls take `impl IntoNodeDest`.
They keep their owning crate's names rather than receiving facade aliases.

## Typed service path

`TypedGenServer` is the callback-shaped service API. A service lists its
request types with `calls![Get, Put]`, implements one `HandleCall<R>` per
request, and returns `TypedCallReply` or `TypedAction` values. `NoMessage`
marks an unsupported cast or info channel. `TypedCallReply::NoReply` with
`ServiceContext::take_reply_to` and `Node::reply` answers later.

`ServiceSpec::typed`, `typed_with_init`, and `typed_async` build reusable
specifications that `Node::spawn_service` and `Child::service` start;
supervised restarts receive fresh state. `ServiceStart::typed` with
`Node::spawn_service_once` starts an existing value once.
`Node::spawn_typed_gen_server` is the shortest anonymous form.

Calls through `Node` and `ProcessHandle` require a `Duration` timeout and
report `CallError`; sends and casts report `SendError`. `ProcessHandle::wait*`
returns the exit reason as an `OwnedTerm` or a `WaitError`.

`register_service!("type_name", constructor)` (with `beam`) publishes a typed
service factory in the compiled native-child inventory. BEAM code starts it
with `dreamvm:spawn_native/2,3`, Erlang code in host-runtime's bundled
`dreamvm` module that calls `__dreamvm_host:start_native_child/6`. That module is
DREAM's one extension namespace; its other functions are supplied by the VM.

## Process homes

`ProcessSpec::async_task` runs on Tokio, `thread` on an admission-controlled
OS thread bounded by `VmConfig::thread_ceiling`, `fiber` on a VM-owned
coroutine stack pinned to a scheduler shard, and `fiber_coroutine` on a
stackless `CoreFiberCoroutine` state machine. Bodies return
`Result<(), FiberExit>`. `AsyncProcessSpec`, `ThreadProcessSpec`,
`FiberProcessSpec`, and `CoroutineProcessSpec` name the spec types; the sealed
`ProcessHome` bound covers helpers that accept any of them.

`AsyncCtx::apply` and `Fiber::apply` run a loaded BEAM function in the calling
process. `ThreadCtx` has no apply operation.

## Supervision

`SupervisorSpec` with `Child::process`, `Child::service`, or
`Child::supervisor` builds an OTP-shaped tree. `Node::spawn_supervisor`
returns a `SupervisorHandle` or a `SpecError`; an initial child failure is
`SpecError::InitialChild` wrapping `SupervisorChildStartError::Spawn` with the
child's `SpawnError`, such as `SpawnError::InitFailed { reason }`.

## Facade invariants

- Public macros generate dependency paths through the hidden `__private`
  module, so a consumer needs no direct dependency on implementation crates,
  even when it renames `dreamvm-native`. `__private` re-exports exactly the
  crates the macros emit: `core_bif`, `core_heap`, `core_word`, `nif`,
  `resources`, `host_runtime`, `symbols`, `inventory`, and `tokio`.
- The facade forks no identity type. `Atom`, `Pid`, `Port`, `Ref`, `NodeName`,
  and `Mfa` are the `erly-symbols` types.
- Fixed atom names use the prelude's `atom("name")`, which accepts only static
  names. Runtime names use `Node::intern_atom`.
- Re-exported `VmConfig` and `Node` carry no type-erased runtime service hooks
  or raw runtime-parts constructors; the trybuild facade-boundary cases keep
  those seams out.
- Every `*_blocking` method is for ordinary OS threads and Tokio's blocking
  pool. Async siblings are preferred inside async code.
- `panic = "unwind"` is required for native panic containment.

## Layering

This is a top-level assembly crate. It should not gain runtime behavior of its
own. Adding or removing an export must preserve the one-dependency macro path
and both feature configurations, and regenerate the surface inventory.

## Known limitation

A build with both capability features disabled is rejected with a
`compile_error!`, but Cargo may report a lower runtime crate's error first.

## Open gaps against the earlier SDK

These capabilities had public facade API before the core runtime cutover and
have no host-runtime owner now. They stay absent rather than returning through
a legacy crate:

- `send_owned` for consumed `OwnedTerm` messages;
- Rust-side calls to a process on another node;
- process-count and heap-word totals in `MemoryStats`, which now reports
  host-process-wide live bytes per allocation category.

## Codec ownership

The SDK exposes one typed codec: `dreamvm-nif`'s `BeamEncode`/`BeamDecode`
pair, written to a `TermSink` and read from a `TurnDecoder` with typed
errors. `dreamvm-core-actor` keeps a lower pair (`encode_to_owner`,
`decode_from_turn -> Option`) for its own `TypedGenServer` kernel. The other
consumers are `dreamvm-core-exec`'s cluster services and
`NativeActorPool::spawn_service` in `dreamvm-host-runtime`; the SDK
re-exports neither.

## Verification

```console
just gate
```

The relevant checks are `cargo xtask surface-inventory` (module tiers,
complete named-module coverage, prelude ownership), `cargo xtask
check-sdk-consumer`, the `dreamvm-native` tests and benchmark smoke, and SDK
lints over the maintained examples and external consumer.

Tests:

- `prelude_contract` compiles the prelude in both feature modes.
- `core_layer_smoke` drives `embed::core` and `process::core` in both modes.
- `one_dependency_smoke` (with `beam`) runs typed services, process homes,
  concurrent VMs, and queued fiber calls through the facade alone.
- `supervision_facade` and `supervision_group_strategies` cover initial-start
  rollback, restart strategies, intensity, and shutdown escalation.
- `completed_call_allocations` (with `beam`) bounds retained allocations per
  completed typed call.
- `facade_boundary_ui` keeps runtime assembly seams off the public types.
- The `doc_pages` doctest module (with `beam`) includes each SDK reference page
  and guide whose snippets use only the facade and Tokio, so `cargo test -p
  dreamvm-native --doc` compiles or runs every `rust` block on those pages.
  Pages whose snippets need `rustler`, `dreamvm-test`, or `dreamvm-build` are
  not included, because those dev-dependencies would unify `beam` into the
  native-only lint.

## Boundary benchmark

`benches/native_boundary.rs` measures codec round trips through `OwnedTerm`,
eight-caller round trips against the typed service and the async, thread, and
fiber homes, and (with `beam`) same-pid apply from the async and fiber homes
using committed pinned-OTP fixtures loaded with `VmConfig::with_beam_bytes`.
`benches/native_boundary/mixed.rs` times complete incoming calls that apply
bounded BEAM work beside a runnable sibling at scheduler counts one and four.
VM boot, fixture loading, spawn, and teardown stay outside timing. Run it with:

```console
just native-boundary-bench
```

The [performance reference](../reference/rust-sdk/performance.md) explains
what each row includes; measured runs belong under `docs/perf/runs/`.

## Idle population diagnostic

The private `native_population` example spawns a Rust-only or half-activated
mixed population of receiving async processes, checks each process summary
(pid, liveness, empty queue, and zero heap words for the Rust-only case),
releases them, and confirms capture drops and a drained shutdown. Each phase
prints a marker and waits for a stdin line so the integrator can sample RSS
and PSS externally. Public memory statistics exclude Rust allocations.
