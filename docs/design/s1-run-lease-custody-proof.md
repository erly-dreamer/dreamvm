# S1: the run lease is the custody proof

Status: design for [ADR 0059](../decisions/0059-run-lease-custody-proof.md)
(Proposed). Date: 2026-10-18.

## Outcome

A scheduler proves that it owns a resident once, when it mints the
`RunLease`. Every later step inside that slot (projection, ResidentOps call,
same-owner peer access, settlement, restore, close) relies on the lease and
does not consult the PID directory. The directory remains the authority for
what other threads can observe and do: cross-owner routing, staging,
lifecycle publication, and movement.

The proof becomes structural. A move-only `ResidentGenerationClaim`, minted by
the directory when a generation is first seated, lives inside the resident
body. Every directory lifecycle transition of that generation (close, halt
close, owner transfer) consumes or mutably borrows the claim. Whoever holds
the body therefore holds the only key to the directory row, and the
scheduler-local mirror of that row cannot go stale behind the holder's back.

Measured on the 2026-10-18 attribution run (OTP 29.0.1 fixtures, both
binaries, instructions:u):

| per op | baseline | tip | S1 target |
| --- | ---: | ---: | ---: |
| directory generation reads, gen_server call | 0 | 45.2 | 0 |
| `ActiveBeamResidentScope::prevalidate`, gen_server call | 0 | 20.1 | 0 (local debug assertion) |
| directory generation reads, ring hop | 0 | 5.8 | 0 |
| route resolutions, `erlang:yield/0` round trip | 0 | 2 | 0 |
| `Pid::local_parts`, gen_server call | 68.8 | 99.4 | at most 69 |
| custody instructions, gen_server call | 2.2k | 142.8k | under 10k |
| custody instructions, ring hop | 87 | 11.7k | under 1k |

## What custody protects

ADR 0043 states the law: no scheduler mutates a process that exited, moved,
or had its generation reissued between observation and use, and a peer is
held exclusively while its inbox or control state is mutated. Today that law
is enforced by re-proving the resident against the shared directory at every
transition. One proof (`ResidentStore::prevalidate_extracted_route_with_runtime`,
`crates/dreamvm-sched/src/resident_store.rs:8093`) is a SipHash index probe,
six arena field compares, a `ResidentKey` decode through the VM identity
lifecycle (`arc_swap` load), `attachments_match`, a sharded-`RwLock` route
resolution with a second per-cell `RwLock`, and `validate_fresh_route`. It
costs about 630 instructions. Most of these proofs are `.expect(...)`
assertions: the code already treats their failure as impossible.

The S1 claim is that the law holds by construction for a leased resident and
for every same-owner peer reached through that lease, so the re-proofs can be
deleted rather than made cheaper.

## 1. Proof-site inventory

"Directory" means a read of shared `PidDirectory` state (shard lock, route or
generation lookup, or arrival-cell read). "Local" means scheduler-owned arena
and index state only. Verdicts assume the invariants in section 2 and the
claim in section 3.

### A. Acquisition (one proof per lease; becomes local)

| Site | Checks | Protects against | Verdict |
| --- | --- | --- | --- |
| `dequeue` -> `prevalidate_dequeue` (`resident_store.rs:7589`, `:7945`), via `current_address_and_route_with_runtime` (`:5296`) for the head and each rotated slot | local slot coordinates, membership, gap; directory route and epoch | dequeuing a resident the directory no longer routes here | Keep the local half. The directory half is redundant: the queued body holds its claim, so no transition could have happened (I2, I3). |
| `lease_pid`, `lease_exact`, `lease_observed` (`:5518`, `:5534`, `:5550`) via `observe_with_route` (`:5357`) | same, by pid | same, for out-of-slot settlement re-leases (signal drain, pending send, process-BIF settle; about 130 call sites across `process_kernel/kernel/*`) | Same. These are the bulk of the 45 reads per gen_server call. |
| `lease` / `prevalidate_lease_with` (`:7674`, `:7689`) | `prevalidate_address` (`:8038`) then `current_address_with_runtime` | same | Same. |
| `lease_pending_activation` (`:5566`) | the `PendingSpawnActivation` shard guard | activation racing exit or reuse | Keep. The activation token is already a held proof and does not re-read. |
| `lease_selected_closing`, `lease_deferred_selected_closing` (`:7749`, `:7771`) | the prepared closing resident and its `ResidentCloseClaim` (`prevalidate_closing_installed`, `:8194`) | leasing a closing resident by pid | Keep. Closing state is already proved by a held claim. |

