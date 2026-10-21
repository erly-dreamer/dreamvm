# Safe ArrivalIngress physical choice

## Decision

Select candidate A, the one-mutex cohort, as the safe physical encoding for
`ArrivalIngress`. Reject candidate B, the packed-atomic wake challenger. This
decision selects no production consumer and changes no runtime path.

Candidate B does not produce the required repeatable improvement of at least
2% in isolated remote stage-and-drain loop time or aggregate whole-process
instructions outside the observed spread. Its four remote loop medians range
from 0.37% lower to 1.12% higher than A, while its instruction aggregates are
2.14% to 2.82% higher. B requests exactly the same representation bytes and
shows no consistent or material setup-RSS benefit.

The [machine-readable sidecar](arrival-ingress-choice-2026-08-11.json) retains
the complete derived matrix used for the decision: every elapsed-time sample,
setup-RSS sample, aggregate perf counter, fixed-work denominator, requested-
byte total, layout fact, validation classification, and artifact digest.

## Candidates and authority law

Candidate A uses the route mutex to gate lifecycle and lazy ingress install.
Once installed, one ingress-state mutex owns admission, staged work, accepted
and observed frontiers, wake state, admitted NIF reservations, and begun owner
batches. The queued-count atomic is only an optimistic hint. A move-only
`WakeClaim` and queued move-only `WakeNotice` are prompts. Close waits admitted
NIF reservations and begun owner batches. It does not wait a stalled prompt
before terminalizing accepted queued work.

Candidate B preserves that lifecycle and ownership law but packs the wake tag
and generation into one atomic word. All other state remains under the same
safe locks. Both candidates are safe Rust, and neither is a runtime selector,
feature, production adapter, or shadow authority.

The representative payload is non-Copy, drop-counted, 32 bytes, and aligned to
8 bytes. Compile-time assertions bind those dimensions to the current public
`StagedEntry`. It measures queue and notice mechanics only. `OffHeapTerm`
detach, signal backing allocation, mailbox folding, materialization, I/O
interception, and process effects are outside the measured operation.

## Environment and provenance

The host was `zeek`, an x86_64 AMD Ryzen AI MAX+ 395 running Linux 7.1.6. The
tools were Rust and Cargo 1.95.0, LLVM 22.1.2, and perf 7.1.1. Single-producer
rows used CPU 0. Two-producer and blocking-park rows used effective CPUs 0 and
1, which were distinct cores in the same socket and maximum-frequency class.
This was not a quiet-host production benchmark.

The reviewed evidence boundary is:

| Artifact | SHA-256 |
| --- | --- |
| Source manifest | `21abdd2d9cd157c0f3b9e5026d916beed00140d8daa95d66be2096a6bff3af1a` |
| Accepted premeasurement manifest | `dd5c838c9388e701cfafb3ade0553d1cbfb61b3a65e76d58acc36ee4a285962b` |
| Physical binary | `7180d09f44ebfbe17ead4323b3ac9bf1dafe1c2d5fd2f9214007e034398f65b9` |
| Observer binary | `314a4afc5e9ebe0d60773f4e5c63e96c5cd6392dbcd213a31b3347840051281a` |
| Validation log | `d0ef313c6002ca658518ba3f41b50e79a151e6944395f98a5575505f6ff0a1c0` |
| Reviewed report | `0d7ca7cfb5e2f3c5665ccec37dfa6e7b8e60e1953b7582a72969f0111bf44cf0` |
| Complete evidence manifest | `71772eeb28c72de5a2ad4aa7884ad417f131b758208d5e8e1a3085cea99ccffe` |
| Committed-subset manifest | `47ee3a7cea428ee949fc19f57ceec44fd181c5b2ad56299f2eaeacd2ff2dc5cc` |

The complete manifest covers the Cargo inputs, source, scripts, binaries,
environment, validation, every raw command, JSON output and perf CSV, and the
reviewed report. These hashes are provenance, not an external dependency for
the numeric record. The adjacent JSON sidecar keeps the derived decision data
inside the repository.

