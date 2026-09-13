# Process ingress and control frontier inventory

Status: Selected by the
[runtime architecture ceiling-removal plan](../../plans/runtime-architecture-ceiling-removal.md).
The production resident, lease, lane, root, and close cut is complete. Live
resident transfer remains future work.

## Purpose

This is the process half of the C0 runtime-authority inventory. It preserves
the entry census used to cut every production path that could allocate, admit,
locate, wake, inspect, close, or publish work for a BEAM process. Each entry is
mapped to the C3 PID,
`ArrivalCell`, boxed resident, `RunLease`, wake, close, and transfer authorities
selected by
[ADR 0043](../../decisions/0043-join-pid-admission-resident-and-transfer-authority.md).
The resident integration and bridge-deletion cut is complete. Owner-granted
movement and its transfer frontier and recovery ledger remain unintegrated.

The row-by-row `Current entries` and `Current authority` fields below preserve
the pre-cut source census for accountability. They are not current production
claims after the checkpoint in the next section. Rows remain here so future
work cannot accidentally restore a deleted authority through an old entry.

The term payload and native publication inventories have different owners.
This page references, but does not repeat, the
[execution-word holder and detachment inventory](../term/execution-word-holder-inventory.md)
or the publication and statepoint details in the
[native statepoint kernel](../native/native-statepoint-kernel.md). The
[runtime authority protocols](../runtime-authority-protocols.md) define the
selected state machines. This page supplies the concrete production frontier
needed to adopt them.

## Production C3 checkpoint

`ProcessKernel` now owns one resident-independent `ProcessState` and one
scheduler-local `ResidentStore`. The Store owns one stable slot and boxed
`ResidentBody` per process, including its BEAM `Task` when present, plus the
sole parked, queued, leased, or closing membership. Exact non-cloneable
`RunLease` drives BEAM slots and scopes resident mutation, inspection, and GC
root enumeration.

Production has no `Pool`, `PriorityQueue`, task map, raw scheduler
`ProcessTable` accessor, or table-backed `ResidentOps` bind. The standalone
`ProcessTable` remains the process-layer reference backend and direct-test
fixture. Native host and fiber residents remain parked and are exact-leased
only while their attachment is driven; they never enter BEAM lanes.

Selected arrival is now part of that production boundary. A multi-scheduler
PID cell lazily owns one `ArrivalIngress`; accepted work, frontiers, and wake
state share its lock, and one move-only notice becomes the process's
arrival-owner claim plus resident `Action`. A single-scheduler VM leaves routes
disabled and retains the same prepared batch in the process's owner-local
claim, with no shared ingress or notice. Nested response carriers prepare a
transferable destination route, while ordinary immediate delivery retains its
exact-owner optimization. Close and scheduler shutdown consume or seal the
claim, drain or purpose-retire accepted work, and reject late admission. The
default runtime retains its legacy producer and delivery wake behind the
opposite feature boundary.

Exit, halt, construction rollback, and owner shutdown use composite terminal
selection and close. Shutdown recovers an unwind-abandoned body, attempts every
resident on its owner thread, and retains the first panic until attachment and
external-owner cleanup, `Exited` publication, body destruction, directory
death, and `+P` release are settled. The former inline continuation, raw
fast-resume probes, and duplicate fiber-drive gates are deleted. Ordinary Store
selection remains conservative until an exact expected-resident selector can
prove its fairness.

## Reading the rows

Every row has the same fields:

- **Current entries** is the historical field name for concrete pre-cut source
  files, types, functions, or enum variants. A named enum followed by its
  variants was exhaustive at the cut revision.
- **Current authority** records the pre-cut object which could mutate or
  publish the state. The production checkpoint above supersedes it.
- **C3 authority** maps the entry to the selected PID lifecycle slot,
  `ArrivalCell`, scheduler-local stable slot and boxed-body cohort with one
  exhaustive execution kind, non-cloneable `RunLease`, monotonic wake frontier,
  or consuming close and transfer authority.
- **Required law** records VM domain, PID and route generation, admission, and
  ordering requirements.
- **Bridge or deletion** records the cut obligation. A `Cut result` field says
  how production discharged it; otherwise the obligation belongs to later
  movement or continuation work.
- **VM and density risk** prevents a many-VM fix from taxing the common one-VM
  path or growing every lightweight process.
- **Evidence** points to the exact implementation, design, or test surface
  which supports the current statement. It does not claim missing production
  proof.

`MAPPED` and `CONTRACT-CLOSED` are selection-era labels. They identify whether
the target authority predated ADR 0043 or the ADR closed a formerly open join;
they no longer imply that resident integration is missing. For VM, node,
scheduler, or resource control, only the exact PID-targeted consequence enters
per-PID authority; the non-PID owner remains separate.
`CUTOVER-COMPLETE` marks a row whose production resident bridge is deleted.

## PID allocation, admission, residency, and close

### P01. PID allocation and process admission (`CONTRACT-CLOSED`)

- **Current entries:** `crates/dreamvm-process/src/pid_gen.rs`:
  `PidGenerator`, `PidNumber`, `PidAllocationError`, and
  `PidGenerator::{try_next, next}`;
  `crates/dreamvm-process/src/pid_directory.rs`: `PidDirectory`,
  `FreshPidReservation`, `PendingSpawnActivation`,
  `PidDirectory::{reserve_fresh, reserve_existing, directory_generation,
  prepare_pending_spawn_activation, seed_initial_route, resolve_route,
  remove}`, and the sibling-root constructor path. The crate-private
  `PidMigration` and `begin_migration` remain an inactive future-transfer
  precursor with no scheduler production consumer;
  `crates/dreamvm-process/src/process_limit.rs`: `ProcessLimit`,
  `ProcessAdmission`, `ProcessAdmission::{try_reserve, release}`, and
  `ProcessAdmissionReservation`;
  `crates/dreamvm-process/src/live_set.rs`:
  `DirectoryGeneration`, `RouteEpoch`, `ArrivalCell`,
  `PreparedProcessPublication`,
  `PublicationReservationError`, and the shared process-publication backing;
  `crates/dreamvm-process/src/table.rs`:
  `ReservedProcess` and
  `ProcessTable::{set_max_processes, pid_directory_handle,
  with_pid_directory_in_domain, reserve_direct_process, spawn, try_spawn,
  try_spawn_from, spawn_link,
  try_spawn_link, try_spawn_beam, try_spawn_beam_from, try_spawn_beam_link,
  spawn_impl, try_install_process, install_reserved_process}`;
  `crates/dreamvm-node-substrate/src/lib.rs`: the move-only `HostMailbox`
  reservation path.
- **Current authority:** one VM-shared `PidDirectory` owns the nonwrapping PID
  generator, `+P` admission counter, and sixteen-shard directory backing.
  Sibling tables receive that exact root at construction. `reserve_fresh`
  acquires `+P`, mints one PID through the fallible nonwrapping allocator, and
  inserts one private generation-stamped `ArrivalCell` before returning a
  move-only capability. Dropping it removes only that exact private generation,
  restores the slot, and burns the PID. Scheduler-wired host spawns carry the
  same capability inside `HostMailbox` rather than a PID-keyed side map.
  Typed BEAM admission installs `Created` plus its detached `SpawnIntent`
  before shared publication; it no longer retrofits execution intent after the
  child becomes visible. Parentless direct scheduler admission additionally
  retains exact resident-map and conditional pending-limit capacity in
  `ReservedProcess`, keeps the process private with no `SpawnIntent`, and moves
  the same directory capability into the infallible publication tail. The
  current cell implements `Reserved`, `PendingSpawn`, `Active`, `Closing`,
  persistent `Dead`, exact reclamation, and same-key reuse under a newer
  generation. Its inactive future-transfer precursor also represents
  `Moving`. Pending-spawn activation validates and pins the exact generation,
  retains pool capacity, seats task plus `Runnable` state privately, flips the
  cell to `Active`, then publishes owner-only queue membership last.
  Scheduler-wired file devices keep their reservation
  in a move-only lifecycle event and acknowledge host-side PID return only
  after exact resident publication, including replies routed to a sibling
  scheduler. Production carries no migration lease or resident handoff.
  `MigrationOverride` records only a static non-base admission home and is
  scrubbed at exact exit.
  The process-private movement precursor adds a nonwrapping route epoch and an
  exact phase-preserving `PendingSpawn | Active -> Moving -> PendingSpawn |
  Active` transition. Its observational snapshot grants no authority, begin
  revalidates the complete route under the shard, and abandonment restores the
  exact source phase without releasing `+P`. Route-epoch exhaustion closes
  producer admission and enters fail-closed `Closing` without wrap. Every
  terminal path first claims `Closing` and snapshots the producer under the
  exact shard and cell locks, releases those locks while sealing and draining
  producer admission, then reacquires and revalidates the same generation,
  source phase, and claim. Exit, halt, and teardown destroy the removed
  resident while the cell remains `Closing` and admitted, then publish `Dead`
  and release `+P` once. Route pins keep only the exact dead cell alive; a weak
  tombstone fences reuse until the last pin reclaims it. The scheduler has not
  adopted movement. It retains `MigrationOverride` only for non-base static
  admission homes, plus split wake ownership; compatibility resident flight is
  deleted.
- **C3 authority:** one VM-local transaction reserves the exact vacant
  directory generation and process-limit admission before publication. It
  privately constructs `Reserved`, then seats one boxed `PendingSpawn`
  resident and stable `ArrivalCell` before making the PID visible. Successful
  installation selects one complete resident execution kind. The post-seat
  pending state owns the moved BEAM `SpawnIntent`, or the exact host or fiber
  attachment plus its closed activation, generation, and cleanup baton; the
  pre-publication `ChildPlan` has already been consumed. Failure consumes the
  ordinary close and rollback ledger. An off-scheduler reservation is a
  move-only VM-domain capability for that same transaction, not free-standing
  authority to publish a PID.
- **Required law:** VM identity is validated before compact-key use. PID serial
  and directory generation refuse wrap. Failed construction returns both
  reservations exactly once. Publication orders the complete resident and
  ingress cell before any name, live-set, spawn-reply, or runnable observation.
  Limit changes and sibling assembly cannot detach the admission count from the
  directory domain or install a permit into a different VM.
- **Bridge or deletion:** `reserve_existing` remains the bounded bridge for an
  already-minted local runtime-helper identity. `PidGenerator::next`,
  `ProcessTable::pid_generator`, `NodeSubstrate::local_pid`, unbound substrate
  adapters, and infallible `spawn` wrappers are identity-only or panic-on-
  exhaustion compatibility seams; no process-bound production path may use them
  to bypass `reserve_fresh`. Replace the scheduler-local table and current-key
  hash-map placement with the selected segmented physical layout and joined
  pending-spawn resident while preserving the current lifecycle law.
  Reuse waits for every old-generation pin, reservation, arrival, reply, flight,
  and attachment. The retired free-standing admission handles, sibling setter,
  table-drop bulk release, and split liveness writer must not return.
- **VM and density risk:** allocator and admission state stay per VM. Lazy
  directory segments and one entry per admitted PID replace multiple hash-map
  entries. No host-global counter is permitted, and stable-handle representation
  must not add shared access to same-owner send or execution. Exact segment and
  handle layouts remain open to the density packet. On 64-bit Linux the current
  production `ArrivalCell` value is 72 bytes at 8-byte alignment, excluding its
  `Arc` allocation and hash-map storage. The selected shadow cell is 128 bytes
  at 64-byte alignment and models different complete target authority. Neither
  partial number replaces the 10K/100K allocator and RSS density packet.
- **Evidence:** `pid_gen.rs`, `process_limit.rs`, and the spawn/install functions
  above; [scheduler migration](../scheduler/scheduler-migration.md), section
  "Shadow PID-directory and resident-layout selection";
  `crates/dreamvm-resources/tests/loom_pid_directory_reclamation.rs`.

### P02. Process-table lifecycle and side registries (`MAPPED`)

- **Current entries:** `crates/dreamvm-process/src/table.rs`: `ProcessTable`,
  `LocalPidMap`, `PackedLocalPidKey`, `LocalPidKey`,
  `ProcessTable::{install_reserved_process, exit_process,
  remove_process_halted, resident_pid, resident_pid_by_local_key, get,
  get_by_local_key, get_mut, get_mut_by_local_key, local_pid_key, contains,
  owns, is_alive, is_alive_observed, iter_pids, name_registry_handle,
  set_name_registry, alias_registry_handle, set_alias_registry,
  live_set_handle, register_name, register_port,
  unregister_name, whereis_name, name_of_pid, name_of_port, unregister_port,
  registered_names, insert_alias, insert_channel_alias,
  insert_monitored_channel_alias, take_channel_alias,
  complete_channel_alias_server_down, insert_priority_alias,
  is_priority_alias, resolve_alias, revalidate_alias_message, remove_alias,
  live_pids}`, and `Drop for ProcessTable`;
  `crates/dreamvm-process/src/process.rs`: `Process`, `ProcessStatus`, and
  `ProcessRareState`; `crates/dreamvm-process/src/live_set.rs`: `LiveSet`, its
  shared publication backing, and its read-only
  `LiveSet::{contains, snapshot, len, is_empty}` projection;
  `name_registry.rs`: `NameRegistry::{register, unregister, unregister_id}`;
  `alias_registry.rs`: `AliasRegistry::{insert, insert_priority,
  insert_channel, insert_monitored_channel, remove, remove_owned_by}`.
