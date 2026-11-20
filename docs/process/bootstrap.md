# Repository orientation

Read [AGENTS.md](../../AGENTS.md) for the project contract. This workspace is
self-contained; no external handoff or home-directory design file is required
to understand the active implementation path.

## Product and current direction

DREAM implements a BEAM-compatible VM and native Rust processes on erly
primitives. It runs Erlang/Elixir code and lets Rust participate in the same
process, mailbox, supervision, and distribution model. Public documentation
must describe available behavior accurately.

The [current work](plan.md) and
[joint runtime delivery plan](../plans/runtime-architecture-ceiling-removal.md)
give native Rust interop and performance equal shipping priority. Supported
same-pid homes and process-aware callbacks share the selected process contract;
broader native execution and attributed costs retain their own acceptance. The
[plan index](../plans/README.md) routes other active and conditional work.

The accepted C1/C3 base provides inert execution words, explicit heap and
Fragment ownership, complete roots, ArrivalIngress, ResidentStore, and
RunLease. Async, Thread, and Fiber homes support interpreted same-pid calls
to exported MFAs and owned local or external funs through the resident mailbox. Initial
targets follow ordinary loading and error-handler rules; embedded runtimes
require explicit admission. Thread receive and probe retain the original OS
thread and pool permit. Fiber parks its actual coroutine and boot task under
complete roots, then resumes on the original scheduler thread; its boot-bank
storage cost remains open.

Typed and raw services use that mailbox and one serialized action loop for
BEAM calls from call, cast, info and continuation callbacks. Async service
factories borrow an exclusive initialization context before returning state.
Async, Thread, service actions and initialization support typed caller-owned
`gen_server` requests and registry resolution under the original pid and
dictionary. A timeout retires the reply wait before mailbox reuse. Dropping an
admitted AsyncCtx or initialization request future performs the same cleanup
while leaving that caller usable; accepted server work may continue. Thread
and Fiber calls are synchronous, and serialized service actions remain owned
through their continuation or service teardown. Dropping an active same-pid
`apply` future retains its separate process-terminal cancellation behavior.
See the [process-home reference](../reference/rust-sdk/process-homes.md).

Fiber typed calls also resolve `global` and `via` under the original process,
then use the same resident monitor-alias request transaction. Borrowed inputs
and infinite reply waits remain supported. Registry-based Fiber sends use the
same original-process name resolver before their committed send transaction.

