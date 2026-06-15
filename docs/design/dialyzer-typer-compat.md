# dialyzer / typer compat -- design + sequencing

> The compat-binary tree (`docs/design/compat-binary-tree.md`) classifies
> `dialyzer` and `typer` as **Class A** (an `erl` launcher around an OTP
> `.beam` module) and explicitly defers them to "their own sub-design ...
> large" (CB-9). This doc is that sub-design. It maps how the two tools
> run on a BEAM node (cited to OTP source), audits DREAM's substrate
> readiness against the *code* (not the backlog), decides the launcher,
> and sequences the work into gated chunks with a real differential.

The discipline anchors:

- **ADR 0012** -- DREAM consumes OTP's own `dialyzer.beam` / `typer.beam`
  and the ~25 modules of the `dialyzer` OTP app. It does **not**
  reimplement the analyzer. The work is the launcher (a fixed `-run`
  flag prefix, the CB-1 `erlc` pattern) plus closing the substrate deps
  the analysis leans on.
- **BEAM-compat (non-negotiable)** -- dialyzer's warnings, their text,
  and its exit codes must match C BEAM's dialyzer on the same inputs.
  The exit codes are a fixed contract: `?RET_NOTHING_SUSPICIOUS`,
  `?RET_DISCREPANCIES`, `?RET_INTERNAL_ERROR` returned via `halt/1`
  (`dialyzer.erl:695-710`). The differential oracle (ADR 0008) is the
  discipline; do not work around a failing oracle by changing it.
- **No fabrication** -- every run-model and PLT-format claim below is
  cited to `~/github/erlang/otp/` at the pinned OTP 29.0.1 (`mise.toml`).
- **simplicity.md** -- reuse the CB-1 launcher seam; do not add a second
  binary or a parallel launcher path.

This doc supersedes the *scoping* role of
`docs/process/dialyzer-empirical-investigation.md`, which traced the
full BIF surface module-by-module. That investigation remains the
authoritative dependency *map*; this doc carries the launcher decision,
the re-verified readiness (several of its named blockers are now closed
in code), the chunk sequence, and the differential gates it lacked.

## 1. How dialyzer + typer run on a BEAM node

### 1a. The C launchers (Class A, `erl` + `-run`)

Both are tiny C front-ends in `erts/etc/common/` that assemble an `erl`
argv and `exec` it. The argv prefixes are verified against the sources:

| Tool | Launcher argv prefix | Evidence |
|------|---------------------|----------|
| `dialyzer` | `beam +B -boot $ROOT/no_dot_erlang -run dialyzer plain_cl -extra <args>` | `dialyzer.c:254-257` (`PUSH("+B")`, `PUSH2("-boot","$ROOT/no_dot_erlang")`, `PUSH3("-run","dialyzer","plain_cl")`, `PUSH("-extra")`) |
| `typer` | `beam +B -boot $ROOT/no_dot_erlang -run typer start -extra <args>` then `-noinput` unless `--shell` | `typer.c:181-200` (`PUSH("+B")`, `-boot $ROOT/no_dot_erlang`, `PUSH3("-run","typer","start")`, `-extra`, then `UNSHIFT("-noinput")` when `need_shell == 0`) |

Notes that matter for the launcher:

- `+B` (no `+Bi`/`+Bc` suffix) means "ignore the break/`^C` handler and
  do not print the break menu" -- a non-interactive batch flag. DREAM
  accepts it on the shim path already (referenced in
  `daemon_cmd.rs:297`).
- `-run M F` calls `M:F([Args])` with the post-`-extra` args as a single
  list-of-strings argument, then the node terminates by the tool's own
  `halt/1`. This is the same `-run` dispatch CB-1 (`erlc`) uses; it is
  already implemented for the daemon/`-noshell` path
  (`run_erl_shim_inner`, `daemon_cmd.rs` -- `-s`/`-run` -> `Apply`).
- `-boot $ROOT/no_dot_erlang` resolves a named `.boot` from `$ROOT/bin`.
  This is the shared **CB-0 named-boot resolver** prerequisite (see
  compat-binary-tree.md s2 Class A). dialyzer/typer do not need anything
  CB-0 does not already give erlc.
- `typer start` ends every path in `erlang:halt/0,1`
  (`typer.erl:60,187,210,266`); `dialyzer plain_cl` ends in `cl_halt`
  -> `halt(RetCode)` (`dialyzer.erl:693-710`).

### 1b. The entry points (cited)

- **dialyzer**: `dialyzer:plain_cl/0` (`dialyzer.erl:474-493`) is
  documented "to be used ONLY by the dialyzer C program"
  (`dialyzer.erl:457`). It parses argv via `dialyzer_cl_parse`, then
  either checks/initialises the PLT (`cl_check_init`), prints PLT info,
  or runs the analysis (`cl/1` -> `dialyzer_cl`), and finally `cl_halt`s
  with the fixed return code.
- **typer**: `typer:start/0` (`typer.erl:54-60`) reads
  `init:get_plain_arguments/0` (the post-`-extra` argv), runs
  `typer_core`, and `halt(0)`s. **typer analyzes `.erl` source**: its
  per-file path is `dialyzer_utils:get_core_from_src/2`
  (`typer_core.erl:149,877`), i.e. it runs the **compiler** on source.
  This is the single biggest readiness difference from dialyzer's
  default mode (below).

### 1c. The modules they load

The `dialyzer` OTP app ships ~25 modules; `typer`/`typer_core` live in
the same app (OTP 29 folded typer into `lib/dialyzer`). All are pure
Erlang and auto-load on DREAM's interpreter -- there is no native code
to port. They land on the code path automatically because DREAM's
`discover_otp_lib_ebins` globs every `$ROOT/lib/*/ebin`
(`daemon_cmd.rs:2024-2042`), which includes `dialyzer/ebin`,
`compiler/ebin`, `syntax_tools/ebin`, `parsetools/ebin`. The module
inventory and per-module status is enumerated in
`docs/process/dialyzer-empirical-investigation.md` (all AUTO-LOAD); it
is not repeated here.

The work is therefore **not** "load these modules"; it is "the BIFs and
stdlib helpers those modules call must behave like C BEAM's", plus the
launcher.

### 1d. The PLT (build + read + path + format)

The PLT (Persistent Lookup Table) is dialyzer's cache of inferred
success typings + contracts. Two flavours in OTP 29: **classic** (cplt)
and **incremental** (iplt). Classic is the MVP target.

- **Default path** (`dialyzer_cplt.erl:86-92`):
  ```erlang
  get_default_cplt_filename() ->
    case os:getenv("DIALYZER_PLT") of
      false -> CacheDir = filename:basedir(user_cache, "erlang"),
               filename:join(CacheDir, ".dialyzer_plt");
      UserSpecPlt -> UserSpecPlt
    end.
  ```
  Modern OTP does **not** use `$HOME/.dialyzer_plt`; it uses the XDG
  user-cache dir (`filename:basedir(user_cache, "erlang")`), overridable
  by `$DIALYZER_PLT` or `--plt`/`--output_plt`. `filename:basedir/2`
  reads `os:type/0` and `os:getenv/1`.