- **Current authority:** the scheduler-local `LocalPidMap` owns `Process` by
  value. Its public lookup methods mint unrestricted shared or mutable resident
  borrows, expose resident-presence and liveness predicates, and allow callers
  to scan every PID without an execution or inspection lease. Cloneable
  name-registry and alias-registry handles are installed into sibling tables as
  parallel lifecycle capabilities. Sibling construction now receives the exact
  `PidDirectory` root, and the exposed live-set handle has no public lifecycle
  writer. The table wrappers still let any full-table borrower mutate or
  enumerate node-global name, port-name, process alias, priority-alias, and
  channel-alias state. Channel completion
  and monitored-channel cleanup can consume remote-monitor state while alias
  revalidation decides receiver-side delivery. Live membership and the inbox
  route now share one exact-pid shard and exit removes both under one lock.
  PID admission plus liveness are joined, but resident storage, names, aliases,
  and the migration override remain separate lifecycle mirrors updated
  procedurally.
- **C3 authority:** the directory slot owns PID lifecycle and admission. One
  scheduler-local `ResidentStore` owns one stable slot and boxed-body cohort
  containing `Process` plus its one pending plan, taskless state, lazy BEAM
  task, Rust-host attachment, or fiber attachment. Side registries retain typed
  references to the exact PID generation but cannot extend or resurrect
  lifecycle authority. Resident reads use an exact-generation scoped view;
  mutation, iteration that pins residents, and lifecycle-sensitive inspection
  require the non-cloneable `RunLease` or terminal close authority.
  A VM-owned registry bundle supplies narrow name, alias, channel-completion,
  port-registration, and live-set operations without exposing the resident
  table. Each lifecycle-bound entry retains the exact PID or port generation
  and its typed close authority.
- **Required law:** an active-to-closing transition chooses one terminal owner.
  New user admission then fails, accepted work is classified once, every side
  registry is scrubbed before dead publication, and reuse waits for pins and
  reservations. A liveness answer, name or alias lookup, cached `LocalPidKey`,
  or iterator cannot become authority to mutate, wake, close, or address a
  later PID generation. Name registration remains atomic and one-to-one for
  names and targets. Alias send revalidates at the receiver-owned conversion
  point. Channel reply, cancellation, remote DOWN, and node-down consume one
  completion owner. A `live_pids` result is an address snapshot, never a lease.
- **Bridge or deletion:** delete `LocalPidMap` as a separate resident owner.
  Replace raw `get_mut` and full
  iteration with lease-scoped operations, narrow ordinary reads to stable
  snapshots, and remove the registry handle/setter pairs after VM assembly owns
  one typed registry bundle. Replace the table-level registration and alias
  wrappers with narrow typed services. Bind process names and aliases to exact
  process close, port names to port close, and channel aliases to one reply or
  terminal cleanup. Make side-registry cleanup part of the exact close
  transaction rather than a caller convention; retain no wrapper that turns a
  registry lookup or live-set snapshot into resident authority.
- **VM and density risk:** preserve compact local keys and lazy rare process
  state. Do not put names, aliases, registry locks, or lifecycle reference
  counts in every resident.
- **Evidence:** the named source files;
  `crates/dreamvm-process/tests/identity_authority.rs`;
  `crates/dreamvm-sched/tests/cross_sched_name_registry.rs`,
  `cross_sched_alias_send.rs`, `local_alias_reply.rs`, and
  `shutdown_drain.rs`; the process scope's exit cleanup contract.

### P03. Stable ingress directory and route publication (`MAPPED`)

- **Current entries:** `crates/dreamvm-process/src/live_set.rs`:
  the shared process-publication backing, `DirectoryGeneration`, `ArrivalCell`,
  `RouteEpoch`, `DirectoryEntry`, `PreparedProcessPublication`,
  `StartedRouteMigration`, `PreparedRouteMigrationActivation`, and
  `PreparedPendingSpawnActivation`;
  `crates/dreamvm-process/src/pid_directory.rs`:
  `ExactRouteKey`, `ResolvedPidRoute`, `ResolvedPidRouteState`, `PidMigration`,
  `PreparedPidMigrationActivation`, `PidMigrationError`,
  `PidMigrationObservation`,
  `PidDirectory::{enable_inbox_routes, directory_generation,
  prepare_pending_spawn_activation, seed_initial_route, resolve_route,
  re_resolve_route, begin_migration, remove}`;
  `crates/dreamvm-process/src/inbox_directory.rs`: the read-only
  `InboxDirectory::{get, len, is_empty}` facade;
  `crates/dreamvm-resources/src/cross_sched.rs`:
  `MigrationOverride`, `PreparedMigrationOverride`,
  `MigrationOverride::{get, prepare_fresh_set, remove}`, and
  `CrossSchedSignal::target`; `crates/dreamvm-process/src/table.rs`:
  `CrossSchedOutbox` fields `home`, `senders`, `routed_senders`,
  `placement_home`, `home_of`, `wake_home`, and `activity`, plus
  `ProcessTable::{install_cross_sched_outbox,
  install_routed_cross_sched_outbox, install_cross_sched_activity,
  install_inbox_directory,
  inbox_directory_installed, inbox_owner, scheduler_home,
  cross_sched_installed, set_cross_sched_waker, has_cross_sched_outbox,
  cross_sched_home, resolve_home}`;
  `crates/dreamvm-sched/src/scheduler_set.rs`:
  `home_index`, `wire_schedulers`, and `wire_scheduler_refs`.
- **Current authority:** `PidDirectory` owns one sixteen-shard backing keyed by
  exact local `(id, serial)`, with one stable generation-stamped `ArrivalCell`
  per private or published process. `LiveSet` and `InboxDirectory` are read-only
  projections of its lifecycle and optional route. Fresh reservation installs
  the private cell first; publication changes its phase and exposes liveness
  plus any producer route after local table installation. Exit closes producer
  admission and enters `Closing`; resident cleanup publishes `Dead`, releases
  admission, and leaves an exact weak tombstone until the last cell pin permits
  reclamation and reuse. The process layer also owns a nonwrapping route epoch
  and a crate-private phase-preserving `PendingSpawn | Active -> Moving`
  precursor. Begin revalidates PID, directory generation, epoch, source phase,
  source, destination, and producer. Exact destination activation, explicit
  restoration, and abandonment all publish the original visible phase at the
  selected home and retain the incremented epoch. Abandonment never releases
  `+P`. No production scheduler adopts this inactive movement precursor or
  changes a live resident's route home.
  At one scheduler the cell's route field remains empty. Scheduler-set
  assembly enables routes through `PidDirectory` and uses one exact
  PID-and-generation transition for pre-wiring residents. That transition
  requires a live route-less cell and rejects foreign, stale, or duplicate
  writes; `InboxDirectory` exposes no mutation. The separate sixteen-shard
  `MigrationOverride` publishes only a non-base admission home and removes it
  on process exit. Production
  delivery checks physical residency first, then uses one coherent exact route
  to select the producer and stamp its typed wake. The receiver re-resolves
  before acting. After a physical-residency miss, raw coordination uses the
  exact generation-stamped `PendingSpawn` or `Active` PID-directory home. It
  excludes `Moving` and falls back to static or base placement only when no
  live route exists.
  Per-table installation methods separately inject raw control senders, exact
  wake senders, source activity, the read facade, and a type-erased notify
  callback. There is no scheduler adoption of the `Moving` precursor or final
  generation-aware wake frontier. Persistent dead state, lookup-pin reuse
  fencing, and reclamation are current; resident, queue, and final arrival
  ownership remain split.
- **C3 authority:** one generation-stamped directory slot and stable
  `ArrivalCell` own admission, lifecycle, exact owner, route epoch, wake
  frontier, and reclamation pinning. The selected safe physical ingress uses
  the route mutex to gate lifecycle and lazy install, then one ingress-state
  mutex for admission, staged work, accepted and observed frontiers, wake
  state, reservations, and begun owner batches. The
  scheduler-local resident index is only an exact-generation fast path.
- **Required law:** lookup validates VM domain, PID serial, directory
  generation, lifecycle, and route epoch. `Moving` accepts only staging or
  retry. A scheduler index, resolver answer, signal target projection, or wake
  callback is never sufficient resident authority. Reclamation waits for
  lookup pins and accepted reservations. All generations terminalize before
  wrap.
- **Bridge or deletion:** retain the generation-stamped current-key backing and
  route-epoch precursor, phases, pins, and reclamation law, then replace the
  hash-map placement with the selected segmented slot and directly install the
  selected mutex cohort with complete wake and resident ownership. Delete the
  one-shot pre-wiring seed by enabling
  topology before any resident birth. Delete `MigrationOverride`, directory
  home tuples, pure-home fallback as post-spawn authority, direct
  migration-by-home routing, and stale-home forwarding. Replace the remaining
  install/set collection with one VM-owned topology capability whose
  scheduler-control and PID-arrival halves cannot be mixed.
- **Cut result:** selected multi-scheduler publication installs
  `ArrivalIngress` lazily under the cell lifecycle lock and transports one
  typed notice per nonquiet wake generation. N=1 leaves the route and ingress
  absent and uses the process's owner-local claim. `begin_migration` refuses an
  installed ingress under the same state lock until movement owns restamping
  and a consuming transfer fence. The legacy producer route remains
  default-only.
- **VM and density risk:** one-scheduler VMs retain the stable lifecycle cell but
  allocate no producer route and do not construct the inbox facade.
  Multi-scheduler storage remains sparse and VM-local; segmentation, sharding,
  packing, and reclamation are open to measurement. Same-owner send and run do
  not touch its cache lines.
- **Evidence:** `live_set.rs`, `inbox_directory.rs`, `table.rs`,
  `scheduler_set.rs`, and their reservation-failure, stale-generation,
  duplicate-seed, stale-producer, inactive movement-precursor, close, one-scheduler,
  multi-scheduler, and real-thread no-half-state tests; `cross_sched.rs`;
  `crates/dreamvm-process/tests/loom_pid_route_epoch.rs`;
  exact delivery-wake stage, repost, route-classification, and action
  conservation counters;
  `crates/dreamvm-resources/tests/loom_current_routing_wake.rs`;
  `loom_pid_directory_reclamation.rs`; the selected layout packet in
  [PID-directory and resident-layout tournament](../../perf/experiments/pid-directory-resident-layout-tournament.md);
  the selected safe physical packet in
  [ArrivalIngress physical choice](../../perf/runs/arrival-ingress-choice-2026-08-11.md).

## Message, signal, and cross-scheduler ingress

### P04. Inbox publication, NIF reservations, and owner drain (`MAPPED`)

- **Current entries:** `crates/dreamvm-process/src/inbox.rs`: `Inbox`,
  `InboxEntry`, `StagedEntry`, `StagedSignal`, `StagedToken`, `InboxProducer`,
  `NifSendReservation`,
  `InboxProducer::{stage_message, stage_priority_message, stage_message_token,
  try_stage_message_token, reserve_nif_send, stage_detached_message_token,
  stage_signal, try_stage_signal, stage_relationship_signal,
  stage_detached_signal,
  close_admission, close_and_take_staged}`,
  `NifSendReservation::{stage_trace, commit}`, and
  `StagedSignal::{exit_detached, down_detached}`;
  `Inbox::{producer, take_staged, fold_entry, ingest, close_admission,
  close_and_take_staged, push_message, push_message_with_residency,
  push_priority_message, push_priority_message_with_residency, push_signal,
  next_signal, pop_high_prio_signal, take_next_queued_signal,
  convert_signal_in_place, convert_signal_in_place_with_residency,
  convert_signal_in_place_many, restore_signal_in_place, discard_signal_slot,
  flush_first_matching_message, flush_down_signal}`;
  `crates/dreamvm-process/src/process.rs`:
  `Process::{push_signal, push_with_token, push_priority_msg_token,
  push_priority_msg_token_ref, push_with_nil_token, push_msg_token,
  push_msg_token_ref, convert_signal_in_place_with_token}`;
  `crates/dreamvm-process/src/signals.rs`:
  `SignalDispatch::{link, unlink, monitor, demonitor, send,
  deliver_exit_signal, deliver_exit_signal_with_token}` and
  `flush_down_message`.
- **Current authority:** a lazily allocated stable `InboxProducer` serializes
  cross-thread staging and close. The resident `Inbox` separately owns folded
  arrival order, priority prefix, selective-receive cursors, and signal drain.
  A NIF reservation can outlive the producer lock while preserving
  trace-before-payload order. Public resident `Inbox` and `Process` push,
  conversion, priority, and flush methods also mutate the same queues directly
  whenever a caller has `&mut Process`; those calls carry no proof that the
  staged frontier was drained first.
- **C3 authority:** `ArrivalCell` owns admission reservations and the staged
  publication frontiers or equivalent committed-work proof. The resident
  mailbox remains in `ResidentBody` and is drained only under `RunLease`. Wake
  publication follows successful stage publication and carries the accepted
  generation and route. The selected physical encoding is one mutex cohort;
  move-only wake claims and notices are prompts, while admitted NIF
  reservations and begun owner batches are the responsibilities close waits.
- **Required law:** ordinary messages and signals share arrival order; EEP-76
  priority and untrappable kill retain their defined exceptions. Close rejects
  later work and deterministically drains or retires accepted entries. Park
  rechecks the frontier after its final drain. A direct owner-local push or
  relationship mutation is legal only under `RunLease`, after reconciling
  causally prior entries from the same sender-target lane. It need not drain
  unrelated sender lanes. Flush and in-place conversion cannot erase or
  overtake an accepted entry which the operation's BEAM semantics order before
  it. Payload ownership follows the separate V1a term inventory.
