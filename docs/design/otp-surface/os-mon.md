# OS monitoring

Status: Current.

DREAM supports the Linux metrics commonly read through OTP's `cpu_sup`,
`memsup`, and `disksup` modules. BEAM code calls the familiar OTP functions;
DREAM serves the supported calls from a native Rust backend using `/proc` and
`statvfs(2)`. This keeps monitoring available in an embedded runtime that does
not ship OTP's C port programs or depend on a host `df` command.

The implementation supports ordinary monitoring integrations, including the
CPU, memory, and disk reads used by Phoenix LiveDashboard. It also preserves
the visible OTP service tree: the three workers are registered native
processes supervised by `os_mon_sup`.

## How calls are served

The public `cpu_sup`, `memsup`, and `disksup` modules are unmodified OTP
bytecode. Their functions use `os_mon:call/3` to talk to registered workers,
just as they do on C BEAM. DREAM replaces the workers rather than the public
API: [`dreamvm-host-runtime`](../../crates/dreamvm-host-runtime.md) hosts native
services that implement the same request and reply protocols with readers from
[`dreamvm-bif-os-mon`](../../crates/dreamvm-bif-os-mon.md).

OTP normally combines Erlang gen_servers with two private C port programs and,
for `disksup`, a shell command running `df`. DREAM does not include those port
executables. Reproducing their private framing protocols would add packaging
and subprocess requirements without changing the public BEAM terms. Native
workers keep the observable process topology while remaining self-contained.

The `os_mon` application itself still starts through OTP's application
machinery. DREAM intercepts `os_mon:init/1` and returns OTP's Unix supervisor
flags with native child specs:

```erlang
{ok, {{one_for_one, 4, 3600}, [DiskSup, MemSup, CpuSup]}}
```

Each child starts through `dreamvm:spawn_native/3`, uses its familiar local
name, and participates in ordinary supervisor restart and application-stop
semantics. `memsup` and `disksup` retain their latest periodic sample, arm
explicit VM timers, and update `alarm_handler` without a C port program. Other
`os_mon` functions such as `call/3`, `get_env/2`, and `open_port/2` remain
ordinary OTP bytecode.

## Supported behavior

### CPU metrics

| Call | DREAM behavior |
| --- | --- |
| `cpu_sup:avg1/0`, `avg5/0`, `avg15/0` | Reads the matching field from `/proc/loadavg` and returns `round(Load * 256)` |
| `cpu_sup:nprocs/0` | Returns the denominator of the `runnable/total` field in `/proc/loadavg` |
| `cpu_sup:util/0` | Returns the aggregate busy percentage |
| `cpu_sup:util/1` | Supports `detailed` and `per_cpu`, including their combined form |

The load-average scaling follows `cpu_sup.erl`'s
`get_uint32_measurement/2` and `sunify/1`. Utilization reads the per-CPU rows in
`/proc/stat`, classifies the counters like `cpu_sup.c`'s `read_procstat`, and
uses the delta and percentage rules in `cpu_sup.erl`'s `cpu_util_diff/2` and
`cpu_util_rel/3`.

`util/1` returns `util_desc()` terms:

```erlang
{Cpus, Busy, NonBusy, []}
```

Without `detailed`, `Busy` and `NonBusy` are percentages. With `detailed`, they
are state/percentage lists. `per_cpu` returns one descriptor per CPU. The bare
aggregate uses `all`; the detailed aggregate uses the ascending list of CPU
indices, matching OTP's fold.

Utilization is a delta over the calling process's previous sample. The native
`cpu_sup` worker stores one sample per caller and monitors that caller. The
first call measures counters since boot and should be treated as a priming
sample, as OTP documents. The worker removes the sample on `DOWN`; restarting
the worker clears every sample.

### Memory metrics

| Call | DREAM behavior |
| --- | --- |
| `memsup:get_system_memory_data/0` | Returns the Linux memory proplist in bytes |
| `memsup:get_memory_data/0` | Returns `{Total, Allocated, Worst}` |
| `memsup:get_os_wordsize/0` | Returns the host pointer width |
| `memsup:get_check_interval/0` | Returns the configured interval in milliseconds |
| `memsup:set_check_interval/1` | Accepts a positive integer number of minutes |
| `memsup:get_sysmem_high_watermark/0`, `get_procmem_high_watermark/0` | Return configured integer percentages |
| `memsup:set_sysmem_high_watermark/1`, `set_procmem_high_watermark/1` | Accept a number from `0` through `1` |
| `memsup:get_helper_timeout/0` | Returns the configured timeout in seconds |
| `memsup:set_helper_timeout/1` | Accepts a positive integer number of seconds |

`get_system_memory_data/0` follows the tag mapping built by
`memsup.erl`'s `init/1` and the Linux fields read by `memsup.c`'s
`get_mem_procfs`. Values from `/proc/meminfo` are reported in bytes,
not the source file's KiB units. The returned key order is stable in DREAM but
callers should treat the value as an OTP proplist; kernels may omit optional
fields.

| Key | Linux source |
| --- | --- |
| `total_memory` | `MemTotal` |
| `free_memory` | `MemFree` |
| `available_memory` | `MemAvailable` |
| `buffered_memory` | `Buffers` |
| `cached_memory` | `Cached + SReclaimable` |
| `total_swap` | `SwapTotal` |
| `free_swap` | `SwapFree` |
| `system_total_memory` | `MemTotal` |

