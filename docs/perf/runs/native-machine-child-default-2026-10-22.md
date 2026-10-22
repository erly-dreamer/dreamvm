# Bounded integer ABI 2.1 default selected with control costs

Accept the bounded ABI 2.1 default capability with an explicit performance
tradeoff. The final ordinary release product uses 23.829% less child CPU and
30.433% fewer instructions on the cross-module 5M workload. Confirmed controls
lose: Fibonacci uses 1.383% more CPU and 0.311% more instructions; nested uses
2.998% more CPU and 2.009% more instructions. Both confirmed paired CPU
intervals are above zero. This is not flat cost or noninferiority, full S4,
broad native lifecycle acceptance or original-basket recovery.

The selected product admits one qualified already-loaded user-module CallExt
source calling one closed integer child under the original binding, root and
runtime owners. Completed-CLIF and sealed-object proof remain mandatory.
Retired integer ABI 2.0 discriminant 2 is rejected; selected ABI 2.1 uses 10.
Scoped term-control ABI 3.0 and prepared-effect products remain separate.
Cold/refused admission, multiple-source callers, nested external children and
binary/BIF operations retain genuine host consumers. Broader ADR 0062 remains
open. The integrating root owns this bounded acceptance decision.

## Final frozen ordinary default products

Baseline DREAM is `9d8dd8208117d5a8e9c5c1cbca1e53852b0e9a79`, tree
`2332c2b99c89c4a8773a748e5d225ccce8922875`. Candidate DREAM is
`e716a62ac453ffd373088f67af082020492acd70`, tree
`031e6ac53db6372cbe44ba7d68897d92c377b29b`. Both record clean source and
erly `76b9f48a2cfbeb146241be1eaab4dcd58ecaa6f4` before and after build.
These are captured product identities, not claims about a later checkout.

Both are ordinary release CLI builds with Rust 1.95.0, LLVM 22.1.2,
`CARGO_BUILD_JOBS=2`, Jemalloc, embedded OTP, Elixir and source. The final
helper drops the predecessor candidate's experiment feature argument; both
final commands are exactly:

```text
cargo build --release -p dreamvm-cli -p dreamvm-jit-cranelift --message-format=json
```

All 837 compiler-artifact units match as full package/target/profile/feature
multisets, preserving host/runtime multiplicity after checkout/erly-path-only
normalization. There are no feature differences. Runtime units use opt-level
3 without debug assertions, overflow checks, test mode or observation features.
The separately retained host build units keep their actual profiles.

The final baseline is rebuilt through the ordinary warm cache. Its actual
fresh build record and adapted helper are preserved; that record is not the
same as the original baseline build record. Its ELF bytes/hash, source/tree,
erly, lockfile, config, command, compiler-unit multiset and embedded input
identities match the original frozen actual-main baseline used by the five
predecessor campaigns. This proves baseline equivalence without fabricating
build-record equality or pretending it was merely copied.

| Final product | Recorded ELF bytes | Recorded SHA-256 |
| --- | ---: | --- |
| Rebuilt baseline | 202231136 | `c9f630e765fdc197d0532e013cb0d284112847dce0ec7f36fc38e062e0822238` |
| Ordinary default candidate | 202581496 | `eef6ec7fdf51ff02656990537e328269d20f42aca0530a091bccf911b32158d9` |

ELFs are frozen read-only. Packet preparation does not freshly rehash or read
ELF bytes; recorded identities and independent input QA remain the evidence.
Source QA finds 3,653 baseline and 3,658 candidate entries, each matching its
own Git tree with no extras or stale entries. Embedded OTP, Elixir and boot
payloads are byte-identical. All six untimed functional smokes pass.

## Whole-command inputs and method

Every command uses original committed source/BEAM fixtures and dependencies,
with complete expected stdout checked before a sample is recorded:

```sh
"$CLI" run "$FIXTURES/jit_callext_a.beam" jit_callext_a:run/2 5000000 0 --pa "$FIXTURES"
"$CLI" run "$FIXTURES/fib.beam" fib:fib/1 37 --pa "$FIXTURES"
"$CLI" run "$FIXTURES/jit_nested_external_drv.beam" jit_nested_external_drv:entry/1 16 --pa "$FIXTURES"
```

Complete stdout is respectively `12500002500000`, `24157817` and `16`, each
followed by one newline. Startup, loading, execution, formatting and teardown
remain inside the measured command. Initial rows each use seven A/A and seven
A/B pairs after two warm legs. Separate controls each use 21 pairs of each kind
after two warm legs. Each campaign has 262 records including warm legs: 90
initial and 172 confirmation. Phases and candidates are never pooled, averaged
or corrected by subtracting A/A.