- **Bridge or deletion:** replace the producer close bit and unstamped staged
  queue with the selected stable-cell mutex cohort and committed-work proof.
  Make the direct inbox and process push methods owner-private operations that
  require the reconciled resident lease, and delete any call that cannot prove
  ordering with same-lane entries which BEAM orders before it. Signal
  relationship helpers may compute effects, but may not mint a second ingress
  path.
- **Cut result:** all selected message and signal admissions construct one
  prepared owned batch. Routed work commits through the cell's
  `ArrivalIngress`; N=1 work appends to the process's sole owner-local claim.
  Both forms use `GuardedResidentStagedDrain`, restore the exact front across
  allocation or GC retry, and retire accepted entries outside the ingress lock
  on fatal close. Selected `InboxProducer`, its scalar atomics, and its direct
  drain authority are absent.
- **VM and density risk:** retain lazy producer allocation, small empty inboxes,
  and O(1) pending counts. Do not add a mandatory mutex, `Arc`, or wake atomic to
  the one-scheduler local-send path.
- **Evidence:** `inbox.rs`, `process.rs`, and `signals.rs`;
  `crates/dreamvm-process` inbox and signal unit tests, including producer
  close, NIF reservation, priority, FIFO, and selective-receive tests;
  `crates/dreamvm-sched/tests/signal_message_arrival_order.rs`;
  [ArrivalIngress physical choice](../../perf/runs/arrival-ingress-choice-2026-08-11.md),
  whose representative queue mechanics do not prove real fold or OTP signal
  effects.

### P05. Process-table delivery, signal folding, and staged wakes (`MAPPED`)

- **Current entries:** `crates/dreamvm-process/src/table.rs`:
  `ProcessTable::{prepare_nif_send, prepare_nif_callback_send,
  stage_prepared_nif_send_trace, commit_nif_send, deliver_send,
  deliver_send_prio, try_deliver_local_pid_user_fast,
  deliver_to_local_pid_routed, deliver_alias_msg_routed,
  try_route_cross_sched, route_cross_sched,
  deliver_cross_sched_via_producer, deliver_noproc_down,
  repost_routed_pid_signal, re_resolve_pid_route, post_wake, ingest,
  ingest_with_activity, fold_staged,
  ingest_by_local_key, ingest_by_local_key_and_check, ingest_and_check,
  send, deliver_routed, deliver_off_vm_send, send_with_token,
  send_msg_token_prio, deliver_external, deliver_external_alias,
  deliver_external_user_prio, wake_external_delivery, deliver_exit_reset,
  deliver_external_with_token, deliver_external_user, link,
  mark_link_priority, unlink, monitor_by_name, mark_monitor_priority,
  deliver_immediate_named_down, deliver_immediate_pid_down,
  deliver_immediate_pid_down_reason, deliver_port_badsig, monitor, demonitor,
  demonitor_without_pid, demonitor_target, flush_down, exit_process,
  take_pending_wakeups}` and the `pending_wakeups` field;
  `crates/dreamvm-sched/src/run_loop/drain.rs`:
  `Scheduler::{apply_cross_sched_signal, apply_local_cross_sched_signal,
  apply_host_op}`; `crates/dreamvm-sched/src/process_kernel.rs`:
  `ProcessKernel::apply_host_op`; `crates/dreamvm-process/src/signals.rs`:
  `SignalDispatch`; `crates/dreamvm-process/src/process.rs`:
  `Process::wake_eligible`.
- **Current authority:** resident-local delivery mutates `Process` directly
  after one physical resident-map hit and without a shared route lookup.
  Sibling send, signal, alias, immediate-DOWN, and Rustler NIF delivery resolve
  one exact route, stage through that route's producer, and post one typed wake
  carrying the same observation only after admission succeeds. Receiver
  schedulers re-resolve and classify before applying, restamping, buffering, or
  failing closed. Signal handlers still append PIDs to a table buffer that the
  interpreter and scheduler later drain into the pool. External, host,
  cross-scheduler control, and native `ProcessKernel` apply functions can still
  reach the table without the final typed ingress transaction.
- **C3 authority:** same-owner delivery uses the exact resident under
  `RunLease` after validating generation and route and reconciling causally
  prior entries from the same sender-target lane. If that resident is already
  runnable, minting the lease consumes or withdraws its queue-membership token
  before mutation and republishes exactly one token afterward. Cross-owner
  delivery uses `ArrivalCell` and the selected one-mutex ingress cohort. One
  wake frontier changes resident status and queue membership under owner
  authority.
- **Required law:** VM domain and exact PID generation are checked before local
  lookup. Stage precedes wake. A local shortcut cannot overtake earlier work
  from the same sender-target lane, including across a path or ownership
  change; it need not globally order unrelated senders. Repeated wake requests
  coalesce without losing a frontier advance or creating duplicate runnable
  tokens. Relationship commits and their immediate failure replies preserve
  source order, priority markings, sequence-trace tokens, and exactly-once DOWN
  or EXIT semantics across resident, host, and cross-scheduler callers.
- **Bridge or deletion:** remove payload-free wake forwarding,
  `pending_wakeups`, and status-plus-pool wake conventions after one resident
  wake operation handles every caller. Collapse the parallel external, host,
  cross-scheduler, and native-kernel apply fronts onto typed arrival operations;
  leave only owner-local helpers which require `RunLease` and cannot bypass
  ingress reconciliation.
- **Cut result:** selected delivery commits one arrival-owner claim and the
  exact resident `Action` after accepted publication. The owner drain folds
  message, signal, trace, relationship, and request carriers under the
  destination's complete root inventory. Park, hibernate, retry, and bounded
  service refusal restore the claim; close consumes it. The payload-free
  delivery `Wake`, `StableIngress`, and selected producer drain are deleted.
  Scheduler-only `ReleaseSuspend` and `AutoloadReady` remain typed controls.
- **VM and density risk:** keep same-owner send to one local index lookup and no
  shared-line access. Wake-frontier storage belongs to the stable
  multi-scheduler ingress allocation, not every N=1 process row.
- **Evidence:** the named methods; `crates/dreamvm-resources/tests/loom_current_routing_wake.rs`;
  `crates/dreamvm-sched/tests/cross_sched_bare_receive_wakeup.rs`;
  `crates/dreamvm-sched/tests/pinned_residency_delivery.rs`;
  [ArrivalIngress physical choice](../../perf/runs/arrival-ingress-choice-2026-08-11.md).

### P06. Cross-scheduler records and reply cells (`MAPPED`)

- **Current entries:** `crates/dreamvm-resources/src/cross_sched.rs`:
  `Channel<T>`, `Sender<T>::send`, `Receiver<T>::drain`, `CrossSchedSignal`
  variants `Send`, `Link`, `Unlink`, `UnlinkAck`, `Monitor`, `Demonitor`,
  `MonitorDown`, `Exit`, `GroupLeader`, `SystemTask`, `Wake`,
  `IntrospectRequest`, `IntrospectReply`, `CheckProcessCode`,
  `SuspendProcess`, `ResumeProcess`, `ReleaseSuspend`, `AccessTimer`,
  `SetTraceFlags`; `StagedToken`,
  `CrossSchedSystemTask`, `IntrospectItems`, `KeyListItem`,
  and `IntrospectReply::{new, deliver, take, is_delivered,
  routed_waiter_slot}`;
  `crates/dreamvm-sched/src/io.rs`: `SchedulerIo::{sched_inbox_tx,
  sched_inbox_rx, routed_pid_inbox_tx, routed_pid_inbox_rx,
  sched_inbox_notify}`;
  `crates/dreamvm-process/src/pid_route.rs`: `RoutedPidSignal` and
  `PidRouteRelation`;
  `crates/dreamvm-sched/src/run_loop/drain.rs`:
  `drain_scheduler_inbox`, `apply_cross_sched_signal`,
  `apply_local_cross_sched_signal`, and `is_forwardable_cross_sched`.
- **Current authority:** a typed exact-route MPSC lane carries only staged
  delivery wakes. One raw lane still mixes PID controls, inspection, timer,
  tracing, suspension, and external-completion wakes. Delivery
  payload variants remain in `CrossSchedSignal` as construction values but
  production routing stages them into the exact producer rather than sending
  them over the raw lane. `IntrospectReply` is a cloneable mutex cell locally
  and a routed result at N>1. No current cross-scheduler record transfers
  resident ownership.
- **C3 authority:** every PID-targeted record reserves and stages against the
  exact `ArrivalCell`; the owner drains it under `RunLease`. Reply completion
  retains requester PID and generation and wakes through the same authority.
  Scheduler-only control stays on a distinct scheduler-control lane.
- **Required law:** per-sender-target FIFO and BEAM signal priority are
  retained; unrelated senders receive no global wall-clock order. A target
  generation cannot be inferred from numeric PID coordinates. Reply delivery
  has one fill and one consuming terminal. Migration ownership is move-only,
  and its consuming transfer fence orders causally prior same-lane work before
  runnable or direct-arrival publication.
- **Bridge or deletion:** split scheduler-only control from PID ingress; delete
  the remaining raw PID-control forwarding, cloneable shared reply ownership,
  and delivery payload variants retained only as internal construction values.
  A future owner-granted transfer record must be a typed consuming capability,
  not a restored raw migration payload arm.
- **Cut result:** the selected PID-delivery lane carries only
  `ArrivalWakeNotice`. Its receiver re-resolves the exact cell and either
  installs the routed claim or restamps and reposts it. Transferable
  system-task, liveness, and introspection response routes remain valid when
  completion occurs on a different owner. Receiver shutdown returns its typed
  notices for classification rather than dropping them. Raw scheduler control
  remains distinct, and default delivery records remain cfg-isolated.
- **VM and density risk:** N=1 retains no sibling channels or reply-route maps.
  Per-request cells remain cold and bounded; no reply cell or channel handle is
  embedded in every resident.
- **Evidence:** `cross_sched.rs`, `io.rs`, and `run_loop/drain.rs`;
  `crates/dreamvm-resources/tests/loom_cross_sched_inbox.rs` and
  `loom_introspect_reply.rs`; scheduler cross-scheduler signal and process-info
  tests; `crates/dreamvm-sched/tests/pinned_residency_delivery.rs` exact-route
  terminal and no-op regressions;
  `crates/dreamvm-sched/tests/pending_spawn_control_routing.rs` exact live-home
  raw-control and substrate-query routing before static placement publication.

## External and asynchronous ingress

### P07a. Rust host effects (`CONTRACT-CLOSED`)

- **Current entries:** `crates/dreamvm-node-substrate/src/host_op.rs`:
  `HostOpSender::send`, `SendDest`, `ProcessEffectAck`, `QuiescenceAck`, and
  `HostOp` variants `Reply`, `Send`, `OffVmSend`, `LargestProcessMemory`,
  `Register`, `Unregister`, `TerminateLocal`, `BeginHostedExit`,
  `CompleteHostedExit`, `Monitor`, `CommitMonitor`, `Demonitor`, `Link`,
  `CommitLink`, `Unlink`, `MonitorNodes`, `TrapSignal`, `Exit`, `SpawnReply`,
  `ApplyMfa`, `ApplyMfaNative`, `ApplyFunNative`, `ArmNativeTimer`,
  `CommitNativeTimer`, `ArmSubstrateTimer`, `CancelNativeTimer`,
  `CancelSubstrateTimer`, `ReadNativeTimer`, `Eval`, `CancelChannelAlias`,
  `Call`, `Wait`, and `QuiescenceFence`; `crates/dreamvm-sched/src/process_kernel.rs`:
  `HostOpRouter`, `ProcessKernel::{host_op_sender, raw_host_op_sender,
  install_host_op_router, route_substrate_timer_op, take_host_ops,
  drain_host_ops, apply_host_op, accept_quiescence_fence,
  finish_quiescence_fences}`; `crates/dreamvm-sched/src/run_loop/drain.rs`:
  `Scheduler::{drain_host_ops, apply_host_op}`.
- **Current authority:** a trusted per-scheduler host channel plus router wakes
  the scheduler. Both PID effects and VM-level queries or fences share the
  enum. `ProcessKernel` and the BEAM scheduler have parallel apply paths.
  `Eval`, `ApplyMfaNative`, and `ApplyFunNative` are VM-scoped requests whose
  scheduler consumer creates a transient process; they carry no live native
  caller pid or process-owned parent continuation.
- **C3 authority:** PID-targeted effects resolve to an exact `ArrivalCell` and
  are applied under the resident `RunLease`. VM-level operations retain
  separate environment, registry, distribution, or quiescence authority and
  may only emit PID consequences through arrival admission. ADR 0045 adds one
  exact-pid process-owned apply effect for a live native caller. It carries the
  target, owned arguments, exception edge, process-owned parent continuation, and one
  terminal into that caller's resident. Off-VM and explicitly isolated eval
  remain VM-scoped operations which create a real process.
- **Required law:** `HostOpSender` keeps its VM identity capability. Send and
  relationship commit order is preserved. Acknowledgement means applied work,
  not channel enqueue. Close and reuse reject stale targets. Native
  quiescence observes accepted ingress and in-flight activation before transfer
  or teardown. Process-owned apply validates VM, pid, directory generation,
  route, resident, attachment, roots, and child terminal. It cannot resume the
  parent while a child is active or use a companion pid as caller identity.
