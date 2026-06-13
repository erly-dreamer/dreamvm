# Common Test `ct_run` empirical investigation

<!-- STATUS: SUPERSEDED -->
<!-- Successor: docs/design/ct-run-compat.md (CB-10 sub-design) -->
<!-- Several blockers listed below are now closed in code: B1 os:timestamp/0,
     B2 init:script_id/0, B3 code:objfile_extension/0, B4 io:format with
     prim_file fd, B5-B7 file:consult/1, file:copy/2,3,
     application_controller:get_env guard. Residue items and the full
     chunk sequence live in the successor design doc. The archaeology of
     the blocker chain is preserved below. -->

**STATUS: SUPERSEDED by `docs/design/ct-run-compat.md`**

The compat sub-design (`docs/design/ct-run-compat.md`) is the current
authority for ct_run/common_test work sequencing and launcher decisions.
Several blockers documented below were resolved before that doc was written
(B1-B7 all confirmed landed). The remaining open work (file_io_server
streaming path, full `ct:run_test/1` integration) is tracked in the
successor design doc. Read this file as archaeology; do not use its
"Recommended fix order" as a work queue.

---

Produced against OTP `29.0.1` (pinned in `mise.toml`). All `.beam` opcode
analysis run against `/home/devuser/.local/share/mise/installs/erlang/29.0.1`.
All OTP source citations are against `~/github/erlang/otp`.

## Scope

Walk the Common Test module dependency graph, identify which modules load
cleanly on DREAM, and pin the first hard blocker per module on the
`ct_run:script_start/0` -> `ct_util:do_start/5` -> `ct_logs:init/3` critical
path. Cross-reference against DREAM's BIF surface and the existing backlog.

## Opcode survey

All key CT modules were disassembled with `beam_disasm:file/1` and their
opcode sets compared against DREAM's interpreter. Result: every opcode in
`ct_run`, `ct_util`, `ct_logs`, `ct_framework`, `test_server`,
`test_server_ctrl`, `ct_event`, `test_server_sup`, and `ct_hooks` is handled
by DREAM's dispatch loop. The complete union is:

```
allocate, allocate_heap, apply, apply_last, badmatch, badrecord, bif,
bs_create_bin, bs_match, call, call_ext, call_ext_last, call_ext_only,
call_fun, call_fun2, call_last, call_only, case_end, catch, catch_end,
deallocate, fconv, fmove, func_info, gc_bif, get_hd, get_list, get_tl,
get_tuple_element, init_yregs, jump, label, line, loop_rec, loop_rec_end,
make_fun3, move, put_list, put_map_assoc, put_tuple2, recv_marker_bind,
recv_marker_clear, recv_marker_reserve, recv_marker_use,
select_tuple_arity, select_val, swap, test, test_heap, trim, try,
try_case, try_case_end, try_end, update_record, wait, wait_timeout
```

`bs_match` and `bs_create_bin` appear only in `ct_config:make_crypto_key/1`
(OTP source: `lib/common_test/src/ct_config.erl:714`). That function is
reachable only when a `ct_decrypt_key` or `ct_decrypt_file` flag is given;
it is not on the normal startup path.

No unsupported-opcode blocker on the standard startup path.

## Per-module status

| Module | Status | First blocker |
|--------|--------|---------------|
| `ct_run` | AUTO-LOAD -- no BIF gaps on startup path | -- |
| `ct_util` | AUTO-LOAD -- gen_event + ETS work | -- |
| `ct_event` | AUTO-LOAD -- pure gen_event | -- |
| `ct_logs` | **BLOCKED** | `os:timestamp/0` (B1) |
| `ct_config` | PARTIAL -- blocked only with `ct_decrypt_*` flag | `bs_match` in `make_crypto_key/1` (B5) |
| `ct_framework` | AUTO-LOAD | -- |
| `ct_hooks` | AUTO-LOAD | -- |
| `test_server` | **BLOCKED** | `code:objfile_extension/0` (B3) then `init:script_id/0` (B2) |
| `test_server_ctrl` | **BLOCKED** | `os:timestamp/0` via `?now` macro (B1) |
| `test_server_node` | DIST-ONLY -- `slave:start/5` for slave-type nodes | Requires distribution enabled |
| `test_server_sup` | AUTO-LOAD | -- |