- **On-disk format** -- a single `term_to_binary`'d record, NOT
  `ets:tab2file`. Write (`dialyzer_cplt.erl:296-297`):
  `Bin = term_to_binary(Record, [compressed]), file:write_file(FileName, Bin)`.
  Read (`dialyzer_cplt.erl:188-190`): `file:read_file(FileName)` then
  `binary_to_term(Bin)` into a `#file_plt{}` record (version, the
  `file_md5_list`, the `implementation_md5`, info/contracts/types/
  callbacks/exported_types as `dict`/`sets`). ETS is the *in-memory*
  shape only (`from_file1` re-inflates the dicts into ETS tables,
  `dialyzer_cplt.erl:140-147`).
- **md5 staleness check** -- two md5 surfaces, both via `erlang:md5`:
  - `compute_md5_from_file/1` (`dialyzer_cplt.erl:376-391`):
    `beam_lib:all_chunks(File)`, drop `"CInf"`/`"Docs"`, then
    `erlang:md5(lists:sort(Filtered))`. (typer's
    `compute_md5_from_file` shares this shape.)
  - `compute_implementation_md5/0` (`dialyzer_cplt.erl:364-369`):
    `erlang:md5` over `erl_bif_types.beam` + `erl_types.beam` in
    `code:lib_dir(dialyzer)/ebin`. This is the **PLT-portability hazard
    for DREAM**: the implementation-md5 is computed over the *bytes of
    the dialyzer .beam files on the running node's code path*. A PLT
    built by C-BEAM-dialyzer and read by DREAM-dialyzer is consistent
    **iff DREAM is running the same OTP `dialyzer.beam`/`erl_types.beam`
    bytes** (same pinned OTP). Per ADR 0012 DREAM consumes exactly those
    OTP `.beam`s, so the implementation-md5 matches by construction --
    but a build-on-C-BEAM / analyze-on-DREAM cross is only valid against
    the *same* pinned OTP tree. The differential gate (s4) must build
    and analyze against one pinned `$ROOT`.
- **The PLT build/read runs in a sub-process**: `from_file/1` and
  `to_file/4` wrap the work in `subproc/1` = `erlang:spawn_monitor`
  (`dialyzer_cplt.erl:436-451`). Relevant to DREAM: the analysis fans
  out across processes; `spawn_monitor`, `'DOWN'` delivery, and
  monitor semantics must be exact.

### 1e. The heavy substrate deps (the real surface)

Distilled from the run model + `dialyzer_empirical-investigation.md`,
the deps that actually carry weight:

1. **`beam_lib:chunks(File, [debug_info])`** -- the entry for every
   BEAM-file analysis (`dialyzer_utils.erl:142-144`). Reads the `Dbgi`
   chunk, gets `{debug_info_v1, Backend, Metadata}`, then calls
   `Backend:debug_info(core_v1, Module, Metadata, Opts)` to produce Core
   Erlang. The `Backend` is `erl_abstract_code`, which recompiles the
   stored abstract code through the **compiler** to Core. So even
   "BEAM-only" dialyzer transitively needs `compile` for the
   abstract-code -> Core lowering.
2. **`compile`** (the OTP compiler app) -- hard-required for typer
   (source mode) and for dialyzer's debug_info -> Core backend, and for
   dialyzer `--src`. Large pure-Erlang surface; loadable but not
   differentially proven on the dialyzer path.
3. **ETS at scale** -- the type lattice, callgraph, codeserver, and PLT
   in-memory shape are all ETS. Uses `compressed` tables
   (`dialyzer_plt.erl:89`), `ets:fun2ms`/match-spec
   `select_delete`/`select` (`dialyzer_plt.erl:255-289`), `tab2list`,
   `take`, `first`/`next` iteration. `digraph`/`digraph_utils` (callgraph)
   create named ETS `set`/`bag` tables.
4. **file I/O for the PLT** -- `file:read_file`/`file:write_file` of the
   `term_to_binary` blob; `file:consult` for the optional dialyzer
   config; `filelib:fold_files` to expand dirs to `.beam` lists.
5. **`erlang:md5`** -- staleness + implementation md5 (above).
6. **process fan-out** -- `dialyzer_coordinator` spawns up to
   `schedulers_online * 20` workers + a regulator; `subproc` for PLT I/O.

## 2. DREAM readiness audit (verified against code)

The brief warns this session repeatedly finds backlog/investigation
items already done. That held here: three of the four "blockers" the
empirical investigation named are **closed in code**. Each row below is
cited to the actual crate source, not the investigation.

| Dep | Investigation said | Verified-in-code state | Evidence |
|-----|--------------------|------------------------|----------|
| `erlang:md5/1` + streaming | (assumed ok) | **WIRED** | `dreamvm-bif-erlang/src/checksum.rs:413` (`md5/1`), `:432-470` (`md5_init/update/final`) |
| `os:type/0` | **MISSING** (Blocker 1) | **WIRED -- now closed** | `dreamvm-bif-erlang/src/stdlib.rs:4568-4581` (`os:type/0` -> `{Osfamily,Osname}`) |
| `erlang:unique_integer/1` | uncertain (Blocker 3) | **WIRED -- both arities** | `stdlib.rs:2299` (`/0`) + `:2318` (`/1`, the `[positive]` form) |
| `term_to_binary/2` `compressed`/`{compressed,L}` | uncertain (iplt only) | **WIRED** | `dreamvm-bif-erlang/src/term_to_binary.rs:19-24,96-105` (level 0..=9, OTP 131|80 framing) |
| `ets:lookup_element/4` (default form) | not-a-blocker | **WIRED** | `dreamvm-ets/src/ets_bif_table.rs:756-784` (`shim_lookup_element_default_4`) |
| `ets` compressed / `fun2ms` / `select_delete` / `tab2list` / `take` | ok | **WIRED** | `ets_bif_table.rs` (`match_spec_compile`, registry); `table.rs:298` (`compressed`), `:919` (`tab2list`), `:934` (`select_delete`) |
| `file:read_file` / `write_file` | ok | **WIRED** | file crate core ops |
| `file:consult/1` | flagged gap | **NOT a native gap** -- pure Erlang | OTP `file.erl:2272` `consult/1 -> consult_stream(Fd)` (`file:open` + `io:read`); auto-loads. Gated only on file-IoDevice I/O, which the kernel boot's `file_server_2` provides. |
| `beam_lib:chunks` (exports) | likely ok | **PROVEN green** for a structural chunk | `dreamvm/tests/beam_lib_chunks_probe.rs` reads `[exports]` from a real `.beam` file *and* binary on a booted kernel (file + in-memory paths). |
| `spawn_monitor` / `monitor` / `'DOWN'` | ok | **WIRED** | `dreamvm-bif-erlang/src/process.rs` (spawn_monitor/1, monitor/2) |
| `system_info(schedulers_online)`, `memory`, `monotonic_time`, `convert_time_unit`, `fun_info` | ok | **WIRED** | per the investigation's citations, unchanged |
| OTP app discovery onto code path | -- | **WIRED** | `daemon_cmd.rs:2024-2042` globs `$ROOT/lib/*/ebin` (picks up dialyzer/compiler/syntax_tools/parsetools) |

### Named gaps after re-verification (the actual cliff)

