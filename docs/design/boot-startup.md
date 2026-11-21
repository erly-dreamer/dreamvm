# Boot archives and startup

Status: Current. Dormant image-carriage cleanup remains in the
[backlog](../process/backlog.md#v09-and-pre-10-work); further startup
optimization needs a current attributed cost.

## Current decision

Keep the measured bounded Stored archive policy as the production default and
the explicit compact all-Deflated alternative. Production bundles do not attach
BootImage automatically. The measured image-activation counterfactual regresses
startup.

The [quiet-host result](../perf/runs/boot-image-cold-start-2026-07-22.md) and
[production-default check](../perf/runs/production-default-cold-start-spot-2026-07-22.md)
own those measurements.
[ADR 0039](../decisions/0039-canonical-pre-lowered-boot-image.md) owns
exact-source artifact admission. BootImage production and generated-project
carriage remain dormant; diagnostic activation is separate from production.

## Elixir CLI activation

Elixir tools admit the existing startup candidate cohort through ordinary
`code:ensure_modules_loaded/1` before CLI startup. Preparation and activation
share the existing bounded batch workers and resolve the current CodePath in
its exact order. The cohort contains normal startup demands, rather than
additional library, inspection or compiler-definition modules. The complete
Elixir-owned loaded-module sets after a minimal evaluation and a hello
evaluation match pinned OTP. Sibling-application modules whose code paths are
installed by `elixir:start/2` and expression-dependent candidates keep portable
preparation while activating after application path setup or on demand; later
library demands and non-evaluating CLI invocations such as `--rpc-eval`,
`--remsh`, or bare `--no-halt` retain lazy loading.
These are ordinary code loads, so they create no boot-script
`init:fetch_loaded/0` notices. Customized launch paths retain ordinary lazy activation. This includes
plain `-pa` and `-pz`, emulator options, environment-supplied options and paths,
and configured code paths. Elixir's own application path setup precedes CLI
path arguments, so an emulator path cannot be treated as the final search
order before startup.
Named tools classify user paths before translating their raw arguments into
the launcher prefix. Generated standard-library paths cannot masquerade as
user overrides. The original launch state carries that decision through boot;
release-discovered VM arguments and configured paths still retain lazy loading.
The candidate set is checked against the pinned runtime archives.
Ordinary Erlang startup does not request this cohort.
Portable candidates also cover kernel startup demand loads. Those requests
retain their original publication and boot positions; the later CLI batch
filters already loaded members before activation.

Bounded portable-preparation, prewarm and activation workers opt into the
allocation-origin thread caches before entering captured accounting contexts.
Their thread-local cache owners flush and destroy the caches on thread exit.

## CLI boot through OTP `init:boot/1`

Status: Current. The `dreamvm erl` family and `dreamvm daemon` boot through
the pinned OTP's own `init`. `core_daemon` assembles OTP's `BootArgs` and
`Vm::boot_through_init` spawns `erl_init:start(init, BootArgs)`, as ERTS does.
OTP's `init:boot/1` then runs the boot script, `-s`/`-run`/`-eval`/`-S`,
`.erlang`, `init:stop/1`'s `clear_system/3` shutdown and its boot-failure
crash path (`Error! Failed to eval:`, `Runtime terminating during boot (...)`,
a crash dump). OTP's real `erl_prim_loader` serves the boot file, `primLoad`
modules and archive probes. `-config` reaches `application_controller` and a
custom `-user` reaches `user_sup`.

Rust supplies what ERTS supplies around `init`:

- **Arguments.** OTP's `erl` leading flags (`-root`, `-bindir`, `-progname`,
  `-home`), the parsed `vm.args` and command-line flags in order, then
  `-extra` plain arguments. DREAM's launch options become their OTP spellings
  (`-boot`, `-boot_var`, `-config`, `-kernel logger_level`), a configured node
  name, cookie and EPMD port become `-name`/`-sname`, `-setcookie`,
  `-epmd_port` and `-erl_epmd_port`, and a daemon without `--shell` boots as
  `erl -noinput` (`-noshell -noinput`). `-bindir` is
  `dreamvm_core_code::otp_bindir`: an installed root's `erts-<vsn>/bin`, or on
  the embedded root a cache directory (`$XDG_CACHE_HOME/dreamvm/erts-bin/<digest>`,
  else `$HOME/.cache`, else the temporary directory) holding the pinned
  `inet_gethost` port program the build packs into the OTP archive, so
  `inet_gethost_native` resolves hosts as it does under an installed OTP.
- **DREAM extensions.** `-s dreamvm_boot start App...` (`daemon App...` for
  `dreamvm daemon`) precedes the command line's own start instructions. It
  starts the `dream.toml [boot] start_apps` and `--start` applications; the
  daemon form also adds the `dream_ring_buffer` logger handler, whose
  `tracing` bridge would otherwise repeat an OTP-compatible launcher's log
  output on stderr. A watcher it spawns reports when `init` reaches `started`;
  health readiness and `sd_notify` `READY=1` follow it.
- **Distribution.** Rust prepares the node and its EPMD before boot; kernel's
  `net_sup` and its `net_kernel` child bind, register and name it. Once `init`
  reports `started`, a boot whose kernel started no `net_sup` brings the node
  up natively, and the `dream.toml` cluster seeds are dialled.
- **Host services.** The serve loop, readiness and `sd_notify`, the OS signal
  claim, native Rust children, the Elixir CLI entry and escript stay in Rust,
  around `init:boot/1`. `halt/1,2` and crash dumps stay VM services.

The embedded host runtime keeps its scriptless `dreamvm_host_init` surrogate
(see [`dreamvm-host-runtime`](../crates/dreamvm-host-runtime.md)); its
convergence on this boot is tracked in the backlog. `dreamvm run` boots `init`
the same way before it runs its function, and runs it over
`dreamvm_user_io`'s stand-ins only when no OTP root is available.

The maintained `cold_start_integrated` bench rows boot through `init:boot/1`
to an `-eval` halt. The CLI process wall time before and after the cutover
still needs a measurement on a quiet host.

## Artifact and cleanup boundary

Dormant production bytes can be removed without changing ordinary raw-BEAM
loading. Decide which diagnostic producer remains useful, then remove unused
build-script and generated-project carriage with its affected consumers.
Confirm ordinary artifact absence and compare bundle/OUT_DIR size and build
cost. Automatic image activation stays disabled unless new evidence selects it.

The [BootImage scope](../crates/dreamvm-boot-image.md) owns the envelope,
admission, and raw fallback. The [core-code scope](../crates/dreamvm-core-code.md)
owns module loading. AOT and BootImage have different artifact, lifetime, and
acceptance contracts.

## Measuring a new startup change

Start from an attributed boot owner or concrete packaging need. Separate VM
construction, archive registration, module load, application boot, and
readiness. Preserve raw-BEAM fallback, exact source/toolchain identity, loader
failure, and generated-project behavior.

Compare the same executable and workload with matched archive/profile inputs.
Report time, instructions, cycles, allocations, faults, peak RSS, bundle size,
and readiness tails where relevant. Warm-cache time is not first-access
latency. The historical synthetic sub-100-ms idea is not a shipping criterion.

The [cold-start experiment](../perf/experiments/cold-start.md) preserves the
measurement method and evidence. Source history retains completed archive
adoption and automatic-image removal.
