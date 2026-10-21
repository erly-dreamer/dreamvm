# Native leaf admission policy, 2026-10-21

Decision: reject the direct owning-crate `native-leaf-policy` experiment.
The target complete consumer costs 53.94 times the baseline child CPU and
34.10 times its user instructions. Preserve ordinary short-leaf nomination
and host arithmetic projection. This does not close S4 or establish a first
machine-native link.

An additional four A/A and four A/B target repetitions confirm the rejection:
child CPU rises 54.23 times and instructions rise 34.10 times. The initial
and confirmation phases retain their separate summaries and all raw records;
together they provide eleven paired A/B target observations.

## Frozen products

Source tag: `perf/native-leaf-policy-2026-10-21`, source
`4844d3bb30e8fb63bd035ccbe543df03ff57a52b`, tree
`ace7b7bfd8f468ec93cd0d4d9dfc3c1decb8f0db`.
The erly source is `5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`.
Cargo.lock SHA-256 is
`7a1ec44cca3ad99a141309d15c9270436753e12e993cfa693f5bf61f5a4e56d2`.
Rust is 1.95.0, LLVM 22.1.2, x86_64 Linux. The host is an AMD RYZEN AI
MAX+ 395 running Linux 7.1.6-arch1-1.

Both products are ordinary optimized CLI release executables, with default
embedded OTP/Elixir/source and jemalloc. Neither uses test-observability,
fault injection or diagnostic counters. The actual compiler-artifact
manifests record the selected feature closure. Baseline JIT features are
`default` and `execution-word-jit`; candidate additionally enables
`native-leaf-policy`. CLI features remain identical.

| Peer | ELF SHA-256 |
| --- | --- |
| Baseline | `fbe2b3eb249be60cf15fd5af9089863e2eba6fc2ca0cbbcfd0c3bae9f5b0a80f` |
| Candidate | `a388148a0412c14cda0ad7e7fdcef0c54c8e2572d2c11a67026bdfb0336bfb01` |

Build both peers from the frozen source with:

```sh
cargo build --release -p dreamvm-cli -p dreamvm-jit-cranelift --message-format=json
cargo build --release -p dreamvm-cli -p dreamvm-jit-cranelift --message-format=json \
  --features dreamvm-jit-cranelift/native-leaf-policy
```

Products and original manifests remain read-only under
`/home/devuser/dream-slot-4-disk/native-leaf-products-4844d3bb30/{baseline,candidate}`.
These manifests refer to the actual slot-4 source and build paths. Wrapper
hashes in the comparison JSON identify the checked launcher, not these ELFs.

## Mechanism and controls

The candidate removes the short-scalar-leaf nomination refusal and disables
`ArithmeticScalarCalls` arithmetic leaf projection globally for supported
short integer leaves. Calls then use ordinary external dispatch, cold
admission and the ready-callee driver through the existing execution-word
exit ABI 2.0. Actual callee entry and return were qualified separately on real
fixtures, including overflow deopt and boxed-input refusal, with cold and
prewarmed controls. The owning-crate strict clippy and both source reviews
were clean before measurement.

The baseline already projects these leaf operations in the host. Replacing
that cheap operation with current-ABI callee handoff tests an expensive
policy, not a generated machine-to-machine native link. No generated link
cell, ABI fusion or new native-call exit is measured.

## Complete-consumer measurements

Each initial row uses seven A/A and seven interleaved A/B repetitions, pinned to CPU
8, with checked stdout and work digest. User instructions and cycles come
from perf. Child CPU is `wait4` user plus system CPU; perf task-clock is
retained separately. Measurements include process startup and teardown.

| Consumer | Baseline child CPU ms | Candidate child CPU ms | CPU change | Instructions change | Cycles change |
| --- | --- | --- | --- | --- | --- |
| `jit_callext_a:run(5000000, 0)` | 226.766 | 12231.473 | +5293.874% | +3309.708% | +5596.866% |
| `jit_nested_external_drv:entry(16)` | 111.129 | 107.332 | -3.417% | -0.019% | -2.897% |
| `fib:fib(37)` | 223.154 | 223.381 | +0.102% | +0.004% | +0.322% |

The target A/A child CPU changes -0.374%. Its A/B CPU ranges are
221.171 to 233.055 ms and 12174.994 to 12288.367 ms. The target slowdown
is unambiguous. Nested-native CPU ranges overlap and startup is material;
the nearly unchanged instruction count does not establish an improvement.
Fibonacci is within noise, with A/A CPU changing +1.322%. All peak RSS
ranges overlap; no memory improvement is claimed.

The separate target confirmation uses four further A/A and four A/B
repetitions under the same frozen source and products. Median child CPU is
226.3785 ms baseline and 12275.768 ms candidate (+5322.674%, 54.23 times).
Instructions increase 3309.701% and cycles increase 5671.370%. A/A CPU
changes -1.031%. The confirmation CPU ranges are 221.575 to 229.960 ms
baseline and 12158.779 to 12346.404 ms candidate. RSS ranges still overlap.
Neither phase is discarded or substituted for the other.

The quiet-window evidence includes host samples and the compiler hold and
resume record: the TLS compiler process group is held before test clocks at
02:35:33 UTC and resumed at 02:56:02 UTC after all bounded measurements and
confirmation finish. This qualifies this local policy comparison, not broader
runtime recovery.

Replay the commands with each frozen CLI, using the frozen source fixture
directory as `FIXTURES`:

```sh
"$CLI" run "$FIXTURES/jit_callext_a.beam" jit_callext_a:run/2 5000000 0 --pa "$FIXTURES"
"$CLI" run "$FIXTURES/jit_nested_external_drv.beam" jit_nested_external_drv:entry/1 16 --pa "$FIXTURES"
"$CLI" run "$FIXTURES/fib.beam" fib:fib/1 37 --pa "$FIXTURES"
```

Expected results are respectively `12500002500000`, `16`, and `24157817`.
The checked launchers, run driver, host observations and initial row JSON
remain under
`/home/devuser/dream-slot-4-disk/native-leaf-fixed-work-4844d3bb30/`.
Each case directory contains `compare-7.json`; the target also contains
`compare-4.json`. The run driver is `run-matrix.py`.

The [raw sidecar](native-leaf-policy-2026-10-21.json.zst) preserves those
complete initial and confirmation JSON records, exact command arrays, checked
launchers and driver, host samples, compiler hold/resume record, original
freeze manifests, full Cargo JSON feature closures, correctness smokes and
qualification logs. Each archived file has its original absolute path,
SHA-256 and UTF-8 content; fixture input hashes are retained separately.
The ELF hashes above are independently rechecked during packaging. Compression
uses one zstd worker. The sidecar SHA-256 is
`7d4b645d3723d40d5758d038fa329633355788f55f8dc060bc809afa204d42d0`.

## Disposition

Delete the default-off experiment feature and its candidate-specific control
scaffolding. Keep the ordinary production policy and meaningful cold-factory
portable-leaf law. Retain source history and the frozen tag as evidence.
The S4 site-fact documentation correction describes caching that already
exists in `ActivatedModule`, not a runtime speedup from this experiment.
Reopen only for a concrete cheaper call boundary measured against existing
host scalar projection, while preserving default admission, epoch, refusal,
root and reduction contracts.
