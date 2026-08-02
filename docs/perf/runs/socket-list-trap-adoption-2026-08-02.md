# Passive socket list trap adoption, 2026-08-02

## Question

The first passive socket packet showed one complete collection move of a
60,000,000-cell byte-list spine. Source tracing also found a generic trap-result
home copy after the passive list builder had already constructed its result in
the resuming process's young region. This follow-up asks whether explicit local
provenance removes that copy and how much collection work remains.

## Method

An observer-enabled release CLI ran the committed `subsys_socket.beam` fixture
at `+S 1`. The retained order was list, binary, binary, list. Each measured run
received 50 frames of 1,200,000 bytes and wrote a distinct
`dreamvm-runtime-observation-v1` packet after clean shutdown. Separate zero-frame
list and binary runs identify boot and fixture setup activity.

Every measured run returned the expected result:

```text
{passive,list,50,60000000,637394849}
{passive,binary,50,60000000,637394849}
```

The first attempt exposed an observer accounting defect after the workload had
completed: selective-receive removals were recorded but interpreter and
process-aware JIT scans were not. The observer now records hit and miss scans
plus successful removals in both engines. Focused tests cover both paths, and
all retained packets satisfy the scan and removal invariants. The failed packet
is not evidence and is not included below.

No hardware-counter or wall-clock conclusion is drawn from this
host-load-tolerant packet.

## Construction and ownership

Both list-minus-binary pairs retain the exact requested construction delta:

| Counter | Delta |
| --- | ---: |
| Byte-to-charlist invocations | 50 |
| Input bytes | 60,000,000 |
| List cells constructed | 60,000,000 |
| Binary-header list branches | 0 |
| Binary proper-list branches | 0 |

The zero-frame controls report one certified local adoption, 46 home-copy
operations, and 531 copied words. Every 50-frame mode reports 51 adoptions, 96
home-copy operations, and the same 531 copied words. Subtracting control gives:

| Counter | List workload | Binary workload |
| --- | ---: | ---: |
| Certified local adoptions | 50 | 50 |
| Home-copy operations | 50 | 50 |
| Home-copy words | 0 | 0 |

The remaining operations carry no structural words and are common to both
receive modes. The passive list results themselves therefore reach the local
adoption path without a list-spine home copy. List-minus-binary adds no trap
home-copy operation or word.

## Collection delta

| Counter | First list-minus-binary | Second list-minus-binary |
| --- | ---: | ---: |
| Minor requests | 28 | 28 |
| Minor escalations | 7 | 7 |
| Minor passes | 21 | 21 |
| Major full-sweep passes | 10 | 10 |
| Root slots presented | 927 | 927 |
| Young kept words | 69,601,011 | 69,600,978 |
| Young dropped words | 67,199,870 | 67,199,903 |
| Old kept words | 497 | 497 |
| Old dropped words | 48,000,480 | 48,000,480 |
| Minor promoted words | 52,800,199 | 52,800,166 |
| Major evacuated words | 16,801,309 | 16,801,309 |

The movement numerator, minor promoted plus major evacuated words, is
69,601,508 and 69,601,475. Relative to two words for each of 60,000,000 cons
cells, the movement ratios are 0.58001257 and 0.58001229.

The prior packet measured ratios of 1.00001297 and 1.00001315. It also measured
about 144,000,000 young dropped words and 93,600,537 old dropped words. Local
adoption therefore removes substantial construction and collection work:

- movement falls by about 50.4 million words;
- young dropped words fall by about 76.8 million; and
- old dropped words fall by about 45.6 million.

Collection phase changes mean these categories do not map one-for-one to one
source traversal. The exact ownership counters are the proof that the
list-specific trap home copy is gone.

## Decision

Retain provenance-certified process-local trap adoption. It removes the
predicted list-specific home copy and materially lowers physical collection
work without relaxing generic trap ownership.

The row is not closed. Construction still emits one cons per byte and the
remaining collection movement is about 0.58 of a complete spine pass. Route
the next socket candidate to construction and post-build lifetime, with these
bounded options in order:

1. explain the remaining promotion and evacuation split with allocation-phase
   counters;
2. reserve or build so the completed list crosses fewer generation phases;
3. test a bulk process-heap builder or a message-fragment ownership transfer;
4. consider representation changes only with the full list, ETF, Jiffy,
   compiler, process, GC, and memory basket.

Keep max-heap behavior, exit interruption, reductions, scheduler fairness, and
the OTP socket differential as hard acceptance conditions.
