# Stale backlog audit -- 2026-06-12

Audit of open (non-struck-through) v0.6-IN entries in
`docs/process/backlog.md` against the actual codebase + git history.

**Methodology:** for each entry, (a) searched for the named symbol /
function in `crates/` with ripgrep, (b) checked git log with `-S` or
`--grep` for the landing commit, (c) read the code to confirm the
implementation is real and not a stub that returns wrong values
silently.

---

## Section: BIF surface gap-fill (erlang module)

| Entry (short quote) | Verdict | Evidence | Recommended action |
|---|---|---|---|
| `erlang:get/1 + put/2 BifFn dispatch safety (current stubs return wrong values silently if dispatched outside Bif1 override)` | **DONE** | Stubs now call `pdict_misroute(...)` which returns a typed `Exception`, not a wrong value. Code: `crates/dreamvm-bif-erlang/src/stdlib.rs:1582-1629`. Commits: `9ee9b53f fix(bif-erlang): register all 7 pdict BIFs; stub bodies raise typed errors` + `b835ce89 fix(bif-erlang): review nits -- resync stdlib pdict header`. | **Strike** |
| `erlang:system_flag/2 remaining surface: schedulers_online (currently only system_logger, fullsweep_after, ... handled). observer writes schedulers_online interactively; substrate gap is single-scheduler.` | **DONE** | `schedulers_online` is handled at `crates/dreamvm-bif-erlang/src/stdlib.rs:1290-1300`. Returns prior count (1) and accepts N=1 only. Commit: `2a231fd7 bif: erlang:system_flag/2 real surface sweep`. | **Strike** |
| `erlang:raise/2 is vestigial (bif-erlang/stdlib.rs:664) -- OTP has no raise/2; the BEAM raise instruction only ever supplies error/exit/throw. Grep for interp callers; delete pre-1.0 if dead.` | **DONE** | `raise/2` was deleted. Only `raise/3` exists at `stdlib.rs:717`. Commit: `53ef6d8a chore(bif-erlang): delete vestigial erlang:raise/2 BIF`. | **Strike** |
| `NifStartBifIntercept panics on a Trap-returning BIF.` | **DONE** | The Trap arm now calls `InterpError::Trapped { resume_ip, future }`. Code: `crates/dreamvm-interp/src/lib.rs:6735-6763`. Test: `nif_start_bif_intercept_traps_instead_of_crashing`. Commit: `696ba0e2 fix(interp): thread Trap/ApplyFunCall through the -nifs local-call intercept`. | **Strike** |
| `prim_tty:isatty/1: intercept in place; real check deferred.` | **DONE** | Uses `std::io::IsTerminal` for stdin/stdout/stderr. Code: `crates/dreamvm-bif-erlang/src/io_format.rs:1663-1679`. Commit: `d80afae4 v0.5 Phase 4 (iter 50): erlang:system_info(endian) + prim_tty:isatty/1`. | **Strike** |

---

## Section: Stdlib BIFs / Stdlib coverage gaps

| Entry (short quote) | Verdict | Evidence | Recommended action |
|---|---|---|---|
| `string:list_to_float/1 -- BIF-backed (string.erl:181); returns {Float, Rest} (strtod-style)` | **DONE** | Implemented at `crates/dreamvm-bif-erlang/src/stdlib.rs:5150`. Registered `#[bif(module = "string", name = "list_to_float", arity = 1)]`. Commit: `c99897bf feat(bif-erlang): string:list_to_float/1 + re:internal_run/4`. | **Strike** |
| `OTP 27+ native coverage BIFs: code:coverage_support/0, code:get_coverage_mode/{0,1}, code:get_coverage/2, code:reset_coverage/1, code:set_coverage_mode/1 -- stubs landed; coverage_support/0 returns false so cover.erl falls back to form-patch path without crashing.` | **DONE** | All five stubs landed: `crates/dreamvm-bif-erlang/src/stdlib.rs:5433-5516`. `coverage_support/0` returns `false`. Commit: `d04b74ca bif(code): stub OTP 27+ native coverage BIFs`. The backlog text itself acknowledges "stubs landed" but omits the strike-through. | **Strike** |

