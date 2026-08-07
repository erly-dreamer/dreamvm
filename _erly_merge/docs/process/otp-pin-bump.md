# OTP pin bump - deferred-cluster tracker

> Agent-operational. Human contributors: start with `CONTRIBUTING.md`.

A standing checklist of items that become actionable when
`mise.toml`'s `erlang` pin, the top-level peer matrix, or a
crate-specific `Peer-OTP` range moves. Each entry names what's
deferred today, why, the OTP version or range change that lifts
the deferral, and the file(s) to revisit.

## How this is used

The `mise.toml` pin (`erlang = "29.0.5"` at the time of writing)
is the canonical OTP reference for ordinary development,
fixtures, oracles, and `just preflight`. The supported peer range
is the exact `[[erlang]]` rows in top-level `otp-matrix.toml`,
checked by `just preflight-matrix`. Deferrals scattered across
scope docs, false-positives, and code comments accumulate between
bumps; without a central index they're forgotten when the pin
moves and each new audit round re-files them.

ADR 0039 (`docs/decisions/0039-version-stamp-and-peer-matrix.md`)
and `docs/design/version-stamp-and-matrix.md` describe the
version-stamp architecture: `otp-matrix.toml [canonical]` is the
single source of truth, `cargo xtask regen-canonical` orchestrates
the full fixture + oracle regeneration in one command, and
`cargo xtask check-version-stamps` (in the default preflight)
catches any stale version reference.

When the canonical pin, top-level peer matrix, or a crate's
declared `Peer-OTP` range moves:

1. Read this file end-to-end.
2. For each entry whose `Unblocks at:` line matches the new pin,
   new peer row, or crate-specific `Peer-OTP` change, do the
   work. Regenerate any oracle / fixture the entry names.
3. Run `just preflight` for the canonical pin and
   `just preflight-matrix` for the peer rows.
4. Delete the entry from this file once the work lands.
5. If a new deferral is added during the pin-bump work itself,
   add it here with the OTP version that would lift it.

## Post-pin residual follow-ups

### OTP 27 / OTP 28: allocator-histogram formula and carrier offset

**Where:** `crates/erly-instrument/src/types.rs` and
`docs/crates/erly-instrument.md` (scope doc).

**Why deferred:** The allocator histogram slot formula changed at
OTP 27 (`u64_log2(v+1)` -> `get_hist_slot(v)`) and OTP 27+ added a
`+1` offset to carrier free-block histogram slot computation per
`erl_alloc_util.c:8086-8089`. The crate currently declares
`Peer-OTP: 27.0+` because its public docs describe OTP 27+
bucket interpretation. If the crate's peer range expands to OTP
26, the scope doc and public API docs need to describe both
formulas.

**Unblocks at:** peer range expands to OTP 26.

**Action if range expands backward:** add a per-version formula
table to the scope doc.

## Inactive (resolved) entries

Entries removed from this file when the work lands. `git log` on
this file is the trail.
