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

## Elixir CLI activation

Elixir tools admit the existing startup candidate cohort through ordinary
`code:ensure_modules_loaded/1` before CLI startup. Preparation and activation
share the existing bounded batch workers and resolve the current CodePath in
its exact order. The cohort contains normal startup demands, rather than
additional library, inspection or compiler-definition modules. The complete
Elixir-owned loaded-module sets after a minimal evaluation and a hello
evaluation match pinned OTP. Sibling-application modules whose code paths are
installed by `elixir:start/2` and expression-dependent candidates keep portable
preparation while activating after application path setup or on demand; later
library demands and non-evaluating CLI invocations such as `--rpc-eval`,
`--remsh`, or bare `--no-halt` retain lazy loading.
These are ordinary code loads, so they create no boot-script
`init:fetch_loaded/0` notices. Customized launch paths retain ordinary lazy activation. This includes
plain `-pa` and `-pz`, emulator options, environment-supplied options and paths,
and configured code paths. Elixir's own application path setup precedes CLI
path arguments, so an emulator path cannot be treated as the final search
order before startup.
Named tools classify user paths before translating their raw arguments into
the launcher prefix. Generated standard-library paths cannot masquerade as
user overrides. The original launch state carries that decision through boot;
release-discovered VM arguments and configured paths still retain lazy loading.
The candidate set is checked against the pinned runtime archives.
Ordinary Erlang startup does not request this cohort.
Portable candidates also cover kernel startup demand loads. Those requests
retain their original publication and boot positions; the later CLI batch
filters already loaded members before activation.

Bounded portable-preparation, prewarm and activation workers opt into the
allocation-origin thread caches before entering captured accounting contexts.
Their thread-local cache owners flush and destroy the caches on thread exit.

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
