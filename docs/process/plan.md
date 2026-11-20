# Current work

## Direction

DREAM is completing its Wave 6 single-authority cutover onto the seven
`dreamvm-core-*` runtime crates (`Rust 1.100.0`) before continuing its v0.8
Rust/BEAM interoperability and inside-out performance program. Native Rust
interop and performance remain equal shipping requirements under
[ADR 0058](../decisions/0058-deliver-interop-and-performance-together.md) and
[ADR 0048](../decisions/0048-direct-runtime-authority-cutovers.md).
The [plan index](../plans/README.md) routes specialized work; the
[backlog](backlog.md) owns durable follow-up items.

## Immediate Wave 6 cutover closure (active priority)

Waves 0 through 5 (micro-core foundation, actor kernel, register-pinned
Cranelift JIT, peripheral crate re-hosting, and quiet-host paired-slope
qualification recorded in [status.md](../perf/status.md)) and Wave 6 Phases 6.1
through 6.3a (`CoreVm` sole CLI/VM engine, all 12 `dreamvm-bif-*` crates,
`dreamvm-{ets,etf,distribution,port,node,build,boot-image,code-server-cluster,acceptance}`,
`dreamvm-{resources,nif,rustler-shim,fiber,host-runtime,liveview}`, `xtask`,
CI, and retired scope documentation) are integrated on `feat/wave6-integrated`
(paired with `erly` branch `chore/rust-1.100`).

Four concrete steps remain to close Wave 6 and merge to `main`:

1. Finish promoting the clean-slate `dreamvm-native` (`Cargo.toml`, `src/lib.rs`,
   and `benches/native_boundary.rs`, removing leaked `RegionSet*`, `DecodeCursor`,
   `TermRecipe`, and `__private::{bif_traits,error,messaging,process,term}`
   exports) and `dreamvm-test` (`Cargo.toml`, `src/lib.rs`, and `src/cluster.rs`,
   deleting `src/{live,source_selected,stub}.rs` and `tests/zstd_diff.rs`), then
   update the 12 standalone `examples/*` crates (dropping unused
   `dreamvm-atom-table` from `examples/tokenboard/Cargo.toml`), the 11
   `tests/external-consumers/*` fixtures, and their SDK guides/scopes.
2. Delete the 20 superseded legacy crate directories (`dreamvm-term`,
   `dreamvm-sched`, `dreamvm-interp`, `dreamvm-process`,
   `dreamvm-jit-cranelift`, `dreamvm-ir`, `dreamvm-gc`, `dreamvm-code-server`,
   `dreamvm-node-substrate`, `dreamvm-native-code`, `dreamvm-native-statepoint`,
   `dreamvm-error`, `dreamvm-bif-traits`, `dreamvm-messaging`, `dreamvm-timer`,
   `dreamvm-loader`, `dreamvm-persistent-term`, `dreamvm-rust-process`,
   `dreamvm-atom-table`, and `dreamvm-trace`), remove them plus
   `crates/dreamvm-loader/fuzz` and unused `[workspace.dependencies]` from the
   root `Cargo.toml` (retaining re-hosted `dreamvm-fiber`), and drop unused
   empty `fault-inject`, `socket-exit-bench`, and `test-observability` feature
   stubs in `dreamvm-{port,bif-inet,bif-erlang}`.
3. Regenerate `docs/reference/rust-sdk/surface-inventory.md` via
   `cargo xtask surface-inventory --write` and refresh `Cargo.lock`, the three
   `dream.build*.lock` files, and standalone example lockfiles.
4. Run `just gate`, workspace `nextest`, fresh-eyes review, one serialized
   `just preflight`, and `just acceptance`, then fast-forward `erly` `main` and
   `dreamvm` `main`.

## Performance continuation

Once the single-authority cutover lands on `main`, performance work walks up
the stack from `Ring 0` (`dreamvm-core-word` and `dreamvm-core-heap`) through
`Ring 5` (`#[rustler::nif]` and full-stack Elixir/Phoenix) using the tracked
`Pass 0` through `Pass 3` maturity table and `P1` through `P12` safe-Rust
root-cause queue in
[inside-out-optimization-map.md](../perf/inside-out-optimization-map.md). The
[performance plan](../plans/otp-performance-gap-closure.md) and
[first-class interop design](../plans/first-class-rust-beam-interop.md) remain
companion authorities.

## Runtime delivery

Current C1/C3 establishes inert words, explicit heap and Fragment ownership,
complete roots, ingress, resident storage, and exclusive execution. That
accepted authority cut does not establish performance recovery or broader
generated execution. Those outcomes still need their own integrated
qualification beyond the supported same-pid endpoints.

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
`Node::with_process` lends an actual Async caller context to borrowed external
Rust bodies on their caller executor. Repeated calls share its pid, dictionary,
mailbox and resource owner; return, panic, future drop and VM stop use the same
original lifecycle owner. Imported pid scopes remain addresses and isolated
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

The [performance plan](../plans/otp-performance-gap-closure.md) requires every
original pre-C1/C3 row to recover on its own workload and metric, with exact
OTP reductions, through five structural deletions (S1 to S5), a tunables track
and a boot track. The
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
