# HTTP field scratch storage — 2026-10-15

Select binary-only `SmallVec` with inline capacity three and the original
borrowed-slice payload helper. Keep charlist completion's original vector.
Normal binary GET and known-header controls improve; one uncommon request has a
small explicit cost. Fixed Option arrays and charlist replacement were measured
and rejected. No application throughput was measured.

The independent long-charlist correction also remains selected: completion now
builds only the remaining prefix, preserving exact source bytes across slices.

## Method and sources

Every row uses ordinary default-release owning-crate test executables with the
System allocator, not the CLI allocation provider. Each runs seven alternating
pinned A/A pairs followed by seven alternating pinned A/B pairs. One owner uses
CPU 2; four independent owners use CPUs 2–5 on the same cpu_core PMU. No Rust
build overlaps decision-bearing timing. CPU is wait4 child user plus system
time; instructions/cycles exclude kernel work and include the common launcher.
Raw perf task-clock is also retained. The packet has 98 rows and 80 separate
interpreted heaptrack traces.

The baseline reserves a `Vec<BuiltTerm>`: three handles for binary HTTP, the
exact prior plus final field count for charlist completion. Both baselines have
the byte-correct continuation. The expanded baseline adds ordinary GET,
star/bare URI and empty-phrase fixtures, with the already-locked SmallVec test
dependency and matching feature graph. Earlier Option rows use the original
fixture inventory; later SmallVec rows use the expanded baseline. Do not infer
head-to-head results between different campaigns from their relative deltas.

The controlling workload stays in the owning crate. It constructs and publishes
actual partial charlist plans under a legitimate runtime owner, lease and heap,
admits every root and writes relocated values back before each next slice.
Timed work prepares and drops final plans against those live roots, without
further heap mutation. Binary controls call the actual rootless helper and
retain no unrelated charlist builder. Before timing, real publication verifies
every exact string byte and fingerprints tuple/atom/scalar structure. Resource
identity is normalized in the fingerprint; final strong counts and open-resource
checks separately verify custody. This measures plan preparation, not full
message delivery, socket or application throughput.

Sources, trees, binary hashes, build metadata, commands, inputs, environments,
digests and counters are in the [index](resources-http-fields-2026-10-15.json)
and its compressed raw sidecar. All measured source remains in branch ancestry;
no prototype selector or rejected representation remains in production.
Build with `cargo test -p dreamvm-resources --release --lib --no-run
--message-format=json`. The fixed-work unit reads `DREAM_HTTP_MODE`,
`DREAM_HTTP_CASE`, `DREAM_HTTP_ITERS` and `DREAM_HTTP_CPUS`; exact replay commands
are retained per row.

## Selected binary-only SmallVec

The selected code changes the local binary field container, retaining fallible
reservation before field construction, original pushes, root ordering and the
private helper's missing/surplus checks. Three handles cover an unknown method
plus two URI strings, or unknown header plus original name/value. The standard
safe API can reserve beyond inline capacity if the model changes. SmallVec was
already used elsewhere in DREAM; its locked package and union feature are the
same on both sides. It is a normal dependency in the selected production build.
There is no custom unsafe or added public API.

The frozen narrowed peer has 26 rows: nine binary fixtures and four unchanged
charlist controls, each at one/four owners. Ordinary binary GET CPU improves
1.846%/1.582%; known-header 2.847%/4.619%; end-of-headers 7.012%/6.828%.
Long binary improves 1.387%/0.835%, despite some higher instruction counts.
Unknown method with scheme URI costs 0.916% for one owner and improves 1.816%
with four. The response/four-owner near-zero median establishes no equivalence.

Six longer rows run two million operations each from the final ordinary
production dependency/configuration. CPU deltas are -6.421% for binary
end-of-headers/one owner, -1.381% for GET/four, -0.782% for long/four, and +0.450%
for unknown-request/one. Their A/A CPU deltas are -0.284%, -0.111%, +0.090% and
+0.050%. Accept that narrow uncommon-request cost for common binary gains and
one fewer scratch allocation per binary preparation.

