# Native host signal selection, 2026-10-15

The 10K Rust-only population reaches its empty receiving checkpoint, but
live-VM reclamation does not finish within the original 300-second controller
bound. A matched busy-host comparison has overlapping ranges on every row;
it establishes neither a gain nor equivalence. Reclamation, drained shutdown,
100K behavior and complete population scaling remain unqualified.

The [source identities, samples and raw-file hashes](native-host-signal-selection-2026-10-15.json)
retain both ordinary optimized executables. Control includes keyed host
storage, inline map-origin pairs, borrowed scopes and the mixed harness.
Candidate selects native signal service from existing resident pending work
before entering the unchanged drain. No cached work bit or second queue is
introduced. Busy eligible hosts pay one additional selection read.

## Busy operations

The unchanged Criterion consumer runs four incoming operations per iteration
through Async, Thread, Fiber and typed services. Each operation retains the
original pid, performs bounded BEAM work beside a sibling, carries a compound
self-message across successful collection and checks exact work, sequence and
mailbox cleanup. Caller task creation/join and complete request/apply/reply
work are timed. Boot, admission, warm probes and teardown are outside timing.

Both executables use the same committed companion bytes, Rust compiler and
optimized bench profile. Resolved scheduler features are `beam`, `default`
and `native-processes`; interpreter and process crates have no extra features.
This is the SDK benchmark composition, not the CLI allocation-provider product.

All workers acknowledge a CPU pause and no Cargo, rustc or nextest process
remains. Both products run on physical cores 2 through 5 with powersave held
constant. Seven A/A pairs and seven order-alternating A/B pairs follow one
warm command per product. Every command completes all eight protocol rows.
Each row uses ten Criterion samples, 0.2 seconds warmup and one second target
measurement time; raw iteration counts and elapsed samples are retained.

The table reports medians across external repetitions, in milliseconds per
batch of four calls. These are not per-call latency percentiles. Every A/A
and A/B observed range overlaps; the sidecar retains all medians and ranges.

| Home/configured schedulers | Control batch ms | Candidate batch ms | A/B change | A/A change |
| --- | ---: | ---: | ---: | ---: |
| async_task/1 | 47.726 | 48.024 | +0.624% | +0.113% |
| thread/1 | 47.687 | 48.031 | +0.721% | -0.275% |
| fiber/1 | 46.810 | 47.387 | +1.233% | -0.059% |
| typed_gen_server/1 | 47.692 | 48.021 | +0.690% | -0.231% |
| async_task/4 | 41.313 | 41.460 | +0.357% | +0.096% |
| thread/4 | 41.352 | 41.074 | -0.673% | +0.087% |
| fiber/4 | 40.323 | 40.876 | +1.370% | -0.255% |
| typed_gen_server/4 | 41.445 | 41.301 | -0.346% | -0.059% |

Actual caller placement is scheduler 1 in the warm probes. At configuration
4, observed BEAM siblings span schedulers 1 through 4; at configuration 1,
both report 1. Configuration and observed placement remain separate facts.
These bounded-load means do not establish balanced native-caller scaling,
saturation, tails, historical recovery, or an equivalent C BEAM service.

## Population progress and footprint

The original SDK example runs on CPU 2, admits no BEAM code in Rust-only mode
and installs no CLI allocation provider. The public memory counters exclude
Rust allocation and allocator metadata. Zero occupied BEAM heap words do not
prove that no physical heap backing exists.

The first diagnostic attempt reaches baseline and receiving before the
integrator interrupts it after about 190 seconds. Its controller writes
partial observations only on exit, so the receiving checkpoint is initially
missed in the live status report. A five-second profile records 833 user-cycle
samples with no loss, but its phase cannot be assigned from that controller.
It is not an idle-drive or teardown attribution, timing or density control.

The separate uninstrumented repeat adds observer-side UTC phase reporting and
partial result writes after the unchanged samples and before stdin release.
The workload, inputs, three-sample cadence and 300-second bound are unchanged.
Observer writes count against that existing bound; it is not extended.

| Observed phase | Processes | Occupied BEAM heap words | RSS KiB | PSS KiB |
| --- | ---: | ---: | ---: | ---: |
| Baseline | 1 | 0 | 30,316 | 28,119 |
| Rust receiving | 10,001 | 0 | 161,752 | 159,463 |

All three samples agree within each displayed row. Both checkpoints have
empty queues and zero population capture drops. Receiving is observed about
137 seconds after baseline. The original controller deadline then expires
while waiting for `reclaimed_live_vm`; neither that marker nor `stopped` is
observed. No final capture-drop count or drained shutdown is proved.

The controller preserves its partial result, kills and reaps its owned child,
and both are verified absent. Governors remain powersave and workers resume.
100K is not attempted while the complete 10K gate remains open.

## Disposition

Focused semantic and resource controls qualify the selected signal-service
boundary, including actual cold introspection and remote wake rearming. This
campaign does not qualify a performance win, a busy-host nonregression, or
complete resource scaling. Trace the actual complete wake, drive, maintenance
and retirement operation before selecting the next coupled change. Keep the
original population inputs and bounds, and preserve unresolved rows.
