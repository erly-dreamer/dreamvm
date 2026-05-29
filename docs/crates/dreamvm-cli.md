# dreamvm-cli

Status: ready
Milestone: v0.2 (routes through Vm::run_scheduled at C1)
Layer: 9 (see `crates/xtask/src/main.rs::layer_map`; moved from 8 -- post-mortem #7 restructure)

## What this crate is

The `dreamvm-cli` binary crate. Sits at the top of the v0.1 stack and
realizes the first-90-days success criterion: `dreamvm-cli run
factorial.beam factorial:fact/1 20` prints `2432902008176640000`. Ships
two subcommands at v0.1: `run` (load a `.beam` file and call an exported
function) and `inspect` (debug aid for module structure and IR). Later
milestones add `daemon` and `run-release` (v0.3), `crashdump` and
`trace` (v0.4), `migrate` and `cluster` (v0.5). This crate is the CLI
skin over the `dreamvm` library; it owns no VM logic itself.

## Scope

- **Binary target:** `dreamvm-cli` (hyphen, per ADR 0006).

- **`dreamvm-cli run [OPTIONS] <BEAM_OR_MODULE> <MODULE>:<FUNCTION>[/<ARITY>] [ARGS...]`**
  Load a `.beam` file and call the named export. v0.1 success criterion:
  `dreamvm-cli run factorial.beam factorial:fact/1 20` prints
  `2432902008176640000` and exits 0.

  v0.5 D1 (ADR 0010): the first positional may be a `.beam` file path **or a
  bare module name** resolved on the runtime code search path. Options:
  - `--pa <DIR>` (repeatable) -- prepend a code-path dir (BEAM `-pa`,
    `code:add_patha/1`; highest precedence).
  - `--pz <DIR>` (repeatable) -- append a code-path dir (BEAM `-pz`,
    `code:add_pathz/1`; lowest precedence).
  - `ERL_LIBS` env -- each `<lib>/<app>/ebin` joins the path between `-pa`
    and `-pz`, exactly as `erl` resolves it.

  An existing file wins; otherwise the argument's stem is treated as a module
  name and resolved via `code:which/1` semantics (first matching `ebin` on the
  path). Example: `dreamvm-cli run --pa build/ebin myapp myapp:start/0`.

- **`dreamvm-cli inspect <SUBCOMMAND>`**
  Analysis tools over module structure; do not run user code.
  - `inspect chunks <FILE>` -- list IFF chunks.
  - `inspect atoms <FILE>` -- dump the atom table.
  - `inspect ir <FILE> <FUN>/<ARITY>` -- dump DREAM IR for a function.

- **`dreamvm-cli crashdump <FILE>` (v0.5 Z2).** Read a DREAM CBOR crashdump
  and print it as pretty JSON (CBOR -> JSON). The model + writer + reader live
  in `dreamvm-logging::crashdump` (shared with the VM write side); the CLI side
  is the self-contained `crashdump_cmd` module (a `clap::Args` + `run`). Exit 0
  on success, 2 if the file is missing/unreadable, 3 if it is not a usable DREAM
  crashdump (bad magic / unsupported schema version / undecodable). **Z1 owns
  the broader CLI-growth surface** (daemon/node-runner, `cluster` subcommand,
  `dream.toml` loading, banner); Z2 wired only the one-variant + one-match-arm
  seam so the reader works today, and `crashdump_cmd` is structured to be
  absorbed into Z1's command reshape unchanged. See the Z2 subsection in
  `docs/crates/dreamvm-logging.md`.

- **`dreamvm-cli --version`** -- print the compiled-in package version
  and exit 0. Reports `dreamvm-cli 0.0.0` during development; becomes
  `dreamvm-cli 0.1.0` after the v0.1.0 tag lands (chunk C5 per
  `docs/process/plan.md`).
- **`dreamvm-cli --help`** -- print top-level help.

- **Term-literal arg parser** (internal; used by `run` with integer
  positional args). Converts CLI positional args to `dreamvm_term::Term`.
  v0.1 coverage: integers (`20`, `-1`), atoms (`ok`, `'My Atom'`), lists
  (`[1,2,3]`, `[]`), tuples (`{ok,42}`). Binary syntax (`<<...>>`)
  deferred to v0.2.

- **Exit codes:**

  | Code | Meaning |
  |------|---------|
  | 0    | Success; result printed. |
  | 1    | Runtime exception in the called function. |
  | 2    | Usage error: bad args, unknown subcommand, missing file. |
  | 3    | Load error: malformed `.beam`, missing module or export. |
  | 4    | Internal DREAM bug; structured diagnostic on stderr. |

- **Error reporting:** human-readable on stderr. Exit code always
  reflects the error class above.

- **Arg parser:** `clap` (workspace dep). Chosen over argh for its
  nested-subcommand ergonomics.

## Out of scope

### Out of domain

- **Embeddable library API** (`Vm::new`, `Vm::call`, config structs) --
  that surface belongs to `dreamvm`. `dreamvm-cli` is a CLI skin only.
- **Daemon mode** -- persistent long-lived node with dist connections;
  requires distribution protocol support. v0.3 deliverable.
- **Hot reload / migrate CLI** -- `dreamvm-cli reload` and `migrate`
  require `dreamvm-code-server` (v0.3) and the 2PC cluster protocol
  (v0.5).
- **OTP release mode** -- `run-release` reads `.boot`, `sys.config`,
  `vm.args` and bootstraps a supervisor tree. v0.3+ concern.
- **Config file schema and deserialisation** -- the `dream.toml` schema
  lives in a future `dreamvm-config` crate (v0.5); v0.1 reads env vars
  and CLI flags only.
- **`inspect daemon` / `inspect cluster`** -- inspect targets that
  require a live running node (v0.3) or cluster protocol (v0.5)
  belong to those milestones' CLI surfaces, not v0.1's.
- **`compile` subcommand** -- compilation is `erlc` / `elixirc` /
  `gleam`'s job. DREAM consumes `.beam` files produced by the
  canonical toolchains; it is not a compiler. Per
  `docs/stewardship/ecosystem-citizenship.md`.

### Deferred (with engineering reason)

- **Binary-literal arg parser (`<<...>>`)** -- requires a stable binary
  `Repr` variant in `dreamvm-term`. That variant is a placeholder at
  v0.1; full representation lands at v0.2 with `dreamvm-gc`. Coupling
  the CLI parser to an unstable layout is avoided.
- **Forward-compat flags (`--pool`, `--reductions`, `--tenant`, `--jit`,
  `--arg-format`, `--print-format`, `--format`,
  `--no-banner`, `-v`/`-q`, `--log-format`, `--crashdump-path`)** --
  the underlying features (multi-pool at v0.2, multi-tenancy at v0.5,
  JIT at v0.4, structured JSON errors at v0.5, logging at v0.5) do not
  exist yet. Parsing dead flags now would mislead users about current
  capabilities. These flags land when the features they configure land.
  (The code-path flags `--pa` / `--pz` -- BEAM's library-path lever -- landed
  at v0.5 D1; see the `run` scope above.)
- **Startup banner** -- banner output requires structured logging setup
  (`tracing-subscriber`) which lands with `dreamvm-logging` at v0.5.
- **`--format json` for error output** -- structured error JSON requires
  a stable error schema; deferred until `dreamvm-config` at v0.5 lands
  the JSON-emission helpers.
- **Snapshot tests (`insta`)** -- snapshot tests pin stdout/stderr
  shape; deferred until the CLI output format stabilizes (post-v0.2
  when daemon/release modes settle the output conventions).
- **Crashdump *reader*** -- landed in v0.5 Z2 (`crashdump` subcommand;
  CBOR -> JSON). The reader, model, and writer are in
  `dreamvm-logging::crashdump`. What remains deferred is the *live VM-state
  capture write path*: populating the process / scheduler / ETS / module /
  distribution sections needs introspection accessors on the owning crates and
  a capture site holding the live `Vm`. The recent-log section is captured
  today; the rest serialises absent/empty rather than fabricated. See the Z2
  subsection in `docs/crates/dreamvm-logging.md`.
- **Exit-code-4 integration test** -- exit 4 is reachable today only
  via an interpreter fault path that has no stable way to trigger from
  the CLI without a specially crafted corrupt `.beam`. At v0.1 there is
  no distinct internal-fault path that is both reachable and exercisable
  without a real internal bug. Exit codes 0-3 are exercised in
  integration tests; exit code 4 testing is deferred until a real
  internal-error path surfaces with a clean trigger.
- **Full `dream.toml` loading** (`[vm]`, `[logging]`, `[crashdump]`
  sections) -- implemented when `dreamvm-config` lands at v0.5.
- **ring.beam end-to-end correctness (v0.3 D1).** `ring.beam` runs via
  `dreamvm-cli run` but returns a Pid instead of the integer hop count.
  Root cause is a register-convention or receive-resume issue in the
  interpreter; tracked as the first v0.3 debug chunk. The v0.1 factorial
  success criterion is unaffected and verified correct via the v0.2
  scheduled path.

## Definition of done (v0.1)

- `dreamvm-cli run factorial.beam factorial:fact/1 20` prints
  `2432902008176640000` and exits 0.
- Exit codes 0-3 exercised in integration tests; exit code 4 reserved
  for internal DREAM bugs (no reachable path at v0.1; tested when a
  real internal-error path surfaces -- see Deferred above).
- `--version` prints the compiled-in package version and exits 0.
  Reports `0.0.0` during development; becomes `0.1.0` after the v0.1.0
  tag lands (chunk C5 per `docs/process/plan.md`).
- `--help` prints usage and exits 0.
- `inspect chunks` and `inspect atoms` work against the factorial fixture.
- `inspect ir factorial.beam factorial:fact/1` dumps DREAM IR for `fact/1`.
- Term-literal parser handles integer, atom, list, and tuple inputs.
- Integration tests via `assert_cmd` cover happy path + error exit codes
  0-3. Live in `crates/dreamvm-cli/tests/`.
- `#![forbid(unsafe_code)]` and `#![warn(missing_docs)]` in `main.rs`.
- Cross-compiled and built clean on Linux x86_64.
- Scope doc bumped to `Status: ready` after release-readiness walk per
  ADR 0005.

## Performance budget

- **Cold startup:** < 50ms (process start to first output);
  benchmark via `hyperfine 'dreamvm-cli --version'`.
- **`run` end-to-end for `factorial(20)`:** < 100ms cold (process
  start + `.beam` load + execution); benchmark via `hyperfine
  'dreamvm-cli run factorial.beam factorial:fact/1 20'`.

Numeric targets above are projections from the constituent-crate
cold-startup costs; not measured at v0.1 (no `hyperfine` baseline
committed). A measured baseline lands at v0.2 alongside the
`dreamvm-interp` criterion harness, when the per-instruction cost
shape is stable enough to make CLI-level wall-time targets
meaningful. Sub-millisecond startup is a post-v0.5 goal (needs a
persistent VM process or prewarmed state).

## Test strategy

- **Integration tests via `assert_cmd`:** real binary invocations
  against committed `.beam` fixtures in `crates/dreamvm-cli/tests/`.
  Cover happy path and error exit codes 0-3.
- **Arg parser unit tests:** inline; integer/atom/list/tuple round-
  trips; edge cases: `[]`, nested tuples, negative integers.
- **No differential testing at the CLI layer.** Correctness is
  validated in `dreamvm-interp`; CLI tests confirm binary wiring only.

## Runtime stance

Synchronous at v0.1. Per ADR 0002, the application tier is runtime-
agnostic; v0.1 `run` is a synchronous `Vm::call` with no async
boundary. v0.5+ daemon mode introduces an async runtime choice in this
crate; that decision is deferred to a follow-on ADR when daemon mode is
scoped.

## Dependencies

- `dreamvm` (workspace dep) -- `Vm`, `Term`, `VmError`.
- `clap` (workspace dep) -- arg parsing and subcommand dispatch.
- `dreamvm-code-server` (path dep, v0.5 D1) -- `CodePath` / `CodePathSources`
  for the `--pa` / `--pz` / `ERL_LIBS` code search path. Layer 7, downward.
- `dreamvm-atom-table`, `dreamvm-bif-erlang`, `dreamvm-interp`,
  `dreamvm-ir`, `dreamvm-loader`, `dreamvm-term` -- accessed directly
  by `inspect` subcommands (see Open questions).
- `assert_cmd` (dev-dep) -- integration test harness.

## Open questions

- **Should `Vm` expose `ModuleRepr`/`DreamModule` introspection methods
  so the CLI can depend only on `dreamvm`?** Currently `inspect`
  subcommands import lower crates directly (dreamvm-loader, dreamvm-ir,
  etc.). Surfacing introspection methods on `Vm` is a larger refactor
  that can land at v0.2. Trigger: v0.2 `dreamvm-mailbox` or v0.3
  `dreamvm-distribution` either way provides a forcing function to
  reconsider the `Vm` API.
- **`AtomTable::default()` per call in CLI helpers** -- `make_atom_term`
  and `format_term` each construct a fresh `AtomTable`. The `run`
  result display in particular uses a throwaway table separate from the
  `Vm`'s own table, meaning returned atoms resolve correctly only
  because `AtomIndex` carries the atom string inline. This is acceptable
  at v0.1 but should be revisited when `Vm` exposes an introspection
  surface at v0.2.
- **Duplicate `AtomLowerer` impl** -- `dreamvm-cli` duplicates the
  `IrAtomLowerer` adapter that exists as `TableLowerer` in `dreamvm`.
  The cleanest fix is hoisting the trait impl into `dreamvm-atom-table`
  itself; blocked on clarifying the layer rules (atom-table is layer 5;
  `AtomLowerer` lives in dreamvm-ir at layer 6). Note for v0.2.
- **`expect("atom table cap exceeded")` on user-supplied input** -- the
  cap is 1M atoms; exotic to hit from CLI args. Acceptable at v0.1. If
  CLI arg-parsing grows complex enough to plausibly fill the atom table,
  this should become a typed error. Note for v0.2.
- **`inspect ir` output format:** v0.1 dumps `Debug`-formatted IR.
  Structured JSON for tooling integration is a reasonable v0.2
  follow-on.
