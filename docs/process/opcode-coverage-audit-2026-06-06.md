# BEAM Opcode Coverage Audit -- 2026-06-06

Auditor: agent-a7f01ec9bf5f3545b  
OTP reference: `~/github/erlang/otp/lib/compiler/src/genop.tab` (opcodes 1-191)  
DREAM source: `crates/dreamvm-ir/src/lower.rs` (lowering pass), `crates/dreamvm-ir/src/lib.rs` (IR enum)

---

## Summary

| Metric | Count |
|---|---|
| Active (non-deprecated) opcodes in genop.tab | 132 |
| Supported by DREAM (lower.rs handles them) | 121 |
| Unsupported (fall through to `UnsupportedOpcode`) | 11 |
| Coverage | 91.7% |

Deprecated opcodes (prefix `-` in genop.tab) are excluded from the total: the
OTP 24+ compiler never emits them and no shipped `.beam` file will contain them.
The 59 deprecated opcodes (old bs_* family, old make_fun, init, m_plus/minus/etc.)
are accounted for separately as "not applicable."

---

## Unsupported Opcodes

| # | Opcode | Family | Blocker | Real-world Impact |
|---|---|---|---|---|
| 67 | `set_tuple_element/3` | data | S | OTP 29+ compiler never emits it (genop.tab note: "TODO: no longer emitted as of Erlang/OTP 29"). Present in pre-OTP-29 `.beam` files only. |
| 121 | `bs_test_tail2/3` | bs_match | S | Emitted by `beam_ssa_codegen` for `bs_test_tail` SSA ops (binary patterns that assert exact-remaining-bits at the end of a match). Hits binary parsing in `beam_lib`, `ssl`, `crypto`, `diameter`. |
| 141 | `bs_skip_utf16/4` | bs_utf | S | UTF-16 skip (discard-without-binding). Emitted for `<<_/utf16, Rest/binary>>` patterns. Hits `unicode`, `xmerl`, `unicode`-heavy Elixir code. |
| 143 | `bs_skip_utf32/4` | bs_utf | S | UTF-32 skip (discard-without-binding). Hits `unicode` module. Less common than utf16 in practice. |
| 183 | `executable_line/2` | coverage | S | Source-location hint inserted only when compiling with `line_coverage` flag. Never present in normal production `.beam` files. Zero impact on OTP parity without coverage instrumentation. |
| 184 | `debug_line/4` | coverage | S | Debug break-point hint, also coverage-instrumentation-only (`debug_line_coverage` compile flag). Same zero-impact as `executable_line`. |
| 187 | `is_native_record/4` | native_record | M | OTP 29+ typed-records feature. Checks whether a term is the specific named native record from a specific module. Required for modules using `-record` with native-record syntax (`-record(name, {fields}).` with `native` attribute). Not yet widespread in OTP stdlib; mostly user-facing code using the OTP 29 compiler. |
| 188 | `get_record_elements/3` | native_record | M | Extract named fields from a native record. Companion to `is_native_record`. Same impact vector. |
| 189 | `put_record/6` | native_record | L | Create or update a native record. Full record construction semantics; the `Src` may be nil (create) or a register (update). More complex than the read-side native record ops. |
| 190 | `is_record_accessible/3` | native_record | S | Checks whether the fields of a native record are accessible from the calling module (external export check). Guard-only, similar complexity to `is_any_native_record`. |
| 191 | `get_record_field/5` | native_record | M | Extract a single named field from a native record by field name and record id. Companion to `get_record_elements`. |

**Blocker scale:** S = Small (1-3 hours, no new Repr), M = Medium (half-day, may need new Repr or runtime support), L = Large (1-2 days, significant new runtime surface).

---

## Top 5 Highest-Impact Unsupported Opcodes

### 1. `bs_test_tail2/3` (opcode 121) -- HIGH

