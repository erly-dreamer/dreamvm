# ssl / inet option parity trio (#49 + #62) -- 2026-07-11

Lane SP (agent-slot-3, branch `agent-slot-3`). Class: FIX-NOW / no-surprises
(parity). Three related ssl option-parity items. No perf targets (parity lane);
the correctness bar is byte-match vs OTP 29.0.1 plus no ins regression on the
`socket_recv_binary` / `tls_record` rows.

All "OTP does X" claims below are cited to `~/github/erlang/otp` (OTP 29.0 source
tree; `mise.toml` pins 29.0.1) and confirmed empirically with an OTP-vs-DREAM
differential escript on the same box.

## (a) #49 -- accepted TLS socket inherits the listener's `{active, _}` (DIVERGENCE FOUND + FIXED)

### OTP behaviour (cited)

OTP's `ssl` keeps the listen socket's *emulated options*
(`[mode, packet, active, header, packet_size]`,
`lib/ssl/src/tls_socket.erl:280`) in an option tracker created at listen
(`tls_socket:inherit_tracker/3`, `tls_socket.erl:299`, called from
`tls_socket:listen/3`, `tls_socket.erl:92`). Each `tls_socket:accept/3` reads
the tracker's emulated options back (`get_emulated_opts(Tracker)`,
`tls_socket.erl:123`) and starts the accepted connection with them
(`start_tls_server_connection(SslOpts, Port, Socket, EmOpts, ...)`). The emulated
default is `{active, true}` (`default_inet_values(tls_socket_tcp)`,
`tls_socket.erl:293`). So a socket accepted from a listener opened `{active,true}`
-- or with NO `{active, _}`, since the default is `true` -- delivers
`{ssl, S, Data}` to the accepting process WITHOUT a post-accept `setopts`.

`ssl:handshake/3`'s options list does NOT change the emulated active: the
`#sslsocket{}` clause builds the connection's socket options from the tracker
(`tls_socket:get_all_opts(Tracker)` -> `emulated_socket_options(EmOpts, ...)`,
`lib/ssl/src/ssl.erl:2517`), not from the passed options.

### DREAM before

