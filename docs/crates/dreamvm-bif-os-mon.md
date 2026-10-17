# dreamvm-bif-os-mon

Status: Linux metric readers and OTP application bridge implemented

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

OTP reference: the version pinned in `mise.toml`

## Scope

This crate provides the native Linux readers and ETF value-shaping logic behind
DREAM's `os_mon` support. It reads `/proc` and uses `statvfs(2)` so an embedded
DREAM runtime does not need OTP's private `cpu_sup` and `memsup` port programs
or a host `df` command.

The crate does not replace OTP's public `cpu_sup`, `memsup`, or `disksup`
modules. Those modules run as ordinary BEAM bytecode and call registered
workers through `os_mon:call/3`. The workers live in `dreamvm-host-runtime` and
use this crate's readers. Keeping that boundary preserves OTP's supervision,
registered-name, caching, timer, alarm, and per-caller semantics without
reimplementing private port protocols.

The broader behavior and maintainer map live in
[`docs/design/otp-surface/os-mon.md`](../design/otp-surface/os-mon.md). This file defines the crate
boundary required by ADR 0005.

## Why DREAM needs it

Phoenix LiveDashboard, PromEx, and other monitoring tools use the familiar
`cpu_sup`, `memsup`, and `disksup` APIs. OTP normally backs those APIs with port
executables that DREAM does not ship. Native readers let the same BEAM code
work in a self-contained executable while retaining the public OTP contract.

## Dependencies and layer

This is a layer-6 crate. Its Linux readers use synchronous `std::fs` reads for
small kernel-generated pseudo-files and Rustix's safe `statvfs(2)` wrapper. It
does not depend on Tokio or a scheduler.

It depends downward on:

- `dreamvm-term` for the selected BIF build rejection type;
- `erly-etf` for the worker-facing portable values;
- `dreamvm-bif-traits` and `dreamvm-bif-macro` for the two application
  callbacks;
- `dreamvm-resources` for the current VM's monitoring configuration and the
  standalone CPU-sampling fallback; and
- `erly-symbols` and `inventory` for canonical identities and BIF inventory.

## Rust surface

### Host readers

`src/proc.rs` contains parsers and live readers for:

- `/proc/loadavg`, including load averages and the scheduling-entity count;
- `/proc/meminfo`, retaining the fields used by OTP's Linux `memsup`; and
- `/proc/stat`, including per-CPU counters used for utilization deltas.

The parsers accept strings separately from the live readers so tests can use
fixed snapshots. Public result types such as `LoadAvg`, `MemInfo`, and
`CpuStat` are reusable by the native service layer.

`src/disksup.rs` enumerates `/proc/mounts` and reads filesystem sizes through
`statvfs(2)`. It reports KiB and calculates capacity with the same
reserved-block-aware formula as `df`:

```text
used = blocks - free
capacity = ceil(100 * used / (used + available))
```

Known network filesystems, `squashfs`, `autofs` trigger points (a `statvfs` on
one mounts the share and blocks while it is unreachable), and any mount whose
device looks remote (`host:path` or `//host/share`, as `df -l` decides) are
skipped. Local filesystems with a non-zero block count are retained. The mount
parser preserves UTF-8 path bytes while decoding the four escapes emitted by
`/proc/mounts` for spaces, tabs, newlines, and backslashes. A mount path that is
not valid UTF-8 is dropped on its own; it does not hide the other filesystems.
The cancellable reader checks its owner between mounts, bounding abandoned work
to the current kernel call.

### Metric shaping

`src/nif.rs` and `src/util.rs` contain the helpers used by the registered
workers:

- load averages are returned as `round(Load * 256)`, matching
  `cpu_sup:sunify/1`;
- utilization supports aggregate, `detailed`, `per_cpu`, and combined forms;
- memory values from `/proc/meminfo` are converted from KiB to bytes and shaped
  as OTP proplists or `{Total, Allocated, Worst}`;
- disk data uses OTP's string, KiB, and integer-percentage shapes; and
- configuration parsing preserves OTP units and validation.

The metric helpers return ETF values to the native workers. Every one of these
is a plain helper the workers call. The crate exposes
no metric entry point named as if it were a BIF: `cpu_sup`, `memsup`, and
`disksup` reach the workers through OTP bytecode and `os_mon:call/3`, so a
`bif_`-prefixed metric function here would be unreachable by construction.

The host counters are unsigned machine words, but OTP folds disk and extended
memory sizes as arbitrary-precision Erlang integers. DREAM therefore uses wide
exact intermediates for disk sizes, memory-tag aggregation, and CPU-jiffy
totals, then emits a BEAM bignum when a visible disk or extended-memory size
exceeds the immediate range.

The first utilization sample is measured since boot, matching OTP's documented
priming behavior. Runtime caller ownership does not live here: the native
`cpu_sup` worker keeps one previous sample per monitored caller and removes it
on `DOWN`.

