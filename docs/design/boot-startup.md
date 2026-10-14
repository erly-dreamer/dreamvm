# Boot archives and startup

Status: Current. Dormant image-carriage cleanup remains in the
[backlog](../process/backlog.md#v09-and-pre-10-work); further startup
optimization needs a current attributed cost.

## Current decision

Keep the measured bounded Stored archive policy as the production default and
the explicit compact all-Deflated alternative. Production bundles do not attach
BootImage automatically. The measured image-activation counterfactual regresses
startup.

The [quiet-host result](../perf/runs/boot-image-cold-start-2026-07-22.md) and
[production-default check](../perf/runs/production-default-cold-start-spot-2026-07-22.md)
own those measurements.
[ADR 0039](../decisions/0039-canonical-pre-lowered-boot-image.md) owns
exact-source artifact admission. BootImage production and generated-project
carriage remain dormant; diagnostic activation is separate from production.

## Artifact and cleanup boundary

Dormant production bytes can be removed without changing ordinary raw-BEAM
loading. Decide which diagnostic producer remains useful, then remove unused
build-script and generated-project carriage with its affected consumers.
Confirm ordinary artifact absence and compare bundle/OUT_DIR size and build
cost. Automatic image activation stays disabled unless new evidence selects it.

The [BootImage scope](../crates/dreamvm-boot-image.md) owns the envelope,
admission, and raw fallback. The [code-server scope](../crates/dreamvm-code-server.md)
owns module loading. AOT and BootImage have different artifact, lifetime, and
acceptance contracts.

## Measuring a new startup change

Start from an attributed boot owner or concrete packaging need. Separate VM
construction, archive registration, module load, application boot, and
readiness. Preserve raw-BEAM fallback, exact source/toolchain identity, loader
failure, and generated-project behavior.

Compare the same executable and workload with matched archive/profile inputs.
Report time, instructions, cycles, allocations, faults, peak RSS, bundle size,
and readiness tails where relevant. Warm-cache time is not first-access
latency. The historical synthetic sub-100-ms idea is not a shipping criterion.

The [cold-start experiment](../perf/experiments/cold-start.md) preserves the
measurement method and evidence. Source history retains completed archive
adoption and automatic-image removal.
