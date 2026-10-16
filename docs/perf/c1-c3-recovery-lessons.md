# Lessons from C1/C3 performance recovery

This page keeps the design implications of the recovery work. Dated
[spike measurements](runs/c1-c3-recovery-spike-2026-10-14.md), the
[current-runtime campaign](runs/c1-c3-current-runtime-2026-10-09.md), and the
[broader campaign](runs/c1-c3-broader-runtime-2026-10-11.md) own numerical
evidence and its limits. The [performance status](status.md) distinguishes
qualified campaigns from unqualified prototypes.

## Ownership closure does not establish operation cost

C1 separates value bits from storage lifetime. C3 joins resident, ingress,
membership, and mutable execution authority. Those are useful capabilities for
same-pid Rust and BEAM execution. Their correctness acceptance does not prove
that reads, construction, calls, messages, or collection are inexpensive.

The old `Term` was already eight bytes. The important change is from owning
Clone/Drop values to inert copied words. It removes one cost category while
changing how consumers obtain access, build results, retain roots, and transfer
graphs. A small stored value can still require a large temporary protocol.

## Component tournaments did not prove the promised product speed

The B5 studies establish density, placement, allocation count, lookup depth,
and foundation correctness within selected constraints. The C3 directory
tournament measures declared operations and layout bytes, explicitly excluding
wall time and hardware CPU measurement. Neither establishes whole-runtime
speed. Every allocation-count or lookup claim needs a complete consumer before
it becomes a performance claim.

The selected ingress also uses receiver heap copies; historical attachment
evidence does not mean zero-copy attachment shipped. The removed general JIT
and the bounded replacement do not have identical coverage. Those distinctions
must remain visible when comparing the old and new systems.

## Ownership and codecs do not establish the Rust product

C1 retired the old owning-term callback routes. Typed declarations, codec and
resource tests, and earlier Rustler certification do not establish current
application Rust-function registration or callback execution. Bounded generated
BEAM loops and runtime-installed Rust service factories are different surfaces.
The [process contract](../design/process/rust-beam-process-convergence.md) restores a real
linked callback consumer beside interpreted same-pid apply, without making it
wait for broad JIT/AOT coverage. Reuse working owners; qualify the complete
public operation rather than another inactive interface.

## Missing native coverage is only part of the regression

Historical default and interpreter controls separate native opportunities from
ordinary runtime costs. Cheap external and append loops benefit greatly when
useful calls stay in native execution. Ring, gen_server, ETF, and parser gaps
also survive comparison with the old interpreter. Increasing opcode coverage
cannot recover all of those losses.

A generated loop which returns to Rust, snapshots banks, constructs or checks
entry state, and reenters for each useful operation may remain expensive.
Admission or native entry counts alone do not establish useful direct work.

## Coallocation couples otherwise independent growth and collection

Current B5 minor collection replaces the owner and recopies old storage which
the old collector retained in place. Both collectors promote all young
survivors. Construction can also replace the owner for cold-slot or typed
record capacity, even while direct-word capacity remains available.

First attribute the actual miss and investigate preserving storage under the
existing owner. It is not yet proved that B5 cannot support an inexpensive
preserving path. If it cannot, compare a small alternative organization under
the same logical owner. Independent blocks may restore useful old-system
properties, but extra indirection, metadata, peak memory, and fragmentation
must be measured. One logical owner does not inherently require one physical
allocation, nor does a split layout inherently make a better collector.

Changing collection cadence can expose a layout-policy mismatch. It is not
baseline recovery when it changes GC observations, retention, reductions, or
fairness. Collector work also cannot explain a workload whose measured GC
share is small.

## Shared ownership can dominate with nearly unchanged instructions

Reusing the prepared `ok` atom owner removes substantial four-scheduler counter
CPU while instruction counts barely move. The source and samples identify
global atom reference-count traffic. Instruction-only reasoning would miss
that cost. Counter-cell striping alone produces much smaller gains in the
preceding screen.

Treat immutable ownership at the right scope as a first-class performance
question. Reuse one valid owner within a bounded invocation; retain exact
lifetime and identity checks at publication, collection, yield, and resume.
Do not replace repeated atomics with a global cache or a stale authority.

## Wrapper removal is more promising than proliferating special protocols

Direct alias payload copy and resident folding remove avoidable transfer
wrappers while retaining the original ordering and root owners. Borrowed
comparison and reusable readers also remove repeated work at an actual
consumer. These are stronger design signals than a new isolated capability
which preserves the same expensive transaction around every operation.

Specialized prepared effects can be valid loop hoisting. They do not solve
general term-bearing calls, compiler construction, mailbox transitions, or
arbitrary reentry. Avoid benchmark-MFA shortcuts, persistent proof caches,
parallel result authorities, and a new prepared type for every symptom.

## Distinguish necessary handoffs from ordinary work

General Rust-to-BEAM apply really must park its parent, publish exact roots,
transfer active execution, and resume through one terminal. A bounded leaf
read or fitting construction need not perform the same work. Simplify the
ordinary path while keeping the genuine handoff explicit.

Cheap native receives need the same scrutiny. One logical mailbox does not
prove that a scheduler round trip per message is affordable. Nor does it
require converting an immutable incoming Fragment into a heap graph and back
before Rust can decode it. Those are physical choices to test against the
interop consumer, not semantic requirements to freeze in advance.

## Diagnose complete work without inventing a new process burden

Profiles, temporary counters, and small counterfactuals should answer one
question. Inclusive shares overlap. An inlined bridge attributed to a loan
symbol is not the cost of opening that loan. Census volumes are not CPU shares,
and instrumentation timing is not ordinary-release evidence.

Keep useful small gains, record their broader tradeoffs, and delete losing
source. Full suites belong at integration and release boundaries. Broad
instrumentation frameworks, repeated tournament paperwork, and new tests for
every reversible spike can delay the answer without making it more reliable.

The unresolved objective remains every original benchmark and the intended
Rust interop endpoint. A large relative gain on a severely regressed row is
progress, not proof that either requirement is complete.