- **Bridge or deletion:** unify the duplicated BEAM and native-kernel
  PID-effect apply contract. Replace raw per-home routing and reply cells with
  exact target capabilities. Keep non-PID operations out of the resident API.
  Narrow transient apply routes to explicit isolated and genuinely off-VM
  users after C5 supplies the process-owned parent continuation.
- **VM and density risk:** host routes, reply scopes, and fences remain per VM
  and cold. A VM without Rust hosts allocates no process-local host state.
- **Evidence:** `host_op.rs`, both scheduler apply paths, and
  `crates/dreamvm-sched/tests/host_op_cross_scheduler.rs`.

### P07b. Substrate queries (`CONTRACT-CLOSED`)

- **Current entries:** `crates/dreamvm-node-substrate/src/query.rs`:
  `SubstrateQuery` variants `RustlerNifSend`, `IsProcessAlive`,
  `CanonicalLocalPid`, `Whereis`, `BreakInfo`, `ProcessKillerList`,
  `ProcessListPart`, `SystemInfoPart`, `BreakInfoPart`, `KillProcess`,
  `Registered`, `Nodes`, `ProcessSummary`, `Memory`, `MemoryPart`, and
  `LargestProcessMemoryPart`, plus `SubstrateQuery::process_target`;
  `crates/dreamvm-sched/src/process_kernel.rs`:
  `ProcessKernel::SubstrateQueryRouter` and the native query drain and apply
  path; `crates/dreamvm-sched/src/run_loop/drain.rs`:
  `Scheduler::drain_substrate_queries` and `apply_substrate_query`.
- **Current authority:** one query channel mixes PID effects, lifecycle reads,
  resident inspection, VM-service reads, and node-wide fanout. Raw
  `process_target` routes `RustlerNifSend` by caller, routes
  `IsProcessAlive`, `KillProcess`, `ProcessSummary`, and
  `LargestProcessMemoryPart` by their PID, and leaves every other variant
  untargeted. That classification chooses a numeric scheduler home. BEAM and
  native owners still duplicate table-based apply logic. Their
  `IsProcessAlive` terminals now enter the same table-backed semantic operation
  only after local identity classification and owner routing; the local path
  retains one resident-map probe, and each runtime retains its prior nonlocal
  answer without entering resident storage. One-shot reply senders carry no
  common close terminal.
  Live proc-info, process-killer, and multipart process-list contributions now
  bind `ResidentOps` once under exclusive scheduler ownership, capture the
  existing owned PID and process-snapshot collections, and end resident
  authority before task-pool rendering. Their node-wide fanout and reply
  terminals remain unchanged.
- **C3 authority:** `RustlerNifSend` is an ordered effect from the exact caller
  lane to the target `ArrivalCell`; `KillProcess` is an exact terminal target
  effect. `IsProcessAlive` reads exact directory lifecycle and
  `CanonicalLocalPid` classifies VM identity without resident authority.
  `Whereis`, `Registered`, and `Nodes` use narrow VM services.
  `ProcessSummary` and `LargestProcessMemoryPart` use an exact-generation
  inspection `RunLease` or selected immutable snapshot. `BreakInfo`,
  `ProcessKillerList`, `ProcessListPart`, `SystemInfoPart`, `BreakInfoPart`,
  `Memory`, and `MemoryPart` use a declared VM-wide fanout and snapshot
  authority.
- **Required law:** every accepted query binds an exact query generation and
  one reply terminal. Success, stale or dead target, cancellation, receiver
  drop, scheduler close, and VM teardown consume it once. Movement buffers a
  PID target by exact VM, PID, directory generation, and route generation, not
  numeric home. Ordered effects use the same source-target lane and fence as
  related signals. Diagnostic fanout accounts for one contribution from every
  owner at its declared boundary and cannot return a plausible partial node
  view. A resident read cannot race activation, GC, close, or movement.
- **Bridge or deletion:** delete `SubstrateQuery::process_target`, raw
  `SubstrateQueryRouter` home selection, and the duplicate BEAM and native
  table-apply authorities. The enum may remain as transport only after typed
  effect, lifecycle, service, inspection, and fanout operations own routing and
  terminal reply semantics. Replace the current
  owner-local `ResidentOps::is_alive` implementation with the exact directory
  lifecycle observation; it does not justify an inspection `RunLease`. Preserve
  the live process-list semantic capture when its call-scoped implementation
  becomes a real inspection operation, without letting current-function
  rendering recover resident storage.
- **VM and density risk:** query generations, reply terminals, and fanout state
  are request scoped. No query cell, snapshot buffer, or inspection word enters
  every process.
- **Evidence:** the named production sources;
  `crates/dreamvm-sched/tests/host_op_cross_scheduler.rs` and process-info,
  break-info, memory, liveness, registration, and Rustler-send coverage.

### P07c. Host child admission and cleanup (`PRODUCTION`)

- **Current entries:** `crates/dreamvm-sched/src/spawn_child.rs`:
  `ChildPlan`, `ChildAdmission`, `ChildSeat`, pending-only `ChildReceipt`,
  `ActiveChildReceipt`, `ChildActivationClaim`, `ChildReadyClaim`, the
  sealed resident-runtime slot, and `SpawnChildRequestKind::{Admit, Activate,
  ReleaseDrive, FinishReady, Close}`; scheduler and process-kernel child
  drains; and the host-runtime native, process-home, gen-server, supervisor,
  task, and fiber adapters.
- **Current authority:** one VM-bound request capability is accepted exactly
  once and validates any issuance-time requester generation before reserving a
  PID or running the builder. The builder receives `ChildAdmission` plus an
  inert one-owner runtime receiver. It has no process services, scheduler,
  table, raw sender, registry, effect, query, or sibling-spawn authority.
  Seating publishes `PendingSpawn`, commits any declared name, then installs
  one execution owner behind a closed gate. Every later failure removes that
  exact name while closing the same generation.
- **C3 authority:** after the builder returns, one sealed runtime slot owns the
  cleanup baton. Runtime wiring installs while the generation is pending;
  owner activation publishes `Active` and returns an armed claim; consuming
  that claim opens the exact gate and supplies its wake. The same baton covers
  initialization, exact ready linking, buffered result ownership, or close.
  Successful ready-claim consumption transfers cleanup to the ordinary active
  lifecycle.
- **Required law:** cancellation before owner acceptance creates no slot.
  Error or panic before seating rolls back `Reserved`; error after seating,
  initialization failure or timeout, caller cancellation, dropped reply, or
  unclaimed cleanup enters `Closing` once. Scheduler-channel close or failed
  cleanup enqueue transfers responsibility to VM teardown. Initialization,
  requested linking, reply publication, and claim are fenced to the exact
  request and PID generation. No partial task runs and no child leaks or reaps
  twice.
- **Bridge or deletion:** whole-scheduler factories, direct supervisor
  seating, parallel BEAM and native reap paths, the second unrestricted link
  callback, and `SpawnChildLease` are deleted. The transaction exposes no
  selector, shadow backend, or stateful compatibility adapter. Broader raw
  substrate-query routing and the boxed-resident storage owner remain separate
  open C3 boundaries.
- **VM and density risk:** request, builder, initialization, reply, and cleanup
  state exist only while a host child is being created. No permanent host-spawn
  word enters ordinary process residents.
- **Evidence:** scheduler transition and source-guard tests cover request
  cancellation, exact local and routed requester observations, stale and
  foreign requester rejection, sealed-slot installation and activation,
  buffered claim loss, exact linking, generation-stale effects, and one-shot
  cleanup. Host-runtime tests cover process homes, native services,
  supervisors, timeout, initialization, typed public errors, and cancellation.

### P08. Distribution ingress and node control (`CONTRACT-CLOSED`)

- **Current entries:** `crates/dreamvm-resources/src/dist_inbox.rs`:
  `DistInbox`, `DistInboxSender::push`, `DistInboxReceiver::drain`,
  `DistInboxRouter::route`, and `DistEvent` variants `Send`, `Exit`, `Link`,
  `Unlink`, `UnlinkAck`, `MonitorP`, `DemonitorP`, `MonitorPExit`, `RegSend`,
  `NodeUp`, `NodeUpShard`, `SetGroupLeader`, `MonitorPName`, `RegExit`,
  `AliasExit`, `DemonitorPName`, `AliasSend`, `SpawnRequest`, `SpawnReply`,
  `NodeDownShard`, `BusyDistPort`, `SuspendDistSender`,
  `ResumeDistSenders`, and `NodeDown`; `crates/dreamvm-sched/src/io.rs`:
  `SchedulerIo::{dist_inbox_tx, dist_inbox_rx, dist_inbox_routes,
  dist_inbox_notify, pending_dist_replies}`;
  `crates/dreamvm-process/src/table.rs`: queues
  `pending_dist_sends`, `pending_dist_monitors`,
  `pending_off_vm_remote_channel_monitors`,
  `established_off_vm_remote_channel_monitors`,
  `pending_off_vm_remote_channel_demonitors`,
  `pending_dist_name_monitor_binds`, `inbound_dist_name_monitors`,
  `pending_dist_demonitors`, `pending_dist_links`, `pending_dist_exits`,
  `pending_dist_link_exits`, `pending_dist_relationship_noprocs`,
  `pending_dist_unlinks`, `pending_dist_spawn_requests`,
  `pending_dist_spawn_links`, `pending_dist_spawn_req_replies`, and
  `dist_spawn_cleanup`, plus the per-resident `dist_spawn_reply_state`;
  `ProcessTable::{take_pending_dist_sends, take_pending_dist_monitors,
  clear_pending_distribution_incarnation,
  queue_off_vm_remote_channel_monitor,
  take_pending_off_vm_remote_channel_monitors,
  take_pending_off_vm_remote_channel_demonitors,
  establish_off_vm_remote_channel_monitor,
  forget_established_off_vm_remote_channel_monitor,
  bind_inbound_dist_name_monitor, remember_inbound_dist_name_monitor,
  cancel_inbound_dist_name_monitor,
  cancel_inbound_dist_name_monitors_for_peer,
  take_pending_dist_name_monitor_binds, cancel_pending_dist_gen_call,
  take_pending_dist_demonitors,
  take_pending_dist_links, take_pending_dist_exits,
  take_pending_dist_link_exits, take_pending_dist_relationship_noprocs,
  take_pending_dist_unlinks, take_pending_dist_spawn_requests,
  take_pending_dist_spawn_links, take_pending_dist_spawn_monitors,
  take_pending_dist_spawn_req_replies,
  record_dist_spawn_reply_state, take_dist_spawn_reply_state,
  has_dist_spawn_reply_state, install_dist_spawn_cleanup_registry,
  dist_spawn_cleanup_registry, set_dist_spawn_cleanup_scheduler_shards,
  set_dist_spawn_cleanup_limit, dist_spawn_cleanup_limit,
  record_dist_spawn_cleanup, take_dist_spawn_cleanup,
  drop_dist_spawn_cleanup_for_node, take_dist_spawn_cleanup_quarantines,
  take_dist_spawn_cleanup_quarantine,
  dist_spawn_cleanup_peer_quarantined,
  dist_spawn_cleanup_quarantined_peers, dist_spawn_cleanup_len,
  has_dist_spawn_cleanup, resolve_dist_spawn_nodedown,
  apply_dist_spawn_request, apply_dist_spawn_reply}`;
  `crates/dreamvm-sched/src/run_loop/drain.rs`:
  `drain_dist_inbox`, `apply_dist_events`,
  `forward_dist_event_to_current_owner`, and
  `reset_distribution_incarnation`.
- **Current authority:** the distribution coordinator classifies wire input,
  chooses a scheduler inbox, and wakes it. The scheduler may forward a
  PID-targeted event after migration. Node, connection, and busy-port control
  share the same event enum but do not name one resident. Per-table outbound
  queues, scheduler reply queues, shared name and channel monitor maps,
  queued node-down spawn-monitor consequences, per-resident spawn-reply state,
  and a VM-shared late-reply cleanup registry each retain a different part of
  distribution progress and cleanup authority. Node-down currently drains
  `pending_dist_spawn_monitors` and applies each observer consequence through
  raw table mutation plus `pending_wakeups`.
- **C3 authority:** PID, alias, registered-name, and spawn-target consequences
  resolve once to exact VM-domain PID generation and enter `ArrivalCell`.
  Node and connection lifecycle remain distribution authority; their fanout
  enters each affected cell separately.
- **Required law:** wire creation and source node provenance are validated
  before local admission. Per-connection FIFO, signal ordering, node-down
  cleanup, and spawn request-reply correlation are preserved. Requester exit,
  migration, late reply, peer-incarnation reset, and node down consume link,
  monitor, alias, name-monitor, and cleanup ownership exactly once. An event
  routed before movement either stages at the stable cell or retries the new
  route.
- **Bridge or deletion:** delete scheduler-home forwarding as delivery
  authority. Split non-PID connection control from per-PID admission at the
  apply boundary. Replace process-table queues and relationship maps with typed
  connection-owned output and exact-generation arrival capabilities; retain
  cold spawn cleanup only until every request, reply, and late cleanup has one
  terminal owner. In particular, move `pending_dist_spawn_monitors` to the
  distribution owner and admit each node-down monitor result through the
  observer's exact `ArrivalCell`; apply it only under that resident's
  `RunLease`, including its one wake decision. Registered-name and alias
  resolution must not retain a stale numeric PID across close or reuse.
- **VM and density risk:** distribution state stays per VM or connection and
  absent when distribution is disabled. Fanout cost is proportional to actual
  relationships, never all resident processes.
