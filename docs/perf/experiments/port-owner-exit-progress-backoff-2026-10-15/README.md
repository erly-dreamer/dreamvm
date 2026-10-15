# Linked-Port owner-exit progress backoff

The selected policy resets the existing owner-exit attempt when the original
endpoint cursor actually advances. Three writes after settled receipts or
proven-retired endpoints replace the prior cumulative delay. An unsettled
receipt or refused admission at the same original head retains exponential
backoff. No source, receipt, Home FIFO or wake authority is replaced.

The existing `classic_accept_poll` normal-library consumer supplies the actual
work. For current-source replay, enable only `classic-accept-poll-bench`:
progress reset is ordinary code. The frozen historical comparison used that
feature alone for baseline and also enabled the now-removed private
`port-exit-progress-backoff` feature for candidate. The historical peers both used the original ungated accept scans. Current
replay uses the ordinary selected zero-accept gate in both input feature lists. Both owning
scheduler and Port libraries must have `profile.test=false`, opt3, debug0,
assertions and overflow checks off, with no optional observers. Freeze each
linked ELF immediately after building and bind exact source/assets, erly,
toolchain, profiles, features, scripts, build/config/runtime environments and
FD limits. The separate fourteen-row scan-gate inputs remain unchanged.

The eight fixed rows in `inputs.json` retain 0/1/8/16 UDP descriptors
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

## Selected measurements

Both frozen peers used the same source, toolchain, ordinary owning scheduler
and Port library profiles and input assets; only the historical progress-reset
feature differed. The primary quiet campaign retained 240 records (warmup,
seven A/A and seven interleaved A/B pairs for each row). All 720 usable
instruction, cycle and perf-clock counters were 100% scheduled. Child CPU is
wait4 user plus system time; PMUs include the wait4 wrapper and workload.
Stop latency is measured inside each original owner from stop publication to
its normal interpreter result. It excludes later destruction and is distinct
from whole-command wall time.

A separate quiet supplement ran the same frozen ELFs, eight inputs, affinity,
sanitized environment and FD limits directly through taskset, with the same
warmup/A/A/A-B repetition counts. Its 240 records measure wall time around
subprocess launch, captured output and wait; it does not rerun PMUs or measure
child CPU. All records in both campaigns passed the original semantic checks.

Medians below are baseline to selected candidate. CPU and wall are milliseconds;
I/C columns are percentage changes. Stop is the median per-command maximum
across the actual homes, also in milliseconds.

| Total Ports / homes | Child CPU | CPU change | I change | C change | Whole wall | Max stop |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 / 1 | 8.559 → 8.601 | +0.491% | +0.009% | −0.324% | 8.418 → 8.637 | 0.168 → 0.164 |
| 1 / 1 | 9.240 → 9.020 | −2.381% | −0.006% | −0.794% | 11.167 → 11.061 | 3.418 → 3.460 |
| 8 / 1 | 15.443 → 10.032 | −35.039% | −0.927% | −5.404% | 531.245 → 34.441 | 515.621 → 24.255 |
| 16 / 1 | 77.806 → 12.215 | −84.301% | −13.475% | −50.653% | 8216.711 → 63.747 | 8203.980 → 49.051 |
| 0 / 4 | 10.989 → 10.714 | −2.503% | +0.009% | −0.074% | 9.822 → 9.745 | 0.181 → 0.184 |
| 1 / 4 | 10.697 → 11.042 | +3.225% | −0.023% | +0.964% | 12.690 → 13.034 | 3.416 → 3.402 |
| 8 / 4 | 12.358 → 12.155 | −1.643% | +0.001% | +0.0004% | 18.326 → 15.812 | 8.237 → 5.875 |
| 16 / 4 | 15.199 → 13.358 | −12.113% | −0.048% | +0.932% | 46.050 → 23.631 | 34.973 → 12.851 |

CPU ranges are disjoint with all seven pairs better for 8/1, 16/1 and 16/4;
their A/A CPU median changes were −4.121%, +0.450% and +1.285%. Whole wall
ranges are also disjoint for these rows (−93.517%, −99.224% and −48.684%).
Other CPU and wall ranges overlap, including the adverse 1/4 control; its
CPU A/A change was +1.559%, and wall A/A was −13.195%. The 0/1 wall increase
of about 2.6% also overlaps, against A/A +5.602%.

The accepted trade is 16/4 cycles: 91.283 → 92.134 million, +0.932%, with all
seven pairs adverse but overlapping ranges (90.147–92.107 versus
91.794–92.712 million). That row improves child CPU, wall and each owner's
stop latency; owner medians 34.055/34.973/34.973/33.911 become
12.851/12.793/12.792/12.709 ms. The 8/1 cycle ranges narrowly overlap despite
all seven pairs improving. All RSS ranges overlap. This selection makes no
application-throughput, memory-saving or scheduler-scaling claim.

The immutable external primary packet is
`/home/dhedlund/dream-slot-3-disk/perf/port-owner-exit-progress-backoff-2026-10-15/`;
the independent wall packet is its sibling
`port-owner-exit-progress-wall-supplement-2026-10-15/`. Their bindings retain
actual source, build/runtime environments, inputs and helpers. The frozen
baseline ELF SHA256 is
`70f29782e7092be0e7180f514bcdd2a2970eaa2df8358a2dc74fd101bf853d8d`
(57,499,768 bytes); candidate is
`4efb317e7d05cdc3442765e574596b38ab847d9ea869ef6e68c8e048f5b26ff8`
(57,480,296 bytes). ELFs remain external. Existing failed 4096-Port evidence
is preserved separately and does not contribute a successful comparison row.
