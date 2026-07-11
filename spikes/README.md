# spikes/ -- design-verification artifacts for the v0.8 interop

Standalone, throwaway-grade projects that put design claims before an
empirical tribunal (rustc, the perf rig) during the 2026-07-11 v0.8
design program. They are NOT shipped code and NOT workspace members
(each opts out of the parent workspace); they are kept because the
increments in `docs/rust-interop/10-increments.md` seed from them and
their tests guard decided invariants.

**Build note:** these have their own Cargo projects. Build them with an
out-of-repo target dir (`CARGO_TARGET_DIR=$HOME/dream-<spike>-disk
cargo test`) -- never let a target land in the repo or on tmpfs.

- `fiber-corosensei/` -- the fiber tier's load-bearing runtime claims
  (corosensei 0.3.4): cancellation-unwinds-destructors,
  panic-across-switch, fiber-as-future cost, stack laziness/overflow,
  !Send migration. Five runnable binaries under `src/bin/`. Seeded the
  spike results in `docs/rust-interop/01-tiers.md`; D3's regression
  seeds.
- `macro-grammar/` -- WORKING derive/attribute prototypes
  (`dreamvm-derive` + a consumer over a real mini term model):
  round-trip tests + a 9-case trybuild error-quality matrix. Source of
  the six frozen grammar rules in `02`/`06` and the Foreign
  adjudication in `04`; B1's derive seed.
- `eval-cost/` -- the measurement fixtures + rig + raw results behind
  `06-imports.md`'s measured cost ladder (eval floor 0.8-0.9x the
  resident hop). `.beam` artifacts are gitignored -- regenerate with
  the mise-pinned `erlc`; `results.txt` is the raw min-of-7 record.
  Seeds C3's committed bench.
- `boundary-matrix/` -- the fixtures (`fixtures/*.erl`: the shared
  work kernel, the gen_server body variants, the call floor, the
  host probe), the `m5floor/` raw-Rust RTT bench, and the rig behind
  `15-performance.md`'s two-tax model + crossover curve. The named
  unlock for the composed M2 cell (a registered echo RustProcess) is
  an E-phase-adjacent spike.
- `fiber-integration/` -- the composition proof: `fiber_trap_spike.rs`
  is a dreamvm-sched integration test (apply `dev-dep.patch` to add
  corosensei as a DEV-dependency, drop the test into
  `crates/dreamvm-sched/tests/`) proving fiber-as-trap-future against
  the REAL scheduler with zero new seams: suspend-frees-scheduler,
  resume-via-trap-path, kill-runs-destructors, panic-isolation (incl.
  the negative control), and #47 homing under the flip. Carries one
  DELIBERATE `unsafe impl Send` (the D3 decision it exists to
  surface) -- it does not pass the clippy gate and is not meant to.
  D3's integration-test seed.
- `type-skeleton/` -- the public-API skeleton + the trybuild tribunal
  (15 pass / 5 fail at close) that guards the borrow law, the
  typestate encoding (method-level bounds, the Pole GAT carrier), the
  owned-Delivery invariant, and the walk-adopted ergonomics (Deref
  Fiber, recv_for, NAME consts, pole-generic reply); plus the three
  walk examples (planner / twin_service / embedded_main) and the
  facade-feel test. B1/B3's ui-test seed.

A spike graduating into real code moves its tests into the owning
crate's suite; the spike then either shrinks to its README entry or is
deleted. Do not grow features here.
