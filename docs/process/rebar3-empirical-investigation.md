# rebar3 empirical investigation

<!-- STATUS: PARTIAL -->
<!-- All items marked [CLOSED] in the "Cliff summary" table are confirmed
     closed: set_primary_archive, file:consult, compile:file/2,
     beam_lib:chunks + .app write/consult + DAG term_to_binary, phash/2,
     and the run_aux/2 {badmatch,undefined} (erl_prim_loader:read_file/1
     archive serving). `dream escript rebar3 version` runs to completion
     (rebar 3.25.1 on Erlang/OTP 29).
     Remaining open: a PERF cliff (intra-module opcode throughput +
     cons-spine clone cost, now ~12s for `version` post-O(1)-call-win),
     open_port use_stdio (cliff 5), inets/httpc for online dep fetch
     (cliff 6), io_server Phases B-D for rebar3 shell (cliff 7, Phase C
     landed but interactive REPL may need more work), zip compressed mode
     (cliff 9). Verified current for the open items. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: PARTIAL (verified current for open items)**

## Empirical re-run 2026-06-14 (OTP 29.0.1, bundled OTP-29 rebar3 3.25.1)

Ran the actual OTP-29 rebar3 escript on both VMs (C BEAM `escript` vs
`dream escript`) and diffed output / artifacts / exit codes. Follow-up
2026-06-15: **rebar3 now compiles a generated library project on DREAM**.
The `dream escript` launcher itself is faithful.

| Command | C BEAM | DREAM | Gap |
| ------- | ------ | ----- | --- |
| `rebar3 version` | `rebar 3.25.1 ...` exit 0 | identical, exit 0, ~2.7s | none (perf cliff much improved: ~90s->~12s->~2.7s as dispatch work landed) |
| `rebar3 new lib mylib` | 6 files, exit 0 | **6 files, exit 0** (offline AND online; working drop-in as of 2026-06-15 slot-3) | GAP-R1 + GAP-R3 RESOLVED; the boot-driver-drain blocker CLOSED by the spawn-port drain fix (see below). GAP-R4's code path is fixed as of 2026-06-15; full artifact diff rerun pending. |
| `rebar3 compile` (generated `mylib`) | 3 artifacts, exit 0 | verifies dependencies, analyzes applications, compiles `mylib`, exit 0 | none (GAP-R2 closed 2026-06-15) |

## `rebar3 eunit` + `rebar3 ct` RUN END-TO-END 2026-06-20

The test-runner half of the toolchain now works on DREAM, matching OTP
29.0.1 byte-for-byte. A tiny hand-written project (`rebar.config` +
`.app.src` + a module + an eunit suite with `?assert`/`?assertEqual`/
`?assertError`) ran on both VMs:

| Command | C BEAM | DREAM | Gap |
| ------- | ------ | ----- | --- |
| `rebar3 eunit` (green) | `3 tests, 0 failures`, exit 0 | identical | none (after the two fixes below) |
| `rebar3 eunit` (1 failing `?assertEqual`) | failure block + `4 tests, 1 failures`, exit 1 | identical block (expected/got diff + `{file,line}` with `test/` path intact) + same exit code | none |
| `rebar3 ct` (2 cases) | `All 2 tests passed.`, exit 0 | identical headline, exit 0 (DREAM prints extra `Testing lib.myapp:` progress lines -- cosmetic CT log verbosity, not a correctness gap) | none material |

Two real BEAM-compat divergences were found and FIXED to get there.

### GAP-R5: `re:run` over-reports trailing non-participating capture groups [RESOLVED 2026-06-20]

**First blocker for `rebar3 eunit`.** `rebar_utils:version_tuple/1`
(`apps/rebar/src/rebar_utils.erl:556`) runs
`re:run(OtpRelease, "R?(\\d+)B?.?-?(\\d+)?.?-?(\\d+)?", [{capture, all, list}])`
and pattern-matches the result-list arity to pick a `{Maj,Min,Patch}`
clause. For the OTP release string `"29"` only group 1 participates, so OTP
returns `["29","29"]` (matches the 2-element clause -> `{29,0,0}`). DREAM
returned `["29","29",[],[]]` (4 elements -> the 4-element clause ->
`list_to_integer([])` -> **`badarg`**, crashing `rebar_core` before any test
ran).

Root cause: PCRE2 (and thus OTP `re`) size the captured-group list at
`1 + the highest-numbered group that participated`; a trailing optional group
that did not participate is dropped entirely (NOT emitted as `[]`/`<<>>`/
`{-1,0}`). A non-participating group *below* a higher participating group is
still emitted as the unmatched placeholder. DREAM's `fancy_regex`-backed
`build_captures_term` iterated `0..caps.len()` for the `all`/`all_names`/
`all_but_first` specs, leaking trailing slots. Fix
(`dreamvm-bif-erlang/src/re.rs`): bound those loops by
`participating_group_count(caps)` = `1 + highest set group`. Explicit
index-list captures (`{capture,[N],_}`) still honour out-of-range indices as
placeholders -- truncation is only for the `all`* modes. Regression:
`re_differential_sweep::run_trailing_nonparticipating_groups_truncated`
(OTP 29.0.1 oracle, list/binary/index variants + the exact version_tuple
shape).

### GAP-R6: `io:put_chars/1` wrote to host stdout instead of the caller's group leader [RESOLVED 2026-06-20]

**Surfaced once eunit ran: a spurious empty `Output:` line in the failure
block.** eunit's `eunit_proc:run_test/1` re-emits each test's captured output
via `io:put_chars(Output)` to a personal capturing group leader; the
insulator buffers it and reports it as the test's `output`. For a test with
no output OTP captures `[<<>>]` (one `put_chars` of an empty binary, encoded),
which rebar3's `eunit_progress:print_failure_output(_, [<<>>], _) -> ok`
suppresses. DREAM's `io:put_chars/1` was hard-wired to host stdout (a
documented v0.5 deferral) -- it neither routed to the custom GL nor encoded
the payload, so eunit captured `[]`, missed both suppression guards, and
printed `Output:` (twice, empty).

Fix (`dreamvm-bif-erlang/src/io_format.rs` + `process.rs`): `io:put_chars/1`
is now `wants_process` and resolves the caller's group leader exactly like
`io:format/1`. A custom (non-self) GL gets a `{io_request, From, ReplyAs,
{put_chars, unicode, Binary}}` message (empty iolist encodes to `<<>>`);
GL == self fast-paths to stdout. OTP source: `lib/stdlib/src/io.erl`
`put_chars/1 -> put_chars(default_output(), Chars)` /
`request(Pid, {put_chars,Enc,Chars}) -> {put_chars,Enc,Binary}`. Regressions
(`dreamvm-bif-erlang/tests/process_bifs.rs`):
`io_put_chars_1_routes_to_custom_group_leader_as_binary`,
`io_put_chars_1_empty_iolist_encodes_to_empty_binary`,
`io_put_chars_1_self_group_leader_fast_paths_to_stdout`.

End-to-end differential (heavy, `#[ignore]`):
`dreamvm-cli/tests/integration.rs::dream_rebar3_compile_and_eunit_matches_otp`
(`cargo test -p dreamvm-cli -- --ignored dream_rebar3`). This is the Erlang
equivalent of the `dream_mix_test_exunit_suite_matches_otp` flow.

Note: `io:put_chars/{2,3}` with an atom device of `standard_io`/`user` still
collapse to stdout via `classify_device` rather than resolving the GL; not
exercised by the rebar3/eunit path. A future consumer that needs GL routing
through the explicit-device arity-2/3 forms would extend `classify_device`
the same way -- noted, not a current gap.

### GAP-R6b: `io:format/3` to a registered io_server name wrote to stdout [RESOLVED 2026-07-05]