### B. In-lease projections and dispositions (become debug assertions)

| Site | Checks | Verdict |
| --- | --- | --- |
| `RunLease::prevalidate_armed_with_runtime` (`:9626`), from `with_active_beam_owner` (`:9653`) and every `with_*_gc_scope` projection | local coordinates plus `ResolvedPidRoute::revalidate_current` (cell `RwLock`, `crates/dreamvm-process/src/live_set.rs:1568`) and `validate_fresh_route` (`:5252`) | Redundant. The lease owns the body and its claim; nothing else can change the cell (I3, I6). Delete the directory half and the retained route. |
| `RunLease::prevalidate` (`:11096`), from `with_exact_resident` (`:10073`), `admit_beam_child` (`:10603`), `with_peer_mut` (`:10781`), `finish_parked` (`:10906`), `finish_queued` (`:10949`), `restore_origin` (`:10969`) | full `prevalidate_extracted` (directory) plus local asserts | Redundant at restore too: the doc comment's "runs again when it is restored" re-checks state only this lease could change. Local `assert_eq!`s become `debug_assert_eq!`. |
| `RunLease::prevalidate_pinned_activation` (`:11114`) | activation token | Keep (token, no re-read). |
| `RunLease::prevalidate_close` (`:11055`) | full proof before a close | Redundant: close consumes the claim (section 3), which is the proof. |
| `ActiveBeamResidentScope::prevalidate` (`:11444`), called by `prepare_pending_pid` (`:11677`), `prepare_postlease_reconcile` (`:11714`), `with_peer_process_address_mut` (`:11820`), `with_stopped_send_peer_terms` (`:11916`), `with_peer_body_mut` (`:11980`), `with_two_peer_bodies_mut` (`:12014`), `admit_selected_local_beam_child` (`:12080`), `admit_selected_dist_spawn_child` (`:12211`) | `directory_generation_with_runtime` (shard lock, SipHash, cell lock: the measured `generation_key`, `live_set.rs:829`), key decode, slot fields, attachment keys | Redundant. This is the 20 per gen_server call. It re-proves the current resident before touching a peer; the current resident cannot have changed. |
| `ActiveBeamResidentScope::prevalidate_close` (`:11386`), from `write_exact_process_by_status` (`process_kernel/callbacks.rs:774`) and `owner_exit.rs:5364`, `:5434`, `:5536` | same | Redundant for the same reason. |
| `ResidentBody::attachments_match` inside the local proof (`:987`) | host and fiber attachment keys name this pid generation | Redundant after acquisition: attachments change only through the lease (`host_attachments`, `fibers` are scheduler-local). Keep once at acquisition as a debug assertion. |

### C. Same-owner peers (become local)

| Site | Checks | Verdict |
| --- | --- | --- |
| `writable_address_with_runtime` (`:5388`, `:5419`) | index, prepared-close probe, then `current_address_with_runtime` (route resolution) | Keep the index lookup and the prepared-close probe (local). The route resolution is redundant: a seated peer's directory row is as stale-proof as the current one (I3, I9). |
| `PeerWithdrawal::new_with_runtime` (`:12468`) | `prevalidate_address_with_runtime` (route resolution) | Redundant. Keep membership flip to `Leased` (I8). |
| `PeerWithdrawal::prevalidate` (`:12749`) from `finish` (`:12539`, `:12557`, `:12614`) | `prevalidate_extracted_with_runtime` (route resolution) | Redundant. The withdrawal holds the peer's body and claim. |
| `PeerWithdrawal::restore` (`:12769`) | `prevalidate_extracted_with_runtime` | Redundant. |
| `PeerPairWithdrawal::new` (`:12265`, `:12273`, `:12274`), `prevalidate_leasable` (`:12305`), `restore_one` (`:12394`, `:12399`) | two route resolutions per side | Redundant. |
| `ActiveBeamResidentScope::read_peer_body` (`:11507`) and `RunLease::read_peer_body` (`:10727`) | `prevalidate_address_with_runtime` | Redundant. |
| `RunLease::address_by_pid` (`:10653`) via `store.observe` | route resolution | Redundant; use the local writable lookup. |

### D. Identity re-addressing through ResidentOps (becomes bound)

