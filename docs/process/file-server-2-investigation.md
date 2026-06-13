# `file_server_2` boot investigation

<!-- STATUS: RESOLVED -->
<!-- B1 (prim_file on_load short-circuit): CLOSED -- "interp+sched: wire
     init:run_on_load_handlers/0; assert file_server_2 registered after kernel
     boot" and subsequent ADR 0015 Chain-A commits.
     B2 (file_server_2 boots via kernel_sup): CLOSED -- "feat(host-runtime):
     file_server_2 kernel-boot wiring + real-.beam differential (ADR 0015 C4)"
     and "feat(cli): install live file_server_2 host in daemon boot (Chain-A)".
     B3 (file_io_server Pid-based IoDevice): CLOSED -- "feat(host-runtime):
     DREAM device-drive for the file_io_server device (Chain-A)".
     B4 (try_intercept_file cleanup): subsumed by B3 landing.
     B5 (init:run_on_load_handlers): CLOSED -- wired in same commit as B1.
     The Residue 2 (io:get_line deadlock) was later fixed by Phase B/C
     io_server BIFs. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: RESOLVED**

All five blockers (B1-B5) documented below are confirmed closed in code.
Chain-A is fully landed: `prim_file`/`prim_buffer` on_load short-circuits,
`file_server_2` registers under kernel_sup via the supervised host, and
the `file_io_server` Pid-based IoDevice path works (proven by the
`file_io_server_probe` test on the gate). The `io:get_line` deadlock
residue was closed by the Phase B/C io_server BIFs. Remaining Chain-A
work (file_io_server streaming `{open}` decode for net_adm/dets) is in
`backlog.md` "Application / OTP -> Chain A remainder". The investigation
body below is preserved as archaeology.

---

Date: 2026-06-06

## Background

Chain A AC boot is working: the `phase3_otp_ac_kernelprocess_boot` probe passes
(AC registers, owns `ac_tab`, `application:ensure_all_started(kernel)` runs).
The next hard gate is `file_server_2` booting under the kernel supervisor so
that OTP's gen_server-backed file API is available -- unlocking `net_adm:host_file/0`,
xmerl autoload, `file_io_server` Pid-based IoDevice, `:dets`, the
`Config.Provider` runtime injection path, and `logger_olp` full smoke.

Confirmed failure mode from the live `net_adm_host_file_probe` test (un-ignored
for this investigation):

```
Exception(noproc, {gen_server, call, file_server_2, {open, ".hosts.erlang", [read]}, infinity})
```

`file:path_consult/2` -> `file:path_open/3` -> `gen_server:call(file_server_2, ...)` ->
`noproc` because `file_server_2` is not registered.

---

## Boot chain

OTP source: `lib/kernel/src/kernel.erl` + `lib/kernel/src/file_server.erl` +
`erts/preloaded/src/prim_file.erl` + `erts/preloaded/src/prim_buffer.erl`.

```
kernel:start/2
  logger:internal_init_logger()                  -- already working
  os:internal_init_cmd_shell()                   -- already working
  supervisor:start_link({local, kernel_sup}, kernel, [])
    kernel:init([])  -- returns child specs
      EarlyFile = [file_server_2 child spec]     -- non-master mode
      [Code, StdError | EarlyFile] ++            -- File starts early
        [OnLoad | LateFile] ++ ...
      
      CHILD: file_server_2
        start: {file_server, start_link, []}
        restart: permanent / shutdown: 2000 / type: worker
```

`file_server:start_link/0` path:

```
file_server:do_start(start_link)
  init:get_argument(master) -> error   (normal node, no master)
  gen_server:start_link({local, file_server_2}, file_server, [], [])
    gen_server -> gen -> proc_lib:start_link
    file_server:init([])
      process_flag(trap_exit, true)    -- BIF, wired
      -> {ok, undefined}
    proc_lib:init_ack({ok, Pid})
    gen_server registers as file_server_2
```

`prim_file:on_load/0` runs when `prim_file.beam` is first loaded (OTP boots it
as a preloaded module). The on_load function:

```erlang
on_load() ->
    Pid = erts_internal:spawn_system_process(?MODULE, start, []),
    ok = erlang:load_nif(atom_to_list(?MODULE), Pid).
```

This is the critical path that DREAM must handle before `file_server:init/1`
can route any `prim_file:*` calls.

`file_io_server:start_link/3` (called by `file_server:handle_call({open,...})`)
uses a bare `erlang:spawn_link` + `erlang:monitor` handshake (no `proc_lib`),
then internally calls `raw_file_io:open/2`, which routes to `prim_file:open/2`.

