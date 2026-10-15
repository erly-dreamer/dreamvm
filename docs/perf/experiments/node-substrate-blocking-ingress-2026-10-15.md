# Owning bounded-ingress component

Build the private ordinary executable with:

```sh
cargo build --release -p dreamvm-node-substrate --bin blocking_ingress_consumer --features blocking-ingress-bench
```

The ordinary library uses the selected parked implementation. The historical
`blocking-ingress-parking` comparator has been removed; this executable remains
usable for fixed-work qualification. On initial Full it
checks the original gate, yields once and retries raw capacity once; a second
Full enters the original retained-future adapter. Its first future poll can
still find capacity without actually parking. A normal executable
keeps the package's scheduler/observer test dependencies out of the product
library graph. Actual Cargo artifacts must prove normal release `test=false`,
opt-level 3, debug 0, assertions/overflow checks off and no optional observers.
[Fixed inputs](node-substrate-blocking-ingress-inputs-2026-10-15.json) contain
twelve rows. This is an owning bounded-ingress component, not a VM or public
SDK throughput benchmark. The seven public blocking-context guard laws are
separate functional evidence.

The component transports actual `HostOp::OffVmSendSource` values through the
original bounded sender and gate. Each operation owns a typed encoding source
and exact VM-qualified PID metadata. Its encoder must never run in this
component. The real selected consumer would encode it later; this workload
checks ingress ownership, not that downstream VM operation. Every accepted or
recovered operation has its exact unique identity checked and every original
source is retired once. Ordinary threaded rows check each producer's FIFO;
interproducer arrival order is intentionally unconstrained.

Fast controls perform a fixed 65536 operations. One-producer blocking/async/try controls
send and consume each operation. Populated one-producer work retains a 32-value
prefix in a capacity-64 lane. Four producers divide the same fixed total;
the uncontended row reserves enough real channel capacity for the entire
batch, while populated work has a concurrent consumer and actual variable
capacity contention. No fixed poll/park count is claimed. The async fast
control uses one current-thread Tokio runtime; other controls use real OS
threads with the command's inherited CPU affinity.

Pressure rows prefill a capacity-one lane and start one or four actual blocking
producers, each retaining one original operation. After the readiness barrier,
the consumer holds that lane for the declared 200 ms, independent of host
speed. Completion must remain absent while held. Capacity release consumes
all original operations; physical close drops the receiver and recovers each
producer's original source; gate-only close keeps the physical receiver open
and retains its original queued operation until every producer returns.
Per-call start/end and post-release intervals are reported, with starts before
release and completions afterward. Release time names the consumer's action
start, not an instrumented semaphore transition. Thread startup/scheduling and
actual hold overshoot are included; this does not establish the exact instant
each thread first polls capacity.

Whole-command CPU, instructions, cycles and peak RSS include source creation,
thread/runtime construction, barriers, validation and destruction. Wait and
post-release intervals are additional latency receipts. Library code has no
test hooks, hot-path observers or second HostOp queue in these builds. The private
consumer reports actual gate handle/backing and sender sizes. The selected implementation
has a notification in its gate backing and one source-proven Arc/waker allocation on each
entered reservation-adapter path; initial or retried Ready allocates no waker.
These source facts are not an allocation-count measurement. Any allocation
profiling requires a separate matched run and an approved existing profiler;
no counting allocator or algorithmic unsafe is introduced.

Historical comparisons froze matched ordinary binaries before A/A and
seven interleaved A/B pairs under an exclusive quiet-host lease.
Report pressure CPU and completion latency alongside all steady controls,
fixed footprint and observed allocation costs. Faster waiting alone cannot
justify an adverse common steady-state cost without a concrete tradeoff.
