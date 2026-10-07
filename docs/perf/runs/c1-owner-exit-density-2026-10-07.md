# Port owner-exit density evidence (2026-10-07)

Machine-readable measurement artifacts stay outside Git. The observations
and replay instructions are recorded here.

The existing guarded harness runs the committed `spawn_idle.beam` on the
ordinary default debug CLI and pinned OTP 29.0.5. Three adjacent alternating
pairs at each of 10,000 and 100,000 workers retain the existing 8 GiB cap,
single scheduler topology, population, readiness, pressure, swap, deadline
and cleanup guards. Cargo and other runtime runs remain serialized outside
the campaign. Scoped advisory file-cache eviction follows the preceding run.

Binary SHA256:
`831a643577da90a01a3012375a1e3fa2e074c543160e89f5aa1e1424d5a7e2ab`.
The measured executable includes the narrowed parked Port owner-exit carrier.
Source and executable remain unchanged throughout the complete campaign.

Raw evidence: campaign (local artifact)
and frozen execution metadata (local artifact).
Every matched pair and runtime attempt is valid; no partial observation is
recorded. PSS and RSS marginals agree in every observation.

## Paired observations

| Workers | Repetition | Runtime order | DREAM KiB/worker | OTP KiB/worker |
| ---: | ---: | --- | ---: | ---: |
| 10,000 | 1 | dream, otp | 64.60040 | 2.81000 |
| 100,000 | 1 | otp, dream | 64.07580 | 2.59532 |
| 10,000 | 2 | otp, dream | 64.63280 | 2.81000 |
| 100,000 | 2 | dream, otp | 64.12656 | 2.59540 |
| 10,000 | 3 | dream, otp | 64.52160 | 2.81000 |
| 100,000 | 3 | otp, dream | 64.13852 | 2.59532 |

## Comparison and limits

| Workers | DREAM median KiB/worker | OTP median KiB/worker | Before narrowing | October 6 |
| ---: | ---: | ---: | ---: | ---: |
| 10,000 | 64.60040 | 2.81000 | 65.81120 | 64.33400 |
| 100,000 | 64.12656 | 2.59532 | 65.13672 | 62.10620 |

Comparisons use the [preceding October 7 campaign](c1-idle-process-density-2026-10-07.md)
and [October 6 campaign](c1-idle-process-density-2026-10-06.md). Current CLI
DWARF reports the terminal cleanup payload decreasing from 5,480 to 4,776
bytes. These are nominal type sizes, not measured allocator usable sizes.
The observed marginal reduction is about 1 KiB per worker; no allocator
size-class cause is inferred from that coincidence.

The remaining increase against October 6 is about 2 KiB per worker at
100,000 workers and remains unexplained. The C1 resource gate remains open.
The harness supplies no numeric acceptance margin. Historical executable
source provenance limits exact old-layout attribution.

Idle density does not replace the separate full-GC overlap, shrink, deep
backlog, retained map/Fragment and post-owner-death lifetime evidence.

## Parked storage attribution

A separate read-only debugger observation uses the same frozen executable
and one worker from the committed fixture. It qualifies the original
execution module as `spawn_idle` and the inspected `idle_park/0` resume IP
before reading storage immediately after the genuine receive-parking release.
The materialization Vec has length and capacity zero. The original cleanup
Vec has length and capacity one, with the 4,776-byte element reported above.
Thus a large empty materialization seat does not remain on this parked worker.

The [script](../evidence/c1-owner-exit-density-2026-10-07/park-v4.gdb.gz)
and [observation](../evidence/c1-owner-exit-density-2026-10-07/park-v4.log.gz)
retain the exact binding. The executable predates the current source listing;
the breakpoint uses its original DWARF location. No inferior function runs
from the debugger. Interruption supplies neither a density estimate nor
allocator usable sizes, and does not explain the residual historical gap.

A [bounded extension](../evidence/c1-owner-exit-density-2026-10-07/park-heap-v2.gdb.gz)
reads the same qualified worker's register capacities and original B5 header.
Its [observation](../evidence/c1-owner-exit-density-2026-10-07/park-heap-v2.log.gz)
shows sixteen X words, no Y backing or call-stack backing, and one logical
saved-continuation stack word. The B5 allocation requests 168 bytes: two young
words, no old words and one cold descriptor. Literal provenance storage is
empty. The semantic young limit is 233 words; it is not the physical requested
allocation. These current capacities rule out excess register or direct-heap
backing on this worker, without asserting a historical allocation layout.

## Source comparison for the retained birth ticket

The source snapshot attached to the October 6 density report is a source
comparator, not proven source provenance for its measured executable. Its
ordinary local BEAM spawn uses `admit_selected_local_beam_child` and seats
`PendingPlan::Beam`. At that snapshot, `ResidentBody::new` extracts startup
cleanup only from native host and fiber plans; an ordinary BEAM plan installs
no startup cleanup ticket. The historical raw campaign records an executable
hash, fixture hash and harness hash, but no source revision or resolved build
features that bind that executable to this source snapshot.

Current selected BEAM birth calls `SelectedBeamBirthReceipt::prepare`, which
creates an `ExactChildCleanup` and its separate `Arc<StartupCloseTicket>`.
`bind_beam_birth_cleanup` installs this original ticket in the child's resident
body. Releasing the admitted drive gate removes its binding while retaining
the ticket for exact accepted late-close arbitration. This is a newly retained
allocation for ordinary BEAM children relative to the source comparator, even
though the ticket type already exists there for native and fiber startup.

This source finding identifies a candidate beyond the measured parked cleanup
Vec, register capacities and direct B5 allocation. It supplies neither the
ticket's allocator usable size nor an attribution of the full density gap.
The direct Task field list is unchanged across these source boundaries; the
new cold materialization variants do not retain backing in the observed
parked worker's zero-capacity seat. The next bounded attribution is the same
qualified worker's original ticket backing and retained claims. Removing
required late-close authority, choosing packing policy or inventing an
acceptance margin does not follow from this evidence.

A read-only [DWARF type observation](../evidence/c1-owner-exit-density-2026-10-07/ticket-layout.log.gz)
uses the same frozen density executable. Its `StartupCloseTicket` payload is
192 nominal bytes. This excludes the Arc header, allocator rounding and any
separate retained backing. It does not measure a particular parked ticket or
explain the full campaign difference.

Current source retains the released BEAM child's exact PID, generation, birth
intent and startup ticket in `ExactChildCleanup`, with no native runtime slot.
Gate release drops only its drive-gate binding. In the uncomplicated live
path the ticket is still armed and incomplete, with no selected result or
retained lifecycle reason. This is a source expectation, not an observation of
a particular parked ticket or its Arc strong count. Generic claimed-close
selection still qualifies the original ticket by pointer identity, and
physical close completes it. Completing or deleting that ticket at gate
release would alter those consumers; no complete authority handoff supporting
such deletion is proved. This finding does not close the resource gate.
