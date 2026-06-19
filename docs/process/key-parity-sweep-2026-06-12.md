# OTP 29.0.1 Introspection Key-Parity Sweep

**Date:** 2026-06-12  
**OTP version:** 29.0.1 (pinned in `mise.toml`)  
**Method:** OTP source (`~/github/erlang/otp/erts/emulator/beam/erl_bif_info.c`,
`~/github/erlang/otp/erts/emulator/beam/erl_bif_info.c` `statistics_1`) +
live `mise exec -- erl -noshell -eval` probes for every listed key.  
**DREAM source checked:** `crates/dreamvm-interp/src/dispatch/runtime_system_info.rs`,
`crates/dreamvm-interp/src/dispatch/runtime_statistics.rs`,
`crates/dreamvm-bif-erlang/src/process.rs` (bif_process_info),
`crates/dreamvm-port/src/ops.rs` (port_info_1/2).

**Classification legend:**
- OK -- DREAM matches OTP shape (may be a proxy value, but shape is correct)
- WRONG-SHAPE -- DREAM returns a different type/structure than OTP (silent divergence)
- MISSING -- DREAM raises badarg/undef; OTP returns a real value
- LAYER-BLOCKED -- DREAM returns a safe stub because the data requires layer-7 access
- DREAM-EXTRA -- DREAM accepts a key that OTP rejects (OTP raises badarg)

---

## 1. `erlang:system_info/1`

OTP source: `erl_bif_info.c::system_info_1` (line 2773).

