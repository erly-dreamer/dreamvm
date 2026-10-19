# `dreamvm-messaging`

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`). Applications normally
use this crate through `dreamvm_native::messaging` or its prelude.

## Purpose

`dreamvm-messaging` owns typed native mailbox vocabulary. It classifies a
canonical `OwnedTerm` into an OTP call, cast, monitor down, trapped exit,
subscribed kernel event, ordinary typed message, or untouched foreign value.
It does not own a mailbox, process, or scheduler effect.

The selected C1 value boundary is ordinary. The former raw `Term` and
`OffHeapTerm` classifier, environment import callback, and `EnvOps` send and
reply helpers are deleted. Native process homes hand exact owned sources to
the scheduler; destination construction and publication happen there.

## Public vocabulary

- `Delivery<T>` owns its decoded `T` or exact canonical value. `Foreign`,
  `Down`, `Exit`, pg group, and unknown node-down reasons retain `OwnedTerm`.
- `ReplyTo` is a single-use capability extracted from a valid OTP `From`
  tuple. `ReplyScope` binds process-home capabilities to one VM identity.
- `Request` associates an encoded request with its encoded and decoded reply
  type. The crate re-exports `#[derive(Request)]`.
- `Dest` names pids, local or node-qualified names, process aliases,
  `global`, and `via` destinations. Complex names hold move-only
  `SelectedEncodeRecipe` values until the runtime resolves them.
- `DownObject` preserves whether a monitor targeted a pid or a registered
  `{Name, Node}` pair. `ProcessMonitor` wraps a monitor ref without granting
  authority to demonitor another process's monitor.

Node-qualified destinations and node events use canonical
`erly_symbols::NodeName` identities. A malformed atom resembling a node
event stays `Delivery::Foreign` with its exact source.

## Classification and ownership

`classify` and `classify_scoped` return `SelectedDeliverySession<T>`. The
session owns one canonical source and probes only envelope schema headers
before advancing the selected typed payload decoder under an explicit work
budget. Native resource roots use their exact owned decoder; arbitrary reason,
group, and reply-tag graphs remain opaque same-backing owners. Pending and
capacity outcomes retain
the same session. A typed mismatch yields `Delivery::Foreign` with the
untouched original source. A successful result selects arbitrary nested
reason, group, and reply-tag values as exact same-backing child owners; a
projection failure retains the source for retry.

`classify_open_gen_server` handles the open OTP call, cast, system, and timer
envelopes used by the runtime before it selects an application protocol.
The source and every selected role stay owned across cooperative suspension.
No delivery borrows from a movable process heap. Open-envelope parsing reads
only the schema's tuple, cons, atom, pid, and reference announcements through
bounded canonical root probes. Arbitrary payloads and reply-tag suffixes stay
as same-backing owners, including native resources; the eventual raw or typed
callback boundary owns their interpretation.

Kernel signals, node topology, and pg membership events are recognized only
when their `KernelMask` bit is enabled. Pg deliveries preserve the subscription
ref, group owner, and member pids. Process-monitor `DOWN` preserves the
original target form and exact fourth-element reason.

The maintained `dreamvm` `gen_server_ping_pong` consumer exercises typed
native gen_server calls through `Node::call_blocking`, typed casts through
`cast_blocking`, and foreign cast/info fallback through `cast_blocking` and
`send_blocking`. Its fixed-work rows are `call-1`, `call-64`, `call-4096`,
`cast-64`, `foreign-cast-64`, and `foreign-info-64`. Each row creates a fresh
VM and service, sends its fixed operation count, then issues a typed stop call
that checks the final counters and normal service termination before drained
scheduler shutdown. The measurement includes runtime and service setup and
teardown rather than timing envelope parsing alone.

The default-off `selected-envelope-lazy-role-reserve` feature is a measured
candidate for placing the existing role-vector reservations only in envelope
arms that retain roles. It keeps each reservation before reference reads that
can publish a MagicRef, and preserves the source across storage refusal and
retry. A storage refusal may follow more cached header probes than with the
default reservation point, so this is a failure-order trade, not a pure
work-removal claim. The maintained ping-pong rows exercise the open
gen_server draft path; selected-plan behavior remains covered by the existing
selected-delivery controls. Repeated allocations across recognized-envelope
retries are not addressed.

