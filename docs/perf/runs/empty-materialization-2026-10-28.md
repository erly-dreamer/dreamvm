# Empty materialization seat, 2026-10-28

The scheduler checks the admitted materialization seat before withdrawing its
value. The occupied path keeps the same owner and settlement; the empty path
avoids moving a large enum. The ordinary release assembly checks the seat tag
before its 6,488-byte copy. No public behavior or storage authority changes.
Independent source reviews, focused scheduler refusal, owner-transfer, spawn,
cleanup, effect-law and BEAM request-trace controls, strict owning lint and
workspace formatting pass. The full gate and workspace sweep have not been
repeated for this candidate.

The parent CLI is the retained-Young production source `70b542c04a`, SHA-256
`5fe91c65cb8d55afa8585ab283df19d9848d34f49cabfada09f754b5be02b386`. The
candidate is `d0dce0d490`, SHA-256
`0a6cd536a7b9b4a65876f39619808d911ecb453de5a6b964503d1bcaaf264c2a`. Both
use the ordinary default release build, Rust 1.95, erly `28b5`, pinned OTP
29.0.5 and the same frozen fixtures. Five A/A and five alternating A/B pairs
per command have complete expected OTP stdout and successful exit, with 100%
hardware-counter coverage. CPU is whole-child user plus system time;
instructions include the common wrapper. Ranges are observed minima and
maxima, not confidence intervals.

| Command | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| Ring, 1,000 x 750K | 3,453.677 (3,444.474-3,526.046) | 3,425.346 (3,413.726-3,477.119) | -0.820% | -0.632% |
| gen_server, 300K | 13,778.156 (13,681.139-13,902.208) | 13,601.577 (13,482.414-13,683.061) | -1.282% | -0.222% |
| ETF, 500 | 4,522.310 (4,516.650-4,534.954) | 4,489.164 (4,478.899-4,502.523) | -0.733% | -0.078% |
| External call, 5M | 206.383 (203.831-208.947) | 202.217 (200.117-205.061) | -2.019% | -0.058% |
| Short append, 5M | 175.566 (172.754-176.543) | 170.621 (168.115-171.605) | -2.817% | -0.024% |

ETF and short-append CPU ranges separate in the improving direction; ring,
gen_server and external-call ranges overlap. A/A CPU median changes range
from -0.536% to +1.087%. The screen does not establish a precise CPU change
for overlapping rows. The short append result uses only five pairs and is
sensitive to small absolute changes, so its median is not a precise latency
claim. These are complete child commands, not isolated seat latency, and the pre-C1/C3 historical rows and original metrics are not
refreshed. No recovery claim follows.

Command peak RSS medians increase by roughly 18-21 MiB in all five rows. A
separate held-startup probe with three paired observations finds executable
mapping RSS medians of 83,296 and 104,288 KiB. Anonymous-memory ranges overlap
(49,560-51,604 and 49,544-52,020 KiB). This identifies increased executable
mapping residency, not its cause; it does not establish a heap cause or rule
out a resource cost. Peak RSS and startup mappings do not qualify population
density or post-peak reclamation.

## Replay

Use the [fixed-work method](runtime-cost-refresh-2026-10-27.md#measurement) with
matching frozen executables, fixture inputs and complete pinned-OTP expected
stdout. Set `BASELINE`, `CANDIDATE`, `WORKDIR`, `MEASURE_CPU`, `CONTROL_CPU`,
`FIXTURE_DIR` and `EXPECTED` to suitable external paths and selections. For
example, the ring row is:

```sh
taskset -c "$CONTROL_CPU" python3 scripts/perf-fixed-compare.py \
  --baseline "$BASELINE" --candidate "$CANDIDATE" --cpu "$MEASURE_CPU" \
  --reps 5 --timeout 90 --task-cpu wait4-total --peak-rss \
  --expected-stdout "$EXPECTED" --output "$WORKDIR/ring.json" -- \
  run "$FIXTURE_DIR/ring.beam" ring:run/2 1000 750000 --pa "$FIXTURE_DIR"
```

Serialize builds and timing and retain captures outside the repository. The
remaining original workloads, density, scaling, mixed-load qualification and
final DREAM/erly preflights remain open.