| Site | Checks | Verdict |
| --- | --- | --- |
| `ResidentOps::addresses_current` (`crates/dreamvm-process/src/resident_ops.rs:1142`), used by `read_process` / `write_process` (`:1116`, `:1129`) and the current-only mailbox and signal ops (`resident_ops/ops_mailbox.rs:129`, `:174`, `:193`, `:218`; `ops_signals.rs:56`) | decode the argument pid through the VM lifecycle (`arc_swap`) and compare with the bound current pid | Redundant for current-only ops: their only caller passes the current pid (`crates/dreamvm-interp/src/lib.rs:17779`, `:20228`, `:20269`, `:20302`, `:20424`, `:22085`). Drop the `pid` parameter. For generic pid ops, compare identity without the lifecycle load (I7). |
| `ActiveBeamResidentScope::addresses_pid` / `addresses_key` (`resident_store.rs:11413`, `:11422`) and `visit_any_process*` (`:11518` to `:11600`) | second decode of the same pid or key on the scheduler side | Redundant for the current resident (the backend gets a direct `visit_current`). Kept for peers, where the pid is foreign input. |
| `ResidentOps::validate_current` (`resident_ops.rs:1060`) | binding-time check that pid and key name the seated row | Keep: it runs once per binding. It becomes a claim-identity equality. |

### E. Directory reads that stay

| Site | Why it stays |
| --- | --- |
| `withdraw_migration` (`resident_store.rs:3759`), `restore_migration` (`:3944`, `:4019`), `finish_migration_installation` (`:4142`, `:4108`), `ProcessKernel::begin_resident_owner_transfer` (`process_kernel/kernel/owner_transfer.rs:11`) | Movement changes the directory row. Under S1 it consumes the claim instead of a fresh `ResolvedPidRoute`, which also removes the lookup at the source. |
| cross-owner delivery (`ProcessState::prepare_resident_delivery_route` in `crates/dreamvm-process/src/table.rs`, `ResolvedPidRoute::open_arrival_ingress`, `live_set.rs:1530`) | The target is owned elsewhere; staging needs the arrival cell, not custody. |
| host-child requester witness (`crates/dreamvm-sched/src/spawn_child.rs:97`, `:1038`) | Cross-thread request observation of another generation. Not custody of the leased resident; out of scope. |
| closing-claim proofs (`prevalidate_closing_installed`, `prevalidate_closing_extracted`, `prevalidate_closing_claim`, `:8194` to `:8340`) | Local plus `matches_resident_close` against a held `ResidentCloseClaim`; no lookup. Unchanged. |

## 2. Invariants, verified

