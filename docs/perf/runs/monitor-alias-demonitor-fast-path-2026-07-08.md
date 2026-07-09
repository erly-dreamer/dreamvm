# Monitor Alias Demonitor Fast Path - 2026-07-08

## Question

After direct small-tuple construction, the focused
`ping_pong_bench:run/1 100000` profile still showed `monitor/3` option parsing
under the `gen_server` call path. OTP's `gen:call` uses the fixed
`erlang:monitor(process, Process, [{alias, demonitor}])` shape, so this tests
whether DREAM should recognize that common option list directly.

## OTP Comparison

OTP `lib/stdlib/src/gen.erl` mints request aliases with:

- `erlang:monitor(process, Process, [{alias,demonitor}])`
- `erlang:monitor(process, Process, [{alias, demonitor}])`

The emulator parser still accepts the full option list surface, but the
stdlib hot path is the single-element `{alias,demonitor}` list. DREAM now
keeps the full parser for every other shape and recognizes only that exact
single-cons list up front.

## Change

`parse_monitor_opts` now checks for exactly:

```erlang
[{alias, demonitor}]
```

When matched, it returns:

- `alias = Some(Demonitor)`
- `tag = None`
- `priority = false`

All mixed option lists, duplicate options, custom tags, priority monitors, and
invalid options still route through the existing general parser.

## Focused A/B

Baseline is the committed post-small-tuple release binary saved as
`/tmp/dreamvm-before-monitor-opts-fast`. Current is the rebuilt release binary
with frame pointers.

Wall checks used `hyperfine`.

| Workload | Binary | Mean | Range |
| --- | --- | ---: | ---: |
| `ping_pong_bench:run/1 100000` | before | 777.0 ms +/- 14.8 ms | 749.6-807.5 ms |
| `ping_pong_bench:run/1 100000` | current | 768.8 ms +/- 10.7 ms | 751.8-782.0 ms |
| `ring:run/2 1000 50000` | before | 76.6 ms +/- 11.7 ms | 64.1-95.4 ms |
| `ring:run/2 1000 50000` | current | 69.8 ms +/- 9.4 ms | 62.8-94.8 ms |
| `rec_mutual:mf/1 40` | before | 867.5 ms +/- 8.4 ms | 855.9-883.7 ms |
| `rec_mutual:mf/1 40` | current | 870.2 ms +/- 13.6 ms | 856.6-896.2 ms |

Hardware counters used
`perf stat -x, -r 7 -e cycles,instructions,branches,branch-misses`.

| Workload | Binary | Cycles | Instructions | Branches | Branch misses | Elapsed |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `ping_pong_bench:run/1 100000` | before | 3.8062B | 11.1804B | 1.9339B | 2.307M | 794.74 ms |
| `ping_pong_bench:run/1 100000` | current | 3.7999B | 11.1764B | 1.9332B | 2.193M | 785.52 ms |
| `ring:run/2 1000 50000` | before | 310.066M | 803.807M | 136.495M | 474.4K | 69.73 ms |
| `ring:run/2 1000 50000` | current | 306.154M | 803.775M | 136.486M | 446.1K | 62.80 ms |
| `rec_mutual:mf/1 40` | before | 4.3370B | 21.4815B | 4.0328B | 10.544M | 849.63 ms |
| `rec_mutual:mf/1 40` | current | 4.3295B | 21.4842B | 4.0338B | 10.559M | 876.41 ms |

## Profile Check

Fresh current profile:

```text
/tmp/dreamvm-genserver100k-monitorfast.data
```

The previous focused profile had `parse_monitor_opts` visible through
`dreamvm_term::tagged::view` at about 0.60%. The current no-children report no
longer shows `parse_monitor_opts`; `bif_monitor_3_inner` itself is down in the
0.13% row.

Remaining process-row work is still interpreter dispatch, receive scanning,
tuple extraction, demonitor, alias resolution, message copy, and boxed-term
clone/drop.

## Decision

Keep.

This is not a large enough move to close `gen_server`, but it has the right
shape: the intended row improves by both wall time and counters, `ring` is
noisy-positive, and `rec_mutual` is neutral as a JIT/body control.

## Validation

- `cargo test -p dreamvm-bif-erlang parse_monitor_opts_accepts_alias_demonitor_gen_call_shape`
- `cargo test -p dreamvm-bif-erlang monitor_3_`
- `cargo fmt --check --all`
- `cargo check -p dreamvm-bif-erlang`
- `RUSTFLAGS='-Cforce-frame-pointers=yes' cargo build --release -p dreamvm-cli`
