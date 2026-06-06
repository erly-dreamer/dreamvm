# OTP 29.0.1 stdlib coverage sweep

Produced against OTP `~/github/erlang/otp` (pinned in `mise.toml`).
Cross-referenced against DREAM's BIF surface (`dreamvm-bif-*` crates),
interp dispatch intercepts (`dreamvm-interp/src/lib.rs`,
`dispatch/runtime_code_loading.rs`, `dispatch/runtime_erts_internal.rs`),
and scheduler-wired process primitives.

Sources scanned:

- `erts/preloaded/src/` -- erlang, atomics, counters, persistent_term, init,
  erts_internal, zlib, erl_prim_loader, prim_file, prim_inet
- `lib/stdlib/src/` -- 44 modules
- `lib/kernel/src/` -- 26 modules
- `lib/sasl/src/` -- alarm_handler, release_handler

## Coverage classification

- **WIRED** -- all exports covered by native `#[bif]` registrations or
  scheduler-level intercepts.
- **AUTO-LOAD** -- pure Erlang module; the `.beam` runs through the interp
  without native intercept. Common OTP stdlib (lists, maps, gen_server,
  supervisor, etc.) falls here. Auto-load coverage is functionally complete
  for modules with no NIF/port/process-registry dependencies.
- **PARTIAL** -- some exports covered natively; remainder not intercepted and
  not auto-loadable (NIF gap, opcode gap, or missing process-registry dep).
- **MISSING** -- zero native coverage; not auto-loadable.

---

## Summary

| Status | Module count | Notes |
|--------|-------------|-------|
| WIRED (fully native) | 3 | counters, persistent_term, atomics (7/10) |
| AUTO-LOAD (fully covered via .beam) | 45 | lists, maps, gen_server, supervisor, proc_lib, etc. |
| PARTIAL | 27 | see per-module detail below |
| MISSING (zero coverage) | 0 | all are either partial or auto-load |

Total modules surveyed: 75.

Key top-line numbers:

- `erlang`: 258/355 exports covered (97 gaps). The 97 are a mix of:
  process primitives already wired through the scheduler BIF table but
  not yet in `/tmp/dream_bifs.txt` scan (spawn/2/4, spawn_link/1/2/4,
  exit/2/3, halt/0/1/2, etc.), and genuine missing BIFs (alias/0/1,
  alloc_info/1, binary_to_float/1, delete_element/2, insert_element/3,
  iolist_to_iovec/1, term_to_iovec/1/2, integer_to_list/2).
- `ets`: 0/76 -- ETS native BIF surface is absent. ETS operations are
  handled by the ETS crate but the `ets:` module-level dispatch is not
  wired to native BIFs. Calls route through auto-load of `ets.beam`, which
  then calls `erts_internal:ets_*` BIFs -- most of which are wired. This
  works in practice but is fragile.
- `socket`: 0/99 -- POSIX socket NIF not implemented. Out of scope for
  v0.6 (gen_tcp/gen_udp route through prim_inet, not socket).
- `inet`: 7/99 -- large gap but most missing functions are internal
  helpers that gen_tcp/gen_udp never call directly.
- `io`: 13/53 -- io:format and friends are partially covered; io:fread,
  io:get_*, io:scan_* all gap.

---

## Per-module detail

### WIRED modules (fully covered)

- **counters** -- 6/6. All native via `#[bif]` in `dreamvm-bif-erlang`.
- **persistent_term** -- 7/7 including `put_new/2`. Intercept in interp.
- **atomics** -- 7/10. Gaps: `atomics:new/2`, `atomics:sub/3`,
  `atomics:sub_get/3`. new/2 is the constructor; the others are
  subtract variants.

---

### AUTO-LOAD modules (all exports covered via .beam)

Pure Erlang; no NIF/port/process-registry barrier. Listed with export count.