- **Evidence:** `dist_inbox.rs`, `table.rs`, `io.rs`, `run_loop/drain.rs`;
  `crates/dreamvm-sched/tests/kernel_nodes_delivery.rs`,
  `busy_dist_port_suspend.rs`, and `busy_dist_port_monitor.rs`.

### P09. Timer arm, access, expiry, and wake (`CONTRACT-CLOSED`)

- **Current entries:** `crates/dreamvm-timer/src/lib.rs`: `TimerWheel`;
  `crates/dreamvm-process/src/table.rs`:
  `ProcessTable::{timers_mut, arm_native_timer, arm_native_timer_abs,
  arm_native_timer_with_ref, prepare_native_timer_with_ref,
  commit_prepared_native_timer, access_native_timer, has_due_timer,
  expire_timers, next_timer_deadline, arm_receive_timer, arm_await_timeout,
  arm_fiber_wake, clear_fiber_wake, cancel_receive_timer,
  cancel_receive_timer_by_local_key, cancel_receive_timer_ref,
  take_receive_timeout_resume_ip}`; `HostOp` timer variants from P07a;
  `CrossSchedSignal::AccessTimer` from P06.
- **Current authority:** each `ProcessTable` owns a timer wheel. Receive timers
  move with the lifecycle record; native and substrate timer preparation and
  access can route through host or scheduler-home control. `timers_mut` exposes
  the complete wheel, so a caller can arm, cancel, or inspect entries without
  the table's PID, migration, admission, or wake rules.
- **C3 authority:** whether physically resident-local or held by a VM timer
  service, the timer owner retains exact target PID and directory generation.
  Fire reserves arrival, stages the timeout or message in its exact source
  lane, and advances the wake frontier. Process-local receive state is read or
  changed only under `RunLease`.
- **Required law:** fire, cancel, process close, migration, and VM teardown have
  one terminal result. Stale wheel entries cannot address a reused PID. Timer
  access ordering and OTP remaining-time behavior survive migration.
- **Bridge or deletion:** remove home-derived timer access and any timer key
  whose target generation is implicit. Delete `timers_mut` in favor of typed
  receive, native, and VM-service timer operations. Non-receive timer placement
  may follow the resident or stay in a per-VM service, but either implementation
  must use exact arrival admission and the same close terminal. That physical
  choice is not an open process-authority join.
- **VM and density risk:** no timer metadata is added to a process without an
  active timer. Wheel and preparation maps remain sharded or scheduler-local;
  multi-VM timer state is never global.
- **Evidence:** `dreamvm-timer/src/lib.rs`, the table methods above,
  `crates/dreamvm-sched/tests/cross_sched_timer_access.rs` and
  `cross_sched_timer_delivery.rs`.

### P10. Socket, native-message, OS-signal, and port delivery (`CONTRACT-CLOSED`)

- **Current entries:** `crates/dreamvm-resources/src/socket_delivery.rs`:
  `SocketDeliveryRegistry`, `PendingDelivery`, `SocketDeliveryWaker`, and
  `SocketDeliveryRegistry::{register, arm, notify_passive, set_owner,
  drain_where, register_waker, waker}`, plus thread-local bridge functions
  `set_current_registry`, `clear_current_registry`, `current_registry`,
  `current_or_fallback`, `register`, `arm`, `notify_passive`, `set_owner`, and
  `waker`; `native_message_inbox.rs`: `NativeMessageInbox` and
  `NativeMessageInbox::{push, push_registered, drain_where,
  drain_registered_where}`, plus `set_current_inbox`, `clear_current_inbox`,
  `current_inbox`, `current_or_fallback`, `push`, `push_registered`,
  `drain_where`, and `drain_registered_where`; `os_signal_inbox.rs`:
  `OsSignalInbox` and
  `OsSignalInbox::{push, drain, subscribe, subscribers_for}`;
  `crates/dreamvm-process/src/table.rs`:
  `ProcessTable::{set_os_signal_inbox, subscribe_signal,
  signal_subscribers_for, prune_signal_subscriber}`;
  `crates/dreamvm-port/src/table.rs`:
  `PortTable::{drain_port_messages, take_busy_suspends,
  take_monitor_downs, close_ports_for_owner}`;
  `crates/dreamvm-port/src/port.rs`: `PortMessage`;
  `crates/dreamvm-sched/src/run_loop/drain.rs`:
  `deliver_async_io_messages`.
- **Current authority:** VM-shared registries and scheduler-local port tables
  queue external completions. `deliver_async_io_messages` drains by actual
  table residency and destructively keeps entries owned elsewhere. Ports pin
  their owner to one scheduler. Socket and native-message free functions select
  a slot-installed registry through TLS or create a per-thread fallback when no
  VM is installed; OS signals bridge through a VM registry and table wrappers.
  Per-thread fallbacks keep isolated unit calls usable, but are not an
  embedding, VM-domain, or multi-VM isolation boundary because unrelated
  off-slot callers on one OS thread share them.
- **C3 authority:** registries remain resource or port authorities until they
  resolve an exact target. Each PID-targeted completion then enters its
  `ArrivalCell`, and owner-local conversion or close occurs under `RunLease`.
- **Required law:** owner transfer, passive notifications, port exit, OS
  subscription fanout, target close, and registry teardown preserve one
  completion or one retirement. Registered names resolve at admission time.
  A stale scheduler scan cannot consume another resident's completion.
- **Bridge or deletion:** replace destructive per-scheduler residency filters
  with exact target routing. Port pinning may remain until port state has a
  selected transfer protocol, but it cannot create a parallel process
  lifecycle. Replace production `current_or_fallback` selection with an
  explicit VM capability at every embedding and native call boundary; retain a
  clearly test-only fallback if still useful. OS signals remain VM fanout, not
  one resident authority, and every subscriber delivery resolves through the
  current PID generation.
- **VM and density risk:** registry entries scale with active sockets, native
  messages, subscriptions, or ports, not all processes. A process with none of
  these features retains no new field. Separate VMs keep separate registries.
- **Evidence:** the named sources; `crates/dreamvm-resources/tests/loom_socket_delivery.rs`;
  `crates/dreamvm-sched/tests/async_io_delivery.rs` and
  `port_bif_wiring.rs`.

### P11. Trap and native completion ingress (`MAPPED`)

- **Current entries:** `crates/dreamvm-resources/src/native_trap.rs`:
  `TrapResumeSend`, `collect_resume_effects`, `stage_resume_send`,
  `submit_blocking_with`, `trap_future_with`,
  `trap_future_with_process_local_build`,
  `trap_blocking_with`, and `store_and_wake`;
  `crates/dreamvm-process/src/process.rs`:
  `Process::{has_pending_trap_interrupt_exit, settle_io_reply_on_down}`;
  `crates/dreamvm-process/src/table.rs`:
  `ProcessTable::{install_pending_trap, publish_pending_trap,
  pids_with_pending_traps}`; `crates/dreamvm-sched/src/run_loop/drain.rs`:
  `resume_completed_traps`, `resolve_ready_trap`, and
  `interrupt_trap_with_exit_signal`.
- **Current authority:** `Process` owns the pending trap and process status;
  completion slots plus socket-delivery wake machinery notify the scheduler.
  The table's pending-work index discovers candidates. Resume materializes the
  result into resident state at a scheduler boundary. Blocking submission owns
  a cancellation token, while ordinary completion polling and exit-signal
  interruption independently decide when the future, result, and worker guard
  are dropped. A synchronous I/O server DOWN currently settles its observer's
  trap reply slot at the table's signal-production sites, before the ordinary
  observer signal drain and without first withdrawing queue membership.
- **C3 authority:** the resident owns one pending completion recipe. External
  completion publishes only owned data, reserves the exact `ArrivalCell`, and
  advances wake. Poll, cancellation, result installation, GC, and close occur
  under `RunLease`.
- **Required law:** completion, cancellation, target close, panic, and drop
  retire ownership exactly once. A completion for an old PID generation cannot
  wake or install into its replacement. Publication precedes wake; re-entry
  validates VM, PID, directory, and route generation. Direct and fatal exit
  interruption match OTP trap-exit rules and cannot discard a completed result
  after its effects became accepted.
- **Bridge or deletion:** delete independent completion wake meanings and
  table candidate publication after one arrival frontier owns them. Preserve
  the synchronous I/O rendezvous result, but admit its DOWN through the exact
  observer arrival and perform `settle_io_reply_on_down` only under that
  resident's `RunLease`; signal production cannot remain an alternate queued-
  resident mutation authority. Term completion conversion is owned by V1a,
  not this row.
- **VM and density risk:** pending trap state remains lazy and indexed. No
  polling scan over all processes and no fixed native spill is added to every
  resident.
- **Evidence:** the named sources;
  `crates/dreamvm-sched/tests/async_bif_trap.rs` and
  `pending_trap_resume.rs`; the trap ownership row in the term inventory.

### P12. Fiber and transient apply completion (`CONTRACT-CLOSED`)

- **Current entries:** `crates/dreamvm-sched/src/fiber.rs`:
  `spawn_fiber`, `spawn_fiber_with_opts`,
  `Scheduler::{track_pending_fiber_bootstrap,
  finish_pending_fiber_bootstrap, reap_pending_fiber_bootstrap}`, and the
  `pending_fiber_bootstraps` registry;
  `crates/dreamvm-sched/src/process_kernel.rs`: `NativeFiber`,
  `NativeFiberEntry`, `NativeFiberRegistry`, and
  `ProcessKernel::{spawn_fiber, drive_fibers, resolve_fiber_wake}`;
  `crates/dreamvm-sched/src/run_loop/drain.rs`:
  `drain_fiber_apply_cancels`, `poll_fiber_trap`, `resolve_fiber_wake`,
  `deliver_fiber_eval_return`,
  `deliver_fiber_eval_raise`, `route_transient_apply_result`, and
  `route_transient_apply_exception`; `crates/dreamvm-sched/src/io.rs`:
  `ApplyResultRoute`, `FiberResolverPayload`, and
  `FiberResolvedOperation`; `crates/dreamvm-process/src/process.rs`:
  `FiberPark` and `FiberDeliver`; `crates/dreamvm-process/src/table.rs`:
  `pending_fiber_apply_cancels` and
  `ProcessTable::take_pending_fiber_apply_cancels`.
- **Current authority:** `ProcessKernel` separately owns native fibers, while
  `Process` owns BEAM-visible park and delivery state and `SchedulerIo` owns
  transient apply routes. The BEAM scheduler also owns pre-bootstrap deposit
  tokens and a pending cancellation queue. Fiber polling and drop are pinned
  to one scheduler thread, but options, bootstrap claim or reap, apply-route
  completion, and native-registry lifetime are separate transitions.
  `Desire::Eval` parks the fiber while a new transient BEAM process runs; it is
  current isolated behavior, not same-pid execution.
- **C3 authority:** one boxed `Fiber` resident owns the BEAM lifecycle and
  parked continuation. A specialized attachment store may retain the external
  stack payload under one exact VM, PID, directory, and attachment generation.
  That payload pins transfer and final-thread destruction when required, but
  only `RunLease` may mutate resident state. Explicit isolated completion still
  returns through exact arrival admission and wake. ADR 0045's ordinary fiber
  apply requires a process-owned parent continuation before BEAM can become
  the active mode of the same resident and pid; it does not install a parallel
  resident attachment.
- **Required law:** final-thread polling and drop remain enforced. Every route
  carries VM and PID generation. Completion, exception, cancellation, process
  exit, route loss, and VM teardown consume one owner. A pinned external fiber
  cannot become a second resident lifecycle or enter `FlightOwner`. Loss of a
  route endpoint is recoverable while the final thread remains alive. Loss of
  that final thread requires its owner to close admission, terminalize the
  resident, and poll or destroy the attachment there before exit. A generic
  recovery scheduler cannot perform that terminal action or resurrect it. No
  fiber-stack value is treated as a GC root; every BEAM value retained across
  apply is owned and published. Cancellation never abandons an active child
  and resumes the fiber.
- **Bridge or deletion:** replace the current parallel keys with the selected
  one-to-one resident and attachment-generation association. Close first
  prevents new attachment effects, then makes bootstrap finish or reap,
  pending-cancel drain, apply-route retirement, and final-thread fiber drop
  terminals of that association. Delete direct process mutation from a fiber
  registry or route-map consumer and prevent spawn options from creating a
  second resident lifecycle. Replace ordinary transient `Desire::Eval` only
  after the same-resident parent continuation passes; retain a separately
  named isolated operation where its helper semantics are required.
- **VM and density risk:** external stacks and route cells exist only for
  fibers or transient calls. Ordinary BEAM processes keep no fiber pointer or
  fixed completion allocation.
- **Evidence:** the named sources; `crates/dreamvm-sched/tests/fiber_effects.rs`,
  `fiber_integration.rs`, and `fiber_thread_pin.rs`.

## Runnable publication, ownership, and control

### P13. Status, queue membership, wake, notify, and source activity (`MAPPED`)

