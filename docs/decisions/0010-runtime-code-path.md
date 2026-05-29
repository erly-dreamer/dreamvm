# 0010: Runtime module loading from an on-disk code path

Status: Accepted
Date: 2026-05-29

## Context

DREAM loads `.beam` modules from two distinct sources, and v0.5 forces
the distinction to be made explicit.

Through v0.4, every OTP module DREAM ran was a committed fixture loaded
via `include_bytes!` (for example `fixtures/otp/gen_server.beam`), and
the code server's `{path, [Dir]}` boot directive was treated as
"informational" only -- it did not resolve modules from disk. That was
sufficient when the only modules DREAM ran were a handful of OTP
behaviour modules used in differential tests.

v0.5 boots a real Phoenix LiveView application across a cluster. That
application pulls in the OTP stdlib and kernel, the Elixir stdlib, and
Phoenix and its dependency tree -- megabytes of third-party bytecode.
Committing that tree into version control is infeasible: it is not
DREAM's code, it rots on every dependency or OTP/Elixir version bump,
and it bloats the repository with version-coupled binaries that no
DREAM change ever touches.

C BEAM does not do this either. The `erl` emulator bundles no stdlib
bytecode; it resolves modules at runtime from a code search path of
`ebin` directories (the installed OTP `lib/*/ebin`, plus
application-supplied paths). DREAM should follow the same model.

## Decision

DREAM loads third-party `.beam` modules at runtime from on-disk `ebin`
directories resolved through a code search path, the way `erl` does.
Third-party bytecode is NOT vendored into version control.

Two mechanisms are kept separate:

1. **Committed fixtures** (`dreamvm-test-fixtures/fixtures/`): small,
   targeted `.erl`/`.ex` -> `.beam` artifacts for unit, opcode, and
   differential-oracle tests. These stay committed -- ADR 0008 requires
   reproducible golden bytes, and that includes the handful of OTP
   behaviour modules already vendored. No churn to these.

2. **Runtime code path** (real nodes + the acceptance test): the OTP
   stdlib/kernel come from the `mise`-installed Erlang, the Elixir
   stdlib from the `mise`-installed Elixir, and the Phoenix app's
   dependencies from a `mix`-compiled build tree -- all loaded on
   demand, none committed.

`dreamvm-code-server` grows a real path resolver implementing
`code:get_path/0`, `code:add_path/1`, `code:add_paths/1`,
`code:ensure_loaded/1`, and `code:which/1`: it resolves a module name
to a `.beam` on disk and loads it lazily, mirroring `code_server.erl`.
This turns the v0.3 "informational" `{path, [Dir]}` handling into real
resolution. The `.app` / `sys.config` / `vm.args` parsers deferred at
v0.3 land alongside it.

**Path-source precedence (highest wins), BEAM-faithful:**

1. `-pa` / `-pz` CLI flags (prepend / append to the path).
2. `ERL_LIBS` environment variable.
3. `dream.toml` `[code] paths`.
4. The `.boot` / `.script` `{path, [Dir]}` directives.

**Provisioning, out of VCS.** A `just acceptance-fixtures` recipe runs
`mise install` (OTP + Elixir), then `mix deps.get && mix compile` (or
`mix release`) inside a small committed Phoenix-app *source* fixture.
The `.ex` / `mix.exs` source is committed; the built
`_build/.../lib/*/ebin` tree is gitignored. The acceptance harness
points the code path at the `mise` `lib/*/ebin` directories plus the
built app's `ebin`. `.gitignore` gains the build tree; the recipe is
the reproducible "build it" step.

The reference toolchain (Erlang, Elixir) is pinned in `mise.toml` --
the same lever ADR 0008 already uses to pin the OTP version for oracle
reproducibility. No silent toolchain drift: a version bump is a
deliberate `mise.toml` change with regenerated fixtures.

This decision is authored in chunk S0 and implemented in chunk D1.

## Consequences

- DREAM's version control stays scoped to DREAM's own code plus small
  committed test fixtures. No third-party bytecode, no version-coupled
  binary bloat.
- Running a real application requires the `mise`-pinned toolchain to be
  installed and the acceptance app to be built via the `just` recipe.
  This is the same prerequisite C BEAM users have (an OTP install on
  the path); it is documented in the acceptance harness.
- `dreamvm-code-server` takes on filesystem responsibility (lazy
  on-disk module resolution). The async file-read discipline already
  established for the G3 async loader (ADR 0002 note: sans-io applies
  to layers 4-6, not layer 7) extends to the path resolver.
- Differential oracles are unaffected: they continue to run against
  committed golden bytes, so reproducibility is preserved independent
  of the runtime code path.
- The build tree is gitignored, so a clean checkout cannot run the
  acceptance test until `just acceptance-fixtures` has run. This is an
  intentional trade: a reproducible build step over a rotting binary
  tree in VCS.
