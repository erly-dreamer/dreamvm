# Interpreted library code against pinned OTP 29.0.5

For affinity examples, set and export `WORK_CPU` to one allowed logical CPU
and `WORK_CPUS` to the required set of distinct cores, chosen from verified
local CPU topology. Keep work and orchestration cores separate.

## Outcome

Library-code interpretation, not external-call dispatch, is what separates DREAM
from C BEAM on ordinary Erlang. A fully-qualified `M:f/1` loop into ordinary
Erlang costs 172 instructions an iteration on DREAM because the JIT compiles it;
it is faster in wall terms than OTP's. What is slow is the shape every library
module is built from: calls that reach a BIF or an interpreter intercept, and
term and heap churn.

Instructions per operation, both VMs, same fixture, release build, pinned to the
performance cores, boot removed by a two-point slope (two sizes per row, so no
boot baseline is subtracted and none can drift):

| row | DREAM | OTP 29.0.5 | ratio |
|---|---|---|---|
| `io_lib:format("~s", ["hello world"])` | 209,902 | 3,212 | 65x |
| `lists:reverse/1` over 100 elements | 37,465 | 2,397 | 16x |
| `ets:lookup/2` on a one-key set | 8,322 | 429 | 19x |
| `persistent_term:get/1` | 4,312 | 129 | 33x |
| fully-qualified `M:f/1` into Erlang | 172 | — | JIT-compiled |

`instructions:u` reproduces to better than 0.03% run to run on this host under
load, which is why it carries the verdict here and wall time does not.

## Where the cycles are

`perf record --call-graph lbr` (frame-pointer unwinding does not work on this
host), per row:

- `io_lib:format` is not call-resolution bound. `dispatch_resolved_mfa` is 1.1%
  of its profile. `run_slot` is 18.5%, `Region::bump` and `drop_word` are 17.5%
  between them, the JIT's local-call hook and its callees are ~9.5%, and GC root
  inventory is 3.5%. `drop_word` is reached mostly through `store_register`:
  every register write drops the old term and clones the new one where C BEAM
  copies a word.
- `ets:lookup` and `persistent_term:get` are funnel bound. `dispatch_resolved_mfa`
  is 9.2% and 10.0% of their profiles respectively, with the intercept arms it
  inlines adding several points more.
- `lists:reverse` is allocation bound: `Region::bump` 26%, `into_owned` 12%,
  `evacuate_word` 8%, `drop_word` 7.6%.

## What moved

Three costs removed, each measured with three runs a side:

| change | `io_lib:format` | `ets:lookup` | `persistent_term:get` | `lists:reverse` |
|---|---|---|---|---|
| two `String` allocations per external call | — | — | — | — |
| entry-offset index for `function_at_ip` | -5.6% | 0.0% | 0.0% | -0.04% |
| intercept chain skipped for unclaimed modules | -1.6% | -9.5% | -2.9% | -2.2% |
| cumulative | **-7.1%** | **-9.5%** | **-2.9%** | **-2.2%** |

The `String`-allocation removal predates these rows; it was measured at -16.4%
instructions on external-call-bound code.

`persistent_term` moves least of the funnel-bound rows because it has an
intercept arm of its own, so it still walks the chain to reach it. `ets` has no
arm and skips the chain entirely.

## Negative results

Raising the per-slot reduction budget five-fold, which removes four fifths of
the slot switches, moved `io_lib:format`, `ets:lookup`, `persistent_term:get`,
and `lists:reverse` by less than 0.2% instructions each. Per-slot scheduler
overhead is not part of this gap in a single-process VM, whatever it costs under
concurrency.

DREAM charges about five times OTP's reductions for the same work (see the
reduction-accounting row in
[`otp-parity-gaps.md`](../../reference/otp-parity-gaps.md)). That is a
compatibility gap and a fairness gap; the measurement above says it is not a
throughput gap.

## The daemon path is a different profile

Everything above runs through `dreamvm run`, which enters the outer scheduler
loop and hoists the VM-global thread-local install out of the per-slot path. The daemon does not: its worker loops call `run_one`, which installs and clears
the whole registry set on every process slot. A 200-process ring passing
400,000 messages under `+S 4` spends 7.0% of
cycles in `install_vm_globals` and 6.4% in `VmGlobalGuard::drop`, both
children-inclusive, 13.4% together, and the largest single item in that
profile.

Second in that profile, and not previously named: `dreamvm_term::identity::Pid::
local_parts` is 12.0% children-inclusive, 4.6 points of which is an `arc_swap`
load. Decoding a local pid consults a swappable structure, and every send,
delivery, and process-table lookup decodes one.

Neither is addressed here. The first needs the install hoisted out of the
per-slot path, which reaches the scheduler run loop and the daemon's worker
loops.

## Reproduction

The rows are a hand-built fixture rather than a committed one: a module whose
exported entry runs a fixed-size loop of one library operation and reports
`ns_per_op` and reductions per op from inside the VM. Each row is run at two
sizes on each VM under
`perf stat -r 3 -e instructions:u`, pinned with `taskset -c "$WORK_CPUS"`, and the
per-operation cost is the slope between the two sizes. The OTP side runs
`+S 1:1 +sbwt none`; invoke `erl` by its absolute path, because running it under
`mise exec` loses most of the workload's counters.

## Remaining

The first-order item left is the per-register-write term drop and clone. It is a
term-representation decision rather than a dispatch one: `store_register` drops
the outgoing term on every `move`, `get_list`, `get_tuple_element`, and
`get_map_elements`, and the profile shows that cost spread across all of them
rather than concentrated anywhere a local fix reaches.
