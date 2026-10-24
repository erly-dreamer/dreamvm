# 0057: Use prepared BIF effects in source-derived native loops

Status: Rejected; candidate implementation deleted
Date: 2026-10-12

Relates to: ADRs 0009, 0050, 0053, 0054, and 0056.

## Context

For qualified external calls, the selected integer path uses existing host
Forward, Arithmetic, and FixedCounter projections; other calls use canonical
dispatch and fallback. The ordinary FixedCounter projection already reduces
work on the baseline. This evaluation asked whether a source-derived scalar
loop around a BIF-owned prepared `counters:add/3` effect could remove enough
repeated call setup to justify a new native product and callout boundary.

The capability preserved the original dispatcher, source debits, polls,
dynamic BIF routing, fixed result, canonical Ref roots, and effect settlement.
It was invocation-scoped and retained no BEAM term or register word. The
candidate used product discriminant 8, manifest roles 21 through 23, and a
direct default-off `prepared-effect-loop-jit` feature.

## Decision

Reject the candidate as slower and delete its implementation. On 2026-10-24,
the ordinary release counter workload produced the exact result
`{4,3000000,12000000}` in every observation. With seven A/A and seven
interleaved A/B repetitions, median child CPU rose from 1.076426 s to
10.882076 s, a 910.95 percent increase. User instructions rose 750.59
percent, about 8.506 times the baseline. A/A CPU drift was -0.827 percent.

This was one complete direct CLI counter row, comparing the ordinary release
with the candidate's direct owning-crate feature only. Toolchain and paired
measurement controls are described in the
[2026-10-24 runtime cost campaign](../perf/runs/runtime-cost-refresh-2026-10-24.md).
It does not measure S4 or the append workload, and it does not establish
recovery on the original basket. The regression is large enough to stop this
candidate without rescue rounds.

The private feature, product and role variants, source plan, text provider,
artifact and invocation consumers, and focused law have been removed. Current
decoders reject product discriminant 8 and role codes 21 through 23 as
unknown. The ordinary fixed-counter projection and the BIF-owned primitive it
uses remain independent current behavior.

## Consequences

The selected integer and scoped term-control products keep their existing
contracts. No part of this evaluation grants execution authority to either
product or changes their admission and settlement rules. A future mechanism
must have its own decision and a measured complete consumer; it cannot reuse
the rejected product or role identities.