## Blockers

### B1 -- `os:timestamp/0` -- CRASH (hard blocker, startup path)

**Priority: 1.**

`os:timestamp/0` is implemented as a NIF in C BEAM
(`lib/kernel/src/os.erl:284`: `timestamp() -> erlang:nif_error(undef).`).
DREAM has no NIF runtime; calling it raises `error:undef`.

**CT usage:** `ct_logs.erl:85` defines `?now` as `os:timestamp()`. The macro
is expanded at `ct_logs.erl:780` inside `logger/4`:

```erlang
io:format(CtLogFd, int_header()++int_footer(),
          [log_timestamp(?now),"Common Test Logger started"]),
```

This is called immediately before `Parent ! {started, self(), ...}`, i.e. on
the critical path of `ct_logs:init/3`. When `os:timestamp()` raises `undef`,
the logger process crashes. `ct_logs:init/3` receives `{'DOWN', MRef, ...}`
and exits `{could_not_start_process, ct_logs, undef}`. `ct_util:do_start/5`
fails and CT cannot start.

`test_server_ctrl.erl:130` has the same `?now` definition; any code that
touches the ?now macro in `test_server_ctrl` also crashes.

**Fix:** add `os:timestamp/0` as a native BIF in `dreamvm-bif-erlang`
delegating to `erlang:timestamp/0`'s implementation (identical semantics;
OTP docs: "equivalent to `erlang:timestamp/0`"). Single-arm BIF; low risk.

**Backlog cross-reference:** `docs/process/stdlib-coverage-sweep.md` lists
`os:timestamp/0` in the `os` partial section (6/21 covered, `timestamp`
among the 15 gaps). Not yet in `backlog.md` as a v0.6-IN item; should be
promoted.

---

### B2 -- `init:script_id/0` -- HANG (hard blocker, test_server startup)

**Priority: 2.**

`init:script_id/0` is a gen_server-style request to the `init` process
(`erts/preloaded/src/init.erl:402`: `script_id() -> request(script_id).`).
The `init` process does not run in DREAM; the registered name `init` is
unregistered. `request/1` sends a message and blocks in `receive` forever.

**CT usage:** `test_server.erl:69`:

```erlang
init_target_info() ->
    [$.|Emu] = code:objfile_extension(),
    {_, OTPRel} = init:script_id(),
    ...
```

`init_target_info/0` is called by `test_server_ctrl` during test runner
initialisation.

**Fix:** add `("script_id", 0)` to `dispatch_init` in
`crates/dreamvm-interp/src/lib.rs`. Return `{StartName, OtpRelease}` where
`StartName` is an atom (e.g. `dream`) and `OtpRelease` is derived from
`system_info(otp_release)`. OTP source: `init.erl:808` -- `script_id` is
set from the boot script name + OTP release tuple during the boot sequence.

**Backlog cross-reference:** `docs/process/stdlib-coverage-sweep.md` `init`
section: "3/23, 20 gaps"; `script_id` is among the 20. Not flagged as
v0.6-IN because the init-process gap was not previously exercised by a
consumer. Promote to v0.6-IN.

---

### B3 -- `code:objfile_extension/0` -- HANG (hard blocker, test_server startup)

**Priority: 2 (same fix batch as B2).**

`code:objfile_extension/0` delegates to `init:objfile_extension/0`
(`lib/kernel/src/code.erl:541-542`). `init:objfile_extension/0` is
implemented in `erts/preloaded/src/init.erl:1843-1845` as a pure function
returning `".beam"`. The problem is that `init:objfile_extension/0` is also
a `request/1` in older code paths; in practice `init.erl:1843` returns
directly, but only when loaded. If `init` is not running as a process,
`code:objfile_extension/0` calls into `init.beam` which -- depending on the
exact OTP 29 code -- may or may not block.