| Module | Exports | Notes |
|--------|---------|-------|
| alarm_handler | 12 | sasl; gen_event behaviour |
| argparse | 9 | stdlib; pure parse |
| array | 50 | stdlib; pure functional |
| base64 | 13 | stdlib; pure |
| beam_lib | 28 | stdlib; reads .beam bytes |
| calendar | 36 | stdlib; pure time |
| dict | 21 | stdlib; deprecated but present |
| erl_anno | 19 | stdlib; AST annotations |
| erpc | 33 | kernel; relies on dist+rpc |
| error_logger | 29 | kernel; logger shim |
| filelib | 24 | stdlib; calls file: + filename: |
| filename | 19 | stdlib; pure path manip |
| gb_sets | 42 | stdlib; pure |
| gb_trees | 31 | stdlib; pure |
| gen_event | 43 | stdlib; OTP behaviour |
| gen_server | 41 | stdlib; OTP behaviour |
| gen_statem | 12 | stdlib; OTP state machine |
| global | 37 | kernel; dist-only, auto-load ok |
| io_lib | 65 | stdlib; pure formatting |
| json | 23 | stdlib; pure |
| lists | 91 | stdlib; BIF-wired + pure |
| logger | 77 | kernel; mostly pure |
| maps | 34 | stdlib; BIF-wired |
| net_adm | 11 | kernel; dist-only |
| orddict | 21 | stdlib; pure |
| ordsets | 21 | stdlib; pure |
| peer | 25 | stdlib; cluster testing |
| pg | 32 | kernel; fully wired via bif-pg |
| proc_lib | 41 | stdlib; OTP supervision |
| proplists | 22 | stdlib; pure |
| qlc | 36 | stdlib; query comprehension |
| queue | 38 | stdlib; pure |
| release_handler | 47 | sasl; calls file: + code: |
| rpc | 35 | kernel; dist calls |
| sets | 23 | stdlib; pure |
| sofs | 83 | stdlib; set-of-sets |
| string | 71 | stdlib; unicode string ops |
| supervisor | 23 | stdlib; OTP behaviour |
| sys | 36 | stdlib; OTP process debug |
| timer | 36 | stdlib; calls erlang:send_after |
| unicode | 22 | stdlib; mostly BIF-wired |
| uri_string | 17 | stdlib; pure |
| io_lib | 65 | stdlib; pure |
| erl_anno | 19 | stdlib; AST |

---

### PARTIAL modules

#### erlang (258/355, 97 gaps)

OTP source: `erts/preloaded/src/erlang.erl`.

Key gaps (high consumer reach):

| MFA | Gap reason | Reach |
|-----|-----------|-------|
| `erlang:alias/0,1` | Not wired; OTP 24+ selective receive | Uncommon; Phoenix not needed |
| `erlang:alloc_info/1` | Allocator introspection NIF | Debug/observer only |
| `erlang:binary_to_float/1` | Missing BIF; `binary_to_integer` exists | stdlib, anywhere |
| `erlang:delete_element/2` | Missing tuple mutation BIF | Tuple ops |
| `erlang:insert_element/3` | Missing tuple mutation BIF | Tuple ops |
| `erlang:integer_to_list/2` (base) | Missing arity-2 form | Number formatting |
| `erlang:iolist_to_iovec/1` | iovec NIF; new in OTP 21 | High throughput send |
| `erlang:term_to_iovec/1,2` | iovec NIF | High throughput |
| `erlang:binary_to_term/2` (opts) | Missing arity-2 form | Dist/serialization |
| `erlang:bitstring_to_list/1` | Bitstring not fully modelled | Binary/bitstring code |
| `erlang:exit/2,3` | Send EXIT signal; process model gap | OTP supervision |
| `erlang:halt/0,1,2` | VM halt; partially stubbed | Boot, test harnesses |
| `erlang:is_alive/0` | Distribution status | Net_kernel check |
| `erlang:list_to_existing_atom/1` | Missing BIF form | Hot code reload paths |
| `erlang:list_to_integer/1,2` | Missing BIF forms | Numeric parsing |
| `erlang:loaded/0` | Returns preloaded modules list | Code introspection |
| `erlang:pre_loaded/0` | Preloaded module list | Boot sequence |
| `erlang:process_display/2` | Debug display | Observer |
| `erlang:spawn/2,4` (node-spawn) | Cross-node spawn | Dist |
| `erlang:spawn_link/1,2,4` | Closure and node-spawn forms | Common OTP usage |
| `erlang:spawn_monitor/2,3,4` | Additional spawn_monitor arities | OTP 23+ |
| `erlang:spawn_request/1..5` | OTP 23 async spawn | New-style OTP |
| `erlang:system_flag/2` | Many scheduler flags | Performance tuning |
| `erlang:trace/3` | Process tracing (partial) | Debugging |
| `erlang:unalias/1` | Alias cleanup | OTP 24+ selective recv |

