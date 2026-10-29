# Direct current-process ownership, 2026-10-29

The integrated candidate gives ResidentOps the original exclusive Process
borrow and passes explicit reborrows to Store effects. It removes the current
visitor and an unnecessary Process Cell without changing the canonical Process,
heap or lease owner. This is a local workload trade: ring improves against the
selected encoder parent, while ETF has a repeated small CPU cost. Historical
recovery remains open.

## Products and boundary

| Product | Frozen DREAM source | Ordinary CLI SHA-256 |
| --- | --- | --- |
| Selected encoder parent | `65fb93a786` | `4e88f6850536feb3aa3d7a8ad280900984572935818e8e595213b0f2a61497c6` |
| Pre-encoder control | `2f80d09c61` | `edbd51c88858a88036144bdef249621f5e5fbf9563bf553e32d43f94158aef13` |
| Direct-owner candidate | `4e0645be7b` | `670838650ea0e166b1be4485afdda86e5e79ab1447af3191fd4f702f47ce04ae` |

Products use Rust 1.95.0, erly
`28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`, and ordinary default
`cargo build --release --locked -p dreamvm-cli --bin dreamvm`, without
observer or profiling overrides. Later documentation updates do not imply
another measured executable.

Current construction checks the supplied PID/key/VM and mutable Process;
binding checks the actual physical body recorded by the lease split. A private
address serves only safe equality, never dereference or routing. Named callbacks
receive the Process explicitly and briefly rejoin existing lease metadata for
Store operations. Actual PID and reference targets retain their validation.
The heap lender remains because term readers and effects genuinely share it.
No new Process value, claim, cache or selector is introduced. Scope borrows end
before handoff and existing postlease retirement. Native gate and unleased
cancellation obligations are separate; this cut does not close all S1 work.

The [shared Process Cell](../rejected/dreamvm-process.md#shared-current-process-cell)
prototype is unselected. Its instruction increases and pre-encoder ring cost
are not evidence for retaining that avoidable access layer. Direct ownership
was reviewed against actual callback consumers before implementation.

## Matched original workloads

The fixed-work runner uses symmetric warmups, A/A noise controls, alternating
A/B pairs, complete pinned-OTP stdout and checked exit. CPU is whole-child user
plus system time. User-space instructions and cycles include the common wrapper.
Changes below are ratios of arm medians, not medians of paired changes.

| Parent and row (pairs) | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change | A/A CPU change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Encoder parent, ring (9) | 3,350.153 (3,344.219-3,375.618) | 3,276.441 (3,254.219-3,344.307) | -2.200% | -0.523% | -0.065% |
| Pre-encoder, ring initial (3) | 3,293.831 (3,293.058-3,319.444) | 3,363.311 (3,326.917-3,399.136) | +2.109% | -0.528% | -0.481% |
| Pre-encoder, ring repeat (9) | 3,294.030 (3,261.301-3,320.832) | 3,282.042 (3,261.480-3,319.169) | -0.364% | -0.523% | +0.090% |
| Encoder parent, gen_server (3) | 13,840.700 (13,714.665-13,850.732) | 13,741.975 (13,431.529-14,056.996) | -0.713% | -0.244% | -1.662% |
| Encoder parent, ETF repeat (9) | 4,266.468 (4,258.811-4,278.647) | 4,288.756 (4,278.399-4,312.953) | +0.522% | +0.024% | -0.071% |

Ring improves in all three initial pairs and all nine repeat pairs against the
encoder parent. Repeat extreme ranges overlap narrowly; its A/A ranges overlap.
The repeat supports the direction, without a universal precise percentage.

The pre-encoder ring screen initially costs 2.109% CPU in three separated
pairs. The nine-pair repeat overlaps its control, with six pairs faster and
three slower. Both results remain visible: no pre-encoder CPU gain or recovery
is qualified. Ring instructions fall about 0.52% in these distinct comparisons.
Do not combine the best row from different campaigns into a recovered basket.

gen_server CPU ranges overlap and its A/A drifts by -1.662%; no CPU improvement
is claimed. Its instruction decrease is separate from CPU. ETF costs 0.629%
CPU in the initial three pairs and 0.522% in an independent nine-pair repeat,
with every pair slower in both. Repeat ranges overlap narrowly and A/A ranges
overlap. The repeated small ETF cost is accepted for the current-owner boundary
and parent-ring result; it does not disappear because instructions change little.

All timing is serialized on one verified work core with a separate controller
and a constant powersave governor. No builds or other timing campaigns overlap.
The main campaign's work-core sibling peaks at 4.902% activity; the independent
ETF repeat peaks at 1.961%. Load averages are observations, not quietness proof.
These comparisons do not attribute the CPU change to one copy, cache or code layout.
Command peak RSS is not resident density; no population result is claimed.

## Qualification and remaining acceptance

Independent Terra and Sol source reviews cover direct current and peer access,
all binding homes, metadata rejoin, original lease disposition, physical-body
and VM rejection, and postlease retirement. Default affected-crate strict
all-target lint and native-only scheduler lint, with and without observers,
pass. Focused Process and real scheduler-lease controls cover unwind, wrong
same-PID body and backend VM, snapshots, the authored BEAM receive handoff,
current metadata and original unlink service. Native-only libraries and their
available integration targets pass in both compositions.

The integrated gate passes all seventeen stages. The workspace sweep runs
10,989 tests: 10,988 pass, with one expected-diagnostic mismatch and 166 skipped.
The callback escape fixture still fails compilation for both reference and
facade-scope escape; its heap lifetime is now independent, so the old additional
static-lifetime diagnostic no longer applies. Updating only that stderr snapshot
and rerunning the complete focused UI target passes all three tests. The
correction has independent source review and changes no production code.
Broader resource,
lifecycle, scaling, native density, full original benchmark recovery and final
DREAM/erly preflights remain required. A local gain does not close those outcomes.

## Replay

Use the frozen executables above, retained original fixtures and complete
pinned-OTP expected stdout in external scratch. The
[replay inputs](runtime-cost-refresh-2026-10-23.md#replay-inputs) identify the
repository fixtures and pinned-OTP commands to regenerate those oracle files.
The
[streaming-list report](streaming-lists-2026-10-29.md#replay) supplies the exact
ring, gen_server and ETF commands through perf-fixed-compare.py. Use nine A/A
and A/B pairs for ring repeats and the ETF repeat, three for gen_server and
initial screens. Run the pre-encoder ring control independently and report it
separately. Keep affinity, governor and counter scope matched. Raw captures
remain outside the repositories while useful.