CPU is ELF-child wait4 user plus system time, excluding Python. Perf user
instructions/cycles and separately retained perf task-clock inherit wrapper
and child. Paired CPU is the median of same-repetition B/A changes; intervals
are descriptive 95% percentile bootstrap intervals, 20,000 resamples, seed
20261022 independently per row and linear percentile interpolation. The root
uses the unchanged reviewed functions from the root-order evidence helper;
packet preparation preserves its analysis without recomputing statistics.
Small samples and shared-host effects limit inference; no multiple-comparison
adjustment applies. Positive changes cost more; CPU medians are milliseconds.

## Final ordinary default results

| Phase/case | CPU ms A/B | CPU | Instructions | Paired CPU median [95% CI] | A/A CPU |
| --- | ---: | ---: | ---: | ---: | ---: |
| Initial cross-module 5M | 222.049 / 169.138 | -23.829% | -30.433% | -24.098% [-24.972, -23.923] | +0.172% |
| Initial Fibonacci 37 | 212.759 / 211.970 | -0.371% | +0.309% | +0.288% [-0.808, +2.247] | +0.021% |
| Initial nested 16 | 96.888 / 96.810 | -0.081% | +2.016% | -0.064% [-2.703, +2.941] | -3.287% |
| Confirmation Fibonacci 37 | 212.771 / 215.714 | +1.383% | +0.311% | +1.816% [+0.519, +2.714] | +0.136% |
| Confirmation nested 16 | 94.627 / 97.464 | +2.998% | +2.009% | +2.273% [+1.178, +3.934] | -0.886% |

Initial short controls do not establish stable CPU neutrality. Their separate
confirmations show actual losses, accepted as the cost of this bounded
capability. Nested confirmation is a CPU loss, superseding the predecessor's
inconclusive CPU observation for that different frozen product. Instruction
increases persist on both final controls. No allocation-count, allocator-byte
or memory-saving claim is made; raw RSS statistics remain in the packet.

The AMD RYZEN AI MAX+ 395 host pins workload execution to CPU 8, sibling 24,
with orchestration on CPU 0. Raw topology, governor, process checks and monitors
remain in the packet. All timing commands are reaped and no contending builds
are reported. Initial endpoint whole-host/CPU8/CPU24 busy fractions are
3.508%/76.417%/0.043%; confirmation is 3.374%/76.400%/0.025%, including
workload occupancy. Initial loads change from 1.49/2.77/2.22 to
1.19/2.60/2.17; confirmation from 1.51/2.52/2.16 to 1.54/2.40/2.14.
Sampling cannot exclude every brief unrelated task.

## Qualification and limits

The integrating owner reports 126 focused default tests passing, JIT
no-default checks passing, supported scheduler BEAM-only and native-only
checks passing, and the owning-crate clippy checks passing. Native-only emits
12 warnings. An empty-feature scheduler command fails its intentional compile
guard; it is not a supported composition and is not recorded as passing.
Independent source reviews are clean, including the final documentation
corrections; the final build-helper review is clean. These are owner-reported
qualification facts, separate from the raw build/input/smoke/timing records
preserved here. They do not claim a full release sweep or broad lifecycle gate.

The bounded default decision accepts the target gain and control losses shown
above. Pure-BEAM semantics, refusal, lifetime, collection and observer contracts
remain unchanged. Broader S4 frames/links/helpers, general native same-pid
reconstruction, original-basket recovery and full-goal acceptance remain open.

## Frozen predecessor evidence

The first four measured implementations remain unaccepted. The fifth records
the feature-enabled predecessor's explicit tradeoff; it is not a measurement
of the final ordinary default. Each reuses the original frozen baseline build
record and ELF. Only the final campaign rebuilds that equivalent baseline.
The earlier broad tagged implementation in
[native-machine-child-transport-2026-10-22.md](native-machine-child-transport-2026-10-22.md)
is separate evidence and is not counted in this packet.

| Predecessor | Frozen source | Recorded candidate ELF SHA-256 |
| --- | --- | --- |
| Original | `603b38a7f6f2ca9ad06ef0d40d7f343ab2735408` | `943986e80d0ff09048d44ac65f258c7b3371cd0e2dba3ca922c16c31f5697148` |
| Pop induction | `0e66ba5be71780a91f7f68d419e8de3ce0ea6b68` | `6227e0cb9a7ddf72668bc6574998a6532217e84f919360a679ad7eb4dbca3d24` |
| Defensive | `e6f531cf1e5bf7edd046e1cc0a895ba7c5c78bda` | `a883593f2611d10b8455e6f9fea465c1b04ab1266494e881f4bd98d4e3b0b7a4` |
| Guard order | `3dfc7445200f687fe1bb032197b0d5d8eff64fde` | `d93f73d9c3941125ca307dcfe24610b5e24214a86eea3e247951103f1130866e` |
| Graph reuse | `46098eacb768719bb3ce2a786fe890f92ad89262` | `53b96f6e97addba85e6244d11626e6a52437e086f57b138be576385022ebceac` |

