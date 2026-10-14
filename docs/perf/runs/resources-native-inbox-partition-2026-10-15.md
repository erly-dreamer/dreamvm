# Native inbox scans with no matching recipient

Native PID and registered-name drains precompute every recipient decision
before changing queue custody. Previously every nonempty scan then allocated
a replacement buffer and moved every message, even when none matched.
The selected implementation checks the existing decision vector: if no entry
matches, shrink excess capacity toward the original scan target, store exact
queue depth under the existing mutex and return an empty result. There is no
replacement buffer in a steady scan whose capacity already matches its length.
Shrinking excess capacity can still resize or relocate backing storage.

Matched and mixed drains keep their original stable partition and owning
return vector. Allocation replacement remains on those paths. This is a
narrow fix plus measured rejection of the broader proposals, not a claim
that all partition allocation has disappeared. No field, mutable hint,
public API, notification or routing authority is added.

## Matched qualification

All 166 rows use default-feature owning-crate release peers, seven pinned
alternating A/A pairs followed by seven alternating A/B pairs. Source/tree,
executables, toolchain, inputs, commands, environment, output digest, counters
and samples are retained in the sidecars. No Rust builds overlap timing.
Hardware instructions/cycles count user work; CPU is actual child wait4
user+system time. Raw perf task-clock and hardware counters include the common
wrapper; wait4 child CPU excludes wrapper CPU. This is a component workload,
not application throughput, scheduler latency or whole-VM speedup.

The harness uses actual NativeMessageInbox, canonical PIDs and detached
OwnedMessageEnvelope carriers with scalar payloads. Each row repeatedly uses
public selective drains and refills selected messages through the public push
path. None/mixed/all means zero, a prefix half, or all recipients match;
mixed requeue leaves destinations grouped. These timed rows are not random
interleaving. Separate semantic tests cover noncontiguous selection, exact
payload/order, sender, token and priority metadata, and a predicate panic
before mutation followed by recovery of the complete poisoned queue.

Independent one/four-owner rows pin cores 2 or 2..5, each with its own inbox.
Shared rows use four drains on one nonmatching inbox, without concurrent
producers. They measure real mutex contention but do not simulate a complete
multi-scheduler application. This work neither introduces nor repairs the
existing post-unlock producer depth-store race; do not attribute its gauge
behavior to this candidate.

None/shared rows target four million total examined records, matched/mixed
one million, divided by depth and owner count with integer rounding. Digests
check exact completed work and final FIFO contents. Depths are 1, 64 and4096.
Startup, queue construction, selected-message refill and retirement are
included equally. These controls represent the actual 184-byte PID and
176-byte registered carriers on this host; scalar substitutes would conceal
copying and allocation costs.

## Selected no-match guard

Independent nonmatching CPU falls 63.357–94.811%; shared nonmatching CPU
falls 76.553–91.288%. Matched/mixed CPU spans -0.252% to +1.688%.
The extra decision scan is an explicit accepted active-path cost for avoiding
large repeated record relocation on sibling-recipient scans. Instructions
alone do not decide this trade. The full selected matrix follows:

| Lane | Work | Depth | Owners | Instructions % | Cycles % | CPU % | A/A CPU % |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| pid | none | 1 | 1 | -54.947 | -63.381 | -66.569 | -0.297 |
| pid | none | 1 | 4 | -54.946 | -63.442 | -66.301 | -0.020 |
| pid | mixed | 1 | 1 | +0.627 | +0.056 | -0.125 | +0.047 |
| pid | mixed | 1 | 4 | +0.627 | +0.079 | +0.107 | -0.116 |
| pid | all | 1 | 1 | +0.626 | +0.043 | -0.252 | +0.061 |
| pid | all | 1 | 4 | +0.614 | -0.206 | +0.039 | -0.056 |
| pid | none | 64 | 1 | -78.208 | -82.699 | -92.404 | -0.075 |
| pid | none | 64 | 4 | -78.182 | -82.749 | -91.544 | +0.375 |
| pid | mixed | 64 | 1 | -0.304 | +1.087 | +0.684 | +0.483 |
| pid | mixed | 64 | 4 | -0.301 | +1.178 | +1.576 | +0.167 |
| pid | all | 64 | 1 | -0.675 | +0.473 | -0.187 | -0.131 |
| pid | all | 64 | 4 | -0.686 | +0.295 | +0.765 | +0.193 |
| pid | shared | 64 | 4 | -78.084 | -73.478 | -76.553 | +0.573 |
| pid | none | 4096 | 1 | -78.725 | -85.357 | -93.779 | +0.315 |
| pid | none | 4096 | 4 | -77.817 | -80.162 | -86.635 | -0.328 |
| pid | mixed | 4096 | 1 | -0.382 | +0.955 | +1.272 | +0.031 |
| pid | mixed | 4096 | 4 | -0.373 | +1.165 | +0.582 | +1.295 |
| pid | all | 4096 | 1 | -0.764 | +1.030 | +0.835 | -0.172 |
| pid | all | 4096 | 4 | -0.750 | +2.322 | +1.688 | -0.148 |
| pid | shared | 4096 | 4 | -78.605 | -84.341 | -90.375 | -0.463 |
| registered | none | 1 | 1 | -57.376 | -60.402 | -63.763 | -0.211 |
| registered | none | 1 | 4 | -57.372 | -60.340 | -63.357 | -0.033 |
| registered | mixed | 1 | 1 | +0.821 | +0.333 | -0.123 | -0.075 |
| registered | mixed | 1 | 4 | +0.823 | +0.431 | +0.569 | -0.159 |
| registered | all | 1 | 1 | +0.824 | +0.416 | +0.158 | -0.090 |
| registered | all | 1 | 4 | +0.816 | +0.396 | +0.813 | -0.179 |
| registered | none | 64 | 1 | -80.943 | -83.925 | -94.557 | +0.301 |
| registered | none | 64 | 4 | -80.915 | -83.909 | -93.680 | +0.064 |
| registered | mixed | 64 | 1 | +0.685 | +0.612 | +0.667 | -0.309 |
| registered | mixed | 64 | 4 | +0.641 | +0.587 | +0.836 | -0.753 |
| registered | all | 64 | 1 | +0.024 | +0.253 | +0.038 | +0.578 |
| registered | all | 64 | 4 | +0.027 | +0.350 | +0.480 | -0.270 |
| registered | shared | 64 | 4 | -81.003 | -77.390 | -85.100 | -0.377 |
| registered | none | 4096 | 1 | -81.269 | -85.079 | -94.811 | +0.047 |
| registered | none | 4096 | 4 | -79.562 | -83.738 | -91.196 | -0.238 |
| registered | mixed | 4096 | 1 | +0.659 | +0.478 | +1.265 | -0.506 |
| registered | mixed | 4096 | 4 | +0.615 | +0.466 | +0.736 | +0.417 |
| registered | all | 4096 | 1 | -0.006 | +0.010 | +0.213 | +0.178 |
| registered | all | 4096 | 4 | -0.002 | +0.105 | +0.251 | +0.042 |
| registered | shared | 4096 | 4 | -81.171 | -84.309 | -91.288 | -0.346 |