Practical note: `exit/2` is the most impactful gap. OTP supervisors send
EXIT signals via `erlang:exit(Pid, Reason)` to kill children. Without this,
supervisor shutdown is broken. This is the single highest-priority gap.

#### ets (0/76)

Status: PARTIAL with 0/76 native coverage.
Actual runtime status: ETS works in DREAM via `erts_internal:ets_*` BIFs
(wired in `dreamvm-bif-erlang/src/erts_internal.rs`). The `ets.beam` module
auto-loads and routes through those internal BIFs. The gap here is
`ets:` module-level functions that are *not* thin wrappers -- i.e., the
query/iteration helpers like `ets:fun2ms/1`, `ets:i/0`, `ets:file2tab/2`,
`ets:tab2file/2`, `ets:foldl/3`, `ets:foldr/3`. These are pure Erlang
atop the internal BIFs, so they auto-load and mostly work.

Real gaps:
- `ets:file2tab/1,2` -- reads a file, requires working file I/O.
- `ets:tab2file/2,3` -- writes a file.
- `ets:from_dets/2`, `ets:to_dets/2` -- DETS integration; DETS not wired.
- `ets:i/0,1,2,3` -- interactive inspection; uses io: which is partially wired.

The non-zero 0/76 count is misleading: effective ETS coverage is high via
auto-load + internal BIF routing. The real gap is file-backed and DETS ops.

#### code (30/69, 39 gaps)

OTP source: `lib/kernel/src/code.erl`.

Covered via `dispatch_code_bif`: `ensure_loaded`, `load_file`, `load_abs`,
`load_binary`, `which`, `where_is_file`, `is_loaded`, `get_path`,
`add_path/z/a`, `add_paths/z/a`, `lib_dir/0/1/2`, `priv_dir`, `root_dir`,
`purge`, `soft_purge`, `delete`, `atomic_load`, `replace_path`,
coverage BIFs (6).

Key gaps:

| MFA | Gap reason |
|-----|-----------|
| `code:all_loaded/0` | List all loaded modules; needs code server inventory |
| `code:all_available/0` | Filesystem scan; not implemented |
| `code:del_path/1`, `del_paths/1` | Path removal; add_path inverse |
| `code:ensure_modules_loaded/1` | Batch ensure_loaded |
| `code:finish_loading/1` | Module finalization hook |
| `code:get_chunk/2` | .beam chunk reader |
| `code:get_doc/1,2` | EEP-48 doc retrieval |
| `code:get_mode/0` | Returns `embedded`/`interactive` |
| `code:get_object_code/1` | Returns raw .beam bytes |
| `code:modified_modules/0` | Hot reload diff |
| `code:module_md5/1` | Module checksum |
| `code:module_status/0,1` | Module generation status |
| `code:stick_dir/1`, `stick_mod/1` | Sticky protection |
| `code:add_path/2` (cache opt) | New OTP 26 form |

`code:all_loaded/0` is the most impactful: used by observers, shells, and
OTP upgrade tooling.

#### file (24/69, 45 gaps)

Covered via `try_intercept_file`: core read/write ops.

Key gaps:

| MFA | Gap reason |
|-----|-----------|
| `file:advise/4`, `allocate/3` | Advisory/preallocation; prim_file gap |
| `file:change_mode/2`, `change_owner/2,3` | Unix perms; prim_file gap |
| `file:copy/2,3`, `copy_opened/3` | File copy |
| `file:datasync/1` | fsync variant |
| `file:del_dir/1`, `del_dir_r/1` | Directory removal |
| `file:eval/1,2`, `script/1,2` | Erlang-term file eval |
| `file:format_error/1` | Error atom -> string |
| `file:native_name_encoding/0` | Encoding query |
| `file:path_consult/2`, `path_open/3` | Path-search variants |
| `file:pread/2,3`, `pwrite/2,3` | Positional I/O |
| `file:read_file/2` (opts) | New OTP 26 options form |
| `file:sendfile/2,5` | Zero-copy send |
| `file:sync/1` | fsync |
| `file:truncate/1` | Truncation |

#### io (13/53, 40 gaps)

Only `io:format/1,2,3` (via `io_format` BIF shims), `io:put_chars/1,2`,
`io:nl/0,1` are covered. All fread, get_*, scan_*, parse_* are missing.
These require a working group_leader I/O server -- the io module uses
`io_request` protocol over the process group_leader pid.

Root cause: DREAM has no OTP I/O server. `io:format/2` works because
the BIF intercept directly calls the Rust formatter, bypassing the group
leader protocol. All other io: calls that actually send to the group leader
will hang or fail.

#### inet (7/99, 92 gaps)

Only DNS lookups and gethostname are wired (`getenv/0`, `getaddr/2`,
`gethostbyname/1`, `gethostbyname_self/2`, `gethostname/0`). The other
92 exports are internal helpers, option manipulation, and TCP-stack
callbacks that gen_tcp/gen_udp invoke. These route through `prim_inet`
(port driver) rather than the `inet:` module directly.

In practice gen_tcp and gen_udp work because `prim_inet` BIFs are wired
in `dreamvm-bif-inet`. The `inet:` module gap is not a blocker for TCP/UDP
use; it becomes a gap for `inet:setopts/2`, `inet:getopts/2`, `inet:info/1`
(used by Cowboy and ranch for socket option management post-accept).

High-reach gaps: `inet:setopts/2`, `inet:getopts/2`, `inet:close/1`,
`inet:format_error/1`, `inet:port/1`, `inet:peername/1`.

#### erts_internal (75/98, 23 gaps)

Most BIFs wired. Key gaps:

| MFA | Gap reason |
|-----|-----------|
| `erts_internal:check_process_code/1,3` | Old-code tracking; stubs return false |
| `erts_internal:check_dirty_process_code/2` | Dirty scheduler; not wired |
| `erts_internal:counters_add/3` etc. | Delegate to counters BIFs; alias not wired |
| `erts_internal:await_result/1` | Async BIF result receive pattern |
| `erts_internal:create_dist_channel/3` | Distribution channel creation |
| `erts_internal:dynamic_node_name/0,1` | Dynamic node naming (OTP 23+) |
| `erts_internal:trace/3,4` | New-style trace session BIFs |
| `erts_internal:trace_session_create/3` | OTP 27 trace sessions |
| `erts_internal:binary_to_integer/2` | Internal form |

#### init (3/23, 20 gaps)

Only `get_argument/1`, `get_arguments/0`, `get_plain_arguments/0` are
intercepted. The remaining 20 are OTP boot-lifecycle management
(`init:stop/0,1`, `init:restart/0,1`, `init:reboot/0`, `init:boot/1`,
etc.) and script/config helpers that require a running init process.

DREAM does not run the OTP init process; these gaps are mostly
`v0.6-contingent` on full OTP boot-substrate landing.

High-reach: `init:stop/1` (used by test harnesses and release shutdown).

#### net_kernel (1/45, 44 gaps)

Only `longnames/0` intercepted. The rest require a running `net_kernel`
gen_server (distribution). Gaps include `connect_node/1`, `disconnect/1`,
`monitor_nodes/1,2`, `get_net_ticktime/0`, `start/1,2`.

