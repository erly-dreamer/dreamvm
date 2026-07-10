# Classified wake hints + receive-op message-copy discipline, 2026-07-10

Lane W. Two levers on the `$gen_call` / token-hop residual named in the
scheduler-seam program (`docs/process/backlog.md`), landed as two commits:

1. **Classified wake hints** -- preflip a parked receiver at delivery time so
   the slot-end wake drain enqueues it without re-entering the process table.
2. **Message-copy discipline** -- the CurrentProcessSlot borrow shape removes
   the per-op caller-pid clone from the hot receive ops.

## Method

Focused counters, `perf stat -e instructions:u,cycles:u`, release build
(`cargo build --release -p dreamvm-cli`, `unsafe-jit` + `unsafe-arena`
defaults) at `$HOME/dream-slot-1-disk/release/dreamvm run <fixture> <mfa>
<args>`. Base `4697e3e1` (slot-1 = main). The box was loaded (sibling lanes
building), so `instructions:u` is the load-robust signal (run-to-run spread
< 0.02% on ring/mutual; ~0.24% on gen_server, which boots the OTP stack);
cycles are noisy and reported only as corroboration. Median of 3. Row sizes
from `scripts/perf-throughput.sh`. Correctness verified each build: ring -> 50,
gen_server -> 10000, mutual -> 2178309.

Rows: `ring 1000 50000` (token hop, `!`-operator sends, immediate-free tuple
messages), `gen_server 10000` (`$gen_call` ping-pong via `erlang:send/3`),
`mutual mf(32)` (compute control -- never sends or receives).

## Results (instructions:u, median of 3)

| row              | base 4697e3e1 | L1 wake-hints | L2 +borrow | total   |
| ---------------- | ------------: | ------------: | ---------: | ------: |
| ring 1000x50000  |    635.96M    |    631.33M    |   629.32M  | -1.04%  |
| gen_server 10000 |   1113.46M    |   1113.33M    |  1112.56M  | ~neutral|
| mutual mf(32)    |    423.08M    |    423.11M    |   423.13M  | neutral |

- **ring -1.04%** is the real win: it hits both levers. L1 saves the drain's
  `ProcessTable::get_mut` (2.58% of the row in the fp profile) + the second
  `sync_task_priority` pool lookup per hop; L2 drops the node-atom `Arc<str>`
  refcount churn from op_loop_rec + op_remove_message + op_wait per hop.
- **gen_server ~neutral**: its request send is `erlang:send/3` (a BIF ->
  `deliver_send` -> `pending_wakeups`, a DIFFERENT drain than `op_send`'s
  `ctx.wakeups`), so L1's `op_send` preflip never fires on it; and its hot
  receive runs through the JIT helpers, which L2's interpreter-op borrow does
  not touch. The `op_wait_timeout` borrow (the `gen_server:call` receive-after
  park) nudges it a hair, but inside the row's own run-to-run band. The hop is
  machinery-dominated (~55K instructions: `$gen_call` build, monitor lifecycle,
  ref handling, dispatch, reply) -- the saved scheduler round-trip is a rounding
  error against that, exactly as R2c predicted.
- **mutual neutral** confirms neither lever touches a compute path.

## Lever 1: classified wake hints (commit "classified wake hints")

`try_deliver_local_pid_user_fast` now returns a `FastSend` enum. A receiver
parked in a plain `receive` (`Waiting`) is flipped to `Runnable` UNDER the
delivery borrow with its scheduler priority read out (`DeliveredPreflipped`);
the drain enqueues it via `Pool::wake_preflipped` (one `tasks` probe: set
priority + enqueue), with zero `ProcessTable` re-entry. Every other status
takes the unchanged plain path where the drain's `wake_eligible` check stays
authoritative.

