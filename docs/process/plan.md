# Current work

## Direction

DREAM has completed its Wave 6 single-authority cutover onto the seven
`dreamvm-core-*` runtime crates (`Rust 1.100.0`, all 20 legacy C1/C3 runtime
crates and `dreamvm-boot-image` deleted), its post-cutover ERTS de-mirroring and
test-oracle normalization, its `dreamvm-test` SDK and workspace test-suite
acceleration (`dreamvm-embedded-bundles`, live `OtpOracle` / `OtpOraclePool`,
`compile_erl` caching, parameterized `#[dreamvm_test::test]`, and consolidated
CLI/host-runtime integration suites), and its initial `Ring 0` through `Ring 5`
(`P1` through `P12`) inside-out performance program, qualified in
[post-wave6-inside-out-qualification-2026-11-22.md](../perf/runs/post-wave6-inside-out-qualification-2026-11-22.md).
Native Rust interop and performance remain equal shipping requirements under
[ADR 0058](../decisions/0058-deliver-interop-and-performance-together.md) and
[ADR 0048](../decisions/0048-direct-runtime-authority-cutovers.md).
The [plan index](../plans/README.md) routes specialized work; the
[backlog](backlog.md) owns durable follow-up items.

## Inside-out `Pass 3` performance continuation (active priority)

Waves 0 through 6 (`dreamvm-core-*` micro-core foundation, actor kernel,
whole-module and per-function Cranelift JIT with mid-turn OSR, peripheral crate
re-hosting, `CoreVm` sole CLI/VM engine, clean-slate `dreamvm-native` and
`dreamvm-test` facades, `surface-inventory.md`, complete deletion of the 20
legacy C1/C3 crates, ERTS de-mirroring, and `P1` through `P12` optimizations)
are integrated and qualified in [status.md](../perf/status.md).

Active performance continuation (`N1` through `N6` in
[inside-out-optimization-map.md](../perf/inside-out-optimization-map.md))
proceeds strictly inside-out to close the remaining `Pass 3` (`<= 1.5x` OTP)
and sub-1.0x OTP rows alongside pre-0.1 (`0.1.0-dev`) Rust/BEAM interop:

1. **`Ring 2` native-to-native call ABI (`N1`):** emit direct native calls
   across intra-module functions and `ExportIC`-cached cross-module targets so
   non-tail `fib`, `mutual`, `callext`, `callext_bif`, `json_rt`, and
   Elixir/Phoenix call chains stay in native frames without returning
   `StepOutcome` / `RAW_KIND_MODULE_SWITCH` to Rust.
2. **`Ring 0` cons-spine minor GC, `BigInt` scratch reuse, and `100K` actor
   compaction (`N2`, `N3`):** specialize `TAG_CONS` spine evacuation in
   `RegionOwner::collect_minor` (`sieve` `11.88x`), reuse thread-local Karatsuba
   scratch (`factorial` `1.62x -> <= 1.5x`), and split cold fields out of
   `ActorColdExec` (`100,000`-worker PSS `5.629 -> <= 3.0 KiB`).
3. **`Ring 1`, `Ring 3`, and `Ring 4` targeted `Pass 3` closures (`N4`, `N5`,
   `N6`):** fuse `BsMatch` SSA bit-offset checks (`binary_parse` `4.23x`), add
   direct `ETS` `lookup`/`insert` entrypoints (`ets_rw` `4.28x`), inline
   uncontended `monitor`/`demonitor` and `counters:add/3` (`gen_server` `2.93x`
   wall, `counters_add` `3.58x` ins), and write AEAD/TLS output `RefcBin`
   buffers in place with cached key schedules (`crypto_aead` `2.85x`,
   `tls_record` `1.67x`), compounding into full-stack Phoenix LiveView
   `pingpong` and `saturation` (`5.71x` to `7.47x` -> `<= 1.5x`).

## Runtime delivery

The unified `dreamvm-core-*` runtime establishes pointer-free `RawWord`s,
explicit `RegionOwner` and `DetachedTerm` ownership, complete roots, causal
signal ingress, and exclusive scheduler execution. Functional completion of the
single-authority cutover does not by itself establish performance recovery or
99%+ native JIT coverage; those outcomes are owned by the inside-out
optimization program above.

Async, Thread, and Fiber homes use one resident mailbox and interpreter-based
same-pid apply for exported MFAs and owned local or external funs. Initial
targets share ordinary loading and error-handler rules; embedded runtimes
require explicit code admission. Thread preserves its OS thread, pool permit
and finalizer. Fiber retains its actual coroutine and boot task under complete
roots, then restores them on the original scheduler thread. Its boot-bank
storage cost remains unfinished.

Typed and raw services serialize owned BEAM actions in the original callback
loop, preserving state and reply capabilities across suspension. Their async
factories borrow an exclusive initialization context before returning state.
Async, Thread, service actions and initialization can call a typed service and
resolve its registry name under the original pid and dictionary. Existing
resident monitor-alias ownership handles admission, reply matching, monitor
down, timeout, cancellation and finite mailbox cleanup; no helper pid or
second unread queue serves these operations. A timeout retires the reply wait
before mailbox reuse. Dropping an admitted AsyncCtx or initialization request
future also retires the wait while leaving that caller usable. Accepted server
work may continue. Thread and Fiber calls are synchronous; a caller's process
teardown remains terminal. Serialized service actions keep their request through
the continuation, timeout, or service teardown. Resolver application still
runs under the original process; dropping an active async resolver retains its
process-terminal apply policy. Fiber calls use the same request transaction after
resolution, preserving borrowed inputs and infinite reply waits. Fiber sends
share that name resolver before their committed message-publication
transaction.