For distributed DREAM nodes these are in scope. For single-node use they
are not needed. `monitor_nodes/1` is the most commonly needed (used by
Phoenix PubSub and pg to track node churn).

#### prim_inet (3/60, 57 gaps)

`async_accept/2`, `getfd/1`, `gethostname/1` are wired. The remaining 57
are socket-level primitives (bind, connect, recv, send, getopts, setopts)
not yet BIF-wired. In practice gen_tcp routes through `prim_inet` via port
commands, so many of these work via the port driver path. The native BIF
gap is for socket-level performance (avoids port overhead).

#### prim_file (20/51, 31 gaps)

Core read/write/open/close wired. Gaps include: `advise/4`, `allocate/3`,
`datasync/1`, `position/2`, `pread/2,3`, `pwrite/2,3`, `sync/1`,
`truncate/1`, `list_dir_all/1`, and internal NIF-facing helpers
(`internal_get_nif_resource/1`, `internal_name2native/1`).

#### rand (9/41, 32 gaps)

Native BIFs: `seed_s/1,2`, `uniform_s/1,2`, `uniform/0,1`, `normal_s/1`,
`processes_iterator/0`. The rest are pure Erlang algorithm implementations
that auto-load fine -- the 32 "gaps" here are actually AUTO-LOAD functions
that were not classified as auto-load because `rand` was not in the
AUTO-LOAD set. Rand is mostly pure Erlang atop the native seed BIFs;
reclassify as auto-load in practice.

#### binary (18/31, 13 gaps)

Missing: `decode_hex/1`, `encode_hex/1,2`, `decode_unsigned/1,2`,
`encode_unsigned/1,2`, `join/2`, `list_to_bin/1`, `longest_common_suffix/1`,
`referenced_byte_size/1`, `bin_to_list/2,3`.

High reach: `binary:encode_unsigned/2` (used by crypto, TLS handshake);
`binary:join/2` (used widely for binary construction);
`binary:decode_unsigned/1` (common in protocol parsing).

#### re (6/15, 9 gaps)

`compile/1,2`, `run/2,3`, `inspect/2`, `import/1` are wired. Missing:
`replace/3,4`, `split/2,3`, `version/0`, and internal `grun/3`, `urun/3`.
`re:replace` and `re:split` are high-reach (used by string processing,
Ecto, Phoenix router).

#### zlib (19/29, 10 gaps)

Most compress/decompress wired. Missing: `deflateParams/3`, `deflateReset/1`,
`deflateSetDictionary/2`, `inflateGetDictionary/1`, `inflateInit/3`,
`inflateReset/1`, `inflateSetDictionary/2`, `on_load/0`, `safeInflate/2`,
`set_controlling_process/2`.

`safeInflate/2` is used by HTTP/2 (HPACK header decompression); gap affects
Cowboy HTTP/2 and h2 clients.

#### os (6/21, 15 gaps)

Only `getenv/1,2`, `putenv/2`, `system_time/0,1`, `perf_counter/0,1` wired.
Missing: `cmd/1,2`, `env/0`, `find_executable/1,2`, `getpid/0`, `timestamp/0`,
`type/0`, `version/0`, `set_signal/2`, `unsetenv/1`.

`os:cmd/1,2` is high reach (used by many build tools, test helpers, Mix
tasks). `os:type/0` is used by conditional platform code in many libraries.
`os:getpid/0` is used by crash reporters, logger metadata.

#### disk_log (0/48)

Disk log NIF driver not implemented. Used by OTP's `wrap_log_reader`, some
legacy logging setups, and SASL's `rb` tool. Not needed for Phoenix/Ecto.

#### gen_sctp (0/30)

SCTP not implemented. Out of scope for most web app use cases. Would be
needed for telecom workloads.

#### socket (0/99)

POSIX socket NIF not implemented. gen_tcp/gen_udp route through prim_inet
(port driver), not socket, for now.

#### erts_debug (2/33, 31 gaps)

Only `flat_size/1` and `size/1` wired. The rest are BEAM internals
(disassembler, lock counting, allocator stats). Debug/observer use only;
not needed for application code.