The real issue: `code:objfile_extension/0` is not in DREAM's
`dispatch_code_bif`. It auto-loads `code.beam`, which calls
`init:objfile_extension()`. `init.erl` in OTP 29 has `objfile_extension/0`
as a direct return (not a `request`), so it does not block -- BUT it is
called at line 68 of `test_server.erl`, before `init:script_id/0` at line
69. If `code.erl` cannot load (e.g. a missing dep), this crashes earlier.

**Fix:** add `("objfile_extension", 0)` to `dispatch_code_bif` returning the
charlist `".beam"`. OTP source: `init.erl:1843-1845`.

**Backlog cross-reference:** `docs/process/stdlib-coverage-sweep.md` `code`
section lists `code:objfile_extension/0` under the gaps (missing from
`dispatch_code_bif`). Low-effort fix; single return value.

---

### B4 -- `io:format/3` with prim_file fd -- SEMANTIC (log output wrong, not a crash)

**Priority: 3.**

DREAM's `dispatch_file_bif` intercepts `file:open/2` and routes it to
`prim_file:open/2`, returning a `{file_descriptor, prim_file, Resource}`
tuple. OTP's `file:open/2` without the `raw` option is supposed to start a
`file_io_server` process and return its pid as the `IoDevice`; DREAM bypasses
this and returns a prim_file tuple instead.

When `ct_logs` calls `io:format(CtLogFd, ...)` with `CtLogFd` being a
prim_file tuple, DREAM's `io:format` BIF (`bif_io_format_3`) calls
`classify_device_3`, which only recognises `standard_error` and
`standard_io`. A prim_file tuple is classified as `Device::Stdout`. All
`io:format` calls to the CT log file descriptor silently go to stdout
instead; the log files remain empty.

OTP source: `lib/kernel/src/file.erl:1480-1498` -- non-raw, non-ram open
routes through file_server_2; `lib/stdlib/src/io.erl` -- io:format routes
via the I/O request protocol to the device pid.

**Fix options (ordered by impact):**
1. **Minimal (for CT):** detect `{file_descriptor, prim_file, _}` tuples in
   `classify_device_3` / `classify_device` and route `io:format` writes
   through `prim_file:write/2` directly, bypassing the I/O server protocol.
2. **Complete:** implement a `file_io_server` process (OTP:
   `lib/kernel/src/file_io_server.erl`) for encoding-aware I/O on
   `file:open/2` without `raw`. This is Chain A work.

**Backlog cross-reference:** `io` section in `stdlib-coverage-sweep.md`:
"all fread, get_*, scan_*, parse_* are missing. Root cause: DREAM has no OTP
I/O server." The prim_file fd mis-routing is a narrower symptom of the same
gap. Fixing option 1 unblocks CT log file writing without a full I/O server.

---

### B5 -- `ct_config.beam` `bs_match` / `bs_create_bin` -- CONDITIONAL blocker

**Priority: 4 (not on default startup path).**

`ct_config:make_crypto_key/1` uses `bs_match` and `bs_create_bin` opcodes
(OTP source: `lib/common_test/src/ct_config.erl:714`). These are the
bit-level binary opcodes from DREAM's `Chain T` backlog item. The function
is only called when `ct_decrypt_key` or `ct_decrypt_file` start flags are
given (used when test config files are AES-encrypted). Standard test runs
without encrypted config never reach this function.

**Fix:** implement the bit-level binary representation (Chain T). See
`docs/process/backlog.md` "Bit-level binary / sub-binary representation".
Until then, encrypted config files cannot be used.

**Backlog cross-reference:** Chain T item in `backlog.md` and
`v0.6-sequencing.md`.

---

## Recommended fix order

1. **B1 + B3 together (single BIF batch):** Add `os:timestamp/0` in
   `dreamvm-bif-erlang` and `code:objfile_extension/0` in
   `dispatch_code_bif`. Both are one-liners with known return values.
   Unblocks `ct_logs:init/3` and the `test_server:init_target_info/0`
   crash path.