---

## Blockers (ranked by severity)

### B1 -- CRITICAL: `prim_file:on_load/0` calls `erlang:load_nif/2` [2-3 days]

`prim_file:on_load/0` is an `-on_load` attribute callback. When the scheduler
auto-loads `prim_file.beam`, `run_on_load_for_module` runs `prim_file:on_load/0`
as a spawned process. That function calls:

1. `erts_internal:spawn_system_process(prim_file, start, [])` -- WIRED
   (the `prim_file:start/0` helper loop is pure Erlang; `spawn_system_process`
   is implemented in `dreamvm-bif-erlang::process`).

2. `erlang:load_nif(atom_to_list(?MODULE), Pid)` -- this is the problem.
   DREAM's `load_nif/2` intercept returns `{error, {load, not_supported}}`.
   The on_load function does `ok = erlang:load_nif(...)` -- a bare match on `ok`.
   `{error, ...} /= ok` -> `badmatch` -> the on_load process crashes ->
   `run_on_load_for_module` returns `OnLoadOutcome::Crashed` -> `prim_file`
   module is rolled back / not committed -> all `prim_file:*` BIFs route to
   `noproc` or `undef`.

**Root cause:** DREAM has native `prim_file:*` BIFs registered in the BIF table
that bypass the preloaded `.beam` entirely, but the preloaded `prim_file.beam`
still has an on_load that runs when any scheduler auto-loads it. DREAM's
`load_nif/2` returns a non-`ok` value, so the on_load crashes.

**Fix options:**

Option A (recommended): Intercept `prim_file:on_load/0` in the scheduler's
on_load runner (before `run_on_load_for_module` spawns it) and return
`OnLoadOutcome::Ok` directly. This is the right answer: DREAM's prim_file BIFs
are already native; running the Erlang on_load body would be redundant even if
`load_nif` worked. The intercept is a targeted no-op, not a general bypass.

Option B: Change `load_nif/2` to return `ok` unconditionally. Rejected --
`ok` would imply successful NIF load, which is false; callers that match on
the return type (e.g. `case erlang:load_nif(...) of ok -> ok; {error,{reload,_}}
-> ok end`) would be fine, but callers that inspect error detail would not, and
it silently promotes a lie to `ok`. The `standard_error` intercept documents why
lying about NIF loads is a bad general strategy.

Option C: Intercept `prim_buffer:on_load/0` AND `prim_file:on_load/0` in the
BIF dispatch by making `load_nif/2` module-name-aware. Same lie as B but more
targeted. Still a lie; Option A is cleaner.

Also needs: `prim_buffer:on_load/0` has the same shape:

```erlang
on_load() ->
    ok = erlang:load_nif(atom_to_list(?MODULE), []).
```

Same crash pattern; same fix (intercept `prim_buffer:on_load/0` at the
on_load runner level too).

**Estimated chunk: 1 commit, ~1 day.**

Implementation site: `dreamvm-sched::lib` (`run_on_load_for_module`) -- add a
short-circuit check before spawning the on_load process for modules whose native
BIF surface replaces the NIF (currently `prim_file` and `prim_buffer`).

### B2 -- HIGH: `file_server_2` is not started under `kernel_sup` [2-3 days]

Even after B1 lands, `file_server_2` will not be registered unless the kernel
supervisor's child spec actually runs. There are two paths to get there:

**Path 1 (correct long-term): `application:ensure_all_started(kernel)` fully
boots the kernel supervisor including the file_server_2 child.**

The `phase3_otp_ac_kernelprocess_boot` test calls `ensure_all_started(kernel)`
and the test passes -- but `file_server_2` registration is not asserted, so we
don't know if it's running. The `ERROR REPORT` in the test output
(`Supervisor received unexpected message: {'DOWN', ...}`) is suspicious -- it
suggests either the on_load child or another temporary child is crashing and
the supervisor is getting DOWN signals it doesn't recognise.

