# Cold transaction owner density diagnostic

The ordinary selected runtime reserves call-trace work only when it admits a
trace transaction. Removing the inactive inline holder reduces stopped-process
memory in the existing process-density harness. This diagnostic does not accept
the remaining C1 memory or integrated validation gates.

## Method and evidence

The runs use the default debug CLI, the committed `spawn_idle.beam`, pinned
OTP 29.0.5, and `scripts/perf-process-density.py` with one repetition. The real
fixture spawns workers sequentially, acknowledges admission, checks their
waiting state, and parks them indefinitely. Marginal memory subtracts the
same-engine baseline from the stopped population. Memory and host-pressure
guards remain unchanged. Debug measurements establish resource attribution,
not optimized performance or a quiet-host acceptance result.

The complete harness output, including binary and fixture hashes, engine
qualification, raw process snapshots, host guards, and failures, is retained:

- [Inline owner raw output](../evidence/c1-cold-call-trace-density-2026-10-05/inline.json.gz).
- [Cold owner raw output](../evidence/c1-cold-call-trace-density-2026-10-05/cold.json.gz).

The inline binary SHA256 is
`fbfc8d6fb82a3168c871894e2e612df011ce74ac79f65af4386b7b910d29ac89`.
The cold binary SHA256 is
`d453e3ccb24adcd81f493bb1bf73d66f60408e374d5007ed53c9d0f8d7f38c9f`.
The runs also span ETS and trace correctness repairs; they are not a controlled
runtime-speed comparison.

## Results and attribution

| Measurement | Inline holder | Cold owner |
| --- | ---: | ---: |
| Stopped workers | 10,000 | 10,000 |
| DREAM marginal PSS per worker, KiB | 139.0724 | 121.6920 |
| Pinned OTP marginal PSS per worker, KiB | 2.5360 | 2.5376 |
| Static Task bytes | 91,272 | 73,336 |
| Static ProcessImpl bytes | 80,984 | 63,048 |

Static DWARF from each exact measured binary identifies the representation
change: the inactive optional holder occupies 17,984 bytes inline. Its cold
owner occupies 24 bytes and admits the unchanged backing holder fallibly only
on use. Layout alignment makes the Task and ProcessImpl reduction 17,936
bytes. The measured marginal PSS reduction is about 17.38 KiB per worker,
consistent with that attribution. Static layout alone does not account for
heap, directory, allocator, or detached-owner memory.

The inline campaign also completes the pinned OTP 100,000-worker row, but
DREAM stops at 33,457 workers when full host-memory pressure exceeds the
existing limit. That row is invalid. The cold diagnostic runs only 10,000
workers. It does not establish a valid DREAM 100,000-worker row, retained or
simultaneous-space peak accounting, shrink, backlog retirement, or the
post-owner-death floor. The remaining ordinary-process memory cost requires
source attribution and the current C1 proof before acceptance.

## ETS retirement admission

The same harness measures the default binary after ETS retirement moves into
one fallible operation-admitted slot. Normal postlease cleanup returns the
empty allocation only to the exact process, registry, generation and instruction
position. Terminal close consumes it after physical removal. A process that
does not enter ETS allocates no ETS retirement backing.

The [complete ETS diagnostic](../evidence/c1-cold-call-trace-density-2026-10-05/cold-ets.json.gz)
identifies binary SHA256
`53b29b8071f1c88181f3059bdcbf85c81e315a9aef10e52349e77e221710728b`.
It completes the 10,000-worker pair with one debug repetition:

| Measurement | Cold call-trace owner | Cold ETS retirement |
| --- | ---: | ---: |
| DREAM marginal PSS per worker, KiB | 121.6920 | 91.4436 |
| Pinned OTP marginal PSS per worker, KiB | 2.5376 | 2.5372 |
| Static Task bytes | 73,336 | 59,584 |
| Static ProcessImpl bytes | 63,048 | 49,296 |
| Mandatory terminal cleanup backing bytes | 26,912 | 12,624 |

The exact binary's DWARF shows a 72-byte ETS owner and a 14,864-byte cold
payload. The Task reduction is 13,752 bytes and mandatory cleanup reduction is
14,288 bytes. These figures include the new pagination descriptor and inline
page stage, whose added storage is visible rather than excluded from the
comparison. Allocator and capacity effects are included only in the measured
PSS; these static differences do not predict it byte for byte.

