# Supported peer-OTP range

The OTP version range a erly crate connects to or parses
output from is distinct from the version pinned in
`mise.toml`. The mise pin is **what we generate fixtures
and oracles against**; the peer-OTP range is **what
consumers can target with a tool built on erly**.

This doc is the policy on declaring, upholding, and
bumping the peer-OTP range.

## The two axes

- **Canonical reference** -- exactly one OTP version, named
  in `mise.toml` and mirrored by `otp-matrix.toml`
  `[canonical]`. Used by `cargo xtask gen-<crate>-oracle`,
  `gen-<crate>-fixtures`, and normal `just preflight`.
  Single version, deliberately bumped.
- **Peer-OTP range** -- the range of OTP versions a tool
  built on erly can target. Declared per crate in the
  scope doc when it matters. Wider than the mise pin, and
  named as exact release rows in top-level `otp-matrix.toml`.

The mise pin is the *proof*; the peer-OTP range is the
*claim*. Both have to be honest.

## Per-crate-tier policy

**Format crates** (BEAM file format, ETF, chunk readers).
The wire format is largely stable across OTP versions. The
declared range is "all OTP versions whose wire shape we have
verified equivalent to the mise-pinned version." A scope doc
without a stated range defaults to "OTP 26 through the mise
pin, inclusive." A wider range is permitted only with
fixture coverage to back it (see
`docs/stewardship/multi-otp-fixtures.md`).

**Protocol crates** (epmd, erldist, distribution flag
negotiation). Distribution-protocol changes happen at major
OTP releases; the dist controller's flag set grows. The
declared range is the explicit set of OTP versions for which
the negotiated capability set is honoured by the crate. New
flags surfaced in a newer OTP either land in the crate
(widening the range) or are gated.

**Adapter crates**. Inherit the underlying foundation
crate's range. Their I/O strategy is OTP-version-agnostic.

**Analysis / application crates**. Inherit the strictest
range of any crate they consume. State the inherited range
explicitly in the scope doc rather than leaving it implicit.

**Live-family crates** (phase 9.5). The declared range is
the OTP versions on which the wrapped BIFs and modules
exist with the documented shape. Live crates that depend on
OTP 27+ session-based APIs (e.g. `trace:session_create/1`)
must say so; live crates that target the legacy
`erlang:trace/3` / `dbg` shape and work on the full
supported range say so. The peer-OTP question gets sharpest
here, because BIF / module surface drift fastest.

`just preflight-matrix` is the release-readiness proof for this
range. It is intentionally heavier than `just preflight`: it
runs the canonical preflight once, validates `otp-matrix.toml`,
checks generated peer artifacts, then runs live OTP test binaries
against each exact Erlang row using `ERLY_OTP_VERSION`. Matrix
row selection is fail-closed: normal developer live tests can
self-skip when OTP is absent, but a row-pinned matrix run treats
missing tools or fixture startup failures as test failures.

The matrix also carries `[[elixir]]` rows for Elixir-dependent
form-patch canaries. These are a deliberate diagonal, not a
Cartesian product: one representative Elixir toolchain per
supported OTP major, selected to exercise minor-version drift
without multiplying release time. The Elixir lane is driven by
both `ERLY_OTP_VERSION` and `ERLY_ELIXIR_VERSION`; tests that
belong in that lane use the `fp_elixir_` name prefix so the
matrix filter can route them explicitly.

## The lower bound

The default lower bound is the oldest row in `otp-matrix.toml`.
As of 2026-05-28 that row is OTP 26. This is a deliberate
legacy peer-support exception, not a claim that upstream still
maintains OTP 26: Erlang's published versions tree marks
`maint-26` as no longer maintained while still listing
`OTP-26.2.5.21` as the latest patch release on that branch.

Current default rows:

- OTP 26.2.5.21, legacy peer-support floor.
- OTP 27.3.4.12.
- OTP 28.5.
- OTP 29.0.1 (`mise.toml` pin).

A crate that supports the default range supports OTP 26
through the mise pin (currently OTP 29). A crate that needs
to drop OTP 26 names the engineering reason in its scope
doc and surfaces a deferred entry naming the trigger. A crate
that goes wider than the default (OTP 25 /
24) earns it through committed multi-OTP fixtures.

Rows older than the matrix floor are out of scope by default.
A consumer running a BEAM older than the floor is operating
unsupported regardless of erly; we do not extend our floor
below the committed matrix without a concrete consumer and
fixtures.

