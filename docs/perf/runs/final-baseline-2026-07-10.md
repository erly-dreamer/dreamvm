# Final quiet-box baseline -- 2026-07-10, waves 1-4a integrated

The end-of-day measurement battery on the fully integrated main (R2
seam, export-cache seqlock, cranelift 0.133.1/MSRV 1.94, epoch inline,
wake hints, sieve native recursion, module-Arc share, borrow
discipline, gen_tcp fixes, binary_parse de-boxing, counters per-op
fixes; allocator flags landed default-OFF). Box quiet for the
wall-sensitive rigs (throughput, macro); the counter rigs are
load-robust by design. All rows correctness-gated (DREAM answer ==
OTP 29.0.1 answer).

Verdict-relevant analysis lives in `../status.md`; this file is the
verbatim artifact of record.

## Wall-clock verdict table (scripts/perf-throughput.sh)

```
perf-throughput: DREAM-vs-C-BEAM wall-clock oracle
  bin        : /home/devuser/projects/dreamvm/target/release/dreamvm (release)
  erl        : mise OTP 29
  fixtures   : /home/devuser/projects/dreamvm/crates/dreamvm-test-fixtures/fixtures
  reps       : 7 timed (median), 1 warm-up; bar = 1.5x (on COMPUTE)
  host       : Linux x86_64, 32 CPUs
  DREAM floor: 18.88 ms (subtracted from D-cmp); erl uses in-process timer (erl floor not subtracted)
  sizes      : ring(1000,50000)  sieve(16000)  factorial(50000)  fib(35)  gen_server(10000)
             : mutual(32)  tailchain(100000000)  callext(5000000)  callext_bif(5000000)

workload    | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio   | within-1.5x?
------------+----------+----------+----------+----------+---------+----------------
ring        |    54.44 |   137.98 |    35.56 |    17.11 |    2.08 | FAIL(>1.5x)
sieve       |   267.88 |   141.68 |   248.99 |    10.03 |   24.83 | FAIL(>1.5x)
factorial   |   246.90 |   770.24 |   228.01 |   644.73 |    0.35 | PASS
fib         |    77.27 |   168.98 |    58.39 |    50.10 |    1.17 | PASS
gen_server  |    89.09 |   131.52 |    70.20 |    10.36 |    6.78 | FAIL(>1.5x)
mutual      |    35.49 |   137.93 |    16.61 |    11.02 |    1.51 | FAIL(>1.5x)
tailchain   |    99.18 |   228.31 |    80.29 |   103.55 |    0.78 | PASS
callext     |    40.55 |   148.34 |    21.66 |    28.32 |    0.76 | PASS
callext_bif |    36.96 |   148.40 |    18.07 |    32.33 |    0.56 | PASS

  D-raw/C-raw = full from-process wall-clock (includes VM boot; honest
    'cold operator run' number, but NOT the bar -- boot swamps compute).
  D-cmp ms   = DREAM startup-subtracted compute (D-raw minus DREAM floor).
  C-cmp ms   = erl IN-PROCESS compute (erlang:monotonic_time; OTP boot excluded).
  ratio       = D-cmp / C-cmp -- THIS is the perf-bar number (<= 1.5 PASSES).
  Note: C-cmp is exact (no floor caveat). D-cmp uses wall-minus-floor because
    DREAM's compute dominates its floor; erl uses in-process timing because its
    compute is sub-noise-floor for several workloads. Both yield real COMPUTE.

perf-throughput: done. All covered workloads produced matching results on both VMs.
```

NOTE mutual: the 1.51x wall reading is floor-subtraction noise on a
16 ms compute row. Counter check on this exact binary, three runs:
instructions:u 423,571,187 / 423,534,759 / 423,603,456 (byte-stable vs
every pre-wave-4a measurement); cycles:u ~118-120M. The mutual
determination is the counters row below (1.26 ins / 1.23 cyc).

## Hardware counters, single-sched rig (scripts/perf-counters.sh)

