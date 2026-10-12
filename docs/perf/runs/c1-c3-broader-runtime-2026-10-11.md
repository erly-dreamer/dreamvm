# Broader C1/C3 runtime measurements

Research date: 2026-10-11.
Documentation effect: maintainer performance evidence and investigation scope.

## Standing

The broader basket exposes large ordinary-operation losses beyond the compiler
campaign. Full ETF uses about 56.8 times the predecessor's whole-command task
time, shared counters about 38 times, and bounded identity append about 913
times. All preserve the pinned OTP answer. The fresh historical ETF row also
reproduces its recorded instruction and cycle baseline.

This row contains no maps. Its regression cannot be explained by the
structural map-ordering hypothesis. Current caller profiles identify compound
comparison, generic invocation/continuation costs and repeated service work.
They do not select a replacement design. Independent numeric work improves
over the predecessor and scales usefully, while whole-command startup
regresses. The [structural review](../c1-c3-structural-review.md) prioritizes
these findings and preserves their qualifications.

## Products and method

The ordinary executable is the exact frozen release used by the
[current-runtime campaign](c1-c3-current-runtime-2026-10-09.md), including
bounded integer JIT and the selected allocation provider. Subsequent source
changes are documentation only. The historical executable is the reconstructed
default from the benchmark-associated full v0.8 baseline, paired with its
recorded erly source. Neither executable is rebuilt for these comparisons.

The unchanged `scripts/perf-subsystems.sh` drives both products and mise OTP
29.0.5 through `erl -noshell -eval`, with the same committed BEAM fixture and
expression. Each script invocation compares a plain-run answer before
measuring. It stages only subsystem modules, avoiding kernel-colliding probes.

Measurements use three `perf stat` repeats, user task-clock, cycles and
instructions, CPU 2 for one scheduler and CPUs 0-3 for four schedulers. The
host has an AMD Ryzen AI MAX+ 395. Builds and measurements are serialized;
other agents perform read-only research. Product campaigns run serially,
with adjacent OTP controls. These diagnostic means establish large costs;
they are not an interleaved small-difference performance verdict.

The script subtracts each product's same-scheduler halt baseline from
instructions and cycles. Task time below is the raw whole-command counter,
including boot, expression evaluation and halt. It is not wall time or a
boot-to-ready latency. Historical embedded OTP/Elixir versions differ; this
is a product comparison, not an isolated C1 implementation experiment.

## ETF: full authored row

The unchanged input is `subsys_etf:run(500)`. It constructs a 4,000-element
list, a 3,000-entry proplist and nested tuples, binaries and bignums. Each
pass encodes, decodes, compares the decoded term and computes the ETF CRC.
The answer checks byte size, CRC and aggregate roundtrip equality.

| Product | Raw task time s | Net instructions B | Net cycles B | Instructions / OTP | Cycles / OTP |
| --- | ---: | ---: | ---: | ---: | ---: |
| Current ordinary default | 46.049 | 469.923 | 225.907 | 172.13 | 487.80 |
| Pre-arc default | 0.811 | 12.773 | 3.662 | 4.68 | 7.86 |
| Adjacent OTP, current campaign | 0.164 | 2.730 | 0.463 | 1.00 | 1.00 |

Current task time is about 56.8 times the historical product's whole-command
counter. Net instructions rise about 36.8 times and cycles about 61.7 times.
Current boot is only two percent of the ETF instruction total. The gap is
substantial useful-work overhead, not mainly startup. Higher cycle growth
than instruction growth also requires considering traversal and data access.
It does not by itself prove a particular cache or bulk-copy defect.

