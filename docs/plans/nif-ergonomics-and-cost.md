# NIF ergonomics and cost

## Outcome

DREAM-native NIFs use a small, auditable Rustler-shaped authoring surface, and
maintainers can inspect and measure cost provenance without turning physical
instruction counts into invented BEAM reductions. The current implementation
has reached the safe overlay boundary; further cost automation is paused.

The [BIF authoring design](../design/native/bif-authoring-ergonomics.md) owns the macro
shape and landed status. The [reduction model](../design/scheduler/reduction-cost-model.md)
owns scheduler semantics, and the
[native-cost runbook](../perf/native-cost-calibration.md) owns advisory
measurement. Rustler compatibility work is tracked separately in the
[Rustler plan](rustler-compatibility.md).

## Workflow

Checked items describe the landed authoring and advisory-measurement boundary.
Unchecked cost-automation items are explicitly paused: they are neither current
commitments nor completed work.

### N0 — coherent authoring and inventory

- [x] Make `#[bif]` derive ordinary name, arity, and default cost while retaining
  explicit overrides; `bif_module!` names a module once without hiding which
  functions cross into BEAM.
- [x] Carry cold cost provenance, charge ownership, schedule metadata, and the
  executable cost model through inventory rows, registration views, and all
  runtime registration poles.
- [x] Retain facade and hand-built registrations in the same auditable census,
  with deterministic duplicate precedence and an adversarial multi-pole test.
- [x] Remove obsolete wrapper-only authoring paths while preserving the
  canonical `#[bif]` surface.
- [x] Make application DREAM-native argument conversion failures retain
      `badarg` while EEP-54 diagnostics identify the public MFA, one-based argument
      position, declared Rust parameter type, and codec path plus
      expected/received source shape. Runtime BIFs keep their OTP formatter path
      and Rustler keeps its stock conversion semantics.
- [ ] Add a return-phase conversion diagnostic only if the public codec gains a
  fallible encoding contract. `Encode` is currently infallible, so there is no
  return-conversion error to label; body or encoder panics remain the separate
  contained `rust_panic` contract.
- [ ] Modernize the smallest public examples when concrete authoring friction
  appears; preserve one substrate with a DREAM-native and Rustler-compatible
  entrance rather than adding another registration surface.

### N1 — structured costs and safe overlay

- [x] Represent descriptor costs as structured `BifCostModel` values and retain
  the resolved model plus its origin in completed runtime table slots.
- [x] Distinguish source-explicit, source-default, embedded-overlay, legacy,
  Rustler, and other ineligible provenance without inferring eligibility from
  the numerical cost alone.
- [x] Resolve all registration poles against one immutable construction-time
  overlay. Explicit source policy wins; only an exact eligible embedded row can
  replace a default. The production overlay is intentionally empty.
- [x] Keep dirty work and body-, continuation-, or intercept-owned charges
  reportable but ineligible for descriptor-overlay replacement.
- [ ] Define a reviewed affine length model only for BIF families whose
  scheduler semantics and observable input-size measure have been proven.
- [ ] Represent trap and continuation bounds from their authoritative owner
  without double-charging descriptor work.
- [ ] Add digest and entry-level provenance for any future nonempty overlay so
  operators can identify the exact reviewed input that affected construction.
- [x] Audit `erlang:crc32/1,2` as the first concrete growing family and land the
  prerequisite scheduler behavior. The checksum now traverses iodata
  incrementally, charges ten bytes per reduction, yields after 40,000 bytes,
  retains every unvisited term and partial binary as a root, and matches pinned
  C BEAM on a one-scheduler result/error/interleaving projection. This confirms
  why an affine descriptor alone would have been insufficient.
- [ ] Review the CRC32 descriptor baseline separately. The existing explicit
  cost of 10 remains in place while the continuation owns byte-work charges;
  do not infer a replacement from instruction measurements.
- [ ] Audit list, map, ETS, continuation, and other variable-work families
  before nominating the first replacement row.

### N2 — advisory calibrator

- [x] Bind every run to exact executable census identity and canonical ETF
  samples, subtract an equal-arity control, and classify physical work as flat,
  growing, or indeterminate.
- [x] Keep the calibrator advisory: it does not translate instructions into
  reductions, recommend a policy value, or install an overlay.
- [x] Separate observation from overlay eligibility. Reviewed,
  repeatable-side-effect-free cases may measure capability-free normal
  stateless constants with descriptor-owned charging, including
  source-explicit rows, while evidence preserves the authoritative policy
  disposition and emits no policy recommendation.
- [x] Publish the reproducible maintainer runbook and preserve measurement
  evidence separately from scheduler policy.
- [x] Retain bounded observations for `binary:encode_hex/1` over input bytes
  and `erlang:term_to_binary/1` over proper-list cells. Both are growing
  physical-work classifications with exact executable and pinned-OTP evidence;
  neither changes source policy or recommends a reduction value.

### N3 — paused sample and row generation

> **Paused.** Do not begin these unchecked packages merely to populate the
> overlay. Reopening requires the policy and ownership conditions below.

- [ ] Add macro-level type/sample descriptors with an exact, reviewable mapping
  from public argument shapes to canonical evidence inputs.
- [ ] Generate baseline samples and explicit sidecar cases for shapes that
  cannot be derived safely.
- [ ] Add a deterministic calibration command that performs controlled size
  sweeps and emits canonical evidence without assigning BEAM reductions.
- [ ] Define the semantic review that turns evidence into constant or affine
  policy rows; dirty and indeterminate results remain report-only.
- [ ] Generate reviewed embedded rows as checked-in build inputs with stable
  ordering, schema validation, and fail-closed eligibility.

### N4 — paused artifact and operational policy

> **Paused.** This package follows N3 and does not authorize host-local runtime
> recalibration or executable-specific policy drift.

- [ ] Define artifact identity, schema, checksums, per-entry provenance, and
  exact executable and semantic-inventory matching.
- [ ] Decide review, distribution, override, stale-row, and failure policy
  before any nonempty artifact can influence a runtime table.
- [ ] Add status and reporting surfaces that show evidence separately from the
  resolved scheduler policy and charge owner.
- [ ] Migrate one reviewed family at a time with fairness, preemption, trap,
  continuation, and differential tests; never bulk-enable inferred rows.

## Reopen conditions

Reopen N3 and N4 only when all of the following exist:

- an explicit scheduler-semantics and BEAM-compatibility policy for the class
  being changed;
- a concrete reviewed first constant or affine row whose fairness behavior can
  be differentially tested, rather than inferred from instruction counts; and
- an owner for the generated artifact, review, distribution, and stale-row
  failure policy.

The landed registration boundary remains:

- Registrations carry cold cost provenance, charge ownership, and schedule
  metadata alongside the executable `BifCostModel`.
- Eligible normal, descriptor-owned DREAM defaults can resolve across the
  stateless, process-aware, and environment-aware registration poles. Explicit
  costs, Rustler and legacy/manual registrations, dirty work, and body-,
  continuation-, or intercept-owned charges are not eligible for replacement.

## Completion gates after reopening

- [ ] Generated rows are exact, deterministic, reviewable build inputs; stale or
  ineligible rows fail closed and explicit source policy always wins.
- [ ] Calibration evidence and reduction policy remain separate artifacts with
  complete executable and semantic-inventory provenance.
- [ ] Fairness, preemption, reduction growth, traps, and continuation behavior are
  differentially tested against the pinned OTP release.
- [ ] Public guides explain the common default first, then explicit costs and
  measurement, without asking application authors to understand the internal
  overlay.
