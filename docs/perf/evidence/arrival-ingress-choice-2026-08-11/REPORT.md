# ArrivalIngress physical choice

Date: 2026-08-11

## Outcome

Select candidate A, the mutex-cohort encoding, as the safe default for the
production ArrivalIngress design. Reject candidate B, the packed-atomic wake
challenger.

Candidate B did not produce the required repeatable improvement of at least
2% in isolated remote stage and drain loop time or aggregate whole-process
instructions outside the observed spread. Its four remote instruction
aggregates are 2.14% to 2.82% higher than candidate A. Its remote loop medians
range from 0.37% lower to 1.12% higher. Candidate B gives no requested-byte
gain and no consistent or material setup-RSS gain in this representation.

This selection covers the safe physical encoding for accepted and observed
frontiers, wake authority, coalescing, and scheduler-home notice transport.
It does not close the production integration obligations listed below.

## Compared representations

Candidate A is the correctness baseline. One mutex cohort owns the route,
admission, queue, accepted and observed frontiers, wake state, reservations,
and owner-batch responsibility. The typed move-only WakeClaim and queued
WakeNotice are prompts. Begun batches and admitted NIF reservations are the
responsibilities that terminal close must wait for.

Candidate B keeps the same lifecycle, ownership, queue, transport, and
fresh-cell laws, but packs the wake tag and generation into an atomic word.
The rest of the state remains protected by the same safe locks. This isolates
the physical question without introducing unsafe code or a runtime selector.

Both candidates use a non-Copy, drop-counted, 32-byte and 8-byte-aligned
representative payload. Compile-time assertions bind those dimensions to the
workspace's current public `StagedEntry` representation.

## Frozen provenance

The workspace input was clean at:

- HEAD: `e7e778a280cd7c61e4b9e59e2fb968a6dd1eaec1`
- tree: `ed1cfeb5d4ec4cb5aa677616624b31cf7563890a`

The frozen source manifest SHA-256 is
`21abdd2d9cd157c0f3b9e5026d916beed00140d8daa95d66be2096a6bff3af1a`.
It binds Cargo inputs, both candidates, the common transport, the benchmark,
the validation suites, and every execution script. The complete accepted
pre-measurement manifest SHA-256 is
`dd5c838c9388e701cfafb3ade0553d1cbfb61b3a65e76d58acc36ee4a285962b`.

The measured physical binary SHA-256 is
`7180d09f44ebfbe17ead4323b3ac9bf1dafe1c2d5fd2f9214007e034398f65b9`.
It is byte-identical to the final ordinary release build. The separate
observer binary SHA-256 is
`314a4afc5e9ebe0d60773f4e5c63e96c5cd6392dbcd213a31b3347840051281a`.
Validation-only fault markers are absent from the physical binary and present
in the observer binary. All observer and fault counters report zero in every
physical result row.

## Correctness evidence

The retained validation log records:

- deterministic protocol and fault tests passing;
- property state-machine tests passing;
- layout and feature-erasure tests passing;
- exact-candidate scoped Loom models passing under candidate A and B;
- clippy passing for observer, physical, and Loom feature compositions;
- rustfmt passing;
- the same smoke matrix passing with observers enabled and erased.

The scoped Loom tests exercise the actual candidate route, cohort, ingress,
wake, lane mutex, atomic, and condition-variable methods. They cover stage
versus close, stage and post versus movement, move versus close, admitted NIF
commit and trace-only Drop, owner and batch Drop, entry recovery, shared-lane
cell isolation, close waiting for a begun batch but not a prompt, queue-before-
notify, coalescing, shutdown, and negative controls. Bounds are four threads,
1,024 branches, 10,000 permutations, and preemption bound two.

The model intentionally does not instrument standard-library Arc reference
counts or the Weak seat tombstone. Deterministic fresh-cell, close-before-
install, stale-pin, queued-notice fencing, and reuse tests cover that lifetime
law separately. It also does not claim production PID-directory, scheduler,
or Tokio Notify integration.

Transport shutdown is legal only after every cell has been terminalized.
Shutdown returns exact typed notice batches. The scheduler classifies those
notices outside lane locks, where an old-cell Terminal notice is a no-op and
releases only its own cell pin. Silently dropping a live Posted notice is not
allowed.

## Measurement method

The exact command was:

```text
ARRIVAL_BENCH_CPU_P1=0 ARRIVAL_BENCH_CPU_P2=0,1 ARRIVAL_BENCH_REPS=5 bash scripts/measure.sh
```

The host was an AMD Ryzen AI MAX+ 395 on Linux 7.1.6, with rustc 1.95.0,
Cargo 1.95.0, and perf 7.1.1. Single-producer rows ran on CPU 0. Two-producer
and blocking-park rows had an effective mask of CPUs 0 and 1, which are
distinct cores in the same socket and reported maximum-frequency class.

Every row retains the exact command, five JSON outputs, and one
`perf stat -r 5` CSV. Loop time and RSS numbers below are medians of the five
JSON rows.
Instruction and cache-miss numbers are the five-run perf aggregate means.
Perf counters cover construction, the operation loop, validation, output, and
destruction. Only `elapsed_ns` isolates the operation loop. Density rows have
an empty operation loop, so their perf counters describe the whole
construction and destruction workload.

The two-producer timer starts only after both workers are ready at a second
barrier. The blocking park row locks an empty home lane, releases the producer
at a barrier, and enters the real condition-variable wait before the producer
can enqueue. Its fixed blocking-wait denominator equals its iteration count.

