# dreamvm-code-server

Status: ready
Milestone: v0.3; v0.4 (G3 async loader); post-v0.4 audit (on_load detection
  from Code chunk, not Attr chunk -- beam_asm.erl:113-122); v0.5 D1 (runtime
  code search path + on-disk lazy loading + release-artifact ingestion;
  boot.rs migrated onto erly-boot-script -- ADR 0010); v0.5 D3 (`can_load`
  prepare-time purge-state probe + `rollback_to_old` reverse-swap for the
  cluster-reload rollback); v0.5 boot-substrate Phase 2 (scaffolding LANDED --
  `BootContext` trait/seam stays here; the live `.boot` executor (a `BootContext`
  impl that drives `Scheduler::ensure_module_loaded` / `Scheduler::spawn` /
  `Scheduler::run_one`) ships in `dreamvm-sched::boot_executor`. ADR 0012 made
  interpreted OTP `init` and `application_controller` the only boot path.)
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
- Soft purge: refuses (`false`) while any process holds a live frame in
  the old generation; drops the old generation (`remove_old`) otherwise.
- Hard purge: kills the processes the scan flags (`kill_pids_in_old`),
  then drops the old generation.
- Process-stack scanning: the live-frame decision is made by the
  interpreter-layer orchestrator (observability O4d), which fans a
  `check_process_code` `is_CP` frame scan out to every process and
  collects; the registry exposes only the decision-free `remove_old` /
  `kill_pids_in_old` primitives.
- `erts_internal:purge_module/2` two-phase surface: the direct-call BIF
  (`dreamvm-interp::dispatch::runtime_erts_internal`) keys every op off
  the registry's old-generation state -- C BEAM's `modp->old.code_hdr`
  check. `prepare`/`prepare_on_load` report `has_old_code`;
  `complete` runs `remove_old` (reporting whether there was one);
  `abort` leaves the old generation in place (reports `false`). DREAM's
  `code:soft_purge/1` / `code:purge/1` do NOT route through this BIF
  (the interpreter orchestrator above intercepts them directly), so this
  is the surface for direct callers; the registry's `has_old_code` /
  `remove_old` are the load-bearing primitives.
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
- NIF-package interception metadata (`nif_interception`): DREAM's built-ins and
  declarations submitted by linked native crates share one lookup. Each entry
  names the package, wrapper modules, library basename, load response, native
  crate, and verified version range. `load_nif/2` reads it by basename;
  `load_module` logs and records the package for `dreamvm:native_info`, then
  warns if a comparable wrapper version is outside the declared range.
  Duplicate packages, modules, and basenames fail when `CodeServer` starts.
- Boot-script interpreter: reads OTP `.boot` files to seed the initial module
  set. The ETF decode + closed-set instruction grammar is **consumed from
  `erly-boot-script`** (ADR 0010); `boot.rs` is the DREAM-side projection +
  interpreter (`BootContext`), no longer a hand-rolled ETF parser. The invented
  `Stop` variant (no `eval_script/2` clause in OTP) was dropped in the
  migration.
- **Boot-script *executor* (the OTP application-controller path, ADR 0012;
  scaffolding LANDED at v0.5 Phase 2 -- the `BootContext` trait/seam ships
  here, the live impl ships in `dreamvm-sched::boot_executor`).** Beyond
  seeding the initial module set, the executor
  drives the *full* OTP bootstrap the way `erl -boot` does: it walks the
  release `.boot` instruction stream (`preLoaded` / `primLoad` /
  `kernelProcess` / `apply` / `path` / `kernel_load_completed`), lazy-loads each
  named module off the on-disk code path (above), spawns the kernel processes,
  and runs the `apply` directives that start `init` and the real OTP
  `application_controller`. Once those are the real OTP modules running in the
  interpreter, `ensure_all_started(:kernel)` through
  `application:start(:phoenix)` are ordinary interpreted calls -- DREAM hosts the
  BEAM, it does not reimplement the controller. This is the v0.5 headline boot
  driver (ADR 0012 made the OTP path canonical). The parser stays
  `erly-boot-script`; this crate owns the parsed boot-script projection and the
  `BootContext` seam. The *side-effecting executor* (the walk that loads + spawns
  + applies) lives in `dreamvm-sched::boot_executor` -- it needs
  `Scheduler::ensure_module_loaded` / `spawn` / `run_one`, which are above this
  layer-7 crate.
- **Boot path is canonical (ADR 0012).** The OTP `.boot` executor loads and
  spawns interpreted `init` and `application_controller`; there is no runtime
  controller selector. The live boot config carries only `start_apps` and
  `boot_mode` (`dreamvm-config::vm_config`). The retired standalone Rust
  controller path is preserved on the `rust-ac` branch; a revival needs a
  fresh ADR.
