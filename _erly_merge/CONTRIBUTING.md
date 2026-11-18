# Contributing to erly

erly is a Rust toolbox of BEAM/OTP primitives. This file covers how to
set up a development environment, run the gates, submit changes, and
write documentation that fits the project's voice.

## Dev environment

erly uses `mise` to pin the toolchain (Erlang, Elixir, rebar, Gleam,
just, and Rust) so differential tests, fixture regeneration, and oracle
generation run against a known reference. Install `mise` first
(https://mise.jdx.dev/), then:

    mise install      # install the pinned Erlang, Elixir, rebar, Gleam, just, Rust
    mise current      # verify the active versions match mise.toml

The Rust toolchain is pinned in both `mise.toml` and
`rust-toolchain.toml`; the two MUST match, because mise's env export
sets `RUSTUP_TOOLCHAIN` (which overrides `rust-toolchain.toml`). Treat
`rust-toolchain.toml` as the value of record and bump the two together.

    rustup show       # verify the active toolchain

The MSRV is 1.88 (per ADR 0033, amended for let-chain support); the
pinned dev/CI compiler is 1.100.0, matching DREAM.

Then register the repo's merge drivers, once per clone:

    scripts/install-merge-drivers.sh

`.gitattributes` routes `crates/xtask/reexport-baseline.txt` through a
driver that knows the ledger's two merge rules: a line either side
deleted stays deleted (a deletion means that gap was fixed, so taking
one side wholesale resurrects the other's work), and a reason either
side rewrote survives. Both sides rewriting the same reason differently
still conflicts, which is correct -- that is a real disagreement.

Git will not run a driver it has no definition for, and the omission is
silent: you get an ordinary conflict rather than an error, which is easy
to mistake for the driver having run and failed. Worktrees share the
parent clone's config, so a pool slot needs nothing extra.

## Running the gates

Two gates cover most of the workflow:

    just gate         # fmt-check + clippy + layer rule (~3s warm)
    just preflight    # full local CI sweep (fmt + build + clippy + test + layers)

Run `just gate` before every commit. Run `just preflight` before push
or when the public surface moves. The full five-gate sweep is:

    cargo fmt --check --all
    cargo build --workspace
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace
    cargo xtask check-layers

A few scope-doc coherence checks run alongside (`cargo xtask
check-scope-docs`, `cargo xtask check-roadmap-status`). They catch
drift between the internal scope docs and the code; fix what they
report rather than silencing them.

The re-export ledger (`crates/xtask/reexport-baseline.txt`) carries the
gaps that existed when that gate was switched on. It is a ratchet, not a
list of accepted designs: the gate fails on a gap that is not in it, and
on a line that no longer describes a real gap, so the file can only
shrink. Almost every line is unreviewed debt rather than a judgement.

The way it shrinks is per-crate and opportunistic: **when you change a
crate for any other reason, clear its ledger lines in the same change.**
Each one is a consumer being forced to add a dependency purely to name a
type your crate handed them, so the fix is usually a `pub use` at the
root and a deleted line. Sweeping all of them at once is precisely what
the ledger exists to avoid.

`cargo xtask check-conflict-markers` sweeps `docs/` and `crates/` for
committed merge-conflict markers. It needs no toolchain and no build, so
unlike the re-export gate it runs in `just gate` as well as `preflight`.
It exists because markers did reach `main` once: the doc stages cover
`docs/crates/` only, and nothing else looked.

`cargo xtask check-reexports` also runs under `preflight`. It verifies
that a crate whose public surface hands you a type from another
workspace crate also makes that type nameable from its own root, so
you never have to add a dependency purely to spell something you were
handed. It resolves through rustdoc JSON and therefore needs a nightly
toolchain:

    rustup toolchain install nightly --profile minimal

Set `ERLY_RUSTDOC_TOOLCHAIN=nightly-YYYY-MM-DD` to point it at a
nightly you already have.

"From its own root" is literal: a `pub use` in `error.rs` does not
clear a gap, because the path a consumer writes is
`erly_supervisor_tokio::TermDescription`, not
`erly_supervisor_tokio::error::TermDescription`. The check counts
struct and variant fields, function and inherent-method signatures,
aliases, consts, associated types, and the bounds on a public *type's*
own generic parameters (`pub struct FleetSession<'a, A: Adapter>` --
you cannot write that type down without naming `Adapter`). It does not
count trait-impl method signatures, free-function bounds, or `where`
clauses.

A crate that re-exports a *foreign* workspace trait owes the names that
trait's own definition mentions too -- method signatures, associated
types and consts, generic parameters, supertraits -- because nobody can
write `impl AsyncAdapter for T` without spelling `EnqueueError`. Those
items live in the defining crate's rustdoc JSON, so the gate loads the
whole workspace corpus up front and follows the `use` into it. The walk
is **depth 1**: a workspace trait named by a re-exported trait's own
definition is recorded as a name you owe, but its methods are not walked
in turn.

Whether such a re-export is a genuine authoring surface or only the bound
on a generic the crate instantiates is a judgement the gate cannot make,
and it is what most of the ledger now records. The two live shapes:
`NodeSubstrate`, which the host crates re-export so a
bring-your-own-runtime caller can implement it, is an authoring surface
and the vocabulary is re-exported with it; `Adapter` / `AsyncAdapter`,
which the BIF clients re-export as the bound on `XClient<A>`, is not --
the caller obtains a connection from `erly-erldist-blocking` or
`erly-erldist-tokio`, which name the whole vocabulary at their own roots.

Gaps the gate currently tolerates are listed with a reason in
`crates/xtask/reexport-baseline.txt`; it fails both on gaps missing
from that file and on lines in it that no longer describe a real gap,
so the ledger only shrinks. Fix a gap by adding the `pub use` at the
crate root, syncing the scope doc's API block in the same commit, and
deleting the line.

`--write-baseline` regenerates the ledger, keeping the reasons already
on file and marking anything new `todo:unreviewed`. The gate rejects
that marker, so a regeneration cannot be committed until each new line
has a verdict. Write those verdicts against the merge base, not your
worktree: a gap your own branch just introduced looks identical to one
that was always there, and `todo:pre-dates-the-gate` is a claim about
`origin/main`.

## Commit messages

Conventional-commit format: `type[(scope)]: imperative description`.
Types: `feat`, `fix`, `docs`, `chore`, `refactor`. Scope is the crate
name with the `erly-` prefix dropped. Subject line under 72 chars;
no trailing period. Body explains the *why*, present tense.

Look at `git log --oneline` for the style in use. Multi-topic commits
use `##` headings to separate concerns.

## Code style

The non-negotiable disciplines live in `docs/stewardship/`. The short
version:

- **Layered architecture.** `cargo xtask check-layers` enforces it.
  New crates declare their layer in `crates/xtask/src/main.rs`.
- **Sans-io at the foundation, protocol, and codec tiers.** No tokio
  or async-std in those layers. Runtime choice belongs to the
  adapter, pool, client, and node tiers.
- **Identity types live once.** Atoms, modules, pids, ports, refs
  live in `erly-symbols`. Do not redefine them elsewhere.
- **Real fixtures.** Format and protocol tests use committed BEAM
  bytes, ETF captures, and dist recordings. Differential testing
  against OTP is the discipline for format and protocol crates.
- **No fabrication.** Verify against OTP source
  (`~/github/erlang/otp/` or published OTP docs) when the wire shape
  matters. Do not assert from memory.
- **Errors as values at format and protocol boundaries.** No
  `unwrap` on user-supplied input. `panic!` is reserved for
  invariant violations.

Readability wins ties. If something is hard to read, it is probably
wrong.

## Documentation voice

Public-facing documentation (the README, crate rustdoc, item-level
rustdoc, this file) is written for two readers at once: a Rust
developer who needs BEAM tooling, and a BEAM developer who wants
Rust-side access. The full voice guide lives at
`docs/stewardship/documentation-voice.md`; the short version:

- Lead with what the reader can do.
- Short, concrete sentences. Ordinary words.
- A short *Background* section bridges the concept the non-primary
  audience is missing.
- The smallest useful example comes before the architecture.
- No filler intensifiers (*load-bearing*, *keystone*, *faithful*,
  *production-grade*) where a concrete behavior would do.
- No meta-narration about audits, sweeps, ADR numbers, or status
  flips in public rustdoc. That vocabulary belongs to the internal
  docs tree.
- No dead links to `docs/crates/...` from public rustdoc. Each
  crate's docs stand on their own.

The internal scope docs at `docs/crates/<name>.md` follow different
rules: they are maintainer-facing and carry scope, performance
budgets, test strategy, and deferral reasoning. See the voice guide
for the public/internal split.

## Where design docs live

| Path | Contents |
| ---- | -------- |
| `docs/decisions/` | ADRs (architecture decision records). Dated, superseded by replacement, never silently rewritten. |
| `docs/stewardship/` | Project disciplines: layering, sans-io, identity-once, trust model, resilience, test discipline, performance bar, scope-and-completeness, documentation voice. |
| `docs/design/` | Living design docs: ecosystem overview, architecture, roadmap, concurrency direction. |
| `docs/crates/<name>.md` | Per-crate scope doc. Internal design contract; the crate's rustdoc is the user-facing surface. |
| `docs/process/` | Working loop, rolling plan, backlog, periodic-audit checklist. |
| `docs/by-design.md` | Specific "someone might ask about this exact thing" callouts. |
| `AGENTS.md` | Project bootstrap, disciplines, common pitfalls. Read end-to-end before your first change. |

Start with `AGENTS.md`, then `docs/process/bootstrap.md` for current-
state orientation, then the scope doc for the crate you are touching.

## Issue tracker, questions, security contact

Not yet set up. erly is pre-external-consumer per ADR 0007; a public
tracker and security process land alongside the first publication
wave. Until then, reach the maintainer directly via the contact in
the git log.
