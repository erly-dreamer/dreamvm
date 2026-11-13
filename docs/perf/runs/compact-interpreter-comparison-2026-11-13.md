# Compact interpreter comparison, 2026-11-13

Compact activation words and an interior interpreter burst reduce repeated
dispatch work while preserving canonical source positions and boundary owners.
Matched instructions improve on the retained opcode and compiler inputs.
The forecasted interpreter and compiler targets remain unmet. This does not
establish original pre-C1/C3 benchmark recovery or release acceptance.

## Products and controls

| Product | Source | SHA-256 |
| --- | --- | --- |
| M7 | c24b023d6 | 1fa840b53c1a26aa03e9ed284fed7536b172ea83832be203d2c4ad55bdf62bf8 |
| Stage 06 | bf0e80cea | 2921a26df6d688d034b863a8b70fdc2323015f49de60d9d726324deb96cd285e |
| Candidate | 576dde6bc | bf0842db430082fd9518775b72f5512bb1779f981553d1098995d1aa854edec9 |

Products are frozen ordinary default release builds without instrumentation
or compiler overrides. Each point uses symmetric warmups, three A/A pairs and
three interleaved A/B pairs on one verified physical core with a fixed powersave
governor. The core and unused hardware sibling pass the quiet screen. Builds
and tests remain stopped during measurement. An unrelated BEAM service remains;
these are reserved-core controls, not a host-wide idle claim.

User instructions and cycles include the executed command. CPU includes waited
descendants. Every complete stdout matches pinned OTP 29.0.5. Only the EEx
script's numeric compiled_us field is normalized; module identity, rendered
length, digest and other fields remain exact. Raw captures stay external.

Baseline A/A maximum absolute instruction/CPU changes are 0.072%/1.347% for
Stage 06 and 0.080%/0.676% for M7. Across campaigns, absolute EEx counts vary
even for the same frozen baseline; source, command and semantic output
identities are retained, but the cause is unresolved. The tables use fresh
matched corrected-product campaigns and preserve all ranges. Marginal results
subtract point medians and amplify startup variation; they are not pooled
latency estimates or isolated helper attribution.

## Matched marginal results

| Workload | M7 ins/unit | Stage 06 | Candidate | vs Stage 06 ins | vs M7 ins | vs M7 CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Traversal | 3,252.31 | 3,453.93 | 1,389.59 | -59.79% | -57.27% | -54.78% |
| Local call | 6,610.76 | 6,816.70 | 2,363.47 | -65.35% | -64.25% | -66.20% |
| Exported self-call | 8,155.10 | 7,761.27 | 4,581.58 | -40.98% | -43.82% | -50.58% |
| Peer call | 8,239.72 | 8,136.30 | 6,362.55 | -21.82% | -22.78% | -28.31% |
| Element | 3,498.62 | 3,532.56 | 801.70 | -77.30% | -77.09% | -84.90% |
| Tuple | 6,004.68 | 5,872.92 | 2,611.04 | -55.52% | -56.52% | -59.77% |
| Cons | 7,766.26 | 7,699.24 | 3,929.26 | -49.00% | -49.41% | -54.77% |
| Compile forms | 3,513.57 | 3,349.17 | 2,959.06 | -11.64% | -15.78% | -11.24% |
| EEx expression | 1,120.95 | 983.95 | 871.75 | -11.39% | -22.23% | -17.96% |
| Map update | 8,956.74 | 9,028.09 | 5,901.37 | -34.63% | -34.11% | -49.34% |

Opcode units are instructions per operation, using inputs 1,000/500,000.
Map-update points are 100/200,000, with complete size and sorted-pair checks.
Compiler units are million instructions per additional compilation, using 2/22
repetitions of one fixed forms input. EEx units are million instructions per
additional expression, using one module containing 0/25 expressions. Neither
compiler input is a count of distinct module loads. Candidate values come from
the M7 comparison; small differences between paired campaigns remain in their
captures.

