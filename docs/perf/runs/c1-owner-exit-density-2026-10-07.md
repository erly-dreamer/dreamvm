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