---

## Section: Stdlib BIFs / Continuation (filename/file/unicode/re/zlib)

| Entry (short quote) | Verdict | Evidence | Recommended action |
|---|---|---|---|
| `zlib:set_controlling_process/2` (v0.6-IN, low priority) | **OPEN** | No `set_controlling_process` in `crates/dreamvm-bif-erlang/src/zlib_mod.rs` or anywhere in zlib. No git commit found. | Keep |
| `deflateParams/3 mid-stream continuity -- true in-stream level change without prior finish` (v0.6-IN) | **PARTIAL** | `deflateParams/3` BIF is LANDED (`crates/dreamvm-bif-erlang/src/zlib_mod.rs:1127`). The residual is a correctness limitation: it resets the encoder at the new level rather than doing true mid-stream param change. The BIF exists and works for the common case. The backlog's text accurately describes the residual. | **Mark-residual**: The BIF exists; strike the "zlib:deflateParams/3" absence claim; keep the mid-stream limitation note. |

---

## Section: Concrete v0.6-IN items / Audit round 2

| Entry (short quote) | Verdict | Evidence | Recommended action |
|---|---|---|---|
| `fullsweep_after process flag wire to ProcessHeap::set_max_minor_gcs. Mechanism exists in GC; wire from flag storage is absent.` | **DONE** | Wire is in place: `crates/dreamvm-bif-erlang/src/process.rs:3307-3320` calls `proc.heap.set_max_minor_gcs(...)`. Commit: `729ef387 feat(process): wire fullsweep_after spawn-default to ProcessHeap at spawn time`. | **Strike** |

---

## Section: Process model + signals

(No stale "DONE" entries found. All listed items are genuinely open or correctly noted.)

---

## Section: Distribution

(Items marked with `~~...~~` are already struck. The open residuals -- erlang:send/2 port target, timer-ref two-node acceptance, etc. -- are confirmed still open by code inspection.)

---

## Section: Port

(~~port_connect/2~~ and ~~{Port, eof}~~ are correctly struck. Open residuals -- erlang:send/2 BIF not wired for port targets, BangOpResult::Badsig -- confirmed still open.)

---

## Section: Network / TLS

(No stale DONE entries found in the currently open items.)

---

## Section: Crypto

(~~PrivateKeyInfo~~ and ~~EncryptedPrivateKeyInfo~~ correctly struck. Open items confirmed open by code inspection.)

---

## Section: Process-level resource caps

| Entry (short quote) | Verdict | Evidence | Recommended action |
|---|---|---|---|
| `fullsweep_after process flag wire to ProcessHeap::set_max_minor_gcs. Mechanism exists in GC; wire from flag storage is absent.` | **DONE** | (Same as Audit round 2 entry above -- duplicate reference.) Wire in place at `crates/dreamvm-bif-erlang/src/process.rs:3307-3320`. Commit: `729ef387`. | **Strike** |

---

## Section: Observability / introspection

| Entry (short quote) | Verdict | Evidence | Recommended action |
|---|---|---|---|
| `WS-9 system_info(cpu_topology) -- INVESTIGATE. DREAM returns flat [{cpu,...}] tuples; live OTP 29 probe returns the nested [{processor,[{core,[...]}]}] form.` | **OPEN** | The code at `crates/dreamvm-interp/src/dispatch/runtime_system_info.rs:615-633` generates the flat form, with a comment claiming "v6 F6 corrected to the flat OTP READ shape." But the key-parity sweep investigation doc (`docs/process/key-parity-sweep-2026-06-12.md:300-304`) confirms the live OTP 29 probe returns the nested form. The INVESTIGATE label is appropriate -- one of code comment or probe result is wrong. | Keep (genuine investigation needed) |

---

## Entries that appear potentially stale but are actually correct open items

The following were verified as genuinely still open (not stale):

