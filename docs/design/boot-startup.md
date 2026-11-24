# Boot archives and startup

Status: Current. Dormant image-carriage cleanup remains in the
[backlog](../process/backlog.md#pre-10-follow-on-work); further startup
optimization needs a current attributed cost.

## Current decision

Keep the measured bounded Stored archive policy as the production default and
the explicit compact all-Deflated alternative (`DREAM_EMBED_OTP_ZIP_POLICY=deflated`
and `DREAM_EMBED_ELIXIR_ZIP_POLICY=deflated`). By default, `embedded_otp.zip`
stores the `no_dot_erlang` `primLoad` BEAMs, `.boot` and `.app` files, and the
OTP startup/compiler BEAM spine uncompressed, while `embedded_elixir.zip` stores
its `lib/*/ebin/*.{beam,app}` entries uncompressed so `EmbeddedArchive` serves
their byte slices zero-copy from `.rodata` without reader locks or inflation.
Before `init:boot/1` starts, `core_daemon` lowers the resolved boot and
eligible Elixir CLI startup cohorts in parallel across scoped workers into
`CodeServer`'s on-demand `prelowered` cache, preserving lazy module visibility
(`:erlang.loaded/0`, `init:fetch_loaded/0`, and `-on_load` order). The
pre-lowered BootImage that
[ADR 0039](../decisions/0039-canonical-pre-lowered-boot-image.md) admitted is
retired: its measured activation regressed startup
([quiet-host result](../perf/runs/boot-image-cold-start-2026-07-22.md),
[production-default check](../perf/runs/production-default-cold-start-spot-2026-07-22.md)),
the `CoreVm` cutover removed its producer, and its envelope crate, bundle
attachment and diagnostic switch are deleted.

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
  output on stderr. Once those applications run, a watcher it spawns reports
  when `init` reaches `started`; health readiness, `sd_notify` `READY=1` and
  the daemon's `started application <name>` lines follow it. `init` reports
  `started` at the boot script's `{progress, started}`, before any `-s`
  instruction runs, so watching from the start of the instruction would report
  readiness before the applications had started.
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
the same way, passing its code path as `-pa`/`-pz` groups, and ends the start
instructions with `-s dreamvm_boot run_entry`: its function runs in `init`'s boot
process as an `-eval` would, and `dreamvm_boot:call_entry/3` relays the result.
It runs over `dreamvm_user_io`'s stand-ins only when no OTP root is available.

The maintained `cold_start_integrated` bench rows boot through `init:boot/1`
to an `-eval` halt. The CLI process wall time before and after the cutover
still needs a measurement on a quiet host.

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

## Opt-in build-time `.rodata` boot snapshots

Applications that want sub-millisecond cold start for bounded function
invocations or multi-tenant isolate cloning can opt into build-time `.rodata`
heap snapshots (`dreamvm build --snapshot`, `[runtime] snapshot = true` in
`dream.build.toml`, or `CoreVm::capture_snapshot_before_listen` /
`dreamvm_build::capture_bundle_snapshot_rodata`).

Unlike the retired automatic BootImage envelope, `.rodata` snapshots are an
explicit build-time opt-in captured at the quiescent `before_listen` barrier:

- **Quiescent capture contract.** Every resident actor is garbage-collected into
  a contiguous `SPACE_OLD` slice verified free of `HDR_MATCH_CTX` words, boot
  atoms (`0..N_frozen`) are sealed into a `FrozenAtomBase`, `SPACE_LITERAL` and
  lowered `BytecodeStream` slices are emitted with `64 B` cache-line alignment,
  and any live OS socket, file, port, or unserializable NIF resource fails
  capture closed with a typed `SnapshotCaptureError` naming the holding PID or
  resource type.
- **Zero-copy restore and fresh identity.** `CoreVm::from_snapshot` and
  `CoreVm::isolate_from_snapshot` borrow `.rodata` `OldSpace::StaticBorrowed`,
  `LiteralSnapshot`, and `CodeSlice::Static` buffers directly with zero heap
  word copies, rehydrate registered `BootColdDescriptor` entries at their exact
  `(slot_idx, generation)` coordinates, advance `alloc_ref_id()` past
  `min_next_ref_id`, and reseed OS CSPRNG entropy so cloned VMs never share
  reference IDs or PRNG streams. The default `Stored` archive startup path
  remains unchanged whenever `--snapshot` is not requested.
