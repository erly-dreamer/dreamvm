# dreamvm-bench (layout reference)

Status: ready
Milestone: v0.2 (C4 harness landed; baselines pending first full run)

## Layout decision

**Option A: per-crate `benches/` directories.** Benchmarks live alongside
the crate they measure rather than in a dedicated aggregator crate.

Rationale: erly uses this shape (see `erly-etf/benches/etf.rs`,
`erly-symbols/benches/atom.rs`). Per-crate locality means a benchmark
regression immediately points at the crate to investigate, with no
cross-crate attribution needed. The alternative (Option B, a single
`dreamvm-bench` aggregator crate) trades locality for cross-cutting
comparison convenience -- not a priority at v0.2 where baselines are the
only goal.

## Benchmark files

| Crate | File | Measures |
|---|---|---|
| `dreamvm-interp` | `benches/dispatch.rs` | Factorial end-to-end dispatch (fact/20, fact/5) via `call_function_with_policy::<LatencyPolicy>` |
| `dreamvm-bif-erlang` | `benches/bif_dispatch.rs` | `erlang:+/2` and `erlang:*/2` throughput; `BifTable::lookup` cost |
| `dreamvm-mailbox` | `benches/mailbox.rs` | Selective-receive scan: front match, back match (10/100/1000), interleaved |
| `dreamvm-gc` | `benches/gc_pause.rs` | Minor GC and major GC pause distribution (100/1k/10k terms, 0%/50%/100% live) |

## Invocation

```bash
# Compile all benchmarks (gate check -- fast, no execution):
cargo build --benches -p dreamvm-interp -p dreamvm-bif-erlang \
    -p dreamvm-mailbox -p dreamvm-gc

# Run all benchmarks (minutes; not part of the gate):
cargo bench -p dreamvm-interp -p dreamvm-bif-erlang \
    -p dreamvm-mailbox -p dreamvm-gc
```

## Criterion version

`criterion = "0.8"` (current stable as of 2026-05-26). Added to
`[workspace.dependencies]` as a shared dev-dep. Matches erly-symbols'
pinned version (0.8.2).

`html_reports` feature enabled so `cargo bench` writes HTML histograms
to `target/criterion/` for visual inspection of tail latencies.

## Baselines (v0.2 reference)

Baselines are collected once per milestone by running `cargo bench` in
`--release` on a quiet developer machine. They are reference points, not
assertions. The gate is "compiles + clippy + tests clean"; `cargo bench`
is not part of CI.

v0.2 baselines pending first full bench run. See Open questions.

## Deferred benchmarks

- **Spawn throughput** (`dreamvm-process`): deferred until B1 ships. Add
  `crates/dreamvm-process/benches/spawn.rs` once the `Process::spawn`
  API is stable. Engineering reason: the benchmark depends on the process
  lifecycle API that B1 defines; benchmarking a moving target produces
  unmaintainable numbers.

### Deferred benchmarks (with engineering reasons)

- **`dreamvm-resources` operations (with_value / clone / close)**:
  defer to v0.3 when a real resource type (e.g., dreamvm-port's socket
  handle) exercises the path. Benching the Arc<Mutex<Option<T>>>
  scaffolding in isolation measures std::sync overhead, not the
  consumer-relevant cost.
- **`dreamvm-loader` .beam parse time**: cold-path (parse runs once
  at module load). Bench at release-readiness (C6 or v0.3) when the
  full v0.3 module set lands; v0.2's single factorial.beam fixture
  doesn't exercise the parser interestingly.
- **`dreamvm-process` spawn throughput**: pending B1 commit; add as
  a v0.2 follow-up after B1 lands.

## ADR 0009 relationship

C4 produces the measurement evidence the ADR 0009 evaluation gate
requires. ADR 0009 requires criterion data showing >= 20% improvement
before any unsafe-arena or unsafe-threaded-dispatch path is activated.
The GC pause benchmark (`gc_pause.rs`) is the primary data source for
the `unsafe-gc` feature gate question (open question #1 in
`docs/crates/dreamvm-gc.md`). The interp dispatch benchmark is the
primary data source for `unsafe-dispatch`.

## Open questions

1. **Baseline numbers not yet committed.** The bench harness compiles
   and passes gates but has not been run to completion on a quiet machine.
   Collecting and committing baselines is a v0.6 forcing function: the
   perf bar ("comparable-or-better vs C BEAM") requires measured reference
   points. Run `cargo bench -p dreamvm-interp -p dreamvm-bif-erlang
   -p dreamvm-mailbox -p dreamvm-gc` and commit the `Criterion.toml`
   baseline snapshots (or a summary table here) before v0.6 ships.

2. **Criterion HTML report storage.** `target/criterion/` is gitignored.
   If persistent baseline tracking beyond criterion's built-in comparison
   is wanted, consider committing a summary table to this doc after each
   milestone bench run.

3. **Bench-compile CI gating**: `just preflight` runs `cargo build
   --workspace` (no `--all-targets`), then `cargo clippy --workspace
   --all-targets` which does compile benches. So clippy is the de
   facto bench-compile gate. Worth either adding `cargo build
   --workspace --all-targets` to preflight explicitly, or documenting
   the clippy-as-gate dependency. C6 release-readiness can decide.
