# 0046: RegionSet storage evidence kernel

Status: Superseded by ADR 0049
Date: 2026-08-09

Superseded 2026-08-09 by ADR 0049: the evidence and safe semantic oracle in
this decision remain historical inputs, but B5 is now the sole selected C1
physical representation. The B4 source, tournament feature, candidate
selector, and production-ineligible scaffolding must be deleted in the B5
production cutover train before Slice 5b opens.

Amends: ADR 0009 (unsafe performance paths), ADR 0013 (canonical tagged-word
kernel), and ADR 0041 (execution words and separate storage ownership).

Relates to: ADR 0008 (differential testing), ADR 0028 (allocator posture),
and the
[compact RegionSet storage-kernel tournament](../perf/experiments/term-region-set-storage-kernel.md).

## Context

ADR 0041 selects one `RegionSetOwner` as the physical owner behind every
process execution word. The safe placement and storage tournaments retain the
existing full exact-domain authority and narrow physical backing to two
purpose-built organizations:

- B4 keeps a separate 32-byte owner core and one unified backing allocation;
  it is the falsification control.
- B5 coallocates the same 32-byte marker and header with all backing sections;
  it is the leading hypothesis.

Neither candidate is selected. The safe packet proves checked semantic
limits, layout reconstruction, exact-start equivalence, and stopped-relocation
conservation. It does not allocate raw storage, establish pointer provenance,
grow a live backing, or reconstruct ownership for drop. Every safe physical
composition considered by the tournament fails at least one mandatory owner
size, allocation, lookup-depth, arbitrary-object, or stable-address law.

The remaining experiment therefore needs a raw allocation kernel before its
comparative evidence exists. ADR 0009 normally permits an unsafe path only
after representative measurement. ADR 0013 creates a narrower exception for
the already selected canonical tagged-word representation, but that exception
does not cover the separate `RegionSet` owner selected by ADR 0041. Treating it
as if it did would silently broaden the unsafe policy.

The project needs one reversible way to produce the missing B4 versus B5
evidence without treating either candidate as production, weakening the
measurement gate for runtime code, or maintaining incompatible production
representations.

## Decision

### RegionSet backing is a foundation representation class

The eventual `RegionSet` physical backing is in the same policy class as the
tagged word: it defines the canonical provenance, lifetime, layout, growth,
and deallocation law beneath every process holder and collector. It is not a
swappable collection algorithm.

This classification does not select B4 or B5. Until a later ADR names one
exact implementation, both remain experimental candidates and production
continues to use the existing term and heap owners.

ADR 0046 extends ADR 0013's canonical-foundation exception in two explicit
stages:

1. This ADR grants only evidence-kernel authority for the B4 and B5
   tournament.
2. A later candidate-selection ADR may grant canonical production authority
   to exactly one implementation after the complete evidence matrix closes.

The second stage is not granted here.

### Evidence-kernel rule

An unsafe evidence kernel may land before comparative measurement only when
all of these conditions hold:

- an accepted coordinated ADR names the exact closed tournament and why safe
  code cannot produce the decision evidence;
- one positively named, default-off direct-crate feature gates the kernel;
- no facade or workspace feature forwards it, and no production composition,
  constructor, runtime consumer, or public SDK surface can reach it;
- unsafe code lives in one narrow audited module behind safe test and
  benchmark wrappers;
- Miri, property, and injected-fault coverage exercise the real kernel in CI;
- the feature is ineligible for release or default enablement;
- a failed or inconclusive tournament deletes the feature and raw module while
  retaining the evidence report; and
- production selection still requires the ordinary applicable unsafe and
  compatibility gates.

This rule does not authorize exploratory unsafe code generally. It applies
only when measurement of the actual raw mechanism is the missing input to a
closed representation decision and no raw path can reach production.

### Exact tournament feature and module

The only feature authorized by this decision is the direct
`dreamvm-term/unsafe-region-set-storage-tournament` feature. It is default off,
implies `term-heap-kernel-migration`, and is not forwarded by `dreamvm`, the
CLI, SDK crates, examples, or release feature sets.

