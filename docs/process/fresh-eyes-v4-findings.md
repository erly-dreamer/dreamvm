# Fresh-eyes v4 review -- findings

Date: 2026-06-06. Worktree branch:
`worktree-agent-a18aeac8a3f014b8b`, base SHA `5ebb27b7`.

Scope: ~70 commits since fresh-eyes v3 (~30 since Phase 12 grooming). The
sweep landed file_io_server B3 + the `file:open/2` intercept retirement
(commit `5ebb27b7`), `erl_prim_loader:set_primary_archive/4`, escript
unblockers (`init:get_plain_arguments`, `code:ensure_modules_loaded`,
`code:objfile_extension`, `init:script_id`), `file:consult/1` /
`file:copy/{2,3}` / `application_controller:get_env/{2,3}` intercepts,
`io:rows/0,1` + `io:columns/0,1`, `ets:info/{1,2}` returning `undefined`
for absent tables, `system_info/1` tuple-key dispatch, supervisor probes
(one_for_all, rest_for_one, simple_one_for_one), `gen_statem` all
callback modes, `crypto:exor/2`, expanded `erlang:decode_packet/3`,
native-record opcode stubs, `bs_test_tail2` + `bs_skip_utf16/32`, Cons
iterative Hash/Eq/Ord/Clone, GC HashSet root-set, BootExecutor
trap-waiting retry + receive-after timer pump, the v3 finding fixes
(F1, F2, F3, F4, F5, F10, F11, F12), and `ProcessBifCtx::for_test`
test-fixture cleanup.

Read-only review -- no source changed apart from this document. Findings
are sorted by severity within each section. Severity ladder: **critical**
(correctness bug observable on real OTP fixtures), **important** (latent
OTP-divergence or perf/wedge hazard reachable from production code),
**nit** (smell, documentation gap, low-impact divergence).

## Target 1 -- Multi-agent integration in `dispatch_file_bif` / `dispatch_runtime_bif` / BIF surface

I grepped every interceptor entry point and walked the dispatch order in
both call paths (CallExt at `lib.rs:8060-8120` and CallExtOnly at
`lib.rs:8842-8880`). The dispatch order is consistent across both paths
and the interceptors are mutually exclusive on `module_name` so there are
no fall-through races between agents' surfaces. `try_intercept_file`
short-circuits on `module_name != "file"` and `dispatch_runtime_bif`
re-routes `erts_internal:*` to `dispatch_erts_internal_bif` before
falling through to `dispatch_erlang_runtime_bif`. The arity check in
the async pread/pwrite preamble of `try_intercept_file` correctly
precedes the `consult` and `dispatch_file_bif` arms.

### No critical findings on the integration shape.

### F1 (nit) -- `erts_internal:scheduler_wall_time/1` reads from `vm_registries::current_or_fallback()` instead of `ctx.persistent_term_table`-style per-VM state

`crates/dreamvm-interp/src/dispatch/runtime_erts_internal.rs:71-98`. The
arm receives a `ctx: &mut ProcessBifCtx<'_>` (the per-VM state the v3
sweep migrated for), discards it with `let _ = ctx;`, and reads + writes
the wall-time flag through a thread-local fallback. The two surfaces are
not yet unified -- a future per-VM `scheduler_info` carrier on the ctx
would be the right home for this knob, and the current thread-local is
the kind of hidden global state the v3 migration aimed to eliminate.

Suggested fix (alignment, not correctness): when `ctx.scheduler_info`
gains a `wall_time_enabled` field (it currently has none), route through
it and retire the thread-local. Not blocking, but worth wiring before
a future multi-VM-in-process configuration surfaces an observable race.

## Target 2 -- file_io_server B3 wiring + `file:copy/{2,3}`

The retirement of `("open", 2)`, `("write", 2)`, and `("close", 1)` from
`dispatch_file_bif` (`crates/dreamvm-interp/src/lib.rs:2447-2643`) is
clean: those MFAs fall through to file.beam, which routes via
`file_server_2 -> file_io_server:start_link/3` and returns `{ok, Pid}`.
The downstream `file:read/2`, `file:read_line/1`, `file:position/2`,
`file:truncate/1`, `file:sync/1`, `file:datasync/1`, `file:advise/4`
are also not in `dispatch_file_bif`, so they fall through to the Pid +
io_request protocol cleanly.

