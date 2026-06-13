# os_mon: native-Rust cpu_sup / memsup / disksup backend

Status: O-1..O-6 LANDED -- os_mon CLOSED. O-1..O-5: cpu_sup avg/util/nprocs,
memsup, disksup native /proc backend + the `try_intercept_os_mon` dispatch
intercept. O-6: the `:os_mon` application no-op (`os_mon:init/1` intercepted to
an empty-children supervisor so `application:ensure_all_started(os_mon)`
succeeds without the C ports) + the LiveDashboard `os_mon_callback/0` callback
proof (`crates/dreamvm/tests/os_mon_callback_probe.rs` drives the exact MFA
sequence through the real VM dispatch surface and asserts real, sane-shaped
data). The one residual -- a full Phoenix LiveDashboard *web boot* that renders
the OS-data page over HTTP -- is an acceptance-harness item (see
`docs/process/backlog.md`, Observability), NOT an os_mon-backend gap.
Milestone: v0.6 (observability; Phoenix LiveDashboard + Prometheus VM metrics)
OTP reference: 29.0.1 (per `mise.toml`)
Authority for all OTP-behaviour + return-shape claims:
`~/github/erlang/otp/lib/os_mon/` (cite file + function inline).

## Why this is in scope

`:os_mon` (`cpu_sup`, `memsup`, `disksup`) is the OS-facing metrics surface
every production Phoenix node touches via observability tooling:

- **`phoenix_live_dashboard`** -- the "OS Data" page calls (verified in
  `phoenix_live_dashboard/lib/phoenix/live_dashboard/system_info.ex`,
  `os_mon_callback/0`): `cpu_sup:util([detailed, per_cpu])`,
  `cpu_sup:avg1/0`, `avg5/0`, `avg15/0`, `nprocs/0`,
  `disksup:get_disk_data/0`, `memsup:get_system_memory_data/0`.
- **Prometheus / PromEx VM exporters** and custom `:telemetry_poller`
  measurement lists that add `{memsup, get_system_memory_data, []}` /
  `{cpu_sup, avg1, []}` MFAs.

Without these gen_servers, those calls land on a process that was never
started; OTP's `os_mon:call/3` then routes to `Service:dummy_reply/1`
(`os_mon.erl`, `call/3`) -- the dashboard shows zeros, Prometheus VM
metrics go missing, and any caller that pattern-matches a real proplist
shape crashes. The goal of this work is that the real values appear.

### Scope correction: the telemetry_poller *default* path does NOT need os_mon

`:telemetry_poller`'s *built-in default* measurements are
`memory`, `total_run_queue_lengths`, `system_counts`
(`telemetry_poller_builtin.erl`): they call only `erlang:memory/0`,
`erlang:statistics/1`, and `erlang:system_info/1` -- all already in DREAM.
The os_mon dependency surfaces when an application *adds* os_mon MFAs to
its poller measurement list, or runs LiveDashboard / PromEx. The backlog
phrasing ("telemetry_poller's default vm_measurements") is imprecise; the
real driver is the LiveDashboard + Prometheus surface above. The contract
target (below) is therefore `memsup:get_system_memory_data/0` +
`cpu_sup:avg1..15` + `cpu_sup:util/1` + `disksup:get_disk_data/0`.

## The structural problem

OTP's os_mon collects OS facts in three different ways, and DREAM has
**no C-NIF ABI and ships no `os_mon` port executables** under
`priv/bin/`. OTP's `os_mon:open_port/2` (`os_mon.erl`, `open_port/2`)
does `code:priv_dir(os_mon)` then `open_port({spawn, "\"...bin/cpu_sup\""},
...)`. In DREAM that path resolves to a non-existent binary -- the port
spawn fails. So every os_mon code path that depends on a port executable
is broken on DREAM by construction, and the ones that read `/proc`
directly in Erlang would "just work" only if the surrounding gen_server
boots at all.

### What each call actually does on Linux (cite OTP source)

#### cpu_sup

