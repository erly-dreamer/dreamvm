# Cold map holders, 2026-10-29

The selected runtime admits complete map query and update holders only when
their operations need them. Parked BEAM populations use less PSS both when
empty and after map work and collection. The repeated roughly 0.9% wide-query
CPU cost is an accepted workload-specific trade-off for this memory reduction.
The integrated gate and workspace nextest pass.

## Products and ownership

| Product | DREAM source | Ordinary CLI SHA-256 |
| --- | --- | --- |
| Parent | `80cfbf1323` | `dcb11cb98f636199c2a5e06082de44f3b930f551326400929b5fd3cebb53b359` |
| Candidate | `0c31268cd6` | `ed17958ee71d9dd1f1d7c28da9ee3844fcb6df090de279484b187f96127664b0` |

The parent runtime is identical to the current parent at `c07b010cc1`. Both
CLI products use Rust 1.95.0 and erly
`28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`, built with
`cargo build --release --locked -p dreamvm-cli --bin dreamvm` and default
features, without observer or profiling overrides. The complete query and
update holders retain their existing root, transfer and retirement semantics;
their boxes are admitted fallibly at the actual operation. The `maps:take`
transition reserves its update holder before withdrawing the query holder.

Debug layout inspection shows `ProcessImpl` changing from 16,496 to 12,208
bytes and `Task` from 17,592 to 13,304 bytes. The query and update holder
payloads remain 1,832 and 2,472 bytes when present. The separate terminal
cleanup remains 6,280 bytes. These layouts are not PSS attribution.

## Parked BEAM populations

Three complete campaigns per product use the existing same-child baseline and
FIFO-gated density harness. Each has a matching pinned OTP 29.0.5 control,
one scheduler, one repetition, 1,000-worker chunks and an 8 GiB incremental
memory cap. The address-space limit adds this cap to the observed baseline. The harness checks readiness, actual scheduler topology, process-count
conservation and host health. Values below are ranges of each campaign's
marginal PSS per worker, after subtracting that child's zero-worker baseline.
They are not whole-process peak RSS or a census of allocation ownership.

| Work before park | Workers | Parent KiB/worker | Candidate KiB/worker | OTP KiB/worker |
| --- | ---: | ---: | ---: | ---: |
| Empty | 10,000 | 36.17-36.19 | 25.54-25.94 | 2.81 |
| Empty | 100,000 | 34.84-34.87 | 24.63-24.65 | 2.60 |
| Map work, then collect | 10,000 | 47.79-48.25 | 37.50-37.55 | 2.79 |

The `map_work` fixture builds Flat and HAMT maps with runtime tuple keys,
performs updates, `maps:find` and `maps:take`, verifies the exact per-worker
digest, and drops the maps before full collection and parking. The coordinator
checks the scalar digest and waiting state for each worker. The selected
payload-entry count is zero; it is not an independent heap census. OTP
bytecode and the current dispatcher source establish the exercised query and
update paths, not a dynamic holder-allocation count. The post-work result
prices this particular complete consumer, including retained runtime capacity.

For replay, set `BASELINE`, `CANDIDATE`, `ERL` and `WORKDIR` to the frozen
products, pinned Erlang executable and a scratch directory outside the
repositories. Run each product in separate complete campaigns with the same
controls and no competing build or timing work:

```sh
python3 scripts/perf-process-density.py --dream-bin "$CANDIDATE" --erl "$ERL" \
  --counts 10000,100000 --payload empty --repetitions 1 \
  --chunk-processes 1000 --memory-cap-mib 8192 --output "$WORKDIR/empty.json"
python3 scripts/perf-process-density.py --dream-bin "$CANDIDATE" --erl "$ERL" \
  --counts 10000 --payload map_work --repetitions 1 \
  --chunk-processes 1000 --memory-cap-mib 8192 --output "$WORKDIR/map-work.json"
```

Use fresh output paths and repeat with `BASELINE`. Raw captures stay outside the
repository.

## Active map operations

The candidate adds fallible holder allocation at active admission. A fixed-work
comparison prices complete operations; it does not isolate the allocation's
cost. Initial campaigns use five A/A and five alternating A/B pairs. The two
repeats use nine of each. The same work core, powersave governor and symmetric
warmups apply; the sibling's observed activity peaks at 2.33%. A/A CPU ranges
overlap. Both CLI products check complete pinned-OTP stdout and exit. The query
benchmark checks its complete fixed-work digest and exit. CPU is whole-child
user plus system time; instructions include the common wrapper.

| Row and campaign | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| CLI literal values, 16, initial | 6,302.056 (6,285.902-6,323.831) | 6,358.781 (6,327.251-6,376.461) | +0.900% | -0.011% |
| CLI literal values, 16, repeat | 6,323.963 (6,275.169-6,338.450) | 6,329.185 (6,305.233-6,375.593) | +0.083% | -0.011% |
| Query wide64, initial | 846.857 (841.813-848.822) | 854.824 (852.933-861.366) | +0.941% | -0.652% |
| Query wide64, repeat | 845.949 (841.398-860.656) | 853.611 (849.882-860.972) | +0.906% | -0.658% |
| Query single1, initial | 15.188 (15.061-15.466) | 15.377 (15.090-15.415) | +1.244% | -0.009% |
| CLI runtime small integer, initial | 329.604 (326.154-334.547) | 329.866 (329.197-334.372) | +0.079% | +0.088% |
| CLI literal control, initial | 387.770 (384.259-393.742) | 385.734 (378.175-394.322) | -0.525% | +0.085% |