- **Current entries:** in the default runtime,
  `crates/dreamvm-interp/src/lib.rs`: `Wake`, `Wake::{plain, preflipped}`, and
  `ProcessBifCtx` fields `table`, `wakeups`, and `signal_wakeups`;
  `crates/dreamvm-process/src/process.rs`:
  `ProcessStatus` and `Process::wake_eligible`;
  `crates/dreamvm-process/src/table.rs`: `pending_wakeups` and
  `ProcessTable::{take_pending_wakeups, restore_wakeups_buffer,
  expire_timers, take_receive_timeout_resume_ip}`;
  `crates/dreamvm-sched/src/pool.rs`:
  `PreparedDirectTaskAdmission`, `SeatedDirectTask`,
  `Pool::{prepare_direct_task_admission, enqueue, enqueue_front, insert_parked,
  dequeue, reenqueue, park, wake, wake_preflipped}` and its
  `in_queue` membership set;
  `crates/dreamvm-sched/src/beam.rs`: default-only `Scheduler` fields
  `wakeups_scratch` and `signal_wakeups_scratch`, plus
  `Scheduler::{wake_for_signal, resume_after_timeout, sync_task_priority,
  set_process_priority}`;
  `crates/dreamvm-sched/src/run_loop/mod.rs`:
  `Scheduler::schedule_timer_wake`;
  `crates/dreamvm-sched/src/run_loop/drain.rs`:
  `drain_table_signal_wakeups`, `unpark_if_pending_inbox`, and
  `route_fiber_trap_wake`; `SchedulerIo` notify fields. In the selected
  runtime, `crates/dreamvm-sched/src/resident_store.rs` owns
  `PendingResidentKind::Action` and its exact resident index, while
  `crates/dreamvm-sched/src/process_kernel.rs` folds stable ingress under the
  leased owner and consumes the resulting resident disposition;
  `crates/dreamvm-resources/src/cross_sched.rs`:
  `CrossSchedulerActivity::{record, snapshot}`.
- **Current authority:** in the default runtime, runnable status, pending wake
  vectors, run-queue
  membership, queue tokens, exact-route staged-delivery wakes, raw completion
  wakes, Tokio notification permits, and source quiescence generations are
  separate facts. Exact wakes revalidate directory generation, route epoch,
  state, and producer, but queue membership still does not encode a monotonic
  arrival frontier and only coalesces duplicates.
  Interpreter slot vectors, scheduler scratch buffers and drains, signal
  wakes, timer-expiry wakes, and preflipped priority wakes each perform part
  of the status-to-queue transition. In the selected runtime those raw scratch
  fields and drains are absent: shared run-loop arms call cfg-specific helpers
  whose selected forms accept only empty legacy results, and the exact
  resident `Action` plus its status-derived lease disposition own runnable
  publication. `RunResult::ResidentActionWait` reports retained selected work
  without claiming quiescence. `resume_after_timeout` separately consumes the
  table's resume IP and edits the task continuation, while
  `set_process_priority` mutates process flags and then synchronizes the
  separately owned task priority. Parentless direct admission now retains pool
  map capacity before process admission and pushes its crossbeam token last,
  but status, task storage, membership, and deque publication are still
  distinct statements. Crossbeam exposes no capacity reservation for that
  final push, so this precursor does not establish the final C3 queue flip.
- **C3 authority:** one owner-local queue-membership field and one monotonic
  arrival-to-drain frontier in the selected one-mutex ingress cohort determine
  runnable publication. A move-only wake claim and queued notice are only
  prompts. `RunLease` is minted only after the owner has reconciled
  ingress and consumed or withdrawn the one queue-membership token. Lease
  release parks, closes, transfers, or republishes one token.
- **Required law:** stage-before-wake, drain-before-park, no double queue token,
  no lost frontier advance, and no runnable publication before migration or
  close reconciliation. Signal, timeout, and priority wakes converge on the
  same exact-generation operation while preserving priority and whether the
  status transition was already performed. Timeout continuation consumption
  and process-to-task priority synchronization occur under the same resident
  lease and cannot race close, movement, or queue publication.
  Same-owner delivery to an already runnable target either withdraws its token
  before mutation and republishes once, or stages locally until ordinary
  dequeue. It never mutates a still-queued resident.
  Applied-quiescence compares source generations only after routed consequences
  are visible.
- **Bridge or deletion:** selected production has removed
  `ProcessBifCtx::{wakeups, signal_wakeups}`, both scheduler scratch buffers,
  and their raw drains in favor of the resident `Action` authority. The
  default runtime retains those vectors and cfg-isolated take/restore helpers.
  Delete its `pending_wakeups`, `CrossSchedSignal::Wake`, stolen-token repair,
  and duplicate status-plus-membership transitions only after one default wake
  operation is authoritative. Fold
  `resume_after_timeout`, `sync_task_priority`, and `set_process_priority` into
  lease-scoped continuation and queue-policy operations over the joined
  resident. Retain notifies as hints only.
- **Cut result:** selected accepted and observed frontiers now live in the
  ingress or owner-local batch, and the process-held claim plus resident
  `Action` is the one owner-side drain authority. Publication becomes visible
  before source activity advances, and activity advances before the wake
  callback. This preserves the applied-quiescence marker order while keeping
  notifications as hints. N=1 allocates no shared route or wake state.
- **VM and density risk:** same-owner run and wake avoid a shared atomic. Source
  activity cells stay one cache-line-separated vector per scheduler set, not
  per process and not host-global.
- **Evidence:** the named sources;
  `crates/dreamvm-resources/tests/loom_current_routing_wake.rs`;
  `crates/dreamvm-process/tests/loom_pid_route_epoch.rs` and
  `loom_decoupled_inbox.rs`;
  `crates/dreamvm-sched/tests/pinned_residency_delivery.rs` exact-route wake
  regressions; scheduler authority conservation counters; scheduler
  bare-receive wake tests; the process-priority
  scheduling tests in `beam.rs` and
  `crates/dreamvm-sched/tests/fairness_oracle.rs`;
  [ArrivalIngress physical choice](../../perf/runs/arrival-ingress-choice-2026-08-11.md).

### P14. Demand and owner-granted transfer (`CONTRACT-CLOSED`)

- **Current entries:** `crates/dreamvm-resources/src/owner_grant.rs`:
  `DemandCell`, `DemandTable`, `DemandTicket`, and
  `DemandCell::{publish, offer, accept, cancel_open, cancel_accepted,
  begin_flight, complete_flight, begin_closing_flight,
  complete_closing_reusable, complete_closing_terminal,
  fail_after_recovery, close_permanently}`;
  `crates/dreamvm-resources/src/owner_grant_runtime.rs`:
  `OwnerGrantSet`, `VmGrantAuthority`, `HomeGrantAuthority`,
  `DestinationLifecycleAuthority`, `DemandPermit`, `OfferedGrant`,
  `AcceptedGrant`, `FlightOwner`, `RecoveryOwner`, `SourceRecovery`,
  `TerminalCleanup`, and
  `HomeGrantAuthority::{publish_demand, offer, accept, begin_transfer,
  complete_flight, restore}` plus
  `VmGrantAuthority::{close_destination, take_recovery}`,
  `TerminalCleanup::finish`, and `Drop` for `DemandPermit`, `OfferedGrant`,
  `AcceptedGrant`, `FlightOwner`, `SourceRecovery`, and `TerminalCleanup`.
- **Current authority:** the production-safe capability substrate owns demand,
  grant, flight, recovery, and destination-close transitions for generic `T`.
  Drop of pre-flight capabilities cancels the exact generation; drop of a
  flight or taken recovery deposits its physical owner in the destination's
  bounded recovery slot. Permanent close distinguishes an accepted source from
  an in-flight owner, and `take_recovery` chooses source restoration or terminal
  cleanup. No production scheduler calls it. It cannot prove that `T` is the
  one resident or publish a runnable token.
- **C3 authority:** the owner-grant set transfers the sealed boxed resident
  after the source consumes its accepted grant, local resident owner,
  `ResidentQuiescence`, applicable sender-target transfer fence, and exact
  extraction capabilities in one transition. Destination install consumes the
  flight owner, reconciles `ArrivalCell`, route epoch, ingress, and wake, and
  only then publishes queue membership.
- **Required law:** VM, PID, directory, route, demand, and grant generations
  match. Destination demand is coalesced and non-wrapping. `InFlight` has one
  physical owner and bounded non-failing recovery. Cancellation advances only
  its exact open or accepted generation. Closing flight recovery can finish
  only through `TerminalCleanup::finish`; dropping any recovery token
  re-deposits the same owner. Endpoint close never means process death for a
  movable resident. A pinned resident never enters flight. Its final-thread
  owner must terminalize and destroy the attachment before thread exit; generic
  recovery may receive only the movable residue after that terminal.
- **Bridge or deletion:** wire the substrate into fresh placement, pull, push,
  and offline evacuation. Seal the resident payload type and make quiescence,
  transfer-fence consumption, destination close, `take_recovery`, source
  restore, terminal finish, and all cancellation drops part of the VM teardown
  ledger. Delete the thief path only after recovery and density evidence pass.
  No Boolean or reusable snapshot may substitute for a consuming authority.
- **VM and density risk:** one-scheduler VMs allocate no owner-grant set.
  Topology arrays and one recovery slot per destination are VM overhead and
  must be charged. No grant, demand, or recovery word enters every resident.
- **Evidence:** the named sources;
  `crates/dreamvm-resources/tests/loom_demand_cell.rs`,
  `loom_owner_grant_runtime.rs`, and `loom_run_transfer_lease.rs`;
  [owner-granted balancing tournament](../../perf/experiments/owner-granted-balancing-tournament.md)
  and [owner/run-transfer lease tournament](../../perf/experiments/run-transfer-lease-tournament.md).

### P15. Task, resident, queue, and execution ownership (`CUTOVER-COMPLETE`)

- **Current entries:** `crates/dreamvm-sched/src/process_kernel.rs`:
  `ProcessKernel` and its exact resident selection and composite-close paths;
  `crates/dreamvm-sched/src/resident_store.rs`:
  `ResidentStore`, `ResidentBody`, `ResidentExecution`, `RunLease`, intrusive
  run lanes, and exact close transactions;
  `crates/dreamvm-sched/src/beam.rs`: `Scheduler`, `DirectSpawnError`, and the
  scoped Store-backed test observations;
  `crates/dreamvm-sched/src/host_attachment.rs`:
  `HostAttachmentStore`, `HostAttachmentKey`, and
  `PreparedHostAttachment`;
  `crates/dreamvm-process/src/resident_ops.rs`:
  `ResidentOps::take_native_mailbox_message`;
  `crates/dreamvm-interp/src/lib.rs`: `ProcessBifCtx::resident_ops`;
  `crates/dreamvm-rust-process/src/host.rs`:
  `DriveRustProcess::drive` and the private ResidentOps-driven host core;
  `crates/dreamvm-sched/src/task.rs`: `Task`;
  `crates/dreamvm-sched/src/run_loop/mod.rs`:
  `ReservedBeamProcess`, exact active-BEAM scopes, and
  `Scheduler::{try_spawn, try_spawn_module_arc, spawn, spawn_module_arc,
  run_one}`.
- **Current authority:** `ProcessKernel` owns `ProcessState` and one
  scheduler-local `ResidentStore`. The Store owns each boxed `ResidentBody`,
  its exhaustive execution kind, BEAM Task, exact queue membership, and
  intrusive lane links. Every BEAM slot and every native drive or terminal
  operation uses an exact `RunLease`. Process BIF and hosted Rust callbacks
  receive only call-scoped `ResidentOps`; native-host driving takes an owned
  message and trace token without exposing storage. Exact-generation host and
  fiber registries own external payloads, while composite close validates and
  consumes the Store, attachment, startup cleanup, directory, and `+P` join.
  Raw scheduler table accessors, `Pool`, task-map lookup, and table-backed
  callback binds are deleted.
- **Cut result:** `ProcessKernel` now owns `ProcessState` and `ResidentStore`.
  The Store owns the boxed body, exhaustive execution association, BEAM task,
  pending indexes, and intrusive lane membership. Production raw table
  accessors, `Pool`, `PriorityQueue`, task-map lookup, and table-backed
  `ResidentOps` binds are deleted. Every BEAM slot is selected and driven by an
  exact `RunLease`; native attachment drive leases a parked resident and
  restores it without BEAM-lane admission.
- **C3 authority:** one scheduler-local `ResidentStore` owns the complete
  process as one exact stable slot and boxed-body cohort with one exhaustive
  execution kind: post-seat `PendingSpawn`, `Taskless`, lazy out-of-line
  `Beam`, active `RustHost`, or active `Fiber`. Pending BEAM owns the moved
  `SpawnIntent`; pending Rust hosts and fibers own the exact attachment plus
  their closed activation, generation, and cleanup baton. The real task owns
  async, yielding, native-recursion, generated, and JIT resume state; there is
  no generic native, parked-parent attachment, or standalone continuation arm.
  The local exact-generation cohort owns one queue membership. One
  non-cloneable thread-bound `RunLease` is the sole mutable
  execution, collection, inspection, close-preparation, and
  transfer-quiescence borrow. Exact-generation host or fiber attachment stores
  may pin opaque payloads without owning another resident lifecycle.
- **Required law:** a PID generation has at most one resident box and one queue
  membership state. Minting `RunLease` consumes or withdraws that membership,
  and release publishes at most one replacement. `RunLease` excludes a second
  activation, GC, inspection, close, or transfer. Same-owner lookup avoids the
  shared directory. Public scheduler and BIF APIs receive narrow operation
  capabilities; none can turn a table borrow into an untracked resident lease.
- **Bridge or deletion:** complete. The narrow service boundary and Store-backed
  callback projections replace raw scheduler table access. The separate task
  map, pool lanes, compatibility authority mints, parked-parent attachment
  precursor, and compiled layout and transfer tournament kernels are deleted.
  Read-only stopped snapshots remain separate from live resident authority.
- **VM and density risk:** charge box allocation, local index buckets, queue
  membership, and first-destination cache or NUMA touches. Do not add stable
  shared-owner access to each local slot. Preserve lazy rare process state.
