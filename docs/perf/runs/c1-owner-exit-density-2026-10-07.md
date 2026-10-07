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

## Correction to the birth-ticket attribution

The source snapshot attached to the October 6 density report is a source
comparator, not proven provenance for its measured executable. Its raw campaign
records executable, fixture and harness hashes, but no source revision or
resolved features binding that executable to the snapshot. This limits exact
historical layout attribution without invalidating its recorded observations.

The earlier prediction that ordinary local BEAM workers retain a new startup
ticket generalized the routed birth receipt to a different admission path.
The current single-scheduler `spawn_idle:spawn_ready/1` uses `spawn/3` and
`admit_selected_local_beam_child`. That path installs `PendingPlan::Beam`
without `SelectedBeamBirthReceipt::prepare` or `bind_beam_birth_cleanup`.
`ResidentBody::new` extracts startup cleanup from native and fiber plans;
ordinary `PendingPlan::Beam` takes its `(None, None)` branch. The routed birth
receipt still owns its required ticket, but it does not describe this worker.

A qualified observation of the current ordinary default executable, binary
SHA256 `2b5f0676b26b49ce65023c4f011c2f649d13b5956abed24e57229c7b684b7e04`,
reads the original Current resident lender when `spawn_idle:idle_park/0`
parks at resume IP 288. Its selected `Option<ExactChildCleanup>::None` unit
and constructor rendering prove `startup_cleanup=None`. The
[script](../evidence/c1-authority-density-2026-10-07/ticket-current.gdb.gz),
[observation](../evidence/c1-authority-density-2026-10-07/ticket-current.log.gz)
and execution result (local artifact)
bind that separate diagnostic. No inferior function executes. The observation
qualifies this current worker, not an older executable or a population census.

The historical read-only
[DWARF type observation](../evidence/c1-owner-exit-density-2026-10-07/ticket-layout.log.gz)
reports a nominal 192-byte `StartupCloseTicket` payload. It excludes the Arc
header, allocator rounding and separate backing. The current capture also
reports nominal ticket size 192, `ExactChildCleanup` size 80 and terminal
cleanup element size 4,800 bytes. Type sizes do not establish allocation usable
sizes or prove a ticket is installed; the selected None above disproves its
retention on this worker.

The mistaken ticket prediction supplies no explanation for the historical
about 2 KiB per-worker difference. That difference and the C1 resource gate
remain open. No required late-close authority is deleted, no runtime policy
changes, and no numeric acceptance margin follows from this correction.
