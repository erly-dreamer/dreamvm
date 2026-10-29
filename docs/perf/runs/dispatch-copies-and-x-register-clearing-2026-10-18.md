# Per-instruction large copies and X-register clearing, 2026-10-18

Follow-up to the [compile throughput record](compile-throughput-operation-costs-2026-10-18.md),
leads 5 and 6. Same method: `instructions:u` deltas on the `test`-profile
`dreamvm`, default features, driven by `scripts/perf-rigs/op-cost-instructions.py`.

## Lead 6: the large `memmove`

A build with `-C force-frame-pointers=yes` (separate target directory) made the
sampled stacks usable. A leaf `memmove` loses its immediate caller in a
frame-pointer walk, so the caller is the function that owns the next frame:
here `Dispatcher::run_slot` at the return address after the call to
`ProcessImpl::consume_native_instruction_debit`
(`crates/dreamvm-interp/src/selected_native_entry.rs`). About 70% of the sampled
copies came from it. `addr2line` on the frame and the disassembly confirm the
call, whose result is a by-value `ConsumedNativeInstructionDebit` of about 180
bytes (two `Option` fields, one of them a native-call state).

`run_slot` built and returned this record on every instruction, although it
retires something only while a native local-call state is published. The copy
is now skipped when none is (`has_native_call_state`); an absent record
restores trivially, so behavior is unchanged.

| Probe | Before | After |
|---|---:|---:|
| `element/2` | 5,840 | 5,584 |
| tuple build | 10,510 | 10,165 |
| cons build | 13,746 | 13,374 |
| fun call | 11,962 | 11,353 |
| remote call | 12,258 | 11,709 |

Instructions per iteration fall by about 4%. Over five interleaved runs the
median `cycles:u` of the `element/2` probe fell from 8.74G to 8.48G (-3.0%) and
of the remote-call probe from 10.32G to 9.99G (-3.2%). The `memmove` share of
the steady `element/2` profile fell from about 20% to about 11.6%.

### Later ordinary-release qualification

The capture guard does not eliminate every aggregate transport in later
ordinary release code: the absent option still moves before and after opcode
dispatch. A subsequent
[borrowed transport experiment](../rejected/dreamvm-interp.md#borrowed-native-debit-retirement-transport)
removes both moves, but is rejected after an independent larger ring repeat
reproduces higher CPU despite fewer instructions. The historical test-profile
results above remain scoped to their original product and probes. Keep the
capture guard; do not infer a current whole-runtime gain from copy removal.

### Remaining copies

The rest of the `memmove` time is the same shape: large `Result` values moved
by value on the way out of the lexical-equality path.

- `InterpError` is a few hundred bytes and `DispatchStop` is 712 bytes
  (measured from debug information). Its variants are move-only settlement
  receipts kept inline on purpose so that error paths allocate nothing.
- `ResidentOps::with_term_domain_lease`
  (`crates/dreamvm-process/src/resident_ops.rs:1518`) stores the closure result
  in an `Option<R>` and then moves it out, so `selected_equality`
  (`crates/dreamvm-interp/src/resident/lexical.rs:1971`) copies its
  `Result<bool, InterpError>` twice per `is_eq_exact`.
- `op_is_eq_exact_local` (`crates/dreamvm-interp/src/dispatch/guards.rs:50`)
  then moves it again through `map_err(DispatchStop::Error)`.

Candidates: have the lease callback write into a caller-provided slot, and
replace the `map_err(..)?` pairs in the guard operations with a `match` so the
`Ok` path never moves the error payload. Shrinking `InterpError` by boxing is
not a candidate while error paths must not allocate.

## Lead 5: X-register high-water clearing

The clearing loop in `op_call_only_with_native_entry`
(`crates/dreamvm-interp/src/lib.rs:14056`) walks every X slot above the arity. A temporary counter at that loop recorded the largest `x_regs.len()` it saw:

- compiling a 400-line module to `to_kernel`: 21;
- compiling `gen_server.erl` and starting `ssl`: 16.

The vector starts at 16 slots and grows only for wide calls, so real code
clears about 5 to 15 words per tail call, a few dozen instructions against a
call cost of 12k. The 3.2k to 3.5k extra instructions measured earlier needs a
single call with an arity near 250 and does not occur in this workload. No
change was made; the collection inventory's contract that it scans every
physical X slot stays as it is.
