# escript verification probe

<!-- STATUS: RESOLVED -->
<!-- CB-2 closed escript end-to-end. `dream escript` (+ the `escript` basename)
     runs all three script kinds -- source, precompiled-beam, archive (basename
     + `-escript main`) -- with stdout + exit code matching OTP-29.0.1. B1/B2/B3
     were already closed; CB-2 added the launcher + three substrate fixes
     (%%!-row splice, primary-archive ROOT module resolution, halt first-writer-
     wins) + launcher quiet mode. Covered by the differential test
     crates/dreamvm-cli/tests/dream_escript_run.rs. ONE residual divergence is
     documented below (run-past-halt) -- it is a drain-design property, not an
     escript bug, and does not affect the exit-code contract. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: RESOLVED**

CB-2 closed escript end-to-end. `dream escript <file>` (and the `escript`
basename symlinked to `dream`) runs OTP's own `escript.beam` (ADR 0012) and
matches OTP-29.0.1's `escript` on **stdout and exit code** across all three
classified script kinds:

| Kind | Path | Differential proof |
|------|------|--------------------|
| source | `escript:interpret/4` (`erl_eval`) | `dream_escript_runs_source_script_like_otp` |
| beam | `code:load_binary/3` | `dream_escript_runs_beam_script_like_otp` |
| archive, basename module | `set_primary_archive/4` + ROOT lookup | `dream_escript_runs_archive_script_basename_like_otp` |
| archive, `-escript main M` | `%%!` splice -> `init:get_argument(escript)` | `dream_escript_runs_archive_script_escript_main_like_otp` |

`escript:script_name/0` resolves identically
(`dream_escript_script_name_resolves_like_otp`).

The launcher is `main.rs::escript_erl_flags` + `parse_shebang_args`; the
substrate fixes and the launcher quiet-mode are detailed in
`docs/design/compat-binary-tree.md` (the `escript` Class-A entry). The B1-B3
blockers below were already closed before CB-2; they are kept as the
archaeological record of what the path needed.

## Residual divergence: run-past-halt (drain design, NOT an escript bug)

DREAM's `erlang:halt/N` (flush=true, the default) arms a *drain* that surfaces
the exit at run-queue quiescence rather than terminating the calling process
on the spot -- a deliberate design that lets still-runnable processes (e.g. the
shell printing `ok` after `q().`) flush their output before the VM exits. A
consequence: the *calling* process keeps executing past its own `halt` until
quiescence. A script whose `main` prints **after** `halt(N)` will emit that
output under DREAM where OTP (immediate halt) would not. CB-2 made the
**exit code** faithful via first-writer-wins on the halt arming
(`maybe_arm_halt_drain`), so a `halt(7)` is not clobbered by escript's trailing
`my_halt(0)`. The stdout-after-halt divergence is the remaining gap; closing it
requires terminating the calling process at the halt site (a broad scheduler
change touching the shell `q().` path and `init:stop`), out of CB-2 scope.
Tracked as a follow-on under the compat-binary / halt-semantics cluster.

---

**Date**: 2026-06-06 (B1-B3 analysis); 2026-06-13 (CB-2 resolution)
**Branch**: main (agent worktree)
**Verdict (2026-06-06)**: FAIL -- escript end-to-end does not pass under DREAM
**Verdict (2026-06-13)**: PASS -- CB-2 closed it; see the table above

---

## Why escript matters

escript is the entrypoint for rebar3, dialyzer, mix, ct_run, and most
BEAM CLI tooling. Working escript support means a large slice of the
ecosystem's developer tools become usable under DREAM without any code
changes to those tools.

---

## OTP escript entry-point semantics (from OTP source)

Reference: `~/github/erlang/otp/lib/stdlib/src/escript.erl`

The canonical invocation is:

```
erl +B -noshell -run escript start -extra /path/to/script.escript [args...]
```

`escript:start/1` (`escript.erl:413`) is the root. It:

1. Calls `init:get_plain_arguments/0` (`escript.erl:420`) to get
   `[File | Args]` from the `-extra` tail. These are the tokens after
   `-extra`; they are not parsed as flags.

2. Calls `parse_and_run(File, Args, EscriptOptions)` (`escript.erl:439`),
   which calls `parse_file(File, CheckOnly)` (`escript.erl:561`).

3. `parse_header(File, _)` (`escript.erl:597`) opens the file with
   `file:open/2`, reads lines with `io:get_line(Fd, '')` (note: `Fd` is a
   prim_file resource, not stdin), calls `file:position(Fd, cur)` to
   record byte offsets, and classifies lines as `shebang`, `comment`,
   `emu_args`, or source/beam/archive.

4. Depending on the file type, the script is either:
   - **beam**: loaded via `code:load_binary(Module, File, Bin)` and
     `Module:main(Args)` is called.
   - **source**: passed to `compile:forms/2` (in `compiler` app ebin)
     then `code:load_binary` then `Module:main(Args)`.
   - **archive**: handled by `erl_prim_loader:set_primary_archive/4`.

