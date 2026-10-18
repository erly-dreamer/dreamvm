# Structural attribution against the historical default, 2026-10-18

Where every instruction of the remaining gap goes, by mechanism, on the
retained basket rows plus boot and selective receive. This record seeds the
[performance recovery plan](../../plans/otp-performance-gap-closure.md) and the
S1 to S3 designs. It measures; it does not select anything.

## Products and inputs

- **Historical default:** the release product recorded by the
  [v0.8 full baseline](v0.8-full-baseline-2026-08-02.md), rebuilt with frame
  pointers. Its reductions are not BEAM-faithful: Fib 37 reports 742.9M
  reductions where OTP 29 reports 156.35M, and identity append 60M where OTP
  reports 10M. It also boots without the OTP kernel I/O processes.
- **Tip:** the integration tip frozen on 2026-10-18, before any S1 to S5
  change, release with frame pointers. Its reductions match pinned OTP on
  every row except ETF (below), and Fib 37 yields 39,092 times where OTP
  yields 39,095.
- Every `.beam` was compiled once with the pinned OTP `erlc` and loaded by
  both products. Stdout agreed on every run.

## Method

- `perf stat -e instructions:u,cycles:u` pinned to one CPU, products
  interleaved with the order flipped each round; 5 to 15 rounds per row.
  Instruction spread was at most 0.13% on every row and usually under 0.05%.
- Per-op figures are slopes between two input sizes, or whole runs minus a
  same-product boot control, so startup is excluded unless named.
- Profiles: `perf record -g --call-graph fp -e instructions:u` with periods
  chosen per row so throttling stayed under 0.3%, folded by sample period.
  Profile totals reproduce the counters within 3%.
- Two classifiers: leaf (the innermost frame that matches a mechanism) and
  boundary (the structural transition a sample ran under). The native-loop
  bridge is inlined into the owner read-loan symbol; its self time is booked
  to the native host loop, not to storage loans. Without that correction the
  read-loan share is overstated three to six times on native rows.
- Event counts by debugger hit counts at two sizes.
- Leaf categories are symbol patterns after inlining: treat them as plus or
  minus two to three points.

## Totals

Instructions per op, tip minus base attributed. One op is one call (external
calls, append, Fib), one parser pass, one `counters:add`, one ring hop, one
gen_server call, one ETF iteration, one skipped message, or one boot.

| Row | base/op | tip/op | ratio | cycles ratio |
| --- | ---: | ---: | ---: | ---: |
| External calls 5M | 173 | 1,108 | 6.41 | 9.17 |
| Identity append 5M | 100 | 2,964 | 29.6 | 71.5 |
| Fib 37 | 45.3 | 73.7 | 1.63 | 2.08 |
| Parser 20 x 1 MiB | 239.8M | 880.6M | 3.67 | 4.30 |
| Counters 4 x 3M | 1,087 | 3,936 | 3.62 | 6.30 |
| Ring 1000 x 750K | 15.1k | 62.9k | 4.18 | 5.78 |
| Gen_server 300K | 144.6k | 676.3k | 4.68 | 6.16 |
| ETF 500 | 26.0M | 398.6M | 15.3 | 17.6 |
| Selective receive, per skipped message | 1,362 | 5,464 | 4.0 | |
| Boot | 90.2M | 656.6M | 7.28 | 8.1 |

These differ from the spike table in [performance status](../status.md).
Append, counters, external calls and ETF regressed after the spike (per-call
canonical-BIF classification and the rooted equality engine); the parser
improved. Boot is roughly 80 ms of CPU per command on tip and 15 ms on the
historical default, so whole-command CPU ratios on short rows are dominated by
startup.

## Mechanism matrix

Instructions per op, tip minus base, leaf attribution.

| Mechanism | ext | app | fib | parse | cnt | ring | gs | etf | sel | boot |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| M1 resident custody re-proof, identity re-decode | 10 | 3 | 2 | 5.2M | 8 | 12.3k | 145.7k | 4.7M | 1,247 | 45.4M |
| M2 per-word storage qualification | 85 | 63 | 2 | 144.3M | 86 | 7.5k | 98.8k | 160.0M | 1,629 | 37.7M |
| M3/M4 effect prepare, commit, settle | 1 | 1 | 0 | 16.6M | 261 | 2.2k | 19.9k | 81.6M | -1 | 19.6M |
| M5 allocation-origin index | 3 | 0 | 0 | 15.3M | 4 | 3.6k | 27.0k | 12.2M | -3 | 53.3M |
| M6 scheduler slot round trip per yield or handoff | 6 | 3 | 3 | 6.5M | -6 | 4.3k | 36.4k | 2.1M | 43 | 38.3M |
| M7 native frame publication and verify | 34 | 28 | 10 | 29.5M | 30 | 0 | 0 | 0 | 0 | 0 |
| M8 native host loop per external call or match | 357 | 533 | 2 | 250.6M | 608 | 78 | 1.2k | -1k | 1 | 0.6M |
| M8a per-call entry cost, canonical-BIF search | 322 | 2,210 | 0 | 0.3M | 2,729 | 3 | 2.2k | 32k | 0 | 0.1M |
| M9 msacc, clock, VM-global mutexes | 4 | 1 | 2 | 4.1M | 3 | 3.8k | 18.3k | 0.8M | -2 | 17.3M |
| M10 rooted yielding relation and codec engines | 0 | 1 | 0 | 7.1M | 0 | 0.8k | 8.7k | 10.7M | -8 | 23.6M |
| M11 replacement minor collection | 0 | 0 | 0 | 21.8M | 0 | 1.0k | 22.3k | 31.9M | 4 | 6.9M |
| M12 per-instruction gate stack and action hook | 3 | 2 | 0 | 0.9M | 2 | 9.1k | 98.4k | 1.6M | 1,459 | 17.7M |
| M13 bundle provenance SHA-256 at boot | 0 | 0 | 0 | 0.1M | 0 | 0 | 0 | 0 | 0 | 132.1M |
| call, export, module snapshot | 61 | 24 | 0 | 5.4M | 17 | 1.7k | 17.8k | 38k | 169 | 13.1M |
| BIF boundary and tables | 118 | 18 | 0 | -2.7M | -265 | 0.6k | 2.4k | 17.1M | 2 | -0.8M |
| term build, copy, Fragment | 36 | -4 | 0 | 66.5M | -646 | -1.6k | 6.1k | 45.6M | -42 | 87.5M |
| generated code itself | -107 | -23 | 6 | 0.9M | 16 | 0 | 0 | 0 | 0 | 0 |
| mailbox, signals, codecs, allocator, other | 2 | 1 | 1 | 68.4M | 2 | 2.4k | 26.5k | 4.2M | -243 | 73.9M |