The existing `storage_kernel.rs` packet keeps the safe layout planner, oracle,
and test or benchmark wrappers. The feature may add exactly one private audited
raw module at `storage_kernel_raw.rs`. That raw module contains allocation,
initialization, projection, growth, relocation, and drop machinery with an
internal B4 or B5 candidate choice. B4 and B5 do not receive separate Cargo
features, public constructors, or durable APIs. Feature unification must not
turn the tournament into an operator-selectable runtime representation.

The feature must reject combination with:

- the legacy `unsafe-arena` process-heap authority;
- `legacy-owning-term-abi`; and
- any later production RegionSet feature while the tournament remains open.

No production constructor may be visible when the tournament feature is
enabled.

The source may compile and run when a maintainer explicitly enables the direct
crate feature. That fact grants no production authority and does not make the
feature eligible for release composition.

### One representation kernel, separate algorithm choices

The tournament uses one audited module rather than one module or feature per
candidate. If a later ADR selects a candidate, the rejected candidate and the
tournament feature are deleted before production authorization. The selected
physical representation then has one ownership kernel shared by every
collector algorithm.

A safe collector algorithm over that representation introduces no additional
algorithmic unsafe code. A future unsafe arena, compactor, growth heuristic,
or other swappable algorithm remains governed by ADR 0009: a specifically
named feature, a safe algorithmic peer over the same representation, the
representative measurement gate, equivalence tests, and its own CI matrix.
This ADR transfers no evidence from the legacy `unsafe-arena` implementation.

### Safe semantic oracle

The existing safe layout planner, dense and packed exact-start observation,
and stopped-relocation conservation model remain the reference oracle. They
are not a conforming physical backend and must not be described as one.

Both raw candidates run the same generated cases against that oracle for:

- exact execution-word semantic limits and typed rejections;
- object-start and boxed-or-cons shape results;
- independent young, old, and cold logical geometry;
- stopped allocation, rewrite, swap, and retirement order;
- rejection conservation and receipt independence from backing addresses;
- stale owner, scope, and attachment generations; and
- foreign-domain and cross-owner rejection.

Miri and direct provenance review cover the raw lifetime properties that a
safe semantic oracle cannot establish.

### Evidence required before selection

The following matrix is mandatory for both B4 and B5:

| Gate | Required result |
| --- | --- |
| Provenance | One reviewed allocation and projection kernel using current strict or exposed provenance APIs without integer-to-pointer reconstruction; no pointer or reference survives retirement |
| Miri | Empty and first allocation, every section alignment, partial initialization, growth, stopped relocation, swap, drop, stale address, cross-owner access, and each failed preparation stage exercise the actual candidate |
| Property differential | The raw candidate matches the safe oracle for every semantic case the oracle defines, including maximum and rejected coordinates |
| Fault injection | Every allocation, initialization, rewrite, pre-swap, teardown, and exhaustion boundary conserves storage, roots, clocks, and receipts exactly; post-swap completion is infallible |
| Allocation ledger | Requested and allocator-observed bytes, usable or reserved bytes, padding, live and peak allocations, and transient duplication are recorded for empty, one-object, growth-boundary, 10,000-process, and 100,000-process cases |
| Counters | Projection dereferences, exact-start operations, allocation calls, copies, root and interior rewrites, and `Arc` operations are reported for both candidates |
| Benchmarks | B4 and B5 use one harness for allocation, direct and cold projection, young and old growth, cold growth, collection, and drop, plus representative process and message workloads and pinned-OTP density and runtime references |
| Compatibility | Candidate semantics remain closed under the safe oracle; later production integration must additionally pass real pinned-OTP `.beam` differentials for every affected holder and operation |

The short dense-versus-packed exact-start observation is supporting evidence,
not the representative measurement gate.

### Measurement gate remains closed for production

Landing the default-off evidence feature does not admit an unsafe production
path. It creates the mechanism needed to collect the measurements that ADR
0009 requires before such a decision.

This ADR neither waives nor silently redefines ADR 0009's 20 percent threshold
for a production performance claim. There is no conforming safe physical
backend against which to fabricate that comparison. The later
candidate-selection ADR must state the exact measured basis for selection and
must decide whether structural necessity with neutral performance can satisfy
or amend the production bar. No answer to that question is inherited from
this evidence authorization.

