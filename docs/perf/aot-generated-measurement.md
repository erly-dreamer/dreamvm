# Generated AOT measurement

This runbook measures the private AOT boundary in the executable produced by
`dreamvm build`. It is maintainer evidence for the AOT product decision, not a
supported AOT workflow or a user-facing capability claim.

The harness uses the production generator and linker. It creates an explicit
OTP application containing the committed `rec_mutual.beam` fixture, ejects the
generated Rust crate, and measures the copied release executable. It does not
call compiler internals or construct a test-only link probe.

## Run

Use the worktree's on-disk Cargo target. The default command builds the release
CLI outside the measured region, performs one clean generated build and one
locked no-change rebuild, then retains the generated crate and raw counter
files under `<Cargo target>/perf-aot-generated/`.

```console
just perf-aot-generated
```

For a named evidence report:

```console
python3 scripts/perf-aot-generated.py \
  --repetitions 10 \
  --perf-repetitions 7 \
  --report <on-disk-path>/aot-generated.json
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
- process spawn to the generated executable's `READY=1` systemd notification;
- per-process minor faults, major faults, resident RSS, and peak RSS sampled
  from Linux procfs at the readiness handoff;
- `instructions:u` for generated boot and `rec_mutual:mf(40)`, with the boot
  count subtracted; and
- the same workload and boot subtraction on the repository's pinned OTP with
  `+S 1:1 +sbwt none`.

The fixture result must be `102334155` on both VMs before counter rows run. The
generated executable uses DREAM's default scheduler policy because that is the
shipping generated subject. The OTP scheduler pin follows the existing
counter convention and prevents idle scheduler work from dominating its
baseline.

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

Faults and RSS are Linux process observations. Each readiness sample boots the
OTP-profile generated executable and reads `/proc/<pid>/stat` and
`/proc/<pid>/status` immediately after its real service-manager readiness
signal. The harness then sends `SIGTERM` and waits for clean shutdown. The
resource values cover startup to readiness without the shutdown path. They are
not portable memory limits, first-access measurements, or evidence from dropped
OS caches.

The harness explicitly removes every BootImage selector, OTP root, and embedded
archive override from every generated correctness, readiness, and counter
process. OTP oracle and counter processes retain the maintainer environment.
The harness measures the ordinary detached-image generated executable and does
not widen AOT target support.