- **Runtime code search path** (`code_path.rs`, v0.5 D1 + v0.6 cs-1, ADR 0010):
  a real on-disk resolver. `CodePath` holds an ordered list of `ebin` dirs;
  `which(module)` returns the first `<dir>/<module>.beam` that exists
  (`code:which/1` -> `where_is_file/2`); `get_path` / `add_patha` (prepend) /
  `add_pathz` (append) / `add_paths` / `set_path` mirror `code.erl`.
  `CodePath::from_sources` assembles the BEAM-faithful precedence:
  `-pa` ++ `ERL_LIBS`(`*/ebin`) ++ `dream.toml [code] paths` ++ `.boot {path}`
  ++ `-pz` (`code_server.erl::add_loader_path/2`). `ERL_LIBS` entries expand to
  their `<app>/ebin` children (`get_user_lib_dirs_1/1`).
  **`.ez` archive support (v0.6 cs-1):** `code_path` entries that are or contain
  a `.ez` component are transparently resolved through `ez_archive`. Two forms:
  (a) direct `.ez` file as a path entry -- scans top-level subdirs for
  `<dir>/ebin/<module>.beam`; (b) virtual path `<archive>.ez/<app>/ebin` --
  splits at the `.ez` boundary and reads from the archive. Both match OTP's
  `code_server.erl::archive_extension/0` + `erl_prim_loader::archive_split/3`
  semantics. `CodePath::read_module_bytes` is the read primitive (replaces
  `std::fs::read` for callers that may encounter archive-backed paths).
  OTP reference: `init:archive_extension/0`, `erl_prim_loader.erl:1509-1553`.
