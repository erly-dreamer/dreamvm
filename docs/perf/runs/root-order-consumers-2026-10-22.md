# Canonical root order accepted for construction and subtraction

Accept the complete map-construction and list-subtraction consumer cuts to the
existing canonical root-order authority. Nested whole-CLI construction uses
10.637% less child CPU and 12.183% fewer instructions; nested subtraction uses
82.279% less CPU and 85.969% fewer instructions. Short controls are consistent
with neutral CPU at this measurement resolution: every confirmed paired CPU
interval crosses zero. These are bounded consumer results, not recovery of the
original benchmark basket or completion of the broader performance goal.

Construction removes its retained semantic-pair comparison adapter from
`maps:from_list`, `maps:from_keys` and merge ordering. Subtraction uses the same
root-order authority for exact matching and ordered grouping. Comparisons finish
under the existing immutable root loan; surrounding consumer work retains its
existing continuation and ownership contracts. No replacement Term kernel,
feature selector or comparison policy is introduced.

## Frozen products and inputs

The baseline is DREAM `8a6c3530d0767c010984f71ac766b168de310a9d`;
construction is `48b359f5f7a3482aaa08fd744d3638627a37ae7e`; subtraction is
`fa693d0ebde570199315beb088a3c65c6c488c29`. Both candidates share that baseline
and erly `76b9f48a2cfbeb146241be1eaab4dcd58ecaa6f4`. Each candidate is measured
separately against that baseline; the combined integration is not timed.
All are ordinary release CLI products built with Rust 1.95.0 and
`CARGO_BUILD_JOBS=2`:

```text
cargo build --release -p dreamvm-cli --message-format=json
```

Actual runtime units use opt-level 3 without debug assertions, overflow checks,
test mode or observation features. CLI defaults include Jemalloc and embedded
OTP, Elixir and source. All 837 compiler-artifact units match as full
package/target/profile/feature multisets after checkout/erly-path normalization;
opt-level-0 host copies remain separate. Configs, helpers, source/erly clean
snapshots and lockfile identities match the recorded inputs.

| Frozen product | ELF SHA-256 |
| --- | --- |
| Clean baseline | `9f47decd67fb4398df57bb6abbda506beb241e32274f70f236b65387949863a9` |
| Construction | `ac3ee46ee52cc1d4819f02fb8a847534a7d658312eaf12482cdb4eab59fc3fb1` |
| Subtraction | `5b60fd6d0aa0aa76161855f52438f0306db6b72b6f4aa5e92aa6feada0bad602` |

The first baseline packaged an ignored crash-dump CBOR file. It was never
timed. The file is moved outside the checkout with its original bytes/hash
preserved, and the clean baseline is rebuilt and frozen before measurement.
Final independent QA checks every source-bundle entry against the respective
Git tree: all three contain 3,653 tracked entries, with no stale or ignored
extras. Embedded OTP, Elixir and boot-image payloads are byte-identical.

Each command invokes `CLI run BEAM MODULE:FUNCTION --pa INPUT_EBIN` with the
same frozen input source/BEAM on both peers, and asserts complete stdout before
recording a sample. Startup, loading, construction, full result checks and
teardown remain inside the measured command.

| Case | Module/function | Exact stdout (plus newline) |
| --- | --- | --- |
| Constructor tiny | `map_constructor_controls:tiny/0` | `true` |
| Constructor scalar | `map_constructor_controls:scalar/0` | `true` |
| Constructor nested | `maps_advanced_diff:constructor_nested_hybrid/0` | `true` |
| Subtraction tiny | `subtraction_controls:tiny/0` | `{tiny,1000,true}` |
| Subtraction scalar | `subtraction_controls:scalar/0` | `{scalar,1000,true}` |
| Subtraction nested | `subtraction_controls:nested33/0` | `{nested33,1000,true}` |

Constructor nested uses 256 compound keys containing 40-association inner maps,
plus distinct integer/float keys, to check duplicate-last construction,
common-value construction and right-wins merge. Subtraction builds equal,
independently allocated 33-association maps and runs 1,000 subtraction calls while
checking first-occurrence multiplicity and exact integer/float distinctions.
Its tiny/scalar controls retain the same repetition count. Pinned OTP input
checks and both-product functional smokes preserve the exact expected outputs.

## Results

