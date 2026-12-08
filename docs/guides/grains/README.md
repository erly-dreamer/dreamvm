# Durable grains

A **grain** gives callers a stable address for state that needs to outlive
its worker. You'll build a Rust counter, recover its count after a program
restart, and upgrade it to read records saved by an older release.
The counter tracks hikers at each trailhead, so a sensor can report the
next crossing even if the worker that counted the last one has stopped.

- [1. What is a grain?](01-what-is-a-grain.md) Count two hikers in Rust, let
  the worker stop, then call the same trail again.
- [2. Persistence and backends](02-persistence-and-backends.md) Put the count
  on disk and decide what a successful reply should promise the sensor.
- [3. Passivation, effects, and reminders](../durable-grains.md#key-grainctx-operations)
  uses the shared durable-grains walkthrough to show how a worker sleeps,
  repeats work safely, and wakes on a timer.
- [4. Schema evolution](04-schema-evolution.md) Teach the counter about hiking
  parties and test a new release against crossings recorded by the old one.

If you write Elixir or Erlang, you can implement the counter with
[`DreamVM.Grain` or `dreamvm_grain`](../durable-grains.md#write-grains-in-elixir-and-erlang).