- **Embedded archive registry** (`embedded`, `application_bundle`, and
  `runtime_bundle` modules, `EmbeddedArchive`, `ApplicationBundle`,
  `RuntimeBundle`): `CodePath` owns an ordered registry
  of immutable in-memory ZIP handles. OTP and Elixir runtime archives retain
  their existing virtual roots and path precedence; assembled applications add
  one virtual `<name>-<version>/ebin` entry without hard-coding another archive
  slot into `CodePath`. Archive absence falls through to the filesystem.
  `RuntimeBundle` binds `minimal`, `otp`, or `elixir` selection, runtime
  archives, and application payloads into one immutable per-VM handle.
  OTP and Elixir byte constructors are fallible: they eagerly reject malformed
  ZIPs, non-normalized or duplicate paths, non-file entries, and archives with
  no `lib/<application>/ebin/<file>` payload. Construction from compiled-in
  `EmbeddedArchive` handles applies the same validation. `EmbeddedArchive::sha256`
  hashes the exact compressed bytes so generated build provenance and `doctor`
  can agree without repacking the archive.
  `validate_application_archive` exposes the application check without
  retaining the bytes; `dreamvm-build` uses it after deterministic packing,
  while `EmbeddedApplication` uses it before installing an archive.
  A self-contained OTP `lib/` tree therefore remains served from an in-memory
  deflate ZIP blob, so a `dreamvm` binary
  built with the `embedded-otp` feature boots with no OTP install on disk. The
  blob is presented as a *virtual OTP root* (`EMBEDDED_OTP_ROOT =
  "/__dream_embedded_otp__"`): code-path entries under that prefix
  (`<root>/lib/<app>-<vsn>/ebin`) resolve their `.beam`/`.app` bytes from the
  blob, named-boot scripts from `<root>/bin/*.boot`, and so every existing
  resolution path (`which`, `read_module_bytes`, `where_is_file`, the
  boot-script `$ROOT` expansion, `erl_prim_loader:list_dir/read_file/get_file`)
  works unchanged against it. Registered on a `CodePath` via
  `add_embedded_archive`.
  Same in-memory-ZIP pattern as the escript primary archive. The CLI's
  `build.rs` packs the blob at build time; the runtime decompresses each module
  lazily on first reference (no pre-parsed IR cache -- boot is dominated by the
  interpreted sequence, not parsing).
  The blob also carries each app's `include/**` (`-include_lib` headers) and
  `priv/**` data (excluding native NIF libs), so `erlc -include_lib(...)`
  (epp's `file:open` of a header, resolved via `code:lib_dir(App)`) and
  `code:priv_dir(App)` reads work from the embedded set. Header `file:open`s
  are non-raw (epp drives the result via `io:request`, which needs a
  `file_io_server` device pid, not a raw fd), so the interp materialises the
  embedded bytes to a temp file and lets the normal device-open path run; the
  whole-file `file:read_file`/`erl_prim_loader:read_file`/`get_file` reads are
  served directly from the blob. File metadata is also served from the archive
  for `read_file_info`, `read_link_info`, and the loader facade. Bundles reject
  symlinks, so archive stat and lstat describe the same regular file or
  directory. See `dreamvm-interp::try_intercept_embedded_file`.
  Application archives carry a canonical `.dreamvm/index` binding explicit
  manifest name/version to every normalized file path, size, mode, and SHA-256.
  Construction rejects malformed/duplicate paths, non-canonical indexes,
  `.app` identity disagreement, payload tampering, an `.app` above 1 MiB, more
  than 16,384 entries, other entries above 128 MiB, or more than 512 MiB
  uncompressed total. Validation
  eagerly inflates and hashes that bounded payload once; subsequent module and
  resource reads use the archive's lazy lookup path. `EmbeddedArchive::metadata`
  also describes regular files and explicit or implied directories without
  inflating their contents. It exposes only the stable archive facts needed by
  the BEAM file facade: uncompressed size, kind, and normalized POSIX-style
  mode.
- **Lazy on-disk loading** (`CodeServer::ensure_loaded`, v0.5 D1): `code:
  ensure_loaded/1`. Short-circuits if already loaded; else resolves via the
  code path (including `.ez` archive entries), reads + parses
  (`dreamvm_loader::parse_beam`), lowers to IR via a caller-supplied closure
  (the VM threads its atom table + BIF resolver), and registers in the
  two-version model. Records the resolved path in `ModuleEntry::source_path`
  for `code:is_loaded/1` path reporting. A miss is `CodeServerError::NoFile`
  (OTP `{error, nofile}`).
- **Loaded-filename term fidelity** (`ModuleEntry::source_path:
  Option<LoadedFilename>`): OTP's `loaded_filename()` is `file:filename() |
  'cover_compiled' | 'preloaded'` and is stored *verbatim* in `?moddb`, so
  `code:which/1` / `code:is_loaded/1` / `code:all_loaded/0` surface it with its
  original term type. `LoadedFilename::{Path, Atom}` preserves the charlist-vs-
  atom distinction; `set_loaded_filename` records an atom filename unchanged.
  Without this, `code:load_binary(Mod, cover_compiled, Bin)` -- exactly how the
  `cover` tool loads instrumented modules (`lib/tools/src/cover.erl` `?TAG`) --
  coerced the atom to a charlist, so `code:which(Mod) =:= cover_compiled`
  failed and `cover:modules/0` / `cover:is_compiled/1` dropped every compiled
  module. `code:module_status/1` honours OTP's `cover_compiled` branch
  (file-on-path => `modified`, else `removed`).
- **Release-artifact ingestion** (`artifacts.rs`, v0.5 D1, ADR 0010): `.app` /
  `.app.src` via `erly-app-resource`, `sys.config` / `vm.args` via
  `erly-config`. Re-exported as DREAM-side entry points; `vm_args_code_dirs`
  projects a parsed `vm.args` into `-pa` / `-pz` code-path dirs. DREAM consumes
  erly's parsers; it does not reimplement them.
- **Cluster-reload registry support** (v0.5 D3): `can_load(name)` -- the pure
  purge-state predicate (`old` slot free) the `dreamvm-code-server-cluster`
  coordinator queries at *prepare* time so a `prepared` vote implies the per-node
  commit can install (closing D2's commit-time `NotPurged` hole). `rollback_to_old
  (name)` -- the reverse swap: re-promote `old` -> `curr`, discarding the current
  generation, returning `RollbackResult::{RolledBack, NoPriorGeneration}`. It
  reuses the same restore mechanic as the `on_load` Keep=false rollback; a
  `NoPriorGeneration` (nothing to revert to) leaves the registry untouched so the
  caller can fail loud rather than silently corrupt.
- Core BIFs: `code:load_file/1`, `code:load_binary/3`, `code:purge/1`,
  `code:soft_purge/1`, `code:ensure_loaded/1`, `code:is_loaded/1`,
  `code:module_info/1-2`, `code:which/1`, `code:root_dir/0`, `code:lib_dir/0`,
  `code:delete/1`, `code:atomic_load/1`, `erlang:check_old_code/1`.
- Module-management surface (DREAM-native `dispatch_code_bif` intercept --
  the answer when no OTP `code_server` gen_server is running, e.g. `dreamvm run`
  / a bare `Scheduler`): `code:is_sticky/1`, `code:stick_dir/1`,
  `code:unstick_dir/1`, `code:del_path/1`, `code:set_path/1,2`,
  `code:modified_modules/0`, `code:compiler_dir/0`. Each mirrors the OTP 29.0.1
  contract: `is_sticky/1` is `module_loaded(M) andalso sticky-flag-set`
  (sticky tracked per-module in `CodeServer::sticky_modules`, OTP's `?moddb`
  `{sticky, M}` records); `stick_dir/1` / `unstick_dir/1` list the dir's
  `.beam` files and set/clear the per-module flag, returning `ok` or the bare
  atom `error` on a missing dir (OTP's raw `erl_prim_loader:list_dir/1`
  failure); `del_path/1` removes a path entry by app-name (atom) or exact dir
  (charlist), returning `true | false`; `set_path/1,2` replaces the path,
  returning `true` or `{error, bad_directory}` for a bad element (non-list arg
  -> `function_clause`); `modified_modules/0` is
  `[M || {M, modified} <- module_status()]`; `compiler_dir/0` resolves the
  `compiler` app's dir on the path (OTP's `""` when absent). Bound: sticky
  flags are NOT enforced at *load* time (a `code:load_*` of a module in a
  sticky directory is not refused with `sticky_directory`); the kernel boot
  path loads kernel/stdlib modules that OTP ships sticky, so enforcing it would
  need the boot path to unstick first. The observable query + stick/unstick
  surface is faithful; load-time enforcement is deferred with that reason.
- Differential oracle entries for each BIF (ADR 0008).

## Out of scope

### Out of domain

- **Module bytecode parsing.** `dreamvm-loader` and `dreamvm-ir` own decoding;
  the code server receives a parsed `Module` value.
- **JIT compilation.** `dreamvm-jit-cranelift` (v0.4+) compiles modules;
  the code server stores and serves the compiled artifact.

### Deferred (with engineering reason)

- **Hot code reload across a cluster.** Landed at v0.5 D2 in a *separate*
  layer-9 crate, `dreamvm-code-server-cluster` (see its scope doc): a 2PC
  coordinator (prepare/commit/abort + bounded-prepare self-abort) that gossips
  via the C3 broadcast fan-out, stages the candidate, and on commit calls THIS
  crate's two-version `CodeServer::load_module` swap + drives the G3
  `code_change/3` chain cluster-wide. The coordination lives at L9 (it needs
  `dreamvm-node`'s transport + nodedown); this crate stays the L7 registry it
  commits into. NOT in this crate by design -- the 2PC is transport-aware
  orchestration, the registry is pure two-version state.
- **Full `.boot` file compatibility.** v0.3 supports the minimal boot sequence
  for Phoenix startup. Full `.rel` / `.script` coverage defers to v0.4.
  Engineering reason: full coverage requires Mnesia and other apps not yet
  implemented.
- **Full `.boot` `{path, [Dir]}` variable resolution.** `$ROOT` / `$<Var>`
  placeholders in boot-script `path` entries are surfaced verbatim by
  `BootScript::path_dirs`; OTP's `init.erl::patch_path` resolution of those
  placeholders is deferred (erly-boot-script defers it too -- see its
  path-variable note). Engineering reason: the resolution rules are
  emulator-version-sensitive and no acceptance path needs the variable form
  yet (the mise OTP install supplies absolute `ebin` dirs).

## Definition of done

- [x] Module registry with two-version model functional.
- [x] Soft purge correct via a REAL per-process live-frame scan
  (observability O4d): the prior `spawn_intent` proxy (a FALSE NEGATIVE)
  is deleted. The live-frame decision is self-served at the interpreter
  layer (`dreamvm-interp`'s `try_purge_orchestrate` fans a
  `check_process_code` `is_CP` frame scan out to every process and
  collects); the registry exposes only the decision-free `remove_old`
  primitive. `soft_purge` refuses (`false`) iff any process holds a live
  frame in the old instance -- proven by `purge_live_frame_oracle.rs`
  (the Phoenix-rolling-reload correctness fixture).
- [x] Hard purge: the orchestrator drives `kill_pids_in_old` over the
  REAL holder set the scan returns (exit signal to old-code processes).
- [x] `on_load` hook detection and on_load failure/rollback semantics documented.
- [x] Boot-script interpreter: parse + interpret all instruction types.
- [x] `PurgerState` sub-module: retains the `erts_code_purger`
  on_load-finish protocol (`finish_after_on_load`); `purge` / `soft_purge`
  moved to the interpreter-layer orchestrator (O4d).
- [x] Differential oracle (16 entries in code_server_oracle.toml, OTP 29.0.1).
- [x] `gen-code-server-oracle` xtask wired in.
- [x] 65 lib unit tests + 2 oracle tests, all green (G3 adds 7 async_loader
  tests; D3 adds 6 `can_load` / `rollback_to_old` tests).
- [x] All workspace gates green (fmt, clippy, build, test, check-layers).
- [x] Async module loading: `async_loader::load_beam_file` using `tokio::fs::read`
  (G3 Item 1). Non-blocking path verified by 4 concurrent-load tests.
- [x] `code_change/3` callback wiring: `g3_code_change_test.erl` fixture exercises
  the full sys:suspend + sys:change_code + gen_server:system_code_change/4 +
  Module:code_change/3 chain end-to-end on DREAM (G3 Item 2).
- [x] Runtime code search path (v0.5 D1, ADR 0010): `code_path::CodePath` with
  `which` / `get_path` / `add_patha` / `add_pathz` / `add_paths` / `set_path`
  and BEAM-faithful `from_sources` precedence (`-pa` / `ERL_LIBS` / `dream.toml`
  / `.boot {path}` / `-pz`). Verified by `code_path` unit tests + the
  `on_disk_loading` integration test, which loads a real OTP stdlib module
  (`lists`) from the mise OTP `ebin` on disk -- NOT a committed fixture.
- [x] Lazy on-disk loading (v0.5 D1): `CodeServer::ensure_loaded` resolves +
  reads + parses + lowers + registers; `NoFile` on a miss.
- [x] `boot.rs` migrated onto `erly-boot-script` (v0.5 D1): ~330 lines of
  hand-rolled ETF parsing deleted; the typed projection + interpreter remain.
  Boot `{path}` directives feed the code path via `BootScript::path_dirs`.
- [x] Release-artifact ingestion (v0.5 D1): `.app` via `erly-app-resource`,
  `sys.config` / `vm.args` via `erly-config`; `vm_args_code_dirs` projects
  `-pa` / `-pz` from a parsed `vm.args`.
- [x] Core BIF set (`code:ensure_loaded/1`, `load_file/1`, `which/1`,
  `get_path/0`, `add_path/1`, `add_patha/1`, `add_pathz/1`, `add_paths/1`,
  `lib_dir/0-2`, `priv_dir/1`, `is_loaded/1`, `root_dir/0`, `purge/1`,
  `soft_purge/1`, `delete/1`, `load_binary/3`, `atomic_load/1`) wired to the
  interpreter (v0.5 D1b; extended v0.6). Not via the `#[bif]` table -- these
  need the scheduler-owned `CodeServer` + `CodePath`, which the pure
  `BifFn(&[Term]) -> Term` surface cannot reach -- but as a native
  dispatch-loop interception (`dreamvm-interp::dispatch_code_bif`), the same
  shape as the `ets:*` and `application_controller:*` interceptions. The two
  halves (`CodeServer`, `CodePath`) thread into `ProcessBifCtx`; the scheduler
  passes `Some(&mut self.code_server)` / `Some(&mut self.code_path)`. Loads
  land in the registry; the interpreter `module_table` is mirrored lazily by
  the auto-load hook on the module's first cross-module call (the registry is
  authoritative). `erlang:check_old_code/1` is also wired (in
  `dispatch_erlang_runtime_bif`) and queries the `CodeServer` entry for the
  old-generation slot directly.
