# Stdlib coverage sweep 3 (2026-06-12)

Third-pass sweep. Scope: modules listed in backlog.md "Modules not yet swept
(follow-up thread)" as of the second pass conclusion -- `sasl`/`release_handler`
detailed BIF surface, `observer`/`runtime_tools` internal BIFs, `inet_db`/
`net_kernel` internal BIFs, `logger`, `dets`, `mnesia`. (`dialyzer`/`typer`
already classified Chain-A-blocked -- skipped per prior instruction.)

Methodology matches sweeps 1 and 2: live `erl` probe for export lists
(`module_info(exports)`), OTP 29.0.1 source NIF-backend verification via
`~/github/erlang/otp/`, cross-check against DREAM's `#[bif]` registrations.
Confidence: (P) = live probe + OTP source verified; (SI) = source-inferred.

**Authoritative BIF scan:**
`grep -E "^(ubif|bif|gcbif) (sasl|release_handler|observer|observer_backend|
runtime_tools|inet_db|net_kernel|logger|logger_backend|dets|mnesia|error_logger):"
~/github/erlang/otp/erts/emulator/beam/bif.tab` returns exactly two entries:

```
bif error_logger:warning_map/0
bif net_kernel:dflag_unicode_io/1
```

These are the only erts-native BIFs in all modules under sweep scope.

---

## `sasl` -- NO BIF GAPS

**`sasl` module** (6 exports: `start/2`, `stop/1`, `pred/1`, `init/1`,
`module_info/0,1`): pure-Erlang supervisor app callback. No NIF stubs. All 16
files under `lib/sasl/src/` grep clean for `nif_error` / `load_nif`. (P)

**`release_handler` module** (49 exports): pure-Erlang gen_server. No NIF
stubs in `release_handler.erl` or `release_handler_1.erl`. Uses
`erlang:purge_module/1` (pure-Erlang in `erlang.erl:5689`, delegates to
`erts_code_purger:purge/1` which is implemented in `dreamvm-code-server`),
`code:purge/1` (ditto). No new BIF gaps. CONTINGENT on Chain A (AC proper
boot). (P)

**Other sasl modules** (`alarm_handler`, `systools`, `rb`, `sasl_report`,
`erlsrv`): pure Erlang, zero NIF stubs. (P)

**sasl v0.6-IN gap count: 0**

---

## `observer` / `runtime_tools` -- NO NEW BIF GAPS

**`observer`** (wxErlang GUI): prior sweep classified as OUT (wxErlang).
`observer_backend.erl` lives in `runtime_tools`, not observer. No NIF stubs
in any file under `lib/observer/src/`. (P)

**`observer_backend` module** (19 exports): pure Erlang. No NIF stubs.
Calls `erlang:system_info`, `erlang:statistics`, `erlang:process_info`,
`erlang:memory` -- all already in DREAM's BIF surface. Also calls
`socket:info()` (from `prim_socket` NIF), but `observer_backend` is only
used by the Observer GUI (OUT). No new gap for DREAM's boot path. (P)

**`dyntrace` module** (runtime_tools): all exported functions are
NIF stubs that load via `on_load` calling `erlang:load_nif/2`. The NIF
provides DTrace/SystemTap probe insertion (OUT per policy -- C NIF ABI).
The `put_tag/1`, `get_tag/0`, `get_tag_data/0`, `spread_tag/1`,
`restore_tag/1` entry points are pure-Erlang wrappers that delegate to
`erlang:dt_put_tag/1` etc., which DREAM already stubs in
`dreamvm-bif-erlang/src/stdlib.rs` (no-ops returning `undefined`). The
`available/0` NIF stub raises `nif_not_loaded` when the NIF fails to load
(normal on Linux without DTrace). No new BIF gaps. (P)

**All other `runtime_tools` modules** (`dbg`, `sys`, `proc_lib` wrappers,
`erts_alloc_config`, `scheduler`, `msacc`, `etop`, `appmon_info`,
`instrument`, `ttb`): grep of all `.erl` files under
`lib/runtime_tools/src/` for `nif_error` / `load_nif` returns only
`dyntrace.erl`. Pure Erlang. No new gaps. (P)

**observer/runtime_tools v0.6-IN gap count: 0**

---

## `inet_db` -- NO BIF GAPS

Pure-Erlang gen_server (86 exports). No NIF stubs. Operates on `prim_inet`
substrate (already backlogged). Prior sweep classification confirmed. (P)

**inet_db v0.6-IN gap count: 0**

---

## `net_kernel` -- 1 BIF, ALREADY HANDLED

