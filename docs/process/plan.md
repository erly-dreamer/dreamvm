# Current work

## Direction

DREAM is finishing the v0.8 Rust and BEAM interoperability program while
continuing BEAM parity and measured performance work. The immediate product bar
is a coherent external Rust SDK, correct mixed-language runtime behavior,
representative buildable workflows, and public documentation that lets
Rust-first and BEAM-first users succeed without reading maintainer history.

The [roadmap](../design/02-roadmap.md) owns milestone outcomes, the
[backlog](backlog.md) owns the wider durable queue, and crate scopes and ADRs
own implementation contracts. This page names the current portfolio rather
than repeating those authorities.

## Four focused arcs

Detailed sequencing and completion gates live in [`docs/plans/`](../plans/).

### Rustler compatibility — certified high-level profile

The high-level Rustler 0.37.4 source shim lets unchanged native code be tested
on stock Rustler and DREAM. The safe high-level surface, resource
lifecycle, realistic ports, explicit identity provenance, default-unbounded
codec work, weak same-VM resource recovery, `LOCAL_EXT`, aggregate identity
ordering, retained-resource reload, and terminal teardown evidence are
implemented and certified. The integrated workspace gate and fresh
unchanged-source ported-NIF comparison pass. The general C NIF ABI, handleless
environments, arbitrary-thread send, and retrofitted cancellation into
unmodified dirty bodies remain permanently declined. See the
[Rustler plan](../plans/rustler-compatibility.md) and authoritative
[compatibility ledger](../rust-interop/18-rustler-shim-roadmap.md).

### NIF ergonomics and cost — paused at the overlay boundary

The small Rustler-shaped `#[bif]` authoring form, cold cost metadata, immutable
construction-time overlay, and advisory physical-work calibrator are landed.
The production overlay remains intentionally empty. Type/sample descriptors,
instruction-to-reduction policy, generated rows, and executable-specific cost
artifacts are deferred until a reviewed scheduler-semantics policy and concrete
first row justify reopening. See the
[NIF ergonomics and cost plan](../plans/nif-ergonomics-and-cost.md).

### Boot performance — paused before dormant-artifact cleanup

The exact-source OTP BootImage workflow, typed raw fallback, runtime-profile
carriage, and same-executable counterfactual are complete. Quiet-host evidence
rejects current image activation: it makes the central process row 3.50% to
3.58% slower and increases instructions and RSS. The bounded 202-entry Stored
archive candidate improves the primary embedded CLI row by 3.25% and integrated
boot by 8.00% and is now the production default; an explicit `deflated` build
selector retains the compact all-Deflated alternative. Production runtime
bundles no longer attach the losing BootImage path. Its deterministic producer
and generated-project carriage remain dormant pending an explicitly restarted
cleanup or redesign. The historical `<100 ms` synthetic row is a future idea,
not an active completion bar. See the
[boot performance plan](../plans/boot-performance.md) and
[quiet-host closeout](../perf/runs/boot-image-cold-start-2026-07-22.md).

### Build-time AOT — paused at the private object-consumer proof

The canonical per-module artifact plan now closes the earlier-batch S3d and
recursion-SCC non-member local edges as definitions, validates exact persistent
source identity, and hands completed definitions to a backend-neutral seam.
Each definition now carries a canonical value-only emission recipe for its
ordinary, specialized, SCC, fused, tail, or wrapper shape. The private
object-consumer projection, strict import validation, and one deterministic
ordinary-leaf object proof are complete. Work is paused before complete
per-module objects and manifests; static linking, runtime registration, and a
user-facing AOT workflow remain later open phases. See the
[AOT plan](../plans/aot.md) and ADR 0038.

## Parallel obligations

- Preserve the pinned-OTP compatibility bar. New standard-OTP-success/DREAM-
  failure findings are correctness bugs, not consumer-triggered ideas. The
  authoritative deviation register is
  [`otp-parity-gaps.md`](../otp-parity-gaps.md).
- Select performance work from measured evidence and the
  [performance status](../perf/status.md). Do not fold unrelated throughput
  changes into the four focused arcs or weaken scheduler fairness for a local
  benchmark.
- Keep the external SDK, assembly examples, and acceptance scenario healthy.
  A user-visible behavior or API change is incomplete until its guide,
  reference, example, and rustdoc effects are handled.
- Run ordinary commits through `just gate`; use `just preflight` at integration
  and release checkpoints as described in the [working loop](loop.md).

## Later-wave research

Checkpoint/restore, CRIU, Firecracker, and VM-native snapshots are not part of
the first wave. Their quiescence, resource, lineage, recovery, and measurement
contract is retained in
[checkpoint and restore research](../design/checkpoint-restore.md). Reopen it
only for a concrete checkpoint-aware application with hook ownership, stable
artifact provenance, and an agreed host environment.

Elixir/application BootImages, BootImage/AOT combined packaging, broader AOT
targets, dynamic artifact loading, and a general artifact framework remain
deferred behind evidence from the narrow plans that precede them. Other
later-wave programs remain routed through the [backlog](backlog.md) and their
own focused designs rather than being copied into this portfolio summary.
