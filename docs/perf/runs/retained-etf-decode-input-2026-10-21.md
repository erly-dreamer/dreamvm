# Retained ETF decode input rejected

Reject this exact retained-input candidate against the frozen ordinary CLI
baseline. Avoiding the initial aligned input staging copy does not improve
these whole-command workloads. The confirmation commands cost +0.436% CPU
for the 32 KiB window and +1.579% for containers; paired uncertainty remains
above zero for both. The candidate is removed, including its temporary direct
feature and providers. The broader S5 decode work remains live.

## Products and method

The baseline is actual DREAM source
`85c994e3dbac336a08e486c774e2154870f07362`, not feature-off candidate source.
The candidate is `75f0ec1d881effaa688d648e243e672361a2ba42` based on that source.
Both are frozen before the later upstream integration and independent encoder
completion fix. Both use erly `5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`,
Rust 1.95.0 (`59807616e1fa2540724bfbac14d7976d7e4a3860`, LLVM 22.1.2),
ordinary default CLI release composition and its allocator. Build commands are:

```text
cargo build --release -p dreamvm-cli --bin dreamvm --message-format=json-render-diagnostics
cargo build --release -p dreamvm-cli --bin dreamvm --features dreamvm-bif-erlang/retained-etf-decode-input --message-format=json-render-diagnostics
```

Builds run serially with `CARGO_BUILD_JOBS=2` in separate main and slot-1 disk
caches. Frozen Cargo composition records show the only feature/profile
composition difference is `dreamvm_bif_erlang` adding
`retained-etf-decode-input`. Both use opt-level 3, no debug assertions or
overflow checks. Candidate source also changes the shared ETF input enum
unconditionally, which is why the comparison uses actual baseline source.

| Frozen artifact | SHA-256 |
| --- | --- |
| Baseline executable | `9a7e9a4c91f876b894d4b1fcbc0f70f34ae38cb80c854e4850e933f4351aee44` |
| Candidate executable | `f103bd90e4541c3a3c23b609e60934cfe9c609fdbb811b3ba61f24b9b77c5066` |
| External rig | `0a0ce204539ae708f4deda55e724c2f4332c380406838f62cc11d8933c1c9ac2` |

The candidate tries retaining the existing prepared immutable binary source
before the BIF reserves a whole-input staging Vec, only above 64 bytes.
Aligned visible whole bytes borrow from that retained owner; valid unaligned,
partial or writable sources keep the existing bounded DecodeCopy fallback.
Malformed geometry remains a typed failure. Uncompressed parsing moves the
owner into the existing decoder and retires it before effects. Compressed
input retains the original owner alongside the existing inflated Box. Parsing,
logical billing, effect order and generic recipe installation stay shared.

The frozen nine-row rig is retained in
`scripts/perf-rigs/binary_to_term_fixed_work.escript`. Original 1 KiB and
32 KiB row inputs are unchanged; old copy-window names do not attribute this
retention decision. New rows cover 34-byte unaffected input, 256 KiB aligned
input, nested containers, compressed input, bit-offset-3 input, trailing bytes
and encode-only control. Every call checks the full decoded result or exact
encoded wire and reports completed work and digest. Small rows use 8,192
calls; others use 1,024. Whole-command CPU includes startup, one setup encode,
allocation, parsing, installation and teardown, not parser-only CPU.

`perf-fixed-compare.py` runs one warm leg per product, seven alternating A/A
pairs and seven alternating A/B pairs per initial row. Separate confirmations
repeat 32 KiB and containers with eleven pairs each; the initial data are not
pooled away. Each exact argv is retained in the packet. All commands pin the
workload to CPU 8, use `--task-cpu wait4-total --peak-rss`, and execute
`escript <frozen-rig> <row>`. Orchestration is pinned to CPU 0.

The AMD RYZEN AI MAX+ 395 host runs Linux 7.1.6-arch1-1 and perf 7.1.1-1.
The orchestrator inspected CPU 8, SMT sibling 24 and powersave before timing;
no contemporaneous topology/governor snapshot was saved. The packet labels
a later snapshot as post-campaign corroboration only. No build, test,
formatter or OTP compilation runs during timing. Per-row process guards,
one-second CPU series and sampled process lists remain in the packet.
Initial endpoint occupancy is 4.048% whole-host, 98.760% CPU 8 and 0.101%
CPU 24 (1,340 observations); confirmation is 3.987%, 98.856% and 0.080%
(437 observations). These include the workload. Sampled process lists cannot
exclude every short unrelated task.

## Results

Positive changes cost more. CPU is wait4 ELF-child user plus system time.
User-mode perf instruction and cycle counts include the Python wait4 wrapper
and its inherited child; separate perf-task-clock also includes that wrapper.
The CPU column compares
product medians. The adjacent paired column independently takes each same-
repetition B/A CPU percentage, then reports its median and a 95% percentile
bootstrap interval. It resamples complete pairs 20,000 times with seed
20261021, retaining temporal pairing. Small samples, shared-host effects and
multiple rows limit inference; these intervals are descriptive, without a
multiple-comparison correction. A/A compares medians of the same baseline.