**Surfaced under `rebar3 ct` on a failing suite (#175a).** A failed CT case
prints an extra `ct_error_notify` separator block (`ct_framework.erl:1004`
`io:format(?def_gl, ...)` where `?def_gl` is the registered atom
`ct_default_gl`). OTP suppresses it from stdout: rebar3's quiet worker
(`rebar_prv_common_test:run_test_quiet/1`) does
`file:open(".../ct.latest.log", [write])` + `group_leader(F, self())`, so
`ct_util` inherits the file io_server as its GL, `ct_default_gl`'s parent GL
is that file server, and the block lands in `ct.latest.log`. DREAM instead
printed it to stdout because `io:format/3`'s `classify_device` sent any atom
device that was not `standard_io`/`standard_error`/host-sentinel to
`Device::Stdout` -- a registered io_server NAME (`ct_default_gl`) was never
resolved via `whereis`. (Every OTHER framework-log line already reached
`ct.latest.log`; only the atom-device `io:format(ct_default_gl, ...)` leaked.)

Fix (`dreamvm-bif-erlang/src/io_format.rs`): `io:format/3` + `io:fwrite/3` now
resolve a registered atom device (other than the `standard_io` GL alias and the
`standard_error`/host fast-path atoms) via `whereis` and route it through the
same function-form `format_to_io_pid` path as an explicit pid device -- OTP
`io.erl` `request(Name) -> request(whereis(Name))`. `ct_default_gl` then relays
the io_request to its parent (file) GL, so the block reaches `ct.latest.log`,
not stdout. Regression:
`dreamvm-bif-erlang/tests/process_bifs.rs::io_format_3_to_registered_io_server_forwards_io_request`.
End-to-end: `rebar3 ct` on a two-case pass/fail suite now byte-matches OTP's
stdout (separator block suppressed; block routed to `ct.latest.log`).

### `rebar3 new` UNBLOCKED 2026-06-15 (slot-3): spawn-port drain

The "run queue drained while boot driver still alive" blocker (the previous
`rebar3 new` failure) was **the spawn-port message-delivery gap in
`dreamvm-sched`'s boot executor**, not a zlib or launcher issue. Root cause:
`BootExecutor::drive_until_exit` (the `-s`/`-eval`/`-run` boot path that runs
rebar3's escript) drains port messages at the top of each `run_one`, but its
`RunResult::Drained` arm only retried for `TrapWaiting` processes, far-off
`receive...after` timers, and in-flight socket deliveries, not for a process
parked on a `{spawn,Cmd}` port `receive`. So when rebar3's `rebar_utils:sh/2`
(`open_port({spawn,Cmd},[...use_stdio...])` + blocking receive) parked and the
run queue drained, the executor declared the run wedged before the tokio port
reader thread ever got a slot to deliver `{data,_}`/`{exit_status,_}`.

**Fix (`dreamvm-sched/src/controllers/boot_executor.rs`):** the `Drained` arm
now also retries (1 ms sleep, bounded by the 30s `RETRY_SLEEP_BUDGET_MS`) when
`!port_table.is_empty()`. An open port plus a drained queue means an in-flight
delivery, so re-drain rather than wedge. Mirrors the existing trap-waiting and
socket-delivery retries; the main `Scheduler::run` loop already had this via its
`data_notify`-driven idle park. Differential repro (red-before-green): a real
`erlc`-compiled `.beam` opens `{spawn, "echo dreamvm_port_live"}` + receives
`{exit_status,0}`, driven through the real `BootExecutor`; pre-fix it
`exit(port_wedged)` at the 10s receive timeout, post-fix returns `ok`
(`dreamvm-sched` test `boot_process_blocking_on_spawn_port_is_woken_not_wedged`).

With the boot-executor fix, `dream escript rebar3 new lib mylib` produces all
6 files (exit 0) both offline and online; 5/6 byte-match C BEAM in the slot-3
artifact run. The recorded diff was **GAP-R4**: the LICENSE author line was
empty (`Copyright 2026, <>`) where C BEAM had the git-config author, because
rebar3 string-matches `os:cmd` output and DREAM's `{spawn,Cmd}` port delivered
data as a binary even in list mode. The code path is now fixed by retaining
the port's `binary` option and encoding default-mode data as a byte list in
scheduler delivery. A fresh `rebar3 new` artifact diff should be recorded
before deleting the historical residual.

## Re-validation 2026-06-15 (post-GAP-R1 fix; slot-4)

Re-ran the ladder on both VMs (C BEAM `escript` vs `dream escript`) against the
pinned OTP-29 rebar3 3.25.1
(`~/.local/share/mise/installs/elixir/1.20.0-rc.6-otp-29/.mix/elixir/1-20-otp-29/rebar3`).

- **`rebar3 version`** -- still green, byte-identical, exit 0 on both.
- **`rebar3 new lib mylib`** -- GAP-R1 (`bad_crc`) is GONE: the inflate
  truncation no longer corrupts the zip template, so the CRC check passes. But
  reading the template archive now triggers a NEW panic, **GAP-R3** (see below):
  `prim_zip` feeds the *same* `zlib` inflate stream multiple `inflate/2` chunks
  (one per member, no reset between), and `decompress_with_dec`'s per-call offset
  uses the decoder's *cumulative* `total_in()` -- so the second chunk indexes
  `&input[offset..]` with `offset > input.len()` and panics. The BIF-panic
  isolation surfaces it as `error:rust_panic`; rebar3 catches it ("Uncaught
  error in rebar_core") and writes no files. So `rebar3 new` is unblocked from
  GAP-R1 but re-blocked by GAP-R3.
- **`rebar3 compile`** (generated `mylib`, `REBAR_OFFLINE=1`) is green as of
  the 2026-06-15 follow-up: verifies dependencies, analyzes applications,
  compiles `mylib`, exit 0. The old GAP-R2 `{badfun,"<appdir>"}` was the
  CallFun2 autoload retry ordering bug described below.

### GAP-R3 (crate `dreamvm-bif-erlang`): reused inflate/deflate stream offset panic [RESOLVED 2026-06-15, slot-2]

**`zlib:inflate/2` (and `zlib:deflate/2`) on a REUSED stream panics:
`range start index N out of range for slice of length M`.** Fed two chunks to
one `zlib` stream without an intervening `inflateReset`,
`zlib_mod::decompress_with_dec` computes the per-call input offset from the
decoder's CUMULATIVE `dec.total_in()` (which spans the stream's whole lifetime,
not just this call's `input`). On the second chunk `offset = total_in()` exceeds
the new `input.len()`, so `&input[offset..]` panics. The same cumulative-offset
bug exists in the deflate helpers `compress_all_with_enc` (`enc.total_in()`,
line ~1291) and `compress_sync_flush` (line ~1326) for reused encoders.

Minimal differential repro (raw-deflate one payload, inflate it back in two
chunks on a single stream, no reset):

```erlang
go() ->
    P = list_to_binary(lists:duplicate(20000, $a)),
    C = raw_deflate(P),
    Z = zlib:open(), ok = zlib:inflateInit(Z, -15),
    Half = byte_size(C) div 2,
    <<A:Half/binary, B/binary>> = C,
    O1 = iolist_to_binary(zlib:inflate(Z, A)),
    O2 = iolist_to_binary(zlib:inflate(Z, B)),   %% PANIC here on DREAM
    zlib:close(Z),
    io:format("total=~p ok=~p~n",
              [byte_size(O1)+byte_size(O2), iolist_to_binary([O1,O2]) =:= P]).
raw_deflate(Bin) ->
    Z = zlib:open(),
    ok = zlib:deflateInit(Z, default, deflated, -15, 8, default),
    Out = iolist_to_binary([zlib:deflate(Z, Bin), zlib:deflate(Z, <<>>, finish)]),
    zlib:close(Z), Out.
```

C BEAM: `total=20000 ok=true`. DREAM: panics at `zlib_mod.rs:1379`
(`range start index 23 out of range for slice of length 19`), surfaced as
`error:rust_panic`. **rebar3 hits this via `prim_zip`'s multi-member inflate.**

**Fix recipe (sibling-owned, `dreamvm-bif-erlang`):** in
`decompress_with_dec` / `compress_all_with_enc` / `compress_sync_flush`, capture
`let consumed_before_call = dec.total_in() as usize;` (resp. `enc`) at entry and
index by the DELTA: `offset = dec.total_in() as usize - consumed_before_call;`.
The GAP-R1 flush-loop fix (break on codec progress, not input exhaustion) stays
correct; this only corrects the per-call offset on a reused stream.

**RESOLVED 2026-06-15 (slot-2).** Applied the cumulative -> delta fix to all
three helpers. Validating the deflate analog surfaced a *companion*
BEAM-compat divergence: `bif_zlib_deflate_3` routed `sync`/`full` flush through
`compress_all_with_enc` (which uses `FlushCompress::Finish` and CLOSES the
stream every sync); OTP `deflate(Z, Data, sync)` keeps the stream open so
successive sync chunks form ONE inflatable stream. Re-routed `Sync | Full` to
`compress_sync_flush` (`FlushCompress::Sync`) to match OTP. Differential proof
(red-before-green, OTP 29.0.1 oracles, real `zlib:` path):
`zlib_mod::tests::reused_inflate_stream_matches_otp_no_offset_panic`
(`tests/oracles/zlib_inflate_reuse.txt`, SPLIT + MEMBERS shapes) and
`reused_deflate_stream_matches_otp_no_offset_panic`
(`tests/oracles/zlib_deflate_reuse.txt`). The SPLIT inflate call panicked
`range start index 22 out of range for slice of length 19` pre-fix; passes
after. `cargo test -p dreamvm-bif-erlang` green both default and
`--features dreamvm-term/unsafe-arena`; GAP-R1 boundary tests still green.

**rebar3 new e2e (post-GAP-R3, 2026-06-15).** `dream escript rebar3 new lib
mylib` no longer panics in `zlib` -- the zip-template archive read proceeds
past the inflate path. It now advances to a NEW, non-zlib blocker:
`error: ... run queue drained while boot driver still alive` (exit 3), a
boot-driver / scheduler liveness fault involving a `#Port<0.1>` (the live-proc
dump shows a Port `{data, ...}`/`closed` message pair). This is interp/sched
tier, NOT `dreamvm-bif-erlang`. So `rebar3 new` does NOT yet produce its 6
files, but GAP-R3 (the zlib offset panic) is fully closed; the remaining
blocker is a separate GAP to be filed for the interp/sched owner.

- **GAP-R1: `zlib:inflate/2,3` truncates at ~4096 B. [RESOLVED]**
  `dreamvm-bif-erlang::zlib_mod::decompress_with_dec` broke the inflate
  loop on `offset >= input.len()` (all input consumed) but `flate2`'s
  `decompress_vec` returns `Status::Ok` (not `StreamEnd`) when the
  output buffer fills before the stream ends -- zlib still has buffered
  output. (The buffer is `max(4096, compressed_len*4)`; for rebar3's
  tiny compressed templates that is the 4096 floor.) Minimal differential
  repro: raw deflate then inflate of 5400 bytes -- C BEAM returns 5400 B,
  DREAM returned 4096 B. rebar3's `new` provider reads templates via
  `zip:foldl`/`prim_zip` -> `zlib:inflate(Z, Compressed)` with
  `inflateInit(Z, -?MAX_WBITS)` (`zip.erl:2452`, `prim_zip.erl:207`), so
  the truncated bytes failed the archive CRC check -> `bad_crc`.
  **FIX:** the inflate loop now terminates on codec *progress*, not input
  exhaustion -- break only on `Status::StreamEnd` or when neither
  `total_in` nor `total_out` advances; otherwise reserve more output and
  call `decompress_vec` again to flush zlib's buffered output even with
  input exhausted (matches OTP `zlib:inflate`'s flush loop,
  `zlib_nif.c` `zlib_codec` / `zlib.erl`). Validated by a red-before-green
  OTP 29.0.1 differential at sizes 19/4095/4096/4097/5400/100000/1048576
  (`zlib_mod::tests::inflate_boundary_sizes_match_otp_no_truncation`,
  oracle `tests/oracles/zlib_inflate_boundary.txt`) plus a chunked-path
  regression guard (`safe_inflate_chunked_reassembles_large_stream`).
  Every size > buffer failed pre-fix (100000 truncated to 20496). The
  chunked `safeInflate` path was already correct and is preserved.
- **GAP-R2: `rebar3 compile` -> `{badfun,"<appdir>"}`. [CLOSED
  2026-06-15]** After R1 was bypassed (project pre-built under C BEAM),
  `compile` cleared install_deps/lock/compile-provider/hooks and failed during
  "Analyzing applications..." with the app-dir string raised as a `badfun`.
  The final root cause was direct `CallFun2` autoload re-entry mutating the
  fun register too early: `dispatch_call_fun_term` wrote the closure env into
  `X[arity..]` before resolving the closure owner module. An autoload request
  re-ran the same instruction with `X[1]` holding env[0], the captured app-dir
  string. The fix resolves the target module, including any autoload request,
  before laying out env registers. Regression:
  `call_fun2_autoload_preserves_fun_register_before_retry`.

  Earlier hypotheses were chased to ground:
  - **`fun erlang:apply/2` via `call_fun` (real bug, fixed).** `erlang:apply/
    {2,3}` are interp intercepts, not registered BIFs; `dispatch_call_fun_term`
    looked them up in the `BifTable` only, so a captured `fun erlang:apply/2`
    invoked as a variable fun (the pool's `WorkF(Task, WArgs)`) raised
    `error:{badfun, fun erlang:apply/2}`. The call_fun branch now routes
    apply/{2,3} through `try_intercept_apply{2,3}`. Pinned by
    `crates/dreamvm-interp/tests/parallel_pool_apply.rs` (red-before-green).
    This was not the rebar3 first-blocker: the app-dir badfun fired before the
    pool ran.
  - **`erlang:raise/3` was not truncating (hypothesis refuted).** Verified
    verbatim round-trip of an auto-generated captured stack
    (`crates/dreamvm-interp/tests/raise_reraise.rs`). The single-frame
    crashdump was the `{badfun, ...}` propagating UNCAUGHT past
    `rebar_core:do/2`'s `catch error:undef:Stack` (a badfun is not an undef).
  - **Actual first-blocker was a state-dependent `{badfun, "<appdir>"}` in
    `lists:-filter/2-lc$^0/1-0-/2`** from `rebar_compiler_erl:context/1`'s
    `lists:filter(fun(D) -> ec_file:is_dir(filename:join(OutDir, D)) end,
    SrcDirs)`. The closure captures `OutDir` (env_len=1) and is built
    correctly, but the first call's autoload retry reread the env string from
    the fun register. The trigger was retry ordering, not the closure or
    list-filter logic alone.

GAP-R1, GAP-R2, and GAP-R3 are RESOLVED. Re-validated 2026-06-15:
`rebar3 new` emits all 6 files, and `rebar3 compile` on the generated library
verifies dependencies, analyzes applications, compiles `mylib`, and exits 0.
The previously documented rebar divergence was GAP-R4, the `{spawn, Cmd}` port
list-mode encoding gap that left the generated LICENSE author blank. Its code
path is now fixed; a fresh `rebar3 new` artifact diff should confirm the
LICENSE byte-match before the historical residual is removed.


Five of nine cliff items are confirmed closed (see [CLOSED] tags in the
"Cliff summary" table). The `{ok, rebar3_loaded}` live probe is green.
The open items are `open_port use_stdio`, `inets/httpc` online fetch,
interactive `rebar3 shell` REPL, and `zip` compressed mode. They remain
accurate forward-looking work. The io_server Phase C input BIFs (io:get_line
etc.) have landed, which may have partially closed cliff 7; a fresh `rebar3
shell` probe would confirm. Use this doc as the current rebar3 cliff map.

**CB-2 live re-probe (2026-06-13).** `dream escript ~/.local/bin/rebar3
version` now launches rebar3 *end-to-end into its own code*: the escript
archive boot (`escript:start/0` -> `set_primary_archive/4` -> `escript:run/2`
-> `rebar3:main/1` -> `rebar3:run/1` -> `rebar3:init_config/0`) runs, with two
erlexec-injected-flag gaps closed along the way (`-home` injection unblocked
`rebar_dir:home_dir/0`'s `{ok,[[Home]]} = init:get_argument(home)` hard match).
The next two cliffs were BIF/code gaps, not escript/launcher gaps:

- **`erlang:phash/2` undefined. [CLOSED 2026-06-13]** `rebar_state:new/1`
  builds a `dict`; `dict:store/3` -> `dict:get_slot/2` -> `erlang:phash(Key,
  Slots)`. DREAM had `erlang:phash2/{1,2}` but not the legacy `erlang:phash/2`.
  Implemented as a `#[bif]` in `dreamvm-bif-erlang` (`src/phash2.rs`, the
  `make_hash` section) -- a bit-for-bit reproduction of OTP's legacy
  `make_hash` (`erts/emulator/beam/erl_term_hashing.c`) with the `phash_2`
  range wrapper (`bif.c`: `1 + make_hash(T) rem Range`, 1-based; the `2^32`
  special case returns `make_hash(T) + 1`). Differential proof:
  `crates/dreamvm-bif-erlang/tests/phash_oracle.rs` asserts the exact values
  OTP-29.0.1 returns across atoms / small+big ints / floats / tuples / lists /
  binaries / maps / pids / the rebar3 dict key shapes (`rebar3`,
  `{default_formatters, []}`). `phash2` is verified non-regressed.

- **`{badmatch,undefined}` in `rebar3:run_aux/2`. [CLOSED 2026-06-13]** With
  `phash/2` landed, rebar3 cleared `init_config/0` and `dict:store/3`
  end-to-end and reached `rebar3:run_aux/2`, where it raised
  `{badmatch,undefined}` (stack `[{rebar3,run_aux,2},{rebar3,main,1},
  {escript,run,2},{escript,start,1},...]`, no inner frame). The failing match
  is `{ok, Providers} = application:get_env(rebar, providers)`
  (`apps/rebar/src/rebar3.erl:182`). `application:get_env/2` returned
  `undefined` because the `rebar` application's env was never populated.

  ROOT CAUSE -- archive-resident `.app` read gap. `rebar3:start_and_load_apps/1`
  calls `application:load(rebar)` (`rebar3.erl:409`). OTP's
  `application_controller:make_appl/1` resolves the `.app` via
  `code:where_is_file("rebar.app")` then reads it with
  `erl_prim_loader:read_file/1` (NOT `file:consult`) inside `prim_consult/1`
  (`application_controller.erl:1517,1521,1533-1534`). For the escript-packaged
  rebar3, `where_is_file` returns a *virtual* path under the primary archive
  (`<escript>/rebar/ebin/rebar.app`) -- DREAM already resolved this via the
  primary-archive scan in `CodePath::where_is_file`. But DREAM's
  `dispatch_erl_prim_loader` had no `read_file/1` arm, so the virtual path fell
  through to OTP's `erl_prim_loader.beam`, which tried to `prim_file:read_file`
  a path with no filesystem entry -> `error` -> `prim_consult` returned
  `{error, enoent}` -> `make_appl` failed -> `application:load(rebar)` returned
  `{error,...}` (ignored via `_ =`) -> the `rebar` env was empty ->
  `get_env(rebar, providers)` returned `undefined` -> badmatch.

  FIX. Added `CodePath::read_file_from_primary_archive/1` (reads an arbitrary
  in-archive entry, not just `<module>.beam`, from the stored zip bytes) and an
  `("read_file", 1)` arm in `dispatch_erl_prim_loader` that serves the primary
  archive for archive-resident virtual paths and returns `None` (fall through
  to `erl_prim_loader.beam`) for real on-disk files. OTP-faithful: returns
  `{ok, Bin}` exactly as `erl_prim_loader:read_file/1`
  (`erts-17.0.1/src/erl_prim_loader.erl:295-298,721`). With the fix,
  `application:load(rebar)` populates the env, `get_env(rebar, providers)`
  returns `{ok, [...]}`, and `dream escript rebar3 version` runs to completion:
  `rebar 3.25.1 on Erlang/OTP 29 Erts 17.0.1` (exit 0). Regression:
  `crates/dreamvm-code-server/src/code_path.rs::read_file_from_primary_archive_serves_non_beam_resource`
  (real in-memory zip with a `.app` entry; round-trips `where_is_file` ->
  `read_file_from_primary_archive`).

- **NEXT CLIFF: app-loading PERFORMANCE (not a crash).** `rebar3 version` now
  succeeds but takes ~90s. The wall time is spent in an `erl_scan` /
  `erl_anno:new` / `lists:reverse` / `list_to_atom` tight loop while the
  application controller loads rebar3's many dependency apps (a single
  `application:load_application/1` was observed taking ~36s). This is a
  dispatch/scan throughput cliff, not a missing BIF -- the same loop the
  documented v0.6 dispatch-loop perf work targets. Re-probe with
  `DREAM_LOG=dreamvm_interp::dispatch=trace` to confirm the hot loop; the fix
  belongs in the interpreter dispatch fast-path, not in a new BIF. No
  correctness gap remains in the `rebar3 version` path.

- **POST-O(1)-WIN RE-PROBE (2026-06-13).** The O(1) cross-module call-resolution
  win (per-call O(n) function scan -> per-module lazy cache) dropped `rebar3
  version` from ~90s to ~12s (~7.5x speedup, measured 3 runs: 12.2s / 12.0s /
  12.1s). C BEAM does the same command in 0.15s. The 12s remaining is ~80x slower
  than C BEAM.

  **Dispatch trace analysis (15,903 cross-module dispatch events over 11.6s):**

  Top cross-module calls by module:
  - `erl_anno` [user_module]: 2,504 calls, attributed 4.8s of inter-call time
  - `providers` [user_module]: 1,722 calls, attributed 3.3s
  - `proplists` [user_module]: 494 calls, 0.9s
  - `lists` [user_module]: misc, 0.6s

  However, direct measurement of `erl_anno:new/1` execution time (dispatch
  event -> next event) shows p50=3µs, p90=15µs per call. The attributed
  seconds are inter-call gaps that include INTRA-MODULE work before the next
  logged dispatch event, not dispatch overhead itself.

  The largest single gap is 0.75s INSIDE `erl_scan` (ip=416 returns to
  `erl_parse:parse_term/1`) -- 750ms of intra-module bytecode execution without
  a single cross-module dispatch event. Multiple 60-80ms gaps follow
  `erl_anno:location/1` returns into `erl_parse` at ip=7623 (the scanner
  annotation loop). `erl_parse.beam` is 687KB; `erl_scan.beam` is 110KB.
  These are the hot modules during `application:load/1`'s `.app` file parsing.

  **Identified bottlenecks (priority order):**

  1. **Intra-module opcode throughput (the primary bottleneck).** fib(35)
     (pure intra-module, no cross-module calls) takes 3.1s on DREAM vs 0.15s
     C BEAM (~20x slower on raw compute). The dispatch loop's `match` on
     `Instruction` variants, `eval_operand` bounds checks, and per-opcode
     `Term::clone()` all contribute. The `dispatch_instr` match has 457 arms.

  2. **Cons-spine clone cost.** `Term::clone()` for a list (`TAG_CONS`)
     rebuilds the entire cons spine (O(n) allocation): `clone_word` at
     `tagged.rs:715-731` walks the spine collecting heads and calls `cons_alloc`
     per element. `lists:reverse/1` (1,649 cross-module calls) and
     `term_to_vec` (called by most list BIFs) used to each trigger a full spine
     clone. The `term_to_vec` clone was eliminated (2026-06-13 -- see the LANDED
     sub-lever below; it now walks by borrow); the remaining `Term::clone()`
     spine cost is the residual `clone_word` path that other sites still hit.

  3. **`erl_scan`/`erl_parse` are the hot workload.** rebar3 loads ~32+
     dependency `.app` files; each goes through
     `erl_prim_loader:read_file/1` -> `prim_consult` -> `erl_scan:string/1`
     -> `erl_parse:parse_term/1`. This chain runs entirely in DREAM's
     interpreter; C BEAM runs it in native code. The ~80x gap is the raw
     interpreter throughput gap, not a missing optimization in the dispatch
     table.

  **NEXT DOMINANT LEVER: intra-module interpreter throughput.** The call
  resolution win addressed the per-callsite overhead for cross-module calls;
  the next 10x must come from the intra-module opcode loop itself. Two concrete
  sub-levers were profiled and attacked (2026-06-13):

  - **Cons-clone O(n) elimination -- LANDED.** `term_to_vec`
    (`construction.rs`, called by ~30 list BIFs including `append/2`,
    `flatten/1`, `keysort`, `usort`) used to clone the whole cons spine
    (`let mut cur: Term = list.clone()`, O(n) cons-cell allocations) and then
    destructure the clones. It now walks the spine by *borrow* (`view()`),
    cloning only each head element into the returned `Vec` -- the intermediate
    spine allocation is gone. Measured isolated speedup: **2.4x** (10.9 ->
    4.5 ns/elem on a 10k-element list, std::time microbench, two runs 2.35x /
    2.41x). Behaviour identical (the returned `Vec` owns the same cloned
    elements); the full lists-BIF + workspace suites stay green. The
    `reverse/1`, `reverse/2`, and `append/1` helpers already took `Term` by
    value and consumed via `into_repr_owned` (no spine clone), so they needed
    no change.

  - **Eval_operand bounds-check elision -- INVESTIGATED, KEPT SAFE.**
    `eval_operand` does an `idx < x_regs.len()` bounds check on every register
    read. Two findings: (1) the safe `.get()`-fusion rewrite (one comparison
    instead of guard + indexing panic-check) measured **~0% / within noise**
    on the dispatch (factorial20/factorial5) and fib(25) benches -- LLVM
    already elides the redundant index check. (2) An `unsafe get_unchecked`
    fast path cannot meet ADR 0009's >=20%-on-a-realistic-workload bar: the
    remaining single, well-predicted bounds compare is not the bottleneck (the
    safe fusion already proved removing it buys nothing). The `x_regs` file
    only ever grows from `X_REG_COUNT = 1024`, so the invariant *would* hold,
    but the win does not exist -- so the check stays safe per ADR 0009. The
    intra-module gap is dominated by the 457-arm dispatch `match` + per-opcode
    `Term::clone`, not the operand bounds check; that is the next probe.

  - **Per-opcode `Term::clone` on read-only operands -- LANDED (2026-06-14).**
    The per-opcode-clone flag from the rows above, attacked. The read-only
    opcode families (type-test / comparison guards, `select_val` /
    `select_tuple_arity` / `is_function2` scrutinees) and the element-extract
    ops (`get_tuple_element`, `get_hd`, `get_tl`, `get_list`) called
    `eval_operand`, which *clones* the source `Term`, then only inspected it or
    extracted a single element. On a BOXED term that clone is an `Arc` bump /
    deep copy; on a CONS it is a full O(spine) rebuild under the default
    collector. A new borrow-reader `peek_operand(op, process) -> &Term`
    (read-only sibling of `eval_operand`, identical `RegisterOutOfBounds`
    semantics, zero clone) replaced the clone at every such site; the predicate
    / extracted element is computed under the live borrow, then released before
    any `&mut process` advance/store, so behaviour is bit-identical. The worst
    offender was `get_list` (cons destructure): it cloned the WHOLE list (O(n)
    spine rebuild) and then cloned the head/tail out of that clone -- now it
    borrows the cons and clones only the head + tail. Measured (criterion
    before/after, new `fib` + `list_walk` benches in `dispatch.rs`):
    **list_walk:sum_built(2000) -22.2%** (65.0 -> 50.5 ms),
    **fib(28) -11.0%** (97.1 -> 86.4 ms), **factorial(20) -3.7%**
    (28.8 -> 27.9 us); all p < 0.05. Full interp + bytecode-execution +
    differential-oracle suites green. Kept as-is (genuine move, not a
    borrow-able read): `op_move` (`move` duplicates into a 2nd register),
    `op_badmatch` (consumes operand into the error), and the generic
    `gc_bif2`/`bif2` fallback `[av, bv]` (BIF dispatch needs owned args; the
    small-int arith fast path already bypasses it on the fib/sieve hot path).
    The residual intra-module gap is now the 457-arm dispatch `match` itself
    plus the still-cloning move/store/construct ops -- the next probe.

  - **`ReturnFrame` size reduction -- box the rare trace mark (2026-06-14,
    post-C4-flip-default-ON).** With the GC spine no longer the bottleneck
    (C4 flip shipped default-ON), the dominant residual for `fib`/`sieve` is
    pure dispatch cost. A `size_of` probe (measure, don't guess) showed
    `ReturnFrame` was **112 bytes** -- pushed/popped once per non-tail `call`
    (`fib`: 2^N times), the largest per-call memory traffic on the hot path.
    The bloat was `return_trace: Option<ReturnTraceMark>` carried INLINE
    (`ReturnTraceMark` = two `String`s + a `Pid`, ~80 B), `None` for every
    untraced call. Boxing to `Option<Box<ReturnTraceMark>>` drops `ReturnFrame`
    **112 -> 32 bytes** (3.5x); the box allocates only on the rare traced-call
    path. Confined to `dreamvm-interp` (no other crate references the field),
    behaviour bit-identical, layout-robust (reduces data movement, not code
    layout). Measured (`cargo bench -p dreamvm --bench fib`/`--bench sieve`,
    flip-ON default, criterion `--baseline`, p < 0.05): **fib/n25 -5% to
    -8.6%** (reproduced), **sieve/n1000 -4.5%**, **sieve/n5000 -3.7%**;
    fib/n30 + sieve/n100 trended positive but within the noise floor of a
    contended machine (load ~22). Full interp suite (flip-ON AND
    `--no-default-features`) + bytecode-exec + oracle green. Residual flagged:
    the per-call `Arc::clone(&self.cur_module)` for `ReturnFrame.return_module`
    -- closed by the next entry.

  - **Drop the per-call `return_module` Arc clone -- lazy cross-module stamp
    (C16, 2026-06-14).** The flagged residual: every non-tail local `call`
    pushed `Some(Arc::clone(&self.cur_module))` and the `return` dropped it --
    an atomic RMW pair per call on the same-module recursion spine. Removing it
    entirely measured ~4% of `fib28` under the **flip-ON default** build (the
    snapshot build showed NO change -- the atomic traffic only bites under the
    copying collector, confirming "measure the build that ships"). It is not
    safe to set `None` unconditionally: a cross-module *tail* call reassigns
    `cur_module` without pushing a frame, so the eventual return must restore
    the module. Fix: a local `call`'s target is always in `cur_module`, so push
    `None` (intra-module) and lazily stamp the pre-tail-call module onto the top
    `None` frame at each cross-module-tail-without-frame site
    (`stamp_caller_return_module`: the two user-module arms of
    `op_call_ext_only`, the tail arms of the `apply/2`+`apply/3` intercepts,
    and `op_apply_last`). The one `Arc::clone` runs only on the rare
    cross-module-tail path. The stacktrace walk already inherits the module for
    `None` frames, so backtraces are unchanged. Measured (`cargo bench -p
    dreamvm-interp --features unsafe-arena --bench dispatch`, p < 0.05):
    **fib28 -2.4%** (80.7 -> 75.4 ms), **list_walk:sum_built(2000) -17% to
    -22%** (387 -> 339 us), **factorial(20) neutral** (tail-recursive -- pushes
    no frame). Confined to `dreamvm-interp`. Zero behaviour change validated:
    interp (3 feature configs), `dreamvm-sched` (435 tests flip-ON incl.
    cross-module + gen_server oracles), `dreamvm` crate (282 tests flip-ON
    default incl. `cross_module_try_apply` + `phase3_otp_boot` real OTP boot).
    Tried-and-dropped (no-win): boxing the 80 B `Result<DispatchStep,
    InterpError>` (`size_of`-flagged) **regressed** fib ~35% by perturbing the
    inlined hot-loop codegen layout (the C12/C13 layout sensitivity); hot-arm
    reordering is a no-op (enum `match` is a jump table). The residual
    intra-module gap is now the dispatch `match` dispatch tax itself (an
    interpreter-vs-threaded-code structural cost) + the genuine-move
    `move`/`gc_bif2`-owned-args clones that cannot be borrowed away.

---

## Cliff #3: compile:file/2 -- investigation and resolution (2026-06-06)

Both `compile:forms/2` and `compile:file/2` are now green.  Two bugs were
found and fixed in this session:

### Fix 1: `lists:keyfind/3` raises `badarg` for non-tuple list elements

**Root cause:** DREAM's `lists:keyfind/3` (and `keysearch`, `keymember`) raised
`badarg` when encountering a non-tuple element in the list.  OTP's C
implementation silently skips non-tuples (`if (is_tuple(term)) { ... }`
with no else branch; `erts/emulator/beam/erl_bif_lists.c:1302`).

**Effect:** `compile:outfile/3` calls `lists:keyfind(outdir, 1, Opts)` where
`Opts` contains the atom `binary` (prepended by `compile:forms/2` via
`[binary|Opts++env_default_opts()]`).  DREAM's `keyfind` raised `badarg` on
the atom.  The compiler's `internal_error/3` caught it and returned `error`,
printing `"*** Internal compiler error ***"`.

**Fix:** `crates/dreamvm-bif-lists/src/search.rs` -- changed `_ => Err(badarg)`
to `_ => {}` (skip) in all three key BIFs.  Badarg still fires for improper
lists (via `term_to_vec` returning `None`).

**Probe:** `compile_forms_produces_loadable_beam_binary` -- un-ignored, green.

### Fix 2: `io:setopts/2` and `io:getopts/1` ignored the IoDevice Pid

**Root cause:** Both BIFs stored/read opts on the calling process only, ignoring
the IoDevice argument entirely.  For non-Pid devices (stdout/stderr/prim_file)
this is correct.  For a Pid device (file_io_server), the request must be
forwarded as an `{io_request, Caller, Ref, Request}` message to the io_server,
which replies with `{io_reply, Ref, Reply}`.

**Effect:** `epp:read_encoding_from_file/2` (in `compile:file/2` path) calls:
1. `io:setopts(File, [binary, {encoding, latin1}])` -- sets file_io_server to
   binary mode so `file:read/2` returns binaries.
2. `io:getopts(File)` -- reads current mode to restore it afterwards.
With DREAM ignoring the Pid argument, the file_io_server stayed in list mode.
`file:read/2` returned charlists.  `epp`'s `com/4` matches only binary patterns
(`<<"\n", B/binary>>` etc.) so the first read raised `function_clause`.

**Fix:** `crates/dreamvm-bif-erlang/src/io_format.rs`:
- `bif_io_setopts_2`: when `io` arg is a `Repr::Pid`, sends
  `{io_request, Caller, Ref, {setopts, Opts}}` and traps via `IoReplyFuture`
  (always returns `ok`; discard the reply body).
- `bif_io_getopts_1`: when `io` arg is a `Repr::Pid`, sends
  `{io_request, Caller, Ref, getopts}` and traps via `IoReplyPassthrough`
  (returns the actual opts list from the file_io_server).

**Helper:** `send_io_request_to_pid` -- shared send + trap registration pattern
matching `io.erl::execute_request/3` (`lib/stdlib/src/io.erl:1654`).  The
file_io_server handles `{setopts, Opts}` and `getopts` in `io_request/2`
(`lib/kernel/src/file_io_server.erl:382,386`).

**OTP sources:**
- `lib/stdlib/src/io.erl:1654` (`execute_request/3`)
- `lib/stdlib/src/epp.erl:641` (`read_encoding_from_file/2`)
- `lib/kernel/src/file_io_server.erl:382,386` (`setopts`/`getopts` handlers)

**Probe:** `compile_file_produces_beam_file` -- green.

**Residual noise:** `{io_reply, ...}` messages arrive in the epp server's mailbox
after the trap future resolves.  The epp server prints `"Epp: unknown ..."` for
these.  This is cosmetic: the messages are ignored and do not affect correctness.
`send_with_token` fires the reply slot AND pushes to mailbox; suppressing the
mailbox push would eliminate the noise (deferred).

---

## Re-probe summary (v0.6 snapshot, 2026-06-06)

Live probe added: `crates/dreamvm/tests/rebar3_probe.rs`. Exercises the
`escript:start/1` archive-startup path (steps 1-5) without calling
`erlang:halt/1`. Run with:

```sh
cargo test -p dreamvm --test rebar3_probe -- --nocapture
```

**Live probe result (2026-06-06, after set_primary_archive landed):**

```
{ok, rebar3_loaded}
```

All 5 steps pass.  The probe is now green.

**Previous blocker (now closed):** `set_primary_archive` raised `badarg`
because DREAM had no `erl_prim_loader` process; the `whereis` call
returned `undefined` and `undefined ! Msg` raised `badarg`.

**Fix:** `("set_primary_archive", 4)` arm added to
`dispatch_erl_prim_loader` in `dreamvm-interp`.  `CodePath` gained
a `primary_archive` field and `set_primary_archive` /
`enumerate_archive_ebin_dirs` / `read_from_primary_archive` methods.
`which` and `read_module_bytes` now handle virtual paths under the
primary archive root (Case 3).  OTP ref:
`erl_prim_loader.erl::prim_set_primary_archive/5`.

Also landed: `("add_pathsa", 2)` arm in `dispatch_code_bif` (the OTP
27+ two-arg form used by step 4 of the probe, `cache` flag ignored).

**Prior blocker closed:** `file:consult/1` is no longer the first blocker.
DREAM now intercepts it as a Rust BIF (`dispatch_file_consult` in
`dreamvm-interp`) -- so the `init_config/0` path for reading `rebar.config`
works. The escript archive path (required before any rebar3 code is even
accessible) is the new gate.

**What changed since v0.5 static analysis:**

- `file:consult/1` -- wired as Rust BIF intercept (was first blocker).
- `file:read_file/1`, `file:read_file_info/1` -- pass (were unverified).
- `init:get_plain_arguments/0`, `init:script_id/0`, `code:objfile_extension/0` -- landed.
- `list_to_existing_atom/1`, `ensure_modules_loaded/1`, `file:copy/2,3` -- landed.
- `io:format/3` with prim_file fd -- landed.
- `file:open/2` returning Pid (file_io_server B3) -- landed.

---

## Original static analysis (v0.5, preserved for diff reference)

Static analysis of the rebar3 / hex build flow against DREAM v0.5
coverage. Goal: surface every BIF cliff a real rebar3 user would hit.

Sources: rebar3 source at `~/github/erlang/rebar3` (commit on disk),
OTP source at `~/github/erlang/otp`, DREAM compat matrix and stdlib
coverage sweep. No live rebar3 run attempted.

---

## Startup path (common to all commands)

rebar3 is an OTP escript. Startup sequence:

1. `rebar3:main/0` -> `init:get_plain_arguments/0` -- wired (DREAM
   intercepts init; returns `get_plain_arguments` from `InitArgs`).
2. `start_and_load_apps/1`:
   - `application:load/1` (rebar app) -- **blocked**. `application.beam`
     auto-loads fine; the application controller IS running (ADR 0012
     / v0.5 acceptance). `application:load/1` and `:start/1` route
     through it correctly. This unblocks.
   - `application:start(crypto)`, `start(asn1)`, `start(public_key)` --
     auto-loaded; these OTP apps boot via the AC. Likely works.
   - `application:start(ssl)`, `start(inets)` -- both are complex OTP
     apps with supervisor trees. ssl works (v0.5 acceptance). inets has
     NOT been verified in DREAM; it is not in the stdlib sweep.
   - `inets:start(httpc, [{profile, rebar}])` -- starts an httpc profile.
     httpc is a gen_server pool; auto-loads; **untested**. Skip with
     `REBAR_OFFLINE=1` to sidestep this cliff.
3. `init_config/0`:
   - `filelib:is_regular/1` -- auto-load; works.
   - `filename:absname/1` -- auto-load; works.
   - `escript:script_name/0` -- `escript.beam` auto-loads. **Untested**;
     depends on the escript BIF surface being present.
   - `dict:new/0` -- auto-load; works.
   - `file:consult/1` (for `rebar.config`) -- **first hard blocker in
     v0.5**. Now wired as Rust BIF; no longer a blocker. See re-probe
     summary above.
4. `run_aux/2`:
   - `code:ensure_loaded(prim_tty)` -- DREAM stubs `prim_tty`, returns
     `{module, prim_tty}`; io:setopts not called. OK.
   - `os:getenv/1,2`, `os:putenv/2` -- wired; works.
   - `code:get_path/0` -- wired; works.
   - `erlang:system_info(version)`, `system_info(otp_release)` -- wired.

**Startup verdict (v0.5 static analysis): blocked at `file:consult/1` for `rebar.config`.**
**Startup verdict (v0.6 live probe): blocked at `erl_prim_loader:set_primary_archive/4`.**

---

## Per-command analysis

### `rebar3 new app foo`

**Status: blocked (same file:consult gate).**

Needs `rebar.config` consult before the `new` provider runs. If that
were bypassed (e.g., no rebar.config in CWD), the `new` flow:

- `rebar_templater:new/4` -- reads template files, renders via
  `bbmustache:render/2` (pure Erlang; auto-loads), writes via
  `file:write_file/2` (wired in DREAM).
- `filelib:ensure_dir/1` (auto-load) + `file:write_file/2` (wired) --
  both work.

First cliff beyond the config read: none specific to `new`. The command
is otherwise simple file-write operations all covered in DREAM.

**Fix order:** file:consult (file_server_2 / file_io_server) unblocks.

---

### `rebar3 compile`

**Status: blocked (two independent cliffs).**

Cliff 1 -- `file:consult/1` (rebar.config): same as startup.

Cliff 2 -- `rebar_utils:sh/2` (port spawn for every compiler invocation
and git dep lock): `rebar_utils:sh` calls

```erlang
open_port({spawn, Cmd}, [exit_status, {line, 16384}, use_stdio,
                          stderr_to_stdout, hide, eof, binary])
```

DREAM's port option parser raises `badarg` on unrecognised atoms.
`use_stdio` is not in the recognised set (only `binary`, `eof`,
`exit_status`, `stderr_to_stdout`, `hide`, `{line, N}`, `{cd, Dir}`,
`{env, E}`, `{args, L}` are parsed). First call to `rebar_utils:sh`
raises `error:badarg`.

Fix: add `use_stdio` and `nouse_stdio` to the recognised option set in
`dreamvm-port/src/ops.rs` (no-ops on Unix, already the correct
semantics).

Cliff 3 (unblocks after 1 and 2) -- `compile:file/2`: the OTP compiler
`compile.erl` spawns a monitor process and reads output via
`spawn_monitor + receive`. Four blockers documented in
`tests/compile_forms_probe.rs`:

- `Repr::BitString` not implemented (`beam_asm.erl` uses bs ops to
  assemble BEAM chunks).
- HAMT map gaps (`maps:merge/2` partial, `maps:filter/2` missing,
  `maps:fold/3` apply_fun gap) in SSA passes.
- `spawn_monitor` DOWN-message delivery into the blocking receive in
  `do_compile/2`.
- ~57 compiler module auto-load chain; any opcode gap in any module
  surfaces as `UnsupportedInstruction`.

Cliff 4 -- `beam_lib:chunks/2` (streaming read): used by the compiler
DAG to check already-compiled `.beam` files. Requires the streaming
file-read path (file_io_server).

**Fix order (compile):**
1. `use_stdio` port option (trivial -- 2-line add).
2. `file:consult` / `file_io_server` (Chain A `file_server_2`).
3. `Repr::BitString` + HAMT map gaps + compiler module chain (large,
   tracked in backlog as `compile:forms/2 auto-load chain`).

---

### `rebar3 shell`

**Status: blocked (file:consult + io server stack).**

After the config-read cliff, `setup_shell/1` calls:

```erlang
case erlang:function_exported(shell, start_interactive, 0) of
    true  -> ok = start_interactive(ShellArgs);
    false -> ...user_drv setup...
end
```

On OTP 26+ `shell:start_interactive/0` exists. DREAM's `shell.beam`
auto-loads. `shell:start_interactive/0` starts the `user_drv` + `group`
process tree. This is the active `Now` item in `docs/process/plan.md`
(user_drv + group + io_server stack). Phase A (dreamvm_user_io as user)
landed; Phases B-D (sync io_request, `io:get_line`, remsh) remain.

Without a working io_server, `rebar3 shell` starts but drops to a
non-interactive prompt -- no REPL input is processed.

`maybe_boot_apps/1` calls `application:ensure_all_started/1` -- works
(v0.5 acceptance).

`maybe_run_eval/1` uses `erl_scan:string/1` + `erl_parse:parse_exprs/1`
+ `erl_eval:exprs/2` -- all pure Erlang; auto-load works if no opcode
gaps in those modules (likely fine).

**Fix order (shell):**
1. `file:consult` (rebar.config read).
2. io_server Phase B-D (plan Now item).

---

### `rebar3 eunit`

**Status: blocked (compile + eunit + cover chain).**

After compile (see above), `rebar_prv_eunit` calls `eunit:test/2`.
`eunit.beam` auto-loads. eunit's core deps: `beam_lib`, `erl_parse`,
`erl_scan`, `dict`, `sets`, `gb_trees`, `timer`, `re`, `string` --
all auto-loadable.

`eunit` itself works if the test `.beam` files were compiled
externally. If `rebar3 compile` is blocked, eunit never gets compiled
test modules.

Cover integration (`rebar_prv_cover:maybe_cover_compile/1`) calls
`cover:compile_beam/1`. `cover.erl` (OTP tools) auto-loads; its
form-patch path calls `compile:forms/2` (blocked). `cover.erl` checks
`code:coverage_support/0` first; DREAM stubs this returning `false`, so
`cover.erl` falls back to form-patch using `compile:forms/2`. Blocked.

**Fix order (eunit):** compile chain must green first.

---

### `rebar3 ct`

**Status: blocked (compile + common_test application boot).**

`ct:run_test/1` requires the `common_test` OTP application to be
started. `common_test` boots a supervisor tree involving `ct_logs`,
`ct_hooks`, `test_server_ctrl`. These auto-load but depend on:

- `file:consult` / `file_io_server` for CT config files.
- `os:cmd/1` (not wired -- uses `open_port({spawn, ...})` which
  bypasses the `use_stdio` badarg only if DREAM's port parse is fixed).
  CT uses `os:cmd` for `ct_run` subprocess checks.
- `io:format(Fd, ...)` to a file IoDevice (CT log files) -- requires
  file_io_server.

**Fix order (ct):** same compile chain + file_io_server + os:cmd.

---

### `rebar3 release`

**Status: blocked (compile chain + relx).**

After compile, `rebar_relx:do/2` calls `rlx_config:to_state/1` and
`relx:build_release/2`. relx is pure Erlang; it reads release config
via `file:consult`, assembles a release directory, and copies `.beam`
files.

`zip:create/2,3` is used to bundle the release escript archive. DREAM's
`zip.beam` auto-loads but compressed archives fail (zlib gap noted in
stdlib sweep). Store-mode (uncompressed) zip works.

`code:root_dir/0` is called by relx to find the OTP lib dir -- wired in
DREAM.

**Fix order (release):** file:consult first; then compile chain. zip
compressed mode (zlib gaps) is a secondary cliff.

---

## Cliff summary and fix order (updated 2026-06-06 after live probe)

Items marked **[CLOSED]** were blockers in the v0.5 static analysis and are
now resolved. Items marked **[CONFIRMED]** were verified by the live probe.

| Priority | Cliff | Commands blocked | Fix size | Status |
| -------- | ----- | ---------------- | -------- | ------ |
| 1 | `erl_prim_loader:set_primary_archive/4` not wired: `badarg` | ALL (escript archive startup) | Medium (intercept in dispatch_erl_prim_loader) | **[CLOSED: wired, probe green]** |
| 2 | `open_port` `use_stdio` option: `badarg` | compile, shell (dep fetch) | Trivial (2 lines in dreamvm-port/ops.rs) | v0.5 #1 |
| 3 | `file:consult` / `file_io_server` (Chain A `file_server_2`) | init_config, beam_lib | Medium for file:consult (wired); Large for file_io_server (Up Next #2) | **[CLOSED: file:consult wired as Rust BIF]** |
| 4 | `compile:file/2` + `compile:forms/2` chain (Repr::BitString, HAMT, 57-module auto-load) | compile, eunit, ct, release | Substantial (backlog: compile:forms/2 chain) | **[CLOSED: both green after keyfind + io:setopts/getopts fixes -- see cliff-3 investigation]** |
| 5 | `beam_lib:chunks/2` raw-file-read, `.app` write+consult, DAG `term_to_binary` compressed | compile (incremental, app file gen) | Trivial (all BIFs already wired) | **[CLOSED: all green -- see cliff-4 investigation]** |
| 6 | `cover:compile_beam/1` via `compile:forms/2` | eunit --cover, ct | Blocked on #4 | Unblocked (compile:forms now green) |
| 7 | io_server Phases B-D (`io:get_line`, interactive REPL) | shell | Plan Now item | v0.5 #5 |
| 8 | inets/httpc application boot (dep fetching in online mode) | compile --deps | Unknown; use `REBAR_OFFLINE=1` to skip | v0.5 #6 |
| 9 | `zip:create` compressed mode (zlib gap: `safeInflate`, deflate dict) | release | Medium (backlog BL-STDLIB-12) | v0.5 #7 |

### New priority #1: `erl_prim_loader:set_primary_archive/4`

OTP source: `erts/preloaded/src/erl_prim_loader.erl:403-410`.

`set_primary_archive/4` calls `request({set_primary_archive, ...})` which
does `whereis(erl_prim_loader)` and sends a message to the registered
process. DREAM has no running `erl_prim_loader` process, so `whereis`
returns `undefined`, and `undefined ! Msg` raises `badarg`.

**Fix:** intercept `("set_primary_archive", 4)` in `dispatch_erl_prim_loader`
(in `dreamvm-interp/src/lib.rs`). The implementation needs to:
1. Accept the `(File, ArchiveBin, FileInfo, ParserFun)` arguments.
2. Parse the Zip archive from `ArchiveBin` to enumerate its top-level
   `*/ebin/` directories (the `prim_zip:open/2` + `prim_zip:foldl/3` path
   in `erl_prim_loader.erl:1075-1099`).
3. Register the archive path and binary in the scheduler's code server so
   `code:load_file/1` can resolve modules from it.
4. Return `{ok, Ebins}` where `Ebins` is the list of ebin dir names found.

This is "Medium" because DREAM already has zip reading capability
(`dreamvm-bif-erlang` zlib surface) but the archive-primary-path concept
(code server knowing to look inside a zip for modules) is new scope.
Alternatively, a minimal shim can enumerate the Zip directory entries using
the Rust `zip` crate and register a synthetic code path entry.

**Unblocks:** all rebar3 commands (the escript archive path is required
before ANY rebar3 code is accessible).

---

## OTP modules rebar3 uses (cross-referenced against DREAM)

| Module | DREAM status | rebar3 consumer | Cliff? |
| ------ | ------------ | --------------- | ------ |
| `application` | faithful (v0.5 AC) | startup, shell, eunit | No |
| `beam_lib` | auto-load | compile DAG, cover | Gated on file_io_server |
| `binary` | faithful | widespread | No |
| `calendar` | auto-load | n/a direct | No |
| `code` | partial/faithful for load path | all | No (root_dir wired) |
| `compile` | green for generated `mylib` | rebar3 compile | No |
| `cover` | auto-load; form-patch blocked | eunit --cover | **Yes (#3)** |
| `crypto` | partial/faithful | startup | No |
| `ct` | auto-load; full boot unverified | rebar3 ct | **Untested** |
| `dict` | auto-load | state cache | No |
| `digraph` / `digraph_utils` | auto-load | compile DAG | No |
| `epp` | auto-load | compile dep scan | Likely OK |
| `erl_anno` | auto-load | compiler | No |
| `erl_eval` | auto-load | --eval, config scripts | No |
| `erl_parse` | auto-load | config, eunit | No |
| `erl_scan` | auto-load | config, eunit | No |
| `erl_syntax` / `erl_syntax_lib` | auto-load | compile dep scan | No |
| `erlang` | partial/faithful | everywhere | exit/2 gap (BL-STDLIB-01) |
| `erl_prim_loader` | partial (read_file/1, list_dir/1 wired; set_primary_archive/4 NOT wired) | escript archive startup | **Yes (#1, set_primary_archive)** |
| `escript` | auto-load; set_primary_archive gate | startup | **Yes (#1)** |
| `ets` | faithful via erts_internal | rebar state | No |
| `eunit` | auto-load | rebar3 eunit | Gated on compile chain |
| `file` | file:read_file/1 wired; file:consult/1 wired as Rust BIF | all | No for basic ops; gated on file_io_server for streaming reads |
| `filelib` | auto-load | all | No |
| `filename` | auto-load | all | No |
| `gen_event` | auto-load | error_logger | No |
| `gen_server` | auto-load | all | No |
| `httpc` / `inets` | unverified | dep fetch | **Untested (#6)** |
| `inet` | partial | network ops | No (gen_tcp works) |
| `init` | stubbed/partial | startup | No (get_plain_arguments wired) |
| `io` | partial | logging, shell | **Yes for io:read (#2,#5)** |
| `io_lib` | auto-load | formatting | No |
| `lists` | faithful | everywhere | No |
| `logger` | auto-load | rebar log | No |
| `maps` | faithful | everywhere | No |
| `net_kernel` | partial | dist checks | No (local use only) |
| `os` | partial | getenv, type | No (getenv wired; cmd not needed for basic ops) |
| `proplists` | auto-load | opts | No |
| `public_key` | partial | ssl startup | No (Phoenix path works) |
| `re` | partial | file scanning | re:replace gap (BL-STDLIB-06) |
| `sets` | auto-load | compiler | No |
| `shell` | auto-load | rebar3 shell | Gated on io_server |
| `ssl` | faithful (Phoenix path) | startup | No |
| `string` | auto-load | formatting | No |
| `supervisor` | auto-load | app trees | No |
| `timer` | auto-load | retries | No |
| `unicode` | partial | string ops | No |
| `uri_string` | auto-load | hex URLs | No |
| `user_drv` | partial (Phase A) | shell | **Yes (#5)** |
| `xref` | auto-load | rebar3 xref | file_io_server gated |
| `zip` | auto-load; compressed blocked | release | **Yes (#7)** |

---

## Backlog cross-references

- `erl_prim_loader:set_primary_archive/4`: new #1 item (confirmed by live probe
  2026-06-06); not yet in backlog. Add to backlog as "escript archive primary
  path" under the "Code loading" cluster.
- `use_stdio` port option: new item, not yet in backlog.
- `file_io_server` / Chain A `file_server_2`: plan Up Next #2.
- `compile:forms/2` chain: backlog "Tools / In-VM compiler".
- `code:coverage_support/0` + `cover` form-patch: backlog "Tools".
- io_server Phases B-D: plan Now item (user_drv + group + io_server).
- inets/httpc: untracked; suggest scoping pass before v0.6.
- `zip` compressed mode / `zlib:safeInflate`: BL-STDLIB-12.
- `re:replace/3,4`: BL-STDLIB-06.
- `erlang:exit/2`: BL-STDLIB-01.

---

## Recommended fix sequence (updated 2026-06-06)

1. **`erl_prim_loader:set_primary_archive/4`** -- intercept in
   `dispatch_erl_prim_loader`. Parse the Zip archive bytes, enumerate
   `*/ebin/` directories, register the archive as a primary code path
   entry in the code server. Returns `{ok, EbinDirs}`. This unblocks
   the entire escript archive startup path -- without it, NO rebar3
   code is accessible.

2. **`use_stdio` / `nouse_stdio` port option** -- add to the recognised
   set in `dreamvm-port/src/ops.rs::parse_one_port_opt`. No-op on Unix.
   Unblocks every `rebar_utils:sh/2` call, which is the execution
   substrate for all rebar3 shell-out operations.

3. **`file_io_server` + `file_server_2` (Chain A)** -- unblocks
   `beam_lib:chunks`, `io:read(Fd)`, `:dets`, and other streaming
   file ops. `file:consult` is now wired as a Rust BIF, so the
   `rebar.config` read path works without this. Still needed for
   `beam_lib:chunks/2` (compile DAG) and `:xref`.

4. **`compile:file/2` chain** -- `Repr::BitString` first (unblocks
   `beam_asm`), then HAMT map gaps, then the 57-module auto-load chain.
   This is the largest work item.

5. **io_server Phases B-D** -- unblocks interactive `rebar3 shell`.

6. **inets/httpc scoping pass** -- verify the httpc supervisor tree
   boots under DREAM; needed for online dep fetching.
