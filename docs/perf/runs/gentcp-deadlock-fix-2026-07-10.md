# gen_tcp sustained-load "deadlock" -- root cause + fix (task #32), 2026-07-10

Lane G. The subsystem-baselines run doc's networking **Parity finding #1**
("gen_tcp receiver stalls under sustained one-directional load ... stalls at the
52nd packet, reproducibly") was NOT a deadlock, NOT in the socket layer, and NOT
a single fixed count. It is TWO distinct bugs, both fixed here.

## TL;DR

1. **The stall (passive + explicit-active): a ~10ms per-op latency tax.** Every
   `gen_tcp` trap op (`send`/`recv`/`accept`/`connect`) issued from an escript
   `main/1` or `dreamvm erl -noshell -eval/-run/-s` paid one bounded idle-poll
   interval (~10ms) instead of waking on the trap-completion notify. Under a
   sustained one-directional stream this compounds into a multi-second stall that
   reads as a deadlock. **Measured: send 10082us / recv 10092us median (ALL ops
   > 5ms) -> 35us / 64us after (OTP: ~2-4us).** Fix in `dreamvm-sched`.

2. **The active-mode hang (accept-inherited active): a hard non-delivery.** A
   socket `gen_tcp:accept`ed from a `{active, true}` listener never armed its
   active-mode reader, so `receive {tcp, S, _}` on it blocked forever (a hang
   from packet 1, independent of scheduler count). Fix in `dreamvm-bif-inet`.

The finder lumped both under "active + passive stall"; they have different root
causes and different fixes. Neither is the socket framing path
(`socket_recv_framed`), which frames + refills correctly.

## Diagnosis (how the 10ms was found)

Reproduced with a plain-`gen_tcp` escript (in-VM and separate-VM). The stall is
NOT a hang: under load the receiver crawled at ~95 packets/sec = one packet per
~10.5ms. A per-op latency probe pinned it exactly: DREAM `gen_tcp:recv` = **10.09ms
median, all 1000 ops > 5ms**; a DREAM client -> fast-OTP-server `gen_tcp:send`
probe = **10.08ms median** -- so the tax is universal to every socket trap op, not
recv-specific.

`LANE_G_DEBUG` eprintln instrumentation (env-gated, removed before commit) traced
the escript `main/1` to the boot-eval driver, `dreamvm_sched::controllers::
boot_executor::drive_until_exit`. On a 32-core host escript boots `+S 32`; the
driver's `Drained` idle branch hit the K-A cross-scheduler retry (which precedes
the trap/timer branches whenever `has_cross_sched_outbox()` is true) and did a
**blind `std::thread::sleep(MSCHEDULER_POLL_INTERVAL_MS = 10ms)`**. That sleep is
deaf to the `socket_delivery_notify` fan-out waker `trap_io` fires the instant an
I/O future resolves. So the trap resumed only on the next poll tick. (At `+S 1`
the trap-waiting branch fires instead -- a 1ms blind sleep, 10x less bad but the
same class.) The "52" the finder saw is timing-dependent (I saw stalls at ~1468 /
~3903); the invariant is the 10ms poll, not a fixed count.

Why `dreamvm run` and the daemon serving path are unaffected: they idle in
`Scheduler::run`/`run_entry`'s `park_for_io` / `park_until_next_timer`, which
`select!` on `socket_delivery_notify` and wake promptly. Only the boot-eval driver
blind-polls -- it runs inside `runtime.block_on(run_node(..))`, so it cannot nest
a `block_on` (the reason it used `thread::sleep`).

## Fix 1 -- boot-eval driver wakes on socket-trap completion (`dreamvm-sched`)

`drive_until_exit` registers a `std::thread::Thread::unpark` of its own thread on
the socket-delivery registry (`register_waker`) at entry, and its blind
`thread::sleep(N)` idle-waits become `park_idle(N)` = `thread::park_timeout(N)`
that accounts ACTUAL elapsed against the wedge budgets. `trap_io`'s fan-out waker
now unparks the driver the instant a `gen_tcp`/`ssl` trap resolves -- the
`block_on`-free analogue of `park_for_io`'s notify-select. The poll interval stays
as the backstop for the non-socket idle cases (cross-scheduler compute, timers,
ports), which do not fire the waker; and because the budgets now measure real idle
time (not the interval), a fast stream barely spends its budget while a genuinely
stuck trap still trips the wedge on schedule.

## Fix 2 -- accept inherits the listener's active mode (`dreamvm-bif-inet`)

