# dreamvm-code-server

Status: in progress
Milestone: v0.3
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's equivalent of OTP's `erts_code_purger` and `code_server`: the runtime
module registry that implements the two-version module model, soft and hard purge
with process-stack scanning, the `on_load` hook protocol, and boot-script
interpretation. Every module loaded by DREAM is registered here; the code server
maintains the current (primary) and old (being purged) generations. When hot code
reload lands a new module version, the old version becomes the "old" generation
and the code server tracks which processes still have frames pointing into old code.
Soft purge waits for those processes to exit or yield; hard purge kills them. The
`on_load` callback (OTP's mechanism for module init before any code is visible) is
gated here before the module becomes callable.

### Design background

OTP's code server (`lib/kernel/src/code_server.erl`) manages module loading and
purge at the Erlang level; `erts_code_purger` (`erts/emulator/beam/code_ix.c`) is
the C-side that manages the code index (0, 1, 2 generations) and the staging area.
DREAM combines these into a single Rust crate at layer 7, above the interpreter
(which it must be able to query for "live frames pointing at old code").

The boot-script interpreter reads OTP's `.script` / `.boot` files (used by
`erl -boot`) to install the initial set of modules in a defined order. This is
required for Phoenix to start under DREAM via the standard OTP boot sequence.

## Scope

- Module registry: maps `AtomIndex` (module name) -> current `CodePtr`.
- Two-version model: current generation and old generation per module.
- Soft purge: waits for all processes to clear old-generation frames.
- Hard purge: kills processes with old-generation frames via exit signal.
- Process-stack scanning interface: asks `dreamvm-interp` / `dreamvm-process`
  for "does this process have a frame in old code?"
- `on_load` hook: detect the `on_load` attribute in a loaded module and expose
  `finish_after_on_load` for callers to commit or roll back the load. Actual
  hook execution (spawning a process to call the `on_load` function and awaiting
  the result) defers to G1 when `application:boot/1` integration drives the
  requirement. The failure-rollback semantics (restoring the previous version on
  `Fail`, leaving the module `undef` on a fresh-load `Fail`) are implemented and
  tested at v0.3.
- Boot-script interpreter: reads OTP `.boot` files to seed the initial module set.
- Core BIFs: `code:load_file/1`, `code:load_binary/3`, `code:purge/1`,
  `code:soft_purge/1`, `code:ensure_loaded/1`, `code:is_loaded/1`,
  `code:module_info/1-2`, `code:which/1`.
- Differential oracle entries for each BIF (ADR 0008).

## Out of scope

### Out of domain

- **Module bytecode parsing.** `dreamvm-loader` and `dreamvm-ir` own decoding;
  the code server receives a parsed `Module` value.
- **JIT compilation.** `dreamvm-jit-cranelift` (v0.4+) compiles modules;
  the code server stores and serves the compiled artifact.

### Deferred (with engineering reason)

- **Hot code reload across a cluster.** Requires `dreamvm-distribution` and
  cluster-wide coordination; deferred to v0.4. Engineering reason: single-node
  hot reload is the v0.3 target; cross-node reload requires the distribution
  layer to be stable.
- **Full `.boot` file compatibility.** v0.3 supports the minimal boot sequence
  for Phoenix startup. Full `.rel` / `.script` coverage defers to v0.4.
  Engineering reason: full coverage requires Mnesia and other apps not yet
  implemented.
- **`.app`, `sys.config`, `vm.args` parsers.** Deferred to G1 when
  `application:boot/1` integration drives the requirement. Engineering reason:
  no internal consumer yet at v0.3; adding parsers without an integration test
  produces dead code with no BEAM-compat oracle coverage.

## Definition of done

