# 0039: Version stamp and peer-matrix validation

Status: Accepted
Date: 2026-08-07

## Context

ADR 0008 commits differential oracles generated against a single pinned
toolchain. That gives a fast, deterministic, offline gate whose diffs
make behavioural drift visible. It does not address two adjacent
problems that the OTP 29.0.1 -> 29.0.5 / Elixir 1.20.2 -> 1.20.3 /
Gleam 1.16.0 -> 1.18.1 bumps exposed:

1. The pinned version string is repeated in dozens of structural
   places -- `mise.toml`, `otp-matrix.toml`, the `PINNED_*` constants
   in `dreamvm-interp`, every oracle's `otp_version` stamp, the
   install-time OTP/ERTS mapping. A bump required a sweeping literal
   replacement that caught one real bug (an inconsistent test fixture)
   and needed manual preservation of historical references. Worse, a
   stale `PINNED_ERTS_VERSION` was the entire root cause of what looked
   like an io_lib formatting divergence; the staleness was silent.
2. Multi-version validation (proving erly/dreamvm still work against
   other OTP/Elixir/Gleam versions) has no shape yet. Scaling the
   committed-oracle model to N versions would discard every property
   ADR 0008 chose it for.

## Decision

Adopt a **two-tier** validation architecture and a **single version
manifest**. The full design lives in
[`docs/design/version-stamp-and-matrix.md`](../design/version-stamp-and-matrix.md);
this ADR records the load-bearing decisions.

**Canonical tier (committed, the gate).** Continue ADR 0008 unchanged:
one canonical pin, committed fixtures and oracles generated against it,
the default gate. Do not multiply committed oracles across versions.

**Matrix tier (live, additive).** Validate peer versions by running the
differential live against each peer toolchain present on disk, emitting a
pass-fail report. No committed per-version data. Not part of the default
gate. Deferred until a concrete multi-version requirement arrives;
designed so the canonical tier does not preclude it.

**`otp-matrix.toml` is the version manifest.** It already holds
`[canonical]` and peer rows; it becomes the single authority for the
tracked OTP/Elixir/Gleam versions. `mise.toml` is a derived, mise-
readable view of `[canonical]`. erly authors it (it owns the canonical
pin); dreamvm mirrors the check.

**`cargo xtask check-otp-matrix` is the consistency gate.** It extends
the existing matrix-shape check to assert every structural version
reference -- `mise.toml`, oracle `otp_version` stamps, the
`PINNED_*` constants -- agrees with `[canonical]`. Provenance comments
are prose and are not enforced. This replaces the manual literal sweep:
bump the pin, regenerate, and the gate lists exactly what is stale.

## Consequences

- A toolchain bump becomes edit-pin + `regen-canonical` + review, with
  the consistency gate catching any reference missed. Silent version
  drift (the `PINNED_ERTS_VERSION` failure mode) becomes a gate failure.
- Committed oracle storage and review burden stay O(1) in the number of
  versions; multi-version coverage is added later via the live matrix
  tier without disturbing the deterministic gate.
- The matrix tier needs a known-differences mechanism for inputs where
  OTP versions legitimately disagree; that is part of the deferred work.
- `otp-matrix.toml`'s "otp" filename is a historical artifact once it
  carries Gleam rows; retained for continuity.

## References

- [ADR 0008](0008-differential-testing-and-oracles.md) -- committed
  differential oracles, which the canonical tier inherits unchanged.
- [`docs/design/version-stamp-and-matrix.md`](../design/version-stamp-and-matrix.md)
  -- full design.
