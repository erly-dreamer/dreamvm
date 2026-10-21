# ArrivalIngress choice evidence

This directory preserves the complete nonbinary evidence used to select the
one-mutex cohort as the safe physical encoding for `ArrivalIngress`. It is an
evidence archive, not a workspace member, production implementation, runtime
selector, shadow authority, or reusable library.

The frozen source, tests, scripts, report, validation output, raw benchmark
rows, and manifests came from:

```text
/home/devuser/dream-slot-2-disk/arrival-ingress-choice-2026-08-11
```

The historical external path remains part of the provenance record. The
repository copy makes the reviewed proof available after worktree scratch is
removed.

## Frozen and replay inputs

`Cargo.toml.original` is the exact measured manifest. Its absolute
`dreamvm-process` path points at the original slot 2 worktree and is retained
only for provenance. `Cargo.toml` is the replay manifest. It changes only that
dependency to a repository-relative path and declares a private `[workspace]`
so Cargo does not treat this evidence crate as a DREAM workspace member.

`Cargo.lock`, `src/`, `tests/`, `scripts/`, [`REPORT.md`](REPORT.md), and `results/` are
otherwise byte-for-byte copies of the frozen evidence. The historical source
and complete manifests can be checked by substituting `Cargo.toml.original`
for the original `Cargo.toml` row and excluding only the two documented binary
rows:

```console
(sed -e 's#  Cargo.toml$#  Cargo.toml.original#' \
     -e '/  artifacts\/arrival-bench$/d' \
     -e '/  artifacts\/arrival-bench-observer$/d' \
     results/all-artifact-sha256.txt | sha256sum -c -)
```

All retained historical rows must pass. The two deleted rows name the omitted
compiled artifacts. `committed-subset-sha256.txt` is the direct integrity
check for the repository copy, including its replay manifest and README.
The local `.gitattributes` preserves an original blank line at the end of
`scripts/source-manifest.sh` without treating that frozen byte as new
whitespace damage.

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

## Frozen identities and omissions

The reviewed identities are:

- source manifest: `21abdd2d9cd157c0f3b9e5026d916beed00140d8daa95d66be2096a6bff3af1a`;
- premeasurement manifest: `dd5c838c9388e701cfafb3ade0553d1cbfb61b3a65e76d58acc36ee4a285962b`;
- physical binary: `7180d09f44ebfbe17ead4323b3ac9bf1dafe1c2d5fd2f9214007e034398f65b9`;
- observer binary: `314a4afc5e9ebe0d60773f4e5c63e96c5cd6392dbcd213a31b3347840051281a`;
- validation log: `d0ef313c6002ca658518ba3f41b50e79a151e6944395f98a5575505f6ff0a1c0`;
- reviewed report: `0d7ca7cfb5e2f3c5665ccec37dfa6e7b8e60e1953b7582a72969f0111bf44cf0`;
  and
- complete evidence manifest: `71772eeb28c72de5a2ad4aa7884ad417f131b758208d5e8e1a3085cea99ccffe`.

The archive intentionally omits `target/`, `tmp/`, and the two compiled files
under `artifacts/`. Those files are reproducible build products rather than
review source. Their identities and build provenance remain in `REPORT.md`,
`results/binary-identity.txt`, and the original complete manifest. No raw
measurement row, validation log, source file, test, or script is omitted.
