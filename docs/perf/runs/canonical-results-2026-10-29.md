# Canonical instruction results, 2026-10-29

The candidate uses the existing instruction outcome through ordinary and native
dispatch, removing duplicate stop translation. Completed stateless requests
carry their already-published phase. Ring uses less CPU in its initial screen;
request and ETF repeats support modest improvements with overlapping ranges.
These are whole-command comparisons against the direct-owner parent, not
historical recovery.

## Products and mechanism

| Product | Frozen DREAM source | Ordinary CLI SHA-256 |
| --- | --- | --- |
| Direct-owner parent | `4e0645be7b` | `670838650ea0e166b1be4485afdda86e5e79ab1447af3191fd4f702f47ce04ae` |
| Canonical-result candidate | `b3af53f0e4` | `ed48400583b665796f7de12f6eb082646e080ecc6676f81bd22ca69fed45803f` |

Both use Rust 1.95.0, erly `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`,
and ordinary default `cargo build --release --locked -p dreamvm-cli --bin dreamvm`.
No observer, experimental native feature or profiling override is enabled.

Local, canonical and cold handlers already describe completion with
`Result<DispatchStep, InterpError>`. The candidate uses that outcome directly
through dispatch and its actual consumers, deleting DispatchStop and the
translation helpers. Ordinary Continue retains its original postlude; actual
stops retain original replay, debit, trace, prebody and terminal settlement.
PublishedStatelessBifRequest retains the original completed request without
private argument admission. Its invocation custody remains unchanged; only the
scheduler's existing installer restores a full request with absent admission.
There is no new box, pending owner or invocation storage.

Frozen assembly gives these function-local observations. Stack reservations
exclude register pushes and do not establish total or peak stack use.

| Function | Parent code bytes | Candidate code bytes | Parent local stack bytes | Candidate local stack bytes |
| --- | ---: | ---: | ---: | ---: |
| dispatch_instr | 13,286 | 11,055 | 5,064 | 3,416 |
| dispatch_cold | 5,229 | 5,222 | 584 | 472 |
| run_slot | 9,541 | 9,538 | 4,328 | 4,120 |
| Large run_slot closure | 11,359 | 12,095 | 3,576 | 3,816 |

Named memcpy call sites fall from 23 to 9 in dispatch_instr, but grow from
38 to 44 in the large closure. These are static sites, not executed work or
all copying. Canonical transfers are narrower, including a cold-result move
from 576 to 472 bytes. The result remains an owned aggregate. The separate
184-byte native-debit copies remain; this does not revive that rejected shape.
No CPU gain is attributed to one instruction, cache or code-layout change.

## Original workload comparisons

Each campaign uses symmetric warmups, A/A controls and alternating A/B pairs,
with complete pinned-OTP stdout and successful exit checks. CPU is wait4
user plus system time for the complete command. User-space counters include
the common wrapper. Recorded counters have 100% coverage. Changes are ratios
of arm medians, not medians of paired changes.

| Row and campaign | Pairs | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change | A/A CPU change |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Ring | 3 | 3,265.839 (3,245.386-3,270.098) | 3,225.883 (3,203.915-3,228.281) | -1.223% | -1.781% | -0.238% |
| gen_server initial | 3 | 13,479.749 (13,406.176-13,663.125) | 13,294.846 (13,267.657-13,349.112) | -1.372% | -1.355% | -0.782% |
| gen_server repeat | 9 | 13,490.279 (13,348.814-14,005.022) | 13,330.133 (13,206.147-13,532.175) | -1.187% | -1.356% | +0.940% |
| ETF initial | 3 | 4,284.018 (4,277.291-4,309.560) | 4,262.301 (4,256.967-4,285.141) | -0.507% | -0.015% | -0.171% |
| ETF repeat | 9 | 4,284.972 (4,272.729-4,298.709) | 4,264.396 (4,253.972-4,275.015) | -0.480% | -0.015% | -0.041% |