Source-identical charlist GET driver CPU shifts are +0.159%/+0.439% in those
longer final-build controls (A/A -0.232%/-0.058%, cycles +0.625%/+0.421%). Keep
these observations explicit; they are neither assigned to production code nor
subtracted as noise. The earlier shorter shifts were +1.409%/+0.590%. No claim
of unchanged timing or application gain follows from unchanged source.

## Rejected peers

The consuming Option array regresses three-field binary CPU 1.186%/1.523% and
long binary 1.801%/2.928%. Borrowing its flattened iterator improves several
binary cases but regresses one-field charlist 1.003%/2.348% and long charlist
3.016%/2.653%. A separate binary-only Option cut is also measured: empty binary
costs 2.067%/1.624%; its longer long-binary/four-owner control costs 2.874%
(cycles +2.737%, A/A CPU -0.085%). Longer three-field/one-owner is +0.062%, not
a rejection basis. Do not infer that the narrower cut failed from the combined
candidate alone.

An eight-row SmallVec exploration improves normal binary cases but costs
0.408%/0.558% on charlist GET and 0.965%/0.185% on known-header charlist. This
supports retaining charlist vectors while qualifying the independent binary
cut. Its numbers are exploratory; selection relies on the separately frozen
narrowed source and final production build. These resolve the same storage
decision; no further container or unsafe tuning is retained.

## Counter results

All values are median percentage deltas from the matching campaign baseline.
`zero` is end-of-headers; `get` a known method with absolute path; `header` a
known header; `response` a phrase; `two` a known request with absolute URI;
`three` an unknown short header; `long` an unknown header with 1,300 value bytes;
`request` an unknown method with scheme URI; `one` an error line.