The most likely blocker: `prim_file.beam`'s on_load crashes (B1), which causes
`kernel:init/1`'s `on_load` child (the `proc_lib:start_link(?MODULE, ?FUNCTION_NAME,
[on_load])` child that runs `init:run_on_load_handlers/0`) to crash, which
brings down `kernel_sup` (its `one_for_all` strategy with `intensity => 0`).
That would prevent `file_server_2` from starting at all.

**Dependency: B1 must land first.**

After B1, re-run the `ensure_all_started(kernel)` probe and assert
`whereis(file_server_2)` is a Pid.

**Estimated chunk: 1-2 days investigation + fix after B1.**

### B3 -- HIGH: `file_io_server` as a Pid-based IoDevice [2-3 days]

Once `file_server_2` is running and registered, `file:open/2` routes
`{open, Name, Modes}` to `file_server_2` which calls
`file_io_server:start_link(Pid, Name, ModeList)`. That returns `{ok, IoPid}`
and `file:open/2` wraps it as `{ok, IoPid}` (a Pid, not `#file_descriptor{}`).

Current DREAM state: `file:open/2` is intercepted by `try_intercept_file`
which calls `prim_file:open/2` directly and returns a
`#file_descriptor{module=prim_file, ...}` Resource term. This bypasses the
`file_server_2` protocol entirely.

Once `file_server_2` runs, OTP code that does `file:open(Name, Modes)` and then
passes the result to `:io.format(Fd, ...)`, `:file.read(Fd, N)`, or similar will
get a Pid. Sending `io_request` messages to a Pid (via `io:request/2`) is the
standard BEAM file I/O protocol.

DREAM does not currently implement the server-side of `file_io_server`. The
server loop calls `raw_file_io:open/2` -> `prim_file:open/2` (which DREAM has),
then enters a receive loop that handles `{file_request, From, ReplyAs, Request}`
messages.

On the caller side, `io:request/2` sends these messages and processes replies.
DREAM's scheduler handles `receive` correctly, so the message-passing substrate
works -- the gap is that `file_io_server` itself needs to run to completion
without crashing on DREAM.

Specific gaps in `file_io_server`'s server loop:

- `raw_file_io:open/2` uses `prim_file:open/2` (WIRED) with mode translation
  through `raw_file_io_list`, `raw_file_io_compressed`, `raw_file_io_delayed`
  modules -- these are pure Erlang wrapper modules that DREAM should auto-load.
- `raw_file_io_list`, `raw_file_io_delayed`, `raw_file_io_compressed` are in
  `lib/kernel/src/`. They use `erlang:spawn_link` + `erlang:monitor` + standard
  receive loops. No exotic BIFs; should work after B1+B2.
- `erlang:Spawn` dispatch (a dynamic apply via `erlang:spawn_link/1` or
  `erlang:spawn/1` where `Spawn` is an atom variable) -- this is a `apply/3`
  with `erlang` as module, `Spawn` as function, fun as arg. DREAM's `apply/3`
  dispatch should handle this.

**Estimated chunk: 2-3 days after B1+B2.**

### B4 -- MEDIUM: `try_intercept_file` removal / coexistence strategy [1 day]

`dispatch_file_bif` in `dreamvm-interp` intercepts `file:read_file/1`,
`file:write_file/2`, `file:list_dir/1`, `file:stat/1`, `file:open/2`,
`file:write/2`, `file:close/1`, etc. by routing them directly to `prim_file:*`
BIFs, bypassing `file_server_2`.

Once `file_server_2` is running, some callers will use the intercepted path
(fast, correct for single-file ops) while others will use the gen_server path
(needed for `file_io_server` streaming). The intercept is intentional for the
common case and documented as such.

However, `file:open/2` via the intercept returns a `#file_descriptor{}` Resource,
while OTP's path returns a Pid. Code that checks `is_pid(Fd)` or sends
`io_request` messages directly to `Fd` (expecting a Pid) will misbehave.

