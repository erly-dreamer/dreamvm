# 0026: `DistEvent::Closed` carries an OTP-faithful `NodeDownReason`

Status: Accepted
Date: 2026-05-21

## Context

`DistEvent::Closed` was payload-free. When an established
distribution link went down, a consumer learned *that* it closed
from the event, but to learn *why* (missed tick vs peer EOF vs
transport error vs post-handshake decode failure) it had to call
`Adapter::poll` again and inspect the typed `Err(...)` that
followed. That second-poll round trip was awkward, and several
consumers could not take it: `erly-dist-pool-blocking`'s `poll_up_peer`
acts on the `Closed` event directly, so it always reported
`PeerDownReason::Closed` -- even for a net-tick-timeout death,
which is semantically "peer not responding," not a clean close.
`erly-anchor`'s `drive_install_pending` discards the adapter
`Err` into `OrphanedInstall` because there is no slot to carry
it. The reason was being computed (the `DriverError` that
triggered closure names it) and then thrown away at the event
boundary.

OTP already has the vocabulary for this. `net_kernel`'s
`monitor_nodes(true, #{nodedown_reason => true})` reports a
`nodedown_reason`, and the post-handshake link-level values that
erly can produce are `connection_closed`, `net_tick_timeout`,
and `send_net_tick_failed`. The others are excluded for concrete
reasons: `connection_setup_failed` is handshake-phase;
`no_network` / `net_kernel_terminated` are whole-node; `shutdown`
/ `disconnect` are local-initiated teardown (which erly surfaces
by the consumer calling `close`, not as an inbound `Closed`
event); and `get_status_failed`, though post-handshake, fires
only when `net_kernel` cannot get a status reply from the
*Erlang* `dist_util` `con_loop` -- erly is a Rust-side dist
controller that does not run that loop or answer `get_status`, so
the reason is unreachable here. `dist_util.erl` fires the three
we keep via `?shutdown2(Data, net_tick_timeout)` (line 659) and
`?shutdown2(Data, {send_net_tick_failed, Error})` (line 661;
note the OTP term is a 2-tuple, not a bare atom), and a clean TCP
close exits the dist port `normal`, which the emulator maps to
`connection_closed` (`dist.c`). Matching
that vocabulary means a tool builder who knows OTP recognises
erly's reasons immediately, and erly does not invent a parallel
taxonomy -- the project's standing "model OTP faithfully" bar.

## Decision

`DistEvent::Closed` becomes `Closed { reason: NodeDownReason }`.
`NodeDownReason` (new, in `erly-erldist` next to `DistEvent`) is
a `Clone` enum whose variants mirror OTP's post-handshake
`nodedown_reason` set. (This ADR originally said `Copy`; a later
widening of `SendNetTickFailed` to carry
`source: Arc<dyn Error + Send + Sync + 'static>` -- the typed
transport cause threaded through `signal_closed_or_err` so the
event itself carries the cause, no follow-up Err poll required --
made `Copy` impossible. The amendment is recorded here; the
type stays `Clone` post-widening.):

- `ConnectionClosed` -- peer EOF, transport reset, a
  write-buffer-flush failure, or a post-handshake decode failure
  requiring socket teardown. erly maps all of these to the one
  coarse reason OTP surfaces for "the connection died" on a clean
  close (`connection_closed`); erly is a process-based dist
  controller, so it does not reproduce OTP's exact port-exit
  mapping (where a reset can show as `tcp_closed`) -- it aligns
  conceptually on `connection_closed`. The precise typed cause
  (`io::Error` / `DistError`), where one exists, still rides on
  the `Err(...)` returned by the next poll/operation -- the event
  reason is the coarse cause, not a replacement for the typed
  error.
- `NetTickTimeout` -- no inbound traffic within `net_ticktime`.
- `SendNetTickFailed` -- a keepalive-tick write failed.

The reason is set at the single closure chokepoint
(`erly-erldist-blocking`'s `driver::signal_closed_or_err`), which
takes the `NodeDownReason` explicitly because the closure-detection
sites in `poll` know it but it cannot be derived from the
`DriverError` alone: a `DriverError::Write` arises both from a
failed dedicated *tick* send (`SendNetTickFailed`) and from a
failed flush of the write buffer, which can hold queued *user*
data (a dying connection -> `ConnectionClosed`). The sites map:
missed-tick deadline -> `NetTickTimeout`; tick-send failure ->
`SendNetTickFailed`; write-buffer-flush failure, read EOF/error,
and post-handshake decode failure -> `ConnectionClosed` (OTP folds
reset / EOF / bad-frame into `connection_closed`; the typed cause
survives on the follow-up `Err`).

`erly-dist-pool-blocking` maps `NodeDownReason` onto its consumer-facing
`PeerDownReason`: `NetTickTimeout -> PeerNotResponding`,
`ConnectionClosed -> Closed`, `SendNetTickFailed ->
AdapterError`. This corrects the prior always-`Closed` behaviour.

`NodeDownReason` is distinct from the existing handshake-phase
`CloseReason` (`Eof` / `Truncated` / `ProtocolError`): different
phase (established link vs handshake), different shape
(OTP-reason-aligned vs transport-shaped).

## Consequences

Gains: consumers learn the close reason at event time without a
second poll; the pool reports OTP-faithful down reasons; the
vocabulary is recognisable to anyone who has used
`net_kernel:monitor_nodes`.

Costs: an enum variant gains a field, rippling to ~12 match
sites (driver, rpc `on_event`, pool, anchor, the harness mock,
and tests) -- all updated. `MockAdapter::closing_with_reason`
was added so pool tests can assert the mapping.

Deliberately **not** done (scope control):

- **Not collapsing the per-shape `DistBlockingError`
  post-handshake variants** (`PeerNotResponding`, `Read`,
  `Write`, `DecodeAfterHandshake`). They carry typed sources
  (`io::Error`, `DistError`) and are returned outside the
  closure path too (a consumer `send` failure returns `Write`
  without any `Closed` event), so they cannot fold into a single
  reason-bearing variant without losing the typed source or the
  non-closure uses. The earlier plan note floated this; on
  inspection it trades real typed-error fidelity for cosmetic
  variant-count reduction. Declined.
- **Not threading the reason through `erly-rpc` ->
  `erly-rpc-blocking::DriveError::NodeDown` -> the `-live`
  wrappers' `NodeDown`.** That is a deep ripple (Status, DriveError,
  every `-live` error enum) for marginal value: a wrapper's
  `NodeDown` already means "the node went down," and a consumer
  that wants the reason can read it off the `DistEvent::Closed`
  it also observes. Revisit if a consumer surfaces a need to
  branch on the reason from inside a `-live` call.
