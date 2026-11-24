# 0059: The run lease is the custody proof

Status: Proposed (claim-backed implementation integrated; full acceptance open)
Date: 2026-10-18

Clarifies: ADR 0043 (`RunLease` acquisition and disposition, close, and
owner-granted transfer). Production replacement follows ADRs 0048 and 0051.

Relates to: ADR 0022 (current fixed-owner status), ADR 0040 (identity
provenance), and ADR 0058 (interop and performance together). The historical
S1 run-lease custody design note is retired in Wave 6 and retained in Git
history.

## Context

ADR 0043 makes `RunLease` the sole mutable resident authority. It requires
acquisition to validate VM, PID, directory, route, lifecycle, and resident
generations, and requires the production switch to "preserve those checks
through every disposition". The implementation reads that as re-running the
directory proof at every projection, peer access, settlement, restore, and
finish. One proof is about 630 instructions: an index probe, a VM identity
lifecycle load, a sharded route lookup, and per-cell lock reads. A gen_server
call makes 45 directory generation reads and 20 resident-scope
prevalidations, against a baseline of 16 scheduler-local table lookups.
Custody is 24 to 27 percent of the ring and gen_server instruction gap and
29 percent of selective receive's per-message gap.

Almost every re-proof is an assertion (`expect`) that the implementation
already treats as impossible to fail. It is impossible today only by
convention. The directory's close entry points are public on a shared handle
and keyed by pid, so nothing in the types stops another path from changing a
leased resident's row. Production code does not do that: every production
close runs on the owner thread inside the resident's own lease, and movement
withdraws only non-leased residents on the owner thread. Halt close is a
production path, not a test-only one. Movement is not retired: offline
evacuation and explicit scheduler binding still transfer owners.

The runtime delivery plan forbids "stale cached process context". A lease that
skips re-proof looks like such a cache unless the types make it an authority.

## Decision

### The generation claim

When the directory publishes a PID generation for its first seated owner, it
returns one move-only `ResidentGenerationClaim`. The claim is not `Clone`, is
`Send` so owner transfer can carry it, and pins the generation's arrival
cell. It is the owner's half of the directory row:

- close and VM-halt close consume it; owner-granted transfer borrows it while
  the whole resident flight retains ownership;
- pending-spawn activation and stopped-assembly route seeding borrow it
  mutably;
- movement restamps that same claim to the next route epoch while the source
  still owns the flight; destination installation or explicit source
  restoration then restamps its home;
- no pid-only close, halt close, or movement mutation entry point remains.

The resident body owns the claim. Every holder of a body (arena slot,
`RunLease`, peer withdrawal, close transaction, flight owner, recovery owner)
therefore holds exactly one claim, and every directory lifecycle transition of
a seated generation is reachable only through its body.

Movement's queue offer and refusal carrier keep the complete flight together
with its movement guard. Ordinary refusal, queue closure, and halt drain
restore or retire that joined custody explicitly. An unpaired movement guard
drop cannot restore a separate surviving body's claim; it leaves the route
fail-closed in `Moving`. That drop is a framework-abandonment boundary, not a
normal cancellation path. Route-epoch exhaustion is detected from the seated
claim before withdrawal and selects the normal `system_limit` terminal, so
the resident's relationships and admission are retired through its original
owner. The directory's direct exhaustion refusal still seals `Closing`.

### Custody is proved once, at acquisition

Minting a `RunLease` validates the scheduler-local slot, resident, lease, and
membership generations and extracts the body. The body's claim is the
directory proof; acquisition performs no directory read. While the lease is
held:

- projections, settlement, restore, and finish do not consult the directory;
  their local field checks are debug assertions;
- ADR 0043's prevalidate-then-commit law for fallible neighbour, gap, and
  allocation work at disposition is unchanged;
- a same-owner peer is reached through the lease's whole-store borrow and
  withdrawn under the existing queue-token law; its body carries its own
  claim, so it is not re-proved either;
- the process-layer operation facade is bound to the current resident.
  Current-only operations carry no pid, and the facade resolves the current
  resident without identity re-decode. Identity decode remains for pids
  supplied as input.

"Preserve those checks through every disposition" in ADR 0043 means the
checked facts cannot change while the lease is held, because the only key to
change them is inside the leased body. It does not require re-reading them.

The directory remains the authority for cross-owner delivery and staging,
lifecycle publication observed by other threads, and movement. Cross-owner
producers stage into `ArrivalIngress` and never change a cell's phase,
generation, or epoch.

### A claim is not a cache

A cached observation can disagree with its authority. A claim cannot: it is
the owner's half of that authority, and the directory cannot transition the
generation without it. The runtime delivery plan's prohibition on stale cached
process context therefore does not apply to a lease-held claim, and continues
to apply to any pid-to-generation or route cache that is not consumed by the
transitions it describes.

### Evidence gates

The implementation lands with:

- a test-only audit that every seated slot and claim equals the directory row,
  run after every step of a property model covering spawn, same-owner send,
  links, monitors, exit, staged kill, halt, transfer, and panic recovery;
- compile-fail tests for pid-only close, cloned or forged claims, and runtime
  publication without claim handoff; current binding validates its identity
  against the actual leased Process rather than retaining another claim;
- counter laws of zero directory reads per yield round trip, per ring hop, and
  per gen_server call inside the slot;
- the pinned-OTP differential corpus plus cross-scheduler kill, trace,
  `process_info`, halt, `schedulers_online` reduction, and remote-node probes.

## Consequences

- Custody work per slot falls to scheduler-local field checks. Measured
  projection: ring 4.18x to about 3.3x baseline instructions, gen_server
  4.68x to about 3.7x, selective receive 4.0x to about 3.1x; native and data
  rows change under 2 percent.
- Slot-scoped storage loans, a per-slot obligations word, and in-place local
  effects can rely on an exclusively held, unre-proved process.
- Each resident body grows by one pointer and a small epoch field. The cell
  was already retained by the directory entry.
- `PidDirectory`'s pid-only close entry points and the lease's retained route
  observation are deleted. Tests that closed a leased resident through the
  directory become compile-fail tests.
- A future path that must change a seated generation's directory row has to
  obtain the claim, which forces it through the owner and its lease. A
  proposal to make that possible from another thread needs a new ADR.
- No `unsafe`, new crate, layer edge, or BEAM-visible behaviour change.
