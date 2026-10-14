# Native recipe protocol atom reuse — 2026-10-15

Select private per-thread canonical erly Atom owners for the nine constant
protocol names in `OwnedMessageBuildRecipe`. This removes two allocations per
preparation after initialization. Shared global owners were slower with four
preparing threads and were rejected. No application throughput was measured.

The baseline constructs both source atoms on every attempt. Both peers use
ordinary default-release owning-crate test executables and the System allocator,
not the CLI allocation provider. Frozen source trees, executable hashes, commands,
host metadata, outputs and counters are in the [index](resources-native-recipe-atoms-2026-10-15.json)
and its compressed raw sidecar. All measured sources remain in branch ancestry.
The original same-resource fixture snapshots were never timed; measured accept
fixtures retain distinct listener and accepted resources.

Every row runs an A/A comparison followed by seven alternating pinned A/B pairs.
One owner uses CPU 2; four independent owners use CPUs 2–5 on the same core PMU.
Counters are userspace instructions and cycles; CPU is wait4 user plus system
CPU for the actual child. Ordinary rows perform 250,000 total operations; longer
repeat rows perform 1,000,000. Builds and timing were serialized.

Preparation controls clone actual recipes, prepare and drop their real plans,
retain source resources and check final reference counts. All seven forms and a
round-robin mix are covered. These isolate preparation, without destination
admission or message throughput.

Materialized controls use actual canonical atom resolution, complete root maps,
process-heap construction and publication, followed by empty-root full GC every
64 consumed terms. Warmup checks the protocol atom fields of all seven forms;
the TTY token remains an exact owned role. Each worker has a separate legitimate
VM domain, lease and heap. This is not a full scheduler quota-admission or socket
throughput measurement. `warm` preadmits independent source atoms before cache
initialization. `cold` leaves registry initialization unseeded, permitting its
canonical backing to alias a worker cache, then measures steady work after
warmup. It does not measure a cold request or promise an empty registry.

The first four-owner warm accept result (+1.161% CPU) did not repeat in the longer
control (-0.325%, A/A -0.665%); it establishes no meaningful gain or equivalence.
The unseeded single-owner accept cost did repeat: +2.049% initially, +1.133% in
the longer control (A/A +0.448%). Accept that narrow observed cost for two fewer
allocations throughout, faster preparation in every tested form, and mixed real
publication CPU improvements of 1.052–1.617%. An assumed recipe mix does not
establish an application gain.

## Counter results

All numbers are median percentage deltas from the matching baseline.

