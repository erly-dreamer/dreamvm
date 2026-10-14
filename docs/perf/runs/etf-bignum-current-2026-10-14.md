# Owned ETF magnitude conversion against current code

Status: Accepted

The accepted private helper emits little-endian bytes directly from canonical
u64 limbs, reserves checked capacity fallibly, trims high zero bytes, and emits
positive zero with one zero digit. It removes the intermediate u32 vector and
arithmetic BigInt used only to extract magnitude bytes. Consuming ownership,
iterative traversal and typed allocation refusal retain their contracts.

The matched baseline reverses only this kernel from the current code. Both
sides include accepted binary buffering, contiguous output and NIF tree reuse.
The named helper has no forced compiler attributes. Earlier loaded-host
[smoke results](etf-owned-bignum-audit-2026-10-14.md) do not decide acceptance.

The private driver builds real immutable owners using the canonical process
heap before the fixed loop, checks complete values against the old arithmetic
reference, consumes cloned owners via `owned_to_etf`, and black-boxes complete
results. One-limb inputs deliberately exceed the small-integer range. Positive
and negative widths plus populated list/tuple/deep controls are included.
Source construction and validation are outside the loop but included in the
whole-process counters; these results describe this conversion boundary,
not application throughput. No shared state is changed.

Default-feature release owning-ETF test executables, CPU 2, seven alternating
A/A pairs followed by seven alternating A/B pairs. Compilation finished before
measurement; the host was mostly idle apart from background VM/services and
brief podman starts. Counters run >=99.5% of their interval, digests agree,
and host CPU snapshots surround every leg.

| Workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| bigint-1-negative | +0.296 | -20.106 | -10.952 | -10.597 |
| bigint-1 | +0.746 | -20.203 | -10.886 | -10.685 |
| bigint-16-negative | +0.000 | -54.277 | -35.013 | -32.486 |
| bigint-16 | +0.370 | -54.411 | -35.063 | -33.394 |
| bigint-2-negative | +0.072 | -24.374 | -12.710 | -12.152 |
| bigint-2 | -0.572 | -24.484 | -13.127 | -13.043 |
| bigint-256-negative | -0.071 | -85.613 | -78.921 | -76.636 |
| bigint-256 | -0.847 | -85.637 | -78.912 | -76.471 |
| bigint-4096-negative | -0.325 | -90.587 | -85.430 | -83.781 |
| bigint-4096 | +0.047 | -90.589 | -85.410 | -83.707 |
| deep-256 | +0.115 | -1.729 | -2.340 | -2.290 |
| list-256-negative | +0.124 | -0.227 | +0.076 | -0.161 |
| list-256 | -0.149 | -0.227 | +0.519 | +0.321 |
| small-1 | +0.000 | +1.612 | +2.128 | +2.128 |
| tuple-64 | +0.106 | +1.742 | +1.511 | +1.483 |

Every genuine bignum case improves both cycles and CPU: roughly 11–13% at
one/two limbs, 32–33% at sixteen, 76–77% at 256 and 84% at 4096. Positive and
negative controls agree. The small control is a measured +2.128% CPU trade
(7.52/7.68 ms over 100000 operations, about 1.6 ns per operation; disjoint
7.48–7.57 and 7.64–7.79 ms ranges). Tuple64 is +1.483% (18.88/19.16 ms over
5000 operations), with narrowly overlapping ranges; deep tuples improve and
proper/improper list controls remain close. These are observed regressions on otherwise unchanged paths, not claims that every workload improves.
They are accepted with removal of the intermediate arithmetic conversion and
consistent bignum gains. No fixed percentage threshold is applied.

Frame/value sizes remain 128/56 bytes. Unit tests compare empty and zero limbs,
high-zero limbs, partial-high magnitudes and both signs against the old
arithmetic reference. The full 43 owning unit tests, all-target clippy with
warnings denied and formatter checks pass. Fresh-eyes review found no blocking
kernel, ownership/refusal or workload concerns.

The [raw packet](etf-bignum-current-2026-10-14.json) includes source tags,
compiler identity, executable hashes, every sample, iterations, digests,
per-leg CPU snapshots and host evidence. Reproduce with
`scripts/perf-fixed-compare.py --baseline <binary> --candidate <binary> --cpu 2
--output <packet> --env DREAM_ETF_CONV_CASE=<case> --env DREAM_ETF_PERF_ITERS=<n>
-- conv::perf::owned_conversion --exact --ignored --nocapture`.

Documentation effect: internal conversion and maintainer evidence; no public
behavior/API change. F7 is resolved and removed from its finding report;
no backlog entry was made.