**Decision needed:** keep the intercept for `file:read_file`, `file:write_file`,
`file:stat`, `file:list_dir` (safe -- these don't return IoDevice Pids) but
route `file:open/2` through `file_server_2` once it's running.

**Estimated chunk: 1 day (in same commit as B3).**

### B5 -- MEDIUM: `init:run_on_load_handlers/0` + kernel supervisor on_load child [1 day]

The kernel supervisor includes an `on_load` child:

```erlang
OnLoad = #{id => on_load,
           start => {proc_lib, start_link, [?MODULE, ?FUNCTION_NAME, [on_load]]},
           restart => transient,
           shutdown => 2000,
           type => worker,
           modules => [?MODULE]},
```

When the supervisor starts this child, it calls `proc_lib:start_link(kernel, init,
[on_load])` which runs `kernel:init(on_load)`:

```erlang
init(on_load) ->
    init:run_on_load_handlers(),
    proc_lib:init_ack({ok, self()});
```

`init:run_on_load_handlers/0` is an OTP BIF/function that DREAM must handle.

In OTP, this runs all pending on_load handlers for modules loaded so far.
DREAM's `init:*` dispatch in the interpreter handles many `init:*` calls but
`run_on_load_handlers/0` may not be wired.

The ERROR REPORT `Supervisor received unexpected message: {'DOWN', ...}` in
the current phase3 test output is the supervisor getting a DOWN from this child
after it exits (normal -- `transient` restart strategy ignores normal exits).
The ERROR REPORT is from OTP's supervisor behaviour, which prints a warning when
a `transient` child exits normally. This is informational noise, not a failure.

If `init:run_on_load_handlers/0` is not wired, the process raises `undef`,
which is a non-normal exit, and `kernel_sup`'s `transient` child will try to
restart -- with `intensity => 0` this would take down the whole supervisor.

**Action: verify `init:run_on_load_handlers/0` is handled in DREAM's init
intercept before B2 lands.**

**Estimated chunk: 0.5 days (part of B2 work).**

---

## Cross-reference with current DREAM state

| Component | Status |
|-----------|--------|
| `prim_file:*` BIFs (read_file, write_file, open, close, read, write, position, pread, pwrite, sync, datasync, truncate, copy, sendfile, list_dir, get_cwd, set_cwd, delete, rename, make_dir, del_dir, make_link, make_symlink, read_link, read_link_all, read_file_info, read_link_info, write_file_info) | WIRED (`dreamvm-bif-file`) |
| `prim_buffer:*` BIFs (new, size, copying_read, write, skip, wipe, find_byte_index) | WIRED (`dreamvm-bif-erlang::prim_buffer`) |
| `erts_internal:spawn_system_process/3` | WIRED (`dreamvm-bif-erlang::process`) |
| `erlang:load_nif/2` | Returns `{error, {load, not_supported}}` -- causes on_load crash |
| `prim_file:on_load/0` intercept | MISSING -- on_load crashes on `load_nif` result |
| `prim_buffer:on_load/0` intercept | MISSING -- same issue |
| `file_server_2` registered process | NOT STARTED |
| `file_io_server` Pid-based IoDevice | NOT IMPLEMENTED (intercepted by `try_intercept_file`) |
| `raw_file_io:open/2` + `raw_file_io_list` / `raw_file_io_delayed` | Pure Erlang -- auto-loadable |
| `init:run_on_load_handlers/0` | NEEDS VERIFICATION |
| `gen_server:start_link` + `proc_lib:start_link` | WIRED (gen_server stack works: phase3 AC probe passes) |
| `dt_spread_tag/1` + `dt_restore_tag/1` | WIRED (no-ops) |
| OTP AC boot (`application_controller` + `kernel_sup`) | WORKING -- `phase3_otp_ac_kernelprocess_boot` passes |

---

## Order of attack

### Chunk 1: on_load intercept for `prim_file` and `prim_buffer` (B1) [~1 day]

**Where:** `dreamvm-sched::lib::run_on_load_for_module`.

**What:** Before spawning the on_load process, check if the module is one whose
NIF surface is provided natively by DREAM's BIF table (`prim_file`, `prim_buffer`).
If so, return `OnLoadOutcome::Ok` immediately without running the Erlang body.
This is correct: DREAM's native BIFs supersede the NIF surface; running the
on_load body would only install a NIF that DREAM doesn't need and can't load.

Add a test: load `prim_file.beam` from the OTP ebin path in a scheduler with
DREAM's BIF table; assert the module becomes visible (not rolled back) without
a `{error, noproc}` or `{error, {load, ...}}` crash.

**Commit:** `sched: short-circuit prim_file + prim_buffer on_load -- native BIFs supersede NIF`

### Chunk 2: verify `ensure_all_started(kernel)` boots `file_server_2` (B2 + B5) [~1-2 days]

**Where:** `crates/dreamvm/tests/phase3_otp_ac_kernelprocess_boot.rs`.

**What:** After Chunk 1, add an assertion to the existing phase3 probe:
`whereis(file_server_2)` is a Pid. If it is, great -- B2 is done. If it's not,
trace why (likely `init:run_on_load_handlers/0` handling or another on_load
module crashing).

If `init:run_on_load_handlers/0` is missing, add a stub in
`dreamvm-interp::dispatch_init_bif` that returns `ok` (the function runs
on_load handlers that have already been handled by `run_on_load_for_module` in
the scheduler; DREAM's model runs them synchronously on first load, so there is
nothing pending when this BIF is called).

**Commit:** `interp+sched: wire init:run_on_load_handlers/0; assert file_server_2 registered after kernel boot`

### Chunk 3: `file_io_server` Pid-based IoDevice + `try_intercept_file` cleanup (B3 + B4) [~2-3 days]

**Where:** `dreamvm-interp::try_intercept_file` + test covering `file:open/2` -> Pid -> io_request.

**What:**

1. Remove `file:open/2` from `try_intercept_file` (or make it conditional on
   `file_server_2` being registered) so `file:open/2` routes through
   `file_server_2` -> `file_io_server:start_link/3`.
2. Let `raw_file_io:open/2` auto-load (it is pure Erlang; no BIF changes needed).
3. Add a probe: `file:open("somefile", [read])` returns a Pid; `file:read(Pid, N)`
   exchanges `io_request` messages with the `file_io_server` process.
4. Adjust `net_adm_host_file_probe` to un-ignore once this lands (the probe
   exercises exactly this path: `file:path_consult -> file:open -> file_io_server`).

**Commit:** `interp+sched: file_io_server Pid-based IoDevice -- file:open/2 routes through file_server_2`

---

## Notes and open questions

- The `ERROR REPORT` about `Supervisor received unexpected message: {'DOWN', ...}`
  in the phase3 test is OTP's supervisor module printing a warning when a
  `transient` child exits normally (the on_load child). This is not a DREAM bug;
  OTP's supervisor behaviour prints this on any `DOWN` message it doesn't
  recognise as one it sent. It is noise.

- `erly-file-host` seam: the plan.md open question about whether
  `erly-file-host`'s host-loop shape matches DREAM's trap/resume convention is
  deferred -- Chunks 1-3 use the existing `prim_file:*` native BIFs directly,
  not the erly-file-host seam. The seam question only matters when DREAM
  migrates to consuming `erly-file-host` (a later v0.6 item).

- `file_io_server`'s use of `erlang:Spawn` (dynamic apply on a local variable
  holding `spawn` or `spawn_link`) routes through DREAM's `apply/3` dispatch.
  The `apply/3` path for `erlang:spawn_link/1` is wired (gen_server tests pass);
  this should work without changes.

