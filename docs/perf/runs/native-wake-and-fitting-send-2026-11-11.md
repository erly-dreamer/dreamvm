# Native wake and fitting local sends, 2026-11-11

Local native operations now advance their finite phases without timer sleeps.
Productive bounded detach slices prompt another outer pass, while genuine
storage refusal retains backoff. Fitting sends attempt publication before
allocating continuation storage, and quiet stopped alias receivers use the
existing direct Inbox writer.

Completing host phases together exposes an ordering defect: off-thread sends
stage arrivals, but calls previously imported directly into Inbox. Calls now
use the same recoverable arrival publisher, preserving earlier info and cast
messages, monitored reply ownership, and concurrent target-close completion.

These are local comparisons with the ordinary default after bounded list,
stateless BIF, and ETS point-read work. They do not establish recovery against
[the original pre-C1/C3 product](pre-c1-c3-baseline-summary.md).

## Ordinary release comparison

Both CLI binaries use ordinary release defaults, Rust 1.95.0, unchanged erly,
and pinned OTP 29.0.5 fixtures. The same verified logical core runs serialized,
interleaved A/A and A/B controls. CPU is child user plus system time from
`wait4`; instructions are user hardware counts. The wrapper is identical in
both arms. Complete stdout matches live pinned OTP, including its newline.

| Workload | Parent CPU ms | Selected CPU ms | Instruction change | CPU interpretation |
| --- | ---: | ---: | ---: | --- |
| ring, 1,000 processes, 100,000 hops | 480.5 | 478.8 | -1.308% | Mixed directions and overlapping ranges in the larger repeat |
| ring, 1,000 processes, 750,000 hops | 2902.5 | 2889.6 | -1.610% | Small decrease in this comparison |
| gen_server, 10,000 increments | 423.0 | 356.0 | -11.275% | -15.845%, separated CPU ranges |
| gen_server, 300,000 increments | 10729.3 | 9197.6 | -12.994% | -14.276%, separated CPU ranges |

The short ring row uses nine pairs; other rows use three. The first short-ring
screen is slower, but its larger repeat reverses the median with overlapping
ranges and mixed directions. No precise ring CPU gain or reproducible
regression is qualified. The instruction reductions are stable. Whole-command
CPU remains separate from the matched low/high workload slopes. Those retained
low/high inputs reduce marginal instructions from 46,582 to 45,804 per ring hop
(-1.669%) and from 438,599 to 381,306 per gen_server increment (-13.063%).

An initial candidate also probes ingress queues on quiet compute slots. The
selected follow-up restores gating on external notices or actual native-service
passes, retaining the unconditional pre-park check. This removes unnecessary
queue work without hiding a suffix behind a cutoff that clears later.

No concurrent build, test, or measurement jobs run during timing. An unrelated
persistent BEAM service remains running; it is not stopped for this campaign.
The matched runs record sibling activity and A/A noise. Observed sibling busy
time stays below 3%; the governor is observed as powersave. These controls do
not establish host-wide quiescence, latency tails, or scheduler scaling.

## Native boundary estimates

The frozen ordinary benchmark uses its existing single-scheduler VMs and
four-worker Tokio runtime, without external affinity. Criterion uses ten
samples, a 0.25-second warm-up and a one-second measurement window. Service rows
include the incoming host call and reply; they are not isolated apply costs.

| Case | Estimate us |
| --- | ---: |
| Async warm send/receive | 76.55 |
| Thread warm send/receive | 61.01 |
| Fiber warm MFA control | 15.57 |
| Typed service first MFA | 193.21 |
| Typed service warm MFA | 136.88 |
| Typed service warm send/receive | 186.58 |

The measured warm estimates no longer show the millisecond wake cliff. Service
rows remain above the forecast range; this run does not attribute their
remaining cost or qualify a historical speedup ratio. The warm service call is
faster than its first-call control.

## Allocation mechanism

Matched ordinary binaries run under the existing
[ABI allocation method](../forensic-playbook.md). Ring
uses 100 processes and the 500/1,500-hop difference, preserving the original
GC-pressure diagnostic. This differs from the 1,000-process timing workload.
The gen_server difference uses 200/1,200 increments. Its actual loop authors one
increment call per iteration; the final count read and stop are fixed work.

| Diagnostic | Parent allocs/op | Selected allocs/op | Parent requested B/op | Selected requested B/op |
| --- | ---: | ---: | ---: | ---: |
| Ring hop | 4.300 | 3.300 | 2026.5 | 1474.5 |
| gen_server increment call | 35.686 | 30.656 | 7872.3 | 5330.5 |

Ring removes one 552-byte send holder per hop. The gen_server census removes
the two send holders, option holder, alias-signal box and timer-task allocation
per increment call. Their measured marginal occurrence is zero in the selected
binary. Graph-copy and collection allocation remain; this is not a zero-allocation
transaction or population-density result.

## Validation and replay

Affected interpreter, scheduler, host-runtime and SDK suites pass. The final
native/scheduler run passes, as does the later quiet-slot consumer run. Independent
review covers refusal, progress, FIFO, alias lifetime and accepted-publication
containment. The integration sweep passes its other stages; its inherited map
borrow lint is corrected and the direct workspace Clippy rerun passes. The
quiet-slot follow-up also passes strict affected-crate Clippy. Final release
preflight, broader payload/resource qualification and original recovery remain
open.

Build and freeze both ordinary products before timing:

```sh
cargo build --release -p dreamvm-cli --bin dreamvm
cargo bench -p dreamvm-native --bench native_boundary --no-run
```

Use the existing comparison rig with complete expected stdout obtained from
pinned OTP. Keep its output outside the repository:

```sh
python3 scripts/perf-fixed-compare.py \
  --baseline "$BASELINE" --candidate "$CANDIDATE" --cpu "$CPU" \
  --reps 3 --task-cpu wait4-total --timeout 120 \
  --expected-stdout "$EXPECTED" --output "$SCRATCH/gen-call.json" \
  -- run "$FIXTURES/ping_pong_bench.beam" ping_pong_bench:run/1 300000 \
  --pa "$FIXTURES" --pa "$FIXTURES/otp"
```

Use the same 10,000-increment control for slopes. Ring uses `ring:run/2` with
`1000 100000` and `1000 750000`. Use nine pairs for the short-row repeat. Do not
substitute the allocation diagnostic's process count for either timing input.

Run the frozen native benchmark after builds have stopped, with its output
outside the checkout:

```sh
NATIVE_FILTER='native_boundary_(same_pid|service)_apply/'\
'(async_task/warm_send_receive|thread/warm_send_receive|fiber/warm_mfa|'\
'typed_gen_server/(warm_mfa|warm_send_receive|first_in_service_mfa))'
CRITERION_HOME="$SCRATCH/criterion" "$NATIVE_BOUNDARY_BENCH" \
  "$NATIVE_FILTER" --bench --warm-up-time 0.25 --measurement-time 1 \
  --sample-size 10 --noplot
```

Frozen SHA-256 identities:

| Product | SHA-256 |
| --- | --- |
| Parent | `1fa840b53c1a26aa03e9ed284fed7536b172ea83832be203d2c4ad55bdf62bf8` |
| Selected | `ad4329b8901800266b7af6d613f539b7222f053382fef75e179010ebf29fc76b` |
| Native benchmark | `468921efa61adcea05d715eceeeed567bc406d25dcc721d746d808fac0219f15` |
