# Runtime delivery: same-pid costs and historical screen

Documentation effect: maintainer measurement evidence. This records current
operation costs and recovery prioritization, not release acceptance.

## Measurement boundary

The ordinary integrated release is recorded in the [raw evidence](runtime-delivery-screen-2026-10-14.json).
All agents acknowledged a pause, and no compiler or test workload remained.
Every command was serialized on physical CPU 2 of the Ryzen AI MAX+ 395 host,
with the powersave governor unchanged. The actual compiler is Rust 1.95.0.

The recovered historical default and interpreter executables each contain a
source archive matching every archived DREAM and erly file at the historical
revisions recorded in the JSON. Their actual compiler is also Rust 1.95.0;
their embedded OTP pin is 29.0.1, while the current release embeds 29.0.5.
Historical feature sets differ from the current selected runtime. These are
whole-product controls, not attribution of the difference to one change.

## Same-pid operation costs

The existing native-boundary benchmark uses real committed identity and
selective-mailbox BEAM fixtures. Criterion collects twenty samples per row,
with one-second warmup and measurement intervals. The table reports the mean
and its 95 percent bootstrap confidence interval in microseconds.

| Home | Operation | Mean us | 95 percent interval us |
| --- | --- | ---: | ---: |
| async_task | first_in_process_mfa | 200.172 | 172.342 to 229.456 |
| async_task | warm_mfa | 26.022 | 25.710 to 26.324 |
| async_task | warm_send_receive | 69.569 | 68.621 to 71.071 |
| thread | first_in_process_mfa | 89.104 | 87.720 to 90.589 |
| thread | warm_mfa | 23.085 | 23.066 to 23.105 |
| thread | warm_send_receive | 70.137 | 69.284 to 71.115 |

The first-call row uses a fresh process with a warm VM and loaded code. VM
startup, process creation, host sample commands, and shutdown are outside the
reported interval. Each timer runs in the original Rust body and includes
apply, owned result decoding, and original-pid checks. Thread rows additionally
check the original OS thread. The queued row includes send and BEAM selective
receive with one operation in flight. These are not latency percentiles,
mixed-load fairness, or scheduler-scaling measurements. First Async samples
have visible variance; do not infer a general home ranking from this run.

## Historical basket screen

One round rotates product order across the retained rows. All complete stdout
agrees among current, historical default, and historical interpreter. Perf
task-clock:u covers the whole CLI command, including startup. Independent
wait4 child user-plus-system CPU was not collected. No noise qualification
is applied. The table is a prioritization screen, not a small-gain decision.

| Retained workload | Current perf task-clock s | Old default perf task-clock s | Old interpreter perf task-clock s | Current / old default |
| --- | ---: | ---: | ---: | ---: |
| cross-module-5m | 0.17465 | 0.05297 | 1.40704 | 3.30 |
| append-5m | 0.19372 | 0.02934 | 0.67276 | 6.60 |
| counters-4x500k | 0.21880 | 0.11636 | 0.54768 | 1.88 |
| etf-500 | 15.85517 | 0.71269 | 0.71094 | 22.25 |
| parser-20 | 1.45365 | 0.23395 | 0.47163 | 6.21 |
| ring-1000x750k | 4.51895 | 0.80621 | 0.79447 | 5.61 |
| genserver-300k | 21.36842 | 2.95547 | 2.90901 | 7.23 |
| fib-37 | 0.32235 | 0.13636 | 7.14287 | 2.36 |
| counters-authored-4x3m | 0.95498 | 0.60555 | 3.16367 | 1.58 |
| published-ring-1000x100k | 0.73029 | 0.12640 | 0.12616 | 5.78 |
| published-genserver-10k | 0.79133 | 0.11710 | 0.11588 | 6.76 |
| published-fib-35 | 0.16527 | 0.06310 | 2.78327 | 2.62 |

Every row still misses historical default performance. The twenty-pass parser
is a retained diagnostic input; the original two-hundred-pass row remains
open. This basket excludes the outstanding full subsystem, application,
compiler, distribution, resource, and scaling obligations.

The ETF row returns `{85316,2588744882,true}` in every product. The current
runtime takes substantially more executed work than
both historical products. A separate 199 Hz cycle profile collects 3197
samples with zero lost samples. Its largest named self samples are lexical
semantic-source preparation (10.30 percent), semantic operand-source opening
(7.26 percent), and rooted-pair preflight (4.98 percent). Despite requesting
DWARF callchains, the report provides no usable caller attribution. This
supports investigating repeated compound-comparison preparation; it does not
prove that a similarly named map helper is doing map work in this map-free
fixture, or establish a codec or GC share.

Frozen binaries, complete stderr, profile data, and raw reports remain in the
local raw directory recorded in the JSON. The committed evidence retains
commands, executable identities, outputs, counters, and Criterion samples.
Further changes require fresh complete-operation measurements.