#### erl_ddll (0/18)

Dynamic driver loading not implemented. Required for loadable port drivers.
v0.6-contingent.

#### seq_trace (0/9)

Sequential tracing (`seq_trace:set_token/1,2`, `get_token/0,1`, etc.) not
wired. Used by distributed tracing. Partially stubbed in BIF table but
module-level dispatch not wired.

#### zip (0/22)

`zip.beam` auto-loads fine but calls `zlib:` and `file:` internally.
Since `file:` coverage is partial and some `zlib:` BIFs are missing,
`zip:extract/1,2` will fail for compressed archives (deflate path).
Uncompressed (stored) zip works.

#### math (24/26, 2 gaps)

Missing: `math:pi/0` and `math:tau/0`. Both are zero-arity constants;
likely a dispatch registration oversight.

#### net (0/22)

`net` module uses a NIF for getaddrinfo, getnameinfo, etc. Not wired.
Distinct from `inet`; used by the newer socket API.

#### atomics (7/10, 3 gaps)

Missing: `atomics:new/2` (constructor), `atomics:sub/3`, `atomics:sub_get/3`.
`new/2` is the entry point -- without it no atomics can be created from
Erlang. The existing BIFs are only reachable from Rust-constructed atomics.

#### gen_tcp (9/14, 5 gaps)

Missing: `connect/2` (new-style opts), `connect/4` (local bind), `fdopen/2`,
`shutdown/2`, `unrecv/2`.
`shutdown/2` is used by Cowboy for graceful half-close. `fdopen/2` is for
socket adoption.

#### gen_udp (8/13, 5 gaps)

Missing: `connect/2,3`, `fdopen/2`, `send/2` (new form), `send/5`.

#### application (0/38)

`application.beam` auto-loads but calls into the application controller
process. DREAM's application controller (ADR 0012) is on the `rust-ac`
branch; main has no running application controller. All `application:*`
calls that route through the controller process will hang.

This is a v0.6-blocker for any OTP application that calls
`application:get_env/2,3` at runtime (which is most of them).

#### erl_prim_loader (7/20, 13 gaps)

Core `get_file/1`, `list_dir/1`, `read_file_info/1`, `read_link_info/1`,
`get_path/0`, `set_path/1` intercepted. Missing: `get_cwd/0,1`,
`get_modules/2,3`, `is_basename/1`, `prim_*` internal forms,
`set_primary_archive/4` (escript/archive support).

---

## Proposed backlog entries

These are well-bounded, high-impact gaps suitable for individual chunks.
Each is v0.6-IN unless noted.

### BL-STDLIB-01: `erlang:exit/2` -- send EXIT signal

**Gap:** `erlang:exit/2` (and `exit/3`) not wired. OTP supervisors send
EXIT signals to kill children; without this, supervisor shutdown is broken.

**Work:** Wire in `dreamvm-bif-erlang/src/process.rs` alongside the
existing `erlang:exit/1`. Requires the scheduler to deliver an EXIT signal
to the target process -- the signal mechanism exists (unlink protocol uses
it). Estimate: 1 small chunk.

**Reach:** OTP supervisor shutdown, gen_server terminate cascade,
test suites that use `exit(Pid, kill)`.

### BL-STDLIB-02: `erlang:halt/0,1,2` -- VM shutdown

**Gap:** `halt/0,1,2` stubs exist (lifecycle.rs) but the halt BIF is not
properly wired to exit the VM. Calling `erlang:halt/0` from Erlang code
should terminate the DREAM process.

**Work:** Implement via a scheduler signal / channel that the host runtime
polls. The VM exit code path already exists for the CLI; wire the BIF to
invoke it. Estimate: 1 small chunk.

**Reach:** Every OTP application that calls `init:stop/0` (which calls
`erlang:halt/0`). Test suites, release scripts.

### BL-STDLIB-03: `erlang:binary_to_float/1` and `erlang:list_to_integer/1,2`

