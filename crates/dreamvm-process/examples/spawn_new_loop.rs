//! Tight-loop profiler for `Process::new` -- isolates the per-spawn cost
//! without criterion/rayon harness overhead. Run under `perf record` to
//! attribute cycles; not a benchmark (no measurement), just a hot loop.
//!
//! `cargo build --release --example spawn_new_loop -p dreamvm-process`
//! then `perf record -F 999 -g -- <bin>`.

fn main() {}
