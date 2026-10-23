# 0048: Cut runtime authorities over directly

Status: Accepted (sequencing amended by ADR 0051; shim inventory retired)
Date: 2026-08-09

Relates to: ADR 0008 (differential testing), ADR 0009 (unsafe performance
paths), ADR 0041 (term ownership), ADR 0043 (process authority), ADR 0044
(native text ownership), ADR 0045 (same-process Rust and BEAM execution), and
the [runtime architecture ceiling-removal
plan](../plans/runtime-architecture-ceiling-removal.md).

## Context

DREAM is pre-1.0, has no released runtime representation to preserve, and owns
both sides of its erly boundary. Git history already preserves every coherent
implementation. Keeping an old runtime alive beside its replacement therefore
buys little rollback value while adding a second authority, a selector, and a
new state space that must be proved correct.

The structural-convergence program replaces cross-cutting authorities rather
than leaf algorithms. A term owner, process resident, arrival cell, native text
store, or code binding is correct only when all of its producers and consumers
agree on one lifetime law. A production shadow path makes that agreement
harder to see. It can also make a benchmark compare different semantics or
charge both designs' memory and maintenance costs to the candidate.

Preparatory work is still necessary. Types, inventories, immutable products,
safe loaders, proof-only kernels, fixtures, counters, and branch-local
experiments can land before a production switch. The missing rule is how those
precursors become one authoritative runtime without leaving their scaffolding
behind.

## Decision

### One authority after each production switch

Each production slice in the runtime architecture program performs a direct
cutover. Once the replacement can own the complete named slice:

- every production producer publishes only to the replacement;
- every production consumer reads only from the replacement;
- the replaced owner, runtime selector, compatibility backend, and A/B switch
  are deleted from that production composition; and
- unsupported routes fail closed or use an already selected semantic fallback,
  such as the independent interpreter. They do not revive the old authority.

A cutover boundary is defined by an authority and its complete producer and
consumer set, not by a convenient crate or file boundary. The RegionSet Slice
5b holder conversion, the joined process resident, and the VM-local native
text and generation-binding service are separate cutover boundaries.

No production revision after a cutover may carry two mutable owners for that
boundary. It may retain an interpreter fallback, a safe algorithm over the
same representation, or an owner descriptor explicitly selected by an ADR.
Those are semantic tiers under one authority, not shadow runtimes.

### Precursors remain inactive and branch-local work may be incomplete

A precursor may land before the cutover when all of these are true:

- it cannot mint or acquire production authority;
- it adds no production selector or hidden fallback;
- its downstream cutover and deletion gate are named in the governing plan;
- it is independently testable and leaves the current production path
  functional; and
- it does not impose the replacement's steady-state cost on production.

Large implementation work may also accumulate on a branch while production
still uses the old coherent revision. Save frequent recoverable checkpoint
commits there even when the branch is incomplete or known-red. If a checkpoint
is known-red, its commit body briefly names what is red and the next step;
otherwise an ordinary commit message is enough. Saving it does not require an
exact command transcript or complete diagnosis. These checkpoints may remain
in history and require no squash or rework before integration. They are not
accepted production revisions. The final production switch is atomic at the
named authority boundary. If one commit cannot express the complete switch
safely, earlier commits may install unreachable machinery and later commits
may remove call-site duplication, but exactly one revision opens the
replacement to production and that revision leaves no production route to the
replaced owner.

### Experiments and tournaments do not become compatibility products

A narrow experiment may precede selection when the governing ADR names its
question, reachability, evidence, and deletion result. It remains direct-crate,
default off, and production unreachable when unsafe evidence is involved.
Candidates do not receive durable runtime features or public configuration.

After selection, the rejected candidate, selector, tournament feature, and
candidate-shaped public or facade surface are deleted before the selected
production slice opens. Evidence reports may remain. Experimental code does
not survive merely to provide runtime A/B comparison.

Performance comparison uses separate revisions, worktrees, or preserved
branches under the same fixtures and counters. Rollback reverts the coherent
cutover or returns the branch to its prior coherent revision. Neither
comparison nor rollback requires a selector in the shipped runtime.

### Temporary shims are one-way and state-free