```
boot baselines (subtracted from every row):
  DREAM  boot:       90637630 ins        43472042 cyc
  C BEAM boot:      734038389 ins       378391864 cyc

workload     | metric |        DREAM |       C BEAM |      ratio | boot-share D/C
-------------------------------------------------------------------------------
fib          | ins    |       3.442B |       2.840B |       1.21 | 3% / 21%
             | cyc    |       0.805B |       0.666B |       1.21 |
mutual       | ins    |      15.117B |      12.012B |       1.26 | 1% / 6%
             | cyc    |       3.287B |       2.671B |       1.23 |
tailchain    | ins    |       1.781B |       2.942B |       0.61 | 5% / 20%
             | cyc    |       0.399B |       0.540B |       0.74 |
ring         | ins    |       0.538B |       0.148B |       3.64 | 14% / 83%  << boot-dominated, resize
             | cyc    |       0.190B |       0.063B |       3.03 |
gen_server   | ins    |       9.949B |       1.091B |       9.12 | 1% / 40%  << boot-dominated, resize
             | cyc    |       3.507B |       0.426B |       8.22 |

ratio = (DREAM - DREAM_boot) / (CBEAM - CBEAM_boot), lower is better.
Read ins WITH cyc: instruction parity at higher IPC means DREAM is faster.
OTP pinned +S 1:1 +sbwt none; DREAM default config. REPEAT=5.
```

## Daemon shape, +S sweep (scripts/perf-daemon.sh)

```
boot baselines per +S level (subtracted from same-S rows):
  +S1  DREAM      855246187 ins      446523048 cyc | C BEAM      734171691 ins      377464808 cyc
  +S2  DREAM      855261092 ins      432624826 cyc | C BEAM      740717686 ins      389334771 cyc
  +S4  DREAM      855391782 ins      434319562 cyc | C BEAM      742213468 ins      398511625 cyc

workload @ +S      | metric |        DREAM |       C BEAM |      ratio | boot-share D/C
--------------------------------------------------------------------------------------
pingpong @ +S1     | ins    |      43.581B |       4.439B |       9.82 | 2% / 14%
                   | cyc    |      19.714B |       1.713B |      11.51 |
pingpong @ +S2     | ins    |      44.016B |       4.434B |       9.93 | 2% / 14%
                   | cyc    |      20.061B |       1.742B |      11.52 |
pingpong @ +S4     | ins    |      43.998B |       4.458B |       9.87 | 2% / 14%
                   | cyc    |      20.140B |       1.710B |      11.77 |
fib @ +S1          | ins    |       2.675B |       1.908B |       1.40 | 24% / 28%
                   | cyc    |       0.791B |       0.466B |       1.70 |
fib @ +S2          | ins    |       2.680B |       1.907B |       1.40 | 24% / 28%
                   | cyc    |       0.810B |       0.474B |       1.71 |
fib @ +S4          | ins    |       2.680B |       1.905B |       1.41 | 24% / 28%
                   | cyc    |       0.809B |       0.474B |       1.71 |
mixed @ +S1        | ins    |      47.617B |       6.307B |       7.55 | 2% / 10%
                   | cyc    |      21.112B |       2.188B |       9.65 |
mixed @ +S2        | ins    |      48.062B |       6.267B |       7.67 | 2% / 11%
                   | cyc    |      21.242B |       2.184B |       9.72 |
mixed @ +S4        | ins    |      48.042B |       6.263B |       7.67 | 2% / 11%
                   | cyc    |      21.068B |       2.160B |       9.76 |

ratio = (DREAM - DREAM_boot@S) / (CBEAM - CBEAM_boot@S), lower is better.
Read ins WITH cyc; the pingpong and mixed rows are the R2 seam gauges
(same-process resume + switch-to-receiver under a real scheduler pool).
OTP +sbwt none at every S; DREAM default parking. REPEAT=5.
```

## Subsystem rows (scripts/perf-subsystems.sh)