`transport_accept` / `accept` inherited only the payload `{mode, _}`; the
accepted `TlsSocketState` defaulted passive, so `receive {ssl, S, _}` never
fired. This is the ssl mirror of the gen_tcp accept-active gap (#43), and it is
also the root of the "active-mode `subsys_tls` hangs" note in
`tls-bulk-record-drop-fix-2026-07-11.md` (the active receiver never armed).

### Differential (OTP 29.0.1 vs unfixed DREAM)

| probe | OTP | DREAM (before) |
| --- | --- | --- |
| listener `{active,true}`, `transport_accept` + `handshake/1`, active loop | `{ok,50}` | `{ok,0}` |
| listener with NO active (default), same | `{ok,50}` | `{ok,0}` |
| `ssl:recv` on the accepted (active) socket | `{error,einval}` | `{ok,<<..>>}` |
| active listener + `handshake([{active,false}])` then `recv` | `{error,einval}` | `{ok,<<..>>}` (pre-existing) |
| passive listener + `handshake([{active,true}])`, active loop | `passive_or_none` | (n/a before) |

### Fix

`crates/dreamvm-bif-ssl/src/{resource.rs,tls.rs}`:

- `TlsListenerState` records the listen-time `{active, _}`
  (`active_mode_from_listen_opts`, default `True`).
- `transport_accept` / `accept` park it on the accepted `TlsSocketState`
  (`set_pending_active`). The scheduler's existing
  `arm_connect_active_if_pending` hook (`dreamvm-sched` `run_loop/drain.rs`)
  arms the reader on trap resume via `dreamvm_bif_ssl::arm_pending_connect_active`
  -- the SAME seam the connect path uses. (The accept trap runs on a tokio
  worker with no installed socket-delivery registry, so it cannot arm there;
  this reuses the connect mechanism rather than touching the delivery seam.)
- `ssl:recv` on an armed-active socket now returns `{error, einval}`
  (`tls_socket_active_mode` guard), matching OTP.
- `apply_handshake_opts` no longer applies `{active, _}` from a `handshake/2,3`
  options list (OTP sources emulated active from the tracker, not the passed
  options; verified both directions above). This also removes the arm-then-disarm
  race the naive override introduced (`{error,closed}` where OTP yields
  `{error,einval}`).

A listener opened `{active,false}` leaves the parked mode `None` -> recv-driven,
so passive consumers (ranch/cowboy/Bandit, which set `{active,false}` at listen)
are unchanged.

### Verdict: DIVERGENCE FIXED. All differentials byte-match OTP 29.0.1.

## (b) #62 half 1 -- `{recbuf,N}` / `{sndbuf,N}` honored at open time (DIVERGENCE FOUND + FIXED)

### OTP behaviour (cited)

`tls_socket:listen/3` opens the transport with the user's inet options
(`Transport:listen(Port, Options ++ internal_inet_values(Transport))`,
`lib/ssl/src/tls_socket.erl:90`), so a `{recbuf, N}` / `{sndbuf, N}` reaches
`setsockopt(SO_RCVBUF / SO_SNDBUF)` on the fd. Linux doubles the requested value
(so 8192 reads back 16384) and `accept(2)` copies the listen socket's buffer
sizes onto each accepted socket.

### DREAM before

`ssl:listen` / `ssl:connect` applied these only via a later `ssl:setopts`; the
open-time `{recbuf, N}` was dropped and the fd kept the OS default. `ssl:getopts`
reported ~131072 recbuf where OTP reported the requested value.

### Differential (connect-side, `{recbuf,8192},{sndbuf,8192}`, OTP vs unfixed DREAM)

| | OTP | DREAM (before) |
| --- | --- | --- |
| `getopts([recbuf])` | 16384 | 131072 |
| `getopts([sndbuf])` | 16384 | 2626560 |

Same divergence on the accepted server socket.

### Fix

`ssl:listen` / `ssl:connect` now apply the open-time kernel options
(`SO_RCVBUF` / `SO_SNDBUF` / `TCP_NODELAY` / `SO_KEEPALIVE`) to the underlying
TCP fd. A new `OpenKernelOpts` parses the four keys to owned primitives so the
connect path can apply them inside the trap future (the option-list `Term`
cannot cross onto the tokio worker); listen applies it to the listen fd (whose
buffer sizes `accept(2)` copies to accepted sockets); `setopts` now routes
through the same parse (the per-entry `ssl_apply_kernel_opt` duplicate is
deleted -- these sockopts are independent, so a fixed apply order is
indistinguishable from list order). The socket-set helpers take `impl AsFd` so
they apply to the listen/connect socket as well as the `setopts` `OwnedFd` dup.

### Verdict: DIVERGENCE FIXED. `ssl_bufopts_parity_diff` byte-matches OTP 29.0.1 (connect + accepted, recbuf + sndbuf).

### Residual (noted, not fixed here)

OTP's `ssl:getopts` returns a MULTI-KEY result in REVERSE request order (verified:
`getopts([recbuf,sndbuf])` -> `[{sndbuf,_},{recbuf,_}]`, `getopts([sndbuf,recbuf])`
-> `[{recbuf,_},{sndbuf,_}]`); DREAM returns request order. This is a pre-existing
getopts-shape nit orthogonal to the value fix, affects EVERY key (not just
recbuf/sndbuf), and touching the shared `bif_getopts_2` fold wants its own test
sweep. The value tests query keys one at a time to isolate the fix. A one-line
change (drop the `.rev()` in `bif_getopts_2`) would flip the order; deferred to a
focused follow-up.

## (c) #62 half 2 -- ssl:send backpressure (PREMISE DID NOT REPRODUCE; already bounded + scheduler-safe)

### The premise