The complete nonbinary proof is retained in the
[durable evidence archive][arrival-ingress-evidence].
It preserves the original manifest and external path, all source, tests,
scripts, raw rows, logs, and a repository-relative replay manifest. Compiled
binaries and build directories remain excluded; their reviewed identities are
retained above and in the archive. The committed-subset manifest covers the
178 archived inputs and metadata files other than itself.

[arrival-ingress-evidence]: ../evidence/arrival-ingress-choice-2026-08-11/README.md

## Exact build and run

The frozen external evidence root was:

```console
root=/home/devuser/dream-slot-2-disk/arrival-ingress-choice-2026-08-11
export CARGO_TARGET_DIR="$root/target"
export TMPDIR="$root/tmp"
mkdir -p "$CARGO_TARGET_DIR" "$TMPDIR" "$root/artifacts"

cargo build --manifest-path "$root/Cargo.toml" --release \
  --bin arrival-bench
cp "$CARGO_TARGET_DIR/release/arrival-bench" \
  "$root/artifacts/arrival-bench-observer"

cargo build --manifest-path "$root/Cargo.toml" --release \
  --bin arrival-bench --no-default-features --features benchmark
cp "$CARGO_TARGET_DIR/release/arrival-bench" \
  "$root/artifacts/arrival-bench"
```

Validation used:

```console
bash "$root/scripts/validate.sh"
```

The complete measurement command was:

```console
ARRIVAL_BENCH_CPU_P1=0 ARRIVAL_BENCH_CPU_P2=0,1 \
  ARRIVAL_BENCH_REPS=5 bash "$root/scripts/measure.sh"
```

For each matrix row the script retained the exact expansion of:

```console
taskset -c "$affinity" perf stat -x, -r 5 \
  -e task-clock:u,cycles:u,instructions:u,branches:u,branch-misses:u,cache-misses:u,minor-faults,major-faults \
  -o "$raw/$label.perf.csv" -- "$root/artifacts/arrival-bench" \
  "$candidate" "$workload" "$population" "$install_percent" \
  "$producers" "$iterations" "$burst" \
  > "$raw/$label.stdout.jsonl"
```

The JSON sidecar records all concrete arguments. The source uses a full-cycle
key sequence and validates every retained queue, responsibility, generation,
and payload outcome instead of relying on a checksum alone. Two-producer timing
starts after both workers reach a second release barrier. The park row asserts
that the lane is empty before entering the real condition-variable wait and
records one blocking wait per iteration.

## Validation

The retained validation log records:

- deterministic protocol and injected-fault tests passing;
- property state-machine tests passing;
- exact-candidate scoped Loom tests passing for A and B;
- layout and feature-erasure checks passing;
- clippy passing for observer, physical, and Loom compositions;
- rustfmt passing; and
- the same smoke matrix passing with observers enabled and erased.

Scoped Loom drives the candidates' actual route, cohort, ingress, wake, lane
mutex, atomic, and condition-variable methods. It covers stage versus close,
stage and post versus movement, move versus close, admitted NIF commit and
trace-only Drop, owner and batch Drop, entry recovery, shared-lane isolation,
close waiting for a begun batch but not a prompt, queue before notify,
coalescing, shutdown, and negative controls. The bound is four threads, 1,024
branches, 10,000 permutations, and preemption bound two.

Loom does not instrument standard-library `Arc` reference counts or the weak
seat tombstone. Deterministic fresh-cell, close-before-install, stale-pin,
queued-notice fencing, and reuse tests cover that lifetime law. Production PID
directory, Tokio Notify, scheduler ownership, owner-batch panic recovery, and
real mailbox folding remain outside this evidence.

Across all physical rows, accepted equals observed plus terminal, applied
equals observed, and queue, reservation, batch, prompt, and payload ownership
settles. Fixed transactions, entries, and blocking waits match requested work.
Every observer and fault field is zero in the physical binary.

