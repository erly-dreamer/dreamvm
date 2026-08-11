# Safe resident-store and run-lease physical choice

## Decision

Select candidate B, one scheduler-local `HashMap<ResidentKey, SlotId>` plus a
stable slot-id arena, for the C3 resident store. Select a non-cloneable,
thread-bound lease which owns the extracted `Box<ResidentBody>` and exclusively
borrows the whole store. The result closes the physical store and local lease
recovery decision. It does not implement production storage or select the
ArrivalIngress frontier.

Candidate B reduces every measured operation-loop median. At 100K residents it
reduces dequeue and release by 39.82%, keyed withdraw and exact restore by
41.45%, cross-priority relink by 40.62%, and close and same-key reuse by 31.65%.
Its direct-construction RSS median is 1,268 KiB above A, about 13.0 bytes per
resident. Geometric growth leaves B with capacity for 160K slots after growing
from 10K to 100K, so production reservation and shrink policy remains an
integrated density gate.

The [machine-readable sidecar](resident-store-run-lease-choice-2026-08-11.json)
contains every loop sample, RSS sample, retained operation-loop aggregate perf
counter, layout size, source-level probe count, output checksum, arithmetic
result, artifact digest, and validation classification used below.

## Candidates

Both candidates are safe Rust and use DREAM's packed `(id, serial)` u64 key,
its identity hasher, a 1,392-byte representative body, four priority lanes, and
one owned `!Send` lease. The frozen prototype names its local u64 alias
`LocalPidKey`; that alias is not the public cached 16-byte
`dreamvm-process::LocalPidKey`, which also retains a `VmIdentityDomain`. The
selected production spelling below is the private scheduler-owned
`ResidentKey(u64)`. Its store validates the complete pid against its one domain
before packing the coordinate, which never grants resident, lifecycle, flight,
or exported numeric authority.

The 1,392-byte prototype body represents the old inline `Process` plus `Task`
cohort used to compare topology. It is not a size claim for the selected
production `ResidentBody`, whose BEAM execution payload is lazy and out of
line. Production layout and density remain an integrated gate.

The schematic renames the prototype-local alias `PrototypePidKey` for rejected
candidate A and uses the selected production spelling `ResidentKey` for B.
Candidate A stores keyed links directly in the resident map:

```text
HashMap<PrototypePidKey, ResidentSlot {
    body: Option<Box<Body>>,
    membership,
    prev: PrototypePidKey,
    next: PrototypePidKey,
}>
```

Candidate B separates identity lookup from direct indexed links:

```text
HashMap<ResidentKey, SlotId>
Vec<ResidentSlot {
    key: ResidentKey,
    body: Option<Box<Body>>,
    membership,
    prev: SlotId,
    next: SlotId,
    slot_generation,
    free_next,
}>
```

The `Vec` may relocate, but links use stable indices and each body remains at
one boxed address. A lease borrows the whole store rather than a map or arena
entry, so insertions and rehash can occur through lease methods without
invalidating the body.

The target's measured type sizes are:

| Item | A | B |
| --- | ---: | ---: |
| Membership | 32 B | 24 B |
| Resident slot | 56 B | 64 B |
| Map bucket tuple | 64 B | 16 B |
| Whole-store lease | 32 B | 32 B |

## Environment and provenance

The perf measurements used CPU 0 on `zeek`, an x86_64 host with an AMD Ryzen AI
MAX+ 395, 32 logical CPUs, and Linux 7.1.6. The tools were Rust 1.95.0 with LLVM
22.1.2 and perf 7.1.1-1. The run was not a quiet-host product comparison.
Candidate blocks were not alternated. The large topology differences inform a
physical design choice, not a retained statistical performance guarantee for
production DREAM.

The reviewed evidence boundary is:

| Artifact | SHA-256 |
| --- | --- |
| `Cargo.toml` | `106282a7917dc816ca280b1b5c3268c686f0df9b5f4ecd922f743c20aad360a3` |
| `Cargo.lock` | `02f293c12c8aaa9db151e335d3526ed68eb83748882f1e9757aa132f85209aaf` |
| Prototype source | `5c6545b67f8697b13e6b149329b5077057bd754339ea94a4acc6e4950565bdaa` |
| Release binary | `0fd02c67cd8f6c4ac41865b27129c42740fbb44488cd5be37ffcf059fa6255e8` |
| Reviewed report | `30ec90990c1120468981171f45a6d64f557a5322a651b23afcfe34016b75a7a9` |
| Complete evidence manifest | `9ad4bc94bfcaf6e793e84d58478a6cc3d2f06e84aaf718c48d2dd2ba3a5a9d9c` |