2. **B2 (dispatch_init extension):** Add `init:script_id/0` to
   `dispatch_init`. Return a synthetic `{dream, OtpRelease}` tuple. Matches
   OTP's `{ScriptName, OtpRelease}` shape; `test_server:init_target_info/0`
   pattern-matches `{_, OTPRel}`.

3. **B4 (io:format with prim_file fd -- minimal fix):** Teach
   `classify_device` to recognise prim_file fd tuples and write through
   `prim_file:write/2`. This gives CT working log files without the full
   `file_io_server` substrate.

4. **B5 (Chain T):** Large track; schedule per the chain sequencing.

## What loads cleanly

- All CT `.beam` opcodes are handled by DREAM's dispatch loop (no
  `UnsupportedInstruction` on the standard startup path).
- `ct_event`, `ct_framework`, `ct_hooks`, `test_server_sup` auto-load and
  run without native BIF gaps.
- `ct_run`, `ct_util` start cleanly (process_flag, gen_event, ETS all work).
- `ct_config:start/1` starts cleanly (bs_* only in `make_crypto_key/1`).
- `file:open`, `file:write_file`, `file:read_file`, `file:make_dir`,
  `file:set_cwd`, `file:get_cwd` all work via DREAM's prim_file BIFs.
- `file:consult` errors are gracefully handled everywhere CT uses it.
- `erlang:monitor`, `erlang:demonitor`, `erlang:yield`, `erlang:now`,
  `erlang:unique_integer`, `erlang:monotonic_time`, `erlang:convert_time_unit`,
  `erlang:system_info/1` (for all keys CT uses), `erlang:function_exported/3`
  are all wired and correct.
- `code:load_file`, `code:is_loaded`, `code:which`, `code:lib_dir`,
  `code:root_dir`, `code:get_path`, `code:add_patha/z`, `code:purge`,
  `code:all_loaded` are all wired via `dispatch_code_bif`.
- `os:getenv`, `os:putenv`, `os:type`, `os:cmd` are wired.
- `gen_server`, `gen_event`, `supervisor`, `proc_lib` auto-load and run.

## OTP sources cited

- `lib/common_test/src/ct_logs.erl:85,780` -- `?now` macro + logger startup
- `lib/common_test/src/test_server.erl:68-69` -- `init_target_info/0`
- `lib/common_test/src/test_server_ctrl.erl:130` -- `?now` macro
- `lib/common_test/src/ct_config.erl:714` -- `make_crypto_key/1`
- `lib/common_test/src/ct_util.erl:137-213` -- `do_start/5` sequence
- `lib/kernel/src/os.erl:284` -- `os:timestamp/0` nif stub
- `lib/kernel/src/code.erl:541-542` -- `code:objfile_extension/0`
- `erts/preloaded/src/init.erl:402,822,1843-1845` -- `script_id`, `objfile_extension`
- `lib/kernel/src/file.erl:1480-1498` -- `file:open/2` routing
- `lib/stdlib/src/io.erl` -- io:format I/O device protocol

---

## Re-probe: B1-B4 landed (2026-06-06)

B1-B4 are confirmed landed. A `ct_run_b1_b4_bif_probe` acceptance test in
`crates/dreamvm/tests/ct_util_probe.rs` passes on DREAM, verifying each fix
independently:

| Step | BIF | Result |
|------|-----|--------|
| B1 | `os:timestamp/0` | returns `{MegaSecs, Secs, MicroSecs}` -- PASS |
| B2 | `init:script_id/0` | returns `{dream, OtpRelease}` -- PASS |
| B3 | `code:objfile_extension/0` | returns `".beam"` charlist -- PASS |
| B4 | `io:format/3` + prim_file fd | writes to file (not stdout) -- PASS |

Three additional targeted BIF fixes were also landed during the re-probe
investigation:

### B5 -- `file:consult/1` -- noproc via file_server_2 (FIXED)