- [x] **On-demand auto-load hook (v0.5 D1b -- the headline).** A cross-module
  call/apply that misses the dispatch table makes the interpreter signal
  `InterpError::ModuleNotLoaded { module, resume_ip }`; the scheduler's
  `Scheduler::ensure_module_loaded` resolves the `.beam` on the `CodePath`,
  loads + registers it in both the `CodeServer` and the interpreter
  `module_table`, then re-runs the slot at `resume_ip`. On `NoFile` it arms the
  process's `failed_autoload` hint and re-runs so the dispatch raises a real
  `undef` (no infinite load/retry loop). This mirrors OTP's
  `error_handler:undefined_function/3` -> `code:ensure_loaded/1`. The decisive
  proof is `dreamvm-sched/tests/autoload_code_path.rs`: a caller (the only
  registered module) cross-module-calls an unloaded callee compiled with the
  mise OTP `erlc` and on the code path; it resolves on demand and runs. The
  test matrix covers EVERY dispatch path -- `CallExt`, `CallExtOnly` (tail),
  `apply/3`, `apply_last`, and `apply_fun` (a closure body) -- so a regression
  on any one is visible.
  - **`apply_fun` re-entry (the non-preemptible path).** A closure body run by a
    HO BIF (`lists:map`/`foreach`/`foldl`, supervisor child-start funs, proc_lib
    spawns) executes in `apply_fun_inner`'s recursive `dispatch_loop` with
    `preemptible = false` -- it CANNOT do a scheduler round-trip to satisfy a
    `ModuleNotLoaded` signal. So `apply_fun_inner` loads the missing module
    INLINE (the synchronous `inline_load_module`, the in-interp twin of
    `ensure_module_loaded`), splices it into both module tables, and re-enters
    the loop at `resume_ip` -- the closure-body register/stack state is
    preserved on the process across the return. Before this fix the
    `ModuleNotLoaded` signal was mis-promoted to a synthetic
    `apply_fun_interp_fault` (the process died instead of loading).
  - **Present-module/missing-export -> catchable `undef` (not a VM crash).** A
    cross-module call to a LOADED module that lacks the export now raises a
    catchable `error:undef` (OTP raises undef after a successful `ensure_loaded`
    when the MFA is not exported), routed through the process's own catch
    machinery -- not `InterpError::UnsupportedInstruction`, which the scheduler
    `panic!`s on (a VM crash). D1b made this path hot: an optional-callback /
    `function_exported`-style miss right after an auto-load.
  - **apply_fun barrier tail-exit fix.** The `APPLY_FUN_RETURN_SENTINEL` barrier
    was only honoured by the `Return` opcode; a closure whose final action is a
    TAIL call (`fun(N) -> put(k, f(N)) end`, whose `put/2` lowers to
    `call_ext_only`) popped the sentinel at a tail-pop site that loaded its
    `usize::MAX` return_ip as the next IP. A `tail_return!` macro now centralises
    the sentinel-aware tail pop across all tail-exit sites.
