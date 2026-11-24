# Experiments

Selected experiments explain what changed, what was measured, and what was
learned. Retain notes when they explain a maintained decision or prevent a
useful negative result from being repeated. Correct or remove obsolete and
redundant notes rather than maintaining a session logbook.

Keep rejected ideas in [`../rejected/`](../rejected/README.md). Link to a
longer experiment note only when it adds useful explanation. Raw session
captures belong outside the checkout, not beside either document.

[`TEMPLATE.md`](TEMPLATE.md) suggests the useful content for an entry. Dated
measurement summaries live in [`../runs/`](../runs/README.md); the method and
current standing are in [`../README.md`](../README.md) and
[`../status.md`](../status.md).

## Index

- [AOT/JIT code-generation comparison](aot-jit-codegen-comparison.md)
- [Offset-sharing byte-aligned sub-binaries](arc-b-refc-binaries.md)
- [Cold-start: kernel boot-to-ready latency](cold-start.md)
- [JIT net-win: the blocker to defaulting `unsafe-jit` ON](jit-net-win.md)
- [General/mutual recursion in the JIT: the deopt-side-table (design)](jit-recursion-deopt.md)
- [Make the meter trustworthy: app-latency gate methodology](meter-fix.md)
- [NIF native-call ABI: the "native code" half of v0.7](nif-abi.md)
- [PGO release build: profile-guided optimization erases the JIT carrying cost](pgo-release-build.md)
- [Process-table boxing](process-table-boxing.md)
- [Rustler compatibility performance isolation](rustler-performance-isolation.md)
- [Scheduler decoupled-delivery experiment](scheduler-decoupled-delivery.md)