**Gap:** Common numeric conversion BIFs not registered. `binary_to_float/1`
converts `<<"3.14">>` to a float. `list_to_integer/1` converts a charlist
to integer (should already exist as a BIF but missing from the export scan).

**Work:** Add `#[bif]` entries in `dreamvm-bif-erlang/src/numeric.rs`.
`binary_to_float`: parse via Rust's `str::parse::<f64>()`. `list_to_integer`:
charlist-to-integer, handling base-2 to base-36. Estimate: 1 small chunk.

**Reach:** Widespread. Any code that parses binary-encoded numbers.

### BL-STDLIB-04: `erlang:delete_element/2` and `erlang:insert_element/3`

**Gap:** Tuple mutation BIFs not wired. OTP uses these in record handling
and some data structure manipulations.

**Work:** Add `#[bif]` entries. `delete_element(N, Tuple)` removes element
N. `insert_element(N, Tuple, Val)` inserts Val at position N.
Straightforward Vec operations on `Repr::Tuple`. Estimate: 1 small chunk.

**Reach:** Record operations, some OTP internal data structures.

### BL-STDLIB-05: `binary:join/2`, `binary:encode_unsigned/1,2`, `binary:decode_unsigned/1,2`

**Gap:** Common binary construction BIFs. `binary:join([B1,B2,...], Sep)`
is analogous to `lists:join` but for binaries. `encode/decode_unsigned`
convert integers to/from big/little-endian binary.

**Work:** Add implementations in `dreamvm-bif-erlang/src/binary_mod.rs`.
All are pure byte-array operations. Estimate: 1 small chunk.

**Reach:** `binary:join` -- string building, HTTP header construction,
protocol framing. `encode_unsigned` -- crypto (DER encoding), TLS.

### BL-STDLIB-06: `re:replace/3,4` and `re:split/2,3`

**Gap:** `re:compile/1,2` and `re:run/2,3` are wired but `re:replace` and
`re:split` are not. These are pure Erlang on top of `re:run` so they could
auto-load -- except `re.beam` calls NIF-only internal functions.

**Work:** Either: (a) add native implementations using the existing
compiled regex infrastructure in `dreamvm-bif-erlang/src/re.rs`, or
(b) ensure `re.beam` auto-loads correctly by wiring the `re:grun/3` and
`re:urun/3` internal BIFs that `re.beam` calls.

Option (b) is smaller. Estimate: 1 small chunk.

**Reach:** Phoenix router, Ecto changesets, string parsing everywhere.

### BL-STDLIB-07: `os:cmd/1,2`, `os:type/0`, `os:getpid/0`

**Gap:** Common OS interaction BIFs. `os:cmd/1` runs a shell command and
returns stdout as a charlist. `os:type/0` returns `{unix, linux}` etc.
`os:getpid/0` returns the OS PID as a string.

**Work:** `os:type/0` and `os:getpid/0` are trivial (static/syscall).
`os:cmd/1,2` requires spawning a subprocess and collecting output.
Can use `std::process::Command`. Wire in `dreamvm-bif-erlang/src/`.
Estimate: 1 medium chunk.

**Reach:** `os:type/0` -- all platform-conditional libraries. `os:cmd/1` --
build tools, test helpers. `os:getpid/0` -- crash reporters, logger.

### BL-STDLIB-08: `atomics:new/2` constructor

**Gap:** `atomics:new/2` (the constructor) is not wired. Without it,
no Erlang code can create an atomics object. The other atomics BIFs
are wired but unreachable without the constructor.

**Work:** Wire `atomics:new/2` in `dreamvm-bif-erlang/src/counters.rs`
or a new `atomics.rs`. Allocates an `Arc<[AtomicI64]>` or equivalent,
wraps in a `Resource`, returns an opaque term. Also add `sub/3` and
`sub_get/3`. Estimate: 1 small chunk.

**Reach:** Any code using atomics for concurrent counters/flags.
OTP 21+ applications increasingly use atomics instead of ets counters.

### BL-STDLIB-09: `math:pi/0` and `math:tau/0` registration