Negative entries are real tip wins: counters no longer clones and drops an
owning result term, and external calls replace the historical native callee
with a Rust projection.

## Boundary view

Share of each row's gap by the transition it ran under.

| Row | inside dispatch | slot entry, exit, lease | settlement outside dispatch | native host loop | native publish | GC |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| ring | 61% | 33% | 2% | 0% | 0% | 4% |
| gen_server | 32% | 19% | 40% | 1% | 0% | 8% |
| external calls | -18% | 2% | 0% | 112% | 4% | 0% |
| append | -3% | 0% | 0% | 102% | 1% | 0% |
| fib | -158% | 28% | 1% | 193% | 36% | 0% |
| parser | -21% | 26% | 0% | 87% | 5% | 4% |
| counters | -37% | 0% | 0% | 136% | 1% | 0% |
| ETF | -5% | 95% | 0% | 0% | 0% | 10% |
| selective receive | 96% | 3% | 0% | 1% | 0% | 0% |

Negative "inside dispatch" on native rows means the work moved out of the
historical JIT frames into the host loop. ETF's slot share is its yielding
equality and codec continuations, which run from the slot rather than from
the dispatcher.

## Event counts

| Per op | ring hop tip / base | ping-pong round trip | gen_server call |
| --- | --- | --- | --- |
| mallocs | 4.8 / 2.2 | 47.3 / 12.2 | 83.4 / 49.9 |
| directory generation reads | 5.8 / 0 | 12.2 / 0 | 45.2 / 0 |
| run-lease prevalidations | 0.9 / 0 | 2.1 / 0 | 20.1 / 0 |
| msacc phase transitions | 6.1 / 0 | 14.6 / 0 | 32.5 / 0 |
| slot entries | 1.0 | 2.1 | 4.2 (OTP 2.0) |

Fib 32 publishes 18.6 native parent records as interpreter frames per yield
and re-verifies them on resume. A native-loop call to an unprojected callee
costs 29.7k instructions: two scheduler slots and one interpreter slot. A
gen_server call takes four slots where OTP takes two: the alias reply and its
signal-path delivery each add one.

## Boot

| Component | base | tip | share of delta |
| --- | ---: | ---: | ---: |
| SHA-256 of the embedded bundle | 0.9M | 133.7M | 23.4% |
| Kernel I/O bootstrap Erlang (16,919 reductions) | 0 | 134.7M | 23.8% |
| `persistent_term:put` x9 | 0 | 81.8M | 14.4% |
| Module literal activation | 0 | 35.7M | 6.3% |
| Slot machinery during boot | 0 | 38.3M | 6.8% |
| Autoload preparation (more modules, raw-beam digest, admission) | 40.1M | 88.4M | 8.5% |
| Loading and lowering | 17.1M | 39.1M | 3.9% |
| Scheduler construction (BIF ABI fingerprint) | 10.6M | 41.7M | 5.5% |
| Archive parse, rest | 21.7M | 31.7M | 1.8% |

The tip boot runs the OTP kernel I/O processes (`user`, `user_drv`,
`standard_error`, `socket_registry`); `erlang:registered()` makes them
observable, so starting them lazily would be a divergence. The bootstrap runs
at about 14.5k instructions per reduction because every first call is cold
and pays the per-operation tax.

## Selective receive

Per skipped message (slope between 100 and 400 queued junk messages):
read-loan `is_tagged_tuple` 1,629 (38%), pid-keyed receive operations 1,248
(29%), dispatch prologue and postlude 1,457 (34%), module snapshot 169. The
mailbox cursor itself is about 420 instructions cheaper on tip.

## Reduction divergences found

- ETF: tip charges 618.8M reductions for the 500-iteration run, OTP 4.0M.
  Decode alone 379M against 234K.
- `=:=` on compound terms charges reductions on the rooted engine; OTP's
  `eq()` charges none.
- `element/2` as a guard `bif` charged a reduction (since fixed).

## Limits

- Cycles were not attributed separately. Cycle ratios exceed instruction
  ratios on every messaging row (gen_server cache misses are 346 times the
  historical default), from directory shards, `arc_swap` debt nodes, the
  origin index and by-value moves.
- The compiler, socket and TLS, compression, timer, distribution and
  scheduler-scaling rows were not attributed here.
- Removal fractions used for projections in the plan are engineering
  estimates on these deltas, not measurements.
