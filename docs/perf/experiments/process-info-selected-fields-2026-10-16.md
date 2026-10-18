# Requested process-info collections

This contract records the fixed comparison that selected the canonical
requested-collection snapshot implementation. The comparison selector has been
removed; current callers use the selected snapshot path directly. Results below
refer to the frozen comparison source and do not qualify later source changes.

The canonical snapshot path captures only the owned collections requested
by an already parsed process-info request. The five stack-local fields are links,
outgoing monitors (including Port monitors), incoming monitors, suspending
relationships and saved calls. Full-snapshot callers use the same constructor
with all five fields enabled. Scalar observation, request-position status, heap
and execution snapshots, pins, signal barrier, reply construction and retry
remain with their existing owners. No selection is retained in a Process or
snapshot. The frozen comparison's selected arm is now the production path; its
unselected arm and selector were removed after the decision.

`process_info_snapshot` is a harness-free owning Sched bench enabled by
`process-info-snapshot-bench`. The recorded A/B comparison added
`process-info-selected-fields` to the candidate arm; that selector is not part
of the current implementation. The hidden bench entry rejects test or optional
observer libraries. Build
and freeze both artifacts with normal opt3/debug0/assertions-off/overflow-off
owning libraries (`test=false`), no observers anywhere, the same toolchain,
features except that one policy, profiles, dependency graph, source, fixtures,
local build configuration and environment. Cargo may truthfully label the
bench driver `test=true`. Bind actual ELF and helper/tool hashes before any
work; no old artifact can stand in for a new fixture/source revision.

The separate input file fixes twelve rows before data:

| Query | Population per target | Aggregate queries | Homes |
| --- | --- | --- | --- |
| status | 0 / 64 / 4096 | 4096 each | 1 |
| message_queue_len | 0 / 64 / 4096 | 4096 each | 1 |
| all collections | 0 / 4096 | 64 each | 1 |
| default list | 0 / 4096 | 64 each | 1 |
| dictionary key | 4096 | 4096 | 1 |
| status | 4096 | 4096 | 4 |

Every reduced semantic smoke uses four aggregate queries, retaining the full
original population. Four homes do 1024 full queries each against four targets
in the **same VM**, with 4096 peers per target (16384 peers in aggregate).
Caller home h queries target home (h+1) modulo four. Every final worker uses the
production 16MiB interpreter stack and one explicitly pinned CPU from CPU2–5;
one-home rows use CPU2. All siblings come from actual `SchedulerSet::build`,
retain their original home, and keep running ordinary service after local
completion until global release. No independent VM, observer-only constructor,
replica ProcessTable, fabricated Task, forced rare state or forced status is
used. A genuinely `Drained` result uses the existing `park_for_io_public(1)` idle
adapter, with the same fixed 1ms cap in both peers. Busy slots and other results
continue ordinary service. Bare worker threads can sleep in that original
adapter; controller commands are noticed within the idle cap. Variable service,
other-run-result and drained-park counts are reported, not called fixed poll
work or scheduler scaling.

The driver activates the real erlang, erts_internal, lists and
`process_info_selected_transport` modules and uses ordinary direct MFA
admission. The fixture creates each peer with real spawn/link/monitor calls.
Each peer monitors its target and acknowledges admission; the target monitors
and links each peer, then suspends it. The target owns the original monitor
refs throughout; none are projected to ETF and re-admitted as a capability.
It installs a complete dictionary graph and uses actual save-calls plus
exported marker calls to fill the bounded history.

The first ready message announces original identities **before** enabling and
filling history. It does not prove completed preparation. The driver withholds
GO until the original target is actually Waiting and its original immutable
owner observation proves all links, outgoing/incoming monitors, active suspend
holds and exact N marker history. After the final marker, only local tail
recursion and unmatched receive parking remain; no subsequent send, arithmetic
BIF or matched receive contaminates the expected history. Pinned OTP compiler
and differential execution must prove that compiled behavior before this
fixture qualifies. The separately recorded send/receive/timeout saved-call gap
is not accepted as the oracle for these rows.

A real BEAM query loop invokes `erlang:process_info/1,2` and inspects every
answer. Relationship list order is normalized where BEAM leaves it unspecified;
all PIDs, kinds, counts and active/pending suspend values must match. Requested
key order, duplicate list keys and saved-call history order remain exact.
The all-collection list includes process monitors, incoming monitors, links,
suspending, last_calls, status and message_queue_len. Timed sources have no
Port monitor; the shared process/Port selection gate needs separate actual
Process and Port semantic laws. Dictionary lookup returns the entire original
`{graph,[1,2,3,4,5,6,7,8]}`. The default request has seventeen supported keys;
this unregistered target returns sixteen because absent registered_name is
omitted. All returned GC properties and the complete four-key max-heap map are
inspected, while physical nonnegative counters may vary through collection.
Rust additionally inspects original PID/peer/count receipts and converts the
complete last output; the digest alone proves no graph or identity property.

After query completion a real observer returns a small work receipt. Each
caller retains its last result until the controller releases finish. The target
then resumes peers, whose stop protocol demonitor their original target refs.
It requires every exact outgoing monitor DOWN with normal reason before its
stop acknowledgement and own normal return. Every original observer, caller,
target and peer must produce one exact normal completion. The summed terminal
count is homes times (population+4). Final shared LiveSet, kernel membership and
a complete physical Store visit on every home must all show absence, including
retained closing bodies. Tasks, pending introspection requests, traps and their
roots cannot be accepted as cleanup merely because a live PID lookup vanished.

Prepare, work and teardown use one shared absolute deadline per phase: 600,
180 and 600 seconds respectively, with no per-loop reset. Every invocation,
including smokes, warmups and AA/AB samples, also needs the same whole-command
TERM1500/KILL5 bound and frozen CPU/RSS helpers. A child or phase failure aborts
qualification and preserves its exact packet; sibling channels disconnect on
controller failure instead of leaving scoped workers blocked forever.

Whole-command CPU/RSS includes activation, OS threads, real peer construction,
relationship handshakes, suspension/history, read-only population checks,
retained observation PID sets, query/result validation, normal drain and
teardown. Watching acknowledgements currently use member/delete over a shrinking
list, so setup itself is quadratic. Required complete root inventories can also
remain proportional to live roots on each query. This policy therefore claims
neither constant-time process_info nor an isolated snapshot cost. Compare scalar
and fully requested controls with seven AA and seven interleaved AB pairs,
CPU/instructions/cycles, RSS and ELF; retain setup and threaded uncertainty.
No application throughput or memory saving follows from a component result.
Documentation effect: private implementation and maintained owning workload;
public process-info behavior is unchanged.
