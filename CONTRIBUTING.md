# Contributing to DREAM

DREAM is a Rust implementation of a BEAM-compatible virtual machine. This
guide covers the setup and checks needed to make a change. For project
orientation, read [the repository bootstrap](docs/process/bootstrap.md).

## Set up the workspace

DREAM uses sibling path dependencies from the erly repository. Keep the two
checkouts beside each other:

```text
projects/
|-- dreamvm/
`-- erly/
```

[`mise.toml`](mise.toml) pins Rust, Erlang, Elixir, Gleam, rebar3, and `just`.
Install those versions and verify the active environment:

```sh
mise install
mise current
```

Install `cargo-nextest` if it is not already available:

```sh
cargo install cargo-nextest
```

Some integration tests compile locked Mix projects without network access.
Seed their package cache once while online:

```sh
mise exec -- bash scripts/seed-hex-fixtures.sh
```

Run `cargo xtask check-preflight-prerequisites` to diagnose a missing language
tool, package, PTY capability, or test runner without starting the full test
suite.

## Make a focused change

Before editing, read the relevant scope document under
[`docs/crates/`](docs/crates/) and any ADR that owns the boundary. Keep the
change small enough that its behavior and failure modes are clear. Add a test
that would have failed before a bug fix whenever practical.

Use these repository entry points:

```sh
just gate       # required before each commit
just check      # gate plus the fast unit and integration tests
just preflight  # complete local CI sweep
```

`just gate`, `just check`, and the acceptance suite run every step even after
one fails, list the failures together at the end, and exit non-zero. Read the
summary rather than the first red line: one run tells you everything the tree
needs. Test runs default to reporting every failure too, because
`.config/nextest.toml` sets `fail-fast = false`. The recipes pass
`--no-fail-fast` to direct `cargo test` invocations, which have no such default
of their own.

Run focused tests while iterating. Run `just preflight` before a change is
integrated or pushed. It checks the pinned external tools, builds the
workspace, runs the nextest and doctest suites, exercises external SDK
consumers and launcher compatibility, and reruns the repository integrity
checks. Missing release prerequisites are errors rather than skipped
coverage.

The acceptance suite starts real OS processes and is intentionally separate:

```sh
just acceptance
just acceptance-test tokenboard_native_gen_call
just acceptance-test tokenboard_native_gen_call test_name
```

Changes to scheduler or thread-affinity invariants must also exercise the
relevant acceptance path with a debug binary; release builds disable some
debug assertions.

Use `just --list` for the maintained examples and narrower checks. The
[`justfile`](justfile) is the authority on what each recipe runs.

## Preserve BEAM behavior

Changes visible to BEAM code must match the Erlang/OTP version pinned in
[`mise.toml`](mise.toml). Verify uncertain behavior against OTP source or the
published OTP documentation. Cite the source in the commit message when it
informs the implementation.

- Use real `.beam` fixtures for bytecode behavior. Keep readable source beside
  committed generated artifacts and regenerate them with
  `cargo xtask gen-fixtures`.
- Use differential tests for behavior that must match OTP. Do not regenerate an
  oracle merely to make a failing test green; inspect and explain the change.
- Test registered BIFs with the argument and return shapes used by their OTP
  wrappers. Helper-only tests do not establish compatibility.
- Do not block a scheduler thread with `Handle::block_on` in a BIF. Return a
  trap for genuinely asynchronous work.

See [BEAM compatibility](docs/stewardship/beam-compatibility.md) and
[test discipline](docs/stewardship/test-discipline.md) for the full contract.

## Respect the architecture

- Dependencies may not point upward through the crate layers. `just gate`
  checks this rule.
- Atoms, pids, references, ports, and node names have one canonical identity
  in `erly-symbols`; DREAM may wrap those types but must not fork them.
- A new crate needs a scope document before production crates depend on it.
- Public API changes should favor the clean design while DREAM is pre-1.0. Do
  not add compatibility shims for APIs that have not shipped as stable.
- Performance-motivated unsafe implementations must follow ADR 0009 and its
  amendments: keep the unsafe kernel narrow, preserve an equivalent safe
  configuration, provide benchmark and soundness evidence, and test both
  configurations.

The [stewardship index](docs/stewardship/README.md) links to the reasoning
behind these constraints.

## Documentation and commits

Update public documentation when behavior or the public API changes. Write for
the developer using the current project: explain contracts, examples, and
limitations without milestone history or internal task IDs. Tests and examples
should use the same public facade expected of external users.

Follow the [documentation standard](docs/stewardship/documentation.md). Start
with an outcome and a smallest useful example, bridge unfamiliar Rust or BEAM
vocabulary, then add mental models, contracts, limitations, and optional
internals. Keep crate rustdoc self-contained for docs.rs. In every change,
identify whether the documentation effect is public, maintainer-only, or none;
a user-visible change is incomplete until the relevant guide, example,
reference page, or rustdoc describes it.

Follow the existing commit style shown by `git log --oneline`:

```text
area: imperative summary
area(scope): imperative summary
```

Keep the subject under 72 characters. Use the body to explain why the change
was needed, important tradeoffs, and external evidence such as OTP source.
Before committing, review the final diff and run `just gate`.

For a defect, include a reproducer and the observed and expected behavior. Do
not publish credentials, cookies, or other sensitive material in a report.
Security-sensitive reports should go privately to the repository maintainers.

## Licensing

All crates in this repository are licensed under `Apache-2.0` (see
[`LICENSE`](LICENSE) and [`NOTICE`](NOTICE)).

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you shall be dual licensed under `Apache-2.0 OR MIT`,
without any additional terms or conditions.
