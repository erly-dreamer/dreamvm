# Scheduler performance candidates

## Seated fitting-send peer loan

**Idea:** Consume the existing prepared receiver address in
`with_stopped_send_peer_terms`, borrow its body in place, and remove the second
PID lookup and temporary peer withdrawal/restoration from fitting PID and
alias sends. Queued peers retain their position; parked completion prepares
its tail enqueue and the sender's saved-gap repair before copying.

**Verdict:** slower. Ring uses fewer instructions but more CPU in eleven of
twelve pairs across two campaigns. Restore the selected stopped-peer path;
retain the useful queue, unwind and real post-publication failure controls.
This result does not close the broader shared-execution cost investigation.

**Evidence:** Measured 2026-10-29 on Linux x86-64 with matched ordinary default CLI releases,
Rust 1.95.0, the same erly checkout and no observer or profiling overrides.
The parent is the [selected cold map-holder product](../runs/cold-map-holders-2026-10-29.md).
Pinned OTP 29.0.5 supplies complete expected output for every invocation.
CPU is whole-child wait4 user plus system time; user-only instructions include
the common wrapper. Startup is included.

Each initial row has three A/A and three alternating A/B pairs after symmetric
warmups. Ring repeats independently with nine of each. Both products use the
same core and unchanged powersave governor, with a separate control core.
Builds and tests are stopped; peak observed sibling activity is below 0.9%.
Ranges are observed sample minima and maxima, not confidence intervals.

| Original work | A/B pairs | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: | ---: |
| `ring:run(1000,750000)`, initial | 3 | 3234.282 (3226.417-3239.546) | 3320.538 (3261.777-3330.932) | +2.667% | -0.919% |
| Same ring, independent repeat | 9 | 3256.949 (3241.832-3331.191) | 3286.607 (3259.245-3360.121) | +0.911% | -0.916% |
| `ping_pong_bench:run(300000)` | 3 | 13479.187 (13359.737-13627.950) | 13683.334 (13563.841-13690.400) | +1.515% | -0.191% |
| `subsys_etf:run(500)` | 3 | 4497.681 (4497.155-4507.789) | 4508.059 (4503.471-4512.679) | +0.231% | near zero |

Initial ring ranges separate with every pair slower. Repeat ranges overlap,
but eight of nine pairs are slower; cycles rise 0.917%. Ring A/A ranges overlap
in both campaigns. Request ranges overlap with substantial A/A drift, and ETF
ranges overlap. Neither establishes an improvement.

| Frozen product | Executable SHA-256 |
| --- | --- |
| Parent | `ed17958ee71d9dd1f1d7c28da9ee3844fcb6df090de279484b187f96127664b0` |
| Candidate | `5085361b53e7e4ac388afa036ef0bc1156a096dd830bda75d5c3989dc7921058` |

For replay, reconstruct the candidate from the scheduler's "clarify send panic
control" checkpoint before "restore stopped peer send ownership" in normal Git
history. Build both with `cargo build --release --locked -p dreamvm-cli --bin
dreamvm`. Set `DREAM_SOURCE` to the checkout containing the runner, the frozen
executable and fixture paths, distinct measurement and control cores, and
`WORKDIR` to scratch space outside the repositories:

```sh
printf '750\n' > "$WORKDIR/ring.stdout"
taskset -c "$CONTROL_CPU" python3 "$DREAM_SOURCE/scripts/perf-fixed-compare.py" \
  --baseline "$BASELINE" --candidate "$CANDIDATE" --cpu "$MEASURE_CPU" \
  --reps 9 --timeout 90 --task-cpu wait4-total --peak-rss \
  --expected-stdout "$WORKDIR/ring.stdout" --output "$WORKDIR/ring.json" -- \
  run "$FIXTURES/ring.beam" ring:run/2 1000 750000 --pa "$FIXTURES"
```