Across all physical runs:

- accepted equals observed plus terminal;
- applied equals observed;
- recoverable queue, reservation, batch, and prompt responsibilities settle;
- fixed transaction and entry denominators match the requested work;
- all physical observer fields are zero;
- every nonconcurrent row has one stable checksum across repeats and
  candidates.

The two-producer checksum is intentionally order-sensitive and varies with
legal cross-sender interleaving. Per-sender order, accepted work, observed
work, applied work, and terminal conservation remain fixed. The raw checksum
for every run is retained rather than normalized away.

## Loop and counter results

`B time` is candidate B's median isolated loop time relative to A. `B instr`
and `B cache` are candidate B's aggregate perf counters relative to A.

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

The one-operation first-install N=1 row is retained in raw evidence but is too
small for a useful percentage. Candidate A and B aggregate 337,768 and
337,842 instructions respectively.

Candidate B's only separated, nontrivial loop-time advantage is 1.15% on the
100K burst-64 row. That is below the selection threshold and accompanies
2.73% more instructions. The 100K first-install median advantage is 1.76%,
below the threshold, and its run ranges overlap. No remote row reaches a 2%
candidate B improvement in either isolated loop time or aggregate
whole-process instructions.

## Density results

Both candidates retain the same requested representation bytes at every
population and installation rate. Candidate B's protected state is 144 bytes
versus candidate A's 168 bytes, but both Ingress allocations are 192 bytes.
The packed word therefore does not reduce the selected allocation footprint.

`Requested` includes cell and ingress storage, shared transport requested
storage, and estimated Arc control blocks. It excludes the common benchmark
`Vec<AnyCell>` backing, which is reported separately in every raw row. It is a
requested-capacity accounting, not allocator-exact RSS.

| Population | Installed | Requested bytes per resident, A and B | A median setup RSS MiB | B median setup RSS MiB | B minus A MiB |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 10K | 0% | 168.02 | 2.066 | 2.098 | +0.031 |
| 10K | 1% | 170.42 | 2.133 | 2.129 | -0.004 |
| 10K | 10% | 192.02 | 2.363 | 2.391 | +0.027 |
| 10K | 100% | 408.02 | 4.703 | 4.715 | +0.012 |
| 100K | 0% | 168.00 | 20.051 | 20.039 | -0.012 |
| 100K | 1% | 170.40 | 20.324 | 20.316 | -0.008 |
| 100K | 10% | 192.00 | 22.656 | 22.621 | -0.035 |
| 100K | 100% | 408.00 | 45.984 | 45.992 | +0.008 |

The transport begins with zero notice capacity. Taking a batch transfers its
allocation to the consumer, so later posts can allocate. Typed Capacity tests
prove pre-enqueue ownership recovery under injected reservation failure. They
do not prove recoverable allocator OOM, and an armed retry that also fails is
an invariant-fatal prototype path.

## Decision

The A-default selection rule required candidate B to show a repeatable gain of
at least 2% in isolated remote stage and drain loop time or aggregate
whole-process instructions, outside spread, with no N=1 work and no density,
movement, or close regression. Candidate B fails the performance threshold,
gives no requested-byte density benefit, and shows no consistent or material
setup-RSS benefit.

Candidate A remains the selected safe representation. The packed-atomic
candidate is rejected and must not become a production selector, feature, or
shadow authority.

## Scope and open production obligations

This experiment compares queue and notice mechanics. It does not measure
end-to-end signal production or mailbox folding. In particular:

- `OffHeapTerm` detach, allocation, and destruction are excluded;
- message and signal backing allocations are excluded;
- interpreter folding, materialization, I/O interception, and process effects
  are excluded;
- StageClass is content-blind; only SendPlain is performance-measured;
- NIF trace reservation and its optional trace plus payload lanes are tested
  for lifecycle correctness, not benchmarked;
- PortExit and DeferredMessage have no current non-test producer;
- the condition-variable transport models the durable queue predicate and
  wake ordering, not Tokio Notify's exact implementation cost;
- PID-directory sharding, route publication, scheduler ownership, and the
  production Weak tombstone integration remain unmeasured;
- production close must enforce terminalize-all before transport shutdown;
- production route, frontier, wake, cell, and directory generation exhaustion
  need the integrated fault proof;
- real signal payload allocation and installed-cell density remain integrated
  gates.

These obligations do not create a reason to retain candidate B. They are the
next integration work for the selected candidate A protocol.

## Evidence map

- `results/environment.txt` records host, affinity, toolchain, workspace input,
  and CPU policy observations.
- `results/raw/*.command.txt` records every exact invocation.
- `results/raw/*.stdout.jsonl` retains all per-run loop, RSS, fixed-work,
  layout, capacity, conservation, and checksum rows.
- `results/raw/*.perf.csv` retains all aggregate task-clock, cycles,
  instructions, branches, branch misses, cache misses, and page faults.
- `results/validation.stdout` retains focused correctness, Loom, layout,
  clippy, feature, and smoke evidence.
- `results/p2-smoke.stdout` independently binds the physical binary to the
  effective two-CPU mask and fixed-work park and producer smokes.
- `results/source-sha256.txt`, `results/workspace-input-sha256.txt`, and
  `results/binary-identity.txt` bind source, workspace inputs, and binaries.
- `results/premeasurement-all-artifact-sha256.txt` preserves the exact
  independently accepted pre-measurement manifest.
- `results/all-artifact-sha256.txt` is generated last and covers every retained
  source, script, binary, raw result, validation output, environment record,
  and this report except itself.
