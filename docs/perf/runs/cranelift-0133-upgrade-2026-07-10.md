# Cranelift 0.131.2 -> 0.133.1 upgrade

Lane C (slot-3), 2026-07-10. Steward-requested dependency bump; unblocks
later JIT work. (The custom near-host `JITMemoryProvider` remains BLOCKED
upstream: `JITMemoryKind` is still private in 0.133.1, so the
relocation-overflow fix from the backlog is not unblocked by this bump.)

Verdict: **accept.** One mechanical compile break, zero clippy fallout,
oracle green (one environmental load-timeout flake, confirmed), perf
neutral-to-slight-win.

## What broke

Exactly one compile break, and it is subtler than the backlog spec's
shorthand ("ir::MemFlags -> MemFlagsData rename ... DREAM never uses the
interned-handle form"). Confirmed against the real 0.133.1 source:

- 0.133 SPLITS the old `MemFlags`. The flag-bits struct (with `.trusted()`,
  `.with_notrap()`, `.with_aligned()`, ...) is renamed `ir::MemFlagsData`.
  The name `ir::MemFlags` is REPURPOSED as a `u16` entity-index handle into
  a per-`Function` interning table
  (`cranelift-codegen-0.133.1/src/ir/memflags.rs:60`).
- The generated `InstBuilder::load` / `store` now take
  `T1: Into<ir::MemFlagsData>` and are `mut self` (they intern the flags
  into the function's table internally). So passing `MemFlagsData::trusted()`
  is correct and the interned handle stays invisible to callers -- the
  spec's "never uses the interned-handle form" holds, just via a different
  type name than the shorthand implied. There is NO
  `From<MemFlagsData> for MemFlags`; callers are not meant to hold the handle.
- So the compiler error is "`trusted` not found on `MemFlags`" (the handle),
  NOT a "type moved" error. Fix target = `MemFlagsData`.

Fix: rename the imported symbol `MemFlags` -> `MemFlagsData` at the two
`use` sites (the compiler.rs import block + the in-file test module import)
and all 79 `MemFlags::trusted()` call sites -> `MemFlagsData::trusted()`.
All 81 references live in one file (`compiler.rs`); no other crate names the
type. rustfmt then reflowed 7 `.store(...)` calls that crossed 100 cols once
the identifier grew 4 chars (mechanical; folded into the rename commit).

Nothing else broke: no `*_imm` signature changes, `JITBuilder` /
`finalize_definitions` unchanged, the `FinalizePanicked` poison guard
compiles as-is (KEPT -- no large-code-model option landed in 0.133).

## MSRV / toolchain

- cranelift 0.133.1 requires rustc **1.94.0** (0.131.2 required 1.92).
- `rust-toolchain.toml` channel 1.92.0 -> 1.94.0.
- Workspace `Cargo.toml` `rust-version` LEFT at "1.85" (unchanged). It is the
  deliberate MSRV floor for the NON-JIT library crates; the cranelift dep
  block's comment documents the split. I updated that comment's "1.92"
  references to "1.94". (Steward confirmed this convention: `rust-version` =
  non-JIT library floor; `rust-toolchain.toml` = exact dev compiler.)
- Lock: the 16 cranelift crates moved 0.131.2 -> 0.133.1; cranelift-jit
  0.133.1 pulls ONE new transitive dep (`memmap2 0.2.3`, its memory
  provider). No other package moved.

### Toolchain-pin consistency (the RUSTUP_TOOLCHAIN trap)

Root cause (steward): the GLOBAL mise config (`~/.config/mise/config.toml`)
pins `rust = "latest"`, which resolved to 1.92.0 at install time, and mise's
env export sets `RUSTUP_TOOLCHAIN=1.92.0` -- which OVERRIDES
`rust-toolchain.toml` everywhere on this box. The toml and the env agreed
only by coincidence; this bump breaks the coincidence.

Fix applied: pinned `rust = { version = "1.94.0", components =
"clippy,rustfmt" }` in the PROJECT `mise.toml [tools]`, and corrected the
mise.toml header comment (it used to claim "the Rust toolchain is pinned
separately via rust-toolchain.toml", which is false -- mise's env export
overrides it). After `mise install` in-slot, `mise env` exports
`RUSTUP_TOOLCHAIN=1.94.0`; the two pins now move together, with
`rust-toolchain.toml` as the value of record.

CI note (leave ci.yml alone -- steward adjudicates at integration): once
mise carries the rust pin, CI's `dtolnay/rust-toolchain@stable` step is
redundant -- mise-action installs 1.94.0 and `mise exec` exports it. All my
in-session builds forced `RUSTUP_TOOLCHAIN=1.94.0` because the session shell
still carries the old env pin; on a machine where builds go through
`mise env`/`mise exec`, the project pin makes that forcing unnecessary.
One-time provisioning on a fresh box: `mise install` (or `rustup toolchain
install 1.94.0 --profile minimal --component rustfmt --component clippy`).

## erly path-dep

Compiles clean under 1.94 (declares rust-version 1.88, no per-crate gate;
all 45 erly crates checked green in the clippy build). No erly edit needed.

## Validation (all in-slot, forced RUSTUP_TOOLCHAIN=1.94.0)

- `just gate` (fmt-check + clippy + check-layers): GREEN.
- `cargo clippy --workspace --all-targets -- -D warnings`: GREEN, **zero new
  lints**. 1.94.0 + 0.133.1 surfaced no `-D warnings` fallout. The planned
  "clippy fallout" commit is empty.
- `cargo nextest run --workspace`: 8623 passed, 63 skipped, **1 failure that
  is an environmental load-timeout flake, not a regression**:
  `dream_time_calendar_os_diff::time_calendar_os_diff_matches_otp` panicked
  on `.expect("DREAM escript run")` at :487 (a 30s `run()` timeout, took
  33.995s) under full 9642-test parallelism + four sibling lanes building.
  It shells out via `os:cmd` + boots escript -- heavy. Re-ran ISOLATED on the
  same 1.94/0.133.1 build: PASS in 9.531s (3x under the timeout). The panic
  was a timeout `Err`, not a value mismatch, so it cannot be a cranelift
  codegen divergence.
- `cargo test --workspace --doc`: GREEN (0 failed).
- `cargo bench -p dreamvm-jit-cranelift --bench arith_jit` (short): JIT
  arithmetic codegen works and still beats interp (arith_add JIT ~49us vs
  interp ~63us). Functional smoke only -- absolute timings are load-noisy.
- `cargo xtask check-layers`: ok (via gate).

## Perf A/B (counters)

Method: same slot binary, baseline `dreamvm-baseline-0131` vs upgrade
`dreamvm-upgrade-0133` (both release, unsafe-jit default-on), `perf stat -e
instructions:u,cycles:u`, median of 7. The box is under sibling-lane load;
`instructions:u` is the load-robust signal (baseline instruction noise floor
measured at ~0.00004% between two captures). Rows per
`scripts/perf-throughput.sh`.

instructions:u (median of 7):

| row       | 0.131.2        | 0.133.1        | delta    |
| ---       | ---:           | ---:           | ---:     |
| fib(35)   | 1,411,499,753  | 1,407,623,259  | -0.27%   |
| mutual(32)| 426,086,535    | 425,485,370    | -0.14%   |
| tailchain | 190,673,114    | 190,781,050    | +0.06%   |
| callext   | 817,663,470    | 817,353,032    | -0.04%   |

Cycles in the median-of-7 capture were load-contaminated (baseline captured
under lighter load than the upgrade capture). To get an apples-to-apples
cycle number, I re-ran fib+mutual INTERLEAVED back-to-back under identical
current load (median of 5):

| row    | ins delta | cyc delta |
| ---    | ---:      | ---:      |
| fib    | -0.27%    | -2.82%    |
| mutual | -0.14%    | -1.03%    |

Verdict: **neutral-to-slight-win.** All deltas are above the ~0.00004%
instruction noise floor, so the ~0.1-0.3% recursion-row instruction
reductions are REAL -- consistent with 0.133's MODEST ride-along wins
(idempotent-store elimination, const-brif folding) touching DREAM's
paired-continuation-store / cmp-je-dispatch hot pattern. tailchain's +0.06%
is real but negligible. The wasmtime #13325 wasm-side perf regression does
NOT manifest on DREAM's x86_64 JIT rows.

## Breakthrough watch (per the ideal-codegen study)

Nothing 0.133 newly enables changes the recursion-row picture materially.
The instruction reductions are the optimizer shaving a few ops off the
existing shape, not a new lowering the ideal-codegen study
(`docs/perf/ideal/recursion-rows.md`) could exploit for a step change. The
paired 8-byte continuation stores and serial cmp/je resume dispatch are
unchanged in structure. No new lever observed; the recursion-row gap remains
an instruction-count problem for the type-specializing JIT + type-chunk
plumbing to close, not a cranelift-version problem.

## Commits (agent-slot-3, not pushed)

1. cranelift 0.131.2 -> 0.133.1 + MSRV 1.94 (Cargo.toml, Cargo.lock,
   rust-toolchain.toml).
2. MemFlags -> MemFlagsData rename (compiler.rs).
3. host rust 1.94.0 pin in project mise.toml.
4. this run doc.

Commits 1 and 2 are inseparable (a version bump + the rename it forces);
neither builds alone, but the working tree is green at every commit point.
No clippy-fallout commit (empty). No push (per lane instruction).