Allocation diagnostics run separately under heaptrack, never as timing evidence.
At depth 64, compare 1000 and 2000 iterations within each frozen peer to remove
fixed setup. Interpreted allocation-event counts agree with heaptrack_print;
requested bytes sum the event sizes, not allocator residency or net live bytes.
Each additional nonmatching scan goes from two allocation requests to one:
64 bytes of decisions remain, while the replacement 11776 PID bytes or 11264
registered bytes disappear. Matched/mixed allocation requests and requested
bytes per iteration are identical across peers. No RSS reduction is claimed.
All 48 interpreted heaptrack traces and their hashes accompany the packet.

Sparse capacity controls keep 4095 selected messages out of a 4096-message
burst, then rescan the one residual with a false predicate. Both baseline and
selected candidate have queue capacities 4096 → 4096 → 1. An immediate all-match
without that rescan returns one message with capacity 4 and leaves queue
capacity 1 in both peers: 736/704 returned payload bytes, excluding headers and
allocator size classes. The selected guard therefore does not move an
unbounded burst buffer to caller custody. No struct layout changes.

## Rejected broader partitions

The genuine observation also motivates general same-type in-place collection.
Those prototypes preserve predicate precomputation and both FIFO orders, but
none qualifies for selection:

- The source Vec's into_iter.zip(decisions).filter_map.collect reuses backing
  and removes one depth64 allocation in all three cases. PID matched singleton
  CPU rises 9.095%/9.571% with one/four owners; registered 9.206%/8.758%,
  despite A/A CPU within 0.655%. Registered nonmatching depth 64 rises 7.019%/6.919%.
  After a burst leaves one residual, another nonmatching scan still retains
  capacity 4096 instead of 1: 753664/720896 shallow bytes instead of 184/176.
- A single-source filter_map with a captured decision iterator, followed by
  shrink_to(original_len), restores the baseline queue capacity target.
  Six common controls still show matched singleton CPU +7.249%/+6.775% PID,
  +9.107%/+9.050% registered, A/A within 0.241%. Registered nonmatching depth 64
  improves 12.113%/12.029%; that does not erase common matched costs.
- Uniform fast paths keep the original mixed loop, return on no matches and
  transfer the entire source Vec when all match. Singleton CPU improves
  31.638–33.029%, but a sparse one-message handoff retains capacity 4096
  in the caller versus baseline4. Measuring only the empty queue would hide
  that retained allocation. This variant is not selected.
- Shrinking before that all-match transfer bounds the returned vector to one
  entry in the sparse control. It also adds ordinary singleton resize work:
  PID singleton CPU +6.778%/+6.743%, registered +12.172%/+12.057%, while
  A/A is within 0.379%. The large-queue gains do not justify changing common
  matched delivery. Delete the all-match transfer, retain only the no-match
  optimization and the original matched/mixed partition.

The [owning rejection ledger](../rejected/dreamvm-resources.md) retains each
source shape, numerical reason and reopen condition. This is not a backlog
entry. The workspace MSRV 1.85 excludes Vec::extract_if, stabilized in 1.87;
no workspace-wide compiler-policy change is made for this optimization.

Formatter, all 294 resources tests/doctests and all-target clippy pass.
Three real scheduler per-VM socket/async-inbox fixture tests pass, including
colliding PIDs across VM domains. Fresh-eyes review checks predicate panic,
noncontiguous FIFO/metadata, exact depth publication, capacity behavior and
returned-buffer lifetime. No oracle, BEAM-visible message or routing changes.

The [index](resources-native-inbox-partition-2026-10-15.json) and compressed raw
sidecar retain all 166 rows, 48 allocation traces, diagnostic logs and exact
source identities. Replay native_message_inbox::perf::fixed_work with the
recorded environment and scripts/perf-fixed-compare.py --task-cpu wait4-total.
The private variants are removed from current source; original matched/mixed
code remains. No branch/tag is created. Documentation effect: maintainer
contract/evidence; public behavior and API are unchanged. Resources F4 is
resolved by the selected narrow optimization and precise measured rejections.
