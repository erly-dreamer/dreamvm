# dreamvm-trace rejected performance candidates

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
