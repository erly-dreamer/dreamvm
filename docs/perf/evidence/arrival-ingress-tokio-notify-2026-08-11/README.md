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

The draft targets Tokio 1.52.3. Source, tests, `Cargo.lock`, and the
[source boundary](SOURCE-BOUNDARY.md) retain its implementation context. Raw
session captures and host-specific manifests are not retained in the repository.

## Replay manifest

The replay `Cargo.toml` uses a private `[workspace]` boundary and a
repository-relative `dreamvm-process` dependency. Replay checks buildability
against the current checkout, not the interrupted review or historical timing.

From this directory, with an on-disk Cargo target:

```console
CARGO_TARGET_DIR=/path/on/disk/tokio-arrival-replay-target \
  cargo build --locked --release --all-targets

CARGO_TARGET_DIR=/path/on/disk/tokio-arrival-replay-target \
  cargo test --locked --release --lib --tests -- --test-threads=1

CARGO_TARGET_DIR=/path/on/disk/tokio-arrival-replay-target \
  cargo clippy --locked --release --all-targets -- -D warnings
```

The historical scripts require `PACKET_ROOT` pointing to a prototype copy
outside the repository. In that copy, update the manifest's
`dreamvm-process` dependency path to the checkout being compared before
running the scripts. Do not use `measure.sh` from this unqualified draft
as a decision-bearing measurement.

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
- review paired perf results, contextual unmatched wait-p2 and burst-p2 rows,
  conservation output, and arithmetic, keeping useful captures outside Git;
- write and independently review a concise sanitized report;
- decide Tokio feasibility and cost only after those results exist; and
- keep production `ArrivalIngress`, real mailbox fold, L6 to L7 `Drop`
  authority, `RunLease`, weak-directory integration, attachments, and direct
  switch evidence open.

The deterministic Tokio tests are useful draft coverage for notification,
cancellation, duplicate prompt, movement, close, and shutdown mechanics. They
do not replace the missing source review, performance evidence, scoped cohort
proof, or production integration.
