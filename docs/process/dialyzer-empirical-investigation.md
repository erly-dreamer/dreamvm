# Dialyzer empirical investigation

<!-- STATUS: SUPERSEDED -->
<!-- Successor: docs/design/dialyzer-typer-compat.md (CB-9 sub-design) -->
<!-- Named blockers: os:type/0 (Blocker 1) was closed by commit "bif: os:cmd/{1,2}
     + os:type/0 + os:getpid/0 (BL-STDLIB-07)"; erlang:unique_integer/1 (Blocker 3)
     was closed by "v0.5 B4: counters:* + erlang time/unique_integer BIFs for
     Phoenix LiveView". The successor design doc re-verifies readiness and carries
     the launcher decision and chunk sequence. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: SUPERSEDED by `docs/design/dialyzer-typer-compat.md`**

The compat sub-design (`docs/design/dialyzer-typer-compat.md`) is the
current authority for dialyzer/typer work. That doc explicitly names this
investigation as the authoritative dependency *map* (preserved below) while
itself carrying the launcher decision, the re-verified substrate readiness,
and the gated chunk sequence. Two of the three concrete blockers in the
"Cliff summary" are now closed in code:

- Blocker 1 (`os:type/0`): closed -- "bif: os:cmd/{1,2} + os:type/0 +
  os:getpid/0 (BL-STDLIB-07)".
- Blocker 3 (`erlang:unique_integer/1`): closed -- "v0.5 B4:
  counters:* + erlang time/unique_integer BIFs for Phoenix LiveView".

Remaining work is tracked in the successor design doc and the backlog.
Read this file as the dependency map; do not use its "Cliff summary" as
a current work queue.

---

Static analysis only. No attempt to run dialyzer on DREAM. All findings
are sourced directly from `~/github/erlang/otp/lib/dialyzer/src/` and
cross-referenced against DREAM's current BIF surface.

OTP source pinned per `mise.toml` (OTP 29.0.1).

---

## Method

Traced the entire dialyzer call chain from entry (`dialyzer:plain_cl/0`)
through `dialyzer_cl`, `dialyzer_analysis_callgraph`, `dialyzer_coordinator`,
`dialyzer_worker`, `dialyzer_succ_typings`, `dialyzer_typesig`,
`dialyzer_dataflow`, and supporting modules. For each external OTP module
called, cross-checked against DREAM's coverage in
`docs/process/stdlib-coverage-sweep.md` and the live crate tree.

---

## Dialyzer module map

### Internal dialyzer modules (all run as auto-load on DREAM)

These are pure Erlang within the `dialyzer` OTP application. They auto-load
and execute on DREAM's interpreter without native BIF intervention, as long
as their external dependencies are satisfied.

| Module | Role | Status |
|--------|------|--------|
| `dialyzer` | Public API, formatting | AUTO-LOAD |
| `dialyzer_cl` | Command-line driver | AUTO-LOAD |
| `dialyzer_cl_parse` | CLI arg parser | AUTO-LOAD |
| `dialyzer_options` | Option record builder | AUTO-LOAD |
| `dialyzer_analysis_callgraph` | Compile phase coordinator | AUTO-LOAD |
| `dialyzer_coordinator` | Parallel job dispatcher | AUTO-LOAD |
| `dialyzer_worker` | Per-SCC worker process | AUTO-LOAD |
| `dialyzer_succ_typings` | Success typing loop | AUTO-LOAD |
| `dialyzer_typesig` | Type inference engine | AUTO-LOAD |
| `dialyzer_dataflow` | Dataflow analysis | AUTO-LOAD |
| `dialyzer_callgraph` | Call graph builder | AUTO-LOAD |
| `dialyzer_codeserver` | Module code store | AUTO-LOAD |
| `dialyzer_plt` | PLT structure | AUTO-LOAD |
| `dialyzer_cplt` | Classic PLT file I/O | AUTO-LOAD |
| `dialyzer_iplt` | Incremental PLT file I/O | AUTO-LOAD |
| `dialyzer_contracts` | Contract checker | AUTO-LOAD |
| `dialyzer_behaviours` | Behaviour callback checker | AUTO-LOAD |
| `dialyzer_utils` | Utilities (beam_lib wrapper, etc.) | AUTO-LOAD |
| `dialyzer_dep` | Dependency analysis | AUTO-LOAD |
| `dialyzer_typegraph` | Type graph | AUTO-LOAD |
| `dialyzer_clean_core` | Core Erlang cleaner | AUTO-LOAD |
| `dialyzer_timing` | Timing stats | AUTO-LOAD |
| `dialyzer_incremental` | Incremental mode driver | AUTO-LOAD |
| `erl_types` | Type lattice (vendored from compiler) | AUTO-LOAD |
| `erl_bif_types` | BIF type specs | AUTO-LOAD |
| `cerl_prettypr` | Core Erlang pretty-printer | AUTO-LOAD |
| `typer` / `typer_core` | Type annotator | AUTO-LOAD |