- [x] Cluster-wide hot reload 2PC -- landed at v0.5 D2 in the separate L9 crate
  `dreamvm-code-server-cluster` (its own scope doc). That crate's `ClusterReload`
  state machine stages the candidate and, on commit, calls this crate's
  two-version `CodeServer::load_module` swap and drives the G3 `code_change/3`
  chain cluster-wide. The prerequisites it named (multi-peer fan-out
  `DreamNode::broadcast` / `send_reg` from C3, nodedown abort from C4) all
  landed at v0.5.
- [x] Cluster-reload registry support (v0.5 D3): `can_load` (prepare-time
  purge-state probe) + `rollback_to_old` (reverse swap,
  `RollbackResult::{RolledBack, NoPriorGeneration}`). 6 unit tests cover the
  unregistered / curr-only / both-slots-occupied probe and the
  re-promote / no-prior-generation / unregistered rollback paths.
- [x] `.ez` archive loading (v0.6 cs-1): `ez_archive` module handles both direct
  `.ez` code-path entries and OTP-style virtual paths (`<archive>.ez/<app>/ebin`).
  `CodePath::read_module_bytes` replaces bare `std::fs::read` for archive-aware
  resolution. `CodePath::which` detects and confirms archive entries. 3 integration
  tests (direct `.ez`, virtual subpath, `ensure_loaded` end-to-end) green. zip
  0.6 (deflate-only) added to workspace.
