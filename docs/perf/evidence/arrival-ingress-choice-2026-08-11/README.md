# ArrivalIngress choice evidence

This directory preserves the safe one-mutex cohort prototype, tests, scripts,
and [decision report](REPORT.md) for `ArrivalIngress`. It is historical source,
not a workspace member or runtime selector. Raw session captures and host
inventories are not retained in the repository.

## Replay

`Cargo.toml` uses a repository-relative `dreamvm-process` dependency and a
private `[workspace]` boundary. `Cargo.lock`, source, tests, and scripts provide
the historical comparison's implementation context.

Replay uses the current checked-out `dreamvm-process` source and therefore
checks continued source compatibility, not bit-for-bit reproduction of the
historical binaries:

```console
cargo fmt --manifest-path \
  docs/perf/evidence/arrival-ingress-choice-2026-08-11/Cargo.toml \
  -- --check
cargo clippy --locked --manifest-path \
  docs/perf/evidence/arrival-ingress-choice-2026-08-11/Cargo.toml \
  --all-targets -- -D warnings
cargo test --locked --manifest-path \
  docs/perf/evidence/arrival-ingress-choice-2026-08-11/Cargo.toml \
  --test layout --test deterministic --test property -- --test-threads=1
cargo test --locked --manifest-path \
  docs/perf/evidence/arrival-ingress-choice-2026-08-11/Cargo.toml \
  --no-default-features --features loom-model --test loom_arrival \
  --release -- --test-threads=1
```

The historical build, validation, and measurement scripts require `PACKET_ROOT`
pointing to a prototype copy in a working directory outside the repository.
In that copy, change the manifest's `dreamvm-process` dependency path to the
checkout being compared before running the scripts. Use an external on-disk
Cargo target for the source-compatibility commands above too.