The shallow cliff the investigation predicted got shallower. The
remaining unknowns are not missing native BIFs -- they are *unexercised
pure-Erlang paths* that only a real run flushes out:

- **GAP-1 (the real one): `beam_lib:chunks(File, [debug_info])` ->
  `Backend:debug_info(core_v1, ...)`. -- CLOSED (DT-2).** The
  `debug_info`/`Dbgi` chunk path now runs end-to-end on DREAM,
  byte-matching OTP 29.0.1 on the deterministic projection. Proven by
  `crates/dreamvm/tests/dialyzer_debug_info_probe.rs`: on a kernel-booted
  node it reads the `Dbgi` chunk from a real `+debug_info` `.beam`,
  asserts the `{debug_info_v1, erl_abstract_code, {Forms, Opts}}` term,
  drives it through `erl_abstract_code:debug_info(core_v1, ...)` (which
  bottoms out in `compile:noenv_forms` -- the full forms -> Core lowering)
  to a `#c_module{}` Core result, and asserts the compact projection
  (module atom, backend tag, form count, Core module name, exported
  arities) equals the C-BEAM oracle. The `[abstract_code]` chunk shape
  (beam_lib's internal `erl_abstract_code:debug_info(erlang_v1, ...)`
  branch) is proven in the same test. The compiler being up (CB-1) closed
  this in practice -- no GAP-2 opcode/BIF gap surfaced on the debug_info
  -> Core path.
- **GAP-2: the `compiler` app on the dialyzer path. -- partially
  closed.** The `compile:noenv_forms` (abstract-code -> Core) slice that
  dialyzer's default BEAM-file mode leans on via GAP-1 is now proven
  (DT-2, above): it runs clean and matches C BEAM. The *remaining*
  GAP-2 surface is `compile:noenv_file` (source -> BEAM/Core), which
  typer (source mode) and dialyzer `--src` pull -- a wider opcode/BIF
  surface still unproven *through dialyzer/typer*. CB-1 (`dream erlc`
  compiling end-to-end) is strong evidence it holds, but the typer
  differential (DT-5) is the gate that proves it on the analysis path.
- **GAP-3: PLT-build cost + ETS/process scale.** A full
  `erts+kernel+stdlib` PLT build is ~400 modules, minutes of CPU, large
  ETS. Not a correctness gap; a *perf/soak* gate (s4 P2). The table/
  process limits are comfortably within bounds (per the investigation's
  s-Tier-4 arithmetic: ~140 ETS tables vs the 2053 default limit;
  workers vs the 262k process limit).
- **GAP-4 (latent): `digraph` named-ETS-table naming under repeated
  `digraph:new/0`.** Auto-loads; needs a one-shot smoke that repeated
  callgraph creation does not collide named tables. Low risk. -- Not hit
  in DT-3 (a single-module analysis creates the callgraph once); the
  DT-3 run did exercise `digraph_utils:subgraph` (see GAP-7 below).
- **GAP-5: `erlang:phash/2` (legacy `make_hash`) was unimplemented.
  -- CLOSED (DT-3).** Found by the DT-3 run: `dict` (which
  `dialyzer_dep` builds via `cerl_trees:fold`) hashes keys with
  `erlang:phash(Key, MaxN)` (`dict.erl:676,848`), and DREAM had only
  `phash2`. Implemented BEAM-exact (`dreamvm-bif-erlang/src/phash.rs`,
  pinned by `tests/phash_oracle.rs`). The empirical investigation's BIF
  map did not flag this -- a real run was required to surface it.
- **GAP-6: `ets:give_away/3` did not deliver the transfer message.
  -- CLOSED (DT-3).** It returned the `{'ETS-TRANSFER',...}` tuple as
  its value (instead of `true`) and never sent it, so
  `dialyzer_codeserver:give_away/2`'s `true = ets:give_away(...)` raised
  `{badmatch, ...}`. Fixed in `dreamvm-ets` (registry
  `give_away_with_transfer`) + `dreamvm-interp`
  (`deliver_ets_give_away_transfer` delivers via the process table and
  returns `true`).
- **GAP-7: `ets:info(T, memory|owner|heir|id|node)` returned
  `undefined`. -- CLOSED (DT-3).** `digraph:info/1` sums
  `ets:info(VT,memory) + ets:info(ET,memory) + ets:info(NT,memory)`
  (`digraph.erl:243-244`); the missing `memory` key made that
  `undefined + undefined` -> `badarith` inside `digraph_utils:subgraph`.
  Added the missing keys to `Table::info_items` (`memory` is a
  deterministic word estimate -- intrinsically implementation-specific;
  the rest faithful).

- **GAP-8: `re:run/2,3` reject iolist (deep-list) subjects. -- RESOLVED
  (`dreamvm-bif-erlang`).** The DT-3a default-indentation root cause:
  `erl_pp:form` returns a deep iolist that dialyzer's `pp_spec` feeds
  straight to `re:run`; DREAM's `term_to_bytes` (`re.rs`) delegated to
  `term_to_string`, which accepted only a flat charlist or a binary and
  raised `badarg`, so `sig/2` fell back to the unwrapped form. Fixed: the
  SUBJECT path now flattens full `iodata()` via `stdlib::collect_iolist`
  (== `erlang:iolist_to_binary/1`, matching the C BIF's
  `erts_iolist_to_buf`, `erl_bif_re.c:1691,1702`). Full analysis in the
  DT-3a section below + the DT-4/DT-5 next list. DT-3a is closed at the
  `re:run` level (the deep-iolist `pp_spec` subject now returns
  `{match,...}`; differential unit tests added).
- **GAP-9: `--build_plt --apps erts` aborts with a Rust UB panic
  (`slice::from_raw_parts_mut` alignment) early in the build fan-out.
  -- RESOLVED + RE-VERIFIED 2026-06-15 (slot-2).** The X-register
  rootset fix (`dreamvm-sched`, full-X-file rooting under `unsafe-arena`)
  holds: a real `dream dialyzer --build_plt --output_plt p.plt --apps
  erts` against the pinned OTP 29.0.1 now boots clean, reaches
  `Creating PLT ...`, and runs `Reading files and computing
  callgraph... done in 62.84 secs` + `Removing edges... done` -- the
  boot UAF that previously SIGSEGV'd before "Creating PLT" is gone. The
  build no longer reaches a *finished* PLT only because it hits the
  *next* blocker (GAP-11, below) during `dialyzer_codeserver`'s
  ETS->dict conversion -- a distinct bug, not GAP-9.
- **GAP-10: `--build_plt <single.beam>` raised `exit(calling_self)` where
  OTP exits 0. -- RESOLVED (re-verified 2026-06-15, slot-4).** The
  `calling_self` symptom was a downstream effect of the GAP-11
  `ets:foldl/3` tail-call resume corruption on the codeserver path; with
  GAP-11 closed, `dream dialyzer --build_plt --output_plt p.plt
  dt_clean.beam` now COMPLETES byte-identical to C BEAM (exit 2, same
  "Unknown functions" warnings -- `erlang:get_module_info/{1,2}` -- and a
  valid single-module PLT that reads back via `--plt_info`). No separate
  process-registration fix was needed.
