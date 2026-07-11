# 08 -- Observability: native pids that never lie

Principle: mirror the BEAM surface where the underlying data is real,
extend under `dreamvm:*` where it is not, and NEVER fabricate -- a marked
sentinel beats a plausible lie. The existing ecosystem tooling
(observer_cli, recon, etop -- all pure Erlang over `process_info` /
`statistics` / `system_info`) must work on a node full of native pids
without crashing, without special-casing, and without being lied to.

## `process_info` on a native pid

- REAL (the data exists): `message_queue_len`, `messages`, `links`,
  `monitors`, `monitored_by`, `registered_name`, `trap_exit`,
  `priority`, `group_leader`; `status` for in-scheduler processes
  (honest sentinel for host-driven ones).
- SCOPED: `memory` / `heap_size` / `stack_size` report the VM-tracked
  portion only -- Rust-side state is system-heap and explicitly NOT
  included (that number lives in `dreamvm:native_info`, honestly labeled).
- SENTINELED: `current_function` on a native pid is `undefined` -- the
  in-contract value OTP itself uses when there is no meaningful current
  function, which every tool already handles. (Not a fake MFA and not a
  negative arity: `-1` violates the `arity()` type and trips typed
  consumers.) The type identity lives where identity belongs:
  `initial_call` = `{dreamvm_native, TypeName, 0}`-shaped with a valid
  arity, plus `dreamvm:native_info/1`.
- `dictionary` = `[]` (native code has no pdict; the shape stays a
  proplist).
- RULE: no `process_info` field ERRORS on a native pid. This surface is
  additive/DREAM-only and never differentially compared against OTP.

## `dreamvm:native_info` -- the native-tier lens

- `dreamvm:native_info/1` -> `#{type, home => scheduler | host_runtime,
  crate (name+version), rust_memory (bytes | unknown), pending => none |
  trap | await, resources => [{TypeName, Count}]}`. `rust_memory` is
  `unknown` at v1 (no per-process attribution on the system heap); an
  opt-in counting-allocator build can upgrade it later, never by
  default. Also lists currently-dangling native imports after a
  breaking reload (`06-imports.md`).
- `dreamvm:native_info/0` enumerates native pids by type;
  `dreamvm:resource_info/1` reports live resource counts by type;
  `dreamvm:build_info/0` reports the native manifest (`07-assembly.md`).
- **`dreamvm:blocking_pool_info/0`** -- in-flight dirty/offload count +
  pool size. Small, honest, and the one introspection surface the
  acceptance demo's cancellation beat actually depends on ("kill the
  request, watch the pool free"). Unlike `rust_memory`, these counts
  are REAL from day one -- derived from the trap seam's own in-flight
  accounting -- never sentineled; the demo beat depends on that.

## State inspection: `#[derive(Inspect)]`

One derive renders a process's Rust state as a map-shaped term on
demand -- serving `dreamvm_native:get_state/1` (the `:sys.get_state`
analog), the crash dump, and any future frozen-process debugger from
the same rendering. `#[inspect(redact(field))]` renders `'$redacted'`;
no derive renders `'$opaque'`.

Rendering runs WHERE the state lives -- a fiber answers at its next
suspend point, a thread-tier process via control message, an async task
on its runtime -- never by another thread poking `!Send` state. A busy
process that does not reach a suspend within the timeout returns
`'$busy'` (a deliberate softening of `:sys`'s exit-on-timeout: an
introspection tool should degrade, not kill). All three sentinels are
documented atoms: no lies, visibly.

## Crash forensics

**The proc_lib-shaped crash report.** A native process's abnormal exit
routes through the SAME logger crash-report path OTP processes use --
`initial_call` (`{dreamvm_native, Type, 0}`), ancestors, the reason --
so recon, logger handlers, and every crash-report consumer see native
crashes in the format they already parse. Small, and on-principle: an
operator's tooling must not need a second format for the native tier.

The BEAM-visible exit reason stays terse (`{rust_panic, Msg}`, bounded)
-- it fans out to every linked process. The crash DUMP carries the fat
context: the captured Rust backtrace, the `Inspect`-rendered (redacted)
state of the dying process, and the `build_info` manifest in every
dump, so "which native crate versions was this node running" is never a
forensic question. This is the same terse-reason / fat-dump split BEAM
already practices.

**Design goal carried forward from the boundary-precedent survey:**
backtraces should LINK across the boundary -- a native crash's trace
continuing into the BEAM frames that entered it. The coroutine library
underpinning the fiber tier documents parent-stack backtrace linkage
from the last resume point; that capability is NOT yet spike-verified
(the fiber spike tested cancellation/panic/cost, not backtraces) --
verify it during D3 before this doc claims it as shipped behavior. The
canonical native-boundary failure of other
ecosystems is observability that "feathers out" at the seam; DREAM
treats cross-boundary attribution (backtraces, reduction accounting via
substrate delta R3, watchdog naming the native type + function on a
long schedule) as part of the product, not tooling polish.

## The operator's existing tools work (verify, then claim loudly)

Two mechanisms are expected to be nearly free because native processes
share the BEAM seams by construction; both are verified as part of the
observability increment and then claimed as product:

- **`erlang:trace/3` send/receive flags on native pids.** Message
  tracing observes the mailbox seams, which native processes share
  with BEAM processes -- `:dbg` on a Rust pid's message flow should
  work with zero native-specific machinery (verify; add the recv-side
  hook if one intercept is missing). The `:sys.trace`-style variant
  (log every `Delivery` in/out) is a trivial recv-path hook with high
  demo value: attach `:dbg` from a remote shell and watch a Rust
  process's messages.
- **seq_trace continuity** (`04-messaging.md`): the token crosses the
  boundary invisibly, so seq-trace-based causal tooling sees one
  system.

## Out of scope (deliberate)

Live native stack traces off the crash path; cross-node aggregated
views; any write/control surface (this family is read-only); per-fiber
live stack-depth metrics (the debug-build red-zone probe is a build
tool, not a runtime surface).
