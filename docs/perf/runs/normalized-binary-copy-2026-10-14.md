# Normalized binary copy through UDP sendmmsg

Documentation effect: maintainer evidence. The safe normalized byte-copy
candidate reduces user instructions and perf task-clock for complete UDP
sendmmsg. The binary-parser
control remains within noise. Retain the copy change with its checked
unaligned and residual-bit fallback; this result does not establish original
benchmark recovery or mixed-language qualification.

## Source and workload

Both frozen ordinary release CLI executables use identical source and default
features, except the candidate enables the direct term-crate experiment
`perf-normalized-binary-copy`. It writes aligned normalized chunks as bytes,
reads aligned full-width Fragment chunks directly, and copies an activated
append prefix through the existing reserved writer. Exact source revisions,
binary hashes, command arguments, compiled probe source and digest, raw samples,
and host snapshots are in the [comparison data](normalized-binary-copy-2026-10-14.json).

The host is an AMD Ryzen AI Max+ 395 with the powersave governor. Every agent
pauses builds and tests during each comparison. The existing fixed-work runner
pins CPU 2, warms both executables, and records seven interleaved pairs for
both A/A and A/B, including instructions:u, cycles:u, task-clock:u and wait4
peak RSS. Counters include VM boot and the RSS observer process; peak RSS
itself is the CLI child wait4 ru_maxrss. Independent wait4 child
user-plus-system CPU was not collected. Task-clock values retain the perf
provider and do not represent a separate wait4 total.

The complete consumer opens one loopback UDP socket. Each batch sends two
32-KiB datagrams with four 8-KiB binary iov entries apiece, then drains both
before the next batch. The sendmmsg continuation copies each binary iov entry
through `copy_semantic_binary`. The probe completes 200 batches, checks every
received length, folds received CRCs, and reports `{200,1615401591600}`. Pinned
OTP 29.0.5, the control, and the candidate agree. Its recursive expression is
compiled with pinned OTP because the CLI eval parser does not accept that
whole expression; execution uses the actual compiled BEAM module.

The unaffected control runs the existing `subsys_binparse:run(1048576,20)`
fixture. Every invocation returns `{1048576,33816576,4096,4097,1044480}`.
The original 200-pass historical row remains a separate obligation.

## Results

| Sendmmsg metric | A/A delta | Control median | Candidate median | A/B delta |
| --- | ---: | ---: | ---: | ---: |
| User instructions | -0.062% | 8,163,242,733 | 6,116,182,969 | -25.077% |
| User cycles | -0.228% | 3,097,469,438 | 2,712,163,742 | -12.439% |
| Perf task-clock, ms | -0.598% | 630.83 | 555.14 | -11.998% |
| Workload peak RSS, KiB | +0.902% | 200,572 | 197,828 | -1.368% |

Instructions, cycles and task-clock ranges separate in the affected consumer.
RSS ranges overlap, so the comparison establishes no memory reduction.

| Parser control metric | A/A delta | A/B delta |
| --- | ---: | ---: |
| User instructions | +0.002% | +0.017% |
| User cycles | +0.530% | +0.434% |
| Perf task-clock | +0.485% | +0.440% |
| Workload peak RSS | +0.002% | -0.509% |

The parser differences lie within overlapping sample ranges. The affected
result measures the combined copy candidate, not separate attribution to each
of its byte-reader and writer changes. It covers a bounded loopback consumer,
not general networking throughput or every activated-literal append shape.
Focused term controls and fresh source review retain owner qualification,
fallible reservations, logical copy charges, partial tails and zero padding.
Production integration removes the experiment flag after final qualification.