Linked lexical Rust functions and supported Rustler normal/dirty callbacks
execute through existing provider and exact-generation module-load owners.
Process-aware callbacks can select an owned same-pid MFA call or an owned
local or external fun call, then finish in a one-shot Rust continuation after
the caller is restored. Parked caller frames retain roots and executing code
generations; cancellation and close retire user-owned outcomes outside the heap
lease. The [native-function guide](../guides/native-functions.md#call-beam-from-a-process-aware-function)
explains this owned call boundary.

`Node::with_process` supplies a reusable real caller to external async Rust.
Its body, call inputs and result may borrow non-Send local state on the
caller's executor; the context remains exclusive. Calls share the original pid,
dictionary, mailbox and resource owner. Normal return closes that caller; panic, future
drop and VM stop retire its body under the existing terminal authority.
Imported pid scopes remain sending addresses, and isolated eval keeps its own
caller. Native proc_lib reports collect local, cross-home and visible foreign
neighbours through their original query owners. Same-pid priority-mail and
tracer-takeover controls preserve original unread order and one Rust resumption.
Integrated release checks, broader generated execution and original benchmark
recovery remain unfinished. Bounded integer
native execution and spike improvements do not close those boundaries. The
old owning-value backend is removed.

Native application uses a real embedded tail-call support module for owned
funs and unresolved MFAs. Minimal application-only runtimes need
no separately loaded OTP erlang module. Fun-entry errors retain the real
bridge frame; accepted callees eliminate it through ordinary tail-call rules.

The [ProcessHome mailbox design](../design/process/process-home-mailbox.md)
contains the repo-owned replacement for the external draft. RegionSet detachment
now carries root validation, graph discovery, output construction, structural
validation, and publication preparation in one budgeted session. Collection
refreshes source coordinates while retaining prepared output, and pinning waits
for final admission. Synchronous adapters drain the same session. Only runtime
consumers that retain the continuation yield between advances; other callers
remain synchronous. The [core-heap scope](../crates/dreamvm-core-heap.md) describes that
boundary. Physical heap, mailbox and operation choices are revisable through
actual consumers and measurements;
[ADR 0058](../decisions/0058-deliver-interop-and-performance-together.md)
records this planning direction without granting a new unsafe exception.

The [C1/C3 lessons](../perf/c1-c3-recovery-lessons.md) preserve why isolated
layout decisions did not establish whole-runtime speed. Numerical standing and
qualification live in [performance status](../perf/status.md), with exact
identities in dated runs. Do not apply old ratios or retired code profiles to
the current tip.

## Start or resume work

1. Inspect status, current diff, and recent commits. Preserve unfamiliar work
   and do not reset, stash, or change the checkout merely to make it look clean.
2. Read [plan.md](plan.md), the relevant focused plan, and [loop.md](loop.md).
3. Read the scope for the crate whose contract changes. Current private types,
   source, and scoped safety evidence matter more than an old packet checklist.
4. Take a substantial, coherent batch of the highest-priority work through its
   real consumers. Address blockers rather than substituting easier work.
   Reuse existing fixtures and tools to resolve implementation questions.
5. Use focused checks when they answer concrete questions and validate completed
   batches together. Checkpoints do not each require validation. Run full
   required checks at integrated cutover or release.

Layered dependencies, canonical erly identities, real BEAM fixtures, pinned-OTP
behavior, safe Rust by default, and accurate resource ownership remain project
constraints. Existing decisions may evolve; distinguish logical contracts,
current implementation, and open physical alternatives.

## Environment

Use mise.toml-pinned Erlang, Elixir, Gleam, and nextest. Keep the erly checkout
at ../erly available. Local OTP, Elixir, and Gleam source checkouts provide
behavior research;
use their actual locations rather than assuming a home-directory layout.
Do not invent source precedent.

Build and test caches belong on disk. Check whether /tmp is RAM-backed
before choosing scratch space. Linked worktrees use
the guard/init scripts described in AGENTS.md. In the main checkout, check for
concurrent cargo, rustc, or nextest use before selecting the warm cache:

```bash
pgrep -ax 'cargo|rustc|cargo-nextest|nextest'
export CARGO_TARGET_DIR="$HOME/dream-main-disk"
export TMPDIR="$CARGO_TARGET_DIR/tmp"
```

Do not share that cache with a concurrent build. Source history provides
recoverable checkpoints; preserve another agent's working files.

Performance uses frozen ordinary release binaries, matched inputs, correct
hardware counters, and serialized timing where required. Diagnostic builds and
instrumentation explain mechanisms; they do not supply ordinary-release time.
Read [quiet-host measurement](../perf/quiet-host-measurement.md) before timing.

CLI allocation-origin observation does not qualify every embedded composition.
Preserve original producer attribution, shared backing lifetime, and truthful
memory reporting when modifying storage or runtime construction. The allocator
scope and runtime consumer own that evidence.

## Find the right authority

- [Architecture](../design/architecture.md): current crate and ownership map.
- [Process contract](../design/process/rust-beam-process-convergence.md): current
  same-pid semantics and home rules.
- [Operation costs](../design/runtime-operation-costs.md): common work and real
  handoff boundaries.
- [Crate scopes](../crates/): current contracts and private implementation owner.
- [Stewardship](../stewardship/README.md): compatibility, safety, simplicity,
  documentation, and trust.
- [Backlog](backlog.md): durable unfinished work outside the current consumer.
- [Rust SDK](../reference/rust-sdk/README.md): currently available user contracts.
- [Decisions](../decisions/README.md): current judgments, evidence, and amendments.
