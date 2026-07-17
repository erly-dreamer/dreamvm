# Subsystem rebaseline and two v0.8 regressions -- 2026-07-17

Host: AMD Ryzen AI MAX+ 395 (Zen5, 16c/32t, SMT on, `powersave` governor,
`perf_event_paranoid=2`). This is a different machine than the v0.7 cut
(measured on the prior Intel host), so **absolute** counters do not compare;
DREAM/OTP **ratios**, measured on this same host, do. Instruction counts are
deterministic under load (~0.02%); this session ran with lane builds loading
the box, so the **instruction** ratios below are trustworthy and the **cycle**
ratios are load-affected -- a fully quiet cycle pass is still owed.

Method: `scripts/perf-counters.sh` (compute rows) and
`scripts/perf-subsystems.sh` (subsystem rows), both against the pinned OTP
29.0.1, boot-subtracted, `REPEAT=5`. The default release binary
(`unsafe-jit` + `alloc-jemalloc`, both confirmed linked).

## Harness validation

OTP-side instruction counts reproduce the v0.7 cut to <0.5% on every row
(e.g. timer OTP 1.379B -> 1.385B, socket-list OTP 7.516B -> 7.519B,
binary-parse 2.736B -> 2.740B), confirming the workload sizes and harness are
unchanged across hosts. The three compute rows that were re-measured after the
v0.8 stack-accounting change land exactly on their documented v0.8 numbers
(fib 1.24, mutual 1.32 instruction ratio). So a DREAM-side instruction change
below is a real code change, not a host artifact.

## Compute rows (perf-counters)

| row | ins ratio | cyc ratio (load-affected) |
| --- | ---: | ---: |
| fib | 1.24 | 0.95 |
| mutual recursion | 1.32 | 1.01 |
| tail-call chain | 0.64 | 0.86 |
| ring | 4.39 | 3.65 |
| gen_server | 11.81 | 9.85 |

ring (v0.7 3.33) and gen_server (v0.7 8.71) instruction ratios rose. Those two
rows were never re-measured after the v0.8 stack-accounting change (only the
three compute rows were). Re-measured after the signal-queue fix below they are
unchanged (ring 4.36, gen_server 11.80), so the O(mailbox) scan was NOT their
cause -- both keep small mailboxes (ring passes one token, gen_server drains
promptly). Their rise is a distinct, still-open regression, most likely the
general per-`Allocate` capacity check on the call-heavy loop or the gen_call
monitor/reference lifecycle; tracked for the process-row program.

## Subsystem rows (perf-subsystems), pre- and post-fix

| row | v0.7 DREAM ins | pre-fix DREAM ins | post-fix DREAM ins | post-fix ratio |
| --- | ---: | ---: | ---: | ---: |
| socket_recv_binary | 2.132B | 2.111B | 2.112B | 0.55 (faster) |
| tls_record | 1.475B | 1.483B | 1.484B | 0.49 (faster) |
| zlib_codec | 2.284B | 2.262B | 2.262B | 0.88 (faster) |
| etf_roundtrip | 8.892B | 11.269B | 11.270B | 4.12 |
| **timer_churn** | 3.771B | **80.088B** | **4.562B** | **3.29** (fixed) |
| **socket_recv_list** | 21.128B | 334.675B | **334.674B** | **44.47** (open) |
| binary_parse | 48.494B | 85.974B | 85.966B | 31.31 |
| counters_add | 46.279B | 54.656B | 54.657B | 18.43 |

## Regression 1: timer_churn -- FIXED

`timer_churn` (arm 200k timers, accumulate 200k timeout messages) exploded
from 3.771B to 80.088B DREAM instructions (ratio 2.73 -> 57.84). A flat profile
put **45.9%** of the workload in
`dreamvm_process::signal_queue::has_pending_observable_exit_over`.