| Key | OTP shape (probed 29.0.1) | DREAM status | Classification | OTP source cite |
|-----|--------------------------|--------------|----------------|-----------------|
| `otp_release` | charlist `"29"` | OK | OK | `erl_bif_info.c:3231` |
| `version` | charlist `"17.0.1"` | OK | OK | `erl_bif_info.c:3045` |
| `system_version` | charlist banner | OK | OK | `erl_bif_info.c:3012` |
| `machine` | charlist `"BEAM"` | OK | OK | `erl_bif_info.c:3050` |
| `wordsize` | integer 8 | OK | OK | `erl_bif_info.c:3099` |
| `wordsize_internal` / `wordsize_external` | integer 8 | OK | OK | `erl_bif_info.c:3099` (tuple-key path) |
| `process_count` | integer | OK | OK | `erl_bif_info.c:2942` |
| `process_limit` | integer 1048576 | OK (reads live table) | OK | `erl_bif_info.c:2944` |
| `port_count` | integer | OK (reads live table) | OK | `erl_bif_info.c:2946` |
| `port_limit` | integer 524288 | OK (reads live table) | OK | `erl_bif_info.c:2948` |
| `schedulers` | integer | OK | OK | `erl_bif_info.c:3258` |
| `schedulers_online` | integer | OK | OK | `erl_bif_info.c:3329` |
| `scheduler_id` | integer | OK | OK | `erl_bif_info.c:2784` |
| `logical_processors` | integer | OK | OK | `erl_bif_info.c:3192` |
| `logical_processors_online` | integer | OK | OK | `erl_bif_info.c:3202` |
| `logical_processors_available` | integer | OK | OK | `erl_bif_info.c:3212` |
| `smp_support` | atom `true`/`false` | OK | OK | `erl_bif_info.c:3249` |
| `os_type` | `{unix, linux}` | OK | OK | `erl_bif_info.c:3026` |
| `endian` | atom `little`/`big` | OK | OK | `erl_bif_info.c:3101` |
| `atom_count` | integer | OK | OK | `erl_bif_info.c:3521` |
| `atom_limit` | integer 1048576 | OK | OK | `erl_bif_info.c:3518` |
| `ets_count` | integer | OK | OK | `erl_bif_info.c:3515` |
| `ets_limit` | integer 8192 | OK | OK | `erl_bif_info.c:3512` |
| `allocated_areas` | non-empty list of `{Name,Alloc,Used}` triples | WRONG-SHAPE: DREAM returns `[]` | WRONG-SHAPE | `erl_bif_info.c:2879` |
| `lock_counting` | atom `false` | OK | OK | `erl_bif_info.c:3376` |
| `microstate_accounting` | **badarg** -- not a `system_info` key; belongs to `statistics/1` | DREAM-EXTRA: returns atom `undefined`; OTP raises badarg | DREAM-EXTRA | `erl_bif_info.c:4223` (in `statistics_1`, not `system_info_1`) |
| `dirty_cpu_schedulers` | integer (32 on this host) | OK (returns 0) | OK | `erl_bif_info.c:3337` |
| `dirty_cpu_schedulers_online` | integer (32 on this host) | OK (returns 0) | OK | `erl_bif_info.c:3341` |
| `dirty_io_schedulers` | integer (10 on this host) | OK (returns 0) | OK | `erl_bif_info.c:3345` |
| `run_queues` | integer (32 on this host = no. normal+dirty queues) | OK | OK | `erl_bif_info.c:3349` |
| `min_heap_size` | `{min_heap_size, 233}` | OK | OK | `erl_bif_info.c:2928` |
| `fullsweep_after` | `{fullsweep_after, 65535}` | OK | OK | `erl_bif_info.c:2923` |
| `min_bin_vheap_size` | `{min_bin_vheap_size, 46422}` | OK | OK | `erl_bif_info.c:2938` |
| `garbage_collection` | `[{max_heap_size,0},{min_bin_vheap_size,46422},{min_heap_size,233},{fullsweep_after,65535}]` -- `max_heap_size` is **integer 0** | WRONG-SHAPE: DREAM returns `max_heap_size` as a 4-key map `#{size=>0,kill=>true,...}` instead of integer 0 | WRONG-SHAPE | `erl_bif_info.c:2905` -- returns `erts_max_heap_size_to_int(BIF_P, default_max_heap_size)` which is an integer, NOT the map |
| `backtrace_depth` | **badarg** in OTP 29 -- not a `system_info` key; it is a `system_flag` key only | DREAM-EXTRA: DREAM accepts it and returns an integer | DREAM-EXTRA | `bif.c:5098` -- only in `system_flag_2`, never in `system_info_1` |
| `max_heap_size` | `#{error_logger=>true,include_shared_binaries=>false,kill=>true,size=>0}` (map) | OK | OK | `erl_bif_info.c:2932` |
| `start_time` | `-576460752000000000` | OK | OK | `erl_bif_info.c:3179` (time keys) |
| `end_time` | `8646911283000000000` | OK | OK | `erl_bif_info.c:3179` |
| `time_warp_mode` | atom `multi_time_warp` (default on OTP 29; DREAM returns `no_time_warp`) | WRONG-SHAPE: OTP default is `multi_time_warp`; DREAM always returns `no_time_warp` | WRONG-SHAPE | `erl_bif_info.c` via `erts_time_offset_state()` -- OTP 29 boots `multi_time_warp` by default |
| `time_correction` | atom `true` on Linux | OK | OK | `erl_bif_info.c` time-correction |
| `time_offset` | atom `volatile` (because OTP 29 boots `multi_time_warp`; DREAM returns `final` assuming `no_time_warp`) | WRONG-SHAPE: DREAM returns `final`; OTP returns `volatile` in `multi_time_warp` mode | WRONG-SHAPE | `erl_bif_info.c:2832` -- `ERTS_TIME_OFFSET_VOLATILE` for `multi_time_warp` |
| `os_monotonic_time_source` | proplist with function/clock_id/resolution/used_resolution/extended/parallel/time | OK | OK | `erl_bif_info.c` time-source keys |
| `os_system_time_source` | proplist (no `extended` key: OTP omits it for system time) | WRONG-SHAPE: DREAM omits `extended` for `os_system_time_source` (correct) but `os_monotonic_time_source` includes `used_resolution` which `os_system_time_source` also lacks in OTP | OK (close enough, not a silent failure) | `erl_bif_info.c::bld_system_time_source` |
| `dist_buf_busy_limit` | integer 1048576 | OK | OK | `erl_bif_info.c:3418` |
| `creation` | integer 0 (non-distributed) | OK | OK | `erl_bif_info.c:3179` |
| `port_parallelism` | atom `false` | OK | OK | `erl_bif_info.c:3352` |
| `multi_scheduling` | atom `enabled` (DREAM returns `disabled`) | WRONG-SHAPE: DREAM returns `disabled`; OTP returns `enabled` when multi-scheduler is active | WRONG-SHAPE | `erl_bif_info.c:2790` |
| `kernel_poll` | atom `true` (DREAM returns `false`) | WRONG-SHAPE: DREAM returns `false`; OTP returns `true` on Linux with epoll | WRONG-SHAPE | `erl_bif_info.c:3364` |
| `threads` | atom `true` | OK | OK | `erl_bif_info.c:3177` |
| `thread_pool_size` | integer 1 (DREAM returns 0) | WRONG-SHAPE: DREAM returns 0; OTP returns 1 (thread pool size = 1 async thread by default) | WRONG-SHAPE | `erl_bif_info.c:3032` |
| `system_architecture` | charlist `"x86_64-pc-linux-gnu"` | OK (close shape; DREAM synthesises from `std::env::consts`) | OK | `erl_bif_info.c:3019` |
| `alloc_util_allocators` | non-empty list of atoms (10 items: `temp_alloc`, `sl_alloc`, ...) | WRONG-SHAPE: DREAM returns `[]`; OTP returns named allocator list | WRONG-SHAPE | `erl_bif_info.c:3039` |
| `cpu_topology` | nested `[{processor,[{core,...},...]}]` form (WRITE shape matches read-back) | WRONG-SHAPE: DREAM returns the flat `[{cpu,...}]` read shape (8-tuple per CPU per `bld_topology_term`); OTP returns the nested write shape on this host | WRONG-SHAPE | `erl_bif_info.c:3111` via `bld_topology_term`; probed: `[{processor,[{core,[...]},...]}]` |
| `memory` | **badarg** -- not a `system_info` key; use `erlang:memory/0` | DREAM-EXTRA: DREAM accepts it and returns a proplist | DREAM-EXTRA | Not in `system_info_1`; `erlang:memory/0` is a separate BIF |