The async pread/pwrite intercept in `try_intercept_file`
(`crates/dreamvm-interp/src/lib.rs:6791-6840`) correctly routes through
the prim_file BIFs with `BifReturn::Trap` handling. The `consult` arm
short-circuits before `dispatch_file_bif`.

### F2 (important) -- `file:copy/2` with Pid inputs raises `badarg` instead of running the io-loop

`crates/dreamvm-interp/src/lib.rs:2514-2563`. The copy/2 arm reads the
source by calling `delegate(bif_table, "read_file", &[source.clone()])`
which forwards to `prim_file:read_file/1`. `extract_path` in
`crates/dreamvm-bif-file/src/path.rs:29-50` only accepts binary, charlist,
atom, or nil; a `Repr::Pid` source falls through to badarg. The error
propagates as `Some(Err(badarg))` to the caller.

Since B3 (`file:open` returns a Pid), the common shape
`{ok, Src} = file:open(SrcPath, [read]),`
`{ok, Dst} = file:open(DstPath, [write]),`
`{ok, N} = file:copy(Src, Dst)` now hits this path. OTP's
`file:copy_int/3` runs an `io:get_chars` -> `io:put_chars` loop on the
two Pids and returns `{ok, BytesCopied}`. DREAM returns badarg.

The inline comment acknowledges this ("Fd-to-Fd copies are unsupported
(rare; would require sequential read/write loops on open handles)").
Pre-B3 this was unreachable because `file:open` returned a prim_file
resource and the io-loop never engaged; post-B3 a caller that opens both
files and copies between them sees a different shape than OTP.

Suggested fix: detect `Repr::Pid` in source and/or dest and delegate to
a fresh `file_io_pid_copy` helper that drives an `io:get_chars` /
`io:put_chars` loop via the existing io_request machinery. The loop is
short (one mailbox round-trip per chunk) and DREAM already has the slot
budget to run it. Alternatively, fall through to file.beam (which does
exactly this) -- but the v0.6 intercept set wants to bypass that gen_server
round-trip in the common-case filename-to-filename flow.

### F3 (important) -- `file:copy/3` with integer ByteCount returns `{error, unsupported}` instead of chunked copy

`crates/dreamvm-interp/src/lib.rs:2630-2637`. The /3 arm checks
`args[2]` for the atom `infinity` and delegates; for any integer
ByteCount it short-circuits with `{error, unsupported}`. OTP's
`file:copy/3` with an integer bound does a chunked io-loop up to that
many bytes. Callers that pass an integer limit see a different shape
than OTP.

Suggested fix: when ByteCount is an integer, slice the source bytes
returned by `prim_file:read_file/1` to `min(limit, len)` and then
write. Filename-to-filename copy with a byte limit is degenerate and
this implementation is enough. A Pid-input variant inherits F2's
io-loop fix.

### F4 (nit) -- `file:copy/3` arm has the entire copy/2 body inlined a second time

Same range as F3. The `("copy", 3)` arm's `infinity` branch re-implements
the read+write logic in 60 lines instead of calling a shared helper.
The two bodies share an exact shape (the same `Repr::Tuple(elems) if
elems.len() == 2` arm, the same atom-binding sequence, the same write
delegation). A `fn do_copy_full(source: &Term, dest: &Term, bif_table:
&BifTable) -> Result<Term, Exception>` helper would collapse both arms
to a single line and remove the `let _ = args2; // suppress unused
warning` workaround that betrays the duplication.

Suggested fix: hoist the read+write body into a helper and call it from
both `("copy", 2)` and the `infinity` branch of `("copy", 3)`.

## Target 3 -- escript path (`init:get_plain_arguments`, `init:script_id`, `code:objfile_extension`, `code:ensure_modules_loaded`)

Walking `init:get_plain_arguments` (`lib.rs:1785-1796`),
`init:script_id` (`lib.rs:1931-1935`), `code:objfile_extension`
(`lib.rs:3755`), and `code:ensure_modules_loaded` (`lib.rs:2973-3040`)
plus their test coverage at `lib.rs:15125-15320`:

`get_plain_arguments` correctly handles `None` init_args (returns `[]`),
empty plain_args (returns `[]`), single token, and multiple tokens in
source order. The implementation iterates `s.chars().rev()` into a
charlist of `i64` codepoints. `code:objfile_extension` returns
`".beam"` as a literal charlist, matching OTP. `code:ensure_modules_loaded`
walks the input list once for validation (rejecting non-atom elements and
improper tails with `badarg`), then runs `ensure_loaded` per module,
skipping already-loaded ones via `server.is_loaded(m)`. Error accumulation
into `[{Mod, nofile | badfile}]` matches OTP's `prepare_ensure/2`.

### F5 (important) -- `init:script_id/0` returns `{dream, "29"}` instead of `{"Erlang/OTP", "29"}`

`crates/dreamvm-interp/src/lib.rs:1931-1935`. The first tuple element
is the atom `dream`; OTP's `init.erl:1292` boot-script header is
`{script, {"Erlang/OTP", "29"}, _}` and `script_id/0` returns
`Sid = {"Erlang/OTP", "29"}` -- both elements are charlists.

The inline test
(`init_script_id_returns_two_tuple_with_otp_release_charlist`,
`lib.rs:15135-15164`) only asserts that elem[0] "is an atom" and
elem[1] is the charlist `"29"`, so the test pins DREAM's atom shape
rather than OTP's. Callers that pattern-match on `{Name, _OtpRel}`
where `Name` is treated as a charlist (`is_list(Name)`,
`string:equal(Name, "Erlang/OTP")`) will diverge. `test_server.erl:69`
discards Name (`{_, OtpRelease} = init:script_id()`) so the boot path
DREAM unblocks does not observe the divergence -- but any rebar3 / CT
helper that inspects the script name will.

Suggested fix: change `name_term` to `charlist_from_str("Erlang/OTP")`
and update the test to match. The branding-as-atom intent (`dream`
shows up somewhere) is better served by a separate `dreamvm:script_id/0`
or a `system_info` key, not by silently re-tagging an OTP-shaped tuple.

### F6 (nit) -- `init:get_plain_arguments` charlists are Unicode codepoints, not latin-1 bytes

`crates/dreamvm-interp/src/lib.rs:1785-1796` via `charlist_from_str`
(`lib.rs:2749-2755`). The function builds the charlist from
`s.chars()`, yielding Unicode scalar values. OTP's
`init:get_plain_arguments/0` returns
`bs2ss(request(get_plain_arguments))` (`init.erl:347`), where
`bs2ss/1` does `lists:map(fun bs2s/1, _)` -> `binary_to_list(B)`
(latin-1 byte expansion on the raw OS argv bytes).

For ASCII arguments the two are identical. For non-ASCII args (e.g.
a UTF-8 path with `é` -> `c3 a9` bytes) OTP returns
`[0xC3, 0xA9, ...]` (the raw bytes as integers) while DREAM returns
`[0xE9, ...]` (the Unicode scalar). escript script paths typically
go through `filename:absname`, which OTP processes as raw bytes; a
caller that round-trips the path through `list_to_binary/1` will get
different bytes.

Suggested fix: in `charlist_from_str`, encode each char as UTF-8 bytes
and push each byte as an integer (the latin-1 byte expansion the OS
argv shape requires). Or accept the divergence as cosmetic until a
real consumer (Phoenix release with non-ASCII install path) drives a
regression.

### F7 (nit) -- `file:consult/1` rejects expressions that OTP's `io:read` evaluates

`crates/dreamvm-interp/src/lib.rs:2757-2853` calls
`erly_erl_term::parse_terms(&bytes)` to parse the file. The parser
accepts atoms, integers, floats, strings, char literals, tuples,
lists, maps, binaries; it rejects variables and expressions
(per the doc-comment). OTP's `file:consult/1` (`file.erl:2272-2283`)
runs the file through `io:read/3`, which permits constant arithmetic
expressions (`1+2`), boolean/comparison ops in guards, and macro
expansion (when the file has `-include` / `-define` directives).

Typical `.app` / `sys.config` / `app.config` files are pure literal
forms, so this divergence is rare in practice. A `sys.config` like
`[{kernel, [{distributed, [{node, 'foo@host'}, ?TIMEOUT]}]}]` where
`?TIMEOUT` is macro-expanded would fail in DREAM and succeed in OTP.

Suggested fix: defer until a real consumer hits it. The investigation
doc for ct_run should track this as a known gap.

## Target 4 -- `set_primary_archive` code_path integration

`crates/dreamvm-interp/src/lib.rs:2345-2396` registers the archive bytes
on `ctx.code_path` (when present) and returns the `<app>/ebin` directory
list extracted from the zip. `CodePath::which`
(`crates/dreamvm-code-server/src/code_path.rs:325-353`) and
`read_module_bytes` (`code_path.rs:364-385`) both check the primary
archive on every path entry that prefixes the archive path -- the
virtual `<archive>/<app>/ebin` entries the caller adds via
`code:add_pathsa/2` resolve transparently. `CodeServer::ensure_loaded`
(`registry.rs:440-460`) routes through `read_module_bytes`, so the
autoload path is archive-aware.

### F8 (important) -- `CodePath::where_is_file` does not check the primary archive

`crates/dreamvm-code-server/src/code_path.rs:397-405`. The
`where_is_file/1` primitive walks the path dirs and tries
`std::fs::is_file(dir.join(filename))` -- it has no archive case.

`application:load/1` calls `code:where_is_file(AppName ++ ".app")` to
locate an application's `.app` resource before `file:consult`ing it
(this is the primitive that scopes the `code_server.erl::do_application`
flow). For an escript whose archive contains an app's `.app` file at
`<archive>/<app>/ebin/<app>.app`, `where_is_file` will return `None`
even though `read_module_bytes` for `<app>.beam` resolves correctly
from the same virtual path. The escript app-load path then fails.

Suggested fix: add a case-3 archive arm to `where_is_file` parallel
to the one in `which`. Reuse the `read_from_primary_archive` helper
with the filename in place of `<module>.beam`. Test fixture: a
fake-escript zip with a `<app>/ebin/<app>.app` resource and an
`application:load/1` smoke that asserts the resource resolves.

### F9 (important) -- `dispatch_erl_prim_loader::set_primary_archive/4` discards the registration when `ctx.code_path` is `None`

`crates/dreamvm-interp/src/lib.rs:2380-2395`. The `else` branch (no
code path configured) builds a temporary `dreamvm_code_server::CodePath`,
calls `set_primary_archive` on it for the side-effect of computing
`enumerate_archive_ebin_dirs()`, returns the dir list, and drops the
`CodePath` at function end. Subsequent calls find no archive registered.

This is unreachable from a real DREAM boot (`ctx.code_path` is always
present), so the practical impact is zero. The smell is that the branch
is dead-equivalent: the only observable effect is the returned ebin
dir list, which any caller has to follow up with `code:add_pathsa/2`
that would fail because there is no code path.

Suggested fix: drop the `else` branch and return `Some(atom("error"))`
when `ctx.code_path` is `None`. Or, if the unit-test convenience is
real, document why and rename the function to make the convenience
visible.

### F10 (nit) -- `enumerate_archive_ebin_dirs` allocates the full zip directory list on every `set_primary_archive` call

`crates/dreamvm-code-server/src/code_path.rs:494-512`. Each call opens
the ZIP archive, walks `file_names()`, and collects into a
`BTreeSet<String>`. For a 7 MB rebar3 archive this is microseconds.
Not a hot path; just noting for the perf-sweep that the resulting
`Vec<String>` could be cached on the `CodePath` itself the first time
the archive is registered, since the archive bytes are immutable.

Suggested fix: cache `ebin_dirs: OnceLock<Vec<String>>` alongside
the archive bytes; clear on `clear_primary_archive`. Wait for a
real perf complaint before paying the complexity.

## Target 5 -- BootExecutor `drive_until_exit` Drained retries (timer-pump + TrapWaiting)

`crates/dreamvm-sched/src/boot_executor.rs:414-523`. Two retry arms now
fire on `RunResult::Drained`:

1. **TrapWaiting retry** (lines 484-494): scan every process for
   `ProcessStatus::TrapWaiting`; if any exists, sleep 1 ms and continue.
2. **Timer pump** (lines 507-514): if `process_table.next_timer_deadline()`
   returns `Some(deadline)`, sleep until the deadline (capped at 60 s)
   and continue.

The slot budget (`DEFAULT_APPLY_SLOT_BUDGET = 1_000_000`) is the
wall-clock fallback; both retries consume one slot per iteration.

### F11 (important) -- `drive_until_exit` slot-budget interaction with the new retries pushes effective timeout to ~16 minutes worst-case

The retries each consume one slot but do real wall-clock work (sleep).
With the 60-s sleep cap, a `receive ... after 60000` could chew through
60 slots per minute -- 1 M slots / 60 = ~16,667 minutes (277 hours) of
wall-clock fallback. With the 1-ms TrapWaiting cap a stalled trap would
consume 1 M slots / 1000 slots/s = ~16 minutes of wall-clock.

For a healthy boot the retries fire only briefly (a few slots) and the
budget is unobservable. For a regression that wedges on `receive after
infinity` (no `next_timer_deadline`), the loop returns `Wedged`
immediately -- correct. For a regression that wedges on TrapWaiting
because a trap never completes (e.g. a tokio task that hangs on a
broken network), the loop quietly waits ~16 minutes before the slot
budget surfaces it. That is much longer than the previous behaviour
(immediate Wedged), and CI logs will show "the test hung" with no
diagnostic until the budget bound fires.

Suggested fix: track wall-clock elapsed in `drive_until_exit` and add
a `MAX_DRIVE_DURATION` (e.g. 60 s) that surfaces as
`DriveOutcome::Wedged` with a "exceeded wall-clock timeout" suffix on
the snapshot. The slot-budget bound stays as a separate guard against
runaway in-process compute. Two distinct guards for two distinct
regressions (compute loop vs stuck I/O / timer).

### F12 (nit) -- `drive_until_exit` Drained timer-pump arm does not check whether the parked process is the target

Same range. The timer-pump fires whenever ANY process has a pending
timer, not just the target driver. If a long-lived worker spawned by
the boot driver has parked on `receive after 60000` for a periodic
heartbeat and the target driver is itself wedged on a different
condition (no trap, no timer), the timer-pump will keep sleeping
until the worker's timer fires every 60 seconds and chewing slot
budget rather than surfacing the wedge.

The TrapWaiting check has the same property (any process, not target).

Suggested fix: restrict the retries to "the target is parked on a
condition that the retry can unblock" -- e.g. only pump if the target
is `Receiving` (will be woken when timer fires) or `TrapWaiting` (will
be woken when its specific trap completes). Other processes' timers
and traps are irrelevant to whether the target is making progress.

## Target 6 -- spot-check other landings since v3

### F13 (important) -- `erlang:decode_packet/3` ignores the `binary_form` distinction between `http`/`http_bin` and `httph`/`httph_bin`

`crates/dreamvm-bif-erlang/src/decode_packet.rs:271-275` and `:394-398`:
both `parse_http_request_line` and `parse_http_header` take a
`_binary_form: bool` argument that is never consulted. The HTTP packet
shapes are built with `Term(Repr::Binary(_))` unconditionally.

OTP's `erlang:decode_packet(http, ...)` returns method as an atom
(`'GET'` / `'POST'` / `'PUT'` / ...) for known methods, request-target
fields as charlists, and field-name atoms as atoms; `http_bin` returns
binaries for method (unknown methods always-binary), request-target
fields, and header field names (with known field-name atoms still
atoms). DREAM emits binaries for both forms.

This is a real divergence for the `http` non-binary form. Callers using
the `httph_bin` / `http_bin` variants (the common case for Cowboy /
Bandit / inets) observe a faithful binary shape. Callers using `http`
or `httph` (less common, older code) see binaries where OTP would emit
atoms / lists.

Suggested fix: thread `binary_form` through both parsers; for the false
case emit method/field as atoms (when known) or lists (when unknown),
and emit request-target / header values as charlists. Or: scope the
divergence to "DREAM only supports the `_bin` forms" and badarg the
non-bin forms loudly.

### F14 (nit) -- `erlang:external_size/2` with `{compressed, _}` returns the uncompressed length

`crates/dreamvm-bif-erlang/src/stdlib.rs:450-461`. The compressed arm
explicitly returns `base_bytes.len()` -- the uncompressed ETF length --
with the comment "we just return the uncompressed size as a conservative
upper bound." OTP returns the actual compressed length (it runs the
compression). For a caller sizing a buffer before encoding, the
conservative upper bound is safe. For a caller comparing
`external_size(T, [{compressed, 9}])` against
`byte_size(term_to_binary(T, [{compressed, 9}]))`, the two return
different values.

