# Custody and Dispatcher effects, 2026-10-20

Retain the claim-backed resident custody and the selected in-Dispatcher send
paths. Matched ordinary CLI runs use less instruction work and task CPU on
both affected workloads. These results qualify the combined batch, without
attributing gains to individual custody, containment, peer, alias or self-send
changes.

The [raw samples](custody-and-dispatcher-effects-2026-10-20.json.zst) retain
complete output, CPU snapshots, executable hashes and source identities. This
campaign does not establish historical basket recovery or a native-execution
speedup.

## Sources and workloads

The control source is `0db204eef9eaee7928ac5e84e9dd92aae846437b`, which joins
the pre-custody implementation with upstream
`7647fa1fd6dc25a82bac307729752f25610e9e0f`. The candidate is
`8910728cade4f8d853769a01864cf41daf011cdf`, containing that same upstream.
Both use erly `5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`. Git retains the
control through its annotated performance-control tag and the candidate
through integration history.

The candidate replaces repeated directory custody checks with the body's
move-only generation claim, reuses containment during a Dispatcher run,
pre-admits task storage, and commits eligible peer, alias and on-heap self
sends through their selected current authorities. The later scoped published
opener and in-Dispatcher monitor/demonitor changes are absent from these
frozen products. Their evidence must remain separate.

Build both sources with `cargo build --release -p dreamvm-cli`, using ordinary
default features, no `test-observability` and no `RUSTFLAGS`. The builds use
separate persistent pool targets; their frozen products run from the same
comparison directory. Rust is 1.95.0.

Each wrapper invokes the neighboring frozen CLI and checks exact output before
emitting a work digest:

```sh
dreamvm run <fixtures>/ring.beam ring:run/2 1000 750000
dreamvm run <fixtures>/ping_pong_bench.beam ping_pong_bench:run/1 300000 \
  --pa <fixtures> --pa <fixtures>/otp
```

The ring passes a token through the authored process chain and returns `750`.
The gen_server driver performs 300000 increments, reads the final count and
stops the server; it returns `300000`. The source's introductory comment about
a read after each increment does not describe its loop body. The wrappers
preserve the real committed inputs. A pinned OTP 29.0.5 output-only oracle
agrees on both results; its fixture paths use `-pz` so the fixture `global`
module cannot shadow OTP's kernel module during boot.

This is the ordinary `run` product with its private scheduled VM, ordinary
kernel I/O bootstrap, code-path autoloading and default native configuration.
It measures the complete command, including parsing, setup and teardown.
No startup subtraction, work-only estimate or daemon/scaling claim is made.

## Method and results

The integrator pauses worker builds, tests, formatters and fixture compilers.
A precheck finds no remaining build or BEAM process. On the AMD RYZEN AI MAX+
395, all measured processes run on CPU 8 with the `powersave` governor; its
SMT sibling is CPU 24. The precheck records 1.12% host activity and 0.33% on
each selected logical CPU. A later in-campaign check records 100% on the
benchmark CPU and 0% on its sibling. Per-sample snapshots remain in the data.

`scripts/perf-fixed-compare.py` runs symmetric warmups, seven A/A pairs and
seven interleaved A/B pairs, using `--peak-rss` and
`--task-cpu wait4-total`. User-mode instructions and cycles include the Python
observation wrapper, workload wrapper and CLI. Child user-plus-system CPU and
peak RSS include the workload wrapper and its CLI child. These wrappers are
identical except for the executable basename. All output digests agree.

Changes compare A/B medians; CPU entries are baseline/candidate seconds.

| Workload | Instructions | Cycles | Child CPU, s | CPU change |
| --- | ---: | ---: | ---: | ---: |
| Ring 1000 x 750000 | -9.09% | -6.06% | 4.237077 / 3.980744 | -6.05% |
| Gen_server 300000 | -1.95% | -4.39% | 65.915790 / 63.030134 | -4.38% |

Ring A/A changes are -0.0006% instructions, +0.144% cycles and -0.128% CPU.
Gen_server A/A changes are +0.0002%, -0.305% and -0.411%, respectively.
The A/B CPU ranges are separated: ring spans 4.203 to 4.277 seconds versus
3.960 to 4.013; gen_server spans 65.674 to 67.011 versus 62.644 to 63.592.
The gains exceed these controls, so no additional timing samples are needed.

Peak-RSS medians change -0.03% for ring and +0.84% for gen_server, with
overlapping ranges. Allocation counts are not instrumented in these ordinary
CLI products. No memory saving or allocation-count claim is made.

## Structural evidence and limits

Real BEAM tests exercise zero route resolutions per yield, and zero
directory-generation reads per ring hop and gen_server call. The release
gen_server projection law stays below its
historical bound while counting actual `Pid::local_parts` entries; debug
invariant checks remain counted separately. Concurrent publication, claim
migration and lifecycle tests, foreign-PID rejection, receiver-side self-send
identity, alias ordering and original-caller panic containment provide the
corresponding correctness evidence. Fresh Luna and Sol source reviews precede
integration. This measurement record does not replace integrated validation.

The two gains do not refresh the original attribution percentages. Other
original basket rows, native frames, same-pid interop cost, scaling, and full
shipping acceptance remain open in the performance plan.
