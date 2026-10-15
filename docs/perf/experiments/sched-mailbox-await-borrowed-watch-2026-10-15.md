# Owning mailbox-await workload

`cargo bench -p dreamvm-sched --bench mailbox_await --features mailbox-await-bench`
builds the ordinary-library workload with the selected borrowed scan and scalar
deadline observation. The fixed inputs are in
[`sched-mailbox-await-borrowed-watch-inputs-2026-10-15.json`](sched-mailbox-await-borrowed-watch-inputs-2026-10-15.json).
The historical comparison added the direct `mailbox-await-borrowed-watch`
feature to a baseline that already used the scalar deadline getter. That
selector and its duplicate owned scan implementation have been removed;
replaying the historical comparison requires its preserved source and binaries.
The maintained workload runs the selected implementation without optional
observers or a test-configured library.

Every await originates in committed bytecode calling the actual
`dreamvm_native:get_state/2` BIF. Normal admission owns its original recipe,
reply alias, monitor, optional timer and scan. Control inputs use the original
canonical ETF recipe and scheduler mailbox publication; ordinary replies retain
the admitted reference capability through a typed term build. No inbox, cursor,
selected request or cleanup authority is replaced.

One or four real `SchedulerSet` homes share one VM identity domain. Workers
pin to their named final CPUs before spawning actual callers and targets,
verify local residency and shared VM identity, and retain all sibling homes
through the terminal barrier. Four-owner rows divide one fixed await total
among those homes. They are shared-domain component controls, not application
throughput or an independent-VM comparison.

Positive rows drive ordinary `run_one`. Every target reports its ready event
and exactly one actual system request. Target cleanup uses the fixture's
existing normal-exit control while it retains that request, or its stop control
after it sent the actual reply. The zero-timeout row also checks request arrival
before cleanup; no forced mailbox wake or cleanup state replaces this protocol.
Each reply result, caller identity, round and retained-message count is checked. The real caller drains all
unmatched messages in exact owner/round/index order and rejects extras.
Ordinary and alias reply shapes uniquely identify the admitted reply reference;
the actual target exit emits its real monitor DOWN. Reported watch ordinals
are inferred from these unique matching identities, not sampled from a new
observer API. Independent process laws test actual matched ordinal custody.

The one- and four-owner alias rows use a real target-side sequential token
before each actual reply.
The caller checks label `53127` and serial `{0,1}` before sending its result
notification. Other rows require absent label/serial observations and no live
token after terminal settlement. Cleanup checks the original alias is absent,
both monitor halves are absent and no live original wheel entry remains.
`TimerWheel::read` returns `Some(0)` for an unswept due entry, so `None` proves
entry absence. Finite positive rows first prove a future live timer and then
prove its cancellation. Zero timeout instead requires a real observation of
`Scanning` with `timed_out=true` during ordinary service, then the existing
`'$busy'` result and retained-message receipts. If ordinary service collapses
that phase before observation, the row fails; it never forces a timeout flag.

Empty work repeats the existing owning scan consumer helper and checks
`Parked`, with one genuine admitted await completed normally afterward.
Deadline work repeats only the existing immutable timeout observation helper:
live returns its original generation, mismatch returns `None` for another
same-VM reference, and retired returns `None` against the still-live caller
after normal terminal cleanup. The retired case is a separate reduced semantic
control, retained alongside the twelve timing rows. These are helper controls,
not `run_one` throughput or timer expiry latency.

Whole-command metrics include VM construction, activation, admission,
verification, normal service, barriers and destruction. The zero-timeout
scan witness is included observation work; it stops after its first positive
witness and is disabled on all other rows. Output reports distinct checked
per-owner reply/DOWN/busy/token/source receipts, helper counts and actual
variable service/logical-slot counts. No per-round logging runs in the hot
loop. Measurement binds committed source, embedded fixtures and toolchain
inputs, qualifies every reduced control, and uses a quiet-host lease for A/A
and seven interleaved A/B pairs. CPU, cycles, instructions, peak RSS and ELF
footprint describe whole-command component work; they do not establish an
application or allocation-saving claim.
