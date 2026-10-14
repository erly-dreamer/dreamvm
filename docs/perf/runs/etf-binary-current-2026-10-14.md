# ETF binary buffering against the current terminal

Status: Accepted

The accepted scalar continuation reserves one bounded payload buffer instead
of allocating one per at-most-eight-byte event. Every event still validates its
geometry and admits its bytes before advancing the cursor. Counting mode has
no payload allocation. Full length, local/compressed/iovec output, fun-header
patching and deferred MagicRef contracts remain unchanged.

The matched baseline reverses only this buffering kernel from the current
code; both sides include the accepted contiguous terminal handoff and NIF
single-tree decoding. The same private drivers and real owner builders are
compiled into both sides. No comparison relies on the earlier loaded-host
CPU timings in the [initial audit](etf-binary-buffer-audit-2026-10-14.md).

Default-feature release owning-ETF test executables, CPU 2, seven alternating
A/A pairs before seven alternating A/B pairs per row. Independent full-wire
assertions precede fixed loops, and complete outputs are black-boxed and
retired. Whole-process counters include equal setup and validation. No Rust
compilation ran during measurement; the host was mostly idle with background
VM/services and brief podman starts visible in the packet. Results qualify
the encoding boundary, not application or scheduler throughput.

The owned geometry driver stages an actual leased backing and builds its
binary view through `PreparedTermBuildPlan` and `ProcessHeap`. The aligned
control checks that the encoded payload points to the original moved backing
and consumes exactly one source-work unit. Unaligned start-bit 1 and partial
7-bit-tail values must consume `ceil(bit_len / 64) + 2` work units, including
Begin/End; each 4096-byte case consumes 514. Every iteration enforces the same
charge. Shifted bytes and masked tail bits are computed independently before
generic ETF encoding; full bytes and per-resume budgets are checked.

| Workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| binary-1024 | +0.964 | -67.150 | -71.687 | -69.486 |
| binary-1048576-rss | -0.037 | -68.069 | -70.106 | -67.976 |
| binary-1048576 | -0.028 | -70.124 | -74.098 | -72.717 |
| binary-8 | +0.446 | +1.571 | +0.971 | +0.628 |
| compressed-4096 | +0.205 | -38.649 | -49.187 | -48.334 |
| empty-0 | +0.119 | +2.904 | -1.591 | -1.425 |
| iovec-4096 | +0.089 | -68.716 | -74.944 | -73.473 |
| local-4096 | -0.114 | -59.370 | -63.687 | -62.699 |
| ownedaligned-1048576 | +0.449 | +0.292 | +1.696 | +2.321 |
| ownedpartial-4096 | +0.031 | -13.980 | -24.308 | -24.152 |
| ownedunaligned-4096 | -0.171 | -14.009 | -24.422 | -24.564 |
| partial-4096 | +0.306 | -68.331 | -75.321 | -73.726 |
| retained-1048576 | -0.419 | +0.018 | +0.714 | +0.837 |
| size-1048576 | -0.008 | -15.558 | -8.153 | -8.376 |

Large scalar output reduces CPU by 72.717% and instructions by 70.124%.
Its separate RSS comparison reports 20028/11424 KiB, -42.960%; all peak ranges
are disjoint (19800–20108 versus 11388–11432 KiB). Wrapped CPU measurements
include the Python wait4 wrapper and are separate from the plain CPU estimate.
Real unaligned/partial owned geometry improves CPU by 24.564%/24.152% while
preserving exact source work.

The scalar state grows 40 to 48 bytes, and the visitor grows 120 to 128 bytes.
Small binary8 CPU medians 27.08/27.25 ms (+0.628%) have overlapping ranges.
The retained-body control reports 4.78/4.82 ms (+0.837%), also overlapping.
Actual owned aligned retention reports 36.19/37.03 ms (+2.321%), with ranges
35.73–36.60 and 36.29–37.46 ms; this is a measured small fixed-leaf trade,
not a claimed improvement. It is accepted alongside replacing 131072 per-event payload
allocations with one buffer per large scalar occurrence, the substantial scalar/fallback gains,
and explicit single-payload ownership. No fixed percentage threshold applies.
Counting mode, empty, local, compression and iovec controls are included above.

Validation: 43 ETF unit tests pass, including exact bytes/widths, admission
refusal without cursor advancement, huge declaration under a tiny cap, patched
fun headers and local/scattered hash cases. Formatter and all-target owning
clippy with warnings denied pass. The accepted terminal's affected real BEAM
ETF/MagicRef and local/iovec/backing differentials already cover this unchanged
buffering kernel. Fresh-eyes review found no blocking concerns; it prompted the
additional backing-pointer and exact-work checks in the real-owner driver.

The [raw packet](etf-binary-current-2026-10-14.json) retains compiler identity,
source tags, executable hashes, iterations, digests, every sample, per-leg CPU
snapshots and host evidence. Reproduce with
`scripts/perf-fixed-compare.py --baseline <binary> --candidate <binary> --cpu 2
--output <packet> --env DREAM_ETF_BINARY_CASE=<case> --env DREAM_ETF_PERF_ITERS=<n>
-- selected_encode::perf::<driver> --exact --ignored --nocapture`; drivers are
`binary_encoding`, `binary_modes` and `owned_binary_encoding`. RSS adds
`--peak-rss`.

Documentation effect: internal allocation behavior and maintainer evidence;
no public behavior/API change. F8 is resolved and removed from its finding
report; no backlog entry was made.