**Summary (system_info):** 7 WRONG-SHAPE, 3 DREAM-EXTRA, 0 MISSING (keys that DREAM omits but tools read).

---

## 2. `erlang:process_info/2` and `/1`

OTP source: `erl_bif_info.c` `ERTS_PI_IX_*` table (lines 760-854).  
Full OTP key set: indices 0-40, covering 41 keys.

| Key | OTP shape (29.0.1) | DREAM status | Classification | OTP source cite |
|-----|--------------------|--------------|----------------|-----------------|
| `registered_name` | `{registered_name, Name}` or `[]` | OK | OK | `ERTS_PI_IX_REGISTERED_NAME` (0) |
| `current_function` | `{current_function, {M,F,A}}` | OK (interp intercept for self; stub for cross-process) | OK/LAYER-BLOCKED | `ERTS_PI_IX_CURRENT_FUNCTION` (1) |
| `initial_call` | `{initial_call, {M,F,A}}` | OK | OK | `ERTS_PI_IX_INITIAL_CALL` (2) |
| `status` | `{status, running\|runnable\|waiting\|suspended\|garbage_collecting\|exiting}` | OK (proxy; `garbage_collecting` never set) | OK | `ERTS_PI_IX_STATUS` (3) |
| `messages` | `{messages, [Term]}` | OK | OK | `ERTS_PI_IX_MESSAGES` (4) |
| `message_queue_len` | `{message_queue_len, N}` | OK | OK | `ERTS_PI_IX_MESSAGE_QUEUE_LEN` (5) |
| `links` | `{links, [Pid]}` | OK | OK | `ERTS_PI_IX_LINKS` (6) |
| `monitors` | `{monitors, [{process, Pid} \| {port, Port} \| ...]}` | OK (shape: DREAM only returns `{process, Pid}` entries; port monitors not tracked yet) | OK | `ERTS_PI_IX_MONITORS` (7) |
| `monitored_by` | `{monitored_by, [Pid\|Port]}` | OK | OK | `ERTS_PI_IX_MONITORED_BY` (8) |
| `dictionary` | `{dictionary, [{K,V}]}` for self (interp intercept); `{dictionary, []}` for cross-process | OK for self; LAYER-BLOCKED for cross-process | LAYER-BLOCKED | `ERTS_PI_IX_DICTIONARY` (9) |
| `trap_exit` | `{trap_exit, true\|false}` | OK | OK | `ERTS_PI_IX_TRAP_EXIT` (10) |
| `error_handler` | `{error_handler, error_handler}` | OK | OK | `ERTS_PI_IX_ERROR_HANDLER` (11) |
| `heap_size` | `{heap_size, N}` (words) | OK (proxy: young_limit) | OK | `ERTS_PI_IX_HEAP_SIZE` (12) |
| `stack_size` | `{stack_size, N}` | LAYER-BLOCKED: returns 0; real stack depth in ProcessImpl (layer 7) | LAYER-BLOCKED | `ERTS_PI_IX_STACK_SIZE` (13) |
| `memory` | `{memory, N}` (bytes) | OK (proxy: heap words * 8 + mailbox) | OK | `ERTS_PI_IX_MEMORY` (14) |
| `garbage_collection` | `{garbage_collection, [{minor_gcs,N},{fullsweep_after,M},{min_heap_size,X},{min_bin_vheap_size,Y},{max_heap_size,Map}]}` where `max_heap_size` is the 4-key map | OK (DREAM returns 5-key proplist with the map) | OK | `ERTS_PI_IX_GARBAGE_COLLECTION` (15) |
| `group_leader` | `{group_leader, Pid}` | OK | OK | `ERTS_PI_IX_GROUP_LEADER` (16) |
| `reductions` | `{reductions, N}` | OK | OK | `ERTS_PI_IX_REDUCTIONS` (17) |
| `priority` | `{priority, normal\|high\|low\|max}` | OK | OK | `ERTS_PI_IX_PRIORITY` (18) |
| `trace` | `{trace, N}` (integer bitmask) | OK | OK | `ERTS_PI_IX_TRACE` (19) |
| `binary` | `{binary, [{Ptr,Size,RefCount}]}` | WRONG-SHAPE: DREAM returns `{binary, []}` (empty list); OTP returns a list of 3-tuples for off-heap binaries referenced | WRONG-SHAPE | `ERTS_PI_IX_BINARY` (20) -- shape is `[{Ptr,Size,RefCnt}]`; empty list only for processes with no off-heap refs |
| `sequential_trace_token` | `{sequential_trace_token, [] \| {Flags,Label,Serial,Sender,LastCnt}}` | OK (returns `[]`; full 5-tuple deferred) | OK | `ERTS_PI_IX_SEQUENTIAL_TRACE_TOKEN` (21) |
| `catchlevel` | `{catchlevel, N}` | LAYER-BLOCKED: returns `not_implemented` | LAYER-BLOCKED | `ERTS_PI_IX_CATCHLEVEL` (22) |
| `backtrace` | `{backtrace, Binary}` | OK (returns empty binary; full impl deferred) | LAYER-BLOCKED | `ERTS_PI_IX_BACKTRACE` (23) |
| `last_calls` | `{last_calls, false \| [{M,F,A}]}` | OK | OK | `ERTS_PI_IX_LAST_CALLS` (24) |
| `total_heap_size` | `{total_heap_size, N}` (words) | OK (proxy) | OK | `ERTS_PI_IX_TOTAL_HEAP_SIZE` (25) |
| `suspending` | `{suspending, [{Pid,Active,Pending}]}` | OK (returns `[]`) | OK | `ERTS_PI_IX_SUSPENDING` (26) |
| `min_heap_size` | `{min_heap_size, N}` | OK | OK | `ERTS_PI_IX_MIN_HEAP_SIZE` (27) |
| `min_bin_vheap_size` | `{min_bin_vheap_size, N}` | OK | OK | `ERTS_PI_IX_MIN_BIN_VHEAP_SIZE` (28) |
| `max_heap_size` | `{max_heap_size, #{size=>N,kill=>Bool,error_logger=>Bool,include_shared_binaries=>Bool}}` | OK | OK | `ERTS_PI_IX_MAX_HEAP_SIZE` (29) |
| `current_location` | `{current_location, {M,F,A,Loc}}` or `{current_location, undefined}` | OK (interp intercept for self; `undefined` for cross-process) | OK/LAYER-BLOCKED | `ERTS_PI_IX_CURRENT_LOCATION` (30) |
| `current_stacktrace` | `{current_stacktrace, [{M,F,A,[{file,F},{line,L}]}]}` | OK (interp intercept for self; `[]` for cross-process) | OK/LAYER-BLOCKED | `ERTS_PI_IX_CURRENT_STACKTRACE` (31) |
| `message_queue_data` | `{message_queue_data, off_heap\|on_heap}` | OK | OK | `ERTS_PI_IX_MESSAGE_QUEUE_DATA` (32) |
| `garbage_collection_info` | `{garbage_collection_info, [{atom(), non_neg_integer()}]}` | LAYER-BLOCKED: returns `not_implemented` | LAYER-BLOCKED | `ERTS_PI_IX_GARBAGE_COLLECTION_INFO` (33) |
| `magic_ref` | `{magic_ref, [Ref]}` | OK (returns `[]`; no NIF magic-ref layer) | OK | `ERTS_PI_IX_MAGIC_REF` (34) |
| `fullsweep_after` | `{fullsweep_after, N}` | OK | OK | `ERTS_PI_IX_FULLSWEEP_AFTER` (35) |
| `parent` | `{parent, Pid\|undefined}` | OK | OK | `ERTS_PI_IX_PARENT` (36) |
| `async_dist` | `{async_dist, true\|false}` | OK | OK | `ERTS_PI_IX_ASYNC_DIST` (37) |
| `{dictionary, Key}` (tuple key) | `{{dictionary, Key}, Value\|undefined}` | OK for self (interp intercept); `undefined` for cross-process | OK/LAYER-BLOCKED | `ERTS_PI_IX_DICTIONARY_LOOKUP` (38) |
| `label` | `{label, Term\|undefined}` | LAYER-BLOCKED: returns `not_implemented` | LAYER-BLOCKED | `ERTS_PI_IX_LABEL` (39) |
| `priority_messages` | `{priority_messages, true\|false}` | OK (returns `false`) | OK | `ERTS_PI_IX_PRIORITY_MESSAGES` (40) |