```
boot baselines per +S level (subtracted from same-S rows):
  +S1  DREAM      843145217 ins      423597978 cyc | C BEAM      733798231 ins      372444521 cyc
  +S4  DREAM      843322299 ins      422759424 cyc | C BEAM      742287743 ins      391970671 cyc

row @ +S               | metric |        DREAM |       C BEAM |      ratio | boot-share D/C
------------------------------------------------------------------------------------------
socket_recv_binary @ +S1 | ins    |       0.370B |       0.295B |       1.25 | 70% / 71%  << boot-dominated, resize
                       | cyc    |       0.187B |       0.109B |       1.71 |
socket_recv_list @ +S1 | ins    |       1.573B |       0.419B |       3.75 | 35% / 64%  << boot-dominated, resize
                       | cyc    |       0.587B |       0.158B |       3.73 |
tls_record @ +S1       | ins    |       0.514B |       1.027B |       0.50 | 62% / 42%  << boot-dominated, resize
                       | cyc    |       0.285B |       0.396B |       0.72 |
binary_parse @ +S1     | ins    |       6.962B |       0.312B |      22.30 | 11% / 70%  << boot-dominated, resize
                       | cyc    |       1.679B |       0.104B |      16.19 |
zlib_codec @ +S1       | ins    |       2.328B |       2.548B |       0.91 | 27% / 22%
                       | cyc    |       0.567B |       0.503B |       1.13 |
etf_roundtrip @ +S1    | ins    |       7.750B |       1.444B |       5.37 | 10% / 34%  << boot-dominated, resize
                       | cyc    |       2.478B |       0.271B |       9.14 |
timer_churn @ +S1      | ins    |       0.890B |       0.330B |       2.70 | 49% / 69%  << boot-dominated, resize
                       | cyc    |       0.362B |       0.133B |       2.73 |
counters_add @ +S1     | ins    |       5.129B |       0.435B |      11.80 | 14% / 63%  << boot-dominated, resize
                       | cyc    |       1.434B |       0.149B |       9.62 |
counters_add @ +S4     | ins    |       5.129B |       0.437B |      11.74 | 14% / 63%  << boot-dominated, resize
                       | cyc    |       1.562B |       0.152B |      10.27 |

ratio = (DREAM - DREAM_boot@S) / (CBEAM - CBEAM_boot@S), lower is better.
Read ins WITH cyc. OTP +sbwt none at every S; DREAM default parking. REPEAT=5.
Networking rows are one short connection (DREAM receive-stall cap); see the run doc.
```

Post-wave-4a deltas vs the first baselines
(`subsystem-baselines-2026-07-10.md`): binary_parse 28.83 -> 22.30;
counters_add 18.63 -> 11.80 (+S1) / 18.53 -> 11.74 (+S4); remaining
rows unchanged as expected (their lanes are queued). The socket/TLS
bulk rows are still short-connection-shaped; re-sizing is UNBLOCKED by
the gen_tcp fix (`gentcp-deadlock-fix-2026-07-10.md`) and queued with
the socket levers.

## Macro sampler (scripts/perf-macro.sh)

```
perf-macro: macro-workload wall-clock sampler (SAMPLER -- no PASS/FAIL)
  DREAM bin  : /home/devuser/projects/dreamvm/target/release/dreamvm
  elixir/erl : mise OTP 29.0.1 / Elixir 1.20.0-rc.6-otp-29
  fixture    : /home/devuser/projects/dreamvm/crates/dreamvm-cli/tests/fixtures/plug_bandit
  rounds     : 3 timed (min + median reported)

workload                 |  D-min s |  D-med s |  C-min s |  C-med s
-------------------------+----------+----------+----------+---------
mix compile (app only)   |    2.734 |    2.903 |    0.382 |    0.403
boot-to-halt             |    0.011 |    0.013 |    0.102 |    0.105

  mix compile: deps provisioned offline once; each round recompiles ONLY
    the app's own lib/*.ex from a clean app _build dir (deps stay warm).
  boot-to-halt: DREAM runs a trivial single-shot MFA (factorial:fact/1 0);
    erl runs -noshell halt(0). Not the same MFA -- a cold-start PROXY,
    not a throughput comparison.

perf-macro: done (sampler only -- no PASS/FAIL verdict).
```

## mimalloc-variant acceptance core (allocator flip package)

The acceptance serving spine run against the `alloc-mimalloc` release
binary (cluster / channels / liveview_wire / liveview_deep_wire):
22 passed, 0 failed (11 + 1 + 1 + 9). Full A/B + RSS + jemalloc
confirmation: `allocator-experiment-2026-07-10.md`. Flip-time
remainder: the full 62-test battery on the variant + target-+S RSS.
