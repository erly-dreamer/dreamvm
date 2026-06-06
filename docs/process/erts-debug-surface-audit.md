# erts_debug BIF Surface Audit

Date: 2026-06-06

## Scope

`erts_debug` exports 20 BIFs (listed in
`erts/emulator/beam/bif.tab`) plus 6 Erlang-implemented helpers
(`size/1`, `df/1`, `df/2`, `df/3`, `dis_to_file/2`, `ic/1`) and
3 Erlang utility functions that wrap BIFs (`alloc_blocks_size/1`,
`lc_graph/0`, `lc_graph_to_dot/2`, `lc_graph_merge/0..2`).

OTP source files consulted:
- `lib/kernel/src/erts_debug.erl` -- export list, Erlang helpers
- `erts/emulator/beam/beam_debug.c` -- most BIF bodies
- `erts/emulator/beam/erl_debug.c` -- flat_size, size_shared, copy_shared
- `erts/emulator/beam/erl_bif_info.c` -- get_internal_state, set_internal_state
- `erts/emulator/beam/erl_map.c` -- map_info
- `erts/emulator/beam/external.c` -- dist_ext_to_term
- `erts/emulator/beam/bif.tab` -- canonical BIF enumeration

## Decision table

| Export | Arity | OTP BIF? | DREAM status | Decision | Rationale |
|--------|-------|----------|--------------|----------|-----------|
| `flat_size` | 1 | yes | REAL | real impl | Primary consumer: compiler, parsetools measure term size. Previously shipped. |
| `size` | 1 | yes | REAL | real impl | Erlang impl in erts_debug.erl; BIF body is the sizing entry point. Previously shipped. |
| `same` | 2 | yes | REAL | real impl | Used by `erts_debug:size/1`'s Erlang body to detect already-counted subterms. Structural equality is the correct DREAM substitute for pointer equality. |
| `size_shared` | 1 | yes | REAL | real impl | Pair of flat_size; DREAM has no structural sharing, so identical result. |
| `copy_shared` | 2 | yes | REAL | honest stub | Returns term unchanged. DREAM clones on move; no-op copy is semantically correct. CopyLiterals flag accepted and ignored. |
| `get_internal_state` | 1 | yes | REAL | partial impl | `available_internal_state` -> `true`; `reds_left` -> 0; `memory` -> `[]`. All other keys -> `error:undef`. Most callers use try/catch; the gate atom is the critical case. |
| `set_internal_state` | 2 | yes | REAL | partial impl | `available_internal_state` -> accepted, returns `false` (previous value). All other keys -> `error:undef`. OTP test suites set `available_internal_state` before probing other keys; DREAM treats it as always available. |
| `instructions` | 0 | yes | REAL | honest stub | Returns `[]`. DREAM uses its own IR; the C BEAM instruction table does not apply. Tools that iterate the list tolerate empty. |
| `interpreter_size` | 0 | yes | REAL | honest stub | Returns `0`. C-BEAM-specific metric (emulator loop code size). No DREAM analogue; display tools show 0. |
| `map_info` | 1 | yes | REAL | partial impl | For `Repr::HamtMap`: returns `[{size, N}]`. For flatmaps: raises `badarg` (matching OTP). For non-maps: raises `badarg`. OTP only supports hashmap; flatmap raises badarg in OTP too. |
| `disassemble` | 1 | yes | undef | honest undef | DREAM IR is not the C BEAM instruction set. The Erlang `df/*` wrappers in erts_debug.erl call this and handle `undef`. |
| `breakpoint` | 2 | yes | undef | honest undef | C-level debugger breakpoint hook. No DREAM equivalent. OTP debugger (int.erl) calls with try/catch. |
| `dist_ext_to_term` | 2 | yes | undef | honest undef | Distribution-wire-format term decode requiring atom-translation-table machinery not yet exposed in dreamvm-etf. Used by crashdump_viewer, which wraps the call in try/catch and shows `<invalid-distribution-message>` on failure. |
| `dirty_cpu` | 2 | yes | undef | honest undef | Test hook for dirty CPU schedulers. No DREAM analogue. |
| `dirty_io` | 2 | yes | undef | honest undef | Test hook for dirty I/O schedulers. No DREAM analogue. |
| `dirty` | 3 | yes | undef | honest undef | Generic dirty scheduler test hook. No DREAM analogue. |
| `lcnt_control` | 1 | yes | undef | honest undef | Lock-counting profiler. DREAM uses Rust std/tokio concurrency primitives; no per-lock counters. The `tools:lcnt` module uses try/catch around lcnt BIF calls. |
| `lcnt_control` | 2 | yes | undef | honest undef | See `lcnt_control/1`. |
| `lcnt_collect` | 0 | yes | undef | honest undef | See `lcnt_control/1`. |
| `lcnt_clear` | 0 | yes | undef | honest undef | See `lcnt_control/1`. |
| `unaligned_bitstring` | 2 | yes | undef | honest undef | Test utility creating bitstrings with non-zero bit offsets. No runtime consumer; only used in binary matching test suites. |
| `size` | 1 | no (Erlang) | via BIF | implemented via flat_size+same BIFs | The Erlang impl calls `flat_size/1` and `same/2`; both now real. |
| `df` | 1 | no (Erlang) | via BIF | depends on disassemble | Raises undef when disassemble raises undef; graceful degradation. |
| `df` | 2 | no (Erlang) | via BIF | depends on disassemble | See `df/1`. |
| `df` | 3 | no (Erlang) | via BIF | depends on disassemble | See `df/1`. |
| `dis_to_file` | 2 | no (Erlang) | via BIF | depends on disassemble | See `df/1`. |
| `ic` | 1 | no (Erlang) | via erlang BIFs | depends on system_info | Instruction counter; uses `erlang:system_info(instruction_counts)`. |
| `alloc_blocks_size` | 1 | no (Erlang) | via erlang BIFs | depends on system_info | Uses `erlang:system_info({allocator_sizes, ...})`. |
| `lc_graph` | 0 | no (Erlang) | via get/set | calls set_internal_state + get_internal_state | set_internal_state raises undef for `lc_graph` key; lc_graph/0 will fail. Acceptable: only used in lock-checking debug builds. |
| `lc_graph_to_dot` | 2 | no (Erlang) | n/a | file utility | Pure Erlang, no BIF deps beyond file:open/close. Works if file I/O works. |
| `lc_graph_merge` | 0..2 | no (Erlang) | n/a | file utility | Pure Erlang, no BIF deps beyond file:consult/open. Works if file I/O works. |

