# Current work

## Direction

DREAM is completing its v0.8 Rust and BEAM interoperability product. Native Rust
interop and performance are equal requirements before shipping. Neither waits
for a separate architecture arc to finish before informing the design.

The [runtime delivery plan](../plans/runtime-architecture-ceiling-removal.md)
is the primary sequence. It preserves explicit ownership and same-pid process
semantics while reopening expensive physical and operation choices through
complete consumers. [ADR 0058](../decisions/0058-deliver-interop-and-performance-together.md)
records that planning change. The [plan index](../plans/README.md) routes
specialized work; the [backlog](backlog.md) owns the wider queue.

## Performance continuation

Performance recovery is active alongside Rust/BEAM composition. The
[performance plan](../plans/otp-performance-gap-closure.md) orders the work:
recurring slot/call overhead, occupancy and young-data collection, resident
footprint, local messaging, profile-directed native coverage, startup, and
map/literal ownership. Investigate map representation early where it determines
later bookkeeping; do not make that redesign a prerequisite for ordinary
occupancy or physical Old preservation.

Correctness investigations address their actual monitor-publication, compiler
completion, Fiber request and trace boundaries in parallel. A reproduced
failure blocks the affected candidate, not unrelated work. Typed retained-source
decoding and cancellable requests have equal shipping priority through the
[first-class interop design](../plans/first-class-rust-beam-interop.md).
Qualified local improvements and correctness checks do not establish original
benchmark recovery or release acceptance.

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
