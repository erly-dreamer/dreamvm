# dreamvm-code-server

Status: not started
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
- `on_load` hook: block all callers of a module until the hook completes.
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

## Definition of done

- [ ] Module registry with two-version model functional.
- [ ] Soft purge (process-stack scan + wait) implemented.
- [ ] Hard purge (exit signal to old-code processes) implemented.
- [ ] `on_load` hook protocol gated correctly.
- [ ] Boot-script interpreter for Phoenix startup sequence.
- [ ] Core BIF set passing the differential oracle.
- [ ] Scope doc at `Status: ready` with release-readiness checklist clean.
- [ ] All workspace gates green.

## Performance budget

- **Module lookup**: O(1) via `HashMap<AtomIndex, Arc<ModuleEntry>>`.
- **Soft purge scan**: O(n processes); acceptable for the hot-reload path.
- **Benchmarks**: criterion harness for module-lookup hot path.

## Test strategy

- **Differential oracle**: BIF return values and error semantics against pinned OTP.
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

- Does process-stack scanning require the interpreter to expose a "has frame in
  module X?" query, or does the process itself track which module version it is
  currently executing? Resolve at B-chunk start by examining `dreamvm-interp`'s
  call frame representation.
- Boot-script format: OTP `.boot` files are ETF-encoded `.script` terms. Confirm
  `erly-etf` covers the term shapes used in a standard Phoenix boot script before
  implementation.
