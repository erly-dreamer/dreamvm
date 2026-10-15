# Socket exit association component workload

The global `socket-exit-associations` candidate was measured and rejected; its
private implementation and selector are removed. The ordinary baseline workload
remains available for future comparisons. Historical candidate feature lists and
measurement rules below describe the frozen experiment source, not an available
current selector. See [the self-contained rejection](../../rejected/dreamvm-bif-inet.md).

This workload compared the original socket-registry exit scan with that
default-off candidate. It uses the owning inet
registry, real UDP descriptors, real operation queues, and actual
`ProcessTable` publication and retirement for twelve controls. The two four-owner
unrelated-exit controls use real sibling schedulers and their production
registry observer. No row executes loaded BEAM code or measures application
throughput.

`inputs.json` specifies the complete fourteen-row workload. Build the ordinary
consumer benchmark with `cargo bench -p dreamvm-sched --bench socket_exit
--no-run --features socket-exit-consumer-bench`. The consumer feature enables
only the existing owning inet benchmark interface. At the historical frozen
experiment source, the candidate additionally enabled the direct inet feature
`dreamvm-bif-inet/socket-exit-associations`; that feature is unavailable in
current source. Historical comparison preparation required freezing
each executable immediately after building it. Neither peer enables
`test-observability`, which the benchmark rejects at compile time. Bind the
compiler artifacts for both sched and inet libraries with `profile.test =
false`, release optimization and debug/assertion/overflow settings; a test
library is not an eligible peer. The four
`DREAM_SOCKET_EXIT_*` environment variables in each input select one row.
The final `work_digest` must equal that row's `expected_digest`, and all
internal semantic assertions must pass.

Every smoke and timing invocation must inherit an `RLIMIT_NOFILE` soft limit
of exactly 8192, sufficient for all 4096-socket rows. The controller may raise
its own soft limit to 8192 within the host's existing hard limit before
starting either peer; it must preserve that identical inherited setting for
all smokes, A/A and A/B runs and bind both soft and hard limits in provenance.
The executable checks the soft limit before constructing the fixture and
prints both observed limits. Do not shrink a row to accommodate a lower
limit.

## Lifecycle and concurrency

The standalone reference `ProcessTable` supplies actual process state, PID
directory, identity domain, and `LiveSet`. Before the first process is
published, the fixture registers a weak-registry close observer and binds the
real `LiveSet::contains` callback. Retiring a real published process invokes
the observer, which calls `close_owned_by`; receipts count actual callbacks
and descriptors closed. There is no always-live admission substitute.

For four-worker unrelated exits, `SchedulerSet::build` supplies four genuine
sibling schedulers. Their normal construction binds one shared PID directory,
VM domain and LiveSet, and the registry's original close observer and actual
liveness callback. The workload asserts the shared directory/LiveSet allocation.
A qualification-only opaque inet adapter creates the original descriptor slots
in that actual registry; it adds no observer, substitute liveness authority, or
explicit cleanup call during measured exits. Each pinned owner admits an actual
taskless resident and runs the common selected halt/removal/physical-retirement
path. All four owners stay alive while the unchanged socket population is
checked. The original controller then retires on its actual owner, every
original descriptor and retained closed record is checked, and each scheduler
drops on its final worker thread. The whole command includes runtime/scheduler
setup, admission, halt, barriers and teardown; it does not isolate exit latency.

Four-worker I/O retains the original reference-component setup: four actual
sockets and four published requestor PIDs from the one reference table, with
four operation threads sharing its registry and LiveSet. Those operation threads
are not four scheduler homes. The original `io` rows use requestors distinct
from the persistent socket controller. Additional `io-aligned` rows retain one
distinct real published controller per worker and create each original `Slot`
with that PID at birth. Every operation uses its own socket controller; no
owner field is overwritten and no PID is shared between workers. Both shapes
use the same UDP admission, datagram, payload, completion, and final process
retirement checks. This separates owner-map allocation churn from association
locking without removing the cross-owner controls. Every worker signals readiness before an explicit
start message; readiness, start and command waits have thirty-second bounds.

## Work and semantic controls

The unrelated-exit rows retain zero, one, 64, or 4096 sockets. They verify every
published process becomes non-live and no unrelated descriptor closes.
Reference-table rows also count every observer call. Four-scheduler rows use
the existing production observer and check actual final descriptor/closed-record
state without installing a second counting observer. The four-worker rows retain zero or 4096 sockets
and expose shared process-publication and exit-index contention.

The I/O rows admit a real writer, send a sixteen-byte datagram through the
registry's original nonblocking UDP descriptor, receive it on a real loopback
peer, check its worker and round payload, and complete the operation. Every
registration must become cancelled and leave an empty pending queue. The
peer receive has a five-second timeout. The historical candidate priced real admission, liveness
lookup, index locking, completion, and host I/O together; it does not isolate
syscall latency or execute the public BIF return path.

The requestor row retains 64 sockets and retires a real process holding a
current reader. A ready FIFO successor must receive exactly its retained
notification publication, while all descriptors remain open. The controller
row creates and retires one controller and socket per round. It verifies an
actual descriptor closes, both writer registrations cancel, and the queued
follower receives exactly the original socket reference, handle, and `closed`
abort recipe. The registry's existing closed-info retention grows through
these 256 rounds; that existing cost is included in both peers.

The populated row retains two real writer registrations per socket during
unrelated exits. The stale row cancels each current writer but holds its final
registration Arc during the exits. Both verify queues and pending state after
completion. Holding cancelled Arcs deliberately exposes the candidate's
conservative association lifetime. Counts are reported before and after those
Arcs drop. Neither row invents opaque requests or substitutes mock callbacks.

## Measurement contract and limits

Measure whole executable invocations, including fixture construction,
publication, thread startup, host I/O, teardown, validation, and output. Fixed
totals are specified prospectively in `inputs.json`. There is no measured
performance result in this contract. Before decision-bearing timing, freeze
and bind exact source, toolchain, erly source, normal-library profile,
features, executable, scripts, and input hashes, then validate every row for
both peers. Run seven A/A pairs followed by at least seven interleaved A/B
pairs per row with the same CPU placement on a quiet host. Report median and
range for usable `instructions:u`, `cycles:u`, process CPU time, and process
maximum RSS; keep unrelated PMU events separate and check counter scheduling.
The fixed runner's perf counters enclose its Python wait4 wrapper, the workload
process and its worker threads. CPU time is the workload child's total user
plus system CPU across those threads; maximum RSS is that child process's
high-water mark. Do not report the enclosing counter totals as isolated
registry-kernel instructions or cycles.
The orchestrator grants every build and measurement window.

The historical candidate reported actual index PID rows, socket pairs, tickets, and hash
table capacities at admitted, completed, retired, and retained-Arc boundaries.
The maintained baseline reports zero for those absent index fields. Both peers printed `Slot`
and registration type sizes. Capacity counts are not allocated byte counts;
process RSS includes all fixture and runtime allocations. Record ELF size as
an executable cost, not a per-registry memory estimate. The stale and populated
controls must remain in a decision even if negative exits improve.

Historical candidate-only focused crate tests qualified deterministic Closing/admission and
controller-transfer races, reservation and snapshot failure, shared-read and
sendfile admission, and complete cleanup fallback when liveness is unbound.
Those tests were removed with the rejected kernel and did not establish throughput. The four-scheduler rows qualify this
fixed admission/halt/observer component, including shared Store/LiveSet work;
the remaining rows retain reference-owner limits. No row establishes general
scheduler scaling, loaded application gain, isolated callback/exit latency,
or a memory saving. Documentation effect is private qualification
only; no public API or behavior changes.