The fresh historical row agrees with the [full v0.8 baseline](v0.8-full-baseline-2026-08-02.md#subsystem-counters):
12.790 B instructions and 3.615 B cycles. Its adjacent OTP row also agrees.
This is a stronger comparison boundary than applying old caller percentages
to current source.

### Current ETF callers

The same-source frame-pointer diagnostic below contains 4,573 samples, zero
lost samples and the exact answer `{85316,2588744882,true}`. It identifies
these separate branches:

| Sampled branch | Inclusive share |
| --- | ---: |
| Compound-comparison continuation | 28.63% |
| ETF codec continuation | 8.99% |
| Running-root collection | 2.02% |

The first two share a 37.82-percent yielding-resume parent. That enclosing
parent must not be added. Codec work includes encoding, decoding and result
plan construction; this tree does not cleanly divide its complete encode and
decode shares.

Comparison performs the fixture's `Back =:= Term`: genuine traversal of the
decoded and original lists/tuples, with repeated lexical-source processing,
resident-role qualification, rooted-child preflight and root fulfillment.
Lexical-source processing is 9.65 percent inclusive and child preflight 3.84
percent, both inside the comparison total. Reused `MapUpdate` workspace names
do not imply that these are map operations.

Separately, trace-retirement draining has 7.89 percent self samples and clock
observation 3.67 percent. Slot handling, route/context preparation and service
drains contribute further work around bounded continuations. These actual
caller paths matter more than assuming that a compact graph makes its
execution inexpensive. Fitting tail installation is small in this capture;
replacement and collection are not its leading diagnosis.

**Next decision:** examine the complete compound-equality operation and the
frequency of its qualification and scheduler boundaries before tuning ETF's
wire-codec algorithm or GC. Preserve required graph traversal, reduction
accounting and suspension roots. Caller shares do not predict a recovery
percentage or justify changing budgets by themselves.

Sources: [`cmp.rs`](../../../crates/dreamvm-bif-erlang/src/cmp.rs)
(`ComparisonContinuation`),
[`term_to_binary.rs`](../../../crates/dreamvm-bif-erlang/src/term_to_binary.rs)
(`SelectedEtfContinuation`) and
[`storage.rs`](../../../crates/dreamvm-term/src/execution_word/region_set/storage.rs)
(lexical sources and shared resident semantic pair).

## Shared counters: full authored row

Four workers each perform three million additions to one shared counter. Both
scheduler counts produce `{4,3000000,12000000}` on all products. This is shared
update contention and external-call execution, not independent compute scaling.

| Product | Schedulers | Raw task time s | Net instructions B | Net cycles B | Instructions / OTP | Cycles / OTP |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Current ordinary default | 1 | 27.479 | 289.632 | 137.132 | 100.42 | 146.85 |
| Pre-arc default | 1 | 0.723 | 12.403 | 3.219 | 4.30 | 3.42 |
| Current ordinary default | 4 | 35.433 | 289.920 | 175.660 | 100.48 | 180.60 |
| Pre-arc default | 4 | 0.877 | 12.390 | 3.813 | 4.29 | 4.74 |

The one-scheduler current command uses about 38 times the predecessor's task
time and 23.4 times its net instructions. Four-scheduler task time is cumulative
CPU consumption. Its increase does not establish worse wall-time scaling.
The adjacent four-scheduler OTP cycle variation is about nine percent; it does
not affect the conclusion that the current gap is large.

Historical source admits this fixture's complete counter loop into generated
code, including the saved handle, external update and native tail backedge.
The current integer bank cannot carry its tuple/magic-reference handle; current
static projection rejects `counters:add/3`. The term experiment rejects its
frames and backedge. Lost native coverage is therefore established for this
specific operation, rather than inferred from the size of the aggregate.

The current BIF still makes one atomic update. Integer projection, handle
validation, external-call admission and result settlement surround it. The
measurement does not assign separate shares to lost coverage and those generic
operation costs. Restoring generated coverage alone has no measured recovery
prediction.

Sources: [`subsys_counters.erl`](../../../crates/dreamvm-test-fixtures/sources/subsys_counters.erl),
[`compiler.rs`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs)
and [`counters.rs`](../../../crates/dreamvm-bif-erlang/src/counters.rs).

### Earlier counter caller capture

This earlier one-scheduler frame-pointer diagnostic contains 2,578 samples
and the correct aggregate answer. Its source predates the current BIF term
reader path below. External-call dispatch is 20.93 percent inclusive; kernel
invocation/installation is a separate 23.98-percent branch. The
`counters:add` dispatch is 11.74 percent inside installation, with retained
argument projection at 8.84 percent inside the BIF. These nested shares must
not be added or carried forward as current-source attribution.

The body freshly projects two integer arguments and qualifies the backend and
magic-reference handle before one atomic update and an `ok` result. Its shim
has 0.51 percent self samples, including the inlined atomic update and other
inline work. This is not an exact atomic-only fraction, but the capture does
not identify atomic contention as the leading one-scheduler cost.

Separate self samples include the Dispatcher instruction switch at 9.41
percent, origin admission/removal at 3.95/3.74 percent, BIF-context destruction
at 2.23 percent and export lookup at 2.27 percent. Allocation callers include
admission scratch, prepared return atoms and handle downcasting. These identify
producers for investigation rather than an allocator-only explanation.

Successful counter settlement returns `Installed` and continues under the same
withdrawn scope. It does not force a RunLease restoration for every update,
unlike the append admission-owner retirement below. It still re-enters the
Dispatcher and builds invocation/context machinery around synchronous success.

**Next decision:** treat synchronous external-call admission, handle
qualification and fixed-result settlement as one complete operation. Native
loop coverage is a separate missing capability. Place fallible guards before
observable effects and prevent an atomic update from replaying on fallback.

## Cheap external BIF: no graph copy is required

The existing `callext_bif_loop` fixture runs five million `[0] ++ []`
operations. This is a bounded diagnostic, smaller than the counter script's
authored input. All plain-run answers are `[0]`.

| Product | Raw task time s | Net instructions B | Net cycles B |
| --- | ---: | ---: | ---: |
| Current ordinary default | 26.292 | 255.881 | 134.171 |
| Pre-arc default | 0.029 | 0.488 | 0.073 |
| Adjacent OTP, current campaign | 0.104 | 0.705 | 0.173 |

OTP boot is half its instruction total. The table retains the reported net
counters without treating their precise ratios as a qualified useful-work
verdict. Whole-command task time is about 913 times the historical product and
253 times the adjacent OTP control. The direct-MFA startup control differs
from full `erl` boot and must not be interchanged with it.

Current append returns the original LHS when the RHS is Nil, after checking
that the LHS is a proper list. It performs no cons copy, reversal or result
heap staging in this case. It nevertheless always creates a yielding seed,
root slab, occupancy state and boxed continuation. The one-cell validation
completes on its first resume and does not exhaust the continuation slice.

The historical JIT retains this list-valued loop in generated code. Current
products do not admit that complete region. Both lost coverage and the current
general continuation protocol are concrete mechanisms. A graph-copy-only
explanation is insufficient.

### Scoped term-control loop screen, 2026-10-11

The three focused source and real-runtime laws pass. On frozen source
`7715c68a002f824cad711d482290df230024aec8`, the ordinary release binary
(`320e4ad5fe771e394e86658485d9b87a42c439f79b71f87d6192c2b5f5b84535`) and a
same-source candidate with only the direct default-off
`dreamvm-jit-cranelift/scoped-term-control-jit` feature
(`148fc4e6f4190a83a21d0bfa4a58c6de4dd87ed18c5e9c6c7747409561b8620e`) ran the
existing `callext_bif_loop:run(5000000, [0])` counter row. The exact command per
sample was:

```console
taskset -c 2 env DREAM_CLI_BIN=/home/devuser/dream-main-disk/tmp/luna-loop-counter-7715c68a002/ordinary/dreamvm CALLEXT_BIF_N=5000000 REPEAT=3 WORKLOADS=callext_bif bash scripts/perf-counters.sh
taskset -c 2 env DREAM_CLI_BIN=/home/devuser/dream-main-disk/tmp/luna-loop-counter-7715c68a002/candidate/dreamvm CALLEXT_BIF_N=5000000 REPEAT=3 WORKLOADS=callext_bif bash scripts/perf-counters.sh
```

Pinned OTP 29.0.5 (`+S 1:1 +sbwt none`) and both DREAM binaries returned `[0]`;
all six harness oracle checks passed. CPU 2 was pinned but not isolated.

| Pair | Ordinary total/net s | Ordinary instructions/cycles B | Candidate total/net s | Candidate instructions/cycles B | Total change |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 5.429970 / 5.338830 | 77.784 / 27.444 | 17.660710 / 17.567880 | 231.143 / 89.954 | +225.25% |
| 2 | 5.406950 / 5.316290 | 77.851 / 27.318 | 17.628790 / 17.537690 | 231.147 / 89.824 | +226.04% |
| 3 | 5.444040 / 5.354100 | 77.753 / 27.508 | 17.696690 / 17.603220 | 231.185 / 90.187 | +225.07% |

The median paired total task-clock increase is 225.25%; the candidate takes
3.2525 times as much task-clock. Median paired net task-clock, net instructions
and net cycles also regress by 229.0586%, 197.1601% and 227.8574%. The fixed
20% improvement gate fails. The bounded no-suspension loop and guard failure
laws pass, while CPU acceptance fails. The maintained 200-million-iteration
row was not run, and this result does not support product promotion. Raw logs,
binary copies and the full manifest remain outside Git under
`/home/devuser/dream-main-disk/tmp/luna-loop-counter-7715c68a002/`.

### Grouped-operation and source-binding screen, 2026-10-11

The binding and grouped-span candidate passed the same three focused source
and real-runtime laws with this command, then failed the bounded CPU
acceptance screen:

```console
cargo nextest run -p dreamvm-jit-cranelift --features scoped-term-control-jit -E 'test(maintained_call_ext_loop_seals_its_source_atomic_self_tail_edge) | test(real_scheduler_term_call_ext_completes_effect_once_and_hands_off_once) | test(real_scheduler_term_loop_keeps_canonical_call_ext_in_one_invocation)' --no-fail-fast
```

All three passed, with 155 skipped. Runtime source was frozen at
`218849d5072ecb7bf332caa8c115d00af8098867`. Builds used the clean
documentation-only descendant `e9afdd6df3c257a1ad5625aaebbeeba20b5c5bd9`;
the only path changed from the runtime checkpoint was
`docs/process/orchestration.md`. The later deletion of the rejected grouped
trial does not describe the source measured here.

Both builds used workspace default features. The ordinary and candidate
release commands were:

```console
cargo build --release -p dreamvm-cli --bin dreamvm
cargo build --release -p dreamvm-cli --bin dreamvm --features dreamvm-jit-cranelift/scoped-term-control-jit
```

The candidate added only the direct default-off
`dreamvm-jit-cranelift/scoped-term-control-jit` feature. Neither build used
`RUSTFLAGS`, encoded Rust flags, PGO, or a production feature change. Binary
SHA-256 values were
`fdd3eb7d85de07454f0b28a3b974d28fc37fece1146afca41d59dbf8ed62c23d`
(ordinary) and
`36a99ef41f26b669e6d422a9b3a39c452e9a843917204a92ff451ad811fc771a`
(candidate).

The existing `scripts/perf-counters.sh` ran
`callext_bif_loop:run(5000000, [0])`, with `REPEAT=3`, pinned to CPU 2. Pair
order was ordinary/candidate, candidate/ordinary, ordinary/candidate. CPU 2
was pinned but not isolated. Each invocation compared its plain DREAM result
with pinned OTP 29.0.5 (`+S 1:1 +sbwt none`); all six checks passed with the
exact answer `[0]`.

The exact sample commands were:

```console
taskset -c 2 env DREAM_CLI_BIN=/home/devuser/dream-main-disk/tmp/luna-loop-counter-218849d5072e/ordinary/dreamvm CALLEXT_BIF_N=5000000 REPEAT=3 WORKLOADS=callext_bif bash scripts/perf-counters.sh
taskset -c 2 env DREAM_CLI_BIN=/home/devuser/dream-main-disk/tmp/luna-loop-counter-218849d5072e/candidate/dreamvm CALLEXT_BIF_N=5000000 REPEAT=3 WORKLOADS=callext_bif bash scripts/perf-counters.sh
```

| Pair | Ordinary total/net task-clock s | Ordinary net instructions/cycles B | Candidate total/net task-clock s | Candidate net instructions/cycles B | Total task-clock change |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 5.650790 / 5.560200 | 77.724 / 28.557 | 17.519950 / 17.452350 | 220.246 / 89.234 | +210.04% |
| 2 | 5.600730 / 5.535320 | 77.739 / 28.311 | 17.842590 / 17.776160 | 220.310 / 90.890 | +218.58% |
| 3 | 5.550320 / 5.484020 | 77.781 / 28.038 | 17.286650 / 17.219810 | 220.284 / 88.057 | +211.45% |

Positive changes denote candidate regressions. The median paired whole-command
task-clock regression was +211.45%, or 3.11 times the ordinary task-clock.
Median paired net task-clock, instructions, and cycles regressed by +214.00%,
+183.37%, and +214.06%, respectively. The predeclared gate requires at
least a 20% whole-command task-clock improvement, so this trial failed. The
maintained 200-million-iteration row was not run. The grouped-span trial was
deleted after rejection; this result grants no promotion or product
performance claim.

Build logs, binary copies, per-pair logs, the answer-check record, and paired
calculations remain outside Git under
`/home/devuser/dream-main-disk/tmp/luna-loop-counter-218849d5072e/`.

After the rejected spans and source-binding work were deleted, the same three
focused laws passed again on the restored generic path: source-atomic tail
proof, one-shot CallExt completion/handoff, and the three-iteration real loop.
This confirms the retained bounded behavior but does not establish interior
span yield/resume or change the failed CPU gate. The run used the same nextest
selection above; its output remains outside Git at
`/home/devuser/dream-main-disk/tmp/luna-loop-98b38059a-focused3.log`.

### Generic scoped term-control caller profile, 2026-10-11

One diagnostic profile used the current generic ABI 3 path at source
`836bcb6b037cfe807334248949d07cffe6115a72`. The release build enabled only
the direct default-off
`dreamvm-jit-cranelift/scoped-term-control-jit` feature and used
`RUSTFLAGS='-C force-frame-pointers=yes'`:

```console
env CARGO_TARGET_DIR=/home/devuser/dream-main-disk TMPDIR=/home/devuser/dream-main-disk/tmp RUSTFLAGS='-C force-frame-pointers=yes' mise exec -- cargo build --release -p dreamvm-cli --bin dreamvm --features dreamvm-jit-cranelift/scoped-term-control-jit
```

The preserved profile binary is
`/home/devuser/dream-main-disk/tmp/luna-term-control-fp-836bcb6b0/dreamvm`,
SHA-256 `77a44abc3fa0a7fe81cfd8526e0b686375bebb7ee49e998837bb859986a8146c`.
The single run used 99 Hz user cycles, frame-pointer call graphs and CPU 2:

```console
taskset -c 2 perf record -F 99 -e cycles:u --call-graph fp -o /home/devuser/dream-main-disk/tmp/luna-term-control-fp-836bcb6b0/profile.data -- /home/devuser/dream-main-disk/tmp/luna-term-control-fp-836bcb6b0/dreamvm run /home/devuser/projects/dreamvm/crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam callext_bif_loop:run/2 5000000 '[0]' --pa /home/devuser/projects/dreamvm/crates/dreamvm-test-fixtures/fixtures
```

The exact result was `[0]`. The fixture SHA-256 was
`b58b464958df29151758a0b83cdab7d85346e6ea07053d6bf91c8af70439ed04`, matching
the saved pinned OTP 29.0.5 oracle in the earlier screen manifest. `perf`
recorded 1,787 samples, approximately 91.26 billion user cycles and zero lost
samples. The main Rust caller chain was recovered. JIT frames remain
address-only because their temporary perf map was unavailable after the run;
this does not identify source instruction offsets. This is one diagnostic
profile, not a timing comparison.

The existing real fixture law
`real_scheduler_term_loop_keeps_canonical_call_ext_in_one_invocation` at
`native_code_service.rs:3805` exercises the same producer path. Its three
iteration case records one generated term invocation, three completed
CallExt operations, no CallExt handoffs and positive canonical dispatcher
operations. Those are test-only counters, not release profile counters. The
profile's repeated stack path through the Rust `operation` callback,
`invoke_call_ext_site`, native CallExt dispatch and append BIF shows that this
5-million-operation row used that path; it does not establish an invocation
count for the profile.

| Sample path | Inclusive share | Self share |
| --- | ---: | ---: |
| `term_invocation::operation` | 96.18% | 3.32% |
| `invoke_dispatcher_operation_site` | 44.39% | 0.00% |
| `advance_original_direct_sources` | 24.70% | 0.06% |
| `with_native_local_call_parts` | 22.15% | 0.06% |
| `with_term_lexical_context` | 22.09% | 0.00% |
| `dispatch_native_term_operation` | 18.22% | 10.17% |
| `invoke_call_ext_site` | 12.88% | 0.00% |
| `dispatch_native_call_ext` | 10.52% | 0.90% |
| `try_inline_stateless_bif_request` | 5.01% | 0.11% |
| `invoke_resident_stateless_body` | 3.49% | 0.43% |
| `BifTable::dispatch` | 3.05% | 0.23% |
| `bif_append_op_selected_shim` | 2.77% | 0.45% |

These inclusive shares overlap. The largest self samples inside the operation
subtree point to repeated PID/source qualification and original dispatcher
work, alongside the JIT body itself:

| Self sample | Share | Resolved caller path |
| --- | ---: | --- |
| `arc_swap::debt::list::LocalNode::with` | 18.44% | 7.64 points on `Pid::local_parts` to `LocalPidKey::matches` to `with_native_local_call_parts` to `advance_original_direct_sources`; 4.52 points on lexical-context dispatcher service; smaller branches include both paths |
| JIT address `0x189c53` | 15.40% | `with_native_local_call_parts` to `with_term_lexical_context` to `invoke_dispatcher_operation_site` |
| `LocalPidKey::matches` | 11.50% | 4.31 points on the direct-source advance path; 3.37 points on the lexical-context dispatcher path |
| `dispatch_native_term_operation` | 10.17% | `invoke_dispatcher_operation_site` |
| `Pid::local_parts` | 7.22% | 2.92 points on the direct-source advance path; 1.98 points on the lexical-context dispatcher path |
| `CompilerExecutionBinding::resolve_instruction` | 5.26% | Dispatcher-operation qualification closure |
| JIT address `0x189e46` | 4.51% | Generated operation body |
| `term_invocation::operation` | 3.32% | Rust callback called by the generated operation thunk |
| `RegionSetOwner::with_owner_term_ref` | 2.26% | Append BIF argument access |
| JIT address `0x189e97` | 1.98% | Generated operation body |

The overlapping operation parents show both the original direct-source walk
and dispatcher-operation service in the hot loop. Within the PID identity
samples, call chains distinguish work under `advance_original_direct_sources`
from work under `with_term_lexical_context` and
`invoke_dispatcher_operation_site`; the full identity-function self shares
must not be attributed to only one branch. No named sample landed in one-time
term admission functions such as
`should_nominate_term_control` or `selected_term_control_entry_ready`.
`with_term_control_plan` has 99.80% inclusive share because it encloses the
whole invocation; that is not an admission-only cost. A single 99 Hz profile
does not provide a reliable estimate for one-time admission work. The profile
is consistent with much of the remaining operation share coming from repeated
PID/source checks and dispatcher work, rather than from term admission alone.

The raw profile, saved binary, build output, command, stdout, stderr and
`perf` reports remain outside Git under
`/home/devuser/dream-main-disk/tmp/luna-term-control-fp-836bcb6b0/`.

### Earlier append caller capture

A separate earlier same-source release with
`RUSTFLAGS='-C force-frame-pointers=yes'` recovers useful ordinary Rust caller
chains. Its source predates the current BIF term reader path below. It is a
diagnostic build, not the executable used for the comparison above. A 99 Hz
user-cycle recording contains 2,542 samples, zero lost samples and the
correct `[0]` answer.

| Sampled path | Inclusive share | What it includes |
| --- | ---: | --- |
| Dispatcher execution | 37.27% | Ordinary instructions and external-call admission |
| Stateless replay completion | 11.01% | Yielding installation and admission-owner retirement |
| Yielding resume | 7.58% | Append validation, root publication and wrapper destruction |
| Source retirement | 4.07% | Retirement after restoring the original lender |

These inclusive parents overlap with their descendants and are not additive.
The broad active-owner and scheduler parents contain useful execution too;
their full inclusive share is not scheduler overhead.

Nonoverlapping self samples include one libc bulk-copy instruction at 9.79
percent, allocation-origin admission at 5.01 percent, origin removal at 4.58
percent, `Pid::local_parts` at 3.14 percent and `ProcessBifCtx` destruction at
2.69 percent. The copy instruction's caller branches include active-scope
entry, source retirement and stateless replay. Exact copied carrier sizes are
not established. These are carrier/protocol copies, not evidence of copying
the one-cell append result.

Source explains a specific re-entry boundary. Yielding readiness and a
synchronous first-resume completion can continue under the withdrawn loan.
However, replay completion reuses admission-owner storage inline only for an
ordinary `Continue`. Yielding installation schedules source retirement. Its
barrier restores the original RunLease, retires that source outside the
borrower, and re-enters the same slot with the saved budget. This is a lease
exit/re-entry; it does not necessarily enqueue the process or start a new
reduction quantum.

**Next decision:** investigate whether genuinely synchronous completion can
avoid compulsory suspended-operation setup and source retirement. Preserve
proper-list validation, exact debit, roots, finalizer timing and fresh lifecycle
checks at actual exits. Inspect the concrete carrier copies before changing
representation. Removing individual directory checks would not resolve the
operation's transaction topology.

Sources: [`stdlib.rs`](../../../crates/dreamvm-bif-erlang/src/stdlib.rs)
(`bif_append_op_selected`, `AppendSeed`, `AppendContinuation`),
[`lib.rs`](../../../crates/dreamvm-interp/src/lib.rs)
(`finish_resident_stateless_bif_replay_with_lender`) and
[`run_loop/mod.rs`](../../../crates/dreamvm-sched/src/run_loop/mod.rs)
(`ResidentSourceRetirementRequired`, `drive_same_beam_slot`).

### Earlier-source BIF term-reader callers, 2026-10-12

This earlier diagnostic used Rust checkout
`8603129925ea00d9f4593b6ba55242a963620fd6`. The newer profile below
supersedes its current-source caller shares; retain these rows only as the
record of that earlier source state.

A release diagnostic was built from Rust checkout
`8603129925ea00d9f4593b6ba55242a963620fd6`, with the default release profile
and only `RUSTFLAGS='-C force-frame-pointers=yes'`. The binary SHA-256 is
`08be461910c0a1d8c3a0cb926628d9509bfd15bc671cc2d26fc1c342875e7a51`; its
Build ID is `dc01d3f295c6926b93044a3c033f540e6b09c66d`. This is a diagnostic
binary, not a timing candidate. The current BIF argument path differs from
the saved older profile binary, so that binary was not reused.

Each workload was recorded once at 99 Hz for user cycles with frame-pointer
call chains, pinned to CPU 2 and one scheduler. The shared-counter run used
`subsys_counters:run(4,3000000)` and produced `{4,3000000,12000000}` in both
DREAM and pinned OTP 29.0.5. It contains 1,805 samples with none lost. The
append run used `callext_bif_loop:run/2` with `5000000` and `[0]`; DREAM and
OTP both returned `[0]`. It contains 587 samples with none lost. The fixture
hashes are `def6d2a80d8503e5137f57ae8d137d0e2f0544b71c2f3eb86c73e2d12ba29b5a`
for `subsys_counters.beam` and
`b58b464958df29151758a0b83cdab7d85346e6ea07053d6bf91c8af70439ed04` for
`callext_bif_loop.beam`.

| Workload and sampled route | Inclusive | Self |
| --- | ---: | ---: |
| Counter: `ProcessTermContext::with_term_ref` | 22.74% | 0.00% |
| Counter: `RegionSetOwner::with_owner_term_ref` | 22.41% | 6.65% |
| Counter: `BifArgs` visitor | 9.64% | 0.00% |
| Counter: `BifTable::dispatch` / `counters:add` shim | 16.79% / 16.57% | 0.22% / 0.34% |
| Append: `ProcessTermContext::with_term_ref` | 20.48% | 0.35% |
| Append: `RegionSetOwner::with_owner_term_ref` | 19.60% | 11.11% |
| Append: `BifArgs` visitor | 2.52% | 0.00% |
| Append: `BifTable::dispatch` / append shim | 7.67% / 7.02% | 0.53% / 0.70% |

The BIF shim and argument visitor are only part of the term-reader totals.
The same reader is called by interpreter lexical operations, including
selected arithmetic order, operand-class, and equality checks. That explains
why `ProcessTermContext::with_term_ref` exceeds `BifTable::dispatch` in both
captures. In append, the caller tree includes `selected_equality` at 8.97%,
`selected_operand_class` at 4.85%, and `selected_arithmetic_order` at 4.15%;
these are instruction callers within the same sample population, not extra
term-reader costs to add. The counter caller tree includes
`selected_equality` at 1.74% and `selected_native_local_call_entry` at 0.67%.
For the counter, the owner-reader tree also includes tuple
projection (6.11% and 3.36%), external-descriptor validation (3.08%, including
`LiveB5Source::validate_external` at 1.57%), lexical magic-reference downcast
(2.97%, including `Atom::known` at 2.35%), and decoded-owner validation
(1.38%, including `LiveB5Source::direct_coordinate` at 1.34%). For append,
its tree includes the BIF argument visitor at 2.52%, lexical operand closures
at 2.40%, 1.52%, and 0.70%, plus decoded-owner validation and direct
coordinate lookup at 0.82%.

The source path uses `LiveB5Source::open_region_set_detach` inside
`with_owner_term_ref`. No distinct reader-open share was recovered, and these
samples do not establish full directory preparation. The owner-reader self
percentages cannot be attributed solely to opening the source. Inclusive rows
contain their descendants and overlap; do not sum these shares. These profiles
locate current callers and source-projection work, but make no timing or
savings claim. The old 11.74% counter-dispatch and 8.84% projection figures
above describe the earlier source only.

The binary, build output, exact commands, answers, fixture hashes, perf data,
and self/inclusive reports remain outside Git under
`/home/devuser/dream-main-disk/tmp/luna-current-bif-counter-append-fp-8603129925-20261012/`.

### Current ordinary BIF callers, 2026-10-12

This one-capture diagnostic uses the ordinary default release from clean DREAM
checkout `f401bf340e37a4cb61e59b8409078b4b3d755812` and clean sibling erly
checkout `1493771451d02e677afb7aaac6495ae8a9438cd1`. Cargo received no
`--features` override, so the default feature set was used. Rust is 1.95.0
with LLVM 22.1.2 on x86_64 Linux. The release build uses only frame-pointer
flags:

```sh
env -u CARGO_ENCODED_RUSTFLAGS CARGO_TARGET_DIR=/home/devuser/dream-main-disk TMPDIR=/home/devuser/dream-main-disk/tmp RUSTFLAGS="-C force-frame-pointers=yes" mise exec -- cargo build --release -p dreamvm-cli --bin dreamvm
```

The diagnostic binary is
`/home/devuser/dream-main-disk/tmp/luna-current-bif-counter-append-fp-f401bf340-20261012/dreamvm`,
SHA-256 `e949434961e14bb121cfb384a95024913c7d85390a00adae8613af09b7d36529`,
Build ID `1bdb515fd1dd94bf3c57628a57bc4c0066eb8833`. The frame-pointer build
is for caller attribution, not timing comparison.

Each DREAM command was recorded once at 99 Hz for `cycles:u` with frame-pointer
call chains, pinned to CPU 2 and one scheduler. The counter command was:

```sh
env TMPDIR=/home/devuser/dream-main-disk/tmp taskset -c 2 /usr/sbin/perf record -F 99 -e cycles:u --call-graph fp -o /home/devuser/dream-main-disk/tmp/luna-current-bif-counter-append-fp-f401bf340-20261012/counters-add-s1.data -- /home/devuser/dream-main-disk/tmp/luna-current-bif-counter-append-fp-f401bf340-20261012/dreamvm erl +S 1:1 -noshell -pz /home/devuser/dream-main-disk/tmp/luna-current-bif-counter-append-fp-f401bf340-20261012/subsystem-ebin -eval 'io:format("~p~n", [subsys_counters:run(4,3000000)]), erlang:halt(0).'
```

It returned `{4,3000000,12000000}` and captured 1,739 samples with none lost.
The adjacent pinned OTP 29.0.5 command was:

```sh
mise exec -- erl +S 1 +sbwt none -noshell -pz /home/devuser/dream-main-disk/tmp/luna-current-bif-counter-append-fp-f401bf340-20261012/subsystem-ebin -eval 'io:format("~p~n", [subsys_counters:run(4,3000000)]), halt(0).'
```

It returned the same value. The fixture, `subsys_counters.beam`, has SHA-256
`def6d2a80d8503e5137f57ae8d137d0e2f0544b71c2f3eb86c73e2d12ba29b5a`.

The append command was:

```sh
env TMPDIR=/home/devuser/dream-main-disk/tmp taskset -c 2 /usr/sbin/perf record -F 99 -e cycles:u --call-graph fp -o /home/devuser/dream-main-disk/tmp/luna-current-bif-counter-append-fp-f401bf340-20261012/identity-append-5m.data -- /home/devuser/dream-main-disk/tmp/luna-current-bif-counter-append-fp-f401bf340-20261012/dreamvm run /home/devuser/projects/dreamvm/crates/dreamvm-test-fixtures/fixtures/callext_bif_loop.beam callext_bif_loop:run/2 5000000 '[0]' --pa /home/devuser/projects/dreamvm/crates/dreamvm-test-fixtures/fixtures
```

DREAM returned `[0]` and the capture contains 561 samples with none lost. The
adjacent pinned OTP 29.0.5 command was:

```sh
mise exec -- erl +S 1 +sbwt none -noshell -pz /home/devuser/projects/dreamvm/crates/dreamvm-test-fixtures/fixtures -eval 'io:format("~p~n", [callext_bif_loop:run(5000000, [0])]), halt(0).'
```

It also returned `[0]`. The fixture, `callext_bif_loop.beam`, has SHA-256
`b58b464958df29151758a0b83cdab7d85346e6ea07053d6bf91c8af70439ed04`.

The principal sampled rows are:

| Counter workload function | Inclusive | Self |
| --- | ---: | ---: |
| `Dispatcher::dispatch_instr` | 53.52% | 12.13% |
| `Dispatcher::try_inline_stateless_bif_request` | 30.78% | 1.11% |
| `ProcessImpl::prepare_resident_stateless_bif_x_prefix` | 0.74% | 0.41% |
| `ProcessTermContext::with_term_read_loan` | 19.73% | 0.00% |
| `ProcessImpl::invoke_resident_stateless_body` | 18.15% | 3.20% |
| `BifTable::dispatch` | 14.95% | 0.47% |
| `bif_counters_add_selected_shim` | 14.49% | 0.29% |
| `DirectProcessBifTermBackend::with_argument` | 14.08% | 0.00% |
| `RegionSetTermReadLoan::with_term_ref` | 14.08% | 2.15% |
| `BifArgs::with_term_ref` | 10.47% | 0.06% |
| `BifArgs::with_term_ref` visitor | 9.78% | 0.00% |
| `ProcessTermContext::with_term_ref` | 2.33% | 0.00% |
| `RegionSetOwner::with_owner_term_ref` | 2.09% | 1.40% |

| Append workload function | Inclusive | Self |
| --- | ---: | ---: |
| `Dispatcher::dispatch_instr` | 69.84% | 18.40% |
| `Dispatcher::try_inline_stateless_bif_request` | 16.07% | 0.50% |
| `ProcessTermContext::with_term_read_loan` | 11.76% | 0.00% |
| `ProcessImpl::invoke_resident_stateless_body` | 9.05% | 1.43% |
| `BifTable::dispatch` | 7.62% | 0.37% |
| `bif_append_op_selected_shim` | 7.07% | 0.37% |
| `DirectProcessBifTermBackend::with_argument` | 6.70% | 0.00% |
| `RegionSetTermReadLoan::with_term_ref` | 6.52% | 3.44% |
| `BifArgs::with_term_ref` visitor | 3.07% | 1.29% |
| `ProcessTermContext::with_term_ref` | 4.55% | 0.00% |
| `RegionSetOwner::with_owner_term_ref` | 4.36% | 3.07% |

The tables mix sibling branches with nested inclusive shares; their totals
must not be summed indiscriminately. `dispatch_instr` and
`try_inline_stateless_bif_request` are separate children of `run_slot` in this
capture. Within the inline branch, the counter call chain runs through the
process term read loan, selected body and BIF table to the counter shim and
term reader. Source confirms that an ordinary non-tail `CallExt` prepares an
inline request, then handles it inside the dispatcher. The BIF table marks
`counters:add/3` with its fixed `ok` result; the dispatcher can complete that
prepared result directly after the callback. The scheduler's
`install_running_resident_stateless_bif_with_invocation` is used for declined,
pending or other non-direct results, and is not on this sampled successful
counter path. The generic X-prefix preparation is 0.74% inclusive and 0.41%
self; the specialized inline preparation has no distinct report row. These
samples therefore do not support treating scheduler installation or inline
setup as the main counter cost.

The source path is in [`interp/lib.rs`](../../../crates/dreamvm-interp/src/lib.rs)
(`prepare_resident_stateless_bif_x_prefix`,
`invoke_resident_stateless_bif_in_context`,
`try_inline_stateless_bif_request`,
and `try_finish_inline_stateless_bif_rootless_return`). Fixed-atom selection is in
[`bif-erlang/dispatch.rs`](../../../crates/dreamvm-bif-erlang/src/dispatch.rs)
(`selected_nonreplayable_fixed_return_atom`); fallback installation is in
[`sched/run_loop/mod.rs`](../../../crates/dreamvm-sched/src/run_loop/mod.rs).

The similarly named `ProcessTermContext::with_term_ref` rows are now 2.33%
inclusive for counter and 4.55% for append, not the 22.74% and 20.48% from the
earlier source capture. Their current caller trees show
`selected_native_local_call_entry` and `with_lexical_operand`; append also has
`selected_arithmetic_order`. `RegionSetOwner::with_owner_term_ref` follows
those lexical callers, at 2.09% inclusive / 1.40% self for counter and 4.36%
inclusive / 3.07% self for append. These lexical projection branches are
distinct from the BIF's `ProcessTermContext::with_term_read_loan` and
`RegionSetTermReadLoan::with_term_ref` chain. No distinct reader-open or full
directory-preparation share was recovered. The old `with_term_ref` totals
must not be assigned to the BIF callback or treated as admission/setup cost.

The source and profile identify the current reader and callback ancestry, not
a timing gain or a causal savings estimate. Inclusive rows contain descendants
and overlap. The full build and source identities, capture commands, OTP
answers, raw profiles (`counters-add-s1.data` and `identity-append-5m.data`),
and separate inclusive/self reports (`counters-inclusive.txt`,
`counters-self.txt`, `append-inclusive.txt`, and `append-self.txt`) remain
outside Git under
`/home/devuser/dream-main-disk/tmp/luna-current-bif-counter-append-fp-f401bf340-20261012/`.

## Binary parser: bounded diagnostic, full row still unqualified

Twenty passes over the authored one-MiB input produce matching answers. This
includes field walking, binary matches, split and list folding. It is not an
isolated bit-match instruction.

| Product | Raw task time s | Net instructions B | Net cycles B |
| --- | ---: | ---: | ---: |
| Current ordinary default | 14.570 | 171.481 | 71.043 |
| Pre-arc default | 0.329 | 4.973 | 1.194 |
| Adjacent OTP | 0.092 | 0.414 | 0.094 |

The current whole-command task counter is about 44.3 times the predecessor.
OTP's instruction total is 63 percent boot, so precise subtracted OTP ratios
are not promoted as qualified useful-work evidence. The one-pass pilot is
even more boot-sensitive. Neither diagnostic qualifies the unchanged
200-pass row that previously reached its correctness deadline.

Pinned fixture disassembly and current source narrow the next capture without
selecting a performance winner. The field walk uses `bs_match` with a 32-bit
ensure and integer extraction, about 5.24 million fields over twenty passes.
Both the interpreter and native helper have a path for those commands. Each
pass separately scans the same subject with `binary:matches` and global
`binary:split`, then folds the parts. Their scanners borrow binary windows;
this is not evidence of a subject payload copy.

Split produces 4,097 parts per pass and calls the retained-root build/install
path per part. Eligible binary views can alias the source, and bounded-cons
publication can avoid a full inventory. Compare split construction and
publication against scanner and bit-match costs in one parser-specific
capture of the answer-checked twenty-pass pipeline. Existing ETF, counter,
append and boot captures do not attribute this row. Keep the unchanged
two-hundred-pass input and answer deadline as the qualification gate; no
source optimization or full-row CPU claim follows from this trace alone.

A subsequent single capture uses the retained ordinary release immediately
before the rejected current-row pin trial. DREAM and pinned OTP both return
`{1048576,33816576,4096,4097,1044480}` for the twenty-pass input. The
CPU-pinned cycles capture has 1,480 samples over 15 seconds with none lost.
Caller stacks remain unavailable: child attribution equals self attribution.
Named DREAM symbols account for 87.57% of self samples; the remaining material
share is unresolved libc offsets, not an observed anonymous DREAM/JIT region.

Allocator allocation/deallocation, allocator capture, and origin admission
and removal each contribute substantial self samples, alongside lexical
semantic workspace and BIF-context work. Dispatcher instruction dispatch is
5.75%; binary-window validation is 2.51%. These shares identify actual costs
but do not assign them to field extraction, scanning or split publication.
Trace a concrete indexed scratch producer before changing its lifetime; stop
origin-index tuning and further unwinder captures here. Exact product hashes,
answer logs and the one raw capture remain under
`/home/devuser/dream-main-disk/tmp/parser-row-evidence-20261011/`.

### Inline SmallVec destination trial: rejected

Three interleaved full-pipeline `run(1048576, 20)` pairs compared the integrated
parent product at `e121` with the `e177` candidate. Every run returned the exact
pinned OTP answer
`{1048576,33816576,4096,4097,1044480}`. Task-clock regressed in all three pairs:

| Pair | Parent task-clock s | Candidate task-clock s | Candidate change | Parent net instructions / cycles B | Candidate net instructions / cycles B |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 14.90102 | 15.10634 | +1.378% | 173.913 / 72.895 | 171.456 / 73.941 |
| 2 | 14.99150 | 15.02806 | +0.244% | 173.978 / 73.370 | 171.443 / 73.572 |
| 3 | 14.91228 | 15.14859 | +1.585% | 173.904 / 72.968 | 171.472 / 74.139 |

The median task-clock change is +1.378% slower. This fails the required bar:
at least 5% improvement, with no pair regressing by more than 2%. Reject without
repeats. This compares integrated products, not an isolated SmallVec effect.
The parent binary SHA-256 is
`ea60145edfe873424787d5542299c0573dfe77565de64afc8c87206fb433df67`; the
candidate is
`76685527e153b8a02e3ab1a4ab579b5dbf310c38161bd75edd38dbb63e7ba796`. Raw
artifacts remain under
`/home/devuser/dream-main-disk/tmp/smallvec-parser-cpu-screen-20261011/` and
are not committed. The full two-hundred-pass parser row remains unqualified.

### BsMatch execution boundary

The interpreter settlement passes one qualified source through command
evaluation and cohort preparation, then commits the fitting context and
extracted values together ([settle_running_bs_match](../../../crates/dreamvm-interp/src/lib.rs),
[source-tail builder](../../../crates/dreamvm-term/src/execution_word/region_set/storage.rs)).
There is no repeated per-command source projection to remove in that path;
the interpreter still repeats one source qualification and result transaction
per `BsMatch`. Cranelift emits one helper call per IR `BsMatch`
([compiler](../../../crates/dreamvm-jit-cranelift/src/compiler.rs)). The
recursive consumers in [the parser fixture](../../../crates/dreamvm-test-fixtures/sources/subsys_binparse.erl)
and [the native bit-match fixture](../../../crates/dreamvm-test-fixtures/sources/jit_bitmatch.erl)
show this shape, but source support does not prove which route the full parser
run activates. Revisit only after generic native loop entry is complete. Any
future owning loop must retain the original roots, reduction polls, and failure
and deoptimization behavior. This source trace alone does not authorize a
parser campaign.

## Message graph copy: direct tail staging screen

The bounded candidate fed the retained lexical graph trace into the
existing canonical destination tail writer, removing the intermediate
`PreparedTermBuild` node/value/placement plan for supported tuple, cons, PID and
reference graphs. The focused term laws passed before the release screen,
including the alias, miss-owner and dropped-loan preservation law.

The comparison used ordinary default-feature release executables with no
`RUSTFLAGS` or profiling flags. The candidate was built from source
`a29a9ed8de7be865a7972c78fba33bede9787fb9`, binary SHA-256
`5a655107e29f8ddd0ebc4c54d7f475c2fff3c0460483b0754976b1e9fc53b04d`. The
baseline was built from source
`51a35714d1b4a1e278370f8c09b72bb470707da3`, binary SHA-256
`9f58d41c8441d5938cf2c23ca660d4318ef7ccea9b0c7aec9cf57e5f58391e82`.

Three paired runs used the unchanged `scripts/perf-counters.sh` harness with
`WORKLOADS='ring gen_server'`, `REPEAT=1`, taskset CPU 2, DREAM's default
configuration, and pinned OTP 29.0.5 with `+S 1:1 +sbwt none`. The invocation
order was baseline/candidate, candidate/baseline, baseline/candidate. Every
invocation exited successfully and checked both DREAM answers against OTP:
`ring:run(1000,750000) -> 750` and
`ping_pong_bench:run(300000) -> 300000`. Positive percentages below mean the
candidate regressed; negative percentages mean it improved.

| Pair | Ring total CPU, baseline to candidate | Change | Gen_server total CPU, baseline to candidate | Change |
| --- | ---: | ---: | ---: | ---: |
| 1 | 6.316430 s to 6.220470 s | -1.52% | 33.019570 s to 33.239950 s | +0.67% |
| 2 | 6.320900 s to 6.145580 s | -2.77% | 33.189720 s to 33.229250 s | +0.12% |
| 3 | 6.278750 s to 6.109730 s | -2.69% | 33.613970 s to 33.688540 s | +0.22% |

The median paired ring change was -2.69% in total task-clock, -2.72% in
boot-subtracted task-clock, -2.06% in instructions and -2.78% in cycles. The
median paired gen_server change was +0.22% in total task-clock, +0.22% in
boot-subtracted task-clock, +0.49% in instructions and +0.51% in cycles. The
predeclared gate required at least 5% median paired improvement in whole ring
CPU and no more than 2% gen_server regression. The gen_server condition passed,
but the ring improvement fell short, so the candidate failed the screen and
was deleted. No extra repeat or profile of the candidate followed. The generic
dropped-loan assertion remains on the restored copy path.

The harness SHA-256 is
`b335e2670ed5fffe130c65fa3afdbac03da26b1772523f3f1ef6b5005dad7735`. Fixture
hashes were `ring.beam`
`5c3f840cc004c25d22c144096e336f5b0dc293e651e982bf16cbee7239401c60` and
`ping_pong_bench.beam`
`21cfc2f3fcd02f77805023f2715eb3c52b781e7c6a7afe162819b3dd9a9fb055`. The six
invocation logs, build manifest and paired screen manifest remain outside Git
under
`/home/devuser/dream-main-disk/tmp/luna-graphtrace-tail-a29a9ed8d/`.

## Current generic ring caller capture

After deleting the direct-tail candidate, one frame-pointer capture used the
restored generic runtime at checkpoint `2d37e5d97399fd89c8349e07aa6dfbc3c23deaad`.
The build checkout was `9858897951e20ee74c2fc2f6477c22b24bb27d91`, a docs-only
descendant. It was a default-feature release with only
`RUSTFLAGS='-C force-frame-pointers=yes'`; the preserved binary SHA-256 is
`7b0cc4aeb562ab25e6caef76d63becf6d6173c4a9458008e9fa8d8ab9fcaf0fc`. A single
CPU 2 run used `perf record -F 999 -e cycles:u --call-graph fp` on
`ring:run(1000,750000)`. DREAM and pinned OTP 29.0.5 both returned `750`; the
fixture SHA-256 is
`5c3f840cc004c25d22c144096e336f5b0dc293e651e982bf16cbee7239401c60`.
The capture has 6,169 samples, zero lost samples and approximately
30,987,926,754 event cycles. Its recorded DREAM build ID matches the preserved
binary. The raw data, reports, build manifest and answer log remain outside Git
under `/home/devuser/dream-main-disk/tmp/luna-graphtrace-tail-current-profile-985889795/`.

The sampled libc vector-copy body accounts for 833 samples and 4,181,989,136
period cycles, about 13.5 percent of the full recording's sampled period. In
that vector-copy subset, caller-chain ancestry includes
`commit_owner_local_send_copy` for 44.1 percent of its period,
`RegionSetOwner::with_prepared_resident_graph_copy` for 11.9 percent,
`Process::prepare_running_resident_inbox` for 12.0 percent, and
`settle_running_pending_send` for 0.11 percent. These inclusive ancestry
shares overlap and must not be added. The sampled libc DSO build ID matches
the recorded DSO, and disassembly identifies the sampled addresses as an
unexported AVX-512 vector-copy body. Since libc is stripped, the exact exported
copy API is unresolved.

For the 367 vector-copy samples (1,845,963,714 period cycles) whose stack
contains the direct owner-local send commit, the largest immediate Rust return
frames are `Inbox::prepare_selected_guarded_staged_publication+0x86`
(301.8 million period cycles),
`ActiveBeamResidentScope::with_stopped_send_peer_terms+0x58e` (236.4 million),
`Process::prepare_running_resident_inbox+0x4e2` (201.2 million), and
`PreparedResidentDeliveryBatch::into_owner_local+0x71` (125.7 million). These
frame offsets mark return boundaries in the call chain; they do not assign
sampled cycles to one specific copy instruction. The Inbox path includes a
`memcpy` of `0x4b0` bytes into a stack temporary while preparing the selected
staged entry, and the guarded wrapper copies a `0x4a8`-byte payload. These are
large inline staging and preparation carriers; the message term payload is an
8-byte `ExecutionWord`. The Process frame is after the Inbox preparation
call. The `into_owner_local+0x71` frame is after `try_into_batch`; its separate
visible `0x4e8`-byte copy occurs earlier in that function and is not tied to
these samples by the return-frame data. This capture identifies copy-heavy
preparation and conversion boundaries for follow-up, but estimates no savings
from changing them. It is maintainer performance evidence only.

## Owner-local direct batch screen

The candidate prepares the owner-local same-owner message directly in its
final FIFO batch, avoiding the intermediate typed message batch and delivery
enum conversion ([Inbox constructor](../../../crates/dreamvm-process/src/inbox.rs),
[scheduler commit](../../../crates/dreamvm-sched/src/process_kernel.rs)). Four
focused nextest laws passed before measurement: the direct constructor law,
same-owner root and slot cancellation, owner-local FIFO coalescing and target
revalidation, and the production scheduler copied-front publication fixture.
The selection used `dreamvm-sched/test-observability`; all four selected tests
passed: `owner_local_same_owner_arrival_prepares_its_final_fifo_batch_first`,
`same_owner_arrival_preparation_retains_invisible_roots_and_rejects_stale_slots`,
`owner_local_arrival_revalidates_target_and_coalesces_fifo_batches`, and
`owner_local_copied_front_publishes_before_action_without_passing_an_older_arrival`.

The candidate runtime source was
`1c75a3cf96b3160ad5ebe5fd99d450bb9d04532c`. Its ordinary default-feature
release binary was built from clean checkout
`b623cb53206f5afeb1524131c911b1fefa2737eb`, a docs-only descendant, with no
`RUSTFLAGS`. The build command was
`CARGO_TARGET_DIR=/home/devuser/dream-main-disk TMPDIR=/home/devuser/dream-main-disk/tmp mise exec -- cargo build --release -p dreamvm-cli --bin dreamvm`.
Its SHA-256 is
`b4de3f809b12d310cf9e30c3f42bd2215d14ddc2b8379414714652d3ca95b390` and its
build ID is `d891f6da0af3754b62984a11ef9a8ff246eb4914`. The baseline was the
ordinary default-feature release from
`51a35714d1b4a1e278370f8c09b72bb470707da3`, SHA-256
`9f58d41c8441d5938cf2c23ca660d4318ef7ccea9b0c7aec9cf57e5f58391e82`.

Three paired runs used the unchanged `scripts/perf-counters.sh` harness,
`WORKLOADS='ring gen_server'`, `REPEAT=1`, taskset CPU 2, DREAM's default
configuration, and pinned OTP 29.0.5 with `+S 1:1 +sbwt none`. The invocation
order was baseline/candidate, candidate/baseline, baseline/candidate. Each
invocation exited successfully and the harness matched DREAM to OTP for
`ring:run(1000,750000) -> 750` and
`ping_pong_bench:run(300000) -> 300000`. Positive percentages below mean the
candidate regressed; negative percentages mean it improved. The harness
SHA-256 is
`b335e2670ed5fffe130c65fa3afdbac03da26b1772523f3f1ef6b5005dad7735`. Fixture
SHA-256 values were `ring.beam`
`5c3f840cc004c25d22c144096e336f5b0dc293e651e982bf16cbee7239401c60` and
`ping_pong_bench.beam`
`21cfc2f3fcd02f77805023f2715eb3c52b781e7c6a7afe162819b3dd9a9fb055`.

| Pair | Ring total task-clock, baseline to candidate | Change | Gen_server total task-clock, baseline to candidate | Change |
| --- | ---: | ---: | ---: | ---: |
| 1 | 6.327240 s to 6.294320 s | -0.52% | 34.053890 s to 32.963490 s | -3.20% |
| 2 | 6.379670 s to 6.306300 s | -1.15% | 33.924700 s to 33.127050 s | -2.35% |
| 3 | 6.412230 s to 6.337430 s | -1.17% | 34.257470 s to 33.677060 s | -1.69% |

The median paired ring change was -1.15% in total task-clock, -1.12% in
boot-subtracted task-clock, -0.97% in instructions and -1.19% in cycles. The
median paired gen_server change was -2.35% in total task-clock, -2.35% in
boot-subtracted task-clock, -0.10% in instructions and -2.30% in cycles. The
original performance retention rule required at least 5% median paired
whole-ring CPU improvement and no more than 2% gen_server regression. The
gen_server bound was met, but the 5% ring improvement was not. The user later
allowed retaining a performance-neutral, better design. The cut is retained
for deleting the complete intermediate conversion and clarifying
custody. These workloads showed no regression, but the result does not qualify
a 5% speedup. The harness marked the OTP comparator rows boot-dominated; the
paired criterion uses DREAM's whole-command task-clock. No extra repeats or
profile followed. Raw invocation logs, the focused test log and the build
manifest remain outside Git under
`/home/devuser/dream-main-disk/tmp/luna-owner-local-batch-1c75a3cf/`.

The subsequent shared slot-preparation factoring at `7a56d25a9` passed the
same four focused laws. Its log is
`/home/devuser/dream-main-disk/tmp/luna-owner-local-batch-factoring-focused-20261011.log`.
The timing results above belong to the preserved pre-factoring binary.

## Full boot is a separate expensive subject

The current `erl +S 1 -noshell -eval 'halt(0).'` baseline uses 7.464 B
instructions and 3.290 B cycles. The fresh historical product uses 1.082 B
and 0.431 B; OTP uses 0.715 B and 0.293 B. Current instructions are about
6.9 times the predecessor and 10.4 times OTP.

This subject executes default application boot and the expression evaluator
before halt. Direct `run fib:fib/1` admission follows a different path. The
earlier direct-MFA startup value must not be subtracted here or described as
full runtime boot.

A 999 Hz frame-pointer capture contains 811 samples and distinguishes module
preparation, activation, boot-script execution and code publication. The
boot-script ancestor includes all these descendants; its 74.84-percent share
is not pure BEAM execution. Bundle-provenance hashing is separate from module
compilation. Eval/halt is not a dominant displayed branch.

Autoload and explicit code operations both reach
`commit_code_service_candidates`, with existing-collection key iteration
visible in each branch. `prepare_registration_batch` copies the current
dispatch, exports, function and ETF collections into a successor snapshot.
Old-snapshot retirement follows publication. This is code-publication
preparation, not module-status inspection. The small recording establishes
the mechanism and broad phases, not precise savings or a complete partition.

## Independent numeric work: useful scaling, slower whole commands

The source escript compiles before `main/1` on pinned OTP. Its internal timer
excludes compilation while whole-command measurements include it
(`escript.erl`, `initial_state/1`, OTP 29.0.5). The Rust example uses constructed
IR and explicit home selection. This bounded diagnostic instead uses four
ordinary spawned BEAM workers, each calling the existing compiled
`jit_tailchain:run(100000000)`. Total work stays at 400 million iterations
under one and four schedulers. Every product returns `400000000`.

Three rounds interleave current, historical and OTP products, reversing product
and scheduler-count order on alternating rounds. Both scheduler counts use the
same CPU 0-3 affinity, four distinct physical cores. A monotonic timer spans
spawn through collection inside the VM; it excludes boot but includes worker
admission, coordination and native preparation. Whole-command wall time is
recorded separately. These are normal frozen executables, not the diagnostic
frame-pointer build.

| Product | Worker-span median S1 s | Worker-span median S4 s | S1 / S4 | Whole-command median S1 s | Whole-command median S4 s |
| --- | ---: | ---: | ---: | ---: | ---: |
| Current ordinary default | 0.510 | 0.197 | 2.59 | 1.280 | 0.953 |
| Pre-arc default | 0.582 | 0.367 | 1.58 | 0.817 | 0.605 |
| OTP | 0.407 | 0.104 | 3.93 | 0.489 | 0.185 |

The current worker span beats the historical product at both scheduler counts,
while remaining behind OTP. Whole-command latency regresses at both counts.
The non-worker command time includes boot, coordinator evaluation and shutdown;
full boot independently shows a large regression. This is a concrete benefit
for the restored numeric execution and current placement combination, with
separate command overhead. It does not qualify
message, shared-counter or application scaling, isolate individual changes,
or establish the ideal utilization of each scheduler.

A longer four-worker diagnostic with one billion iterations per worker adds
CPU-tagged user-cycle sampling. The same generated instruction addresses
execute on four distinct scheduler threads across CPU 0-3. This confirms
actual multi-thread/core execution rather than merely a configured scheduler
count. It does not identify exact logical homes or ideal CPU utilization;
OS migration is visible. Its profiled timing is not part of the table.

Reproduce the fixed worker subject with the same staged `jit_tailchain.beam`
and this expression on both products:

```erlang
T0 = erlang:monotonic_time(microsecond),
P = self(),
Ps = [spawn(fun() -> P ! {self(), jit_tailchain:run(100000000)} end)
      || _ <- lists:seq(1, 4)],
Rs = [receive {Pid, R} -> R end || Pid <- Ps],
T1 = erlang:monotonic_time(microsecond),
io:format("~p ~p~n", [lists:sum(Rs), T1 - T0]),
halt(0).
```

Invoke `erl +S 1:1` or `erl +S 4:4`, with `-noshell -pz STAGED_EBIN -eval
EXPRESSION`, pinned to CPU 0-3. OTP additionally uses `+sbwt none`. The broader
fixture directory must not precede kernel modules on the boot code path.

## Broader rig boundaries

Inspection of the maintained scripts identifies useful scope limits:

- `perf-throughput.sh` has hardcoded inputs, no subset selector or deadlines,
  and subtracts a factorial startup control from other subjects. Its comments
  retain historical startup/native assumptions. Use exact selected fixture
  invocations and identify whole-command timings for current research.
- `perf-subsystems.sh` selects rows and preserves comparable answers. Plain
  answer checks have a 120-second deadline; repeated counter and boot legs
  lack one. This campaign applies an outer process-group deadline.
- The binary parser includes field walking, matches, split and list folding.
  It is not a pure bit-match benchmark. A one-pass pilot is boot-dominated;
  smaller diagnostics do not qualify the unchanged 200-pass row.
- ETF deliberately excludes maps despite its introductory source comment.
- Timer churn depends on arming and canceling before a fixed 300 ms deadline.
  Slow setup can change the answer; it is deferred as an attribution subject.
- `counters_add` measures shared-counter contention, not independent compute
  scaling. `parscale.escript` provides a real BEAM worker forest; its Rust
  example separately seeds workers through one explicit scheduler.
- Application latency needs an assembled Tokenboard executable and load
  client. Missing artifacts can trigger builds or prerequisite skips; stock
  CLI success supplies no application coverage.
- Distribution throughput uses an erly RPC client. Its `erpc` mode still uses
  the rex/RPC roundtrip, so it does not measure BEAM heap execution or true
  distributed-spawn semantics.
- Private generated-AOT scripts build a different composition. Their native
  classification does not establish ordinary dynamic-JIT coverage.

## Evidence location

Raw evidence stays outside Git in
`/home/devuser/dream-main-disk/tmp/c1-c3-broader-perf-2026-10-11/`.
`identity.txt` records source and executable identities. The
`subsystems-default-parser1-etf500.log` and
`subsystems-before-parser20-etf500.log` retain ETF reports. The
`subsystems-default-parser20-counters-full.log` and
`subsystems-before-counters-full.log` retain counter reports;
`callext-bif-{default,before}-5m.log` retains the external-BIF control. Matching
`perf-*.command`, `perf-*.output` and `perf-*.exit` files preserve exact
commands, CSV counters, variation and exits through an external forwarding
wrapper.

The separate diagnostic executable and `frame-pointer-build.log` record a
default-feature release with only forced frame pointers. Captures use
`perf record -F 99 -e cycles:u --call-graph fp`, with 999 Hz for short boot.
`{append,etf,counters,boot}-default-fp.*` retain commands' answers, recordings
and leaf/caller reports. The unchanged macro harness uses an external
forwarding wrapper with `ROUNDS=1` and `SCHEDULERS=1`; its rebuilt artifact set
and subsequent no-op preservation checks pass. `macro-default-fp.log` and
`macro-fp-*.{command,data}` retain the diagnostic pair. The rebuild recording
has 4,143 samples and no-op 464, with zero lost samples. These build-flag
diagnostics are not new performance verdicts.

`numeric-scaling.py` is an external bounded orchestration of the existing BEAM
fixture, not a new committed rig. `numeric-scaling.log`, per-leg command/log
files and raw rows preserve the interleaved normal-product timings. The
CPU-tagged recording uses `perf record --sample-cpu -T -F 999 -e cycles:u`;
`numeric-default-s4-cpus-*` retains its samples and thread/CPU summary. An
earlier capture omitted CPU attributes and supports no placement claim.

No runtime, benchmark script, fixture or lock implementation changes occur.
The normal frozen executable remains the product comparator; the warm target's
latest release output is the separate frame-pointer diagnostic build.

## Scoped semantic source loan qualification

The runtime candidate through `0b5c58bc6` retains one lazy physical source
and parent projection cache across comparison root service inside a bounded
scheduler slice. Root views end before holder-vector mutation, and VM wire
identity is refreshed per operation. ExactHash keeps its rooted producer;
both producers use one scheduler progress, admission, and receipt driver.

Fresh Luna review catches an initial hash shortcut that omits descendant-root
and workspace-capacity outcomes. The repaired shared driver restores those
outcomes. Bounded Sol medium review finds no further custody blocker through
`1a24ba04d`, including the real compound-key map iteration fixture. Root review
changes that fixture's oracle setup to fail loudly if pinned OTP is absent.

Focused nextest passes the nested comparison receipt and live-collection
laws, compound-key hash differential, Hybrid order, cross-side duplicate,
shared DAG child, capacity rollback, and distinct-child postcollection laws.
The external log is
`/home/devuser/dream-main-disk/tmp/scoped-semantic-pair-focused-nextest-20261011.log`.
The scheduler library check also passes. These are behavior qualifications;
the bounded paired ETF screen below is the only performance evidence for this
candidate, and it does not establish broader recovery.

### Ordinary ETF paired screen, 2026-10-11

Three interleaved ordinary-release pairs compare the default runtime built
from baseline source `e8773f53d65f410bcb887cd31779f8f571d4ee7c` with the
source-loan runtime at `1a24ba04dc1c443329b3126dd5270f14d1048386`. The
candidate build checkout was the documentation-only descendant
`e98cea6bd22b1f88a141b99683a5ac2b62b6c190`; the later fitting-import source
cut `d571db012` is not in either measured binary. Both builds used default
features, release mode, no `RUSTFLAGS`, and `cargo build --release -p
dreamvm-cli`. The binary SHA-256 values are
`b428dbdf6147ce86c68efe50f4b5bc4ff9542547fc93b28884c93b960b6b762d`
(baseline) and
`563dc00e1762f3b7431e90daab8c64230d03cde02e8df2baa8073b04fd79c9d3`
(candidate).

The unchanged `scripts/perf-subsystems.sh` harness has SHA-256
`3101c3760264c0e915a8fbd69cc7d3245eee1e76abf17b0e3f25e4214e9a6341`; the
unchanged `subsys_etf.beam` fixture has SHA-256
`a861ba008bc490ad6b32f0e757ffe092a7294ec663adaa0ab7cfde1ce380d631`. Each
invocation set `SUBSYSTEM_ROWS=etf_roundtrip`, `ETF_ITERS=500`, `REPEAT=1`,
`CPU_SET_S1=2` and `CPU_SET_S4=0-3`, with the corresponding saved binary and a
separate raw-output directory. Pair order was baseline/candidate,
candidate/baseline, baseline/candidate. The harness compared each plain-run
answer with pinned OTP 29.0.5 before measurement; all six checks matched the
exact answer `{85316,2588744882,true}`. The paired workload is its `+S1` row,
pinned to CPU 2. `CPU_SET_S4=0-3` applies only to the script's `+S4` boot
controls; no `+S4` workload row was measured.

The table shows the raw whole-row DREAM `task-clock:u`, `cycles:u` and
`instructions:u` events, including boot. Positive task-clock change would
mean candidate regression. The task-clock column is CPU time, not wall time.

| Pair | Baseline task-clock ms | Candidate task-clock ms | Change | Baseline raw cycles / instructions | Candidate raw cycles / instructions |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 20,600.41 | 20,273.71 | -1.59% | 104,334,997,529 / 280,144,221,425 | 102,722,477,313 / 275,228,921,638 |
| 2 | 20,628.26 | 20,497.88 | -0.63% | 104,535,233,476 / 280,139,292,586 | 103,857,245,671 / 275,231,633,926 |
| 3 | 20,547.42 | 20,138.17 | -1.99% | 104,119,962,002 / 280,132,179,039 | 102,078,356,770 / 275,223,057,669 |

Median whole-row task-clock was 20,600.41 ms for baseline and 20,273.71 ms
for candidate. The paired task-clock changes ranged from -0.63% to -1.99%,
with sample standard deviation 0.70 percentage points. The median paired
changes were -1.55% for raw cycles and -1.75% for raw instructions. Their
paired ranges were -0.65% to -1.96% for cycles and -1.75% to -1.75% for
instructions. Across the three runs, baseline task-clock ranged from
20,547.42 to 20,628.26 ms; candidate ranged from 20,138.17 to 20,497.88 ms.

The harness's printed instruction and cycle ratios use boot-subtracted
counters, not the raw values in the table. Its rounded net instruction/cycle
values in baseline/candidate order were 272.985/101.252 B and 268.075/99.631 B
in pair 1, 272.980/101.441 B and 268.084/100.785 B in pair 2, and
272.967/101.048 B and 268.069/99.011 B in pair 3. The median CPU change is
below 5%, so this screen establishes no material speedup. It shows a modest
repeated improvement without material regression; the source loan is retained
for its explicit lifetime and shared-service cleanup, not as a broad runtime
recovery claim. No rescue repetitions followed.

Build logs, preserved binaries, six invocation logs and raw perf records remain
outside Git under
`/home/devuser/dream-main-disk/tmp/semantic-pair-etf-screen-20261011/`.

### Fitting-import focused behavior qualification, 2026-10-11

After the ETF screen, six narrow laws passed against the fitting-import source
cut `d571db012`, with the whole-file formatting checkpoint `5dde13a3a` as the
current source. The five `dreamvm-term` laws cover fitting imported builds,
flat-map PID/resource tail sharing, successful fragment copies, byte-tail
replacement, and existing B5 replacement faults. The sixth scheduler law,
`selected_persistent_term_detaches_one_hybrid_cohort_across_major_gc`, covers
Hybrid detach across major collection. The first five passed together; the
scheduler law passed in a separate exact-name invocation. Logs remain outside
Git at
`/home/devuser/dream-main-disk/tmp/scoped-term-import-focused-nextest-20261011.log`
and
`/home/devuser/dream-main-disk/tmp/scoped-term-import-persistent-detach-nextest-20261011.log`.
This qualifies those bounded behaviors only. The import cut was not present in
the paired ETF binaries and has no performance result here.

### Scoped local PID custody screen, 2026-10-11

The three focused real-fixture laws passed on candidate source
`9e1a40653aa94bc8a90f0cdcb85f24574bf64f78`:
`real_scheduler_term_call_ext_completes_effect_once_and_hands_off_once`,
`real_scheduler_term_loop_keeps_canonical_call_ext_in_one_invocation`, and
`real_scheduler_term_control_preserves_compound_return_and_guard_failure`.
The focused log is
`/home/devuser/dream-main-disk/tmp/luna-scoped-term-three-law-9e1a40653-20261011.log`.
These laws qualify the selected effect, loop, and guard behaviors. They are
separate from the independent source reviews and do not constitute macro
acceptance.

Three normal release binaries ran the unchanged `callext_bif` counter row.
The feature-on pre-cut baseline is source
`dd75c7a6e429c726e5a119ab223b41b67fc19115`; the feature-on custody candidate
is source `9e1a40653aa94bc8a90f0cdcb85f24574bf64f78`; the ordinary control is
also from `9e1a40653aa94bc8a90f0cdcb85f24574bf64f78`, with the scoped feature
off. All used `cargo build --release -p dreamvm-cli --bin dreamvm`, Rust
1.95.0, ordinary Cargo release settings, and no `RUSTFLAGS` or
`CARGO_ENCODED_RUSTFLAGS`. The feature-on builds add the direct
`dreamvm-jit-cranelift/scoped-term-control-jit` feature. Baseline, candidate,
and ordinary binary SHA-256 values are respectively
`5c0ed7eb78df6a6a042eca40010a0069828dae3fb67b50c0d775fd88b8dadcee`,
`526a32716b6a4644f001bb752d86b2f49f1874b823b2eaa2dad55d7b02b75b46`, and
`08ea4919728e07e505656dc2b178333d5ab075b5359a2649812e64b21c3087b7`.
The preserved paths are
`/home/devuser/dream-main-disk/tmp/luna-scoped-localpid-screen-20261011/baseline/dreamvm`,
`/home/devuser/dream-main-disk/tmp/luna-scoped-localpid-screen-20261011/candidate/dreamvm`,
and
`/home/devuser/dream-main-disk/tmp/luna-scoped-localpid-screen-20261011/ordinary/dreamvm`.

The unchanged `scripts/perf-counters.sh` has SHA-256
`b335e2670ed5fffe130c65fa3afdbac03da26b1772523f3f1ef6b5005dad7735`; the
unchanged `callext_bif_loop.beam` has SHA-256
`b58b464958df29151758a0b83cdab7d85346e6ea07053d6bf91c8af70439ed04`.
Every invocation used `CALLEXT_BIF_N=5000000`, `WORKLOADS=callext_bif`,
`REPEAT=1`, taskset CPU 2, and the corresponding preserved binary. The run
order was baseline, candidate, ordinary; candidate, ordinary, baseline;
ordinary, baseline, candidate. This places the ordinary control last, middle,
and first across the three rounds while preserving baseline/candidate pair
orders AB, BA, AB. Pinned OTP 29.0.5 ran with `+S 1:1 +sbwt none`; all nine
harness correctness comparisons passed with exact answer `[0]`.

Each invocation used this command, with `SAVED_BINARY` set to the saved
executable path listed above:

```console
taskset -c 2 env TMPDIR=/home/devuser/dream-main-disk/tmp DREAM_CLI_BIN="$SAVED_BINARY" CALLEXT_BIF_N=5000000 REPEAT=1 WORKLOADS=callext_bif bash scripts/perf-counters.sh
```

The table records the whole-row DREAM task-clock, boot-subtracted net
task-clock, and the harness-reported boot-subtracted instructions and cycles.
Task-clock includes VM boot. Instruction and cycle values follow the harness
display precision of 0.001 billion.

| Round | Role | Total task-clock s | Net task-clock s | Net instructions B | Net cycles B |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 | Baseline | 17.712420 | 17.620690 | 231.147 | 90.216 |
| 1 | Candidate | 13.599340 | 13.504860 | 206.695 | 69.185 |
| 1 | Ordinary | 5.785590 | 5.692130 | 77.724 | 29.258 |
| 2 | Candidate | 13.868200 | 13.778200 | 206.685 | 70.597 |
| 2 | Ordinary | 5.774080 | 5.682510 | 77.779 | 29.201 |
| 2 | Baseline | 17.791060 | 17.699050 | 231.137 | 90.642 |
| 3 | Ordinary | 5.706560 | 5.614350 | 77.724 | 28.849 |
| 3 | Baseline | 17.725120 | 17.632020 | 231.137 | 90.317 |
| 3 | Candidate | 13.663960 | 13.573160 | 206.685 | 69.534 |

Negative paired changes mean the candidate used less CPU than the feature-on
baseline. The three baseline-to-candidate total task-clock changes were
-23.22%, -22.05%, and -22.91%, with a median of -22.91%. Median paired changes
were -23.02% for net task-clock, -10.58% for net instructions, and -23.01%
for net cycles. Across the pairs, total task-clock changes ranged from
-23.22% to -22.05%, net task-clock from -23.36% to -22.15%, net instructions
from -10.58% to -10.58%, and net cycles from -23.31% to -22.11%.

Median total task-clock was 17.725120 s for the feature-on baseline,
13.663960 s for the candidate, and 5.774080 s for the same-source ordinary
control. The candidate used 2.366 times the ordinary control's total
task-clock, so the ordinary-workload 20% promotion threshold is not met and
the scoped feature remains default-off. The candidate's measured reduction
against the pre-cut feature-on baseline is recorded separately from that
promotion decision. Relative to the median ordinary control, candidate total
and net task-clock were +136.64% and +138.86%; net instructions were +165.92%
and net cycles were +138.12%. Retention for clearer PID identity custody is a
design decision, not a claim that the feature beats the ordinary product.

The script flags its OTP side as boot-dominated at this 5M input. The paired
DREAM task-clock comparison remains the stated evidence; no larger run or
rescue repetition was added. Build logs, preserved executables, and all nine
invocation logs remain outside Git under
`/home/devuser/dream-main-disk/tmp/luna-scoped-localpid-screen-20261011/`.

### Current Mix no-op startup caller capture, 2026-10-11

One default-feature release build at checkout
`ab23b7fe6667bdf48eb6f7d9868055bac9322323` used ordinary Cargo release
settings plus `RUSTFLAGS='-C force-frame-pointers=yes'`. The runtime source
was `9e1a40653aa94bc8a90f0cdcb85f24574bf64f78`. Its saved executable has
SHA-256 `ed497723ae793ea344777ccf66686b30cfc9f2f87a1e5c9d22e2bac500b8f869`
and ELF BuildID `1e46c4735e896a51616d4289f97248a2b8980aeb`. Rust symbols
resolve from the ELF symbol table. Cargo release defaults strip DWARF debug
information; this is not an unstripped debug build.

The unchanged `scripts/perf-macro.sh` has SHA-256
`50394c0700dd808ccd2805c1d84c53d7f36cb1d1225e66aff0058373b3c81a0f`. One
round with one scheduler ran the pinned Plug Bandit fixture. An external
wrapper verified both Mix subjects were exactly `mix compile --verbose`,
passed the setup compile unprofiled, and recorded only the second compile
with `perf record -F 99 -e cycles:u --call-graph fp` on CPU 2. The setup
rebuild passed the harness's expected-module checks. The profiled no-op
compiled zero source files, and its three-row application ebin manifest
matched the before-capture manifest. The harness completed successfully. No
timing comparison is drawn from this one-round run.

The no-op profile contains 394 `cycles:u` samples and zero lost samples, with
an approximate event count of 19.87 billion. Its largest self rows are
`LiveB5Source::rewrite_execution_word` (6.89%), unresolved libc addresses
(5.14% and 3.60%), `origin_index::Index::remove` (2.57%),
`Task::with_lexical_semantic_workspace_slot` (2.32%),
`Dispatcher::run_slot` (2.32%), allocator deallocation (2.29%), and
`Dispatcher::dispatch_instr` (2.04%). These are sampled instruction locations,
not exclusive operation totals for the full workload.

The inclusive callchains identify several distinct startup paths. The
lexical semantic workspace path is 29.84% inclusive and runs through
`ProcessBifCtx::with_lexical_semantics`, the native-term dispatcher, and
`Dispatcher::dispatch_instr` (14.87% within that nested path). Non-send
materialization is 12.09% inclusive; its ETS settlement branch is 9.30%,
including `advance_ets_match_candidate` at 7.51% and trace-match capacity
reservation at 5.18%. Writable term construction is 7.69% inclusive and
passes through `RegionSetOwner::prepare_term_build_candidate`; its nested
`LiveB5Source::rewrite_execution_word` path is 5.11%. This is append/build
relocation, not a measured collection path. Yielding-BIF resumption is 6.65%
inclusive. The separate boot-script caller is 11.71%. Smaller visible paths
include same-VM owned-term inbox import (about 1.02%) and module-literal
materialization (about 0.26%). These inclusive shares overlap by ancestry and
must not be summed. The sparse profile does not establish invocation counts
or a precise recoverable share for any caller.

No changed-bucket code-publication operation was separately visible in this
capture, so its current cost remains unmeasured here. The absence of a
publication symbol does not prove that publication is cheap. Raw
data, reports, wrapper logs, build identity, and manifests remain outside Git
under
`/home/devuser/dream-main-disk/tmp/luna-current-mix-noop-fp-ab23b7fe6/`.

### ETS object index-storage reuse screen, 2026-10-11

The selected ETS change retains one completed object compiler's index
allocations for the next candidate, after matching has finished and only when
the compiled object has no other owner. The focused compiler law verifies
reuse and shared-object refusal. The real fixture covers a large compound
binding followed by a smaller one and verifies both returned values after the
table is deleted.

The default release candidate was built with ordinary Cargo release settings,
Rust 1.95.0, and no `RUSTFLAGS` or `CARGO_ENCODED_RUSTFLAGS`. It was measured
against the saved ordinary release binary from before the reuse change. The
implementation changes in the measured candidate are confined to
`dreamvm-ets/src/selected_trace_match.rs` and `dreamvm-interp/src/lib.rs`; the
other candidate changes are the fixture, test, and scope documentation.
Baseline source is `9e1a40653aa94bc8a90f0cdcb85f24574bf64f78`, with executable
SHA-256 `08ea4919728e07e505656dc2b178333d5ab075b5359a2649812e64b21c3087b7`.
Candidate source is `cba68ef2d0976d443f50b2e9ee6bb056073ab2b2`, with executable
SHA-256 `52c35232aac4963c670e5485299a0297aa46b02f1797ca49af252214f31cd5fe`.
The later shared-writable COW change is absent from both measured binaries.

The unchanged `scripts/perf-macro.sh` has SHA-256
`50394c0700dd808ccd2805c1d84c53d7f36cb1d1225e66aff0058373b3c81a0f`. It ran
the committed Plug Bandit fixture with one scheduler, pinned to CPU 2, for
three interleaved baseline/candidate pairs in `B C / C B / B C` order. Each
macro invocation used one round. An external forwarding wrapper accepted only
the exact DREAM command `mix compile --verbose`, checked that its first call
was the rebuild and its second call was the no-op, and wrote
`task-clock:u`, `cycles:u`, and `instructions:u` counters to separate files
outside Git. It forwarded setup, OTP, and the distinct boot proxy without
counter collection. Every recorded event was counted at 100 percent.

The table gives user CPU counters for the whole DREAM command. `B` means the
saved baseline, `C` the candidate, and counter totals are in billions except
for task-clock, which is in seconds.

| Pair | Rebuild task-clock B/C | Rebuild cycles B/C | Rebuild instructions B/C | No-op task-clock B/C | No-op cycles B/C | No-op instructions B/C |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1, B C | 39.884 / 39.543 | 200.972 / 199.400 | 444.407 / 438.262 | 4.031 / 3.513 | 20.276 / 17.629 | 45.698 / 41.292 |
| 2, C B | 40.033 / 39.432 | 201.923 / 198.867 | 444.434 / 438.188 | 4.009 / 3.509 | 20.163 / 17.592 | 45.701 / 41.296 |
| 3, B C | 40.023 / 39.392 | 201.620 / 198.515 | 444.457 / 438.195 | 4.015 / 3.523 | 20.138 / 17.652 | 45.717 / 41.295 |

| Row | Task-clock median paired change (range) | Cycles median change | Instructions median change | Harness elapsed median change |
| --- | ---: | ---: | ---: | ---: |
| Rebuild | -1.50% (-1.58% to -0.86%) | -1.51% | -1.41% | -1.51% |
| No-op | -12.47% (-12.85% to -12.27%) | -12.75% | -9.64% | -12.36% |

The authorized two-percent median task-clock regression bound was not reached
for either row. This screen shows no material regression in this Mix workload;
the smaller task-clock values are not a general speedup claim. No numerical
speedup threshold was set for this safe storage-reuse change, and no repeat
was added to amplify the result.

The macro uses pinned OTP 29.0.5 to provision and compile the fixture, then
checks the expected source compilation count, exact generated module filename
set, zero-source no-op, and unchanged DREAM no-op artifact manifest. It does
not require DREAM and OTP BEAM files to have identical bytes; this is a bounded
performance screen, while the real ETS fixture and CLI differential laws
provide the behavior oracle. All six macro invocations completed successfully.

The candidate build log, saved binaries, forwarding wrapper, per-invocation
macro logs, exact counter files, and campaign manifest remain outside Git at
`/home/devuser/dream-main-disk/tmp/luna-ets-index-recycle-mix-screen-cba68ef2d-20261011/`.
The focused test and fixture-provenance logs remain at
`/home/devuser/dream-main-disk/tmp/ets-match-index-recycle-20261011/`.

### Active writable COW behavior qualification, 2026-10-11

The bounded `dreamvm-term` selection covers fitting shared appends, fallback
copying when a shared backing has enough capacity, relocation before
infallible mutation, and stale or pinned fallback behavior. Three laws passed
in one focused run. The shared-current law initially exposed a test-fixture
error: its byte-aligned 520-bit windows used `BitBinary` headers. After the
fixture used canonical `Binary` headers, that law passed separately. No
production source changed between those runs.

The existing real-bytecode law
`private_append_retires_vm_and_detached_result_allocations` also passed. It
checks writable-binary allocation lifetime across VM retirement and detached
result use. This qualification is limited to these selected paths; no broad
interpreter oracle matrix was run. No performance measurement was taken for
the COW path because its caller activity has not been attributed.

The shared-current law also passed strict-provenance Miri using
`nightly-2026-01-19` and `MIRIFLAGS=-Zmiri-strict-provenance`. Narrow Clippy
checks passed with `-D warnings` for both `dreamvm-term --lib --tests` and
`dreamvm-ets --lib --tests`.

The focused test logs remain outside Git at
`/home/devuser/dream-main-disk/tmp/luna-term-cow-fit-tests-20261011/`. Miri
output is at
`/home/devuser/dream-main-disk/tmp/luna-shared-cow-miri-20261011/miri.log`;
the term and ETS Clippy logs are at
`/home/devuser/dream-main-disk/tmp/luna-cow-lint-20261012/`.

### Independent writable-copy tail qualification, 2026-10-12

The non-current writable-source branch copies the source window and append
payload into an independent epoch-one writer. Its sealed singleton plan now
uses the existing stopped tail transaction when the new direct words and
typed record fit, preserving the original roots instead of replacing the
complete B5 owner. Generic active-writer tail admission remains unchanged.
A capacity or layout miss still uses the complete-root replacement path.

The new law retains an inline binary and a resident tuple pointing to it,
then appends a partial byte. It verifies the original bytes and tuple child,
unchanged owner identity, absent rewritten roots, exact result extent and
binary charge. Its first run failed during tuple setup because that setup
already fitted in place; the test now preserves the original source when
tuple construction returns no rewritten roots. The corrected law passed,
as did the existing shared-current, relocation/fault and stale/pinned laws.

The existing real-bytecode private-append allocation law passed, covering
`writable_binary:build/1` and collection during construction. It is regression
coverage, not proof of activity in the new seeded-copy branch. The new owning
law also passed strict-provenance Miri on `nightly-2026-01-19`. Independent
Luna and bounded Sol custody reviews found no publication or failure-atomicity
blocker. No performance result follows from these behavioral checks.

Raw outputs remain outside Git under `/home/devuser/dream-main-disk/tmp/`:
`luna-seeded-tail-term-20261012.log`, `luna-seeded-tail-law-20261012.log`,
`luna-seeded-tail-private-append-20261012.log`, and
`luna-seeded-tail-miri-20261012.log`.

### Seeded writable-tail integrated Mix screen, 2026-10-12

The fixed screen compares the integrated active-writer COW and seeded-tail
cuts with the saved ordinary ETS candidate. The candidate runtime source is
`2a6057dfff766014dc87781d2e88f8751053504b`; the baseline runtime source is
`cba68ef2d0976d443f50b2e9ee6bb056073ab2b2`. The candidate build began at
checkout `0b5fa9878171e0a3699db138d317aacfc1f0f0f9`. Documentation-only
commits advanced the checkout to `ec1588ea5acad3942c732f39417d799c129b1b6b`
by artifact capture. There are no crate-source differences from the candidate
runtime source through that capture checkout.

Both saved binaries use Rust 1.95.0 and default features with ordinary release
settings and no `RUSTFLAGS` or `CARGO_ENCODED_RUSTFLAGS`. The candidate has
SHA-256 `d6aa5dce424dd1742e1a22a28fba38f205862dcea3201a47b94161cfa9fff030`
and ELF Build ID `d06f72fc7b3fca83a75d162acfca2a12f6a22b83`. The baseline
has SHA-256
`52c35232aac4963c670e5485299a0297aa46b02f1797ca49af252214f31cd5fe` and
ELF Build ID `2b54bb311513b9894f8abdc1c676311e1ea3cab5`.

The unchanged `scripts/perf-macro.sh` has SHA-256
`50394c0700dd808ccd2805c1d84c53d7f36cb1d1225e66aff0058373b3c81a0f`. The
screen used three interleaved pairs, `B C / C B / B C`, with one round, one
scheduler, CPU 2 affinity, and pinned OTP 29.0.5. The existing forwarding
wrapper accepted only the exact DREAM command `mix compile --verbose` and
recorded user `task-clock`, cycles, and instructions for each complete rebuild
or no-op command. Setup, OTP runs, and the separate boot proxy did not receive
counters. The wrapper records at 100 percent for each event on every run.

The table reports whole-command user counters. `B` is the saved baseline and
`C` is the candidate. Task-clock is in seconds; cycles and instructions are in
billions.

| Pair | Rebuild task-clock B/C | Rebuild cycles B/C | Rebuild instructions B/C | No-op task-clock B/C | No-op cycles B/C | No-op instructions B/C |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1, B C | 39.339 / 37.531 | 198.303 / 189.108 | 438.226 / 397.864 | 3.498 / 3.215 | 17.558 / 16.063 | 41.295 / 34.918 |
| 2, C B | 39.264 / 37.511 | 198.017 / 189.083 | 438.241 / 397.898 | 3.500 / 3.222 | 17.565 / 16.132 | 41.286 / 34.909 |
| 3, B C | 39.363 / 37.546 | 198.458 / 189.301 | 438.239 / 397.882 | 3.508 / 3.220 | 17.569 / 16.117 | 41.300 / 34.918 |

| Row | Task-clock median paired change (range) | Cycles median paired change | Instructions median paired change | Harness elapsed median paired change |
| --- | ---: | ---: | ---: | ---: |
| Rebuild | -4.60% (-4.62% to -4.46%) | -4.61% | -9.21% | -4.59% |
| No-op | -8.09% (-8.23% to -7.93%) | -8.26% | -15.45% | -7.94% |

Paired changes use each candidate and baseline invocation in its declared
pair; the medians are not ratios of independent medians. Negative changes
mean lower candidate counters. Neither row regressed against the two-percent
median task-clock bound. This bounded screen measured the two integrated term
cuts together, so it does not attribute the changes to the seeded-tail branch
alone. No broader speed claim follows from this fixed Mix workload.

Every run checked the expected two source compilations and generated module
filename set, plus a no-op with zero compiled sources and an unchanged DREAM
artifact manifest. The harness does not require DREAM and OTP BEAM files to
have identical bytes; its checks are workload and artifact-set checks, while
the focused term laws and real `writable_binary:build/1` law above provide
separate behavior evidence. No-op and rebuild CPU totals cover the complete
DREAM command. The elapsed column is secondary. The boot proxy is a different
subject and is not subtracted.

The candidate build log, build manifest, both saved binaries, wrapper,
per-invocation harness logs, perf-stat files, and fixture hashes remain
outside Git under
`/home/devuser/dream-main-disk/tmp/luna-seeded-tail-mix-screen-2a6057dff-20261012/`.

### Current ring send and receive caller capture, 2026-10-12

One frame-pointer capture of the preserved ordinary release executable
returned `750` for `ring:run(1000,750000)`. `perf` recorded 6,322
`cycles:u` samples and reported zero lost samples. The captured executable
resolved to Build ID `1e46c4735e896a51616d4289f97248a2b8980aeb`, matching
SHA-256 `ed497723ae793ea344777ccf66686b30cfc9f2f87a1e5c9d22e2bac500b8f869`.
It was built at checkout `ab23b7fe6667bdf48eb6f7d9868055bac9322323`
from runtime source `9e1a40653aa94bc8a90f0cdcb85f24574bf64f78`, with
ordinary release settings, default features, and frame pointers enabled for
attribution. That saved runtime includes the direct owner-local batch path;
this capture is not a timing comparison or a profile of later ETS and
writable-binary changes.

The same committed `ring.beam` was run separately on pinned OTP 29.0.5 with
the same arguments and returned `750`. Its SHA-256 is
`5c3f840cc004c25d22c144096e336f5b0dc293e651e982bf16cbee7239401c60`.
The OTP command and result are recorded in
`/home/devuser/dream-main-disk/tmp/luna-ring-directbatch-caller-profile-20261012/otp-ring-oracle.log`.

The sampled send path runs from `Dispatcher::op_send` through
`finish_or_request_selected_send`,
`ResidentOps::try_fitting_owner_local_send`, and
`commit_owner_local_send_copy`. Its call graph contains a graph-copy branch
through `with_prepared_resident_graph_copy` at 11.64 percent inclusive and a
same-owner front-publication branch through `publish_same_owner_message_front`
at 7.94 percent inclusive. Both are nested under the send continuation and
must not be added. The receive-removal path is separate:
`op_remove_message`, `try_remove_tokenless_current_receive`,
`commit_prepared_resident_receive_payload_from`, then
`Inbox::commit_resident_receive_candidate`, whose self share is 0.20 percent.
These are attribution samples from one short run, not stable cost estimates
or evidence of a CPU gain. Raw data and reports remain outside Git under
`/home/devuser/dream-main-disk/tmp/luna-ring-directbatch-caller-profile-20261012/`.

### Direct Inbox ring and gen_server screen, 2026-10-12

The owner-local direct Inbox change passed four focused laws:
`owner_local_same_owner_arrival_prepares_its_final_fifo_batch_first`,
`same_owner_arrival_preparation_retains_invisible_roots_and_rejects_stale_slots`,
`owner_local_self_send_round_trips_without_installing_ingress`, and
`owner_local_direct_inbox_keeps_empty_frontier_and_older_arrival_order`.
The first three process and scheduler laws passed in one selection. The new
real scheduler law passed after a test-only correction to its post-drain
Action expectation. Its pre-drain assertion checks that an older arrival or
trace work retains the Action.

Fresh Luna review confirmed the production eligibility conditions: the CLI
has one persistent Scheduler, the withdrawn peer excludes competing direct
producers, and `RoutesDisabled` plus the absent arrival owner prevents
bypassing older arrivals. Sol medium review found no custody or concurrency
blocker. It verified admission of Inbox, root, bookmark, and trace credit
before copy; stopped peer and heap loans protect temporary root custody; tail
installation and publication allocate nothing; and the published flag and
original Action preserve accepted delivery when restoration refuses or
panics. A declined graph copy goes through ordinary fallback without another
borrowed copy. These reviews do not establish a speedup or workspace
acceptance.

Affected `dreamvm-process` and `dreamvm-sched` library Clippy passed with
`test-observability` and `-D warnings`. The typed hidden refusal error
replaced a unit error for the fallible arrival storage constructor. The
11-argument helper has a narrow lint allowance, and the fallback uses `?`.
No broader lint or test sweep was run.

The fixed screen compared normal release binaries with default features and
no `RUSTFLAGS`: baseline runtime source
`2a6057dfff766014dc87781d2e88f8751053504b`, SHA-256
`d6aa5dce424dd1742e1a22a28fba38f205862dcea3201a47b94161cfa9fff030`; and
candidate runtime source `5d94c2c56cc205e1a1bada1e506e4b9899da985c`,
built at docs-only checkout `2e986f593e5dc2b66de79ca0e634cce3a1234266`,
SHA-256
`ba1f1de2609f0046a0c5f8f8ad2eb50a26b008cade296dfcf7d09a82eeecf9d3`.
The candidate ELF Build ID is
`0b64584f52533665baa3cb93b51679bcd758dc12`.

Three paired runs used CPU 2, `REPEAT=1`, and `WORKLOADS='ring gen_server'`
in baseline/candidate, candidate/baseline, baseline/candidate order. Ring
ran `ring:run(1000,750000)` and ping-pong ran
`ping_pong_bench:run(300000)`. All six invocations matched pinned OTP
29.0.5 answers: `750` and `300000`, respectively, with OTP `+S 1:1
+sbwt none`. The task-clock, cycle, and instruction counters below are
whole-command DREAM raw counters, not boot-subtracted values. Negative
candidate changes mean lower counters.

| Workload and counter | Pair 1 | Pair 2 | Pair 3 | Paired median |
| --- | ---: | ---: | ---: | ---: |
| Ring task-clock | -9.90% | -9.80% | -9.93% | -9.90% |
| Ring cycles | -10.12% | -10.03% | -10.10% | -10.10% |
| Ring instructions | -11.41% | -11.43% | -11.45% | -11.43% |
| gen_server task-clock | -1.76% | -3.42% | -0.52% | -1.76% |
| gen_server cycles | -1.80% | -3.52% | -0.32% | -1.80% |
| gen_server instructions | -1.05% | -1.08% | -1.09% | -1.08% |

The median paired whole-command task-clock improves 9.90% for ring. The
gen_server median is also lower and stays within the two percent bound for
calling a result materially regressive. This evidence covers these workloads
and the owner-local Inbox change; it is not a full BEAM compatibility claim
or restoration of a historical performance ceiling.

The tracked harness was `scripts/perf-counters.sh`, SHA-256
`b335e2670ed5fffe130c65fa3afdbac03da26b1772523f3f1ef6b5005dad7735`. An
external copy changed only its cleanup trap to preserve raw perf-stat CSVs;
that copy has SHA-256
`d025cf84cde343b43097b8413f51dce79faa09d35034ed3cee6ef21214b5425c`.
The external manifest records commands, settings, and binary identities.
Build logs, saved binaries, all six invocation logs, and raw CSVs remain
outside Git under
`/home/devuser/dream-main-disk/tmp/luna-ring-direct-inbox-screen-5d94c2c56-20261012/`.

### Native remote trace publication barrier qualification, 2026-10-12

The focused JIT trace selection passed both
`real_scheduler_native_remote_trace_route_interrupt` and the existing
`real_scheduler_native_trace_interrupt` with `execution-word-jit`. The
scheduler trace link-inheritance laws passed with `test-observability`, the
`fprof_call_graph_counts_match_otp` real-beam differential passed against the
pinned OTP, and the trace owner receipt law passed. The first link-inheritance
compile omitted `test-observability`, which supplies its test-only mailbox
helper; the corrected feature composition passed both selected laws.

A one-file counterfactual restored only `process_kernel.rs` to its parent
version and reran the new remote-route law. It failed at the expected
`completed live tracee-row publication advances the original epoch` assertion.
The current `process_kernel.rs` was restored byte-for-byte afterward, and the
worktree was clean. This confirms that the new publication barrier is required
for this law; it is not a broader trace or performance qualification.

The first exact JIT library Clippy pass used default features and the direct
`scoped-term-control-jit` feature, both with `-D warnings`. Each found the same
14 interpreter diagnostics: three `too_many_arguments`, two
`needless_option_as_deref`, four `needless_borrow`, and one each of
`match_like_matches_macro`, `type_complexity`, `len_without_is_empty`,
`result_unit_err`, and `collapsible_if`. The narrow repair removed redundant
borrows and dereferences, used `matches!`, documented the three loan helpers'
explicit inputs, and made module-dispatch preparation failures typed. The next
pass exposed one scheduler `explicit_auto_deref`; its single redundant deref
was removed. Both exact configurations then passed with `-D warnings`.
No broader lint or test sweep was included.

Nextest and Clippy logs, the parent-source snapshot, restored-source hash, and
counterfactual manifest remain outside Git under
`/home/devuser/dream-main-disk/tmp/luna-trace-route-tests-20261012/`.
The final green Clippy logs are `jit-clippy-default-final.log` and
`jit-clippy-scoped-final.log` in that directory.

### Scoped counter-loop qualification, 2026-10-12

Three focused `dreamvm-native-code` unit laws passed. The product identity
law checked ABI 3.2, artifact tag 5, and continued rejection of tag 4. The
persistent-key law checked its separate plan and layout commitments and
canonical decoding. The legacy-role law injected each new counter-loop role
into a legacy manifest and confirmed rejection by both graph validators and
complete legacy validation. Fresh Luna review confirmed the legacy
foreign-role boundary. The selected command was
`cargo nextest run -p dreamvm-native-code --lib` with
`product::tests::historical_product_retains_its_artifact_identity`,
`artifact::tests::scoped_counter_loop_key_has_its_own_product_commitments`,
and `manifest::tests::legacy_product_rejects_scoped_counter_loop_roles`.
Three tests passed and 77 were skipped.

These laws qualified the persistent identity and role boundary only. They did
not qualify counter-loop execution, runtime admission, performance, or the
product as a whole. The focused test log remains outside Git at
`/home/devuser/dream-main-disk/tmp/luna-counter-loop-product-identity-20261012/nextest.log`.

The source-plan producer's narrow library compile and two fixture-backed laws,
`maintained_counter_loop_seals_complete_source_and_virtual_frame` and
`counter_loop_rejects_wrong_function_or_arithmetic_identity`, also passed.
Both load the committed `subsys_counters` BEAM; two tests passed and 31 were
skipped. The compile exposed that `dreamvm_ir::BifRef` is private, so the plan
API used the canonical `dreamvm_term::BifRef` type through a direct dependency.
These checks qualified source-plan construction from that fixture only. They
did not exercise generated code, runtime admission, execution, or performance.
The library check and focused test logs remain outside Git under
`/home/devuser/dream-main-disk/tmp/luna-counter-loop-statepoint-20261012/`.

The scheduled runtime attempt was recorded at checkpoint `d80ccd27e`. Its
ordinary control returned `{1, 8, 8}`. The candidate raised
`MalformedLexicalOperand` at BEAM instruction 47 on `Move X1 -> Y0`, before any
selected `counters:add/3` callsite event. Entry events were not instrumented, so
the result does not establish whether generated entry was reached. The earlier
identity and source-plan checks did not prove runtime execution. The semantic
gate failed; no CPU comparison or CPU claim followed. The ABI 3.2 product and
source plan were deleted; see
[ADR 0054](../../decisions/0054-scoped-term-control-native-product.md). The
focused diagnostic remains outside Git at
`/home/devuser/dream-main-disk/tmp/nextest-counter-loop-scheduler-d80ccd27e.log`.

### Current default Mix rebuild caller profile, 2026-10-12

The first of two `mix compile --verbose` invocations rebuilt the Plug Bandit
fixture from an empty application ebin. Only that rebuild was recorded, on CPU
2 with `perf record -F 99 -e cycles:u --call-graph fp`; the profile contains
about 3K samples and zero lost samples. The second invocation was an unprofiled
no-op, compiled no source files, and left the rebuild manifest unchanged. This
is a caller profile, not a CPU comparison. The default build used
`RUSTFLAGS='-C force-frame-pointers=yes'`, with the integer native product on
and `scoped-term-control-jit` off. Source checkout was
`63ba02d99087f2322f8cc83bc812ceda1dea6f35`, Rust was 1.95.0, and the executable
Build ID was `6041c1ce4ec751a40298385f33121046694b1aa1`.

The current profile attributes 7.11% inclusive to
`Dispatcher::try_settle_lexical_map_update`, with nested shares of 6.23% for
`drive_map_update_settlement` and 3.29% for
`start_or_resume_flat_map_update_point`. The get-map settlement entry is
2.97%, with 2.55% in its nested settlement; selected equality is 4.71%, with
4.57% in shared selected equality. Non-send materialization is 3.74%; its ETS
settlement branch is 1.82%, including a 0.99% imported-term installation path,
0.91% in multi-fragment heap-copy preparation, and 0.55% in relocated direct
space initialization. These inclusive shares overlap by ancestry and are not
additive. The enclosing lexical workspace and dispatcher frames account for
about 47% inclusive in `ProcessBifCtx::with_lexical_semantics` and
`run_dispatcher_with_native_term_entry` (47.59% and 47.48%). The full lexical
workspace slot is 51.40%. These are enclosing attribution frames, not factory
cost.

The capture shows substantial current lexical semantic processing. The
smaller nested copy and installation path does not by itself support another
fit-specific recipe. See the [structural review](../c1-c3-structural-review.md)
for the existing workload priorities. Raw reports, executable, and capture
metadata remain outside Git under
`/home/devuser/dream-main-disk/tmp/luna-current-mix-rebuild-fp-63ba02d99-20261012/`.

### Optimistic resident semantic-pair completion screen, 2026-10-12

The normal release baseline was source `c371d8e163b065a29b77ea76e3a0cf6dddf3075a`,
binary SHA-256 `9041220780a3c4163c0923063e54dac753eb0510c1eeb806320c7fac69dbc0df`,
Build ID `3cb74be701807f4fe560c8ab571c860ec68f1237`. The candidate was source
`41b30fb0f6cc589bc58631c0a6f9df9d8ef46d0c`, binary SHA-256
`e1bed0be39e491ca7d9048d2b7ca668750c115e002344c045703632fb30c612b`, Build ID
`b0e9aba5e1529a8c52949dc2b1d62e66c6fb98fe`. Both use the default release
profile and features, with `RUSTFLAGS` and `CARGO_ENCODED_RUSTFLAGS` unset.

Three paired invocations used CPU 2, `ROUNDS=1`, `SCHEDULERS=1`, in
baseline/candidate, candidate/baseline, baseline/candidate order. The tracked
harness `scripts/perf-macro.sh` has SHA-256
`50394c0700dd808ccd2805c1d84c53d7f36cb1d1225e66aff0058373b3c81a0f`. An
external forwarding wrapper with SHA-256
`1d9aca77bf9e3a0478dea7b829c6401228d09667320f477e365d0e3b764d535a` recorded
whole-command `task-clock:u`, `cycles:u`, and `instructions:u` for the exact
DREAM `mix compile --verbose` rebuild and no-op commands. Other harness work,
including the OTP and boot checks, ran unchanged and was not subtracted.
Negative values below mean lower candidate counters relative to baseline.

| Workload and counter | Pair 1 | Pair 2 | Pair 3 | Paired median | Range |
| --- | ---: | ---: | ---: | ---: | ---: |
| Rebuild task-clock | -0.55% | -0.84% | -0.89% | -0.84% | -0.89% to -0.55% |
| Rebuild cycles | -0.68% | -0.90% | -0.93% | -0.90% | -0.93% to -0.68% |
| Rebuild instructions | +0.02% | +0.05% | +0.03% | +0.03% | +0.02% to +0.05% |
| No-op task-clock | -1.16% | -0.99% | -0.69% | -0.99% | -1.16% to -0.69% |
| No-op cycles | -1.13% | -1.34% | -0.88% | -1.13% | -1.34% to -0.88% |
| No-op instructions | +0.04% | +0.01% | +0.02% | +0.02% | +0.01% to +0.04% |

All six invocations passed the pinned OTP 29.0.5 and artifact checks. Every
rebuild produced the OTP-provisioned application artifact set and expected
source compile count. Each no-op compiled no source and preserved the
preceding app manifest byte-for-byte. The factorial boot proxy also exited
successfully; it is a separate subject. Focused behavioral coverage included
`selected_resident_lexical_pair_uses_local_roots_then_promotes_partial_cursor`
and the existing scheduler laws
`selected_compare_fixture_matches_beam_equivalent_equality`,
`selected_nested_hybrid_comparison_accounts_semantic_slice_receipts`,
`selected_nested_hybrid_comparison_survives_collection_while_pair_is_live`,
and `compare_cases_match_pinned_otp`. The targeted interpreter Clippy run with
`scoped-term-control-jit,test-observability` passed with `-D warnings`. Fresh
Luna review accepted the source with no charge, role, GC, or cursor blocker.

The sub-one-percent rebuild task-clock change and near-flat instruction counts
do not establish meaningful structural CPU recovery. The completion design is
retained with no material regression. Full harness output, perf CSVs, manifests,
and saved binaries remain outside Git under
`/home/devuser/dream-main-disk/tmp/luna-optimistic-semantic-pair-mix-screen-41b30fb0f-20261012/`.

### Resident semantic-pair reader screen, 2026-10-12

This follow-on compared the saved normal release at source
`41b30fb0f6cc589bc58631c0a6f9df9d8ef46d0c` (binary SHA-256
`e1bed0be39e491ca7d9048d2b7ca668750c115e002344c045703632fb30c612b`, Build ID
`b0e9aba5e1529a8c52949dc2b1d62e66c6fb98fe`) with the candidate at source
`0637a706c6e2058860815d3c5d18e7e154294b65` (binary SHA-256
`6efa8475361643cb6bf36c9eea5cea556c8d8b405004858e970dd73111fbef0f`, Build ID
`2a8f60a22c92f254bfad1858269dc308940f7a59`). Both used the default release
profile and features, with `RUSTFLAGS` and `CARGO_ENCODED_RUSTFLAGS` unset.

Three paired invocations used CPU 2, `ROUNDS=1`, `SCHEDULERS=1`, in
baseline/candidate, candidate/baseline, baseline/candidate order. The tracked
`scripts/perf-macro.sh` SHA-256 is
`50394c0700dd808ccd2805c1d84c53d7f36cb1d1225e66aff0058373b3c81a0f`; the
external forwarding wrapper SHA-256 is
`1d9aca77bf9e3a0478dea7b829c6401228d09667320f477e365d0e3b764d535a`. It
recorded whole-command `task-clock:u`, `cycles:u`, and `instructions:u` for
the exact DREAM `mix compile --verbose` rebuild and no-op commands. Negative
values mean lower candidate counters relative to baseline.

| Workload and counter | Pair 1 | Pair 2 | Pair 3 | Paired median | Range |
| --- | ---: | ---: | ---: | ---: | ---: |
| Rebuild task-clock | -3.34% | -3.00% | -3.23% | -3.23% | -3.34% to -3.00% |
| Rebuild cycles | -3.39% | -2.98% | -3.26% | -3.26% | -3.39% to -2.98% |
| Rebuild instructions | -1.81% | -1.83% | -1.81% | -1.81% | -1.83% to -1.81% |
| No-op task-clock | -1.69% | -1.39% | -0.70% | -1.39% | -1.69% to -0.70% |
| No-op cycles | -1.89% | -1.58% | -0.72% | -1.58% | -1.89% to -0.72% |
| No-op instructions | -1.10% | -1.13% | -1.10% | -1.10% | -1.13% to -1.10% |

All six invocations passed the pinned OTP 29.0.5 and harness checks. Every
rebuild matched the OTP-provisioned application artifact set and expected
source compile count. Each no-op compiled no source and preserved its
immediately preceding app manifest byte-for-byte. The boot proxy also exited
successfully and remains a separate subject. The five focused tests listed in
the preceding section passed after the slot-count continuity change. The
interpreter and scheduler library/test Clippy check passed with
`scoped-term-control-jit,test-observability` and `-D warnings`. Sol reviewed
the loan custody, and fresh Luna reviewed the final counter continuity fix.
This small screen shows lower counters
and no material regression; it sets no gain threshold. It does not establish
a broad performance claim or whole-workspace acceptance.

Harness output, raw perf CSVs, manifests and saved binaries remain outside Git
under
`/home/devuser/dream-main-disk/tmp/luna-semantic-pair-mix-screen-0637a706c-20261012/`
and the saved candidate directory named for the same source. The focused test
log is under
`/home/devuser/dream-main-disk/tmp/luna-semantic-pair-continuity-nextest-ab82f1e9d-20261012/`;
the final Clippy log is under
`/home/devuser/dream-main-disk/tmp/luna-semantic-pair-final-clippy-0637a706c-20261012/`.

### Cold term refusal readiness screen, 2026-10-12

This bounded screen compared the saved direct-feature release at parent source
`8603129925ea00d9f4593b6ba55242a963620fd6` with the cold-readiness candidate at
`b246baa3fc72e57e3b0297db8bac82be35c0394f`. The candidate change skips term
head-directory discovery while the authoritative directory is empty and
scopes negative-cache eligibility to the integer product. Both binaries enabled
`dreamvm-jit-cranelift/scoped-term-control-jit` in the ordinary release profile,
with `RUSTFLAGS` and `CARGO_ENCODED_RUSTFLAGS` unset. The baseline binary SHA-256
is `553eb8c413f07497fd5551ea29471afa325c81c8267a70a146e05dfb398e4c41` with
Build ID `85cb6e4e20ea068b76870a14e6055ecaf3e768e5`. The candidate binary
SHA-256 is `c4cc9df0b50d056e0e5cbd8914dbab67c68ec9881450cf4c88ae8ff0a291cf88`
with Build ID `e258d16a67ea6de20b1443d592cfc08dd232d799`.

Three paired Plug Bandit Mix invocations used CPU 2, `ROUNDS=1`,
`SCHEDULERS=1`, in baseline/candidate, candidate/baseline, baseline/candidate
order. The existing `scripts/perf-macro.sh` SHA-256 is
`50394c0700dd808ccd2805c1d84c53d7f36cb1d1225e66aff0058373b3c81a0f`. An
external wrapper SHA-256
`1d9aca77bf9e3a0478dea7b829c6401228d09667320f477e365d0e3b764d535a` measured
whole-command `task-clock:u`, `cycles:u`, and `instructions:u` for the exact
DREAM `mix compile --verbose` rebuild and no-op commands. Both roles used
pinned OTP 29.0.5 and the same fixture and lockfile.

| Workload and counter | Pair 1 | Pair 2 | Pair 3 | Paired median | Range |
| --- | ---: | ---: | ---: | ---: | ---: |
| Rebuild task-clock | -0.28% | -0.59% | -0.79% | -0.59% | -0.79% to -0.28% |
| Rebuild cycles | -0.23% | -0.63% | -0.72% | -0.63% | -0.72% to -0.23% |
| Rebuild instructions | -0.86% | -0.87% | -0.87% | -0.87% | -0.87% to -0.86% |
| No-op task-clock | -1.01% | -0.57% | -1.60% | -1.01% | -1.60% to -0.57% |
| No-op cycles | -1.03% | -0.60% | -1.58% | -1.03% | -1.58% to -0.60% |
| No-op instructions | -0.63% | -0.62% | -0.62% | -0.62% | -0.63% to -0.62% |

All six macro invocations passed the pinned OTP and harness artifact checks.
Rebuilds compiled the expected sources; each following no-op compiled none and
preserved its manifest. Every perf event was counted at 100%, and fixture
hashes were unchanged. These small lower measurements show no material regression,
but do not establish meaningful speedup, structural recovery, or JIT promotion.
The screen qualifies only the direct-feature cold-readiness change. Build logs,
raw perf CSVs, fixture hashes, manifests, and binaries remain outside Git under
`/home/devuser/dream-main-disk/tmp/luna-cold-term-admission-mix-20261012/`.

### Saved ordinary baseline for mixed scalar and CallExt work, 2026-10-12

This is a saved ordinary-default baseline for the selected mixed native-loop
and canonical CallExt work. The release binary was built from checkout
`ebf45fc644f5cb56b6a129002f95b430d0e56a40` with
`cargo build --release -p dreamvm-cli --bin dreamvm`, with
`RUSTFLAGS` and `CARGO_ENCODED_RUSTFLAGS` unset. Its SHA-256 is
`7e0b12b99d7e8c11a39b8b5a6d59bfd0d7be178405ccc44c42ce463b041c41ac` and its
Build ID is `79dce75171016d009a676598cad0cb6c61c918c2`. The executable and
build log are outside Git under
`/home/devuser/dream-main-disk/tmp/luna-current-ordinary-baseline-ebf45fc64-20261012/`.
The `erly-*` path dependencies use the sibling `../erly` checkout. Its
exact source state was not separately captured for this build. The two maintained fixture files have
the same bytes at this checkout as at the recorded source revision: the
`subsys_counters.beam` SHA-256 is
`def6d2a80d8503e5137f57ae8d137d0e2f0544b71c2f3eb86c73e2d12ba29b5a`, and
`callext_bif_loop.beam` is
`b58b464958df29151758a0b83cdab7d85346e6ea07053d6bf91c8af70439ed04`. The
same fixture identities and pinned OTP answers are also recorded in the
[current-source BIF caller evidence](#current-ordinary-bif-callers-2026-10-12).

The maintained `counters_add` subsystem rows used the same saved executable,
four workers with 3,000,000 increments per worker, and pinned OTP 29.0.5. The
`scripts/perf-subsystems.sh` SHA-256 is
`3101c3760264c0e915a8fbd69cc7d3245eee1e76abf17b0e3f25e4214e9a6341`. At
`+S1` on CPU 2, DREAM recorded 215.083B instructions and 89.179B cycles, while
OTP recorded 2.884B and 0.987B. At `+S4` on CPUs 0-3, DREAM recorded 215.176B
instructions and 107.554B cycles, while OTP recorded 2.888B and 0.802B. The
harness compared plain-run answers before timing; the fixture answer is
`{4,3000000,12000000}` and it reported no mismatch. It reports boot-subtracted
instructions and cycles, not task-clock. Raw output is
`runs/counters-full.log` in the external directory.

The maintained 5M identity-append row used `scripts/perf-counters.sh`,
`CALLEXT_BIF_N=5000000`, CPU 2 and the harness's default `+S1` configuration.
DREAM and OTP both returned `[0]`. DREAM measured 5.559160s total task-clock,
5.467770s net CPU, 74.596B net instructions and 28.104B net cycles. OTP
29.0.5 measured 0.103850s total task-clock, 0.005480s net CPU, 0.705B net
instructions and 0.172B net cycles. The harness subtracts its boot proxy from
net CPU, instructions and cycles; total task-clock includes boot.

The maintained 200M identity-append CallExt control used the same script and
CPU placement, with `CALLEXT_BIF_N=200000000` and `REPEAT=1`. DREAM and OTP
both returned `[0]`. DREAM measured 217.056290s total task-clock, 216.963420s net CPU,
2981.139B net instructions and 1109.570B net cycles. OTP measured 1.372170s
total task-clock, 1.272120s net CPU, 27.950B net instructions and 6.653B net
cycles. Total task-clock includes boot; the other listed counters are
boot-subtracted. Raw output is `runs/callext-bif-200m.log`.

The `scripts/perf-counters.sh` SHA-256 is
`b335e2670ed5fffe130c65fa3afdbac03da26b1772523f3f1ef6b5005dad7735`. The
exact saved-binary invocations were:

```console
DREAM_CLI_BIN=/home/devuser/dream-main-disk/tmp/luna-current-ordinary-baseline-ebf45fc64-20261012/dreamvm SUBSYSTEM_ROWS=counters_add CPU_SET_S1=2 CPU_SET_S4=0-3 REPEAT=3 bash scripts/perf-subsystems.sh
taskset -c 2 env TMPDIR=/home/devuser/dream-main-disk/tmp DREAM_CLI_BIN=/home/devuser/dream-main-disk/tmp/luna-current-ordinary-baseline-ebf45fc64-20261012/dreamvm WORKLOADS=callext_bif CALLEXT_BIF_N=5000000 REPEAT=3 bash scripts/perf-counters.sh
taskset -c 2 env TMPDIR=/home/devuser/dream-main-disk/tmp DREAM_CLI_BIN=/home/devuser/dream-main-disk/tmp/luna-current-ordinary-baseline-ebf45fc64-20261012/dreamvm WORKLOADS=callext_bif CALLEXT_BIF_N=200000000 REPEAT=1 bash scripts/perf-counters.sh
```

The append and 200M commands, the subsystem comparison, their boot proxies and
all results are preserved under the same external `runs/` directory. These
rows establish a reproducible ordinary baseline and exact maintained answers;
they do not measure a candidate change or establish a paired performance
result. Focused loan qualification is separate: the owner law
`lexical_class_preserves_tuple_validation_and_expired_domain_refusal`, the real
CallExt law
`real_call_ext_original_argument_completion_invokes_once_and_charges_once`,
four native-code identity/graph laws, and the native-statepoint law
`maintained_mixed_loops_retain_exact_sources_and_frame_transitions` passed.
The native-code tests were
`mixed_scalar_key_commits_plan_and_layout_without_reusing_old_tags`,
`mixed_scalar_manifest_accepts_only_its_closed_entry_body_thunk_graph`,
`mixed_scalar_roles_use_the_new_reserved_product_vocabulary`, and
`historical_product_retains_its_artifact_identity`. The source-plan law covers
`callext_bif_loop:run/2` and `subsys_counters:add_loop/2`; it qualifies source
planning and frame transitions, not generated execution. These focused logs
are in the external `runs/` directory as `term-loan-owner-law.log`,
`interp-call-ext-loan-law.log`, `native-code-mixed-product-laws.log`, and
`native-statepoint-mixed-loop-final.log`.

### Mixed counter-loop first CPU screen, 2026-10-12

The first bounded release screen compared the saved ordinary default baseline
at source `ebf45fc644f5cb56b6a129002f95b430d0e56a40` with a candidate built
from clean source `b1b7905041a1e8a583d4c34f8623760cb2da46db`. The baseline
binary SHA-256 is
`7e0b12b99d7e8c11a39b8b5a6d59bfd0d7be178405ccc44c42ce463b041c41ac`, Build
ID `79dce75171016d009a676598cad0cb6c61c918c2`. The candidate enabled the
direct default-off
`dreamvm-jit-cranelift/scoped-term-control-jit` feature in the ordinary
optimized release profile, with `RUSTFLAGS` and
`CARGO_ENCODED_RUSTFLAGS` unset. Its SHA-256 is
`f5e45900a36ac80ff326786fc411c975f631f992254036f36bf39f3e5fffb108`, Build
ID `5330c87200026c92bd15b7554879abf286a95b7f`. Its exact build command was:

```console
env -u RUSTFLAGS -u CARGO_ENCODED_RUSTFLAGS CARGO_TARGET_DIR=/home/devuser/dream-main-disk TMPDIR=/home/devuser/dream-main-disk/tmp mise exec -- cargo build --release -p dreamvm-cli --bin dreamvm --features dreamvm-jit-cranelift/scoped-term-control-jit
```

This is a combined candidate containing the reader-loan change, the existing
ABI 3.0 term-control experiment and the mixed ABI 3.3 counter loop. The direct
feature enables both scoped products; this screen cannot isolate their costs.
The baseline's sibling `../erly` source state was not captured at build time.
The candidate manifest records the clean sibling checkout at
`1493771451d02e677afb7aaac6495ae8a9438cd1`. The
`subsys_counters.beam` SHA-256 was
`def6d2a80d8503e5137f57ae8d137d0e2f0544b71c2f3eb86c73e2d12ba29b5a` for the
candidate. Both runs used pinned OTP 29.0.5 and the same maintained fixture.

One baseline run followed by one candidate run used the existing
`scripts/perf-subsystems.sh` counters row, four workers and 3,000,000
increments per worker, `REPEAT=1`, with `+S1` pinned to CPU 2 and `+S4` pinned
to CPUs 0-3. The script SHA-256 is
`3101c3760264c0e915a8fbd69cc7d3245eee1e76abf17b0e3f25e4214e9a6341`. Both
script invocations exited successfully after comparing the DREAM answer with
pinned OTP; the answer was `{4,3000000,12000000}`. Positive changes are
candidate regressions.

| Scheduler row and counters | Ordinary | Candidate | Change |
| --- | ---: | ---: | ---: |
| +S4 whole-row task-clock | 21,541.30 ms | 33,286.36 ms | +54.52% |
| +S4 whole-row cycles | 108.998B | 167.822B | +53.97% |
| +S4 whole-row instructions | 221.758B | 429.045B | +93.47% |
| +S1 boot-subtracted cycles | 90.169B | 148.575B | +64.77% |
| +S1 boot-subtracted instructions | 215.021B | 421.017B | +95.80% |
| +S4 boot-subtracted cycles | 106.224B | 164.372B | +54.74% |
| +S4 boot-subtracted instructions | 215.175B | 421.299B | +95.79% |

The whole-row event totals are the retained raw +S4 perf-stat invocation. The
existing script reuses one raw filename for both scheduler rows, so the
`+S1` raw task-clock was overwritten by the later `+S4` run and is unavailable.
The `+S1` figures above are only the script's boot-subtracted cycles and
instructions. No +S1 whole-row task-clock is inferred from them. This is one
observation per binary, not a paired median. The +S4 whole-row regression is
well beyond the no-regression limit and fails the performance screen. ADR 0055
requires at least a 20 percent paired CPU improvement on the target rows; this
screen establishes no such improvement. Following the stop rule, the
candidate's 5M identity-append row was not run, and no repeats or 200M run
were added.

The cold real-scheduler law
`real_scheduler_mixed_counter_loop_runs_generated_sources_and_canonical_effects`
passed before this screen. It exercises cold nomination and generated entry
with the maintained counter fixture, plus the exact `{1,20000,20000}` result,
partial-effect yield, and budget-retirement observations. That test does not
count generated entries in the measured 3M-per-worker release row. The large
screen regression therefore is not attributed to one source path. The direct
feature stays default-off; mixed epoch interruption and moving-GC during a
compound CallExt also remain unqualified. The result grants no product
promotion or performance claim. One bounded profile of the saved candidate
may help locate the measured work, but cannot repair this failed screen or
qualify the combined candidate for promotion.

Build manifest, build log, per-run logs, raw perf data and saved binaries are
outside Git under
`/home/devuser/dream-main-disk/tmp/luna-mixed-cold-candidate-b1b790504-20261012/`
and
`/home/devuser/dream-main-disk/tmp/luna-mixed-cold-cpu-screen-b1b790504-20261012/`.
The candidate manifest is `manifest.txt`; the screen logs are
`baseline-counters.log` and `candidate-counters.log`. The raw whole-row
`+S4` files are
`baseline-counters-raw/run.p7M3guUZ/counters_add_d` and
`candidate-counters-raw/run.zrpoQ314/counters_add_d`. The cold generated
service law log is
`/home/devuser/dream-main-disk/tmp/luna-mixed-counter-cold-retirement-law-retry-20261012.log`.

#### One bounded diagnostic profile

The saved candidate binary was profiled once on the same `+S4`
`subsys_counters:run(4,3000000)` invocation, pinned to CPUs 0-3. The command
used the existing `perf` tool without rebuilding or changing binary flags:

```console
env TMPDIR=/home/devuser/dream-main-disk/tmp taskset -c 0-3 perf record -F 99 -e cycles:u --call-graph dwarf -o /home/devuser/dream-main-disk/tmp/luna-mixed-cold-cpu-screen-b1b790504-20261012/candidate-counters-profile/profile.data -- /home/devuser/dream-main-disk/tmp/luna-mixed-cold-candidate-b1b790504-20261012/dreamvm erl +S 4 -noshell -pz /home/devuser/dream-main-disk/tmp/luna-mixed-cold-cpu-screen-b1b790504-20261012/candidate-counters-raw/run.zrpoQ314/ebin -eval 'io:format("~p~n", [subsys_counters:run(4, 3000000)]), halt(0).'
```

The profiled command returned `{4,3000000,12000000}`. `perf` recorded 3,394
`cycles:u` samples over 9.105 seconds with zero lost samples. The saved
`profile.data` SHA-256 is
`c1e5af98e96b713817171aa6305196b09b1407242876c13beb1baf88408202ba`. The
binary had its normal release symbols and unwind information. `perf report`
resolved the following self-sample rows:

| Sampled location | Samples | Self share |
| --- | ---: | ---: |
| `RegionSetOwner::owner_lexical_small` | 407 | 12.38% |
| `Dispatcher::dispatch_native_term_operation` | 376 | 11.53% |
| `NativeMixedScalarLoopInvocationScope::dispatch_prepaid_source` | 199 | 6.34% |
| `NativeTermControlLoan::with_term_context` | 97 | 2.95% |
| `NativeMixedScalarLoopInvocationScope::refresh_successor` | 91 | 2.77% |
| `mixed_scalar_loop_invocation::mixed_scalar_loop_site` | 5 | 0.15% |
| `NativeCodeService::selected_mixed_scalar_loop_entry_ready` | 1 | 0.02% |
| `BifTable` counter backend | 25 | 0.76% |
| selected `counters:add/3` shim | 14 | 0.43% |

The rows are self samples, not inclusive caller totals, and are not added
together. Perf recognized three samples as `[JIT]` (0.09%); all three were
anonymous addresses with no generated function names. The call graph did not
resolve callers for the `owner_lexical_small` samples. Source inspection shows
that `refresh_successor` calls `project_small_shadows`, which visits
initialized X/Y slots through `owner_lexical_small`
(`selected_native_term_control.rs:2990,3123` and
`storage.rs:44832`). This is a source-backed possible path, not proof that all
407 samples came from that caller. Likewise, `dispatch_prepaid_source`
contains the canonical source callback route, but its self share does not
measure the callback's inclusive cost. The counter BIF's backend and shim
have much smaller self shares in this profile; it does not isolate the cost
of the complete BIF body.

This one diagnostic profile identifies substantial sampled interpreter-side
term projection and source-dispatch work, with only a few samples in generated
RX. It does not provide a source-level cost breakdown for the anonymous JIT
addresses, prove which row instructions used the generated body, or change
the failed CPU result. No additional profile or timing run was made. The raw
profile and report files remain under
`/home/devuser/dream-main-disk/tmp/luna-mixed-cold-cpu-screen-b1b790504-20261012/candidate-counters-profile/`.

#### Deletion verification

The rejected mixed producer, runtime scopes, source plan and artifact roles
are deleted at source `9c9bb51ae`. The affected interpreter, scheduler,
native-statepoint and native-code library check and the direct scoped JIT
library check pass without warnings. Focused retained laws cover the lexical
reader, real CallExt completion and debit, ABI 3.0 map-GC replay, native BIF
precedence, the ABI 3.0 loop, canonical artifact keys and historical product
identity. The decoder law rejects product tag 6 and role tags 15 through 17.
Logs remain outside Git under
`/home/devuser/dream-main-disk/tmp/luna-mixed-rejection-cleanup-20261012/`.
These checks qualify deletion and the retained composition, not performance
recovery or a new native product. No integrated gate or preflight is claimed.

### Complete borrowed-loop candidate screen, 2026-10-12

After the ABI 3.3 candidate was deleted, a separate complete-loop candidate
was screened under ADR 0056. The baseline is the saved ordinary default
release from source `ebf45fc644f5cb56b6a129002f95b430d0e56a40`, binary SHA-256
`7e0b12b99d7e8c11a39b8b5a6d59bfd0d7be178405ccc44c42ce463b041c41ac`, Build
ID `79dce75171016d009a676598cad0cb6c61c918c2`. Its sibling `../erly` source
state was not captured when it was built. The candidate was built from clean
DREAM source `0663c4d74e1e14e4431c9e984d16f39adfcee686` and clean sibling
`../erly` source `1493771451d02e677afb7aaac6495ae8a9438cd1`, using OTP 29.0.5,
rustc 1.95.0 and Cargo 1.95.0. It retained default features and enabled only
the direct `dreamvm-jit-cranelift/borrowed-loop-jit` feature. Both Rust flag
variables were unset. The exact build command was:

```console
env -u RUSTFLAGS -u CARGO_ENCODED_RUSTFLAGS CARGO_TARGET_DIR=/home/devuser/dream-main-disk TMPDIR=/home/devuser/dream-main-disk/tmp cargo build --release -p dreamvm-cli --bin dreamvm --features dreamvm-jit-cranelift/borrowed-loop-jit
```

The candidate binary SHA-256 is
`a1077c2b134996055f98008403fab4c9c1b171fe401bff61b9471df97e8d5a10`, Build
ID `9ffc0f956c05919f325f722a1d95c465c18111e5`. The saved executable is
`/home/devuser/dream-main-disk/tmp/luna-borrowed-loop-screen-20261012-0663c4d74/artifacts/candidate-dreamvm`.
The retained `subsys_counters.beam` SHA-256 is
`def6d2a80d8503e5137f57ae8d137d0e2f0544b71c2f3eb86c73e2d12ba29b5a`.

Three interleaved pairs, baseline/candidate, candidate/baseline,
baseline/candidate, used the maintained `scripts/perf-subsystems.sh`
`counters_add` row: four workers, 3,000,000 additions per worker, `REPEAT=1`,
`+S1` pinned to CPU 2 and `+S4` pinned to CPUs 0-3. The maintained harness
SHA-256 is `3101c3760264c0e915a8fbd69cc7d3245eee1e76abf17b0e3f25e4214e9a6341`.
The external copy changed only the checkout root and scheduler-specific raw
filenames so the two rows remained available; its SHA-256 is
`a5e754f2d25c871cc3d15bee85638605cdde888ff799f21439366107db7b641b`. Each
candidate and baseline answer matched pinned OTP at
`{4,3000000,12000000}`. CPU values below are milliseconds; cycle and
instruction values are billions. Negative candidate changes mean lower
counters.

| Scheduler | Pair | Whole task-clock, baseline/candidate | Net task-clock, baseline/candidate |
| --- | ---: | ---: | ---: |
| +S1 | 1 | 17493.86 / 14898.46 | 16784.26 / 14143.58 |
| +S1 | 2 | 17947.22 / 15068.27 | 17254.99 / 14336.72 |
| +S1 | 3 | 17415.13 / 14876.73 | 16716.30 / 14130.96 |
| +S4 | 1 | 21566.78 / 16526.93 | 20956.99 / 15867.44 |
| +S4 | 2 | 21609.06 / 16577.53 | 20989.99 / 15924.08 |
| +S4 | 3 | 21416.94 / 16725.15 | 20826.99 / 16070.89 |

| Scheduler | Counter | Baseline median | Candidate median |
| --- | --- | ---: | ---: |
| +S1 | Whole task-clock (ms) | 17493.86 | 14898.46 |
| +S1 | Net task-clock (ms) | 16784.26 | 14143.58 |
| +S1 | Whole cycles (B) | 89.43 | 76.11 |
| +S1 | Net cycles (B) | 86.66 | 73.12 |
| +S1 | Whole instructions (B) | 221.60 | 198.85 |
| +S1 | Net instructions (B) | 215.03 | 191.98 |
| +S4 | Whole task-clock (ms) | 21566.78 | 16577.53 |
| +S4 | Net task-clock (ms) | 20956.99 | 15924.08 |
| +S4 | Whole cycles (B) | 108.93 | 83.32 |
| +S4 | Net cycles (B) | 106.16 | 80.29 |
| +S4 | Whole instructions (B) | 221.86 | 199.02 |
| +S4 | Net instructions (B) | 215.27 | 192.14 |

| Scheduler | Counter | Median candidate change | Paired range |
| --- | --- | ---: | ---: |
| +S1 | Whole task-clock | -14.84% | -16.04% to -14.58% |
| +S1 | Net task-clock | -15.73% | -16.91% to -15.47% |
| +S1 | Whole cycles | -14.89% | -16.08% to -14.58% |
| +S1 | Net cycles | -15.63% | -16.79% to -15.32% |
| +S1 | Whole instructions | -10.27% | -10.28% to -10.27% |
| +S1 | Net instructions | -10.72% | -10.74% to -10.72% |
| +S4 | Whole task-clock | -23.28% | -23.37% to -21.91% |
| +S4 | Net task-clock | -24.13% | -24.29% to -22.84% |
| +S4 | Whole cycles | -23.51% | -23.76% to -22.20% |
| +S4 | Net cycles | -24.36% | -24.57% to -22.99% |
| +S4 | Whole instructions | -10.29% | -10.30% to -10.19% |
| +S4 | Net instructions | -10.75% | -10.76% to -10.64% |

ADR 0056 requires at least 20 percent paired CPU improvement on both target
rows. The +S1 whole-command task-clock median improved by 14.84 percent, so
the candidate fails the gate even though +S4 improved by 23.28 percent. The
candidate is not promoted. The retained earlier pre-arc shared-counter record
reported 0.723 seconds at +S1 and 0.877 seconds at +S4, with 12.403B and
12.390B net instructions. Those are historical measurements, not reruns in
this screen; this candidate remains far above that reference. Against the
adjacent pinned OTP net counters, candidate medians were 66.55x instructions
and 79.15x cycles at +S1, and 66.56x instructions and 100.43x cycles at +S4.
All six answer checks still matched OTP. No append row, regression control,
rescue repeat or additional timing run was made.

#### One bounded candidate profile

The saved candidate was profiled once with the same `run(4,3000000)` workload,
`+S1`, and CPU 2. The command used the existing executable and fixture bytes:

```console
env TMPDIR=/home/devuser/dream-main-disk/tmp taskset -c 2 perf record -F 99 -e cycles:u --call-graph dwarf -o /home/devuser/dream-main-disk/tmp/luna-borrowed-loop-screen-20261012-0663c4d74/candidate-counters-profile/profile.data -- /home/devuser/dream-main-disk/tmp/luna-borrowed-loop-screen-20261012-0663c4d74/artifacts/candidate-dreamvm erl +S 1 -noshell -pz /home/devuser/dream-main-disk/tmp/luna-borrowed-loop-screen-20261012-0663c4d74/runs/pair3-candidate/raw/run.iILEnpUw/ebin -eval 'io:format("~p~n", [subsys_counters:run(4, 3000000)]), halt(0).'
```

The profile returned `{4,3000000,12000000}`. It recorded 1,491 samples over
15.087 seconds, approximately 75.83B cycles, with zero lost samples. The
profile SHA-256 is
`8343d8deb7f1d1ffa3233da7de59c52c39d23770c5007c762b1e111adc5b7523`.
The executable contains `.eh_frame` unwind data and `.symtab`, but no
`.debug_*` sections. Rust symbols resolve, while source lines and usable caller
chains do not. The largest resolved self rows were:

| Sampled location | Self share |
| --- | ---: |
| Unresolved `libc.so.6` offset | 10.87% |
| `with_native_local_call_parts` | 10.29% |
| `borrowed_loop_invocation::source_receipt` | 8.04% |
| `__rust_alloc` | 3.57% |
| `Dispatcher::dispatch_static_bif_call` | 3.54% |
| `RegionSetTermReadLoan::with_term_ref` | 3.14% |
| `NativeBorrowedLoopInvocationScope::validate_owner_cursor` | 2.59% |
| `Dispatcher::dispatch_native_call_ext` | 1.84% |
| `borrowed_loop::register_roles` | 1.43% |
| `snapshot_successor_receipt` | 0.82% |
| `NativeBorrowedLoopInvocationScope::call_ext` | 0.75% |
| selected `counters:add/3` shim | 0.61% |

The report also contains a 0.14 percent anonymous `[JIT]` row, with no
generated symbol or source location. `perf report` and `perf script` provided
no usable callers for the sampled runtime functions, so these self shares do
not identify inclusive cost or prove which row instructions entered generated
code. The profile is diagnostic only and does not change the failed CPU gate.
The borrowed-loop source, product metadata, runtime bridge, direct feature,
fixture and candidate law were subsequently deleted. The focused deletion
checks passed: native-statepoint/native-code/fixture/xtask library compilation,
JIT default and scoped-term library compilation, three native-code identity
and decoder laws, two retained scheduler laws, and the ABI 3.0 generated term
loop law. Their logs remain under
`/home/devuser/dream-main-disk/tmp/luna-borrowed-loop-deletion-20261012/`.
No integrated gate or preflight is claimed.
The raw profile, report and script output remain under
`/home/devuser/dream-main-disk/tmp/luna-borrowed-loop-screen-20261012-0663c4d74/candidate-counters-profile/`;
the paired screen, logs, copied harnesses and binaries remain under
`/home/devuser/dream-main-disk/tmp/luna-borrowed-loop-screen-20261012-0663c4d74/`.

## Bounded semantic-pair root-bank screen (2026-10-12)

The selected root-bank interface is retained as a reviewed simplification.
The unchanged full ETF row improved locally, while the affected Mix rows were
neutral. This does not establish structural recovery of the broader runtime
gap and did not trigger further tuning.

The parent is ordinary release source
`093502ac4e6be73b4fc8559689e19ebf8d428466`; its executable SHA-256 is
`42cdbaa7dd07a37b52db84fb8a939713815fced431ea43a844152f87e9e79abc` and ELF
Build ID is `e95acf19e9be28becf59979ee51311a2e3089a29`. The candidate is
ordinary default source `51d51ca48c056b9c2c1a2649210a360a2713853d`; its
executable SHA-256 is
`4b6967d11aedf6f6d14712cd6fb8cffe5a9890abef58b76a5aac3da29a00d7a6` and ELF
Build ID is `0cea30ce8c57ba09bbf0cdb6c3dad131f5724b71`. Both use Rust 1.95.0,
default features, ordinary release settings and unset `RUSTFLAGS` and
`CARGO_ENCODED_RUSTFLAGS`. The sibling erly source was clean at
`1493771451d02e677afb7aaac6495ae8a9438cd1`. Both executable copies and these
identities are retained outside Git. The oracle is pinned OTP 29.0.5.

Three interleaved pairs used the existing harnesses and fixtures, in
baseline/candidate, candidate/baseline, baseline/candidate order. Each ETF
invocation ran `subsys_etf:run(500)` at CPU 2 with one scheduler and `REPEAT=1`,
and checked the pinned OTP answer `{85316,2588744882,true}` before measurement.
Its fixture SHA-256
is `a861ba008bc490ad6b32f0e757ffe092a7294ec663adaa0ab7cfde1ce380d631` and
`scripts/perf-subsystems.sh` SHA-256 is
`3101c3760264c0e915a8fbd69cc7d3245eee1e76abf17b0e3f25e4214e9a6341`.

| Pair | ETF whole task-clock ms, baseline/candidate | Candidate change |
| --- | ---: | ---: |
| 1 | 20074.70 / 19035.44 | -5.177% |
| 2 | 20203.87 / 19018.74 | -5.866% |
| 3 | 20143.29 / 19085.89 | -5.249% |

The median ETF whole-command task-clock change was -5.2494%, with a paired
range from -5.8659% to -5.1770%. Boot-subtracted instructions changed by a
median -2.7794%, and boot-subtracted cycles by -5.4578%. The task-clock is
whole-command and includes VM startup; the harness's same-scheduler boot
subtraction applies only to its instruction and cycle totals.

The affected Mix screen used the unchanged Plug+Bandit fixture with
`scripts/perf-macro.sh`, `ROUNDS=1`, one scheduler and CPU 2. Its wrapper records
user task-clock, cycles and instructions only around each DREAM
`mix compile --verbose` command. Each of the six invocations passed the OTP
artifact-set check; each no-op compiled zero source files and preserved the
preceding application manifest. The fixture file hashes match the earlier
qualified campaign, including mix.lock SHA-256
`4633a3799d8f2b046c1547b7a69cfd23e3dab657a4f67d01f31d00a3247fb106`. The
harness SHA-256 is
`50394c0700dd808ccd2805c1d84c53d7f36cb1d1225e66aff0058373b3c81a0f`; the
whole-command forwarder SHA-256 is
`1d9aca77bf9e3a0478dea7b829c6401228d09667320f477e365d0e3b764d535a`.

| Pair | Mix row | Whole task-clock ms, baseline/candidate | Candidate change |
| --- | --- | ---: | ---: |
| 1 | Rebuild | 36204.50 / 36184.92 | -0.054% |
| 2 | Rebuild | 36351.10 / 36048.13 | -0.834% |
| 3 | Rebuild | 36329.21 / 36245.08 | -0.232% |
| 1 | No-op | 3130.28 / 3146.80 | +0.528% |
| 2 | No-op | 3151.35 / 3142.13 | -0.293% |
| 3 | No-op | 3134.24 / 3122.84 | -0.364% |

Median Mix task-clock changes were -0.2316% for rebuild and -0.2927% for
no-op. The paired ranges were -0.8335% to -0.0541% and -0.3639% to +0.5277%.
Median wall changes were -0.2467% for rebuild and +0.1830% for no-op. Median
whole cycles changed by -0.2990% and -0.2613%; whole instructions changed by
0.0597% and -0.1068%, respectively. Wall time is reported separately from
perf task-clock. The macro boot proxy is a different subject and is not
subtracted from either Mix row.

The focused root-bank laws passed: interpreter capacity downgrade,
`yielding_semantic_pair_root_bank_downgrades_on_capacity`; term child-root
rebind after collection,
`yielding_semantic_pair_rebinds_distinct_children_after_collection`; and these
four scheduler checks:

- `selected_nested_hybrid_comparison_accounts_semantic_slice_receipts`
- `selected_nested_hybrid_comparison_survives_collection_while_pair_is_live`
- `selected_compare_fixture_matches_beam_equivalent_equality`
- `compare_cases_match_pinned_otp`

These establish the bounded behavior exercised by those laws, not a
whole-workspace gate. The source review accepted the existing root vector as
authority, exact work receipts and rollback, and ending the borrow before
Pending or collection.

Mechanical lint cleanup after measurement removes identity error conversions
and redundant callback closures and preserves conditional polling. Affected
term, interpreter and scheduler library clippy passes with warnings denied at
`30f076fd8`; its log remains at
`/home/devuser/dream-main-disk/tmp/luna-root-bank-clippy-30f076fd8-20261012.log`.
This does not qualify a whole-workspace gate or the remaining workload basket.

Raw ETF results and binary/harness provenance remain under
`/home/devuser/dream-main-disk/tmp/luna-semantic-pair-etf-screen-51d51ca48-20261012/`.
Raw Mix logs, perf CSVs, commands and artifact manifests remain under
`/home/devuser/dream-main-disk/tmp/luna-semantic-pair-mix-screen-51d51ca48-20261012/`.