| # | Invariant | Evidence | Holds? |
| --- | --- | --- | --- |
| I1 | The store and every lease are confined to the scheduler home thread. | `RunLease` holds `&'store mut ResidentStore` and `PhantomData<Rc<()>>` (`resident_store.rs:8693`); `require_home()` gates every store entry point; retirement asserts the home thread (`:8680`). | Yes |
| I2 | Residency changes only by owner-granted transfer of a non-leased resident, on the owner thread. | **"Fixed residency" is false as stated.** Offline evacuation (`owner_transfer.rs:610`, home at or above `online_schedulers`) and explicit binding nominations (`owner_transfer.rs:589`) are production movement. Both call `withdraw_migration`, which requires `Parked` or `Queued` membership (`resident_store.rs:3791`) and `&mut ResidentStore`, so neither can overlap a lease. The directory side, `begin_owner_migration`, has one production caller (`owner_transfer.rs:117`). | Yes, refined |
| I3 | A seated generation's directory lifecycle (close, halt close) changes only on the owner thread inside that resident's lease. | Production close claims: `prepare_selected_resident_close` (`table.rs:9486`), called from `prepare_selected_owner_exit` inside `lease.with_exact_resident` (`owner_exit.rs:1254`); `remove_process_halted` (`table.rs:16243`) calls `begin_close_for_vm_halt` (`table.rs:16316`) inside `lease.with_exact_resident` (`process_kernel/kernel/exit.rs:1942`). `ProcessTable::drop` (`table.rs:13282`) closes table-backend residents only, with no store lease alive. Sched-direct claims are test-only (`owner_exit.rs:6215`, `resident_store.rs:11079`, `:12628`). **Halt close is not test-only**: only the sched-direct helper is. **This holds by convention, not type**: `claim_resident_close`, `claim_resident_close_with_lifecycle`, and `claim_resident_close_for_vm_halt` are `pub` on a shared `Arc<PidDirectory>` (`pid_directory.rs:592` to `:640`), and `begin_close_for_vm_halt` takes a bare pid with no generation (`:586`). | Yes, not enforced |
| I4 | `PendingSpawn -> Active` happens only by the owner, under a pinned activation. | `prepare_pending_spawn_activation` holds the shard write guard through publication (`live_set.rs:843`); sched consumes it under `lease_pending_activation`. | Yes |
| I5 | Route enablement and initial routes change only during stopped scheduler-set assembly. | `enable_inbox_routes` (`pid_directory.rs:291`); `publish_initial_resident_routes` (`crates/dreamvm-sched/src/beam.rs:5436`) under stopped assembly. | Yes |
| I6 | Cross-thread producers never change a cell's phase, generation, or epoch. | `open_arrival_ingress` sets only the `OnceLock` ingress after revalidating (`live_set.rs:1530`); staging mutates the ingress, not the cell. Phase changes are `begin_close` (`live_set.rs:684`), activation, and route migration (`:945` to `:1139`), all covered by I2 to I5. | Yes |
| I7 | The VM identity domain cannot terminalize while a store retains its runtime owner. | Dropping the last `VmIdentityRuntimeOwner` terminalizes (`crates/dreamvm-term/src/vm_identity.rs:2676`, `:2706`); the store retains one (`resident_store.rs:4397`). A store without one (`runtime_owner: None`, `:4353`) falls back to the lifecycle load. | Yes when retained; S1 requires it for production stores |
| I8 | A peer is exclusively held while mutated. | `PeerWithdrawal::new_with_runtime` flips membership to `Leased` and takes the body under the whole-store borrow (`resident_store.rs:12505`). | Yes |
| I9 | The scheduler mirror (`slot.directory_generation`, `slot.route_epoch`, membership) equals the directory for every seated slot. | Derived from I2 to I6: every writer of either side runs on the owner thread through store methods. No audit exists today. | Yes, unaudited |

What S1 adds to make I3 and I9 structural is section 3. Nothing else needs
to change for the invariants to hold.

## 3. Types

### `ResidentGenerationClaim` (dreamvm-process)

```rust
/// The owner's half of one published PID generation.
///
/// Minted once, when the directory publishes the generation for its first
/// seated owner. Not `Clone`. `Send`, so owner transfer can carry it.
pub struct ResidentGenerationClaim {
    cell: GenerationCellClaim, // private cell pin plus home and epoch
}
```

- **Mint.** The reservation's publication returns it
  (`PreparedProcessPublication::publish`, `live_set.rs:1868` to `:1913`, and the
  `PidDirectory` wrappers). Pending-spawn activation and assembly route
  seeding take `&mut ResidentGenerationClaim`.
- **Close.** `PidDirectory::claim_resident_close(claim, pid)` and its admitted
  or VM-halt variants consume the exact claim and return a
  `ResidentCloseClaim`. The pid qualifies the claim's immutable cell identity;
  it cannot select another generation.
- **Move.** `begin_owner_migration(&mut claim, pid, destination, fence)`
  replaces the fresh `ResolvedPidRoute` argument. The claim stays inside the
  whole resident flight, and the source or destination restamps it in place.
- **Read.** `home()`, `route_epoch()`, and `generation()` read the held claim;
  only its owner changes home and epoch. `has_staged_arrival()` reads its
  ingress without a route lookup.
- **Delete.** Production pid-only close, halt-close, and movement mutation
  entry points go. Observation-only directory entry points do not grant
  resident authority.

Density: one `Arc` pointer plus 4 bytes per resident body. The directory entry
already retains the cell, so this adds a strong count, not an allocation.

### The body owns the claim; the lease owns the body (dreamvm-sched)

`Process` holds the optional live claim while seated; a prepared terminal
instead holds its `ResidentCloseClaim`. Every place that holds a body (arena
slot, `RunLease`, peer withdrawal, flight owner, recovery) therefore holds
its exact live or closing authority. `RunLease::route`
(the retained `ResolvedPidRoute`) is deleted; the claim answers
`has_current_staged_arrival` (`process_kernel.rs:1698`,
`run_loop/mod.rs:6286`).