The initial literal-values CPU ranges separate, but the repeat overlaps and
only five of nine pairs are slower. Wide64 is slower in every initial pair
and eight of nine repeat pairs; repeat ranges overlap. Its repeated roughly 1%
CPU increase is an active-query cost to weigh against density, even though
instructions decrease. The short single1 and the two CLI control ranges overlap.

The query benchmark is a separate build class using the direct
`get-map-elements-wide-consumer` feature without test observability, not the
CLI allocator composition. Its parent and candidate SHA-256 values are
`cf69f5bb5bce0a97002addb469f3863b3ebc0d49f9bbe9ec2dac39829ed1302e` and
`90acbd3edfc2f725c4367fd3d1d2485a93a0c0c78e9bfd107bb8e12c24fd9f55`.

### Active comparison replay

Build the query benchmark in each source checkout and preserve each resulting
executable outside the repositories. The benchmark parent source is
`302d8bad5c`; the candidate is `0c31268cd6`. Use the reported hashes to verify
the frozen products. The ordinary CLI parent is runtime-equivalent to
`c07b010cc1`.

```sh
cargo bench --locked -p dreamvm-sched --bench get_map_elements_wide_consumer \
  --features get-map-elements-wide-consumer --no-run
```

Set `BASELINE` and `CANDIDATE` to the frozen CLI executables, `FIXTURES` to
the frozen fixture directory, `ERL` to pinned OTP 29.0.5, and `WORKDIR` to
external scratch. Select distinct verified `MEASURE_CPU` and `CONTROL_CPU`
cores. Generate the expected output by loading the individual fixture, so a
whole fixture tree cannot shadow OTP boot modules:

```sh
MAP_FIXTURE="$FIXTURES/map_ops_test" "$ERL" +S 1:1 -noshell \
  -eval "{module,map_ops_test}=code:load_abs(os:getenv(\"MAP_FIXTURE\")), io:format(\"~p~n\", [map_ops_test:map_update_effective_operands_fixed_work('literal-values-16')]), halt()." \
  > "$WORKDIR/literal-values.stdout"
taskset -c "$CONTROL_CPU" python3 scripts/perf-fixed-compare.py \
  --baseline "$BASELINE" --candidate "$CANDIDATE" --cpu "$MEASURE_CPU" \
  --reps 5 --timeout 90 --task-cpu wait4-total --peak-rss \
  --expected-stdout "$WORKDIR/literal-values.stdout" \
  --output "$WORKDIR/literal-values.json" -- \
  run "$FIXTURES/map_ops_test.beam" \
  map_ops_test:map_update_effective_operands_fixed_work/1 \
  "'literal-values-16'" --pa "$FIXTURES"
```

Use the same fixture entry with `runtime-smallint` or `literal-control` for
the other CLI rows. For the query benchmark set `QUERY_BASELINE` and
`QUERY_CANDIDATE` to its frozen executables:

```sh
taskset -c "$CONTROL_CPU" python3 scripts/perf-fixed-compare.py \
  --baseline "$QUERY_BASELINE" --candidate "$QUERY_CANDIDATE" \
  --cpu "$MEASURE_CPU" --reps 5 --timeout 90 --task-cpu wait4-total \
  --peak-rss --env DREAM_GET_MAP_ELEMENTS_WIDE_CASE=wide64 \
  --env DREAM_GET_MAP_ELEMENTS_WIDE_ROUNDS=4096 \
  --output "$WORKDIR/query-wide64.json"
```

The benchmark validates its result and emits the fixed-work digest. Change
`wide64` to `single1` for the short query row. Use nine pairs and fresh output
paths for the two repeated rows. For original ring, gen_server and ETF
controls use the existing [fixed-work method](runtime-cost-refresh-2026-10-27.md#measurement)
with five pairs and their original arguments. Serialize builds and timing;
keep raw captures outside the repositories.

## Original workload controls

Five A/A and five alternating A/B pairs use the same ordinary CLI products,
frozen workloads and exact pinned-OTP stdout. CPU is whole-child user plus
system time; instructions include the common wrapper. The measurement core's
sibling peaks below 1.3% activity in these captures. Ranges are observed
minima and maxima.

| Workload | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change | A/A CPU change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Ring, 1,000 x 750K | 3,320.586 (3,318.750-3,367.906) | 3,274.842 (3,274.040-3,282.471) | -1.378% | +0.070% | +0.376% |
| gen_server, 300K | 13,818.064 (13,586.226-14,154.960) | 13,588.361 (13,528.351-13,675.138) | -1.662% | +0.077% | -2.732% |
| ETF, 500 | 4,555.493 (4,540.559-4,558.106) | 4,517.399 (4,515.789-4,530.088) | -0.836% | -0.004% | -0.073% |

Ring and ETF CPU ranges separate in the improving direction. The gen_server
ranges overlap and its A/A drift exceeds the A/B median difference, so this
screen does not establish a gen_server CPU improvement. These current-parent
comparisons do not establish recovery against the historical baseline.

## Qualification and open work

The joined real-BEAM map accounting differential agrees with pinned OTP for
Flat and HAMT maps, both mailbox modes and binary-inclusive max-heap survivor
and kill cases. It retains a resident version and an unread self-message across
literal release and Minor/Full collection, and checks identity in the receiver.
This qualifies that scenario, not every shared HAMT interior or backing policy.

The density and active-operation trade is accepted. All integrated gate stages
pass, and workspace nextest completes with no failures. Native and Fiber
population density, full preflight, wider resource and lifecycle qualification,
and original pre-C1/C3 performance recovery remain open.
