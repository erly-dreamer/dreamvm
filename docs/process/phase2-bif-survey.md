# Phase 2 BIF Survey: OTP Bootstrap vs. DREAM Coverage

This survey inventories the BIFs the OTP kernel/stdlib boot path calls and
maps each one against DREAM's current implementation state. It drives the
Phase 2c+ gap-fill commits: each MISSING or HAVE-PARTIAL entry that is P0/P1
becomes a concrete implementation target. It also tells Phase 3 (the
empirical boot loop) how many unimplemented call sites to expect in the
first boot attempt, so iteration count estimates are grounded in data rather
than intuition.

---

## The 18 Preloaded Modules

OTP's preloaded set is in `~/github/erlang/otp/erts/preloaded/src/`. All 22
files are listed below; the "boot walk" column indicates which ones the
`init:boot` -> `start.boot` primLoad/kernelProcess/apply sequence actually
executes. Modules that are not walked during a normal boot (lazy/optional
start) are marked accordingly and skipped in the detailed subsections.

| Module | Walked during boot? |
|---|---|
| `init` | YES -- boot driver |
| `erl_init` | YES -- on_load trigger for prim_file NIF |
| `erl_prim_loader` | YES -- loader process, started by `init:start_prim_loader` |
| `erts_code_purger` | YES -- kernelProcess registered at boot |
| `erts_dirty_process_signal_handler` | YES -- kernelProcess |
| `erts_internal` | YES -- called by init, erts_code_purger, persistent_term |
| `erts_literal_area_collector` | YES -- kernelProcess |
| `persistent_term` | YES -- called by prim_socket/prim_net (lazy if not reached) |
| `prim_file` | YES -- called by erl_prim_loader |
| `prim_buffer` | Conditional -- NIF-loaded by prim_file; only if NIF succeeds |
| `prim_eval` | Conditional -- only if `erl_eval` uses it |
| `erlang` | YES -- preloaded by definition; all native BIFs |
| `atomics` | Conditional -- used by counters; reached when stdlib loads |
| `counters` | Conditional -- used by logger/phoenix; reached at stdlib level |
| `erl_tracer` | NO -- trace is not active on a fresh boot |
| `erts_trace_cleaner` | NO -- trace infrastructure, lazy |
| `prim_inet` | Conditional -- reached when inet is loaded (kernel phase 2) |
| `prim_net` | Conditional -- reached when net/socket are loaded |
| `prim_socket` | Conditional -- reached when socket is loaded |
| `prim_zip` | NO -- only loaded when zip/zlib is used |
| `socket_registry` | NO -- lazy; started when first socket is opened |
| `zlib` | Conditional -- reached if zlib is used during boot |

The boot-critical subset (definitely walked before `application:start(kernel)`
returns) is: `init`, `erl_init`, `erl_prim_loader`, `erts_code_purger`,
`erts_dirty_process_signal_handler`, `erts_literal_area_collector`,
`erts_internal`, `prim_file`, and `erlang`. The others are reached during
the stdlib primLoad phase or are skipped entirely.

---

### init

**Source:** `~/github/erlang/otp/erts/preloaded/src/init.erl`

This is the boot driver: it reads the `.boot` script, runs `primLoad` and
`kernelProcess` commands, then applies `application:start_boot(kernel)` and
`application:start_boot(stdlib)`.