| Row | Pairs | CPU | Paired CPU median [95% CI] | A/A CPU | Instructions | Cycles |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| tiny-control | 7 | +0.487% | +0.491% [+0.257, +0.582] | -0.078% | +0.094% | +0.442% |
| small-control | 7 | +0.456% | +0.381% [+0.186, +0.625] | +0.081% | +0.113% | +0.562% |
| window32k | 7 | +0.524% | +0.420% [+0.209, +0.715] | +0.091% | +0.021% | +0.665% |
| large-aligned | 7 | +0.080% | +0.155% [-0.026, +0.446] | -0.011% | +0.043% | +0.081% |
| containers | 7 | +1.644% | +1.564% [+1.451, +1.795] | +0.118% | +1.252% | +1.736% |
| compressed | 7 | +0.660% | +0.660% [+0.165, +0.927] | +0.134% | +0.071% | +0.561% |
| unaligned | 7 | +0.085% | -0.017% [-0.062, +0.188] | -0.160% | +0.088% | +0.180% |
| trailing | 7 | +0.296% | +0.330% [+0.008, +0.420] | +0.195% | +0.084% | +0.055% |
| encode-control | 7 | +0.822% | +0.928% [-0.527, +1.723] | -0.097% | +0.036% | +0.874% |
| window32k (confirmation) | 11 | +0.436% | +0.387% [+0.286, +0.478] | -0.073% | +0.020% | +0.385% |
| containers (confirmation) | 11 | +1.579% | +1.592% [+1.418, +1.691] | +0.109% | +1.244% | +1.635% |

The 32 KiB confirmation paired interval is +0.286% to +0.478%; containers is
+1.418% to +1.691%. Large-aligned and unaligned initial paired intervals
include zero. Encode-control is noisy and includes zero; its median-product
CPU change is +0.822%, so common layout costs cannot be treated as free.
These data establish no successful staging-copy saving in this product pair.
They do not establish a general lower bound on decode cost or reject future
structural decode changes.

Whole-command peak RSS is diagnostic: initial median changes range from
-0.741% to +0.342%, with overlapping sample ranges in every row. Encode
medians are 461,468 versus 459,772 KiB. Confirmation 32 KiB is 276,932 versus
276,804 KiB; containers is 274,120 versus 272,300 KiB, also with overlapping
ranges. No allocator-byte or retained-owner peak saving is established.

## Qualification and limits

Pinned OTP 29.0.5 and both frozen DREAM products complete all nine rig
correctness rows; baseline and candidate smoke stdout matches exactly.
This checks full outputs and work receipts for these inputs, not complete
OTP reduction parity. Focused qualification passes Term aligned-source tests,
ETF retained-input tests, real scheduler fixture/OTP option and error tests,
and the registered BIF driver test. The latter observes no staging windows
for an aligned constructed Resident and exact bounded fallback coverage for
an actual bit-offset-3 source. Strict affected-crate Clippy passes at the
frozen candidate. The packet records exact commands, source checkpoints and
results; the qualification summary is transcribed tool output, not raw logs.

Source tracing shows normal term_to_binary output enters the immutable leased
binary route with zero bit start, whole bytes and no active writer, and the
actual interpreter/scheduler adapter preserves the alias-eligibility flag.
However, no empirical staging-hit counter was recorded for these timed real
commands. The constructed BIF proof has a different producer. Thus these data
reject the measured products without quantifying real fast-path hit frequency
or isolating capture overhead from copy savings. No new production counter
is introduced to explain away the result.

The preexisting CLI reduction receipt corpus does not pass qualification:
its worker fails term_to_binary on tuple_255 and its parent waits for a done
message that never arrives. A diagnostic catch around the same run body shows
badarg on both frozen products; pinned OTP succeeds on all twelve shapes.
The defect is the independent encoder host-step completion boundary, not the
retained decoder source. Its fix and focused validation proceed separately.
The original corpus assertions remain unchanged. No full preflight or exact
all-shape receipt success is claimed for this experiment.

## Evidence and disposition

The [compressed packet](retained-etf-decode-input-2026-10-21.json.zst) stores
UTF-8 text artifacts with per-file SHA-256: the complete candidate patch,
frozen source/toolchain/build identities, selected Cargo composition records,
commands and harness source, raw timing samples and host monitors, correctness
stdout/stderr, receipt diagnostic sources/results and qualification summary.
Huge ELF products and redundant Cargo JSON streams are omitted; executable
hashes and composition records retain their identities. The packet includes
the deterministic analysis script and derived paired intervals. It also
records the interrupted original CLI attempt without converting it to a pass.

Delete the rejected implementation and direct feature; retain this evidence
and the useful real-consumer rig controls. No S5 finding is closed and no
performance claim extends beyond this exact frozen comparison.