- **GAP-11 / GAP-14 (RESOLVED 2026-06-15, slot-1; crate `dreamvm-interp`,
  the `ets:foldl/3` HO-BIF *tail-call* resume path).** Was the dominant
  dialyzer blocker; gated DT-4 (PLT build) and regressed DT-3 (read).
  `ets:foldl/3` corrupted the accumulator when the fold was reached via a
  TAIL call (`call_ext_only`) AND the callback ran a deep cross-module call
  (`dict:store/3`) that forced a slot-boundary GC mid-fold. It blocked BOTH
  the PLT *build* and the analysis *read* path, because
  `dialyzer_codeserver:ets_dict_to_dict/1` (`dialyzer_codeserver.erl:
  121-122`) is exactly `ets:foldl(fun({K,V},D) -> dict:store(K,V,D) end,
  dict:new(), Table)` -- in its own function, so the `ets:foldl` is a tail
  call from `get_contracts`/`finalize_*`. On DREAM it raised
  `{badrecord, []}` / `{badrecord, 1}` / `{badrecord, ok}` inside
  `dict:get_slot`/`fold_dict`; `--build_plt` died at
  `dialyzer_codeserver.erl:122` right after "Removing edges... done".

  **ROOT CAUSE.** The `call_ext_only` ETS HO-BIF dispatch arm hand-rolled
  the closure-entry frame handling instead of using the shared
  `ho_tail_apply_fun_call` helper (which the lists/maps tail arms use). It
  popped the `APPLY_FUN_RETURN_SENTINEL` that `setup_closure_entry` had
  JUST pushed and mistook it for the caller frame, setting
  `resume_ip = closure_entry_ip`. On fold completion the sentinel handler
  jumped back to the closure ENTRY instead of the caller, re-running the
  closure head (`fun({K,V}, Acc)`) against the accumulator -- the head
  `is_tuple`/`test_arity` then missed on the acc list (`func_info` ->
  `function_clause`) or `dict`'s internals raised `{badrecord, ...}`. The
  arm also never re-pushed the sentinel. The earlier cur_module commit was
  a partial fix (cross-module `cur_module` restore only). **FIX:** route
  the arm through `self.ho_tail_apply_fun_call(cont)` -- it pops the
  sentinel, inspects the real caller frame below it to compute `resume_ip`
  (a real `return_ip` or `APPLY_FUN_TAIL_RETURN`), and re-pushes the
  sentinel. The non-tail (`call_ext`) ETS arm was always correct.

  **Bisection (the trigger):** the IDENTICAL `ets:foldl + dict:store` fold
  runs correctly INLINE (non-tail arm) but crashes when lifted into a
  separate tail-called function. `lists:foldl` (pure Erlang) and a direct
  fun call work -- specific to the native `ets:foldl/3` tail dispatch.
  Verified failing-first + differential vs OTP 29.0.1; regression
  `dreamvm-interp/tests/ets_foldl_tail_call_resume.rs` (fixture
  `ets_foldl_tail_call_resume_test`), green flip-ON + flip-OFF.

  **PLT-build status (the headline):** a mini 2-module `--build_plt` and a
  real `--build_plt --apps erts` now COMPLETE on DREAM and write a
  structurally-valid classic PLT (`plt_info` reads it back; warnings
  byte-match OTP). DT-4 write path is unblocked; the DT-3 read-path
  regression (same `ets_dict_to_dict` conversion) is resolved.
