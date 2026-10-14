# Rejected dreamvm-timer performance changes

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

## Scan current heap when smaller than historical map capacity

- **Idea:** Keep optional compaction reservation and threshold. When current
  heap length is smaller than map capacity, scan heap slots and qualify each
  ref/sequence against the live map; otherwise enumerate live map entries.
- **Verdict:** slower on smaller historical cohorts.
- **Evidence:** 2026-10-14, current map enumeration versus private cfg(test)
  size-selected heap scan. Same default-feature release owning TimerWheel
  driver, CPU2, seven alternating A/A then seven A/B pairs per row. Fixed
  canceled-cohort replay plus compaction, complete final survivor checks;
  counters include construction/initial expiry and do not establish application
  throughput or full arm/cancel cost. Peak64 live1 instructions/cycles/CPU
  +267.669%/+57.511%/+46.597%, live32 +246.560%/+52.161%/+46.416%; peak4096
  live1 +123.769%/+34.776%/+26.733%, live32 +123.300%/+35.050%/+30.556%.
  A/A CPU respectively -0.529%/-0.683%/+2.685%/+0.761%. Peak65536 live1
  -0.751%/-7.458%/-5.773%, live32 -16.240%/-12.335%/-9.650%, A/A CPU
  +1.813%/+3.987%. Sparse rows use2000 loops. Dense64/4096/65536 use
  1562/24/10 loops; CPU -0.935%/+0.517%/-0.359%, instructions
  +0.368%/+0.037%/+0.003%. No concurrent Rust compilation ran during timing.
  RandomState and removal tombstones vary per-process capacity; raw packets
  retain exact reported values. Lookup costs outweigh sparse bucket scanning
  for smaller peaks. No allocation or memory census claim is made.
- **Source:** `perf-rejected/dreamvm-timer/historical-heap-scan` retains the
  private kernel; `perf/timer-compaction/baseline` freezes current production
  with the same owning driver/refusal seam. Rejected scan is absent from
  accepted source; no runtime consumer or production selector was added.
  Owning tests, formatter and clippy pass; fresh-eyes source review found no
  blocker. Further replacement/zero-live/boundary qualification is needed
  before adopting a future candidate.
- **Reopen when:** A selection/rebuild design avoids repeated historical scans
  without these small-cohort hash-lookup costs. A fallible sparse-map rebuild
  is a distinct untested candidate; qualify original-ref/FIFO semantics,
  optional map/heap reserve refusal and real churn plus dense controls.

[Raw comparison](../runs/timer-compaction-scan-2026-10-14.md) retains all nine
matched rows. Timer F3 remains genuine and open, not backlogged or dismissed.


## Sparse-map rebuild through an unguarded cancellation helper

- **Idea:** Admit and move historically sparse timer maps into fresh storage
  before heap reconstruction, calling the larger helper on every cancellation.
- **Verdict:** superseded by the small owning-entry guard; the map rebuild
  itself is accepted. Do not reintroduce the unconditional helper call.
- **Evidence:** 2026-10-14, current map enumeration versus the private safe
  default-feature release candidate. Twenty-one rows each have seven
  alternating A/A then seven A/B pairs on CPU2, complete actual arm/read/cancel
  churn with setup/expiry included. Dense64/4096/65536 CPU
  +1.222%/+2.035%/+2.614%, cycles +0.107%/+0.259%/+1.838%, instructions
  +0.296%/+0.037%/+0.026%. A/A CPU -0.215%/+1.749%/+0.038%, with overlapping
  ranges; this does not prove a universal dense regression. Keeping the small
  trigger ahead of the larger helper avoids the extra ordinary-cancellation
  call. Guarded and final production comparisons were rebuilt and rerun from
  new frozen sources, not pooled with those figures. Final dense CPU
  +0.072%/+0.261%/-0.327%, instructions -0.055%/+0.057%/+0.011%.
  Final peak4096/live1 CPU -4.023%; peak65536/live1/32 -16.730%/-25.940%.
  Sparse source profile pairs add one allocation once and retain map capacity
  3/56 for live1/32; dense allocations are unchanged. Both reserves precede
  owner movement and all resource/refusal/FIFO tests pass. No Rust compilation
  ran during these windows; no whole-VM or isolated rebuild-latency claim.
- **Source:** `perf-rejected/dreamvm-timer/unguarded-sparse-map-rebuild` retains
  the private unguarded variant, `perf/timer-rebuild/baseline` the current peer.
  The sole production compactor uses the small guard and no old helper/selector.
- **Reopen when:** A new compiler/layout qualifies cancellation and dense
  controls against then-current guarded production. There is no reason to
  reopen the accepted ownership transfer merely to reintroduce this call.

[Full comparison](../runs/timer-sparse-map-rebuild-2026-10-14.md) and its packet
retain the three independently frozen comparisons and allocation evidence.


## Split native sampling with the original exclusive reader mutex

- **Idea:** Sample only monotonic time for observations/admission/deadline
  reads and not-due polls, retaining the existing mutex for every reader.
- **Verdict:** superseded by the combined shared-reader clock. Do not claim
  unused-wall removal alone uniformly improves concurrent readers.
- **Evidence:** 2026-10-14, default-feature release owning VmClock driver,
  fixed one/four sibling readers, seven alternating A/A then seven A/B pairs.
  The extended four-reader wait4 comparison uses1000000 iterations per worker,
  pinned independently to CPUs2/3/4/5. Multi-mode deadline CPU +23.922%
  (A/A +0.380%); single-mode observation CPU +19.846% (A/A +0.212%).
  Other shared rows disagree between repetitions/providers; no universal
  slowdown is inferred. User-cycle profiles attribute69.45% of baseline and
  67.63% of candidate samples to mutex contention. The later current-code
  three-way comparison isolates read locking and sampling separately; the
  complete read-lock/split candidate removes the selected mutex bottleneck.
  Single-reader sampling gains do not qualify the exclusive-reader peer.
- **Source:** Historical labels `perf/timer-native-sampling/pinned-baseline`
  and `pinned-unix-candidate` resolve through the frozen source inventory.
  The source is retained in history; production has one RwLock owner.
- **Reopen when:** A concrete exclusive-reader design avoids these contention
  costs and wins matched reader/writer controls against then-current production.

[Clock qualification](../runs/timer-native-clock-2026-10-14.md) retains the
attribution and final decision. This rejection closes no separate finding;
unused wall sampling is removed by the accepted combined clock.
