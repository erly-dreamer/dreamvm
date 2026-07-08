# Process receive JIT gate, 2026-07-08

## Question

After the negative isolated process-row probes, can native execution admit a
coherent receive/send subset for `ring` and `gen_server` by carrying process
context through Cranelift?

The candidate covered the first real process-op subset:

- process-aware compilation entry for selected receive loops
- lowered `Send`, `LoopRec`, `LoopRecEnd`, `RemoveMessage`, and `Wait`
- process-exit reconstruction back to the dispatcher
- shims for process send, message removal, and wait-drain resume
- Y-register operand decoding for generated process tuple construction

This follows the OTP direction in broad shape. OTP receive and send paths work
from current process state. DREAM's pure leaf JIT had no process table, wakeup,
receive timer, or signal-drain state, so every process opcode crossed back into
the interpreter.

## Result

The first generated process-op path is correct enough for focused smoke tests,
but it is not a performance win. It is now gated behind
`DREAM_JIT_PROCESS_OPS` and disabled by default.

The likely cause is that the current shape still pays too much hot boundary
cost:

- generated process bodies exit through process JIT reconstruction often
- every process opcode crosses a C-ABI shim
- the interpreter receive rows are not fully removed
- the generated path adds admission and context checks around a small hot loop

The profile supports that reading. On `ring:run/2 1000 50000`, process-op JIT
enabled still showed:

| Row | Self |
| --- | ---: |
| `run_one_with_same_process_continuation` | 17.22% |
| generated JIT body | 13.27% |
| `Dispatcher::op_loop_rec` | 6.69% |
| `BuildHasher::hash_one` | 6.50% |
| `tagged::view` | 5.89% |
| `Term::clone` | 3.89% |
| generated JIT body | 3.52% |
| `Dispatcher::run_slot` | 3.37% |
| `process_jit_context_admitted` | 1.97% |
| `CraneliftLeafJit::try_process_call` | 1.97% |
| `try_deliver_local_pid_user_fast` | 1.06% |
| `Dispatcher::op_remove_message` | 1.01% |

## Focused A/B

Interleaved release A/B, 11 rounds. Base is the parent release binary before
process-op JIT admission. Candidate is the same code before the default-off
gate, equivalent to running with `DREAM_JIT_PROCESS_OPS=1`.

| Label | Min ms | Median ms |
| --- | ---: | ---: |
| base `ring:run/2 1000 50000` | 67 | 70 |
| process JIT `ring:run/2 1000 50000` | 89 | 90 |
| base `ping_pong_bench:run/1 100000` | 777 | 784 |
| process JIT `ping_pong_bench:run/1 100000` | 766 | 793 |

Hardware counters gave the clearer rejection signal.

| Row | Cycles | Instructions | Branches | Branch misses |
| --- | ---: | ---: | ---: | ---: |
| base ring | 295.893M | 771.163M | 137.592M | 440.746K |
| process JIT ring | 402.952M | 1.077B | 183.235M | 579.835K |
| base gen_server | 3.820B | 10.892B | 1.967B | 2.398M |
| process JIT gen_server | 3.913B | 10.889B | 1.965B | 3.277M |

## Default-off check

After adding the `DREAM_JIT_PROCESS_OPS` gate, the default release binary falls
back to the normal leaf JIT path. Interleaved release A/B, 11 rounds:

| Label | Min ms | Median ms |
| --- | ---: | ---: |
| base `ring:run/2 1000 50000` | 67 | 75 |
| gated default `ring:run/2 1000 50000` | 65 | 68 |
| base `ping_pong_bench:run/1 100000` | 761 | 779 |
| gated default `ping_pong_bench:run/1 100000` | 760 | 782 |

Default-gated hardware counters also return to baseline:

| Row | Cycles | Instructions | Branches | Branch misses |
| --- | ---: | ---: | ---: | ---: |
| gated default ring | 297.605M | 771.303M | 137.594M | 435.573K |
| gated default gen_server | 3.822B | 10.889B | 1.965B | 2.578M |

## Decision

Keep the process-op JIT infrastructure as a lab path, but do not enable it by
default. The evidence says the next process-row attempt should not be another
set of C-ABI process shims. It needs to either:

- make the scheduler/current-process slot itself the native process context, or
- carry a typed/raw process receive state through generated blocks and rebox at
  cold exits

The win condition is not merely lowering process opcodes. The hot loop must
remove interpreter receive rows, avoid repeated process-exit reconstruction, and
share the same wakeup, timer, signal-drain, and save-pointer state across
`Send`, `LoopRec`, `RemoveMessage`, `Wait`, and `WaitTimeout`.

## Validation

- `cargo check -p dreamvm-interp -p dreamvm-jit-cranelift --features unsafe-jit`
- `cargo check -p dreamvm-interp -p dreamvm-jit-cranelift`
- `just gate`
- focused release `ring` and `ping_pong_bench` smoke outputs matched
- interleaved wall-time A/B, 11 rounds
- `perf stat -x, -r 3` hardware counters
