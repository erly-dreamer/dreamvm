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
consumers could not take it: `rizer-dist-pool`'s `poll_up_peer`
acts on the `Closed` event directly, so it always reported
`PeerDownReason::Closed` -- even for a net-tick-timeout death,
which is semantically "peer not responding," not a clean close.
`rizer-anchor`'s `drive_install_pending` discards the adapter
`Err` into `OrphanedInstall` because there is no slot to carry
it. The reason was being computed (the `DriverError` that
triggered closure names it) and then thrown away at the event
boundary.

OTP already has the vocabulary for this. `net_kernel`'s
`monitor_nodes(true, #{nodedown_reason => true})` reports a
`nodedown_reason`, and for the standard TCP distribution the
post-handshake link-level values are `connection_closed`,
`net_tick_timeout`, and `send_net_tick_failed` (the others --
`connection_setup_failed`, `no_network`, `net_kernel_terminated`,
`shutdown`, `disconnect`, `get_status_failed` -- are
handshake-phase, whole-node, or local-initiated, none of which a
post-handshake dist link in rizer produces). `dist_util.erl`
fires exactly these via `?shutdown2(Data, net_tick_timeout)` and
`?shutdown2(Data, {send_net_tick_failed, _})`, with a generic
`connection_closed` for a dropped/garbled connection. Matching
that vocabulary means a tool builder who knows OTP recognises
rizer's reasons immediately, and rizer does not invent a parallel
taxonomy -- the project's standing "model OTP faithfully" bar.

## Decision

`DistEvent::Closed` becomes `Closed { reason: NodeDownReason }`.
`NodeDownReason` (new, in `rizer-erldist` next to `DistEvent`) is
a plain `Copy` enum whose variants mirror OTP's post-handshake
`nodedown_reason` set:

- `ConnectionClosed` -- peer EOF, transport reset, or a
  post-handshake decode failure requiring socket teardown. OTP
  folds all three into `connection_closed`; we do too. The
  precise typed cause (`io::Error` / `DistError`), where one
  exists, still rides on the `Err(...)` returned by the next
  poll/operation -- the event reason is the *coarse* cause OTP
  itself surfaces, not a replacement for the typed error.
- `NetTickTimeout` -- no inbound traffic within `net_ticktime`.
- `SendNetTickFailed` -- a keepalive-tick write failed.

The reason is derived once, at the single closure chokepoint
(`rizer-erldist-blocking`'s `driver::signal_closed_or_err`), from
the `DriverError` that triggered it: `PeerNotResponding ->
NetTickTimeout`, a poll-path `Write` failure (the only writes
`poll` performs are ticks) `-> SendNetTickFailed`, and `Read` /
`DecodeAfterHandshake -> ConnectionClosed`. No call site changes.

`rizer-dist-pool` maps `NodeDownReason` onto its consumer-facing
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
- **Not threading the reason through `rizer-rpc` ->
  `rizer-rpc-blocking::DriveError::NodeDown` -> the `-live`
  wrappers' `NodeDown`.** That is a deep ripple (Status, DriveError,
  every `-live` error enum) for marginal value: a wrapper's
  `NodeDown` already means "the node went down," and a consumer
  that wants the reason can read it off the `DistEvent::Closed`
  it also observes. Revisit if a consumer surfaces a need to
  branch on the reason from inside a `-live` call.