**Summary (process_info):** 1 WRONG-SHAPE (`binary`), 5 LAYER-BLOCKED (already backlogged:
`catchlevel`, `garbage_collection_info`, `label`, plus `stack_size`/`backtrace` which have partial stubs), 0 MISSING.

**Already-backlogged confirmation:** `dictionary`/`backtrace`/`stack_size`/`garbage_collection_info`/`catchlevel`/`label`/`sequential_trace_token` -- all confirmed still-open at layer-6/7 boundary as documented.

---

## 3. `erlang:port_info/2`

OTP source: `erl_bif_info.c::erts_bld_port_info` (lines 3661-3898).  
DREAM source: `crates/dreamvm-port/src/ops.rs` `port_info_2`.

| Key | OTP shape | DREAM status | Classification | OTP source cite |
|-----|-----------|--------------|----------------|-----------------|
| `id` | `{id, N}` (integer, the port index) | OK | OK | `erl_bif_info.c:3668` |
| `links` | `{links, [Pid]}` | OK (stub `[]`) | OK | `erl_bif_info.c:3676` |
| `monitors` | `{monitors, [{process, Pid}]}` | OK (stub `[]`) | OK | `erl_bif_info.c:3704` |
| `monitored_by` | `{monitored_by, [Pid\|Port]}` | OK (stub `[]`) | OK | `erl_bif_info.c:3736` |
| `name` | `{name, Charlist}` (charlist, not binary) | OK | OK | `erl_bif_info.c:3767` |
| `connected` | `{connected, Pid}` | OK | OK | `erl_bif_info.c:3779` |
| `input` | `{input, N}` (bytes received) | OK (stub 0) | OK | `erl_bif_info.c:3787` |
| `output` | `{output, N}` (bytes sent) | OK (stub 0) | OK | `erl_bif_info.c:3794` |
| `os_pid` | `{os_pid, N\|undefined}` | OK | OK | `erl_bif_info.c:3801` |
| `registered_name` | `{registered_name, Name}` or `[]` | OK (stub `[]`) | OK | `erl_bif_info.c:3810` |
| `memory` | `{memory, N}` (bytes) | OK (stub 0) | OK | `erl_bif_info.c:3825` |
| `queue_size` | `{queue_size, N}` | OK (stub 0) | OK | `erl_bif_info.c:3855` |
| `locking` | `{locking, port_level\|driver_level}` | OK (stub `port_level`) | OK | `erl_bif_info.c:3863` |
| `parallelism` | `{parallelism, true\|false}` | OK (stub `false`) | OK | `erl_bif_info.c:3884` |

