# Performance

DREAM aims for C BEAM parity or better on representative workloads. Where the
best safe-Rust implementation remains slower, record the gap and its measured
cause rather than redefining success around it. ADR 0023 owns that standing
direction; [performance status](../perf/status.md) records the latest maintained
baseline.

Performance never permits observable BEAM incompatibility. A faster result with
different ordering, exceptions, reduction behaviour, or protocol output is a
correctness regression.

## Make comparable measurements

Compare DREAM with the `mise.toml`-pinned OTP on the same host, input, scheduler
configuration, and build class. Record the command and relevant settings
for another developer to reproduce the result, without copying a host inventory.

Choose metrics for the question:

- instructions and cycles help attribute CPU work;
- latency distributions reveal pauses and tail behaviour;
- throughput under matched load shows capacity;
- allocation and resident memory show representation cost;
- startup measurements separate VM construction from OTP application boot; and
- scaling curves show contention and scheduler effectiveness.

Wall time alone is noisy. Use repeated, interleaved measurements on a quiet host
for decisions that depend on a small difference. Do not subtract a convenient
boot estimate from an unrelated run or compare different workload variants.

## Freeze the measured source

This rule applies prospectively to decision-bearing runs opened after ADR
0051. Earlier accepted records remain historical inputs under their stated
limitations. They are not precedent for another external internal-authority
experiment and gain no new production claim.

Commit the source, scripts, locks, and input definitions on a coherent branch
revision before the first
decision-bearing run. A source change ends that measurement boundary. Rebuild
and rerun affected rows from a new revision rather than mixing results across
two implementations.

Record the measured source, replay command, relevant features and toolchain in
a concise Markdown summary after measurement. Keep useful raw output in a
working directory outside the repository. Committing an experiment branch first
does not make that experiment a production path.

An external harness must explain why its question is inherently external and
bind its repository inputs exactly. Otherwise keep the private harness beside
the owning crate so it exercises the real types, invariants, features, and
failure paths. The controlling source and replay commands remain in the
repository.

## Keep durable findings compact

Do not commit session captures: raw or compressed JSON/JSONL measurement dumps,
logs, profiles, host inventories, and environment captures belong in a working
directory outside the repository while useful. This applies to small captures
too. Harnesses may still emit structured output, and checked-in configurations,
schemas, and test fixtures remain appropriate when they serve the code.

Keep concise, sanitized Markdown findings, replay commands, relevant settings,
and small tables that explain the result and its limits. Review summaries for
host paths, identifiers, and incidental environment details before committing.
Describe portable requirements and measurement controls without naming machines
or retaining personal paths, hardware inventories or local provisioning notes.
Keep those details in external session scratch space while useful.
Evidence supports a decision; it does not require permanent raw receipts or a
transcript of each attempt. Remove obsolete notes and duplicated detail when
they no longer explain a maintained claim. Git history retains prior prose.

## Use representative workloads

Microbenchmarks are useful for isolating a mechanism. Application workloads
show whether that mechanism matters to users. A substantial optimization should
have both: a focused benchmark that explains the change and an integrated
workload that justifies its priority.

Always name the workload with a claim. “Faster than OTP” is not useful; “fewer
instructions for the pinned binary ETF round trip on this build” is reviewable.
Short handshake-heavy TLS runs, cold caches, and synthetic scheduler storms must
not be presented as general throughput results.

## Optimize attributed work

Profile before undertaking a complex optimization. Prefer removing unnecessary
allocation, cloning, locking, or repeated conversion when the simpler code is
also clearer. Require evidence before accepting clever encodings, forced
inlining, manual unrolling, a new concurrency structure, or a readability cost.

## Judge a change against the current code

Compare a candidate with the code it would replace, not with a fixed
percentage. Small gains add up:

- A change that costs no readability is worth taking even when its gain is
  too small to measure on its own.
- A change that adds complexity needs a measured gain that pays for it.
- A measured slowdown, or a readability cost the gain does not pay for, is a
  reason to decline. Missing a target percentage is not.

When you reject a candidate, record which reason applied, so a later reader
can tell "slower" from "not worth its complexity" and does not mistake an
untested idea for a rejected one.

A negative result is useful when it prevents the same idea from being repeated.
Record useful negative results in the owning crate's file
under [`docs/perf/rejected/`](../perf/rejected/README.md), with its verdict,
evidence, the change itself, and when to reopen it. Do not turn the repository
into a step-by-step lab transcript.

## Safe Rust is the default

Algorithmic unsafe optimizations follow ADR 0009:

- the safe implementation remains the default;
- the unsafe path is a specifically named per-crate feature;
- both paths expose the same public API and BEAM behaviour;
- a matched comparison on a realistic workload shows a gain that pays for the
  unsafe code's audit, Miri, and maintenance cost; and
- tests exercise both configurations, including equivalence where practical.

These rules remain unchanged for production and swappable algorithmic unsafe
paths.

ADR 0046's evidence kernel was one closed tournament and is superseded by
[ADR 0049](../decisions/0049-coallocate-the-production-region-set.md). It
grants no standing evidence feature or reusable exception. A future raw
evidence tournament needs a fresh coordinated ADR, no facade forwarding or
runtime consumer, one default-off direct-crate feature, one audited module,
Miri, property, and injected-fault CI, plus mandatory deletion after
rejection.

The selected bounded integer JIT has an explicit default invocation exception
in ADRs 0053 and 0065 for its audited entry and scalar callback seams. The
callback retains the safe host projection as its measured peer. This is a
complete-consumer performance decision with its own qualification and CI,
not representation necessity or permission for other unsafe helpers.

Necessary FFI and selected canonical foundation representations follow their
own ADRs. ADR 0049 historically selected coallocated B5 under its then-mandatory
physical contract. The safe RegionSet owner (2026-10-21; historical run log
retained in Git history) superseded that physical selection under ADR 0063's
revised contract; the retired raw kernel grants no reusable exception. Ordinary
collectors and every
other swappable algorithm retain ADR 0009's safe peer and evidence
requirements. None of these exceptions creates general permission for
opportunistic unsafe code.

## Regression discipline

Before a release, rerun the maintained workload basket after API and runtime
work has settled. Compare it with both the latest OTP reference and DREAM's
previous baseline. Investigate regressions rather than averaging them away.

A release decision distinguishes:

- correctness and fairness regressions, which block;
- an unexplained performance regression, which blocks until understood;
- a measured trade-off accepted for a user-visible benefit, which is documented;
  and
- a known parity gap with an owned follow-up, which remains visible in status.

Per-crate benchmarks should live near the code they explain. Cross-runtime and
release measurements live under `scripts/` and `docs/perf/`. The status page
contains current claims; dated run notes preserve the evidence behind them.

## What DREAM does not promise

DREAM does not promise to beat OTP on every workload, provide hard-real-time GC,
or eliminate all allocation. It promises to measure the workloads it discusses,
keep correctness ahead of speed, and improve the causes that matter rather than
the benchmarks that happen to look flattering.