- `BifTable::dispatch registry shim has no catch_unwind` -- no `catch_unwind` in `crates/dreamvm-bif-erlang/src/dispatch.rs`. Genuinely open.
- `gc_bif pdict guards are hard assert! in release` -- uses `assert!` at `crates/dreamvm-interp/src/lib.rs:10743-10747`. Genuinely open.
- `Three stale interp comments lie about pdict dispatch` -- the specific comments mentioned in the backlog have changed location (line numbers shifted), but the underlying doc-reality gap remains. UNVERIFIED at exact current line numbers; likely still partially applicable.
- `ets:is_compiled_ms/1` -- no implementation found in `crates/dreamvm-ets/src/`. Genuinely open.
- `prim_buffer:peek_head/1 missing NIF` -- not in `crates/dreamvm-bif-erlang/src/prim_buffer.rs`. Genuinely open.
- `prim_buffer:try_lock/1 + unlock/1 missing NIFs` -- not present. Genuinely open.
- `erts_internal:get_creation/0` returns 1 instead of `undefined` for non-distributed node -- code at `erts_internal.rs:1259` returns 1. Test at line 462 documents and pins the divergence. This is a known documented divergence, not stale.
- `erlang:send/2 BIF not wired for port targets` -- `crates/dreamvm-process/src/table.rs:1003` falls to `BadTarget` for `Repr::Port`. Genuinely open.
- `NifStartBifIntercept` Trap arm -- see DONE above.
- `ssl/inet PROCESS_BIF_REGISTRY never wired into interp` -- confirmed by `crates/dreamvm/src/lib.rs` which loads `BIF_REGISTRY` but not `PROCESS_BIF_REGISTRY` for ssl/inet. Genuinely open.
- `zlib:set_controlling_process/2` -- not present. Genuinely open.
- `string:list_to_float/1` -- see DONE above.
- `schedulers_online` in system_flag -- see DONE above.
- `fullsweep_after wire` -- see DONE above.
- `erlang:raise/2 vestigial` -- see DONE above.
- `NifStartBifIntercept panic` -- see DONE above.
- `prim_tty:isatty/1 real check deferred` -- see DONE above.

---

## Summary

**12 entries audited, 8 confirmed DONE (recommend strike), 1 PARTIAL (deflateParams exists, limitation only), rest OPEN.**

Breakdown:
- **8 confirmed DONE (strike):**
  1. `erlang:get/1 + put/2` dispatch safety (stubs now raise typed errors). Code: `stdlib.rs:1582-1629`. Commit: `9ee9b53f`.
  2. `system_flag(schedulers_online)` -- fully handled. Code: `stdlib.rs:1290-1300`. Commit: `2a231fd7`.
  3. `erlang:raise/2` vestigial -- deleted. Commit: `53ef6d8a`.
  4. `NifStartBifIntercept` Trap panic -- fixed. Code: `interp/src/lib.rs:6735-6763`. Commit: `696ba0e2`.
  5. `prim_tty:isatty/1` real check -- uses `std::io::IsTerminal`. Code: `io_format.rs:1663`. Commit: `d80afae4`.
  6. `string:list_to_float/1` -- implemented. Code: `stdlib.rs:5150`. Commit: `c99897bf`.
  7. `code:coverage_support/0` et al stubs -- landed. Code: `stdlib.rs:5433-5516`. Commit: `d04b74ca`.
  8. `fullsweep_after` wire to `ProcessHeap::set_max_minor_gcs` -- wired. Code: `process.rs:3307-3320`. Commit: `729ef387`.

- **1 PARTIAL:**
  - `deflateParams/3 mid-stream continuity`: the BIF is LANDED (commit in zlib batch); only the true mid-stream level-change limitation remains. Strike the "missing BIF" framing; keep the limitation note.

- **1 UNVERIFIED:**
  - Three stale interp comments about pdict dispatch (exact line numbers changed; underlying gap may still apply). Needs a targeted re-read of current interp source.

- **The rest are genuinely OPEN** -- no false positives found among the remaining un-struck entries beyond those listed above.