`cpu_sup` is a gen_server (`cpu_sup.erl`, `init/1`) that spawns a
"measurement server" (`measurement_server_start/0`), which on Linux
spawns the `cpu_sup` **C port program** (`port_server_start_link/0` ->
`start_portprogram/0` -> `os_mon:open_port("cpu_sup", [stream])`).

- **`avg1/0`, `avg5/0`, `avg15/0`, `nprocs/0`** -- on Linux these do
  **NOT** use the port. `get_uint32_measurement/2`
  (`cpu_sup.erl`, the `{unix, linux}` clause) opens `/proc/loadavg`
  with `file:open(..., [read,raw])`, reads one line, and parses
  `"~f ~f ~f ~d/~d"` via `io_lib:fread` -> `{Load1, Load5, Load15,
  PRun, PTotal}`. The port is only the fallback if the `/proc/loadavg`
  open fails (`{error,_} -> port_server_call(P, Request)`).
  - `avg1/avg5/avg15` return `sunify(LoadN)` = `round(LoadN * 256)`
    (`cpu_sup.erl`, `sunify/1`). A float load of `1.00` -> integer `256`.
  - `nprocs` returns `PTotal` -- the denominator of the
    `runnable/total` field in `/proc/loadavg` (the total process+thread
    count). `ping` returns the literal `4711`.
