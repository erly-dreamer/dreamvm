# Multi-scheduler serving stall -- per-client join-path race (OPEN BUG)

- **What**: under WebSocket serving load at `+S > 1`, individual clients stall
  forever after TCP/TLS connect (no channel-join reply or no first ping reply
  -- both are `read_frame` timeouts in the load client). On current `main` the
  per-client trip probability is ~100% (every client of 32 stalls, 0 rt/s); on
  other binaries it is ~2% (1 of 64). `+S 1` never trips. C BEAM never trips.
- **Status**: OPEN -- fully characterized, not yet root-caused. The debugging
  oracle, the statistics, and the dead ends are recorded here so the fix
  session starts warm. Tracked as the top correctness item; it blocks trusting
  ANY multi-scheduler serving number.

## Discovery (2026-07-03, the first-ever +S serving curve)

`SCHEDULERS={1,4,8,16} MODE=saturation CLIENTS=32
scripts/perf-phoenix-liveview-load.sh`: S1 = 1911 rt/s (the known dispatch
cliff, 24x off OTP); S4/8/16 = **0.0 rt/s, errors: DREAM=32/32**, wall
overruns by ~11s (client timeouts). The acceptance battery cannot see this:
light load, no saturation joins.

## The statistics (each row = fresh build, N runs of the oracle)

| binary | verdict |
|---|---|
| `99c9b597~1` (pre-socket-pin-relax) | 5/5 PASS at S4/C32 (~5-7.6k rt/s); at C64: 1/64 CLIENTS stall; S8/S16 PASS ~10.6-10.8k rt/s |
| `99c9b597` (the socket-pin relax) | 2/4 FAIL |
| `d154fe13` | PASS; **`834001db` (its DOCS-ONLY child, identical code) FAIL** |
| `22dedf20~1` | 2/2 FAIL; **`22dedf20` itself 2/2 PASS (8.2k rt/s)** |
| `20387f51` (pre-batch main) | FAIL (interp AND jit builds) |
| current main | 8/8 FAIL |
| main + revert of `99c9b597` | 0/4 |

## What the statistics prove

1. **Not a code regression in any bisectable sense.** A docs-only commit flips
   the verdict; a parent/child pair inverts it. The per-BINARY outcome is
   near-deterministic, set by code layout / timing luck.
2. **The race predates the whole range** -- the "good" pre-relax binary trips
   at 1/64 clients under higher load. Every binary carries it; layout moves
   the per-client probability between ~2% and ~100%.
3. **JIT and the 2026-07-02 batch are exonerated** (interp + pre-batch builds
   fail). The socket-pin relax is NOT the cause (its correlation was layout
   luck; reverting it on main fixes nothing).
4. **Serving scaling itself is fine when the race does not trip**: 1911 ->
   7600 -> 10800 rt/s across S1 -> S4 -> S8/16 on a lucky binary (that is the
   R6 #32 curve, incidentally: ~5.6x at S16).

## Symptom localisation

Clients complete TCP+TLS (the daemon's HTTPS accept works; the rig's
readiness probe passes). The load client then either never receives the
`phx_join` reply or never receives its first ping reply
(`crates/dreamvm-acceptance/src/ws_load.rs:234-265` -- both paths are
`read_frame` timeout errors, currently indistinguishable in the error
counter). The stall is permanent (17.5s wall vs 6s window), not slow.

## Localisation round 1 (DONE 2026-07-03): the stall is POST-JOIN delivery

The error counter is now phase-split (ws_load.rs prefixes `connect:` /
`join-send:` / `join-reply:` / `pong-read:`; the aggregate prints a phase
histogram). On failing main at S4/C32: **error phases: {"pong-read": 32}** --
every client CONNECTS, its channel JOIN ROUND-TRIPS SUCCESSFULLY (spawn,
registration, first reply all work), and then the 8 pipelined pings receive
ZERO replies. The race is therefore in steady-state inbound-or-outbound
message delivery under burst at multi-scheduler -- NOT in connection setup,
join spawn, or registration. The join reply traverses the same WS in/out
machinery once and works; the pipelined burst right after gets nothing.

## Next steps (the fix session's warm start)

1. ~~Split the error counter~~ DONE (above).
2. **Reproduce by hand and inspect the hung daemon**: current main trips
   per-client at ~100%, so ONE client suffices. Boot the daemon at +S4 as the
   rig does, connect one client, and while it hangs inspect daemon-side state.
   Narrowed by round 1 to the post-join burst-delivery window; the questions,
   in order: do the pings reach the channel process's mailbox (inbound WS
   frame -> connection process -> Phoenix.Channel message)? does the channel
   run handle_in (its process state / reductions moving)? do the replies reach
   the connection process? does the WS write happen? Each is one cross-
   scheduler delivery seam; `message_queue_len` + status of the connection +
   channel processes while hung will name the broken hop. NOTE the join reply
   works -- the FIRST message through each hop is fine; the burst right after
   stalls, which smells like a wakeup/readiness edge (a process parked with a
   non-empty inbox, or an active-socket readiness event lost when it fires
   during a slot boundary).
3. The oracle for any candidate fix: the failure-rate table above --
   `SCHEDULERS=4 MODE=saturation CLIENTS=32` at N>=4 on the fix binary AND
   one deliberately-perturbed rebuild (add a dummy function) to shake the
   layout, since a single lucky build can masquerade as a fix.
4. When fixed: the +S serving curve joins the standard validation set for
   scheduler-touching changes (this is the THIRD scheduler-class bug the
   functional suite missed: N=CPU flip, mnesia steal wedge, this).
