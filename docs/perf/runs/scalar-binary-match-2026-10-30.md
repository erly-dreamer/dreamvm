# Scoped scalar binary matching

ABI 2.2 is selected under ADR 0065 with an explicit workload trade. The final
ordinary default substantially improves scalar parsing, costs more CPU on
ring and startup, and leaves a small server CPU cost unresolved. This does not
establish original pre-C1/C3 benchmark recovery.

## Products and method

The published parent is source
`255cb65f5ff3728d437d137094c72f408f6f77c6`; the selected source is
`a3075b75d90a3d91d3c675b4990f190c751fc875`.
Both are frozen ordinary release builds from clean trees with the pinned Rust
toolchain, RUSTFLAGS and CARGO_ENCODED_RUSTFLAGS unset, and no
`test-observability`. The parent uses integer ABI 2.1; selected uses ABI 2.2
without the experimental feature, which is deleted.

Timing is serialized on one verified logical CPU, with negligible sibling
activity and the same powersave governor. Builds and tests are stopped. The
fixed comparator records A/A noise controls and interleaved A/B pairs, wait4
child user-plus-system CPU, user instructions/cycles, and peak RSS. Every run
must match complete pinned OTP 29.0.5 output. Raw captures remain outside Git.

The parser uses `subsys_binparse:run(1048576,200)` through `dreamvm run`.
Ring uses `ring:run(1000,750000)` and requests use
`ping_pong_bench:run(300000)`. The ordinary `erl` field walk traverses
16,777,216 32-bit words of value one with the committed
`binary_match_admission:scalar_words/2`. Its input construction and startup
are included. Startup runs a no-op `erl` command with one scheduler. These
whole-command CPU measurements differ from the preserved subsystem baseline's
startup-subtracted counters and cannot close that original row.

## Final ordinary-default comparison

| Workload | Pairs | Parent CPU median | Selected CPU median | CPU change | User instruction change | A/A CPU change |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Parser | 3 | 10.5499 s | 6.0055 s | -43.076% | -36.1003% | +0.141% |
| Scalar field walk | 3 | 2.7619 s | 1.3054 s | -52.736% | -44.5438% | -0.158% |
| Ring | 5 | 3.2356 s | 3.2916 s | +1.730% | -0.0002% | -0.700% |
| gen_server | 5 | 13.3313 s | 13.4230 s | +0.688% | -0.0219% | -0.264% |
| Startup | 9 | 0.4928 s | 0.4972 s | +0.908% | -0.0247% | +0.088% |

Parser and field-walk CPU ranges are separated, with every selected pair
faster. Parser ranges are 10.5271 to 10.6568 s for parent and 6.0004 to
6.0728 s for selected. The field walk ranges are 2.7585 to 2.7724 s and
1.3048 to 1.3279 s. Peak RSS observations do not establish a density gain.

A separate three-pair ring screen costs 1.726% CPU with separated ranges and
all pairs slower. The larger repeat above has four slower pairs and one faster
pair; across both windows seven of eight are slower. Treat approximately 1.7%
as a measured ring cost, despite overlapping extreme ranges in the repeat.
Instructions remain effectively unchanged.

The server's three-pair screen costs 0.681% CPU with all pairs slower. Its
larger repeat has three slower and two faster pairs, broad overlap and A/A
variation. Both medians are about +0.7%, but a precise server cost remains
unresolved; this is not a neutrality claim. Startup has all nine pairs slower,
with an approximately 4.5 ms median CPU cost. It is not a startup improvement.

Before selection, a same-source direct-feature experiment also improves parser
CPU 43.08% and field-walk CPU 52.87%, with 36.10% and 44.54% fewer instructions.
That isolated comparison supports the callback mechanism; the final ordinary
products above own current standing. The complete-loop gains justify this
bounded selection with the messaging and startup costs reported separately.
No percentages are added and no best-row basket is assembled.

## Mechanism and qualification

Admitted `BsStartMatch3`, `BsStartMatch4` and `BsMatch` continue in generated
execution through the original reader, evaluator, cursor and register owners.
Context creation, unsupported values and missing local successors retain
actual fallbacks. Helper-bearing children refuse before machine admission and
may use ordinary external handoff to their own qualified reader. An
uninstrumented parser profile observes the callback and original evaluator
while preserving the complete pinned-OTP result.

Independent design and code reviews are clean. Selected and compiler-only
checks, strict lint, adapter Miri, mutation/property/fault controls, scheduled
GC, trace, reload, purge, close and exact child-refusal tests pass. The selected
CLI differential agrees with pinned OTP. All seventeen integration-gate stages
pass. Workspace nextest runs 11,020 tests: 11,019 pass, one stale loader-fixture
projection fails, and 166 are skipped. Pinned-OTP regeneration changes only that
fixture's projection; independent review and its focused rerun pass. The oracle
implementation and assertions are unchanged. No runtime failure is found.

The qualification trusts FunctionBuilder register capture and Cranelift
lowering; it does not independently disassemble machine code. Miri protects the
Rust adapter seam; scheduled controls execute generated callbacks. Further
original-metric recovery and full release qualification remain open.
[ADR 0065](../../decisions/0065-scoped-scalar-binary-match-helper.md) owns the
bounded safety permission and selection.

## Selected-product attribution

A subsequent serialized profile uses the same frozen selected ordinary binary
and the retained ring and request inputs above. Both complete outputs agree
with their pinned-OTP controls. User cycles are sampled at 499 Hz with
65,528-byte DWARF stacks. No lost samples are reported. The installed decoder
cannot recover worker stacks correctly; an external corrected decoder repairs
worker lookup and ELF load-base handling without changing the captured product.
Source frames hidden by inlining remain unresolved.

| Entry-thread observation | Ring | gen_server |
| --- | ---: | ---: |
| Samples, including short and unresolved stacks | 1,727 | 6,760 |
| At most two stack frames, period weight | 10.90% | 4.73% |
| Instruction dispatch, inclusive period weight | 43.99% | 58.84% |
| Fitting local effect, inclusive period weight | 17.73% | 17.09% |

Every entry-thread period remains in the denominator, including startup,
shutdown and the request entry thread's return phase. Other threads are
excluded. Ring has no empty entry stack; request has two. Inclusive paths
overlap and include useful work; their shares are not potential speedups.

Frozen assembly joins the dominant slot libc caller to the 184-byte native
debit move already addressed by the rejected borrowed transport. Its negative
comparison still governs. The next prominent return site copies the 472-byte
canonical instruction result; sampled copies do not identify its variant.
Pending-work policy loads split across concrete enforcement callers, some of
which bypass the existing scheduler-owned defaults cache. These observations
nominate complete consumer research, not a new transport or measured win.

## Replay

Build each named source with `cargo build --release -p dreamvm-cli --bin dreamvm`
and freeze its executable outside the repository. Stage the required committed
fixtures in an external working directory, with the pinned OTP modules needed
by the request fixture. Capture complete expected output from pinned OTP first.
For the parser:

```sh
python3 scripts/perf-fixed-compare.py \
  --baseline "$PARENT" --candidate "$SELECTED" --cpu "$CPU" \
  --reps 3 --task-cpu wait4-total --peak-rss \
  --expected-stdout "$WORK/parser.stdout" --output "$WORK/parser.json" \
  -- run "$EBIN/subsys_binparse.beam" subsys_binparse:run/2 \
  1048576 200 --pa "$EBIN"
```

`WORK` must be outside DREAM and erly. Retain matched affinity, toolchain,
perf-counter access and workload settings; increase pairs when uncertainty
obscures the decision rather than selecting a favorable run.