`gen_tcp:accept` inherited the listener's `SoftOpts` (mode/packet/header/...) but
NOT its `{active, _}` (`SoftOpts` deliberately does not carry active -- it drives
the reader lifecycle). `ListenerState` now records the explicit open-time
`{active, _}` (`active_mode_from_listen_opts`, default `Passive`); the accept trap
parks it on the accepted `SocketState` via `set_pending_active` when active, and
the existing `arm_connect_active_if_pending` hook in `resume_completed_traps` arms
the reader on-slot on trap resume -- the same register+spawn-reader path connect
uses. Default `Passive` means a listener opened without `{active, _}` keeps
accepted sockets passive (DREAM's pre-existing behaviour), so no `recv`-driving
consumer changes. (OTP's inet default is `{active, true}`; DREAM not inheriting
the *default* remains a documented residual, distinct from this explicit-inherit
fix -- every real consumer, ranch/cowboy/ssh, sets active explicitly post-accept,
which already worked.)

## Matrix proof (DREAM vs OTP 29.0.1, crc32 differential)

All rows print `{ok, Crc}` on both DREAM and OTP with identical crc unless noted.

| row | before fix | after fix |
| --- | --- | --- |
| passive `{packet,2}` x2000 | slow-crawl | PASS |
| passive `{packet,4}` x2000 | slow-crawl | PASS |
| passive `{packet,4}` x2000, `+S1` / `+S2` / `+S4` | slow-crawl | PASS (all) |
| passive `{packet,4}` 100KiB x100 (large frames) | crawl | PASS |
| passive `{packet,4}` x2000, separate VMs (DREAM<->DREAM) | backpressure stall | PASS (client SENT 2000) |
| active `{packet,2}` / `{packet,4}` x2000 | **hang** | PASS |
| active `{packet,4}` x2000, `+S1` / `+S2` / `+S4` | **hang** | PASS (all) |
| explicit `setopts({active,once})` re-arm x500 | PASS (already) | PASS |
| 8 / 20 sequential short connections on a reused listener | 0/N (stall) | 8/8, 20/20 |

Per-op latency (median, all ops): recv 10092us -> **64us**; send 10082us -> **35us**
(OTP ~2-4us). The residual ~35-64us is the general trap/scheduler per-op cost, not
the poll cliff -- same order as OTP, no 10ms step.

## Regression test (committed FIRST, before the fix)

`crates/dreamvm-cli/tests/gentcp_deadlock_diff.rs` --
`dream_gentcp_sustained_stream_matches_otp`. A bounded one-directional
`{packet,4}` stream (600 x 64B, spawned client -> `gen_tcp:recv` server, in-VM)
under a 3500ms internal guard, run under OTP `escript` and `dreamvm escript`,
asserting they agree. Under the bug DREAM prints `stall` (`{ok, Crc}` != `stall`);
after, both print `{ok, Crc}`. Committed failing (asserted `left: "stall"`),
passes with the fix (0.90s). `#[ignore]` (OTP-oracle subprocess + timing);
`cargo test -- --ignored`.

## Validation

- `just gate` green (fmt / clippy / check-layers / fixture-provenance / trace-oracle).
- `dreamvm-sched` 624 pass (2 PRE-EXISTING failures at base `ec63a693`, isolated:
  `signal_drain::system_task_signal_drain_delivers_reply_to_requester`,
  `trace_hooks::spawn_trace_event_emitted` -- both in untouched subsystems, fail on
  pristine base sources, not this lane). The seam tests pass:
  `park_for_io_wakes_when_registry_waker_fires`,
  `park_until_next_timer_wakes_when_socket_waker_fires`,
  `boot_executor::socket_delivery_not_stranded_behind_far_receive_after_deadline`,
  `boot_driver_parks_on_pending_timer_does_not_spin` (the R2 receive-after / timer
  fairness fixtures included).
- `dreamvm-bif-inet` full pass. `cargo test --workspace --no-run` compiles.
- ssh/sftp/pubkey 8/8 pass incl. `dream_ssh_client_handshakes_against_otp_daemon`
  (foreign OTP daemon gate) + `dream_sftp_matches_otp_end_to_end`.
- inet/socket/bandit 14/14 pass incl. `dream_plug_bandit_http_cycle_matches_oracle`
  (real Bandit accept+active HTTP cycle) and the new regression test; plus
  `connect_default_active_delivers_like_otp` + `controlling_process_matches_otp` +
  packet-framing.

## known-limitations.md adjudication

The `:ssh` "gen_tcp reader-starvation" residual is DELETED. It was two stale
claims: (a) "DREAM ssh client vs a foreign daemon times out under load" was
already re-diagnosed as the #150 active-mode framing bug and closed (the
un-`#[ignore]`d `dream_ssh_client_handshakes_against_otp_daemon` verifies 19/19
against a foreign OTP daemon including under 40-way CPU saturation, zero timeouts);
(b) "Loopback and DREAM-as-daemon paths are unaffected" was contradicted by this
finding and is now moot -- the boot-eval loopback stall is fixed here.

## Leads observed (NOT taken)

1. **OTP's inet default is `{active, true}`; DREAM's accepted sockets default
   passive.** This fix inherits only an EXPLICIT listen-opt `{active, _}` to avoid
   flipping the default under existing `recv`-driving consumers. Full default-active
   parity would flip accepted sockets active by default -- a broader behavioural
   change wanting its own differential sweep. Documented as a residual.
2. **The ~35-64us per-op trap cost** (vs OTP ~2-4us) is the general trap-spawn +
   scheduler round-trip, not this poll cliff. A per-op fast-path (resolve a
   ready-buffered framed `recv` without a tokio task spawn) is the next networking
   perf lever, tracked with the socket-pipeline work, not this fix.