| Campaign | Registry seed | Recipe | Owners | Instructions | Cycles | CPU | A/A CPU |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| global | — | select | 1 | -10.242 | -4.726 | -5.273 | -0.385 |
| global | — | select | 4 | -10.239 | +36.191 | +40.329 | +0.204 |
| global | — | accepted | 1 | -10.081 | -4.077 | -4.024 | -0.232 |
| global | — | accepted | 4 | -10.075 | +57.150 | +64.226 | +0.085 |
| tls-prepare | — | select | 1 | -10.105 | -4.594 | -5.823 | +0.163 |
| tls-prepare | — | select | 4 | -10.099 | -5.139 | -5.603 | +0.010 |
| tls-prepare | — | accepted | 1 | -9.925 | -5.355 | -5.750 | -0.275 |
| tls-prepare | — | accepted | 4 | -9.922 | -5.426 | -6.395 | -0.100 |
| tls-prepare | — | abort | 1 | -7.711 | -4.199 | -3.936 | +1.026 |
| tls-prepare | — | abort | 4 | -7.706 | -4.418 | -4.513 | -0.285 |
| tls-prepare | — | error | 1 | -10.815 | -6.949 | -8.079 | +0.548 |
| tls-prepare | — | error | 4 | -10.803 | -6.819 | -7.716 | -0.064 |
| tls-prepare | — | add | 1 | -10.951 | -5.529 | -6.583 | -0.282 |
| tls-prepare | — | add | 4 | -10.953 | -4.859 | -6.539 | -0.072 |
| tls-prepare | — | delete | 1 | -10.958 | -5.156 | -6.318 | -0.399 |
| tls-prepare | — | delete | 4 | -10.951 | -5.118 | -5.791 | -0.203 |
| tls-prepare | — | tty | 1 | -11.818 | -5.029 | -6.069 | -0.078 |
| tls-prepare | — | tty | 4 | -11.814 | -5.222 | -5.863 | -0.370 |
| tls-prepare | — | mixed | 1 | -10.113 | -4.640 | -5.280 | -0.440 |
| tls-prepare | — | mixed | 4 | -10.121 | -4.524 | -4.805 | -0.111 |
| tls-materialized | warm | select | 1 | -3.117 | -0.452 | -1.000 | +0.274 |
| tls-materialized | warm | select | 4 | -3.104 | -2.982 | -3.013 | -0.428 |
| tls-materialized | warm | accepted | 1 | -3.274 | -0.491 | -1.051 | -0.057 |
| tls-materialized | warm | accepted | 4 | -3.106 | +1.022 | +1.161 | -0.128 |
| tls-materialized | warm | mixed | 1 | -2.549 | -1.121 | -1.254 | -0.353 |
| tls-materialized | warm | mixed | 4 | -2.635 | -0.954 | -1.052 | +1.380 |
| tls-materialized | cold | select | 1 | -3.613 | -2.187 | -2.500 | -0.595 |
| tls-materialized | cold | select | 4 | -3.243 | +0.131 | +0.113 | +0.331 |
| tls-materialized | cold | accepted | 1 | -3.281 | +1.592 | +2.049 | -0.342 |
| tls-materialized | cold | accepted | 4 | -3.147 | +0.720 | +0.662 | -3.780 |
| tls-materialized | cold | mixed | 1 | -2.058 | -1.002 | -1.617 | +0.138 |
| tls-materialized | cold | mixed | 4 | -2.516 | -1.449 | -1.458 | -0.461 |
| materialized-repeat | cold | accepted | 1 | -3.332 | +1.272 | +1.133 | +0.448 |
| materialized-repeat | warm | accepted | 4 | -3.157 | +0.053 | -0.325 | -0.665 |

## Allocation and retained storage

Thirty-two separate heaptrack traces compare 1,400 and 2,800 operations per
recipe and peer, outside timing. Exact slopes remove two allocation calls per
operation: 48 requested bytes for select, abort, add and delete; 56 for accepted,
error and TTY; 360 bytes per seven-message mixed cycle. Other plan allocations
remain. Heaptrack's printer confirms the interpreted call count on the mixed
candidate trace (26,727). Instrumented runtime and RSS are not speed or memory
qualification.

`readelf -sW` identifies nine 24-byte Linux TLS slots, totaling 216 bytes per
thread. Used names initialize lazily; all nine backing allocations request
232 bytes in total, plus platform TLS destructor bookkeeping. This is not a
universal additional-retention or RSS figure: canonical atom registration may
retain the same backing. No VM index, domain or resource is cached. Cache owners
retire with their thread; preparation from a later TLS destructor uses direct
construction. The real Linux teardown test exercises that fallback without
assuming portable destructor ordering.

## Validation and review

Owning-crate formatting, 297 tests including doctests, and all-target clippy pass.
The materialization controls and TLS teardown pass for the selected source.
Read-only fresh-eyes review checked source ownership, complete roots, publication,
GC lifetimes, registry backing aliasing and the explicit performance trade.
Documentation effect is the private maintainer contract; message fields and
public behavior are unchanged. The actual scheduler `port_bif_wiring` accept/cancellation consumer
`classic_async_accept_conserves_reply_and_cancellation_sources` also passes
with `test-observability` and the pinned toolchain.