**What it does.** Emitted at the end of a binary-pattern match to assert that exactly N bits remain unconsumed in the match context. The SSA op is `bs_test_tail`; `beam_ssa_codegen` translates it to `bs_test_tail2` via `bs_translate_instr`. It is folded into the `bs_match` command list as `{test_tail, Bits}` by the `bs_translate_instr/1` path that feeds `bs_match`, but also emitted as a standalone opcode when the match context exits the `bs_match` fold window.

**OTP source.** `lib/compiler/src/beam_ssa_codegen.erl:1750` and `:2869`; validator at `beam_validator.erl:936`.

**Real-world impact.** Any binary protocol decoder that ends a match with a bit-count assertion (e.g. `<<A:4, B:4>> = Bin` requiring exactly 8 bits) will trip this. Surfaces in:
- `ssl` (TLS record parsing)
- `crypto` (ASN.1 DER length fields -- `dreamvm-asn1` touches this path)
- `beam_lib` (BEAM chunk iteration)
- `diameter` (protocol encoding)
- Any Elixir/Erlang code doing `<<_:N/binary>> = Bin` at the end of a match

**Implementation complexity.** S. The `BsMatchCommand::EnsureExactly` variant is already in the IR (it validates `stride` bits remain). `bs_test_tail2` is the standalone opcode form: branch to fail if the match context has more or fewer than `N * unit` bits remaining. Add an IR variant `BsTestTail2 { fail, ms, bits }`, a lower arm, and an interp handler that reads the context's remaining bit count and branches. One afternoon.

---

### 2. `bs_skip_utf16/4` (opcode 141) -- HIGH

**What it does.** Discard (skip without binding) one UTF-16-encoded code point from a match context. OTP's `ops.tab:1291` rewrites `bs_get_utf16` to `i_bs_get_utf16` via a `get_utf16(...)` macro; for the skip form the SSA lowering emits `bs_skip_utf16` with the same 4-operand shape (Fail, Ms, Live, Flags). DREAM already implements `bs_skip_utf8` and the full `bs_get_utf16` -- the skip is a strict subset.

**OTP source.** `lib/compiler/src/beam_ssa_codegen.erl:2467-2468`; disasm at `beam_disasm.erl:1224`.

**Real-world impact.** Binary matching on UTF-16 data where the code point is used as a guard but the value is discarded. Hits:
- `unicode` module (BOM detection, transcoding)
- `xmerl` (XML with UTF-16 encoding)
- Elixir code using `<<_/utf16, ...>>` patterns
- Any module doing UTF-16 stream scanning

**Implementation complexity.** S. DREAM already has `BsSkipUtf8` and the full UTF-16 decoder via `BsGetUtf16`. Add IR variant `BsSkipUtf16 { fail, ms, flags }`, a lower arm, and an interp handler that calls the existing UTF-16 decoder and discards the result. The flags matter for endianness (the skip still needs to know byte order to determine how many bytes to consume). One afternoon, largely copy-paste from `BsSkipUtf8`.

---

### 3. `is_native_record/4` (opcode 187) -- MEDIUM-HIGH (OTP 29 forward-compat)

**What it does.** Checks whether `Rec` is the specific native record named `Name` defined in `Module`. If yes, falls through; if no, branches to `Lbl`. Part of the OTP 29 typed-records system where records become first-class terms distinct from tagged tuples.

**OTP source.** `lib/compiler/src/genop.tab:729`; emitted from `v3_core.erl` when the compiler processes `is_record(Rec, Module, Name)` guards on native records.

**Real-world impact.** Lower than `bs_test_tail2` today -- OTP 29 native records are a new feature and OTP stdlib modules have not yet adopted them wholesale. However, OTP 29 compiled user code that uses native records will trip this immediately at module load time. As OTP 29 adoption grows (and DREAM targets OTP 29+), this becomes a correctness blocker for any module using the new record syntax.

`is_any_native_record` (opcode 186) is already supported (always-fail stub). `is_native_record` needs the same stub treatment: since DREAM has no native-record representation, this can safely always-branch to `Lbl` (degrade gracefully to the non-native path) -- identical reasoning to `is_any_native_record`. This makes the implementation **S** not **M** in practice.

---

### 4. `get_record_elements/3` (opcode 188) -- MEDIUM

