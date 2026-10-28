# Completed scheduler results, 2026-10-28

The completed scheduler result carries only its actual completed operation
failures; the entry boundary converts them to the existing interpreter error.
It retains the original exception and typed failure ownership without adding
an allocation to the handoff. Source and API reviews are clean. Strict
workspace all-target lint, affected scheduler controls, the integrated gate
and scheduler doctest pass;
this candidate has not repeated workspace nextest or full preflight.

The ordinary CLI parent is `d0dce0d490`, SHA-256
`0a6cd536a7b9b4a65876f39619808d911ecb453de5a6b964503d1bcaaf264c2a`. The
candidate source is `ef3937c6c21b72b05c43f3582d3aa27dc2e35c21`, SHA-256
`a5634bd0d9327dafd4daafa94ea55d46f508604bf5d22362d8319cf728c148fa`. Both
use ordinary default release builds, Rust 1.95, erly
`28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`, pinned OTP 29.0.5 and the same
frozen fixtures. Five A/A and five alternating A/B pairs per command check
complete expected OTP stdout and exit, with 100% hardware-counter coverage.
CPU is whole-child user plus system time; instructions include the common
wrapper. Ranges are observed minima and maxima, not confidence intervals.

| Command | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| Ring, 1,000 x 750K | 3,413.172 (3,379.843-3,419.970) | 3,338.203 (3,320.405-3,363.869) | -2.196% | -1.028% |
| gen_server, 300K | 13,626.660 (13,572.691-13,707.798) | 13,445.870 (13,406.730-13,569.467) | -1.327% | -0.164% |
| ETF, 500 | 4,486.220 (4,478.470-4,497.900) | 4,435.608 (4,432.088-4,438.935) | -1.128% | +0.024% |
| External call, 5M | 206.093 (204.806-207.966) | 206.222 (203.481-207.543) | +0.063% | -0.139% |
| Short append, 5M | 171.292 (170.130-180.048) | 170.146 (168.480-174.469) | -0.669% | +0.031% |

Ring, gen_server and ETF CPU ranges separate in the improving direction; all
five paired observations improve in each. ETF instructions increase despite
lower CPU. External-call and append CPU ranges overlap; no CPU change is
qualified for those rows. A/A CPU median changes range from -0.189% to
+0.646%. These are whole-child costs, not isolated slot latency.

Command peak RSS ranges overlap in all rows. The same immutable parent has
lower RSS in this window than in the earlier [empty-seat comparison](empty-materialization-2026-10-28.md).
That earlier executable mapping residency increase remains an observation, not
a demonstrated fixed heap cost or an established cause. These command peaks
do not establish population density or post-peak shrink.

The prior debug test composition sizes `RunResult` at 600 bytes and its driven
and completed-slot carriers at 1,016 and 1,128 bytes. The corresponding updated
debug sizes are 112, 528 and 640 bytes; these are type layouts, not density
measurements. Ordinary release assembly at the corresponding driver and
completed-slot paths reduces payload copies from 976 to 488 bytes and from
1,080 to 592 bytes. It still moves other fields and does not establish a
standalone 112-byte release copy.

A direct historical comparison uses three A/A and three alternating A/B pairs
against the coherent pre-C1/C3 reconstruction. The historical executable has
its own toolchain and default dependencies, described in the [historical
refresh](runtime-cost-refresh-2026-10-27.md#frozen-products-and-inputs).

| Command | Historical CPU ms | Candidate CPU ms | CPU ratio | Instruction ratio |
| --- | ---: | ---: | ---: | ---: |
| Ring | 825.031 | 3,340.073 | 4.048x | 3.821x |
| gen_server | 2,909.972 | 13,503.812 | 4.641x | 3.570x |
| ETF | 724.346 | 4,438.429 | 6.127x | 7.175x |

All CPU ranges separate in the more expensive direction. A/A CPU median changes
are +0.634%, +0.452% and +0.372%, respectively. These are whole-child costs
against a reconstruction, not the original executable or startup-subtracted
metrics. Only these three historical rows are refreshed. Other workloads,
density, scaling, mixed-load qualification and final DREAM/erly preflights
remain open. Do not multiply separate campaign
changes into a recovery claim.

## Replay

Use the [fixed-work method](runtime-cost-refresh-2026-10-27.md#measurement)
with the matching frozen executables and fixtures. Set `BASELINE`, `CANDIDATE`,
`WORKDIR`, `MEASURE_CPU`, `CONTROL_CPU`, `FIXTURE_DIR` and `EXPECTED` to
external paths and CPU selections. For the ring row:

```sh
taskset -c "$CONTROL_CPU" python3 scripts/perf-fixed-compare.py \
  --baseline "$BASELINE" --candidate "$CANDIDATE" --cpu "$MEASURE_CPU" \
  --reps 5 --timeout 90 --task-cpu wait4-total --peak-rss \
  --expected-stdout "$EXPECTED" --output "$WORKDIR/ring.json" -- \
  run "$FIXTURE_DIR/ring.beam" ring:run/2 1000 750000 --pa "$FIXTURE_DIR"
```

Serialize build and timing and keep raw captures outside the repository.