| Called BIF | DREAM status |
|---|---|
| `erl_prim_loader:start/0` | MISSING -- erl_prim_loader is not a native BIF; init starts it as a process. DREAM intercepts `erl_prim_loader:read_file/1` via BIF shim but the loader process protocol (`start/0`, `set_path/1`, `get_file/1`, `get_modules/2`, `read_file_info/1`) is absent. |
| `erl_prim_loader:set_path/1` | MISSING -- same; loader gen_server protocol |
| `erl_prim_loader:get_file/1` | MISSING -- loader gen_server call |
| `erl_prim_loader:get_modules/2` | MISSING -- loader gen_server call; used by `load_modules` |
| `erl_prim_loader:read_file_info/1` | MISSING -- loader gen_server call |
| `code:ensure_loaded/1` | HAVE -- `dreamvm-interp/src/lib.rs` dispatch_code_bif |
| `erlang:module_loaded/1` | MISSING -- not in BIF table; init uses it before each primLoad chunk |
| `erlang:prepare_loading/2` | MISSING -- native BIF (`erts/emulator/beam/erl_bif_code.c:prepare_loading_2`); called in `prepare_loading_fun/0` |
| `erlang:has_prepared_code_on_load/1` | MISSING -- native BIF; determines on_load hook presence |
| `erlang:finish_loading/1` | MISSING -- native BIF; commits prepared code atomically |
| `erlang:load_module/2` | MISSING -- older load path; used in `do_load_module/2` |
| `erlang:system_info/1` | MISSING -- needed for `has_small_memory/0` (`wordsize`, `schedulers_online`, `debug_compiled`) and `otp_release` |
| `erlang:display/1` | MISSING -- raw debug print to stdout; used extensively in init's crash paths |
| `erlang:display_string/1,2` | MISSING -- used in error reporting |
| `erlang:function_exported/3` | HAVE -- process BIF in `dreamvm-bif-erlang/src/process.rs` |
| `erlang:raise/3` | HAVE -- `dreamvm-bif-erlang/src/stdlib.rs` |
| `erlang:monitor/2` | HAVE -- `dreamvm-bif-erlang/src/process.rs` |
| `erlang:demonitor/2` | HAVE -- `dreamvm-bif-erlang/src/process.rs` |
| `erlang:loaded/0` | MISSING -- returns list of loaded modules; used in shutdown |
| `erlang:pre_loaded/0` | MISSING -- returns the preloaded module list |
| `erlang:purge_module/1` | MISSING -- native; removes old module generation |
| `erlang:delete_module/1` | MISSING -- native; removes current module generation |
| `erlang:processes_iterator/0` | MISSING -- shutdown path only (kill_all_pids) |
| `erlang:processes_next/1` | MISSING -- shutdown path only |
| `erlang:port_info/2` | MISSING -- shutdown port-kill path |
| `erlang:ports/0` | MISSING -- shutdown path |
| `erlang:group_leader/0,2` | MISSING -- used in `start_in_kernel` and shutdown |
| `erlang:monotonic_time/0` | HAVE -- `dreamvm-bif-erlang/src/stdlib.rs` |
| `erlang:convert_time_unit/3` | HAVE -- `dreamvm-bif-erlang/src/stdlib.rs` |
| `erts_internal:is_system_process/1` | MISSING -- used in kill_all_pids |
| `prim_file:get_cwd/0` | HAVE -- `dreamvm-bif-file/src/dispatch.rs` |
| `unicode:characters_to_binary/2` | MISSING -- not in BIF table |
| `unicode:characters_to_list/2` | MISSING -- not in BIF table |
| `erlang:finish_after_on_load/2` | MISSING -- called after on_load hook runs |
| `erlang:call_on_load_function/1` | MISSING -- calls on_load hook body |

---

### erl_init

**Source:** `~/github/erlang/otp/erts/preloaded/src/erl_init.erl`

Triggers the on_load hook for `prim_file` (loads the NIF). In DREAM's setup
the NIF path is replaced by native BIFs, but `erl_init:start/2` is still
dispatched by the boot script's first `apply` command.

| Called BIF | DREAM status |
|---|---|
| `erlang:function_exported/3` | HAVE -- process BIF |
| `erlang:loaded/0` | MISSING |
| `erlang:display/1` | MISSING |
| `prim_file:on_load/0` | N/A in DREAM -- the on_load hook triggers NIF loading; DREAM replaces prim_file with native BIFs |
| `erts_internal:erase_persistent_terms/0` | MISSING -- internal BIF; called to reset PT table on restart |

---

### erl_prim_loader

**Source:** `~/github/erlang/otp/erts/preloaded/src/erl_prim_loader.erl`

A long-lived process (gen_server-style) that handles file loading during
boot. Under DREAM's OTP-AC path, this process is started by `init` as a
`spawn_link`; DREAM intercepts only its `read_file/1` BIF shim. The full
process-protocol approach means `get_file/1`, `get_modules/2`, `set_path/1`,
and `read_file_info/1` are dispatched as gen_server calls to the running
process, NOT as BIFs -- DREAM must start and run the process, not stub BIFs.

| Called BIF | DREAM status |
|---|---|
| `erlang:display/1` | MISSING |
| `erlang:garbage_collect/0` | MISSING |
| `erlang:system_info/1` | MISSING |
| `code:get_path/0` | HAVE -- `dispatch_code_bif` |
| `prim_file:get_cwd/0` | HAVE |
| `prim_file:list_dir/1` | HAVE |
| `prim_file:read_file/1` | HAVE |
| `prim_file:read_file_info/1` | HAVE |
| `prim_file:read_link/1` | MISSING -- not in BIF table |
| `prim_file:read_link_info/1` | MISSING |
| `persistent_term:get/1` | HAVE -- `dreamvm-persistent-term` |
| `persistent_term:put/2` | HAVE |

---

### erts_code_purger

**Source:** `~/github/erlang/otp/erts/preloaded/src/erts_code_purger.erl`

