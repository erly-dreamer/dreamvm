# <lever name>

One experiment = one lever = one file. A parked `perf/<lever>` branch's logbook
lives here, so a stalled attempt is always findable: how far it got and why it
stopped. Failed attempts are the most valuable entries: they stop us
re-treading. Update in place as the lever progresses.

- **Lever**: <what is being changed, in one line>
- **Branch**: `perf/<lever>` (parked WIP) | landed `<commit/where>` | none yet
- **Status**: idea | trying | parked | landed | rejected
- **Current state**: what exists today; cite `file:line`.
- **Hypothesis**: what should move and why. Tie to a named attribution lever
  (reduction density / parallel scaling / GC / syscall RTT / boot bytecode).
- **Sub-chunks**: ordered breakdown, each sized S/M/L/XL.
- **Attribution target**: which rig + metric proves it (the app-latency rig,
  `perf-throughput.sh`, `perf-cold-start.sh`, `perf-dist-throughput.sh`,
  `perf-process-density.py`), and the before/after signal (usually the in-VM
  reduction / throughput-scaling counter, since the dev box has no `perf`).
- **Risks**: the hard parts; correctness blast radius.
- **Dependencies / sequencing**: what must land first; what this unblocks.
- **Safe/unsafe**: does it want ADR-0009 feature-gated unsafe (default-off +
  >=20% criterion) or ADR-0021 necessary-FFI? Where does the safe default live?
- **Result** (fill on each A/B): before -> after, the numbers, the verdict.
  Record the perf delta AND any readability/clarity gain. A null perf result
  with a readability win is still a win (land on that merit); a win on either
  axis is not discarded. Park (never delete) the branch if it lands neither.