During owner transfer, `ResidentBodyOwnerTransfer` keeps the claim inside its
whole flight. `begin_owner_migration` borrows that claim and restamps its
source epoch after the directory enters `Moving`. The destination installs
the original body before restamping the same claim's home at activation;
refusal returns the joined flight and movement guard for source restoration.
The guard's standalone `Drop` leaves `Moving` fail-closed because it cannot
reseat a claim still held by a separate surviving flight. Queue closure,
refusal, and halt drain all retain joined custody and use explicit restore or
terminal retirement. An exhausted source epoch selects ordinary
`system_limit` owner exit while the body is still seated, before withdrawal.

- **Acquisition.** `dequeue`, `lease`, `lease_pid`, `lease_exact`: index,
  slot generation, membership and gap (local), then extraction. The body's
  claim is the directory proof. `debug_assert!` that
  `slot.directory_generation == claim.generation()` and
  `slot.route_epoch == Some(claim.epoch())`.
- **Projection and restore.** `with_active_beam_owner` and the `with_*_scope`
  family run without `prevalidate_armed_with_runtime`. `RunLease::prevalidate`
  becomes `debug_assert_local()`. Restore and finish keep their fallible
  local prevalidation of neighbours and allocation (ADR 0043's
  prevalidate-then-commit law) and drop the directory read.
- **Close.** A selected owner exit borrows `ProcessState` and its current
  `Process` together through `ResidentOwner`:

  ```rust
  fn with_resident_and_state_mut<R>(
      &mut self,
      pid: &Pid,
      visit: impl FnOnce(&mut ProcessState, &mut Process) -> R,
  ) -> Option<R>;
  ```

  `prepare_selected_resident_close` completes fallible alias detachment
  preparation first, then takes the claim from that same process under the
  held alias lock. Sched implements the callback only for the current
  resident. The table backend uses the same `Process` claim slot.
- **Peers.** `writable_address`, `PeerWithdrawal`, `PeerPairWithdrawal`, and
  `read_peer_body` use the index and slot only. The withdrawal still flips
  membership to `Leased` and restores or republishes exactly one token, so
  ADR 0043's queue law is unchanged.

### ResidentOps bound to the current process (dreamvm-process, dreamvm-interp)

- Current-only operations drop their `pid` argument:
  `install_current_receive_candidate(target)`,
  `advance_current_receive_candidate(candidate)`,
  `try_remove_tokenless_current_receive(candidate)`,
  `current_has_unscanned_message()`, `current_has_pending_signal()`, and the
  rest of the `exact_current_*` family. The interpreter call sites in section
  1D change mechanically.
- The backend gains `visit_current(&self, ...)` and `visit_current_mut(&mut
  self, ...)`. The sched implementation is `visit(self.process)`: no key
  decode, no `addresses_key`, no dyn pid lookup.
- `addresses_current(pid)` for generic pid operations becomes
  `pid.same_internal_identity(current.pid)` (new in `dreamvm-term`'s `Pid`
  wrapper, `crates/dreamvm-term/src/identity.rs`): id, serial, and internal
  origin `same_vm` pointer equality, without the `accepts_local_identity`
  lifecycle load. I7 justifies skipping the load for the bound current pid.
  This is a `dreamvm-term` wrapper method, not a fork of the `erly-symbols`
  identity type (ADR 0004).
- `CurrentResident` construction takes `&ResidentGenerationClaim` and
  asserts its pid once (`validate_current`). There is no other constructor.

### Why no path can act on a resident without the proof

- Mutable resident access exists only through a body. Bodies live in the
  arena (reachable only through `&mut ResidentStore`, which a lease
  monopolises) or in a holder that already withdrew them.
- Directory transitions of a seated generation need its claim, and the claim
  is in the body.
- Peers are bodies too, so a peer borrow carries the peer's claim.
- The claim is not `Clone`, cannot be minted outside publication, and is
  consumed by close or borrowed by movement. A test can still fabricate a
  scenario only by going through publication.

## 4. Failure modes

