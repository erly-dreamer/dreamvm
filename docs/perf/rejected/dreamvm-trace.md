# dreamvm-trace rejected performance candidates

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

## Count flag/event-eligible message rows before reservation

- **Idea:** In `selected_message_routes`, borrow and cache the first eligible
  row, count a clone of the remaining iterator, reserve exact K slots, then
  emit first plus K-1 eligible rows. Empty eligibility returns without an
  allocation; single eligibility avoids a second remaining-map scan.
- **Verdict:** slower.
- **Evidence:** 2026-10-14, current all-registry reservation versus the counted
  test-configured candidate, matched default-feature release owning driver.
  Seven alternating A/A then seven alternating A/B pairs on CPU 2, or CPUs 2/3
  with two fixed RwLock readers; hardware user instructions/cycles and task CPU.
  Real registry memberships and complete output retirement; route order and
  contents checked before loops. S=K=1 instructions/cycles/CPU
  +14.725%/+10.469%/+9.920%; S=K=8 +56.254%/+36.782%/+32.464%; S=K=64
  +45.690%/+31.778%/+30.941%; S=K=256 +39.872%/+32.895%/+33.645%.
  Concurrent full 64 +44.319%/+12.616%/+13.672%; full 256
  +40.354%/+27.520%/+28.078%. A/A CPU drift for the full 8/64/256 rows is
  0.000%/+0.248%/-0.743%; threaded full 64/256 -3.018%/-1.521%.
  Each leg performs max(1000, 100000/S) operations per worker; S=0 uses 100000.
  Matched heaptrack at 100 operations plus one correctness snapshot removes
  101 allocations for S>0,K=0. Other allocation counts are unchanged. Returned
  output Vec capacity for S=256 falls 24576->0 bytes at K=0 or 24576->96 at K=1,
  and is unchanged at K=S. Off, absent, expired, self and module controls retain
  correct outputs. No concurrent Rust builds ran during measurement.
- **Source:** `perf-rejected/dreamvm-trace/count-before-message-retention`
  retains the private `cfg(test)` kernel and common owning harness;
  `perf/trace-message-routes/baseline` freezes current production behavior.
  Production had no selector or runtime consumer. The rejected kernel is absent
  from the accepted worktree.
- **Reopen when:** Borrowed eligibility caching eliminates repeated membership
  lookups and its matched fully traced cases are faster or comparable to current
  production while reducing sparse/empty retained capacity. Preserve reservation
  before destination retention and qualify refusal and exact program ownership.

[Raw comparison](../runs/trace-message-counted-2026-10-14.md) retains every
sample and profiling pair. Trace F6 is still genuine and open; this rejected
implementation does not defer or dismiss it.


## Cache borrowed eligible message rows before output reservation

- **Idea:** Scan memberships once, keep the first borrowed eligible row inline,
  then reserve S-1 borrowed tuple seats when another qualifies. Reserve exact K
  owned output seats only after eligibility is complete; retain destinations
  afterwards. Avoid the counted candidate's repeated map lookups.
- **Verdict:** slower.
- **Evidence:** 2026-10-14, current all-registry reservation compared with this
  private cfg(test) candidate, same default-feature release owning harness.
  Thirty rows each have seven alternating A/A followed by seven alternating
  A/B pairs on CPU 2 or fixed reader CPUs 2/3; matched digests and fully retired
  outputs. Full S=K=8 instructions/cycles/CPU +13.831%/+28.152%/+24.000%;
  full64 +10.180%/+23.499%/+20.741%; full256 +7.314%/+22.731%/+21.983%.
  Their A/A CPU drift is +0.581%/-0.744%/+0.564%. Two-reader full64
  +7.597%/+9.752%/+10.166%; full256 +7.777%/+17.597%/+17.728%, with A/A
  CPU +0.467%/-4.953%. S=K=1 costs +8.500%/+7.426%/+7.008% with A/A
  +0.271%. Partial K=32 of S=64 costs +6.191%/+12.115%/+10.801%; K=128
  of S=256 costs +5.899%/+13.111%/+11.589%, A/A -0.702%/-0.130%.
  Each worker performs max(1000,100000/max(S,1)) snapshots per leg.
  Fourteen heaptrack pairs at 100 operations plus one correctness snapshot
  show 101 fewer allocations for nonempty S with K=0, unchanged for K=1,
  and 101 more for K>1. Retained output at S=256,K=1 shrinks 24576->96 bytes,
  K=2 to192 and K=128 to12288, but K>1 also requests a transient borrowed
  scratch of 32*(S-1) bytes (8160 at S=256). Dense output stays24576.
  No concurrent Rust builds ran during timing. Off/absent/expired/self/module
  and two-reader controls are retained in the linked packet; no profiler peak,
  short-row throughput or transitive memory census claim is made.