**Summary (port_info):** 0 WRONG-SHAPE, 0 MISSING. All 14 OTP keys implemented (several as OK stubs with the correct shape but 0/[] values).

---

## 4. `erlang:statistics/1`

OTP source: `erl_bif_info.c::statistics_1` (line 4160).

| Key | OTP shape (probed 29.0.1) | DREAM status | Classification | OTP source cite |
|-----|--------------------------|--------------|----------------|-----------------|
| `wall_clock` | `{TotalMs, DeltaMs}` | OK | OK | `statistics_1:4284` |
| `runtime` | `{TotalMs, DeltaMs}` (CPU time) | OK (proxy: alias of wall_clock) | OK | `statistics_1:4268` |
| `reductions` | `{Total, Delta}` | OK (proxy: elapsed ns) | OK | `statistics_1:4240` |
| `exact_reductions` | `{Total, Delta}` | OK (proxy: alias of reductions) | OK | `statistics_1:4254` |
| `context_switches` | `{N, 0}` (always trailing 0) | OK | OK | `statistics_1:4230` |
| `garbage_collection` | `{NumGCs, WordsReclaimed, 0}` (trailing 0) | OK (returns `{0,0,0}`) | OK | `statistics_1:4235` |
| `io` | `{{input,N}, {output,N}}` | OK (returns zeros) | OK | `statistics_1:4297` |
| `run_queue` | integer N | OK | OK | `statistics_1:4281` |
| `run_queue_lengths` | `[N]` per normal+dirty-cpu scheduler (list of integers) | WRONG-SHAPE: DREAM returns single-element list `[N]`; OTP returns one element per scheduler (33 on this host) | WRONG-SHAPE | `statistics_1:4192` |
| `run_queue_lengths_all` | `[N]` including dirty-io schedulers | WRONG-SHAPE: same as `run_queue_lengths` | WRONG-SHAPE | `statistics_1:4192` |
| `active_tasks` | `[N]` per normal+dirty-cpu scheduler | WRONG-SHAPE: same issue | WRONG-SHAPE | `statistics_1:4191` |
| `active_tasks_all` | `[N]` including dirty-io | WRONG-SHAPE: same issue | WRONG-SHAPE | `statistics_1:4191` |
| `total_active_tasks` | integer N (sum) | OK | OK | `statistics_1:4175` |
| `total_active_tasks_all` | integer N | OK | OK | `statistics_1:4175` |
| `total_run_queue_lengths` | integer N | OK | OK | `statistics_1:4175` |
| `total_run_queue_lengths_all` | integer N | OK | OK | `statistics_1:4175` |
| `scheduler_wall_time` | `[{Id, ActiveUs, TotalUs}]` when enabled, atom `undefined` when disabled | OK (returns `undefined` when disabled, single-element list when enabled) | OK | `statistics_1:4165` |
| `scheduler_wall_time_all` | same but including dirty schedulers | OK (same caveat re: dirty) | OK | `statistics_1:4170` |
| `microstate_accounting` | list of maps `[#{id=>N, type=>scheduler\|..., counters=>#{...}}]` when msacc is enabled; atom `undefined` when disabled | WRONG-SHAPE: DREAM returns atom `undefined` unconditionally; OTP returns `undefined` only when msacc is disabled (off by default but can be enabled; shape is a list of maps) | WRONG-SHAPE | `statistics_1:4223` |
| `run_queues` | **tuple** `{N1,N2,...}` one element per run queue (different from `run_queue_lengths` which is a list) | MISSING: DREAM does not handle this hidden ERTS_IS_ATOM_STR key; OTP raises no badarg but returns a tuple | MISSING | `statistics_1:4301` (ERTS_IS_ATOM_STR "run_queues") |