- **`util/0`, `util/1`** -- these DO use the C port on Linux.
  `cpu_sup.c` (`util_measure`, the `__linux__` branch) reads
  `/proc/stat`, **skips the aggregate `cpu` line** (the first `fgets`
  after the header is discarded -- see `util_measure`'s `/*ignore read*/`
  which actually reads+discards the first line; the per-cpu loop then
  reads `cpu0`..`cpuN`), and for each CPU `sscanf`s
  `"cpu%u %llu %llu %llu %llu %llu %llu %llu %llu"` into
  `{id, user, nice_user, kernel, idle, io_wait, hard_irq, soft_irq,
  steal}` (`read_procstat`). The C side emits, per CPU, the tag/value
  pairs `CU_CPU_ID, CU_USER, CU_NICE_USER, CU_KERNEL, CU_IO_WAIT,
  CU_IDLE, CU_HARD_IRQ, CU_SOFT_IRQ, CU_STEAL` (tag constants `0..8` in
  both `cpu_sup.c` and the `?cu_*` macros in `cpu_sup.erl`). The Erlang
  side (`port_receive_cpu_util_entries/3`) classifies `user`,
  `nice_user`, `kernel`, `hard_irq`, `soft_irq` as **busy** and
  `wait` (io_wait), `idle`, `steal` as **non-busy**, building
  `#cpu_util{}` records. `util/1` then computes the **delta since the
  caller's previous call** (`cpu_util_diff/2`, keyed per-client via an
  `erlang:monitor`'d table -- `measurement_server_loop`'s `{?util,...}`
  clause) and converts to percentages (`cpu_util_rel/3`). The return
  shape is `{Cpus, Busy, NonBusy, Misc}` (`util_desc()` /
  `port_receive_cpu_util`), where `detailed` expands `Busy`/`NonBusy`
  into `[{State, Share}]` lists and `per_cpu` returns one tuple per CPU.

  Note the per-client delta semantics: the **first** `util` call by any
  process returns utilization since boot (OTP docs explicitly say "regard
  as garbage"); subsequent calls are since that process's previous call.

#### memsup

`memsup` is a gen_server (`memsup.erl`, `init/1`). On Linux `PortMode =
true`, so it spawns a port-connected process (`port_init/0` ->
`start_portprogram/0` -> `os_mon:open_port("memsup",[{packet,1}])`).

- **`get_system_memory_data/0`** (the proplist callers want) -- on Linux
  (`port_mode=true`) this sends `collect_ext_sys` to the port process,
  which writes `?SHOW_SYSTEM_MEM` (`= 2`) to the `memsup` C port
  (`memsup.erl`, `handle_call(get_system_memory_data, ..., port_mode=true)`
  + `port_idle/1`). The C side (`memsup.c`, `extended_show_mem`) reads
  `/proc/meminfo` (`get_mem_procfs`, `#define MEMINFO "/proc/meminfo"`)
  and `sscanf`s the `kB` fields: `MemTotal`, `MemFree`, `Buffers`,
  `Cached`, `SReclaimable`, `MemAvailable`, `SwapTotal`, `SwapFree`.
  It emits, as tag+value packets, the tags from `memsup.hrl`:
  `MEM_TOTAL(2)`, `MEM_FREE(3)`, `MEM_BUFFERS(6)`, `MEM_CACHED(7)`,
  `MEM_CACHED_X(11)` (= SReclaimable), `MEM_AVAIL(12)`, `SWAP_TOTAL(9)`,
  `SWAP_FREE(10)`, and finally `MEM_SYSTEM_TOTAL(1)` (= MemTotal again),
  then `SHOW_SYSTEM_MEM_END(0)`. The Erlang side
  (`get_ext_memory_usage/4` + the `?EXT_MEM_MAP` persistent_term built in
  `init/1`) maps each tag to an atom: `system_total_memory`,
  `total_memory`, `available_memory`, `free_memory`, `buffered_memory`,
  `cached_memory` (both `MEM_CACHED` and `MEM_CACHED_X` fold into
  `cached_memory` -- `tag2atag` maps both, and equal tags sum in
  `get_ext_memory_usage/4`), `total_swap`, `free_swap`. The C `send/2`
  converts each kB value to **bytes** (`memsup.c`, `send`: writes
  `value * pagesize` where `pagesize = 1024` for procfs -- see
  `get_mem_procfs`'s `me->pagesize = 1024`). So **all returned sizes are
  bytes**, and the result is `[{atom(), integer_bytes}]` in undefined
  order (the docs guarantee neither order nor a fixed key set).
- **`get_memory_data/0`** returns `{Total, Allocated, Worst}` from the
  latest periodic check (`get_basic_mem` C path: `MemTotal` and
  `MemTotal - MemAvailable` (or `- MemFree`)). `Worst` is
  `{Pid, Bytes}` of the largest process by `process_info(Pid, memory)`
  (`get_worst_memory_user/0`) unless `memsup_system_only=true`.
- **`get_os_wordsize/0`** -- on Linux runs `os:cmd("uname -m")`
  (`get_os_wordsize_with_uname/0`) and maps `x86_64`/`aarch64`/... -> 64.

#### disksup

`disksup` is a gen_server (`disksup.erl`, `init/1`). On Linux it does NOT
use a compiled os_mon port executable; instead `start_portprogram/0` opens
`open_port({spawn, "sh -s disksup 2>&1"}, [stream])` and shells out to
`df` (`run_df/3`, the `{unix, linux}` clause: `df -lk -x squashfs`). The
output is parsed by `parse_df/2` (POSIX flavor): per mount line ->
`{MountPath, KiBTotal, Capacity}` for `get_disk_data/0`, or
`{MountPath, KiBTotal, KiBAvailable, Capacity}` for `get_disk_info/0,1`
(OTP 26+). `Capacity` is the integer percent used. Sizes are **KiB**
(1024-byte blocks -- `df -k`), NOT bytes (contrast memsup). It also raises
`{disk_almost_full, MntOn}` alarms via `alarm_handler` past the threshold.

## Architecture DECISION

### Decision 1: intercept the gen_server API, do NOT emulate the port program

**Intercept `cpu_sup:*` / `memsup:*` / `disksup:*` at the MFA-dispatch
level** -- the exact pattern DREAM already uses for `code:*`,
`application_controller:*`, `ets:*`, `prim_file:*`, and the
`Elixir.Bcrypt.Base:*` / `Elixir.Argon2.Base:*` password NIFs
(`dreamvm-interp::try_intercept_*`, documented in
`docs/crates/dreamvm-bif-password.md`). The intercepted MFAs route to a
native-Rust backend that reads the host `/proc` + `statvfs` directly.

Rejected alternative -- **emulate the port programs** (ship Rust
`cpu_sup`/`memsup` executables, or fake the `open_port({spawn,...})` byte
protocol so the unmodified os_mon gen_servers drive them). Rejected
because:

1. **It rebuilds the very C-port machinery the no-C-NIF-ABI strategy
   exists to delete.** We would re-implement the `memsup.hrl` tag framing
   (`SHOW_SYSTEM_MEM`, the 1-byte-length hex value packets, `send_tag`),
   the `cpu_sup` `INT32` util vector, and the `sh -s disksup`/`df` text
   protocol -- a wire format whose only purpose is C<->Erlang IPC. The
   intercept skips all of it and returns terms directly.
2. **disksup has no compiled executable to emulate at all** -- it spawns
   `sh` + `df`. Emulating it means either shipping a working `/bin/sh` +
   `df` (an OS dependency we do not control and the headless container may
   strip) or faking the port's text stream. The MFA intercept reads
   `statvfs(2)` and `/proc/mounts` natively -- no subprocess.
3. **The gen_server bodies still expect `os:type/0 = {unix, linux}`**
   (DREAM returns exactly this -- `dreamvm-bif-erlang::bif_os_type_0`,
   `"linux" => ("unix","linux")`), so the unmodified modules would try the
   port path and we would have to fake `open_port` anyway. The intercept
   replaces the whole module surface and never reaches `init/1`.
4. **Consistency.** Every other OS-facing service (`code`, `file`,
   `application`) is a native intercept over a Rust registry, not an
   emulated port. os_mon is the same shape.

The intercept fires on the **public API MFAs** (`cpu_sup:avg1/0`, etc.),
ahead of the generic BIF table, returning the term the gen_server *would*
have produced. The `cpu_sup` / `memsup` / `disksup` `.beam` modules need
not load and their gen_servers need not start; `os_mon` the application
becomes a no-op supervisor whose children's API is served natively. This
matches how `application_controller` is intercepted rather than run.

`os_mon:call/3`, `os_mon:get_env/2`, `dummy_reply/1`, `param_type/2`,
`param_default/1` are NOT intercepted -- they are pure Erlang helpers that
either are unreachable (we intercept the public API above them) or run
fine on DREAM as-is if some path reaches them.

#### Stateful surface: cpu_sup:util per-client deltas

`util/1` is the one stateful call (per-caller delta against the previous
`/proc/stat` snapshot). The native backend keeps a small per-caller map
keyed by the calling pid (the same key OTP uses -- it monitors `Client`),
storing the last raw `/proc/stat` per-CPU counters. On each `util` call it
reads `/proc/stat`, diffs against that pid's stored snapshot (first call
-> "since boot", matching OTP's documented garbage-first-value), updates
the snapshot, and computes the `cpu_util_rel`-equivalent percentages. The
backend prunes entries when the calling process dies (it can hook the same
process-exit path DREAM already has, or lazily evict on a bounded LRU --
single-tenant, so a bounded map is sufficient; this is not multi-tenant
hardening). The diff/percentage math is a direct port of `cpu_util_diff/2`
+ `cpu_util_rel/3` (`cpu_sup.erl`) -- busy = user+nice_user+kernel+
hard_irq+soft_irq, non_busy = wait+idle+steal.

### Decision 2: new crate `dreamvm-bif-os-mon` (ADR 0005 scope doc first)

A **new crate `dreamvm-bif-os-mon`**, layer 6 (same tier as
`dreamvm-bif-crypto` / `-file` / `-password`). Reasons:

- It is a self-contained BIF surface with its own dependency (a `/proc`
  reader + `statvfs`), distinct from the crypto/password compute crates
  and from `dreamvm-bif-file` (which is the `prim_file` surface, not OS
  metrics). Folding it into `bif-erlang` would mix a Linux-`/proc`
  dependency into the foundational BIF crate. ADR 0006: `dreamvm-` prefix.
- ADR 0005 requires the per-crate scope doc (`docs/crates/dreamvm-bif-os-mon.md`)
  **before** any dependent wiring. Chunk O-1 below lands that doc.
- The `#[bif]` macro (ADR 0003) is the surface; the intercept dispatch +
  registry live the same way `dreamvm-bif-password` does
  (`BIF_REGISTRY` merged into the aggregate `BifTable`, plus a
  `dreamvm-interp::try_intercept_os_mon` hook). Whether the public API
  MFAs are best expressed as `#[bif]` functions or as a small intercept
  module is an implementation detail settled in O-1; the `#[bif]` macro
  remains the canonical surface for anything registered in the table.

Layer-map entry to add in `crates/xtask/src/main.rs::layer_map`:
`("dreamvm-bif-os-mon", 6)`.

### Decision 3: scheduler-blocking rule -- /proc reads are sync syscalls, no block_on

The CLAUDE.md rule ("Add sync `Handle::block_on` in a BIF body -> decline")
targets blocking the scheduler thread on genuinely async work. The os_mon
backend reads do **not** trigger it:

- `/proc/loadavg`, `/proc/stat`, `/proc/meminfo`, `/proc/mounts` are
  kernel-synthesised pseudo-files. Reading them is a bounded, fast
  `read(2)` of a few KB that does not block on real I/O. Use **`std::fs`**
  (`std::fs::read_to_string` / `read`), NOT tokio, NOT `block_on` -- the
  same posture the rule prescribes for sync syscalls (`close`,
  `peer_addr`, `bind` use `std::net` directly). This mirrors OTP itself:
  `cpu_sup.erl` reads `/proc/loadavg` synchronously inline in the
  gen_server with `file:open(..., [raw])`.
- `statvfs(2)` for disk free space is likewise a single fast syscall
  (use the `rustix` or `nix` `statvfs` binding, or `libc::statvfs`
  directly). No subprocess, no `df`.
- **The one caveat -- `statvfs` on a hung NFS mount can block
  indefinitely.** OTP sidesteps this by running `df` in a separate port
  process (the gen_server stays responsive; a hung `df` only stalls
  disksup). DREAM is single-tenant headless Linux and the target is local
  filesystems; the default disk enumeration reads `/proc/mounts` and
  `statvfs`-es each **local** mount, skipping network filesystem types
  (`nfs`, `nfs4`, `cifs`, `fuse.*` network backends) -- the spirit of
  OTP's `df -x squashfs`/`-l` (local-only) flags. If a future requirement
  needs to `statvfs` a caller-supplied path that could be a hung remote
  mount, *that specific call* returns `BifReturn::Trap(future)` running the
  `statvfs` on a blocking pool -- but the default `get_disk_data/0` enumera-
  tion over local mounts stays synchronous `std::fs` + `statvfs`. No
  `block_on` anywhere.

### Decision 4: Linux-first, honest elsewhere

Headless Linux is the only target (CLAUDE.md: "Headless environment").
The backend implements the `{unix, linux}` behaviour exactly. On a
non-Linux host (which DREAM does not target), the intercept returns the
OTP `dummy_reply/1` shapes (`cpu_sup` -> `0` / `{all,0,0,[]}`, `memsup`
-> `[]`, `disksup` -> `[{"none",0,0}]`) rather than fabricating values --
the same honest-degrade posture as a not-started os_mon. This is a single
`cfg!(target_os = "linux")` guard, not a portability project.

## Return-shape contracts (the wire DREAM must reproduce)

Each contract is the term the corresponding gen_server returns on Linux.
Drive the registered public-API MFA; assert these shapes.

### cpu_sup

- `cpu_sup:avg1() -> integer()` = `round(Load1 * 256)`, `Load1` from
  `/proc/loadavg` field 1. `avg5/0`, `avg15/0` identical for fields 2, 3.
  (`cpu_sup.erl`, `sunify/1` + `get_uint32_measurement/2`.)
- `cpu_sup:nprocs() -> integer()` = the `/`-denominator field of
  `/proc/loadavg` (total process/thread count).
- `cpu_sup:util() -> number()` = busy-percent float, the `Busy` element of
  `util([])`'s `{all, Busy, NonBusy, []}` (`cpu_sup.erl`, `util/0`).
- `cpu_sup:util(Opts) -> util_desc() | [util_desc()]` where
  `util_desc() = {Cpus, Busy, NonBusy, Misc::[]}`. Bare: `Cpus = all`,
  `Busy`/`NonBusy` are summed percent floats. `detailed`: `Busy`/`NonBusy`
  are `[{State, Share}]` lists (`user`/`nice_user`/`kernel`/`hard_irq`/
  `soft_irq` busy; `wait`/`idle`/`steal` non-busy). `per_cpu`: a list with
  one tuple per CPU, `Cpus` = the CPU index. Percentages are deltas since
  the caller's previous `util` call.

### memsup -- the proplist contract

`memsup:get_system_memory_data() -> [{atom(), integer()}]`, **all sizes in
bytes**, keys (order undefined; not all guaranteed present, but on a
normal Linux box with MemAvailable + swap):

| key                   | source (/proc/meminfo, *1024) | OTP tag        |
|-----------------------|-------------------------------|----------------|
| `total_memory`        | `MemTotal`                    | `MEM_TOTAL`    |
| `free_memory`         | `MemFree`                     | `MEM_FREE`     |
| `available_memory`    | `MemAvailable`                | `MEM_AVAIL`    |
| `buffered_memory`     | `Buffers`                     | `MEM_BUFFERS`  |
| `cached_memory`       | `Cached` + `SReclaimable`     | `MEM_CACHED`(+X) |
| `total_swap`          | `SwapTotal`                   | `SWAP_TOTAL`   |
| `free_swap`           | `SwapFree`                    | `SWAP_FREE`    |
| `system_total_memory` | `MemTotal`                    | `MEM_SYSTEM_TOTAL` |

(`memsup.c` `extended_show_mem` + `get_mem_procfs`; the atom mapping is the
`?EXT_MEM_MAP` in `memsup.erl::init/1`. `cached_memory` folds both `Cached`
and `SReclaimable` -- OTP maps both tags to the same atom and sums equal
keys in `get_ext_memory_usage/4`. `system_total_memory` repeats
`total_memory` on Linux, matching the C emitter.)

`memsup:get_memory_data() -> {Total, Alloc, {Pid, Bytes} | undefined}`:
`Total = MemTotal*1024`, `Alloc = (MemTotal - MemAvailable)*1024`
(`get_basic_mem`), `Worst` = largest process by `process_info(Pid, memory)`
unless `memsup_system_only`. `get_os_wordsize() -> 64` on x86_64/aarch64.

### disksup

- `disksup:get_disk_data() -> [{Id::string(), KiBTotal::integer(),
  Capacity::integer()}]` -- per local mount, KiB (1024-byte blocks),
  `Capacity` = integer percent used. (`disksup.erl`, `parse_df/2` posix +
  `check_disks_solaris/2`.)
- `disksup:get_disk_info() -> [{Id, KiBTotal, KiBAvailable, Capacity}]`
  (OTP 26+); `disksup:get_disk_info(Path) -> [{Id, KiBTotal, KiBAvailable,
  Capacity}]`. `statvfs`: `KiBTotal = f_blocks*f_frsize/1024`,
  `KiBAvailable = f_bavail*f_frsize/1024`, `Capacity` = the same rounding
  `df` uses (used/total ceil-percent; match `parse_df`'s integer percent).
- `disksup:get_check_interval/0`, `get_almost_full_threshold/0` and their
  setters return the config-derived integers (`disksup.erl`,
  `dummy_reply/1` shapes). The `{disk_almost_full, MntOn}` `alarm_handler`
  alarm behaviour is replicated only if/when `alarm_handler` is wired;
  the read API (the dashboard path) does not depend on alarms.

## Work sequence (ordered, landable chunks with gates)

Each chunk is one cohesive commit. `just gate` before each; the oracle/
shape tests below are the per-chunk gate. No chunk lands without its test.

- **O-1 -- scope doc (ADR 0005 gate).** `docs/crates/dreamvm-bif-os-mon.md`
  + crate skeleton (`Cargo.toml`, empty `lib.rs`) + layer-map entry
  `("dreamvm-bif-os-mon", 6)`. Gate: `cargo xtask check-layers` green,
  crate builds. No behaviour yet. (ADR 0005: scope doc before dependents.)

- **O-2 -- cpu_sup load averages (deterministic-shape differential).**
  `/proc/loadavg` reader; `avg1/avg5/avg15/nprocs` natively. Gate: a live
  OTP oracle (`crates/xtask/src/oracle/os_mon.rs`, the established oracle
  pattern) boots an OTP node, starts `:os_mon`, and captures
  `cpu_sup:avg1()` etc. *Values are nondeterministic* (load drifts), so
  the oracle pins the **SHAPE and invariants**, not exact equality:
  `avg1` is a non-negative integer; `round(loadavg_field*256)` recomputed
  from the *same* `/proc/loadavg` snapshot DREAM reads matches DREAM's
  output exactly (read-the-file-once differential -- this *is*
  deterministic against a captured snapshot and avoids the fabricated-
  shape anti-pattern by driving the real registered `cpu_sup:avg1` MFA).
  `nprocs` >= 1. Avoid asserting a literal load value.

- **O-3 -- memsup get_system_memory_data (proplist contract).** `/proc/
  meminfo` reader -> the bytes proplist above; intercept `memsup:get_
  system_memory_data/0` + `get_memory_data/0` + `get_os_wordsize/0`. Gate:
  shape test driving the registered MFA -- asserts it is a proplist of
  `{atom(), non_neg_integer}`, the required keys are present
  (`total_memory`, `free_memory`, `system_total_memory`, and `available_
  memory`/swap when the host exposes them), `total_memory >= free_memory`,
  values are byte-scale (>= the kB value * 1024 for a re-read snapshot).
  Differential against OTP on a captured `/proc/meminfo`: feed the same
  snapshot bytes through both DREAM's parser and an OTP node and assert the
  proplists are equal (deterministic on a fixed snapshot). This is the
  LiveDashboard / PromEx unblock.

- **O-4 -- cpu_sup:util/0,1 (per-client delta).** `/proc/stat` reader +
  per-pid snapshot map + `cpu_util_diff`/`cpu_util_rel` port; the four
  option combinations (`[]`, `[detailed]`, `[per_cpu]`,
  `[detailed,per_cpu]`). Gate: shape test -- `{all, B, N, []}` with
  `B + N` within float-epsilon of `100.0` on the non-first call (OTP's
  invariant: busy+non_busy share == 100%); `detailed` busy/non-busy state
  atoms are the documented set; `per_cpu` returns `erlang:system_info(
  logical_processors)` entries. Two-call sequence (prime, then measure)
  to get past the "first call is garbage" semantics. Values vary, so pin
  the sum-to-100 invariant + structural shape, not exact shares.

- **O-5 -- disksup (statvfs + /proc/mounts).** `get_disk_data/0`,
  `get_disk_info/0`, `get_disk_info/1` over local mounts. Gate: shape test
  -- `get_disk_data/0` is a non-empty list of `{string, int_kib, int_pct}`
  with `0 =< Capacity =< 100` and `KiBTotal > 0`; the root mount `"/"` is
  present. Differential: compare DREAM's `{"/", Total, Cap}` against an OTP
  node's `disksup:get_disk_data()` filtered to `"/"` with a tolerance band
  on `Capacity` (disk usage can shift between the two reads -- pin a
  +/-1% band, not exact equality) and `KiBTotal` exact (total size of a
  mount does not drift between two reads seconds apart). The config
  getters return their default-derived integers.

- **O-6 -- os_mon app no-op + LiveDashboard callback proof. LANDED.** The
  `try_intercept_os_mon` call + tail-call dispatch wiring landed with
  O-1..O-5. O-6 closed the remaining two pieces:

  1. **`:os_mon` application no-op.** `application:ensure_all_started(os_mon)`
     was NOT clean before O-6: the real `os_mon:start/2` ->
     `supervisor:start_link({local, os_mon_sup}, os_mon, [])` -> `os_mon:init/1`
     returns child specs for the cpu_sup/memsup/disksup gen_servers, each of
     which opens an os_mon C port in its `init/1`. DREAM ships no such ports,
     so the first child to start (`disksup`, via
     `open_port({spawn, "sh -s disksup 2>&1"}, [stream])`) raises `badarg` and
     the app fails with `{shutdown, {failed_to_start_child, disksup, badarg}}`.
     Fix: intercept `os_mon:init/1` (`dreamvm-bif-os-mon::bif_os_mon_init_1`,
     registered + added to `OS_MON_MODULES`) to return
     `{ok, {{one_for_one, 4, 3600}, []}}` -- the OTP unix `SupFlags`
     (`os_mon.erl::init/1`, non-win32 clause) with an EMPTY child list. The
     `os_mon_sup` supervisor then starts cleanly with zero children; the
     gen_servers' public API is served by the native intercept (O-1..O-5).
     `os_mon:start/2`, `call/3`, `get_env/2`, `open_port/2` are NOT intercepted
     and run as real beam (unreachable for the intercepted public API).
     This is the literal realization of Decision 1's "no-op supervisor whose
     children's API is served natively," and matches the AC-intercept posture.

  2. **LiveDashboard callback proof.** `crates/dreamvm/tests/os_mon_callback_probe.rs`
     boots the OTP AC + kernel, runs `application:ensure_all_started(os_mon)`
     (asserts `{ok, [os_mon]}` + `os_mon` in `which_applications/0`), then
     runs the EXACT `phoenix_live_dashboard` `os_mon_callback/0` MFA sequence
     (`cpu_sup:util([detailed, per_cpu])`, `disksup:get_disk_data/0`,
     `cpu_sup:avg1/avg5/avg15/nprocs`, `memsup:get_system_memory_data/0`)
     through the real VM dispatch surface (loader -> IR -> interp ->
     intercept) via the `os_mon_callback_probe.erl` fixture, pinning shape +
     invariant ranges (the O-1..O-5 discipline). This proves the data
     LiveDashboard needs is available without a heavy/flaky full web boot.

  The full Phoenix LiveDashboard *web boot* (render the OS-data page over
  HTTP) is deliberately scoped OUT of O-6 -- it is an acceptance-harness item
  (see `docs/process/backlog.md`, Observability), not an os_mon-backend gap.
  Backlog os_mon entry closed.

Sequencing rationale: O-2/O-3 are the highest-value, lowest-risk wins
(pure `/proc` reads, deterministic-on-snapshot differentials) and unblock
the dashboard memory page + Prometheus VM memory metrics first. O-4 (util)
carries the only state and the trickiest delta math, so it lands after the
stateless surface is proven. O-6 ties the bow and closes the backlog.

## Discipline notes

- **No fabrication.** Every behaviour + shape claim above cites the OTP
  file + function. `/proc` field semantics are taken from os_mon's own
  parsers (`get_uint32_measurement`, `get_mem_procfs`, `read_procstat`,
  `parse_df`), which are the authoritative reading of the kernel format
  for the values os_mon exposes.
- **ADR 0003.** The native surface is `#[bif]`-authored where it sits in
  the BIF table; the public-API intercept follows the
  `try_intercept_password_nif` precedent.
- **ADR 0005.** O-1 lands the scope doc before any dependent wiring.
- **ADR 0008 / test-discipline.** Differential against the pinned OTP
  where values are deterministic-on-snapshot (feed both VMs the same
  captured `/proc` bytes); pin invariants + ranges (load, util%, capacity)
  where the live value is nondeterministic -- driving the **real
  registered MFA**, never a self-invented shape.
- **Single-tenant.** The per-pid util snapshot map is a bounded local
  structure, not multi-tenant isolation (out of v0.6 scope).
