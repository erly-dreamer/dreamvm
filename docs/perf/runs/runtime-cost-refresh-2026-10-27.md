# Published runtime CPU refresh, 2026-10-27

All seventeen retained CPU commands remain above the reconstructed coherent
pre-C1/C3 reference. Every historical/candidate CPU range is disjoint, with
higher current cost. The published ownership and correctness work does not
establish performance recovery.

## Frozen products and inputs

| Identity | Historical reconstruction | Published product |
| --- | --- | --- |
| DREAM | `1461a5bf5709fbff8ef985ed188cf004e5c6d568` | `d37f9d34ce2a730de6d01e4eb5d6dd9513ac2554` |
| erly | `9fdd1a60d8cc555a267cdb044780d63b4ceef442` | `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb` |
| Rust | 1.94.0 | 1.95.0 |
| Embedded OTP | 29.0.1 | 29.0.5 |
| Embedded Elixir | 1.20.2-otp-29 | 1.20.3-otp-29 |
| CLI features | original default unsafe-arena, unsafe-jit, embedded-otp, embedded-elixir, embedded-source, alloc-jemalloc | default embedded-otp, embedded-elixir, embedded-source, alloc-jemalloc |

The historical executable SHA-256 is
`7a75797b69d6d52795ce846179f2a960f2f173e6b7fe42ee7e9f2ad7dc0cd97f`;
the current executable SHA-256 is
`11edbac83065aeb0777306ae911ba048511ae0f3fde5757a3f58ff9bb021c8be`.
The current build uses `cargo build --release --locked -p dreamvm-cli --bin
dreamvm`, without profiling, test-observation, private experiment, RUSTFLAGS or
profile overrides. Historical unsafe options describe only that reconstruction.

The historical side is rebuilt from the coherent August source and original
build class, not the original August executable. This is a same-host product
comparison across their recorded toolchains and embedded runtimes, not an
isolated C1/C3 counterfactual or a selection of per-row historical minima.
The [preserved reference](pre-c1-c3-baseline-summary.md) owns that distinction.

Both products load identical frozen inputs. The sorted relative-path SHA-256
manifest covers 568 BEAM files, including fixture OTP helpers; its aggregate is
`ce54fe19316da106e8a5a18f69112c6e7f64551cf83535adb24e2fbafecdfc0b`.
Pinned OTP 29.0.5 supplies complete expected stdout, including newlines. All
measured invocations match those bytes and exit successfully. OTP is the
semantic oracle here, not a timed performance leg.

## Measurement

Each row uses symmetric warmups, seven A/A pairs and seven alternating A/B
pairs through `scripts/perf-fixed-compare.py`, with a 90-second process-group
deadline, `--task-cpu wait4-total`, `--peak-rss` and `--expected-stdout`.
Builds and tests have stopped. Both products use one verified core,
orchestration uses another, and the powersave governor is unchanged.
Raw captures and host details stay outside the repositories.

CPU is the direct child's wait4 user plus system time, including startup and
shutdown. User-only instructions and cycles cover the common Python wrapper
and inherited child. No startup estimate is subtracted. RSS is command peak,
not parked-process PSS, live heap occupancy or density. Configured counter
workers are workload inputs, not proof of scheduler placement or scaling.

Counters have 100% coverage. Historical A/A CPU median differences span
-2.99% to +4.14%; short commands are more sensitive to fixed overhead and
noise. Values below are medians; recorded ranges are observed sample minima
and maxima, not confidence intervals.

For replay, set `BASELINE` and `CANDIDATE` to the verified frozen executables,
`FIXTURES` to the frozen fixture tree, and `WORKDIR` to session scratch outside
the repositories. Select distinct verified measurement and control cores.
The gen_server row needs the frozen OTP-helper directory as an additional
code path; other rows use the fixture root alone.

