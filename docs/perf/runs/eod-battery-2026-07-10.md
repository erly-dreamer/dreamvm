# End-of-day full battery -- 2026-07-10 late, quiet box (3ab52ca1)

The first QUIET-BOX wall run since the morning re-baseline, plus the
coherent counter battery, all on one binary carrying the whole day:
waves 1-5 (fair native-resume, filter fix, ETF codec, socket bulk,
dispatch cuts) PLUS the second session's landings (AEAD ring routing,
jiffy Term-native decode, bit-syntax JIT + admission W3a, the trap
slot+wake seam + all spine rows closed, THREE GC de-quadratics
(saw_boxed skip, cells() iterator, Cheney scan cursor), the TLS
close-RST fix, the ssl option-parity set, HTTP-active deferral,
flatten/zstd input borrows). Load 2-3 throughout; REPS=11 wall.

## Headline

**Six of nine wall rows run FASTER than C BEAM** (fib 0.78, mutual
0.65, tailchain 0.72, callext 0.61, callext_bif 0.41, factorial
0.34). The FAIL set is exactly the three attributed rows: sieve 3.65
(63x at yesterday's dawn), ring 2.18, gen_server 6.23 -- all
term-model + dispatch bound per the gen_server machinery attribution,
with the term-build arena program (#59 + the staged atom flip + #58b)
as the named path.

Counter integrity: fib 0.99 / mutual 1.03 / tailchain 0.60 / ring
3.39 / gen_server 8.88 -- byte-stable vs the morning table (the day's
socket/GC surgery did not perturb the compute rows).

Subsystem movement (vs the morning's corrected clean rows):
socket_recv_list 40.7 -> **2.68** (the GC de-quadratic family);
binary_parse 35.6 -> **17.66** (bit-syntax JIT + native band);
tls_record **0.50 at the FULL 768 KiB row** (the close-RST fix let
the row grow back); etf 3.59; timer 2.96; counters 15.26 (awaiting
the staged atom-flip + lock-free registry series); zlib 0.91; socket
binary 0.57.

NIF floor: crypto hash 0.94, zstd 0.40, jiffy 2.08, crypto AEAD 2.10
-- UNCHANGED by the flatten input borrow, as expected in hindsight:
the AEAD runner uses the flattened Vec as its mutable in-place
seal/open buffer, so a borrowed input cannot help it; its residual is
the OUTPUT-half copy (#58b adopt-not-copy Term::binary, term-model
program). The borrow did trim hash (3.712 -> 3.653B) and zstd
(2.941 -> 2.901B).

Macro: mix compile ~7.35x (2.977s vs 0.405s median) -- flat vs the
last reading; nothing today targeted the macro row. boot-to-halt:
DREAM ~7x faster (single-binary bundle).

Daemon shape: pingpong 9.5-9.6 / fib 1.06 / mixed 7.34, S-invariant
across +S1/2/4 as always.

## Wall verdict table (scripts/perf-throughput.sh, REPS=11 WARMUP=1)

```
perf-throughput: DREAM-vs-C-BEAM wall-clock oracle
  bin        : /home/devuser/projects/dreamvm/target/release/dreamvm (release)
  erl        : mise OTP 29
  fixtures   : /home/devuser/projects/dreamvm/crates/dreamvm-test-fixtures/fixtures
  reps       : 11 timed (median), 1 warm-up; bar = 1.5x (on COMPUTE)
  host       : Linux x86_64, 32 CPUs
  DREAM floor: 18.56 ms (subtracted from D-cmp); erl uses in-process timer (erl floor not subtracted)
  sizes      : ring(1000,50000)  sieve(16000)  factorial(50000)  fib(35)  gen_server(10000)
             : mutual(32)  tailchain(100000000)  callext(5000000)  callext_bif(5000000)

workload    | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio   | within-1.5x?
------------+----------+----------+----------+----------+---------+----------------
ring        |    53.18 |   133.76 |    34.62 |    15.89 |    2.18 | FAIL(>1.5x)
sieve       |    55.37 |   131.61 |    36.81 |    10.10 |    3.65 | FAIL(>1.5x)
factorial   |   243.48 |   780.57 |   224.92 |   654.73 |    0.34 | PASS
fib         |    60.74 |   181.68 |    42.18 |    54.29 |    0.78 | PASS
gen_server  |    90.26 |   135.40 |    71.70 |    11.51 |    6.23 | FAIL(>1.5x)
mutual      |    26.12 |   130.24 |     7.56 |    11.72 |    0.65 | PASS
tailchain   |    94.88 |   226.81 |    76.32 |   105.39 |    0.72 | PASS
callext     |    36.26 |   152.32 |    17.70 |    29.02 |    0.61 | PASS
callext_bif |    31.86 |   157.27 |    13.30 |    32.78 |    0.41 | PASS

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

## Macro sampler (scripts/perf-macro.sh)

```
perf-macro: macro-workload wall-clock sampler (SAMPLER -- no PASS/FAIL)
  DREAM bin  : /home/devuser/projects/dreamvm/target/release/dreamvm
  elixir/erl : mise OTP 29.0.1 / Elixir 1.20.0-rc.6-otp-29
  fixture    : /home/devuser/projects/dreamvm/crates/dreamvm-cli/tests/fixtures/plug_bandit
  rounds     : 3 timed (min + median reported)

workload                 |  D-min s |  D-med s |  C-min s |  C-med s
-------------------------+----------+----------+----------+---------
mix compile (app only)   |    2.793 |    2.977 |    0.372 |    0.405
boot-to-halt             |    0.015 |    0.016 |    0.099 |    0.107

  mix compile: deps provisioned offline once; each round recompiles ONLY
    the app's own lib/*.ex from a clean app _build dir (deps stay warm).
  boot-to-halt: DREAM runs a trivial single-shot MFA (factorial:fact/1 0);
    erl runs -noshell halt(0). Not the same MFA -- a cold-start PROXY,
    not a throughput comparison.

perf-macro: done (sampler only -- no PASS/FAIL verdict).
```

## Counters, single-sched rig (scripts/perf-counters.sh)

```
boot baselines (subtracted from every row):
  DREAM  boot:       90697246 ins        44698895 cyc
  C BEAM boot:      733950331 ins       373483302 cyc

workload     | metric |        DREAM |       C BEAM |      ratio | boot-share D/C
-------------------------------------------------------------------------------
fib          | ins    |       2.809B |       2.840B |       0.99 | 3% / 21%
             | cyc    |       0.544B |       0.679B |       0.80 |
mutual       | ins    |      12.331B |      12.012B |       1.03 | 1% / 6%
             | cyc    |       2.044B |       2.641B |       0.77 |
tailchain    | ins    |       1.776B |       2.942B |       0.60 | 5% / 20%
             | cyc    |       0.388B |       0.539B |       0.72 |
ring         | ins    |       7.156B |       2.110B |       3.39 | 1% / 26%
             | cyc    |       2.427B |       0.851B |       2.85 |
gen_server   | ins    |      28.890B |       3.252B |       8.88 | 0% / 18%
             | cyc    |       9.917B |       1.288B |       7.70 |

ratio = (DREAM - DREAM_boot) / (CBEAM - CBEAM_boot), lower is better.
Read ins WITH cyc: instruction parity at higher IPC means DREAM is faster.
OTP pinned +S 1:1 +sbwt none; DREAM default config. REPEAT=5.
```

## Subsystem rows (scripts/perf-subsystems.sh)

```
boot baselines per +S level (subtracted from same-S rows):
  +S1  DREAM      836821499 ins      443755016 cyc | C BEAM      733572828 ins      374435649 cyc
  +S4  DREAM      836909785 ins      434879095 cyc | C BEAM      742398979 ins      395689035 cyc

row @ +S               | metric |        DREAM |       C BEAM |      ratio | boot-share D/C
------------------------------------------------------------------------------------------
socket_recv_binary @ +S1 | ins    |       2.179B |       3.813B |       0.57 | 28% / 16%
                       | cyc    |       0.628B |       1.340B |       0.47 |
socket_recv_list @ +S1 | ins    |      20.148B |       7.516B |       2.68 | 4% / 9%
                       | cyc    |       5.075B |       2.573B |       1.97 |
tls_record @ +S1       | ins    |       1.529B |       3.052B |       0.50 | 35% / 19%  << boot-dominated, resize
                       | cyc    |       0.662B |       1.112B |       0.59 |
binary_parse @ +S1     | ins    |      48.326B |       2.736B |      17.66 | 2% / 21%
                       | cyc    |      11.370B |       0.581B |      19.58 |
zlib_codec @ +S1       | ins    |       2.327B |       2.548B |       0.91 | 26% / 22%
                       | cyc    |       0.549B |       0.503B |       1.09 |
etf_roundtrip @ +S1    | ins    |       9.782B |       2.724B |       3.59 | 8% / 21%
                       | cyc    |       2.615B |       0.471B |       5.56 |
timer_churn @ +S1      | ins    |       4.083B |       1.380B |       2.96 | 17% / 35%  << boot-dominated, resize
                       | cyc    |       1.687B |       0.667B |       2.53 |
counters_add @ +S1     | ins    |      45.103B |       2.956B |      15.26 | 2% / 20%
                       | cyc    |      11.362B |       0.927B |      12.26 |
counters_add @ +S4     | ins    |      45.100B |       2.956B |      15.26 | 2% / 20%
                       | cyc    |      12.507B |       0.922B |      13.57 |

ratio = (DREAM - DREAM_boot@S) / (CBEAM - CBEAM_boot@S), lower is better.
Read ins WITH cyc. OTP +sbwt none at every S; DREAM default parking. REPEAT=5.
Networking rows are a bulk stream over one connection (COUNT=50, large packets;
the old eval-path COUNT ceiling is gone post-#48 -- COUNT=50 is the row definition).
```

## Daemon shape, +S sweep (scripts/perf-daemon.sh)

```
boot baselines per +S level (subtracted from same-S rows):
  +S1  DREAM      848916309 ins      440562528 cyc | C BEAM      734560112 ins      375288216 cyc
  +S2  DREAM      848956403 ins      440380377 cyc | C BEAM      740400514 ins      385092350 cyc
  +S4  DREAM      849023659 ins      445222324 cyc | C BEAM      742244918 ins      394163841 cyc

workload @ +S      | metric |        DREAM |       C BEAM |      ratio | boot-share D/C
--------------------------------------------------------------------------------------
pingpong @ +S1     | ins    |      42.349B |       4.440B |       9.54 | 2% / 14%
                   | cyc    |      19.027B |       1.735B |      10.97 |
pingpong @ +S2     | ins    |      42.767B |       4.430B |       9.65 | 2% / 14%
                   | cyc    |      19.166B |       1.730B |      11.08 |
pingpong @ +S4     | ins    |      42.783B |       4.458B |       9.60 | 2% / 14%
                   | cyc    |      19.249B |       1.719B |      11.20 |
fib @ +S1          | ins    |       2.029B |       1.908B |       1.06 | 29% / 28%
                   | cyc    |       0.514B |       0.474B |       1.09 |
fib @ +S2          | ins    |       2.029B |       1.907B |       1.06 | 29% / 28%
                   | cyc    |       0.504B |       0.483B |       1.04 |
fib @ +S4          | ins    |       2.029B |       1.905B |       1.07 | 29% / 28%
                   | cyc    |       0.504B |       0.472B |       1.07 |
mixed @ +S1        | ins    |      46.300B |       6.306B |       7.34 | 2% / 10%
                   | cyc    |      20.315B |       2.202B |       9.23 |
mixed @ +S2        | ins    |      46.767B |       6.255B |       7.48 | 2% / 11%
                   | cyc    |      20.765B |       2.199B |       9.44 |
mixed @ +S4        | ins    |      46.739B |       6.269B |       7.46 | 2% / 11%
                   | cyc    |      20.569B |       2.193B |       9.38 |

ratio = (DREAM - DREAM_boot@S) / (CBEAM - CBEAM_boot@S), lower is better.
Read ins WITH cyc; the pingpong and mixed rows are the R2 seam gauges
(same-process resume + switch-to-receiver under a real scheduler pool).
OTP +sbwt none at every S; DREAM default parking. REPEAT=5.
```

## NIF floor (scripts/perf-nif.sh)

```
boot baselines per +S level (subtracted from same-S rows):
  +S1  DREAM      836815015 ins      437440778 cyc | C BEAM      733792543 ins      372927967 cyc

surface @ +S           | metric |        DREAM |       C BEAM |    ratio | verdict (budget) | boot-share D/C
--------------------------------------------------------------------------------------------------------------
crypto_hash @ +S1      | ins    |       3.653B |       3.891B |     0.94 | within 1.5x      | 19% / 16%
                       | cyc    |       2.744B |       2.778B |     0.99 | within 1.5x      |
crypto_aead @ +S1      | ins    |       4.643B |       2.211B |     2.10 | NEEDS-A-LANE >1.5x | 15% / 25%
                       | cyc    |       1.974B |       0.792B |     2.49 | NEEDS-A-LANE >1.5x |
jiffy_encdec @ +S1     | ins    |      14.969B |       7.199B |     2.08 | NEEDS-A-LANE >2.0x | 5% / 9%
                       | cyc    |       4.529B |       1.636B |     2.77 | NEEDS-A-LANE >2.0x |
zstd_rt @ +S1          | ins    |       2.901B |       7.259B |     0.40 | report-only      | 22% / 9%
                       | cyc    |       1.640B |       1.801B |     0.91 | report-only      |

ratio = (DREAM - DREAM_boot@S) / (CBEAM - CBEAM_boot@S), lower is better.
Read ins WITH cyc. OTP +sbwt none; DREAM default parking. REPEAT=5.
Budgets: crypto 1.5x, jiffy 2.0x (nif-abi.md); zstd report-only (capability lever).
```

## The #42 allocator decision package -- the owed mix-compile re-check

Same quiet window, perf-macro's exact round recipe (clean app _build
per round, deps warm), `perf stat -e instructions:u`, 4 rounds per
binary (default `3ab52ca1` vs `--features alloc-mimalloc` built to a
separate target):

```
default  ins: 46.595B / 46.855B / 46.744B / 46.428B   (median ~46.67B)
mimalloc ins: 43.422B / 42.891B / 43.372B / 43.666B   (median ~43.40B)
```

**mimalloc is -7.0% instructions on the mix-compile macro row --
REPRODUCIBLE** (the original experiment's -7.1% claim holds
post-filter-fix, unlike the sieve win which evaporated). The complete
package: -7% on the one macro row; ~flat (-3%) on micro rows; +5-14%
RSS uniformly; one added C dependency. RECOMMENDATION unchanged:
NO-FLIP (the RSS cost + C dep outweigh one macro row); the flags stay
opt-in, and heavy-compile users can build `alloc-mimalloc` themselves.
Steward call whenever wanted -- the data is complete.

## What this queues

- The FAIL set (sieve/ring/gen_server) + counters/etf/jiffy/aead
  residuals all converge on the TERM-MODEL program: the staged atom
  flip + lock-free registry read (branch `atom-flip-staged`), #58b
  adopt-not-copy Term::binary, #59 term-build arena -- one serialized
  sequence.
- binary_parse single digits = inline the bs_match field decode
  (#61 lane, with W3b + bs_get_tail/binary2).
- socket list ~1.7x = the #66 single-build elision (with #59).
- tls_record row flagged boot-dominated again at the fixed size --
  next sizing pass can now grow it freely (the ceiling bug is gone).
