# Observability and debugging

Find the worker behind a growing queue, measure where a slow request spends
its time, or replay the messages that led to a crash. Start with the symptom
you can observe, whether the worker runs Rust, Erlang, Elixir, or Gleam.

- **The service is running.** Use [Metrics, logging, and top](01-metrics-logging-and-top.md)
  to find the process with a backlog and read its state. If someone has
  already sent you a snapshot, you can start from that file.
- **Requests finish, but take too long.** Use [Profiling and tuning](02-profiling-and-tuning.md)
  to tell waiting from execution, then measure the function or thread that
  accounts for the delay.
- **A worker crashed and its replacement looks healthy.** Follow
  [Time travel and forensics](03-time-travel-and-forensics.md) to recover the
  events around its exit, replay a failing exchange, and find the change that
  introduced it.
