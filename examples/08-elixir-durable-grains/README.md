# Example 08: Elixir Durable Grains

## The Everyday Problem

A store sells gift cards. Each card has a balance, and the mobile app, the
tills, and the support desk all change that balance. Keeping one `GenServer`
per card in memory is a natural Elixir design, but on its own it needs a
`Registry` to find each card, a `DynamicSupervisor` to start it, Ecto queries to
load and save it, an idle timer so millions of unused cards do not stay in
memory, and an idempotency table so a phone that retries a request on a weak
connection does not charge a card twice.

Keeping the balance only in the database also works: `SELECT ... FOR UPDATE`
prevents lost updates. The cost on a busy card is lock contention, with row
locks and pool connections held across network round trips, and transfers
between two cards that can deadlock when they lock rows in opposite orders.
This example writes each card as a DREAM grain in plain Elixir. DREAM starts a
card on its first call, runs that card's calls one at a time, journals every
committed call to disk, and puts empty cards to sleep.

## New Concepts in Plain English

- **Grain (`use DreamVM.Grain`, `storage_dir`):** A grain is a process you
  address by name and id, such as `{GiftCards.CardGrain, "card-alice"}`,
  instead of by pid. You never start it yourself: the first call wakes it, and
  `activate/2` receives `:fresh` for a new card or `{:snapshot, state}` for one
  that slept. Elixir developers can read it as a `GenServer` that DREAM
  registers, starts, saves, and restores. Rust developers can read it as a
  keyed actor whose state DREAM persists. `register_grain(storage_dir: dir)`
  chooses where the journal and snapshots live on disk.
- **Retry deduplication (`request_id`):** Passing
  `request_id: 1001` to `DreamVM.Grain.call/3` lets DREAM recognize a retry of
  a call it already committed and return the first reply instead of running
  it again.
- **Recorded side effects (`DreamVM.Grain.effect/2`):** With
  `durability: :journal`, DREAM rebuilds a card after a crash by replaying its
  committed calls. Work that reaches outside the grain, such as printing a
  till receipt, goes inside `effect/2`: DREAM stores its result in the journal
  and returns that stored result during replay instead of running it again.
- **Card-to-card calls and sleeping (`put_state/1`, `state/0`,
  `passivate/0`):** A transfer saves its debit with `put_state/1`, calls the
  other card, and reads the latest state back with `state/0`. With
  `reentrancy: :call_chain`, calls that come back to the same card during that
  wait can still run. `passivate/0` asks DREAM to write a snapshot and stop the
  card's process once the current call commits.

## Step-by-Step Walkthrough

`dreamvm run` compiles the Mix project and calls
`GiftCards.Walkthrough.run/0`, which prints one or two lines per step:

1. **Step 1 - Register, top up, and retry:** `CardGrain` is registered with a
   fresh storage directory. Alice's card wakes up on its first call and gets
   5,000 cents. The same call sent again with the same `request_id` returns
   5,000 again instead of adding more money.
2. **Step 2 - Redeem, crash, and recover:** Alice spends 1,800 cents, and the
   till prints one receipt. The walkthrough then kills the card's process
   before it writes a snapshot. The next call rebuilds the card from its
   journal with the same balance and receipt, and the till still counts one
   request.
3. **Step 3 - Transfer between cards:** Alice sends 1,200 cents to Bob. Bob's
   card wakes up for the call, and the two balances are 2,000 and 1,200. Each
   card commits its own change, so a transfer is two separate commits. If
   Bob's card does not answer in time, Alice's card keeps the debit and
   replies `{:error, {:transfer_unresolved, ...}}`, because Bob may or may not
   have been credited; that transfer needs to be reconciled.
4. **Step 4 - Sleep at zero and wake from disk:** Alice spends her last 2,000
   cents. Her empty card writes a snapshot and stops, so one card is still
   active. Asking for her card again wakes it from the snapshot with a zero
   balance and two redemptions.
5. **Step 5 - Grain counters:** `DreamVM.Grain.info/0` reports how many times
   cards woke up, how many went to sleep, and how many came back from a
   snapshot.

## File Map

Read the files in this order:

| File | Role | What It Does |
| :--- | :--- | :--- |
| `lib/gift_cards/card_grain.ex` | **DREAM (Elixir)** | The gift card grain: `activate/2` and the `:top_up`, `:redeem`, `:transfer`, and `:inspect` calls |
| `lib/gift_cards/pos_receipts.ex` | **Host Support** | A stand-in point-of-sale till that prints receipts and counts requests |
| `lib/gift_cards/walkthrough.ex` | **Entrypoint** | Registers the grain with a storage directory and runs Steps 1-5 |
| `test/gift_cards_test.exs` | **Tests** | ExUnit tests for retries, overspending, transfers, crash replay, and sleep and wake |
| `mix.exs` | **Mix Manifest** | A standard Mix project with no dependencies |
| `dreamvm.toml` | **Config** | Marks the directory as a Mix project on DREAM and names the walkthrough as the entry point |

The project runs on the `dreamvm` command's full runtime, which includes OTP,
Elixir, and the grain host. `DreamVM.Grain` ships with that runtime, so
`mix.exs` lists no dependencies.

## Run and Test

You need the `dreamvm` command on your `PATH`; see
[Installing DREAM](../../docs/guides/install.md). It includes Erlang/OTP and
Elixir, so no separate Elixir installation is needed.

```bash
cd examples/08-elixir-durable-grains
dreamvm run
dreamvm test
```

Expected output from `dreamvm run`:

```text
Step 1: topped up card-alice to 5000; the retry also returned 5000
Step 2: redeemed 1800, balance 3200, receipt rcpt-1-card-alice-1800
Step 2: after the crash, balance 3200, receipt rcpt-1-card-alice-1800, till requests 1
Step 3: transferred 1200, card-alice 2000, card-bob 1200
Step 4: card-alice is empty and asleep; active cards: 1
Step 4: woke card-alice: balance 0, redemptions 2
Step 5: activations 4, passivations 1, snapshot restores 1
```

`dreamvm test` compiles the project in the test environment and runs
`mix test` on DREAM.
