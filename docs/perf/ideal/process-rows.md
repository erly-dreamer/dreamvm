# Process rows: ring / gen_server -- the scheduler seam vs the ideal

Snapshot 2026-07-09. The process rows are where the real room is: focused
ring and gen_server remain the true FAIL rows (1.8-2.7x and 5.6-8.8x
depending on sizing), and scheduler `run_one` holds 15-21% of EVERY hot
profile including pure-compute tailchain. The recursion rows are near
parity (see `recursion-rows.md`); this seam is the v0.7 perf program's
center of gravity now.

## The cost model, DREAM today vs OTP

One message hop in ring today (see the retained process-row experiments and
negative-probe run records under `docs/perf/`):

1. receiver executes `wait` -> scheduler parks it (status flip, task map)
2. sender `!` -> op_send -> try_deliver_local_pid_user_fast (table
   lookup) -> append message CLONE into mailbox Vec -> stash pid in
   ctx.wakeups
3. slot ends -> scheduler drains wakeups: RE-lookup process, check
   wake_eligible, flip status, sync task priority, pool.wake (queue
   dedup) -> enqueue
4. next slot: run_one -> pool.get_task_mut (HashMap), context setup,
   VM-global registries (now hoisted), GC rootset (now skipped when
   young empty), enter interpreter, op_loop_rec: table lookup + peek
   CLONE, op_remove_message: up to 4 more lookups (alias trace, token,
   timer cancel)

OTP's equivalent (`msg_instrs.tab`, `erl_message.c`,
`beam_jit_common.cpp::beam_jit_remove_message`):

1. receiver waits: save i, copy out live x-regs -- the stack stays put
2. sender links the message into the receiver's queue (terms copied
   ONCE, into the receiver's heap/fragment), notifies scheduling with
   the process pointer in hand
3. receive runs entirely off c_p: peek = pointer deref, remove_message =
   unlink + timer cancel off c_p, no table re-entry anywhere

The structural difference is ONE fact: OTP holds a stable process
pointer for the whole slot; DREAM re-derives the process through table
lookups in every hot op because table operations can rehash and move
Process values mid-slot. Everything else (wake hints, message copy
count, yield state clones) hangs off that.

## Ideal sequences (what the hop should cost)

- send, resident receiver, no trace: 1 table access to pin the receiver
  delivery seat, 1 term copy (into receiver-owned storage), 1 wake hint
  carrying the already-resolved seat -- no second lookup at drain time.
- loop_rec, message present: 0 table lookups (current-process handle),
  peek without clone (the X0 exposure can borrow; the clone belongs to
  remove_message only if the term escapes).
- remove_message: 1 consolidated current-process access doing unlink +
  token consume + timer cancel in one borrow.
- wait: save ip + status flip through the SAME current-process handle;
  park without re-lookup.
- slot entry (run_one): no HashMap for the common continue-same-process
  case; the scheduler already knows which process it just ran.

## The committed design direction

The 2026-07-09 handoff (Recommendation 2 + 3) already specifies it; the
negative-probe doc independently concludes it; this study adopts it as
the plan of record:

1. CurrentProcessSlot in ProcessBifCtx: stable current identity
   (pid + LocalPidKey) + narrow with_current_process helpers; NO raw
   pointers/borrows stored across ops (table can move Processes; the
   safe-Rust c_p analog is identity + short table-mediated borrows).
   Route op_send / op_loop_rec / op_loop_rec_end / op_remove_message /
   op_wait / op_wait_timeout through it. Behavior-neutral substrate
   first; measured as neutral-or-better before the next layer.
2. Classified local wake hints: resident local USER delivery returns
   delivered/normal-wake/preflipped-ready; the drain syncs priority and
   enqueues without repeating eligibility lookups. The
   invariants-to-prove list from the handoff carries over verbatim
   (trap waits, receive-after, seq-trace, cross-scheduler staging,
   priority messages).
3. Message copy discipline: mailbox append currently clones the term
   into the mailbox Vec (op_send mem_replace already dropped sender-side
   clones 3->1). The remaining ideal-gap: loop_rec peek clone. Attack
   AFTER 1-2 land (the receive-candidate-ownership probe failed as an
   isolated change; with a current-process handle the borrow shape
   changes).
4. Same-process fast continuation: when the next runnable task is the
   process that just yielded (ping-pong's steady state), bypass the
   park/enqueue/dequeue cycle where fairness rules allow (OTP does the
   equivalent via its run-queue + c_p continuation). Measure against
   gen_server's run_one row.

Isolated re-runs of the rejected probes (candidate ownership, borrowed
send, ambient split, alias local proof) are out; the lesson stands that
only the coherent context join moves these rows.

R2 shape note (read before implementing): a same-process continuation
ALREADY exists -- `can_continue_same_process_after_yield`
(`crates/dreamvm-sched/src/run_loop/mod.rs`) -- but it fires only when
scheduler_count == 1 AND the world is empty (no timers, ports, dist,
pending wakeups, hosts, traces). Two follow-ups fall out:

- R2a (compute yields, mutual/fib/tailchain): relax the gates to
  per-worker facts (this worker's queue empty, no higher-priority
  wake staged) instead of the global single-scheduler test, so the
  default multi-scheduler config gets the fast resume too.
- R2b (message rows, ring/gen_server): the ping-pong shape never
  benefits from SAME-process continuation (A waits, B runs). The
  ideal is direct SWITCH-to-receiver on Wait: when the slot ends with
  exactly one staged wakeup and this worker's queue is empty, run the
  woken process next without the park/enqueue/dequeue round trip.
  Priority, fairness burst caps, and the staged-signal drain order
  carry over from the existing continuation gate.

## Heavy-workload sampling (beyond the microbench rows)

The status rows optimize for themselves; the bar the user cares about is
the larger BEAM picture. Add periodic macro samples to the program (not
to the status gate): `mix compile` of a real dep tree (plug_bandit
fixture), the dream_elixir_concurrency_diff battery, a mnesia
transaction batch, and `just acceptance` wall time. Record in
`docs/perf/runs/` alongside focused counters when a seam change lands,
so a process-row win shows up (or fails to) on real code, not just on
ring.
