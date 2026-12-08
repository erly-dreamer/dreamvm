# Actors

Build a Rust process that quotes a price, then call it from Rust, Erlang, or
Elixir. Give callers a name they can use after a worker restarts, then choose
where the worker runs and who owns the data it reads.

| Chapter | What you'll do |
| --- | --- |
| [1. Your first actor](01-why-processes-and-first-actor.md) | Give a price its own process, update it by name, and reply to a caller later. |
| [2. Messages, terms, and codecs](02-messages-terms-and-codecs.md) | Match a Rust request in either BEAM language and recover a reply with an unexpected shape. |
| [3. Supervision and failure](03-supervision-and-failure.md) | Observe an exit, replace a failed worker, and set a limit on restarts. |
| [4. Process homes](04-process-homes.md) | Run a download, a blocking hash, and a retry loop without tying up a scheduler. |
| [5. Shared state](05-shared-state.md) | Share a price table, a Rust resource, or a request count across workers. |
