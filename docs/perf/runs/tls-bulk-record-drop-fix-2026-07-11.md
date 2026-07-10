# TLS bulk-send connection drop (#56): close-time RST truncation

Date: 2026-07-11
Lane: TB (agent-slot-2, branch `agent-slot-2`)
Class: FIX-NOW / no-surprises (correctness)

## Symptom

`subsys_tls:run(passive, Cert, Key, 786432, 40)` intermittently returned
`{badmatch,{error,closed}}` from `subsys_tls:recv_loop/4`: the RECEIVER saw a
premature close partway through a 30 MB one-directional stream. Reproduced ~2/20
runs on a loaded box (`erl +S 1 -noshell -eval`, the synchronous boot-eval path).
Passed 10/10 at 262144-byte records; OTP 29.0.1 passed 6/6 at 786432. When it
passed, the answer was byte-exact (`{passive,31457280,2590212732}`).

## Root cause

A write-only TLS client that never calls `ssl:recv` leaves the server's
post-handshake **TLS 1.3 `NewSessionTicket`** (measured: 184 bytes) sitting
**unread in the client's kernel receive buffer**. Linux emits an **RST**, not a
FIN, when `close(2)` runs on a socket that still has unread receive data. That
RST races the peer's reader: it discards whatever the peer has not yet drained
from *its* receive buffer / the in-flight window — the **unacked tail** of the
stream. Under a co-resident `+S 1` receiver that lags (scheduler contention), the
last 1-2 `ssl:send` records are still unacked at the client's close, so the RST
drops them; against a fast peer the receiver has already drained everything and
the (late) RST is harmless.

Confirming evidence:

- Failure byte counts were exact multiples of the send size: `30670848 =
  39 * 786432` (one send short), `29884416 = 38 * 786432` (two short).
- Instrumented `tls_socket_send`/`tls_socket_close`: client completed all 40
  sends (`write_all = Ok`, `sent_total = 31457280`) and its
  `shutdown() = Ok(())` — the client did everything right. The server then saw a
  `ConnectionReset` (which `io_error_term` maps to `closed`), and the server's
  own subsequent `ssl:close` reported `BrokenPipe`.
- A `MSG_PEEK` probe on the client's dup fd at close time read
  `unread_rx = Ok(184)` on **every** run (both passing and failing) — the
  unread ticket. The peer socket had `unread_rx = Ok(0)`.

This is TLS-specific: plain `gen_tcp` bulk send + close is clean (verified
`subsys_socket` passive `{packet,4}` 786432 x 40, 20/20) because a one-directional
gen_tcp client has nothing unread in its RX (no tickets), so no RST.

## The discriminating experiment

Cross-VM pairs isolated the faulty side, then reframed it:

| pair | result |
| --- | --- |
| DREAM client -> OTP server | 20/20 clean |
| OTP client -> DREAM server | 20/20 clean |
| DREAM client -> DREAM server, same VM `+S 1` | ~2/20 truncated |

Neither DREAM side fails against a real (fast-draining) OTP peer — this is NOT a
wire-protocol bug. It only bites when both endpoints are co-resident and the
receiver lags, i.e. exactly when the client's close-time RST can outrun the
last records. A "delay-only" close variant (5 ms sleep, no read) also masked it,
which disambiguated the mechanism: the drain (removing the unread ticket so no
RST fires) is the real fix, not a timing nudge.

## Fix

`dreamvm-bif-ssl::resource::tls_socket_close` now calls `drain_socket_rx(&fd)`
before dropping the socket: a bounded, non-blocking `MSG_DONTWAIT` recv loop on
the dup fd already kept for synchronous socket-option access. It empties the
kernel receive queue (the unread ticket) so `close(2)` sends a clean FIN, matching
OTP — whose connection process reads the transport continuously and so never has
unread inbound at close. It runs once per close and is a single `WouldBlock` recv
in the common case (peer already drained), so there is no per-send / throughput
cost.

`crates/dreamvm-bif-ssl/src/resource.rs`:
- `drain_socket_rx(fd: &OwnedFd)` — the drain helper.
- call added in `tls_socket_close` after the write-half shutdown, before the
  read-half drop.

## Regression test (failing-test-first)

`resource::drain_close_tests::drain_before_close_prevents_rst_truncation`
(commit before the fix). The live `subsys_tls` race is load-gated (needs a
lagging co-resident receiver), so the test recreates the teardown
**deterministically** over a raw loopback TCP pair: large send buffer on the
closing side, tiny receive buffer on the peer, peer not reading, unread inbound
held on the closing side. Two arms:

- no drain: `close` RST-truncates the peer to its window — 128000 of 1062912
  bytes.
- drain then `close`: clean FIN, the orphaned socket flushes its whole send
  buffer as the window reopens — all 1062912 bytes.

RED with `drain_socket_rx` stubbed to a no-op (the failing-test commit), GREEN
once the drain lands. Fast (~0.1 s).

## Proof

- Regression unit test: RED (128000/1062912) -> GREEN (full) with the fix.
- `subsys_tls` passive @ 786432 x 40, `erl +S 1 -eval`, fixed binary:
  **30/30 byte-exact vs OTP 29.0.1** (`{passive,31457280,2590212732}`) across
  fresh boots; also 20/20 earlier and 20/20 concurrent. Pre-fix this truncated
  ~2/20 under load.
- Full `dreamvm-bif-ssl` + `dreamvm-bif-inet` suites: 480/480.
- `dreamvm::tls_acceptor_failed_handshake_liveness`: pass.
- `just gate` (fmt + clippy + check-layers + fixture/trace oracles): clean.
- `cargo test --workspace --no-run`: clean.
- perf-subsystems `tls_record` row @ `TLS_PKTSIZE=786432`: see below.

## Notes / follow-ups (out of scope for this fix)

- **Active-mode `subsys_tls` hangs** independent of this fix: baseline (pre-fix)
  also hangs `subsys_tls:run(active, ...)` even at 64 KB (the known active-mode
  receive-stall the fixture header warns about). Not a regression from this
  change; a separate active-delivery item.
- **`{recbuf}` / `{sndbuf}` not honored like OTP**: at `recbuf=4096` OTP applied
  it (client blocked on a zero window) while DREAM clamped to ~131072. FIXED in
  `ssl-option-parity-2026-07-11.md` (#62 half 1): `ssl:listen`/`ssl:connect` now
  apply the open-time buffer sizes to the fd. The follow-on claim here that DREAM
  "did not backpressure `ssl:send` (rustls buffers unboundedly in userspace)" was
  a CONSEQUENCE of the clamp, not an independent bug -- with the window clamped
  wide open the sender never felt backpressure. With `{recbuf}` honored the
  window closes and `ssl:send` backpressures through its trap (bounded, and it
  does not wedge the scheduler). DREAM blocks earlier than OTP (~68 KB vs
  ~280 KB, a buffer-size tuning gap), NOT unbounded. See #62 half 2 in that doc.
- The perf rig's `TLS_PKTSIZE` default stays 262144 in the committed script; raise
  to 786432 at integration (per the rig header note).