The original manifest covers the build manifest and lock, source, scripts,
binary, environment, raw CSV, stdout, stderr, validation, and reviewed report.
Those external paths and hashes remain the execution provenance. The durable
[evidence archive](../evidence/resident-store-run-lease-choice-2026-08-11/README.md)
now preserves every original source and result file except the compiled
release binary. Its archived-file manifest has 90 entries and SHA-256
`776125f64532c7a26cb28e2f8da4beec6c68c42e8aaef1c108ca8247b0804c4d`.
The archive also supplies a standalone replay manifest without changing the
reviewed original manifest. The adjacent JSON sidecar preserves the complete
numeric evidence used for the decision.

## Exact commands

The historical run used these paths outside the worktree:

```console
prototype=/home/devuser/dream-slot-2-disk/tmp/resident-choice-prototype
results=/home/devuser/dream-slot-2-disk/tmp/resident-choice-results
binary=/home/devuser/dream-slot-2-disk/resident-choice-target/release/resident-choice-prototype

CARGO_TARGET_DIR=/home/devuser/dream-slot-2-disk/resident-choice-target \
  cargo build --release --manifest-path "$prototype/Cargo.toml"

sha256sum "$prototype/Cargo.toml" "$prototype/Cargo.lock" \
  "$prototype/src/main.rs" "$binary"
rustc -Vv
perf --version
uname -a
lscpu
```

Every perf invocation used this exact function:

```console
run_perf() {
  local candidate=$1
  local operation=$2
  local residents=$3
  local iterations=$4
  local repeats=$5
  local stem="${candidate}-${operation}-${residents}-${iterations}"
  taskset -c 0 perf stat -x, -r "$repeats" -o "$results/${stem}.csv" \
    -e task-clock:u,cycles:u,instructions:u,branches:u,branch-misses:u,cache-misses:u,minor-faults,major-faults \
    -- env PROTOTYPE_VALIDATE=0 "$binary" "$candidate" "$operation" \
      "$residents" "$iterations" > "$results/${stem}.out"
}
```

The measured matrix was:

```console
for candidate in a b; do
  run_perf "$candidate" memory 10000 0 5
  run_perf "$candidate" memory 100000 0 5
  run_perf "$candidate" run 10000 10000000 5
  run_perf "$candidate" withdraw 10000 10000000 5
  run_perf "$candidate" priority 10000 10000000 5
  run_perf "$candidate" close 10000 5000000 5
  run_perf "$candidate" rehash 10000 90000 5
  run_perf "$candidate" run 100000 10000000 5
  run_perf "$candidate" withdraw 100000 10000000 5
  run_perf "$candidate" priority 100000 10000000 5
  run_perf "$candidate" close 100000 1000000 5
done
```

The actual scripts split the 10K and 100K groups but used the same function and
matrix. For each perf row, the binary also ran once through this function at
the same population and iteration count. It therefore performed the exhaustive
validator in a separate process:

```console
run_validation() {
  local candidate=$1
  local operation=$2
  local residents=$3
  local iterations=$4
  local stem="${candidate}-${operation}-${residents}-${iterations}"
  "$binary" "$candidate" "$operation" "$residents" "$iterations" \
    > "$results/${stem}.validation.out"
}
```

`run_validation` used the same candidate, operation, population, and iteration
matrix shown above. Panic conservation used:

```console
for candidate in a b; do
  "$binary" "$candidate" panic 10000 1 \
    > "$results/${candidate}-panic-10000-1.out" \
    2> "$results/${candidate}-panic-10000-1.err"
  "$binary" "$candidate" abnormal 10000 1 \
    > "$results/${candidate}-abnormal-10000-1.out" \
    2> "$results/${candidate}-abnormal-10000-1.err"
done
```

The `panic` case catches dispatch while the outer scope still owns the lease.
The `abnormal` case moves the armed lease into a panicking closure, runs its
destructor during unwind, observes `RecoveryPending`, and publishes exactly one
owner recovery.

## Coverage and validation

Keyed workloads use step `1_103_515_247` and offset `12_345`. The step is
coprime to both populations, and a startup assertion requires that fact. Every
resident is visited before the key sequence repeats. Priority selection uses
`(iteration / residents + iteration)` parity, so a resident changes priority
lanes on its next full-cycle visit.

The separate validators exhaustively walk every lane head, tail, previous, and
next link; unique queue membership and final order; body presence and phase;
A's map; B's bidirectional index, free list, and slot generations; close and
same-key directory generations; and the lease-generation frontier. The
prototype proves A's key plus lease-generation recovery and B's slot-id plus
slot-generation plus lease-generation recovery.

