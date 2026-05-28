# OTP pin bump - deferred-cluster tracker

A standing checklist of items that become actionable when
`mise.toml`'s `erlang` pin moves. Each entry names what's
deferred today, why, the OTP version that lifts the deferral,
and the file(s) to revisit.

## How this is used

The `mise.toml` pin (`erlang = "29.0.1"` at the time of writing)
is the authoritative supported-OTP range per
`docs/stewardship/ecosystem-citizenship.md`. Deferrals scattered
across scope docs, false-positives, and code comments accumulate
between bumps; without a central index they're forgotten when the
pin moves and each new audit round re-files them.

When the pin moves to the next major OTP version:

1. Read this file end-to-end.
2. For each entry whose `Unblocks at:` line matches the new pin,
   do the work. Regenerate any oracle / fixture the entry names.
3. Delete the entry from this file once the work lands.
4. If a new deferral is added during the pin-bump work itself,
   add it here with the OTP version that would lift it.

## Post-pin residual follow-ups

### Native-record fixture corpus

**Where:**
- `crates/erly-erl-ast/` (already supports `Form::NativeRecord`
  via the parser).
- `crates/erly-beam-diff/src/diff.rs::records_map` (already
  handles `Form::NativeRecord`).
- `crates/erly-types/`, `crates/erly-types-stdlib/`, if either
  encodes record types beyond the generated `record()` builtin.

**Residual reason:** The pin bump unblocks real native-record
fixtures, but the accepted OTP 29 syntax and abstract-form shapes
need a focused `erly-erl-ast` oracle pass. That pass is coupled to
the larger native-record wire-support chunk below because fixtures
should prove the same OTP surface that ETF / dist will negotiate.

**Next action:** add OTP 29 oracle inputs and fixtures that
exercise native-record declaration, construction, remote
construction, access, update, wildcard, and import forms. Drop any
"deferred per audit F-XXXX" comments about native records when the
fixture-backed parser pass lands.

---

### Native-record ETF / dist support

**Where:**
- `crates/erly-etf/` (`RECORD_EXT`, tag 67).
- `crates/erly-erldist/src/dflags.rs::DFlag::NativeRecords`.
- `crates/erly-erldist/` atom-cache and outbound feature gating.

**Residual reason:** `DFLAG_NATIVE_RECORDS` cannot be added to
`DFlags::default()` honestly until `erly-etf` can decode and
encode `RECORD_EXT`. The work crosses ETF, erldist atom-cache
encoding, feature negotiation, oracle generation, and scope docs,
so it should land as its own self-contained chunk rather than be
hidden inside the mechanical pin and generated-corpus bump.

**Next action:** implement `RECORD_EXT` in `erly-etf`, then add
`DFlag::NativeRecords.bits()` to the `DFlags::default()` OR-chain
with outbound record gating when the negotiated flag is absent.
Regenerate ETF and erldist oracles in the same chunk.

---

### OTP 27 / OTP 28: allocator-histogram formula and carrier offset

**Where:** `crates/erly-instrument/src/types.rs` and
`docs/crates/erly-instrument.md` (scope doc).

**Why deferred:** The allocator histogram slot formula changed at
OTP 27 (`u64_log2(v+1)` → `get_hist_slot(v)`) and OTP 27+ added a
`+1` offset to carrier free-block histogram slot computation per
`erl_alloc_util.c:8086-8089`. Scope doc currently describes the
OTP 27+ formula and notes OTP 26 is out of pinned range. If the
pin ever moves BACK to OTP 26 or expands to support both, the
scope doc needs to describe both formulas.

**Unblocks at:** N/A (this is a "watch" entry, not an unblock
trigger). Included so a future maintainer expanding the supported
range knows the formula history.

**Action if range expands backward:** add a per-version formula
table to the scope doc.

---

### Native-record audit follow-up

**Where:** `~/audits/erly/false-positives.md` (decline stanzas
for the native-record family).

**Residual reason:** The original audit stanzas were declined
because they treated native records as pre-OTP-29. Now that OTP 29
is the canonical pin, the declined findings should be re-evaluated
against real OTP 29 oracle output, not accepted by audit wording
alone.

**Next action:** re-evaluate the declined findings during the
native-record parser / fixture chunk and route each finding to a
real implementation, a corrected decline, or a scope-doc residual.

---

### OTP 29 IO-host ANSI fallback

**Where:**
- `crates/erly-io-host-blocking/`.
- `crates/erly-io-host-tokio/`.

**Residual reason:** OTP 29's `io_ansi:fwrite/*` sends
`{put_ansi, ...}` requests and expects `{error, request}` before
falling back to ordinary characters. The host protocol currently keeps
unknown requests observable as `IoRequest::Other`, but both hosts reply
`ok`. The fix is localized but needs blocking and tokio parity plus a
real OTP regression, so it should land as its own self-contained chunk.

**Next action:** reply `{error, request}` for unsupported top-level and
nested requests while still passing the decoded request to the sink for
observability. Add unit coverage in both runtimes and a hosted OTP 29
regression for `io_ansi:fwrite`.

---

### OTP 29 BEAM disassembler opcode tail

**Where:**
- `crates/erly-beam-disasm/src/opcodes.rs`.
- `docs/crates/erly-beam-disasm.md`.

**Residual reason:** The opcode table still covers the OTP 28 range,
opcodes 1-184. OTP 29 adds opcodes 185-191, but landing them honestly
requires regenerating the table from `genop.tab` and adding disassembly
fixtures that exercise the new tail. Until then, unknown tail opcodes
fail cleanly as `DisasmError::UnknownOpcode`.

**Next action:** regenerate the opcode table from OTP 29 `genop.tab`,
add oracle fixtures that emit the new instructions, and regenerate the
beam-disasm oracle.

## Inactive (resolved) entries

Entries removed from this file when the work lands. `git log` on
this file is the trail.