Wakes ride a single ordered `Vec<Wake>` carrying an optional preflip hint, so
drain order is byte-identical to the prior `Vec<Pid>` -- a slot mixing
preflipped and plain wakes drains them in exact push order (no reorder, no
second-channel interleave hazard). This is the safe-Rust analog of OTP linking
the message into the receiver's queue and notifying scheduling with the process
pointer in hand (`erl_message.c`), and is strictly more OTP-faithful: the
receiver becomes `Runnable` at send time, not at slot end.

### Risk list -- proof status

| risk | how proven |
| --- | --- |
| a preflipped `Runnable` must be enqueued before any invariant assuming runnable==queued | the wedge sentinel (`check_wedge_invariant`, debug-only) runs at slot ENTRY, AFTER the previous slot's wake drain enqueues the preflipped receiver -- it never observes the transient. Proven by `wedge_sentinel_detects_and_recovers` + `inbound_dist_send_wakes_parked_process_without_wedge` staying green, and by `without_continuation_receiver_runs_on_the_next_drive` (the preflipped receiver IS dequeued on a later drive). |
| trap waits wake only on mailbox-eligible messages | only `status == Waiting` preflips; `TrapWaiting` (even mailbox-trap) takes the plain path where the drain owns eligibility. Proven by the async_bif_trap / pending_trap_resume fixtures + `process_info_on_trap_parked_target_does_not_wedge`. |
| receive-after timing unchanged | the preflip touches only `status`, never the timer wheel; remove_message still disarms. Proven by `receive_after_fires_on_time_under_a_hot_co_resident_loop`. |
| seq-trace / trace sends stay on the full path | the fast lane bails when the sender holds a seq-trace token or `trace_flags != 0`; traced sends go through `deliver_send` + a plain wake. Proven by `selective_receive_installs_matched_message_seq_trace_token` + the ln_events trace oracle. |
| cross-scheduler + inbox-directory paths stage/ingest before wake (ADR 0022 pt4) | the fast lane bails on `cross_sched.is_some() || inbox_directory.is_some()`; preflip only fires resident + same-scheduler. Proven by `cross_sched_bare_receive_wakeup` + `drain_ingests_a_producer_staged_signal_before_the_receive_parks`. |
| priority messages affect mailbox order, not scheduler priority | the fast lane is a plain user send (`from_user_send(None)`), never a priority-alias send; the priority it reads is `proc.flags.priority` (scheduler prio), same field the old drain read. Proven by `eep76_priority_msg::cross_process_priority_delivery_matches_otp` + the priority-exit/link ordering tests. |

Temporary counters: I proved the classification by deterministic tests rather
than runtime counters (release-perturbation-free and durable):
`local_pid_user_fast_preflips_a_waiting_receiver` (delivery returns
`DeliveredPreflipped` for a `Waiting` target, flips it `Runnable`, priority read
out); the R2b `switch_to_receiver_runs_woken_process_inline` test drives an
`Instruction::Send` to a parked receiver END-TO-END through the preflip +
`wake_preflipped` + R2b inline run; `without_continuation_receiver_runs_on_the_next_drive`
proves the preflipped receiver is enqueued by the drain (the "duplicate wake /
wake skip" invariant -- `in_queue` dedups, and a second same-slot send to the
now-`Runnable` receiver classifies as a plain wake the drain skips).

### R2b composition

The preflip feeds `woken_count` identically (both drain arms increment it) and
enqueues the receiver via `wake_preflipped` exactly as the plain arm did, so
`runnable_count() == 1` still holds and R2b's `dequeue` pulls the receiver.
`switch_to_receiver_*`, `far_future_timer_allows_full_burst`,
`due_timer_bounds_compute_to_one_slot_per_drive`, and the continuation fixtures
are all green.

## Lever 2: receive-op message-copy discipline (commit "borrow the caller pid")

