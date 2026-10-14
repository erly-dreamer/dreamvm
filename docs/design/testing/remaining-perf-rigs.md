# Performance rigs and bounded execution

Status: Current measurement guidance. The distribution and application rigs
are implemented; this page retains their roles and execution bounds. Their
original build checklist and workload-class gates are historical.

## 1. Distribution-throughput rig

scripts/perf-dist-throughput.sh compares the DREAM dist_storm driver and a pinned
OTP driver against the same OTP responder. Small and large round trips exercise
encoding, decoding, routing, and network cost; the large payload can exercise
fragmentation. Separate formation probes exercise listener and handshake startup.
This is not automatically evidence for DREAM as an OTP-service responder.

Read the script's current inputs and topology before running. Its byte-size
reply validates fixed work. In-process round-trip timing excludes boot; report
that distinctly from whole-command CPU and cold cluster formation.
crates/dreamvm-etf/benches/dist_codec.rs provides the local codec floor.

Use the same peer, payload, counts, scheduler settings, and wire options for
comparators. Keep a full-size fragmentation row when qualifying that path.
Missing responder service or failed output is a capability/correctness result,
not a throughput number.

## 2. Phoenix and application load

scripts/perf-phoenix-liveview-load.sh measures isolated application modes such
as pingpong, fanout, and presence. scripts/perf-app-latency.sh drives the mixed
basket and retains its existing aggregate report. The real Phoenix application,
WebSocket load client, runtime assembly, TLS configuration, and scheduler count
are part of the measurement identity.

Measure the live serving VMs, not a new idle VM, when collecting attribution.
Keep latency percentiles, request errors, throughput, and resource pressure.
The aggregate is useful context; it cannot hide a failed individual workload or
close recovery of that workload's original metric.

The scripts retain historical 1.5x reporting conventions. The
[current performance plan](../../plans/otp-performance-gap-closure.md) requires
historical DREAM recovery and separate pinned-OTP comparison, not that old
release bar. Native callback and application assembly limitations remain real
until their selected runtime consumers are restored. An unavailable workload
stays unmeasured rather than gaining a successful performance classification.

## 3. Pick a useful run

Start with bounded focused counts while investigating a mechanism. Use existing
real fixture/output controls and the smallest relevant metric. Restore authored
inputs for a retained baseline or release claim. Run expensive application and
multi-node campaigns after changes make that broader measurement informative.

These scripts measure performance and do not belong in the ordinary unit-test
loop. Existing focused in-process benches answer component questions. Final
shipping evidence still includes the maintained original workload basket and
its startup, memory, scaling, and application rows.

## 4. Resource guards and teardown

Multi-process and application runs need bounded counts, child/process-tree
lifetimes, and memory appropriate to the host. Use the scripts' existing
systemd scope bounds where available; their documented address-space and timeout
fallback applies elsewhere. Keep working files on disk, not RAM-backed /tmp.

Every wait and operation has a deadline, and an outer bound reaps a stuck child
or descendant. Preserve kill-on-drop/exit teardown for the daemon, peer, EPMD,
and load client. A resource cap protects the host; it does not make a saturated
host suitable for comparative latency measurements.

A missing prerequisite or cap-triggered run is explicitly skipped, bounded, or
failed. It provides no performance result. Script exit status alone is not a
qualification verdict. Record partial output and the stopped leg so the next
investigation starts with a concrete reason.

## 5. Evidence and remaining work

Record exact executables, source/toolchain, commands, topology, counts, correct
outputs, timing scope, resources, and raw observations. The
[performance index](../../perf/README.md) routes the maintained scripts and
[status](../../perf/status.md) separates historical and current claims.

Cross-node application load, browser rendering, large-payload fanout, and other
unqualified scenarios remain in the
[backlog](../../process/backlog.md#measured-lanes). They need real consumers;
completion of the original rig implementation did not complete those scenarios.
