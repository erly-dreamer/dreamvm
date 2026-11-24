# Build a durable payment ledger with virtual actors (`dreamvm::grain`)

**Why this matters.** Stateful entities such as financial accounts, workflow
sagas, device twins, and AI agent sessions map naturally onto identity-addressed
virtual actors ("grains"). Callers address `("payment_ledger", "acct-alice")`
directly without managing process startup, registries, or locks. DREAM activates
each grain lazily on first message arrival, serializes mutations in safe Rust
without holding `&State` or `&mut State` across `.await`, prevents deadlocks on
causal `A -> B -> A` call cycles, fences zombie incarnations with monotonic
epochs, and replays recorded side effects deterministically after a crash.

This example runs on DREAM's pure-Rust `actors` + `grains` profile
(`default-features = false, features = ["actors", "grains"]`), linking zero
`.beam` bytecode loader, zero JIT compiler, and zero C libraries.

## What it checks

1. **Lazy identity activation and `RequestId` idempotency:** funds `"acct-alice"`
   on demand via `node.grain::<LedgerGrain>("acct-alice")` and proves
   that retrying the same `RequestId` returns the committed balance without
   double-crediting the account.
2. **Cycle-safe `CallChain` transfer saga (`A -> B -> A`):** transfers funds from
   `"acct-alice"` to `"acct-bob"` across an `.await` boundary while `"acct-bob"`
   calls back into `"acct-alice"` to verify sender fee standing, using
   borrow-bounded `ctx.state` and `ctx.update` closures in `#![forbid(unsafe_code)]`
   Rust while keeping unrelated callers queued FIFO.
3. **Deterministic `DurabilityMode::Journal` side-effect replay:** records an
   external audit receipt via `ctx.effect(...)` over `FsWalGrainStore`, simulates
   an ungraceful crash, and verifies that waking `"acct-alice"` replays the
   committed state without re-executing the external side effect.
4. **Durable `ReminderSchedule::OneShot` delivery and `upcast` schema evolution:**
   schedules a durable settlement reminder that wakes a passivated grain to
   record a notice, and migrates `schema = 1` persisted records to `schema = 2`
   on wake.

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
