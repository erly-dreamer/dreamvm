# Young-only collection control, 2026-10-27

The published Young-only collection and accounting cut reduces whole-child CPU
for a fixed number of requested Minor collections against its preceding
product. At 1,024, 32,768 and 262,144 retained Old list cells, the 256-round
control uses 14.72%, 70.36% and 87.27% less CPU respectively. A separate
matched comparison then finds a further 12.24%, 14.18% and 36.54% reduction
after removing redundant vacant-tail validation. Work still grows with the
retained list. These focused controls do not establish original benchmark
recovery or isolated GC latency.

## Products and control

| Product | DREAM source | Ordinary CLI SHA-256 |
| --- | --- | --- |
| Parent | `fe87693fb82dc17082fa08b40bd339c9f14dc0e9` | `2123a3b68b041122203cc94c3a5fc5db44f573ee77e9798a90eeb86e1bea8775` |
| Young-only candidate | `bc60ecbf65a038cd1ef0608d2ffcd3952496f8db` | `418070655acdac91c93097165ffa3096a60e6e88e2dee5d32b52d5fed4294720` |

Both products use erly `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`, Rust
1.95.0, OTP 29.0.5, Elixir 1.20.3-otp-29 and ordinary default CLI features,
built with `cargo build --release --locked -p dreamvm-cli --bin dreamvm`.
There are no profile, compiler-flag or test-observability overrides.

The shared [Erlang control](../../../scripts/perf-rigs/gc_old_young_control.erl)
has source SHA-256
`236a3f85c7674acf642743d49882264b4a11d917afcaa8fe3546442bad744931`.
The measured BEAM SHA-256 is
`962c6840ba24631ae32e8ad323cf769fe4ba0f48b3411d02447c54e19add8643`.
A worker retains the list through a final checksum, performs a setup Full and
confirmed Minor, and checks `old_heap_size >= 2 * OldCells`. Each round builds
and drops a 32-cell temporary list before requesting Minor, then checks the
exact `minor_gcs` increment. The final checksum verifies both lists. The
zero-round case uses the same module and Old size for setup and checksum.
Pinned OTP and both products match complete expected output for every row.

## Young-only paired results

Each row uses symmetric warmups, seven A/A pairs and seven alternating A/B
pairs on a quiet host, using the same verified work core and a separate
controller core. Builds and tests were stopped, and the powersave governor
remained unchanged. The fixed comparator checks complete stdout and successful
exit with a 90-second per-child limit. All recorded counters have 100%
coverage. Whole-child CPU is wait4 user plus system time; user instructions
include wrapper and child.
Command peak RSS is not process density. Values are medians; CPU ranges are the
seven A/B observations. A/A CPU median differences range from -0.37% to
-0.16%.

| Old cells | Rounds | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instructions change | Parent / candidate peak RSS MiB |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1,024 | 0 | 189.702 (186.801-191.340) | 186.916 (177.546-190.381) | -1.47% | -0.78% | 151.4 / 162.7 |
| 1,024 | 256 | 269.371 (255.416-272.707) | 229.718 (218.031-231.907) | -14.72% | -19.79% | 152.6 / 164.0 |
| 32,768 | 0 | 209.589 (197.776-216.652) | 212.695 (208.189-214.134) | +1.48% | +0.50% | 154.1 / 166.6 |
| 32,768 | 256 | 872.100 (868.366-881.834) | 258.525 (254.842-270.563) | -70.36% | -75.00% | 158.3 / 168.1 |
| 262,144 | 0 | 410.786 (409.798-413.851) | 409.980 (407.719-413.645) | -0.20% | +1.50% | 189.4 / 210.4 |
| 262,144 | 256 | 6,018.655 (6,006.880-6,051.477) | 766.263 (757.041-775.923) | -87.27% | -86.58% | 212.6 / 210.4 |

All 256-round CPU ranges are disjoint in the improving direction; the setup
CPU ranges overlap. Subtracting setup medians is only an approximate contrast,
not an isolated phase measurement. Candidate instruction differences between
256 and zero rounds are 1.514, 2.335 and 14.905 billion. Each includes list
allocation, collection, counter observation and loop work. Fixed live Young
work does not fix the Young reservation: OTP geometry also depends on Old size.
The result does not prove Old-size independence or identify a per-collection
latency.