```bash
oracle_erl="$(mise where erlang)/bin/erl"
"$oracle_erl" +S 1:1 +sbwt none -noshell \
  -pz "$FIXTURES" -pz "$FIXTURES/otp" \
  -eval 'io:format("~p~n", [ping_pong_bench:run(300000)]), erlang:halt(0).' \
  > "$WORKDIR/gen_server.stdout"
taskset -c "$CONTROL_CPU" python3 scripts/perf-fixed-compare.py \
  --baseline "$BASELINE" --candidate "$CANDIDATE" --cpu "$MEASURE_CPU" \
  --reps 7 --timeout 90 --task-cpu wait4-total --peak-rss \
  --expected-stdout "$WORKDIR/gen_server.stdout" \
  --output "$WORKDIR/gen_server.json" \
  -- run "$FIXTURES/ping_pong_bench.beam" ping_pong_bench:run/1 300000 \
  --pa "$FIXTURES" --pa "$FIXTURES/otp"
```

Replay the other rows with their corresponding fixture, MFA arity and arguments
from the table. Check the quiet window and governor separately; the harness
does not certify them.

## Historical comparison

Cost is current divided by historical; lower is better.

| Workload and arguments | Historical CPU (s) | Current CPU (s) | CPU cost | Instruction cost | Historical / current RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| `ring:run(1000,750000)` | 0.84182 | 3.46542 | 4.117x | 3.980x | 99.78 / 215.82 |
| `ring:run(1000,100000)` | 0.12855 | 0.64702 | 5.033x | 5.639x | 99.60 / 214.52 |
| `ping_pong_bench:run(300000)` | 2.96132 | 15.83358 | 5.347x | 3.947x | 174.19 / 185.62 |
| `ping_pong_bench:run(10000)` | 0.11915 | 0.68331 | 5.735x | 5.475x | 100.39 / 160.73 |
| `callext_bif_loop:run(5000000,[0])` | 0.02758 | 0.16929 | 6.138x | 5.996x | 99.23 / 157.68 |
| `callext_bif_loop:run(200000000,[0])` | 0.53228 | 0.90004 | 1.691x | 1.618x | 99.02 / 158.52 |
| `jit_callext_a:run(5000000,0)` | 0.03443 | 0.19900 | 5.780x | 4.555x | 98.29 / 157.04 |
| `jit_callext_a:run(100000000,0)` | 0.44333 | 1.08463 | 2.447x | 1.861x | 98.28 / 158.60 |
| `subsys_counters:run(4,500000)` | 0.11387 | 0.32241 | 2.831x | 2.992x | 99.88 / 159.96 |
| `subsys_counters:run(4,3000000)` | 0.61133 | 1.15458 | 1.889x | 1.895x | 98.94 / 160.72 |
| `subsys_binparse:run(1048576,20)` | 0.22220 | 1.18884 | 5.350x | 4.357x | 109.73 / 182.38 |
| `subsys_binparse:run(1048576,200)` | 2.07275 | 10.51906 | 5.075x | 3.786x | 121.95 / 181.64 |
| `fib:fib(35)` | 0.06096 | 0.19788 | 3.246x | 3.109x | 99.49 / 157.52 |
| `fib:fib(37)` | 0.13270 | 0.27068 | 2.040x | 1.946x | 99.75 / 158.48 |
| `rec_mutual:mf(40)` | 0.57055 | 0.69174 | 1.212x | 1.307x | 99.36 / 158.12 |
| `jit_tailchain:run(100000000)` | 0.11345 | 0.21025 | 1.853x | 2.295x | 97.76 / 159.67 |
| `subsys_etf:run(500)` | 0.71880 | 5.62718 | 7.829x | 8.754x | 104.64 / 179.09 |

No CPU row reaches historical parity. Mutual recursion is nearest at 1.212x;
ETF is furthest at 7.829x. This is the complete seventeen-command CPU screen,
not qualification of every original workload or metric family.

The [performance plan](../../plans/otp-performance-gap-closure.md) retains
original startup-subtracted counters, wall workloads, socket/TLS, compression,
timers, compiler, distribution, memory, interop and scaling qualification.
The full workspace sweep has not been repeated after the focused repairs, and
final DREAM and erly preflights remain outstanding. These results do not
establish full performance recovery.

## Focused ETF frame admission

A later focused comparison moves only the ETF map cursor into fallibly
admitted storage. Admission precedes the map header; source and stream remain
unchanged on refusal. A live map retains its cursor through progress and
traps. Ordinary, deterministic, iovec and size consumers keep their existing
wire, reduction and ownership contracts. This is a separate campaign from the
seventeen-row table above, whose selected product remains unchanged.