- [x] Module registry with two-version model functional.
- [x] Soft purge (process-stack scan + conservative proxy) implemented.
- [x] Hard purge (exit signal to old-code processes) implemented.
- [x] `on_load` hook detection and on_load failure/rollback semantics documented.
- [x] Boot-script interpreter: parse + interpret all instruction types.
- [x] `PurgerState` sub-module implementing the `erts_code_purger` protocol.
- [x] Differential oracle (13 entries in code_server_oracle.toml).
- [x] `gen-code-server-oracle` xtask wired in.
- [x] 41 unit tests + 2 oracle tests, all green.
- [x] All workspace gates green (fmt, clippy, build, test, check-layers).
- [ ] Core BIF set (code:load_file/1 etc.) wired to interpreter -- deferred to G1.
  Engineering reason: BIF dispatch requires the interpreter's BifTable surface;
  landing at G1 when the interpreter opcode expansion is done.
- [ ] Scope doc at `Status: ready` with release-readiness checklist clean -- deferred to Z3.

## Performance budget

- **Module lookup**: O(1) via `HashMap<AtomIndex, Arc<ModuleEntry>>`.
- **Soft purge scan**: O(n processes); acceptable for the hot-reload path.
- **Benchmarks**: criterion harness for module-lookup hot path.

## Test strategy

- **Differential oracle**: 16 entries in `tests/oracles/code_server_oracle.toml`
  against OTP 28.3, verified green by `cargo xtask gen-code-server-oracle`
  (4 spot-checks: `code:ensure_loaded/1`, `code:soft_purge/1` on absent module,
  boot ETF round-trip, `code:is_loaded/1`). Coverage: two-version model (fresh
  load, upgrade, not-purged), all boot-script instruction types (preLoaded,
  primLoad, progress, kernelProcess, apply, path, kernel_load_completed, stop,
  empty script), `on_load` attribute detection, soft purge, hard purge.
- **Oracle gap (v0.3 scope boundary)**: `code:load_file/1`, `code:load_binary/3`,
  `code:purge/1`, `code:which/1`, `code:module_info/1-2` have no oracle entries
  because these BIFs are not yet wired to the interpreter (engineering reason:
  BIF dispatch requires the interpreter's BifTable surface; deferred to G1 when
  the OTP behaviour acceptance chunk drives the requirement).
- **Constructed-input tests**: double-load, purge-before-load, on_load-failure.
- **Real fixtures**: Phoenix module loading sequence via `.beam` files.

## Runtime stance

Sync core (module registry, two-version tracking). Process-stack scanning
interfaces with `dreamvm-process` and `dreamvm-interp` via trait hooks. Layer-7
crate. No async at this layer per ADR 0002; the soft-purge wait loop runs on the
scheduler's coordination thread.

## Dependencies (v0.3)

- `dreamvm-term` (path dep) -- `Term`, `AtomIndex`.
- `dreamvm-ir` (path dep) -- `Module` IR type (the parsed module representation).
- `dreamvm-process` (path dep) -- process-stack scanning hook; exit signaling.
- `dreamvm-bif-traits` (path dep) -- `BifTable` + `#[bif]` dispatch.
- `dreamvm-bif-macro` (proc-macro, compile-time only) -- `#[bif]` attribute.

## Open questions

- **Process-stack scanning precision** (improved v0.3, full precision at v0.4):
  v0.3 uses `spawn_intent.module` as a conservative proxy: processes whose
  `spawn_intent` targets module M are treated as potentially running M's code.
  Comparison is by atom string (`AtomIndex::atom().as_str()`) so no AtomTable
  threading is required. The conservative gap: a process may have already
  returned from its spawn frame but still has `spawn_intent` set; soft_purge
  may over-block in that case. Full frame-level precision requires the
  interpreter to expose a "has frame in module X?" query (v0.4 concern).

- **Core BIF surface** (deferred to G1):
  `code:load_file/1`, `code:load_binary/3`, `code:purge/1`, `code:soft_purge/1`,
  `code:ensure_loaded/1`, `code:is_loaded/1`, `code:which/1` need wiring to the
  `BifTable` + interpreter via `#[bif]`. Deferred to G1 when the OTP behaviour
  acceptance chunk drives which BIFs are actually needed to boot gen_server /
  supervisor / application.

- **Boot-script format confirmation** (resolved):
  `erly-etf::decode_with_prefix` covers all ETF term shapes used in OTP `.boot`
  files (verified by the oracle test round-trip). The version byte (131) is
  present in `.boot` files written by `systools:make_boot/2`.