- **GAP-12 (`erlang:halt/0,1` does not terminate the calling process;
  crate `dreamvm-bif-erlang` / `dreamvm-interp`). FILED 2026-06-15
  (slot-2).** `erlang:halt(N)` / `erlang:halt()` returns control to the
  caller instead of halting the VM immediately: code *after* the `halt`
  call still executes. The final OS exit code is correct (the boot
  driver's MFA eventually returns and shutdown propagates the code), but
  the synchronous "nothing runs after halt" contract is violated.
  **Repro (`-run` path, abs `-pa` to avoid GAP-13):**

  ```erlang
  go(_) -> io:format("B~n"), erlang:halt(0), io:format("A~n").
  %% DREAM prints B then A (exit 0); OTP prints only B (exit 0).
  %% halt(7): DREAM prints B then A but exits 7; OTP prints only B, exits 7.
  ```

  This is *why* dialyzer `--version` and `--help` crash with `{badmatch,
  ok}` at `dialyzer_cl_parse.erl:43`: `postprocess_side_effects/1`'s
  version/help clauses (`dialyzer_cl_parse.erl:265-273`) do `io:format(...)
  , erlang:halt(?RET_NOTHING_SUSPICIOUS)`; on DREAM the `halt(0)` returns
  `ok`, falls through, and the caller's `{Command, Opts} =
  postprocess_side_effects(ArgMap)` match fails on `ok`. OTP halts at the
  `io:format`/`halt` and never reaches line 43. The version string
  (`Dialyzer version v6.0`) prints byte-exact on DREAM -- only the
  non-termination diverges.
- **GAP-13 (`erl_prim_loader:get_loader_config/0` -> `badarg` on a
  relative `-pa`/`-pz`; crate `dreamvm-cli`). FIXED 2026-06-15 (slot-4).**
  A relative code-path dir (`-pa .`) made `code_server:absname/1` call
  `erl_prim_loader:get_cwd/0` -> `get_loader_config/0`, which raised
  `badarg` (`erl_prim_loader.erl:223`, `persistent_term:get(erl_prim_loader)`
  on an unseeded key); code_server init wedged and the boot driver
  reported `run queue drained while boot driver still alive` (exit 3). An
  absolute `-pa` worked (it skips `absname`). The bug was NOT a missing
  canonicalization (OTP's `erl` does not canonicalize `-pa` either): the
  `{efile, undefined}` loader-config seed (`seed_prim_loader_config`) ran
  only on the `--boot` path, leaving the lazy-load flow unseeded. In C
  BEAM `erl_prim_loader` starts (efile mode) before `init`/`code_server`,
  so `get_loader_config/0` always answers. FIX: seed unconditionally in
  `run_node` after `configure_code_path` (the gated `--boot` call is
  removed). Verified failing-first: pre-fix `dream erl -noshell -pa . -run
  relpa go x` drained (exit 3); post-fix it prints
  `relpa_loaded_from_relative_pa` byte-identical to C BEAM (exit 0).
  Regression: `daemon_cmd::tests::seed_prim_loader_config_installs_efile_undefined`.

The investigation's "Blocker 1/3" and the iplt `term_to_binary`
uncertainty are **retired** -- closed in code, verified above. GAP-5/6/7
were the *new* gaps the DT-3 run flushed out; GAP-8 (DT-3a), GAP-9
(DT-4 boot UAF), and **GAP-11/GAP-14 (the `ets:foldl/3` tail-call resume
accumulator corruption -- the dominant DT-4 build + DT-3 read blocker)**
are **RESOLVED**; GAP-13 (relative `-pa`) is **FIXED** (slot-4,
`dreamvm-cli`); **GAP-10 (single-beam `--build_plt` `calling_self`) is
RESOLVED** (the GAP-11 codeserver-path fix closed it -- re-verified
2026-06-15, slot-4). GAP-12 (`erlang:halt` non-termination) remains the
only residual runtime-crate gap; it blocks `--version`/`--help` and
typer's *no-PLT* error path, filed for its owner. The dialyzer
*launcher* (`dreamvm-cli`) is faithful and DT-1/DT-2 stay green.

### DROP-IN STATUS (verified end-to-end 2026-06-15, slot-4, OTP 29.0.1)

**dialyzer is a working drop-in on DREAM end-to-end.** A full workflow --
build a classic PLT *on DREAM*, then analyze real modules against it --
runs and matches C BEAM byte-for-byte. Verified empirically with real
`dream dialyzer`/`typer` against the pinned OTP 29.0.1 reference (no
mocks):

- **PLT build on DREAM (DT-4 write path) COMPLETES.**
  `dream dialyzer --build_plt --output_plt p.plt --apps erts` writes a
  valid 126 KB classic PLT; `--plt_info` reads back the identical 22-file
  erts module list (same order) as C BEAM's PLT. The build *output*
  ("Unknown functions"/"Unknown types" + exit 2) matches C BEAM. The
  single-beam `--build_plt <one.beam>` build is byte-identical too
  (GAP-10 closed).
- **DREAM-built PLT is cross-VM portable.** C BEAM dialyzer reads the
  DREAM-built PLT (`--plt_info` ok; analysis with it byte-exact) -- the
  PLT is a genuine classic PLT, not a DREAM-only artifact.
- **Analyze (DT-3 read path) byte-exact, all four PLT x VM crosses.**
  `dream dialyzer --plt <plt> <mod.beam>`: clean module -> exit 0,
  `done (passed successfully)`; discrepancy module -> exit 2 with the
  `Invalid type specification ... The return types do not overlap`
  warning, byte-identical to C BEAM under BOTH a DREAM-built and a
  C-BEAM-built PLT.
- **DT-3a default-indent byte-exact (GAP-8 fix verified end-to-end).**
  Without `--no_indentation`, the wrapped success-typing signature
  (`dt_bad:f\n          () -> {'tuple', 'here'}`) -- including the
  line-wrap and intra-tuple spacing -- matches C BEAM. The DT-3a residual
  is **closed**.
- **typer source mode (DT-5) byte-exact.** `dream typer --plt <plt>
  mod.erl` emits the inferred specs (`-spec add(number(),number()) ->
  number().`, `-spec tag(_) -> {'ok',_}.`) byte-identical to C BEAM,
  exit 0. This exercises the full `compile:noenv_file` source->Core path.
- **Residual (GAP-12 only):** typer's *no-PLT* error path prints the
  "No PLT file given" message byte-exact, then -- because DREAM's
  `erlang:halt/N` does not terminate the calling process (GAP-12) --
  continues into `typer_core:collect_info/1` and crashes (`{error,
  badarg}`, exit 3) instead of `halt`ing cleanly (C BEAM exits 1). Same
  root cause as `dialyzer --version`/`--help`. Owned by `dreamvm-interp`
  / `dreamvm-bif-erlang`; the launcher cannot reach it. With a PLT (the
  real workflow) typer is byte-exact.

- **Perf boundary (DT-6, honest):** the erts PLT build on DREAM's
  interpreter takes **~6m40s vs C BEAM's ~0.76s (~525x)**; analysis is
  fast (sub-second to ~0.6s, comparable to C BEAM once booted, plus a
  ~1.2s kernel boot per invocation). The build cost is the known DT-6
  deferred perf concern (the dispatch/codegen cliff, not a correctness
  gap) -- it does not affect drop-in *capability*, only build time.

The committed differential (`crates/dreamvm-cli/tests/dream_dialyzer_diff.rs`,
`#[ignore]`d -- minutes on the interpreter) now covers both DT-3
(prebuilt-PLT analyze, no-indent + default-indent) and DT-4 (build PLT on
DREAM + analyze + cross-VM `plt_info`). Both pass.

## 3. The launcher decision

**DECISION: native basename/subcommand dispatch reusing the CB-1 `erlc`
launcher seam -- one fixed flag-prefix assembler per tool, no new
binary, no new launcher path.**

- `dialyzer` (basename or `dream dialyzer`) assembles
  `+B -boot no_dot_erlang -run dialyzer plain_cl -extra <args>` and
  routes through the existing `run_as_erl` / `run_erl_shim_inner`
  machinery (the `-run M F` -> `Apply` dispatch that erlc/escript use).
- `typer` assembles `+B -boot no_dot_erlang -noinput -run typer start
  -extra <args>` (add `-noinput` unless `--shell` is passed, matching
  `typer.c:199-200`).
- Add `"dialyzer"` and `"typer"` to `OTP_SHIM_NAMES`
  (`main.rs:38`) so the busybox-style basename dispatch routes them, per
  the compat-binary-tree CB-4 install model. Until install-layout lands,
  `dream dialyzer ...` / `dream typer ...` subcommands are the interim
  entry.
- **Shared prereq: CB-0 named-boot resolver** (`-boot no_dot_erlang`
  from `$ROOT/bin`). dialyzer/typer add nothing beyond what erlc needs.

This is the simplest faithful surface (simplicity.md) and it inherits
the exit-code propagation (`halt/1` -> process exit) that the
`-noshell` halt path already wires (`daemon_cmd.rs`). **Rejected:** a
Rust dialyzer/typer front-end with its own `main` (buys nothing; OTP's
own front-ends are near-identical C stubs); reimplementing any analyzer
module (ADR 0012).

## 4. Sequenced chunks + gates

Priorities reflect that dialyzer/typer gate **type-check CI**, not the
build/run loop -- they sit at P2 in the compat-binary tree (CB-9). The
MVP is "analyze a small module against a prebuilt PLT and match C BEAM";
the expensive parts (full-PLT build perf, typer/source-compile) defer
behind it.

**Prereqs (not owned here):** CB-0 named-boot resolver; the `-run` halt
path (done). `gleam`/`rebar3` smoke is unrelated.

**DT-1 -- launcher + boot. -- DONE.**
`dialyzer` and `typer` are native launchers in `dreamvm-cli`
(`main.rs::dialyzer_erl_flags` / `typer_erl_flags`, sharing
`tool_run_erl_flags`), mirroring the CB-1 `erlc` / CB-2 `escript` seam:
a dedicated basename dispatch (`dialyzer`/`typer` symlink to `dream`) +
`dream dialyzer` / `dream typer` subcommands, both routing through
`daemon_cmd::run_as_erl`. The assembled prefix is
`-noinput -boot no_dot_erlang -run <dialyzer plain_cl | typer start>
-extra <args>` (`-noinput` dropped when `--shell` is passed, which is
itself consumed -- matching `dialyzer.c:263-274` / `typer.c:192-200`).
Flag-assembly unit tests live in `main.rs` (`dialyzer_erl_flags_*`,
`typer_erl_flags_*`). The end-to-end proof is DT-3 below: `dialyzer
plain_cl` boots, prints the version, parses argv via
`init:get_plain_arguments/0`, runs the analysis, and `cl_halt`s with the
contract exit code -- all on DREAM consuming OTP's own `dialyzer.beam`.

**DT-2 -- debug_info chunk -> Core (gate: GAP-1 closed). -- DONE.**
Proven `beam_lib:chunks(F, [debug_info])` ->
`erl_abstract_code:debug_info(core_v1, ...)` returns Core Erlang on
DREAM for a real `+debug_info` `.beam`, matching the OTP-29.0.1 oracle.
The probe is `crates/dreamvm/tests/dialyzer_debug_info_probe.rs` (sibling
to `beam_lib_chunks_probe.rs`): kernel-booted, differential against C
BEAM on the deterministic projection (module / backend tag / form count
/ Core module / exported arities), with the OTP-29.0.1 ground truth
locked verbatim; it also covers the `[abstract_code]` chunk shape. No
compiler-app (GAP-2) gap surfaced on this path -- CB-1 had already
brought the `compile:noenv_forms` slice up.

**DT-3 -- MVP differential: analyze against a prebuilt PLT. -- DONE
(under `--no_indentation`; default-indent wrapping is a documented
residual).** The differential lives in
`crates/dreamvm-cli/tests/dream_dialyzer_diff.rs` (`#[ignore]`d: a full
classic-PLT analysis on DREAM's interpreter takes minutes -- run on
demand with `--ignored --nocapture`). It compiles a clean module and a
known-discrepancy module with OTP's `erlc +debug_info`, builds a small
classic PLT (`--build_plt --apps erts`) on C BEAM, then runs **both** C
BEAM dialyzer (the oracle) and `dream dialyzer` on the identical inputs
and asserts byte-equality + exit codes:

- clean module -> exit `0`, `done (passed successfully)` -- matches OTP;
- discrepancy module -> exit `2` (`?RET_DISCREPANCIES`) with the warning
  `Invalid type specification for function dt_bad:f/0. The success
  typing is dt_bad:f() -> {'tuple','here'} But the spec is dt_bad:f() ->
  integer() The return types do not overlap` -- byte-identical to OTP.

This proves the analyzer runs end-to-end on DREAM consuming the prebuilt
PLT: the launcher + boot + arg parse, the PLT read (`dialyzer_cplt`
`binary_to_term` + the `erlang:md5` implementation-md5 check), DT-2's
debug_info -> Core, and the analysis modules (`dialyzer_dep`,
`dialyzer_succ_typings`, `dialyzer_codeserver`, `digraph_utils`, ...).

*Three substrate gaps surfaced and were fixed* (all bounded, BEAM-exact,
verified against OTP source):

1. **`erlang:phash/2` was unimplemented** (`dict`'s slot hash, pulled by
   `dialyzer_dep` via `cerl_trees:fold`). Implemented as a BEAM-exact
   port of OTP's legacy `make_hash` (`erl_term_hashing.c:165-420`) in
   `dreamvm-bif-erlang/src/phash.rs`, reusing the `atom_hash` hashpjw the
   `phash2` module already carries. Pinned to OTP 29.0.1 by
   `tests/phash_oracle.rs`.
2. **`ets:give_away/3` returned the transfer message and never delivered
   it** (so `true = ets:give_away(...)` in `dialyzer_codeserver:give_away/2`
   raised `{badmatch, {'ETS-TRANSFER',...}}` and the recipient hung). The
   registry now exposes `give_away_with_transfer` returning
   `(new_owner, message)`; an interp intercept
   (`deliver_ets_give_away_transfer`) delivers the message via
   `ProcessTable::deliver_send` and returns `true`, mirroring the
   owner-exit heir-delivery pattern.
3. **`ets:info(T, memory | owner | heir | id | node)` returned
   `undefined`** (so `digraph:info/1`'s `ets:info(_,memory) + ...` raised
   `badarith`). Added the missing keys to `Table::info_items`; `memory`
   is a deterministic word-count estimate (intrinsically
   implementation-specific per the OTP docs -- an additive, documented
   divergence), the rest are faithful.

**DT-3a residual -- ROOT CAUSE FOUND (2026-06-14), NOT a cosmetic
unknown.** Under dialyzer's *default* indentation (`indent_opt = true`),
OTP wraps the success-typing signature across lines via
`dialyzer.erl:sig/2`'s pretty path. On DREAM that path falls into its own
`catch _:_ -> Src` fallback and emits the unwrapped single-line form, so
the default-mode warning text differs by (a) line-wrapping and (b) the
intra-tuple spacing (`{'tuple','here'}` on the fallback vs
`{'tuple', 'here'}` from `erl_pp`). `--no_indentation` pins the text to
the single-line form on *both* VMs and is byte-exact today.

The fallback's trigger was isolated step-by-step (escript probes through
the *real* `-run M F` path -- note the `-eval`/`-s` boot path has its own
unrelated `erl_prim_loader:get_loader_config/0 badarg`, see the DT-4
findings; use `-run` to drive probes):

