# dreamvm-bif-os-mon

Status: ready (O-1..O-6 landed; os_mon CLOSED)
Milestone: v0.6 (observability; Phoenix LiveDashboard + Prometheus VM metrics)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)
OTP reference: 29.0.1 (per `mise.toml`)
Authority for all OTP-behaviour + return-shape claims:
`~/github/erlang/otp/lib/os_mon/` (cited inline at each call site).

## What this crate is

The native-Rust backend for OTP's `:os_mon` OS-facing metrics surface
(`cpu_sup`, `memsup`, `disksup`). DREAM ships no C-NIF ABI and no
`os_mon` port executables under `priv/bin/`, so OTP's port-based
collection path is broken on DREAM by construction (`os_mon:open_port/2`
resolves to a non-existent binary). Rather than emulate the C port
programs, DREAM intercepts the public-API MFAs (`cpu_sup:avg1/0`,
`memsup:get_system_memory_data/0`, ...) at the interpreter dispatch
level and serves them from a native backend that reads the host `/proc`
pseudo-files directly. The `cpu_sup`/`memsup`/`disksup` gen_servers need
not boot.

The full architecture decision (intercept-not-emulate, the rejected
alternatives, the per-call OTP-source citations, the scheduler-blocking
analysis, and the chunk sequence) lives in `docs/design/os-mon.md`.
This scope doc is the per-crate ADR-0005 gate for the implementation.

## Why this is in scope

`phoenix_live_dashboard`'s "OS Data" page and Prometheus / PromEx VM
exporters call `cpu_sup:avg1..15/0`, `cpu_sup:nprocs/0`,
`cpu_sup:util/1`, `memsup:get_system_memory_data/0`, and
`disksup:get_disk_data/0`. Without these the dashboard shows zeros and
the VM-metrics scrape goes missing. This is the LiveDashboard / PromEx
memory + load unblock.

## Layer

Layer 6. Same tier as `dreamvm-bif-crypto`, `dreamvm-bif-file`,
`dreamvm-bif-password`. The backend reads Linux `/proc` pseudo-files
synchronously with `std::fs` -- these are kernel-synthesised, bounded,
fast `read(2)`s that do not block on real I/O (the same posture OTP
itself takes: `cpu_sup.erl` reads `/proc/loadavg` inline with
`file:open(..., [raw])`). No tokio, no `block_on`, no async runtime --
so this crate is a pure sans-io BIF surface like its layer-6 siblings.

Depends downward on:

- `dreamvm-term` (layer 4) -- `Term`, `Repr`, `ReprView`.
- `dreamvm-error` (layer 5) -- `Exception`, `BifReturn`, `BifFn`.
- `dreamvm-bif-traits` (layer 5) -- `BifRef`, `BifResolver`.
- `dreamvm-bif-macro` (layer 5) -- the `#[bif]` attribute macro (ADR 0003).
- `erly-symbols` + `inventory` -- required by the `#[bif]` macro expansion.

## Public surface

### Native readers (`src/proc.rs`)

Plain `pub` Rust over `/proc`, used by the BIF layer and available for
direct (non-interp) consumption + unit testing against captured
snapshots:

- `read_loadavg() -> io::Result<LoadAvg>` -- parses `/proc/loadavg`.
  `parse_loadavg(&str) -> Option<LoadAvg>` is the pure parser the
  snapshot-deterministic tests drive. `LoadAvg { load1, load5, load15:
  f64, runnable: u64, total: u64 }` mirrors the
  `{Load1, Load5, Load15, PRun, PTotal}` tuple
  `cpu_sup.erl::get_uint32_measurement/2` reads.
- `read_meminfo() -> io::Result<MemInfo>` -- parses `/proc/meminfo`.
  `parse_meminfo(&str) -> MemInfo` is the pure parser. `MemInfo` holds
  the kB fields `memsup.c::get_mem_procfs` reads (total, free, buffers,
  cached, sreclaimable, available, swap_total, swap_free), each
  `Option<u64>` since not every field is guaranteed present.

### BIF surface (`src/nif.rs` + `src/dispatch.rs`)

The intercepted public-API MFAs, authored with `#[bif]` (ADR 0003) and
exported via `BIF_REGISTRY` / `BifTable` (the same shape as
`dreamvm-bif-crypto` / `-password`). `BIF_REGISTRY` is merged into the
aggregate `dreamvm-bif-erlang::BifTable` by `dreamvm::build_bif_table`.
`OS_MON_MODULES` lists the recognised modules for the interp intercept.

