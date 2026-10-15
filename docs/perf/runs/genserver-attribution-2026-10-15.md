# Gen_server retained-work attribution, 2026-10-15

The frozen product from the [integration basket screen](caller-native-basket-screen-2026-10-15.md)
spends sampled CPU across interpreter dispatch, shared publication lookups,
trace-retirement checks and term operations on the retained gen_server input.
Investigate avoidable work at those actual consumers before adding another
numeric fast path. This profile does not measure an improvement or refresh
the current tip.

The [capture identity and raw artifact hashes](genserver-attribution-2026-10-15.json)
preserve the exact ordinary release executable, fixture identity and command.
The basket screen records 21.42 seconds of scheduled task-clock on
`ping_pong_bench:run(300000)`, compared with 2.93 for the reconstructed historical
default. That earlier single-round screen lacks A/A noise qualification.

## Quiet diagnostic capture

All workers acknowledge a CPU pause; the integrator confirms no Cargo, rustc
or nextest processes remain and pins the original command to CPU 2. The
governor reads powersave before and after. Sample user-mode cycles at 199 Hz
with a 16 KiB DWARF call graph. The command exits successfully with exactly
`300000`, retaining the complete input and result. Perf records 4,313 samples
and reports no lost samples. Workers resume immediately afterward.

| Named self symbol | Sample share |
| --- | ---: |
| Interpreter dispatch_instr | 5.03% |
| Interpreter run_slot | 3.18% |
| ArcSwap LocalNode::with | 2.99% |
| Trace-session retirement drain | 2.92% |
| ProcessPublication::generation_key | 2.85% |
| Task lexical semantic workspace | 1.32% |
| ResidentStore::observe | 1.22% |
| Allocation index admission | 1.17% |
| VM clock observation | 1.14% |
| Term classification | 1.14% |

These are self samples, not inclusive operation costs or instruction shares.
Several allocator and libc sites also appear; unresolved libc names and
inlining limit attribution. Do not combine the table into an additive claim
about mailbox, locking, allocation or same-pid handoff cost.

## Next source question

The trace drain and publication implementations are unchanged between this
frozen source and the integration source inspected for this report. The
scheduler invokes the bounded trace-session retirement drain at an ordinary
slot boundary. Its empty pop currently acquires the finalizer queue mutex.
Evaluate whether the existing enqueue and drain owners can avoid that empty
lock while preserving reservation, final-owner cleanup, wakeup races and the
bounded batch. The profile motivates a matched experiment; it does not prove
that the mutex accounts for the symbol's whole share.

Publication lookup has independent generation and ingress obligations. Its
sample share grants no permission to cache a process generation across a
lifetime or weaken close and arrival checks. Broader native request/reply
execution and every original recovery row remain unfinished.