1. `erl_scan:string` / `erl_parse:parse_form` -- work on DREAM.
2. `erl_pp:form(Form, [{quote_singleton_atom_types,true}])` -- produces
   **byte-identical** output on both VMs (`"-spec a:b() -> {'tuple',
   'here'}.\n"`). NOT the gap.
3. `pp_spec/1`'s **`re:run(Sig, RE, [{capture,all_but_first,list},
   dotall, unicode])` raises `error:badarg` on DREAM** because
   `erl_pp:form` returns a **deep iolist** (`unicode:chardata()`) and
   DREAM's `re:run` rejects an iolist subject. OTP `re:run/2,3` accept
   `Subject :: iodata() | unicode:charlist()` (`re.erl:293,803`); DREAM
   accepts only a *flat* charlist or a binary.

**GAP-8 (the DT-3a root cause): `re:run/2,3` reject iolist (deep-list)
subjects. -- RESOLVED, crate `dreamvm-bif-erlang`.** Root cause was
`crates/dreamvm-bif-erlang/src/re.rs::term_to_bytes` (the SUBJECT path),
which delegated to `term_to_string`: that `Cons` arm walked the list
expecting every element to be an `Int` codepoint and returned `None`
(-> `badarg`) on any nested list or binary element. OTP's subject is
`iodata()`, so a deep iolist with nested binaries is valid. Minimal repro
(both VMs, via `-run`):

```erlang
RE   = <<"-spec a:b\\s*(.*)\\.\\n*">>,
Opts = [{capture, all_but_first, list}, dotall, unicode],
re:run("-spec a:b() -> {'tuple', 'here'}.\n", RE, Opts).            %% DREAM+OTP: {match,...}
re:run(["-spec a:b",[],[["() -> "],[["{"],["'tuple'",", ","'here'"],["}"]]],".\n"], RE, Opts). %% OTP+DREAM (post-fix): {match,...}  (pre-fix DREAM: badarg)
```

Fix: `term_to_bytes` now flattens full `iodata()` via the crate-canonical
`stdlib::collect_iolist` (== `erlang:iolist_to_binary/1`), exactly as
OTP's C BIF does (`erts_iolist_size` + `erts_iolist_to_buf`,
`erl_bif_re.c:1691,1702`). Bytes 0..=255, binaries, nested lists, and an
improper-tail binary are all accepted; integers > 255 still `badarg`
(probed: `re:run([256],"x")` -> `badarg` on OTP 29.0.1). High bytes are
latin1 (not UTF-8) without the `unicode` option, and capture index
offsets stay byte-oriented (downstream `Subject::decode`). The PATTERN
path is unchanged (only the subject coercion). Differential unit tests
(`run_accepts_iodata_subject_matches_otp`,
`run_iodata_subject_high_bytes_are_latin1_matches_otp`,
`run_dt3a_pp_spec_deep_iolist_subject_matches_otp`) lock the OTP 29.0.1
parity, failing-first proven. DT-3a is closed end-to-end at the `re:run`
level: `pp_spec` now returns the wrapped signature and DREAM's
default-indent warning text matches OTP. No `dreamvm-cli` change needed.

**DT-4 -- PLT build on DREAM. -- DONE (2026-06-15, slot-4).** Build the
same small PLT *on DREAM* (`--build_plt`), then (a) assert the analysis
using the DREAM-built PLT matches DT-3's oracle, and (b) sanity-check the
PLT. **Verified end-to-end:** `dream dialyzer --build_plt --apps erts`
writes a valid 126 KB classic PLT; `--plt_info` reads back the identical
22-file erts module list as C BEAM; the DREAM-built PLT is cross-VM
portable (C BEAM dialyzer reads it and analyzes byte-exact); and DREAM
analysis with the DREAM-built PLT matches OTP byte-for-byte (clean -> 0,
discrepancy -> 2 with the identical warning). The single-beam build is
byte-identical too. This closes the `term_to_binary([compressed])` +
`beam_lib:all_chunks`/`md5` write path + the `spawn_monitor` subproc
fan-out. As doctrine predicted, exact-byte PLT equality is **not**
required (the DREAM single-beam PLT is 508 B vs C BEAM's 507 B -- dict/set
iteration order inside the compressed term -- but both read back
correctly); equality is *behavioural* (same warnings). Covered by
`dream_built_plt_matches_otp_analysis` in `dream_dialyzer_diff.rs`. The
build *cost* (~525x C BEAM on the interpreter) is the DT-6 perf concern,
not a correctness gap.

**DT-4 empirical history (the gaps it flushed, all now closed):**

The DT-4 build path flushed three runtime gaps en route, all now closed
(GAP-9 boot UAF, GAP-10 single-beam `calling_self`, GAP-11 `ets:foldl/3`
tail-call resume). The empirical history is preserved below for the root
causes:

- **GAP-9: `dialyzer --build_plt --apps erts` aborts with a Rust UB
  panic. -- RESOLVED (slot-1, 2026-06-14). Crate: `dreamvm-sched` (the
  X-register rootset narrowing), NOT the collector, NOT interp `Arc`.**
  The flip-ON daemon aborted (non-unwinding, no Erlang stack) with
  `slice::from_raw_parts_mut requires the pointer to be aligned and
  non-null` early in the boot fan-out (before "Creating PLT", crashdump 0
  processes). ASan (an earlier slot-1 pass) traced a heap-use-after-free
  READ in the generational minor-GC scan, of a young `Region` Slab freed by
  a prior minor GC's `bulk_reclaim`. **The collector-forwarding-miss
  hypothesis that ASan trace suggested was refuted**, as was the earlier
  slot-4 interp boxed-`Arc<Boxed::Fun>` over-release hypothesis.
  **Final root cause: a MISSING ROOT, not a missed forwarding.** A cheap,
  deterministic `DREAMVM_GC_LEAK_POISON`-gated tripwire in
  `dreamvm-gc::collector::evacuate_word` (`debug_dangle_tripwire`,
  O(freed-ranges)) fired during `root-evacuation`, and the C9 missed-root
  finder named the holder: **`x_regs[12..16]` held live cons values
  (`owner == the collecting process itself`) "omitted from the GC
  rootset."** The C12 X-register narrowing (`resume_live_x_extent`) dropped
  live registers above the resume op's arity/`live` bound (the OTP
  `p->arity`-at-context-switch invariant does not hold at DREAM's yield
  point the way C12 assumed); those young cells were never promoted, were
  bulk-reclaimed, and a later slot's GC dereferenced the dangling X
  register -> the SIGSEGV (the 2/3-vs-1/3 non-determinism is the UAF
  reused-memory window). **Fix: revert C12; under `unsafe-arena` root the
  FULL allocated X register file** (`effective_hint = None` in
  `run_loop/mod.rs`), mirroring the C6 Y-stack decision (the exact live X
  extent is not reliably recoverable from the resume op in DREAM). The
  collector's forwarding invariant was always sound; its missing
  precondition was rootset completeness, owned by the scheduler, now
  restored. **Proof:** `dream dialyzer --build_plt --apps {kernel,erts}` no
  longer aborts in the boot (10/10 no-poison runs reach "Creating PLT", 0
  panics; pre-fix SIGSEGV every run); the LEAK_POISON tripwire + C9 finder
  go silent; a new `dreamvm-gc` regression test pins the boxed-interior
  old->young edge (Miri-clean); `cargo test -p dreamvm-gc -p dreamvm-term`
  green in all three feature states. Full diagnosis in
  `docs/process/backlog.md` GAP-9 + `docs/crates/dreamvm-gc.md` Open
  question 0. (En route, an earlier slot-1 pass also fixed a separate,
  genuine boxed-`Arc` over-SHARE at the spawn-arg boundary --
  `ProcessImpl::set_args` `copy_into`s the child's entry args -- a real
  correctness fix but NOT the GAP-9 crash cause.) DT-4 is now unblocked at
  the boot level; the remaining DT-4 gate is the full PLT write path
  running to completion (slow on the interpreter) + GAP-10.

  **RE-VERIFIED 2026-06-15 (slot-2).** A real `dream dialyzer
  --build_plt --output_plt /tmp/dream_erts.plt --apps erts` against the
  pinned OTP 29.0.1 boots clean, reaches `Creating PLT ...`, and runs
  `Reading files and computing callgraph... done in 62.84 secs` +
  `Removing edges... done in 1.01 secs` -- the GAP-9 boot UAF is gone.
  The build then fails at the *next* blocker, **GAP-11**: the
  `dialyzer_codeserver:ets_dict_to_dict/1` ETS->dict conversion raises
  `{badrecord, ok}` at `dict:get_slot/2` (`dict.erl:676`), because that
  function is `ets:foldl(fun({K,V},D)->dict:store(K,V,D) end, dict:new(),
  Table)` and DREAM's native `ets:foldl/3` corrupts the dict-record
  accumulator across the HO-BIF callback boundary (see GAP-11 in s2). So
  DT-4's PLT *write* path (`term_to_binary([compressed])` +
  `beam_lib:all_chunks` + `erlang:md5`) is still unexercised, but the
  blocker is now GAP-11, not GAP-9.
- **GAP-10: `dialyzer --build_plt <single.beam>` raises
  `exit(calling_self)`. -- FILED, crate `dreamvm-interp`
  (process registration / `whereis`-resolves-to-self).** OTP builds a
  single-module PLT cleanly (exit 0, PLT written, only "Unknown
  functions" warnings). DREAM raises `error:calling_self` at
  `dialyzer.erl:685` (`doit/1`). `calling_self` is OTP's `gen.erl:231`
  guard (`do_call(Process,...) when Process =:= self() -> exit(calling_self)`):
  a `gen_server:call` whose target pid equals the caller's own pid. So
  during the single-beam build, a registered name (the codeserver /
  PLT-manager) resolves to the *calling* process's pid on DREAM -- either
  a spawned server got the caller's pid, or a `whereis`/`register`
  divergence makes a name resolve to self. Repro:
  `dream dialyzer --build_plt --output_plt p.plt dt_clean.beam`
  (vs OTP, which exits 0). This is independent of GAP-9 (different code
  path: no `--apps`, no fan-out abort).

**History (slot-2 -> slot-1 -> slot-4):** GAP-9 RESOLVED; GAP-11 was the
dominant blocker and had transiently *regressed* DT-3 (`ets:foldl/3` +
`dict:store` corruption in `dialyzer_codeserver:ets_dict_to_dict/1`, on
both the PLT-build write path and the analysis read path). **GAP-11 is
now RESOLVED (slot-1) and GAP-10 fell out with it (slot-4):** DT-3 is
green again, DT-4 (build on DREAM) COMPLETES, and the single-beam build
no longer hits `calling_self`. All ETS->dict-step blockers are closed.

**DT-5 -- typer (gate: annotation matches OTP). -- DONE (2026-06-15,
slot-4).** typer needs the source-compile path (GAP-2: `compile:noenv_file`,
source -> Core). **Verified byte-exact:** `dream typer --plt <plt>
mod.erl` on a spec-less source emits the inferred annotations
(`-spec add(number(),number()) -> number().`,
`-spec tag(_) -> {'ok',_}.`) byte-identical to C BEAM, exit 0 -- proving
the compiler-on-source surface holds on the typer analysis path. The one
divergence is the *no-PLT* error path (GAP-12 `erlang:halt`
non-termination: typer prints "No PLT file given" byte-exact, then
continues past the `halt` into `typer_core:collect_info/1` and crashes
instead of exiting 1). That is a runtime-crate gap, not a typer/launcher
gap; with a PLT (the real workflow) typer is a drop-in.

**DT-6 (deferred / large) -- full-PLT-build perf + incremental PLT.**
Building `erts+kernel+stdlib` (GAP-3) and the `--incremental` iplt path.
*Gate:* a soak/perf measurement, not a correctness gate. Defer until the
MVP (DT-3) is green and a real consumer needs a full PLT.

### MVP vs deferred (explicit)

- **Full drop-in (CB-9 headline value): DONE.** DT-1 + DT-2 + DT-3 +
  **DT-3a + DT-4 + DT-5** -- the complete dialyzer workflow runs on DREAM
  and matches C BEAM byte-for-byte: **build a classic PLT on DREAM**, then
  **analyze** real modules against it (clean -> 0, discrepancy -> 2 with
  the identical warning, both default- and `--no_indentation`), and
  **typer** source-mode spec inference. See the DROP-IN STATUS block in
  s2. Verified end-to-end 2026-06-15 (slot-4) against OTP 29.0.1.
  - **DT-3a** -- **CLOSED end-to-end.** Root cause GAP-8 (`re:run`
    rejected iolist subjects, `dreamvm-bif-erlang`, fixed via
    `stdlib::collect_iolist`); the default-indent wrapped warning now
    matches C BEAM byte-for-byte through the full launcher path.
  - **DT-4 (PLT build on DREAM)** -- **DONE.** `--build_plt` exercises
    `term_to_binary([compressed])` + `beam_lib:all_chunks` + the
    `erlang:md5` write path + the `spawn_monitor` subproc fan-out; the
    DREAM-built PLT reads back via `plt_info` (on both VMs) and analysis
    with it matches the oracle. (GAP-9 / GAP-10 / GAP-11 all closed.)
  - **DT-5 (typer source mode)** -- **DONE.** The full
    `compile:noenv_file` (source -> Core) surface holds on the typer path;
    emitted `-spec`s match C BEAM byte-for-byte (with a PLT). The no-PLT
    error path is the only divergence (GAP-12 `erlang:halt`, runtime
    crate, not typer).
- **Residual (one runtime-crate gap):** GAP-12 (`erlang:halt/N` does not
  terminate the caller, `dreamvm-interp`/`dreamvm-bif-erlang`). It blocks
  `dialyzer --version`/`--help` and typer's no-PLT error path -- both are
  off the main analyze/build workflow. Filed for its owner; the launcher
  cannot reach it.
- **Deferred (large, own gate):** DT-6 -- full-stdlib PLT build *perf*
  and the incremental PLT mode. The erts PLT build is ~525x C BEAM on the
  interpreter (the dispatch/codegen cliff); a real `erts+kernel+stdlib`
  build is minutes. These are scale/soak items, not correctness blockers,
  and gate only *cost*, not *capability* -- the workflow above proves
  capability. No internal consumer until a real type-check CI target
  appears.

## 5. Key OTP citations

- C launchers: `erts/etc/common/dialyzer.c:254-257`,
  `erts/etc/common/typer.c:181-200`.
- Entry points: `lib/dialyzer/src/dialyzer.erl:474-493` (`plain_cl/0`),
  `:693-710` (`cl_halt` -> `halt(RetCode)`); `lib/dialyzer/src/typer.erl:54-60`
  (`start/0`), `:215` (usage/`--help`).
- typer = source mode: `lib/dialyzer/src/typer_core.erl:149,877`
  (`dialyzer_utils:get_core_from_src/2`).
- debug_info -> Core: `lib/dialyzer/src/dialyzer_utils.erl:141-152`
  (`beam_lib:chunks(File,[debug_info])` -> `Backend:debug_info(core_v1,...)`).
- PLT default path: `lib/dialyzer/src/dialyzer_cplt.erl:86-92`
  (`filename:basedir(user_cache,"erlang")` / `$DIALYZER_PLT`).
- PLT format: `dialyzer_cplt.erl:296-297` (write,
  `term_to_binary(Record,[compressed])` + `file:write_file`),
  `:188-190` (read, `file:read_file` + `binary_to_term`), `:74-81`
  (`#file_plt{}` record).
- PLT md5: `dialyzer_cplt.erl:364-391` (`compute_implementation_md5` over
  `erl_bif_types.beam`/`erl_types.beam`; `compute_md5_from_file` ->
  `beam_lib:all_chunks` + `erlang:md5(lists:sort(...))`).
- PLT subproc: `dialyzer_cplt.erl:436-451` (`subproc` =
  `erlang:spawn_monitor`).
- ETS PLT shape: `dialyzer_plt.erl:86-89` (compressed tables),
  `:252-289` (`fun2ms`/`select_delete`/`tab2list`).

## 6. Pointers

- BIF-surface dependency map (per-module, all AUTO-LOAD):
  `docs/process/dialyzer-empirical-investigation.md`. Note: its named
  Blockers 1 and 3 and the iplt `term_to_binary` uncertainty are
  **closed in code** (see s2 above); treat it as the dependency map, this
  doc as the launcher + sequence + readiness-as-of-now.
- Launcher seam + Class-A framing: `docs/design/compat-binary-tree.md`
  (CB-0 named-boot resolver, CB-1 erlc, CB-9 this sub-design).
