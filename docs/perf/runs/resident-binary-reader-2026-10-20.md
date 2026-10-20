# Resident binary reader

The checked fixed-width reader removes substantial component CPU work from
signed/little-endian integers, floats and UTF reads. Preserving the original
aligned unsigned shortcut recovers the initial candidate's large regression.
The arbitrary-width fallback has a small measured cost, retained explicitly
below. These measurements support the component tradeoff, not a parser,
ordinary CLI or historical performance-recovery claim.

## Products and method

Source is `12eda57916607175c1e4ac71ca7bd68b7298e28b`, with erly
`5f1f01c08dc2b72d8aa4e69e57e91d69a022487e` and Rust 1.95.0. Both products
are optimized default-feature TERM unit-test executables, without
test-observability. Candidate alone uses
`RUSTFLAGS='--cfg dreamvm_resident_binary_reader_candidate'`:

```sh
cargo test --release -p dreamvm-term --lib --no-run --message-format=json
```

Each executable passes its complete TERM run (943 tests) before timing.
Baseline SHA-256 is
`ef16dfdd71da1be3b3f71886090e24a025732cef9eaae6aff904059641a39b90`;
candidate is
`33666fff4ff56c99375f34a46c0657720bb5eb7d4f4b1c5c6b6bd66476dc503c`.
The [raw artifact](resident-binary-reader-2026-10-20.json.zst) retains exact
commands, compiler identity, every sample, correctness logs and CPU snapshots.
The [rejection ledger](../rejected/dreamvm-term.md#initial-resident-binary-reader)
preserves the earlier losing experiment separately.

The host is an AMD RYZEN AI MAX+ 395, pinned to CPU 8 with SMT sibling 24 and
the powersave governor. The precheck finds no Cargo, rustc, nextest or OTP
process, 0.75% whole-host activity, and idle CPU 8 and 24. Workers continue
source work but stop builds, tests, formatting and fixture compilation.
One-second CPU snapshots cover the full campaign, in addition to snapshots
around every sample. Whole-host activity averages 4.070% including the
workload; sibling 24 averages 0.064%. During extended controls these are
4.080% and 0.109% respectively.

`scripts/perf-fixed-compare.py` runs seven A/A pairs followed by seven
interleaved A/B pairs per case, with 8,388,608 reads per sample. It pins the
same CPU and records user-mode instructions and cycles, wait4 child user plus
system CPU, peak RSS, output and a checked work digest. Hardware counts also
include the observation wrapper; child CPU includes test-process setup and
teardown. All digests agree. No allocation-count or VM-owned-byte observation
is enabled.

The ignored harness is
`execution_word::region_set::storage::tests::basics::measure_resident_binary_reader`.
`DREAMVM_BINARY_READER_CASE` selects the case and
`DREAMVM_BINARY_READER_REPS` selects reads per sample.

## Component results

CPU entries are baseline/candidate medians in milliseconds.

| Case | Instructions | Child CPU, ms | CPU change |
| --- | ---: | ---: | ---: |
| signed32 | -82.245% | 793.281 / 122.747 | -84.527% |
| little13 | -66.327% | 468.945 / 121.129 | -74.170% |
| signed64 | -78.895% | 1190.634 / 216.406 | -81.824% |
| float16 | -73.741% | 427.459 / 111.375 | -73.945% |
| float32 | -79.700% | 556.430 / 119.384 | -78.545% |
| float64 | -82.613% | 885.185 / 153.781 | -82.627% |
| utf8 get | -10.411% | 412.276 / 327.247 | -20.624% |
| utf8 skip | -10.029% | 396.699 / 315.436 | -20.485% |
| utf16 get | -10.664% | 401.517 / 316.494 | -21.175% |
| utf16 skip | -10.271% | 386.290 / 301.829 | -21.865% |
| utf32 get | -82.705% | 628.440 / 82.880 | -86.812% |
| utf32 skip | -68.620% | 559.691 / 135.063 | -75.868% |
| aligned unsigned | +1.183% | 67.436 / 67.529 | +0.138% |
| wide-80 fallback | +0.113% | 1077.083 / 1081.517 | +0.412% |

Large targeted improvements exceed the A/A variation. The controls receive
twenty-one further A/A and A/B pairs under the continuous load monitor. The
aligned control increases work to 33,554,432 reads; wide-80 retains its
original input and read count.

| Extended control | Instructions | Child CPU, ms | CPU change | A/A CPU change |
| --- | ---: | ---: | ---: | ---: |
| aligned unsigned | +1.233% | 267.244 / 267.225 | -0.007% | +0.089% |
| wide-80 fallback | +0.114% | 1071.219 / 1077.263 | +0.564% | +0.662% |

Aligned CPU ranges overlap. Its paired median change is +0.027%, with a
95% bootstrap interval of -0.087% to +0.100%. There is no demonstrated CPU
gain; the additional instructions remain a cost. Wide-80 also has overlapping
CPU ranges, but sixteen of twenty-one pairs are slower: paired median
+0.510%, interval +0.090% to +1.420%. Both intervals use 5,000 resamples and
seed 20261020. Treat that result as a small adverse fallback effect, rather
than calling it noise or subtracting A/A variation. RSS ranges overlap.

## Decision and limits

Keep the checked reader for its targeted component improvements, with the
small fallback and aligned-instruction costs recorded. This removes temporary
BigInts and vectors from fixed-width extraction through one checked reader,
retains the existing wide fallback and unsigned shortcut, and adds no unsafe
code, alternate storage owner or runtime selector. The measured tradeoff pays
for that local change. These measurements alone do not qualify runtime and
oracle integration; no whole-runtime speedup follows from this table.

Correctness coverage includes fitting-width boundaries, signed/endian cases,
unaligned windows, zero-width representation, wide fallback, finite floats,
Unicode rejection and unchanged cursor on invalid input. UTF skip validates
and advances without building the discarded scalar. Whole-command parser
recovery and the original retained performance basket remain independent
acceptance requirements.
