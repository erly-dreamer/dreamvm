# Stop disproved ETF string projections, 2026-10-15

Short-circuiting byte-string eligibility after a list is disproved removes
about 0.50 percent of user-mode instructions on the unchanged ETF-500
workload. CPU, cycles, and peak RSS ranges overlap. Retain the simpler deletion
of unnecessary work, without claiming a speed or footprint improvement.

The [complete samples, source, and executable identities](etf-list-string-projection-2026-10-15.json)
come from `experiment/etf-list-string-projection`. Ordinary release control
and candidate executables share the same committed source. Only the direct,
default-off `dreamvm-bif-erlang/perf-etf-list-string-projection` feature differs;
no facade forwards it. Accepted production removes the experiment selector.

## Changed work

The yielding list scanner previously projects each head as a small integer
even after an earlier head rules out a byte string. Use ordinary boolean
short-circuiting once eligibility is false. Keep every head and tail captured,
every cell charged, and the existing root, retry, yield, and output transaction.
The non-string Value path still classifies and validates each emitted value.

Existing stream and adapter controls pass, including wire forms, minor
collection, compression, MagicRef ownership, and typed rejection. The real
ETF oracle passes its pinned-OTP, FullGC, cross-owner, and mail-interleave
controls. Strict owning lint and fresh source review pass.

## Matched complete consumer

The integrator pauses all agents' CPU work, verifies no remaining build or
workload processes, and pins commands to CPU 2. The governor reads powersave
before and after the comparison. Warm both products, run seven A/A pairs,
then seven interleaved A/B pairs. All commands return the original complete
result `{85316,2588744882,true}`.

Child CPU is Linux wait4 user-plus-system CPU for the CLI. Hardware counters
and perf task-clock include its Python RSS/CPU wrapper as well as the CLI;
task-clock is scheduled CPU time. Startup, preparation, the full authored
ETF input, encoding, decoding, equality, CRC, and shutdown remain timed. This
is a same-source local comparison, without historical or pinned-OTP timing
controls.

| Metric | A/A control medians | A/A change | A/B control | A/B candidate | A/B change |
| --- | ---: | ---: | ---: | ---: | ---: |
| User instructions, billions | 201.6404 / 201.6373 | -0.0015% | 201.6393 | 200.6278 | -0.5016% |
| Child CPU, ms | 13,511.726 / 13,532.984 | +0.1573% | 13,527.813 | 13,572.771 | +0.3323% |
| User cycles, billions | 68.6303 / 68.7367 | +0.1551% | 68.7059 | 68.9239 | +0.3173% |
| Peak RSS, KiB | 150,708 / 152,284 | +1.0457% | 150,184 | 150,664 | +0.3196% |

Instruction ranges are disjoint and the change exceeds the A/A variation.
CPU ranges overlap: control 13,473.627 to 13,603.580 ms and candidate
13,497.112 to 13,632.162 ms. Cycles and RSS ranges also overlap. These data
establish fewer executed instructions, not time equivalence or a qualified
timing regression or improvement. Historical ETF recovery remains open.