Mechanism: the inbox's three exit predicates (`pending_fatal_exit`,
`has_pending_observable_exit`, `has_pending_trap_interrupt_exit`) run on the
per-receive readiness hot path, and each walks the whole arrival-ordered
`entries` deque through `signal_iter()`. That deque is message-dominated
(ADR-0022 co-residency), so a process with a large mailbox and no queued
signals -- a busy `receive` loop -- turns every readiness check into an
O(mailbox) scan, making the loop O(n^2).

Confirmed JIT-independent by an on/off A/B on the same tree: timer workload was
80.7B with the JIT and 83.3B without it, so this is interpreter-path cost, not
JIT thrash.

Fix (`crates/dreamvm-process/src/inbox.rs`): short-circuit the three predicates
on `signal_count == 0`. They only ever return `true` upon encountering an
`Exit`/`PortExit` in the iterator, so an empty signal set is always `false` --
the gate is provably equivalent and O(1). timer_churn dropped to 4.562B (ratio
3.29), back near the v0.7 level. Residual (a mailbox that is large *and* holds
a few non-exit signals still walks `entries`) is tracked in the backlog for a
signal-only secondary index.

## Regression 2: socket_recv_list -- OPEN

`socket_recv_list` (passive list-mode receive, 50 x ~1.2 MB, build the
charlist) regressed 21.128B -> 334.674B DREAM instructions (15.8x) and the
signal-gate did NOT touch it -- a distinct cause. A flat profile puts **29.5%**
in `dreamvm_gc::collector::evacuate_word` and 6.6% in
`dreamvm_term::arena_kernel::Region::bump`: the growing charlist is being
evacuated repeatedly by the collector. This sits on top of the known v0.7
"list socket delivery" residual (#66) but is much worse now; the likely v0.8
trigger is a GC-frequency or arena-accounting interaction (ADR-0028). Needs its
own investigation -- root-cause the repeated evacuation of the surviving
charlist. binary_parse (1.8x up) and the ring/gen_server compute-row rises are
adjacent open items.

## Quiet-box profiling follow-up

Re-profiled both open regressions on a genuinely quiet box (load 0.20, no other
builds) to characterize them before assigning fixes.

- **socket_recv_list**: confirmed GC-evacuation-bound -- `evacuate_word` 28.8%
  self, arena `Region::bump` 7%. The frame-pointer call graph does not expand
  into the optimized collector, so the exact caller chain is not yet pinned;
  root-causing the repeated evacuation of the growing charlist needs either a
  v0.7-tag A/B on this host (with erly checked out to its v0.7 commit -- old
  dreamvm + today's erly is a representation-drift chimera, so pin both) or a
  minor-GC-frequency trace. A real, distinct regression, not a quick fix.
  - **Scaling confirms O(n^2)** (no v0.7 build needed): holding COUNT=10 and
    doubling the per-packet charlist size, DREAM's workload instructions grow
    x1.94 -> x2.45 -> x3.10 per doubling (pure O(n) would hold at x2.0), and
    ins/byte climbs 1260 -> 2312. The rising multiplier is O(n^2) engaging once
    the charlist outgrows the young heap and is re-evacuated on every minor GC.
    Fix direction: stop re-evacuating the growing survivor -- tenure/promote it,
    build the charlist off-heap, or size the young heap so the build completes
    in fewer minor collections. The v0.8 regression is that more of the build
    now falls in the repeated-evacuation regime than at the v0.7 cut.
- **ring**: the cost is DIFFUSE, not a single hotspot --
  `run_one_with_same_process_continuation` 21.5%, interpreter `run_slot` 13.5%,
  the send/receive machinery (`op_send`, `consume_current_message`,
  `op_remove_message`, `ingest_by_local_key_and_check`), and term copying
  (`Term::clone` + `deep_copy_word` ~7%). DREAM's ring instructions rose ~31%
  since v0.7 (7.031B -> 9.188B) while OTP held flat, but there is no timer-style
  O(n^2) to excise -- the rise is spread across the process/message machinery
  and the message copy. This belongs to the process-row structural program
  ([`process-row-endstate.md`](../../design/process-row-endstate.md)) and the
  term-copy/arena work, not a point fix. Do not chase a single ring symbol;
  measure the structural round trip.