Initial rows use seven A/A and seven A/B pairs after warm legs. Independent
short-control confirmations use 21 pairs of each kind on unchanged inputs;
phases are not pooled and A/A is not subtracted. CPU is ELF-child wait4 user
plus system time, excluding Python; perf user instructions/cycles include the
wrapper and child. Paired CPU intervals are descriptive 95% percentile
bootstrap intervals from complete pairs, 20,000 resamples, seed 20261022 per
row and linear percentile interpolation. Small samples and short-command noise
limit inference; no multiple-comparison adjustment is applied.

Positive changes cost more. CPU medians are milliseconds.

| Initial case | CPU ms A/B | CPU | Instructions | Paired CPU median [95% CI] | A/A CPU |
| --- | ---: | ---: | ---: | ---: | ---: |
| Constructor tiny | 102.033 / 102.465 | +0.423% | -0.004% | -1.869% [-3.909, +0.373] | +10.407% |
| Constructor scalar | 100.467 / 100.486 | +0.019% | +0.003% | +0.826% [-4.711, +2.865] | -2.450% |
| Constructor nested | 25476.590 / 22766.532 | -10.637% | -12.183% | -10.608% [-10.700, -10.537] | +0.053% |
| Subtraction tiny | 105.001 / 109.071 | +3.876% | -2.086% | +3.876% [-2.139, +5.386] | -5.582% |
| Subtraction scalar | 129.563 / 125.642 | -3.026% | -0.578% | -1.800% [-4.914, -0.771] | +0.220% |
| Subtraction nested | 2882.371 / 510.779 | -82.279% | -85.969% | -82.197% [-82.575, -82.142] | -0.022% |

| Confirmed control | CPU ms A/B | CPU | Instructions | Paired CPU median [95% CI] | A/A CPU |
| --- | ---: | ---: | ---: | ---: | ---: |
| Constructor tiny | 101.934 / 100.480 | -1.426% | +0.002% | -2.067% [-3.799, +0.324] | -1.139% |
| Constructor scalar | 101.430 / 101.016 | -0.408% | +0.013% | +0.120% [-3.010, +1.716] | -2.317% |
| Subtraction tiny | 105.243 / 106.019 | +0.737% | -2.074% | -0.148% [-1.825, +2.307] | +0.281% |
| Subtraction scalar | 128.969 / 126.136 | -2.197% | -0.574% | -2.521% [-5.131, +0.006] | -2.683% |

Large initial A/A variation on short controls motivates the separate
confirmation. All confirmed intervals include zero; no precise short-control
CPU gain or loss is established. Nested instruction and CPU reductions support
these simpler complete consumer cuts. RSS ranges overlap; only RSS is observed,
with no allocation-count, allocator-byte or memory-saving claim.

The AMD RYZEN AI MAX+ 395 host pins work to CPU 8, sibling 24, with a constant
powersave governor, orchestration on CPU 0 and other workers held.
Initial whole-host/CPU8/CPU24 busy fractions
are 3.931%/98.467%/0.115%; confirmation is 3.143%/67.992%/0.104%, including
workload occupancy. Raw load, topology and process records remain in the
packet; worker holds are conversation-reported. Sampling cannot exclude
every brief unrelated task.

## Qualification and evidence

The independent untimed reduction-corpus replay is not all green. Baseline and
Constructor produce identical values for all 24 rows, with candidate-minus-
baseline zero throughout. Both satisfy 23 unchanged original allowances,
including all map rows. Only `re_split` fails: DREAM reports 481928 versus
pinned OTP 522095, outside allowance 26104.75. All three commands exit zero
without timeout; the replay checker exits one. This failure is reproduced on
both frozen release peers and is not introduced by Constructor. The historical
test-profile executable and temporary BEAM differ from these deterministic
release replay artifacts, so this is not an exact historical reproduction.

The [compressed packet](root-order-consumers-2026-10-22.json.zst) preserves
exact source patches, build/profile/config/helper identities, raw Cargo JSON,
input source/BEAM and oracle records, complete stdout/stderr, initial baseline
correction and final QA, harness sources, host series, raw timing samples
and independent correctness replay. ELF and raw crash-dump bytes are omitted;
their identities remain. These bounded acceptance results do not establish an
all-green corpus, original-benchmark recovery or full-goal acceptance.