A registered system process that handles module purging. Started as a
`kernelProcess` in the boot script. DREAM must be able to spawn and register
it. Its BIF calls are:

| Called BIF | DREAM status |
|---|---|
| `erlang:monitor/2` | HAVE |
| `erlang:demonitor/1` | HAVE |
| `erlang:make_ref/0` | HAVE |
| `erlang:hibernate/3` | MISSING -- the process hibernates while idle; not in BIF table (sched tests exist for the mechanism but it is not exposed as a BIF) |
| `erlang:processes_iterator/0` | MISSING |
| `erlang:processes_next/1` | MISSING |
| `erlang:system_info/1` | MISSING |
| `erlang:finish_after_on_load/2` | MISSING |
| `erts_internal:purge_module/2` | MISSING -- native BIF; removes old module gen |
| `erts_internal:request_system_task/4` | MISSING -- native BIF; enqueues async system task |

---

### erts_dirty_process_signal_handler

**Source:** `~/github/erlang/otp/erts/preloaded/src/erts_dirty_process_signal_handler.erl`

Handles signals for dirty-scheduler processes. Also a `kernelProcess`.

| Called BIF | DREAM status |
|---|---|
| `erts_internal:check_dirty_process_code/2` | MISSING |
| `erts_internal:dirty_process_handle_signals/1` | MISSING |
| `erts_internal:request_system_task/4` | MISSING |

---

### erts_literal_area_collector

**Source:** `~/github/erlang/otp/erts/preloaded/src/erts_literal_area_collector.erl`

Manages literal areas for code loading. Also a `kernelProcess`.

| Called BIF | DREAM status |
|---|---|
| `erlang:hibernate/3` | MISSING |
| `erlang:processes_iterator/0` | MISSING |
| `erlang:processes_next/1` | MISSING |
| `erlang:system_info/1` | MISSING |
| `erlang:nif_error/1` | MISSING -- stub sentinel for not-yet-loaded NIFs |

---

### erts_internal

**Source:** `~/github/erlang/otp/erts/preloaded/src/erts_internal.erl`

The `erts_internal` module is BEAM's internal native BIF surface. Its
exported functions are stubs that raise `nif_error(undef)` and are
replaced by real C implementations. Under DREAM the stubs load but
the real implementations are absent for anything not explicitly stubbed.

Key BIFs called by the boot path through this module:
`is_system_process/1`, `purge_module/2`, `request_system_task/4`,
`erase_persistent_terms/0`, `spawn_system_process/3`,
`check_dirty_process_code/2`, `dirty_process_handle_signals/1`.

| Called BIF | DREAM status |
|---|---|
| `erts_internal:is_system_process/1` | MISSING |
| `erts_internal:purge_module/2` | MISSING |
| `erts_internal:request_system_task/4` | MISSING |
| `erts_internal:erase_persistent_terms/0` | MISSING |
| `erts_internal:spawn_system_process/3` | MISSING |

All `erts_internal:*` are MISSING. These are C BIFs with no Erlang body; in
DREAM they need native Rust stubs that return sensible values or no-op where
safe.

---

### persistent_term

**Source:** `~/github/erlang/otp/erts/preloaded/src/persistent_term.erl`

Provides the persistent-term store. The module itself calls
`erlang:nif_error` stubs replaced by C BIFs; DREAM's `dreamvm-persistent-term`
crate replaces the whole surface with Rust.

| Called BIF | DREAM status |
|---|---|
| `persistent_term:get/0` | HAVE -- `dreamvm-persistent-term/src/dispatch.rs` |
| `persistent_term:get/1` | HAVE |
| `persistent_term:get/2` | HAVE |
| `persistent_term:put/2` | HAVE |
| `persistent_term:erase/0,1` | HAVE |
| `persistent_term:info/0` | HAVE |
| `ets:update_counter/3` | HAVE -- `dreamvm-ets/src/ets_bif_table.rs` |

---

### prim_file

**Source:** `~/github/erlang/otp/erts/preloaded/src/prim_file.erl`

The raw file I/O primitive. In OTP it loads a NIF (`prim_file_nif`). DREAM
replaces the whole surface with native Rust BIFs in `dreamvm-bif-file`.

