# Jiffy encode and decode, measured separately

The old Jiffy result combined encode and decode. It also predated the direct
term parser and resumable continuations, so it could no longer tell us which
side needed work. This run measures the two directions separately at three
payload sizes.

## Setup

- DREAM release build at the 2026-07-15 Rust interop baseline, with the default
  allocator and JIT configuration
- OTP 29.0.1 and jiffy 2.0.1 from the pinned toolchain
- one scheduler in each VM; OTP used `+sbwt none`
- the same deterministically compiled `nif_perf.beam` in both VMs
- five `perf stat` repetitions using user-space instructions and cycles
- a same-VM empty boot measurement subtracted from every result

The rig checks the returned tuple before accepting a row. Encode folds the
CRC-32 of every result. Decode counts the members in every decoded top-level
object. All six answers matched. The crate's 111-test suite, including the
pinned jiffy oracle, also passed.

The commands use `scripts/perf-rigs/nif_perf.erl`. The maintained large-payload
rows are available through `scripts/perf-nif.sh`; the size sweep called
`jiffy_encode/2` and `jiffy_decode/2` directly with the counts below.

## Results

Ratios are boot-subtracted DREAM divided by OTP. Lower is better.

| Direction | Records | JSON bytes | Iterations | DREAM instructions | OTP instructions | Instruction ratio | Cycle ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| encode | 1 | 153 | 150,000 | 44.898 B | 2.348 B | 19.12 | 17.14 |
| encode | 20 | 2,330 | 15,000 | 6.918 B | 2.400 B | 2.88 | 3.58 |
| encode | 200 | 23,490 | 1,500 | 3.003 B | 2.317 B | 1.30 | 1.88 |
| decode | 1 | 153 | 100,000 | 35.525 B | 1.917 B | 18.53 | 22.91 |
| decode | 20 | 2,330 | 10,000 | 11.631 B | 2.362 B | 4.92 | 6.82 |
| decode | 200 | 23,490 | 1,500 | 13.311 B | 3.273 B | 4.07 | 5.13 |

The empty-boot averages were 1.120 B instructions and 0.617 B cycles for DREAM,
and 0.735 B instructions and 0.382 B cycles for OTP. Boot represented at most
28% of a row. Instruction standard deviation was at most 0.18%; cycle standard
deviation was between 0.2% and 1.5%.

## Wrapper-classification follow-up

The small-call profile exposed a dispatch bug rather than an intrinsic Jiffy
cost. Native-only modules were checking every code-path entry for a possible
BEAM wrapper on every call. Dispatch now classifies wrapper-required BIFs once
from the validated NIF-interception registry and reads that policy directly by
`BifRef`.

A release rebuild on the corrected tree used the same fixture, counts, boot
subtraction, and five repetitions. The affected rows now read:

| Direction | Records | Iterations | DREAM instructions | OTP instructions | Instruction ratio | Cycle ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| encode | 1 | 150,000 | 3.396 B | 2.349 B | 1.45 | 1.77 |
| decode | 1 | 100,000 | 7.867 B | 1.918 B | 4.10 | 6.55 |
| decode | 200 | 1,500 | 12.892 B | 3.273 B | 3.94 | 5.57 |

The 153-byte encode instruction ratio fell from 19.12 to 1.45; decode fell
from 18.53 to 4.10. A fresh end-to-end decode profile contains no
`CodePath::which`, embedded-archive membership, path-formatting, or filesystem
metadata symbols. Its leading self costs are the decoder continuation (18.43%),
boxed allocation (6.42%), hash-map insertion (5.93%), and region allocation
(4.85%). The small and large decode rows now point at the same term-construction
and ownership work instead of two different bottlenecks.

## Active-phase batching follow-up

Annotating the retained decode profiles gave the continuation a more specific
target. The parser moved its active string, number, literal, or container state
out of an `Option` and back again after every byte or member. Four state-copy
instructions accounted for about two thirds of the continuation's sampled
cycles in both the 23 KiB and post-wrapper 153-byte profiles.

The parser now keeps an active phase local until it completes or reaches the
existing work limit. It still charges one work unit per byte or container
member, uses the same token scanners, and reports the same error positions. The
change only removes repeated state moves inside one scheduler slice.

The focused A/B used binaries built from the same current tree with only this
change switched on or off. Five alternating rounds report medians. The VM row
uses the maintained 200-record fixture and subtracts a matching empty boot from
each round.

| Measurement | Before instructions | After instructions | Change | Before cycles | After cycles | Change |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| direct decode harness | 13.402 B | 10.902 B | -18.65% | 3.808 B | 2.770 B | -27.27% |
| full VM, boot-subtracted | 15.249 B | 13.371 B | -12.31% | 4.435 B | 3.678 B | -17.07% |

The same pinned OTP run measured 3.266 B instructions and 0.761 B cycles after
boot subtraction, putting the updated full-VM row at **4.09x instructions and
4.83x cycles**. The current tree has moved since the earlier tables in this
record, so the paired A/B is the evidence for the change itself; the fresh OTP
row is the current cross-VM comparison.

In the post-change profiles, continuation self-time fell from 53.89% to 25.97%
in the direct harness and from 27.34% to 11.50% in the full VM. The full-VM
profile is now led by the collector's live-box hashing and ledger relocation,
boxed allocation, and result teardown. Those costs belong to the general term
and GC infrastructure rather than the JSON parser.

## Attribution

Encode improves sharply as the document grows. At 23 KiB it is within the 2x
Jiffy guidance on both counters. Its direct profile is mostly the encoder
continuation (60.35%), tagged-term viewing (10.41%), term cloning (7.42%), and
JSON string writing (6.66%). There is no evidence here for an encode-specific
redesign.

Decode retains a scaling gap. The original direct and full-VM profiles exposed
both repeated active-state moves and term ownership costs. Active-phase
batching removed the state-move cluster; the post-change full-VM profile now
points more clearly at live-box tracking, boxed allocation, and reference-count
teardown. The fixture uses default ordered EJSON, so it does not support
optimizing the final `return_maps` conversion.

The original 153-byte profile exposed repeated embedded-archive and code-path
lookup. The wrapper-classification fix removed that work: the post-fix profile
contains no code-path, archive-membership, path-formatting, or filesystem
metadata symbols. Small and large calls now share the same parser and term
ownership concerns.

## Decision

Retire the combined 2.09x-instruction / 2.81x-cycle result. Large encode needs
no lane from this measurement. The native-only dispatch bug is corrected. The annotated profile supplied one specific parser target, and active-phase
batching removed it without changing reduction accounting. Decode remains above
guidance, with general term construction, result ownership, and GC live-box
tracking now the attributable lead.