Landed (O-2..O-5):

- `cpu_sup:avg1/0`, `avg5/0`, `avg15/0` -> `round(LoadN * 256)`
  (`cpu_sup.erl::sunify/1`), `LoadN` from `/proc/loadavg` fields 1-3.
- `cpu_sup:nprocs/0` -> the `runnable/total` denominator field
  (`cpu_sup.erl::get_uint32_measurement/2`, `{unix,linux}` clause).
- `cpu_sup:util/0,1` -> `{Cpus, Busy, NonBusy, []}` (and the `detailed`
  / `per_cpu` variants) computed as a delta over `/proc/stat` per-CPU
  jiffy counters (`cpu_sup.erl::cpu_util_diff/2` + `cpu_util_rel/3`;
  busy = user+nice_user+kernel+hard_irq+soft_irq, non_busy =
  wait+idle+steal). `util/0` returns the bare `Busy` percentage. The
  previous-sample state is globally keyed for v0.6 (a single
  process-wide `Mutex<Option<Vec<CpuStat>>>` in `src/util.rs`): a
  `#[bif]` body does not carry the caller pid, DREAM is single-tenant,
  and the realistic callers (dashboard / Prometheus pollers) poll on a
  fixed interval, so a shared previous-sample yields a meaningful
  "since the last poll" delta. The first call diffs against an empty
  snapshot (since-boot, OTP's documented garbage first value). The
  detailed state-list order matches OTP's prepend order exactly:
  busy `[soft_irq, hard_irq, kernel, nice_user, user]`, non_busy
  `[steal, idle, wait]` (`cpu_sup.erl::port_receive_cpu_util_entries`).
  The `Cpus` field follows `util_cpus() :: 'all' | integer() |
  [integer()]` (`cpu_sup.erl`): the bare aggregate (`util/0`, `util([])`)
  is the atom `all`; the **detailed aggregate** (`util([detailed])`) is
  the ascending **list of every CPU index** (`[0,1,...,N-1]`, from OTP's
  `cpu_util_rel_det` folding `cpu = [Cpu|CpuAcc]`), NOT `all`; the
  per-cpu forms carry the integer index. Verified against the live OTP
  29.0.1 oracle.
- `memsup:get_system_memory_data/0` -> the `[{atom(), bytes}]` proplist
  per the `?EXT_MEM_MAP` mapping (`memsup.erl::init/1` +
  `memsup.c::extended_show_mem`). Keys: `total_memory`, `free_memory`,
  `available_memory`, `buffered_memory`, `cached_memory` (= `Cached +
  SReclaimable`), `total_swap`, `free_swap`, `system_total_memory`. All
  sizes in bytes (kB * 1024; `memsup.c::send` uses `pagesize = 1024`).
- `memsup:get_memory_data/0` -> `{Total, Allocated, Worst}` where
  `Total = MemTotal*1024`, `Allocated = (MemTotal - MemAvailable)*1024`
  (or `- MemFree` fallback; `memsup.c::get_basic_mem`). `Worst` is the
  `{WorstPid, Bytes}` pair for the live process holding the most memory,
  matching OTP's `memsup.erl::get_worst_memory_user/0` ->
  `process_info(Pid, memory)`. That scan needs the scheduler's process
  table, which a layer-6 `#[bif]` body cannot reach, so it runs in the
  interp intercept (`try_intercept_os_mon`): it walks the process table
  via `Process::memory_bytes` (the same approximation
  `process_info(Pid, memory)` uses) and hands the worst tuple to this
  crate's `memsup_memory_data_tuple` shape builder. The bare BIF-table
  path (no process table -- unit tests / non-daemon callers) yields
  `Worst = undefined`.
- `memsup:get_os_wordsize/0` -> `64` on x86_64/aarch64
  (`memsup.erl::get_os_wordsize_with_uname/0`).
- `memsup:get_check_interval/0` -> `60_000` (the `memory_check_interval
  = 1` minute default -> `minutes_to_ms(1)`; `memsup.erl::param_default/1`).
  Intercepted for the same reason as disksup's config getters, but with a
  sharper edge: os_mon's default app env sets `start_memsup = true`
  (`os_mon.app.src`), so `startp(memsup)` is true and `os_mon:call/3`'s
  `noproc` handler **re-raises** `exit({noproc, ...})` rather than falling
  to `dummy_reply` when the (never-started) memsup gen_server is absent.
  Without the intercept DREAM crashes where OTP returns `60_000`; the
  `os_mon_callback_probe` end-to-end test pins that divergence.
- `memsup:get_sysmem_high_watermark/0` -> `80`,
  `memsup:get_procmem_high_watermark/0` -> `5`, and
  `memsup:get_helper_timeout/0` -> `30` -- the memsup default-config
  integers (`memsup.erl::param_default/1`: `system_memory_high_watermark
  = 0.80` -> `trunc(80.0)`; `process_memory_high_watermark = 0.05` ->
  `trunc(5.0)`; `memsup_helper_timeout = 30`). Each routes through
  `os_mon:call(memsup, ...)` exactly like `get_check_interval/0`, so the
  same `start_memsup = true` re-raise applies: without the intercept
  DREAM crashes with `{noproc, {gen_server, call, [memsup, ...]}}` where
  OTP returns the integer. Verified against the live OTP 29.0.1 oracle
  (80 / 5 / 30) and pinned by the `os_mon_callback_probe` end-to-end test.
- `disksup:get_disk_data/0` -> `[{Id::string(), KiBTotal, Capacity}]`
  per local mount (`disksup.erl::check_disks_solaris/2`).
  `disksup:get_disk_info/0,1` (OTP 26+) ->
  `[{Id, KiBTotal, KiBAvailable, Capacity}]`
  (`disksup.erl::disk_info_solaris/1`). Sizes are KiB (1024-byte
  blocks, `df -k`; contrast memsup's bytes); `Capacity` is the integer
  percent used computed like GNU `df`:
  `ceil(100 * used / (used + available))` with `used = f_blocks -
  f_bfree`, `available = f_bavail`. Mounts come from `/proc/mounts`,
  sizes from `statvfs(2)` via the workspace `rustix` crate (safe, no
  `unsafe`). Network filesystem types are skipped (hung-mount safety /
  `df -l`); `tmpfs`/`overlay`/`devtmpfs` are *kept* because real `df -l`
  lists them, and zero-block pseudo mounts (`proc`/`sysfs`/...) drop out
  via the `KiBTotal > 0` filter -- exactly as `df` hides zero-block
  filesystems (verified against `df -lk -x squashfs` on the host).
  `disksup:get_check_interval/0` -> `1_800_000` (30-minute default ms)
  and `get_almost_full_threshold/0` -> `80` (0.80 default percent)
  return the config-default integers (`disksup.erl::param_default/1`).

Landed (O-6 -- the `:os_mon` application no-op):

- `os_mon:init/1` -> `{ok, {{one_for_one, 4, 3600}, []}}`. This is the
  supervisor callback `os_mon:start/2` invokes via
  `supervisor:start_link({local, os_mon_sup}, os_mon, [])`. Unmodified,
  `os_mon.erl::init/1` returns child specs for the cpu_sup/memsup/disksup
  gen_servers (`os_mon.erl::childspec/2`), each of which opens an os_mon C
  port in its own `init/1` -- e.g. `disksup` does
  `open_port({spawn, "sh -s disksup 2>&1"}, [stream])`
  (`disksup.erl::start_portprogram/0`). DREAM ships no such ports, so the
  first child start raises `badarg` and
  `application:ensure_all_started(os_mon)` fails with
  `{shutdown, {failed_to_start_child, disksup, badarg}}`. Returning the OTP
  unix `SupFlags` (`os_mon.erl::init/1`, non-win32 clause) with an EMPTY
  child list makes `os_mon_sup` start cleanly with zero children; the
  gen_servers' public API is served by the native intercepts above, so the
  children are not needed for data. `os_mon` is therefore in `OS_MON_MODULES`
  *only* for `init/1`; `os_mon:start/2`, `call/3`, `get_env/2`,
  `open_port/2` are NOT in the registry and run as real beam (the intercept
  falls through). Proven end-to-end by
  `crates/dreamvm/tests/os_mon_callback_probe.rs`.

## Dispatch-level interception

`dreamvm-interp::try_intercept_os_mon` fires in both the call and
tail-call dispatch chains, ahead of the generic BIF-table path (the
exact pattern of `try_intercept_password_nif`):

1. A **recognised** MFA (`OS_MON_MODULES` x a registered function) is
   routed to the native backend via the aggregate `BifTable` --
   synchronous, never a trap (`/proc` reads are fast kernel reads).
2. A **recognised module, unrecognised function** falls through
   (`None`), so the generic dispatch path handles it (an os_mon MFA
   DREAM does not back natively reaches the normal `.beam` path or an
   `undef`). Unlike the password intercept there is no fail-loud
   branch: os_mon's own modules are pure-Erlang; a hard error here
   would regress any call that the unmodified gen_server could still
   serve.

## Honest-degrade on non-Linux

Headless Linux is the only target. The readers are guarded by
`cfg!(target_os = "linux")`; on a non-Linux host the BIFs return the
OTP `dummy_reply/1` shapes (`cpu_sup` -> `0`, `memsup` -> `[]` /
`{0,0,undefined}`) rather than fabricating values -- the same posture
as a not-started os_mon. This is a single guard, not a portability
project (`docs/design/os-mon.md`, Decision 4).

## Test strategy

Every shape claim is driven through the **registered MFA** via
`BifTable::dispatch` -- the exact path the interp intercept takes --
never an inner helper with a self-invented shape (the test-discipline
anti-pattern). Two tiers:

- **Snapshot-deterministic** (`src/proc.rs`, `src/util.rs`,
  `src/disksup.rs` unit tests): a captured `/proc/loadavg` /
  `/proc/meminfo` / `/proc/stat` / `/proc/mounts` snapshot string (or a
  fixed pair of statvfs block counts) is fed to the pure parser /
  transform; the exact derived values are asserted (e.g.
  `round(0.52*256) = 133`, `MemTotal kB * 1024` bytes, the per-CPU
  jiffy delta's busy+non_busy summing to 100, the `df` capacity
  `ceil(100*used/(used+avail))`). This is the deterministic differential
  -- the same bytes a real OTP node's parser would consume yield the
  same terms, no fabricated shape because the values are recomputed from
  a fixed input.
- **Invariant-range** (`tests/os_mon_dispatch.rs`): drives the live
  registered MFAs on the host. Load/memory values drift, so these pin
  the SHAPE and invariant RANGES, not exact equality: `avg1` is a
  non-negative integer; `nprocs >= 1`; `get_system_memory_data/0` is a
  proplist of `{atom(), non_neg_integer}` with the required keys
  present, bytes positive, and `total_memory >= free_memory`. To make
  the live MFA deterministic against its own read, the test also
  re-reads `/proc/loadavg` and asserts DREAM's `avg1` equals
  `round(field1 * 256)` recomputed from that same read. `cpu_sup:util`
  drives the registered MFA twice (prime, then measure) to get past the
  garbage-first value, then pins `Busy + NonBusy == 100` within float
  epsilon, the detailed state-atom set/order, and one `util_desc` per
  `/proc/stat` cpuN line for `per_cpu`. `disksup:get_disk_data/0` is a
  non-empty list of `{string, KiBTotal>0, 0..=100}` with the root mount
  `"/"` present; an invalid `get_disk_info(Path)` returns the zeroed
  `[{Path,0,0,0}]` dummy shape.

## Known deviations from OTP

- **`cpu_sup:util` previous-sample state is globally keyed, not
  per-caller.** OTP's `cpu_sup` keeps the previous `/proc/stat`
  snapshot per calling pid (an `erlang:monitor`'d table). A `#[bif]`
  body does not carry the caller pid, so DREAM keys a single
  process-wide previous sample. DREAM is single-tenant and the
  realistic callers (dashboard / Prometheus pollers) poll on a fixed
  interval, so the shared delta is meaningful; per-caller isolation is
  a multi-tenant concern (out of v0.6 scope). If two unrelated callers
  interleave `util` calls they share the delta window -- benign for the
  polling workload. Revisited via a `wants_process` BIF + pid-keyed map
  only if a multi-tenant requirement lands (`src/util.rs` keying note).

## Out of scope

### Out of domain

- **Emulating the os_mon C port programs** (`cpu_sup`/`memsup`
  executables, the `sh -s disksup`/`df` text protocol). Rejected in
  `docs/design/os-mon.md` Decision 1: it rebuilds the C<->Erlang IPC
  wire format the no-C-NIF-ABI strategy exists to delete.
- **`{disk_almost_full, MntOn}` alarm_handler alarms.** The read API
  (the dashboard path) does not depend on alarms; replicated only
  if/when alarm_handler is wired.

### Pending (later wave, with chunk numbers)

- None. O-1..O-6 landed; os_mon is CLOSED. The only residual -- a full
  Phoenix LiveDashboard *web boot* rendering the OS-data page over HTTP --
  is an acceptance-harness item (`docs/process/backlog.md`, Observability),
  not an os_mon-backend gap.
