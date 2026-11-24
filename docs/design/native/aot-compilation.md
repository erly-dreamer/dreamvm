# AOT and the shared native compiler

Status: Current for private compilation and inspection. Runtime and public
activation are conditional work.

## Current role

AOT provides deterministic object, assembly, and build-time `.text` compilation
(`--codegen aot|aot-only|aot-closed`). See the
[performance plan](../../plans/otp-performance-gap-closure.md) for current
performance work.

## Shared compiler contract

AOT and JIT share logical execution IR, lowering, helper effects, statepoints,
source attribution, exception reconstruction, and generation semantics. Their
publication mechanisms and machine bytes may differ. Persistent artifacts
exclude transient process, VM, pointer, and compiler-local identity.

A runtime artifact enters through independently owned text/material, exact
product admission, the VM-local service, and a code-server generation binding.
Active and parked continuations retain their required leases. Raw linked addresses, source equality, and catalog presence are not execution
permission. The [native execution contract](native-execution-contract.md) and
[`dreamvm-core-jit` scope](../../crates/dreamvm-core-jit.md) own those joins.
[ADR 0038](../../decisions/0038-aot-native-abi-and-artifacts.md) records the
artifact contract and its later amendments.

## Inspection and optimization

Use existing source-attributed capture to compare useful native instructions
with helper, context, spill, and publication work. A compiler optimization needs
a complete application consumer and a semantic control. Report compile time,
code/metadata bytes, and retained state alongside execution gains. A term
ownership or match-context bottleneck belongs at its actual owner.

Implement shared operations once. Broad generated execution follows the same
mixed-language continuation as interpreted apply. Physical AOT loading does not
require a separate semantic parent stack or fallback protocol.

## Conditional activation

Future runtime and packaging extensions follow [ADR 0051](../../decisions/0051-production-before-reversible-policy.md)
and concrete user consumers. Close target, loader, independently reclaimable
text, exact generation, reload/purge, tracing, exception, yield, root, and
failure behavior on the same source as the candidate. Generated projects need
honest bytecode fallback and versioned artifact provenance.

Measure build/link cost, executable size, readiness, useful execution, and
memory. Preserve supported semantics through interpreter and pinned-OTP
controls. AOT availability is not required for interpreter same-pid apply.

Current implementation and inspection details remain in the
[JIT scope](../../crates/dreamvm-core-jit.md),
[core-code scope](../../crates/dreamvm-core-code.md), and
[AOT/JIT inspection contract](../../perf/experiments/aot-jit-codegen-comparison.md).
Source history and dated evidence retain completed implementation work.
