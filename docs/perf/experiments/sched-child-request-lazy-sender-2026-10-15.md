# Child-request cleanup sender admission

Documentation effect: private implementation and maintainer measurement;
public behavior and API are unchanged. This is an unqualified candidate.

The original drain captures its mpsc sender and shutdown-gate owner before
testing cutoff or dequeuing a request. A busy outer scheduler loop reaches it
every 64th slot; one-shot calls and empty run queues reach it every time.
Cloning this wrapper admits no lifecycle operation and observes no gate state.
The original kernel retains both source owners across the entire drain.

The private candidate keeps one local OnceCell and initializes it immediately
after the first successful dequeue, before matching that request or lending
the scheduler to ChildAdmission. Every existing escaping cleanup clone remains.
Nonempty batches add a lazy-cell check per request; measurement must qualify
that trade. FIFO, cutoff checks, builder acceptance, reply cancellation,
unreleased-drive requeue and sealing remain the original consumers.

The owning normal-library benchmark uses actual SchedulerSet siblings on one
or four pinned worker threads. Each claims and retires its own Store on that
thread. Workers share the real VM registries; their child channels are the
original per-scheduler lanes. Empty and cutoff loops have fixed drain counts.
Cutoff is an actual retained selected off-VM send, rather than a test Boolean.
Positive cases enqueue real child plans: accepted inert Rust children,
abandoned replies, and typed builder failures. Mixed batches verify original
factory order. Actual receipts and runtime receivers remain alive through
observation, then their own cancellation paths run and restore the initial
resident count. Child destructor counts must match accepted children exactly.

Complete-slot empty and committed jit_tailchain.beam controls qualify the
surrounding scheduler. The fixture result is checked, not mocked. Main-phase
slot counts are printed. Four compute workers divide the fixed aggregate input;
they do not establish application throughput. Whole-command counters include VM setup, source and
reply construction, callback-order assertions, child cleanup and destruction;
this is neither isolated clone timing nor application throughput. No memory
or speed claim is inferred from source. Retained state, allocations and RSS
need independent evidence if a measured result raises that question.

Build both peers from the same committed source and ordinary release profile,
with `child-request-bench` alone versus that feature plus
`child-request-lazy-sender`. Reject cfg(test) and optional observers for timing.
Run all input smoke shapes on both frozen binaries before seven A/A and seven
interleaved A/B pairs, pinned to CPU2 or CPUs2–5. Report instructions:u,
cycles:u, wait4 user+system CPU, peak RSS and every digest; retain raw samples,
source/binary/features/profile bindings and host snapshots. The root agent
owns exclusive build, test, formatter and timing leases. No checks or timing
have run in this checkpoint.

Before acceptance, use existing child-spawn semantic tests for builder panic,
name/capacity refusal, startup cancellation, exact ready identity, sealed lanes
and unreleased drive ordering; add only concrete missing coverage. A new
representation or sender lifetime must preserve all required accepted-child
owners. Stop this candidate if ordinary populated/complete controls reveal a
cost that the empty benefit and readability do not justify. A rejection must
retain its exact measured scope; no universal FIFO or native-startup claim.