Ring improves in all three pairs, with separated CPU ranges and overlapping
A/A ranges. Request CPU improves in all three initial pairs and eight of nine
repeat pairs. Repeat ranges overlap and A/A drifts in both campaigns; the
direction supports a modest benefit without qualifying a precise percentage.
Its instruction decrease is consistent across both campaigns.

ETF improves in all three initial pairs and eight of nine repeat pairs.
CPU ranges overlap in both, narrowly in the repeat; A/A ranges overlap. The
repeat supports a small benefit, not a universal fixed percentage. Its
instruction change is very small. Campaigns are separate and are not pooled
to manufacture a new median or recovered basket.

## Short call controls

| Row and campaign | Pairs | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change | A/A CPU change |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Append identity, 5M initial | 3 | 170.875 (169.932-171.876) | 171.468 (171.317-171.646) | +0.347% | -0.044% | +0.749% |
| Append identity, 5M repeat | 15 | 170.871 (168.048-174.548) | 169.523 (165.374-172.847) | -0.789% | -0.045% | -0.879% |
| External call, 5M initial | 3 | 208.083 (204.489-216.149) | 202.939 (197.255-203.621) | -2.472% | -0.179% | +0.414% |
| External call, 5M repeat | 15 | 206.173 (202.915-212.058) | 202.342 (195.738-207.581) | -1.858% | +0.114% | -0.834% |

Append's initial small cost does not repeat: eleven of fifteen repeat pairs
improve, with overlapping CPU ranges and A/A drift comparable to its median.
No CPU gain is qualified. External call improves in ten of fifteen repeat
pairs, with overlapping ranges and A/A drift. Its instruction change switches
sign between campaigns; no stable instruction gain or precise CPU gain follows.
These controls do not show a reproducible CPU regression.

All timing is serialized on the same verified work core, with a separate
controller and unchanged powersave governor. No builds, tests or other timing
campaigns overlap. The main campaign's sibling activity peaks at 5.882%; the
longer repeats peak at 7.843%. Load1 spans 0.44-2.27 across the campaigns and
controls. A/A behavior, rather than load alone, bounds the claims above.
Command peak RSS is not parked-process density or allocation attribution;
this comparison establishes neither.

## Validation and remaining acceptance

Affected default all-target strict lint and the scoped-transaction scheduler
library check pass. Focused interpreter, real scheduler-lease, prebody debit,
transfer rollback and native transaction controls pass. Both independent
source reviews are clean. The default affected interpreter/scheduler library
sweep passes 754 tests, with one skipped.

A combined-feature native test also fails on unchanged main because its
ordinary factory can select ABI 3.5 while it observes only ABI 3.0. Its
reviewed correction checks completed operations for the exact callback plan,
excluding deopt, interrupt and pending attempts. Original output, reentry and
term-only assertions remain. Combined, term-only and transaction controls and
strict combined-feature all-target lint pass. This changes no native selection
policy and does not promote the experimental transaction engine.

The integrated gate passes all seventeen stages. Full original recovery, wider lifecycle,
resource and density qualification and final DREAM/erly preflights remain open.

## Replay

The [replay inputs](runtime-cost-refresh-2026-10-23.md#replay-inputs) identify the
retained fixture source and pinned-OTP oracle commands for ring, gen_server,
ETF and append. External call uses
`run "$FIXTURES/jit_callext_a.beam" jit_callext_a:run/2 5000000 0 --pa "$FIXTURES"`
and the same frozen fixture directory containing jit_callext_b. Its oracle is
`jit_callext_a:run(5000000,0)`. Print the complete result
with `io:format("~p~n", [Result])` and keep oracle files in external scratch.

Use the frozen products and full expected stdout through perf-fixed-compare.py,
with wait4-total, peak RSS, verified matched affinity and distinct output paths.
Run three A/A and A/B pairs for each initial screen, nine for request and ETF
repeats, and fifteen for the short controls. The
[streaming-list replay](streaming-lists-2026-10-29.md#replay) gives the common
command shape; the replay-input table supplies the other exact workloads.
Raw captures remain outside the repositories while useful.
