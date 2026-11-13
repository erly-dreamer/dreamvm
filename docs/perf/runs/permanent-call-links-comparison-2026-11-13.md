# Permanent call-link comparison, 2026-11-13

Permanent weak module and MFA links replace instruction-sized remote-call
caches. Compact import routes select provider or intercept families once.
Matched marginal instructions improve for remote calls and actual dynamic
funs. Compiler throughput forecasts are unmet, and the calls basket is
effectively unchanged. This does not establish original benchmark recovery.

## Products and method

All products are frozen ordinary default releases, without instrumentation,
RUSTFLAGS or a release-debug override.

| Product | Source | SHA-256 |
| --- | --- | --- |
| M7 | c24b023d6 | 1fa840b53c1a26aa03e9ed284fed7536b172ea83832be203d2c4ad55bdf62bf8 |
| Predecessor | fa9bb8c92 | 9a2c75c0d2b936c833916280627589e219e7c3eb4aa9eac7331382892647834d |
| Candidate | bf0e80cea | 2921a26df6d688d034b863a8b70fdc2323015f49de60d9d726324deb96cd285e |

The campaign uses one reserved physical core, a fixed powersave governor,
three A/A pairs, three interleaved A/B pairs and symmetric warmups. Each point
has a fresh process. No competing build, test or campaign runs during capture.
An unrelated BEAM service remains; this is reserved-core qualification, not
host-wide idleness. The core and unused hardware sibling pass the initial
two-second screen. Sibling activity remains below 1.01% in every comparison.

Counters are user instructions and cycles. CPU includes waited descendants;
wall time covers the command. Exact stdout matches OTP 29.0.5. The EEx script's
single numeric compiled_us field is normalized, retaining all semantic fields
and rendered output. Maintained probes and committed BEAM fixtures are shared
by both products. Counters use four workers, so one N step includes four adds.

The table subtracts medians at the low and high inputs. CPU subtraction
amplifies startup variation; these percentages are observations, not pooled
per-operation latency estimates. Predecessor A/A CPU changes span -1.00% to
+0.51%. Its largest A/A instruction drift is -0.54% at the short external
native loop. M7 EEx A/A instructions drift -2.65%, limiting precise
cumulative compiler claims.

## Matched predecessor comparison

| Workload | Unit | Predecessor | Candidate | Instructions | CPU |
| --- | --- | ---: | ---: | ---: | ---: |
| Direct-call fun control | ins/op | 7,601.35 | 7,604.61 | +0.043% | +6.520% |
| Remote call | ins/op | 8,376.63 | 7,757.72 | -7.388% | -12.515% |
| Dynamic local fun | ins/op | 12,682.43 | 12,348.54 | -2.633% | -0.486% |
| Dynamic external fun | ins/op | 24,355.11 | 24,094.63 | -1.070% | -1.185% |
| Compile forms | M ins/compile | 3,357.30 | 3,349.13 | -0.243% | +0.734% |
| EEx expressions | M ins/25 expressions | 24,440.01 | 24,596.49 | +0.640% | +0.143% |
| Append boundary | ins/op | 145.63 | 145.63 | +0.000% | +0.924% |
| External native loop | ins/op | 294.92 | 295.18 | +0.089% | -0.142% |
| Counters | ins/N step | 4,031.66 | 4,032.33 | +0.017% | +1.417% |

Inputs are 1,000/500,000 for the original and dynamic fun/remote controls,
2/22 for compile_forms, 0/25 for EEx, 5M/200M for append, 5M/100M for the
external native loop, and 0.5M/3M per worker for counters. Compile results are
per additional compilation; EEx results cover the entire expression increment.

Remote high-command CPU ranges separate: 642.484-651.201 ms predecessor and
617.311-625.039 ms candidate. Its marginal CPU falls 12.52%. Dynamic local
high CPU ranges overlap, so fewer instructions do not qualify a CPU gain.
Dynamic external high CPU ranges separate narrowly, but the change is small.

Compiler high CPU ranges overlap: 5382.737-5432.250 ms and
5419.204-5444.225 ms. EEx ranges also overlap. Neither qualifies a speedup.
The direct-call fun control initially costs 1.25% more whole-command CPU
with separated ranges. A matched repeat changes that to -0.21% with overlap;
marginal CPU changes from +6.52% to -3.82%. Instruction changes remain tiny.
The CPU effect is unresolved; neither run is discarded.

The native call controls retain their generated execution and host boundaries.
Their marginal instruction changes are effectively flat. This campaign does
not claim the interpreter dispatch cut accelerates already generated loops.

## Fresh M7 controls

These comparisons include earlier construction, scalar and interop changes.
They cannot isolate the call-link contribution.

| Original control | M7 marginal instructions | Candidate | Change | M7 CPU | Candidate CPU |
| --- | ---: | ---: | ---: | ---: | ---: |
| Direct-call fun control | 7,574.12 | 7,603.75 | +0.391% | 0.304 us/op | 0.298 us/op |
| Remote call | 8,156.28 | 7,760.43 | -4.853% | 0.403 us/op | 0.392 us/op |
| Compile forms | 3,513.84 | 3,349.14 | -4.687% | 225.777 ms | 224.771 ms |
| EEx expressions | 28,028.80 | 24,597.06 | -12.244% | 1,658.364 ms | 1,515.839 ms |