A separate inherited user-cycle diagnostic on the candidate with 262,144 Old
cells and 4,096 rounds attributes 75.95% of sampled cycles to
`DirectCollectionPlan::prepare` and 14.11% to `DirectBuffer::prepare`; it had
about 6,000 samples and no lost samples. This diagnostic is not the timed
256-round comparison. Source inspection identifies repeated validation of the
vacant Young tail and fresh Young-buffer initialization as investigation
points. The symbol-level profile does not allocate all plan samples to a
specific inlined operation, and does not establish an Old-payload traversal.

## Vacant-tail validation deletion

A second campaign compares the Young-only product above as parent with the
reviewed deletion of redundant collection-plan validation of the private vacant
suffix. Live-range, object and start checks and the separate stopped-growth
validation remain. The selected source is
`d37f9d34ce2a730de6d01e4eb5d6dd9513ac2554`, and its ordinary CLI SHA-256 is
`11edbac83065aeb0777306ae911ba048511ae0f3fde5757a3f58ff9bb021c8be`.
It uses the same build class, toolchain, BEAM and exact-output oracle. The full
TERM library, strict owning lint, formatting and independent reviews pass.

This separate campaign uses the same quiet-host method, warmups, seven A/A and
seven alternating A/B pairs, full-output checks and 100% counter coverage. A/A
CPU median differences range from -1.69% to +0.44%. The table reports medians
and A/B CPU ranges; RSS remains command peak.

| Old cells | Rounds | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instructions change | Parent / candidate peak RSS MiB |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1,024 | 0 | 185.812 (176.366-189.408) | 187.998 (186.618-191.190) | +1.18% | -0.19% | 162.0 / 162.5 |
| 1,024 | 256 | 230.345 (222.708-232.876) | 202.146 (196.200-206.419) | -12.24% | -23.64% | 161.9 / 163.8 |
| 32,768 | 0 | 209.169 (198.473-213.005) | 208.281 (194.295-212.179) | -0.42% | -0.14% | 164.9 / 167.3 |
| 32,768 | 256 | 268.884 (258.250-276.521) | 230.757 (222.957-234.930) | -14.18% | -29.32% | 164.9 / 167.4 |
| 262,144 | 0 | 421.723 (414.828-425.833) | 416.358 (412.275-424.737) | -1.27% | -0.79% | 209.1 / 210.3 |
| 262,144 | 256 | 774.341 (759.078-778.149) | 491.374 (486.296-505.133) | -36.54% | -51.46% | 209.3 / 210.9 |

The 256-round CPU ranges are disjoint in the improving direction; setup ranges
overlap. Candidate instruction differences between 256 and zero rounds are
approximately 0.362, 0.470 and 2.111 billion. This approximate subtraction
still includes the other per-round work and cannot isolate collection latency.
Young capacity and fresh-buffer initialization remain a cost to investigate;
the retained-list slope is not evidence of an Old graph traversal. The earlier
Young-only comparison and this deletion comparison have different parents and
are not combined into a single measured percentage.

## Replay

Set `WORKDIR`, `BASELINE`, `CANDIDATE`, `MEASURE_CPU` and `CONTROL_CPU` to
existing paths and separate CPU selections. Compile once with pinned OTP and
verify the source hash. The measured BEAM hash identifies the original artifact;
compiler metadata may vary with source path in a portable rebuild. Check that
both products match the pinned OTP output. Keep output and expected files
outside the repository and use the quiet-host procedure before timing.

```sh
mkdir -p "$WORKDIR"
oracle_bin="$(mise where erlang)/bin"
"$oracle_bin/erlc" -o "$WORKDIR" scripts/perf-rigs/gc_old_young_control.erl
sha256sum scripts/perf-rigs/gc_old_young_control.erl \
  "$WORKDIR/gc_old_young_control.beam"
for cells in 1024 32768 262144; do
  for rounds in 0 256; do
    "$oracle_bin/erl" +S 1:1 +sbwt none -noshell -pa "$WORKDIR" -eval \
      "io:format(\"~p~n\", [gc_old_young_control:run($cells,$rounds,32)]), halt()." \
      > "$WORKDIR/expected-$cells-$rounds.txt"
    taskset -c "$CONTROL_CPU" python3 scripts/perf-fixed-compare.py \
      --baseline "$BASELINE" --candidate "$CANDIDATE" --cpu "$MEASURE_CPU" \
      --reps 7 --timeout 90 --task-cpu wait4-total --peak-rss \
      --expected-stdout "$WORKDIR/expected-$cells-$rounds.txt" \
      --output "$WORKDIR/old-$cells-rounds-$rounds.json" -- \
      run "$WORKDIR/gc_old_young_control.beam" gc_old_young_control:run/3 \
      "$cells" "$rounds" 32 --pa "$WORKDIR"
  done
done
```
