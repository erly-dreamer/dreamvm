# Socket bulk levers -- honest baselines + list-mode consing, 2026-07-10

Lane SOCK. The networking follow-through after the gen_tcp sustained-load fix
(`gentcp-deadlock-fix-2026-07-10.md`): re-size the socket/TLS subsystem rows off
the one-short-connection cap, take honest bulk baselines, then the list-mode
consing lever (#37), the accepted-socket active-default parity check (#43), and
the trap fast-path stretch (#44).

## CRITICAL FINDING FIRST -- the gen_tcp fix is INCOMPLETE on the `erl -eval` path

The gen_tcp sustained-load fix (task #32) cured the ~10 ms per-op idle-poll tax,
but a **pipeline-depth deadlock still stalls a sustained one-directional stream
on the `dreamvm erl -noshell -eval` / `-run` / `-s` boot-eval path** -- the exact
path the subsystem rig (`scripts/perf-subsystems.sh`) drives every row through.
`escript` and the daemon/serve path are UNAFFECTED (they run user code under the
full `Scheduler::run` serve loop, which parks in `park_for_io`).

Measured on the wave-4a release binary (`target/release/dreamvm`, slot-3 built
at `02628de3`), `subsys_socket:run(passive, binary, 4, PktSize, Count)` via
`dreamvm erl +S1 -noshell -eval`:

| packets (Count) | outcome |
| --- | --- |
| 40 x 50 KiB | OK, ~1 s |
| 45 / 50 / 60 x 50 KiB | OK, ~1 s |
| **80 x 50 KiB** | **WEDGE at ~33 s** (`run queue drained while boot driver still alive`) |
| 600 x 64 B (38 KiB total) | WEDGE |

The boundary is PACKET COUNT (pipeline depth), not byte volume: `50 x 400 KiB`
(20 MiB) completes in ~1 s, but `80 x 50 KiB` (4 MiB) wedges. This is the SAME
"~60 frame" pipeline-depth deadlock finding #1 originally described ("flow fine
up to ~60 frames") -- the per-op poll fix raised the healthy per-op rate but did
NOT remove the depth deadlock on the boot-eval driver.

The same escript body (`main/1` doing the identical spawns) clears **2000 x 1 KiB
in < 1 s** and the fix's own regression test (`gentcp_deadlock_diff`, 600 x 64 B
via `dreamvm escript`) passes -- because escript runs the stream under the serve
loop, not `drive_until_exit`. The `drive_until_exit` boot pump (boot_executor.rs)
services a drained-queue-with-`TrapWaiting` only by napping `park_idle(1)` up to
a cumulative 30 s `RETRY_SLEEP_BUDGET_MS`; a deep pipelined stream trips that
budget and reports the wedge. Root cause is the boot pump's idle model (it wakes
on the socket-delivery read waker but the send side backpressures and the depth
outruns the drained-queue retry budget), NOT the socket framing layer.

**Adjudication for THIS lane:** this is task #32's residual (a scheduler / boot-
pump matter), not a socket-BIF matter, and a proper fix means running eval-path
user code under the serve loop -- out of this lane's risk budget. I route AROUND
it for honest measurement: the eval-safe bulk regime is **Count <= 50 with large
packets** (same pipeline depth as the old 40-packet cap, 5-10x the bytes), which
clears the boot-share flag on the consing-heavy list row while staying under the
depth deadlock. Escalated to the team lead as a HIGH parity finding.

## Lever 1 -- bulk row re-size + honest baselines

Resized `scripts/perf-subsystems.sh`: socket rows 50 x 400 KiB (20 MiB), TLS row
40 x 256 KiB (10 MiB) -- COUNT <= 50 (eval-path depth ceiling), grown by size.
Honest boot-subtracted baseline (`DREAM_CLI_BIN` = wave-4a release, REPEAT=5,
+S1, correctness-gated: DREAM crc == OTP crc on every row):

| row (20/10 MiB bulk) | DREAM ins | OTP ins | ins ratio | boot-share D/C | verdict |
| --- | --- | --- | --- | --- | --- |
| socket_recv_binary | 0.932B | 1.447B | **0.64** | 47% / 34% | PASS (DREAM faster) |
| socket_recv_list   | 12.962B | 2.683B | **4.83** | 6% / 21% | FAIL -- the lever |
| tls_record         | 0.846B | 1.727B | **0.49** | 50% / 30% | PASS (DREAM faster) |

