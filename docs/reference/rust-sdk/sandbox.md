# Script sandbox and isolate reference

**Stability: experimental.** Capability rings, quota knobs, and bridge types may
change before 1.0.

`dreamvm::sandbox` (gated on the `beam-core` Cargo feature) provides two
in-process isolation surfaces:

- [`ScriptSandbox`](#scriptsandbox): synchronous, single-threaded BEAM script
  evaluator with zero Tokio dependency and zero background scheduler threads.
- [`SnapshotVm`](#snapshotvm-isolates) (`VmProfile::SandboxedIsolate`): full
  multi-process sandboxed isolate API supporting `VirtualIoRealm`,
  `IsolateBridge`, and `IsolateSchedulerPool`.

## `ScriptSandbox`

### Defaults

| Setting | Default |
| --- | --- |
| Surface | `SandboxSurface::PureScript` |
| Total memory quota | `16 MiB` (`DEFAULT_SCRIPT_MAX_TOTAL_BYTES`) |
| Exhaustion policy | `ExhaustionPolicy::RaiseSystemLimit` |
| Atom delta limit | `4,096` dynamic atoms (`DEFAULT_SCRIPT_ATOM_DELTA_LIMIT`) |
| Clock and entropy | `ClockEntropyProvider::CoarsenedClock { resolution_ns: 100_000 }` |
| Execution engine | Safe interpreter (`with_jit(false)`) |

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
- `with_memory_quota` / `with_atom_delta_limit` / `with_clock_entropy`: override
  memory bounds, atom delta ceiling, and clock/RNG realm.
- `with_jit`: request Cranelift JIT execution (returns
  `ScriptSandboxError::JitUnavailable` unless the `jit` Cargo feature is active).
- `with_audit_sink`: attach a downstream `AuditSink`.

### `ScriptSandbox` methods

- `eval_call::<Args, Out>(module, function, args, max_fuel_reds)`: encode `args`
  (`ScriptCallArgs`), spawn a single BEAM process, drive it synchronously on the
  calling thread up to `max_fuel_reds` reductions, and decode the return term
  into `Out`.
- `eval_call_raw(module, function, args, max_fuel_reds)`: slice-based sibling
  accepting `&[OwnedTerm]` and returning `OwnedTerm`.
- `memory_snapshot()`: inspect live and peak `IsolateMemorySnapshot` counters.
- `remaining_atom_delta()`: query remaining dynamic atom capacity before hitting
  `ScriptEvalError::AtomLimitExceeded`.
- `reset_heap()`: terminate and reap any residual processes and drain resource
  finalizers immediately.
- `policy()` / `has_jit()`: inspect the active `SandboxPolicy` and JIT status.

### `ScriptEvalError`

| Variant | Cause |
| --- | --- |
| `Undef { module, function, arity }` | Target MFA does not exist or is blocked by `SandboxPolicy` |
| `FuelExhausted { budget_reds }` | Execution exceeded `max_fuel_reds` reductions; actor is reaped |
| `MemoryQuotaExceeded` | Allocation exceeded `IsolateMemoryQuota` |
| `AtomLimitExceeded` | New atom creation exceeded `atom_delta_limit` or atom byte quota |
| `Exception { class, reason }` | Uncaught BEAM exception (`error`, `exit`, or `throw`) |
| `Encode(CoreEncodeError)` | Rust argument encoding failed |
| `Decode(CoreDecodeError)` | BEAM return term did not match `Out` |
| `InvalidInput(String)` | Empty or oversized module/function name or arity over `255` |

## Capability rings (`SandboxSurface`)

1. `PureScript`: pure compute, pattern matching, arithmetic, lists, maps,
   binaries, math, unicode, regex, JSON, zlib, and `[safe]`-enforced
   `binary_to_term`. Blocks processes, mailboxes, `self/0`, `node/0`, ETS,
   process dictionary, timers, introspection, and all host I/O.
2. `SupervisedActors`: adds isolate-local processes, links, monitors, timers,
   mailboxes, and process dictionaries.
3. `StatefulIsolate`: adds isolate-private ETS tables, `persistent_term`,
   `counters`, and `atomics`.
4. `VirtualNode`: adds virtualized filesystem (`VfsProvider`), socket
   (`SocketProvider`), port (`PortCapability`), and logging realms.
5. `TrustedNode`: unrestricted OTP node surface.

## `SnapshotVm` isolates

For multi-process or bridge-connected isolates that require custom
`VirtualIoRealm` providers (`BoundedMemFs`, `EgressAllowlist`,
`VirtualPortRegistry`) or `IsolateBridge` channels, configure `IsolateConfig`
with `SnapshotVm::new_sandboxed_isolate` or `SnapshotVm::isolate_from_snapshot`,
and schedule rounds through `IsolateSchedulerPool`. See
[trust and isolation boundaries](../../concepts/trust-and-isolation.md) for the
full threat model.