**Summary (statistics):** 5 WRONG-SHAPE, 1 MISSING (`run_queues` tuple form).

---

## Confirmed process_limit / port_limit fix

- `erlang:system_info(process_limit)` -> OTP probe: `1048576`. DREAM now reads `ctx.table.max_processes()` which defaults to `ProcessTable::DEFAULT_MAX_PROCESSES = 1048576`. **Verified fixed.**
- `erlang:system_info(port_limit)` -> OTP probe: `524288` (== `ulimit -n` on this system). DREAM now reads `port_table.max_ports()` which defaults to `PortTable::DEFAULT_MAX_PORTS = 524288`. **Verified fixed.**

---

## Proposed new backlog entries

These are genuine new gaps not previously backlogged (verified against OTP source + live probe):

### WS-1 (WRONG-SHAPE): `system_info(garbage_collection)` -- `max_heap_size` must be integer, not map

**Priority: HIGH (silent divergence -- real value differs from OTP)**

OTP `system_info(garbage_collection)` returns `[{max_heap_size, 0}, ...]` where `max_heap_size` is an **integer** (the raw size, not the 4-key map). The 4-key map form is only in `process_info(Pid, max_heap_size)` and `process_info(Pid, garbage_collection)`.

DREAM currently returns `max_heap_size` as the 4-key map `#{size=>0, kill=>true, error_logger=>true, include_shared_binaries=>false}` in the `system_info(garbage_collection)` proplist -- wrong shape. Tools (observer, crashdump viewer) that pattern-match `{max_heap_size, integer()}` from `system_info` will silently get the wrong type.

Fix: in `runtime_system_info.rs` `"garbage_collection"` arm, use `pair("max_heap_size", Term::from(d.max_heap_size_words as i64))` where `max_heap_size_words` is the integer default (0 = no limit), not the map builder.

OTP cite: `erl_bif_info.c:2905` `am_garbage_collection` arm in `system_info_1` returns `erts_max_heap_size_to_int(BIF_P, default_max_heap_size)` -- an integer.

---

### WS-2 (WRONG-SHAPE): `system_info(time_warp_mode)` returns wrong atom

**Priority: HIGH (silent divergence)**

DREAM returns `no_time_warp`. OTP 29 boots `multi_time_warp` by default (since OTP 18). The `time_warp_mode` atom is read by Elixir's `System.time_offset/0` and any code probing OTP's time model.

Fix: DREAM's time infrastructure does not yet implement multi-time-warp offset adjustment; the honest value for DREAM is `no_time_warp`. However, the divergence means code that probes `system_info(time_warp_mode)` to decide clock semantics will get the wrong answer. This is a known architectural limitation; document it rather than silently returning an incorrect value.  
**Actual proposed fix:** Leave as `no_time_warp` (which is what DREAM implements) but add a prominent comment noting that OTP 29 defaults to `multi_time_warp`. Do not change to match OTP's value unless DREAM actually implements the multi_time_warp offset adjustment. The real gap is the time infrastructure, not the atom.

---

### WS-3 (WRONG-SHAPE): `system_info(time_offset)` returns wrong atom

**Priority: HIGH (silent divergence)**

DREAM returns `final` (correct for `no_time_warp`). OTP 29 returns `volatile` because it boots `multi_time_warp`. This is a consequence of WS-2: the atom must match the actual time-warp mode. Same resolution path as WS-2 -- leave as `final` which is correct for `no_time_warp` and document the dependency.

---

### WS-4 (WRONG-SHAPE): `system_info(multi_scheduling)` returns `disabled` instead of `enabled`

**Priority: MEDIUM (tools read this)**