### B4 and B5 remain nonselected

B4 is implemented first as the mechanically distinct falsification control.
B5 follows only through the same descriptor, oracle, fault, allocator, and
benchmark harness. B5 does not win because it is labeled the leader, and a
failed B4 does not validate B5.

A tie, incomplete matrix, provenance or Miri failure, unexplained regression,
or failure of both candidates selects neither. In that case the raw module and
feature are deleted, production remains unchanged, and the 40-byte placement
bound reopens only through a measured full-process compensation or a new
physical design.

No evidence type, constructor, candidate selector, raw pointer, or layout
handle becomes a durable public SDK promise.

### Selection, cutover, default, and rollback are separate

This ADR authorizes none of the following:

- selecting B4 or B5;
- adding a production `RegionSetOwner` constructor;
- embedding either candidate in `ProcessHeap`;
- changing a collector, mailbox, holder, Fragment publication path, or
  runtime assembly;
- enabling the tournament through a release or default feature; or
- deleting a current production owner.

A later selection ADR must name one exact candidate, close the evidence
matrix, specify the final audited module, remove the rejected candidate, and
authorize production implementation under the migration boundary. Selection
alone still does not flip the default.

The production holder change remains the atomic Slice 5b conversion in ADR
0041. The default can change only after the selected kernel, Slice 5b and 5c
authority, complete density ledger, feature matrix, pinned-OTP differential,
full workspace integration, and final preflight pass. Rollback is a complete
source and build return to the last coherent legacy design. DREAM never keeps
a mixed-owner runtime mode or a permanent safe representation fork as a
rollback mechanism.

### Feature and CI posture

The evidence implementation must add these focused checks:

- feature-off formatting, lint, and safe storage-oracle tests;
- feature-on formatting, lint, unit, property, and injected-fault tests;
- feature-on Miri over both actual raw candidates;
- benchmark compilation for the shared B4 and B5 harness;
- compile rejection with legacy `unsafe-arena` and
  `legacy-owning-term-abi`; and
- documentation checks that keep evidence, selection, and production states
  distinct.

The feature is not added to a release preflight composition as a runtime path.
CI invokes it directly as an evidence configuration. A later ADR must replace
this posture rather than treating the temporary tournament feature as the
canonical production switch.

### Exact amendments to prior decisions

This decision makes these amendments explicit:

- ADR 0009 decision item 5 gains the evidence-kernel rule above. The exception
  permits a default-off, production-unreachable raw mechanism to land so its
  measurement can be collected. It does not relax the measurement gate for a
  production or swappable algorithmic unsafe path. Items 2, 4, 6, 7, and 8
  still govern its crate locality, narrow module, Miri and property evidence,
  CI, and BEAM compatibility.
- ADR 0013 section 4 remains authority for the canonical tagged-word kernel
  only. Its phrase "single audited unsafe kernel" describes that word
  decision and does not authorize RegionSet allocation, projection, growth,
  or drop. ADR 0046 extends the foundation-representation policy class to
  separate storage ownership in two stages, with production authority still
  withheld.
- ADR 0041 `region-set-v1` remains the selected semantic owner contract. This
  ADR inserts an evidence-only storage-kernel decision packet after the safe
  storage tournament and before Slice 5b. Its raw candidates cannot mint a
  production owner, weaken fail-closed build combinations, or claim any Slice
  5b or 5c authority.

## Consequences

- DREAM can measure the actual B4 and B5 raw organizations rather than choose
  from safe layout projections or outsource an unaudited thin container.
- The new exception is narrower than production authorization: it is direct,
  default off, production unreachable, CI-audited, and deleted on failure.
- The authorized next packet temporarily carries raw experimental code for
  both candidates, which adds Miri and CI cost. One feature, module, and
  harness bound that cost.
- No user, runtime assembler, collector, or public SDK receives a new choice.
- Existing `unsafe-arena` and tagged-word evidence does not transfer. Every
  surviving production unsafe boundary still needs its exact current evidence.
- Failure remains cheap and coherent: delete the feature and module, retain the
  negative result, and leave production unchanged.
