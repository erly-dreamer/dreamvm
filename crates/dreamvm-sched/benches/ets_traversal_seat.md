# Ordered traversal seat controls

This separate matrix reuses `ets_slot_rank`'s real same-VM SchedulerSet
owner/caller/result/lifecycle protocol. Its original twenty slot-rank inputs,
fixture operations and count bounds remain unchanged. The added `read_owner/3`
and `reads/5` entries exercise ordinary `ets:lookup`, `first`, `next`, insert
and delete against one real named/public table. No independent scheduler or
private table imitation is introduced.

Build the normal `ets_slot_rank` benchmark with `ets-slot-rank-bench`; vary
only direct `dreamvm-ets/traversal-seat-first`. `ordered-slot-rank` is off in
both peers. Require matched normal owning-library artifact profiles and full
feature graphs with no observers, same toolchain/source/assets, immediately
frozen binaries, identical CPUs and environment. No build or execution is
authorized by this contract.

`ets_traversal_seat_inputs.json` fixes twenty rows before data. Shared table
sizes count total base objects, never objects per home. The actual one/four
homes share original VM, PID directory, LiveSet and registry authority.

- Same-key lookups: sizes0/1/8/1024, one/four homes, 65536 aggregate queries.
  Empty queries require `[]`; populated queries validate the complete original
  compound object at key1, not just its key or hash.
- Cycling lookups: sizes8/1024, one/four homes, 65536 aggregate queries covering
  every base key and complete value graph.
- Whole key walks: sizes8/1024, one/four homes, 65536 aggregate object visits.
  Each complete walk uses one `first`, N `next` calls including the terminal
  coordinate, and N complete-value lookups: exactly2N+1 work BIF calls. Counts
  divide by N and the home count; four homes do equal aggregate work.
- Hash lookup controls: size1024, one/four homes, 65536 aggregate queries with
  the same full value checks against the original hash owner.
- Natural mutation churn: size1024, one/four homes, 4096 aggregate cycles.
  A caller's original real PID is its unique temporary key. Each cycle inserts
  a complete compound value, reads it back exactly, reads the full base key1
  value, deletes its own temporary key and verifies absence: five work BIF
  calls. Temporary identities are actual admitted process identities, not
  synthetic numeric keys shared between workers.

Mutation churn does not force a cold buffer. Original mutation search and
publication clear or invalidate the physical cached path while an available
buffer may retain sufficient capacity. The case measures natural mutation and
shared readers/writers, not a fabricated cache miss rate. Semantic owning laws
separately cover insufficient buffers, busy independent borrowers, stale source
generations, preserved updates and invalidated borrowed paths. No allocator
failure was injected, and pointer reuse is not an allocation-count measurement.

Every read validates the full original
`{N,{value,N,[N,N+1],#{key=>N}}}` graph. The shared owner waits until all callers
have finished their work, then verifies the complete sorted base table and
absence of every temporary key before deleting the original table. Actual
normal completions and physical Store (including Closing), shared LiveSet,
kernel and empty-registry conservation use the original runner. Only genuine
Drained results park through the original1ms adapter; all homes continue
ordinary service until global release.

The input uses the runner's existing `DREAM_ETS_SLOT_*` keys. Its predeclared
`reduced_logical_units` is four aggregate queries/cycles for ordinary cases
and N times the home count for key walks, exactly one whole walk per home.
Reduced replays retain every declared table population; no measured row uses
reduced counts. Done and Release also require the original owner-exit, service
and resident-action queues empty while ordinary service continues under the
same deadline. Shared absolute phase budgets are
prep600/work180/teardown600 seconds, with outer TERM1500/KILL5. Preserve first
failures, exact inputs, complete semantic receipts and source bindings. Use
warmup plus seven AA and seven interleaved AB pairs, pinned to CPU2 or CPU2..5.
Report medians, ranges, AA noise and paired signs for instructions, cycles,
CPU and whole-process RSS; allocation and retained-capacity observations must
use these actual normal binaries and remain separate from timing runs.

Whole-command measurements include actual table creation, thread startup,
expectation construction, every full graph check, messaging and retirement,
including the owner's final full-table check. Variable scheduler steps/yields
and parks are observations. Results cannot establish isolated traversal
latency, an application throughput gain, cache hit counts or a memory saving
without the corresponding evidence.