The separate default-off `selected-envelope-complete-role-preflight` candidate
keeps the same bounded header-query order while constructing retained role
paths only after each recognized envelope arm has completed its ordinary
header probes. The typed call plan reuses the call-header parser and retains
only its reply-tag path; a typed cast needs no role vector. `get_reference`
still requests a MagicRef reread at its existing schema position. Before that
special request is allowed to advance, the candidate makes a transient
fallible reservation; ordinary missing headers do not allocate role-vector
capacity.
The completed role vector is not retained across suspension, so the special
MagicRef path can reserve again after its publication retry. The source and
deferred-publication behavior remain owned by the existing probe session.
This candidate changes the point at which storage refusal can occur and still
needs comparison against both the default path and the lazy-reserve candidate.
If feature unification enables both selectors, complete preflight takes
precedence over lazy reserve.

PG membership-list decoding uses a same-backing tail cursor. NodeInfo proplist
decoding keeps its existing role-path walk. The maintained consumer is in
`dreamvm-bif-pg`: real `PgHost` join/leave notifications pass through the
installed `SelectedPgService`, scheduler mailbox delivery, and `Fiber::recv`,
with fixed batches of 1, 64, 1,024, and 4,096 members. The cursor does not alter
message vocabulary, budgets, refusal, or source-retirement contracts, and it
adds no scheduler or host-runtime dependency to this data crate. The former
path-based traversal extended separate head and tail paths from the original
envelope for each PID; path extension copied prior steps and selection walked
those steps again, so total path-step work grew with the sum of member
positions. The cursor carries the current tail and selected head owners, then
selects each cell's head and tail at constant path depth. Every list cell and
PID is still inspected, and the same growing PID result vector is retained.
Across cooperative suspension, the cursor retains the original source plus its
current same-backing child owners. The 64-member unit control resumes with a
one-transition budget and checks that at most one PID is added per slice.

## OTP wire and reply routing

The classifier accepts the three `gen:reply_tag()` forms used by OTP:

- `{FromPid, Ref}` for the local call path without a timeout;
- `{FromPid, [alias | Ref]}` for timeout-aware and remote calls;
- `{FromPid, [[alias | Ref] | Extra]}` for `gen_server:multi_call/4`.

A malformed call or a payload that does not decode as `T` stays foreign.
No reply capability is exposed for a partially decoded envelope. Replies
retain the complete tag, including the multi-call tail, while `ReplyTarget`
selects the caller pid or alias for routing. Runtime adapters use the hidden
`runtime` functions to form a destination-owned `SelectedEncodeRecipe` or a
`SelectedNodeSource`; they validate VM scope before accepting a
process-home capability. The source remains move-only across ordered ingress,
capacity retry, preparation failure, and retirement.

## Same-process application values

The shared `ProcessApplyTarget`, `ProcessApplyArguments`, `ProcessApplyError`
and `ProcessApplyResult` carry an owned MFA or fun, original owned or sealed
arguments, and its detached return or exception. They contain
no execution, scheduler, heap loan, acknowledgement or runtime handle.
Native homes and cooperative fibers use this one vocabulary; node substrate
reexports it and owns the upper completion transport. Runtime admission and
callable dispatch remain interpreter and scheduler responsibilities.

## Dependencies and verification

The crate depends on term and NIF owned-value foundations, BIF kernel mask
vocabulary, canonical erly identities, and the `Request` derive. It has no
Tokio, process table, or scheduler dependency.

Selected unit tests cover bounded classification, source conservation,
same-backing `DOWN` and pg child ownership, kernel-mask fallthrough, exact
reply tags, retry, and contained retirement. Scheduler and host-runtime
integration tests exercise native calls, reply routing, pg subscriptions,
and real `.beam` execution. The committed OTP 29.0.5 messaging transcript and
generator remain in `tests/fixtures`; its retired raw-term harness is not
part of the selected test target. Pinned OTP comparisons elsewhere cover the
gen-call and pg wire forms; a direct selected transcript classifier check
remains useful if those integration checks leave a specific wire shape
uncovered.

## Destination transfer custody

The hidden destination cohort boundary transports original destination order
and every original variant, including `Global` and `Via` recipes. It reuses
the NIF recipe transfer boundary and exposes no root or recipe projection.
Source preadmission retains the original emptied destination vector as local
inverse storage; allocation-free rollback refills that same allocation.
Destination restoration preadmits a matching vector before the owning
scheduler consumes its heap installation receipt. This custody grants no
resolver execution or mailbox authority.