Instruction units match the predecessor table. EEx CPU covers all 25 additional
expressions. Compiler CPU is per additional compilation.

A separate matched M7 calls replay finds high-command instructions of
29.748B/29.716B for append, 30.135B/30.154B for the external native loop and
12.773B/12.716B for counters (M7/candidate). Their marginal instruction changes
are +0.028%, +0.196% and -0.153%. Old summary values near 1.5B, 2.0B and 0.94B
do not reproduce; the retained raw M7 capture also records approximately
29.66B, 30.06B and 12.71B. Those summary values cannot establish a regression
or recovery on these commands.

## Forecast corrections and residual work

Pinned OTP disassembly shows the original op_cost_probe fun_ loop calls its
known closure body directly. It contains no call_fun instruction. Its
forecast below 1,000 instructions per operation is not reached. A separate
maintained dynamic_fun_probe passes an opaque callback through an exported
entry and retains call_fun2. It measures the actual local/external fun paths
without replacing the original control.

LabelOffsets was already a dense vector. No label-hash removal is claimed.
The forms control repeatedly compiles one fixed input without loading each
result. EEx compiles one module with 0/25 expressions. Descriptions of one
global cache wipe per compilation do not describe these inputs.

The candidate does not reach the predicted remote-call or compiler reductions.
Fresh ordinary-release instruction profiles cover compiler22 (7,987 samples)
and direct-call fun5M (4,441 samples), with zero lost samples and bounded DWARF
stacks. They include startup and do not establish a causal speed decomposition.
Compiler self shares include term rewriting 5.22%, instruction dispatch 3.04%,
run_slot 2.92%, map child preflight 2.70%, lexical source preparation 2.54%
and domain validation 2.54%. Named BIF lookup, original MFA entry dispatch,
local-fun registry admission and mutex-lock symbols do not appear above 0.3%;
inlining means this is not proof of zero associated work. Direct-call fun
self shares include dispatch 30.51%, equality 10.85%, local entry 10.58%,
small-operand projection 6.85% and return-frame setup 6.60%. These are useful
residual boundaries for interpreter and term work.

## Replay

Freeze predecessor and candidate binaries before using the comparison rig.
Choose the same verified reserved core for both. Keep captures outside the
checkout and generate complete expected output with the pinned OTP first.

```bash
PROBES=/path/to/compiled/probes
FIX=crates/dreamvm-test-fixtures/fixtures
EXPR='R=op_cost_probe:run(trav_remote,500000),io:format("~p~n",[R]),erlang:halt(0).'
mise exec -- erl +S 1:1 +A 1 -noshell -pz "$PROBES" -eval "$EXPR" > "$EXPECTED"
python3 scripts/perf-fixed-compare.py \
  --baseline "$BEFORE" --candidate "$AFTER" --cpu "$CPU" --reps 3 \
  --task-cpu wait4-total --peak-rss --expected-stdout "$EXPECTED" \
  --output "$CAPTURE" -- erl +S 1:1 -noshell -pa "$PROBES" -eval "$EXPR"
```

Repeat at the low input, then subtract the fixed rig's medians. Use the same
command shape for fun_ and compile_forms. Dynamic fun commands obtain
dynamic_fun_probe:local_fun/0 or external_fun/0 and pass that value to run/2.
The calls controls use ordinary run commands, for example
run "$FIX/callext_bif_loop.beam" callext_bif_loop:run/2 200000000 '[0]'
--pa "$FIX". EEx uses elixir scripts/perf-elixir-compiler.exs 0 or 25.
The campaign's external adapter normalizes only compiled_us before exact
output checking; the unmodified comparison rig does not normalize that field.
For a bounded diagnostic profile, use perf record with instructions:u,
period 10000000 and --call-graph dwarf,2048, followed by perf report --stdio
--no-children. Profiled execution is separate from timing.

## Correctness and deletion

Remote/plain per-IP tables, RemoteCallTarget and their interpreter epoch
invalidation are removed. The sequential intercept chain is replaced by an
indexed family dispatch. Dense import indices preserve explicit provider-hint
identity, and portable module/instruction size assertions remain unchanged.
Global epochs remain for native guards. Native retention additionally requires
its source import's positive resolution receipt for the current epoch.

Weak links retain no callable lease while idle. Current publication checks
reject demoted generations; old local funs keep canonical purge admission.
A joined publication guard closes lock-free admission across the complete
batch and scheduler registration. A deterministic actual-commit-loop test
reproduces partial publication before the guard and passes after it.

Workspace testing also exposes a routed local-copy refusal that creates an
independent arrival holder. The fix returns that refusal to the original
routed publisher. A real selective BEAM receiver proves FIFO and once-only
delivery behind pending Inbox control. Native epoch resource assertions retain
their original zero-bank, stack and reduction checks.

Affected and focused semantic tests, the integrated gate with direct reruns
of repaired stages, strict workspace lint and integrity pass. Final workspace
nextest runs 11,135 tests: 11,134 pass, one formatter test times out, and 166
are skipped. All five reproduced runtime failures pass in the final sweep.
The exact formatter rerun passes in 9.294 seconds with its 120-second cap and
assertions unchanged; an earlier full sweep passes it in 10.202 seconds.
The timeout remains unreproduced with unknown cause. This is a qualified
workspace result, not an all-green single sweep or final preflight acceptance.
Independent source review finds no material issue.