| Event | What happens under S1 |
| --- | --- |
| Concurrent close from another thread | Not expressible: close needs the claim, which is in the leased body. Today's pin test (a directory close while armed, in `resident_store.rs` tests) becomes a compile-fail test. |
| Own exit or `exit/1` | Owner exit under the lease consumes the claim into `ResidentCloseClaim`; unchanged sequencing. |
| `exit(Pid, kill)` or a link exit from another scheduler | Staged into the target's `ArrivalIngress` (I6). The owner folds it at its next drain under a lease and closes through the claim. |
| Signal or message from another scheduler | Staged; `has_current_staged_arrival` reads the claim's ingress. No phase change, so no proof is needed. |
| Distribution arrival | The router stages through `open_arrival_ingress` like any cross-owner producer. Same as above. |
| Native frame (Rust host, fiber, generated code) | Attachments are scheduler-local and keyed by pid generation; they change only through the lease. Fibers still poll on the final thread (ADR 0033); S1 does not move anything. |
| GC | Runs inside the lease projection. `validate_gc_root_authority` (`resident_store.rs:9526`) is root authority, not custody, and stays. |
| Trace from another thread | Trace changes arrive as `publish_selected_trace_change` signals and VM-global epochs. Neither touches the directory row. |
| `process_info` from another thread | An introspection request signal (`admit_next_selected_introspect`); the owner answers under its lease. ADR 0043 already places `ProcessSummary` under `RunLease`. |
| VM halt | The halt walk leases each resident and closes it through its claim. |
| Offline evacuation or binding transfer | The claim moves with the body through `FlightOwner`; movement restamps the unique claim's epoch, and destination installation restamps its home before execution. A non-leased resident is required, as today (I2). |
| Panic inside a projection or peer visit | `RunLease::drop` restores the body (with its claim) as `RecoveryPending`; `PeerWithdrawal::drop` restores the peer body. Conservation: claims seated equals generations live. |
| Scheduler teardown | Store retirement consumes each body's claim through the ordinary close; `ProcessTable::drop` does the same for table-backend residents. |
| Identity domain terminalization | Excluded while the store retains a runtime owner (I7). A production store without one is a construction error. |

## 5. ADR

[ADR 0059](../decisions/0059-run-lease-custody-proof.md), Proposed. It
clarifies ADR 0043's acquisition and disposition sentences, adds the
generation claim, and records that "stale cached process context" in the
[runtime delivery plan](../plans/runtime-architecture-ceiling-removal.md)
does not describe a lease-held claim.

## 6. Test plan

Each item names what a missed revalidation would look like.

1. **Mirror audit (property).** A test-observability
   `ResidentStore::audit_directory_mirror()` resolves every seated slot's
   pid through the directory and asserts generation, epoch, home, and phase
   equal the slot and claim. It is a test oracle on test builds only; no
   production path consults it. A `proptest` model drives one store with
   2 to 8 residents, always including one Async Rust host and one fiber,
   through random sequences of seat, dequeue, same-owner
   send, link, monitor and demonitor, exit, kill by staged signal,
   withdraw and restore migration, halt, and panic injection, calling the
   audit after every step and at every lease release. A transition that
   bypasses the claim fails the audit at the next step. This lands first and
   is green before any proof is deleted, so it pins I9 independently of S1.
2. **Deleted proofs are covered by the audit.** No shadow of a deleted proof
   runs at its old site. The mirror audit (item 1) checks after every step
   that no transition bypassed the claim, which is the property every deleted
   proof asserted. The cutover is direct, with no transitional scaffolding.
3. **Compile-fail (UI stage).** A directory close without a claim; cloning a
   claim; constructing `CurrentResident` without a claim; sending a
   `RunLease` across threads.
4. **Counter laws (`crates/dreamvm-sched/tests/slot_route_lookups.rs` and
   siblings).** Route resolutions per `erlang:yield/0` round trip: 0 (now 2).
   Per generated external call from a native caller: 0 (now 2). Directory
   generation reads per gen_server call and per ring hop: 0. `Pid::local_parts`
   per gen_server call: at most 70. Each law tightens in the commit that
   earns it.
5. **Fault.** Panic in a peer visit, a projection, and a close preparation:
   assert claim conservation (live generations equals seated claims) and a
   clean `RecoveryPending` restore. Allocation failure during close
   preparation restores the claim to the body. Migration destination refusal
   returns the original flight with its restamped claim and guard for explicit
   source restoration. An isolated guard drop leaves the route `Moving` while
   the surviving flight still owns its claim.
