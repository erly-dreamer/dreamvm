# 0058: Deliver Rust interop and performance together

Status: Accepted for planning. No replacement runtime layout is selected.
Date: 2026-10-14

Amends: ADR 0051's sequencing and ADR 0049's treatment of physical layout as a
settled prerequisite. Originally preserves the coallocated B5 implementation
and its narrow safety exception. Clarifies ADRs 0041, 0043, 0045, and 0050 without replacing
their ownership, identity, or code-lifetime contracts.

Current-source amendment: ADR 0049 now records retirement of the raw B5 kernel.
The sole current RegionSet uses a safe boxed core, initialized independent
buffers and typed cold slots. The original B5 control and investigation
sequence below are historical; no raw peer or unsafe permission remains.
This implementation cut does not close resource or performance acceptance.
Its provenance, failure, retirement, accounting and density obligations remain.

## Context

C1/C3 establishes explicit storage ownership, inert execution words, complete
roots, and one resident execution owner. The accepted authority cut does not
establish its performance objective. Complete runtime comparisons expose large
regressions which survive useful local improvements. Layout density and
declared operation counts did not measure all consumer, copying, continuation,
or cache-coherence costs.

Rust interop is also unfinished. Native process imports still use helper
processes, and external Rust homes and hosted services still forward unread
messages out of the resident mailbox. Restoring only pure-BEAM benchmarks would
leave the intended product incomplete. Delaying all performance-sensitive
design work until broad native execution closes would build more consumers
around potentially expensive interfaces.

## Decision

Rust interoperability and performance are equal release requirements. The
[performance plan](../plans/otp-performance-gap-closure.md) and
[inside-out optimization map](../perf/inside-out-optimization-map.md) coordinate
their joint sequence. Establish a small interpreter-based same-pid consumer
early, while removing attributed costs from existing execution. Broader native
execution consumes those same process handoff and root contracts.

The endpoint preserves:

- inert, copyable execution values under explicit storage owners;
- one logical pid, mailbox, lifecycle, and active execution owner;
- exact roots at collection, suspension, and mode transitions;
- canonical immutable detached graphs and explicit Rust boundary ownership;
- exact callable generation and VM-local native binding lifetime;
- BEAM behavior, bounded scheduler work, and once-only effects; and
- lazy BEAM state for native processes which never execute BEAM.

Physical allocation count, coallocation, growth, descriptor packing, mailbox
backing, register placement, helper ABI, and poll placement are design choices
to evaluate against complete consumers. An old selection does not prove that
its constraints still produce the best product. The original B5 selection is not a permanent constraint on future designs;
the current-source amendment above records its physical replacement.

Investigate preserving old storage and eliminating unnecessary replacement
within B5 before assuming that separate allocations are necessary. A changed
physical kernel must close its own provenance, projection, relocation,
failure, retirement, accounting, and density evidence. This decision grants no
new unsafe exception and admits no replacement constructor or runtime peer.

Heap, mailbox, and operation-cost work may proceed before the former full
C0-C6 checkpoint when it answers a measured problem or is needed by the next
interop consumer. Resident movement is not a prerequisite for interpreter
same-pid apply. Generated execution is not a prerequisite for that consumer.
Shipping still requires correct online-scheduler behavior and lifecycle rules.

One logical mailbox does not prescribe a scheduler request and reply for every
receive. Evaluate that cost and canonical immutable backing before fixing a
physical receive protocol. No candidate may hide unread mail in a second Rust
queue, let borrowed heap values escape, or lose effects at a mode transition.

Recover each original pre-C1/C3 benchmark on its recorded metric and input.
Compare pinned OTP separately. Choosing a slower OTP reference does not erase
a regression from a previously faster DREAM row. Small gains are welcome when
their complexity and broader tradeoffs are justified.

## Consequences

Planning centers on working mixed-language operations and their measured cost.
It does not require another representation arc before learning from real
consumers, or a collection of inactive products without a near-term caller.
Existing source, fixtures, and ownership proofs are reused where applicable.

Implementation choices remain revisable before 1.0. A replacement removes the
superseded authority at its complete consumer boundary. Prototype checkpoints
use focused checks; integrated acceptance uses the required semantic, safety,
resource, and release checks. Neither every checkpoint nor every local gain
requires a full suite or a new measurement framework.

Useful evidence remains in dated performance records and source history.
Active plans describe remaining work rather than reconstructing completed
packet chronology.
