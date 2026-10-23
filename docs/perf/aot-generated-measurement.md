# Generated AOT measurement

This runbook measures the private AOT boundary in the executable produced by
`dreamvm build`. It is maintainer evidence for the AOT product decision, not a
supported AOT workflow or a user-facing capability claim.

The harness uses the production generator and linker. It creates an explicit
OTP application containing the committed `rec_mutual.beam`,
`float_arith.beam` and `subsys_binparse.beam` fixtures, ejects the generated Rust crate, and measures the
copied release executable. It does not call compiler internals or construct a
test-only link probe.

Use an on-disk Cargo target and session work directory outside the checkout
for reports, traces, counter files and build diagnostics. In the commands
below, `<external-work-dir>` means that session directory. Keep raw captures
there while useful; commit only concise sanitized findings and useful commands.

## Run

Use the worktree's on-disk Cargo target. The default command builds the release
CLI outside the measured region, performs one clean generated build and one
locked no-change rebuild, then builds a matched generated fallback control with
an empty static catalog and link plan. It retains both executables, the
generated crate, and raw counter files under
`<Cargo target>/perf-aot-generated/`.

```console
just perf-aot-generated
```

For a named evidence report:

```console
python3 scripts/perf-aot-generated.py \
  --repetitions 10 \
  --perf-repetitions 7 \
  --report <external-work-dir>/aot-generated.json
```

`--reuse-generated` skips both build-time rows and reuses the retained
executable for startup and counter repetitions. `--skip-cli-build` requires an
existing `<Cargo target>/release/dreamvm`; this setup build is never part of
the generated-build timing. A custom `--work-root` must resolve to a child of
`<Cargo target>/perf-aot-generated/`; the harness refuses to clean the Cargo
target, the ownership root, or any path outside that subtree.

## Boundaries

The report contains:

- cold and locked warm `dreamvm build --eject` elapsed time;
- the sum and inventory of generated AOT object bytes;
- generated manifest, application archive, and executable byte sizes;
- the matched fallback executable size and exact AOT size delta;
- process spawn to each executable's `READY=1` systemd notification in
  alternating AOT/fallback order;
- per-process minor faults, major faults, resident RSS, and peak RSS sampled
  from Linux procfs at the readiness handoff;
- `instructions:u` for a retained `rec_mutual:mf(40)` workload and a sustained
  typed-bytecode `float_arith:fadd_repeat(5000000)` workload, plus the retained
  `subsys_binparse:run(1048576, 200)` binary-parse workload. Each has its
  zero-work baseline subtracted for retained-AOT, fallback, and pinned OTP
  executables; and
- explicit execution classification and the generated-release certification
  evidence that pins each workload to retained static text or typed bytecode.

The retained fixture result must be `102334155` and the typed-fallback result
must be `true`. The binary-parse result must be
`{1048576,33816576,4096,4097,1044480}`. All results must match on retained-AOT
DREAM, fallback DREAM, and OTP before counter rows run. The two generated
executables use DREAM's default scheduler policy.
The OTP scheduler pin follows the existing counter convention and prevents
idle scheduler work from dominating its baseline.

The release CLI intentionally exposes no native counters. Execution
classification is therefore a gate-backed premise rather than a measurement
mode: generated static-catalog tests observe native attempts and completions
for retained mutual recursion, and prove the float-register loop is recorded
as rejected with no native attempt or completion. Dynamic native admission
rejects the same unsupported float-register instructions.

The fallback control is built from the exact ejected project after temporarily
replacing only its generated static catalog and link plan with valid empty
forms. The harness restores both generated inputs even if the control build
fails. Application and runtime archives, dependencies, features, profile, main
program, and workload are unchanged. This disables retained static artifacts;
it does not force the interpreter or disable the generated runtime's ordinary
dynamic JIT policy. The control therefore attributes the retained-AOT boundary
against normal generated fallback behavior. The control build duration is an
attribution setup diagnostic, not a generated product build-time row.

For the retained row, the matched fallback may use ordinary dynamic JIT. For
the float row, neither generated executable can admit native text, so their
ratio is a direct measurement-control check for typed bytecode. A material
departure from `1.0x` on that row invalidates attribution until explained.

## Interpretation

Object and executable sizes are deterministic properties of the retained
build. User instruction counts are useful under shared host load when every
event runs 100 percent and repeat variability stays low. Instructions measure
physical work, not speed, so read the generated-to-OTP ratio as a work ratio.

Build and boot-to-ready wall time require a quiet host for a performance claim.
On a contended agent host they are smoke evidence that the complete measurement
boundary works. The generated-build timings intentionally retain only one cold
and one warm sample because each cold sample recompiles a full generated
release; repeat the whole command on a quiet host when absolute build latency
will influence the product decision.

Faults and RSS are Linux process observations. Each readiness pair alternates
AOT/fallback order, boots the OTP-profile generated executable, and reads
`/proc/<pid>/stat` and `/proc/<pid>/status` immediately after its real
service-manager readiness signal. The harness then sends `SIGTERM` and waits
for clean shutdown. The resource values cover startup to readiness without the
shutdown path. They are not portable memory limits, first-access measurements,
or evidence from dropped OS caches.

The harness explicitly removes every BootImage selector, OTP root, and embedded
archive override from every generated correctness, readiness, and counter
process. OTP oracle and counter processes retain the maintainer environment.
The harness measures the ordinary detached-image generated executable and does
not widen AOT target support.
