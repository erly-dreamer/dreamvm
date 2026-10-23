# Resident-store and run-lease evidence archive

This directory preserves the reviewed safe Rust prototype and
[report](results/REPORT.md) behind the
[resident-store and run-lease decision](../../runs/resident-store-run-lease-choice-2026-08-11.md).
It is historical source, not a workspace member or runtime selector. Raw
session captures and host inventories are not retained in the repository.

## Replay build

The replay `Cargo.toml` has an empty `[workspace]` table so this nested crate
builds independently. The source has no DREAM dependency.

From this directory:

```console
CARGO_TARGET_DIR=/path/on/disk/resident-choice-replay-target \
  cargo build --locked --release

CARGO_TARGET_DIR=/path/on/disk/resident-choice-replay-target \
  cargo run --locked --release -- layout

CARGO_TARGET_DIR=/path/on/disk/resident-choice-replay-target \
  cargo run --locked --release -- a abnormal 10000 1

CARGO_TARGET_DIR=/path/on/disk/resident-choice-replay-target \
  cargo run --locked --release -- b abnormal 10000 1
```

The historical `run-evidence` scripts require `BENCH_BINARY` and `RESULTS_DIR`
pointing to an ordinary release executable and a working directory outside the
repository. The dated run record contains the relevant settings, arithmetic,
scope, and decision.