5. `run(Module, Args)` (`escript.erl:906`) calls `Module:main(Args)` and
   `erlang:halt(0)` on success.

6. On any exception, the catch block calls `io_lib:format/2`
   (`escript.erl:432`) before `my_halt(127)`.

---

## The escript probe

### hello.escript (text/source form)

```erlang
#!/usr/bin/env escript
%% hello.escript -- minimal probe for DREAM escript support
main(Args) ->
    io:format("hello from escript, args=~p~n", [Args]).
```

### Compiled equivalent (hello_escript.beam)

```erlang
-module(hello_escript).
-export([main/1]).

main(Args) ->
    io:format("hello from escript, args=~p~n", [Args]).
```

Compiled with OTP 29.0.1 `erlc`.

---

## Probe results

### Path 1: Module:main/1 directly (bypasses escript machinery)

```
dreamvm-cli run --pa $OTP/lib/stdlib-8.0/ebin \
    /tmp/hello_escript.beam "hello_escript:main/1" "[]"
```

**Result: PASS**

```
hello from escript, args=[]
ok
```

The module itself loads and runs. The BEAM bytecode execution path
including `io:format/2` works correctly for a pre-compiled script.

### Path 2: escript:start/1 (full escript machinery)

```
dreamvm-cli run --pa $OTP/lib/stdlib-8.0/ebin \
    --pa $OTP/lib/kernel-10.0/ebin \
    $OTP/lib/stdlib-8.0/ebin/escript.beam \
    "escript:start/1" "[]"
```

**Result: FAIL -- first failure mode**

```
error: runtime exception: ... value: Atom("undef") ...
synthetic_top_frame: (io_lib, format, "escript: Internal error: ~tp\n", [undef])
captured_stack: [
  {io_lib, format, ...},
  {escript, start, 1, [{ip, 623}]}
]
```

Decoding the stack:

- `escript:start/1` at ip=623 is `escript.erl:432`: the `_:Reason:Stk`
  catch arm calling `io_lib:format("escript: Internal error: ~tp\n", [Reason])`.
- `Reason` is `undef`, meaning something inside the `try` body threw
  `error:undef`.
- `io_lib:format/2` itself then raised `undef` (masking the original),
  because `io_lib` in turn called `code:ensure_modules_loaded/1` which
  is not intercepted in DREAM.

The masking was confirmed by calling `io_lib:format/2` directly:

```
dreamvm-cli run --pa $OTP/lib/stdlib-8.0/ebin \
    $OTP/lib/stdlib-8.0/ebin/io_lib.beam \
    "io_lib:format/2" "hello" "[world]"

error: runtime exception: ... value: Atom("undef") ...
synthetic_top_frame: (code, ensure_modules_loaded,
    [io_lib_format, io_lib_pretty, string, unicode])
captured_stack: [
  {code, ensure_modules_loaded, [io_lib_format, ...]},
  {io_lib, test_modules_loaded, 3, [{ip, 290}]},
  {io_lib, format, 2, []}
]
```

---

## Blockers ranked B1 -- B3

### B1 -- `init:get_plain_arguments/0` not intercepted

**Impact**: `escript:start/0` and `escript:start/1` call
`init:get_plain_arguments/0` (`escript.erl:420`) to retrieve the script
filename and user arguments from the `-extra` tail. DREAM's
`dispatch_init` (`dreamvm-interp/src/lib.rs`) intercepts many `init:*`
functions but not `get_plain_arguments`.

Without the intercept, the call falls through to `init.beam`, which
sends `{self(), get_plain_arguments}` to the registered `init` process
(`init.erl:347`). DREAM has no init process, so this raises `noproc`
or hangs.

DREAM also has no `-extra` -> plain-args storage. The `InitArgs` struct
(`lib.rs:114`) models named CLI flags (e.g. `-name`, `-sname`) but not
the plain-arguments list that `-extra` populates. `daemon_cmd.rs:219`
documents that `-extra` is recognised as a flag-parse terminator, but
the tokens after it are not stored anywhere that
`init:get_plain_arguments/0` could read.

**Fix surface**:
- Add `plain_arguments: Vec<String>` to `InitArgs`.
- Parse `-extra` tokens into `plain_arguments` in the daemon-cmd
  flags parser and in `run_as_erl`.
- Add `("get_plain_arguments", 0)` arm to `dispatch_init` that returns
  the stored plain arguments as an OTP charlist-list: `[[char()]]`.

**OTP reference**: `erts/preloaded/src/init.erl:344-347`
(`get_plain_arguments/0` + `request/1` body).

### B2 -- `code:ensure_modules_loaded/1` not intercepted

**Impact**: `io_lib:format/2` calls `io_lib:test_modules_loaded/3`
(`stdlib/src/io_lib.erl:345`) which calls
`code:ensure_modules_loaded([io_lib_format, io_lib_pretty, string, unicode])`
(`io_lib.erl:465`). DREAM intercepts `code:ensure_loaded/1` (singular,
one module) but not `code:ensure_modules_loaded/1` (plural, a list).
The call falls through to `code.beam`, which tries to contact
`code_server` gen_server -- not running in DREAM's single-shot path --
and raises `undef`.

