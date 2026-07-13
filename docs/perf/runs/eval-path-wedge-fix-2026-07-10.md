# Eval-path socket stream wedge -- root cause + fix (task #48), 2026-07-10

> **CORRECTION (2026-07-10, lane FP -- `trap-slot-unification-2026-07-11.md`).**
> The mechanism narrative below over-claims: a direct probe of the pinned
> tokio (1.52.3) shows a `JoinHandle` first-polled mid-flight with a noop
> waker and re-polled after completion DOES return `Ready` (`can_read_output`
> checks the COMPLETE bit before the `will_wake` short-circuit), so the
> "latches Pending forever" theory does not reproduce, and every scheduler
> park path is bounded. What made THIS fix work is the part that was true:
> completions fired **no wake** (and the store-before-wake slot added one),
> so a parked scheduler re-polls in one loop trip instead of waiting out a
> park backstop -- plus the boot-driver interaction the wedge exposed. The
> FIX and its 38/38 both-front-door validation stand unchanged; the
> "wedges forever via a latched JoinHandle" mechanism language is retired.
> File/pg were never a hang -- a promptness gap only (up to ~10ms/~1ms).

Lane EV. The `socket-bulk-levers-2026-07-10.md` HIGH finding: a sustained
one-directional stream through the `dreamvm erl -noshell -eval` / `-run` / `-s`
boot-eval front door wedges past ~60-80 frames ("run queue drained while boot
driver still alive"), while the SAME workload streams cleanly via `dream
escript`. Frame-COUNT dependent, not bytes (20 MiB in 50 frames flows; 80 x
50 KiB wedges). Lane G's task-#32 fix cured the per-op poll tax but not this.

## TL;DR -- it was NOT the boot pump

The finder's hypothesis (the boot driver's idle/drain model starves a deep
pipeline) was wrong, and the escript-vs-eval asymmetry is a red herring: BOTH
front doors run the same `BootExecutor::drive_until_exit` boot pump on the
non-distributed path, and escript passes only by a **timing accident**.

The real bug is one layer down and shared by ALL three front doors (eval,
escript, daemon serve loop): **`trap_io` handed the scheduler a tokio
`JoinHandle` wrapped in a trap future, and `resume_completed_traps` polls every
`pending_trap` future once per slot with a `noop` waker. A `JoinHandle` first
polled while its task is still running latches `Poll::Pending` FOREVER -- it
never re-reports completion even after `is_finished()` is `true`.**

## Diagnosis (empirical, `EV_DEBUG` instrumentation)

Reproduced with the perf rig's `subsys_socket:run/5` via `dreamvm erl +S1
-noshell -eval` (wedges at 80 x 64 B in 31 s = the 30 s `RETRY_SLEEP_BUDGET`)
vs `dreamvm escript` (600 x 64 B in 2 s). Controlling for scheduler count killed
the "+S1 vs +S N" and "erl_eval vs Apply" theories: escript passes at BOTH
`+S1` and `+S32`; `-s` (Apply) and `-eval` (erl_eval) BOTH wedge. The ONLY
axis that mattered was the front door itself -- escript runs the body in a
process spawned by `escript:start`, the eval/`-s` paths run it inline on the
boot driver.

Env-gated `eprintln` traced the trap lifecycle at the wedge:

1. `resume_completed_traps` DOES poll the two stuck processes (server `recv`,
   client `send`) every slot -- 11k+ times each. Not a lost-publication bug.
2. Their `pending_trap` futures return `Poll::Pending` on every one of those
   polls.
3. Yet the underlying tokio tasks ALL completed: 130 spawned, 130 `fut.await`
   done, 130 `wake.wake()` done. No task is still running.
4. Polling the `JoinHandle` directly at the wedge: **22 448 `Poll::Pending`
   with `jh.is_finished() == true`.** The task is finished; the handle refuses
   to report it.

The 128 traps that worked were first-polled AFTER their task finished
(`is_finished()` true on the first poll -> `Ready` immediately). The 2 that
wedged were first-polled mid-flight (`is_finished()` false), registered the
noop waker, and then -- because the noop waker is never woken and a re-poll
with the same `will_wake`-identical `noop_waker_ref()` does not force a
re-read -- latched `Pending` forever. A sustained one-directional stream
reliably loses that race after a few dozen frames (the send side backpressures,
so one `recv` and one `send` land mid-flight at the same drain). escript dodges
it because `escript:start`'s extra process layer keeps the run queue busier, so
the poll almost always lands after completion; it is luck, not correctness.

The `trap_io` doc's "the handle is already-ready by the time the scheduler
polls it (Q1 resolution)" assumption is simply false under load.

## Fix (`dreamvm-bif-inet/src/trap.rs`, shared by inet + ssl)

Make trap completion EXPLICIT instead of leaning on `JoinHandle` poll
semantics. The spawned task stores its result in a shared
`Arc<Mutex<Option<Term>>>` slot BEFORE firing the socket-delivery wake; the
trap future is a `poll_fn` that resolves `Poll::Ready` off the slot (`Some`) or
`Poll::Pending` (`None`). Because the store happens-before the wake (same
`Mutex`), any scheduler re-polling on that wake observes the result -- no
dependence on tokio waking a noop waker. A finished `JoinHandle` with an empty
slot (task panicked / aborted) still surfaces `{error, closed}`, matching the
old `JoinError` arm.

This fixes the socket seam for ALL three front doors at once (eval/`-s`/`-run`,
escript, and the daemon serve loop -- which shares `resume_completed_traps` and
had the same latent race). No boot-pump / execution-model restructuring was
needed: the finder's proposed "run eval user code under the serve loop"
unification would NOT have fixed this (the serve loop polls with the same noop
waker), so it is not pursued here.

## Failing-test-first

`crates/dreamvm-cli/tests/eval_path_stream_wedge_diff.rs` --
`dream_eval_path_stream_matches_otp_both_front_doors`. Streams 500 x 64 B
`{packet,4}` through BOTH the `-eval` boot-eval path AND `dreamvm escript`,
differential against OTP 29.0.1, wall-clock guarded. Committed RED: the `-eval`
leg returns `NORESULT` (`{ok, 322895211}` expected -- the boot driver burned
its 30 s budget) while the escript leg passed. GREEN after the fix (1.24 s vs
32.7 s). `#[ignore]` (OTP-oracle subprocess + timing); `+S1` bounds the
pre-fix wedge to the 30 s budget rather than the 600 s multi-scheduler one.

## Both-front-door matrix (DREAM eval + escript vs OTP 29.0.1, crc32)

38/38 rows agree with OTP, all at Count=2000 (well past the ~60-frame wedge):

- `-eval`: `+S{1,2,4,8}` x `{packet,2|4}` x `{passive,active}` x
  `{binary,list}` = 32 cells.
- `-eval` large frames: 100 KiB x 200, 256 KiB x 100; high count 512 B x 3000.
- `escript` regression: passive/active, binary/list, `+S1`/`+S8`.

Per-workload (both front doors, `+S1` and `+S32`): passive/active,
binary/list, `{packet,2|4}`, 64 B..50 KiB frames -- all fold OTP's crc. The
80 x 50 KiB case from the SOCK doc (`{passive,binary,80,4000000,3923376195}`)
matches OTP.

## Rig frame-count ceiling -- LIFTED

`socket-bulk-levers-2026-07-10.md` capped `scripts/perf-subsystems.sh` socket
rows at `COUNT <= 50` to route around this wedge. Verified the cap is now
unnecessary: the rig's exact eval shape at **500 x 400 KiB = 200 MiB** (10x the
old 20 MiB cap) completes -- `socket_recv_binary` in ~1 s, `socket_recv_list`
in ~11 s -- crc-matching OTP. The `COUNT <= 50` cap and its NETWORKING SIZING
note can be lifted in a follow-up perf-measurement pass (left to a perf lane;
this lane does not re-tune the rig).

