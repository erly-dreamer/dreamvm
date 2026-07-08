# Process Row Negative Probes, 2026-07-08

## Question

After resident monitor/demonitor disjoint access, can the remaining process
FAIL rows move with one more local receive, send, scheduler, or alias fast path?

The target rows were:

- `ring`, where the focused profile still shows scheduler continuation,
  `op_loop_rec`, `op_wait`, `op_remove_message`, `op_send`, copy/drop work, and
  ambient scheduler cleanup.
- `gen_server`, where the focused profile still shows scheduler dispatch,
  boxed term clone/drop, tuple/data operations, monitor/demonitor setup, alias
  lookup, receive, and send work.

## OTP Reference Points

The comparison against OTP source keeps pointing at process-local receive state,
not isolated table tweaks.

- `lib/stdlib/src/gen.erl` implements the default finite `gen:call` path with
  `erlang:monitor(process, Process, [{alias, demonitor}])`, an alias-tagged
  request, receive of the alias reply, and `erlang:demonitor(Ref, [flush])`.
- `lib/stdlib/src/gen_server.erl` routes `gen_server:call/2` through that finite
  timeout path, so the benchmark exercises alias monitor, send, receive, and
  demonitor every request.
- `erts/emulator/beam/jit/x86/instr_msg.cpp` lowers receive around the current
  process message pointer. The JIT peeks the current message before calling the
  receive helper for the no-message case.
- `erts/emulator/beam/jit/beam_jit_common.cpp::beam_jit_remove_message` unlinks
  the saved current message, cancels the timer, and saves the consumed message.

DREAM still keeps all process opcodes on the interpreter side. The current
Cranelift JIT execution context has module, frame, BIF table, native return, and
unwind state, but no `ProcessBifCtx`, scheduler wake path, receive timer state,
or process table access.

## Probes

### Receive Candidate Ownership

The attempted receive path kept an owned candidate message handle across
`LoopRec` and `RemoveMessage` so the hot receive path could avoid cloning the
candidate into X while the mailbox retained the original.

Correctness passed while the branch was live:

```bash
cargo check -p dreamvm-interp -p dreamvm-process
cargo test -p dreamvm-process inbox --lib
cargo test -p dreamvm-interp receive --lib
```

Focused counters rejected it:

| workload | baseline cycles | candidate cycles | signal |
| --- | ---: | ---: | --- |
| `ring:run/2 1000 50000` | 75.091M | 76.136M | instructions 153.674M -> 159.165M |
| `ping_pong_bench:run/1 100000` | 106.232M | 108.990M | instructions 233.444M -> 238.716M |

The mailbox/table ownership machinery costs more than the `LoopRec` clone it
tries to remove.

### JIT Same-Label Select Fold

The attempted JIT change folded zero and one select-value arms when both branch
to the same label, targeting the generated mutual-recursion body.

Correctness and the real fixture result passed:

```bash
cargo test -p dreamvm-jit-cranelift zero_one --lib
target/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam rec_mutual:mf/1 32
```

Counters showed fewer instructions and branches, but wall time rejected it:

| workload | baseline | candidate | signal |
| --- | ---: | ---: | --- |
| `rec_mutual:mf/1 36` cycles | 144.251M | 145.682M | worse cycles |
| `rec_mutual:mf/1 36` instructions | 557.956M | 532.994M | fewer instructions |
| `rec_mutual:mf/1 36` median | 50 ms | 52 ms | worse wall time |

This is a useful reminder that instruction count alone is not enough for the
generated-body rows.

### Borrowed Local-Pid Send

The attempted send path borrowed the message and avoided cloning the target for
the guarded local `Pid ! Msg` case.

Correctness passed while the branch was live:

```bash
cargo check -p dreamvm-interp -p dreamvm-process
cargo test -p dreamvm-process local_pid --lib
cargo test -p dreamvm-interp send --lib
```