This is the primary source of the masked error seen in the probe.
`io_lib` is a dependency of `escript`'s error-reporting path; it is
also called by essentially every OTP module that formats output. This
blocker affects not just escript but any module that uses `io_lib`
transitiviely.

**Fix surface**: Add `("ensure_modules_loaded", 1)` arm to
`dispatch_code` in `dreamvm-interp/src/lib.rs`. The implementation
iterates over the module list and calls the existing `ensure_loaded`
logic for each element. Return `ok` on success, `{error, [{Mod,Reason}]}`
on any failure (matching `code.erl:1319-1344`).

**OTP reference**: `lib/kernel/src/code.erl:1314-1344`
(`ensure_modules_loaded/1`); `lib/stdlib/src/io_lib.erl:462-466`
(`test_modules_loaded/3`).

### B3 -- `file:position/2` not intercepted; `io:get_line(Fd, Prompt)` file-fd path missing

**Impact**: `escript:parse_header/2` (`escript.erl:597-623`) reads the
script file using:

- `file:open(File, [read])` -- intercepted, returns a prim_file Fd.
- `file:position(Fd, cur)` (`escript.erl:608`) -- **not intercepted**;
  falls through to `file.beam` which tries to contact the
  `file_server_2` gen_server (not running), raising `undef`.
- `io:get_line(Fd, '')` -- intercepted as a BIF, but only routes to
  the calling process's group leader (`io_format.rs:1264`). When `Fd`
  is a prim_file resource (not an io_server pid), the routing is
  incorrect; the line read would come from stdin rather than the file.

Together these mean that even if B1 and B2 are fixed, `parse_header`
cannot read and classify the escript file correctly.

`file:position/2` is already implemented as `prim_file:position/2`
(`dreamvm-bif-file/src/dispatch.rs:222`) -- the `dispatch_file_bif`
wrapper (`dreamvm-interp/src/lib.rs:2305`) just needs a
`("position", 2)` case that delegates to it (same pattern as the
existing `("open", 2)` arm at line 2305).

For `io:get_line(Fd, Prompt)` where Fd is a prim_file resource: escript
uses this to read lines from the script file during header parsing.
OTP's `io.erl` sends the `{get_line, unicode, Prompt}` request to `Fd`
as an io_server. prim_file is not an io_server. A targeted intercept
that detects a prim_file-fd argument and reads a line via
`prim_file:read_line/1` (which is already in the BIF surface) would
unblock this case.

**OTP reference**: `lib/stdlib/src/escript.erl:597-623`
(`parse_header/2`); `lib/kernel/src/file.erl:1700-1730` (`position/2`
delegation to `prim_file`).

---

## Do existing intercepts help or hinder?

### `init:script_id/0` -- neutral

`init:script_id/0` (`lib.rs:1826`) returns `{dream, "29"}`. escript
does not call `script_id/0`; this intercept is for OTP test_server
compatibility. Does not help escript; does not hinder it.

### `init:get_argument/1` / `init:get_arguments/0` -- neutral

These are intercepted and work correctly. escript does not call them
directly, but other modules loaded transitively might (e.g. `peer.erl`
checks `-user`). These are correct and do not block the escript path.

### `file:open/2`, `file:close/1`, `file:read_file/1` -- partially helpful

These are intercepted via `dispatch_file_bif`. `file:open/2` and
`file:close/1` work and would satisfy two of parse_header's three file
calls. The missing `file:position/2` (B3 above) is the gap.

### `code:ensure_loaded/1` -- helpful for single modules, insufficient

This intercept correctly handles single-module loads (B2). The plural
`code:ensure_modules_loaded/1` is the missing counterpart.

---

## Summary: what it would take to reach escript end-to-end

In fix order:

1. **B1**: Store `-extra` tokens as `plain_arguments` in `InitArgs`;
   add `("get_plain_arguments", 0)` to `dispatch_init`. This unblocks
   `escript:start/1`'s first call.

2. **B2**: Add `("ensure_modules_loaded", 1)` to `dispatch_code`.
   This unblocks `io_lib:format/2` and all OTP stdlib output.

3. **B3a**: Add `("position", 2)` to `dispatch_file_bif`. This
   unblocks `parse_header`'s byte-offset tracking.

4. **B3b**: Intercept `io:get_line(Fd, Prompt)` for prim_file-fd
   devices by routing to `prim_file:read_line/1`. This is the
   line-reading primitive escript uses to classify the script header.

Beyond these four changes, the source-mode escript path (`compile:forms`)
requires `compile.beam` (from `compiler` app ebin) and `erl_lint`,
`erl_parse`, `erl_eval` (from `stdlib`) to be loadable and runnable --
a larger surface, but not requiring new intercepts if the code path
includes the OTP compiler ebin.

The beam-mode escript path (pre-compiled `.beam`) only requires B1-B3
and `code:load_binary/3` (already intercepted), making it the shorter
path to a working escript for tooling like rebar3 that ships pre-compiled
BEAM files inside an escript archive.
