# Broader C1/C3 runtime measurements

Research date: 2026-10-11.
Documentation effect: maintainer performance evidence and investigation scope.

## Standing

The authored ETF roundtrip exposes a larger regression than the compiler
campaign: current ordinary execution uses 46.049 seconds of task time,
against 0.811 seconds for the reconstructed pre-arc default. Both produce
the pinned OTP answer. The fresh historical run reproduces its recorded
instruction and cycle baseline.

This row contains no maps. Its regression cannot be explained by the
structural map-ordering hypothesis. It selects a complete conversion,
installation and compound-equality operation for current caller attribution.
It does not yet distinguish those costs or prove a particular replacement
design. The [structural review](../c1-c3-structural-review.md) supplies the
source mechanisms and their existing qualifications.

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

**Next decision:** obtain valid current callers for the complete ETF loop and
ordinary compiler workload. Separate export/encode, decode/result installation,
compound equality, GC and scheduler continuation. Prefer that attribution over
another local writer or map-ordering change inferred from the aggregate.

## Full boot is a separate expensive subject

The current `erl +S 1 -noshell -eval 'halt(0).'` baseline uses 7.464 B
instructions and 3.290 B cycles. The fresh historical product uses 1.082 B
and 0.431 B; OTP uses 0.715 B and 0.293 B. Current instructions are about
6.9 times the predecessor and 10.4 times OTP.

This subject executes default application boot and the expression evaluator
before halt. Direct `run fib:fib/1` admission follows a different path. The
earlier direct-MFA startup value must not be subtracted here or described as
full runtime boot. A caller profile must distinguish module preparation,
boot-script application work, eval and halt settlement before assigning blame.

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
`subsystems-before-parser20-etf500.log` retain script reports. Matching
`perf-*.command`, `perf-*.output` and `perf-*.exit` files preserve exact
commands, CSV counters, variation and exits through an external forwarding
wrapper. No runtime or benchmark implementation changes occur.
