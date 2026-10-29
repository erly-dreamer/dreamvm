# S1: the run lease is the custody proof

Status: design for [ADR 0059](../decisions/0059-run-lease-custody-proof.md)
(Proposed). Claim-backed custody is integrated; ADR acceptance remains open.
Date: 2026-10-18.

## Outcome

A scheduler proves that it owns a resident once, when it mints the
`RunLease`. Every later step inside that slot (projection, ResidentOps call,
same-owner peer access, settlement, restore, close) relies on the lease and
does not consult the PID directory. The directory remains the authority for
what other threads can observe and do: cross-owner routing, staging,
lifecycle publication, and movement.

The selected proof is structural. A move-only `ResidentGenerationClaim`,
minted by the directory when a generation is first seated, lives inside the
resident body. Every directory lifecycle transition of that generation
(close, halt close, owner transfer) consumes or mutably borrows the claim.
Whoever holds the body therefore holds the only key to the directory row, and
the scheduler-local mirror of that row cannot go stale behind the holder's
back.

Measured on the 2026-10-18 attribution run (OTP 29.0.1 fixtures, both
binaries, instructions:u):

| per op | baseline | tip | S1 target |
| --- | ---: | ---: | ---: |
| directory generation reads, gen_server call | 0 | 45.2 | 0 |
| `ActiveBeamResidentScope::prevalidate`, gen_server call | 0 | 20.1 | 0 (local debug assertion) |
| directory generation reads, ring hop | 0 | 5.8 | 0 |
| route resolutions, `erlang:yield/0` round trip | 0 | 2 | 0 |
| `Pid::local_parts`, gen_server call | 68.8 | 99.4 | at most 70 |
| custody instructions, gen_server call | 2.2k | 142.8k | under 10k |
| custody instructions, ring hop | 87 | 11.7k | under 1k |

## What custody protects

ADR 0043 requires exclusive custody while a process or peer is mutated.
Before this cut, local acquisition, projections and restoration repeatedly
checked the shared directory. The attribution above measures that repeated
work. The selected contract replaces those checks with the unique claim
already held by the physical body.

## 1. Local proof and shared boundaries

| Boundary | Selected proof |
| --- | --- |
| Acquire, dequeue, recover and restore | Exact local slot, generation, membership and queue gap, joined to the body's live claim or selected closing claim. No directory observation. |
| In-lease projections | The exclusive lease retains the same physical body and claim. Local prevalidation checks the selected coordinates. |
| Same-owner peers | The whole-store borrow selects the peer locally and withdraws it exclusively. Its body retains its claim through restoration. |
| Current ResidentOps operations | Binding qualifies the supplied identity against the actual current projection. Current-only operations then project that body directly. |
| Close and halt | Consume the body's claim only after fallible cleanup preparation succeeds. The selected terminal retains the returned closing claim. |
| Movement and activation | Borrow the exact claim while changing the directory, then update the same body and local mirror before releasing membership. |
| Cross-owner routing and staging | Resolve the destination through the shared directory. A sender does not acquire custody of that resident. |

## 2. Structural invariants

| Invariant | Enforcement |
| --- | --- |
| A lease remains on its scheduler home thread. | `RunLease` holds the whole mutable store borrow and a non-Send marker; Store entry and retirement check the home thread. |
| Movement cannot overlap a lease. | Source withdrawal requires queued or parked membership under the exclusive Store borrow. Offline evacuation and explicit bindings use that same producer. |
| A seated generation cannot close behind its owner. | Production close and halt transitions consume the unique `ResidentGenerationClaim`. Selected close borrows state and the physical Process together; table-backed teardown uses the same claim slot. |
| Pending activation belongs to the original generation. | Activation mutably borrows its claim and holds the directory shard through publication; the installed body and local epoch mirror change together. |
| Initial route publication cannot race execution. | Stopped scheduler-set assembly borrows each installed body's claim when seeding routes. |
| Remote producers cannot change generation, epoch or phase. | They may initialize the existing ingress and stage signals. Lifecycle and movement transitions require the owner's claim. |
| Runtime-held local identity remains valid. | A retained `VmIdentityRuntimeOwner` excludes identity terminalization. Standalone provenance checks retain their lifecycle validation. |
| Peer mutation is exclusive. | Peer withdrawal changes local membership to Leased and takes the body under the whole-store borrow. |
| The local mirror and claim describe the same directory row. | Publication, activation, close and movement update both before returning membership. Test-only `audit_directory_mirror` independently checks the directory after completed model transitions. |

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

- **Mint.** `FreshPidReservation` publishes through a claim-handoff callback.
  Runtime publication installs the minted claim in the concrete Process
  before exposing other prepared effects. Pending-spawn activation and
  assembly route seeding take `&mut ResidentGenerationClaim`.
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

The claim stores the existing cell `Arc`, route epoch and optional home.
The directory already retains the cell; this adds a strong count without
another allocation.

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
  rest of the `exact_current_*` family. Interpreter and native mailbox
  consumers use the bound current projection.
- The facade owns the original exclusive Process borrow. Current reads and
  writes use ordinary reborrows without a backend current visitor. Named
  Store effects receive that Process explicitly alongside their lease
  metadata; they do not recover it through a second access route.
- Generic pid operations retain `addresses_current` provenance validation for
  their arbitrary input. Binding also qualifies the supplied pid and key
  against the original physical Process recorded by the lease split. These
  identity checks are retained costs, separate from directory generation or
  route observations; their frequency remains part of the counter acceptance
  below.
- `CurrentResident` carries a mutable Process borrow, not another Process
  value or claim. Production callers obtain it from their actual live lease.
  The canonical claim remains in that Process. Binding checks the physical
  body association and exact VM/key; constructor identity alone cannot prove
  that a same-PID body belongs to the callback context. The standalone table
  remains unbound and resolves explicit targets normally.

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

1. **Mirror audit.** Test-only `ResidentStore::audit_directory_mirror`
   resolves seated slots independently and compares generation, epoch, home
   and phase with their physical claims. Existing fixture models cover birth
   refusal, activation, projection unwind and recovery, Busy close refusal,
   halt, physical-slot reuse, random closes among a live cohort, and peer
   withdrawal/restoration. Movement tests audit completed source restoration,
   destination installation and source retirement. These structural models
   complement real bytecode and native-home semantic tests; they do not mock
   interpreter execution.
2. **Deleted proofs.** No shadow of a deleted directory proof runs at its old
   site. The independent mirror audit checks completed ownership transitions.
   A live claim or selected closing claim remains necessary for acquisition.
3. **Compile-fail.** External tests reject claim cloning and construction,
   pid-only directory close, and plain runtime publication without claim
   handoff. `CurrentResident` construction requires a mutable Process and
   matching PID/key/VM; facade binding additionally checks the actual lease's
   physical body. `RunLease`, its active metadata and the facade retain
   explicit thread-bound markers.
4. **Counter laws (`crates/dreamvm-sched/tests/slot_route_lookups.rs` and
   siblings).** Route resolutions per `erlang:yield/0` round trip: 0.
   Per generated external call from a native caller: 0. Directory
   generation reads per gen_server call and per ring hop: 0. `Pid::local_parts`
   per gen_server call: at most 70 in the release profile. Debug invariant
   checks intentionally perform additional PID qualification; the actual
   wrapper counter includes them. Generation and route laws run in both
   profiles. Run the production identity-work law with
   `cargo nextest run --release -p dreamvm-sched --features test-observability --test slot_generation_reads`.
   Each law tightens in the commit that earns it.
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

## 7. Expected gain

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
