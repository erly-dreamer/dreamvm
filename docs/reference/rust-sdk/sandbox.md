# Script sandbox and isolate reference

**Stability: experimental.** Capability rings, quota knobs, and bridge types may
change before 1.0.

`dreamvm::sandbox` (gated on the `beam-core` Cargo feature) provides two
in-process BEAM isolation surfaces:

- [`ScriptSandbox`](#scriptsandbox): evaluates compiled `.beam` modules
  synchronously on the calling Rust thread under bounded fuel and memory quotas.
- [`VmIsolate`](#vmisolate-isolates): runs multi-process capability-gated BEAM
  isolates with shared read-only boot images, `VirtualIoRealm` providers,
  `IsolateBridge` value channels, and `IsolateSchedulerPool` scheduling.

For a hands-on walkthrough, see the
[script sandbox guide](../../guides/script-sandbox.md) and the
[sandboxed tenant rules example](../../../examples/05-sandboxed-tenant-rules/).
For the threat model and OS-process boundary rules, see
[Trust and isolation boundaries](../../concepts/trust-and-isolation.md).

## `ScriptSandbox`

```rust
use dreamvm::sandbox::{CborVecAuditSink, SandboxSurface, ScriptSandbox};

let fixture = "priv/beam/factorial.beam";
# let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
#     .join("../dreamvm-test-support/fixtures/factorial.beam");
let beam_bytes = std::fs::read(fixture)?;
let audit = CborVecAuditSink::new();
let mut sandbox = ScriptSandbox::builder()
    .with_surface(SandboxSurface::PureScript)
    .with_audit_sink(audit)
    .with_beam_module(&beam_bytes)
    .build()?;

let fact_5: i64 = sandbox.eval_call("factorial", "fact", (5_i64,), 50_000)?;
assert_eq!(fact_5, 120);
# Ok::<(), Box<dyn std::error::Error>>(())
```

### Defaults

| Setting | Default |
| --- | --- |
| Surface | `SandboxSurface::PureScript` |
| Total memory quota | `16 MiB` (`DEFAULT_SCRIPT_MAX_TOTAL_BYTES`) |
| Exhaustion policy | `ExhaustionPolicy::RaiseSystemLimit` |
| Atom delta limit | `4,096` dynamic atoms (`DEFAULT_SCRIPT_ATOM_DELTA_LIMIT`) |
| Clock and entropy | `ClockEntropyProvider::CoarsenedClock { resolution_ns: 100_000 }` |
| Execution engine | Safe interpreter (`with_jit(false)`) |
| Reentrant BIFs | Denied (`allow_reentrant_bifs = false`, `allow_reentrant_thread_bifs = false` below `TrustedNode`) |

### `ScriptSandboxBuilder` methods

- `with_beam_module` / `with_beam_module_named` / `with_beam_modules`: validate
  and load raw `.beam` bytecode.
- `with_app_zip_bytes`: parse an in-memory `.zip` archive and load all `.beam`
  modules it contains.
- `with_embedded_application`: install and preload an `EmbeddedApplication`.
- `with_boot_image`: restore from a shared `Arc<PrevalidatedBootImage>` while
  isolating mutable heaps, inline caches, atom delta, and quotas.
- `with_surface`: set `SandboxSurface` (`PureScript`, `SupervisedActors`,
  `StatefulIsolate`, `VirtualNode`, `TrustedNode`) and reset `BifVisibilityMask`
  to that surface's default while preserving `AllowedModules`.
- `with_allowed_modules`: configure `AllowedModules::All`,
  `AllowedModules::allow_only(...)`, or `AllowedModules::deny(...)`.
- `with_mask_override` / `with_policy`: customize individual BIF slots or replace
  the full `SandboxPolicy`.
- `with_allow_reentrant_bifs` / `with_allow_reentrant_thread_bifs`: opt into
  same-pid reentrant `#[bif]` calls (`Async` and `Fiber`), `fun_async`
  closures, and `call_fun`. Under `ScriptSandbox`, the `SandboxPolicy` gate
  runs first so a denied `Thread` BIF raises `error:undef`; once both
  `allow_reentrant_bifs` and `allow_reentrant_thread_bifs` permit it,
  `schedule = "thread"` reentrant BIFs are rejected at admission with
  `error:notsup` because OS worker threads run outside the synchronous virtual
  clock. Virtual-clock `BifAsyncCtx::sleep` and `BifFiberCtx::sleep` resolve
  deterministically without wall-clock waiting, while awaiting an external
  non-VM future completes normally if immediately ready and returns
  `ScriptEvalError::Blocked` when evaluation stalls without producing a result.
- `with_memory_quota` / `with_atom_delta_limit` / `with_clock_entropy`: override
  memory bounds, atom delta ceiling, and clock/RNG realm.
- `with_jit`: request Cranelift JIT execution (returns
  `ScriptSandboxError::JitUnavailable` unless the `jit` Cargo feature is active).
- `with_signed_code_verifier` / `with_code_load_policy`: choose which signed
  modules `load_signed_beam` and guest `code:load_binary/3` calls may load. The
  default, `CodeLoadPolicy::FrozenBootOnly`, refuses all of them.
- `with_extension`: share a Rust value with the sandbox's native functions, see
  [Share Rust values inside one VM](embedding.md#share-rust-values-inside-one-vm).
- `with_audit_sink`: attach a downstream `AuditSink` (such as
  `CborVecAuditSink`) receiving structured capability and quota audit events.
  Each `AuditRecord` holds the `isolate_id` and the `event`, with no sequence
  number; `CborVecAuditSink` returns records in append order, which can differ
  from the order events were raised when several isolates share one sink.

### `ScriptSandbox` methods

- `eval_call::<Out>(module, function, args, max_fuel_reds)`: encode `args`
  (`EvalArgs`), spawn a single BEAM process, drive it synchronously on the
  calling thread up to `max_fuel_reds` reductions, and decode the return term
  into `Out`.
- `eval_call_raw(module, function, args, max_fuel_reds)`: slice-based sibling
  accepting `&[OwnedTerm]` and returning `OwnedTerm`.
- `load_beam(bytes)`: load a module the host trusts and return its name. It
  replaces a loaded module of the same name. An `-on_load` function runs under
  the `SandboxPolicy` with at most `policy.max_fuel` reductions (one billion when
  unset). With `with_jit(true)`, the module is compiled before this returns.
- `load_signed_beam(envelope)`: the same, for a module the `CodeLoadPolicy`
  admits. A refused module is never decoded, so it uses none of the sandbox's
  atoms.
- `extension::<T>()` / `insert_extension(value)`: read or store a value the
  sandbox's native functions share.
- `memory_snapshot()`: inspect live and peak `IsolateMemorySnapshot` counters.
- `remaining_atom_delta()`: query remaining dynamic atom capacity before hitting
  `ScriptEvalError::AtomLimitExceeded`.
- `reset_heap()`: terminate and reap any residual processes and drain resource
  finalizers immediately. Returns `true` once every process and queued spawn is
  gone. A sandbox the memory quota terminated never schedules guest code
  again, but retirement still succeeds there because it delivers kill signals
  without running guest code. Every call on a terminated sandbox returns the
  error that terminated it, `MemoryQuotaExceeded` or `AtomLimitExceeded`,
  before any other check and without starting a process.
- `policy()` / `has_jit()`: inspect the active `SandboxPolicy` and JIT status.

### Load errors

A module that cannot load returns `ScriptSandboxError::Vm`, with the reason in
its message. A load that reaches a limit of the sandbox returns
`ScriptSandboxError::LoadStopped` with the matching `ScriptEvalError`:
`FuelExhausted`, `MemoryQuotaExceeded`, or `AtomLimitExceeded`.

### `ScriptEvalError`

| Variant | Cause |
| --- | --- |
| `Undef { module, function, arity }` | Target MFA does not exist or is blocked by `SandboxPolicy` |
| `FuelExhausted { budget_reds }` | Execution exceeded the effective fuel budget (`min(max_fuel_reds, policy.max_fuel)`); actor is reaped |
| `Blocked` | Execution reached quiescence without completing the call (for example, blocked in a `receive` with no runnable producers) |
| `MemoryQuotaExceeded` | Allocation exceeded `IsolateMemoryQuota`, including a raised reason too large to copy out within the remaining quota |
| `AtomLimitExceeded` | New atom creation exceeded `atom_delta_limit` or atom byte quota |
| `Exception { class, reason }` | Uncaught BEAM exception (`error`, `exit`, or `throw`) |
| `Encode(EncodeError)` | Rust argument encoding failed |
| `Decode(DecodeError)` | BEAM return term did not match `Out` |
| `InvalidInput(String)` | Empty or oversized module/function name or arity over `255` |

A memory refusal anywhere in the sandbox during a call, including in a
process the script spawned, makes a call that ends in `system_limit` or
`killed` report `MemoryQuotaExceeded` instead of an exception.

## Capability rings (`SandboxSurface`)

1. `PureScript`: pure compute, pattern matching, arithmetic, lists, maps,
   binaries, math, unicode, regex (`re` via cooperatively yielding pure-Rust
   `erly-pcre2`, bounded by the isolate's fuel and memory quotas with a per-VM
   pattern cache and zero-copy `TrackedBinBox` UTF-8 tracking), JSON, zlib, and
   `[safe]`-enforced `binary_to_term`. Blocks processes, mailboxes, `self/0`,
   `node/0`, ETS, process dictionary, timers, introspection, and all host I/O.
2. `SupervisedActors`: adds isolate-local processes, links, monitors, timers,
   mailboxes, and process dictionaries.
3. `StatefulIsolate`: adds isolate-private ETS tables (with the `ets` Cargo
   feature), `persistent_term`, `counters`, and `atomics`.
4. `VirtualNode`: adds virtualized filesystem (`VfsProvider`), socket
   (`SocketProvider`), port (`PortCapability`), and logging realms.
5. `TrustedNode`: unrestricted OTP node surface.

### Reentrant BIF admission (`SandboxPolicy`)

`SandboxPolicy` opt-in flags (`with_allow_reentrant_bifs`,
`with_allow_reentrant_thread_bifs`, defaulting to `false` below
`SandboxSurface::TrustedNode`) apply to `ScriptSandbox` and lower-level
`CodeServer` sandbox policies. When denied, direct reentrant `#[bif]`
calls and reentrant `fun_async` closures raise `error:undef`:

- **`allow_reentrant_bifs` (default `false` below `TrustedNode`):** Configured
  with `SandboxPolicy::with_allow_reentrant_bifs(bool)`. When `true`, enables
  `Async` and `Fiber` reentrant BIFs plus `fun_async` and `call_fun` /
  `call_fun_caught`. Setting it to `false` disables all reentrant schedules,
  including `Thread`.
- **`allow_reentrant_thread_bifs` (default `false` below `TrustedNode`):**
  Configured with `SandboxPolicy::with_allow_reentrant_thread_bifs(bool)`. When
  both `allow_reentrant_bifs` and `allow_reentrant_thread_bifs` are `true`,
  additionally enables `schedule = "thread"` reentrant BIFs under a `CodeServer`
  sandbox policy (still rejected with `error:notsup` on synchronous
  `ScriptSandbox`).
- **Process operations remain ring-gated:** Enabling `allow_reentrant_bifs =
  true` on `SandboxSurface::PureScript` still denies `send`, `call`, and
  process dictionary (`pdict_get` / `pdict_put`) operations with `error:undef`
  unless `SandboxSurface::SupervisedActors` (or higher) is active.
- **`VmIsolate` facade defaults:** The `dreamvm::sandbox::VmIsolate` facade
  configures isolation through `IsolateConfig` (`VirtualIoRealm`,
  `IsolateMemoryQuota`, `SlicePolicy`, `CodeLoadPolicy`), exposes no
  `SandboxPolicy` setter, and starts with reentrant BIFs enabled under its
  default code-server policy.

## `VmIsolate` isolates

When an application runs multi-process or bridge-connected BEAM isolates that
need shared pre-warmed boot images, custom `VirtualIoRealm` providers, or
cooperative round-robin scheduling across tenants, construct a capability-gated
`dreamvm::sandbox::VmIsolate` via `VmIsolate::new(cfg)` or
`VmIsolate::from_snapshot(&image, cfg)`. `IsolateConfig` and
`IsolateMemoryQuota` hold per-isolate capability restrictions, `VirtualIoRealm`
policies, atom-delta caps, fuel budgets, and memory ceilings. Load modules with
`load_beam(&bytes)` or `load_signed_beam(&envelope)`, evaluate typed calls with
`eval_call`, resume preempted slices with `resume_with_fuel::<R>`, and stop
with `stop()` or `stop_with_timeout(timeout)`. Use `eval_raw` and
`resume_with_fuel_raw` for `OwnedTerm`, or the `_etf` methods for `EtfTerm`.
While an entry call is pending, resume it or call `cancel_call()` before
starting another.

```rust
use std::time::Duration;
use dreamvm::sandbox::{
    CborVecAuditSink, ExhaustionPolicy, IsolateConfig, IsolateFuelBudget,
    IsolateId, IsolateMemoryQuota, IsolateOutcome, VirtualIoRealm, VmIsolate,
};

let fixture = "priv/beam/factorial.beam";
# let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
#     .join("../dreamvm-test-support/fixtures/factorial.beam");
let beam_bytes = std::fs::read(fixture)?;
let audit = CborVecAuditSink::new();
let cfg = IsolateConfig::new(IsolateId(1))
    .with_memory_quota(IsolateMemoryQuota {
        max_total_bytes: 16 * 1024 * 1024,
        on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
        ..IsolateMemoryQuota::default()
    })
    .with_io_realm(VirtualIoRealm::strict_pure())
    .with_audit_sink(audit);

let isolate = VmIsolate::new(cfg)?;
isolate.load_beam(&beam_bytes)?;
assert_eq!(isolate.isolate_id(), IsolateId(1));
let outcome: IsolateOutcome<i64> =
    isolate.eval_call("factorial", "fact", (5_i64,), IsolateFuelBudget::new(10_000))?;
assert_eq!(outcome, IsolateOutcome::Completed(120));
let _ = isolate.stop_with_timeout(Duration::from_secs(1));
# Ok::<(), Box<dyn std::error::Error>>(())
```

A bridge admits a typed value with `send` and decodes it under the receiving
isolate's atom and memory quotas. Only the endpoint's owner can receive from
it. A closed endpoint can still deliver queued messages. Decode failures
consume the message.

```rust
use dreamvm::sandbox::{IsolateConfig, IsolateFuelBudget, IsolateId, IsolateOutcome, VmIsolate};

let sender = VmIsolate::new(IsolateConfig::new(IsolateId(1)))?;
let receiver = VmIsolate::new(IsolateConfig::new(IsolateId(2)))?;
let started = sender.eval_call::<i64>("erlang", "abs", (-42_i64,), IsolateFuelBudget::new(0))?;
assert!(matches!(started, IsolateOutcome::FuelExhausted { .. }));
let IsolateOutcome::Completed(value) = sender.resume_with_fuel::<i64>(10_000)? else {
    return Err("expected the call to complete".into());
};

let (send, receive) = sender.connect_bridge(receiver.isolate_id(), 128);
send.send(&value)?;
assert_eq!(receiver.bridge_recv::<i64>(&receive)?, Some(42));
# Ok::<(), Box<dyn std::error::Error>>(())
```

Use `send_etf` and `bridge_recv_etf` for ETF values or `bridge_recv_raw`
for a detached term. Pids, ports, and references are replaced with the atom
`undefined`. Resources, closures, and native records are refused.

For a runnable walkthrough of independent quotas, resumption, and typed transfer, see [Multi-tenant isolates](../../../examples/10-multi-tenant-isolates/README.md).

- **Pre-warmed boot snapshots (`PrevalidatedBootImage`):** Snapshot capture at a
  quiescent pre-listen boundary compacts live actor heaps into read-only
  old-generation slices, seals boot atoms, and freezes module bytecode and
  literals into a `PrevalidatedBootImage`. Multiple `VmIsolate` instances share
  those immutable buffers via `VmIsolate::from_snapshot` while keeping private
  inline-cache side-tables, advancing local reference IDs, and reseeding fresh
  OS randomness on restore.
- **Per-isolate memory, atom, and fuel bounds:** `IsolateConfig` and
  `IsolateMemoryQuota` bound per-isolate heap, off-heap binary, ETS, process,
  atom-delta, and mailbox usage (`ExhaustionPolicy::RaiseSystemLimit` or
  isolate-only termination without aborting the host process). `eval_call`,
  `eval_etf`, `resume_with_fuel`, and `IsolateSchedulerPool` preempt execution
  at reduction boundaries and report `IsolateOutcome::Completed`,
  `IsolateOutcome::Idle`, `IsolateOutcome::FuelExhausted`, or
  `IsolateOutcome::Terminated`.
- **Reentrant BIF quotas and bounded shutdown:**
  - Entering a `schedule = "fiber"` reentrant BIF charges a persistent `1 MiB`
    stack reservation against the isolate's process memory quota on entry
    (`error:system_limit` if exceeded) and refunds it on return, unwind, or
    `erlang:hibernate/3`.
  - `schedule = "thread"` workers install the isolate quota account for
    quota-aware VM operations (such as term encoding and off-heap BEAM binary
    allocations), enforcing `max_total_bytes` and `max_binary_bytes` ceilings
    (`error:system_limit` on refusal), while ordinary direct Rust allocations
    (such as a local `Vec`) are not capped by the isolate quota ceiling.
  - `VmIsolate::stop_with_timeout(timeout)` enforces one monotonic `timeout` across core
    drain and worker joins (with scheduler joins and resource cleanup occurring
    outside that deadline), returning `VmIsolateShutdownOutcome::TimedOut` if a
    blocked `Thread` worker exceeds the deadline and detaching that worker
    cleanly; its thread-pool permit is released once the worker body and its
    Rust guards finish (before OS thread-local destructors run).
- **Default-deny I/O realm (`VirtualIoRealm`):** Host filesystem, network, OS
  subprocess ports, clocks, and dynamic code loading remain blocked unless
  explicitly granted through `VfsProvider` (`BoundedMemFs`), `SocketProvider`
  (`IpCidr` egress allowlists), `PortCapability` (`VirtualPortRegistry`,
  `VirtualPipeRegistry`), `ClockEntropyProvider`, and `CodeLoadPolicy`
  (`SignedCodeVerifier`).
- **Cross-isolate value bridges and redacted crashdumps:** `IsolateBridge`
  copies value terms between `IsolateEndpoint` handles under an explicit byte
  ceiling while recording CBOR events to an `AuditSink`. Isolate crashdumps omit
  sibling isolates and redact processes marked with
  `process_flag(sensitive, true)`.
- **Decoding `EtfTerm` (`erly_etf::Term`) integer tags:** When inspecting ETF
  results from `eval_etf` or `IsolateBridge`, `EtfTerm::SmallInteger(u8)`,
  `EtfTerm::Integer(i32)`, and `EtfTerm::BigInt(BigInt)` reflect the wire tag
  (`SMALL_INTEGER_EXT`, `INTEGER_EXT`, and `SMALL_BIG_EXT` / `LARGE_BIG_EXT`),
  whose numeric ranges can overlap when an external encoder emits non-minimal
  tags. Prefer `eval_call` for typed decoding, or `erly_etf::term_to_i64` /
  `erly_etf::term_to_u64` instead of matching a single integer variant.
