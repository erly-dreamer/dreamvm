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

### Rustler compatibility — D2-resource certified

Finish the high-level Rustler 0.37.4 source shim so unchanged native code can be
tested on stock Rustler and DREAM. Work proceeds through the remaining safe
codec/helper tail, transactional resource identity and callbacks, monitors,
realistic ports, explicit internal/external VM identity provenance for ETF and
multi-VM boundaries, and a complete same-source differential ledger. ADR 0040
supplies the cross-crate identity contract now used by `LOCAL_EXT` and by the
removal of heuristic normalization walks. D1's worker-local dirty arena and D2-VM's exact-VM
atom/reference/portable-ETF capability and D2-process read/send capabilities
are complete. D2-resource's exact-generation normal and dirty `ResourceArc`
construction and codecs are likewise certified by focused isolation tests plus
the same-source stock-Rustler/DREAM corpus. The process-bound initialization
`Env`, scheduler-owned resource destruction, monitor/down behavior, and safe
resource-backed binaries are also complete. One realistic stateful resource
now composes those lifecycle capabilities under the stock-Rustler/DREAM
same-source oracle. The next bounded Rustler slices are weak same-VM resource
ETF recovery, identity provenance, remaining default-unbounded codec work,
other realistic ports, and terminal certification in the detailed Rustler
plan. The general C NIF ABI, handleless environments,
arbitrary-thread send, and retrofitted cancellation into unmodified dirty
bodies remain
permanently declined. See the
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

### Build-time AOT — resumed at the object-consumer boundary

The canonical per-module artifact plan now closes the earlier-batch S3d and
recursion-SCC non-member local edges as definitions, validates exact persistent
source identity, and hands completed definitions to a backend-neutral seam.
Each definition now carries a canonical value-only emission recipe for its
ordinary, specialized, SCC, fused, tail, or wrapper shape. The next bounded
slice defines the minimum object-consumer projection and validates imports
before emitting one deterministic baseline object. Static linking, runtime
registration, and a user-facing AOT workflow remain later open phases. See the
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
