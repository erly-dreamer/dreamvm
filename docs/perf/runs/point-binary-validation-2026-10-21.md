# Qualified binary value preflight

Accept the qualified Binary branch in Store value-only preflight. Large payload
cases use 22.5% to 91.6% less whole-command child CPU on the measured point-put
and Hybrid detach/import workloads. The small point scalar control costs 4.1%
more CPU. This is an accepted component tradeoff, not whole-runtime recovery.

## Products and method

Both ordinary owning-crate release libtests use DREAM
`032d6b29f6c8ac85f37969659a49e10e07423a7b`, erly
`5f1f01c08dc2b72d8aa4e69e57e91d69a022487e` and Rust 1.95.0.
Cargo selects the actual libtest artifact from
`cargo test --release -p dreamvm-term --lib --no-run --message-format=json`.
The baseline has no term features; the candidate adds only the direct-crate
`point-binary-validation` feature. Both use the default owning-test allocator,
opt-level 3, and no allocation observation, extra RUSTFLAGS, debug assertions
or overflow checks. These are not CLI jemalloc products. Lock hashes agree.

| Product | Executable SHA-256 |
| --- | --- |
| Baseline | `f86686584289ee213a299cc8986bebc02a344864f58bc2a68a174e39940473fe` |
| Candidate | `68f9423548445082404933a6d33cb9a753623282623fef0cb6bebff4d74b466c` |

The ignored `measure_point_binary_validation` consumer uses a populated
33-entry base map and checks the resulting association count and selected
value. Point puts retain the exact immutable Fragment identity and binary
window. Hybrid detachment performs real sealing and receiver installation,
then checks the original bytes and visible window inside that receiver.
Inline bytes are compared directly. Leased values retain their immutable
source identity; verification does not reread the large payload each iteration.
Unaligned inputs use bit offset 3 and extent `bytes * 8 - 5`. Mixed inputs
alternate a leased binary and the scalar 7. Compound is the fixed tuple
`{1,2,3}`; its byte setting does not scale its work. Setup and teardown are
included, with the Hybrid source owner reused across repetitions.

External wrappers require exactly one passing test, exact parameters and
its expected value digest. Point/Hybrid correctness smokes and every timed
leg pass. Both products preserve key hashing and routing; the candidate skips
only the discarded value digest after budgeted source preparation and typed
immutable Binary/window qualification. Other families retain exact hashing.
The new budget and custody tests become ordinary tests in the selected source.

The [raw artifact](point-binary-validation-2026-10-21.json.zst) retains product
manifests, Cargo output and features, frozen workload/harness source, wrappers,
calibration, commands, every sample, host observations and focused validation.
Executables are omitted. Timing predates feature deletion; frozen identities
above remain its authority.

Root runs `scripts/perf-fixed-compare.py` on CPU 8, SMT sibling 24, AMD RYZEN
AI MAX+ 395, powersave governor. Each initial case has seven A/A and seven
interleaved A/B pairs. Six small controls receive a separate 21-pair A/A and
A/B confirmation. All original samples remain. Two compilation groups are
held before timing; no active test clock is suspended. The native compilation
group disappears while held and is restarted afterward from warm artifacts;
its partial logs remain. Workspace compilation resumes after the final sample.
The 25-observation binary confirmation series shows 3.979% whole-host activity,
98.534% on CPU 8 and 0.067% on sibling 24, including the workload.

CPU is wait4 user plus system time for the wrapper and test command.
Instructions and cycles are user-mode perf counters. RSS is whole-process
high-water; it neither isolates scratch nor establishes allocator-byte savings.
The current resource implementation adds no cache or retained owner.

## Fixed-work results

Changes compare medians. The table uses confirmation results where present;
`n` is pairs per phase. The raw artifact retains both campaigns.

| Operation/family | Bytes | Repetitions | n | CPU | Instructions | Cycles | A/A CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| point/inline | 8 | 48,000 | 21 | +0.112% | -0.728% | +0.010% | +0.024% |
| point/inline | 64 | 52,000 | 7 | -1.283% | -2.681% | -1.541% | +0.646% |
| point/leased | 65 | 65,000 | 7 | -1.550% | -4.050% | -1.731% | -0.208% |
| point/leased | 65,536 | 5,800 | 7 | -86.382% | -93.847% | -83.880% | -0.057% |
| point/leased | 1,048,576 | 320 | 7 | -90.949% | -96.343% | -87.996% | +0.130% |
| point/unaligned | 65,536 | 300 | 7 | -91.599% | -97.033% | -88.846% | -0.047% |
| point/mixed | 65,536 | 9,600 | 7 | -82.796% | -92.187% | -80.021% | -0.226% |
| point/compound | 8 | 55,000 | 21 | -0.338% | +0.169% | -0.154% | -0.085% |
| point/small | 8 | 280,000 | 21 | +4.091% | +0.719% | +3.835% | +0.118% |
| hybrid/inline | 8 | 4,000 | 21 | +0.517% | -0.033% | +0.554% | -0.083% |
| hybrid/inline | 64 | 4,000 | 21 | +0.560% | -0.117% | +0.527% | +0.048% |
| hybrid/leased | 65 | 5,000 | 7 | +0.522% | -0.182% | +0.411% | +0.007% |
| hybrid/leased | 65,536 | 1,700 | 7 | -34.067% | -51.775% | -32.843% | -0.157% |
| hybrid/leased | 1,048,576 | 320 | 7 | -83.411% | -91.955% | -81.085% | +0.145% |
| hybrid/unaligned | 65,536 | 300 | 7 | -84.572% | -93.625% | -82.425% | +0.054% |
| hybrid/mixed | 65,536 | 4,000 | 7 | -22.499% | -37.302% | -21.909% | -0.207% |
| hybrid/compound | 8 | 5,000 | 7 | +0.458% | +0.005% | +0.305% | -0.225% |
| hybrid/small | 8 | 5,000 | 21 | +0.626% | +0.008% | +0.532% | +0.052% |

## Confidence and decision

The small scalar cost reproduces under longer sampling, with 21-pair CPU
medians of 247.597 and 257.726 ms (+4.091%). This is not dismissed as load.
The paired CPU bootstrap interval below excludes zero. The qualified branch
is retained for the large payload savings without adding a cache, owner or
algorithm selector. Nonbinary fallback remains exact. Hybrid small controls
cost about 0.5% to 0.6% CPU despite nearly unchanged instruction counts;
those costs are retained in the evidence. No control is described as a win
merely because its ratio falls slightly below one.

These intervals resample paired percent changes, using 5,000 bootstrap medians,
seed 20261021 and sorted endpoints 125/4874. They describe sampling uncertainty,
not all layout or host variation.

| Confirmed control | Paired CPU median | Bootstrap 95% interval |
| --- | ---: | ---: |
| point-small-8 | +3.989% | [+3.737%, +4.322%] |
| point-compound-8 | -0.597% | [-0.779%, -0.249%] |
| point-inline-8 | -0.008% | [-0.232%, +0.706%] |
| hybrid-inline-8 | +0.596% | [+0.387%, +0.662%] |
| hybrid-inline-64 | +0.596% | [+0.337%, +0.691%] |
| hybrid-small-8 | +0.651% | [+0.472%, +0.791%] |

RSS ranges overlap for these controls and large payload cases. No retained
memory saving is established. The report does not establish socket throughput,
full application speed, general native interop or recovery of any original
benchmark row.
