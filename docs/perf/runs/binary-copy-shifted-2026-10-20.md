# Shifted-byte binary copying, 2026-10-20

Keep the shifted-byte `BinaryStorage::copy_bits` implementation. Unaligned
copies peel partial destination boundaries and combine source bytes for the
interior instead of writing each bit separately. This follows pinned OTP's
`erts_copy_bits_fwd` in `erts/emulator/beam/erl_bits.c`.

The [raw samples](binary-copy-shifted-2026-10-20.json.zst) establish a direct-crate
improvement for direct copies and fitting, growing and copy-on-write appends.
They do not refresh an original whole-runtime recovery row.

## Source and method

Both frozen release unit-test executables come from experiment source
`9fedad806501837c05be756827f504b13e1fd95d`, based on DREAM
`477b013aedcdd032ffc8cdb51a224d7b17a030ec` and erly
`5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`. The baseline uses the existing
per-bit path. Only the private test configuration
`--cfg dreamvm_copy_bits_candidate` enables the candidate in its real callers.
The accepted production cut removes that configuration and measurement harness;
Git retains the experiment source. These are optimized unit-test executables,
including their test-only instrumentation, rather than ordinary CLI products.

Build and smoke commands:

```sh
cargo test --release -p dreamvm-term --lib -- \
  --ignored --exact \
  binary_storage::tests::measure_copy_bits_baseline_or_candidate --nocapture
RUSTFLAGS='--cfg dreamvm_copy_bits_candidate' \
  cargo test --release -p dreamvm-term --lib -- \
  --ignored --exact \
  binary_storage::tests::measure_copy_bits_baseline_or_candidate --nocapture
```

Rust is 1.95.0, on an AMD RYZEN AI MAX+ 395. Both products run on CPU 8 with
the `powersave` governor. Workers acknowledge the CPU pause, and the integrator
checks that no build or test remains. CPU 8 and its SMT sibling 24 are idle in
the precheck. The runner records host and per-sample CPU snapshots.

`scripts/perf-fixed-compare.py` runs symmetric warmups, seven A/A pairs and
seven interleaved A/B pairs for each row, using `--peak-rss` and
`--task-cpu wait4-total`. User-mode instructions and cycles include the Python
observation wrapper and test executable. Child CPU and maximum RSS cover the
test executable. All setup, owner allocation, output validation and teardown
remain inside those process counters. The harness's inner elapsed times are
diagnostic only. Output digests agree in every comparison.

Direct and fitting cases process 16 MiB per sample. Fitting cases retain a
one-bit prefix throughout their append sequence. Growing and copy-on-write
cases append 8 MiB in total across populated owners, each containing a
same-size prefix plus one bit before the append. Copy-on-write snapshots stay
live through commit and retain their original bytes. The aligned control
copies a 1 MiB window repeatedly. Environment filters and exact commands are
in the raw artifact.

## Results

Changes compare A/B medians. CPU entries are baseline/candidate milliseconds.
RSS entries are changes in peak RSS; overlapping ranges do not establish a
footprint improvement.

| Workload and chunk | Instructions | Cycles | Child CPU, ms | Peak RSS |
| --- | ---: | ---: | ---: | ---: |
| Direct, 64 B | -94.21% | -93.61% | 222.905 / 6.295 | -0.63% |
| Direct, 4 KiB | -97.88% | -95.67% | 223.225 / 1.562 | +0.86% |
| Direct, 1 MiB | -97.94% | -95.71% | 223.533 / 1.573 | -0.91% |
| Fitting append, 64 B | -93.28% | -92.34% | 226.258 / 10.130 | -0.48% |
| Fitting append, 4 KiB | -97.71% | -94.86% | 225.891 / 3.936 | -0.58% |
| Fitting append, 1 MiB | -97.78% | -94.86% | 226.094 / 4.442 | +0.00% |
| Growing append, 64 B | -78.00% | -67.13% | 166.970 / 57.246 | +0.15% |
| Growing append, 4 KiB | -95.30% | -88.73% | 121.614 / 10.310 | -0.01% |
| Growing append, 1 MiB | -85.47% | -80.09% | 134.300 / 23.157 | +0.09% |
| Copy-on-write, 64 B | -75.99% | -70.15% | 158.123 / 49.450 | +0.16% |
| Copy-on-write, 4 KiB | -95.22% | -88.63% | 122.027 / 10.727 | +0.01% |
| Copy-on-write, 1 MiB | -85.45% | -80.13% | 135.121 / 23.924 | -0.10% |
| Aligned control, 1 MiB | -0.00% | +0.19% | 61.972 / 62.080 | +0.31% |

The largest absolute A/A child-CPU median change is 0.34%. The unaligned
improvements are far outside that control variation. The initial aligned
CPU increase of 0.17% has overlapping ranges, so the integrator extends that
control to 21 A/A and 21 A/B pairs with four times the work per sample.
Extended A/B changes are +0.001% instructions, +0.039% cycles and -0.004%
child CPU (345.802/345.787 ms). CPU ranges overlap at 244.631 to 351.769 ms
and 244.357 to 350.663 ms; the extended A/A CPU change is -0.18%. This gives
no aligned-path regression signal or precise timing-equivalence claim.

The algorithm allocates no scratch and changes no owner allocation call or
chosen backing capacity. The raw output records retained case-slot and
initial backing capacities for the owner workloads. Allocation counts are
not instrumented; peak-RSS ranges overlap. No memory saving is claimed.

## Retained correctness

The exhaustive direct test compares every source and destination offset,
empty and short extents, exact slice ends, existing prefixes, suffix bytes
and final low padding against an independent bitwise oracle. Fitting, growing
and copy-on-write tests use the production helper and preserve snapshots.
Both experiment configurations pass the complete release measurement smoke
with equal combined digest `e2accfeb6f389d07`. Fresh Luna and Sol reviews find
no copying or bounds defect. The private experiment configuration and harness
are removed after the decision.