- **Evidence:** the named production sources;
  `crates/dreamvm-sched/tests/gc_root_observation.rs`;
  the two historical selection documents cited in P14.

### P16. Scheduler control and process-control signals (`CONTRACT-CLOSED`)

- **Current entries:** process-control variants in `CrossSchedSignal`:
  `SystemTask`, `IntrospectRequest`, `CheckProcessCode`, `SuspendProcess`,
  `ResumeProcess`, `ReleaseSuspend`, `AccessTimer`, and `SetTraceFlags`;
  `crates/dreamvm-process/src/table.rs`:
  `ProcessTable::{suspend_target, resume_target, release_suspends_by,
  release_suspend_of, release_remote_suspends_by, suspend_on_dist_port,
  resume_dist_port}` and the `dist_port_suspends` reverse index;
  `crates/dreamvm-sched/src/run_loop/drain.rs`:
  the `SuspendProcess`, `ResumeProcess`, and `ReleaseSuspend` arms of
  `apply_local_cross_sched_signal`; `crates/dreamvm-sched/src/beam.rs`:
  `Scheduler::{set_process_priority, online_scheduler_count, is_online,
  request_global_halt}`;
  `crates/dreamvm-sched/src/environment.rs`: `SharedHaltCell` and
  `SharedHaltCell::{request, get, is_pending}`;
  `crates/dreamvm-sched/src/scheduler_set.rs`:
  `SchedulerSet::{build_with_online, notify, into_schedulers}`.
- **Current authority:** PID controls share the cross-scheduler signal lane.
  Table methods directly maintain per-process suspend counts, reverse
  suspender relationships, distribution-port park sets, status, and pending
  wakeups. Cross-scheduler apply arms route replies and repeat those mutations.
  Scheduler reported-online state, notify handles, and halt state are VM or
  scheduler-set authority. `set_process_priority` is another direct
  process-control front: it mutates resident flags and the separate scheduler
  task without a typed resident lease. Every physical scheduler drives its
  complete event loop regardless of its reported online state.
- **C3 authority:** each PID control enters the exact `ArrivalCell` and is
  applied under `RunLease` or terminal close authority. Scheduler topology and
  halt remain VM authority; they initiate placement or close transactions but
  do not mutate resident state directly.
- **Required law:** suspend, system task, inspection, trace, timer, and close
  order against earlier ingress. A future online-enforcement transition cannot
  park while owned runnable or control work remains. Ordinary suspends and busy-dist-port
  holds remain independent, each release is exact and idempotent, and the final
  release publishes one wake through the common frontier. Priority changes
  serialize with activation and queue placement, preserving the OTP priority
  chosen for the next scheduling decision. Halt publication cannot strand
  accepted ingress or owner-grant recovery.
- **Bridge or deletion:** split scheduler-set control from PID control at the
  type boundary. Replace table-level suspend, resume, release, and dist-port
  status mutation, plus scheduler-level priority mutation, with lease-scoped
  control operations and typed port authority. Remove PID mutation from
  topology and halt code. Define the exact final control drain which licenses
  scheduler park and VM join.
- **VM and density risk:** topology and halt cells are one per VM. Scheduler
  flags and notifies are one per scheduler. No control word is added to every
  process unless it is part of the selected resident membership field.
- **Evidence:** the named sources;
  `crates/dreamvm-sched/tests/schedulers_online_park.rs` and
  `shutdown_live_set.rs`.

### P17. Pinned admission-home placement and later transfer (`MAPPED`)

- **Current entries:** `crates/dreamvm-process/src/table.rs`:
  `ProcessTable::{try_spawn_beam, try_spawn_beam_from, try_spawn_beam_link,
  publish_spawn_intent, take_spawn_intent, pids_with_spawn_intents}`;
  `crates/dreamvm-sched/src/run_loop/drain.rs`:
  `drain_spawn_intents`; `crates/dreamvm-sched/src/pool.rs`:
  owner-only `PriorityQueue` operations and `RunQueueObserver`;
  `crates/dreamvm-sched/src/scheduler_set.rs`: fixed-home construction and
  run-queue observation wiring; `MigrationOverride` and its prepared fresh-set
  token in `crates/dreamvm-resources/src/cross_sched.rs`.
- **Current authority:** typed BEAM admission publishes a child and its indexed
  intent together. Spawn-intent drain constructs the task on that admitting
  scheduler, prepares a static override when the physical home differs from the
  base PID resolver, activates exact lifecycle state, and publishes the
  owner-only run-queue token last. No sibling can remove that token. Pull, push,
  fresh-child rehoming, split-record handoff, transit buffering, and offline
  evacuation are absent. A scheduler above the reported online count continues
  its complete event loop and admits local descendants.
- **C3 authority:** the destination publishes demand; the source owner selects
  and seals one resident only after accepting the exact grant. The source
  consumes resident quiescence and the applicable causal transfer fence with
  that grant. A move-only flight owner transfers the box. Destination
  installation advances route, reconciles prior same-lane control and arrival
  work, then publishes one runnable state.
- **Required law:** current admission exposes neither half-installed resident
  state nor a route that disagrees with physical placement. Static overrides
  are published only for non-base homes and removed on exact exit. The later
  movement cut uses one generation and recovery protocol. Close racing movement
  chooses one terminal owner. Source or
  destination loss has bounded recovery. Spawn-intent task creation is the
  `PendingSpawn` resident transition; route publication, placement choice, and
  runnable publication cannot expose a process with only one half of its
  resident state installed. Generation exhaustion disables movement, not local
  execution.
- **Bridge or deletion:** replace the static `MigrationOverride` only when the
  joined directory and resident authority can publish exact initial placement.
  Make `drain_spawn_intents` consume the same sealed resident admission. Add
  later movement only through the consuming owner-grant transfer; do not restore
  raw queue removal, a placement selector, split pack/install calls, or a
  type-erased resident payload.
- **VM and density risk:** preserve a zero-allocation and zero-shared-line local
  run path. Charge demand tables, recovery slots, boxed resident movement,
  destination cache warming, and pinned residue. Placement policy may evolve
  later without changing ownership protocol.
- **Evidence:** the named sources;
  [scheduler migration](../scheduler/scheduler-migration.md);
  `crates/dreamvm-sched/tests/pinned_spawn_placement.rs`,
  `pinned_residency_delivery.rs`, `pinned_residency_source_guard.rs`, and
  `shutdown_live_set.rs`.

## Inspection, collection, close, and teardown

### P18. Inspection and garbage collection (`CUTOVER-COMPLETE`)

- **Current entries:** `CrossSchedSignal::{IntrospectRequest,
  IntrospectReply, CheckProcessCode, SystemTask}` and `IntrospectReply` from
  P06; `crates/dreamvm-sched/src/run_loop/drain.rs`:
  `reap_taskless_introspect`, `drain_taskless_process_work`,
  `route_introspect_reply_back`, `serve_parked_check_process_code_requests`,
  and `serve_introspect_from_task`;
  `crates/dreamvm-sched/src/root_inventory.rs`: `RootScope`,
  `RootInventory`, and `LegacyRootsetAdapter`;
  `crates/dreamvm-sched/src/process_kernel.rs`:
  `split_task_gc_owner`, `split_taskless_gc_owner`, and
  `collect_taskless_process`; `crates/dreamvm-sched/src/run_loop/mod.rs`:
  `plan_running_gc_roots`; `crates/dreamvm-process/src/table.rs`:
  `ProcessTable::{push_pending_introspect, pids_with_pending_introspect,
  route_or_deliver_introspect_reply, process_snapshot,
  process_summary, memory_stats,
  authority_observation, take_authority_observation,
  cross_scheduler_activity_observation,
  take_cross_scheduler_activity_observation}`;
  `crates/dreamvm-sched/src/crashdump.rs`:
  `Scheduler::{drain_crashdump_requests, local_crashdump_snapshot,
  crashdump_current_functions}`;
  `crates/dreamvm-host-runtime/src/native_validation.rs`:
  `validate_native_registrations` and `validation_caller`;
  `crates/dreamvm-sched/src/beam.rs`:
  `Scheduler::{render_process_snapshot, fill_quiescent_crashdump,
  process_table, process_table_mut}`.
- **Current authority:** the scheduler coordinates separate table and pool
  borrows for running inspection and GC. Taskless inspection and collection
  use process-kernel owner-absence proofs. Routed replies wake trapped callers
  through separate registries. A table pending-work index publishes inspection
  candidates, reply code chooses a local cell or routed signal, and live table
  accessors coexist with stopped diagnostic and counter snapshots.
  The BEAM and native-only `process_summary` query consumers now enter resident
  storage once through `ResidentOps` and return its owned typed summary; the
  underlying table projection is crate-private. Fixed-owner routing precedes
  that owner-local read. This is the future inspection-operation
  surface, but its current table-backed implementation is not yet an exact
  query-generation lease. `memory_stats` still scans the entire local resident
  map and its callers aggregate scheduler results into a node-wide view. That
  aggregate read carries no inspection lease.
  Cooperative live crashdump contribution is narrower: its scheduler-owner
  boundary binds `ResidentOps` once, obtains owned PID and process snapshots,
  drops resident authority, and derives current functions only from those PIDs
  plus the scheduler-local task pool. The separately named quiescent
  convenience snapshot retains shared table reads for a stopped scheduler and
  is not the live request path.
  Terminal boot-wedge rendering also requires exclusive `&mut Scheduler`
  ownership after a scheduler step returns. It binds `ResidentOps` once,
  captures owned PID, name, status, queue, and message facts, drops resident
  authority, and then derives execution diagnostics only from those PIDs plus
  the task pool. Its broader process-info clone is bounded to the terminal path
  and creates no resident cache or steady-state observation.
  Boot-time native registration validation now binds `ResidentOps` once and
  takes the existing owned resident-PID snapshot before borrowing atom and ETS
  state. It preserves the former table iteration order and `ac_tab` access
  behavior. The snapshot transiently clones one PID per boot-time resident,
  retains none, and runs once before readiness rather than in a scheduler loop.
  Live break-menu process-list contributions now require exclusive
  `&mut Scheduler`, bind `ResidentOps` once, and preserve the existing two-pass
  owned PID and process-snapshot capture before resolving current functions
  from the task pool. This covers proc-info, process-killer, and multipart
  process-list consumers without changing their fanout authority.
- **Cut result:** Store field-exhaustiveness and `ResidentBody` execution
  exhaustiveness jointly mint root authority only while the exact resident is
  leased. `ProcessState` contributes only its separately exhaustive detached
  state and timer roots. Running BEAM, parked, taskless, diagnostic, and memory
  consumers use scoped Store operations and return owned values; no task map,
  raw table borrow, or alternate taskless mutation authority remains.
- **C3 authority:** `RunLease` is the only authority for running and stopped
  inspection, root enumeration, GC, and taskless resident mutation. Reply
  publication returns through the requester's exact `ArrivalCell`.
- **Required law:** inspection never races activation, close, or transfer.
  Root inventory remains exact across moving collection. Target death resolves
  each accepted request once. Requester close retires the result without
  waking a reused PID. A stopped snapshot cannot be taken from a live owner, and
  a diagnostic or observation accessor cannot mint resident mutation or reset
  shared counters while siblings still publish. A process summary names the
  exact observed generation. A memory snapshot runs at an owner-safe point and
  combines one contribution per scheduler without racing activation or close
  or double-counting a resident across owner tables.
- **Bridge or deletion:** make `RunLease` the root-scope mint and delete the C1
  compatibility mint, separate taskless mutable path, and cloneable reply-cell
  ownership once every caller uses the selected authority. Replace the pending
  publish and route conventions with exact request capabilities; separate
  stopped snapshots and observation reads from live `ProcessTable` access.
  Preserve the cooperative crashdump and terminal wedge diagnostic owned
  semantic snapshot boundaries when their current `ResidentOps`
  implementations become real inspection `RunLease` operations; do not let
  current-function or caller rendering reacquire resident storage.
  Preserve the native-validation owned PID capture when that call-scoped
  implementation becomes a real inspection operation; do not let protected
  ETS reads recover resident storage.
  Preserve the live break-menu process-list owned capture when its call-scoped
  implementation becomes a real inspection operation; do not let task-pool
  rendering recover resident storage.
  Replace the table-backed `ResidentOps::process_summary` implementation with
  an exact-generation inspection operation. Replace `memory_stats` with
  owner-safe snapshots or maintained counters whose aggregation protocol
  accounts for movement.
- **VM and density risk:** root and inspection storage are activation or
  request scoped. No permanent root vector, native spill, or inspection cell
  is added to every process.
- **Evidence:** the named sources;
  `crates/dreamvm-sched/tests/process_info_cross_oracle.rs`,
  `process_info_blocked_states_oracle.rs`, `oracle_gc.rs`, and
  `gc_root_observation.rs`; the process-summary unit test in `table.rs` and
  host-op memory aggregation coverage in `host_op_cross_scheduler.rs`;
  cooperative crashdump reply and quiescent-projection coverage in
  `crashdump.rs` and `crashdump_populate.rs`; local, fixed-owner, offline-owner,
  absent, and stale summary-query coverage; the resident-ops
  source guard.

### P19. Process close and resource cleanup (`CUTOVER-COMPLETE`)