The hot receive ops each re-cloned the running pid up front
(`self.process.pid.inner().clone()`) purely to hand a `&ErlPid` fallback to
`drain_signals` / `with_current_process*` -- a node-atom `Arc<str>` refcount
bump + drop per op, pure churn since the CurrentProcessSlot already carries the
identity. `self.process` and `self.proc_ctx` are disjoint Dispatcher fields, so
a shared borrow of the running process coexists with the `&mut` on the ctx.
Passed `self.process.pid.inner()` directly across op_loop_rec, op_loop_rec_end,
op_remove_message, op_wait, op_wait_timeout. Behaviour-identical (same pid,
same `&ErlPid` callees); only the Arc traffic drops.

The message PEEK clone itself stays: selective receive needs the message live
in BOTH the mailbox and X0, so a second owner (an Rc bump for a boxed message)
is required. The isolated receive-candidate-ownership probe that tried to move
the candidate out and restore on match-fail is a recorded negative -- confirmed
not re-attacked here.

Behaviour-neutral: the interp receive-path suite (selective /
nested-saveptr / ref-reply / receive-after / signal-kill-at-loop_rec) is green,
and `interp_oracle_passes` (the differential oracle) is green.

## Validation

`just gate` green. `cargo test --workspace --no-run --features unsafe-jit`
compiles. Full lib suites on the touched crates: dreamvm-process +
dreamvm-sched 863 passed / 3 skipped; dreamvm-interp 606 passed / 0 skipped
(incl. the differential oracle). dreamvm gen_server / supervisor / liveview /
recursion_fairness / reduction_accounting 20 passed. eep76 priority (3) +
seq-trace + wedge + cross_sched + receive-after + R2b fixtures green.

No new `.beam` fixtures were needed -- ring / gen_server / mutual are committed
fixtures, and the risk-list behaviours are all covered by existing differential
fixtures (eep76 priority ordering, ln_events seq-trace, the cross_sched battery)
plus the new in-crate `local_pid_user_fast_preflips_a_waiting_receiver`.

## Leads observed (NOT taken -- beyond the brief)

1. **gen_server's request send never reaches the classified-wake lane.**
   `erlang:send/3` -> `deliver_send` -> `deliver_to_local_pid_routed` pushes
   onto `ProcessTable::pending_wakeups` (a `Vec<ErlPid>` table field drained by
   `drain_table_signal_wakeups`), NOT `op_send`'s `ctx.wakeups`. Extending the
   preflip there would help gen_server's request leg, but that drain is shared
   with timers / signals / monitors / exit-cascade / TrapWaiting and does extra
   per-wake work (`resume_after_timeout`, exit cascade); a preflip there needs
   `pending_wakeups` retyped to carry the hint and only the plain-user-send
   producer classified. Higher-risk, and the gen_server hop is machinery-bound
   anyway (see the ~55K residual) -- so the payoff is small.

2. **The JIT receive helpers still clone the pid.** `process_jit_remove_message`
   / `process_jit_wait` call `process_jit_current_pid`, which clones the slot
   pid. Its pid lives INSIDE ctx (not in a disjoint `self.process`), so the
   borrow-shape trick does not apply -- reaching the gen_server JIT receive path
   needs a borrow-returning current-pid or threading the ProcessImpl into the
   helpers. This is the JIT-side twin of lever 2.

3. **Term copy/alloc/free dominates the ring row.** The fp profile shows
   `deep_copy_word` 2.18% + `Rc::drop_slow` 2.08% + `malloc` 1.47% +
   `Term::clone/drop` ~5% -- ~10% of ring is cross-process message copy +
   boxed-term alloc/free (OTP-faithful copy semantics, but the allocator churn
   is the cost). This is a bigger fish than the scheduler seam and belongs to
   the alloc/type-specialization track, not the wake path.

## Verdict

Both levers KEEP: ring -1.04% is above the ~0.02% noise floor and structurally
correct (moves the token-hop toward the OTP `c_p` ideal, more OTP-faithful wake
timing, fewer per-op allocations). gen_server is neutral -- its residual lives
on the BIF-send + JIT-receive paths this lane deliberately did not touch, and in
the `$gen_call` machinery itself.