## Validation

- `just gate` green (fmt / clippy / check-layers / fixture-provenance /
  trace-oracle).
- `dreamvm-bif-inet`: 289/289. `dreamvm-sched`: 626/626 (1 skipped) -- the R2 /
  receive-after / timer fairness fixtures and lane G's `park_for_io` seam tests
  included.
- `dreamvm` socket/TLS/file-trap liveness: `tls_acceptor_failed_handshake_
  liveness` (ssl `trap_io` path), `tcp_active_idle_park_liveness`,
  `tcp_active_with_trap_waiting`, `tcp_active_wait_infinity_probe`,
  `tcp_client_active_probe`, `ranch_acceptor_model_echo`,
  `top_level_trapping_tail_call` + `spawned_fun_trapping_tail_call` (file
  traps) -- all pass.
- `dreamvm-cli` differentials: `gentcp_deadlock_diff`,
  `eval_path_stream_wedge_diff`, `dream_erl_smoke` (8), `dream_erl_eval_diff`
  (2), `dream_escript_run` (16), `dream_eval_multi_scheduler_stdout_drain`
  (3), `dream_socket_nowait_diff`, `dream_inet_packet_framing_getstat_diff`
  (2) -- all pass.
- `cargo test --workspace --no-run`: compiles.

## Leads (NOT taken)

1. **The SAME latent bug lives in the file and pg trap producers.**
   `dreamvm-bif-file/src/trap.rs` (`trap_io_cancellable`, used by
   `sync`/`datasync`/`pread`/`pwrite`/...), `sendfile.rs`, `copy.rs`, and
   `dreamvm-bif-pg/src/dispatch.rs` all wrap `join_handle.await` the same way
   and would strand the same way IF first-polled mid-flight. They trigger
   rarely because those ops are `spawn_blocking` and finish in microseconds
   (the wake -> re-poll almost always lands after completion), but a slow
   filesystem / slow pg query could hit it. The same result-slot pattern should
   be applied there -- ideally by lifting `trap_io`'s slot form into a shared
   helper (`dreamvm-resources`?) both socket and file/pg producers call, rather
   than four copies of the wrapper. Out of this socket lane's scope; a
   correctness follow-up.
2. The `#44` passive fast path (buffered-frame synchronous return) already
   bypasses the trap entirely, so it never hit this bug -- another reason the
   fix is low-risk (it only touches the trap path, which the fast path skips).