6. **Concurrency.** The real implementation thread test
   `resident_claim_observes_remote_first_ingress_install_and_staging` in
   `dreamvm-process` retains the unique claim on its owner thread while
   remote producers race first ingress installation and stage real signals.
   Bounded channel checkpoints separate installation from accepted work;
   the owner observes no work before staging, then observes staged work.
   Both producers retain the same ingress, and generation, route epoch,
   home and live phase remain unchanged. This exercises production
   `OnceLock`, route locks and staging locks rather than substituting a
   separate atomic model. The existing `loom_pid_route_epoch` lifecycle
   model remains complementary evidence for its own modeled transitions.
   A stress test with
   three schedulers sending, monitoring, killing, and calling
   `process_info` on a busy resident while it runs.
7. **Differential (ADR 0008, pinned OTP 29.0.5).** Existing corpus plus:
   ring and gen_server output; selective receive past junk; link, monitor,
   and exit storms within and across schedulers at +S2 and +S4;
   `exit(Pid, kill)` from another scheduler into a yielding loop;
   `process_info/2` and `erlang:trace/3` on a busy process from another
   scheduler; `erlang:halt/0` with runnable processes;
   `erlang:system_flag(schedulers_online, 1)` while message-heavy processes
   run (evacuation); `process_flag(scheduler, N)` and `spawn_opt` with
   `{scheduler, N}`; a remote-node send, monitor, and exit to a busy
   process. Compare stdout and message order.

## 7. Commit plan

Ordered. Nothing ships before the series is complete, so each step goes
directly to its end state: no inactive precursor, shadow hook or temporary
adapter, and an intermediate commit may be red. The cutover commit (3) and
commits 5 to 7 run workspace nextest; the series ends with one
`just preflight`.

1. **test(dreamvm-sched): audit the directory mirror after every resident
   step.** Item 1, plus a generation-read
   counter on `generation_key` beside the existing `lookup_pin_acquisitions`
   route counter, exposed like `test_route_resolutions`. Laws at current
   bounds.
2. **feat(dreamvm-term): compare internal pid identity without the
   lifecycle load.** `Pid::same_internal_identity`, unit tests.
3. **refactor(runtime): mint a generation claim at publication, and close and
   move a generation only through it.** One cross-crate cutover (process and
   sched must agree): publication returns the claim; sched and the table
   backend store it in the body and `StoredProcess`; close,
   halt close, and owner migration consume the claim; `ResidentOwner` gains
   `take_current_generation_claim`; the pid-keyed close and halt-close entry
   points are deleted; the armed-lease close pin test becomes compile-fail.
   Regenerate `surface-inventory`.
4. **perf(dreamvm-sched): prove custody at acquisition from the body's claim.**
   C4: local-only `dequeue` and `lease*`; delete `RunLease::route`;
   `has_current_staged_arrival` through the claim. The native-host drive reads
   its generation from the claim of the lease it already takes
   (`process_kernel/kernel/rust_host.rs:2793`), and the host startup-gate
   release (`process_kernel.rs:3363`) runs inside that lease instead of reading
   the directory and taking and restoring a second lease. Yield law to 0.
5. **perf(dreamvm-sched): run projections and restores on the lease.** C5:
   delete `prevalidate_armed_with_runtime`, the directory half of
   `RunLease::prevalidate`, `prevalidate_close`, and
   `ActiveBeamResidentScope::prevalidate`; local checks become debug
   assertions.
6. **perf(dreamvm-sched): borrow same-owner peers without a directory
   proof.** C6: `writable_address`, `PeerWithdrawal`, `PeerPairWithdrawal`,
   `read_peer_body`.
7. **perf(runtime): bind ResidentOps to the current resident.** C7: pid-free
   current operations, `visit_current`, `same_internal_identity` in
   `addresses_current`, interpreter call sites. The native-host binding takes
   the claim like the interpreter's (`rust_host.rs:2849`, `:2852`), and the
   pid-less current operations reach the host trait:
   `RustProcess::take_message_owned` (`dreamvm-rust-process/src/trait_def.rs:71`),
   `take_native_message_with_residents` (`host.rs:25`), `TaskBridge`
   (`dreamvm-host-runtime/src/process_tier/mailbox.rs:557`, including its
   `cancel_native_mailbox_receive` at `:583`), and
   `cancel_native_mailbox_receive` and `take_native_mailbox_message_owned` in
   `resident_ops/ops_mailbox.rs`. These are `#[doc(hidden)]`; no public SDK
   surface changes.
