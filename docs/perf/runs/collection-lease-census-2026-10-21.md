# Collection lease census receipts

Reuse successful immutable Store lease totals within one collection preparation.
The populated-map controls reduce whole-command child CPU by 15.6% to 82.2%.
This accepts the private preparation-local receipt table, with the original
physical census, descriptor qualification and generation charging preserved.
These are owning-crate release libtest workloads, not whole-runtime recovery.

## Products and method

Both frozen products use DREAM `6a7e9809e63d1f860304ce97852ad6b1290c1355`,
erly `5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`, Rust 1.95.0 and the
default allocator. Cargo selects the actual owning libtest artifact from
`cargo test --release -p dreamvm-term --lib --no-run --message-format=json`.
The baseline has default features; the candidate adds only the direct-crate
`collection-lease-census` feature. Neither enables allocation observation or
extra RUSTFLAGS. Both use opt-level 3 without debug assertions or overflow
checks. Cargo.lock hashes agree.

| Product | Executable SHA-256 |
| --- | --- |
| Baseline | `0a0ca99868c90be352f9fa6ba86376886080f2409781310e2dd105b83f2ed299` |
| Candidate | `9a0a3c163b7441c6624fc99fc0afb85bfdd99051695f38888de856d2e9c55f17` |

The ignored `measure_collection_lease_census` test repeatedly prepares and
retires a collection candidate while retaining the original source owner.
Most cases use eight descriptors sharing a Store; one uses one descriptor.
Numeric and binary maps have 33, 1,024 or 65,536 entries. Binary associations
have independently published Fragment roots over the same immutable bytes.
Nested controls use actual repeated Store edges and two persistent versions.
Minor and Full retain their ordinary collection boundaries. Direct-only has
no Store descriptors and one real direct root. Wrappers require a passing test,
exact settings and digest `descriptors * repetitions`; all samples agree.
This digest checks workload completion, not semantic equivalence to OTP.

The [raw artifact](collection-lease-census-2026-10-21.json.zst) retains all
campaign text artifacts: Cargo-selected product manifests, source/lock and
executable identities, frozen workload and harness source, wrappers, calibration,
commands, every sample, host series and separate resource records. Large
executables are omitted. The measurements predate the selector deletion and
rebase; their source identity remains the frozen identity above.

`scripts/perf-fixed-compare.py` runs seven A/A and seven interleaved A/B
pairs per initial case. The AMD RYZEN AI MAX+ 395 host uses CPU 8, SMT sibling
24 and the powersave governor. Host observations monitor both CPUs. The
root-owned build process group 3315227 is stopped at a compiler-only boundary
throughout timing. Cargo and rustc PIDs remain present in T state; no build,
test, formatter or OTP compilation executes concurrently. The group resumes
after measurement. Agent source work continues. Endpoint deltas across the
225-observation initial host series show 4.047% whole-host activity, 99.097%
on CPU 8 and 0.080% on sibling 24, including the workload. The separate
confirmation series shows 3.870%, 94.000% and 0.748%, respectively.

Counters include the wrapper. Child CPU uses wait4 total user plus system time,
including setup, map construction and teardown. Instructions and cycles are
user-mode perf counters. Fixture setup can dominate the large-map cases;
these results do not isolate census-only CPU. RSS includes whole-command
process peaks and does not establish retained-owner or allocator-byte savings.

## Fixed-work results

Changes compare medians. CPU is child CPU; A/A CPU records same-product noise.

| Case | Repetitions | CPU | Instructions | Cycles | A/A CPU |
| --- | ---: | ---: | ---: | ---: | ---: |
| numeric33 | 226 | -27.272% | -44.997% | -22.945% | -0.167% |
| binary33 | 1552 | -79.507% | -84.988% | -75.802% | +0.159% |
| numeric1024 | 205 | -82.234% | -87.260% | -80.091% | -0.061% |
| binary1024 | 89 | -78.753% | -83.964% | -76.747% | -0.504% |
| numeric65536 | 4 | -15.595% | -23.049% | -15.573% | +0.211% |
| binary65536 | 4 | -43.763% | -29.068% | -44.270% | -0.968% |
| one-descriptor33 | 3275 | -21.375% | -29.686% | -17.750% | -0.031% |
| minor-numeric1024 | 201 | -82.072% | -87.140% | -79.754% | +0.073% |
| minor-binary1024 | 93 | -79.371% | -84.343% | -77.348% | +0.048% |
| nested-version-full | 95 | -71.411% | -76.425% | -69.781% | -0.348% |
| nested-version-minor | 94 | -71.320% | -76.320% | -69.680% | +0.217% |
| direct-only | 3294 | +0.407% | -0.216% | -0.133% | +2.786% |

The small initial direct-only result is +0.407% CPU with +2.786% A/A noise.
Retain it. A separately recorded confirmation uses ten times the work
(32,940 repetitions), 21 A/A and 21 A/B pairs: CPU 33.147 to 32.453 ms
(-2.094%), instructions -1.342%, cycles -1.979%, A/A CPU +0.633%.
CPU ranges overlap (32.380-33.863 versus 31.625-33.159 ms). This establishes
no direct-only regression on the measured products; the small difference is
not attributed to Store census reuse. Both runs remain in the raw artifact.
No samples or cases are excluded.

## Separate allocation and lifetime evidence

The diagnostic baseline enables `collection-lease-observation`; its candidate
enables both `collection-lease-observation` and `collection-lease-census`.
Observation activates counting and phase observation. Both retain the same
frozen source but are
separate from ordinary timing products. Their durations are not timing evidence.
Counts include allocation and reallocation calls during preparation, not setup.

| Case | Baseline calls | Candidate calls | Prepared requested bytes, baseline/candidate |
| --- | ---: | ---: | ---: |
| Large numeric | 293 | 39 | 1488 / 1604 |
| Large binary | 549 | 55 | 1488 / 1604 |
| Nested versions, Full | 373 | 66 | 1488 / 1604 |
| Nested versions, Minor | 374 | 67 | 1552 / 1668 |
| Direct-only | 9 | 9 | 184 / 184 |

Each populated candidate adds 116 live requested bytes for the receipt table
at the prepared phase. One reserve allocation gives capacity three, unchanged
through preparation; at most two distinct Store identities are inserted.
This bounds the receipt table's exact requested-byte peak at 116 for these
inputs. It does not bound total transient preparation peak, allocator metadata,
RSS or unmeasured larger Store cohorts. The receipt disappears before
preparation returns. Returned requested bytes agree (1016 for maps, 152 for
direct-only), and all preparation-born requested bytes reach zero after the
candidate drops. Direct-only allocates no receipt table.

## Decision and ownership limits

Make the private successful-totals table the sole default implementation and
delete the experimental selector and repeated-census branch. Keep the useful
owning-test observation composition without facade forwarding. Each table key
is the address of an immutable Store whose original Arc remains retained by
the quiescent source owner; relocation clones that same Arc into the candidate.
The table retains only neutral totals, lives in the original prepared trace,
and expires within that preparation. Deferred resumption still requires the
same original owner generation and roots. No ownership registry is added.

Only a successful physical census becomes a receipt, after fallible scratch
reservation. Failure is never cached. Nested physical deduplication stays
inside the existing census; each descriptor still qualifies and charges its
own young or old generation. Focused source controls cover retry after refused
census scratch, exact Store identity, deferred source/candidate reuse and
per-generation charges. Final integrated checks apply to the accepted source.

This closes the repeated collection-preparation census cost only. It does not
close other Store observations, OTP parity findings, whole-runtime throughput,
allocator-provider comparisons or the original performance basket.
