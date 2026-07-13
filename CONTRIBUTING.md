# Contributing to DREAM

DREAM is a Rust BEAM-compatible VM. This file covers how to set up the
development environment, run the test suite, and submit changes.

---

## Dev environment setup

DREAM uses `mise` to pin the BEAM-side toolchain. Install `mise` first
(https://mise.jdx.dev/), then:

    # Install all pinned tool versions (Erlang, Elixir, Gleam, just)
    mise install

    # Verify the active versions match the pins in mise.toml
    mise current

Pinned versions (from `mise.toml`):

| Tool | Pinned version |
| ---- | -------------- |
| Erlang | 29.0.1 |
| Elixir | 1.20.0-rc.6-otp-29 |
| Gleam | 1.15.0 |
| just | 1.51.0 |

The Rust toolchain is pinned separately in `rust-toolchain.toml` and is
managed by `rustup`.

    rustup show   # verify the active toolchain

---

## Running the gates

There are two gates. Run the fast gate before every commit; run the full
preflight before pushing or when in doubt.

    just gate        # formatting, lint, architecture, and integrity checks
    just preflight   # full local CI sweep (fmt + build + clippy + test + layers)

`just gate` runs:

    cargo fmt --check --all
    cargo clippy --workspace --all-targets -- -D warnings
    cargo xtask check-layers
    cargo xtask check-bif-duplicates
    cargo xtask check-shim-callers
    cargo xtask check-compat-matrix
    cargo xtask surface-inventory
    cargo xtask check-fixture-provenance
    cargo xtask check-trace-oracle

`just preflight` adds:

    cargo xtask check-preflight-prerequisites
    cargo build --workspace
    cargo nextest run --workspace    # unit + integration tests, parallel
    cargo test --workspace --doc     # doctests (nextest does not run them)
    cargo xtask check-sdk-consumer   # default/native-only/unified features
    cargo test -p dreamvm-cli --test integration \
      compatibility_ -- --ignored

The prerequisite stage requires the `mise.toml`-pinned Erlang, Elixir, and
Gleam installs, cargo-nextest, and working Unix PTY support. Missing release
prerequisites fail rather than reducing the suite. Install cargo-nextest once:

    cargo install cargo-nextest        # or: cargo binstall -y cargo-nextest

`just gate` and `just check` stay on `cargo test` (small surface, no nextest
prereq for the fast pre-commit loop).

The acceptance suite (three OS daemons forming a real cluster) is separate:

    just acceptance  # G1a + G1b end-to-end, spawns real OS processes

To run one acceptance test binary, use the focused recipe. It rebuilds both
the release daemon and the production Phoenix fixture first, which avoids
testing stale artifacts:

    just acceptance-test tokenboard_native_gen_call
    just acceptance-test tokenboard_native_gen_call test_name

Acceptance requires the pinned BEAM toolchain and built fixture dependencies.
The recipes build the current release daemon automatically.

---

## Commit message conventions

Look at `git log --oneline` for the style in use. The shape is:

    area: short summary in the imperative

Examples:

    bif-erlang: add erlang:float_to_binary/2
    docs(plan): record Phase 6.3 landing
    interp: fix tail-call dispatch under catch frame
    sched: drain DistInbox at slot entry

The area is usually a crate name (abbreviated), a doc section, or a
cross-cutting concern (`test`, `ci`, `xtask`). Parenthetical qualifiers
(`docs(plan)`, `bif(trace)`) are common for subdirectory scope.

Keep the subject line under 72 characters. Body is free-form and explains
the why, not just the what.

---

## Where design docs live

| Location | What lives there |
| -------- | ---------------- |
| `docs/decisions/` | Architecture Decision Records (ADRs 0001-0012 and beyond) |
| `docs/stewardship/` | Non-negotiable principles: BEAM-compat, resilience, simplicity, test discipline, etc. |
| `docs/crates/<name>.md` | Per-crate scope doc (required before a crate ships, per ADR 0005) |
| `docs/process/plan.md` | Current work and immediate next item |
| `docs/process/backlog.md` | Queued work that is not the current focus |
| `CLAUDE.md` | Agent bootstrap; reading order for a new session |

Read `docs/stewardship/README.md` for the index of non-negotiable
principles. The stewardship docs are the authority on what DREAM accepts
and declines.

---

## Issue tracker

**TBD -- v0.6 work.** There is no public issue tracker yet. The project is
pre-external-consumer per ADR 0007; a public tracker is part of the v0.6
external-adopter UX work.

In the meantime: if you have a bug or a question, reach out directly to the
maintainer (see the git log for contact).

---

## Where to ask questions

**TBD -- v0.6 work.** No public forum or chat is set up yet. Same timing as
the issue tracker: first external consumer is the gate.

---

## Security contact

**TBD -- v0.6 work.** No formal security disclosure process is in place yet.
For v0.5 (pre-public, single-tenant trust model per `docs/stewardship/trust-model.md`),
reach out to the maintainer directly via the contact in the git log.

---

## Code style and discipline

The non-negotiable disciplines are in `docs/stewardship/`. Key points for
contributors:

- **Layered architecture.** `cargo xtask check-layers` enforces it; do not
  introduce layer violations.
- **Real `.beam` fixtures for bytecode tests.** No mocks that pass while
  reality is broken. See `docs/stewardship/test-discipline.md`.
- **BEAM-compat is non-negotiable.** DREAM's output on a given `.beam` input
  must match C BEAM. Deviations are bugs. See `docs/stewardship/beam-compatibility.md`.
- **No fabrication.** Verify against OTP source (`~/github/erlang/otp/` or
  published OTP docs); do not assert from memory or training data.
- **Safe Rust by default.** `unsafe` requires a per-crate feature gate and
  criterion benchmark evidence (ADR 0009).
- **Tests as documentation.** They should tell a story. A failing test before
  fixing a bug is the default discipline.
- **No `block_on` in a BIF body.** It blocks the scheduler thread. For async
  work, return `BifReturn::Trap(future)`. See ADR 0012.

Readability wins ties. If something is hard to read, it is probably wrong.