The other rows use the same [fixed-work method](../runs/runtime-cost-refresh-2026-10-27.md#measurement)
and retained original inputs; requests also load the frozen OTP-helper path.
Keep raw captures outside the repository.

**Source:** The specialized loan used the prepared address and qualified the
seated body instead of constructing `PeerWithdrawal`. Its consuming tail kept
queued membership unchanged or committed the preadmitted parked wake. Generic
withdrawal remained for other consumers. Assembly confirms smaller PID loan
and outer commit code and stack reservations; normalized heap callbacks,
direct-message commit and scalar-copy instructions are unchanged. No added
large move or established code-layout cause explains the ring loss. Eligible
parked aliases also prepared an unused enqueue plan because their callback
always declines immediate completion; removing that excess would not address
the ring result. Both source reviews and focused controls pass. The production
prototype is removed rather than retained behind another selector.

**Reopen when:** New attribution supports a materially different complete
owner boundary that improves the original ring and request consumers against
the current selected code. Fewer instructions alone and speculative inline or
layout changes do not justify another variant.

## Separate branch for monitor-only post-GC heap observation

**Idea:** In `run_loop/mod.rs`, skip the monitor-only `heap_scope.observation()`
when `gc_did_run` is false, keeping its original collecting position before
`complete_running_selected_system_gc`. Leave the existing completion branch
and all pre-GC/max-heap observations unchanged. A test-only compile-time flag
selects this private peer; ordinary production remains the original baseline.

**Verdict:** inconclusive. The target short-yielding jobs show no qualified
CPU/cycle improvement, despite about 0.36% fewer instructions. Compute costs
+1.731%/+0.711% CPU for one/four owners. Delete this separate-guard peer;
this does not reject a different implementation sharing the existing branch.
No fixed minimum gain or cold-path exclusion is involved.

**Evidence:** Measured on 2026-10-15 against the current scheduler after the
empty-autoload and rooted-service/PID cleanup. x86-64 system/Linux,
pinned to the selected CPU or physical the selected core set, ordinary default-release System-allocator
libtest builds. Seven alternating A/A pairs precede seven alternating A/B
pairs. CPU is wait4 child user+system time; instructions/cycles are userspace
counters including the common launcher. Host/background snapshots and ranges
are retained; no builds ran during timing. Real one/four wired scheduler
owners run committed BEAM fixtures via `run_entry`, with setup, module loading,
spawn/result checks and final-owner teardown included. Tail is one compute
job per owner; yield repeats short yielding processes; allocation repeatedly
builds a live 20000-element list; self-GC repeatedly runs an explicit minor
collection. Allocation8/four owners means two fixture jobs per owner, not a
long-running application sample. Exact results and slot digests agree.

| Work | Total | Owners | Instructions % | Cycles % | CPU % | A/A CPU % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| tail | 1048576 | 1 | -0.002 | +0.424 | +1.731 | +0.188 |
| tail | 1048576 | 4 | +0.000 | +0.649 | +0.711 | -0.281 |
| yield | 4096 | 1 | -0.370 | -0.064 | -0.013 | +0.487 |
| yield | 4096 | 4 | -0.363 | +0.796 | -0.178 | +1.773 |
| allocate | 8 | 1 | -0.000 | +0.185 | +0.084 | -0.252 |
| allocate | 8 | 4 | +0.010 | +0.141 | -0.098 | -2.055 |
| self-gc | 1024 | 1 | -0.169 | -0.204 | -0.171 | +0.077 |
| self-gc | 1024 | 4 | -0.155 | -0.261 | -0.775 | +1.545 |

Build each peer with
`cargo test -p dreamvm-sched --release --lib --no-run --message-format=json`;
only the private peer has `DREAM_HEAP_MONITOR_ONLY_GC=1` at compile time.
The private workload was deleted with the rejected peers. These commands
describe the historical run and require reconstructing that workload from Git
history. Its test executable used `--ignored --exact
run_loop::module_load::heap_monitor_perf::fixed_work --nocapture`, setting
`DREAM_HEAP_MONITOR_WORK`, `DREAM_HEAP_MONITOR_TOTAL` and
`DREAM_HEAP_MONITOR_CPUS` from the table. The common
`scripts/perf-fixed-compare.py --task-cpu wait4-total` runner supplies the
pinned A/A and A/B comparisons. Feature-enabled coverage separately proves
noncollecting target slots and actual collecting controls; timed binaries
have no test-observability feature. Integration-library monitor consumers are
not covered by the test-only selector.

**Source:** The original capture block becomes the following; every existing
consumer is gated by `gc_did_run`, so fallback zeros are unused.

```rust
if gc_did_run {
    let observation = heap_scope.observation();
    gc_heap_young = observation.young_len;
    gc_heap_old = observation.old_len;
} else {
    gc_heap_young = 0;
    gc_heap_old = 0;
}
```

**Reopen when:** A changed compiler/layout or a different representative
consumer establishes a real CPU/cycle benefit for this separate guard. A
branch-sharing shape is a distinct candidate and requires its own comparison.

The first peer uses these executable SHA-256 values:

| Peer | Executable SHA-256 |
| --- | --- |
| baseline | `3ebbfc9108bf45e9a67fa9e16adc99d8e776b30f94bac5c3b5b7f1f277801251` |
| candidate | `6dbc242636f6de25c3c1a0ce4f8290f6741e6270cee50cf797a6163217b494a7` |

## Monitor capture in the existing collection-completion branch

**Idea:** Skip the same monitor-only heap observation by moving it into the
already existing `did_gc_cell.get()` completion branch. Capture remains before
`complete_running_selected_system_gc` and its error retry nomination. The cell's
sole true write immediately precedes the successful collection return, which
also supplies `gc_did_run`; false/refused collections retain unused zeros.
No new runtime readiness state or independent guard is introduced.

**Verdict:** inconclusive. Neither eight short rows nor eight longer rows
establish a CPU/cycle benefit for the targeted compute and short-yielding work.
Long yield executes fewer instructions but costs +0.849%/+0.613% CPU and
+0.394%/+0.656% cycles for one/four owners. Four-owner A/A CPU +1.323%
prevents calling that an established regression; it also prevents a parity
claim. Long four-owner explicit self-GC improves CPU1.682%/cycles1.864%, but
that control does not establish a target or application gain. Keep the simpler
original capture rather than conditional unused-value handling and additional
coupling to the completion predicate. Delete the private peer and workload.
This decision covers the two measured implementations, not every possible way
to remove the underlying genuinely unused observation.

**Evidence:** Measured 2026-10-15 against the same original scheduler as the
separate guard: unconditional monitor capture after heap enforcement and before
self-GC completion, following the empty-autoload and rooted-service/PID fixes.
x86-64 system/Linux, pinned to the selected CPU or the selected core set, matching ordinary
default-release libtest builds and System allocator. Each row has seven
alternating A/A pairs followed by seven alternating A/B pairs; CPU is wait4
child user+system time and hardware events are userspace instructions/cycles.
Use real one/four SchedulerSet owners, committed fixtures and exact result/slot
digests through run_entry; include setup, module loading, spawn, validation and
final-worker teardown. No builds or other timing campaigns run concurrently.
The short control inputs are unchanged from the first comparison. Longer inputs
reuse exactly those frozen binaries after a separately committed input revision
and fresh paired smoke checks. Every phase stays within the ten-second budget.

| Input | Work | Total | Owners | Instructions % | Cycles % | CPU % | A/A CPU % |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| merged | tail | 1048576 | 1 | -0.000 | +1.005 | +1.016 | +0.258 |
| merged | tail | 1048576 | 4 | +0.000 | +0.120 | -0.130 | -0.181 |
| merged | yield | 4096 | 1 | -0.364 | +0.379 | +0.402 | -0.529 |
| merged | yield | 4096 | 4 | -0.325 | -0.062 | -0.292 | -1.617 |
| merged | allocate | 8 | 1 | -0.004 | +0.326 | -0.123 | -0.264 |
| merged | allocate | 8 | 4 | +0.006 | -1.862 | +1.231 | +4.883 |
| merged | self-gc | 1024 | 1 | -0.183 | -0.158 | -0.319 | -0.142 |
| merged | self-gc | 1024 | 4 | -0.154 | -1.112 | -0.218 | -0.229 |
| merged-long | tail | 4194304 | 1 | -0.001 | +0.542 | +0.772 | +0.785 |
| merged-long | tail | 4194304 | 4 | -0.001 | +0.499 | +0.505 | +0.114 |
| merged-long | yield | 32768 | 1 | -0.458 | +0.394 | +0.849 | +0.256 |
| merged-long | yield | 32768 | 4 | -0.387 | +0.656 | +0.613 | +1.323 |
| merged-long | allocate | 32 | 1 | -0.001 | +0.253 | +0.566 | -0.010 |
| merged-long | allocate | 32 | 4 | +0.063 | +3.013 | +2.980 | -2.307 |
| merged-long | self-gc | 8192 | 1 | -0.247 | +0.172 | +0.172 | -0.243 |
| merged-long | self-gc | 8192 | 4 | -0.236 | -1.864 | -1.682 | -0.289 |

The historical private workload used a release library test, with
`DREAM_HEAP_MONITOR_MERGED=1` selecting the candidate. Inputs were
`DREAM_HEAP_MONITOR_WORK`, `DREAM_HEAP_MONITOR_TOTAL`, and
`DREAM_HEAP_MONITOR_CPUS` as shown in the table. The selector and private
workload are deleted; this is a description of the measured comparison, not a
current replay command. Feature-enabled census checked real collecting and
noncollecting cases separately; timing used default features. No monitor-event
integration coverage is attributed to this private peer.

**Source:** The private measured body, before deleting its selector/duplicate
original path, is equivalent to:

```rust
if did_gc_cell.get() {
    let observation = heap_scope.observation();
    gc_heap_young = observation.young_len;
    gc_heap_old = observation.old_len;
    if active_kernel
        .complete_running_selected_system_gc(task, &mut heap_scope)
        .is_err()
    {
        selected_system_task_retry.replace(Some(erl_pid.clone()));
    }
} else {
    gc_heap_young = 0;
    gc_heap_old = 0;
}
```

This replaces the original unconditionally captured fields plus the existing
completion guard. It stays at the original capture point at the end of the
proc borrow's scope; NLL ends the last proc use before completing self-GC.
Pre-GC, max-heap, collection/refusal, monitor and tracing observations are
otherwise unchanged.

**Reopen when:** A changed compiler/layout, another concrete capture shape or
a newly representative application consumer demonstrates a CPU/cycle benefit
against the current code while preserving the populated/collecting controls.
Instruction savings or the source observation count alone are insufficient.

## Unconditional VecDeque rotation for pending resident FIFOs

**Idea:** Replace the private `PendingResidentIndex.order` Vec with VecDeque,
keeping its membership HashSet and prepublication reservations. Use push_back
for admission, preadmitted push_front for retry restoration, front pop for
completion with ordered retain for arbitrary removal, and remove(index) then
push_back for deferred rotation. Carry the owned deque through both drain
consumers. Keep the separate duplicate prefix search unchanged.

**Verdict:** slower on common small queues. Do not promote this shape merely
for its large-backlog gains. A one-element Vec suffix rotation is an identity,
whereas the unconditional deque removal/reinsertion writes metadata and data.
That explains a specific next shape, but is not the only measured cost: real
64-entry deferred service, singleton completion and singleton storage custody
also regress beyond their A/A controls. This rejects this implementation,
not every possible deque or FIFO design. The finding remains under evaluation.

**Evidence:** Fifty matched rows measured on 2026-10-15 against the current
Vec scheduler after result-writer borrowing and run-lane head reuse. x86-64 system/Linux, pinned to the selected CPU or the selected core set; independent final-thread
kernel owners, default BEAM features plus the same private benchmark entry.
Both sides use the normal opt-level-3 library, with cfg(test) false, System
allocation and no test-observability feature. The candidate alone enables the
private container feature. No builds or reviewer CPU work ran during timing.
Seven alternating A/A pairs precede seven interleaved A/B pairs per row.
CPU is wait4 child user+system time; userspace instructions/cycles include the
common launcher. Whole-command costs include admission, assertions, thread
protocol and destruction. These are owning Service/index workloads, not a
shared-VM application throughput measurement.

Service rows call actual due/complete/renominate methods on admitted bare
residents. Deferred queries rotate all future candidates. Due rounds complete
all fronts and renominate the same cohort. Primitive rows exercise the actual
index/Store operations, with final exact order/membership and retained-capacity
checks. Custody is an index storage control, not the full pending_pids consumer.
Constructed eligibility prefixes exercise skipping without claiming physical
migration replay. Both unit peers and both normal-library peers passed all
fifty smoke rows with matched digests; the separate FIFO/deadline guard passed.
The unit binaries' existing validation counter is excluded from decision timing.

Selected median deltas against Vec (positive is worse):

| Work | Population per owner | Prefix | Owners | Instructions % | Cycles % | CPU % | A/A CPU % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| deferred | 1 | 0 | 1 | +20.772 | +26.939 | +34.366 | +0.115 |
| deferred | 1 | 0 | 4 | +23.963 | +33.110 | +35.060 | -0.109 |
| deferred | 64 | 0 | 1 | -9.409 | +9.527 | +13.536 | +0.271 |
| deferred | 64 | 0 | 4 | -11.072 | +12.222 | +13.709 | +0.294 |
| deferred | 64 | 3 | 1 | -4.905 | +12.830 | +17.867 | -0.161 |
| deferred | 64 | 3 | 4 | -5.681 | +16.601 | +18.231 | -0.164 |
| due | 1 | 0 | 1 | +1.322 | +3.529 | +4.268 | -0.061 |
| due | 1 | 0 | 4 | +1.446 | +3.489 | +3.988 | -0.077 |
| rotate | 1 | 0 | 1 | +107.706 | +133.836 | +208.862 | -0.571 |
| rotate | 1 | 0 | 4 | +120.295 | +194.383 | +221.844 | +0.204 |
| custody | 1 | 0 | 1 | +20.370 | +7.944 | +12.136 | +0.076 |
| custody | 1 | 0 | 4 | +22.457 | +12.015 | +13.187 | +0.199 |
| cancel | 1 | 0 | 1 | +6.579 | +3.070 | +4.238 | -0.341 |
| cancel | 1 | 0 | 4 | +7.026 | +3.004 | +3.254 | -1.056 |
| deferred | 10000 | 0 | 1 | -82.639 | -80.351 | -81.726 | +0.232 |
| deferred | 10000 | 0 | 4 | -84.745 | -82.712 | -81.280 | -0.131 |
| due | 10000 | 0 | 1 | -82.402 | -71.374 | -72.817 | +0.167 |
| due | 10000 | 0 | 4 | -83.811 | -73.576 | -72.212 | -0.195 |

The baseline executable SHA-256 is `1fc4dbf86858a00645e630086fe9f4fd8a87cc4d19bae0a19757798330461df3`;
the candidate is `85db9ca802400d85a8612bd721a4ccb4f8c4db183e72c3b0d14a47fa961a9d3e`.
These are file-content identities, not rebasing commit references.

The measured singleton rotation uses 4000000 rounds; deferred singleton
500000, deferred64 5000, due singleton 100000, custody/cancel singleton
2000000, and 10000-entry Service rows four rounds. Build with
`cargo bench -p dreamvm-sched --bench pending_fifo --features pending-fifo-bench
--no-run --message-format=json`; add `pending-fifo-experiment` for the peer.
Run the frozen executable without test arguments, setting `DREAM_PENDING_WORK`,
`DREAM_PENDING_POPULATION`, `DREAM_PENDING_ROUNDS`, `DREAM_PENDING_PREFIX` and
`DREAM_PENDING_CPUS` from these rows. The maintained
`scripts/perf-fixed-compare.py --task-cpu wait4-total --peak-rss` supplies the
pinned A/A and A/B campaign. The prospective fifty-row matrix retains the
other populations and primitive controls. No old rejection or fixed minimum
percentage is used as evidence.

The deque index header is 80 versus 72 bytes: eight added bytes per index,
or 48 across the Store's six indices. Reported order capacities and membership
capacities remain stable within every smoke workload. These are typed/requested
extents, not allocator usable-byte or RSS savings; process peak RSS is separate.

**Source:** The selected order is `VecDeque<ResidentAddress>` under the private
unit/bench feature. Reservation methods are unchanged. Its operations are:

```rust
// After the original membership admission:
self.order.push_back(address);
// After original retained-capacity and absent-member checks:
self.order.push_front(address);

fn remove(&mut self, slot: SlotId) {
    if self.members.remove(&slot) {
        if self.order.front().is_some_and(|address| address.slot == slot) {
            let _ = self.order.pop_front();
        } else {
            self.order.retain(|address| address.slot != slot);
        }
    }
}
// After the original two searches establish index:
let address = pending.order.remove(index).expect("selected owner remains indexed");
pending.order.push_back(address);
// take/restore_drained_storage transfer the owned deque unchanged.
```

**Reopen when:** A concrete revised shape removes identity-rotation work and
qualifies the small real-Service costs, the full pending_pids consumer and
large-backlog controls against a freshly matched Vec baseline. Do not infer
that a singleton guard alone resolves the 64-entry or custody regressions.

## VecDeque pending FIFO with singleton identity-rotation guard

**Verdict:** Reject this guard-only shape. The original suffix identity is
preserved, but small real Service operations and pending_pids still cost more
than the matched Vec implementation. Large-backlog gains remain real for the
measured operation; they do not establish application throughput.

**Change:** Keep the unconditional deque storage, front insertion/removal,
ordered arbitrary removal and owned storage custody described above. Change
only rotation after the original two discovery searches:

```rust
if index + 1 < pending.order.len() {
    let address = pending.order.remove(index).expect("selected owner remains indexed");
    pending.order.push_back(address);
}
```

**Evidence:** Both peers were rebuilt from the same revised workload source,
with the normal library at release optimization, default features plus
`pending-fifo-bench`; only the candidate adds `pending-fifo-experiment`.
No test configuration or optional observers are present. Seven pinned
interleaved A/A pairs precede seven A/B pairs for each of thirty rows.
One/four owners construct, claim and destroy independent kernels on their
final OS threads. Work digests, exact FIFO membership and requested capacities
agree. The full pending_pids workload drains the actual Action index and
re-admits the same cohort; primitive custody alone does not qualify it.

The following AB deltas are one/four owners respectively, CPU then cycles:

| Work | Population | CPU % | Cycles % |
| --- | ---: | ---: | ---: |
| Deferred Service | 1 | +31.502 / +32.328 | +26.106 / +30.742 |
| Deferred Service | 64 | +14.993 / +15.019 | +10.553 / +13.566 |
| Deferred Service, prefix 3 | 64 | +18.622 / +18.246 | +12.893 / +16.714 |
| Due Service | 1 | +3.983 / +4.256 | +3.461 / +4.014 |
| Rotation | 1 | +109.957 / +112.308 | +67.804 / +99.024 |
| Full pending_pids | 1 | +6.365 / +6.624 | +3.633 / +6.120 |
| Full pending_pids | 64 | +2.197 / +1.621 | +1.242 / +1.261 |
| Deferred Service | 10000 | -81.830 / -81.243 | -80.415 / -82.700 |
| Due Service | 10000 | -72.487 / -72.256 | -71.252 / -73.729 |

Across all
rows the largest absolute AA CPU delta is 1.485%; do not extrapolate that
into a universal confidence bound. The header still costs eight extra bytes
per index (48 across six); capacities are requested extents, not RSS.

**Replay:** Use the same normal-library build commands shown above and the
documented fixed-work rows and controllers. Run the
resulting executable without test arguments through the maintained comparison
runner with `--task-cpu wait4-total --peak-rss`. Rebuild both peers together;
do not compare this candidate against an earlier source revision.

**Reopen when:** A named revision qualifies these small Service and full
drain costs alongside large controls. Post-measurement disassembly finds
out-of-line deque iterator discovery helpers where Vec searches inline;
indexed discovery is a concrete untested candidate. Preserve both discovery
searches and their original validation when testing it.

The guard-baseline binary SHA-256 is `297df7fb39bb925a1a81316b15fef76d768dbfe005d7153546bc3c96cfecdad1`.

The guard-candidate binary SHA-256 is `0475943246dfa1f7b7da6eb8f2346d1a427288a869ab2a8057e1bb175df1659d`.

## VecDeque pending FIFO with indexed discovery

**Verdict:** Decline the proposed replacement of all six pending FIFO indices
with this deque shape. Explicit indexing fixes the prior discovery-codegen
regression and materially improves deferred Service. Small restore, cancel,
rotation, storage custody and the actual pending_pids drain still regress.
The original quadratic Vec work is genuine; this result rejects the measured
replacement rather than disproving every FIFO design or narrower change.

**Change:** Use the deque storage, ordered front/removal operations and
owned storage custody of the unconditional shape above. Preserve singleton
suffix identity with the guard above. Replace only its two discovery loops
with logical indexing, retaining both searches and every original predicate:

```rust
// First discovery, in the existing immutable borrow scope:
for index in 0..pending.order.len() {
    let address = pending.order[index];
    if !self.is_migration_address(address) { return Some(address); }
}
// Second discovery, without intervening mutation:
for index in 0..pending.order.len() {
    if pending.order[index] == address { found = Some(index); break; }
}
// Original expect, then guarded remove(index)/push_back.
```

**Evidence:** Freshly matched normal-library release peers, default features
plus `pending-fifo-bench`, candidate additionally `pending-fifo-experiment`.
No cfg(test) or optional observers. Thirty identical workloads each run
seven pinned A/A pairs then seven interleaved A/B pairs. One/four workers
each own an independent kernel; CPU includes construction, assertions,
thread protocol and destruction. No shared-VM or application speedup is
claimed. All smoke digests and exact final order/membership agree.

Selected A/B changes, one/four owners respectively:

| Work | Population | Instructions % | Cycles % | CPU % |
| --- | ---: | ---: | ---: | ---: |
| deferred | 1 | +1.777 / +2.034 | -0.180 / -1.272 | -0.599 / -1.280 |
| deferred | 64 | -17.678 / -20.816 | -11.694 / -15.286 | -16.236 / -16.338 |
| deferred prefix3 | 64 | -6.690 / -7.745 | -3.905 / -5.318 | -5.333 / -5.389 |
| due | 1 | +0.272 / +0.309 | -1.603 / -1.511 | -1.295 / -1.060 |
| rotate | 1 | +15.644 / +17.481 | +12.860 / +19.757 | +21.466 / +21.549 |
| restore | 1 | +3.807 / +4.061 | +5.605 / +6.788 | +7.458 / +7.692 |
| cancel | 1 | +5.700 / +6.083 | +6.434 / +7.405 | +6.948 / +7.962 |
| custody | 1 | +23.217 / +25.584 | +9.550 / +13.394 | +13.572 / +14.700 |
| pids | 1 | +5.500 / +7.406 | +4.114 / +5.866 | +6.075 / +7.037 |
| pids | 64 | +2.786 / +3.593 | +1.747 / +1.113 | +1.001 / +2.091 |
| deferred | 10000 | -82.825 / -84.933 | -80.665 / -83.079 | -81.923 / -81.562 |
| due | 10000 | -82.485 / -83.897 | -71.760 / -73.926 | -73.050 / -72.556 |

Requested capacities remain
stable; the index header is 80 versus 72 bytes, adding 48 across six indices.
This does not establish allocator usable-byte or RSS savings.

Disassembly confirms both deque iterator helper calls disappear from
rotation; its function grows to 1938 bytes versus Vec's 1385. Service-due's
outer function remains 335 bytes. Helper elimination alone does not qualify
the remaining operations. Host prechecks retain intermittent activity,
including a 9.037%-busy five-second the selected CPU interval. No build process was
present and the reviewer was idle. The largest absolute AA CPU delta was
2.082% (empty due/four owners); sub-percent changes are uncertain and no
perfect-idleness claim is made. Substantial remaining regressions also
appeared in the separately matched guard-only campaign.

**Replay limits:** The historical private peer and controller are not retained
as runnable captures. A new comparison must reconstruct the candidate described
above against current code, using ordinary `pending_fifo` release libraries,
the same operation controls, and `scripts/perf-fixed-compare.py --task-cpu
wait4-total --peak-rss`. Keep source and observer settings matched.

**Reopen when:** A concrete revised shape qualifies the remaining small
rotation/restore/cancel/custody and full-drain costs alongside these Service
controls. A narrower change is untested, not rejected. Keep the duplicate
discovery removal separate so its independently avoidable work can be fixed.

The indexed-baseline executable SHA-256 is `7d1c34dca5a714031f1714e6ab2689ce80f7e81e4b4163b41e5290160d96e05c`.

The indexed-candidate executable SHA-256 is `110ca22c812be23833fefb66f5257e8af8de6a8b4eb5b2022020e5edc5d42cb9`.

## Unconditional keyed lookup for alias reply-demonitor preparation

**Idea:** Replace `prepare_selected_reply_demonitor`'s value iterator search
for a matching reference and `ReplyDemonitor` mode with
`alias_monitors_out.get_key_value(alias).filter(...)`. The accessor constructs
the existing VM-qualified key and returns the retained reference wrapper and
value. The paired `monitors_out` lookup and all local/sibling/remote preparation,
publication, refusal and owner retirement remain unchanged. No new storage,
cache or allocation path is added for a local alias.

**Verdict:** reject this unconditional replacement. Empty cases cost about
28% more CPU, singleton misses/non-replies 37–48% more, and first-entry hits
16–18% more. Populated misses, non-replies and later hits improve substantially.
F0189 remains open: the measured first-entry penalty supplies a concrete lead
for preserving a first-entry check before keyed fallback. This does not reject
all keyed variants or use a fixed minimum-gain requirement.

**Evidence:** Measured 2026-10-15 on x86-64 system/Linux against the
current scheduler after the integration rebase and borrowed-identity work.
Both peers build the same committed source with `cargo bench -p dreamvm-sched
--bench alias_reply_lookup --features alias-lookup-bench --no-run
--message-format=json`; candidate additionally enables `alias-lookup-experiment`.
The normal optimized library has no test configuration or optional observers.
Direct default-off features are private to the owning crates, with no facade
forwarding. Seven pinned interleaved A/A pairs precede seven A/B pairs per row;
CPU is child user+system time and userspace PMUs include the common launcher.
Each worker constructs, claims and destroys an independent kernel on the selected CPU or
the selected core set. This measures actual preparation against constructed uniform local
reference registries, not whole alias delivery, lifecycle or application
throughput. First/middle/last denote actual iterator rank with randomized IDs
recorded. Prefill4096/live64 is backing history, not measured capacity.

Each row sets `DREAM_ALIAS_WORK`, `DREAM_ALIAS_POPULATION`, `DREAM_ALIAS_PREFILL`,
`DREAM_ALIAS_ROUNDS` and `DREAM_ALIAS_CPUS` from the retained inputs, then invokes
`scripts/perf-fixed-compare.py --baseline EXE --candidate EXE --cpu CORES
--task-cpu wait4-total --peak-rss --output FILE --env KEY=VALUE ... --`.
Rounds are 2,000,000 for first hits and populations <=1, 500,000 for remaining
live64 rows, and 50,000 for remaining live1024 rows. All 36 smoke digests agree;
522 selected scheduler semantic tests and the process entry/domain guard pass.
Fresh-eyes source/input review found no ownership or semantic blocker.

Host prechecks captured intermittent activity, including 18% on the selected CPU; timing
began after all selected cores were below 5% over five seconds, without builds
or active child-agent work. A/A controls and observed load qualify uncertainty;
no sub-percent claim is made. Positive numbers mean more work/time.

| Work | Live | Prefill | Owners | AB instructions % | AB cycles % | AB CPU % | AA cycles % | AA CPU % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| miss | 0 | 0 | 1 | +19.618 | +26.213 | +27.631 | +0.034 | +1.059 |
| miss | 0 | 0 | 4 | +20.365 | +27.707 | +27.783 | -0.039 | -0.185 |
| miss | 1 | 1 | 1 | +47.406 | +36.483 | +38.595 | +0.248 | +0.647 |
| miss | 1 | 1 | 4 | +49.007 | +36.899 | +36.789 | +0.371 | +0.409 |
| nonreply | 1 | 1 | 1 | +48.805 | +41.508 | +45.106 | +0.055 | +0.174 |
| nonreply | 1 | 1 | 4 | +50.437 | +46.602 | +47.571 | -0.295 | -0.702 |
| first | 1 | 1 | 1 | +19.995 | +17.297 | +16.980 | -0.090 | -0.109 |
| first | 1 | 1 | 4 | +20.261 | +17.339 | +17.630 | -0.046 | +0.189 |
| miss | 64 | 64 | 1 | -79.554 | -65.564 | -69.697 | +1.123 | +0.732 |
| miss | 64 | 64 | 4 | -80.896 | -69.199 | -70.175 | -0.035 | +0.176 |
| nonreply | 64 | 64 | 1 | -79.243 | -64.287 | -67.781 | +0.292 | -0.390 |
| nonreply | 64 | 64 | 4 | -80.574 | -67.679 | -68.521 | -0.323 | -0.144 |
| first | 64 | 64 | 1 | +19.991 | +16.784 | +16.605 | -0.036 | +0.134 |
| first | 64 | 64 | 4 | +20.259 | +17.051 | +17.157 | +0.030 | +0.088 |
| middle | 64 | 64 | 1 | -48.300 | -26.537 | -28.418 | +1.839 | +0.901 |
| middle | 64 | 64 | 4 | -49.355 | -28.318 | -28.749 | +0.143 | +0.027 |
| last | 64 | 64 | 1 | -66.578 | -48.965 | -51.187 | +0.290 | +0.091 |
| last | 64 | 64 | 4 | -67.534 | -49.960 | -50.471 | -0.399 | -0.080 |
| miss | 1024 | 1024 | 1 | -97.020 | -93.913 | -97.185 | +0.583 | +0.975 |
| miss | 1024 | 1024 | 4 | -98.165 | -96.735 | -97.398 | +0.069 | +0.148 |
| nonreply | 1024 | 1024 | 1 | -96.995 | -93.806 | -97.064 | -1.042 | -0.706 |
| nonreply | 1024 | 1024 | 4 | -98.140 | -96.624 | -97.315 | +0.101 | +0.095 |
| first | 1024 | 1024 | 1 | +19.961 | +16.973 | +17.024 | +0.352 | +0.263 |
| first | 1024 | 1024 | 4 | +20.228 | +17.188 | +17.370 | -0.099 | -0.144 |
| middle | 1024 | 1024 | 1 | -91.770 | -84.200 | -89.734 | +0.040 | -0.134 |
| middle | 1024 | 1024 | 4 | -93.849 | -88.974 | -90.185 | -0.091 | -0.776 |
| last | 1024 | 1024 | 1 | -95.722 | -91.453 | -94.653 | -0.406 | -0.687 |
| last | 1024 | 1024 | 4 | -96.837 | -94.234 | -94.899 | -0.070 | -0.513 |
| miss | 64 | 4096 | 1 | -85.101 | -71.778 | -74.655 | -0.568 | -0.879 |
| miss | 64 | 4096 | 4 | -86.104 | -74.515 | -75.012 | +0.700 | -0.068 |
| nonreply | 64 | 4096 | 1 | -84.882 | -70.468 | -73.508 | +0.755 | +0.496 |
| nonreply | 64 | 4096 | 4 | -85.845 | -73.061 | -73.539 | +0.193 | -0.106 |
| first | 64 | 4096 | 1 | +18.415 | +16.993 | +16.916 | -0.268 | -1.054 |
| first | 64 | 4096 | 4 | +17.716 | +16.416 | +15.830 | -0.493 | -0.714 |
| last | 64 | 4096 | 1 | -74.724 | -54.436 | -56.238 | -0.583 | -0.263 |
| last | 64 | 4096 | 4 | -75.501 | -56.183 | -56.351 | -0.106 | -0.115 |

Peak RSS samples do not establish a memory saving. The key uses bounded local
stack fields and borrowed lookup; layout and returned reference/PID owners
are unchanged.

**Reopen:** a concrete revised shape qualifies empty/singleton/first-entry
controls alongside populated and sparse gains; the first-entry-preserving
revision is untested and remains part of the active finding.

## One retry sleeper for selected native callback results

**Idea:** Delete the inner one-millisecond Tokio retry sleeper after a pending
native-result encoding slice and retain the original outer FIFO-drain sleeper.
This deletes repeated work, but two independent notifications are not one
notification: removing one changes the timing of idle wakeups. A private direct
Scheduler feature compared that single decision with the original policy.

**Verdict:** slower for the latency-sensitive idle result consumer. Retain the
original two-arm policy and delete this peer and its experimental consumer.
The candidate genuinely reduces instructions and median CPU, especially for
large idle callbacks; this is a latency-versus-CPU trade, not absent work or an
invalid finding. For the tested general default, saving a sleeper does not pay
for repeatedly later complete replies. This rejects this measured wake plan,
not all future wake designs or a different explicitly chosen consumer contract.

**Evidence:** On 2026-10-16, one/four actual SchedulerSet homes of one VM shared
the original environment, directory and LiveSet. Every row made eight genuine
NativeCallbackHandle requests to committed `nif_convert_fixture:echo/1`, checked
the entire original result and once-only channel close, exact normal transient
PIDs and complete original retirement. Size is the number of ordered integer
pairs. Finite=1 adds a real `jit_tailchain:run(1048576)` companion per callback;
all companion work finishes even when the callback completes earlier. This is
fixed finite work, not proof that every encoding slice overlapped runnable work.
The owning multi-slice/FIFO/retry-notification law remains after cleanup.

Ordinary release libraries used opt3/debug0, assertions and overflow checks off,
`profile.test=false`; the harness-false bench driver truthfully had
`profile.test=true`. The seven owning normal libraries and full artifact graph
had no observer/fault features; only the direct decision flag differed. x86-64 system/Linux, home threads pinned to the selected CPU or the selected core set with 16 MiB
stacks. One entered multithread Tokio driver inherited the selected core set. All sixteen full
semantic smokes and 576 timed records passed. The first six rows used 21 A/A and 21
alternating A/B pairs plus two warm records; the final two finite-large controls
used seven A/A and seven A/B pairs plus two warms. Source, input and ELF guards
passed. All 1728 active hybrid I/C/clock rows were 100% scheduled; 1152 inactive
hybrid rows were excluded. No allocation or application-throughput result is
inferred.

A/B table cells are baseline→candidate medians. I/C are millions of userspace
instructions/cycles, including the common Python wait4 wrapper and ELF threads.
CPU is actual ELF wait4 user+system milliseconds; RSS is its peak KiB. Batch is
the maximum complete per-home callback batch (eight calls divided by homes), in
milliseconds, excluding
teardown/control release; it is not a common-start whole-command wall clock.
A/A columns are ratio-of-median CPU/batch percentages. Every CPU, cycle, batch
and RSS A/B range overlaps.

| Size / finite / homes | Pairs | I millions (Δ) | C millions (Δ) | CPU ms (Δ) | Max batch ms (Δ) | RSS KiB | A/A CPU / batch % |
| --- | ---: | --- | --- | --- | --- | --- | --- |
| 1 / 0 / 1 | 21 | 115.060→114.894 (-0.145%) | 80.539→80.348 (-0.237%) | 12.859→13.041 (+1.415%) | 77.586→77.324 (-0.338%) | 38400→38220 | +0.271 / -0.830 |
| 1 / 0 / 4 | 21 | 115.817→115.671 (-0.126%) | 83.499→83.503 (+0.006%) | 13.748→13.393 (-2.582%) | 13.738→14.457 (+5.229%) | 41368→41076 | -3.298 / -6.295 |
| 1 / 1 / 1 | 21 | 47235.057→47234.812 (-0.001%) | 8050.327→7995.536 (-0.681%) | 1504.441→1498.378 (-0.403%) | 1496.126→1489.546 (-0.440%) | 38968→38488 | +0.611 / +0.627 |
| 1 / 1 / 4 | 21 | 47242.442→47242.155 (-0.001%) | 7923.486→7896.244 (-0.344%) | 1528.950→1521.169 (-0.509%) | 381.508→379.530 (-0.518%) | 42044→41584 | -0.010 / -0.042 |
| 1024 / 0 / 1 | 21 | 695.095→666.044 (-4.179%) | 771.980→760.347 (-1.507%) | 481.715→445.806 (-7.454%) | 9528.929→9691.134 (+1.702%) | 40020→39512 | +1.799 / -0.058 |
| 1024 / 0 / 4 | 21 | 686.208→657.060 (-4.248%) | 715.793→701.484 (-1.999%) | 383.771→376.804 (-1.815%) | 2424.149→2456.686 (+1.342%) | 46248→46356 | +1.769 / -0.355 |
| 1024 / 1 / 1 | 7 | 47781.579→47752.425 (-0.061%) | 8507.705→8444.856 (-0.739%) | 1911.991→1898.166 (-0.723%) | 8801.787→8846.145 (+0.504%) | 40128→39900 | +1.634 / -0.274 |
| 1024 / 1 / 4 | 7 | 47784.602→47754.258 (-0.064%) | 8462.314→8413.773 (-0.574%) | 1834.045→1822.788 (-0.614%) | 2185.855→2207.777 (+1.003%) | 47028→47272 | -0.949 / -0.392 |

The 1024-element idle rows have disjoint instruction ranges and 21/21 favorable
instruction pairs. CPU medians decrease 7.454%/1.815% (16/21 and 15/21 favorable),
while batch medians increase 1.702%/1.342%, with 19/21 adverse pairs in BOTH home
counts. One-home batch ranges are 9245.182–9699.967ms versus 9554.511–9906.525ms;
four-home ranges are 2366.610–2483.194ms versus 2412.844–2505.699ms. A/A batch
changes are −0.058%/−0.355%. Small and finite controls are mixed; their CPU/cycle
ranges overlap, and finite-large CPU deltas are smaller than their A/A spread.
These observations support retaining latency without pretending the CPU savings
or overlapping ranges disappear.

Whole-command wall also includes setup, full validation, original helper/Store
shutdown and shared control handoffs. Idle control observation can wait up to
one 1000 ms park interval. In the four-home large-idle row, whole-ELF wall's
ratio-of-medians is −17.124%, but its paired median is +0.511%; quantized control
handoffs make that ratio unsuitable as the reply-latency decision. The measured
batch increase above is the relevant complete-reply observation. All RSS
ranges overlap: there is no memory-saving conclusion. Candidate ELF was
57,721,672 bytes versus 57,735,528 bytes (13,856 bytes smaller); this does not offset
the reply-latency cost or establish a runtime-layout benefit.

The original 5% CPU quiet gate refused before ANY sample. The user explicitly
authorized a noisy-host campaign with no busy-sample exclusions. Reserved
the selected core set background estimates subtract actual child CPU from
busy ticks; they include wrapper/perf work and tick quantization, so tiny
negative estimates are not physical idle percentages. Large-idle residual-busy
median baseline→candidate was 2.914%→3.506% for one home and 1.640%→1.659% for four;
ranges overlap and paired load/batch correlations were +0.092/−0.532. This is
noise context, not a causal correction or a perfectly quiet-host claim. Repeated
alternating pairs and A/A controls provide the reported confidence; no new
threshold or discarded-sample filter was used.

In the pairs where the candidate had no greater estimated background load,
replies were still later in 6/7 one-home pairs and 9/9 four-home pairs; their
paired median batch increases were 1.387% and 1.888%. These are descriptive
load checks, not filtered replacements for the complete table. The repeated
latency cost at both topologies was sufficient to stop sampling this policy.

**Source and reproduction limits:** The rejected consumer is deleted from
current source. The measured policy change omits only the inner retry while
retaining the unchanged outer retry:

```diff
 // In drive_one_pending_selected_native_apply_result, after restoring Pending:
-self.arm_selected_native_continuation_retry();
 // drain_host_ops still arms its original outer retry.
```

```console
cargo build -p dreamvm-sched --release --bench native_result_retry --features native-result-consumer-bench
DREAM_NATIVE_RESULT_SIZE=1024 DREAM_NATIVE_RESULT_POPULATED=0 DREAM_NATIVE_RESULT_HOMES=4 <frozen-ELF>
```

Candidate build additionally enables only `native-result-single-retry`.
**Reopen when:** a concrete cheaper wake plan preserves complete-reply latency
and FIFO/once/source/retirement semantics on idle multi-slice results while
pricing small and finite-companion controls, or an explicitly different
consumer contract accepts this quantified CPU/latency trade. The repeated
sleeper cost remains genuine; unrelated native-result decisions are unchanged.

## One-multiply finalizer for resident identity hashing

**Idea:** Apply one odd wrapping multiply in `ResidentHasher::finish` so the
packed local PID contributes high-bit entropy to the `HashMap` control-byte
fingerprint. The private direct scheduler feature preserves the existing
identity hasher when disabled. This changes bucket placement and can change
which eligible entry an iteration-based migration scan encounters first.

**Verdict:** inconclusive; do not adopt this candidate. The three matched CLI
workloads do not establish a CPU or cycle benefit: small ping-pong and spawn
rows have slight, mixed changes, while the populated scheduler row has paired
median CPU and cycle costs in the candidate direction. Every reported paired
range crosses zero, and the candidate's instruction results are near parity.
The experiment does not falsify the finding that identity hashing supplies no
fingerprint entropy for sequential PIDs. It leaves the application's resident
lookup mix and the net value of a cheaper finalizer unresolved.

**Evidence:** The OFF/ON source snapshot was current at the start of the
2026-10-16 campaign. Its frozen executables were retained unchanged through a
later upstream integration rebase; the populated timing extension ran after
that rebase using those same frozen executables. The current tip has not been
measured against this candidate. Both peers are ordinary `dreamvm` CLI release
builds with the same default features and build environment. The ON build adds
only the direct default-off `dreamvm-sched/resident-hash-finalizer-bench`
feature. It is not forwarded through the facade and adds no observer, fault,
acceptance, or test-observability feature. Both builds succeeded. Their
normalized Cargo artifact graphs each contain 835 rows (394 `opt-level=0`,
441 `opt-level=3`), including duplicates; exactly one target-profile scheduler
feature row differs.
The matched build commands were:

```console
cargo build -p dreamvm-cli --bin dreamvm --release --message-format=json-render-diagnostics
cargo build -p dreamvm-cli --bin dreamvm --release \
  --features dreamvm-sched/resident-hash-finalizer-bench \
  --message-format=json-render-diagnostics
```

Pinned OTP 29.0.5 functional controls passed before timing. Ping-pong, spawn
stress, and populated scheduler stress each returned status zero. Spawn and
populated-stress output matched fresh pinned-OTP output byte for byte. For
ping-pong, output matched after normalizing only its anchored, nonnegative
`elapsed_ms` field; all other bytes, including requested/completed counts and
the digest line, matched. Resident-store invariant tests and the selected-send
destination oracle passed in both feature states. Measurements used the frozen
CLI products, the same committed escript inputs on both sides, and
`scripts/perf-fixed-compare.py --task-cpu wait4-total --peak-rss`. Each row
collected two warm legs and seven interleaved A/A pairs followed by seven
interleaved A/B pairs; the populated row was repeated once with unchanged
inputs, giving fourteen A/A and fourteen A/B pairs. A/A runs compare the same
OFF executable to itself. They are reported as noise controls and are **not
subtracted** from A/B results. Positive paired deltas mean more work for ON.

| Workload | Fixed work and schedulers | A/B pairs | Wait4 CPU median A → B (ms); paired delta (range) | Instructions median A → B; paired delta (range) | Cycles median A → B; paired delta (range) |
| --- | --- | ---: | --- | --- | --- |
| `pingpong.escript 20000` | 20,000 exchanges; `+S 1`, pinned to the selected CPU | 7 | 1665.042 → 1657.095; **−0.365%** (−0.800 to +0.324; ON lower 5/7) | 19,983,299,752 → 19,984,001,931; **+0.011%** (−0.022 to +0.042; ON lower 3/7) | 8,645,501,202 → 8,622,502,915; **−0.272%** (−0.804 to +0.184; ON lower 6/7) |
| `spawn_stress.escript` | 160,000 children, sum 800,000; `+S 4`, pinned the selected core set | 7 | 60,188.031 → 60,111.472; **−0.284%** (−2.271 to +0.393; ON lower 5/7) | 262,130,809,123 → 261,931,509,986; **−0.123%** (−0.257 to +0.079; ON lower 5/7) | 294,829,127,576 → 294,238,032,481; **−0.273%** (−2.186 to +0.405; ON lower 5/7) |
| `mscheduler_stress.escript` | 64 workers, 1,278,144 messages retained before drain, result sum 56,238,336; `+S 4`, pinned the selected core set | 14 | 76,621.868 → 76,428.279; **+0.339%** (−2.222 to +1.997; ON lower 6/14) | 578,632,037,050 → 578,286,635,114; **−0.020%** (−0.264 to +0.209; ON lower 9/14) | 390,451,566,352 → 389,179,044,429; **+0.156%** (−2.161 to +1.987; ON lower 7/14) |

The paired percentages above are medians of within-pair B-over-A deltas; the
absolute medians are shown to make the scale visible. A/A paired medians
(ranges) were: ping-pong CPU +0.151% (−0.451 to +0.919), instructions +0.021%
(−0.072 to +0.044), cycles +0.087% (−0.275 to +0.177); spawn CPU +0.098%
(−1.581 to +1.762), instructions +0.042% (−0.269 to +0.366), cycles +0.078%
(−1.614 to +1.882); populated scheduler CPU −0.269% (−3.279 to +2.651),
instructions +0.053% (−0.240 to +0.158), cycles −0.312% (−3.308 to +2.732).
The candidate's paired wall-time deltas were −0.228%, −0.397%, and +0.416%
for the three workloads, respectively; the decision metric is wait4 child CPU,
not wall time. Peak-RSS ranges overlap and do not establish a memory change.

The host was an Linux x86-64 system; the selected CPU and the selected core set were
the pinned physical-core sets for the one- and four-scheduler rows. Host work
was recorded throughout. The populated campaign proceeded under documented
light background load after three prechecks exceeded the worker's 5% heuristic
(5.9–6.9%); that heuristic was not a user requirement, and the run is not
described as a quiet-host measurement. There were no concurrent builds or
other DREAM workloads. All measured records were retained. This is evidence
for these frozen CLI runs, not an application-wide speedup, a natural
hit/miss ratio, a resident count, or a count of hash lookups. In particular,
the populated message workload queues work before draining and scheduler wake
claims can coalesce, so its message count cannot be read as a resident-index
lookup count. RSS and source-level fingerprint reasoning do not establish a
memory saving or general hash quality.

**Source:** The production mechanism candidate changes only the private feature
and final hash value; key identity and equality remain unchanged. The historical comparison also included workload-script changes and focused
tests for its consumers. The candidate mechanism is:

```diff
 fn finish(&self) -> u64 {
-    self.0
+    self.0.wrapping_mul(0x9e37_79b9_7f4a_7c15)
 }
```

With the feature disabled, the original `self.0` result remains. The candidate
is not integrated; any new comparison must reconstruct it against current code. The feature can alter `HashMap` iteration order
used by migration candidate selection, so passing identity and migration
invariants does not claim identical nomination order or readiness.

**Reopen when:** A maintained application workload shows that same-VM misses
or displaced equality checks occur often enough to repay the multiply on
successful lookups, or a different cheaper finalizer qualifies on the same
consumer. Preserve separate successful-hit and same-VM miss/churn evidence;
do not infer natural weights from message counts or a bare-`HashMap` probe.

## Skip RECEIVE route snapshots for message-free Port reads

**Idea:** In `ProcessKernel::prepare_port_command_input`, skip the RECEIVE
route lookup when the original Port-read readiness input carries no message.
The candidate changed the private route factory from a concrete trace class to
`Option<SelectedPortTraceClass>` and queried only for `Some`; message-bearing
RECEIVE and SCHEDULE route handling stayed on their existing paths.

**Verdict:** inconclusive. The SEND workload's small instruction reduction did
not establish a CPU or cycle benefit, while its paired task-clock median moved
against the candidate. The no-session row also remained inside measurement
noise. Keep the concrete-class factory and unconditional RECEIVE lookup. This
rejects the measured optional-class implementation; it does not close the
underlying F-0298 opportunity.

**Evidence:** Measured on 2026-10-18 on an x86-64 system Arch Linux
host with `perf` 7.2.2-1. Both peers built the same owning `dreamvm-sched` release bench,
`host_op_capture`, with default features plus `host-op-capture-bench`; the
candidate added only the direct-crate
`port-read-no-message-receive-snapshot` feature. The captured Cargo graph had
384 library and proc-macro artifact records in each peer, with
`dreamvm_sched` at opt-level 3, debug info 0, assertions and overflow checks
disabled, `test=false`, and no test-observability feature. The harness-free
bench target and all other features matched.

Each invocation ran one owning Scheduler and 1,024 four-byte big-endian
commands to a real `/bin/cat` Port, checking every full echoed payload. The
no-session row used `DREAM_HOST_CAPTURE_PORT_TRACE=none`; the SEND row used
`send` and checked each corresponding trace receipt. Both used
`DREAM_HOST_CAPTURE_TOTAL=1024`, `DREAM_HOST_CAPTURE_PEER_TOTAL=1`,
`DREAM_HOST_CAPTURE_CPUS=2`, and `LC_ALL=C`. Each measured phase had two warm
runs, seven A/A pairs, then seven A/B pairs. The measured invocations were
pinned to the selected CPU with `taskset`. The no-session row has seven A/B
pairs; SEND combines two phases for fourteen A/B pairs. The 90 run records
across those three phases comprise 84 measured invocations and six warmups;
all were retained, with no timing exclusions. The host
observer collected 312 one-second samples during the extra SEND phase only.
At recorded host checks, no Cargo or nextest process was present. Recorded
PSI avg10 and the selected CPU steal were zero; the selected CPU was in powersave mode. Counters came
directly from `perf` (`instructions`, `cycles`, and `task-clock`), without an
RSS wrapper. These observations do not attribute the measured deltas to any
host condition.

Positive deltas mean the candidate cost more. Arm-median ratio compares the
candidate and baseline medians; paired delta is the median of the pairwise
percent changes. Intervals are 95% paired bootstrap intervals over 20,000
resamples with seed 20261018.

| Trace mode | A/B pairs | Counter | Arm-median ratio % | Paired median % | Paired 95% interval % |
| --- | ---: | --- | ---: | ---: | ---: |
| none | 7 | instructions | +0.0064 | +0.1111 | [-0.9537, +0.3574] |
| none | 7 | cycles | -0.7406 | +0.5182 | [-1.3377, +1.6643] |
| none | 7 | task-clock | -2.7170 | +0.8901 | [-3.1618, +7.7643] |
| SEND | 14 | instructions | -0.0853 | -0.0876 | [-0.4059, -0.0026] |
| SEND | 14 | cycles | +0.2424 | +0.4754 | [-0.0856, +0.7784] |
| SEND | 14 | task-clock | +0.3468 | +1.7343 | [-1.2340, +4.6932] |

The SEND A/A paired control was +1.5716% task-clock and -0.2110% cycles; it
is context and is not subtracted from the A/B result. The pinned-OTP fixture
verification passed all 16 rows. The baseline RECEIVE request returned
`badarg` before the read workload. DREAM explicitly gates both public RECEIVE
and `running_ports` masks; these modes were removed and are not measured
controls. The supported none and SEND exact-output controls passed for both
peers. No allocation or RSS result was collected, and none is claimed.

**Source:** The removed candidate made the message-free class optional and
skipped the lookup:

```rust
class: Option<SelectedPortTraceClass>,
if let Some(class) = class {
    match sessions.selected_port_trace_routes(&identity, &domain, class) {
        Ok(routes) => prepared.storage[0].routes = Some(routes),
        Err(_) => return Err(Some(prepared)),
    }
}
let receive_class = message
    .is_some()
    .then_some(SelectedPortTraceClass::Receive);
```

The retained implementation accepts a concrete `SelectedPortTraceClass` and
always calls `selected_port_trace_routes`. The owning `host_op_capture`
PortRead consumer keeps its supported no-session and SEND controls.

**Reopen when:** A source-backed Port-read workload supports the relevant
trace modes and a simpler implementation demonstrates a repeatable CPU or
cycle benefit against the concrete-class lookup without weakening refusal or
route semantics.

## Reuse the selected Port-read header across trace routes

**Idea:** In the selected Port-read path, qualify the Port identity once and
reuse the resulting header while preparing the RECEIVE and SCHEDULE trace
routes. The candidate also skipped the RECEIVE-route snapshot when the read
had no message. This targeted duplicate qualification and route preparation in
`ProcessKernel::prepare_port_command_input` and the selected Port event path.

**Verdict:** inconclusive. None and SEND results did not establish a CPU or
cycle benefit or regression. The candidate also added a shared helper, a second
header-state initializer, and conditional route plumbing without a clear
enough result to justify that complexity. Keep the current implementation;
this result does not close the broader Port-read opportunity.

**Evidence:** Measured on 2026-10-18 on an x86-64 system running
Arch Linux, with `perf` 7.2.2-1. Baseline and candidate were ordinary release
`dreamvm-sched` `host_op_capture` bench executables with the same complete
artifact graph and profile; only the direct-crate candidate feature differed.
The owning library used opt-level 3, no debug info, assertions or overflow
checks, `test=false`, and no test-observability feature. Each invocation ran
one Scheduler and sent 1,024 four-byte big-endian commands to a real `/bin/cat`
Port, checking every full echoed payload. The two supported rows were
`DREAM_HOST_CAPTURE_PORT_TRACE=none` and `send`; both used
`DREAM_HOST_CAPTURE_TOTAL=1024`, `DREAM_HOST_CAPTURE_PEER_TOTAL=1`,
`DREAM_HOST_CAPTURE_CPUS=2`, and `LC_ALL=C`. Invocations were pinned to the selected CPU.
All six functional legs passed.

Each row used an initial block and an extra-seven block. Each block had two
warmups, followed by seven AA pairs and seven AB pairs; together they provide
14 AA and 14 AB pairs per row. The campaign collected 120 observations: 112
measured records and 8 warmups, with no timing exclusions. One initial
quiet-gate check failed at a busy fraction of 0.196; it launched no workload
and is reported separately, not counted as a measurement. The maximum
successful-gate busy fraction was 0.020. The observer collected 5,379
samples; no build process or CPU steal was observed. Load, PSI, and quiet-gate
observations are context, not an explanation for the measured results.

For each metric, the table gives the separate A and B arm medians, then the
median of paired B/A percent changes and its 95% bootstrap interval. Positive
paired changes mean the candidate cost more. Each interval uses 10,000
resamples with seed 20261018 and sorted indices 249 and 9749. `task-clock` is
in milliseconds; instructions and cycles are event counts.

| Trace row | Phase | Pairs | Metric | A median | B median | Paired change % | 95% interval % |
| --- | --- | ---: | --- | ---: | ---: | ---: | ---: |
| none | AA | 14 | instructions | 756226845.5 | 755992937.0 | -0.0033 | [-0.1065, +0.0887] |
| none | AA | 14 | cycles | 1104524359.0 | 1103181762.5 | +0.0353 | [-0.2455, +0.3793] |
| none | AA | 14 | task-clock | 632.985 | 634.245 | -0.5447 | [-1.7999, +1.0085] |
| none | AB | 14 | instructions | 755137320.0 | 753106350.0 | -0.2221 | [-0.3536, +0.0156] |
| none | AB | 14 | cycles | 1100333569.5 | 1096072091.0 | +0.0069 | [-0.9778, +2.1542] |
| none | AB | 14 | task-clock | 629.310 | 620.845 | -1.1886 | [-3.4475, +0.4385] |
| SEND | AA | 14 | instructions | 1177658722.5 | 1177127344.0 | -0.0208 | [-0.0880, +0.0685] |
| SEND | AA | 14 | cycles | 1339364787.0 | 1338750464.0 | -0.1562 | [-1.0023, +0.0919] |
| SEND | AA | 14 | task-clock | 732.075 | 738.785 | +0.3952 | [-0.7614, +1.3802] |
| SEND | AB | 14 | instructions | 1176099815.5 | 1176993076.5 | +0.0423 | [-0.0647, +0.1845] |
| SEND | AB | 14 | cycles | 1332810949.0 | 1333002083.0 | +0.2274 | [-0.4554, +0.5671] |
| SEND | AB | 14 | task-clock | 730.565 | 734.265 | +0.7409 | [-0.9867, +1.8860] |

**Source:** The candidate shared Port identity/header preparation between the
selected read path and trace-route setup, and made the RECEIVE route snapshot
conditional on a message being present. It retained the existing SCHEDULE
route and refusal behavior. The candidate was not adopted; the existing
implementation remains the baseline for any future comparison.

**Reopen when:** A materially simpler implementation or a demonstrated
consumer workload gives a reason to revisit header reuse. No minimum gain
threshold is implied.
