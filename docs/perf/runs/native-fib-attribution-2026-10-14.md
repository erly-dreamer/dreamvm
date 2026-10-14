# Native Fibonacci logical-work attribution, 2026-10-14

The retained Fibonacci input executes almost all observed logical debit in
native code when its module is already prepared. Missing warm native coverage
does not explain the earlier whole-command Fibonacci screen by itself. This
diagnostic does not measure startup, compilation, instructions, or ordinary
release time.

The [raw output and identities](native-fib-attribution-2026-10-14.json) come
from the frozen `experiment/native-workload-attribution` source. The observer
is private test instrumentation in the owning JIT crate. It runs the actual
selected scheduler and committed Fibonacci BEAM fixture with input 37, checks
the expected result 24,157,817, and records work for that exact source.

## Scope

Module preparation, activation, and boot-input construction precede the
observation. The existing runtime reduction counter supplies the total debit
delta. Generated exit metadata supplies paid native debit; the separate
existing scalar-projection path supplies projected debit. The remainder is
work outside those observed paths, not a count of interpreted instructions.

The integrator runs the release library-test executable on CPU 2 after all
agents acknowledge a CPU pause and the host process check finds no remaining
build or workload processes. Agents resume immediately afterward. This is one
diagnostic run, with no A/A or A/B timing claim.

## Result

| Observation | Value |
| --- | ---: |
| Native calls | 39,090 |
| Native resumes, all using the original scoped quantum | 39,088 |
| Generated returns | 2 |
| Budget yields | 39,088 |
| Epoch handoffs | 0 |
| Handoffs before instruction execution | 0 |
| Entry refusals | 0 |
| Native paid logical debit | 156,352,670 |
| Projected paid logical debit | 0 |
| Complete VM paid logical debit | 156,352,673 |
| Debit outside observed paths | 3 |

The accounting agrees with the complete VM delta and the result is correct.
The remaining performance question needs matched whole-command and warm
execution evidence on the current source, including native preparation and
handoff costs. These logical counts do not close the original benchmark row
or qualify broader native value and lifetime boundaries.

## Ordinary CLI follow-up

A separate frozen ordinary release CLI from the integrated source also
returns 24,157,817 on the retained input. One quiet-host, CPU-2 screen records
414.95 ms of scheduled task-clock, 6,157,509,604 user-mode instructions, and
1,571,296,573 user-mode cycles. Task-clock is not user-only CPU time. The
complete command includes startup, loading, native preparation, execution,
shutdown, and the default logging behavior. Its identity, exact command, and
counter lines are in the sidecar.

This does not reproduce the earlier seven-second screen from source before
the upstream performance rebase. It neither isolates a particular change
nor closes the original row: no matched historical control or repeated
campaign accompanies this sample. A separate 199 Hz profile records only
84 samples with none lost, too sparse for detailed attribution. Its raw data
and report are preserved, without treating symbol percentages as a reliable
breakdown of workload costs.
