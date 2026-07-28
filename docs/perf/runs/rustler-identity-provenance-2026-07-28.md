# Rustler identity-provenance spot review

Status: indicative only. The correctness and allocation guards are active, but
this host was not quiet enough to certify timing deltas.

## Question and subjects

This spot review asked whether ADR 0040's identity-provenance cut showed an
obvious regression in the existing local-key, send-envelope, or identity-codec
microbenchmarks.

- Before: `9e0dd70db2c9`, the parent of `f69c91ab8` (`runtime: share one VM
  identity domain`).
- After: `04809fd456aa`, current main after the terminal and allocation
  evidence landed.

The subjects include later correctness fixes on top of the original cut.
Results therefore describe these two repository states; they do not attribute
a delta to one commit.

## Environment and method

- Linux 7.1.3, x86-64
- Intel Core Ultra 9 285HX, 24 cores, one hardware thread per core
- Rust 1.94.0, LLVM 21.1.8
- `powersave` governor with `balance_performance` energy preference
- separate on-disk Cargo targets for the before and after worktrees
- release-profile Criterion runs, sequential by subject
- 1 second warm-up, 2 second measurement, 30 samples, plots disabled

The host was busy: load average was 23.85 on 24 cores after the runs, with a
workspace test and a ported-NIF build active concurrently. Frequency scaling,
run order, and that unrelated work make these numbers directional observations
rather than a performance gate.

## Indicative observations

Values are Criterion point estimates; intervals are the reported confidence
intervals.

| Existing rig | Before | After | Direction seen in this run |
| --- | ---: | ---: | --- |
| `live_set_contains/sharded_threads_1` | 29.425 ns `[29.109, 29.906]` | 19.943 ns `[19.413, 20.742]` | faster after |
| `live_set_contains/sharded_threads_8` | 16.260 ns `[15.969, 16.511]` | 15.023 ns `[14.799, 15.214]` | modestly faster after |
| `send_envelope/fanout_1` | 65.895 ns `[62.878, 68.096]` | 73.207 ns `[67.742, 79.131]` | slower, with nearly touching intervals |
| `send_envelope/fanout_64` | 4.2416 µs `[4.0446, 4.4800]` | 3.3552 µs `[3.1353, 3.6345]` | faster after |

The mixed directions do not show a broad regression signal. They are also not
strong enough to certify improvement: the send-envelope rig uses an immediate
payload and primarily measures mailbox work, while the host contention is
large enough to bias short microbenchmarks.

The after-side identity codec observations were:

| Existing rig | After |
| --- | ---: |
| `dist_codec/encode/pid` | 73.678 ns |
| `dist_codec/decode/pid` | 100.77 ns |
| `dist_codec/encode/ref` | 94.814 ns |
| `dist_codec/decode/ref` | 151.40 ns |
| `dist_codec/encode/port` | 95.273 ns |
| `dist_codec/decode/port` | 104.49 ns |

The before-side codec did not compile against the current shared erly checkout:
old DREAM names `erly_etf::DecodeError::DepthExceeded`, which the later erly
decoder-boundary work removed. Reconstructing a matching historical erly
checkout solely to manufacture a number would exceed this spot review.

## Honest follow-up trigger

Repeat only when the host is quiet and both repository subjects can use their
date-matched erly revisions. Run the same existing filters and method, with the
before subject first and after subject first in separate passes to expose order
bias. Record that repeat here or in a successor run note. No new benchmark
framework is needed.

Until then, the load-bearing regression evidence is structural and executable:
the layout guards, identity allocation assertions, deep correctness tests, and
the existing rigs remain available. This noisy spot review is not a reason to
hold the correctness work out of main.