All internal modules: execution blocked not by auto-load limitations but by
the external dependencies enumerated below.

---

## External dependency analysis

### Tier 1 -- Hard blockers (dialyzer cannot start without these)

#### 1. `beam_lib:chunks/2` with `debug_info` chunk

**Where called:** `dialyzer_utils:get_core_from_beam/1,2` (OTP source:
`dialyzer_utils.erl:142`).

**What it does:** Reads the `debug_info` chunk from a `.beam` file. This is
the entry point for all BEAM-file analysis. `debug_info` contains the
Core Erlang AST (or a backend opaque form). Without this, dialyzer cannot
parse any module.

**DREAM status:** `beam_lib` is classified AUTO-LOAD in
`stdlib-coverage-sweep.md` (line 86). The module itself loads fine. The
blocker is `beam_lib:chunks/2`, which internally calls `file:read_file/1`
and does binary pattern matching to extract named chunks.

`file:read_file/1` is covered in DREAM. Binary pattern matching is supported.
Chunk extraction is pure Erlang -- no NIF. **Assessment: beam_lib:chunks/2
is likely functional on DREAM.** Needs a targeted test to confirm, but no
structural blocker is visible.

**First unresolved question:** The `debug_info` backend
(`erl_abstract_code` or `beam_kernel_to_core`) may call `compile:forms/2`
internally. See Tier 2.

#### 2. `ets:lookup_element/4` (4-arg form with default)

**Where called:** `dialyzer_coordinator:wait_for_success_typings/2` (OTP
source: `dialyzer_coordinator.erl:151`) -- `ets:lookup_element(Tab, Key, Pos, Default)`.
The 4-arg form returns a default instead of raising if the key is absent.

**DREAM status:** DREAM has `ets:lookup_element/3` (raises on missing key)
and `ets:lookup_element/4` (the default form). Confirmed in
`crates/dreamvm-ets/src/ets_bif_table.rs:1019-1025` -- both arities are
registered. **Not a blocker.**

#### 3. `erlang:spawn_monitor/1` and process monitoring

**Where called:** `dialyzer_analysis_callgraph.erl:189` and
`dialyzer_iplt.erl:535` use `erlang:spawn_monitor(Fun)`.
`dialyzer_timing.erl:45` uses `spawn_link`.

**DREAM status:** `erlang:spawn_monitor/1` is wired in DREAM
(`crates/dreamvm-bif-erlang/src/process.rs:1565-1586`). `spawn_link` is
wired. `erlang:monitor/2` is wired. **Not a blocker.**

#### 4. `erlang:system_info(schedulers_online)`

**Where called:** `dialyzer_utils:parallelism/0` (OTP source:
`dialyzer_utils.erl:1242`) -- used to size the coordinator's work pool.

**DREAM status:** `schedulers_online` is handled in
`crates/dreamvm-interp/src/dispatch/runtime_system_info.rs:51`. **Not a
blocker.**

#### 5. `erlang:unique_integer([positive])`

**Where called:** `dialyzer_utils.erl:1172` -- generates unique labels for
Core Erlang trees.