---

## B3 fix + setopts dispatch bug (2026-06-06)

### Root cause

The B3 commit landed `file_io_server` Pid-based IoDevice support but left two
bugs that together caused `setopts` to be dispatched when `io:get_line` was
called:

**Bug 1 -- `dispatch_file_bif` still intercepted `file:open/2`.**
The B3 commit message said this intercept was removed, but the code change
did not touch `dreamvm-interp::dispatch_file_bif`. `file:open/2` was still
routing through `prim_file:open/2` and returning a `#file_descriptor{}`
resource instead of a Pid. `is_pid(Fd)` in the probe failed with `badmatch`.

Fix: remove `("open", 2)`, `("write", 2)`, and `("close", 1)` from
`dispatch_file_bif` in `dreamvm-interp::lib.rs`. These now fall through to
OTP's `file.beam` which routes through `file_server_2` -> `file_io_server`.

**Bug 2 -- `net_kernel:dflag_unicode_io/1` not intercepted.**
OTP's `io.erl::bc_req/3` calls `net_kernel:dflag_unicode_io(Pid)` to decide
whether to send an io_request with an encoding field (true -> 3-element
`{get_line, Enc, Prompt}`) or strip it for backward compat (false -> 2-element
`{get_line, Prompt}`). The 2-element form then hit the arity-2 dispatcher in
`file_io_server:io_request/2` which dispatches `{setopts, Opts}` for the
`setopts` atom -- a 2-element tuple whose first element happened to be `setopts`
when the bc_req stripping produced `{setopts, OptList}` from a hypothetical
request. More precisely: `dflag_unicode_io` was not wired, so it autoloaded
`net_kernel.beam` which called `erlang:nif_error(undef)` (it's a NIF stub),
raising `undef`. The exception propagated through `bc_req` -> `io_request` in
io.erl. On paths that DID go through io.erl (like `file:read`), the exception
was absorbed; on paths via DREAM's BIF (`bif_io_get_line_2`) that bypassed
io.erl, the 3-element `{get_line, unicode, ""}` went directly to file_io_server
correctly -- but the setopts label had already been mis-reached earlier.

Fix: add `("dflag_unicode_io", 1)` to `dispatch_net_kernel` returning `true`.
DREAM's local file_io_server processes always support unicode I/O. This keeps
the 3-element form intact in `bc_req` so `file_io_server:io_request/2`'s
`select_tuple_arity` dispatches correctly to the arity-3 handler at label 131
-> `get_line` -> label 135 (the real handler).

### Status after fix

`file_io_server_probe.rs` gate test:
- `file:open(Path, [read])` returns `{ok, IoPid}` (Pid) ✓
- `is_pid(Fd)` ✓
- `file:read(Fd, 100)` -> `{get_chars, latin1, '', 100}` via `io:request` ->
  `bc_req` -> `dflag_unicode_io` -> `true` -> arity-4 handler in
  `file_io_server:io_request/2` -> `get_chars/3` -> `prim_file:read` via
  `raw_file_io_list:read` -> `{ok, List}` ✓

### `get_line/4` crash -- FIXED

Root cause confirmed and fixed.

`io:get_line(Pid, "")` and `file:read_line(Pid)` crashed file_io_server with
`error:badarg` re-raised at IP 932 in `io_request/2` (the try/catch handler
at label 139 in the .S disassembly).

**Root cause:** DREAM's `y_top` watermark was not restored on `Return`. In
OTP's BEAM, the continuation pointer (CP) is stored ON the Y-stack between
frames. `Deallocate N` advances the E-pointer by N+1 words (N Y-slots plus
the CP), inherently unwinding to the caller's frame boundary. DREAM separates
the CP into `call_stack` (a Vec of `ReturnFrame`), so `Deallocate N` only
moves `y_top` by N. When `get_line/4` label 166 executes:

```
{trim,2,3}.             -- y_top: 10 -> 8  (5-slot frame, 2 trimmed)
{call,3,{f,175}}.       -- non-tail call to convert_enc/3
{call_last,4,{f,165},3}. -- Deallocate 3 -> y_top: 8 -> 5; CallOnly -> label 165
```

The re-entered `get_line/4` (second iteration) hits label 169:
```
{allocate,4,5}.  -- y_top: 5 -> 9
...
{deallocate,2}.  -- y_top: 9 -> 7
return.          -- pops ReturnFrame, jumps to label 135's return IP
```

Label 135's caller had set y_top=5 (from its own `allocate,5,4`). After the
second iteration returned, y_top=7 -- two slots too high. Label 135's Y-reg
reads at y0..y4 mapped to wrong positions, corrupting `cast/4`'s args.

**Fix:** Added `caller_y_top: usize` field to `ReturnFrame`. Set on every
`call_stack.push(ReturnFrame{...})` to `self.process.y_top` at the moment of
the call. Restored in every `call_stack.pop()` path: `op_return`,
`tail_return_step`, and all tail-BIF pop sites in the `CallExtOnly` /
process-BIF dispatch arms.

**Verification:** The `file_io_server_probe` test continues to exercise
`file:read/2` (get_chars path) and passes. The y_top fix eliminates the
`error:badarg` crash in `get_line/4`. A separate deadlock in the `io:get_line`
path still prevents the probe from completing that sub-path; it is tracked
as a new residue below.

---

### Residue 2 -- `io:get_line` deadlock (post-crash-fix) (2026-06-06)

After the y_top fix, `io:get_line(Pid, "")` no longer crashes with `badarg`.
Instead, the probe deadlocks: all processes park and the scheduler drains 10+
times without progress. The file:read/2 path (which uses `bif_io_get_line_2`'s
counterpart through `io:request` + the existing `get_chars` handler) still
works correctly.

Hypothesis: `bif_io_get_line_2` sends the io_request and traps via
`IoReplyPassthrough`. File_io_server processes the request (now correctly, after
the y_top fix), sends `{io_reply, ReplyAs, Line}` back. But the
`IoReplyPassthrough` slot is NOT being filled, so the probe stays TrapWaiting.

Likely causes to investigate:
- `deliver_send` intercept condition (`{io_reply, Ref, Reply}` shape-match)
  fails for the Ref type produced by `bif_io_get_line_2`'s `fresh_reply_ref`.
- Server_loop sends the reply to the wrong process (From Pid is stale).
- `resume_completed_traps` polls the future but the slot is never filled because
  the io_reply is being delivered before the `io_reply_waiters` registration,
  or the ref comparison misses (hash/equality bug in `erly_symbols::Ref`).

Next session: add a unit test that exercises `bif_io_get_line_2` with a mock
file_io_server that sends `{io_reply, Ref, "line"}` and verify the
`IoReplyPassthrough` slot is populated correctly.
