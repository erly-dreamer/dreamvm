# DRAFT: Tokio arrival-notice evidence

> **DRAFT, UNACCEPTED, NO PERF RUN.** This archive preserves interrupted work.
> It is not evidence for a performance decision, production adoption, or an
> `ArrivalIngress` authority switch.

The benchmark agent was interrupted before the source packet completed its
independent reviews and before the premeasurement freeze. No declared perf
matrix ran, no raw perf results exist, and no report was written. The archived
source must not be cited as an accepted result.

The current physical N=1 smoke is also invalid as performance evidence. It
reported about 150 ns for 1,000 pristine operations, which strongly suggests
the checksum loop was optimized because it lacks a `std::hint::black_box`
fence. This archive deliberately preserves that defect instead of silently
repairing historical draft source.

## Preserved boundary

The original draft lived at:

```text
/home/devuser/dream-slot-2-disk/arrival-ingress-tokio-notify-2026-08-11
```

Its 23-entry source manifest is preserved as `results/source-sha256.txt` with
SHA-256
`a7a39faa76d66c0f28ace77e51d0a4a27c388e3faf6d6c2c756bcef9d20d5ea7`.
The archived original files retain their exact bytes. The source manifest also
names the current 3.5 MiB Condvar control binary, which is intentionally not
committed. Its recorded SHA-256 is
`7180d09f44ebfbe17ead4323b3ac9bf1dafe1c2d5fd2f9214007e034398f65b9`.
No Tokio subject binary had reached the frozen artifact boundary, and no
compiled binary is committed here.

The original source boundary recorded workspace source at:

| Input | Value |
| --- | --- |
| Workspace commit | `fb20220568a4dfc80e8599b0722ffdd24a2e9314` |
| Workspace tree | `2038b2b7907f41673c125c2d955f7ed476b55ad3` |
| Tokio version | `1.52.3` |
| Tokio `notify.rs` SHA-256 | `505810fc9ab84827511c519be40b7e9b00126a9c984bc07a709fd6c62f3a885f` |

`Cargo.toml.original`, `Cargo.lock`, [`SOURCE-BOUNDARY.md`](SOURCE-BOUNDARY.md), `src/`, `tests/`,
and `scripts/` are exact copies. The `results/` directory retains the original
source manifest, dependency-feature record, workspace identities and hashes,
clean-status record, and post-manifest file inventory. Run
`python3 verify-original-source-manifest.py` from this directory to verify all
22 retained manifest entries and the recorded digest of the omitted control
binary. `committed-subset-sha256.txt` covers every committed archive file
except itself.

## Replay manifest

The replay `Cargo.toml` semantically differs from the preserved original by
adding a private `[workspace]` boundary and replacing its absolute
`dreamvm-process` dependency with a repository-relative path. This makes the
archive independently buildable without making it a DREAM workspace member.
The replay is a buildability check against the current checkout, not a new
measurement and not a reconstruction of the interrupted review.

From this directory, with an on-disk Cargo target:

```console
CARGO_TARGET_DIR=/path/on/disk/tokio-arrival-replay-target \
  cargo build --locked --release --all-targets

CARGO_TARGET_DIR=/path/on/disk/tokio-arrival-replay-target \
  cargo test --locked --release --lib --tests -- --test-threads=1

CARGO_TARGET_DIR=/path/on/disk/tokio-arrival-replay-target \
  cargo clippy --locked --release --all-targets -- -D warnings
```

The preserved scripts still name their original external paths. They are
provenance, not portable replay wrappers, and `measure.sh` must not be run from
this draft archive.

## Unclosed gates

The stopped packet leaves all of these gates open:

- add a benchmark-local `black_box` fence and revalidate pristine N=1;
- complete benchmark CLI fidelity and every observer-on and observer-off
  workload smoke;
- freeze reproducible observer and physical Tokio binaries from immutable
  source;
- receive two independent source and lifecycle review accepts;
- prove the effective one-CPU and two-CPU affinity used by the run;
- run the declared matched remote p1 and p2, wait-p1, burst-p1, N=1,
  movement, and close matrix exactly once;
- retain and review all perf rows, contextual unmatched wait-p2 and burst-p2
  rows, conservation output, arithmetic, source and binary hashes;
- write and independently review a report and complete final manifest;
- decide Tokio feasibility and cost only after those results exist; and
- keep production `ArrivalIngress`, real mailbox fold, L6 to L7 `Drop`
  authority, `RunLease`, weak-directory integration, attachments, and direct
  switch evidence open.

The deterministic Tokio tests are useful draft coverage for notification,
cancellation, duplicate prompt, movement, close, and shutdown mechanics. They
do not replace the missing source review, performance evidence, scoped cohort
proof, or production integration.