| Campaign | Mode | Fixture | Owners | Total work | Instructions | Cycles | CPU | A/A CPU |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| consuming-array | binary | zero | 1 | 500000 | -4.647 | -0.120 | +0.046 | -0.035 |
| consuming-array | binary | zero | 4 | 500000 | -4.644 | +0.233 | +0.054 | +0.670 |
| consuming-array | binary | one | 1 | 500000 | -2.360 | +0.809 | +0.236 | -0.156 |
| consuming-array | binary | one | 4 | 500000 | -2.318 | +0.449 | +0.934 | +0.233 |
| consuming-array | binary | two | 1 | 500000 | -5.738 | -1.110 | -1.310 | +0.188 |
| consuming-array | binary | two | 4 | 500000 | -4.030 | +0.201 | -0.055 | -0.154 |
| consuming-array | binary | three | 1 | 500000 | -2.555 | +0.993 | +1.186 | -0.536 |
| consuming-array | binary | three | 4 | 500000 | -2.553 | +1.422 | +1.523 | -0.221 |
| consuming-array | binary | long | 1 | 500000 | -0.163 | +1.975 | +1.801 | -0.009 |
| consuming-array | binary | long | 4 | 500000 | +1.463 | +2.928 | +2.928 | -0.091 |
| consuming-array | charlist | zero | 1 | 500000 | +0.090 | +0.059 | -0.123 | -0.040 |
| consuming-array | charlist | zero | 4 | 500000 | +0.088 | +0.010 | +0.132 | -0.296 |
| consuming-array | charlist | one | 1 | 500000 | -0.712 | +0.528 | +0.624 | -0.013 |
| consuming-array | charlist | one | 4 | 500000 | -0.967 | +1.085 | +1.080 | -0.171 |
| consuming-array | charlist | two | 1 | 500000 | -1.039 | +0.276 | +0.386 | -0.526 |
| consuming-array | charlist | two | 4 | 500000 | -1.027 | +0.400 | +0.412 | +0.008 |
| consuming-array | charlist | three | 1 | 500000 | -1.014 | -0.769 | -0.750 | +0.678 |
| consuming-array | charlist | three | 4 | 500000 | -1.032 | -0.309 | -0.326 | +0.033 |
| consuming-array | charlist | long | 1 | 500000 | -0.802 | +0.675 | +0.850 | +0.376 |
| consuming-array | charlist | long | 4 | 500000 | -0.799 | -0.110 | -0.131 | +0.080 |
| borrowed-array | binary | zero | 1 | 500000 | -4.883 | -2.291 | -2.303 | +0.167 |
| borrowed-array | binary | zero | 4 | 500000 | -4.885 | -2.212 | -2.366 | +1.000 |
| borrowed-array | binary | one | 1 | 500000 | -2.694 | -2.034 | -2.131 | +0.078 |
| borrowed-array | binary | one | 4 | 500000 | -2.644 | -2.303 | -2.540 | -0.229 |
| borrowed-array | binary | two | 1 | 500000 | -5.958 | -2.732 | -2.645 | +1.696 |
| borrowed-array | binary | two | 4 | 500000 | -4.254 | -2.138 | -2.335 | +0.142 |
| borrowed-array | binary | three | 1 | 500000 | -2.821 | -0.543 | +1.998 | +0.168 |
| borrowed-array | binary | three | 4 | 500000 | -2.823 | -0.537 | -0.697 | +0.108 |
| borrowed-array | binary | long | 1 | 500000 | -0.397 | -0.210 | -0.102 | -0.226 |
| borrowed-array | binary | long | 4 | 500000 | +1.225 | +0.503 | +0.354 | +0.273 |
| borrowed-array | charlist | zero | 1 | 500000 | -0.016 | -0.843 | -1.290 | +2.177 |
| borrowed-array | charlist | zero | 4 | 500000 | -0.019 | -0.315 | -0.379 | +0.021 |
| borrowed-array | charlist | one | 1 | 500000 | -0.812 | +1.025 | +1.003 | -0.032 |
| borrowed-array | charlist | one | 4 | 500000 | -1.067 | +2.347 | +2.348 | -0.083 |
| borrowed-array | charlist | two | 1 | 500000 | -1.169 | +0.422 | +0.364 | -0.171 |
| borrowed-array | charlist | two | 4 | 500000 | -1.155 | +1.048 | +1.034 | +0.242 |
| borrowed-array | charlist | three | 1 | 500000 | -1.137 | -0.199 | -0.066 | +0.142 |
| borrowed-array | charlist | three | 4 | 500000 | -1.157 | +0.132 | +0.096 | +0.218 |
| borrowed-array | charlist | long | 1 | 500000 | -0.894 | +2.368 | +3.016 | +0.530 |
| borrowed-array | charlist | long | 4 | 500000 | -0.889 | +2.338 | +2.653 | -0.229 |
| binary-only-array | binary | zero | 1 | 500000 | -6.151 | +1.637 | +2.067 | +0.465 |
| binary-only-array | binary | zero | 4 | 500000 | -6.153 | +1.813 | +1.624 | +0.321 |
| binary-only-array | binary | one | 1 | 500000 | -3.897 | -0.719 | -0.906 | +0.173 |
| binary-only-array | binary | one | 4 | 500000 | -3.821 | -0.656 | -0.581 | +0.298 |
| binary-only-array | binary | two | 1 | 500000 | -6.319 | -1.900 | -2.143 | +0.304 |
| binary-only-array | binary | two | 4 | 500000 | -4.624 | -1.206 | -1.106 | +0.106 |
| binary-only-array | binary | three | 1 | 500000 | -2.957 | +0.320 | +0.214 | -0.004 |
| binary-only-array | binary | three | 4 | 500000 | -2.955 | +0.129 | +0.219 | -0.064 |
| binary-only-array | binary | long | 1 | 500000 | -0.514 | +0.808 | +0.472 | -0.545 |
| binary-only-array | binary | long | 4 | 500000 | +1.105 | +2.532 | +2.673 | -0.098 |
| binary-only-array | charlist | zero | 1 | 500000 | -0.863 | -1.157 | -1.366 | +0.052 |
| binary-only-array | charlist | zero | 4 | 500000 | -0.845 | -1.786 | -1.897 | -0.267 |
| binary-only-array | charlist | one | 1 | 500000 | -0.187 | -1.018 | -1.117 | +0.201 |
| binary-only-array | charlist | one | 4 | 500000 | -0.187 | -0.722 | -0.705 | +0.087 |
| binary-only-array | charlist | long | 1 | 500000 | -0.122 | +0.105 | -0.501 | -0.554 |
| binary-only-array | charlist | long | 4 | 500000 | -0.121 | -0.161 | +0.000 | +0.142 |
| binary-only-array | binary | three | 1 | 2000000 | -3.008 | +0.422 | +0.062 | -0.025 |
| binary-only-array | binary | long | 4 | 2000000 | +1.123 | +2.737 | +2.874 | -0.085 |
| broad-smallvec | binary | get | 1 | 500000 | -1.670 | -0.256 | -0.553 | -0.519 |
| broad-smallvec | binary | get | 4 | 500000 | -1.733 | -0.921 | -0.797 | -0.222 |
| broad-smallvec | binary | header | 1 | 500000 | -0.252 | -1.147 | -1.539 | -0.211 |
| broad-smallvec | binary | header | 4 | 500000 | -5.327 | -3.598 | -3.795 | +0.134 |
| broad-smallvec | charlist | get | 1 | 500000 | -1.125 | +0.575 | +0.408 | +0.235 |
| broad-smallvec | charlist | get | 4 | 500000 | -1.925 | +0.364 | +0.558 | -0.028 |
| broad-smallvec | charlist | header | 1 | 500000 | -1.507 | +0.465 | +0.965 | +0.216 |
| broad-smallvec | charlist | header | 4 | 500000 | -1.505 | +0.221 | +0.185 | -0.140 |
| binary-smallvec | binary | zero | 1 | 500000 | -4.706 | -6.492 | -7.012 | -0.132 |
| binary-smallvec | binary | zero | 4 | 500000 | -4.705 | -6.342 | -6.828 | -0.147 |
| binary-smallvec | binary | get | 1 | 500000 | -1.751 | -1.982 | -1.846 | -0.014 |
| binary-smallvec | binary | get | 4 | 500000 | -1.818 | -1.510 | -1.582 | -0.870 |
| binary-smallvec | binary | header | 1 | 500000 | -0.345 | -2.598 | -2.847 | +0.075 |
| binary-smallvec | binary | header | 4 | 500000 | -5.418 | -4.394 | -4.619 | +0.087 |
| binary-smallvec | binary | response | 1 | 500000 | -1.441 | -1.746 | -1.918 | -0.162 |
| binary-smallvec | binary | response | 4 | 500000 | -1.485 | -0.326 | +0.073 | +0.377 |
| binary-smallvec | binary | two | 1 | 500000 | -5.364 | -3.485 | -3.618 | -0.286 |
| binary-smallvec | binary | two | 4 | 500000 | -3.651 | -2.186 | -2.172 | -0.282 |
| binary-smallvec | binary | three | 1 | 500000 | -1.857 | -2.684 | -2.852 | -0.284 |
| binary-smallvec | binary | three | 4 | 500000 | -1.852 | -2.946 | -3.116 | -0.134 |
| binary-smallvec | binary | long | 1 | 500000 | +0.442 | -1.582 | -1.387 | +0.084 |
| binary-smallvec | binary | long | 4 | 500000 | +2.078 | -0.783 | -0.835 | -0.054 |
| binary-smallvec | binary | request | 1 | 500000 | +2.768 | +0.753 | +0.916 | +0.012 |
| binary-smallvec | binary | request | 4 | 500000 | -0.536 | -1.831 | -1.816 | -0.056 |
| binary-smallvec | binary | one | 1 | 500000 | -2.122 | -3.867 | -4.015 | +0.266 |
| binary-smallvec | binary | one | 4 | 500000 | -2.088 | -4.111 | -4.108 | +0.115 |
| binary-smallvec | charlist | zero | 1 | 500000 | -0.104 | -0.088 | +0.817 | -0.084 |
| binary-smallvec | charlist | zero | 4 | 500000 | -0.105 | +0.020 | -0.006 | +0.011 |
| binary-smallvec | charlist | get | 1 | 500000 | -0.083 | +0.770 | +1.409 | +0.151 |
| binary-smallvec | charlist | get | 4 | 500000 | -0.082 | +0.635 | +0.590 | +0.162 |
| binary-smallvec | charlist | header | 1 | 500000 | -0.125 | +0.130 | +0.792 | -2.243 |
| binary-smallvec | charlist | header | 4 | 500000 | -0.127 | +0.356 | -0.008 | -0.384 |
| binary-smallvec | charlist | long | 1 | 500000 | -0.060 | -1.157 | -1.452 | -0.641 |
| binary-smallvec | charlist | long | 4 | 500000 | -0.061 | -0.961 | -0.879 | +0.104 |
| production | binary | zero | 1 | 2000000 | -4.888 | -6.508 | -6.421 | -0.284 |
| production | binary | get | 4 | 2000000 | -1.844 | -1.392 | -1.381 | -0.111 |
| production | binary | long | 4 | 2000000 | +2.111 | -0.700 | -0.782 | +0.090 |
| production | binary | request | 1 | 2000000 | +2.809 | +0.603 | +0.450 | +0.050 |
| production | charlist | get | 1 | 2000000 | -0.084 | +0.625 | +0.159 | -0.232 |
| production | charlist | get | 4 | 2000000 | -0.084 | +0.421 | +0.439 | -0.058 |

