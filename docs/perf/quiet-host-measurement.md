# Quiet-host performance measurement

Use this procedure for current runtime measurements. The commands below it
preserve the historical v0.7 campaign; their feature choices, runtime policies,
and recorded OTP version do not describe the current product.

## Current procedure

1. Freeze the source, ordinary release executables, features, toolchain, input,
   and exact command before measuring. Use the mise-pinned OTP for the current
   oracle. Keep diagnostic instrumentation separate from timed executables.
2. Ask active agents to pause builds, tests, and other CPU work. Wait for their
   acknowledgement and check for remaining Cargo, rustc, nextest, and workload
   processes. A load-contended execution is a smoke check, not timing evidence.
3. Inspect the host's CPU topology and governor. Pin both sides to the same
   verified core set. A powersave governor is valid when held constant across
   both products; affinity alone does not make a busy host quiet.
4. Verify identical expected output, then use existing rigs. For frozen commands,
   `scripts/perf-fixed-compare.py` records an A/A noise control and interleaved
   A/B samples, task CPU, hardware counters, and optional peak RSS. Keep useful
   raw samples in a working directory outside the repository and report
   uncertainty rather than selecting a favorable run.
   If contention or variance obscures the decision, inspect host load and take
   more paired samples under comparable conditions. Stop when the evidence
   supports a win, loss or practical tie; do not keep sampling for a preferred
   verdict. More samples cannot repair systematically unmatched conditions.
5. Distinguish whole-command startup and CPU from in-VM work, throughput, tails,
   and footprint. Instructions help explain executed work; they do not measure
   bytes copied or shared-ownership contention. Choose additional observations
   for the suspected cost and report counter scope accurately.
6. Record the settings, workload, provenance and results concisely in [dated
   runs](runs/README.md).
   Update [performance status](status.md) when the result changes qualified
   standing. Commit only sanitized Markdown findings, replay commands, relevant
   settings, and small useful tables. Check for host paths, identifiers, and
   incidental environment details. Do not commit raw or compressed JSON/JSONL,
   logs, profiles, or host inventories. Resume agents as soon as measurement ends.

For fixed-work executable comparisons, `scripts/perf-fixed-compare.py` accepts
either a workload's checked `work_digest` or `--expected-stdout FILE` containing
the complete expected output, including newlines. The latter supports ordinary
CLI commands without wrapping their measured execution. Each invocation has a
`--timeout` deadline (120 seconds by default); expiry kills its process group
and fails the comparison. Keep the output artifact outside the repositories.

A narrow improvement does not close an original benchmark row on a different
input or establish full-runtime recovery. The
[performance plan](../plans/otp-performance-gap-closure.md) defines that boundary.
Use matched products on the same host; historical absolute counter values from
another host are not direct controls.
