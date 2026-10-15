# Linked-Port owner-exit progress backoff

This private comparison prices one retry-policy decision: reset the existing
owner-exit attempt when the original endpoint cursor actually advances. The
direct default-off scheduler feature `port-exit-progress-backoff` changes only
three writes after settled receipts or proven-retired endpoints. An unsettled
receipt or refused admission at the same original head retains exponential
backoff. No source, receipt, Home FIFO or wake authority is replaced.

The existing `classic_accept_poll` normal-library consumer supplies the actual
work. Baseline enables only `classic-accept-poll-bench`; candidate also enables
`port-exit-progress-backoff`. The independent Port
`classic-accept-zero-gate` decision stays **off in both peers**. Both owning
scheduler and Port libraries must have `profile.test=false`, opt3, debug0,
assertions and overflow checks off, with no optional observers. Freeze each
linked ELF immediately after building and bind exact source/assets, erly,
toolchain, profiles, features, scripts, build/config/runtime environments and
FD limits. The separate fourteen-row scan-gate inputs remain unchanged.

The eight prospective rows in `inputs.json` retain 0/1/8/16 UDP descriptors
**globally**, distributed across one or four genuine shared-VM SchedulerSet
homes. Four homes with sixteen sockets means four sockets per home. Every row
executes exactly thirty-two ordinary target `run_one` polls globally, evenly
split across its homes. Each home then sends `stop` to its actual committed
BEAM receive controller while all its original descriptors remain installed.
Normal controller exit must close them through their original Port-home
requests and receipts and physically retire the controller. Original LiveSet,
PID-directory, exact Port ownership/home, global population and final empty
table/resident checks remain those of the maintained consumer. No early
explicit descriptor close substitutes for owner-exit cleanup.

Real initial-park, accept-readiness and result waits call the scheduler's public
I/O park helper on `Drained`, capped by its actual nearest timer and a ten-ms
fallback. Fixed target polls remain unparked. The sixty-second phase bounds are
unchanged. The primary CPU is 2, or the four homes use CPUs 2/3/4/5. The one
Tokio driver inherits CPU2 and shares it with the primary. FD soft limit is
8192 with the same retained hard limit in both peers. Sixteen sockets is a
fixed bounded control, not a count chosen by timing calibration. The old
4096-socket failure packet retains its original source and is not overwritten
or presented as a completed comparison.

Each final worker takes two `Instant` observations around its actual stop
publication and normal interpreter result, then returns its scalar elapsed
nanoseconds through the existing JoinHandle. One
`controller_stop_to_normal_exit_ns owner=N elapsed_ns=T` line is required per
original home after joining. Report per-home observations and each command's
maximum separately from whole-command wall latency. The normal result and
physical cleanup checks still run; final scheduler destruction remains on the
same worker thread. This observation is component completion latency, not an
application-latency or scheduler-scaling claim.

Before timing, validate all eight rows in both frozen peers. Root grants a
separate quiet window for seven A/A and seven interleaved A/B pairs plus warmup.
Retain usable instructions, cycles, child user+system CPU, whole-command wall,
stop-to-normal-exit observations, max RSS and actual ELF/type sizes. Perf encloses
the wait4 wrapper, workload and worker threads; CPU and max RSS describe the
child command. Construction, polls, original shutdown, checks and teardown are
included. No metric is an isolated callback cost. Zero/one-socket controls price
the additional stores; populated controls price actual receipt progress. Keep
all eight rows in the decision and do not infer application throughput, memory
savings or a one/four-home speedup ratio.

The real fixture regression uses an actual frozen VM clock and original Home
receipts. The same-head reservation-refusal law observes two genuine injected
failures and requires retained exponential delay, original Port/resident
conservation and eventual normal physical retirement. These laws do not replace
normal-release measurements. Documentation effect is private qualification;
no public API or BEAM result changes.