## When to bump

The lower bound moves up when:

1. The project deliberately drops the legacy floor. The crate's
   default range steps to the next committed matrix row. Multi-OTP fixtures
   for the dropped version stay (audit trail), but the
   declared range narrows.
2. A consumer profile that drove keeping the older version
   has moved on. "We dropped OTP 26 because no consumer is
   on it anymore" is a valid reason; it has to be stated,
   not assumed.
3. An upstream behavioural change in the older version
   conflicts with new work in a way that can be captured
   only by branching the implementation. At that point the
   cost of supporting both versions exceeds the value;
   drop, document, move on.

The mise pin moves up when:

1. A new OTP release introduces a feature we want to use
   (a new BIF, a behavioural change we depend on).
2. A bug we are working around in the pinned version is
   fixed upstream.
3. Routine -- once per LTS cycle is reasonable; we are not
   chasing the very latest non-LTS as a default.

Bumping the mise pin always regenerates oracles, which are
reviewed in PRs (per ADR 0008). Bumping the peer-OTP range
is a scope-doc edit + fixture work; the oracle for the
mise pin stays.

## What scope docs declare

Every crate whose peer-OTP range is non-default declares
it. The scope doc header gets a `Peer-OTP:` line:

```
Peer-OTP: 26.0+ (the default range)
```

or, when narrower:

```
Peer-OTP: 27.0+ (uses session-based trace API)
```

or, when wider:

```
Peer-OTP: 25.0+ (multi-OTP fixtures committed for 25 and 26)
```

Scope docs that do not declare a `Peer-OTP:` line implicitly
claim the default range. A reviewer noticing a behavioural
dependency on a feature newer than the floor flags it as a
scope-doc gap.

## Bundled `.beam` matrix

The `erly-companion-beams` crate ships pre-compiled `.beam`
blobs of the `erly_companion` peer-side library so consumers
(starting with `erly-anchor`) can load the companion on a
peer at runtime via `code:load_binary/3` without requiring the
peer to have a build toolchain or a rebar3 / mix.exs dep. The
bundled matrix is in lock-step with the peer-OTP range:

- **One `.beam` per OTP major** in the supported range. We do
  not compile a single `.beam` against the oldest supported
  OTP and rely on forward compat; `.beam` cross-major compat
  is not promised by OTP. The matrix is linear in the range
  and the exact rows live in the top-level `otp-matrix.toml`.

- **`xtask gen-companion-beams`** rebuilds the matrix from
  source against the mise-registered `erlc` for each OTP
  version in the matrix. The xtask is idempotent (rerunning
  against a clean tree produces no diff; CI gate via
  `xtask check-companion-beams`).

- **Bumping the range adds an entry; dropping the range
  removes one.** Both are mechanical: invoke
  `gen-companion-beams`, commit the diff in the
  `erly-companion-beams/beams/` directory plus the
  `for_otp_major` constant list. The `vsn` attribute is
  consistent across the matrix (a single companion protocol
  contract); the xtask enforces this. API tests derive their
  expected majors from `otp-matrix.toml`, so adding or dropping
  a peer row updates the assertion source of truth in one place.

- **The mise pin's role for this matrix.** The mise pin
  selects exactly one OTP version for oracle / fixture
  generation; the `.beam` matrix is a separate machinery that
  compiles companion source against *all* peer-range OTPs via
  the mise registry (not just the pinned one). The mise pin
  must remain inside the bundled range so oracle-generation
  hosts can still produce reference bytes; outside the range
  means we no longer test against an OTP we ship a `.beam`
  for, which is a stewardship violation.

## Anti-patterns

- **"Supports the full supported OTP range" without naming
  what that means.** The phrase is acceptable in narrative
  prose only when the doc also names a `Peer-OTP:` line or
  cites this stewardship doc.
- **Designing for OTP versions older than the matrix floor.**
  If a real consumer surfaces using a BEAM older than the
  committed floor, multi-OTP fixtures earn their place
  case-by-case; do not pre-extend.
- **Letting the mise pin drift quietly.** Per
  `ecosystem-citizenship.md`, OTP-version bumps are a
  deliberate change with implications for fixtures and
  oracles. The mise pin gets bumped via a focused commit
  with regenerated artefacts, not as a side-effect of
  unrelated work.