The same-module remote case calls the module's own exported id/1. The peer
case calls another module. Exact execution owner reuse removes its unnecessary
module replacement and explicit return owner, allowing ordinary packed Return.
Different records and generations retain explicit return ownership. Native
caller attachment keeps its original frame custody, and marked or retained
returns remain canonical.

Fitting packed map updates use the original scoped writer and immutable IR
operand payload. The semantic wrapper checks map size and every sorted pair;
it does not discard an order-sensitive output field. The corrected product
uses about 5,901 instructions per update, down 34.11% against M7 and 34.63%
against Stage 06. At the high input, whole CPU ranges are 166.8-177.1 ms for
M7 and 130.2-131.3 ms for the candidate; wall ranges are 259.7-274.8 ms and
225.9-227.7 ms. The marginal CPU column subtracts startup and amplifies its
variation. Failed fitting attempts may repeat bounded work in canonical
fallback; no separate compiler speedup is attributed to map packing alone.

## Original parallel control and limits

The retained workload is op_cost_probe:run(par_remote, 2000000). It has eight
workers, each traversing a 1,000-element list floor(N/8000) times. The proposed
blindspot_probe:run(par_remote,16,125000) command has no matching clause. The
retained M7 forensic campaign already shows positive scaling; the proposed
negative-scaling mutex premise does not describe this control.

Both products use the same reserved set of twelve physical cores at 1, 4
and 16 schedulers. This is not sixteen-physical-core scaling. Each command
asserts its actual schedulers_online value before the original eight-worker
workload. The initial core/sibling quiet screen passes; maximum unused
sibling activity is 1.225%. A prior all-core setup failed the unchanged quiet
screen before any samples and supplies no timing evidence.

| Schedulers | M7 whole wall median (range), ms | Candidate, ms |
| --- | ---: | ---: |
| 1 | 1,463.1 (1,448.2-1,528.1) | 964.4 (954.0-985.0) |
| 4 | 811.1 (810.0-814.6) | 720.8 (679.3-752.0) |
| 16 | 729.1 (702.4-802.2) | 616.5 (610.6-655.7) |

At 16 schedulers whole instructions fall 35.07%. Marginal instruction totals
between 8,000/2M remain about 16.307B for M7 and 9.105B for the candidate across
scheduler counts. No instruction scaling explosion appears. High-input A/A
CPU variation reaches 1.01%; low-input variation reaches 2.20% and its ranges
are wide. Startup subtraction cannot establish the forecast below 25 ms or a
precise isolated work-scaling ratio. Whole-command medians improve with
separated paired high ranges under the current matched core allocation. Do
not compare these absolute times with historical sixteen-core captures.

## Authority and rejected alternatives

ActivatedBytecode retains an eight-byte word at every original IR position,
VM-qualified immediate and selector tables, and exact per-product native
nomination refusals. Portable DreamModule remains unchanged. Inactive markers,
register work, guards, projections, fitting construction, frames and ordinary
interior calls use the existing term scope. Gates, resource refusal, exceptions,
unsupported operands and budget checkpoints remain with canonical dispatch.
Coverage stays live at every marker; forced dispatch preserves exact source
instruction counts. No second yield, paid-call or effect owner is added.

The compact stream adds storage alongside portable IR; it does not reduce total
module memory by nine times. ReturnFrame is 64 bytes on the measured target,
down from 104, with cold debugger and ETS metadata in the existing attachment.
The proposed 56-byte result missed the optional owner's actual size. Built-in
native source refusals remain distinct from successful Owned settlement;
custom probes retain conservative qualification.

A reusable read-loan loop improved traversal but regressed remote instructions
12.3%, tuple 23.9% and cons 20.1%, with compiler regressions. That lifecycle and
its unconsumed facets are removed. Narrow private source-setup inline hints
remain after matched practical parity on constructors and modest traversal
improvements. No root, descriptor, provenance or bounds check is removed.

A pre-existing physical map-service amplification reproduced on exact pre-stage
source. Bounded settlement now batches independently of exhausted virtual
allowance and returns physical Service at its bound. Public reductions, logical
checkpoints and the original native regression's scheduler bound are unchanged.