Process-aware callbacks select an owned same-pid MFA call or an owned local or
external fun call through the existing handoff. The restored caller supplies
the result to a one-shot Rust continuation; parked roots and executing
generations survive the child.
`Node::with_process` runs borrowed external Rust bodies on their caller
executor as an external `AsyncFutureHome` with an ordinary `AsyncCtx`. Repeated
calls share its pid, dictionary, mailbox and resource owner; return ends it
`normal`, panic or future drop kill it, and an actor that ends first closes the
body. Imported pid scopes remain addresses and isolated
eval remains a separate caller. Supported homes retain nested roots, hosted
supervision, process-local state and resource terminals. Native proc_lib reports
query visible foreign neighbours under the dying caller; same-pid trace takeover
and priority-mail controls retain unread order and one Rust resumption.
Broader native execution consumes the same handoff. Integrated release
qualification and attributed cost removal continue together.

Native application uses a real embedded tail-call support module for owned
funs and unresolved MFAs. Minimal application-only runtimes need
no separately loaded OTP erlang module. Fun-entry errors retain the real
bridge frame; accepted callees eliminate it through ordinary tail-call rules.

The [process contract](../design/process/rust-beam-process-convergence.md) and
[ProcessHome design](../design/process/process-home-mailbox.md) own that
consumer. Public imports and process-home references describe its active
endpoints. Functional completion does not establish joint shipping evidence.

The [performance plan](../plans/otp-performance-gap-closure.md) and
[inside-out optimization map](../perf/inside-out-optimization-map.md) require
every original pre-C1/C3 row to recover on its own workload and metric, with
bounded, preemptible BEAM reduction behavior (not exact ERTS reduction counts),
through the `Ring 0` to `Ring 5` (`N1` to `N6`) continuation queue. The
[status page](../perf/status.md) separates qualified campaigns from spike
results. [Recovery lessons](../perf/c1-c3-recovery-lessons.md) preserve what
complete runtime measurements reveal about copying, generic operation
protocols, missing native work, and shared ownership contention.

Physical coallocation, cold record growth, mailbox backing, receive transport,
and native entry/poll policy remain measured choices. Start with the existing
implementation and remove unnecessary work. Replace a coupled layout when a
complete consumer justifies the safety and resource cost of doing so.

## Compatibility and supported capabilities

Pinned-OTP behavior remains mandatory. The
[public gap register](../reference/otp-parity-gaps.md) records observable
deviations, optional capabilities, and durable boundaries. Runtime changes
retain independent interpreter and OTP controls.

Linked application Rust functions and normal/dirty Rustler callbacks execute
through the selected runtime. The unchanged ported-NIF source agrees with
stock Rustler 0.37.4 across its value, resource-lifecycle and custom-tracer
expressions. The external linked consumer also qualifies exact VM activation,
retained generations, resource monitors, dirty-body completion after caller
death, final-owner lifetime, and load-callback rollback with successful retry.
Include those callbacks beside interpreted same-pid apply when changing shared
runtime boundaries. The [shim ledger](../plans/rustler-shim-ledger.md) preserves
the supported profile and permanent declines; its
[source-version policy](../crates/dreamvm-rustler-shim.md#supported-source-version)
requires a concrete consumer before an upstream upgrade. Ordinary application
assembly and integrated release acceptance remain separate required checks.

AOT remains an internal compiler and inspection capability. Its later
execution and public packaging consume the shared native contracts; it is not
an alternate shortcut around binding or statepoint lifetime. The
[AOT design](../design/native/aot-compilation.md) and [conditional portfolio](../plans/runtime-architecture-continuation.md)
record the trigger.

Boot keeps the measured Stored archive default with image activation detached.
The [boot design](../design/boot-startup.md) preserves that decision; dormant
carriage cleanup remains in the backlog.
NIF-cost automation remains at the empty-overlay pause; physical instruction
counts do not invent BEAM reductions.

## Conformance and release

The [conformance harness](../design/testing/conformance-harness.md)
and [breadth plan](../plans/conformance-corpus-breadth.md) protect real fixtures,
independent engine identity, upstream coverage, and useful test tiers. Expand
coverage for actual missing behavior; do not make full-suite iteration the
mechanism for a reversible performance spike.

Use focused checks to resolve implementation questions and validate coherent
batches at complete cutovers. Final release acceptance requires the supported
interop homes, original benchmark recovery, fairness/scaling, resource and
density bounds, current public documentation, and the required full release
checks.

Conditional deployment, checkpoint/restore, restricted realms, host-wide text,
and new physical engines enter only with a concrete consumer or measured cost.
The product is not shipped on an expectation that later structural work will
make its basic operations coherent or fast.