| Called BIF | DREAM status |
|---|---|
| `prim_file:read_file/1` | HAVE -- `dreamvm-bif-file/src/dispatch.rs` |
| `prim_file:read_file_info/1` | HAVE |
| `prim_file:list_dir/1` | HAVE |
| `prim_file:get_cwd/0` | HAVE |
| `prim_file:set_cwd/1` | HAVE |
| `prim_file:open/2` | MISSING -- streaming file open; needed for `file:consult` |
| `prim_file:read/2` | MISSING -- streaming read |
| `prim_file:write/2` | MISSING -- streaming write |
| `prim_file:close/1` | MISSING -- close handle |
| `prim_file:position/2` | MISSING -- seek |
| `prim_file:pread/3` | MISSING -- positioned read |
| `prim_file:pwrite/3` | MISSING -- positioned write |
| `prim_file:write_file_info/2` | MISSING |
| `prim_file:read_link/1` | MISSING |
| `prim_file:read_link_info/1` | MISSING |
| `erlang:load_nif/2` | MISSING -- prim_file uses it to load its NIF; DREAM bypasses this |
| `erlang:localtime/0` | MISSING -- needed for `file_info` timestamps |
| `erlang:universaltime/0` | MISSING |
| `erlang:posixtime_to_universaltime/1` | MISSING |
| `erts_internal:spawn_system_process/3` | MISSING |

---

### erlang (preloaded)

**Source:** `~/github/erlang/otp/erts/preloaded/src/erlang.erl`

The `erlang` module is the canonical BIF module. Most of its exports are
native C BIFs; DREAM implements a subset. The table below covers only the
ones the bootstrap path touches and that are not already covered in the
per-module sections above.

| Called BIF | DREAM status |
|---|---|
| `erlang:+/2`, `-/2`, `*/2`, `div/2`, `rem/2` | HAVE |
| `erlang:==/2`, `=:=/2`, `</2`, `>/2`, `=</2`, `>=/2`, `/=/2`, `=/=/2` | HAVE |
| `erlang:is_integer/1`, `is_atom/1` | HAVE (partial -- only 2 type tests in BIF table; others handled as BEAM opcodes via IR lowering) |
| `erlang:error/1,2` | HAVE |
| `erlang:throw/1`, `exit/1` | HAVE |
| `erlang:hd/1`, `tl/1`, `length/1` | HAVE |
| `erlang:element/2`, `tuple_size/1`, `list_to_tuple/1`, `tuple_to_list/1` | HAVE |
| `erlang:size/1`, `byte_size/1`, `bit_size/1` | HAVE |
| `erlang:map_size/1`, `map_get/2`, `is_map_key/2` | HAVE |
| `erlang:node/0,1` | HAVE |
| `erlang:make_ref/0` | HAVE |
| `erlang:++/2`, `--/2` | HAVE |
| `erlang:self/0` | HAVE (process BIF) |
| `erlang:send/2,3` | HAVE (process BIF; send/3 noconnect handled) |
| `erlang:spawn/3`, `spawn_link/3`, `spawn_opt/4` | HAVE (process BIF) |
| `erlang:exit/2` | HAVE (process BIF) |
| `erlang:monitor/2,3` | HAVE (process BIF) |
| `erlang:demonitor/1,2` | HAVE (process BIF) |
| `erlang:link/1`, `unlink/1` | HAVE (process BIF) |
| `erlang:process_flag/2` | HAVE (process BIF; trap_exit, priority implemented) |
| `erlang:register/2`, `whereis/1`, `unregister/1`, `registered/0` | HAVE (process BIF) |
| `erlang:cancel_timer/1,2` | HAVE (process BIF) |
| `erlang:start_timer/3,4`, `send_after/3,4` | HAVE (process BIF) |
| `erlang:monotonic_time/0,1`, `system_time/0,1` | HAVE |
| `erlang:time_offset/0,1`, `convert_time_unit/3` | HAVE |
| `erlang:unique_integer/0,1` | HAVE |
| `erlang:phash2/1,2` | HAVE |
| `erlang:term_to_binary/1,2`, `binary_to_term/1,2` | HAVE |
| `erlang:get/1`, `put/2` | HAVE (stub in BIF table; real path via process BIF) |
| `erlang:yield/0` | HAVE |
| `erlang:raise/2,3` | HAVE |
| `erlang:and/2`, `or/2` | HAVE |
| `erlang:max/2`, `min/2` | HAVE |
| `erlang:fun_info/2`, `fun_info_mfa/1` | HAVE |
| `erlang:make_fun/3` | HAVE |
| `erlang:system_info/1` | MISSING -- wide-ranging BIF; `wordsize`, `schedulers_online`, `debug_compiled`, `otp_release`, `snifs`, `machine`, etc. |
| `erlang:halt/0,1,2` | MISSING |
| `erlang:display/1` | MISSING |
| `erlang:display_string/1,2` | MISSING |
| `erlang:module_loaded/1` | MISSING |
| `erlang:loaded/0` | MISSING |
| `erlang:pre_loaded/0` | MISSING |
| `erlang:prepare_loading/2` | MISSING |
| `erlang:has_prepared_code_on_load/1` | MISSING |
| `erlang:finish_loading/1` | MISSING |
| `erlang:finish_after_on_load/2` | MISSING |
| `erlang:call_on_load_function/1` | MISSING |
| `erlang:load_module/2` | MISSING |
| `erlang:purge_module/1` | MISSING |
| `erlang:delete_module/1` | MISSING |
| `erlang:processes_iterator/0` | MISSING |
| `erlang:processes_next/1` | MISSING |
| `erlang:group_leader/0,2` | MISSING |
| `erlang:garbage_collect/0,1` | MISSING |
| `erlang:hibernate/3` | MISSING -- mechanism exists in sched but not exposed as BIF |
| `erlang:is_alive/0` | MISSING |
| `erlang:port_info/2` | MISSING |
| `erlang:ports/0` | MISSING |
| `erlang:processes/0` | MISSING |
| `erlang:nif_error/1` | MISSING -- sentinel stub used by stub modules |
| `erlang:load_nif/2` | MISSING -- needed by prim_file/prim_socket/zlib; DREAM bypasses |
| `erlang:iolist_to_binary/1` | MISSING |
| `erlang:iolist_to_iovec/1` | MISSING |
| `erlang:atom_to_list/1` | MISSING |
| `erlang:list_to_atom/1` | MISSING |
| `erlang:atom_to_binary/1,2` | MISSING |
| `erlang:binary_to_atom/1,2` | MISSING |
| `erlang:integer_to_list/1,2` | MISSING |
| `erlang:list_to_integer/1,2` | MISSING |
| `erlang:integer_to_binary/1,2` | MISSING |
| `erlang:binary_to_integer/1,2` | MISSING |
| `erlang:list_to_binary/1` | MISSING |
| `erlang:binary_to_list/1,2,3` | MISSING |
| `erlang:open_port/2` | MISSING |
| `erlang:port_command/2,3` | MISSING |
| `erlang:port_close/1` | MISSING |
| `erlang:port_control/3` | MISSING |
| `erlang:make_tuple/2,3` | MISSING |
| `erlang:setelement/3` | MISSING |
| `erlang:append_element/2` | MISSING |
| `erlang:delete_element/2` | MISSING |
| `erlang:localtime/0` | MISSING |
| `erlang:universaltime/0` | MISSING |

