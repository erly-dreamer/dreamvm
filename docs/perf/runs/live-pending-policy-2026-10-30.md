# Live pending-work policy, 2026-10-30

The selected change connects actual enforcement consumers to ProcessState's
existing generation-validated defaults cache. Ring CPU improves with separated
ranges. Requests improve in each pair with overlapping ranges, ETF is unchanged
within noise, and parser CPU improves without a material instruction change.
These are local ordinary-product comparisons, not pre-C1/C3 recovery.

## Products and behavior

| Product | Frozen source | Ordinary CLI SHA-256 |
| --- | --- | --- |
| Selected ABI 2.2 parent | `a3075b75d90a3d91d3c675b4990f190c751fc875` | `d4e7f2b6fb8985abbea2ff3e2239564d8afec5a26f5b0285b47fda96c2ee55a4` |
| Cached enforcement | `bd29e4af4790ee3aab4d4408c553d2af94cbc895` | `a2411761e99f9b585a3766a4852d50b037401d93f03e8348058fb5e1acc1042c` |

Both use Rust 1.95.0, unchanged erly
`28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`, and ordinary default
`cargo build --release --locked -p dreamvm-cli --bin dreamvm`. Neither enables
observation or experimental features; compiler flags are unset.

BEAM slot entry and exit, taskless, Fiber, RustHost and native-only enforcement
reuse the existing scheduler-owned cache. A publication-generation read avoids
reacquiring a shared ArcSwap guard when defaults have not changed. Original
candidate-selection and per-target read boundaries remain independent; local
constraints still tighten live defaults. The active BEAM check combines one
coherent snapshot instead of two. Taskless fallback now distinguishes a missing
resident from a live resident with an unbounded result after relaxation.
No new cache, holder, allocation policy or lifecycle owner is added.

The same-frame dispatch experiment is removed. Ordinary interpreter dispatch matches the published parent. Final deletion
also restores the inactive transaction callsite; its optional composition
compiles. The [rejection](../rejected/dreamvm-interp.md#same-frame-instruction-settlement)
records its distinct combined candidate; these measurements qualify cached
enforcement alone.

## Ordinary workload comparison

Each row uses symmetric warmups, three A/A pairs and three interleaved A/B
pairs. Timing is serialized on one verified logical CPU with a separate
controller, unchanged powersave governor and stopped builds/tests. Peak
sibling activity stays below 0.9%. Complete stdout matches pinned OTP 29.0.5;
user counters have full coverage. CPU is complete-command wait4 child user plus
system time; values below are medians and ratios of arm medians.

| Workload | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change | A/A CPU change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Ring, 1,000 processes and 750K hops | 3,270.863 (3,257.442-3,314.155) | 3,169.619 (3,161.067-3,194.052) | -3.095% | -0.506% | +0.046% |
| Gen_server, 300K requests | 13,417.228 (13,350.907-13,576.867) | 13,286.632 (13,272.995-13,383.106) | -0.973% | -0.115% | -0.253% |
| ETF, 500 | 4,235.035 (4,229.521-4,237.333) | 4,233.668 (4,232.759-4,237.193) | -0.032% | -0.031% | -0.053% |
| Parser, 1 MiB and 200 iterations | 6,004.651 (6,000.602-6,009.659) | 5,940.071 (5,937.247-5,947.029) | -1.075% | -0.001% | -0.131% |

Ring and parser improve in every pair with separated ranges. The parser's
instruction work is effectively unchanged; the exact cause of its CPU change
is not isolated. Requests improve in every pair, but overlap and a wider parent
range limit the precise CPU claim. ETF has mixed pair directions and overlapping
ranges. No startup, density or allocation gain is established. Do not add these
percentages to gains from earlier frozen products.

## Validation and replay

All 197 affected interpreter, scheduler and real-fixture policy tests pass,
including BEAM entry/exit, taskless relaxation, Fiber and root RustHost
consumers. The native-only scan regression and affected all-target strict lint
pass. Terra and final Sol reviews are clean. New fixture setup failures are
corrected through actual home claiming and parked receive, retaining their
assertions. The taskless control does not force the concurrent read interleaving;
the distinction between lookup absence and a valid unbounded result is also
checked in source review. Broader final release qualification remains open.

Use `scripts/perf-fixed-compare.py` with frozen ordinary binaries,
`--task-cpu wait4-total --peak-rss --reps 3`, complete pinned-OTP stdout and
an output directory outside the repositories. Retained `dreamvm run` inputs are
`ring:run/2 1000 750000`, `ping_pong_bench:run/1 300000`,
`subsys_etf:run/1 500` and `subsys_binparse:run/2 1048576 200`.
Stage the fixtures and required OTP modules externally. For the stock OTP
control, add the fixture directory after OTP boot so unrelated fixture module
names cannot shadow kernel startup modules. Preserve matching affinity and
measurement controls. Raw captures remain external.
