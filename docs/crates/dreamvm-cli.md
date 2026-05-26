# dreamvm-cli

Status: not started
Milestone: v0.1
Layer: 8 (see `crates/xtask/src/main.rs::layer_map`)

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

- **`dreamvm-cli run [OPTIONS] <BEAM_FILE> <MODULE>:<FUNCTION>[/<ARITY>] [ARGS...]`**
  Load a `.beam` file and call the named export. v0.1 success criterion:
  `dreamvm-cli run factorial.beam factorial:fact/1 20` prints
  `2432902008176640000` and exits 0.
  Key flags:
  - `-L, --library-path <PATH>` (repeatable) -- extra `.beam` search dirs.
  - `--arg-format <FMT>` -- `erlang-term` (default) | `integer` | `binary` | `json`.
  - `--print-format <FMT>` -- `erlang` (default) | `json` | `binary` | `none`.
  - `--format <FMT>` -- error output format: `text` (default) | `json`.
  - `--no-banner`, `-v`/`-q`, `--log-format`, `--crashdump-path`.
  - `--pool`, `--reductions`, `--tenant`, `--jit` -- parsed but inert at v0.1;
    become load-bearing at their respective milestones.

- **`dreamvm-cli inspect <SUBCOMMAND>`**
  Analysis tools over module structure; do not run user code.
  - `inspect chunks <FILE>` -- list IFF chunks.
  - `inspect atoms <FILE>` -- dump the atom table.
  - `inspect ir <FILE> <FUN>/<ARITY>` -- dump DREAM IR for a function.

- **`dreamvm-cli --version`** -- print `dreamvm-cli 0.1.0`.
- **`dreamvm-cli --help`** -- print top-level help.

- **Term-literal arg parser** (internal; used by `run` with `--arg-format
  erlang-term`). Converts CLI positional args to `dreamvm_term::Term`.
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

- **Error reporting:** human-readable on stderr by default; structured
  JSON on stderr when `--format json`. Exit code always reflects the
  error class above.

- **Startup sequence** (`dreamvm-cli run`):
  1. Parse CLI args; resolve precedence: CLI > env > `dream.toml` > defaults.
  2. Init logging via `tracing-subscriber`.
  3. Print startup banner unless `--no-banner` / `$DREAM_NO_BANNER`.
  4. Delegate to `dreamvm::Vm` for load + call.
  5. Print result; exit with the appropriate code.

- **Startup banner** (example):
  ```
  DREAM 0.1.0 (commit abc1234)
  Built with rustc 1.88.0
  JIT: not available in v0.1
  ```

- **Crashdump output:** exit code 4 writes a CBOR crashdump (DREAM
  version, active config, structured error context) to `--crashdump-path`
  (default: cwd). Full process-state crashdumps are v0.4.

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
- **`--pool`, `--reductions`, `--tenant` taking effect** -- multiple
  pools land at v0.2; multi-tenancy at v0.5. Flags are parsed now to
  preserve forward compatibility.
- **`--jit` taking effect** -- Cranelift JIT lands at v0.4.
- **Full `dream.toml` loading** (`[vm]`, `[logging]`, `[crashdump]`
  sections) -- implemented when `dreamvm-config` lands at v0.5.

## Definition of done (v0.1)

- `dreamvm-cli run factorial.beam factorial:fact/1 20` prints
  `2432902008176640000` and exits 0.
- Exit codes 0-4 exercised in integration tests.
- `--version` prints `dreamvm-cli 0.1.0` and exits 0.
- `--help` prints usage and exits 0.
- `inspect chunks` and `inspect atoms` work against the factorial fixture.
- `inspect ir factorial.beam fact/1` dumps DREAM IR for `fact/1`.
- Term-literal parser handles integer, atom, list, and tuple inputs.
- `--format json` emits structured JSON on stderr for error cases.
- Integration tests via `assert_cmd` cover happy path + all four error
  exit codes. Live in `crates/dreamvm-cli/tests/`.
- Snapshot tests (`insta`) pin stdout/stderr shape for each subcommand.
- Cross-compiled and built clean on Linux x86_64.
- Scope doc bumped to `Status: ready` after release-readiness walk per
  ADR 0005.

## Performance budget

- **Cold startup:** < 50ms (process start to first output); measured by
  `hyperfine 'dreamvm-cli --version'`.
- **`run` end-to-end for `factorial(20)`:** < 100ms cold (process
  start + `.beam` load + execution); measured by `hyperfine
  'dreamvm-cli run factorial.beam factorial:fact/1 20'`.

Sub-millisecond startup is a post-v0.5 goal (needs a persistent VM
process or prewarmed state).

## Test strategy

- **Integration tests via `assert_cmd`:** real binary invocations
  against committed `.beam` fixtures in `crates/dreamvm-cli/tests/`.
  Cover happy path and all four error exit codes.
- **Snapshot tests (`insta`):** pinned stdout/stderr for `run`,
  `inspect chunks`, `inspect atoms`, `inspect ir`. Factorial result
  snapshot is the primary acceptance check.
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
- `tracing` / `tracing-subscriber` (workspace deps) -- logging init.
- `assert_cmd` (dev-dep) -- integration test harness.
- `insta` (dev-dep) -- snapshot tests for stdout/stderr.

## Open questions

- **Auto-suppress banner on non-TTY?** Piped output might silently
  include the banner. v0.1 always prints unless explicitly suppressed;
  revisit after first integration feedback.
- **`--format json` scope:** does it apply to `run` result output or
  only error diagnostics? At v0.1: errors only; `--print-format`
  controls result output. Worth validating the two-flag split is obvious
  to users before v0.2.
- **`inspect ir` output format:** v0.1 dumps `Debug`-formatted IR.
  Structured JSON for tooling integration is a reasonable v0.2
  follow-on; `--format json` plumbing should be wired for it.