---

### atomics, counters

**Sources:** `~/github/erlang/otp/erts/preloaded/src/atomics.erl`,
`~/github/erlang/otp/erts/preloaded/src/counters.erl`

`counters:*` surface: HAVE -- DREAM implements the full public `counters:*`
surface natively in `dreamvm-bif-erlang` (new/2, get/2, add/3, sub/3,
put/3, info/1). Does not go through `atomics:*` or `erts_internal:*`.

`atomics:*` surface: not needed directly by the boot path; reached
only through `counters` which DREAM handles natively.

---

### prim_buffer, prim_eval

These are NIF-loaded helpers. `prim_buffer` backs binary I/O; `prim_eval`
is used by `erl_eval` for compiled-expression evaluation. Neither is on
the critical boot path before kernel starts.

Both call `erlang:load_nif/2` and `erlang:nif_error/1`. DREAM does not
load NIFs; these modules will fail at their on_load hook unless intercepted.
For Phase 3, `prim_eval` is reached when `erl_eval` is primLoaded; the
failure is non-fatal if `erl_eval` falls back gracefully.

---

### prim_inet, prim_net, prim_socket, socket_registry

These are the network-primitive layer. Not walked before `application:start(kernel)`
returns. They are reached in Phase 3 when the kernel's `inet` supervisor starts.

