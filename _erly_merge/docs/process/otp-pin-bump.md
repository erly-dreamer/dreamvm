# OTP pin bump — deferred-cluster tracker

A standing checklist of items that become actionable when
`mise.toml`'s `erlang` pin moves. Each entry names what's
deferred today, why, the OTP version that lifts the deferral,
and the file(s) to revisit.

## How this is used

The `mise.toml` pin (`erlang = "28.3"` at the time of writing)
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

## Active deferrals

### OTP 29: `beam_lib:md5_chunks/0` adds `Recs` and `DbgB`

**Where:** `crates/rizer-beam-format/src/iff.rs::SIGNIFICANT_CHUNKS`
(currently 9 entries matching OTP 28.5's `md5_chunks/0`).

**Why deferred:** OTP 28 emits `DbgB` as part of `ExtraChunks`
(`beam_asm.erl:426`) but does NOT include it in `md5_chunks/0`.
OTP 29's `md5_chunks/0` adds both `Recs` and `DbgB` to the list.
Matching OTP 29's list against OTP 28 BEAMs would produce digests
that differ from `beam_lib:md5/1` whenever a `DbgB` chunk is
present.

**Unblocks at:** OTP 29.

**Action when pin bumps:** extend `SIGNIFICANT_CHUNKS` to 11
entries:
```rust
const SIGNIFICANT_CHUNKS: [&[u8; 4]; 11] = [
    b"Atom", b"AtU8", b"Code", b"StrT", b"ImpT", b"ExpT",
    b"FunT", b"LitT", b"Meta", b"Recs", b"DbgB",
];
```
Update the doc comment naming the pin. Regenerate the
beam-format oracle.

---

### OTP 29: native records become first-class in our fixture corpus

**Where:**
- `crates/rizer-erl-ast/` (already supports `Form::NativeRecord`
  via the parser).
- `crates/rizer-beam-diff/src/diff.rs::records_map` (already
  handles `Form::NativeRecord`).
- `crates/rizer-types/`, `crates/rizer-types-stdlib/` if either
  encodes record types.

**Why deferred:** Native records (EEP-79) first landed in OTP
29.0. The Rust types support them today but the fixture corpus
under OTP 28 cannot exercise them.

**Unblocks at:** OTP 29.

**Action when pin bumps:** regenerate fixtures that include
modules using `-record_native(...)` syntax (or whatever the
syntax lands as). Add at least one fixture per affected crate
that exercises native records. Drop any "deferred per audit
F-XXXX" comments about native records.

---

### OTP 29: `erlang:is_record/3` becomes a two-clause spec

**Where:** `crates/rizer-types-stdlib/src/generated/erlang.rs::build_is_record_3`
(generated against the OTP-pinned `mise.toml`).

**Why deferred:** OTP-28's `is_record/3` has a single-clause spec
`(Term, RecordTag :: atom(), Size :: non_neg_integer()) -> boolean()`.
OTP-29 splits it into two clauses to accommodate native records:

```erlang
-spec is_record(Term :: dynamic(), Module :: module(), Name :: atom())
        -> boolean();
       (Term :: dynamic(), Name :: atom(), Arity :: non_neg_integer())
        -> boolean().
```

The current corpus encodes only the OTP-28 single-clause shape.

**Unblocks at:** OTP 29.

**Action when pin bumps:** regenerate the stdlib corpus via
`cargo xtask gen-types-stdlib`. The new two-clause shape lands
automatically; verify `build_is_record_3` carries two `SigClause`s.
Update any consumer relying on the old single-clause shape.

---

### OTP 29: `DFLAG_NATIVE_RECORDS` joins `DFLAG_DIST_HOPEFULLY`

**Where:** `crates/rizer-erldist/src/dflags.rs::DFlag::NativeRecords`
doc comment (notes the OTP-29 HOPEFULLY membership).

**Why deferred:** `DFLAG_NATIVE_RECORDS` is defined across OTP
26-29 but only enters `DFLAG_DIST_HOPEFULLY` at OTP 29 per
`dist.h:110`. Setting it in `DFlags::default()` against an OTP-28
peer is a no-op (peer doesn't have it in HOPEFULLY); against an
OTP-29 peer the peer would expect it in the hopefully set if
negotiated.

**Unblocks at:** OTP 29.

**Action when pin bumps:** add `DFlag::NativeRecords.bits()` to
the `DFlags::default()` OR-chain in `dflags.rs`. Update the doc
comment to drop the "OTP 29+ adds it" version qualifier (it now
matches the supported range). Regenerate any handshake oracle
that pins the default flag set.

---

### OTP 27 / OTP 28: allocator-histogram formula and carrier offset

**Where:** `crates/rizer-instrument/src/types.rs` and
`docs/crates/rizer-instrument.md` (scope doc).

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

### Pre-existing: `rizer-erl-ast` audit F-0001..F-0005 / F-0008

**Where:** `~/audits/rizer/false-positives.md` (decline stanzas
for the native-record family).

**Why deferred:** Auditor misattributed the OTP version. "Implement
native records" first tagged in OTP 29.0, not OTP 26 as the audit
claimed. Declined as out-of-pinned-range at the time.

**Unblocks at:** OTP 29.

**Action when pin bumps:** re-evaluate the declined findings;
likely accept and implement the native-record handling the audits
proposed.

## Inactive (resolved) entries

Entries removed from this file when the work lands. `git log` on
this file is the trail.