## Allocation and retention

Forty initial heaptrack traces compare 1,400 and 2,800 operations over ten
mode/case combinations for baseline/consuming-array peers; eight more check
borrowed-array short/long three-field cases. A few prior slope estimates differ
by one 116-byte whole-command allocation (0.000714 calls/0.082857 bytes per
operation); exact raw counts are retained without assuming a universal slope.
The source removes one 24-byte binary scratch request, or an 8/16/24-byte
populated charlist request; empty charlist originally needs none.

Thirty-two final traces compare the expanded vector baseline and actual
production binary-only SmallVec at zero/GET/known-header/long inputs in both
modes, at 1,400 and 2,800 operations. All four binary slopes remove exactly one
allocation and 24 requested bytes per operation; all four charlist slopes are
identical. Actual source field counts remain within inline capacity.
Scratch handles retire inside preparation and retain no payload ownership;
returned plans, binary buffers, cons nodes and complete roots keep their prior
owners. Inline storage is transient stack storage, not a persistent cache or a
claimed RSS reduction. Instrumented timings are not release performance proof.

## Independent correctness fix, checks and review

Completion previously rebuilt the entire field after earlier 256-cell slices;
a 1,300-byte value became 2,580 bytes. Both timing sides include the correction:
completion receives only `bytes[start..next_byte]`. The real-heap regression
fails before and passes after. Exact bytes cover all parsed variants, URI
shapes, empty strings and 256/257/300/512/1,300-byte boundaries in both modes.
Pinned OTP `decode_packet(httph, ...)` confirms the original 1,300-byte list,
matching `inet_drv.c::http_load_string`'s `LOAD_STRING` branch. Public rustdoc
states exact byte preservation across slices.

Owning formatting, 299 tests including doctests and all-target clippy pass.
Both actual scheduler partial-delivery/shutdown HTTP controls pass on the final
production source. Fresh-eyes review checked byte bounds, complete roots,
reservation, field ordering and source cleanup. It also caught the unsupported
broader Option rejection, leading to separately measured narrower cuts.
Final fresh-eyes packet review verified all 98 timing rows, 80 allocation
traces, source trees and artifact hashes before finding closure. No whole-suite
sweep was run.