`prim_inet` is a port-driver client; `prim_socket` and `prim_net` load NIFs.
All of them call `persistent_term:get/put` (HAVE) and `erlang:load_nif/2`
(MISSING for NIF-loading; DREAM's `dreamvm-bif-inet` already covers
`prim_inet`'s external API surface).

---

### erl_tracer, erts_trace_cleaner, prim_zip, zlib

Not walked during a normal fresh boot. Deferred entirely.

---

## The 10 Named Gaps

### 1. `persistent_term`

**Coverage:** `persistent_term:get/0,1,2`, `put/2`, `erase/0,1`, `info/0`.

**Why on the list:** Several boot-path modules (`prim_socket`, `prim_net`,
`erl_prim_loader`) use `persistent_term:put/get` to cache config. Also
`erlang.erl` delegates `erlang:persistent_term:*` to this module.

**Status:** HAVE (full). `dreamvm-persistent-term` covers all six arities.
`ets:update_counter/3` (used internally by `persistent_term.erl`) is also
HAVE.

**Priority:** N/A -- already complete.

---

### 2. `erts_code_purger`

**Coverage:** The system process and its BIFs
(`erts_internal:purge_module/2`, `erts_internal:request_system_task/4`,
`erlang:finish_after_on_load/2`).

**Why on the list:** Hot code reload (`code:load_file`) needs the purger
process. On a first boot it is started as a `kernelProcess` and hibernates.
Two blockers: (a) `erlang:hibernate/3` is not exposed as a BIF, and (b) the
`erts_internal:*` native BIFs it depends on are absent.

| BIF | Status | Priority |
|---|---|---|
| `erlang:hibernate/3` | MISSING | P1 -- purger can't idle without it |
| `erts_internal:purge_module/2` | MISSING | P1 -- needed for code reload |
| `erts_internal:request_system_task/4` | MISSING | P1 |
| `erlang:finish_after_on_load/2` | MISSING | P0 -- needed by init's on_load handler |

---

### 3. `erl_prim_loader`

**Coverage:** `erl_prim_loader:start/0`, `set_path/1`, `get_file/1`,
`get_modules/2`, `read_file_info/1`.

**Why on the list:** `init:boot` calls `erl_prim_loader:start/0` to spawn
the loader process, then calls `set_path`, `get_file` (to read the boot
script), and `get_modules` (for each `primLoad` batch). Without the loader
process running, no modules can be primLoaded.

**Note:** These are NOT BIFs; `erl_prim_loader` is itself an Erlang process
with a message-passing protocol. DREAM has a BIF shim for
`erl_prim_loader:read_file/1` (legacy path), but the OTP boot path talks to
the running process. To go the OTP route, DREAM's `BootExecutor` needs to
start the loader process (or the `BootExecutor` pre-seeds modules so
`erl_prim_loader:get_modules` is never called).

| BIF/Function | Status | Priority |
|---|---|---|
| `erl_prim_loader:start/0` (process spawn) | MISSING -- need BootExecutor pre-seed or process start | P0 |
| `erl_prim_loader:set_path/1` (gen_server call) | MISSING | P0 |
| `erl_prim_loader:get_file/1` (gen_server call) | MISSING | P0 |
| `erl_prim_loader:get_modules/2` (gen_server call) | MISSING | P0 |
| `erl_prim_loader:read_file_info/1` (gen_server call) | MISSING | P1 |

---

### 4. `io_lib_format` (-> `erly-io-lib`)

**Coverage:** The `io_lib_format` module (a stdlib module, not preloaded)
implements the `~p`, `~w`, `~s`, `~i`, `~f`, `~e`, `~g` control sequences
used by `io:format/2,3` and `logger`.

**Why on the list:** DREAM's `io:format` BIF now delegates to `erly-io-lib`
(landed in Phase 1A). `io_lib_format` is part of the stdlib primLoad batch
-- it will be loaded as a `.beam` and its body will call back into `io_lib`
family functions. As long as DREAM's `erly-io-lib`-backed BIF handles the
common control sequences, the `.beam` implementation can remain as-loaded.

**Status:** HAVE (Phase 1A). `io:format/1,2,3` and `io:fwrite/1,2,3` route
through `erly-io-lib`. The stdlib `.beam` is loaded and dispatches through
the real module body when loaded. No gap.

---

### 5. `monitor/3` alias

**Coverage:** `erlang:monitor/3` with the `{alias, demonitor}` option.

**Why on the list:** OTP 25+ `gen_server:call/3` uses `erlang:monitor/3`
with `{alias, demonitor}` to create a monitor reference that can be aliased
and cancelled. This is on the hot path for every synchronous gen_server call.

**Status:** HAVE-PARTIAL. `dreamvm-bif-erlang/src/process.rs` implements
`monitor/3` and parses the `{alias, demonitor}` option, but the alias
resolution path (`erlang:send` to an alias ref) is not yet wired. The
`{alias, demonitor}` option is parsed and stored, but the alias messaging
semantics (`erlang:alias/1` + reply-to-alias delivery) are absent.

| BIF | Status | Priority |
|---|---|---|
| `erlang:monitor/3` | HAVE-PARTIAL (option parsed, alias send missing) | P1 |
| `erlang:alias/1` | MISSING | P1 |

---

### 6. `send/3` noconnect

**Coverage:** `erlang:send/3` with the `[noconnect]` option.

**Why on the list:** `gen_server:do_call/4` uses `erlang:send(Dest, Msg, [noconnect])`.
Without noconnect support, any cross-node gen_server call that is meant to
be a local no-op would fail.

**Status:** HAVE. `dreamvm-bif-erlang/src/process.rs` implements `send/3`
and parses the `noconnect` option (no-op at v0.5 since there is no
distribution). Returns `ok`.

---

### 7. `cancel_timer/2` options

**Coverage:** `erlang:cancel_timer/2` with the `[{async, true}]` or
`[{info, false}]` options.

**Why on the list:** `gen_server:handle_info` and `proc_lib` use the option
form to cancel timers without receiving a `{cancel_timer, TRef, Result}`
message.

**Status:** HAVE. `dreamvm-bif-erlang/src/process.rs` implements both
`cancel_timer/1` and `cancel_timer/2`. The options form is accepted and
parsed; `{async, true}` suppresses the message reply correctly.

---

### 8. ETS completeness

**Coverage:** The ETS BIF surface used by kernel/stdlib boot.

**Why on the list:** `application_controller`, `code_server`, `inet_db`, and
`logger_config` all use ETS. The v0.4 ETS implementation covers the core ops
but may be missing some used during boot.

| BIF | Status | Priority |
|---|---|---|
| `ets:new/2` | HAVE |  |
| `ets:insert/2` | HAVE |  |
| `ets:lookup/2` | HAVE |  |
| `ets:delete/1,2` | HAVE |  |
| `ets:delete_object/2` | HAVE |  |
| `ets:member/2` | HAVE |  |
| `ets:first/1`, `next/2`, `last/1`, `prev/2` | HAVE |  |
| `ets:info/1,2` | HAVE |  |
| `ets:tab2list/1` | HAVE |  |
| `ets:select/1,2,3` | HAVE |  |
| `ets:select_delete/2` | HAVE |  |
| `ets:match_delete/2` | HAVE |  |
| `ets:match_object/2` | HAVE |  |
| `ets:match/2` | HAVE |  |
| `ets:lookup_element/3,4` | HAVE |  |
| `ets:give_away/3` | HAVE |  |
| `ets:update_element/3` | HAVE |  |
| `ets:update_counter/3` | HAVE |  |
| `ets:foldl/3`, `foldr/3` | HAVE (HO BIFs) |  |
| `ets:all/0` | MISSING -- returns list of all table ids; used by `code_server` | P1 |
| `ets:whereis/1` | MISSING -- lookup table by registered name; used by `ets:all`-adjacent code | P2 |
| `ets:rename/2` | MISSING -- used by some kernel internals | P2 |
| `ets:safe_fixtable/2` | MISSING -- called by `erlang.erl` internals | P2 |
| `ets:insert_new/2` | MISSING -- atomic insert-if-absent; used by `code_server`, `global` | P1 |

---

### 9. Code-loading pipeline

**Coverage:** `code:*` BIFs used during boot, plus the native BIFs that back
them (`erlang:prepare_loading/2`, `erlang:finish_loading/1`, etc.).

**Why on the list:** `init:load_modules` calls `erl_prim_loader:get_modules/2`
which calls the `prepare_loading_fun()` (which uses `erlang:prepare_loading/2`
and `erlang:has_prepared_code_on_load/1`), then `erlang:finish_loading/1`.
DREAM's code server handles `code:ensure_loaded/1` natively, but the native
BEAM BIFs that do the actual binary-to-module compilation are not present.

DREAM's `BootExecutor` takes the `ensure_module_loaded` route (calling the
code server directly rather than going through `erl_prim_loader`), which
bypasses this path. If the full OTP `init.erl` boot is used, these BIFs are
needed.

