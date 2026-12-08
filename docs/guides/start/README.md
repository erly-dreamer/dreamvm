# Start with DREAM

Run a supervised Rust service with Cargo, or bring an existing Erlang,
Elixir, or Gleam application to DREAM. Pick the chapter that matches the
code you already have. The three languages share a bytecode format called BEAM,
which DREAM can execute alongside native Rust workers.

1. [Install DREAM](01-install.md) to get the command-line tools or choose
   the Rust crate features your application needs.
2. [Start from Rust](02-start-from-rust.md) to send two requests to a
   worker, read its answers, and shut down the VM.
3. [Start from BEAM](03-start-from-beam.md) to call a Rust function from a
   generated Erlang, Elixir, or Gleam test and try it in a development shell.
4. [Troubleshoot your first run](04-troubleshooting.md) when a tool is
   missing, a call fails, or the value you receive has the wrong type.
