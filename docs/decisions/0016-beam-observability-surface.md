# 0016: BEAM observability surface

Status: Accepted
Date: 2026-06-12

## Context

A BEAM-compatible VM must support the observability interfaces that standard
BEAM tools use. Trace messages, profile events, and introspection results are
ordinary terms that application code can pattern-match, so their shapes and
delivery behavior are compatibility contracts even though enabling
instrumentation is additive.

The relevant tools include `dbg`, `recon`, `observer_backend`, `etop`, the OTP
profilers, `seq_trace`, and applications built on `system_monitor`. They share
a relatively small set of runtime primitives: tracing and match
specifications, process introspection, sequential trace tokens, monitor and
profile events, and runtime statistics.

## Decision

DREAM implements the standard BEAM observability surface and verifies
BEAM-visible terms against the OTP version pinned in `mise.toml`, following
ADR 0008.

The committed surface includes:

- `erlang:trace`, trace sessions, trace patterns, trace information, timestamp
  variants, process and scheduler events, and tracer destinations;
- the trace match-spec dialect, including return, exception, caller, process
  dump, message, silent, and trace-flag actions;
- the monitor options DREAM can observe at its scheduling, GC, mailbox, port,
  and distribution boundaries;
- sequential trace token propagation across local and distributed messages;
- owner-routed `process_info` snapshots and the related live-frame scans used
  by code purge;
- per-VM runtime statistics and per-scheduler values where the runtime has the
  corresponding scheduler state;
- the linked-in IP trace driver used by `dbg:trace_port(ip, ...)`; and
- execution of the standard OTP `sys` and profiler modules on these surfaces.

Trace match specifications reuse the evaluator shared with ETS. DREAM does
not maintain a second expression engine for tracing.

Live execution state remains owned by a scheduler. Cross-process
introspection routes a typed request to the target's owner, which snapshots
the process and replies without sharing `ProcessImpl` across scheduler
threads. Process-code scans use the same transport with a frame-scan operation
and fan-out/collect coordination for purge. The full protocol is described in
[`observability-o4-introspection.md`](../design/observability/observability-o4-introspection.md).

Container-independent trace flags, registries, match specifications,
timestamps, and message builders live in the layer-5 `dreamvm-trace` crate.
Per-VM registries, BIF dispatch, and event delivery remain in the VM-aware
layers above it.

## Runtime-model boundaries

Some OTP observability features describe C BEAM internals that DREAM does not
have:

- `runnable_ports` and the related `exclusive` profile modifier describe
  ports scheduled on BEAM run queues. DREAM ports are host-driven tasks.
- `lcnt` and `system_info(lock_counters)` describe OTP lock classes. DREAM's
  scheduler topology has no compatible lock inventory.
- `cpu_timestamp` requires a compatible process CPU timestamp source, which
  DREAM does not claim.
- DTrace, SystemTap, and USDT probes are optional C-runtime instrumentation,
  not dependencies of the standard BEAM tools covered by this decision.

The wx Observer frontend is not bundled. The standard node-side
`observer_backend` surface remains part of the contract and can serve remote
or independently composed frontends.

DREAM-specific OpenTelemetry or structured-tracing APIs are separate,
additive operator interfaces. They do not replace the BEAM surface. Crashdump
text generation is likewise maintained as a separate operator concern.

## Consequences

- Trace, monitor, profile, and sequential-trace message shapes require
  differential coverage. Tests normalize volatile timestamps, pids, and
  references while preserving tuple arity, ordering, and stable values.
- `dbg`, `recon`, `observer_backend`, `etop`, and the OTP profilers attach
  through the same interfaces they use on C BEAM.
- Process introspection and purge preserve scheduler ownership instead of
  introducing shared interpreter state or stop-the-world scans.
- The shared trace crate stays below all consumers and contains no per-VM
  container or I/O ownership.
- Runtime-model differences are reported directly. DREAM does not synthesize
  port scheduling, lock, or thread states that do not exist.

## Clarifications

The wx exclusion is not a permanent frontend restriction. Native wx bindings
remain contingent on a consumer and integration design; remote and custom
frontends can use the standard backend today.

The OTP profiler modules do not need a DREAM-specific collector BIF crate.
They drive the ordinary trace, statistics, and code-coverage interfaces. The
similarly named erly crates parse profiler output rather than collecting it,
so the empty `dreamvm-bif-runtime-tools` placeholder was retired.

Per-scheduler statistics and cross-scheduler `system_profile` delivery use the
configured multi-scheduler runtime. The profiler and observed process do not
need to reside on the same scheduler.

## Amendments

**In-line port signals report runnable-port edges (added 2026-11-21).**

The `runnable_ports` boundary above predates linked-in drivers on DREAM's port
host. A process now runs a signal on such a port in line, under the port's
lock, as OTP's `try_imm_drv_call` does: a command, control, call, info
request, connect, close, exit, new link, unlink, monitor, or demonitor. These
report `{profile, Port, active, 0, Ts}` and `inactive` as OTP does, and under
`exclusive` with `runnable_procs` they put the caller's `inactive` and
`active` around them. The boundary now covers only port work the host runs
on its own, such as output from a spawned program or a queued write. That
work has no run-queue transition, so it reports no edge.

## References

- [BEAM observability](../design/observability/beam-observability-surface.md)
- [Process introspection](../design/observability/observability-o4-introspection.md)
- [Profiler guide](../reference/operations/profiling.md)
- [BEAM compatibility](../stewardship/beam-compatibility.md)
- [Scope and completeness](../stewardship/scope-and-completeness.md)
- ADR 0005 for crate scope documents
- ADR 0008 for differential testing
- ADR 0014 for multi-scheduler ownership

The matching OTP implementation is primarily in
`erts/emulator/beam/erl_bif_trace.c`, `erl_trace.c`, `erl_db_util.c`, and
`erl_bif_info.c`, plus `lib/kernel/src/trace.erl` and `seq_trace.erl`.
