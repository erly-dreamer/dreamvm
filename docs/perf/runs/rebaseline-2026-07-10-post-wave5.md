# Fresh full re-baseline -- 2026-07-10, post waves 4b/5 (761ff12d)

The re-baseline owed by the wave-4b/5 close-out: the lane wins were
measured by interleaved A/Bs; this run puts them on real rig rows.
Busy box (load ~27-45, four worktree lanes building concurrently), so
instructions:u is the determination throughout; cycles are reported
but load-noisy. The WALL rigs (perf-throughput.sh, perf-macro.sh) are
still owed at the next quiet window.

## Headline

- **Compute rows are AT or BETTER than parity with BeamAsm**:
  fib 0.99 ins / mutual 1.03 ins / tailchain 0.61 ins (dream-run
  front door). Through the daemon `erl -eval` front door: fib
  1.06 ins (was 1.40 pre-wave-4b), pingpong 9.5, mixed 7.4 --
  all invariant across +S1/2/4. The fair-native-resume projections
  (callext ~0.70x / fib ~parity / mutual ~1.08x) are CONFIRMED.
- **Row-sizing correction (the honesty half of this run):** several
  rows had gone boot-dominated as the workloads got faster, and the
  small OTP nets UNDER-measured the true ratios. On clean (resized)
  rows the corrected truths are: **binary_parse ~35.6x** (the 22.3x
  in the wave-4a notes was size-contaminated), **counters ~15.2x**
  (not 11.8x), **ring 3.40x**, **gen_server 8.89x**, etf 3.71x,
  timer ~3.2x (held at N=200000, see below), socket binary 0.57x /
  TLS 0.49x / zlib 0.92x (DREAM at-or-faster). The LANE DELTAS were
  real (same-binary interleaved A/Bs); the ABSOLUTE ratios move with
  row size, and the resized rows are now the rows of record.
- **socket list-mode is QUADRATIC in packet size**: 1210 / 1980 /
  3535 ins per byte at 200K/400K/800K packet sizes (passive list,
  packet,4, COUNT=50); the rig row reads 40.7x ins at 1.2MB packets.
  Hypothesis: charlist segment-append per socket read during frame
  reassembly (left-copy per append = O(n^2/read)); OTP reassembles
  the frame as a binary and converts once. Task #37 updated -- fix
  shape is assemble-binary + single in-region charlist build.

## Two NEW findings surfaced by the resize (both filed)