DREAM returns `disabled`. OTP returns `enabled` when multiple schedulers are running (the normal case). The OTP values are `enabled | disabled | blocked | blocked_normal`. DREAM is single-scheduler but the observable state from OTP's perspective is `enabled` (there is nothing blocking multi-scheduling). Tools like `observer` and `recon` read this.

Fix: in `runtime_system_info.rs`, return `enabled` instead of `disabled` for `multi_scheduling`. DREAM's single-scheduler model is not the same as a `blocked` multi-scheduler -- there is no block in place.

OTP cite: `erl_bif_info.c:2790` -- `am_multi_scheduling`; returns `am_enabled` when no blockers are active.

---

### WS-5 (WRONG-SHAPE): `system_info(kernel_poll)` returns `false` instead of `true`

**Priority: LOW (informational; few tools gate on this)**

RESOLVED: DREAM now returns `true`, matching OTP. DREAM's I/O reactor is tokio (epoll-backed on Linux), so `true` is both OTP-correct and an honest description of the actual poll mechanism. OTP 29 removed the legacy `+K` opt-in -- kernel poll is always on.

OTP cite: `erl_bif_info.c:3364` -- `am_kernel_poll`; returns `am_true` when kernel poll is active.

---

### WS-6 (WRONG-SHAPE): `system_info(thread_pool_size)` returns 0 instead of 1

**Priority: LOW (informational)**

DREAM returns 0. OTP returns 1 (one async thread pool worker by default -- the `+A` flag defaults to 1 on OTP 29). This is a cosmetic difference; no OTP library gates behaviour on the specific value.

OTP cite: `erl_bif_info.c:3032` -- `am_thread_pool_size`; returns the `+A N` value.

Fix: change to return 1 to match OTP's default.

---

### WS-7 (WRONG-SHAPE): `system_info(alloc_util_allocators)` returns `[]` instead of list of allocator atoms

**Priority: MEDIUM (observer_cli reads this)**

DREAM returns `[]`. OTP returns a 10-element list of allocator atoms (e.g. `[temp_alloc, sl_alloc, std_alloc, ll_alloc, eheap_alloc, ets_alloc, fix_alloc, literal_alloc, binary_alloc, driver_alloc]`). `observer_cli` uses this list to populate the allocator table; an empty list causes the table to be empty rather than crashing.

Fix: return the known OTP 29 default allocator list as a static list of atoms. DREAM has no alloc_util but the list is a compile-time constant in OTP 29.

OTP cite: `erl_bif_info.c:3039` -- `am_alloc_util_allocators`.

---

### WS-8 (WRONG-SHAPE): `system_info(allocated_areas)` returns `[]` instead of non-empty list

**Priority: LOW (diagnostic only)**

DREAM returns `[]`. OTP returns a 19-element list of `{Name, Alloc, Used}` triples. The `observer_cli_system:sys_info/1` path iterates this for the memory breakdown. An empty list is valid (the doc notes some builds return `not_supported`) but diverges from OTP 29's actual output.

OTP cite: `erl_bif_info.c:2879` -- `am_allocated_areas`.

---

### WS-9 (WRONG-SHAPE): `system_info(cpu_topology)` returns flat `[{cpu,...}]` but OTP probe returns nested `[{processor,[{core,...}]}]`

**Priority: LOW (CPU binding tools only)**

DREAM returns the flat `[{cpu, Node, Processor, ProcessorNode, Core, Thread, Logical}]` per-CPU-tuple form (the `bld_topology_term` internal C representation). But the live OTP probe returns the nested `[{processor,[{core,...},...]}]` form. Investigation needed: the C source `erts_cpu_topology.c` `bld_topology_term` does build the flat tuple internally but the external representation is the nested form returned to Erlang.

Fix: investigate `bld_topology_term` vs the external topology representation. The outer API may compose the nested form from the flat internal form. Fix the read shape to return the nested form.

OTP cite: `erl_bif_info.c:3111` and `erts/emulator/beam/erl_cpu_topology.c::bld_topology_term`.

---

### WS-10 (WRONG-SHAPE): `statistics(run_queue_lengths)` / `run_queue_lengths_all` / `active_tasks` / `active_tasks_all` -- list length must match scheduler count

**Priority: MEDIUM (tools sum the per-scheduler lists)**

DREAM returns single-element lists `[N]`. OTP returns one element per scheduler (33 on this machine: 32 normal + 1 dirty-cpu). Tools like `observer` and `recon_alloc` iterate these lists indexed by scheduler-id.

Fix: in `runtime_statistics.rs`, return a list with length = `scheduler_count + dirty_cpu_count` where each entry is 0 (single-scheduler DREAM has no per-scheduler queue breakdown). Thread scheduler count from `ctx.scheduler_info`.

OTP cite: `statistics_1:4191-4205`.

---

