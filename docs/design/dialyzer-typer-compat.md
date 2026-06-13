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
  callgraph creation does not collide named tables. Low risk.

The investigation's "Blocker 1/3" and the iplt `term_to_binary`
uncertainty are **retired** -- closed in code, verified above.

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

**DT-1 -- launcher + boot, no analysis (gate: process starts + halts).**
Add `dialyzer`/`typer` to `OTP_SHIM_NAMES`; assemble the two flag
prefixes; route through `run_as_erl`. *Gate:* `dialyzer --help` and
`dialyzer --version` run on DREAM and `halt(0)` with C-BEAM-identical
stdout (these paths touch no analysis, no PLT -- they flush the launcher
+ arg parsing + `init:get_plain_arguments` + exit-code wiring). `typer
--help` likewise (`typer.erl:215`).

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

**DT-3 -- MVP differential: analyze against a prebuilt PLT (gate:
warnings + exit code match OTP).** *Oracle (ADR 0008):*
1. With **C-BEAM** OTP 29.0.1, build a small classic PLT over a 2-3
   module app: `dialyzer --build_plt --output_plt fixtures/dt.plt -r
   <app/ebin>` (committed as a fixture; small).
2. Author a module with a **known type error** (e.g. a function spec'd
   `-> integer()` that returns an atom, or a guaranteed-fail pattern).
3. Run `dialyzer --plt fixtures/dt.plt <mod>.beam` on **C BEAM** ->
   capture stdout (the discrepancy text) + exit code (`2` =
   `?RET_DISCREPANCIES`). This is the oracle.
4. Run the same on **DREAM** -> assert byte-identical warning text and
   identical exit code.
*Gate:* DREAM's dialyzer output and exit code match C BEAM's on both a
clean module (exit `0`, "done (passed successfully)") and the
known-error module (exit `2`, matching discrepancy text). This is the
MVP -- it proves the analyzer runs end-to-end on DREAM consuming the
prebuilt PLT, without DREAM having to *build* the PLT.

**DT-4 -- PLT build on DREAM (gate: DREAM-built PLT == C-BEAM-built
PLT for the same app, and analysis with it matches).** Build the same
small PLT *on DREAM* (`--build_plt`), then (a) assert the analysis using
the DREAM-built PLT matches DT-3's oracle, and (b) sanity-check the PLT
record (version, the `file_md5_list` covers the same modules). Closes
the `term_to_binary([compressed])` + `beam_lib:all_chunks`/`md5` write
path. *Note:* exact-byte PLT equality is **not** required (dict/set
iteration order, timestamps) -- equality is *behavioural* (same
warnings) per BEAM-compat doctrine. *Gate:* DREAM-built-PLT analysis
matches the oracle.

**DT-5 -- typer (gate: annotation matches OTP).** typer needs the
source-compile path (GAP-2 fully). *Oracle:* `typer <mod>.erl` on C BEAM
-> capture the emitted `-spec` annotations; assert DREAM emits identical
specs for the same source. *Gate:* annotations match. Deferred behind
DT-3/DT-4 because it pulls the whole compiler-on-source surface.

**DT-6 (deferred / large) -- full-PLT-build perf + incremental PLT.**
Building `erts+kernel+stdlib` (GAP-3) and the `--incremental` iplt path.
*Gate:* a soak/perf measurement, not a correctness gate. Defer until the
MVP (DT-3) is green and a real consumer needs a full PLT.

### MVP vs deferred (explicit)

- **MVP (close CB-9's headline value):** DT-1 + DT-2 + DT-3 -- run
  dialyzer on DREAM against a **prebuilt** classic PLT and match C BEAM's
  warnings + exit codes on a small app with a known type error. This is
  the smallest end-to-end proof that dialyzer works as a drop-in.
- **Next:** DT-4 (PLT build on DREAM) + DT-5 (typer source mode).
- **Deferred (large, own gate):** DT-6 -- full-stdlib PLT build *perf*
  and the incremental PLT mode. These are scale/soak items, not
  correctness blockers, and have no internal consumer until a real
  type-check CI target appears. (Not a tombstone: the engineering reason
  to defer is that they gate only *cost*, not *capability* -- the MVP
  proves capability with a small prebuilt PLT.)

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
