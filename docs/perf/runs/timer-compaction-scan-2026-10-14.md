# Historical timer compaction: heap-scan candidate

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Candidate rejected; Timer F3 remains open

The private cfg(test) candidate keeps the existing compaction trigger and
optional fallible heap-scratch reservation. When current heap length is less
than the map's capacity it scans heap slots, looks up each ref and retains only
matching live sequences; otherwise it uses the original live-map enumeration.
It preserves deadline/FIFO ordering and publishes the new heap only after
scratch admission. Production has no new selector or runtime consumer.

The common owning driver constructs real TimerWheel entries and refs, expires
an early batch, then retains equal-deadline survivors. A prebuilt cohort comes
from actually armed/cancelled payload-free timers. Each timed loop replays that
already-cancelled cohort into the current heap and compacts it, retiring the
cohort before reuse. Final assertions check surviving refs, equal-deadline
FIFO, original destination, delivery kind and absence of message payload.
This measures canceled-cohort replay plus compaction, not complete arm/cancel
traffic or application throughput. Whole-process counters also include setup,
initial expiry and final validation. Dense controls retain the full live set.

Both peers are default-feature release test binaries. Source was frozen before
measurement. Every row has seven alternating A/A then seven alternating A/B
pairs on CPU2. User instructions/cycles and task CPU are measured, with units,
>=99.5% scheduling and equal work-count digests checked. No Rust compilation
ran during the comparison. The frozen runner records binary hashes, commands,
process/CPU snapshots and all samples. HashMap RandomState remains unchanged;
fresh per-process seeds and removal tombstones vary reported capacity, retained
in stdout and raw ranges rather than forced into a fixed capacity claim.

| Historical peak | Live survivors | Loops | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 64 | 1 | 2000 | -0.529 | +267.669 | +57.511 | +46.597 |
| 64 | 32 | 2000 | -0.683 | +246.560 | +52.161 | +46.416 |
| 4096 | 1 | 2000 | +2.685 | +123.769 | +34.776 | +26.733 |
| 4096 | 32 | 2000 | +0.761 | +123.300 | +35.050 | +30.556 |
| 65536 | 1 | 2000 | +1.813 | -0.751 | -7.458 | -5.773 |
| 65536 | 32 | 2000 | +3.987 | -16.240 | -12.335 | -9.650 |
| 64 | 64 | 1562 | +0.312 | +0.368 | -0.493 | -0.935 |
| 4096 | 4096 | 24 | +1.203 | +0.037 | +0.985 | +0.517 |
| 65536 | 65536 | 10 | -0.072 | +0.003 | -0.029 | -0.359 |

The simple size selector fails: 64-peak live1/32 CPU +46.597%/+46.416%;
4096-peak live1/32 +26.733%/+30.556%. A ref lookup for every heap slot costs
more than enumerating sparse bucket groups at these capacities. The 65536-peak
rows improve -5.773%/-9.650% CPU, but that does not pay for the common smaller
historical cohorts. Dense controls have essentially unchanged instructions
and overlapping timing ranges. No fixed acceptance threshold is used.

The common fault test uses real capacity-overflow refusal and verifies that
heap slots, live entries and sequence are unchanged; normal compaction then
preserves original survivor order. Owning candidate tests (21 unit,1 doc),
formatter and all-target clippy pass. Fresh-eyes source review found no blocker
but requested same-ref replacement/sequence, zero survivors and selector-boundary
qualification before a future adoption. This rejected implementation makes no
allocation-profile, retained-byte census, native-platform or runtime oracle
claim. CPU regressions already reject its scan trade.

Source tags `perf/timer-compaction/baseline` and
`perf-rejected/dreamvm-timer/historical-heap-scan` identify both archived peers. Historical label
`experiment/timer-compaction-scan` identifies the archived private kernel; accepted source
has only the common owning harness and refusal seam, not the rejected scan.
The [raw packet](timer-compaction-scan-2026-10-14.json) retains all nine rows,
commands, samples and compilation/test/lint outputs. F3 is genuine and remains
in its findings report, with no backlog deferral. A fallible sparse-map rebuild
is the next distinct candidate: admit map and heap storage before moving any
entries, scan historical buckets once, and keep later compactions on a dense
map. It has not been implemented or measured.

Documentation effect: private experiment evidence and common owning tests;
public behavior and API are unchanged.
