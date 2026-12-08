# Combine Rust and BEAM

Call a Rust library from Erlang, Elixir, or Gleam, or reuse compiled BEAM
code inside a Rust program. Choose a chapter by who makes the first call and
whether the function needs the caller's process state.

| Chapter | What you'll do |
| --- | --- |
| 1. [Rust functions for BEAM callers](01-rust-bifs-for-beam.md) | Export a typed function, choose its BEAM return shape, and inspect a raw term (the original BEAM value) in Rust. |
| 2. [Call back on the same process](02-reentrant-bifs-and-closures.md) | Invoke a BEAM callback from Rust, read the caller's process dictionary (its private key-value store), and pass a captured Rust closure the other way. |
| 3. [Call BEAM from a Rust application](03-calling-beam-from-rust.md) | Load a compiled module, run it with a deadline, and give repeated calls a Rust signature. |
| 4. [Elixir with Rust](04-elixir-with-rust.md) | Supervise Rust workers with Mix (Elixir's build tool) and mount a Phoenix LiveView, a server-driven interactive web view. |
| 5. [Erlang and Gleam with Rust](05-erlang-and-gleam-with-rust.md) | Call Rust from a project built with rebar3 (Erlang's build tool), or supervise a worker with `gleam_otp` (Gleam's actor and supervision library). |
| 6. [Dev reload, lints, and specs](06-dev-reload-lints-and-specs.md) | Reload BEAM and Rust code live with `dreamvm dev`, mark reloadable services, and run boundary lints and spec checks. |
| 7. [Migrate a Rustler NIF](07-migrating-rustler-nifs.md) | Use Rustler (the Rust library for writing native implemented functions, or NIFs) to run the same code on DREAM and stock Erlang. |

If you need a project to work in, [start from Erlang, Elixir, or Gleam](../start/03-start-from-beam.md)
to generate one with a working native function and a test in your language.