**DREAM status:** `erlang:unique_integer/0` is wired
(`crates/dreamvm-bif-erlang/src/stdlib.rs:1983`). The 1-arg form
`unique_integer/1` (with `[positive]` option) needs checking.

**Assessment:** `unique_integer/1` is likely present (it is in the OTP
erlang module as a BIF). Needs verification. Low risk -- if missing, trivial
to add alongside the 0-arity form.

---

### Tier 2 -- Functional blockers (dialyzer starts but analysis fails)

#### 6. `compile:file/2` and `compile:noenv_file/2`

**Where called:** `dialyzer_analysis_callgraph:compile_src/6` -- source
analysis path only. Not needed for BEAM-file analysis (`--src` not required).

**DREAM status:** `compile` is an OTP module that runs the Erlang compiler.
It is pure Erlang but calls many internal BIFs. **For BEAM-only analysis
(the default and recommended mode), this is not a blocker.**

#### 7. `beam_lib:all_chunks/1`

**Where called:** `dialyzer_utils.erl` (indirectly via `beam_lib:chunks`
retry logic and PLT rebuild paths).

**DREAM status:** `beam_lib:all_chunks/1` is pure Erlang in `beam_lib.beam`.
Same assessment as `beam_lib:chunks/2` -- likely functional.

#### 8. `file:consult/1`

**Where called:** `dialyzer_options.erl` -- reads the `~/.dialyzer_plt`
config file.

**DREAM status:** `file:consult/1` reads an Erlang-term file and parses it.
It calls `io:request/1` on a `file` device -- this requires the group_leader
I/O server protocol to be operational for file-backed I/O.

**First hard gap:** DREAM's `file:consult/1` was not confirmed in
`stdlib-coverage-sweep.md` (the `file` section at line 221 does not list
`consult`). This is a gap. **The dialyzer config file would not be readable.**
Workaround: skip config file reading (dialyzer degrades gracefully --
config is optional).

#### 9. `filename:basedir/3`

**Where called:** `dialyzer_cl.erl` -- default PLT location via
`filename:basedir(user_cache, "erlang", #{os => os:type()})`.

**DREAM status:** `filename` is AUTO-LOAD (pure Erlang). `filename:basedir/3`
calls `os:type/0`. In DREAM, `os:type/0` is listed as a gap in
`stdlib-coverage-sweep.md` (line 362: `type/0` missing from `os`).

**Gap:** `os:type/0` is missing. `dialyzer_cl:get_default_output_plt/0` will
fail when computing the default PLT path. **Workaround: pass `--output_plt`
explicitly**, or add `os:type/0` (trivial -- a one-line static return).

#### 10. `file:read_file_info/1` and `#file_info{}` record

**Where called:** `dialyzer_cl.erl:43` includes `kernel/include/file.hrl`
for `#file_info{}`. `check_if_writable/1` calls `file:read_file_info/1`.

**DREAM status:** `file:read_file_info/1` is covered (the file module has
core read/write/open/close plus `read_file_info`). Record pattern matching on
`#file_info{}` works via the BEAM's standard attribute encoding. **Not a
structural blocker**, but exercise the PLT writability check path carefully.

#### 11. `filelib:fold_files/5`, `filelib:is_regular/1`, `filelib:is_dir/1`

**Where called:** `dialyzer_cl:add_files/3` -- expands directories to `.beam`
file lists.

**DREAM status:** `filelib` is AUTO-LOAD. All three functions are pure Erlang
wrapping `file:` primitives. **Not a blocker as long as `file:list_dir/1`
works.** `file:list_dir/1` is in scope per the file crate.

#### 12. `code:add_patha/1`, `code:add_pathz/1`, `code:lib_dir/0`

**Where called:** `dialyzer_cl_parse.erl` -- `-pa`/`-pz` path flags and
PLT search.

**DREAM status:** `code:add_path/z/a` and `code:lib_dir` are wired in
`dispatch_code_bif` per `stdlib-coverage-sweep.md:195`. **Not a blocker.**

#### 13. `digraph` and `digraph_utils`

