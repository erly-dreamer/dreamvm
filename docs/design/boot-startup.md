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

## Assessment: CLI boot through OTP `init:boot/1`

Status: Accepted; the cutover follows the order below. The `dreamvm erl`
launcher boots the pinned OTP's kernel, but does not run OTP's `init` boot
code. The preloaded `init.beam` answers queries through `init.erl`'s request
wrappers. The registered `init` process is DREAM's `dreamvm_user_io` relay.

### What the CLI does today

`core_daemon::run_core_node_inner` orders startup itself:

| Step | DREAM today | OTP `init` equivalent |
| --- | --- | --- |
| 0 | Rust parses flags and assembles init flags; Rust prepares the node and its EPMD before boot, and kernel's `net_kernel` binds and registers it. | `erl_init:start/2` hands the raw arguments to `init:boot/1`; `erl_distribution` starts under `net_sup`. |
| 1 | `dreamvm_user_io:ensure_init_relay/0`: relay `init` plus `erl_prim_loader` and `erts_code_purger` sinks. | `init:boot/1` and `start_prim_loader/3`. |
| 2 | Rust parses the `.boot` file, splices DREAM's `sys.config` seeds after `application_controller` and the logger ring-buffer handler, then `dreamvm_boot_driver:run/1` evaluates it. | `init:do_boot/3` and `eval_script/2`; `application_controller` reads `-config` itself. |
| 3 | `dream.toml` / `--start` applications. | No equivalent: a DREAM extension. |
| 4 | `dreamvm_net_kernel` surrogate, cluster seeds, deferred distributed applications. | `net_sup` children. |
| 5 | Custom `-user` start. | `user_sup:init/1` inside `kernel_sup`. |
| 6 | `ensure_kernel_io/0`: headless `user`, `standard_error`, `file_server_2` if absent. | `kernel_sup` children. |
| 7 | `c:erlangrc/0`. | The boot script's `{apply,{c,erlangrc,[]}}`. |
| 8 | `-eval`/`-s`/`-run`/`-S` through `dreamvm_boot_driver:eval/1` and Rust-side `CoreBootAction`s; Rust prints `init terminating in do_boot`. | `init:start_em/1`/`start_it/1`, which print `Error! Failed to eval:` and crash through `halt("Runtime terminating during boot (...)")`. |
| 9 | Serve loop until halt, `init:stop`, SIGTERM or SIGINT. The relay's `init:stop` traps straight to halt. | `init:stop/1` runs `clear_system/3`: each `kernelProcess` gets `{'EXIT', BootPid, shutdown}` in reverse start order, so applications stop and logger handlers flush before `halt/1`. |

Divergences that come from steps 1, 8 and 9 rather than from any one bug:
user stack traces carry `dreamvm_boot_driver` frames instead of
`{init,start_it,1,[]}`, `{init,start_em,1,[]}`, `{init,do_boot,3,[]}`; boot
failures print DREAM wording and write no crash dump; a halt inside `-eval`
can be reported as `Failed to eval`; `init:stop/0` loses queued logger output;
and SIGTERM, which reaches OTP's `erl_signal_handler`, logs nothing for the
same reason. These cannot be fixed in the driver without copying `init.erl`.

### What DREAM must still supply

- **Code and boot file access.** `init:boot/1` reads the boot script with
  `erl_prim_loader:get_file/1`, loads `primLoad` modules with
  `get_modules/2`, and probes archives with `read_file_info/1`. DREAM serves
  `get_path`, `set_path`, `get_file`, `read_link_info` and
  `set_primary_archive` from the runtime bundle; `start/0`, `get_modules/2`
  and `read_file_info/1` must also resolve embedded-archive paths.
- **Arguments.** The launcher must pass OTP's `BootArgs` shape (binaries,
  `-flag` groups and `-extra`) to `init:boot/1`, after DREAM-only options are
  removed. `dreamvm_user_io`'s argument projections then disappear.
- **`-bindir`.** As `erl` does, every boot passes `-bindir` after `-root`:
  `CoreVm::set_init_args` adds it when a caller gives `-root` alone, and the
  SDK's host init surrogate passes it too. `inet_db` resolves the host name as
  it starts, and on Linux with no configured domain that runs
  `inet_gethost_native`, which opens `<bindir>/inet_gethost`. An installed OTP
  root supplies its `erts-<vsn>/bin`. The build packs that one executable into
  the embedded OTP archive (mode 0755), and `dreamvm_core_code::otp_bindir`
  writes it once to `$XDG_CACHE_HOME/dreamvm/erts-bin/<digest>` (else
  `$HOME/.cache`, else the temporary directory) and names that directory, so
  an embedded boot resolves hosts as an installed OTP does.
- **Runtime profile and configuration.** The `dream.toml` logger level, ring
  buffer handler, and `--start` applications are DREAM extensions. They need a
  boot-script or `-s` form that runs after `init`'s own steps, not a splice
  into OTP's script. `sys.config` can go back to `application_controller` as
  `-config`.
- **Distribution.** The Rust node is prepared before boot; OTP's own `net_sup`
  and its `net_kernel` child bind, register and name it.
- **Host services.** The daemon serve loop, readiness and `sd_notify`, the
  OS signal claim, native Rust children, the Elixir CLI entry and escript
  stay in Rust, around `init:boot/1` rather than in place of it.
- **`halt/1,2` and crash dumps.** These stay VM services: `init` calls
  `halt(Slogan)` itself.
- **Host VMs.** The SDK's embedded init surrogate is a separate consumer. It
  needs its own decision: adopt the same path, or document why a host VM
  without a boot script keeps the surrogate.

### Cost

The maintained `cold_start_integrated` rows measure `Vm::start_blocking`, not
the CLI path, so they would not see this change. Running `init.erl` adds
interpreted boot work: argument parsing, `eval_script/2`, the prim-loader
round trips and `start_em/1`. It removes the Rust script parse, the splice
and the driver. Measure the CLI process wall row on a quiet host before and
after. A spot check on a heavily loaded shared host was not interpretable.

### Order of the change

1. Land distribution's change that stops withholding `-name`/`-sname` from
   `kernel_sup`; it is the one `init:boot/1` needs.
2. Extend the `erl_prim_loader` service to the calls listed above, with
   embedded-archive differentials.
3. Switch the `erl` launcher to `init:boot/1`. Delete `dreamvm_boot_driver`'s
   `eval`/`apply` path, the relay's stop surrogate and argument projections,
   steps 5 to 8, and the Rust `CoreBootAction` sequencing, in the same series.
4. Re-home the DREAM extensions (step 3 and the logger preamble) as ordinary
   boot-time applies, then decide the host-VM surrogate.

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