The rebuilt runtime preserves the supported observations in the existing
advanced ETS driver's pinned-OTP comparison. Paginated continuations and
fixation remain incomplete. This diagnostic establishes neither their
behavior nor memory acceptance: the remaining per-process cost is large, and
the current DREAM 100,000-worker row and retained, peak, shrink, backlog and
post-owner-death proof are still open.
## Materialization seat admission

The existing Task materialization purpose and terminal cleanup receipt now
share one fallibly admitted cold seat. Instruction entry reserves storage
before producers run. Trap polling reserves before consuming wake inputs or
Ready results. An inet admission refusal restores the original completion to
its existing FIFO batch before registry pause. Occupied purposes and empty
postlease loans retain the same allocation through retries. Genuine receive
parking releases empty storage after the final inbox race check, only when
no trap, pending purpose or callback loan remains. Terminal withdrawal moves
that same storage to the existing cleanup receipt, which retires it after
physical close.

The [complete materialization diagnostic](../evidence/c1-cold-call-trace-density-2026-10-05/cold-materialization.json.gz)
identifies binary SHA256
`d4ea8333dcd269df14e103dbee4b7c1a6052a88801ec59171deb6e6eac6f004f`.
The binary hash remains unchanged before and after the run. The same committed
fixture and pinned OTP complete the 10,000-worker pair with one debug
repetition. Topology, process conservation, memory, host pressure, swap and
cleanup checks all pass. Both owned child processes are reaped.

| Measurement | Cold ETS retirement | Cold materialization seat |
| --- | ---: | ---: |
| DREAM marginal PSS per worker, KiB | 91.4436 | 78.7240 |
| Pinned OTP marginal PSS per worker, KiB | 2.5372 | 2.5396 |
| Static Task bytes | 59,584 | 53,400 |
| Static ProcessImpl bytes | 49,296 | 49,448 |
| Mandatory terminal cleanup backing bytes | 12,624 | 6,288 |

Static DWARF from the exact measured binary reports a 24-byte materialization
seat. Task storage decreases by 6,184 bytes and mandatory terminal cleanup
backing decreases by 6,336 bytes. ProcessImpl grows by 152 bytes during the
concurrent pagination work. The descriptive marginal PSS difference from the
previous diagnostic is 12.7196 KiB per worker. These runs do not isolate every
source change or allocator effect, and static sizes do not predict physical
memory byte for byte.

The existing compiled advanced ETS driver still matches pinned OTP for its
supported observations. Pagination and fixation remain incomplete in this
measured binary. This one debug repetition does not establish memory
acceptance, a valid DREAM 100,000-worker row, or retained, simultaneous peak,
shrink, backlog-retirement and post-owner-death bounds. The remaining ordinary
process cost still requires source attribution and the complete current proof.

## Cold ETS operation holder

The current ETS operation now occupies one fallibly admitted cold allocation.
Active and parked folds move that same allocation. Cancellation projects only
immutable sources into its existing postlease receipt and discards execution
seats locally. A partial Hybrid resource regression verifies that those sources
survive original owner close and retire the resource exactly once.

The [matched diagnostic](../evidence/c1-cold-call-trace-density-2026-10-05/cold-ets-holder.json.gz)
records binary SHA256
`2cfe450666ef9dd7bb4a159cb67ec3dca1f40b81d64b7bb3ec46520cb15eb7f2`.
Its valid 10,000-worker pair uses the same committed fixture, pinned OTP,
one debug repetition and existing safety guards. Static DWARF from that binary
reports a 24-byte ETS holder seat, a 36,776-byte ProcessImpl and a 40,728-byte
Task. The latter two decrease by 12,672 bytes relative to the previous
materialization diagnostic.

| Measurement | Cold materialization seat | Cold ETS operation holder |
| --- | ---: | ---: |
| DREAM marginal PSS per worker, KiB | 78.7240 | 65.9912 |
| Pinned OTP marginal PSS per worker, KiB | 2.5396 | 2.8112 |

The descriptive DREAM difference is 12.7328 KiB per worker. It does not isolate
allocator or unrelated source effects. The matched pair passes topology,
process conservation, memory, pressure, swap and cleanup checks.

The attempted 100,000-worker DREAM row stops at 42,253 workers when host memory
pressure's full fraction reaches 0.014060, exceeding the existing 0.010000
guard. That row is invalid; no completed DREAM population or marginal estimate
is inferred from it. The campaign records the refusal and reaps its owned
children. The valid smaller pair remains descriptive evidence. Full retained,
simultaneous peak, shrink, backlog-retirement and post-owner-death bounds, plus
a valid larger population remain open.
