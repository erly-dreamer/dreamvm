# Combine Rust and BEAM

Call a Rust library from an Erlang or Elixir module, or reuse compiled BEAM
code inside a Rust program. Choose a chapter by who makes the first call and
whether the function needs the caller's process state.

| Chapter | What you'll do |
| --- | --- |
| 1. [Rust functions for BEAM callers](01-rust-bifs-for-beam.md) | Export a typed function, choose its BEAM return shape, and test a raw term in Rust. |
| 2. [Call back on the same process](02-reentrant-bifs-and-closures.md) | Invoke a BEAM callback from Rust, inspect the caller's process dictionary, and pass a captured Rust closure the other way. |
| 3. [Call BEAM from a Rust application](03-calling-beam-from-rust.md) | Load a compiled module, run it with a deadline, and give repeated calls a Rust signature. |
| 4. [Elixir with Rust](../elixir-with-rust.md) | Put a Rust worker under an Elixir supervisor. |
| 5. [Erlang with Rust](../erlang-with-rust.md) | Call a Rust worker from an Erlang application. |
| 6. [Develop with hot reload](../dev-workflow-and-hot-reload.md) | Edit native and BEAM code in a running application. |
| 7. [Migrate a Rustler NIF](../migrating-nifs.md) | Bring an existing native function into a DREAM build. |

If you need a project to work in, [start from Erlang, Elixir, or Gleam](../start/03-start-from-beam.md)
to generate one with a working native function and a test in your language.