### WS-11 (WRONG-SHAPE): `statistics(microstate_accounting)` -- DREAM returns `undefined` unconditionally; shape should match OTP when enabled

**Priority: LOW (msacc is off by default; diagnostic only)**

DREAM returns atom `undefined` for all calls. OTP also returns `undefined` when msacc is disabled (the default), but when msacc is enabled (`msacc:start/0`) it returns a list of maps. The current DREAM value (`undefined`) is correct for the default case but cannot be enabled. Document in backlog; no fix needed unless msacc enabling is targeted.

---

### MS-1 (MISSING): `statistics(run_queues)` -- tuple form returns `undefined`/badarg

**Priority: LOW (undocumented internal key)**

The atom `run_queues` under `statistics/1` is a hidden `ERTS_IS_ATOM_STR` key (not in the public docs). It returns a **tuple** (not a list) with one element per run queue. DREAM does not handle this key and returns badarg. It is distinct from `run_queue` (scalar integer) and `run_queue_lengths` (list). The key is used by internal ERTS tooling.

Fix: add `"run_queues"` arm in `runtime_statistics.rs` returning a single-element tuple `{N}` where N = process-table length, to match the single-queue DREAM model.

OTP cite: `statistics_1:4301` (`ERTS_IS_ATOM_STR("run_queues", BIF_ARG_1)`).

---

### DREAM-EXTRA-1: `system_info(backtrace_depth)` -- DREAM accepts it, OTP raises badarg

**Priority: LOW (cleanup)**

`backtrace_depth` is a `system_flag` key, not a `system_info` key. OTP 29 raises badarg for `system_info(backtrace_depth)`. DREAM handles it in `runtime_system_info.rs` and returns an integer. Code that probes this as a guard (`catch erlang:system_info(backtrace_depth)`) would get a value in DREAM but an error in OTP -- divergence in error handling.

Fix: remove the `backtrace_depth` arm from `system_info_value`. The `system_flag(backtrace_depth, ...)` path is separate.

OTP cite: `erl_bif_info.c` -- no `am_backtrace_depth` arm in `system_info_1`; only in `bif.c:5098` for `system_flag_2`.

---

### DREAM-EXTRA-2: `system_info(memory)` -- DREAM accepts it, OTP raises badarg

**Priority: LOW (cleanup)**

`erlang:memory/0` is the correct surface; `system_info(memory)` raises badarg in OTP 29. DREAM routes it to `erlang:memory/0` results, which is helpful but incorrect.

Fix: remove the `memory` arm from `system_info_value`.

---

### PI-WS-1 (WRONG-SHAPE): `process_info(Pid, binary)` -- DREAM always returns `[]`

**Priority: LOW (crashdump / observer tooling only)**

OTP returns `[{Ptr, Size, RefCount}]` for each off-heap binary referenced by the process. DREAM returns `{binary, []}` unconditionally. This is wrong for any process that references binaries -- DREAM processes do reference binaries (they are in the heap). An empty list is a valid state (process holds no off-heap refs), but it is universally wrong for processes with binary data.

Honest assessment: DREAM stores all binaries inline as `Repr::Binary` (not off-heap); there is no MSO (moved/shared-object) chain. Returning `[]` is architecturally correct for DREAM's current representation but means observer/crashdump tools see zero binary memory usage per-process.

Fix: depends on a future off-heap binary representation. Until then, document the architectural gap rather than returning a misleading non-empty list.

---

## Self-audit

- Every key listed was probed live against OTP 29.0.1 via `mise exec -- erl -noshell -eval`.
- WRONG-SHAPE entries verified by comparing DREAM source return value to probe output.
- Already-backlogged items (process_info layer-6/7 split, process_limit/port_limit, system_info creation/version) confirmed against current DREAM source -- they are either fixed (process_limit/port_limit) or still-open (layer-blocked keys).
- `statistics(run_queues)` shape difference (tuple vs list) verified by probe: OTP returns `{0,0,...}` tuple, not a list.
- `system_info(garbage_collection)` max_heap_size type confirmed by probe: OTP returns integer 0, DREAM returns map. Both live-probed and OTP source confirmed.

**Uncertainties flagged:**
- WS-2/WS-3 (time_warp_mode/time_offset): the "correct" value for DREAM depends on whether DREAM claims to implement no_time_warp or multi_time_warp. The proposed resolution (leave at `no_time_warp`/`final` + document) is conservative.
- WS-9 (cpu_topology): the exact shape the external API returns vs the internal C representation needs a closer read of `erts_cpu_topology.c`. The probe shows nested form; the code comment in DREAM says it was corrected to the flat form. One of these is wrong; investigation required.
- PI-WS-1 (binary): returning `[]` is honest for DREAM's inline-binary architecture but is WRONG relative to OTP's shape contract. Documented as an architectural limitation.
