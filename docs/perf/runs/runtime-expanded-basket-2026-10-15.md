# Integrated authored CPU screen, 2026-10-15

All retained workloads and the added full authored CPU/parser inputs return
matching output on the integrated default, reconstructed historical default,
reconstructed historical interpreter and pinned OTP. Every integrated row still
misses historical default performance in this round. This screen expands the
known unfinished work; it does not establish recovery or small timing gains.

The [commands, counters, outputs and identities](runtime-expanded-basket-2026-10-15.json)
retain the ordinary release product frozen at
`experiment/runtime-expanded-basket-20261015`. It includes event-driven native
service, plain startup dictionaries, ordered host operations, receive-source
revalidation, hosted exception reporting and the integrated upstream
performance work. Scoped term-control execution remains disabled. Later native
atom-guard and generated process-import work is absent.

## Method and comparators

The integrator obtains CPU-hold acknowledgements from every worker, verifies
no compiler or test workload remains, and pins commands to CPU 2. Product order
rotates between rows. Every command succeeds, stdout agrees across products,
and all requested counters are fully scheduled. The governor remains
`powersave`. Workers resume after the screen and separate profiles finish.

The screen is one round without an A/A noise control. The added input sizes
come from the canonical CPU and subsystem scripts: parser 1 MiB x 200, mutual
recursion 40, tail-call chain 100M, external calls 100M and identity append
200M. Smaller retained rows stay separately named. The runner enforces its
90-second per-command bound and kills and reaps its process group on timeout;
no command times out.

Current and reconstructed historical products use Rust 1.95.0. Historical
source originally pins Rust 1.94.0 and embeds OTP 29.0.1; current fixtures and
the fresh stock OTP executable use 29.0.5. The sidecar retains historical
source-archive/fingerprint provenance, fixture hashes and stock BEAM identity.
These are product comparisons with those limits, not an isolated architectural
counterfactual. Whole-command measurements include each launcher, code
admission, startup and shutdown; there is no boot subtraction.

## Recorded task-clock

Values are the requested perf `task-clock:u` event in seconds. User-mode
instructions and cycles are retained alongside them. A single round cannot
certify parity or a small difference.

| Workload | Integrated | Historical default | Historical interpreter | Pinned OTP |
| --- | ---: | ---: | ---: | ---: |
| External calls, 5M | 0.17337 | 0.05617 | 1.42198 | 0.10830 |
| Identity append, 5M | 0.19306 | 0.02889 | 0.68054 | 0.11328 |
| Counters, 4 x 500K | 0.22028 | 0.11658 | 0.54777 | 0.10789 |
| ETF, 500 | 13.02318 | 0.72112 | 0.71742 | 0.16169 |
| Parser, retained 20 passes | 1.41976 | 0.22315 | 0.47039 | 0.09091 |
| Ring, 1000 x 750K | 4.22454 | 0.83901 | 0.78010 | 0.24500 |
| Gen_server, 300K | 20.75270 | 2.93649 | 2.94641 | 0.32483 |
| Fib 37 | 0.31545 | 0.13797 | 6.99571 | 0.21078 |
| Counters, authored 4 x 3M | 0.94806 | 0.61342 | 3.31619 | 0.26274 |
| Published ring, 1000 x 100K | 0.68922 | 0.12816 | 0.11951 | 0.10233 |
| Published gen_server, 10K | 0.78446 | 0.12047 | 0.11569 | 0.08870 |
| Published fib 35 | 0.16373 | 0.06433 | 2.69582 | 0.12954 |
| Parser, authored 200 passes | 13.53980 | 2.05602 | 4.33648 | 0.17468 |
| Mutual recursion, authored 40 | 1.20216 | 0.56931 | 31.07042 | 0.59690 |
| Tail-call chain, authored 100M | 0.18405 | 0.11333 | 4.61455 | 0.18392 |
| External calls, authored 100M | 2.04598 | 0.45106 | 27.44768 | 0.63535 |
| Identity append, authored 200M | 4.88919 | 0.54234 | 26.01318 | 1.38540 |

## Separate diagnostic profiles

The unchanged full parser and 300K gen_server commands also run under 199 Hz
user-cycle sampling with 16 KiB DWARF captures. Parser returns the same tuple
as the screen, with 2,737 samples and none lost. Gen_server returns `300000`,
with 4,174 samples and none lost. Profiled runs do not supply the table above.

Parser self shares include the shared owner read-loan symbol (30.01 percent),
selected binary-match scanner (9.29), SmallVec push (8.83), trace-retirement
drain (5.30) and scalar binary-match source lending (4.41). Gen_server remains
spread across dispatch, generation validation, shared ownership, trace drain,
allocation and semantic operations. Its leading individual self symbols are
dispatch instruction (5.23 percent), run slot (3.83) and generation key (3.52).

Inlining, shared helper symbols and unresolved addresses limit attribution.
Read-loan self share does not isolate loan acquisition, and a flat symbol list
does not prove which caller incurs a cost. Inspect the complete binary scanner
producer and consumer before changing source lending or adding state. Raw
captures, commands, stdout, reports and hashes remain available.

Subsystem socket/TLS, codec/timer, application/compiler, startup, distribution,
memory and scaling obligations still need their own retained inputs and
metrics. Neither these completed CPU rows nor the separate population
completion establish release performance acceptance.