| BIF | Status | Priority |
|---|---|---|
| `erlang:prepare_loading/2` | MISSING | P0 (if OTP init path used) |
| `erlang:has_prepared_code_on_load/1` | MISSING | P0 |
| `erlang:finish_loading/1` | MISSING | P0 |
| `erlang:module_loaded/1` | MISSING | P0 |
| `erlang:load_module/2` | MISSING | P1 |
| `erlang:purge_module/1` | MISSING | P1 |
| `erlang:delete_module/1` | MISSING | P1 |
| `erlang:finish_after_on_load/2` | MISSING | P0 |
| `code:all_loaded/0` | MISSING -- used by `erlang.erl` and code server | P1 |

---

### 10. `processes_iterator`

**Coverage:** `erlang:processes_iterator/0` and `erlang:processes_next/1`.

**Why on the list:** `init` uses these in shutdown (`kill_all_pids`); so does
`erts_code_purger` during module purging and `erts_literal_area_collector`.

**Status:** MISSING. Neither BIF is in DREAM's BIF table. The shutdown path
is only exercised at VM stop, so this is P2 for Phoenix boot and P3 for
general correctness.

| BIF | Status | Priority |
|---|---|---|
| `erlang:processes_iterator/0` | MISSING | P2 (shutdown path only) |
| `erlang:processes_next/1` | MISSING | P2 |

