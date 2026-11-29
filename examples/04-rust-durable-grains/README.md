# Durable payment ledgers with Rust grains

## The Everyday Problem

A payment service keeps a balance for every customer account. The usual
approach stores balances in SQL and wraps each transfer in
`SELECT ... FOR UPDATE`. That prevents lost updates, but on busy merchant
accounts it holds row locks and connection-pool slots across network round
trips, makes concurrent requests queue on the same rows, and can deadlock when
two transfers lock the same pair of accounts in opposite orders.

Keeping each account in memory as its own actor avoids that lock contention,
but then you have to build the rest yourself: loading accounts on demand,
ignoring retried requests, recovering after a crash without repeating
recorded calls to outside services, firing timers for accounts that are not in memory, and
reading records written by an older version of your code. This example shows
DREAM doing those jobs for a small ledger.

## New Concepts in Plain English

- **Grain.** An actor you address by name, such as `"acct-alice"`, instead of
  by process id. DREAM starts it on the first call, runs its calls one at a
  time, and puts it to sleep after it has been idle for a while. You write a
  `GrainSpec`: the state type, the request and reply types, and an async
  `handle_call`. BEAM readers can think of it as a `GenServer` that the
  runtime starts, registers, and stops for you, with its state kept on disk.
- **Write-ahead log (WAL) and request ids.** `FsWalGrainStore` writes every
  committed call to files on disk before the reply goes out. A caller that
  retries with the same `RequestId` gets the stored reply back, so a retried
  deposit is not applied twice.
- **Call chains.** With `ReentrancyPolicy::CallChain`, an account that is
  waiting on another account still accepts calls that belong to the same
  request. Alice can call Bob, and Bob can ask Alice a question, without
  deadlocking, while unrelated callers wait their turn. State is read and
  changed only inside `ctx.state(|s| ...)` and `ctx.update(|s| ...)`, so the
  Rust compiler stops you from holding it across an `.await`.
- **Recorded effects, reminders, and upgrades.** `ctx.effect(...)` runs a call
  to an outside service and stores its result in the WAL. When an account is
  rebuilt from the WAL, the recorded result is reused instead of calling
  again. If the process crashes after the outside call returns but before its
  result is recorded, the rebuild makes the call again, which is why the call
  carries an idempotency key that lets the service return its first answer.
  `ctx.schedule_reminder(...)` stores a timer
  that wakes the account even when it is asleep. `upcast` and `upcast_entry`
  turn records written by an older schema version into the current shape.

## Step-by-Step Walkthrough

`dreamvm run` runs these steps in `src/main.rs` against a fresh WAL directory.

- **Step 1 - Wake an account and ignore a retry.** Deposits 10,000 cents into
  `"acct-alice"` with `RequestId(1001)`, then sends the same request again.
  Both calls reply with a balance of 10,000, and the balance stays 10,000.
- **Step 2 - Transfer with a call back to the sender.** Alice sends 2,500 cents
  to `"acct-bob"`. Bob asks Alice whether she has a VIP fee waiver while she is
  still waiting on him, reports the transfer to the audit gateway through
  `ctx.effect`, and schedules a settlement reminder for the next day. Alice
  ends with 7,475 cents after the 25 cent fee.
- **Step 3 - Rebuild an account from the WAL.** Drops Bob from memory without
  saving a snapshot, as a crash would. The next call replays his logged calls.
  His balance and receipt come back, and the audit gateway still shows one
  call because the replay reused the recorded receipt.
- **Step 4 - A reminder wakes a sleeping account after a restart.** Puts Bob
  to sleep (the number of accounts in memory drops from 2 to 1), stops the VM,
  and starts a new one over the same WAL. Moving the reminder clock to
  settlement time fires the stored reminder, which wakes Bob from disk, and
  `on_reminder` records a settlement notice.
- **Step 5 - Read an account written by version 1.** Writes `"acct-vip"` with
  the old `LedgerGrainV1` (a snapshot of 45,000 cents plus one logged deposit
  of 5,000), then opens the same WAL with the current ledger. The account
  wakes with 50,000 cents and a VIP fee waiver.

## File Map

| File | Role | What It Does |
| :--- | :--- | :--- |
| `src/ledger_grain.rs` | **DREAM (Rust)** | `LedgerGrain`: account state, requests, replies, transfers, receipts, and reminders |
| `src/schema_migration.rs` | **DREAM (Rust)** | Version 1 types, the functions that upgrade them, and the version 1 grain used by Step 5 |
| `src/audit_gateway.rs` | **Host Support** | In-memory stand-in for an outside audit service that accepts idempotency keys and counts calls |
| `src/main.rs` | **Entrypoint & Tests** | Starts the VM over a WAL directory, runs Steps 1 to 5, and tests restarts, upgrades, and call ordering |
| `dreamvm.toml` | **Config** | Marks this directory as a pure-Rust DREAM project |
| `Cargo.toml` | **Build Manifest** | Depends on `dreamvm` with the `actors` and `grains` features, plus `tokio` and `tempfile` for the WAL directory |

This project uses the `actors` and `grains` features of `dreamvm`: Rust actors
on DREAM's scheduler plus durable grains, with no Erlang installation needed.

## Run and Test

```bash
cd examples/04-rust-durable-grains
dreamvm run
dreamvm test
```

`cargo run` and `cargo test` work the same way. `dreamvm run` prints:

```text
Step 1: deposit replied Balance(10000), retry replied Balance(10000), balance 10000
Step 2: transfer replied Transferred { balance_cents: 7475, fee_cents: 25, receipt: "RCPT-acct-alice-transfer-1-2500" }, acct-bob balance 2500
Step 3: crashed acct-bob (accounts in memory 2 -> 1); rebuilt with balance 2500 and receipt Some("RCPT-acct-alice-transfer-1-2500"); audit gateway calls: 1
Step 4: acct-bob asleep (accounts in memory 2 -> 1); after a restart 1 reminder fired; notices ["settled RCPT-acct-alice-transfer-1-2500"]
Step 5: upgraded acct-vip from schema 1: balance 50000, VIP fee waiver true
```

The tests run the same steps and also check that the restarted VM sees every
committed change, and that a deposit sent during a transfer waits for the
transfer to finish.