A temporary source adapter is permitted only when it translates one old call
shape into the already authoritative replacement without owning state,
choosing a backend, caching identity, publishing lifetime, or allowing reverse
conversion. Name its remaining caller and exact removal condition in the
owning plan, and delete it when that caller changes. An adapter that gains
state blocks the production switch.

The original cutover adapters are removed. Their marker ledger and checker
are retired with them: marker-to-row consistency did not prove the semantic
single-authority rule, and an empty inventory has no current consumer.
Review the complete producer and consumer boundary rather than retaining a
registration system for hypothetical adapters. Existing production owners
awaiting atomic deletion are deletion targets. Permanent OTP, Rustler, wire,
and public semantic compatibility is not a temporary runtime adapter.

### Verification follows meaningful authority checkpoints

Active development iterates with the narrow checks affected by the current
edit. Checkpoint commits are the routine recovery mechanism; routine stashes
are not. A known-red checkpoint briefly records the red and next step instead
of waiting for a perfectly curated diff or diagnosis.

When a set of checkpoints forms an integrated production candidate, run the
focused authority, fault, differential, and concurrency checks followed by
`just gate`. A production switchover candidate also runs the workspace nextest
suite. The candidate is accepted only when those checks pass and the named
boundary has one production authority with no permanent shadow, selector, or
fallback to the replaced owner.

For file 02, selected-only and local cut checkpoints do not each trigger
workspace nextest. Batch that suite at the integrated C1 default-switch and
deletion candidate, where the ordinary production authority is actually under
acceptance review.

A focused failure that reproduces on its exact command is an actionable bug.
It may be preserved in a checkpoint while the owning slice fixes it, but it
cannot pass the integrated candidate gate or final acceptance. A failure that
does not reproduce, or that focused evidence proves belongs to an unrelated
authority, is recorded with its exact command and result. It does not justify
widening the slice into broad-suite hunting or an early preflight. This
distinction controls investigation scope; it never converts a reproducible
correctness failure into an accepted flake.

The integrated direct-cutover arc runs one serialized `just preflight` after
all selected production switches and bridge deletions are complete. Preflight
is not an iteration loop for this arc. A failing focused check is rerun at its
own stage and resolved there. The final preflight remains required before the
integrated arc is accepted or pushed as complete.

Checkpoint commits have no per-commit `just gate` or preflight-capable
requirement. The green quality bar applies to the integrated production
candidate and final accepted result, not every recoverability point on the
active branch.

### Evidence is attached to the replacement, not the bridge

Each cutover records:

- semantic and failure-terminal evidence for the complete authority;
- load-tolerant counters for work, allocation, retention, and indirection;
- pinned-OTP differentials for BEAM-visible behavior;
- one-VM and multi-VM isolation where the authority is VM-local;
- density evidence for process-resident state;
- focused teardown, cancellation, exhaustion, and fault evidence; and
- deletion proof for the replaced owner and every temporary shim.

Quiet-host timing is deferred until enough integrated changes justify a new
baseline. Counters and deterministic artifacts guide iteration before then.

## Consequences

- Production has one lifetime law at each converged boundary.
- Rollback and comparison use source history instead of permanent runtime
  complexity.
- Some production switch commits are deliberately wider because an authority
  cannot be split safely by file or crate.
- Precursors and experiments remain useful, but their inability to reach
  production is part of their contract.
- A temporary adapter is cheap to find, narrowly constrained, and owned by an
  exact deletion gate.
- The final preflight is expensive but meaningful because it validates the
  integrated replacement rather than repeated intermediate shadows.

## Alternatives rejected

- **Permanent legacy selector.** It preserves two authorities and doubles the
  behavior, memory, and test matrix without a release compatibility need.
- **Production shadow execution.** It can charge duplicated work and memory to
  the candidate and cannot safely compare stateful authorities.
- **Implicit compatibility adapters.** An unmarked adapter becomes an
  unowned architecture boundary and tends to accumulate state.
- **Gate or preflight after every checkpoint.** Narrow affected checks and
  recoverable commits support iteration. `just gate` and workspace nextest
  belong at the integrated production candidate; the full sweep belongs at
  final acceptance.
