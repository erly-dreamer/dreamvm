# dreamvm-bif-os-mon

Status: ready (O-1..O-3 landed; O-4..O-6 pending)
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

Landed (O-2, O-3):

- `cpu_sup:avg1/0`, `avg5/0`, `avg15/0` -> `round(LoadN * 256)`
  (`cpu_sup.erl::sunify/1`), `LoadN` from `/proc/loadavg` fields 1-3.
- `cpu_sup:nprocs/0` -> the `runnable/total` denominator field
  (`cpu_sup.erl::get_uint32_measurement/2`, `{unix,linux}` clause).
- `memsup:get_system_memory_data/0` -> the `[{atom(), bytes}]` proplist
  per the `?EXT_MEM_MAP` mapping (`memsup.erl::init/1` +
  `memsup.c::extended_show_mem`). Keys: `total_memory`, `free_memory`,
  `available_memory`, `buffered_memory`, `cached_memory` (= `Cached +
  SReclaimable`), `total_swap`, `free_swap`, `system_total_memory`. All
  sizes in bytes (kB * 1024; `memsup.c::send` uses `pagesize = 1024`).
- `memsup:get_memory_data/0` -> `{Total, Allocated, Worst}` where
  `Total = MemTotal*1024`, `Allocated = (MemTotal - MemAvailable)*1024`
  (or `- MemFree` fallback; `memsup.c::get_basic_mem`), and `Worst =
  undefined` (DREAM serves the `memsup_system_only` shape -- the
  largest-process scan is not wired; the dashboard memory page does not
  use `Worst`).
- `memsup:get_os_wordsize/0` -> `64` on x86_64/aarch64
  (`memsup.erl::get_os_wordsize_with_uname/0`).

Pending (later wave):

- O-4: `cpu_sup:util/0,1` (per-client `/proc/stat` delta).
- O-5: `disksup:get_disk_data/0`, `get_disk_info/0,1` (`statvfs` +
  `/proc/mounts`, local mounts only).
- O-6: `try_intercept_os_mon` dispatch wiring + the `:os_mon` app no-op
  + LiveDashboard `os_mon_callback/0` acceptance smoke.

## Dispatch-level interception

`dreamvm-interp::try_intercept_os_mon` fires in both the call and
tail-call dispatch chains, ahead of the generic BIF-table path (the
exact pattern of `try_intercept_password_nif`):

1. A **recognised** MFA (`OS_MON_MODULES` x a registered function) is
   routed to the native backend via the aggregate `BifTable` --
   synchronous, never a trap (`/proc` reads are fast kernel reads).
2. A **recognised module, unrecognised function** falls through
   (`None`), so the generic dispatch path handles it (e.g. a not-yet-
   backed `cpu_sup:util` before O-4 lands reaches the normal `.beam`
   path or an `undef`). Unlike the password intercept there is no
   fail-loud branch: os_mon's own modules are pure-Erlang and a future
   chunk backs the remaining MFAs; a hard error here would regress any
   call that the unmodified gen_server could still serve.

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

- **Snapshot-deterministic** (`src/proc.rs` unit tests): a captured
  `/proc/loadavg` / `/proc/meminfo` snapshot string is fed to the pure
  parser; the exact derived values are asserted (e.g. `round(0.52*256)
  = 133`, `MemTotal kB * 1024` bytes). This is the deterministic
  differential -- the same bytes a real OTP node's parser would consume
  yield the same terms, with no fabricated shape because the values are
  recomputed from a fixed input.
- **Invariant-range** (`tests/os_mon_dispatch.rs`): drives the live
  registered MFAs on the host. Load/memory values drift, so these pin
  the SHAPE and invariant RANGES, not exact equality: `avg1` is a
  non-negative integer; `nprocs >= 1`; `get_system_memory_data/0` is a
  proplist of `{atom(), non_neg_integer}` with the required keys
  present, bytes positive, and `total_memory >= free_memory`. To make
  the live MFA deterministic against its own read, the test also
  re-reads `/proc/loadavg` and asserts DREAM's `avg1` equals
  `round(field1 * 256)` recomputed from that same read.

## Known deviations from OTP

- **`memsup:get_memory_data/0` `Worst` is always `undefined`.** OTP
  scans all processes for the largest by `process_info(Pid, memory)`
  unless `memsup_system_only=true`. DREAM serves the system-only shape;
  the LiveDashboard / PromEx memory path uses `Total`/`Allocated`, not
  `Worst`. Wiring the process scan is a deferred refinement, not a
  dashboard blocker.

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

- **O-4 `cpu_sup:util/0,1`** -- the one stateful call (per-pid
  `/proc/stat` delta). Carries the trickiest math; lands after the
  stateless surface is proven.
- **O-5 `disksup`** -- `statvfs` + `/proc/mounts`, local mounts only
  (network filesystem types skipped, per OTP's `df -l -x` spirit and
  the hung-NFS caveat in `docs/design/os-mon.md` Decision 3).
- **O-6** -- the `try_intercept_os_mon` dispatch wiring, the `:os_mon`
  application no-op, and the LiveDashboard `os_mon_callback/0`
  acceptance smoke that closes the backlog entry.
</invoke>
