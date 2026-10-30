# Scoped scalar binary matching

Status: ABI 2.2 selection is accepted under ADR 0065; the source cutover and
final ordinary-composition qualification are in progress. This report first
records the matched experiment. These comparisons do not establish original
pre-C1/C3 benchmark recovery.

## Matched products and method

Both frozen release executables use source
`e4478797abf49ce0bfe4bc813dfe871e6ea81b70`, the pinned Rust toolchain and
ordinary release settings. The candidate adds only the backend's direct
`scalar-bs-match-helper-jit` feature. Neither executable enables
`test-observability`; RUSTFLAGS and CARGO_ENCODED_RUSTFLAGS are unset.
The default uses integer ABI 2.1; the experiment uses ABI 2.2.

Timing is serialized on one verified logical CPU with its sibling idle and
the same powersave governor. No builds, tests or other workloads run alongside
it. The fixed comparator records A/A noise controls and interleaved A/B pairs,
wait4 child user-plus-system CPU, user instructions and cycles, and peak RSS.
Every invocation must match the complete output from pinned OTP 29.0.5.
Raw captures remain outside the repositories.

The parser uses the retained `subsys_binparse:run(1048576,200)` input through
`dreamvm run`. Ring uses `ring:run(1000,750000)`; requests use
`ping_pong_bench:run(300000)`. These whole-command CPU comparisons differ from
the preserved subsystem baseline's startup-subtracted counters and cannot
close that original row.

## Initial comparisons

| Workload | Pairs | Default CPU | Candidate CPU | CPU change | User instruction change | Limit |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Original parser workload | 5 | 10.4409 s | 5.9432 s | -43.078% | -36.100% | Every candidate pair is faster; ranges are separated. |
| Ring | 5 | 3.2759 s | 3.2987 s | +0.694% | +0.0027% | Mixed pairs and overlapping ranges; larger repeat required. |
| gen_server | 5 | 13.2993 s | 13.4097 s | +0.830% | +0.0018% | A/A CPU drift is +0.946%; larger repeat required. |

Parser A/A CPU changes -0.113%. Its candidate CPU range is 5.9383 to 5.9646 s,
against 10.4339 to 10.4695 s for default. All five paired CPU improvements lie
between 42.834% and 43.234%. The whole-command instruction medians are
177.891 billion and 113.673 billion. Peak RSS ranges overlap; this comparison
does not establish a footprint improvement.

A nine-pair ring repeat changes CPU +0.604% and instructions +0.0003%, with
six slower pairs and three faster pairs, overlapping ranges and +0.381% A/A
CPU drift. This does not establish neutrality; a small cost remains possible.
The nine-pair server repeat changes CPU +1.189% and instructions +0.0019%,
with five slower and four faster pairs, overlapping ranges and -0.464% A/A
CPU drift. Pairwise CPU changes span -2.615% to +3.047%. The messaging controls
leave a small CPU cost unresolved; their essentially unchanged instruction
counts do not prove CPU neutrality. The ordinary `erl` field walk traverses 16,777,216 32-bit words of value one
through the committed `binary_match_admission:scalar_words/2`. Five-pair CPU
medians are 2.7723 s default and 1.3067 s candidate (-52.867%); instructions
fall 44.544%. CPU ranges are separated, and A/A CPU changes +0.014%.
Input construction and command startup are included.

A fifteen-pair `erl` no-op startup comparison changes CPU +0.098% and
instructions +0.0063%, with overlapping ranges and +0.338% A/A CPU drift.
Peak RSS ranges also overlap. It does not establish a startup or density gain.

The large complete-loop gains justify selection with the explicitly unresolved
small messaging CPU cost. They do not establish neutral behavior on every
control. A separate uninstrumented release profile of the actual parser
observes the scalar callback and original evaluator; its complete output
still matches pinned OTP. Sampling is route evidence, not another speedup
measurement. The final ordinary-default source still requires its own
qualification before publication.

## Mechanism and safety boundary

The candidate evaluates admitted `BsStartMatch3`, `BsStartMatch4` and `BsMatch`
inside generated execution through the original reader and canonical evaluator.
It removes recurring host exits and site reconstruction, retaining the original
cursor, register bank, code generation and reduction rules. Context creation,
unsupported values and missing local successors retain their actual fallbacks.
Helper-bearing children refuse before machine admission and may use ordinary
external handoff to their own qualified reader.

Independent design and code reviews are clean. Strict feature-on lint, adapter
Miri, completed-body mutations, original-cursor rollback, non-Small fallback,
protocol/panic containment, scheduled GC, trace, reload, purge, close and exact
child-refusal controls pass. The feature-on CLI differential agrees with pinned
OTP. The default backend suite passes. Two feature-on artifact golden selection
failures pass their focused rerun after selecting only between existing complete
inventory-bound keys; no expected digest is changed.

The object qualification trusts FunctionBuilder register capture and Cranelift
lowering; it is not independent machine-code disassembly. Miri qualifies the
Rust adapter seam, while scheduled controls execute generated callbacks.
[ADR 0065](../../decisions/0065-scoped-scalar-binary-match-helper.md) owns the
bounded permission and selection conditions.

## Replay

Build and freeze the ordinary default and direct-feature candidate separately.
Stage only the required committed fixtures in an external working directory;
put the pinned OTP's required modules on the request fixture path. Capture the
complete expected output from pinned OTP before comparing. For the parser:

```sh
python3 scripts/perf-fixed-compare.py \
  --baseline "$DEFAULT" --candidate "$CANDIDATE" --cpu "$CPU" \
  --reps 5 --task-cpu wait4-total --peak-rss \
  --expected-stdout "$WORK/parser.stdout" --output "$WORK/parser.json" \
  -- run "$EBIN/subsys_binparse.beam" subsys_binparse:run/2 \
  1048576 200 --pa "$EBIN"
```

`WORK` must be outside DREAM and erly. The run needs usable perf counters;
retain the same affinity, toolchain and workload settings on both sides.