Each queued notice owns its exact old-cell pin and route and wake stamp.
Movement holds the episode. Finish installs the destination route and rearms
the same wake generation under the route and ingress locks. The armed claim
then captures and posts a current-route replacement before eventual resident
and runnable publication. A stale stamp cannot target a fresh cell.

Transport shutdown first terminalizes every cell. While the VM retains the
sole strong transport root, it calls `NoticeTransport::shutdown()`. That call
returns typed batches, which the scheduler classifies outside lane locks. Only
then does the VM drop the root. A terminal old-cell notice is inert and releases
only its own pin; a live `Posted` notice is never silently dropped.

## Timing and counters

Loop and setup-RSS values are medians of five JSON rows. Perf values are the
aggregate means emitted by `perf stat -r 5`. Perf includes construction, the
operation loop, validation, output, and destruction. Only `elapsed_ns`
isolates the operation loop. Density rows have an empty operation loop.

`B time` is B's isolated-loop median relative to A. `B instr` and `B cache` are
B's whole-process aggregate perf values relative to A.

| Workload | A median ms | B median ms | B time | A instructions | B instructions | B instr | B cache |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| remote 10K, one producer | 678.862 | 680.784 | +0.28% | 2,669,799,889 | 2,745,089,875 | +2.82% | -6.09% |
| remote 10K, two producers | 190.917 | 193.052 | +1.12% | 934,857,026 | 958,665,539 | +2.55% | -3.52% |
| remote 100K, one producer | 1,915.048 | 1,908.005 | -0.37% | 5,668,062,597 | 5,820,962,512 | +2.70% | -0.08% |
| remote 100K, two producers | 763.608 | 764.576 | +0.13% | 2,646,434,427 | 2,703,050,883 | +2.14% | -2.18% |
| burst 64, 10K | 187.653 | 188.563 | +0.48% | 797,418,145 | 821,520,855 | +3.02% | -4.68% |
| burst 64, 100K | 393.589 | 389.080 | -1.15% | 1,852,732,890 | 1,903,257,721 | +2.73% | -4.24% |
| burst 1,024, 10K | 180.067 | 181.149 | +0.60% | 760,113,577 | 783,454,268 | +3.07% | -26.89% |
| burst 1,024, 100K | 361.918 | 363.063 | +0.32% | 1,802,045,135 | 1,851,046,637 | +2.72% | -17.15% |
| first install, 10K | 7.097 | 7.090 | -0.10% | 52,317,238 | 53,357,322 | +1.99% | +11.43% |
| first install, 100K | 83.148 | 81.684 | -1.76% | 526,267,153 | 536,667,212 | +1.98% | +25.52% |
| pristine N=1 | 5.476 | 5.437 | -0.73% | 160,312,397 | 160,312,245 | 0.00% | -5.11% |
| installed external N=1 | 653.281 | 652.077 | -0.18% | 2,547,336,971 | 2,622,337,142 | +2.94% | -8.48% |
| blocking park | 1,115.365 | 1,116.396 | +0.09% | 494,270,536 | 502,476,245 | +1.66% | -1.88% |
| movement restamp | 211.967 | 212.061 | +0.04% | 813,136,988 | 833,736,865 | +2.53% | -5.75% |
| close and reuse | 87.348 | 87.253 | -0.11% | 367,836,212 | 376,736,150 | +2.42% | +3.10% |

The one-operation N=1 first-install row is retained in the sidecar but is too
small for a useful elapsed-time percentage. A and B aggregate 337,768 and
337,842 instructions. B's only separated nontrivial loop advantage is 1.15%
on the 100K burst-64 row, below the threshold and accompanied by 2.73% more
instructions.

The outside-spread check uses `(max - min) / median` for loop percent spread.
Loop RSD is the sample standard deviation divided by the arithmetic mean. The
instruction RSD is the percentage emitted by `perf stat -r 5`. The remote
selection rows were:

| Remote row | A loop spread | B loop spread | A loop RSD | B loop RSD | A instruction RSD | B instruction RSD |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 10K, one producer | 28.99% | 0.83% | 12.22% | 0.33% | 0.00% | 0.00% |
| 10K, two producers | 1.16% | 0.96% | 0.53% | 0.38% | 0.02% | 0.02% |
| 100K, one producer | 1.51% | 2.07% | 0.59% | 0.91% | 0.00% | 0.00% |
| 100K, two producers | 0.63% | 1.10% | 0.25% | 0.44% | 0.03% | 0.02% |

No remote row has a B improvement of 2%, even before applying the spread
requirement. The first A 10K single-producer sample is retained rather than
discarded and explains that row's large spread.

One-producer checksums are stable across repeats and candidates. Two-producer
checksums vary because legal cross-sender interleaving changes the global fold
order. Each sender's FIFO, accepted and observed counts, terminal accounting,
and applied work remain fixed. The sidecar retains every checksum sample.

## Density

Both candidates request identical representation bytes at every installation
rate. B's protected state is 144 bytes versus A's 168 bytes, but both ingress
allocations are 192 bytes. Padding therefore erases the packed word's nominal
size reduction.

`Requested` includes cell and ingress storage, shared transport requested
storage, and estimated `Arc` control blocks. It excludes the common benchmark
cell-vector backing. It is requested-capacity accounting, not allocator-exact
RSS.

| Population | Installed | Requested bytes per resident, A and B | A setup RSS MiB | B setup RSS MiB | B minus A MiB |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 10K | 0% | 168.02 | 2.066 | 2.098 | +0.031 |
| 10K | 1% | 170.42 | 2.133 | 2.129 | -0.004 |
| 10K | 10% | 192.02 | 2.363 | 2.391 | +0.027 |
| 10K | 100% | 408.02 | 4.703 | 4.715 | +0.012 |
| 100K | 0% | 168.00 | 20.051 | 20.039 | -0.012 |
| 100K | 1% | 170.40 | 20.324 | 20.316 | -0.008 |
| 100K | 10% | 192.00 | 22.656 | 22.621 | -0.035 |
| 100K | 100% | 408.00 | 45.984 | 45.992 | +0.008 |

The transport starts with zero notice capacity. Taking a batch transfers its
allocation to the consumer, so later posts can allocate. Injected Capacity
tests prove pre-enqueue ownership recovery. They do not prove recoverable
allocator OOM, and an armed retry that also fails is an invariant-fatal
prototype path.

## Open production work

The physical decision is complete, but the production cut remains open. It
must:

- replace `InboxProducer` and the current wake conventions directly, without a
  selector or shadow ingress owner;
- preserve real mailbox fold, signal ordering, EEP-76 priority, NIF trace, and
  pinned-OTP behavior rather than the content-blind representative workload;
- close owner-batch panic recovery and payload conservation while a real
  `RunLease` may own the resident;
- integrate the PID directory's weak tombstone, route publication, movement,
  close, shutdown, and nonwrapping generation laws;
- preserve exact old-cell notice pins and stamps, the held-episode movement
  sequence, and typed shutdown classification without dropping a live
  `Posted` notice;
- join the selected stable indexed `ResidentStore` and queue-membership switch;
  and
- retain the zero-shared-work pristine N=1 path while reconciling any lazily
  installed external-ingress cohort before park or owner change.

The condition-variable transport proves a durable queue-predicate and wake
ordering model. It does not select [Tokio Notify](../evidence/arrival-ingress-tokio-notify-2026-08-11/README.md)'s exact production cost. Stage
classes are content-blind, only `SendPlain` is performance-measured, NIF trace
reservations are correctness-tested but not benchmarked, and `PortExit` and
`DeferredMessage` have no current non-test producer.