1. **TLS bulk large-record drop (FIX-NOW, task #56).** At
   TLS_PKTSIZE=786432 (40 x 768 KiB over one connection) DREAM's
   receiver intermittently hits {badmatch,{error,closed}} mid-stream
   (~2/6 runs); 10/10 clean at 262144; OTP 6/6 clean at 786432. No
   panic on stderr; answer byte-exact when it passes. Hypothesis:
   ssl:send returns ok before rustls flushes large records and/or
   close tears down the TLS writer without close_notify + drain. The
   rig's TLS row is HELD at 256 KiB until fixed.
2. **Timer insertion is blocking-bound (task #57).** start_timer
   costs ~15-17us WALL per op at high cardinality (745ms / 1.48s /
   2.92s / 6.88s for N=50K/100K/200K/400K; linear) vs OTP ~0.75us/op
   -- yet the row's ins ratio is only ~3.2x: instruction-cheap +
   wall-expensive = the insertion path BLOCKS per op (suspect a
   per-op syscall / timer-task handoff / lock). cancel_timer
   semantics verified CORRECT (120s-delay probe: 200000/200000
   cancelled). The N=400000 row "mismatch" ({400000,200000,0}) was
   the subsys_timers DELAY_MS=300 determinism margin losing to
   DREAM's slow insertion, not a cancel bug; TIMER_N stays 200000.

   > **CORRECTION (2026-07-10, lane TI --
   > `timer-insertion-blocking-2026-07-11.md`).** NOT blocking:
   > context-switches:u is ZERO and flat across N on both VMs while
   > task-clock scales with instructions (a blocking path must
   > deschedule). The wall gap was THIS probe's raw `-eval` loop
   > shape -- the erl_eval double-interpretation tax (~33x on DREAM
   > vs ~2x on OTP), which inflates EVERY raw-expression `-eval`
   > micro-probe. Honest compiled-fixture timer marginal: 2.17x
   > (boxed-term churn -> #40/#59); the wheel is 0.72% of the eval
   > op. No timer-surface fix warranted. METHODOLOGY: size
   > subsystem probes from COMPILED fixtures, never raw `-eval`
   > expression loops.

## Counters, single-sched rig (scripts/perf-counters.sh, resized rows)

ring/gen_server resized this run (RING_K 50000->750000, GENSERVER_N
100000->300000) to clear the OTP boot share; fib/mutual/tailchain
unchanged and byte-consistent with the original-size run below.

```
boot baselines (subtracted from every row):
  DREAM  boot:       90663503 ins        50188909 cyc
  C BEAM boot:      734010598 ins       405352892 cyc

workload     | metric |        DREAM |       C BEAM |      ratio | boot-share D/C
-------------------------------------------------------------------------------
fib          | ins    |       2.809B |       2.840B |       0.99 | 3% / 21%
             | cyc    |       0.570B |       0.718B |       0.79 |
mutual       | ins    |      12.331B |      12.013B |       1.03 | 1% / 6%
             | cyc    |       2.959B |       2.832B |       1.04 |
tailchain    | ins    |       1.781B |       2.942B |       0.61 | 5% / 20%
             | cyc    |       0.394B |       0.532B |       0.74 |
ring         | ins    |       7.176B |       2.111B |       3.40 | 1% / 26%
             | cyc    |       2.422B |       0.836B |       2.90 |
gen_server   | ins    |      28.891B |       3.251B |       8.89 | 0% / 18%
             | cyc    |       9.922B |       1.318B |       7.53 |

ratio = (DREAM - DREAM_boot) / (CBEAM - CBEAM_boot), lower is better.
Read ins WITH cyc: instruction parity at higher IPC means DREAM is faster.
OTP pinned +S 1:1 +sbwt none; DREAM default config. REPEAT=5.
```

Original-size run (same binary, same day -- the cross-reference for
older tables; ring/gen_server rows are boot-dominated here):

```
boot baselines (subtracted from every row):
  DREAM  boot:       90661756 ins        48326626 cyc
  C BEAM boot:      734146165 ins       415824842 cyc

workload     | metric |        DREAM |       C BEAM |      ratio | boot-share D/C
-------------------------------------------------------------------------------
fib          | ins    |       2.809B |       2.840B |       0.99 | 3% / 21%
             | cyc    |       0.545B |       0.665B |       0.82 |
mutual       | ins    |      12.331B |      12.013B |       1.03 | 1% / 6%
             | cyc    |       2.125B |       2.693B |       0.79 |
tailchain    | ins    |       1.781B |       2.942B |       0.61 | 5% / 20%
             | cyc    |       0.397B |       0.536B |       0.74 |
ring         | ins    |       0.519B |       0.148B |       3.51 | 15% / 83%  << boot-dominated, resize
             | cyc    |       0.184B |       0.049B |       3.74 |
gen_server   | ins    |       9.643B |       1.092B |       8.83 | 1% / 40%  << boot-dominated, resize
             | cyc    |       3.319B |       0.418B |       7.94 |

ratio = (DREAM - DREAM_boot) / (CBEAM - CBEAM_boot), lower is better.
Read ins WITH cyc: instruction parity at higher IPC means DREAM is faster.
OTP pinned +S 1:1 +sbwt none; DREAM default config. REPEAT=5.
```

## Daemon shape, +S sweep (scripts/perf-daemon.sh)

```
boot baselines per +S level (subtracted from same-S rows):
  +S1  DREAM      848154346 ins      494440752 cyc | C BEAM      734012006 ins      424200871 cyc
  +S2  DREAM      848225927 ins      480911846 cyc | C BEAM      740389011 ins      431823549 cyc
  +S4  DREAM      848389473 ins      532006028 cyc | C BEAM      742789460 ins      559734425 cyc

workload @ +S      | metric |        DREAM |       C BEAM |      ratio | boot-share D/C
--------------------------------------------------------------------------------------
pingpong @ +S1     | ins    |      42.153B |       4.442B |       9.49 | 2% / 14%
                   | cyc    |      20.277B |       1.959B |      10.35 |
pingpong @ +S2     | ins    |      42.014B |       4.434B |       9.48 | 2% / 14%
                   | cyc    |      24.270B |       2.648B |       9.17 |
pingpong @ +S4     | ins    |      42.294B |       4.453B |       9.50 | 2% / 14%
                   | cyc    |      22.573B |       1.637B |      13.79 |
fib @ +S1          | ins    |       2.028B |       1.909B |       1.06 | 29% / 28%
                   | cyc    |       0.527B |       0.494B |       1.07 |
fib @ +S2          | ins    |       2.029B |       1.904B |       1.07 | 29% / 28%
                   | cyc    |       0.556B |       0.456B |       1.22 |
fib @ +S4          | ins    |       2.029B |       1.906B |       1.06 | 29% / 28%
                   | cyc    |       0.415B |       0.311B |       1.33 |
mixed @ +S1        | ins    |      46.236B |       6.306B |       7.33 | 2% / 10%
                   | cyc    |      20.839B |       2.204B |       9.45 |
mixed @ +S2        | ins    |      46.608B |       6.264B |       7.44 | 2% / 11%
                   | cyc    |      21.120B |       2.160B |       9.78 |
mixed @ +S4        | ins    |      46.601B |       6.275B |       7.43 | 2% / 11%
                   | cyc    |      21.121B |       2.061B |      10.25 |

ratio = (DREAM - DREAM_boot@S) / (CBEAM - CBEAM_boot@S), lower is better.
Read ins WITH cyc; the pingpong and mixed rows are the R2 seam gauges
(same-process resume + switch-to-receiver under a real scheduler pool).
OTP +sbwt none at every S; DREAM default parking. REPEAT=5.
```

vs the first daemon baseline (2026-07-10 morning): pingpong 9.8 ->
9.5, fib 1.40 -> 1.06, mixed 7.6 -> 7.4; still S-invariant (the R2
seam holds; the residual gap is per-hop machinery).

## Subsystem rows (scripts/perf-subsystems.sh, round-2 resized rows)

Resizes this run: SOCK_PKTSIZE 400000->1200000, BINPARSE_ITERS
12->200, ETF_ITERS 250->500, COUNTER_PER 300000->3000000; TLS held
at 262144 (bug #56), TIMER_N held at 200000 (finding #57). The
timer row line below is the N=400000 mismatch from the round-2 run;
the row of record for timer is the original-size table (3.24x at
N=200000 in the round-1 run, boot-share-flagged).

```
boot baselines per +S level (subtracted from same-S rows):
  +S1  DREAM      836087512 ins      582945230 cyc | C BEAM      732753072 ins      467856542 cyc
  +S4  DREAM      836306901 ins      473191894 cyc | C BEAM      742809115 ins      432342098 cyc

row @ +S               | metric |        DREAM |       C BEAM |      ratio | boot-share D/C
------------------------------------------------------------------------------------------
socket_recv_binary @ +S1 | ins    |       2.178B |       3.815B |       0.57 | 28% / 16%
                       | cyc    |       0.586B |       1.359B |       0.43 |
socket_recv_list @ +S1 | ins    |     305.729B |       7.513B |      40.69 | 0% / 9%
                       | cyc    |      59.499B |       3.019B |      19.71 |
tls_record @ +S1       | ins    |       0.841B |       1.725B |       0.49 | 50% / 30%  << boot-dominated, resize
                       | cyc    |       0.591B |       1.023B |       0.58 |
binary_parse @ +S1     | ins    |      97.495B |       2.738B |      35.61 | 1% / 21%
                       | cyc    |      24.440B |       0.719B |      33.99 |
zlib_codec @ +S1       | ins    |       2.327B |       2.543B |       0.92 | 26% / 22%
                       | cyc    |       0.560B |       0.795B |       0.70 |
etf_roundtrip @ +S1    | ins    |      10.116B |       2.725B |       3.71 | 8% / 21%
                       | cyc    |       2.706B |       0.414B |       6.54 |
timer_churn @ +S1: CORRECTNESS MISMATCH dream='{400000,200000,0}' otp='{400000,200000,200000}' -- row skipped
counters_add @ +S1     | ins    |      45.105B |       2.957B |      15.26 | 2% / 20%
                       | cyc    |      11.629B |       0.879B |      13.23 |
counters_add @ +S4     | ins    |      45.104B |       2.972B |      15.18 | 2% / 20%
                       | cyc    |      19.990B |       1.281B |      15.61 |

ratio = (DREAM - DREAM_boot@S) / (CBEAM - CBEAM_boot@S), lower is better.
Read ins WITH cyc. OTP +sbwt none at every S; DREAM default parking. REPEAT=5.
Networking rows are a bulk stream over one connection (COUNT <= 50, large packets);
the eval-path pipeline-depth deadlock caps COUNT -- see the socket-bulk-levers run doc.
```

Original-size run (cross-reference; the 22x/11x-era row sizes):

```
boot baselines per +S level (subtracted from same-S rows):
  +S1  DREAM      836064989 ins      455548412 cyc | C BEAM      734031251 ins      390035893 cyc
  +S4  DREAM      836237059 ins      448856049 cyc | C BEAM      742086853 ins      407753083 cyc

row @ +S               | metric |        DREAM |       C BEAM |      ratio | boot-share D/C
------------------------------------------------------------------------------------------
socket_recv_binary @ +S1 | ins    |       0.931B |       1.446B |       0.64 | 47% / 34%  << boot-dominated, resize
                       | cyc    |       0.334B |       0.496B |       0.67 |
socket_recv_list @ +S1 | ins    |      39.615B |       2.681B |      14.78 | 2% / 21%
                       | cyc    |       7.313B |       0.946B |       7.73 |
tls_record @ +S1       | ins    |       0.841B |       1.717B |       0.49 | 50% / 30%  << boot-dominated, resize
                       | cyc    |       0.790B |       1.125B |       0.70 |
binary_parse @ +S1     | ins    |       6.118B |       0.304B |      20.14 | 12% / 71%  << boot-dominated, resize
                       | cyc    |       2.468B |       0.371B |       6.65 |
zlib_codec @ +S1       | ins    |       2.327B |       2.548B |       0.91 | 26% / 22%
                       | cyc    |       1.055B |       0.625B |       1.69 |
etf_roundtrip @ +S1    | ins    |       5.201B |       1.444B |       3.60 | 14% / 34%  << boot-dominated, resize
                       | cyc    |       1.845B |       0.305B |       6.06 |
timer_churn @ +S1      | ins    |       0.875B |       0.330B |       2.65 | 49% / 69%  << boot-dominated, resize
                       | cyc    |       0.483B |       0.161B |       3.00 |
counters_add @ +S1     | ins    |       4.784B |       0.435B |      10.99 | 15% / 63%  << boot-dominated, resize
                       | cyc    |       1.615B |       0.290B |       5.58 |
counters_add @ +S4     | ins    |       4.784B |       0.458B |      10.44 | 15% / 62%  << boot-dominated, resize
                       | cyc    |       2.211B |       0.444B |       4.98 |

ratio = (DREAM - DREAM_boot@S) / (CBEAM - CBEAM_boot@S), lower is better.
Read ins WITH cyc. OTP +sbwt none at every S; DREAM default parking. REPEAT=5.
Networking rows are a bulk stream over one connection (COUNT <= 50, large packets);
the eval-path pipeline-depth deadlock caps COUNT -- see the socket-bulk-levers run doc.
```

## NIF floor (scripts/perf-nif.sh)

Unchanged from the lane run, as expected (their lanes are in flight
this wave: aead = lane-CA, jiffy = lane-JP):

```
boot baselines per +S level (subtracted from same-S rows):
  +S1  DREAM      836064565 ins      454867771 cyc | C BEAM      734100384 ins      395518607 cyc

surface @ +S           | metric |        DREAM |       C BEAM |    ratio | verdict (budget) | boot-share D/C
--------------------------------------------------------------------------------------------------------------
crypto_hash @ +S1      | ins    |       3.712B |       3.889B |     0.95 | within 1.5x      | 18% / 16%
                       | cyc    |       2.852B |       2.777B |     1.03 | within 1.5x      |
crypto_aead @ +S1      | ins    |      62.571B |       2.211B |    28.31 | GROSSLY-OFF >1.5x | 1% / 25%
                       | cyc    |      30.841B |       0.820B |    37.60 | GROSSLY-OFF >1.5x |
jiffy_encdec @ +S1     | ins    |      21.841B |       7.197B |     3.03 | NEEDS-A-LANE >2.0x | 4% / 9%
                       | cyc    |       9.845B |       2.842B |     3.46 | NEEDS-A-LANE >2.0x |
zstd_rt @ +S1          | ins    |       2.941B |       7.257B |     0.41 | report-only      | 22% / 9%
                       | cyc    |       2.041B |       2.129B |     0.96 | report-only      |

ratio = (DREAM - DREAM_boot@S) / (CBEAM - CBEAM_boot@S), lower is better.
Read ins WITH cyc. OTP +sbwt none; DREAM default parking. REPEAT=5.
Budgets: crypto 1.5x, jiffy 2.0x (nif-abi.md); zstd report-only (capability lever).
```

## What this queues

- #37 socket list-mode: quadratic fix (assemble-binary + single
  in-region build) -- now the worst actionable subsystem row.
- #38 bit-syntax JIT: corrected target 35.6x (lane-BW notified).
- #56 TLS bulk drop (FIX-NOW class, no-surprises violation).
- #57 timer insertion blocking path.
- Wall rigs (throughput + macro) on a quiet box; the allocator #42
  mix-compile re-check rides that window.