`tls-bulk-record-drop-fix-2026-07-11.md` (#56) posited DREAM's `ssl:send`
"buffers unboundedly in userspace" with "no backpressure -- a write-only client
races arbitrarily far ahead". The brief asked to implement a BOUND + trap-on-full.

### What the measurement shows

The premise does not reproduce. `tls_socket_send` does `write_all(&data).await`
on the tokio-rustls write half; tokio-rustls's `poll_write` applies backpressure
(it stops accepting plaintext into the rustls buffer once there is pending
unflushed TLS data), so a single `write_all` awaits rather than buffering
without bound. And `ssl:send` already TRAPS (`NativeOutcome::Trap` via
`trap_io`), so a blocked send parks the caller off the scheduler -- no
`block_on`, per the stewardship rule.

Measured on a stalled receiver (`{recbuf,4096}`, never reads) after the half-1
recbuf fix closes its window:

| | OTP | DREAM |
| --- | --- | --- |
| bytes a write-only client sends before `ssl:send` blocks (4 KB chunks) | ~280 KB | ~68 KB |
| scheduler stays live while a process is parked in `ssl:send` | `alive` | `alive` |

Both VMs backpressure (the caller blocks); both keep the scheduler live (a
ticker process keeps running during the block). The remaining difference is
buffer SIZE (DREAM blocks earlier, ~68 KB vs ~280 KB) -- a tuning gap, not
unbounded buffering. Both deliver all bytes once the receiver reads.

The "races arbitrarily far ahead" symptom in #56 was a consequence of the
half-1 recbuf CLAMP (recbuf forced to ~131072 kept the receiver's window wide
open, so the sender never felt backpressure), NOT an independent
unbounded-buffering bug. With `{recbuf, N}` honored (half 1), the window closes
at the requested size and the sender backpressures through the trap.

### Deliverable

No code change (the bound already exists and is scheduler-safe). A regression
lock, `ssl_send_backpressure_keeps_scheduler_live_like_otp`, asserts DREAM
matches OTP's `alive` -- catching any future `block_on`-in-the-BIF regression
that would wedge the scheduler.

**Recommend correcting the #56 doc's "rustls buffers unboundedly in userspace
(no backpressure)" language** to "blocks earlier than OTP (smaller effective
send buffer), but bounded and scheduler-safe" (done below).

### Verdict: ALREADY SATISFIED (bounded + trap-based backpressure). Residual: DREAM blocks at ~68 KB vs OTP ~280 KB (benign buffer-size tuning).

## Validation

- `ssl_accept_active_inherit_diff` (3 tests) + `ssl_bufopts_parity_diff` (2
  tests): GREEN vs OTP 29.0.1 (RED before each fix, captured in the failing-test
  commits).
- `dreamvm-bif-ssl` 288 + `dreamvm-bif-inet` 288 (all targets): pass, incl.
  `resource::drain_close_tests::drain_before_close_prevents_rst_truncation`
  (#56) and the ssl `setopts`/`getopts` unit tests.
- `dreamvm::tls_acceptor_failed_handshake_liveness`,
  `dreamvm::phase6_endpoint_bind_https`, `dreamvm::httpd_https_diff` (full HTTPS
  request/response cycle through `transport_accept/2` + `handshake/2`): pass.
- Passive `ssl:recv` path (`subsys_tls` passive) unchanged: byte-exact vs OTP.
- `just gate` (fmt / clippy `-D warnings` / check-layers): clean.

### Perf no-regression (instructions:u, DREAM release, interleaved A/B: base `8c7596c0` vs this branch, REPEAT=3)

| row | base DREAM ins | this-branch DREAM ins | delta |
| --- | --- | --- | --- |
| `socket_recv_binary` @ +S1 | 2.179B | 2.179B | 0.0% (gen_tcp; untouched) |
| `tls_record` @ +S1 | 1.529B | 1.528B | -0.07% (noise) |

Both rows byte-match OTP and DREAM is faster (0.57 / 0.50 ratio). The only hot-path
delta is the `ssl:recv` active-mode guard (one short-circuiting `delivery_id`
read, `None` for a passive socket); `socket_recv_binary` is gen_tcp and untouched.

## Follow-ups (noted, not chased)

- **getopts multi-key ordering** (b, residual above): flip DREAM's `bif_getopts_2`
  to OTP's reverse-request order in a focused change + sweep.
- **ssl:send buffer sizing** (c, residual): DREAM blocks at ~68 KB vs OTP ~280 KB.
  A larger effective send buffer (socket sndbuf or a tokio-rustls buffer bump)
  would narrow the gap; benign (backpressure + delivery are correct), so left as
  a tuning follow-up rather than risking the `tls_record` row.
- **Active-mode `subsys_tls`** (#63): item (a) arms the accepted socket active,
  which RESOLVES the active-mode hang the fixture header and
  `tls-bulk-record-drop-fix` warned about (the active receiver never armed).
  Verified byte-exact vs OTP 29.0.1: `subsys_tls:run(active, ...)` at 65536 x 8
  (`{active,524288,...}`) and 262144 x 20 (`{active,5242880,...}`) match, where it
  previously hung. Recommend closing #63; I left it open for the orchestrator to
  adjudicate against any residual sustained-load receive-stall (a separate,
  broader item -- do not conflate with the known socket receive-stall cap).
- **Stale doc comment** in `dreamvm-bif-inet/src/resource.rs` `ListenerState::listen_active`
  says "Default `Passive`" but `active_mode_from_listen_opts` defaults `True`
  (since #43). Not touched here (lane-SL owns bif-inet); flagged for that lane.
