# Rejected dreamvm-bif-inet performance changes

## Global process-to-modern-socket exit association index

- **Idea:** Replace `PrimSocketRegistry::close_owned_by`'s complete modern-socket
  scans with a derived same-VM PID → socket-key multimap. Controller admission
  and every select-registration admission retain an inverse membership ticket;
  the final registration Arc drop removes that ticket. Keep the original six
  operation-retirement helpers, queue/owner qualification, controller snapshot
  under the original slots lock, exact identity checks, and complete fallback
  when liveness is unavailable or snapshot storage refuses.
- **Verdict:** `slower`. Reject this global-index implementation because actual
  positive I/O regresses, including I/O by the socket's own controller. The
  avoidable complete exit scans remain genuine work; rejecting this candidate
  does not dismiss that finding or defer it to a backlog.
- **Evidence:** Measured 2026-10-15 on Linux x86-64, Intel Core Ultra 9 285HX.
  Two normal release peers used identical toolchain, source, erly dependency,
  fixture assets, build/config/environment and profiles within each campaign.
  The sole decision difference was the direct default-off owning inet feature
  `socket-exit-associations`; the scheduler consumer feature selected only the
  workload. Both owning sched/inet libraries had `test=false`, opt3, debug0,
  debug assertions and overflow checks off, with no optional observers.
  Exact linked ELFs were frozen before running. The first campaign qualified
  twelve rows and ran seven A/A plus seven interleaved A/B pairs, with one
  warm pair per row. A later source checkpoint added the two controller-aligned
  I/O rows and additional setup/ownership assertions, rebuilt both peers, and
  qualified all fourteen reduced rows. Only the two new aligned rows were
  timed in that second campaign. The original twelve numerical results retain
  their original source scope; they were not replayed at the later source.

The [compressed metric evidence](../experiments/inet-socket-exit-associations-2026-10-15/evidence/global-index-rejected-2026-10-15.tar.gz)
contains all 420 raw records, original validation receipts, both source/build
bindings, inputs and actual controller/helper scripts. Its SHA-256 is
`e199cbabf96c2d994f8a917843714db6648ae42f51c9e5a99169598b2620a0cd`
(3,469,997 bytes). Executables and full source/history archives are preserved
externally; the repository packet retains ELF hashes/sizes and source hashes,
not executable bytes or Git bundles. Preparation descriptions remain original;
completed raw rows and their validation receipts establish measured coverage.

Every command was pinned to CPUs 2–5; one-owner work runs on CPU 2 and four-owner
work runs on CPUs 2/3/4/5. Root admitted timing only after all workers stopped
builds/tests/OTP/workloads and the host precheck passed. Every command inherited
FD soft/hard limits 8192/524288. Instructions and cycles are user PMU totals for
the Python wait4 wrapper plus workload and its worker threads; CPU milliseconds
are the workload child's actual user+system total. RSS is that child's maximum.
These are whole-command component measurements including construction,
lifecycle, network I/O, validation and teardown, not isolated callbacks or
application throughput. All 420 raw records validated their work digest and
semantics; usable PMU scheduling was checked independently. Inactive hybrid
counter rows were excluded. The A/A CPU median deltas below show the observed
noise beside each decision.

The first campaign baseline performs the original complete requestor scan and
separate controller scan. One-owner exit controls use the real standalone
reference ProcessTable/LiveSet/close observer. Four-owner unrelated exit controls
use genuine same-VM SchedulerSet homes and their original production observer.
The four I/O workers share a real reference-owner registry and LiveSet; they are
operation threads, not four scheduler homes. There is no cross-topology scaling
claim. Each I/O operation admits a writer, transmits a worker/round-tagged
sixteen-byte UDP datagram to a real loopback peer, validates bytes, completes
the original registration, and checks cancellation and empty pending state.
Original I/O requestors differ from the persistent socket controller. Supplement
rows give each worker its own distinct real published controller and create its
original socket with that PID at birth; no owner field or identity is forged.

