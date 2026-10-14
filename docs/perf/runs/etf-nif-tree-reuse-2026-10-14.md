# Selected NIF first-term tree reuse

Status: Accepted

NIF decoding now keeps the bounded first format tree and builds the immutable
call document from it after selected admission, removing the second generic
parse. A plain `BINARY_EXT` root has no atom/export/identity effects and needs
only the complete length/payload checks already performed by the bounded format
parser. Its exact wire tag and parsed variant both qualify this exception.
Every other root retains the full selected admission path, including nested
binaries, local hash checks, compression refusal and safe/trusted effects.

The first retained-only candidate improved tree-heavy workloads but increased
exact-cap binary peak RSS by 31.085% (105556 to 138368 KiB) and slowed 1 MiB binaries
by 12.287%. The final root exception eliminates that discarded admission plan
and its copies; the retained-only source and raw comparisons remain in the
packet. No second format grammar or admission authority was added.

Default-feature release owning-BIF test executables, CPU 2, seven alternating
A/A pairs then seven alternating A/B pairs per row. The private driver calls
`decode_nif_external_term_selected`, including format parsing, admission and
complete document construction/retirement. Input construction and independent
full payload/tuple/map/deep-leaf assertions precede the fixed loops. The
runner measures the whole process, including those equal setup checks, checks
equal work digests and >=99.5% counter scheduling, and records host CPU counters
around every leg. Compilation finished before measurement; the window was
mostly idle apart from existing VM/background services. These results describe
the decoder boundary, not scheduler or application throughput.

| Workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| binary-1048576 | -0.091 | -21.741 | -48.831 | -44.110 |
| binary-33554426-rss | -2.543 | -9.978 | -42.891 | -49.421 |
| binary-33554426 | +0.072 | -13.570 | -51.882 | -55.521 |
| deep-20000 | -0.281 | -40.021 | -41.761 | -35.019 |
| map-4096-safe | +0.440 | -36.609 | -36.298 | -35.987 |
| map-65536-rss | -0.150 | -33.120 | -25.768 | -20.355 |
| small-1 | -0.316 | -7.591 | -7.836 | -7.836 |
| suffix-1-safe | +0.018 | -7.805 | -7.548 | -7.541 |
| tuple-4096 | +0.086 | -29.064 | -32.096 | -31.646 |
| tuple-65536-rss | -0.246 | -22.123 | -16.929 | -15.535 |

The exact 32 MiB first term contains 33554426 payload bytes plus its six-byte
version/header. Its plain comparison improves CPU median 55.521%, with ranges
105.92–131.54 and 47.25–51.25 ms. The separate RSS run reports 105592/105412 KiB
(-0.170%); the wrapper adds Python CPU overhead, so that row is not the plain
throughput estimate. Tuple 65536 peak medians 28280/28340 KiB (+0.212%, overlapping
ranges); map 65536 medians 52668/53792 KiB (+2.134%). The small map memory trade is
accepted with its 20.355% CPU reduction and simpler single-tree pipeline. The
measurement is process maximum resident memory, not an exact allocator census.
No percentage threshold decides acceptance.

Validation: 43 ETF unit tests and 116 BIF-erlang unit tests pass; both owning
crates pass all-target clippy with warnings denied and formatter checks. New
NIF tests cover empty/nonempty binary roots in both modes, arbitrary suffixes,
truncated and oversized declarations, safe rejection/trusted admission for
nested unknown atoms, and no admission after malformed-prefix refusal.
Existing tests retain 20,000-level decoding on a 128 KiB stack, fun creator
normalization, native-record order, and selected semantic admission/refusal
contracts. The real Rustler consumer also passes safe/trusted deep decoding
on a small stack. Fresh-eyes reviews found no blocking concerns in the kernel,
exception, ownership/refusal behavior or workload guards. Document construction
retains its fallible reservation paths and retires the tree on refusal.

The [raw packet](etf-nif-tree-reuse-2026-10-14.json) includes all samples,
per-leg CPU snapshots, counter metrics, process snapshots, source tags,
compiler identity, executable hashes, iterations and digests. Reproduce using
`scripts/perf-fixed-compare.py --baseline <binary> --candidate <binary> --cpu 2
--output <packet> --env DREAM_NIF_ETF_CASE=<case> --env DREAM_ETF_PERF_ITERS=<n>
-- term_to_binary::nif_decode_perf::selected_nif_decode --exact --ignored
--nocapture`; RSS rows add `--peak-rss`.

Documentation effect: internal NIF decoding allocation/parse implementation and
maintainer evidence; no user-visible behavior change. The ETF prefix helper now
returns the parsed tree with its width, and its rustdoc/crate scope are current.
F1 is resolved and removed from its finding report; no backlog entry was made.
