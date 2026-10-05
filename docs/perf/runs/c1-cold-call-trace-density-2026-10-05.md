# Cold call-trace owner density diagnostic

The ordinary selected runtime reserves call-trace work only when it admits a
trace transaction. Removing the inactive inline holder reduces stopped-process
memory in the existing process-density harness. This diagnostic does not accept
the remaining C1 memory or integrated validation gates.

## Method and evidence

Both runs use the default debug CLI, the committed `spawn_idle.beam`, pinned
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