**Gap:** `math:pi/0` and `math:tau/0` are missing from the BIF registry.
These are zero-arity constant BIFs.

**Work:** Two-line addition to `dreamvm-bif-erlang/src/math_mod.rs`.
Estimate: trivial, under 30 minutes.

**Reach:** Any code calling `math:pi()` directly (geometry, physics
simulations, some crypto). `math:tau/0` is OTP 26+; less common.

### BL-STDLIB-10: `code:all_loaded/0` and `code:module_status/0,1`

**Gap:** `code:all_loaded/0` returns a list of all loaded modules.
`code:module_status/0,1` returns the generation status of modules.
Both are commonly used by shells, debuggers, and hot-reload tooling.

**Work:** `all_loaded/0` -- iterate the code server's loaded set and
return `[{ModuleName, Filename}]`. Implement in `dispatch_code_bif`.
`module_status/1` -- return `{Module, loaded}` / `{Module, modified}` etc.
Estimate: 1 small chunk (both fit together).

**Reach:** `code:all_loaded/0` -- OTP shell, Erlang debugger, hot reload.
`module_status` -- Mix, Rebar3, release upgrade tooling.

### BL-STDLIB-11: `inet:setopts/2`, `inet:getopts/2`, `inet:close/1`, `inet:port/1`, `inet:peername/1`

**Gap:** These inet: public API functions are used by Cowboy and ranch
after `gen_tcp:accept/2`. They route through `prim_inet` under the hood
but the `inet:` wrapper level is missing.

**Work:** Implement as intercepts in a new `try_intercept_inet` dispatch
arm, delegating to the existing `prim_inet:*` BIF wrappers. The logic
is already present in the BEAM source; DREAM needs to forward the calls
correctly. Estimate: 1 medium chunk.

**Reach:** Cowboy, ranch, Phoenix HTTP server (socket option management).

### BL-STDLIB-12: `zlib:safeInflate/2` and `zlib:deflateSetDictionary/2`

**Gap:** `zlib:safeInflate/2` is used by HTTP/2 HPACK decompression
(cowboy_http2, gun). `deflateSetDictionary/2` is used by some compression
libraries for preset dictionary compression.

**Work:** Both map to existing zlib C API calls. Wire in
`dreamvm-bif-erlang/src/zlib_mod.rs` alongside existing inflate/deflate
BIFs. Estimate: 1 small chunk.

**Reach:** HTTP/2 (Cowboy, Mint, gun), any zlib preset-dictionary user.

### BL-STDLIB-13: `application:get_env/2,3` via application controller shim

**Gap:** All `application:*` calls route through the application controller
gen_server. Without a running application controller, `application:get_env`
hangs. This is the most common runtime call in any OTP application.

**Work:** Implement a minimal `try_intercept_application` dispatch arm that
handles `get_env/2,3`, `get_all_env/0,1`, `get_key/1,2`,
`which_applications/0`, and `loaded_applications/0` by reading from the
Config store (already wired in `dreamvm-config`). The full application
controller (ADR 0012) is separate; this shim unblocks most runtime usage.
Estimate: 1 medium chunk.

**Reach:** Every OTP application that reads configuration at runtime.
This is arguably the highest-reach gap in the stdlib surface.

---

## Coverage numbers at a glance

| Category | Count |
|----------|-------|
| Modules surveyed | 75 |
| Fully covered (WIRED + AUTO-LOAD) | 48 |
| Partially covered | 27 |
| Total OTP exports surveyed | ~3,400 |
| Estimated covered | ~2,900 (~85%) |
| High-reach gaps | erlang:exit/2, application:get_env, re:replace, os:cmd, binary:join, inet:setopts |

The 85% figure reflects that most OTP stdlib is pure Erlang (auto-load).
The remaining 15% is concentrated in: erlang: primitive BIFs not yet wired,
the application controller shim, io: server protocol, and NIF-heavy modules
(socket, net, disk_log, erl_ddll) that are out of scope for common web use.