8. **docs: accept ADR 0059.** ADR status, ADR 0043 status line, decisions
   README index, `docs/crates/dreamvm-sched.md` and
   `docs/crates/dreamvm-process.md` lease sections, the execution-lease row in
   `runtime-authority-protocols.md`, and the measured counts in a perf run
   record.

**File fence.** S1 owns, for the series:

- `crates/dreamvm-sched/src/resident_store.rs` (lease, peer, acquisition,
  close, migration sections) and `resident_store/` tests;
- `crates/dreamvm-sched/src/process_kernel/callbacks.rs` (`ResidentAccess`,
  `write_exact_process_by_status`), `process_kernel/owner_exit.rs`,
  `process_kernel/kernel/exit.rs`, `process_kernel/kernel/owner_transfer.rs`,
  `offline_evacuation.rs`, `process_kernel.rs` (`has_current_staged_arrival`
  and `release_runtime_host_gate_for_effect`), `process_kernel/kernel/rust_host.rs`
  (host drive lease and binding), `run_loop/mod.rs` (one call site), `beam.rs`
  (assembly route seeding and test hooks);
- `crates/dreamvm-process/src/pid_directory.rs`, `live_set.rs`, `table.rs`
  (close, halt, teardown, install), `resident_ops.rs`,
  `resident_ops/backend.rs`, `resident_ops/ops_mailbox.rs`,
  `resident_ops/ops_signals.rs`;
- `crates/dreamvm-interp/src/lib.rs` at the six call sites in section 1D, and
  `intercept/send_port.rs:383`;
- `crates/dreamvm-rust-process/src/trait_def.rs` and `host.rs`
  (`take_message_owned` signature), and
  `crates/dreamvm-host-runtime/src/process_tier/mailbox.rs` (`TaskBridge`);
- `crates/dreamvm-term/src/identity.rs` (one method).

Lanes touching the dispatch envelope or storage loans in
`dreamvm-interp/src/lib.rs` (S2, M12) do not conflict with C7's call-site
edits if they leave those six lines alone. A lane that needs
`resident_store.rs` lease internals waits for C6 or rebases on it.

## 8. Expected gain

Instruction deltas from the 2026-10-18 attribution (M1 custody plus the
`Pid::local_parts` excess). Removal assumes the residual equals baseline's
scheduler-local lookup cost.

| Row | base/op | tip/op | removed by S1 | tip after | ratio now | ratio after |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Ring hop | 15.1k | 62.9k | about 12.5k | 50.4k | 4.18 | 3.34 |
| Gen_server call | 144.6k | 676.3k | about 140k | 536k | 4.68 | 3.71 |
| Selective receive, per skipped message | 1,362 | 5,464 | about 1,200 | 4,264 | 4.01 | 3.13 |
| Fib 37, per call | 45.3 | 73.7 | about 2 | 71.7 | 1.63 | 1.58 |
| External calls, per call | 173 | 1,108 | about 10 | 1,098 | 6.41 | 6.35 |
| Identity append, per call | 100 | 2,964 | about 3 | 2,961 | 29.6 | 29.6 |
| Counters, per add | 1,087 | 3,936 | about 8 | 3,928 | 3.62 | 3.61 |
| Parser, per pass | 239.8M | 880.6M | about 5M | 875.6M | 3.67 | 3.65 |
| ETF, per iteration | 26.0M | 398.6M | about 4.5M | 394.1M | 15.3 | 15.2 |
| Boot | 90.2M | 656.6M | about 43M | 613.6M | 7.28 | 6.80 |

S1 alone moves the messaging rows by roughly a quarter of their gap and the
native and data rows by under 2 percent. Its larger value is as the
precondition named in the attribution: S2's slot-scoped storage loan, M12's
plain-field obligations word, and S3's in-place alias, self-send, and
monitor effects all need an exclusively held process that does not re-prove
itself. Cycles should improve more than instructions on gen_server (346x
cache misses, much of it directory shards and `arc_swap` debt nodes), but
that was not measured separately.

## Not pursued

- **Cheaper proofs** (non-SipHash index, lock-free cell read). They keep the
  count and cut maybe 2x; deletion removes the count.
- **In-place peer borrow without withdrawal.** It saves an unlink and relink
  but changes ADR 0043's queue-token law for no measured need.
- **A scheduler-local pid-to-generation cache.** That is exactly the stale
  cached context the delivery plan forbids; the claim is an authority, not a
  cache.