HEADLINE: binary-mode bulk recv and TLS bulk are already PARITY-OR-BETTER --
DREAM is FASTER than OTP on both (0.64x / 0.49x, boot-subtracted). Their
boot-share flags are a rig artifact: binary/TLS per-byte work is too small to
push a Count<=50 eval run past the boot floor, but the boot-subtracted RATIO is
honest. **No lever is warranted for binary or TLS.** The ONLY networking gap is
list-mode consing at **4.83x** (flag cleared, 6% boot-share) -- worse than the
old boot-diluted 3.75x because it is no longer boot-dominated. That is the one
lever (#37). DREAM spends ~648 ins/byte building + delivering the charlist vs
OTP's ~134 ins/byte.

## Lever 2 -- #37 list-mode consing -- BLOCKED behind a P0 leak (shared root cause)

Profiling the 4.83x list row (`perf record --call-graph fp`, wave-4a release)
splits the cost across TWO off-slot cons-spine builds:

| symbol | self+children | what |
| --- | --- | --- |
| `dreamvm_term::tagged::deep_copy_word` | ~35% | the resume `copy_into(off_heap)` REBUILD of the whole `{ok, List}` |
| `dreamvm_term::tagged::cons_alloc` (on tokio-rt-worker) | ~32% | the trap future's `bytes_to_charlist` initial build |

So the charlist is built TWICE per recv: once by the trap future
(`recv_payload_term` -> `bytes_to_charlist`, off-slot on a tokio worker) and
again by `resume_completed_traps`' `result.copy_into(&mut Arena::off_heap())`
(drain.rs) which deep-copies the whole result for the resuming process.

### The P0: list-mode recv LEAKS its entire payload, unboundedly

Both builds land in the off-slot `Box`-RAII cons form. Under the C4 flip
(`unsafe-arena`, the default release build) cons `Drop` is a TOTAL no-op and an
off-region cons cell is never reclaimed by the Cheney GC (it only relocates
cells inside the running process's young `Region`; the trap-future / off_heap
cells are in neither). `Box`-RAII was designed for BOUNDED off-slot cons
(module literals, BIF setup -- immortal by intent); a socket recv payload is
UNBOUNDED user data, so it leaks.

Measured (`dreamvm escript` looping a 40 x 50 KiB = 2 MiB list-mode recv, GC each
round, peak VmRSS):

| mode | 5 rounds | 30 rounds | leak/round |
| --- | --- | --- | --- |
| **list**   | 872 MiB | 3924 MiB | **~122 MiB** (unbounded) |
| binary (control) | 267 MiB | 267 MiB | 0 (flat) |

Binary is the flat control: a binary payload is `Arc`/`Rc`-boxed and its `Drop`
reclaims it; only CONS cells have the no-op off-slot `Drop`. `erlang:garbage_
collect()` does not help (it collects the young region, not off-region cons).
Latent because every real consumer (ranch/cowboy/Phoenix/ssh) uses binary mode;
`{mode, list}` sockets are the poster child. Active-mode framed list delivery
(the reader task's `bytes_to_charlist` in `resource.rs::drain_active`) is the
same off-slot cons and leaks the same way.

### Why the perf lever cannot land in this lane

The 4.83x gap and the leak are ONE root cause: off-slot cons immortality,
doubled by the build-then-copy pattern. The correct fix builds the payload ONCE,
in a RECLAIMABLE form -- i.e. the resume path copies a trap result into the
RESUMING PROCESS'S YOUNG REGION (GC-reclaimable) instead of `off_heap` (leaked
`Box`), or the recv trap returns raw bytes and the term is built in-slot at
delivery. Both are `dreamvm-sched` / C4-arena changes on the exact
`copy_into` boundary the arena UAF hazards (the filtermap / inets_probe
poisonings, `docs/perf/rigs/trace_config_uaf.escript`) live on -- a wrong move
is a cross-process UAF, strictly worse than the leak. That is foundational,
GC-owned work, out of a socket lane's risk budget, and it would fix ALL
off-slot-trap-result cons leaks (file reads returning lists, etc.), not just
sockets.

A pure batch-consing "fast path" (the brief's original framing) would make the
leak COARSER and faster but NOT fix it -- shipping a perf win that entrenches a
P0 leak is the wrong call. So #37 lands as this characterization + a P0
escalation; NO perf code ships from this lane. Recommended owner: the GC /
scheduler seam (task #41 "GC region retention/reuse" is the natural home).

## Lever 3 -- #43 accepted-socket active-default parity -- FIXED (real divergence)

Empirical differential (`dreamvm escript` vs OTP 29.0.1 `escript`, listen `[binary]`
with NO `{active, _}`, accept, then `receive {tcp, S, _}` WITHOUT recv):

| VM | `inet:getopts(Accepted, [active])` | unprompted delivery |
| --- | --- | --- |
| OTP 29.0.1 | `{active, true}` | `{tcp, S, <<"hello">>}` delivered |
| DREAM (before) | `{active, false}` | none (`passive_no_delivery`) |

A real no-surprises divergence: a program that listens `[]`/`[binary]` and expects
active-mode delivery on accepted sockets works on OTP but hangs on DREAM.

OTP citation: `inet:listen_options/2` (`inet.erl:3187-3196`) seeds a listen socket
with `[{active, true}]` when no explicit `{active, _}` is given, and the default
`{active, true}` "cannot be changed" (`inet.erl:65`); the connect side is the same
(`inet.erl:3089-3098`). The accepted descriptor inherits the listen socket's
options at accept (the `inet_drv` fd-inherit). The task #32 fix inherited only an
EXPLICIT listen `{active, _}` and left the DEFAULT as `Passive` -- flagged there as
a documented residual, which this closes.

Fix: `active_mode_from_listen_opts` (tcp.rs) now seeds `ActiveMode::True` instead
of `Passive`, mirroring `active_mode_from_connect_opts` (task #32 already seeded
`True` on connect). One-line default flip; explicit `{active, _}` still overrides.

Failing-test-first gate: `accept_default_active_delivers_like_otp`
(`crates/dreamvm-cli/tests/dream_inet_connect_active_boot_diff.rs`) -- committed
red (`accept_active=no_active_data` vs OTP `{got,<<1,2,3,4>>}`), green after.

Validation (default flip did NOT regress any accept-then-serve consumer -- they
set active explicitly, exactly as they must on OTP):
- `dreamvm-bif-inet` full: 283 + 5 pass.
- Bandit real HTTP cycle (`dream_plug_bandit_diff`): pass (the canonical
  ranch/cowboy accept-then-serve consumer).
- ssh/sftp family (`dream_ssh_client_otp_daemon` foreign-daemon leg, sftp, pubkey,
  tunnel): pass. `gentcp_deadlock_diff` (incl. sustained stream): pass.
- `just gate` (fmt/clippy/layers/fixture-provenance/trace-oracle) + `cargo test
  --workspace --no-run`: green.

Follow-up divergence #43 exposed (fixed here too): post-#43 a bare `accept`
yields an active socket, so `accept` + `gen_tcp:recv` now reaches recv-on-active.
OTP returns `{error, einval}` there (`prim_inet:recv0` rejects a non-passive
descriptor); DREAM surfaced `{error, enotconn}` (its active reader owns the read
half). Added an active-mode `einval` guard at the top of `recv/2,3` -- now both
VMs return `{error, einval}` (`recv_on_active_socket_matches_otp`).

NOTE (follow-up, not this fix): TLS (`ssl:listen`) uses a separate
`TlsListenerState` and was NOT audited for the same default here -- worth a
matching `ssl` accept-default differential in a later pass.

## Lever 4 (stretch) -- #44 trap fast path -- LANDED

When a passive `gen_tcp:recv` finds a complete frame ALREADY buffered in
`recv_buf` (the common case in a pipelined stream: one socket read buffers many
small frames), it now extracts and returns it synchronously from the BIF body --
skipping the `NativeOutcome::Trap` -> tokio task spawn -> scheduler
resume round-trip. Because a synchronous `Return` never parks, it bypasses the
trap/wake machinery entirely, so the R2/W wake invariants do not apply.

`resource::try_buffered_frame` (next to `try_extract_frame`) guards it:
- PASSIVE only (`active_budget == 0`) -- an active socket's reader task owns
  delivery; the fast path must not race it.
- non-blocking `recv_buf.try_lock()` (we run on the scheduler slot, never
  `.await`); a held lock falls back to the trap.
- excludes `Http` (its payload is a parsed tuple built on the trap path).
Both `recv/2` and `recv/3` consult it before trapping. Bonus: the payload term
is built ON-SLOT here, so list-mode cons cells land in the process young region
(GC-reclaimable) -- the fast path is leak-free where the trap path (Lever 2) is not.

Controlled A/B (`dreamvm escript`, recv-only over 20000 pre-buffered 64 B
`{packet,4}` frames, in-VM `monotonic_time`, 5 runs; fast path fires for ~all
recvs since the data is fully buffered):

| build | recv per-op median | min | vs OTP (4.70 us) |
| --- | --- | --- | --- |
| without #44 (every recv traps) | ~40 us | 33 us | 8.5x |
| **with #44** | **~23 us** | **6.6 us** | 4.9x median / **1.4x best** |

The trap spawn was ~half the per-op recv cost; removing it for buffered frames
roughly halves per-op and the best case (all-buffered) approaches OTP parity.
Correctness: 20000-frame `{packet,4}` differential DREAM crc == OTP crc
(3098198278); unit test `try_buffered_frame_extracts_only_passive_complete_frames`
(passive/partial/active/http gating); full `dreamvm-bif-inet` (284), Bandit real
HTTP cycle, ssh/sftp family, `gentcp_deadlock_diff` all green.

LEAD (not taken): `socket_recv_framed` reads in 4096-byte chunks -- a large frame
costs ~frame_size/4096 syscalls. A larger read buffer (or read-to-`recbuf`) would
cut the syscall count on big frames; separate from this fast path.