## Coverage delta

- Before this session: 2/20 BIF exports handled (`flat_size/1`, `size/1` as a BIF entry point).
- After this session: 10/20 BIF exports with substantive implementations; 10/20 honest `error:undef` stubs.
- Net: all 20 BIFs are now registered in the BIF table (none silently undef at the dispatch level).

## Key production callers

| Caller | BIF used | Handled? |
|--------|----------|---------|
| `compiler:compile.erl` | `flat_size/1` | yes, real |
| `parsetools:yecc.erl` | `flat_size/1` | yes, real |
| `erts_debug:size/1` (Erlang body) | `flat_size/1`, `same/2` | yes, both real |
| `observer:crashdump_viewer.erl` | `dist_ext_to_term/2` | undef; viewer catches error |
| `tools:lcnt.erl` | `lcnt_control/1,2`, `lcnt_collect/0`, `lcnt_clear/0` | undef; lcnt module guards |
| `debugger:int.erl` | `breakpoint/2` | undef; int.erl uses try/catch |

## Decisions not taken

- `dist_ext_to_term/2`: A real implementation would require wiring the
  atom-translation-table from the dist_ext binary header through the ETF
  decode path. The crashdump_viewer is the only production caller and it
  catches errors. Left as honest undef; note in backlog for v0.6 if
  observer/crashdump functionality becomes a requirement.

- `instructions/0` returning the actual DREAM IR instruction list: DREAM's
  IR names do not map to C BEAM instruction names that observer/tooling
  expects. An empty list is safer than a confusing mismatch.

- `get_internal_state` / `set_internal_state` for non-`available_internal_state`
  keys: these probe/set deeply internal C BEAM state (reduction counters,
  process table internals, scheduler bindings). No DREAM analogue exists for
  most of them. Callers are test suites that guard with try/catch.
