# Streaming non-string lists, 2026-10-29

The encoder now streams non-string list elements and patches their private
LIST_EXT length at completion, removing a complete spine prescan from both
sizing and output. This is an accepted intermediate CPU trade: the original ETF
workload improves, while ring uses more CPU. No historical recovery or clean
whole-runtime win is claimed.

## Products and method

| Product | DREAM source | Ordinary CLI SHA-256 |
| --- | --- | --- |
| Parent | `2f80d09c61` | `edbd51c88858a88036144bdef249621f5e5fbf9563bf553e32d43f94158aef13` |
| Initial prototype | `e935d08b55` | `c2e3a3d19b7c2fde2a44db0fdc85860213261176d41039832082d982b6247a94` |
| Selected candidate | `65fb93a786` | `4e88f6850536feb3aa3d7a8ad280900984572935818e8e595213b0f2a61497c6` |

Both products use Rust 1.95.0, erly
`28b5acf58fdad2925a9443cb035a42e8a4ac2ecb`, and
`cargo build --release --locked -p dreamvm-cli --bin dreamvm` with default
features and no observer or profiling overrides. The selected source adds
semantic controls and removes an unnecessary tail return from the prototype.
Its rebuilt executable differs, so it receives its own complete comparison;
results below identify the actual measured product.

Timing is serialized on the same verified work core with a constant powersave
governor. The controller uses a separate core. Each campaign has symmetric
warmups, A/A controls and alternating A/B pairs through perf-fixed-compare.py.
The selected ETF and gen_server campaigns have three pairs of each kind;
ring has nine. An earlier prototype campaign has its own independent ring
repeat and is not pooled with the selected product. Complete stdout and exit match pinned OTP 29.0.5. CPU is
whole-child user plus system time; hardware counters include the common wrapper.
Changes below are ratios of arm medians, not medians of paired changes.

## Original workloads

| Row | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change | A/A CPU change |
| --- | ---: | ---: | ---: | ---: | ---: |
| ETF, 3 pairs | 4,524.696 (4,517.369-4,546.259) | 4,267.820 (4,258.590-4,309.078) | -5.677% | -4.741% | -0.198% |
| Ring, 9 pairs | 3,276.853 (3,244.894-3,366.158) | 3,366.132 (3,341.535-3,378.999) | +2.725% | +0.000% | -0.629% |
| gen_server, 3 pairs | 13,709.318 (13,548.778-13,856.325) | 13,758.061 (13,700.435-14,190.085) | +0.356% | -0.001% | -0.396% |

ETF improves in all three pairs with separated CPU ranges. Ring is slower in
eight of nine pairs; its extreme CPU ranges overlap. The repeated adverse
result remains a cost, not a qualified precise universal percentage. A/A
ranges overlap for every row. gen_server ranges overlap and supply no CPU
change claim. A one-second activity capture spans the selected campaigns:
the work core's sibling peaks at 3% busy and the one-minute load ranges from
0.74 to 1.97. No builds or other timing campaigns overlap. Command peak RSS
is not population density, and no density result is claimed.

The initial prototype screen separately has 5.646% lower ETF CPU and 4.741%
fewer instructions in three pairs. Its independent nine-pair ring repeat has
1.896% higher CPU, unchanged instructions and separated CPU ranges with every
pair slower; its A/A median changes -0.089%. This evidence motivated closer
monitoring and a larger ring campaign for the final product. These are
separate frozen products, not one combined sample or a choice of best rows.

A bounded assembly comparison of the initial prototype with its parent finds
identical normalized instructions, sizes and stack reservations in run_slot,
both its closures, dispatch_instr, op_send, op_loop_rec, op_remove_message and
finish_or_request_selected_send. Addresses and RIP-relative operands relocate.
This identifies no changed instruction sequence in those functions, not a
cache/layout cause, every ring callee or the final executable. There is no
source-backed local correction to select. Do not open inline or layout variants
to chase this result.

The original workload contains long non-byte integer and tuple lists. The
producer now checks only the byte prefix before streaming non-string heads and
one tail, as OTP external.c enc_term_int and ENC_ONE_CONS do. Proper byte
strings retain their existing exact-length path. The stream validates the
final count and patches its owned header before local hashing, compression,
iovec publication or deferred MagicRef saves. Header admission is fallible
before mutation; a refusal retains the original stream and retry event.

The codec work reduction and ETF gain justify the intermediate trade. Keep
the parent as an additional control for the next shared-execution cut. A ring
improvement over this intermediate regression alone does not establish
recovery. The full original basket and its recorded metrics remain open.

## Qualification

Focused stream controls cover nested improper wire, malformed count/tail and
an injected refusal at actual header admission followed by the identical event.
The real scheduler fixture agrees with pinned OTP on exact bytes and reductions
for proper and improper non-byte-prefix cases. Lifecycle controls retain the
original source through output refusal, GC, arrivals, kill, suspend/resume and
owner migration. A joined nonzero byte-prefix/improper-tail control exhausts
the original seven-reduction allowance, refills it and verifies complete wire.
Existing CLI differentials cover local hashing, compression, iovec and the
reduction corpus. The latter uses tolerance bands and is not an exact oracle.
Source reviews are independent. Full release preflights remain required.

## Replay

Freeze both ordinary releases outside the repositories. Set BASELINE,
CANDIDATE, DREAM_SOURCE, FIXTURES, WORKDIR, MEASURE_CPU and CONTROL_CPU to
those products, source tree, retained fixture directory, external scratch and
verified distinct cores. EXPECTED_ETF contains complete pinned-OTP stdout.

```sh
taskset -c "$CONTROL_CPU" python3 "$DREAM_SOURCE/scripts/perf-fixed-compare.py" \
  --baseline "$BASELINE" --candidate "$CANDIDATE" --cpu "$MEASURE_CPU" \
  --output "$WORKDIR/etf.json" --task-cpu wait4-total --peak-rss --reps 3 \
  --expected-stdout "$EXPECTED_ETF" --timeout 180 -- \
  run "$FIXTURES/subsys_etf.beam" subsys_etf:run/1 500 --pa "$FIXTURES"
```

Use the same command shape with --reps 9 for ring.beam, ring:run/2, 1000
and 750000. Use --reps 3 for ping_pong_bench.beam, ping_pong_bench:run/1 and
300000; this row also uses the retained OTP helper directory on --pa. Use
each complete expected stdout file and distinct output paths. Raw captures
remain external while useful; permanent raw receipts are unnecessary.
