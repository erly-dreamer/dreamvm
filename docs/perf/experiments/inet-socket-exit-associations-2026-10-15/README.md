# Socket exit association component workload

This private workload compares the original socket-registry exit scan with the
default-off `socket-exit-associations` candidate. It uses the owning inet
registry, real UDP descriptors, real operation queues, and actual
`ProcessTable` publication and retirement. It does not execute loaded BEAM
code or measure production scheduler or application throughput.

`inputs.json` specifies the complete twelve-row workload. Build the ordinary
library benchmark with `cargo bench -p dreamvm-bif-inet --bench socket_exit
--no-run --features socket-exit-bench` for the baseline and add
`,socket-exit-associations` to the feature argument for the candidate. Freeze
each executable immediately after building it. Neither peer enables
`test-observability`, which the benchmark rejects at compile time. Bind the
compiler artifact for the owning library with `profile.test = false`; a test
binary is not an eligible peer. The four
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

For four-worker unrelated exits, each pinned worker constructs and drops its
own documented reference owner on that same thread. These owners share the
original PID directory, domain, LiveSet, close observer, and socket registry;
the workload asserts the LiveSet allocation is shared. The primary owner stays
alive until all workers join. Four-worker I/O uses four actual sockets and
four published requestors against that shared registry and LiveSet. Every
worker signals readiness after construction and waits for an explicit start
message; readiness and start waits have thirty-second bounds. These are
reference-component siblings, not production scheduler siblings.

## Work and semantic controls

The unrelated-exit rows retain zero, one, 64, or 4096 sockets. They verify every
published process becomes non-live, each observer fires exactly once, and no
unrelated descriptor closes. The four-worker rows retain zero or 4096 sockets
and expose shared process-publication and exit-index contention.

The I/O rows admit a real writer, send a sixteen-byte datagram through the
registry's original nonblocking UDP descriptor, receive it on a real loopback
peer, check its worker and round payload, and complete the operation. Every
registration must become cancelled and leave an empty pending queue. The
peer receive has a five-second timeout. This prices real admission, liveness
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

The candidate reports actual index PID rows, socket pairs, tickets, and hash
table capacities at admitted, completed, retired, and retained-Arc boundaries.
The baseline reports zero for those absent index fields. Both print `Slot`
and registration type sizes. Capacity counts are not allocated byte counts;
process RSS includes all fixture and runtime allocations. Record ELF size as
an executable cost, not a per-registry memory estimate. The stale and populated
controls must remain in a decision even if negative exits improve.

Separate focused crate tests qualify deterministic Closing/admission and
controller-transfer races, reservation and snapshot failure, shared-read and
sendfile admission, and complete cleanup fallback when liveness is unbound.
Those tests do not establish throughput. This component workload cannot
establish production Store scaling, loaded application gain, isolated exit
latency, or a memory saving. Documentation effect is private qualification
only; no public API or behavior changes.
