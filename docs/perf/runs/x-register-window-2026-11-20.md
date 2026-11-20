# Per-scheduler X register file, 2026-11-20

The change replaces each process's fixed 64-register file (an eager `x_ext`
box plus 64-word turn and callout copies) with one 1024-register `XRegFile`
per scheduler and a right-sized saved window per process. This compares the
release `dreamvm` binary at the commit before the change with the commit that
made it alone, so other integration work is excluded.

## Conditions

- Both products are ordinary release `dreamvm-cli` builds of the same tree,
  differing only in this change. Default engine (Cranelift JIT, tiered).
- The host was **busy**: other lanes were building (load average 45 to 85) and
  memory pressure (PSI full) was about 2%. The figures below are instruction
  counts and resident memory, not wall time; no timing claim is made.
- Every workload prints the same result as pinned OTP 29.0.5 on both products.

## Idle process memory

```console
python3 scripts/perf-process-density.py --dream-bin "$BIN" \
  --counts 0,10000,100000 --repetitions 2 \
  --max-memory-psi-some-fraction 0.2 --max-memory-psi-full-fraction 0.2
```

The pressure gates are relaxed from their 1% default, which refused every run
on this host. Median DREAM marginal PSS per parked `spawn_idle` process:

| Population | Before | After | Change |
| --- | ---: | ---: | ---: |
| 10,000 | 9.188 KiB | 8.601 KiB | -0.587 KiB |
| 100,000 | 6.871 KiB | 6.340 KiB | -0.531 KiB |

The 100,000-process DREAM-minus-OTP gap falls from 4.28 to 3.76 KiB. The saving
matches the removed 464-byte `x_ext` box and its allocator rounding: an idle
process's window fits in `ActorHot::x`, so it saves nothing beyond it.

## Instructions per iteration

```console
perf stat -x, -e instructions:u "$BIN" run M.beam M:run/1 N
```

`N` is 1,000,000 and 3,000,000; products alternate A, B, B, A, A, B and the
minimum of three samples is kept; the slope is `(I(3M) - I(1M)) / 2M`.

| Workload | Shape | Before | After | Change |
| --- | --- | ---: | ---: | ---: |
| `xcall` | local loop, one remote call, arithmetic | 384.3 | 366.0 | -4.8% |
| `xcallout` | binary build, `setelement`, two-key map match (helper callouts) | 4,801 | 4,440 | -7.5% |
| `xwide` | 12-argument loop, `X6..X11` live | 96.1 | 96.2 | flat |

Workload sources:

```erlang
-module(xcall).
-export([run/1, step/1]).
run(N) -> loop(N, 0).
loop(0, A) -> A;
loop(N, A) -> loop(N - 1, add(A, xcall:step(N))).
add(A, B) -> (A + B) band 16#FFFFFF.
step(N) -> N band 7.
```

```erlang
-module(xcallout).
-export([run/1]).
run(N) -> loop(N, #{a => 1, b => 2}, {0, 0}, 0).
loop(0, _M, _T, A) -> A;
loop(N, M, T, A) ->
    B = <<N:32, A:16>>,
    T1 = setelement(2, T, N),
    #{a := X, b := Y} = M,
    loop(N - 1, M, T1, (A + byte_size(B) + X + Y + element(2, T1)) band 16#FFFF).
```

```erlang
-module(xwide).
-export([run/1]).
run(N) -> loop(N, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0).
loop(0, _, _, _, _, _, _, _, _, _, _, Acc) -> Acc;
loop(N, A, B, C, D, E, F, G, H, I, J, Acc) ->
    loop(N - 1, B, C, D, E, F, G, H, I, J, A, (Acc + A + J) band 16#FFFFFF).
```

The callout gain comes from `with_synced_env` syncing only `X0..X5` instead of
zeroing and copying 64 registers both ways; the call-loop gain from turn entry
and exit copying the live window instead of 64 registers.