The parent is that table's published product. The focused candidate is DREAM
`148af23d5440234a5c963af841230a6fd48c89ee`, ordinary CLI SHA-256
`550ea35a4fb30e882ec12a460fa3a5a1b78226204eebdecfb96e63ef4e53cf08`.
Both share the current erly, toolchain, embedded runtimes and default release
build class above. The original ETF row uses the same frozen BEAM inputs.
Each focused row uses symmetric warmups, seven A/A pairs and seven alternating
A/B pairs, complete pinned-OTP stdout, the same core controls and 100% counter
coverage. CPU is whole-child wait4 user plus system time; instructions include
the common wrapper. Values are medians and ranges are observed minima/maxima.

| Workload | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change | Parent / candidate peak RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Original `subsys_etf:run(500)` | 5,629.222 (5,617.410-5,673.331) | 5,103.719 (5,101.399-5,114.220) | -9.335% | -2.709% | 172.13 / 172.98 |
| Empty map, 100,000 rounds | 1,408.751 (1,389.774-1,447.406) | 1,399.170 (1,390.374-1,409.117) | -0.680% | +0.481% | 154.81 / 159.20 |
| Flat map, 8 pairs, 20,000 rounds | 501.851 (495.590-508.085) | 485.998 (481.348-492.202) | -3.159% | -0.874% | 154.80 / 157.17 |
| HAMT, 256 pairs, 500 rounds | 269.891 (268.229-274.206) | 259.593 (258.285-264.098) | -3.816% | -1.301% | 156.81 / 157.20 |
| Deterministic Flat, 8 pairs, 20,000 rounds | 569.395 (562.093-571.731) | 548.757 (538.405-554.624) | -3.625% | -1.103% | 156.32 / 158.41 |
| Deterministic HAMT, 256 pairs, 500 rounds | 378.293 (374.290-383.291) | 372.075 (364.296-382.889) | -1.644% | -1.131% | 154.34 / 157.78 |

The original ETF, ordinary Flat and HAMT, and deterministic Flat CPU ranges
are disjoint in the improving direction. Empty and deterministic HAMT ranges
overlap, so their CPU changes are not qualified; deterministic HAMT sorting
also varies with the seed. The original ETF A/A CPU difference is +0.030%.
The map controls validate the first round trip and every subsequent version
prefix and byte length; they are not a per-iteration byte-equality oracle.

A separate matched historical ETF comparison gives 716.953 ms for the
reconstruction and 5,103.505 ms for this candidate, or 7.118x CPU and 8.517x
instructions. The ranges are disjoint. This is still whole-child CPU against
the reconstructed historical executable, not the original startup-subtracted
metric or unavailable original binary. Disassembly shows the frame changing
from 440 to 96 bytes and former memcpy calls becoming inline moves. That
diagnostic is not a density measurement.

For the map controls, compile this source with pinned OTP, then use the same
fixed comparator and quiet-host method as above. Set `WORKDIR`, `BASELINE`,
`CANDIDATE`, `MEASURE_CPU` and `CONTROL_CPU` outside the repository. The
measured source SHA-256 is
`1cfdd3950fd7aadb8e955226721ca80a3c6219bd8bab07d258413ebe52c7fff6` and its
original BEAM SHA-256 is
`ec372c647f8ed0c5b70d1db57a40515422183dab567a5dfb8cb01b4fce22e01a`.
A rebuilt BEAM can differ in path-sensitive compiler metadata.

```erlang
%% Session control for complete ETF map encoding, not historical recovery.
-module(etf_map_admission_control).
-export([run/3]).

run(Width, Rounds, Options) ->
    Map = maps:from_list([{I, I + 1} || I <- lists:seq(1, Width)]),
    First = term_to_binary(Map, Options),
    true = binary_to_term(First) =:= Map,
    Size = byte_size(First),
    {Done, Valid} = loop(Rounds, Map, Options, Size, 0, true),
    {Width, Size, Done, Valid}.

loop(0, _Map, _Options, _Size, Done, Valid) ->
    {Done, Valid};
loop(N, Map, Options, Size, Done, Valid) ->
    Bytes = term_to_binary(Map, Options),
    Prefix = case Bytes of <<131, _/binary>> -> true; _ -> false end,
    loop(N - 1, Map, Options, Size, Done + 1,
         Valid andalso Prefix andalso byte_size(Bytes) =:= Size).
```