**Where called:** `dialyzer_callgraph.erl` -- the call graph is a digraph
with ETS-backed data. `digraph:new/0`, `add_vertex`, `add_edge`, `vertices`,
`in_neighbours`, `del_vertices`, `delete`, `get_cycle`, `no_edges`, `edges`,
`out_neighbours`, `edge`, `vertex`, `in_edges`. `digraph_utils:strong_components`,
`topsort`, `reaching`, `subgraph`.

**DREAM status:** `digraph` and `digraph_utils` are **not listed** in
`stdlib-coverage-sweep.md`. They are pure Erlang modules in stdlib that
use ETS internally (`digraph` creates named ETS tables of type `set` and
`bag`).

**Gap analysis:** `digraph` uses `ets:new/2` with `[set, public, named_table]`
options and `bag` type. DREAM's ETS supports `set`, `ordered_set`, `bag`,
`duplicate_bag`, and the `named_table` option (confirmed by ETS registry in
`ets_bif_table.rs`). `digraph` should auto-load and function.

**Assessment: not a structural blocker**, but digraph is a critical path
component. A targeted test (e.g., `digraph:new/0 -> add_vertex -> vertices`)
should be run before relying on it.

#### 14. `sofs` (sets-of-sets)

**Where called:** `dialyzer_callgraph.erl` and `dialyzer_succ_typings.erl` --
`sofs:set`, `sofs:restriction`, `sofs:from_external`, `sofs:to_external`,
`sofs:relation`, `sofs:converse`, `sofs:family_union`, etc.

**DREAM status:** `sofs` is classified AUTO-LOAD in
`stdlib-coverage-sweep.md:117` (83 exports, pure stdlib). **Not a blocker.**

#### 15. `erlang:fun_info/2`

**Where called:** `dialyzer_dep.erl:389` -- `is_literal_op(erlang, fun_info, 1) -> true`.
Also used in `dialyzer_dataflow` for fun-type analysis.

**DREAM status:** `erlang:fun_info/2` is wired
(`crates/dreamvm-bif-erlang/src/stdlib.rs:2086`). `erlang:fun_info/1`
(MFA form) is also wired. **Not a blocker.**

#### 16. `erlang:memory/1` (with `total` key)

**Where called:** `dialyzer_timing.erl:80,101` -- `erlang:memory(total)` for
statistics reporting.

**DREAM status:** `erlang:memory/0` and `memory/1` are dispatched through
`runtime_memory.rs` (`dispatch_memory_0` and `dispatch_memory_1`). The `total`
category is handled. **Not a blocker.**

#### 17. `erlang:monotonic_time/0` and `erlang:convert_time_unit/3`

**Where called:** `dialyzer_timing.erl:45,112,119,133,137` -- timing
instrumentation.

**DREAM status:** `erlang:monotonic_time/0` is wired in
`crates/dreamvm-bif-erlang/src/time_calendar.rs` (confirmed by the timing
BIF section in stdlib.rs commentary). `convert_time_unit/3` is also wired.
**Not a blocker.**

---

### Tier 3 -- PLT file I/O (classic PLT mode)

#### 18. `file:write_file/2` and `file:read_file/1` for PLT binary

**Where called:** `dialyzer_cplt:to_file/4` and `from_file/1` -- PLT is
serialized via `erlang:term_to_binary/1` and written/read as a raw binary file.

**DREAM status:** `file:write_file/2` and `file:read_file/1` are covered.
`erlang:term_to_binary/1` is wired
(`crates/dreamvm-bif-erlang/src/term_to_binary.rs`). **Not a blocker for
classic PLT.**

#### 19. `erlang:term_to_binary/2` with `[{compressed, 9}]`

**Where called:** `dialyzer_iplt.erl:280-287` -- incremental PLT uses
compressed binary serialization.

**DREAM status:** `term_to_binary/2` (2-arg form with options) -- needs
verification. The `compressed` option delegates to zlib deflate. DREAM has
`zlib:compress/1` wired but the `term_to_binary` options path may not handle
`compressed`. **Potential gap for incremental PLT mode.** Classic PLT mode
is unaffected.

---

