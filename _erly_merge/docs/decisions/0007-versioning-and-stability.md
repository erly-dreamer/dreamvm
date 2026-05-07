# 0007: Versioning and stability

Status: Accepted
Date: 2026-05-07

## Context

`rizer` is a multi-crate ecosystem with two distinct kinds of
crates:

- **Foundation crates** (`rizer-symbols`, `rizer-etf`,
  `rizer-beam-format`, `rizer-erldist`, ...) that downstream
  consumers depend on. These accumulate Hyrum's-Law obligations
  the moment they have external users.
- **Application crates** (`rizer-explorer`, `rizer-hcr-safety`,
  `rizer-rollout`, ...) that are end-user tools. These are
  consumed as binaries or as an internal stack, not as a
  library API.

The two kinds have different stability needs. Foundations need
strict, predictable semver once they hit 1.0; applications can
iterate forever. Treating them under one stability rule either
freezes apps too early or destabilises foundations too late.

Pre-1.0, both kinds enjoy the same freedom: dead variants get
deleted, names get changed, dependencies get re-architected.
Pre-1.0 freedom is a feature; we don't burn it accidentally by
publishing too early or by self-imposing post-1.0 discipline
prematurely.

This ADR pins how versions, MSRV, deprecations, and the 1.0
transition work for each kind.

## Decision

### Per-crate versioning, not workspace lockstep

Each crate has its own version. The workspace `version` field is
a placeholder (`0.0.0`); each crate's `Cargo.toml` overrides it
when the crate enters real release management.

Lockstep versioning across the workspace is tempting but rigid:
`rizer-symbols` and `rizer-rollout` have nothing in common
release-cadence-wise. Independent versions are the norm in the
Rust ecosystem and we follow it.

### Pre-1.0 (`0.x.y`)

While a crate is on `0.x.y`:

- Any minor bump (`0.x.y` -> `0.x+1.0`) may break compatibility.
  This matches Cargo's semver rules; we do not pretend
  otherwise.
- Patch bumps (`0.x.y` -> `0.x.y+1`) are non-breaking by
  convention but carry no formal guarantee.
- Dead variants, internal refactors, and renames are fair game.
  Document the change in the changelog; do not invent a
  deprecation cycle for pre-1.0 churn.
- `publish = false` until the publication trigger fires (see
  below).

### Post-1.0

A crate hits 1.0 when:

- Its scope doc declares the API ready (no obvious footguns,
  expected functionality present, production-safe per its
  declared scope).
- It has been used in anger by at least one application crate
  in the rizer workspace, with the API holding up.
- The maintainer is willing to commit to the obligations below.

After 1.0:

- Strict semver. Breaking changes require a major bump. "We
  thought no one used this" is not a defence; Hyrum's Law
  applies.
- A deprecation precedes removal. A symbol marked
  `#[deprecated]` in version `N.x` may be removed in `N+1.0`;
  no removal in the same major.
- New functionality can land in minor versions. Bug fixes can
  land in patches. Both must preserve the existing API.
- The MSRV policy below applies.

### Foundation crates vs application crates at 1.0

Foundation crates are the public contract of the toolbox. They
should reach 1.0 deliberately, scope-doc first, and stay there.
Most foundation crates will be on `1.x` for a long time.

Application crates may stay on `0.x` indefinitely if their
public surface is the binary, not the library. An application
crate's `lib.rs` (if it has one) is private-by-convention until
the maintainer explicitly chooses to commit it as a library.

The asymmetry is intentional: foundation stability matters
because foundation churn cascades; application iteration matters
because tools improve by trying things.

### MSRV policy

- Each crate declares an MSRV (`rust-version` in `Cargo.toml`).
- The MSRV target is "latest stable minus six months",
  approximately. We follow the convention used by `tokio`,
  `clap`, and similar mid-tier ecosystem crates.
- Bumping MSRV is a **minor** version bump, not a major. This
  matches current Rust ecosystem practice and avoids a major
  version churn for what is usually a routine update.
- The workspace as a whole tests against the lowest declared
  MSRV among its crates.

We do not chase the latest nightly or unstable features. If a
foundation crate would benefit substantially from a nightly
feature, it stays on stable until the feature lands; the
"performant" goal does not override the "production-grade" one.

### Publication trigger

A crate's `publish` flag stays `false` until:

1. The crate has hit 1.0 (per the conditions above), AND
2. There is a real external consumer (not in the rizer
   workspace) interested in depending on it.

Both conditions matter. A 1.0 crate without an external
consumer is just internal infrastructure; it does not need a
crates.io listing. An external consumer of a `0.x` crate is
welcome but takes the pre-1.0 churn caveat.

Once a crate is published, the obligations above apply
unconditionally. We cannot un-publish; we plan for that.

### Yanking

We yank a published version only for security issues or
compile-breaking bugs that affect existing users. We do not
yank for "we changed our mind". The right tool for that is a
new version with the desired API and a deprecation pointing to
it.

## Consequences

- Foundations and applications evolve at their own paces;
  neither holds the other back.
- Pre-1.0 freedom is preserved while the design settles. Most
  crates spend significant time on `0.x` getting their API
  right before any 1.0 commitment.
- A 1.0 commitment is durable. A foundation crate at 1.0 has a
  predictable contract for years; consumers can depend on it
  without expecting churn.
- The MSRV-as-minor convention follows the broader Rust
  ecosystem. We do not invent local norms.
- We may have foundation crates at 2.x or 3.x while application
  crates are still on 0.x. That is the correct shape; do not
  treat it as an inconsistency.
- The publication trigger ensures we do not accumulate
  external dependents on something we are still designing.
  Once we publish, we own the stability contract.

## What this does not say

- This ADR does not name specific crates that will hit 1.0
  first. Phase 1 of the roadmap suggests `rizer-etf` and
  `rizer-symbols` are the natural early candidates because
  their scope is finite, but the actual 1.0 timing depends on
  use-in-anger.
- This ADR does not commit to a release schedule. Releases
  happen when work is ready, not on a calendar.
- This ADR does not mandate a changelog format. Maintaining a
  changelog is a separate discipline; standardise the format
  when a second maintainer or a published crate forces the
  question.