Save it as `$WORKDIR/etf_map_admission_control.erl`, then run each of
`0 100000 []`, `8 20000 []`, `256 500 []`, `8 20000 [deterministic]` and
`256 500 [deterministic]` using the same `run/3` arguments on both products.
For example, this replays ordinary Flat:

```bash
oracle_bin="$(mise where erlang)/bin"
"$oracle_bin/erlc" -o "$WORKDIR" "$WORKDIR/etf_map_admission_control.erl"
"$oracle_bin/erl" +S 1:1 +sbwt none -noshell -pz "$WORKDIR" \
  -eval 'io:format("~p~n", [etf_map_admission_control:run(8,20000,[])]), erlang:halt(0).' \
  > "$WORKDIR/flat.stdout"
taskset -c "$CONTROL_CPU" python3 scripts/perf-fixed-compare.py \
  --baseline "$BASELINE" --candidate "$CANDIDATE" --cpu "$MEASURE_CPU" \
  --reps 7 --timeout 90 --task-cpu wait4-total --peak-rss \
  --expected-stdout "$WORKDIR/flat.stdout" --output "$WORKDIR/flat.json" -- \
  run "$WORKDIR/etf_map_admission_control.beam" etf_map_admission_control:run/3 \
  8 20000 '[]' --pa "$WORKDIR"
```


## Focused ETF list traversal

A subsequent focused product reads both children of each list cell through one
qualified owner loan. Byte eligibility, list termination, reductions and wire
format retain their existing contracts. This comparison uses the frame-admission
candidate above as parent and does not refresh the seventeen-row screen.

The candidate is DREAM `7209259bfc2c0689a44d6a96f061436df2873e46`, with
ordinary CLI SHA-256
`3aee21b20bdf5be9e89120fb6fa3b4eb1073499dfccd889c665a487b3e97a3d3`.
The products use the same erly, pinned toolchain, embedded runtimes and release
build class. Each row uses the same comparator and controls described above:
symmetric warmups, seven A/A and seven alternating A/B pairs, complete
pinned-OTP stdout and 100% counter coverage. CPU includes the whole child;
instructions include the common wrapper. Ranges are observed minima/maxima.

| Workload | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| Original `subsys_etf:run(500)` | 5,116.657 (5,102.091-5,124.466) | 4,527.460 (4,524.752-4,533.229) | -11.515% | -15.859% |
| Byte list, 65,535 cells, 20 rounds | 726.554 (721.443-731.280) | 393.843 (391.186-401.891) | -45.793% | -46.474% |
| Byte list, 65,536 cells, 20 rounds | 947.957 (944.137-960.479) | 584.316 (581.776-587.894) | -38.360% | -42.653% |

Each CPU range is disjoint in the improving direction. The original ETF A/A
CPU median difference is +0.059%; the byte controls are +0.057% and -0.491%.
The byte controls include list construction, a first round trip and twenty
encodings with CRC checks. They are whole-child workloads, not isolated BIF
latency. Command peak RSS is not process density.

A separate matched historical ETF comparison gives 717.049 ms for the
reconstruction and 4,522.137 ms for this candidate, or 6.307x CPU and 7.166x
instructions, with disjoint CPU ranges. This is whole-child CPU against the
reconstructed historical executable, not the original startup-subtracted
metric or unavailable original binary. It does not establish recovery.

For the byte controls, compile the following source with pinned OTP and use the
same fixed comparator and quiet-host method above. The source SHA-256 is
`47426c58779c3efb03d4c34b1ef18a2726d19fa4993b2dff9240fbf645d34293`;
the measured BEAM SHA-256 is
`12f5544dc1483c87f7d9781bd48307fb0770d493aa33814faded59b5d0095ce7`.
A rebuilt BEAM can differ in path-sensitive compiler metadata.