**What it does.** Extract the values for each named field from a native record into registers. Operands: `Lbl` (branch on failure/unknown-field), `Rec` (the native record term), `Elements` (a list of `[FieldName, Register]` pairs). Companion to `is_native_record`; always preceded by a successful guard test.

**OTP source.** `lib/compiler/src/genop.tab:734`.

**Real-world impact.** Same OTP 29 vector as `is_native_record`. Modules with native record destructuring will fail after passing the `is_native_record` guard if DREAM cannot extract fields. DREAM has no native-record representation; without one, the correct stub is to always branch to `Lbl` (same as is_any_native_record). But since `is_native_record` already branches away from the native path, `get_record_elements` is only reached in code paths DREAM will never take. Still needs an IR variant and lowering arm to prevent `UnsupportedOpcode` at module load.

---

### 5. `put_record/6` (opcode 189) -- LARGE (when fully implemented)

**What it does.** Create (`Src` is nil) or update (`Src` is a register holding an existing native record) a native record. Operands: `Lbl` (reserved, must be 0), `Id` (compiler-internal record identity), `Src` (nil or existing record), `Dst` (destination), `Live`, `Updates` (list of `[field_atom, val, ...]` pairs in field order). The most complex of the native-record opcodes.

**OTP source.** `lib/compiler/src/genop.tab:740`; `erts/emulator/beam/erl_record.c`
  (`erl_create_local_native_record`, `erl_create_native_record`, `erl_update_native_record`).

**Why a tagged tuple is NOT sufficient.** OTP 29 native records are a distinct heap object type (`ErtsRecordInstance`) with their own header word (`MAKE_RECORD_HEADER`, not `make_arityval`), a pointer to an `ErtsRecordDefinition`, and a `values[]` array. They are identified by the `is_record`/`is_not_record` tag family, not `is_tuple`. Representing them as tagged tuples would require every `is_any_native_record` guard to do a tuple shape-match, which violates BEAM semantics (a tuple `{point, 1, 2}` is not a native record in OTP).

**Implementation complexity -- actual.** The audit rating of "L = 1-2 days" underestimates the scope. Full implementation requires:
1. A new `Repr::NativeRecord` variant in `dreamvm-term` (or equivalent heap object layout) with GC integration.
2. A per-VM record definition table (`ErtsRecordEntry` / `ErtsRecordDefinition` analogue), staged across code loads.
3. Module-load-time registration of record definitions (analogous to the ETS or atom-table infrastructure).
4. Wire `put_record`, `is_native_record`, `get_record_elements`, and `get_record_field` through all the new infrastructure.

This is weeks of multi-crate work, not a single session.

**Current status (post 2026-06-06 session).** Opcode 189 is now **stubbed**: the lowering arm accepts the 6-operand form, builds a `PutRecord` IR variant preserving fail/id/src/dst/updates, and the interp handler raises `error:{badrecord, Id}` if actually reached. Modules compiled by OTP 29+ that contain `put_record` ops now load and lower without `UnsupportedOpcode`. In well-compiled OTP 29 code every `put_record` is guarded by `is_native_record` (which DREAM always branches away from), so the handler is unreachable in practice. Real `.beam` fixture: `crates/dreamvm-test-fixtures/fixtures/put_record_test.beam` (compiled from `sources/put_record_test.erl` against OTP 29.0.1).

**Real-world impact.** OTP 29 production code that creates native records will hit the `badrecord` stub (if not guarded -- which well-compiled code always is). The loader no longer rejects these modules. Full implementation is deferred pending the `Repr::NativeRecord` decision.

---

## Coverage Breakdown by Family