`file:consult/1` in `file.erl` calls `file:open/2` as a local call (within
`file.erl`), which routes through `file_server_2`. DREAM intercepts external
`file:*` calls but not internal ones within `file.erl`. The fix adds
`file:consult/1` to `dispatch_file_bif` via a new `dispatch_file_consult`
function that reads file bytes with `prim_file:read_file/1` and parses terms
with `erly_erl_term::parse_terms`.

`ct_util:do_start/5` calls `read_opts()` -> `file:consult("./variables-nonode@nohost")`.
With B5 fixed, missing variables file returns `{error, enoent}` -> `{error, not_installed}`
rather than crashing with `{noproc, ...}`. CT boot still fails when not installed;
the `not_installed` path is the correct OTP behavior for a bare DREAM node.

### B6 -- `file:copy/2,3` -- noproc via file_server_2 (FIXED)

`ct_logs:logger/4` (when `basic_html() = false`, the default without a running
`common_test` application) copies CSS/JS priv files via `file:copy/2`. `file:copy`
in `file.erl` opens both files through `file_server_2`. The fix adds `file:copy/2,3`
to `dispatch_file_bif`: reads source with `prim_file:read_file/1`, writes dest
with `prim_file:write_file/2`.

### B7 -- `application_controller:get_env/2,3` -- badarg on missing `ac_tab` (FIXED)

`basic_html/0` in `ct_logs.erl` calls `application:get_env(common_test, basic_html)`,
which delegates to `application_controller:get_env/2`, which calls
`ets:lookup_element(ac_tab, ...)`. When `ac_tab` does not exist (no AC boot),
`ets:lookup_element` raises `{error, badarg}`.

The fix adds `try_intercept_application_controller` to the dispatch loop: when
`ac_tab` is absent, `get_env/2` returns `undefined` and `get_env/3` returns
`Default`. When `ac_tab` IS registered, the intercept falls through to the real
`application_controller.beam` ETS lookup.

## Current ct_util:do_start blocker (as of re-probe)

After B5-B7, the `ct_util:do_start/5` path still fails because:

1. `read_opts()` returns `{error, not_installed}` (variables file absent).
2. `do_start` sends `{self(), {error, not_installed}}` to Parent and exits.
3. `ct_util:start/1` receives the error and calls `exit({error, not_installed})`.

This is **correct OTP behavior** for running CT on an uninstalled node. To boot
CT's `do_start/5` fully, either:
- Create the `variables-<nodename>` file in the log dir, OR
- Call `ct:run_test/1` which sets up the env before calling `ct_util:start`.

The next integration step is to write a `ct_util:start/1` probe that creates
the variables file (empty `[]`) before calling `ct_util:start/1`, then verify
that `ct_logs:init/3` (B1 crash path) succeeds.

**New dependency discovered**: `ct_util:cast/1` (line 765 in `ct_logs:logger/4`)
sends a message to the registered process `ct_util_server`. When calling
`ct_logs:init/3` directly without a running `ct_util_server`, the send raises
`{badarg, ...}`. This means full `ct_logs:init/3` requires `ct_util:start/1`
to have completed first (which requires the variables file).

### Residue

- `io_lib:format/2` with `~N.P.PadB` format (e.g. `~4.10.0B`) via OTP's
  `io_lib.beam` raises `badarg` in DREAM. The direct `io_lib:format` BIF
  (from `erly-io-lib`) handles this correctly; the issue is that
  `ct_logs:log_timestamp/1` uses `lists:flatten(io_lib:format(...))` which
  routes through OTP's `io_lib.beam` -> `io_lib_format.beam`. Root cause TBD;
  likely a `unicode` module or string encoding mismatch. Not on the critical path
  for B1-B4 proof; tracked as a follow-on bug.
- Full `ct_util:start/1` requires the variables file. Can be worked around by
  pre-creating an empty `./variables-nonode@nohost` file. Not done in this probe.
- `ct_util:cast/1` requires `ct_util_server` registered. The `ct_logs:init/3`
  path cannot succeed without a running `ct_util_server`.