### Tier 4 -- Performance and resource considerations

#### 20. PLT memory footprint

Building a PLT for `erts + kernel + stdlib` requires loading ~400 modules,
building a type lattice for every function, and holding it in ETS. On C BEAM
this takes ~500 MB and 10-20 minutes. On DREAM the main risks are:

- **ETS table count:** dialyzer_callgraph creates 7 ETS tables per
  `callgraph:new/0` call (per `dialyzer_callgraph.erl:121-131`). For a full
  PLT build with parallel workers, this multiplies. DREAM's default ETS limit
  is 2053 (reported by `system_info(ets_limit)`). With 20 parallel workers
  each creating a callgraph, that is 140 tables -- well within the limit.

- **Process count:** `dialyzer_coordinator` spawns one regulator + N workers
  where N = `schedulers_online * 20` (max). DREAM's `process_limit` is 262,144.
  No concern.

- **ETS table sizes:** `erl_types` internals store type lattice elements in
  ETS. These are plain tuples. No structural gap -- DREAM ETS handles arbitrary
  tuple terms.

- **`digraph` ETS naming:** `digraph:new/0` creates ETS tables with name-atoms
  derived from a counter. This relies on `ets:new(Name, [named_table, ...])`.
  DREAM's ETS supports `named_table`. Verify that repeated `digraph:new` calls
  generate distinct atom names and do not collide with existing named tables.

---

## Summary: per-module assessment

| Module | Status | First blocker |
|--------|--------|--------------|
| `beam_lib` | Works (auto-load + file: ops covered) | None identified |
| `digraph` | Works (auto-load + ETS set/bag + named_table) | None; needs smoke test |
| `digraph_utils` | Works (pure Erlang on digraph) | Same as digraph |
| `sofs` | Works (AUTO-LOAD) | None |
| `ets` (core ops) | Works (delete, first, foldl, give_away, insert, lookup, lookup_element/3,4, match, member, new, next, select, select_delete, take all wired) | None |
| `file` (read/write/open) | Works | `file:consult/1` gap (config file reading) |
| `filelib` | Works (AUTO-LOAD) | None |
| `filename` | Works (AUTO-LOAD) | None |
| `os:type/0` | **MISSING** | Used in `filename:basedir/3` for default PLT path |
| `code` (path ops) | Works | None |
| `erlang:system_info(schedulers_online)` | Works | None |
| `erlang:unique_integer/1` | Likely works; needs verification | None identified |
| `erlang:fun_info/2` | Works | None |
| `erlang:spawn_monitor/1` | Works | None |
| `erlang:memory(total)` | Works | None |
| `erlang:monotonic_time/0` | Works | None |
| `erlang:convert_time_unit/3` | Works | None |
| `erlang:term_to_binary/1` | Works | None |
| `erlang:term_to_binary/2` (compressed) | Uncertain | Incremental PLT only |
| `queue` (coordinator regulator) | Works (AUTO-LOAD) | None |
| `dict` (mod_deps) | Works (AUTO-LOAD) | None |
| `sets` | Works (AUTO-LOAD) | None |
| `string:lexemes/2`, `string:split/2` | Works (AUTO-LOAD) | None |
| `re:run/2,3` | Works | None |
| `io:format` | Works (intercept) | `io:put_chars/1` to stdout needed |
| `erl_scan`, `erl_parse`, `erl_pp` | Works (AUTO-LOAD) | None; large pure-Erlang modules |

---

## Cliff summary: actual blockers

### Blocker 1 (EASY): `os:type/0` missing

**Impact:** `filename:basedir/3` fails when computing default PLT path.
`dialyzer_cl:get_default_output_plt/0` will raise.

**Workaround:** Pass `--output_plt /tmp/dream.plt` explicitly on the
command line. This fully bypasses the failing path.

**Fix effort:** Trivial. `os:type/0` returns a static `{unix, linux}` tuple
(platform determined at compile time). One `#[bif]` entry in
`dreamvm-bif-erlang/src/stdlib.rs` (same file as `os:system_time`).
Reference: `stdlib-coverage-sweep.md` BL-STDLIB-07.

