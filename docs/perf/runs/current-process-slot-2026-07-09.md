# CurrentProcessSlot substrate, 2026-07-09

## Question

Can a stable current-process identity in `ProcessBifCtx` -- the safe-Rust
analog of OTP's `c_p` -- replace the repeated `ProcessTable` re-entry the
process rows (`ring`, `gen_server`) pay in every hot receive/send op, as a
behavior-neutral substrate for the follow-up wake-classification and
process-op-JIT lanes?

This tests the stable current-process-slot recommendation retained in the
process-row studies. The bar is behavior-neutral with counters
neutral-or-better; a direct win is a bonus, a
regression >1% on either focused row is a stop-and-investigate. Wake
classification / preflip (Recommendation 3) is explicitly a follow-up lane and
is NOT in this change.

## Design as built

`CurrentProcessSlot<'a> { pid: &'a Pid, key: LocalPidKey }`, carried by
`ProcessBifCtx` as `Option<CurrentProcessSlot<'a>>` (replacing the flat
`current_pid_key: Option<LocalPidKey>`). The scheduler installs it once per
slot in `run_loop/mod.rs` from the already-computed `erl_pid` + local key.

Two deliberate refinements over the spec's `{ pid: ErlPid, key:
Option<LocalPidKey> }`, both to hold the neutral-or-better bar:

- **pid is a per-slot borrow**, not an owned clone. The scheduler owns the
  running pid for the slot; storing an owned `ErlPid` cost an Atom-`Arc` bump
  on *every* slot (including pure-compute slots that never touch send/receive)
  -- measured +0.44% instructions on `ring`. The borrow removes that; the rare
  consumers that need an owned pid (`process_jit_current_pid`, `op_send`'s
  sender identity) clone on demand. The borrow also enforces that the identity
  cannot outlive the slot -- which is correct, since the process can migrate or
  exit.
- **key is non-optional.** A process running a scheduler slot is always local,
  so its key is always derivable; the "no current process" case is the *outer*
  `Option<CurrentProcessSlot>` being `None` (test / constructed contexts). This
  keeps the hot current-process lookups at ONE branch (present vs absent),
  matching the pre-slot `Option<LocalPidKey>` cost rather than nesting a second
  `Option` branch (which measured a residual +0.32% on `ring`).

Narrow helpers on `ProcessBifCtx`: `current_pid`, `with_current_process` /
`with_current_process_ref` (closure over a single keyed borrow),
`ingest_current`, plus the low-level `current_process_or` / `_mut_or` now
reading the slot. No `&mut Process` / `Inbox` / `NonNull` / raw pointer is
cached; every access re-borrows the `Process` from the table by key.

Routed ops:

- `op_send`: sender identity via `ctx.current_pid(...)` (delivery unchanged in
  `try_deliver_local_pid_user_fast` / `deliver_send`).
- `op_loop_rec`: drain signals, then peek via `with_current_process_ref`.
- `op_loop_rec_end`: `advance_save` via `with_current_process`.
- `op_remove_message`: token consume AND receive-timer disarm folded into ONE
  keyed borrow. The timer split is new: `Process::take_armed_receive_timer`
  clears the `receive_timeout_*` bookkeeping and yields the wheel ref; the
  interp cancels the wheel entry via `ProcessTable::cancel_receive_timer_ref`
  after the borrow. `cancel_receive_timer[_by_local_key]` are reimplemented in
  terms of the two (DRY, behavior-identical).
- `op_wait_timeout`: keyed peek via `with_current_process_ref`, replacing the
  last remaining full-pid `ctx.table.get_mut` (which re-hashed the node atom).
- `op_wait`: already drains through `drain_signals`, which now uses the slot.
- process-JIT shims (`process_jit_*`): route through the same helpers;
  `process_jit_current_pid` reads the cached slot pid (was a table lookup);
  `process_jit_remove_message` uses the same consolidated timer split.

Deviation from the spec's 5-helper list: `cancel_current_receive_timer` is NOT
provided as a standalone helper. Its only would-be callers (interp + JIT
`remove_message`) both consolidate the timer disarm into the `with_current_process`
token-consume borrow -- exactly the brief's "ONE consolidated current-process
access". A standalone helper would either duplicate that or sit unused (dead
under the default non-jit clippy gate, since its only caller would be
jit-gated).

## Invariants argued

- **No stored process/inbox borrow.** Only the identity (pid ref + key) is
  cached; the table is free to rehash/move `Process` values between ops. Every
  observation re-borrows by key within a single statement.
- **Signals drained before every receive observation.** `op_loop_rec` /
  `op_wait` / `op_wait_timeout` still call `drain_signals` (now slot-keyed via
  `ingest_current` + inline keyed `get_mut`) before peeking. Unchanged order.
- **Save-pointer semantics.** `LoopRec` peek, `LoopRecEnd` `advance_save`,
  `RemoveMessage` `consume_current_msg_token` all act at the save pointer
  exactly as before; only the lookup path changed.
- **Exact-token RemoveMessage consumption.** The three-state
  `Undefined`/`Nil`/`Token` branch and `consume_current_msg_token` at the save
  index are byte-identical; the consolidation only moves the timer-take into the
  same borrow.
- **Timer disarm behavior-neutral.** `take_armed_receive_timer` clears the same
  four fields the old `cancel_receive_timer_by_local_key` cleared and yields the
  same wheel ref; the wheel `cancel` still runs (after the seq-trace emit, which
  reads none of those fields). Pinned by
  `process::tests::take_armed_receive_timer_clears_bookkeeping_and_yields_ref`.
- **Seq-trace / receive-trace ordering unchanged.** Token capture-then-install,
  RECEIVE-event emission with as-arrived fields, and SEND-event emission all sit
  where they were.
- **WaitTimeout no-rearm.** The `already_armed` guard (`receive_timer.is_some()`
  via `current_process_or`) and the infinity/zero/positive classification are
  untouched.

Invariants I am LEAST sure about (flagged for adversarial re-check at
integration):

1. **`take_armed_receive_timer` reordering.** The timer bookkeeping is now
   cleared INSIDE the `with_current_process` closure (before the seq-trace
   RECEIVE emit) rather than after it. I argue this is unobservable because the
   seq-trace emit reads only the token + `x_regs[0]` + the tracer's mailbox,
   never this process's `receive_timeout_*` fields. If any path DID read those
   fields between token-consume and timer-cancel, this would differ. I could not
   find one, but this is the subtlest change.
2. **`key` non-optional + `.expect()` in the scheduler.** Rests on "a scheduled
   process is always local." True by construction (a scheduler only runs
   processes in its own local table), but it is now a panic site if that
   invariant is ever violated. Fail-fast per resilience.md, but worth a second
   look.
3. **`process_jit_current_pid` no longer confirms table residence.** It returns
   the cached slot pid without a lookup. Safe because the running process is
   resident in its own slot AND `process_jit_context_admitted` (called right
   after in every process-JIT shim) re-borrows by key and returns `false` if
   absent -> falls back to the interpreter. But the identity function itself no
   longer proves residence.

## Counter tables

`unsafe-jit` release build. `perf stat -e cycles:u,instructions:u`. Box was
loaded (other lanes building; `uptime` load 3.5-5.6 during the runs), so cycles
are noisy -- instructions is the load-robust signal; cycles reported as an
interleaved B/A average.

### ring:run/2 1000 50000

| metric | baseline | after | delta |
| --- | ---: | ---: | ---: |
| instructions:u (r=3 avg) | 673.24M | 674.09M | +0.13% |
| cycles:u (interleaved r=4 avg) | 254.8M | 251.8M | -1.2% (after faster) |

Instruction counts were run-to-run stable to ~0.01%, so +0.13% is real but
tiny (the residual `op_send` `current_pid` match + closure indirection, net of
the `remove_message` lookup saved and the `wait_timeout` node-atom hash
removed). Cycles favor `after` on average across 4 interleaved rounds (per-round
spread ~+/-3% from load).

### ping_pong_bench:run/1 100000

| metric | baseline | after | delta |
| --- | ---: | ---: | ---: |
| instructions:u (r=2 avg) | 10095.8M | 10098.5M | +0.03% |
| cycles:u (interleaved r=3 avg) | 3521.6M | 3488.2M | -0.95% (after faster) |

Correctness: both binaries produce identical output (`ring` -> 50, `ping_pong`
-> 100000).

## Verdict

KEEP. Behavior-neutral substrate: instructions neutral (+0.13% / +0.03%, well
under the 1% stop threshold and cycle-free -- branch-predicted), cycles
neutral-to-slightly-better on both rows (the `remove_message` lookup
consolidation + keyed `wait_timeout` showing through the load noise). The
substrate -- a stable `c_p`-shaped identity with `with_current_process` as the
single keyed-borrow primitive -- is the required base for the wake-classification
and process-op-JIT follow-ups, which is where the process-row wins actually
land.

Full correctness suite green: `dreamvm-interp` lib 469 + integration targets,
`dreamvm-process` lib 230 (incl. the new timer-split test), `dreamvm-sched` 619,
`dreamvm` gen_server 5 + supervisor 11 (all `--features unsafe-jit` where the
crate's default-feature build pulls the JIT dev-dep). `just gate` green.

## Note (unrelated pre-existing breakage)

`cargo test -p dreamvm --lib ...` without `--features unsafe-jit` fails to
compile the `dreamvm-jit-cranelift` dev-dependency: `emit_typed_cont_push`
(compiler.rs:1665, ungated) uses `JIT_CONT_STACK_SLOTS`
(compiler.rs:~11955, `#[cfg(feature = "unsafe-jit")]`-gated). Confirmed
identical at the branch base via `git show HEAD` -- a sibling JIT lane's
cfg-gating gap, not touched by this change. `cargo check --workspace` (default
features) passes because whole-workspace feature unification turns on
`unsafe-jit`, so `just gate` is unaffected; only the package-scoped `-p dreamvm`
default-feature build trips it.