## Forecasts and remaining costs

| Retained control | Forecast | Measured candidate |
| --- | --- | --- |
| Traversal | below 250 ins/op | 1,390 ins/op |
| Local call | below 500 ins/op | 2,363 ins/op |
| Exported self-call | below 650 ins/op | 4,582 ins/op |
| Element / tuple / cons | 5-10x instruction reduction | 4.36x / 2.30x / 1.98x versus matched M7 |
| Compile forms | 650-1,100M ins/compile | 2,959M ins/compile |
| Interior loop local frame | below 1 KiB | 408 bytes |

The ordinary default already had integer nomination skips before this cut,
and the scoped term product is default off. The proposed persistent global
mutex storm is not the measured default baseline. The retained parallel
command also differs from the proposed command and already scales positively
in M7. These corrections remove a major premise of the forecast.

Source-qualified reads, frame/register restoration and actual callable
admission remain necessary work. The diagnostic reader experiment reduced
traversal setup but made construction and compiler work worse, so it is
removed. Narrow source inlining and exact owner reuse retain the measured
benefits without dropping provenance checks. These results establish neither
a lower performance limit nor the remaining original-basket recovery.

The interpreter keeps checked register admission. Growing every actor's bank
to an unrelated function's module-wide X peak was not selected; a capacity
miss uses the original canonical growth and root-inventory path.

## Stack, footprint and validation

Static inspection of exact final text symbol ranges finds a 408-byte local
frame for the interior loop, 40 bytes for its wrapper and 528 bytes for the
map adapter, with no Rust stack probes. These are local frame sizes; nested
map calls do not imply aggregate thread stack usage below 1 KiB.

The candidate .text is 72,546,641 bytes versus 72,496,849 for Stage 06, an
increase of 49,792 bytes (0.069%). The full ordinary executable grows 71,288
bytes to 211,475,288 bytes. Embedded archives dominate the file; this is not
resident process density or an instruction-cache measurement.

The initial integration sweep found a real pending-trace admission omission:
canonical return emission can move a frame's mark into the original retained
holder without setting a native gate bit. Compact Return must not advance
that source. An explicit retained-holder entry guard preserves canonical
frame retirement, publication and receipts. All seventeen unchanged failing
regressions pass within a broader 69-test trace and storage-bound run.

The corrected integrated gate passes every step. Workspace nextest passes
11,137 tests, with 166 skipped under its existing configuration; all seventeen
original trace regressions pass in that complete run without assertion or
deadline changes. Existing classified partial corpus records remain partial;
a passing structural gate does not complete those corpus runs. Full preflight
and original benchmark recovery remain separate arc acceptance work.

The final direct scoped-term-control feature check also passes the real
exported self-call, peer-call effect and canonical append-loop consumers.
Earlier pre-repair timings remain diagnostic only and are not the product
reported in the table above. No broad native-product promotion is claimed.

## Replay

Use the frozen ordinary binaries, identical inputs, a verified reserved core and
pinned OTP complete stdout. Run scripts/perf-fixed-compare.py with --reps 3,
--task-cpu wait4-total, --peak-rss and --expected-stdout, retaining captures
outside the repositories. Counter events are instructions:u, cycles:u and
task-clock:u; reported CPU uses the child-inclusive wait4 measure. Freeze the
rig identity too.

Opcode expressions obtain and print op_cost_probe:run(Kind,N) for each listed
kind at both inputs. Compiler expressions call
blindspot_probe:run(compile_forms,N,30). EEx executes
scripts/perf-elixir-compiler.exs at 0 and 25 with only compiled_us normalized.
The map control verifies complete sorted pairs. Parallel expressions assert
system_info(schedulers_online), run the original eight-worker control at
8,000 and 2M, and print its result. Preserve full ranges when interpreting
startup subtraction. Artifact stack inspection uses exact text symbol ranges,
excluding tracing metadata symbols.