---

## Prioritized Gap-Fill List

The ordering is: P0 = blocks OTP boot before first module primLoads; P1 =
blocks `application:start(kernel)` or a kernel process start; P2 = blocks
`application:start(stdlib)` or Phoenix start; P3 = nice-to-have /
correctness.

1. `erlang:module_loaded/1` -- [P0] -- init primLoad check; every module batch calls this
2. `erlang:finish_loading/1` -- [P0] -- commits prepared code; called after every primLoad batch
3. `erlang:prepare_loading/2` -- [P0] -- compiles binary to prepared code object
4. `erlang:has_prepared_code_on_load/1` -- [P0] -- determines on_load hook; used in prepare_loading_fun
5. `erlang:finish_after_on_load/2` -- [P0] -- called by init after on_load hook body runs
6. `erlang:system_info/1` -- [P0] -- needed by `has_small_memory` check + otp_release banner
7. `erlang:display/1` -- [P0] -- crash/debug output; init aborts without it on errors
8. `erlang:nif_error/1` -- [P0] -- stub sentinel; many preloaded modules call it on load; needs to raise `undef` exception
9. `erl_prim_loader` process start -- [P0] -- BootExecutor must pre-seed modules so init never actually calls the loader process, OR the process must be startable
10. `erlang:group_leader/0,2` -- [P1] -- set/get group leader; required by kernel process startup
11. `erlang:hibernate/3` -- [P1] -- erts_code_purger and erts_literal_area_collector idle via hibernate
12. `erts_internal:purge_module/2` -- [P1] -- module code management; erts_code_purger
13. `erts_internal:request_system_task/4` -- [P1] -- async system task enqueue; erts_code_purger
14. `ets:all/0` -- [P1] -- code_server queries all ETS tables; used during module management
15. `ets:insert_new/2` -- [P1] -- atomic insert-if-absent; code_server and global use it
16. `erlang:garbage_collect/0,1` -- [P1] -- called by erl_prim_loader after large loads
17. `erlang:iolist_to_binary/1` -- [P1] -- used throughout kernel/stdlib; critical for string handling
18. `erlang:atom_to_list/1` -- [P1] -- used by erl_prim_loader path construction
19. `erlang:list_to_atom/1` -- [P1] -- used throughout init and kernel boot
20. `erlang:integer_to_list/1` -- [P1] -- used by init error reporting and module name construction

---

## Out-of-Scope Notes

**`crypto:*`** -- `dreamvm-bif-crypto` has full coverage (`hash`, `mac`,
`strong_rand_bytes`, streaming). No gap relative to the bootstrap path.

**`lists:*`** -- `dreamvm-bif-lists` covers the full standard surface
(reverse, append, sort, foldl/r, filter, etc.). No gap.

**`maps:*`** -- `dreamvm-bif-maps` covers new, from_list, get, put, remove,
merge, update, fold, filter, etc. No gap for the boot path.

**`logger:*`** -- `dreamvm-logging` covers the full public `logger:*` surface
plus `error_logger:*`. No gap.

**`io:format/fwrite`** -- covered via `erly-io-lib` since Phase 1A.

**Port BIFs** (`erlang:open_port/2`, `port_command/2,3`, `port_close/1`,
`port_control/3`) -- Not on the P0/P1 boot critical path. `prim_inet`
needs them, reached in Phase 3 (kernel inet supervisor). Deferred to Phase
3 empirical loop.

**`unicode:characters_to_binary/2` and `characters_to_list/2`** -- Used by
`prim_inet` and OTP string handling. These are native C BIFs in OTP; DREAM
will need Rust stubs. Deferred to Phase 3 since `prim_inet` is not on the
P0 boot path.

**`erlang:load_nif/2`** -- Used by `prim_file`, `prim_socket`, `zlib`,
`prim_buffer`. DREAM replaces those modules' native surfaces with Rust BIFs
rather than loading NIFs. `erlang:load_nif/2` itself can be stubbed to
return `{error, not_supported}` and the on_load hooks of the replaced modules
can be no-oped, deferring real NIF support to post-v0.5.

**`erts_internal:*` distribution BIFs** (`new_connection`, `get_dflags`,
`dist_ctrl_put_data`, etc.) -- Distribution is already working at the
cluster level via DREAM's native distribution. These are not touched by
the boot path; they are deferred.

**`erlang:trace/3`, `trace_pattern/3`, `trace_info/2`** -- Trace
infrastructure. Not on the boot path; deferred entirely.