Predecessor CPU and instruction changes remain separate below; complete CPU
medians, ranges, paired percentages, host metrics and source trees remain in
the packet. No comparison across campaigns isolates a causal source effect.

| Predecessor phase/case | CPU | Instructions | Paired CPU median [95% CI] |
| --- | ---: | ---: | ---: |
| Original, initial, cross-module 5M | -24.364% | -28.559% | -24.303% [-26.964, -23.431] |
| Original, initial, Fibonacci 37 | +15.144% | +12.648% | +15.210% [+13.637, +15.657] |
| Original, initial, nested 16 | +5.082% | +8.949% | +5.128% [+2.341, +5.938] |
| Original, confirmation, Fibonacci 37 | +16.049% | +12.650% | +15.829% [+14.624, +18.194] |
| Original, confirmation, nested 16 | +6.579% | +8.946% | +5.176% [+3.403, +6.971] |
| Pop induction, initial, cross-module 5M | -22.357% | -28.827% | -22.170% [-24.769, -21.513] |
| Pop induction, initial, Fibonacci 37 | +8.368% | +7.723% | +8.310% [+8.041, +12.051] |
| Pop induction, initial, nested 16 | +2.113% | +8.627% | +2.138% [+0.866, +3.871] |
| Pop induction, confirmation, Fibonacci 37 | +8.234% | +7.723% | +8.422% [+6.943, +10.300] |
| Pop induction, confirmation, nested 16 | +2.507% | +8.627% | +2.318% [+0.618, +5.645] |
| Defensive, initial, cross-module 5M | -23.770% | -29.457% | -23.770% [-27.444, -21.741] |
| Defensive, initial, Fibonacci 37 | +0.836% | +0.318% | +0.398% [-0.084, +4.277] |
| Defensive, initial, nested 16 | +6.457% | +8.552% | +3.674% [+2.366, +6.802] |
| Defensive, confirmation, Fibonacci 37 | +2.258% | +0.318% | +2.328% [-0.082, +3.443] |
| Defensive, confirmation, nested 16 | +6.343% | +8.560% | +4.810% [+2.464, +9.126] |
| Guard order, initial, cross-module 5M | -23.548% | -30.348% | -22.465% [-24.483, -21.498] |
| Guard order, initial, Fibonacci 37 | +1.767% | +0.317% | +2.184% [+1.634, +4.080] |
| Guard order, initial, nested 16 | -0.629% | +2.995% | -2.936% [-4.374, +1.417] |
| Guard order, confirmation, Fibonacci 37 | +1.018% | +0.316% | +0.947% [+0.081, +2.152] |
| Guard order, confirmation, nested 16 | +1.618% | +4.926% | +2.507% [-0.179, +5.100] |
| Graph reuse, initial, cross-module 5M | -23.661% | -30.183% | -24.516% [-25.136, -21.914] |
| Graph reuse, initial, Fibonacci 37 | +1.720% | +0.308% | +1.645% [+0.533, +2.585] |
| Graph reuse, initial, nested 16 | -1.336% | +2.002% | -2.907% [-4.716, +0.132] |
| Graph reuse, confirmation, Fibonacci 37 | +2.025% | +0.308% | +2.211% [+0.530, +2.764] |
| Graph reuse, confirmation, nested 16 | -0.305% | +2.014% | +0.247% [-1.094, +1.934] |

Guard-order nested instructions differ between initial and confirmation
(candidate modes near 790M and 805M); phases remain separate without causal
attribution. Defensive Fibonacci's zero-crossing interval and graph-reuse
nested's zero-crossing interval establish neither flat cost nor noninferiority.
The defensive confirmation setup initially fails for a missing directory before
timing; its failure log is preserved and the retry retains the same helper.

Original Fibonacci and defensive nested perf profiles retain small
records/reports and complete stdout/stderr, with roughly two thousand and one
thousand samples respectively and no reported loss. Unsymbolized JIT code
limits interpretation. These are diagnostic only: no full cost attribution,
causal branch conclusion or additional ordinary-release timing claim follows.
Raw perf.data is omitted.

## Preserved evidence

The [compressed packet](native-machine-child-default-2026-10-22.json.zst), schema
`native-current-main-evidence-v1`, holds 1,572 raw records across six campaigns.
It includes actual build/helpers, adapted harnesses, source patches, Cargo JSON,
composition and input QA, fixture source/BEAM identities and bytes, all smoke
and timing stdout/stderr, host metrics/topology, setup-failure log and diagnostic
profile records/reports. Every asset retains its hash and length. Earlier raw
records remain unchanged; final baseline rebuilt metadata stays distinct.
ELFs, raw perf.data, embedded archives, crash dumps and cache trees are omitted.

Documentation classification: maintainer performance evidence only. Source
contracts and public product rustdoc describe the selected bounded capability;
this report owns its frozen numerical qualification and practical limits.