The maintained workload is `cargo bench -p dreamvm-sched --bench socket_exit
--no-run --features socket-exit-consumer-bench`; the historical candidate adds
`dreamvm-bif-inet/socket-exit-associations` at its frozen experiment source.
Unrelated zero/one-socket controls and zero-socket four-home work perform 8192
exits; 64-socket unrelated/requestor/populated/stale controls perform 1024;
both 4096-socket exit controls perform 128. Original and supplementary I/O rows
complete 8192 datagrams total, divided evenly among workers. Controller cleanup
performs 256 socket/controller birth-and-close rounds. These are fixed work
counts rather than timing-selected totals.

Medians below are baseline → candidate. Instructions/cycles are millions; CPU
is milliseconds. Parentheses are the candidate delta against its matched
baseline. Supplement rows are explicitly from the second source campaign.

| Row | Instructions (M) | Cycles (M) | Child CPU (ms) | A/A CPU delta |
| --- | ---: | ---: | ---: | ---: |
| controller-s1-owners1 | 91.621071 → 94.192967 (+2.807%) | 55.916128 → 56.983159 (+1.908%) | 2.569 → 2.737 (+6.540%) | -0.159% |
| io-s1-owners1 | 100.962076 → 124.870073 (+23.680%) | 62.835755 → 70.822811 (+12.711%) | 7.696 → 9.239 (+20.049%) | +2.390% |
| io-s4-owners4 | 101.067307 → 126.101831 (+24.770%) | 66.766533 → 100.201488 (+50.077%) | 9.440 → 22.246 (+135.657%) | +0.719% |
| populated-s64-owners1 | 198.312194 → 101.135422 (-49.002%) | 112.030692 → 60.085408 (-46.367%) | 12.605 → 3.144 (-75.058%) | -0.743% |
| requestor-s64-owners1 | 197.557684 → 114.513260 (-42.036%) | 115.410535 → 66.950719 (-41.989%) | 13.288 → 4.287 (-67.738%) | +1.043% |
| stale-s64-owners1 | 192.168840 → 100.754574 (-47.570%) | 111.688990 → 59.979738 (-46.298%) | 12.736 → 3.067 (-75.919%) | -0.008% |
| unrelated-s0-owners1 | 194.463092 → 197.029037 (+1.320%) | 111.710581 → 114.343697 (+2.357%) | 12.412 → 12.785 (+3.005%) | +0.080% |
| unrelated-s0-owners4 | 365.025464 → 367.766499 (+0.751%) | 591.214066 → 606.485256 (+2.583%) | 108.350 → 111.657 (+3.052%) | +0.288% |
| unrelated-s1-owners1 | 206.937568 → 200.702011 (-3.013%) | 118.364218 → 112.938100 (-4.584%) | 13.948 → 12.900 (-7.514%) | -1.366% |
| unrelated-s4096-owners1 | 853.038436 → 127.947022 (-85.001%) | 493.717722 → 84.015249 (-82.983%) | 94.825 → 16.739 (-82.347%) | +0.432% |
| unrelated-s4096-owners4 | 879.860216 → 154.642235 (-82.424%) | 516.736519 → 109.469284 (-78.815%) | 106.229 → 27.090 (-74.498%) | -0.398% |
| unrelated-s64-owners1 | 191.559964 → 100.174378 (-47.706%) | 111.661258 → 59.699780 (-46.535%) | 12.779 → 2.993 (-76.579%) | -1.143% |
| supplement: io-aligned-s1-owners1 | 100.942779 → 115.704544 (+14.624%) | 62.830711 → 68.612256 (+9.202%) | 7.708 → 8.841 (+14.699%) | +2.550% |
| supplement: io-aligned-s4-owners4 | 101.042271 → 116.362058 (+15.162%) | 66.426322 → 87.173399 (+31.233%) | 9.464 → 14.236 (+50.423%) | -2.752% |