dets only calls `external_size/1`, so the dets boot path is unaffected.
The divergence is observable for any consumer that uses external_size
to negotiate compression.

Suggested fix: actually run `term_to_binary(_, [{compressed, level}])`
and return the result length. The cost is one zlib compress per call;
the BIF is rare enough not to matter on a hot path.

### F15 (nit) -- `Term`'s `Debug` impl recurses on `Repr::Cons` and can stack-overflow

`crates/dreamvm-term/src/term.rs:572`:
```
Self::Cons(cell) => write!(f, "Cons({:?}, {:?}, cell.0, cell.1)"),
```
The auto-derived `Debug` for `Box<(Term, Term)>` and the manual `Debug`
above both recurse through `cell.1`, the tail term. After commit
`862ff47b` made Hash/Eq/Ord/Clone iterative for long lists, Debug is
the only remaining stack-recursing trait method.

Production-mode `tracing::trace!` / `panic!` formats hit this path.
For a long-list panic (e.g. a Phoenix routing table assertion failure),
the panic handler's `{:?}` format spec re-overflows the stack -- the
process aborts mid-panic with no diagnostic. Lower severity than
H/E/O/Clone because dev-only, but worth fixing before the next probe
that prints a long list.

Suggested fix: extend the manual `Debug` for `Repr::Cons` to walk the
spine iteratively (collect heads into a `Vec`, format the terminal
tail last, render with a `... | Tail` suffix). Mirror the same shape
the iterative Clone uses.

