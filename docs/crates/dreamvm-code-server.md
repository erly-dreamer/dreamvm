# dreamvm-code-server

Status: ready
Milestone: v0.3; v0.4 (G3 async loader); post-v0.4 audit (on_load detection
  from Code chunk, not Attr chunk -- beam_asm.erl:113-122)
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
- `on_load` hook: detect the `on_load` function in a loaded module and expose
  `finish_after_on_load` for callers to commit or roll back the load. Detection
  reads the Code chunk, not the Attr chunk: OTP's compiler deletes the `on_load`
  key from the attributes (`beam_asm.erl:113`) and emits an `on_load`
  instruction immediately after the function's entry label
  (`beam_asm.erl:117-122`), which the loader recognises (`emu_load.c:1474-1478`).
  `CodeServer::on_load_function` mirrors C BEAM by returning the name of the
  function whose body carries that instruction. Actual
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
- [x] 48 unit tests + 2 oracle tests, all green (G3 adds 7 async_loader tests).
- [x] All workspace gates green (fmt, clippy, build, test, check-layers).
- [x] Async module loading: `async_loader::load_beam_file` using `tokio::fs::read`
  (G3 Item 1). Non-blocking path verified by 4 concurrent-load tests.
- [x] `code_change/3` callback wiring: `g3_code_change_test.erl` fixture exercises
  the full sys:suspend + sys:change_code + gen_server:system_code_change/4 +
  Module:code_change/3 chain end-to-end on DREAM (G3 Item 2).
- [ ] Core BIF set (code:load_file/1 etc.) wired to interpreter -- deferred to G1.
  Engineering reason: BIF dispatch requires the interpreter's BifTable surface;
  landing at G1 when the interpreter opcode expansion is done.
- [ ] Cluster-wide hot reload 2PC -- deferred to v0.5.
  Engineering reason: requires `dreamvm-distribution` multi-peer fan-out and a
  cluster-wide code_server coordination protocol. Neither exists at v0.4.
  See Open Questions below.
- [x] Scope doc at `Status: ready` with release-readiness checklist clean (Z3 walk).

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
- **Async loader tests** (G3): `load_beam_file_returns_correct_module_name`,
  `load_beam_file_error_on_nonexistent_path`, `concurrent_loads_all_succeed_and_are_independent`,
  `concurrent_loads_of_distinct_fixtures_return_correct_names`. Verify non-blocking
  I/O and concurrency properties of `async_loader::load_beam_file`.
- **code_change/3 end-to-end** (G3): `g3_code_change_fixture_lowers_to_ir` +
  `g3_code_change_full_lifecycle` in `dreamvm` (top-level VM). Exercises
  sys:suspend -> sys:change_code -> gen_server:system_code_change/4 ->
  Module:code_change/3 -> state verification.

## Runtime stance

Sync core (module registry, two-version tracking). Process-stack scanning
interfaces with `dreamvm-process` and `dreamvm-interp` via trait hooks. Layer-7
crate.

Async module loading is provided by `async_loader::load_beam_file` (G3):
`tokio::fs::read` wraps the `dreamvm-loader::parse_beam` call so the
scheduler thread is not blocked during hot reload I/O. The `CodeServer`
registry itself (`load_module`, soft/hard purge) remains synchronous;
only the file-read step is async per ADR 0002 (the sans-io discipline
applies to foundation layers 4-6, not layer 7).

## Dependencies (v0.4)

- `dreamvm-term` (path dep) -- `Term`, `AtomIndex`.
- `dreamvm-ir` (path dep) -- `Module` IR type (the parsed module representation).
- `dreamvm-process` (path dep) -- process-stack scanning hook; exit signaling.
- `dreamvm-bif-traits` (path dep) -- `BifTable` + `#[bif]` dispatch.
- `dreamvm-bif-macro` (proc-macro, compile-time only) -- `#[bif]` attribute.
- `tokio` (workspace dep, G3) -- async file I/O for `async_loader::load_beam_file`.

## Open questions

- **Cluster-wide hot reload 2PC** (deferred to v0.5):
  Cluster-wide `code_change/3` semantics require broadcasting a load request to
  all connected nodes, collecting acknowledgements, and committing or rolling back
  atomically. At v0.4 `dreamvm-distribution` has a single-peer connection model
  with no broadcast mechanism. The v0.5 headline (multi-node Phoenix LiveView
  cluster) will require this. Prerequisites: `dreamvm-distribution` multi-peer
  fan-out + `dreamvm-node` cluster coordinator + a 2PC state machine in this
  crate or a new `dreamvm-code-server-cluster` crate.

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

  `CodeServer::is_loaded` is an internal predicate that returns `bool`; it is
  deliberately NOT the OTP-faithful return shape. OTP's `code:is_loaded/1`
  returns `{file, Loaded} | false` where `Loaded` is the absolute `.beam` path,
  or the atom `preloaded`, or `cover_compiled` (`lib/kernel/src/code.erl:744-756`).
  Building that tuple is the `#[bif]` shim's responsibility when the BIF is
  wired at G1: the shim calls `is_loaded`, and on `true` wraps the loaded path
  (or `preloaded`) as `{file, _}`, passing `false` through unchanged. Keeping
  the registry a plain predicate avoids threading filename/path state below the
  BIF surface.

- **Boot-script format confirmation** (resolved):
  `erly-etf::decode_with_prefix` covers all ETF term shapes used in OTP `.boot`
  files (verified by the oracle test round-trip). The version byte (131) is
  present in `.boot` files written by `systools:make_boot/2`.
