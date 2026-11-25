# Build a durable payment ledger with virtual actors

**Why this matters.** Many backend services manage thousands of long-lived
stateful entities: bank accounts, order sagas, IoT device twins, or user
sessions. Wiring process startup, lookup tables, locks, crash recovery, and
idle cleanup by hand is tedious and easy to get wrong. With DREAM virtual
actors ("grains"), you send messages directly to an account's logical ID (such
as `("payment_ledger", "acct-alice")`). DREAM wakes the account on demand,
keeps its state consistent across concurrent calls and crashes, replays
recorded side effects without running them twice, and puts idle accounts to
sleep automatically.

This example uses DREAM's `actors` and `grains` features
(`default-features = false, features = ["actors", "grains"]`) to run durable
local virtual actors directly in Rust.

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`src/ledger.rs`](src/ledger.rs) | **DREAM / Domain Code** | `LedgerGrain` virtual actor, protocol types, transfer saga, reminders, and schema upcasting |
| [`src/demo.rs`](src/demo.rs) | **Demo Walkthrough** | End-to-end `run_ledger_demo` scenario exercising idempotency, transfers, crash replay, and reminders |
| [`src/lib.rs`](src/lib.rs) | **Library Root & Tests** | Module re-exports and automated tests for disk durability, schema migration, and FIFO isolation |
| [`src/main.rs`](src/main.rs) | **Host Entrypoint** | Thin CLI wrapper running the ledger demo and printing its report |
| [`Cargo.toml`](Cargo.toml) | **Build Scaffolding** | Manifest enabling `dreamvm` (`actors`, `grains`) and `tokio` |

## What it checks

1. **Accounts wake on demand and ignore duplicate retries.** Sending a deposit
   to `"acct-alice"` activates the account automatically, and retrying the same
   request returns the committed balance without double-crediting
   (`node.grain::<LedgerGrain>`, `RequestId`).
2. **Transfers can call back into the sender without deadlocking.** Transferring
   money from `"acct-alice"` to `"acct-bob"` lets Bob query Alice's fee status
   mid-transfer while unrelated callers wait their turn in FIFO order, with
   compile-time borrow checks keeping state safe across `.await`
   (`ReentrancyPolicy::CallChain`, `ctx.state`, `ctx.update`).
3. **Crashes replay committed state without repeating external side effects.**
   After recording an external audit receipt on disk, the example drops Alice's
   in-memory state abruptly and wakes her back up; the balance and receipt
   return intact while the external audit gateway runs only once
   (`DurabilityMode::Journal`, `ctx.effect`, `FsWalGrainStore`).
4. **Durable reminders wake sleeping accounts, and old records upgrade on read.**
   A scheduled settlement reminder wakes a passivated account to record a
   notice, and older version-1 snapshots and journal entries migrate cleanly to
   version 2 on wake (`ReminderSchedule::OneShot`, `upcast`, `upcast_entry`).

## Run it

```console
mise exec -- cargo run --manifest-path examples/durable-grains/Cargo.toml
```

Expected output:

```text
deposit_idem: balance=10000 duplicate_balance=10000
transfer: status=Settled alice=7475 bob=2500 fee=25 receipt=RCPT-acct-alice-acct-bob-2500
crash_replay: alice=7475 audit_side_effects=1
reminder: alice_notices=1
shutdown: Drained
```

Run the automated test suite (including `upcast` + `upcast_entry` schema
migration and concurrent `CallChain` FIFO isolation):

```console
mise exec -- cargo test --frozen --manifest-path examples/durable-grains/Cargo.toml
```
