# Remaining work

Native Rust interop and performance are equal shipping requirements under
[ADR 0058](../decisions/0058-deliver-interop-and-performance-together.md). The
[performance recovery plan](otp-performance-gap-closure.md) coordinates
inside-out `Ring 0` through `Ring 5` optimization (`N1` through `N6` in the
[inside-out optimization map](../perf/inside-out-optimization-map.md)).
[Performance status](../perf/status.md) owns numerical standing and its evidence
limits.

## Active plans

| Plan | Current boundary and work left |
| --- | --- |
| [Performance recovery](otp-performance-gap-closure.md) | Active; `Ring 0` through `Ring 5` `Pass 3` closure (`N1` native-to-native calls, `N2`/`N3` GC & density, `N4`–`N6` `BsMatch`, `ETS`, `gen_server`, `crypto_aead`) |
| [Conformance coverage](conformance-corpus-breadth.md) | Harness and recording mechanisms exist; refresh current-runtime evidence, resolve partial runs, review classifications and expand useful upstream coverage |

Plans track unfinished outcomes and acceptance, not completed implementation
sequences. Current behavior belongs in scopes, design contracts and public
guidance; dated measurements and Git history retain evidence and chronology.
Delete a plan after its remaining outcomes are accepted and references are
repaired.

The [backlog](../process/backlog.md) owns smaller cross-cutting work, later
product work and triggered follow-ups. Crate scopes own local deferred work.
The [roadmap](../design/roadmap.md) retains milestone and deployment goals.
Do not duplicate those queues in a new plan or resurrect rejected experiments
without new evidence.

## Current references

The [Rustler compatibility ledger](rustler-shim-ledger.md) describes the
supported source profile, deliberate declines and proof boundaries. CLI
compatibility inspection names its stable path. It remains a reference,
not an implementation queue. [ADR 0048](../decisions/0048-direct-runtime-authority-cutovers.md)
retains the single-authority cutover rule.

Use the [process contract](../design/process/rust-beam-process-convergence.md),
[native execution contract](../design/native/native-execution-contract.md),
[boot design](../design/boot-startup.md) and
[conformance harness](../design/testing/conformance-harness.md) for implemented
boundaries. Follow the [working loop](../process/loop.md) for focused checks,
measured choices and validation at integrated cutovers.