```erlang
-module(etf_byte_list_control).
-export([run/2]).

run(Length, Rounds) ->
    List = lists:duplicate(Length, 42),
    First = term_to_binary(List),
    true = binary_to_term(First) =:= List,
    Expected = erlang:crc32(First),
    {Done, Valid} = loop(Rounds, List, Expected, 0, true),
    {Length, byte_size(First), Expected, Done, Valid}.

loop(0, _List, _Expected, Done, Valid) ->
    {Done, Valid};
loop(N, List, Expected, Done, Valid) ->
    Bytes = term_to_binary(List),
    loop(N - 1, List, Expected, Done + 1,
         Valid andalso erlang:crc32(Bytes) =:= Expected).
```

Save it as `$WORKDIR/etf_byte_list_control.erl` and run both lengths with the
same arguments on each product. For example:

```bash
oracle_bin="$(mise where erlang)/bin"
"$oracle_bin/erlc" -o "$WORKDIR" "$WORKDIR/etf_byte_list_control.erl"
"$oracle_bin/erl" +S 1:1 +sbwt none -noshell -pz "$WORKDIR" \
  -eval 'io:format("~p~n", [etf_byte_list_control:run(65535,20)]), erlang:halt(0).' \
  > "$WORKDIR/list.stdout"
taskset -c "$CONTROL_CPU" python3 scripts/perf-fixed-compare.py \
  --baseline "$BASELINE" --candidate "$CANDIDATE" --cpu "$MEASURE_CPU" \
  --reps 7 --timeout 90 --task-cpu wait4-total --peak-rss \
  --expected-stdout "$WORKDIR/list.stdout" --output "$WORKDIR/list.json" -- \
  run "$WORKDIR/etf_byte_list_control.beam" etf_byte_list_control:run/2 \
  65535 20 --pa "$WORKDIR"
```


## Focused borrowed dispatcher context

A subsequent focused product borrows dispatcher service handles through the
existing owner instead of repeatedly cloning them. It is compared with the
joined-list product above, using the same frozen inputs, pinned tools, default
release build class and quiet-host method. This does not refresh the
seventeen-row screen or the separate historical ETF comparison.

The candidate is DREAM `f56b56c8c0d61648f952926b1a6b91f4eb645c74`, with
ordinary CLI SHA-256
`c15394db7c7c72f70b859cd118fae3ce01073a5575ee030ed682a2f15ab317e5`.
Each row has symmetric warmups, seven A/A and seven alternating A/B pairs,
complete pinned-OTP stdout and 100% counter coverage. CPU is whole-child
wait4 user plus system time; instructions include the common wrapper. Ranges
are observed minima/maxima.

| Workload | Parent CPU ms (range) | Candidate CPU ms (range) | CPU change | Instruction change |
| --- | ---: | ---: | ---: | ---: |
| `ring:run(1000,750000)` | 3,471.793 (3,461.067-3,495.922) | 3,359.314 (3,344.572-3,414.079) | -3.240% | -0.670% |
| `ping_pong_bench:run(300000)` | 15,704.337 (15,636.389-15,922.084) | 15,469.980 (15,352.685-15,698.447) | -1.492% | -0.415% |
| `jit_callext_a:run(100000000,0)` | 1,087.104 (1,083.330-1,092.241) | 1,078.359 (1,073.865-1,119.419) | -0.804% | -0.097% |

Ring CPU ranges are disjoint and all seven paired observations improve. The
other CPU ranges overlap, so their median changes do not qualify a CPU gain.
Instruction ranges are disjoint in the improving direction for all three.
A/A CPU median differences are +0.220%, +0.213% and -0.154% respectively.
Peak RSS ranges overlap; command peak RSS is not process density. No direct
historical measurement was made for this candidate.

Replay with the comparator and pinned oracle setup above. In addition to the
existing gen_server command, select the following fixture, MFA and arguments
for both the oracle and comparator:

```text
ring.beam          ring:run/2           1000 750000
jit_callext_a.beam jit_callext_a:run/2  100000000 0
```

The integrated gate, affected runtime tests, native-only compile and strict
lint passed for this cut. The full workspace sweep has not been repeated after
the earlier repairs; final DREAM and erly preflights remain outstanding.
