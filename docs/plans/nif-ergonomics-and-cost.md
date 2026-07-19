# NIF ergonomics and cost

## Outcome

DREAM-native NIFs use a small, auditable Rustler-shaped authoring surface, and
maintainers can inspect and measure cost provenance without turning physical
instruction counts into invented BEAM reductions. The current implementation
has reached the safe overlay boundary; further cost automation is paused.

The [BIF authoring design](../design/bif-authoring-ergonomics.md) owns the macro
shape and landed status. The [reduction model](../design/reduction-cost-model.md)
owns scheduler semantics, and the
[native-cost runbook](../perf/native-cost-calibration.md) owns advisory
measurement. Rustler compatibility work is tracked separately in the
[Rustler plan](rustler-compatibility.md).

## Landed boundary

- `#[bif]` derives ordinary name, arity, and default cost while retaining
  explicit overrides; `bif_module!` names a module once without hiding which
  functions cross into BEAM.
- Registrations carry cold cost provenance, charge ownership, and schedule
  metadata alongside the executable `BifCostModel`.
- All registration poles resolve against one immutable construction-time
  overlay. Explicit source policy wins; only an exact eligible embedded row can
  replace a default. The production overlay is intentionally empty.
- The advisory calibrator binds exact executable census identity and canonical
  ETF samples, subtracts an equal-arity control, and classifies physical work
  as flat, growing, or indeterminate. It never recommends or installs a
  reduction cost.
- Eligible normal, descriptor-owned DREAM defaults can resolve across the
  stateless, process-aware, and environment-aware registration poles. Explicit
  costs, Rustler and legacy/manual registrations, dirty work, and body-,
  continuation-, or intercept-owned charges are not eligible for replacement.

## Pause boundary

Do not populate the production overlay or start the following phases merely to
make the mechanism look complete:

- type/sample descriptors or automatically generated sample sidecars;
- a mapping from instruction evidence to BEAM reduction policy;
- a generator that writes reviewed embedded rows; or
- executable-specific cost artifacts, distribution, provenance UI, or runtime
  loading policy.

These are deferred, not complete and not permanently declined. Reopen the cost
program only when all of the following exist:

- an explicit scheduler-semantics and BEAM-compatibility policy for the class
  being changed;
- a concrete reviewed first constant or affine row whose fairness behavior can
  be differentially tested, rather than inferred from instruction counts; and
- an owner for the generated artifact, review, distribution, and stale-row
  failure policy.

Independent authoring improvements may proceed when a real user-facing pain is
demonstrated. Prefer conversion diagnostics, smaller examples, and clearer
compile errors that preserve the one-substrate/two-doors model; do not create a
second native registration surface.

## Completion gates after reopening

- Generated rows are exact, deterministic, reviewable build inputs; stale or
  ineligible rows fail closed and explicit source policy always wins.
- Calibration evidence and reduction policy remain separate artifacts with
  complete executable and semantic-inventory provenance.
- Fairness, preemption, reduction growth, traps, and continuation behavior are
  differentially tested against the pinned OTP release.
- Public guides explain the common default first, then explicit costs and
  measurement, without asking application authors to understand the internal
  overlay.