The cross-owner I/O regressions have disjoint A/B instruction, cycle and CPU
ranges. The same-controller supplement also has disjoint ranges for all three
metrics: one-owner CPU 7.352–8.072 → 8.520–9.466 ms and cycles 62.194146–64.410233
→ 67.809214–72.358322 M; four-owner CPU 9.247–9.617 → 13.420–14.733 ms and
cycles 65.693811–66.983613 → 84.792923–89.816357 M. All seven paired I/O
comparisons are adverse, including the aligned controls. The global mutex and
membership bookkeeping therefore remain costly even after persistent controller
membership removes per-operation owner-map allocation churn. These controlled
results do not imply that every application I/O operation slows by those exact
percentages. The large unrelated-exit reductions, requestor FIFO cleanup,
populated and stale-Arc controls do not compensate for these ordinary positive
I/O costs. Zero-socket exits also show no index benefit.

The controller-close row's CPU ranges overlap despite its positive median;
its instruction/cycle regressions have disjoint ranges. Do not promote that
noisy CPU point into a precise latency claim. One-socket unrelated cycles
barely overlap; retain the full ranges in raw evidence rather than claiming
uniform disjointness for every improvement. The two four-home rows include
scheduler construction and real halt/retirement, so their ratios do not prove
scheduler scaling or isolated exit speed.

All fourteen RSS A/B ranges overlap; there is no memory saving claim. Actual
layout grows Slot 1072 → 1160 bytes and SelectRegistration 272 → 320 bytes. The 4096
socket candidate retains one PID row, 4096 key pairs/tickets and inner capacity 7168
through unrelated exits; after controller retirement the pairs/tickets are zero,
with outer hash capacity retained. Populated 64 sockets retain three PID rows and
192 pairs/tickets; cancelled registrations held by final Arcs retain two rows and
128 pairs/tickets until those Arcs drop. These are actual counts and capacities,
not allocated-byte estimates. Conservative stale membership never grants
ownership or removes cleanup obligations. The first campaign matched ELF sizes
are 32,559,400 → 32,584,992 bytes (+25,592); the supplementary pair is
32,571,072 → 32,579,448 bytes (+8,376). These are fixed executable costs within each
pair, not socket memory or comparisons across source checkpoints.

- **Source:** The rejected private kernel, feature, registration/controller
  fields and candidate-only hooks/tests are deleted; coherent experiment source
  remains in Git history and exact frozen source/binary bindings. This sketch
  identifies the actual mechanism without adding a new tag or runtime selector:

  ```text
  Associations = Mutex<HashMap<exact Pid, HashMap<socket key, ticket count>>>
  on controller publication / requestor registration:
      lock Associations
      validate exact VM; for requestors check original LiveSet while locked
      reserve missing maps; increment pair count; return inverse Ticket
  registration final Arc drop / controller withdrawal:
      drop Ticket; lock Associations; decrement/remove pair and empty PID row
  owner exit:
      snapshot requestor keys, or fall back to original complete scan
      run original queue/select retirement on those exact live slots
      lock original slots; take a FRESH controller-key snapshot
      recheck original owner; remove and close only exact controlled slots
  ```

  The common I/O path pays a global lock at registration and again at final
  ticket drop. Cross-owner sequential I/O additionally allocates and removes its
  PID's inner map every operation. Aligned I/O retains the controller row yet
  still pays global synchronization and the liveness lookup. There is no unsafe
  implementation, new queue, hidden cache, or skipped BEAM cleanup in this trial.

- **Reopen when:** A narrower design removes global index synchronization from
  common I/O and demonstrates that exact late-admission/Closing, controller
  transfer, queue FIFO, retained-Arc and fallback laws still hold. Sharing the
  existing controller's Arc-backed membership ticket with aligned in-flight
  operations is a lead, not a tested replacement; cross-owner I/O remains a
  required adverse control. Any follow-up must compare against the then-current
  scan implementation with all empty/populated/threaded/admission controls and
  explicit memory costs. The real exit-scan finding remains open.