- [x] `code:is_loaded/1` OTP-faithful path (v0.6 cs-3): `ModuleEntry::source_path`
  records the resolved filesystem path at `ensure_loaded` time. BIF dispatch
  returns `{file, AbsPath}` for disk-loaded modules and `{file, preloaded}` for
  in-memory modules. Previously returned `{file, ModuleNameCharlist}` (best-effort).
- [x] Scope doc at `Status: ready` with release-readiness checklist clean (Z3 walk).

## Performance budget

- **Module lookup**: O(1) via `HashMap<AtomIndex, Arc<ModuleEntry>>`.
- **Soft purge scan**: O(n processes); acceptable for the hot-reload path.
- **Benchmarks**: criterion harness for module-lookup hot path.

## Test strategy

- **Differential oracle**: 16 entries in `tests/oracles/code_server_oracle.toml`
  against OTP 29.0.1 (the `mise.toml`-pinned toolchain), verified green by
  `cargo xtask gen-code-server-oracle` (4 spot-checks: `code:ensure_loaded/1`,
  `code:soft_purge/1` on absent module, boot ETF round-trip, `code:is_loaded/1`).
  Coverage: two-version model (fresh load, upgrade, not-purged), the boot-script
  instruction types (preLoaded, primLoad, progress, kernelProcess, apply, path,
  kernel_load_completed, empty script), `on_load` attribute detection, soft
  purge, hard purge.
- **Oracle gap**: `code:load_file/1`, `code:load_binary/3`, `code:purge/1`,
  `code:which/1`, `code:module_info/1-2` have no oracle entries. These BIFs ARE
  now wired to the interpreter (`dispatch_code_bif`, v0.5 D1b + v0.6); the
  remaining gap is oracle coverage, not wiring. The two-version-model entries the
  oracle does carry are DREAM-internal (the `gen-code-server-oracle` xtask spot-
  checks the OTP-observable subset live); extending the row set to these dispatch
  BIFs is a coverage follow-on, not a scope boundary.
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
- **On-disk loading** (D1, `tests/on_disk_loading.rs`): the heart of the chunk.
  `loads_a_real_otp_module_from_disk_via_the_code_path` builds a `CodePath`
  from the mise OTP `lib` (treated as `ERL_LIBS`), resolves `lists` via
  `which` (asserting the resolved path lives under the OTP install, not in
  the repo), and loads it through `ensure_loaded` -- proving real lazy
  on-disk loading end to end. `pa_dir_takes_precedence_and_loads_from_there`
  proves `-pa` resolution; `ensure_loaded_reports_nofile_for_unresolvable_module`
  proves the `NoFile` path. Skips cleanly if the pinned OTP is not installed.
  `code_path` unit tests cover precedence assembly, `which` first-match, and
  `ERL_LIBS` `*/ebin` expansion. The committed-fixture differential oracles are
  unchanged (they continue to drive the opcode/differential discipline).

## Runtime stance

Sync core (module registry, two-version tracking). The purge live-frame
scan is self-served at the interpreter layer (observability O4d); the
registry exposes the decision-free `remove_old` / `kill_pids_in_old`
primitives the orchestrator drives. Layer-7 crate.

Async module loading is provided by `async_loader::load_beam_file` (G3):
`tokio::fs::read` wraps the `dreamvm-loader::parse_beam` call so the
scheduler thread is not blocked during hot reload I/O. The `CodeServer`
registry itself (`load_module`, soft/hard purge) remains synchronous;
only the file-read step is async per ADR 0002 (the sans-io discipline
applies to foundation layers 4-6, not layer 7).

## Concurrency model (multi-scheduler, ADR 0014) -- verified safe

Under the N-thread multi-scheduler runtime, the runtime module registry is
read on the cross-module-dispatch hot path from every scheduler thread and
mutated by load / purge / rollback. That access is concurrency-safe; the
mechanism, verified end to end during the "module-table cache + concurrent
registry safety" backlog assessment, is:

- **`CodeServer` carries no interior mutability.** It is a plain
  `HashMap<Atom, ModuleEntry>` of `Arc<DreamModule>` / `Arc<ModuleRepr>`
  generations. It is shared across the N scheduler threads as a single
  `Arc<Mutex<CodeServer>>` on the shared `Arc<Environment>`
  (`Environment::code_server`). The mutex serialises every write -- load,
  upgrade, `remove_old`, `rollback_to_old`, `finish_after_on_load` -- mirroring
  OTP's global staging model where code loading flips one active code index
  (`code_ix.h`). The mutex is held only for the operation, never across a
  scheduler slot, and is touched only on the load/purge slow path
  (`run_loop/module_load.rs`, the auto-load + reload BIFs), never per dispatch.