Immediate same-key reuse leaves B's final free list empty, so that final walk
is vacuous for retained entries. The close workload separately exercises the
slot push and pop, and the validator checks the reused slot generation. Every
A and B workload produces the same exact final checksum; the sidecar records
each value.

It does not capture expected VM, PID, directory, route, or lifecycle values at
lease acquisition. Production must prove those checks, resident generation,
active attachment extraction and recovery, and thread-home finalization during
the direct switch.

## Measurement semantics

The binary's `elapsed_ns` timer begins after population and stops immediately
after the requested operation. The loop column below is the median of the five
stdout values produced by `perf stat -r 5`. RSS is likewise the median of five
`VmRSS` values read while the populated candidate is live.

The task-clock, instruction, and cache-miss columns are the aggregate means
emitted by `perf stat -r 5`. They cover the whole process, including population,
the operation, layout and RSS output, checksum, and destruction. Validators
are excluded. These are not transition-only counters. Setup dilution is
largest in the 10K-to-100K growth row.

## Density

| Residents | A RSS median | B RSS median | B minus A |
| ---: | ---: | ---: | ---: |
| 10,000 | 16,704 KiB | 16,912 KiB | 208 KiB |
| 100,000 | 146,536 KiB | 147,804 KiB | 1,268 KiB |

At 100K, the observed difference is 12.98432 bytes per resident, 0.93% of the
representative body. RSS includes allocator and process noise. The direct B
construction has arena capacity 100K, but growth from 10K ends with arena
capacity 160K while A's map capacity is 114,688. Untouched pages may not all
appear in RSS. Production must measure an explicit exact-reservation, bounded
chunk, cold-shrink, or equivalent policy; the RSS row is not a global metadata
bound.

## Operation results

B relative to A at 10K residents:

| Workload | Loop median | Whole task clock | Whole instructions | Whole cache misses |
| --- | ---: | ---: | ---: | ---: |
| Dequeue, run, release | -44.86% | -42.90% | -48.59% | +12.95% |
| Keyed withdraw, exact restore | -46.15% | -45.73% | -49.34% | -48.14% |
| Keyed cross-priority relink | -32.68% | -32.92% | -39.53% | +0.18% |
| Close, same-key reuse | -20.40% | -20.55% | +4.59% | -27.73% |
| Grow 10K to 100K during lease | -2.40% | -5.31% | -6.16% | +4.15% |

B relative to A at 100K residents:

| Workload | Loop median | Whole task clock | Whole instructions | Whole cache misses |
| --- | ---: | ---: | ---: | ---: |
| Dequeue, run, release | -39.82% | -34.48% | -48.00% | -12.88% |
| Keyed withdraw, exact restore | -41.45% | -38.48% | -48.80% | -21.11% |
| Keyed cross-priority relink | -40.62% | -39.46% | -39.09% | +17.32% |
| Close, same-key reuse | -31.65% | -31.13% | +6.79% | -71.35% |

The 100K priority workload is the important negative counter: B has 17.32%
more whole-process cache misses even though its loop median, task clock, and
instructions improve substantially. Close executes more instructions under B
at both populations but is faster and has fewer cache misses. The decision does
not hide either tradeoff.

For a nonempty lane and interior keyed target, source-level identity-map probe
counts are:

| Workload | A | B |
| --- | ---: | ---: |
| Dequeue and release | 8 | 0 |
| Keyed withdraw and exact restore | 11 | 1 |
| Keyed withdraw and priority release | 9 | 1 |
| Close and same-key reuse | 11 | 3 |

Growth by `n` residents while one body is leased uses `8 + 3n` identity-map
probes in A and `1 + n` in B. B's direct dequeue begins with a slot id and pays
no PID hash. A keyed B operation pays one identity lookup and then uses arena
indices for validation and relink.

## Lease and production boundary

The selected lease owns `Option<Box<ResidentBody>>` plus
`&mut ResidentStore`. It does not borrow an entry across dispatch. Normal
dispositions validate every fallible condition while the body is armed and
then enter an infallible consuming tail. Armed `Drop` restores the body
allocation-free to the exact leased slot as `RecoveryPending` without queue
publication. The scheduler must consume recovery into one restore or close
before minting another lease.

Candidate B and this lease law are accepted for the ADR 0043 physical
amendment. The production switch still owns full generation validation,
attachment extraction and recovery, the `DriveRustProcess` semantic-authority
cut, the fast-resume raw-probe cut, density under the selected growth policy,
and all joined close and transfer evidence.

ArrivalIngress remains open. This prototype does not exercise concurrent
append and take, accepted and observed frontiers, wake-claim Drop, route
restamping, movement, park, close, or lazy N=1 installation. No frontier or
wake encoding follows from these topology results.