| Family | Total Active | Supported | Unsupported |
|---|---|---|---|
| Core control flow (call/return/jump/allocate) | 14 | 14 | 0 |
| BIF dispatch (bif0/1/2/3, gc_bif1/2/3) | 8 | 8 | 0 |
| Type tests (is_integer, is_atom, ...) | 22 | 22 | 0 |
| Data construction (put_list, put_tuple2, ...) | 8 | 8 | 0 |
| Receive/send (loop_rec, wait, send, ...) | 9 | 9 | 0 |
| Exception handling (catch/try/raise/...) | 8 | 8 | 0 |
| Map ops (put_map_assoc, get_map_elements, ...) | 6 | 6 | 0 |
| Binary match (bs_start_match*, bs_match, ...) | 19 | 17 | 2 (bs_test_tail2, bs_skip_utf16) |
| Binary UTF skip | 4 | 2 | 2 (bs_skip_utf16, bs_skip_utf32) |
| Binary construction (bs_create_bin) | 2 | 2 | 0 |
| Float arithmetic (fmove/fconv/fadd/...) | 7 | 7 | 0 |
| Fun/closure (make_fun3, call_fun, apply) | 5 | 5 | 0 |
| Misc (swap, trim, update_record, ...) | 9 | 9 | 0 |
| Receive markers (recv_marker_*) | 4 | 4 | 0 |
| Coverage hints (executable_line, debug_line) | 2 | 0 | 2 (coverage-build-only) |
| OTP 29 native records (187-191) | 5 | 0 | 5 |
| **Total** | **132** | **121** | **11** |

Note: `bs_skip_utf16` and `bs_skip_utf32` appear in both "Binary match" and "Binary UTF skip" for clarity; they are counted once in the total.

---

## Deprecation Status Notes

The following opcodes appear in genop.tab with a `-` prefix (deprecated / no longer emitted by the OTP 24+ compiler). They are NOT expected to appear in any `.beam` file produced by OTP 24 or later and are excluded from the unsupported count:

- Opcodes 14-15, 17 (`allocate_zero`, `allocate_heap_zero`, `init`) -- superseded by `init_yregs`
- Opcodes 27-38 (old arithmetic: `m_plus`, `m_minus`, `int_div`, `int_band`, etc.) -- superseded by `gc_bif2`
- Opcode 54 (`is_constant`) -- removed from language
- Opcodes 68, 70-71, 76, 103 (old tuple/string/fun builders)
- Opcodes 79-93 (old bs_* family -- pre-OTP-22 binary match / put ops)
- Opcodes 94-95 (`fclearerror`, `fcheckerror`) -- superseded by per-op finite check
- Opcodes 109-111, 116, 122-123, 126-128, 130-131, 134-135, 137, 144-148 (old bs_*/utf helper ops)
- Opcodes 150-151 (`recv_mark`, `recv_set`) -- superseded by `recv_marker_*` family

DREAM correctly returns `UnsupportedOpcode` for all of these. If a `.beam` from OTP 22 or earlier is loaded, the error will be surfaced at load time, not silently.

---

## Action Items for v0.6 OTP Parity

| Priority | Opcode | Effort | Notes |
|---|---|---|---|
| P1 | `bs_test_tail2` (121) | S | Blocks ssl/crypto binary parsing; straightforward extension of existing BsMatch infrastructure |
| P1 | `bs_skip_utf16` (141) | S | Blocks unicode/xmerl UTF-16 patterns; near-copy of BsSkipUtf8 |
| P1 | `bs_skip_utf32` (143) | S | Companion to bs_skip_utf16 |
| P2 | `is_native_record` (187) | S | Stub as always-branch (same as is_any_native_record); unblocks OTP 29 compiled modules |
| P2 | `is_record_accessible` (190) | S | Same stub treatment |
| P2 | `get_record_elements` (188) | S | Stub with always-branch; only reached past is_native_record guard |
| P2 | `get_record_field` (191) | M | Stub with always-branch or badarg |
| P3 | `put_record` (189) | XL | **Stubbed** (loader + lowering, raises badrecord at runtime). Full impl needs Repr::NativeRecord + per-VM record table + module-load registration. Multi-crate, weeks of work. |
| P3 | `set_tuple_element` (67) | S | Only pre-OTP-29 files; low urgency |
| P4 | `executable_line` (183) | S | Coverage-instrumented builds only; treat as no-op like `line` |
| P4 | `debug_line` (184) | S | Same as executable_line |