### F16 (nit) -- `set_primary_archive` and `file:consult/1` intercepts do not auto-add the archive's ebin dirs to the code path

`crates/dreamvm-interp/src/lib.rs:2373` returns the ebin dir list but
does not call `path.add_pathz(_)`. OTP's `erl_prim_loader.erl`
`set_primary_archive/4` is symmetric -- it also just returns the list
and the caller (`escript:start/1`) does the `code:add_pathsa/2`. So
DREAM matches OTP here.

The smell: a caller that bypasses escript:start/1 and calls
`set_primary_archive` directly (e.g. a hand-rolled rebar3 boot
wrapper) has to know to follow up with `code:add_pathsa/2`. Document
this in the rebar3 investigation doc as a known gotcha.

No fix proposed; flagging for the documentation pass.

## Summary

Total: 16 findings (0 critical, 7 important, 9 nit).

Important: F2 (file:copy/2 with Pid inputs badarg), F3 (file:copy/3
integer ByteCount returns unsupported), F5 (init:script_id returns
atom 'dream' instead of OTP "Erlang/OTP"), F8 (CodePath::where_is_file
misses primary archive -- breaks application:load/1 on escript-packaged
apps), F9 (set_primary_archive discards registration when code_path is
None), F11 (drive_until_exit slot-budget interaction with retry sleeps
pushes effective timeout to ~16 minutes), F13 (decode_packet/3 ignores
http vs http_bin distinction -- emits binaries always).

Nit: F1 (scheduler_wall_time uses thread-local instead of per-VM ctx
state), F4 (file:copy/3 inlines copy/2 body verbatim), F6
(get_plain_arguments charlist is codepoints not latin-1 bytes), F7
(file:consult/1 rejects expressions OTP's io:read evaluates), F10
(enumerate_archive_ebin_dirs re-walks zip on every call), F12
(drive_until_exit timer-pump does not check whether target is the
parked process), F14 (external_size/2 compressed returns uncompressed
length), F15 (Term Debug recurses through Cons tail), F16
(set_primary_archive does not auto-add ebin dirs; OTP-faithful but
gotcha for hand-rolled callers).

Critical: none. The cross-agent merges land cleanly; the dispatch
ordering is consistent; the v3 finding fixes hold. The remaining hot
spots are observable-shape divergences on escript / dets / file_io
edge cases and the new BootExecutor retry budget interaction, none of
which are correctness-bugs on currently-driven workloads (acceptance
suite green, gate green at SHA `5ebb27b7`).