### Blocker 2 (LOW): `file:consult/1` for dialyzer config

**Impact:** `dialyzer_options:build/1` tries to read `~/.config/erlang/dialyzer.config`.
If `file:consult/1` raises, dialyzer aborts.

**Workaround:** The config file typically does not exist; dialyzer handles
`{error, enoent}` gracefully. If the file does not exist, no crash.

**Fix effort:** `file:consult/1` is pure Erlang in `file.beam` but uses the
group_leader I/O server for parsing. Low priority unless the config file path
matters.

### Blocker 3 (MEDIUM): `erlang:unique_integer/1` (1-arg form)

**Impact:** `dialyzer_utils.erl:1172` calls
`erlang:unique_integer([positive])`. If only the 0-arity form is wired, this
raises `undef`.

**Fix effort:** Add the 1-arg form alongside `unique_integer/0` in
`crates/dreamvm-bif-erlang/src/stdlib.rs`. The `[positive]` option means
return a non-negative integer. One extra match arm. Estimate: 30 minutes.

### Blocker 4 (MEDIUM): `digraph` ETS naming collision risk

**Impact:** `dialyzer_callgraph:new/0` creates 7 named ETS tables per call.
If the naming scheme (based on a counter) collides with existing tables, ETS
will raise `badarg`. This is a correctness risk, not a structural gap.

**Fix effort:** Smoke test `digraph:new/0` in isolation on DREAM. If it
works, the risk dissolves.

### Non-blocker: `erlang:term_to_binary/2` with `[{compressed,9}]`

Only affects incremental PLT mode (`--incremental`). Classic PLT mode
(`--build_plt`) uses `term_to_binary/1` (no compression). Start with classic
mode.

---

## PLT building strategy for DREAM

When dialyzer scoping is ready to run on DREAM, the recommended approach:

1. Use `--build_plt` (classic mode) not `--incremental`.
2. Pass `--output_plt /tmp/dream.plt` explicitly (avoids `os:type/0` gap).
3. Start with a minimal PLT: `dialyzer --build_plt --apps erts kernel stdlib
   --output_plt /tmp/dream.plt`.
4. Fix `os:type/0` and `erlang:unique_integer/1` first -- both are trivial.
5. Expect the first real failure to surface in `digraph` or `beam_lib:chunks`
   path. Both are auto-load; any failure will be a BEAM opcode gap or an
   ETS option gap, not a missing native BIF.

---

## Backlog cross-references

| Finding | Related backlog entry |
|---------|-----------------------|
| `os:type/0` missing | `BL-STDLIB-07` (`os:cmd/1,2`, `os:type/0`, `os:getpid/0`) |
| `erlang:unique_integer/1` | Not yet in backlog; add alongside BL-STDLIB-03 |
| `digraph` smoke test | No backlog entry; low-effort pre-condition check |
| `erlang:term_to_binary/2` options | Not yet in backlog; incremental PLT only |
| `file:consult/1` | Partial overlap with file gap; not yet a named entry |

The dialyzer scoping pass itself (identifying which DREAM gaps must be fixed
before dialyzer can complete a real analysis) is documented in
`backlog.md:486` and `backlog.md:1119`. This document is the empirical
groundwork for that pass.

---

## Conclusion

Dialyzer is closer to runnable on DREAM than the backlog framing suggests.
The internal dialyzer modules (all pure Erlang) will auto-load without issue.
The external dependencies are almost entirely covered: ETS, digraph, sofs,
beam_lib, file I/O, erlang timing BIFs, and process primitives are all either
wired or auto-load.

The actual cliff is shallow:

1. `os:type/0` -- 30-minute fix; or pass `--output_plt` as a workaround.
2. `erlang:unique_integer/1` -- 30-minute fix.
3. `digraph` named-table smoke test -- 1-hour verification.

After those three, the first real unknown is whether the `debug_info` backend
call chain (from `beam_lib:chunks` through the Core Erlang compiler backend)
exercises any missing opcodes or BIFs. That surfaces only by running it.