The counter signal was too small on `ring` and mixed on `gen_server`. Interleaved
wall time rejected it:

| workload | baseline median | candidate median | verdict |
| --- | ---: | ---: | --- |
| `ring:run/2 1000 50000`, 11 rounds | 200 ms | 214 ms | reject |
| `ring:run/2 1000 50000`, 9 rounds | 209 ms | 215 ms | reject |

The target clone is not the next profitable local send seam.

### Scheduler VM Ambient Split

The attempted scheduler change split VM-scoped ambient state from pid-specific
async BIF state and held the VM portion across `run()` / `run_entry()`, then
cleared it before idle parking.

Correctness passed while the branch was live:

```bash
cargo check -p dreamvm-sched -p dreamvm-resources
cargo test -p dreamvm-resources slot_pid_helpers_keep_vm_state_installed --lib
cargo test -p dreamvm-sched --test cross_sched_owner_attribution
cargo test -p dreamvm-sched --test per_vm_socket_isolation
cargo test -p dreamvm-sched --test statistics_run_queue_observer
```

After fixing an accidental per-slot `Arc` clone in the helper path, counters
still rejected it:

| workload | baseline cycles | candidate cycles | signal |
| --- | ---: | ---: | --- |
| `ring:run/2 1000 50000` | 298.446M | 300.356M | instructions flat |
| `ping_pong_bench:run/1 100000` | 3.8149B | 3.8269B | instructions slightly down |

The visible ambient clear rows are real, but this split does not remove them
profitably.

### Alias Active Fast Check

The attempted alias path used the owner process's local `alias_monitors_out`
set as proof that a `{alias, demonitor}` reply alias is still active, falling
back to the global alias table otherwise. The matching `unalias/1` path cleared
the local mark.

Correctness passed while the branch was live:

```bash
cargo test -p dreamvm-bif-erlang unalias_1_demonitor_alias_clears_local_down_mark --lib
cargo test -p dreamvm-interp alias_msg_signal --lib
cargo check -p dreamvm-interp -p dreamvm-bif-erlang
cargo test -p dreamvm-interp alias_reply --lib
cargo test -p dreamvm-interp down_before_alias --lib
```

Counters were mixed and wall time rejected it:

| workload | baseline | candidate | signal |
| --- | ---: | ---: | --- |
| `ping_pong_bench:run/1 100000` cycles | 3.8217B | 3.8439B | worse cycles |
| `ping_pong_bench:run/1 100000` instructions | 10.8917B | 10.8896B | flat |
| `ping_pong_bench:run/1 100000` median | 783 ms | 810 ms | worse wall time |

The alias table lookup is visible, but the local proof path is not the right
shape.

## Interpretation

Reject these isolated probes. The process rows are not failing because of one
remaining clone, branch, table read, or ambient guard. The profile is now spread
across the interpreter process-op seam: scheduler slot entry, send delivery,
signal drain, receive scan, remove-message, timers, monitor/alias, and boxed
message copy.

The next process-row move should be coherent process-op JIT admission or an
equivalent scheduler/interpreter context join:

- Extend native execution with the process context needed by process opcodes:
  current pid key, process table access, wakeups, receive timer state, and the
  safe parts of `ProcessBifCtx`.
- Admit a real receive/send subset together, not `Send` alone:
  `Send`, `LoopRec`, `RemoveMessage`, `Wait`, and `WaitTimeout` need one shared
  context story.
- Keep OTP receive semantics as the guardrail: signal priority, save-pointer
  stability, timer cancellation, alias demonitor ordering, and selective
  receive miss behavior must remain bytecode-equivalent.
- Use focused counters and interleaved wall time together. This batch showed
  that lower instructions can still lose cycles and runtime.

For the other FAIL rows, keep the known row split:

- `sieve` needs a whole native list-loop proof, not more single-op admission.
- `mutual` needs generated-body hot-offset inspection before another
  generated-code ABI experiment.