- **Current entries:** `crates/dreamvm-sched/src/process_kernel.rs`:
  `ProcessKernel::{exit_process, terminate_process,
  reap_failed_process_home_spawn,
  reap_failed_hosted_service_start}`; `crates/dreamvm-sched/src/beam.rs`:
  `Scheduler::{terminate_process, reap_failed_process_home_spawn,
  reap_failed_hosted_service_start}`;
  `crates/dreamvm-sched/src/run_loop/exit_policy.rs`:
  `close_owned_ports`, `close_owned_ports_with_reason`,
  `cleanup_owned_ets_tables`,
  `cleanup_owned_resources`, and `terminate_process_immediately`;
  `crates/dreamvm-port/src/table.rs`:
  `PortTable::{close_port, remove_port, close_ports_for_owner}`;
  `crates/dreamvm-process/src/table.rs`:
  `ProcessTable::{exit_process, remove_process_halted}` and producer closure
  from P04.
- **Current authority:** production terminal selection belongs to
  `ProcessKernel` and consumes one exact Store lease through the common
  lifecycle walk and the attachment, startup, placement, and resource cleanup
  joins. Scheduler entry points supply environment-owned cleanup before that
  composite close. The standalone `ProcessTable` owns only its reference
  backend rows and consumes the same common walk without becoming a production
  scheduler authority.
- **Cut result:** production has no table-only exit caller. One composite
  terminal path prevalidates the exact attachment, resource owner, startup
  ticket, and external cleanup, consumes the selected lease into close, marks
  the process `Exited` before body destruction, and settles directory death and
  `+P` release. It contains destructor panics until the lifecycle obligation is
  complete. Standalone `ProcessTable` exit remains only the layer-6 reference
  backend.
- **C3 authority:** one terminal owner consumes close authority mutually
  exclusive with a live `RunLease` or resident flight. It closes arrival
  admission, waits for or classifies accepted reservations, drains or retires
  accepted work, tears down resident and external owners, removes queue
  membership, publishes dead, and finally permits reclamation.
- **Required law:** close is idempotent, generation-aware, and ordered after
  accepted ingress. Link, monitor, name, alias, timer, port, ETS, socket,
  native-resource, fiber, trap, and admission terminals occur exactly once.
  A queued wake notice owns its exact old-cell lifetime pin and route and wake
  stamp. After close terminalizes that cell, the notice is inert and releases
  only its own pin. Movement holds the episode. Finish installs the destination
  route and rearms the same wake generation under the route and ingress locks.
  The armed claim then captures and posts a current-route replacement before
  eventual resident and runnable publication. A stale stamp cannot target a
  fresh cell.
  Migration-close races select one terminal home. Construction rollback uses
  the same terminal ledger as ordinary exit, and every owned port closes before
  resident reclamation without duplicating monitor-down or exit delivery.
- **Bridge or deletion:** make raw `ProcessTable::exit_process` incapable of
  leaving scheduler-owned state. Merge native, BEAM, failed-start rollback, and
  port-owner teardown into one resident close transaction with typed optional
  subsystem hooks; keep standalone port EOF as resource authority that emits
  its PID consequence through the same close or arrival front.
- **VM and density risk:** cleanup indexes remain proportional to owned
  resources and relationships. Ordinary residents do not acquire empty
  per-subsystem owner records merely to simplify close.
- **Evidence:** the named sources;
  `crates/dreamvm-sched/tests/kill_trap_parked_no_continuation.rs`,
  `monitor_link_signal_battery.rs`, and `shutdown_drain.rs`;
  [ArrivalIngress physical choice](../../perf/runs/arrival-ingress-choice-2026-08-11.md).

### P20. Applied quiescence, scheduler shutdown, and VM teardown (`CONTRACT-CLOSED`)

- **Current entries:** `crates/dreamvm-node-substrate/src/host_op.rs`:
  `QuiescenceAck` and `HostOp::QuiescenceFence`;
  `crates/dreamvm-resources/src/cross_sched.rs`:
  `CrossSchedulerActivity`; `crates/dreamvm-sched/src/environment.rs`:
  `SharedHaltCell` and `Environment::halt_cell`;
  `crates/dreamvm-sched/src/beam.rs`:
  `request_global_halt`, `apply_kernel_shutdown_hooks_bounded`, and
  `begin_shutdown_drain`, plus `graceful_shutdown_pending`;
  `crates/dreamvm-sched/src/process_kernel.rs`:
  `apply_kernel_shutdown_hooks_bounded` and `begin_shutdown_drain`;
  `crates/dreamvm-sched/src/run_loop/exit_policy.rs`:
  `deliver_node_teardown`; `crates/dreamvm-sched/src/scheduler_set.rs`:
  `SchedulerSet::into_schedulers`; `Drop for ProcessTable`;
  `crates/dreamvm-host-runtime/src/scheduler_runtime.rs`:
  `SchedulerRuntime::{quiesce, quiesce_state, shutdown,
  shutdown_with_timeout, stop_and_join, stop_siblings_and_join,
  release_runtime}` and `Drop for SchedulerRuntime`;
  `crates/dreamvm-host-runtime/src/embed.rs`:
  `Vm::{stop, stop_blocking}` and `Drop for Vm`;
  `crates/dreamvm-host-runtime/src/native_embed.rs`:
  `Vm::{stop, stop_blocking}` and its implicit `SchedulerRuntime` field drop;
  `crates/dreamvm-host-runtime/src/blocking.rs`: `run` at the synchronous stop
  boundary; `crates/dreamvm-cli/src/daemon_cmd.rs`:
  `drive_scheduler_until_signal`, `drain_on_signal_shutdown`,
  `run_until_signal`, and `ShimSiblings::shutdown`.
- **Current authority:** halt state is VM-shared, while each scheduler drains
  local process, host, distribution, timer, port, resource, and fence work.
  `SchedulerRuntime` separately implements a host-ingress quiescence fence,
  graceful bounded shutdown, immediate stop-and-join, sibling joins, Tokio
  runtime release, and a Drop fallback. Embedded and native `Vm` wrappers choose
  graceful async or synchronous stop versus immediate drop. The CLI owns a
  parallel signal, deadline, wake, bounded-join, and detach sequence. Table drop
  releases admission counts but is not a complete process or VM teardown
  protocol. The host-runtime bounded drain now calls
  `graceful_shutdown_pending` under exclusive scheduler ownership. That poll
  preserves application-controller precedence, completes its `ac_tab` PID
  snapshot, then binds `ResidentOps` once and carries only an owned
  `ResidentExitWatch` into the decision. Shared live-set membership keeps local
  pending, active, and exiting publications and sibling residents pending until
  exact removal without retaining resident authority or state between polls.
- **Cut result:** each scheduler owner recovers any unwind-abandoned resident,
  snapshots its Store live set, and applies composite close to every resident
  on the home thread. It retains the chronologically first panic until every
  selected resident has been attempted. Host and fiber attachments are
  terminalized and destroyed before the owner thread exits. VM-level service
  fences and worker joins remain outside `RunLease` and keep their existing
  facade-specific owners.
- **C3 authority:** VM teardown consumes one VM terminal ledger. It closes new
  external ingress, drains the source and wake frontiers, consumes or recovers
  every outstanding resident-quiescence, owner-grant, flight, recovery, and
  terminal-close authority, and only then releases directories, registries,
  schedulers, attachments, notice transport, and the VM identity domain.
- **Required law:** a quiescence acknowledgement covers work ordered before
  its marker and all routed consequences. Scheduler endpoint close does not
  imply process close for movable residents. Before a final thread exits, it
  closes admission and terminalizes every thread-affine host or fiber resident,
  then polls, drops, or destroys each attachment on that thread. Only movable
  residue may transfer to generic recovery. No PID slot is reclaimed while an
  accepted arrival, lookup pin, flight owner, reply, timer, or external
  completion can still name it. Async cancellation, synchronous stop, Drop,
  CLI signal teardown, scheduler panic, and deadline expiry all transfer one
  teardown owner and join or explicitly terminalize every worker; no path
  silently substitutes thread detachment for VM reclamation. Abrupt OS-thread
  disappearance without its finalizer terminalizes the VM or host process; it
  is not recoverable in process.
  Every cell terminalizes first. While the VM retains the sole strong transport
  root, it calls `NoticeTransport::shutdown()`. That call returns typed notice
  batches, which the scheduler classifies outside lane locks. Only then does
  the VM drop the root. Terminal old-cell notices are inert and release only
  their exact pins. A live `Posted` notice is never silently dropped.
- **Bridge or deletion:** define one teardown ledger spanning native and BEAM
  runtimes and make `SchedulerRuntime`, both `Vm` facades, blocking stop, and
  CLI teardown consume it. Remove table-drop admission repair as an ordinary
  lifecycle path and prohibit worker drop or CLI detachment as a substitute for
  resident close. Keep VM-level fences outside `RunLease`, but make their PID
  consequences use it. Preserve the graceful-shutdown poll's owned exit-watch
  boundary when the live set becomes the final exact directory lifecycle; do
  not recover owner-local resident storage after the `ac_tab` snapshot.
- **VM and density risk:** teardown bookkeeping is VM and scheduler scoped and
  may grow with live work only. It adds no normal-slot check beyond the
  existing shared halt and source-frontier observations.
- **Evidence:** the named sources;
  `crates/dreamvm-sched/tests/shutdown_drain.rs` and
  `shutdown_live_set.rs`;
  `crates/dreamvm-sched/tests/cross_sched_bare_receive_wakeup.rs` selected
  close-and-shutdown arrival retirement;
  `crates/dreamvm-host-runtime/src/scheduler_runtime/shutdown_order_tests.rs`;
  host-runtime lifecycle tests and scheduler-set ownership documentation;
  [ArrivalIngress physical choice](../../perf/runs/arrival-ingress-choice-2026-08-11.md).

## Unsafe and feature-gate ledger

These are the unsafe process or resident seams after the C3 cut. Term-family
and native-code emission unsafe are owned by their separate inventories.

| Seam | Gate | Current safety claim | C3 disposition |
| --- | --- | --- | --- |
| `unsafe impl Send for Scheduler` in `crates/dreamvm-sched/src/beam.rs` | Always compiled, locally allowed under crate-level `deny` | The complete scheduler moves `ProcessKernel`, `ResidentStore`, boxed tasks and their raw heap terms, I/O, ports, and attachments as one exclusive graph before the Store claims its home thread; it is not `Sync`. A claimed live graph never moves again. | Retained with the joined ownership graph and move-before-first-run tripwire. A fully drained empty fixture may return only after its owner thread joins. It grants no independent resident movement. |
| `unsafe impl Send for ProcessKernel` in `crates/dreamvm-sched/src/process_kernel.rs` | Always compiled, locally allowed | The complete kernel moves its Store, raw term roots, and exact host and fiber attachment registries once before the Store claims its home thread; it is not `Sync`. | Retained for the complete graph only. Native owners cannot move independently or become a parallel resident owner. |
| `unsafe impl Send for FiberFuture` in `crates/dreamvm-fiber/src/future.rs` | Always compiled, locally allowed | The complete unclaimed scheduler may move before first run. Store home claim then keeps fiber boot, poll, close, and drop on the final scheduler thread. | Retain only for the external fiber stack owner, with the same thread-pin proof. It never grants resident mutation or migration. |
| Arena resident construction and result installation in `dreamvm-process` and `dreamvm-sched` | `unsafe-arena` | Local annotations call process-arena allocation or install already-resident results while the scheduler owns the process graph. | C3 exposes resident collection only under exact `RunLease` root authority. C1 replacement evidence remains fresh and separate. |

The relevant feature boundaries are:

- `dreamvm-process/unsafe-arena` and `dreamvm-sched/unsafe-arena`, off by
  default in those internal crates and subject to ADR 0009;
- `dreamvm-process/term-heap-kernel-migration` and
  `dreamvm-sched/term-heap-kernel-migration`, the temporary whole-stack term
  vertical rather than a per-process mode;
- `dreamvm-sched/balancing-tournament`, a direct-crate shadow only; the
  completed PID-layout and run-transfer tournament kernels are deleted while
  their durable reports remain;
- `dreamvm-sched/unsafe-jit`, which does not restore the deleted raw
  fast-resume or quiet-state probes; and
- `fault-inject` and `test-observability`, which compile race hooks or counters
  out of ordinary production builds.

## Cut status and remaining work

The production cut closes the allocation transaction, typed host-child seat,
Store-backed PID consequences, exact local timer application, host and fiber
association, lease-scoped roots and inspection, and unified resident close.
Raw table, task-map, run-queue, and partial terminal bridges are deleted.

The remaining ADR 0043 work is owner-granted live movement. It must seal one
complete boxed resident as the transfer payload and join demand, consuming
resident quiescence, causal transfer fences, bounded recovery, routing, ingress
reconciliation, and runnable publication from P14. A pinned host or fiber
attachment remains ineligible until its final thread terminalizes it; generic
recovery cannot take that payload.

Broader VM teardown continues to own external service fences and worker joins
outside `RunLease`. Its PID consequences use composite resident close, but this
does not claim a universal policy object across every embedding facade.
Physical directory layout, sender-lane algorithms, resident packing,
attachment mobility, placement heuristics, NUMA policy, host-wide sharing,
mailbox placement policy, and further scheduler tuning remain continuation
work. None may restore a second resident or runnable-work authority.

## Maintenance rule

Any new path which can publish PID work, change process status, enqueue or
remove a runnable token, retain a request or reply for a PID, inspect or collect
a resident, move it, or close it must update this inventory in the same commit.
It must either consume the selected authority or add an explicit open join and
deletion owner. A new numeric-PID map, independent wake meaning, scheduler-home
hint used as authority, or low-level close bypass is a C3 regression.