For `get_memory_data/0`, allocated memory is total minus available memory, with
free memory as the fallback when `MemAvailable` is absent. `Worst` is the
`{Pid, Bytes}` pair for the live DREAM process with the largest
`process_info(Pid, memory)` estimate. On a multi-scheduler VM, DREAM snapshots
the shared live-pid set and routes one asynchronous lookup to each pid's
current owner. The final lookup reduces the complete node-wide result before
`memsup` updates its sample or process alarm. Queries follow migration; a
process that exits after the snapshot contributes no value, matching OTP's
`processes()` followed by `process_info/2`. Setting `memsup_system_only` to
`true` in the application environment returns `undefined`, as OTP does.

### Disk metrics

| Call | DREAM behavior |
| --- | --- |
| `disksup:get_disk_data/0` | Returns `[{Mount, TotalKiB, CapacityPercent}]` |
| `disksup:get_disk_info/0` | Adds available KiB to each local mount row |
| `disksup:get_disk_info/1` | Returns the row for the requested path, or a zeroed row when it cannot be read |
| `disksup:get_check_interval/0` | Returns the configured interval in milliseconds |
| `disksup:set_check_interval/1` | Accepts positive minutes or `{TimeUnit, Time}` |
| `disksup:get_almost_full_threshold/0` | Returns the configured integer percentage |
| `disksup:set_almost_full_threshold/1` | Accepts a number from `0` through `1` |

DREAM enumerates `/proc/mounts` and reads sizes through Rustix's safe
`statvfs(2)` wrapper. Sizes remain in KiB, matching the `df -k` output parsed by
OTP's `disksup.erl:parse_df/2`. Capacity uses the same reserved-block-aware
formula as GNU `df`:

```text
used = blocks - free
capacity = ceil(100 * used / (used + available))
```

Known network filesystem types and `squashfs` are skipped. Local filesystems,
`overlay`, `tmpfs`, and `devtmpfs` are retained when they report non-zero block
counts. Mount paths use the Erlang string representation expected by OTP.

## Execution and failure semantics

The `/proc` readers use synchronous `std::fs` calls on the scheduler thread.
These pseudo-files are small kernel-generated snapshots. Disk enumeration also
calls `statvfs(2)` synchronously. Known remote filesystem types are excluded to
avoid common hung-mount cases, but an unknown or unhealthy mount can still
delay a metrics call.

Unreadable or malformed host data returns the corresponding OTP dummy shape
rather than inventing a metric. Examples include `0` for load values, `[]` for
the system-memory proplist, and `[{"none", 0, 0}]` for disk data. Metric
readers use those fallbacks on non-Linux hosts; platform-independent values
such as the pointer width and default configuration getters remain available.
There is no native metrics backend for another operating system.

The `cpu_sup` service owns caller baselines. Mutable service configuration
lives in `VmRegistries::os_monitor`. Independent VMs do not share samples or
settings.

Configuration starts from the `os_mon` application environment. Invalid values
fall back per key to OTP's defaults. Setters validate even before the
application starts, but, as with OTP's dummy service, successful pre-start calls
do not persist. Once `os_mon` starts, setters update that VM's native state.
The interval getters use milliseconds; memsup watermarks truncate to an integer
percentage, while disksup's threshold rounds.

## Current limitations

- Linux is the only metrics backend. Other hosts run the same registered
  services with dummy samples.
- `statvfs(2)` is synchronous and can stall on a filesystem that does not
  respond, even though known network filesystem types are skipped.

## Maintaining the implementation

The main ownership points are:

- [`crates/dreamvm-bif-os-mon`](../../../crates/dreamvm-bif-os-mon) contains the
  `/proc` parsers, utilization math, disk enumeration, term builders, and the
  two native `os_mon` application callbacks.
- [`dreamvm-interp::try_intercept_os_mon`](../../../crates/dreamvm-interp/src/lib.rs)
  dispatches only `os_mon:init/1` and `os_mon:stop/1`; public metric functions
  remain ordinary OTP bytecode.
- [`os_mon_host.rs`](../../../crates/dreamvm-host-runtime/src/os_mon_host.rs)
  owns the three supervised services, periodic collection, cached state, and
  alarm lifecycle. It also owns per-caller CPU samples and monitor cleanup.
- [`VmRegistries::os_monitor`](../../../crates/dreamvm-bif-erlang/src/vm_registries.rs)
  owns the sampling generation and service settings, whose typed storage lives
  in [`dreamvm-resources`](../../../crates/dreamvm-resources/src/os_monitor.rs).
- [`os_mon_callback_probe.rs`](../../../crates/dreamvm/tests/os_mon_callback_probe.rs)
  starts the application and drives the monitoring call sequence used by
  LiveDashboard through the full loader, interpreter, and service path. The
  fixture proves public/direct cache identity, caller-monitor cleanup, and
  node-wide largest-process selection with two schedulers.
- [`vm_os_mon_isolation.rs`](../../../crates/dreamvm-sched/tests/vm_os_mon_isolation.rs)
  covers the direct-dispatch fallback and VM configuration isolation.

For compatibility research, use the OTP version pinned in `mise.toml`. The
relevant upstream sources are:

- `lib/os_mon/src/cpu_sup.erl` and `lib/os_mon/c_src/cpu_sup.c` for load and
  utilization;
- `lib/os_mon/src/memsup.erl` and `lib/os_mon/c_src/memsup.c` for memory terms;
- `lib/os_mon/src/disksup.erl` for disk shapes, units, and capacity; and
- `lib/os_mon/src/os_mon.erl` for application startup and fallback behavior.

Run the focused checks with:

```bash
cargo test -p dreamvm-bif-os-mon
cargo test -p dreamvm-sched --test vm_os_mon_isolation
cargo test -p dreamvm --test os_mon_callback_probe
```

The first command covers fixed snapshots and term shaping. The second covers
VM configuration isolation. The third is the end-to-end application and
callback probe. Follow the [working loop](../../process/loop.md) for
branch-checkpoint and integrated-candidate validation.