**`net_kernel:dflag_unicode_io/1`** -- the only BIF in `bif.tab` for this
module (entry at `bif.tab:517`; C implementation at
`erts/emulator/beam/dist.c:6669`). OTP source: `net_kernel.erl:235`
(`erlang:nif_error(undef)` stub).

Status: **ALREADY HANDLED** in DREAM. The interp (`dreamvm-interp/src/lib.rs:2157`)
intercepts `net_kernel:dflag_unicode_io/1` inline, returning `true` for all
local pids. This is correct: DREAM is always unicode-capable; `true` keeps
OTP's `io.erl:bc_req/3` on the 3-element `{get_line, unicode, Prompt}`
encoding path. (P)

**net_kernel v0.6-IN gap count: 0 (1 already handled)**

---

## `logger` (and sub-modules) -- NO NEW NIF GAPS

**All logger modules** (`logger`, `logger_backend`, `logger_server`,
`logger_olp`, `logger_std_h`, `logger_formatter`, `logger_disk_log_h`):
grep of all `lib/kernel/src/logger*.erl` for `nif_error` / `load_nif`
returns nothing. Zero BIF stubs.

`bif.tab` has no `logger:*` entries. (P)

**`error_logger:warning_map/0` -- RESOLVED in this sweep**

OTP: `lib/kernel/src/error_logger.erl:180` -- `erlang:nif_error(undef)` stub.
`bif.tab:471`: `bif error_logger:warning_map/0`. C implementation:
`erts/emulator/beam/erl_bif_info.c:4327` -- returns
`erts_error_logger_warnings` (set to `am_warning` at
`erl_init.c:1352`).

Called by `error_logger:maybe_map_warnings/3` (`error_logger.erl:332`) when
a warning-level event is sent through the legacy gen_event path. DREAM had
no native wiring; invoking it would have reached `nif_error(undef)` ->
undef exception on any warning-level `error_logger` call.

Fix: added `error_logger:warning_map/0` to `crates/dreamvm-logging/src/bifs.rs`
returning the atom `warning` (the OTP default), with a shim and registry
entry in `dispatch.rs`. One unit test pinning the contract.

Classification: **v0.6-IN** (P)

**logger/error_logger v0.6-IN gap count: 1 (RESOLVED)**

---

## `dets` -- NO BIF GAPS

Pure-Erlang (66 exports). No NIF stubs in `stdlib/src/dets.erl` or
`dets_utils.erl` / `dets_v9.erl` / `dets_server.erl` / `dets_sup.erl`.
`bif.tab` has no `dets:*` entries. CONTINGENT on Chain A + file_server_2
(existing backlog). (P)

**dets v0.6-IN gap count: 0**

---

## `mnesia` -- NO BIF GAPS

Pure-Erlang (no NIF stubs found in any file under `lib/mnesia/src/`).
`bif.tab` has no `mnesia:*` entries. CONTINGENT on Chain A + file + ETS
(existing backlog). (P)

**mnesia v0.6-IN gap count: 0**

---

## Summary

| Module group | v0.6-IN gaps | CONTINGENT | ERLY-OWNED | Notes |
|---|---|---|---|---|
| `sasl` / `release_handler` | 0 | -- | -- | Pure Erlang, Chain A blocked |
| `observer` / `runtime_tools` | 0 | -- | -- | `dyntrace` OUT; `dt_*` already stubbed |
| `inet_db` | 0 | -- | -- | Pure Erlang on prim_inet |
| `net_kernel` | 0 | -- | -- | `dflag_unicode_io/1` already handled in interp |
| `logger` / `error_logger` | 1 (RESOLVED) | -- | -- | `warning_map/0` wired |
| `dets` | 0 | Chain A + file_server_2 | -- | Pure Erlang |
| `mnesia` | 0 | Chain A + file + ETS | -- | Pure Erlang |

**New findings total: 1 BIF gap** (`error_logger:warning_map/0`), **RESOLVED**.

All other modules in sweep scope confirmed pure-Erlang with zero NIF gaps.
`bif.tab` sweep confirmed only 2 native BIFs exist across all scope modules;
both are accounted for.

### Self-audit

- Every gap claim has an OTP source citation (`.erl` line + `.c` function).
- Prior-sweep modules not re-covered (erlang, binary, os, ets, string,
  erts_internal, math, lists, maps, calendar, filename, unicode, re, zlib,
  file/prim_file).
- `net_kernel:dflag_unicode_io/1` cross-checked in bif.tab AND in DREAM's
  interp -- confirmed already handled, not re-classified.
- `error_logger:warning_map/0` fix is bounded to `dreamvm-logging` (single
  crate); matches existing `error_logger:*` BIF pattern in that crate;
  gate clean; `cargo test -p dreamvm-logging` green.
- No fabrication: no gap claims from memory without OTP source verification.