- **The hot dispatch path does not touch the code-server mutex.** Cross-module
  MFA resolution goes through `Environment::modules`, a
  `RwLock<ModuleRegistry>` whose payload is an
  `Arc<HashMap<AtomIndex, Arc<DreamModule>>>`. Each scheduler slot takes the
  read lock once, `Arc::clone`s the inner map (a refcount bump), drops the lock,
  and runs the entire slot lock-free against that private snapshot
  (`run_loop/mod.rs`'s `ProcessBifCtx { module_table: ... }`). A load installs
  via copy-on-write: `ModuleRegistry::register` builds a new `HashMap` and swaps
  the `Arc` under the write lock, held for microseconds -- the OTP active-code-
  index flip. Readers never block readers; in-flight snapshots keep the old map.
  Per-MFA resolution within a module is itself O(1) via the module's own
  `function_index` cache (`DreamModule::resolve_function`), so module lookup is
  one lock-free hash probe on the snapshot followed by one cached entry probe.
  **No module-resolution cache is needed** -- the snapshot read is already
  lock-free and O(1); a cache would only add an invalidation hazard for no
  measurable gain.

- **Two-version purge composes with the lock-free reads -- no UAF.** An
  executing frame holds its own `Arc<DreamModule>` (snapshotted at dispatch
  time). A concurrent purge that drops `entry.old` (or a reload that swaps the
  registry's `Arc`) only releases the *registry's* reference; the module's
  storage stays alive until the last live frame drops its `Arc`. This is exactly
  the contract the R-series live-frame scan relies on: `soft_purge` refuses while
  a process holds a live old frame (the interpreter-layer O4d `check_process_code`
  scan), and `remove_old` runs only after the scan clears, so a thread can never
  free code another thread is still running.

- **`Send + Sync` by construction.** Every field is `Send + Sync`
  (`Arc<HashMap<.., Arc<DreamModule>>>`, `Arc<ExportRegistry>`, `Arc<Mutex<..>>`),
  so the shared `Arc<Environment>` is `Send + Sync` with no `unsafe impl`. No
  `unsafe` is used anywhere on this path.

Proven by `dreamvm-sched`'s `module_registry_concurrent.rs`: four reader
threads snapshotting + resolving while a writer hot-reloads the same module in a
tight loop never tear or free a module under a reader, and a snapshot taken
before a swap keeps pinning its own generation across hundreds of concurrent
swaps (the old-version-retention property). The single-threaded
`module_registry_snapshot.rs` proves the structural reader-snapshot invariant.

## Dependencies (v0.5)

- `dreamvm-term` (path dep) -- `Term`, `AtomIndex`.
- `dreamvm-loader` (path dep) -- `parse_beam`, `ModuleRepr` (lazy-load parse).
- `dreamvm-ir` (path dep) -- `Module` IR type (the parsed module representation).
- `dreamvm-process` (path dep) -- process-stack scanning hook; exit signaling.
- `dreamvm-persistent-term` (path dep).
- `erly-etf`, `erly-symbols` (workspace deps).
- `erly-boot-script` (workspace dep, D1) -- `.boot` ETF decode + grammar; the
  `boot.rs` migration consumes this.
- `erly-config` (workspace dep, D1) -- `sys.config` / `vm.args` parsers.
- `erly-app-resource` (workspace dep, D1) -- `.app` / `.app.src` parser.
- `tokio` (workspace dep, G3) -- async file I/O for `async_loader::load_beam_file`.
- `dreamvm-bif-erlang` (dev-dep, D1) -- supplies a `BifResolver` so the
  on-disk-loading integration test can lower a resolved `ModuleRepr` to IR.

## Open questions

- **Cluster-wide hot reload 2PC** (resolved -- landed at v0.5 D2):
  Cluster-wide `code_change/3` semantics require broadcasting a load request to
  all connected nodes, collecting acknowledgements, and committing or rolling back
  atomically. The open question of "in this crate or a new
  `dreamvm-code-server-cluster` crate" resolved to a NEW layer-9 crate
  (`dreamvm-code-server-cluster`): the 2PC is transport-aware orchestration that
  needs `dreamvm-node`'s broadcast/send + nodedown (L9), so it cannot live in
  this L7 registry crate without an upward layer violation. The new crate's
  `ClusterReload` state machine commits into this crate's `CodeServer::load_module`
  swap. Prerequisites all landed at v0.5: `DreamNode::broadcast` / `send_reg`
  (C3), nodedown abort (C4).

- **Process-stack scanning precision** (RESOLVED -- observability O4d):
  the FALSE NEGATIVE `spawn_intent` proxy is deleted. The live-frame
  decision is now a REAL per-process `is_CP` frame scan, self-served at
  the interpreter layer where each process's frames are reachable
  (`dreamvm-interp`'s `try_purge_orchestrate` fans a `check_process_code`
  request out to every process via the O4a introspection substrate and
  collects the boolean verdicts; the per-process op
  `process_has_live_frame_in_old` compares `cur_module` /
  `dispatch_module` / `call_stack[].return_module` by `Arc::ptr_eq`
  against `entry.old`). `code:soft_purge/1` now returns `false` while any
  process holds a live frame in the old instance -- OTP's contract
  (verified on OTP 29.0.1, `erts_code_purger.erl::check_proc_code/4`),
  proven by `dreamvm-sched/tests/purge_live_frame_oracle.rs` (the
  Phoenix-rolling-reload correctness fixture). The registry's role is the
  decision-free `remove_old` + `kill_pids_in_old` primitives.

- **Core BIF surface** (resolved -- D1b + v0.6 extension):
  The full core BIF set is now wired in `dispatch_code_bif`:
  `code:ensure_loaded/1`, `load_file/1`, `which/1`, `get_path/0`, `add_path/1`,
  `add_patha/1`, `add_pathz/1`, `add_paths/1`, `lib_dir/0-2`, `priv_dir/1`,
  `is_loaded/1`, `root_dir/0`, `purge/1`, `soft_purge/1`, `delete/1`,
  `load_binary/3`, `atomic_load/1`. `erlang:check_old_code/1` is wired in
  `dispatch_erlang_runtime_bif`.

  Open sub-gaps:
  - ~~`code:is_loaded/1` returns `{file, ModuleNameCharlist}` (best-effort).~~
    CLOSED (cs-3): `ModuleEntry` now records `source_path: Option<PathBuf>` set
    by `ensure_loaded` at load time. `is_loaded` dispatch returns `{file, AbsPath}`
    for disk-loaded modules and `{file, preloaded}` for in-memory-loaded modules
    (load_binary, preloaded). OTP: `lib/kernel/src/code.erl:744-756`.
  - `code:root_dir/0` resolves the OTP install root from `$DREAM_ROOT` (explicit
    override), then `$DREAM_OTP_ROOT` (the launcher-resolved OTP root, the
    authoritative answer when DREAM runs the pinned OTP/Elixir `.beam` set), then
    a code-path heuristic, then the CWD (see `resolve_dream_root` in
    `dreamvm-interp::lib`). `$DREAM_OTP_ROOT` must beat the code-path heuristic:
    a mix project's own `_build/<env>/lib/<app>/ebin` matches the OTP layout the
    heuristic scans for, so the heuristic alone mis-derived the root as
    `_build/<env>` and `code:lib_dir/0` returned `_build/<env>/lib`. That broke
    `Mix.Compilers.Protocol` (it drops `:code.get_path()` entries under
    `:code.lib_dir()`), so the current app's own ebin was filtered out and
    project-local protocols were never consolidated -- `Protocol.consolidated?/1`
    returned `false` on DREAM where OTP returns `true`. Pinned end to end by
    `dream_protocol_consolidation_matches_otp` (`dreamvm-cli`).
  - `code:atomic_load/1` does not check for `on_load` hooks and does not raise
    `on_load_not_allowed` (OTP raises this when a module in the batch has an
    `on_load` function, since atomic_load cannot satisfy the on_load protocol
    atomically). The on_load dispatch path is deferred to Phase G1.
  - **`code:which/1` / `is_loaded/1` / `module_status/1` on preloaded modules
    in the FULL boot path return the on-disk path, not `preloaded`.** Under
    `dreamvm escript` / the OTP application-controller boot, the real OTP
    `code_server` gen_server answers these (DREAM's intercept does not fire when
    that process is up), and DREAM does not seed `init`'s loaded-module list
    with `{Module, preloaded}` for the ERTS preloaded set (`erlang`, `init`,
    `erl_prim_loader`, `erts_internal`, `prim_*`, ...). So
    `code:which(erlang)` returns the disk path where OTP returns the atom
    `preloaded`, and `code:is_loaded(erlang)` reports `false` where OTP reports
    `{file, preloaded}`. Root cause is the boot-substrate `init` -> `code_server`
    moddb handoff (`erts/preloaded/src/init.erl::fetch_loaded/0` ->
    `code_server` seed), which lives in `dreamvm-sched::boot_executor`, NOT this
    L7 registry. The DREAM-native `dispatch_code_bif` intercept (the `dreamvm run`
    / bare-`Scheduler` path) is correct for loaded-from-disk modules; the gap is
    the preloaded-set seeding under the full controller boot. Tracked as a
    boot-substrate follow-on.
  - ~~`code:purge/1` / `code:soft_purge/1` use a known-incorrect
    `spawn_intent` proxy.~~ CLOSED (observability O4d): both now route
    through the interpreter-layer purge orchestrator over a REAL
    `check_process_code` `is_CP` frame scan (see the Process-stack
    scanning precision note above). The registry's `soft_purge` /
    `hard_purge` proxy methods are deleted; only `remove_old` /
    `kill_pids_in_old` remain.

- **Boot-script format confirmation** (resolved):
  `erly-etf::decode_with_prefix` covers all ETF term shapes used in OTP `.boot`
  files (verified by the oracle test round-trip). The version byte (131) is
  present in `.boot` files written by `systools:make_boot/2`.