### Native BIF callbacks

Only two MFAs are registered by this crate:

- `os_mon:init/1` returns OTP's `{one_for_one, 4, 3600}` supervisor flags and
  native child specs for the enabled `cpu_sup`, `memsup`, and `disksup`
  workers. Its only accepted argument is the empty list passed by
  `os_mon:start/2`; every other term raises `function_clause` with
  `os_mon:init/1` at the top of the trace; and
- `os_mon:stop/1` clears the VM's running monitoring configuration.

`OS_MON_MODULES` therefore contains only `os_mon`. The interpreter uses the
ordinary BIF table for those callbacks. Public metric MFAs are intentionally
absent: they fall through to OTP bytecode and reach the workers through the
normal client/server path.

The ordinary provider has no migration selector.
Both callbacks register through lexical `dreamvm-bif-traits` inventory.
`init/1` validates its lexical nil argument before building the supervisor
result under one destination-scoped return; `stop/1` stages `ok` before
clearing the VM-local configuration. No owning-term BIF table or generated
`[Term]` shim remains. `OS_MON_MODULES` is the interpreter's setup scope, not
a callback ABI.

## Service ownership

`dreamvm-host-runtime/src/os_mon_host.rs` owns state that needs BEAM process
semantics:

- `cpu_sup` owns per-caller utilization samples and process monitors;
- `memsup` and `disksup` own cached samples and periodic timers;
- the services update and clear `alarm_handler` alarms; and
- the workers are registered beneath OTP's real `os_mon_sup`, so ordinary
  restart and application-stop behavior applies.

The native `memsup` worker asks the scheduler runtime for the node-wide largest
process without borrowing a process table. A multi-scheduler runtime snapshots
the shared live-pid set, routes an asynchronous memory lookup to each current
owner, and sends the reduced result back as an ordinary service message.

The native `disksup` worker keeps collection serialization, caching, timers,
and alarm transitions in its gen-server callback loop. Mount-table reads and
`statvfs` calls run through the VM's bounded cancellable blocking pool.
Collection results return as internal service messages; immediate
`get_disk_info/0,1` calls retain their original reply capabilities while the
same worker path runs. Path arguments are decoded before blocking admission,
and stopping or restarting the service cancels unfinished jobs.

A `get_disk_data` arriving while a collection is in flight is queued and
answered with the sample that collection produces, never from the previous
one. OTP scans inside `handle_info(timeout, ...)`, which blocks the disksup
gen-server for the whole scan, and `init/1` ends with `self() ! timeout`
(`disksup.erl:265-303`) so the first scan is already ahead of any external
call in the mailbox. A caller therefore cannot observe the pre-scan sample
there, and queueing is what reproduces that once the scan moves off the
callback loop: without it two consecutive reads could straddle a publish and
disagree, which OTP's serialisation makes impossible.

## Non-Linux behavior

Linux is the only metrics backend. On another host, the workers still start and
register but return OTP-style dummy values such as `0`, `[]`, or
`{0, 0, undefined}`. Platform-independent configuration and pointer-width
values remain available. These are explicit fallbacks, not fabricated metrics.

## Tests

The focused coverage is split by ownership:

- unit tests in this crate feed fixed `/proc` and mount snapshots through the
  parsers and ETF shapers, exercise cancellation between mount syscalls, and
  verify a real local `statvfs` read;
- `dreamvm-sched/tests/vm_os_mon_isolation.rs` checks that mutable monitoring
  configuration remains VM-owned; and
- `dreamvm/tests/os_mon_callback_probe.rs` starts the real OTP application and
  exercises public APIs through the native workers. Its BEAM fixture proves
  public and direct disk/memory reads share cached samples, CPU caller monitors
  are removed after exit, workers restart, alarms change, application stop
  cleans up, and a two-scheduler sample sees the largest process on a sibling.

Run them with:

```bash
cargo test -p dreamvm-bif-os-mon
cargo test -p dreamvm-sched --test vm_os_mon_isolation
cargo test -p dreamvm --test os_mon_callback_probe
```

## OTP sources

Use the OTP checkout and version pinned by the workspace rather than relying on
memory. The relevant files are:

- `lib/os_mon/src/cpu_sup.erl` and `lib/os_mon/c_src/cpu_sup.c`;
- `lib/os_mon/src/memsup.erl` and `lib/os_mon/c_src/memsup.c`;
- `lib/os_mon/src/disksup.erl`; and
- `lib/os_mon/src/os_mon.erl`.

## Out of domain

Emulating OTP's private `cpu_sup` and `memsup` port programs, or the
`sh -s disksup` text protocol, is not part of this crate. DREAM must match the
observable BEAM behavior; reproducing an internal transport would add
subprocess and packaging costs without improving that contract.