- **Source:** `perf-rejected/dreamvm-trace/borrowed-message-eligibility` retains
  the full private candidate. `perf/trace-message-routes/baseline` freezes
  current production. Production had no runtime consumer or selector; the
  rejected kernel is absent from accepted source. Fresh-eyes source review,
  owning tests, formatter and all-target clippy passed.
- **Reopen when:** A single eligibility pass avoids the dense scratch/control
  costs while reducing sparse output reservation, without retaining destinations
  before all fallible capacity admission. Qualify exact program identity,
  refusal, Port destinations and the complete sparse/partial/dense/readers grid.

[Raw comparison](../runs/trace-message-borrowed-2026-10-14.md) retains every
sample and allocation pair. Trace F6 remains genuine and open; rejecting this
kernel does not defer or dismiss the finding.


## Eight inline borrowed message eligibility seats

- **Idea:** Cache up to eight borrowed eligible rows in a stack array; reserve
  S-8 overflow entries only at the ninth eligible membership. Reserve exact K
  output seats before destination retention, then emit cached entries and sort.
  Avoid a scratch allocation for common small cohorts without a second lookup.
- **Verdict:** slower.
- **Evidence:** 2026-10-14, current all-registry reservation versus private
  inline cache, same default-feature release owning driver. Thirty-four rows
  each have seven alternating A/A then seven A/B pairs on CPU 2 or fixed
  RwLock reader CPUs 2/3. Full S=K=8 instructions/cycles/CPU
  +8.509%/+26.988%/+23.563%; full64 +7.441%/+22.274%/+19.951%; full256
  +6.799%/+23.147%/+22.963%, with A/A CPU -1.700%/-1.474%/+0.280%.
  Full threaded64 +6.006%/+9.983%/+8.301%; full256
  +6.562%/+14.900%/+15.058%, A/A CPU -4.888%/-3.322%.
  S=K=1 +26.115%/+26.286%/+24.119%, A/A0.000%. K=32 of S=64 CPU+10.727%;
  K=128 of S=256 +10.283%; K=8/9 of S=64 0.000%/+5.882% and S=256
  -0.690%/+0.230%. Each worker performs max(1000,100000/max(S,1)) snapshots
  per leg; counter units, scheduling and equal work-count digests checked.
  No concurrent Rust compilation ran during measurement.
  Eighteen matched heaptrack pairs at 100 loops plus one correctness snapshot
  save101 allocations for nonempty S,K=0, same calls for1<=K<=8, and add101
  forK>8. Output at S=256,K=1 shrinks24576->96 bytes, K=8->768, K=9->864;
  dense stays24576. The inline array has a192-byte Rust layout (stack usage unmeasured); K>8 adds a source-requested
  scratch of24*(S-8), 5952 bytes at S=256. Returned capacity does not describe
  transitive owners or process memory; no profiler timing/peak claim is made.
- **Source:** `perf-rejected/dreamvm-trace/inline-message-eligibility` retains
  the private cfg(test) kernel. Current peer is
  `perf/trace-message-routes/baseline`. No runtime consumer or production
  selector was added; the rejected kernel is absent from accepted source.
  Owning tests, formatter and all-target clippy pass; fresh-eyes review found
  no correctness blocker and required the included eight/nine boundary controls.
- **Reopen when:** A cache or selection design removes sparse overreservation
  without these dense/control costs, while keeping all allocation admission
  before destination retention. Requalify refusal, exact program and Port
  ownership as well as the complete sparse/partial/dense/shared-reader grid.

[Raw comparison](../runs/trace-message-inline-2026-10-14.md) retains all samples
and allocation pairs. This rejects the specific inline implementation.


## Current message reservation decision

The observed all-registry capacity bound is real. The proposed eligibility
prepass is declined on measured cost, rather than classified as nonexistent
work or placed in the backlog. Current-code count, borrowed-Vec and eight-seat
inline alternatives all save empty output allocations and bound sparse retained
capacity, but regress dense and single-session snapshot CPU. Even the inline
full-eight control adds no scratch allocation yet costs +23.563% CPU.

The current bound admits capacity before weak upgrades, arbitrary destination
state retention and program cloning. Under the current canonical maps, counting
requires another lookup pass or borrowed scratch/control; none of the three
matched safe designs qualifies against that boundary. This is a rejection of
the concrete count-before-reserve proposal, not a proof that all future layouts
or indexes are inferior and not a claim that overreservation was fixed.

Reopen with a concrete safe equivalent that preserves complete capacity
admission before retention, reduces sparse/empty allocations or retained bytes,
and avoids the demonstrated dense and single-session CPU costs in a matched
current-code comparison. A broader index/representation change must qualify
its publication/invalidation costs and resource/refusal behavior as well.
The preceding source tags and run packets retain the exact tried designs and
measurements; a future candidate is compared with then-current production.
