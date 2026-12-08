# Durable grains

Build a trail counter whose address outlives its worker, then recover the
count after a program restart or a change to the stored format. Follow
the counter in Rust, or build a journaled account ledger in Erlang or Elixir.

- [1. What is a grain?](01-what-is-a-grain.md) Count two hikers in Rust, let
  the worker stop, then call the same trail again.
- [2. Persistence and backends](02-persistence-and-backends.md) Put the count
  on disk and decide what a successful reply should promise the sensor.
- [3. Passivation, effects, and reminders](03-passivation-effects-and-reminders.md) Wait for
  a particular worker to stop, replay a receipt, and wake an account for settlement.
- [4. Schema evolution](04-schema-evolution.md) Teach the counter about hiking
  parties and test a new release against crossings recorded by the old one.
- [5. Elixir and Erlang grains](05-elixir-and-erlang-grains.md) Put an
  account on disk, issue a receipt, and recover its balance in either language.

## Run grains across nodes

Follow [Clustered grains and migration](../distribution/03-clustered-grains-and-migration.md#move-a-resident-wallet-before-maintenance)
to move a resident wallet and retry a request at the same grain address.
