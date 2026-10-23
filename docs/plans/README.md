# Remaining work

Native Rust interop and performance are equal shipping requirements. The
[runtime delivery plan](runtime-architecture-ceiling-removal.md) tracks broader
native execution and integrated qualification. The
[performance recovery plan](otp-performance-gap-closure.md) tracks remaining
structural costs and original-workload recovery; that implementation arc is
paused. [Performance status](../perf/status.md) owns numerical standing and
its evidence limits.

## Implementation and qualification plans

| Plan | Current boundary and work left |
| --- | --- |
| [Runtime delivery](runtime-architecture-ceiling-removal.md) | Supported same-pid homes and callbacks are implemented; broader native execution, mixed-language costs, resource/scaling evidence and release acceptance remain |
| [Performance recovery](otp-performance-gap-closure.md) | Paused; remaining effects, native calls/frames/helpers, data operations, literals, preserving Minor and startup costs need implementation and historical recovery evidence |
| [Term preparation](term-preparation-and-ownership.md) | Leaf candidates for measured preparation, copying and scratch improvements; independent of further interop implementation |
| [Conformance coverage](conformance-corpus-breadth.md) | Harness and recording mechanisms exist; refresh current-runtime evidence, resolve partial runs, review classifications and expand useful upstream coverage |

Plans track unfinished outcomes and acceptance, not completed implementation
sequences. Current behavior belongs in scopes, design contracts and public
guidance; dated measurements and Git history retain evidence and chronology.
Delete a plan after its remaining outcomes are accepted and references are
repaired. Passing an endpoint test does not close shared shipping evidence.

## Proposed and conditional work

[First-class Rust/BEAM interop](first-class-rust-beam-interop.md) is a proposed
design for typed value/call composition, serialized async service callbacks,
native authoring and captured Rust funs. Its API sketches are not current SDK
capabilities or an additional mandatory shipping sequence.

[Conditional runtime extensions](runtime-architecture-continuation.md) keeps
unselected term layouts, heap/mailbox policies, native-engine and deployment
candidates. Promote one for a concrete consumer or attributed cost. Literal
areas, preserving Minor and the remaining S4 native product are already
selected by the performance plan and are not conditional alternatives.

The [backlog](../process/backlog.md) owns smaller cross-cutting work, later
product work and triggered follow-ups. Crate scopes own local deferred work.
The [roadmap](../design/roadmap.md) retains milestone and deployment goals.
Do not duplicate those queues in a new plan or resurrect rejected experiments
without new evidence.

## Current references

The [Rustler compatibility ledger](rustler-shim-ledger.md) describes the
supported source profile, deliberate declines and proof boundaries. CLI
compatibility inspection names its stable path. It remains a reference,
not an implementation queue. The completed runtime-adapter inventory and its
checker are removed; [ADR 0048](../decisions/0048-direct-runtime-authority-cutovers.md)
retains the single-authority cutover rule.

Use the [process contract](../design/process/rust-beam-process-convergence.md),
[native execution contract](../design/native/native-execution-contract.md),
[boot design](../design/boot-startup.md) and
[conformance harness](../design/testing/conformance-harness.md) for implemented
boundaries. Follow the [working loop](../process/loop.md) for focused checks,
measured choices and validation at integrated cutovers.
