# Stress and soak runs

DREAM has three manual soak rigs for failures that short test runs rarely
expose: scheduler wedges, process leaks, message loss, distribution churn, and
GC corruption. They complement `just preflight`; they are not part of it.

The rigs use committed BEAM fixtures and the `mise.toml`-pinned Erlang runtime
as an oracle. Each script builds a release `dreamvm` binary unless `DREAM_BIN`
points to one already built.

## Before a run

- Use Linux. Memory sampling reads `/proc`.
- Run `mise install` so the pinned Erlang runtime and OTP libraries are
  available.
- Leave enough disk space for a release build and enough memory for the chosen
  workload.
- The commands may be run from any directory; the scripts resolve the
  repository and fixtures from their own location.

The distribution and GC rigs accept `OTP_ROOT` when the pinned Erlang install
is somewhere other than the default mise directory.

## Available rigs

### VM core churn

```bash
SCALE=quick scripts/soak.sh
SCALE=full scripts/soak.sh
```

This runs spawn-monitor churn, mailbox floods, ETS mutation, allocation and GC
pressure, closure traffic, and a process ring. Deterministic results are
compared with OTP. The script also samples peak RSS and runs an increasing-size
spawn ladder as a coarse leak check.

Use `quick` as a smoke test and `full` for a release-readiness run.

### Distribution churn

```bash
ROUNDS=10 scripts/soak-dist.sh
scripts/soak-dist.sh              # 40 rounds by default
ROUNDS=80 scripts/soak-dist.sh    # a deeper run
```

This starts two DREAM daemons and an embedded EPMD, then repeatedly connects a
short-lived node and exercises cluster commands. It checks that both daemons
survive, remain reachable, and stay within the configured RSS growth ceiling.

Useful overrides are `COOKIE`, `BOOT_WAIT`, and `LEAK_FACTOR`. The script
cleans up its daemons and temporary directory when it exits.

This rig currently treats registry convergence as diagnostic output rather
than a pass condition. The acceptance suite owns the stricter convergence
assertion.

### GC under callback-heavy folds

```bash
scripts/soak-gc-dialyzer.sh
ROUNDS=200 scripts/soak-gc-dialyzer.sh
LADDER="500 1000 2000 4000" scripts/soak-gc-dialyzer.sh
```

This repeatedly folds ETS data through cross-module callbacks while carrying a
growing `dict` accumulator. It compares every result with OTP and sweeps larger
inputs to force GC at different call boundaries. The default ladder stops at
2,000 rows because larger rungs consume substantial memory.

## Reading the result

The scripts print their measurements, reproducer parameters, and final verdict
to the terminal.

`RUN_TIMEOUT` bounds each individual VM invocation in the core and GC rigs. It
defaults to 300 seconds. Increase it for deliberately large workloads; do not
disable it on an unattended run, because a scheduler wedge is one of the
failures these rigs are meant to catch.

- Exit `0` means the run completed cleanly, or that a script printed `SKIP`
  because an optional prerequisite was unavailable. A skip is not evidence of
  a passing soak.
- Exit `1` means setup failed.
- Exit `2` means the workload exposed a mismatch, crash, wedge, or leak signal.

RSS checks are deliberately simple heuristics. A clean result means no leak was
visible at that scale; it is not a proof that the runtime cannot leak. Preserve
output from an important run explicitly, for example:

```bash
set -o pipefail
SCALE=full scripts/soak.sh 2>&1 | tee soak-core.log
```

The repository does not create a structured result bundle or retain soak logs
automatically.

## What is still missing

DREAM does not yet have the old proposed one-hour, multi-hour, or 24-hour
Phoenix soak harness. `scripts/perf-phoenix-liveview-load.sh` is a bounded load
comparison, not a substitute for a sustained soak.

A complete application soak still needs a mixed HTTP and WebSocket workload,
Presence and PubSub churn, rolling code reload, structured resource sampling,
and a report that can compare DREAM with OTP over time. It should become a
scheduled release gate only after the workload and cleanup behavior are
reliable on a dedicated host.
