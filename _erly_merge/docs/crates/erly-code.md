# erly-code

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default).
`get_debug_info/1` requires OTP 28.0+; older peers return `badrpc` with
`undef`, which remains a typed `CodeError::BadRpc`.

## What this crate is

The sans-io codec half of the ADR-0017 pair for OTP's `code` module BIFs.
Covers read-only inspection, the list form of `module_status/1`, and the
full destructive-mutation surface: `purge`/`soft_purge`, the code-path
family, and the code-loading family:

Read-only inspection:

- `code:all_loaded/0` -- list all currently loaded modules with their
  source locations.
- `code:which/1` -- find where a module's object code lives (file path,
  `preloaded`, `cover_compiled`, or not-found).
- `code:module_status/1` (single-module form) -- check whether a loaded
  module matches its on-disk BEAM file (`loaded`, `modified`, `removed`,
  `not_loaded`). Reference: `lib/kernel/src/code.erl:2083-2089`.
- `code:module_status/1` (list form) -- check the status of a list of
  modules in one call; returns `[{module(), module_status()}]` in the same
  order as the input list. Reference: `lib/kernel/src/code.erl:2085-2087`.
- `code:module_status/0` -- status of every loaded module in one call.
- `code:get_path/0` -- retrieve the current code path as a list of
  directory strings.
- `code:get_mode/0` -- retrieve the code-server mode (`interactive` or
  `embedded`).
- `code:get_object_code/1` -- retrieve transferable BEAM bytes and their
  recorded filename.
- `code:get_doc/1,2` -- retrieve EEP-48 documentation with a typed,
  ordered `sources` option.
- `code:modified_modules/0` -- list modules whose loaded code differs
  from disk.
- `code:get_debug_info/1` -- retrieve OTP 28+ runtime debugger metadata,
  distinguishing the runtime's undocumented `none` result.
- `code:module_md5/1`, `code:get_chunk/2` -- inspect a supplied BEAM
  binary without loading it.
- `code:clash/0` -- scan the peer's code path for duplicate module names;
  the report is written through the RPC caller's group leader.

Destructive mutation (code-server side-effects):

- `code:purge/1` -- remove old (replaced) code for a module. Kills any
  process still executing old code.
- `code:soft_purge/1` -- remove old code only if no process is still
  using it. Returns a typed sum to distinguish "purged" from "blocked".
- `code:add_path/1`, `code:add_patha/1`, `code:add_pathz/1` -- add a
  directory to the code path.
- `code:del_path/1` -- remove a directory from the code path.
- `code:set_path/1` -- replace the entire code path.
- `code:replace_path/2,3` -- replace one code-path entry by application
  name.
- `code:load_file/1`, `code:load_abs/1,2`, `code:load_binary/3` -- load
  object code for a module.
- `code:ensure_loaded/1` -- load a module only if not already loaded.
- `code:ensure_modules_loaded/1` -- load a list of modules, collecting
  per-module failures rather than stopping at the first.
- `code:atomic_load/1` -- prepare a batch and make every module current
  atomically, or leave every module unchanged on failure.
- `code:delete/1` -- mark the current version of a module as old.

No static-analysis counterpart. The wire shapes are straightforward; this
crate is at once the codec and the offline representation. The live
caller `erly-code-blocking` wraps this crate to drive the RPC round trips.

Caller profile: tool builders writing hot-code-reload safety auditors,
deployment orchestration tools, module-state dashboards, or any Rust
service that needs to inspect or manage BEAM module state from outside the
VM. The sans-io shape lets the same encoders and decoders appear in a
sans-io caller (a future `erly-cluster` delegation path) without
pulling in the blocking-I/O stack.

Reference: `lib/kernel/src/code.erl` and
`lib/kernel/doc/references/code.md`.

## Scope

### Crate-wide shape

Forty-six public encoders, thirty-four public decoders, one shared error
type. All functions are pure: `Term` in, `Result<T, CodeError>` out. No
I/O, no `Adapter`, no connection management. (Seven singular and bulk
path encoders --
`encode_add_path_cache_call`, `encode_add_patha_cache_call`,
`encode_add_pathz_cache_call`, `encode_add_paths_cache_call`,
`encode_add_pathsa_cache_call`, `encode_add_pathsz_cache_call`,
`encode_set_path_cache_call` -- are
explicit-`Cache`-argument siblings of an existing encoder and reuse that
encoder's decoder; the reply shape does not depend on the `Cache` flag.)

The live caller `erly-code-blocking` calls these encoders, drives the
round trip through an `Adapter`, and feeds replies to these decoders.

### Encoders

- `encode_all_loaded_call() -> RpcEnvelope` -- the `code:all_loaded()`
  call. Args is `Nil` (no arguments).
- `encode_which_call(module: &Atom) -> RpcEnvelope` -- the
  `code:which(Module)` form.
- `encode_where_is_file_call(filename: &str) -> RpcEnvelope` -- the
  `code:where_is_file(Filename)` form. The filename is encoded as a
  charlist.
- `encode_is_loaded_call(module: &Atom) -> RpcEnvelope` -- the
  `code:is_loaded(Module)` form. Unlike `which/1`, this only inspects the
  loaded-module table.
- `encode_module_status_call(module: &Atom) -> RpcEnvelope` -- the
  single-atom `code:module_status(Module)` form.
  Reference: `lib/kernel/src/code.erl:2083-2089`.
- `encode_module_status_list_call(modules: impl IntoIterator<Item = Atom>)
  -> RpcEnvelope` -- the list `code:module_status(Modules)` form. Consumes
  owned module atoms into a proper Erlang list passed as the single
  argument; OTP returns
  `[{module(), module_status()}]` in input order.
  Reference: `lib/kernel/src/code.erl:2085-2087`.
- `encode_module_status_all_call() -> RpcEnvelope` -- the no-arg
  `code:module_status()` form. Returns status for every loaded module.
- `encode_purge_call(module: &Atom) -> RpcEnvelope` -- the
  `code:purge(Module)` form. Caller understands this is destructive.
- `encode_soft_purge_call(module: &Atom) -> RpcEnvelope` -- the
  `code:soft_purge(Module)` form. Safe but still destructive.
- `encode_get_path_call() -> RpcEnvelope` -- the `code:get_path()`
  call. Args is `Nil` (no arguments).
- `encode_get_mode_call() -> RpcEnvelope` -- the `code:get_mode()`
  call. Args is `Nil` (no arguments).
- `encode_add_path_call(dir: &str) -> RpcEnvelope`,
  `encode_add_patha_call(dir: &str) -> RpcEnvelope`,
  `encode_add_pathz_call(dir: &str) -> RpcEnvelope` -- the
  `code:add_path(Dir)` / `add_patha(Dir)` / `add_pathz(Dir)` forms. `dir`
  is encoded as a charlist.
- `encode_add_path_cache_call(dir: &str, cache: PathCache) -> RpcEnvelope`,
  `encode_add_patha_cache_call(dir: &str, cache: PathCache) -> RpcEnvelope`,
  `encode_add_pathz_cache_call(dir: &str, cache: PathCache) -> RpcEnvelope`
  -- the explicit-`Cache` 2-arity siblings of the three encoders above.
  Reply shape is identical; decode with `parse_add_path_reply` /
  `parse_add_patha_reply` / `parse_add_pathz_reply`.
- `encode_add_paths_call(dirs: &[String]) -> RpcEnvelope`,
  `encode_add_pathsa_call(dirs: &[String]) -> RpcEnvelope`,
  `encode_add_pathsz_call(dirs: &[String]) -> RpcEnvelope` -- bulk path
  insertion. OTP adds `add_pathsa` inputs at the front in reverse input
  order; `add_paths` and `add_pathsz` add at the end.
- `encode_add_paths_cache_call`, `encode_add_pathsa_cache_call`,
  `encode_add_pathsz_cache_call` -- explicit `PathCache` forms of the
  bulk path insertions. The default `add_paths/1` operation uses
  `nocache`.
- `encode_del_path_call(name_or_dir: PathNameOrDir) -> RpcEnvelope` --
  the `code:del_path(NameOrDir)` form. `PathNameOrDir::Name` encodes an
  atom; `PathNameOrDir::Dir` encodes a charlist.
- `encode_del_paths_call(names_or_dirs: &[PathNameOrDir]) -> RpcEnvelope`
  -- the `code:del_paths(NamesOrDirs)` form. Mixed atom names and charlist
  directories are accepted.
- `encode_set_path_call(paths: &[String]) -> RpcEnvelope` -- the
  `code:set_path(PathList)` form. Each path is a charlist.
- `encode_set_path_cache_call(paths: &[String], cache: PathCache) -> RpcEnvelope`
  -- the explicit-`Cache` 2-arity sibling. Reply shape is identical;
  decode with `parse_set_path_reply`.
- `encode_replace_path_call(name: &Atom, dir: &str) -> RpcEnvelope` --
  the 2-arity `code:replace_path(Name, Dir)` form (default `nocache`).
- `encode_replace_path_cache_call(name: &Atom, dir: &str, cache: PathCache) -> RpcEnvelope`
  -- the 3-arity `code:replace_path(Name, Dir, Cache)` form.
- `encode_load_file_call(module: &Atom) -> RpcEnvelope` -- the
  `code:load_file(Module)` form.
- `encode_load_abs_call(file: &str) -> RpcEnvelope` -- the
  `code:load_abs(Filename)` form (1-arity; target module derived from
  the filename's basename).
- `encode_load_abs2_call(file: &str, module: &Atom) -> RpcEnvelope` --
  the `code:load_abs(Filename, Module)` form (2-arity; explicit module).
- `encode_load_binary_call(module: &Atom, filename: &str,
  binary: impl Into<Vec<u8>>) -> RpcEnvelope` -- the
  `code:load_binary(Module, Filename, Binary)` form. An owned vector moves
  directly into `Term::Binary` without copying its bytes.
- `encode_ensure_loaded_call(module: &Atom) -> RpcEnvelope` -- the
  `code:ensure_loaded(Module)` form.
- `encode_ensure_modules_loaded_call(modules: impl IntoIterator<Item = Atom>)
  -> RpcEnvelope` -- the `code:ensure_modules_loaded(Modules)` form.
- `encode_delete_call(module: &Atom) -> RpcEnvelope` -- the
  `code:delete(Module)` form.
- `encode_clear_cache_call() -> RpcEnvelope` -- the
  `code:clear_cache()` form.

### Destructive verbs

`code:purge/1`, `code:soft_purge/1`, the code-path family (`add_path`,
`add_patha`, `add_pathz`, `add_paths`, `add_pathsa`, `add_pathsz`,
`del_path`, `del_paths`, `set_path`, `replace_path`, `clear_cache`), and
the code-loading family (`load_file`, `load_abs`, `load_binary`,
`ensure_loaded`, `ensure_modules_loaded`, `delete`) are included in this
codec (not deferred to a separate control crate) per the
BIF-codec-completeness discipline: mutating verbs belong in the codec
alongside the reads when they share the same code-server BIF family and
the same encode-RPC-parse-reply shape. Future tier-based feature flags can
carve out read-only-by-construction subsets if a caller surfaces who
needs that property. That carve-out is speculative ergonomics, not
v0.1 scope.

Trust implications: these verbs take the BEAM down a side-effect path with
real consequences. `purge` kills processes. `soft_purge`, the code-path
family, and the code-loading family change code-server state (path
membership, loaded-module table). The decoders for `soft_purge` and every
domain-error-shaped reply (`AddPathOutcome::BadDirectory`,
`DelPathOutcome::NotFound`/`BadName`, `SetPathOutcome::BadDirectory`,
`ReplacePathOutcome::BadName`/`BadDirectory`/`BadArg`,
`LoadOutcome::Failed(reason)`,
`EnsureModulesLoadedOutcome::Failed(failures)`) surface the outcome as a
typed sum, never a boolean or an error, to make non-exceptional domain
outcomes visible and unambiguous. See *Notes on design choices* below.

### Per-BIF reply shapes

**`all_loaded`** -- `Vec<ModuleEntry>` where each entry holds:
- `module: Atom` -- the module name.
- `source: ModuleSource` -- one of `File(String)`, `Preloaded`, or
  `CoverCompiled`.

OTP type: `[{module(), loaded_filename()}]` where
`loaded_filename() = file:filename() | 'cover_compiled' | 'preloaded'`.

**`which`** -- `Option<ModuleSource>`:
- `None` when OTP returns the atom `non_existing` (module not loaded and
  not on the code path).
- `Some(ModuleSource::File(path))` for file-loaded modules.
- `Some(ModuleSource::Preloaded)` for the atom `preloaded`.
- `Some(ModuleSource::CoverCompiled)` for the atom `cover_compiled`.

**`where_is_file`** -- `Option<String>`:
- `None` when OTP returns `non_existing`.
- `Some(path)` when OTP returns the absolute filename as a charlist.

**`is_loaded`** -- `Option<ModuleSource>`:
- `None` when OTP returns `false`.
- `Some(source)` when OTP returns `{file, loaded_filename()}`.
- It does not search the code path. Use `which/1` when that search is
  required.

**`module_status` (single-module form)** -- `ModuleStatus` enum:
`NotLoaded`, `Loaded`, `Modified`, or `Removed`. Maps directly to the
four OTP atoms. Reference: `lib/kernel/src/code.erl:2083-2089`.

**`module_status` (list form)** -- `Vec<(Atom, ModuleStatus)>`. One entry
per module in the same order as the input list; each entry pairs the module
atom with its status. Reply shape is `[{module(), module_status()}]`,
identical to the no-arg bulk form. Reference:
`lib/kernel/src/code.erl:2085-2087`.

**`purge`** -- `PurgeResult { did_kill: bool }`:
- `did_kill: true` when at least one process running old code was killed.
- `did_kill: false` when no processes needed to be killed.
- Both are success. OTP's canonical `{WasOld, DidKill}` tuple has `WasOld`
  discarded by `code_server:do_purge/1`; only `DidKill` reaches callers.

**`soft_purge`** -- `SoftPurgeResult` enum:
- `Purged` -- OTP returned `true`; the old code is gone.
- `BlockedByProcess` -- OTP returned `false`; the purge was declined
  because at least one process is still executing the old version. This
  is NOT an error; it is a semantically distinct success state. Do NOT
  coerce this to an error variant or a boolean `Ok(false)`. Callers must
  handle it explicitly (retry, wait, alert, etc.).

**`get_path`** -- `Vec<String>`. The list of directories on the current
code path, in search order. Each entry is a charlist decoded to a Rust
`String`. OTP type: `[file:filename()]`.

**`get_mode`** -- `CodeMode` enum: `Interactive` or `Embedded`. Maps to
the two OTP atoms `interactive` and `embedded`. Unknown atoms surface as
`UnknownCodeMode`.

**`add_path` / `add_patha` / `add_pathz`** -- `AddPathOutcome` enum:
- `Added` -- OTP returned `true`.
- `BadDirectory` -- OTP returned `{error, bad_directory}`.

**`add_paths` / `add_pathsa` / `add_pathsz`** -- `()`. OTP always
returns `ok`; individual invalid directories are skipped. The explicit
`cache | nocache` forms have the same reply.

**`del_path`** -- `DelPathOutcome` enum:
- `Deleted` -- OTP returned `true`.
- `NotFound` -- OTP returned `false`.
- `BadName` -- OTP returned `{error, bad_name}`.

**`del_paths` / `clear_cache`** -- `()`. Both require the literal `ok`
reply; malformed replies remain typed errors.

**`set_path`** -- `SetPathOutcome` enum:
- `Set` -- OTP returned `true`.
- `BadDirectory` -- OTP returned `{error, bad_directory}`.

**`replace_path` (both 2- and 3-arity forms)** -- `ReplacePathOutcome` enum:
- `Replaced` -- OTP returned `true`.
- `BadName` -- OTP returned `{error, bad_name}`. `code_server.erl`'s
  `check_pars/2` requires `Name` to equal the app name
  `code_server:get_name/1` derives from `Dir`'s basename, regardless of
  whether `Name` is currently on the path -- this is stricter than the
  doc prose alone suggests; see the oracle probe's `replace_path_added`
  scenario comment for the verified behaviour.
- `BadDirectory` -- OTP returned `{error, bad_directory}`.
- `BadArg` -- OTP returned `{error, {badarg, [Name, Dir]}}`. The inner
  `[Name, Dir]` payload is dropped; see *Notes on design choices*.

**`load_file` / `load_abs` (1- and 2-arity) / `load_binary` /
`ensure_loaded`** -- `LoadOutcome` enum:
- `Loaded(Atom)` -- OTP returned `{module, Module}`.
- `Failed(LoadErrorReason)` -- OTP returned `{error, Reason}`.
  `LoadErrorReason` covers `BadFile`, `NoFile`, `NotPurged`,
  `OnLoadFailure`, `StickyDirectory` (the shared `load_error_rsn()`
  family), plus `Embedded` (`ensure_loaded/1`-only) and `BadArg`
  (`load_binary/3`-only). See *Notes on design choices*.

**`ensure_modules_loaded`** -- `EnsureModulesLoadedOutcome` enum:
- `AllLoaded` -- OTP returned `ok`.
- `Failed(Vec<(Atom, LoadErrorReason)>)` -- OTP returned
  `{error, [{Module, What}]}`; only the modules that failed are listed.

**`delete`** -- `DeleteResult { deleted: bool }`:
- `deleted: true` when the current version became old.
- `deleted: false` when old code already existed and must be purged
  first, or `Module` was not a loaded module.
- Both are success, mirroring `PurgeResult`'s shape.

### Error type

`CodeError` covers codec-side failure modes:

- `BadRpc { call, reason: Box<Term> }` -- the remote node returned
  `{badrpc, Reason}`. Detected before any success-shape matching and
  retains the peer's owned reason term verbatim.
- `UnexpectedReply { call, got: TermDescription }` -- the reply was not
  the shape this decoder expected for the named call.
- `WrongElementType { call, got }` -- a list element (e.g. in the
  `all_loaded` reply) was not the expected two-tuple structure.
- `WrongValueType { key, call, got }` -- a field value had an unexpected
  type for its position or key.
- `UnknownAtomValue { what, value, call }` -- an atom was received where
  a known status atom was expected. Shared across several decoders; the
  `what` label distinguishes the call site: `"module_status"`,
  `"add_path_error"`, `"del_path_error"`, `"set_path_error"`,
  `"replace_path_error"`, `"load_error_reason"`. `get_mode/0` uses the
  separate `UnknownCodeMode` variant below, not this one.
- `UnknownCodeMode { value: Atom, call }` -- an unrecognised atom was
  returned where `interactive` or `embedded` was expected from
  `code:get_mode/0`.

`TermDescription` is re-exported from `erly-etf`; no local copy per the
consolidation discipline.

### Behavioural guarantees

- No fabrication. Unexpected shapes produce typed errors with
  `TermDescription` payloads; no atom synthesis, no coercion, no
  "fallback to unknown variant."
- `soft_purge` `false` is always `Ok(SoftPurgeResult::BlockedByProcess)`.
  Never an error. The decoder is explicit about this; see the test at
  `tests/decoding.rs::soft_purge_false_is_blocked_by_process_not_error`.
- Unknown `module_status` atoms surface as `UnknownAtomValue`, not
  silently mapped to a default variant. The same discipline applies to
  every other atom-family decoder added since v0.1 (`add_path` /
  `del_path` / `set_path` / `replace_path` error atoms,
  `LoadErrorReason` atoms): an atom outside the known set surfaces
  `UnknownAtomValue`, never a default variant or a fabricated value.
- Paths from `all_loaded`, `which`, `where_is_file`, and `is_loaded`
  arrive as charlists over dist
  (OTP sends only charlists for `file:filename()` paths over the
  distribution protocol); the decoder handles charlists exclusively.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Atom` (from `erly-symbols`) -- the identity type this crate's public
  signatures take and return.

## Out of scope

### Out of domain

- **`code:start_link/0`, `code:start/0`.** Code-server lifecycle
  verbs. The code server is always running on a functioning
  node; these are not BIF-style encode-RPC-parse-reply calls a
  tool builder reaches for.
- **Async / tokio.** ADR 0002 deferral. Foundation crates are
  sans-io.
- **Salsa.** ADR 0003.

### Known gaps

None open. The v0.1 "Known gaps" list named the module-loading family
(`load_file/1`, `load_binary/3`, `load_abs/1`), the code-path-management
family (`add_path/1`, `add_pathz/1`, `add_patha/1`, `del_path/1`,
`replace_path/2`, `set_path/1`), and the load-on-demand family
(`ensure_loaded/1`, `ensure_modules_loaded/1`) as BIFs sharing the v0.1
codec shape that belonged in this codec per the BIF-codec-completeness
discipline. All of them, plus `load_abs/2` and `replace_path/3` (not
explicitly named in the original gap list but same shape), have since
shipped: see *Encoders*, *Per-BIF reply shapes*, and the DoD checklist
below. The differential oracle was extended in the same release pass.

`code:add_path/2`, `code:add_patha/2`, `code:add_pathz/2`, and
`code:set_path/2` (the explicit-`Cache`-argument arities) also shipped in
this pass: `encode_add_path_cache_call`, `encode_add_patha_cache_call`,
`encode_add_pathz_cache_call`, `encode_set_path_cache_call`. Each reuses
its 1-arity sibling's decoder since the `Cache` flag does not change the
reply shape.

The bulk path operations (`add_paths/1,2`, `add_pathsa/1,2`,
`add_pathsz/1,2`, `del_paths/1`), filename and loaded-module queries
(`where_is_file/1`, `is_loaded/1`), and `clear_cache/0` are also
implemented. Their `ok`, optional-path, and loaded-source wire shapes are
pinned against OTP in the differential oracle.

## Definition of done for v0.1

- [x] `encode_all_loaded_call`, `encode_which_call`,
  `encode_where_is_file_call`, `encode_is_loaded_call`,
  `encode_module_status_call`, `encode_module_status_list_call`,
  `encode_module_status_all_call`, `encode_purge_call`,
  `encode_soft_purge_call`, `encode_get_path_call`, `encode_get_mode_call`,
  `encode_clear_cache_call`
  produce correct `RpcEnvelope` values (module, function, args, label).
- [x] `parse_all_loaded_reply` decodes module/source lists and typed
  errors including the three `ModuleSource` variants.
- [x] `parse_which_reply` decodes `non_existing` as `None`, file charlists
  as `File(path)`, and the two special atoms.
- [x] `parse_where_is_file_reply` and `parse_is_loaded_reply` preserve
  OTP's distinct optional filename and loaded-module shapes.
- [x] Bulk path encoders cover all default and explicit-cache arities;
  `parse_bulk_path_reply` and `parse_clear_cache_reply` require `ok`.
- [x] `parse_module_status_reply` maps all four OTP atoms and surfaces
  unknown atoms as `UnknownAtomValue`.
- [x] `parse_module_status_list_reply` decodes `[{module(), module_status()}]`
  in input order; surfaces `BadRpc`, wrong-element-type, wrong-value-type,
  and unknown-status-atom errors. Shares the element decoder with
  `parse_module_status_all_reply` via a private helper.
- [x] `parse_purge_reply` decodes `true`/`false` as typed `PurgeResult`
  with `did_kill` field; both are `Ok`.
- [x] `parse_soft_purge_reply` decodes `true` as `Purged` and `false` as
  `BlockedByProcess`; `false` is never an error.
- [x] `parse_module_status_all_reply` decodes the bulk module-status list.
- [x] `parse_get_path_reply` decodes the code path as `Vec<String>`;
  each entry is a charlist decoded from OTP's `[file:filename()]`.
- [x] `parse_get_mode_reply` maps `interactive` and `embedded` to
  `CodeMode`; unknown atoms surface as `UnknownAtomValue`.
- [x] `encode_add_path_call`, `encode_add_patha_call`, `encode_add_pathz_call`,
  `encode_add_path_cache_call`, `encode_add_patha_cache_call`,
  `encode_add_pathz_cache_call`, `encode_del_path_call`,
  `encode_set_path_call`, `encode_set_path_cache_call`,
  `encode_replace_path_call`, `encode_replace_path_cache_call`,
  `encode_load_file_call`, `encode_load_abs_call`, `encode_load_abs2_call`,
  `encode_load_binary_call`, `encode_ensure_loaded_call`,
  `encode_ensure_modules_loaded_call`, `encode_delete_call` produce
  correct `RpcEnvelope` values (module, function, args, label).
- [x] `parse_add_path_reply` / `parse_add_patha_reply` /
  `parse_add_pathz_reply` decode `true` / `{error, bad_directory}` as
  `AddPathOutcome`.
- [x] `parse_del_path_reply` decodes `true` / `false` /
  `{error, bad_name}` as `DelPathOutcome`.
- [x] `parse_set_path_reply` decodes `true` / `{error, bad_directory}` as
  `SetPathOutcome`.
- [x] `parse_replace_path_reply` decodes `true` / `{error, bad_name}` /
  `{error, bad_directory}` / `{error, {badarg, _}}` as
  `ReplacePathOutcome`; shared by the 2- and 3-arity encoders.
- [x] `parse_load_file_reply` / `parse_load_abs_reply` /
  `parse_load_abs2_reply` / `parse_load_binary_reply` /
  `parse_ensure_loaded_reply` decode `{module, Module}` /
  `{error, Reason}` as `LoadOutcome`, sharing a private
  `decode_load_outcome` helper.
- [x] `parse_ensure_modules_loaded_reply` decodes `ok` /
  `{error, [{Module, What}]}` as `EnsureModulesLoadedOutcome`.
- [x] `parse_delete_reply` decodes `true`/`false` as typed `DeleteResult`
  with `deleted` field; both are `Ok`.
- [x] `CodeError` covers all codec failure modes with `TermDescription`
  payloads; display strings name the call and shape.
- [x] `tests/encoding.rs` -- encoder shape tests; no `Adapter`.
- [x] `tests/decoding.rs` -- decoder happy path + typed-error paths for
  every parse function.
- [x] Layer 4 entry in `crates/xtask/src/main.rs::layer_map`.
- [x] No `erly-erldist-blocking` dep in `Cargo.toml`.
- [x] `just gate` passes (fmt-check + check-layers).
- [x] `cargo clippy -p erly-code --all-targets -- -D warnings` passes.
- [x] ADR 0008 differential oracle committed
  (`tests/fixtures/code_oracle.toml`, generated by
  `cargo xtask gen-code-oracle`); oracle test runs by default in
  `tests/oracle.rs`.
- [x] This scope doc present, sections complete.

## Trust model

Format-crate tier. The decoder trusts that the remote node is one the
caller chose to connect to; it does not defend against adversarial BEAM
replies. Decode errors surface as typed `CodeError` values; no panics on
malformed input. `unwrap` after a length guard is fine; `unwrap` on
user-supplied input is never.

Same-access caveat: a user attacking their own toolchain is out of scope.

## Performance budget

**Workload.** Tool builders call `all_loaded/0` once to enumerate; then
`which/1` or `module_status/1` for individual modules. Purge operations
are rare (deployment events, not polling loops). Realistic N: tens to low
hundreds per query cycle for enumeration; individual calls for purge.

**Budget.** "Don't be embarrassing" for cold paths. The `all_loaded`
decoder is allocation-proportional to the module count and the charlist
path lengths; `Vec::with_capacity` on known-length lists. Path encoders
reserve the UTF-8 byte length as an upper bound for charlist elements.
Extracting a module atom in `all_loaded` and bulk `module_status` replies
retains one shared-backing clone because `Term`'s stack-safe `Drop`
prevents moving variant fields in safe Rust. Error diagnostics describe
malformed `replace_path` reason tuples through borrowed terms without
cloning their payloads.

**Benchmarks.** Deferred-with-trigger per ADR 0015: trigger is a second
caller whose performance profile makes the codec a bottleneck.

## Test strategy

**Unit tests in `tests/encoding.rs` (62 tests).** Verify module, function,
args, and label for every encoder. Pure-function; no `Adapter`, no
`CodeClient`.

**Unit tests in `tests/decoding.rs` (104 tests).** Verify happy paths and
typed-error paths for every parse function. Covers:
- `all_loaded/0`: empty, `File`, `Preloaded`, `CoverCompiled`, multiple
  entries, non-list, non-tuple element, wrong module type, unknown loaded
  atom.
- `which/1`: `non_existing` -> `None`, `preloaded`, `cover_compiled`,
  charlist path, empty charlist, unknown atom, integer term, tuple.
- `module_status/1` (single): all four atoms, unknown atom, non-atom.
- `module_status/1` (list): happy path with two modules, all four status
  atoms, empty list, `{badrpc, {'EXIT', noproc}}`, wrong-arity tuple,
  non-atom module, unknown status atom, non-list.
- `purge/1`: `true`, `false`, unexpected term.
- `soft_purge/1`: `true` -> Purged, `false` -> BlockedByProcess (not
  error), unexpected term, unknown atom.
- `add_path/1` / `add_patha/1` / `add_pathz/1`: `true`, `{error,
  bad_directory}`, unknown error atom, unexpected term, badrpc.
- `del_path/1`: `true`, `false`, `{error, bad_name}`, unknown error atom.
- `set_path/1`: `true`, `{error, bad_directory}`.
- `replace_path/2,3`: `true`, `{error, bad_name}`, `{error,
  bad_directory}`, `{error, {badarg, _}}`, unknown error atom.
- `load_file/1`, `load_abs/1,2`, `load_binary/3`, `ensure_loaded/1`:
  `{module, Mod}`, every `LoadErrorReason` atom (including the
  `ensure_loaded`-only `embedded` and `load_binary`-only `badarg`),
  unknown reason atom, unexpected term.
- `ensure_modules_loaded/1`: `ok`, per-module failure list, empty failure
  list, non-tuple element, unexpected term.
- `delete/1`: `true`, `false`, unexpected term.

**Round-trip property tests** (`tests/proptest_round_trip.rs`, 7 tests):
generative structural and reply-side assertions. Encoder structural:
`encode_which_call`, `encode_module_status_call`, `encode_purge_call`,
`encode_soft_purge_call` (arbitrary module atom -> single-atom args),
`encode_module_status_list_call` (0..6 module atoms -> inner list). Decoder
round-trips: `parse_module_status_list_reply` (all 4 ModuleStatus variants x
arbitrary module atoms, 0..8 pairs) and `parse_get_path_reply` (ASCII path
strings -> charlist term -> decoded strings; exercises the SmallInteger
codepoint path).

**Differential oracle in `tests/oracle.rs`.** ADR 0008 oracle against the
mise-pinned OTP (generated by `cargo xtask gen-code-oracle`). Scenarios
cover all distinct decoder branches:

- `all_loaded` -> `Vec<ModuleEntry>` non-empty (kernel and lists present)
- `which` -> `Some(ModuleSource::File(...))` (kernel, file-loaded)
- `which` -> `None` (non_existing sentinel for absent module)
- `which` -> `Some(ModuleSource::Preloaded)` (erlang, preloaded)
- `where_is_file` -> `Some(path)` for `code.beam` and `None` for an
  absent filename
- `is_loaded` -> file-loaded, preloaded, and absent-module branches
- `module_status` -> `Loaded` (kernel)
- `module_status` -> `NotLoaded` (absent module)
- `get_path` -> `Vec<String>` non-empty
- `get_mode` -> `CodeMode::Interactive` (default peer mode)
- `purge` -> `PurgeResult { did_kill: false }` (no old-code slot)
- `soft_purge` -> `SoftPurgeResult::Purged` (no blocking processes)
- `load_binary` -> `LoadOutcome::Loaded` (fresh `oracle_lb` module, loaded
  via the RPC path so the wire shape is the real `load_binary/3` reply)
- `load_file` / `load_abs` -> `LoadOutcome::Failed(NoFile)` (absent
  module / file)
- `ensure_loaded` -> `LoadOutcome::Loaded` (already-loaded `lists`) and
  `LoadOutcome::Failed(NoFile)` (absent module)
- `ensure_modules_loaded` -> `EnsureModulesLoadedOutcome::AllLoaded`
  (`lists` and `kernel`, both already loaded)
- `delete` -> `DeleteResult { deleted: true }` (fresh module, no old
  version)
- `add_pathz` -> `AddPathOutcome::Added` and `AddPathOutcome::BadDirectory`
- `del_path` -> `DelPathOutcome::NotFound` and `DelPathOutcome::Deleted`
  (removes the entry `add_pathz` added)
- `replace_path` -> `ReplacePathOutcome::Replaced` (Name matches Dir's
  basename per `code_server.erl`'s `check_pars/2`) and
  `ReplacePathOutcome::BadDirectory`
- `set_path` -> `SetPathOutcome::Set` (current path plus `/tmp`)
- `add_paths`, `add_pathsa`, `add_pathsz` -> `()` for the default and
  explicit cache-policy forms, including invalid-directory skipping
- `del_paths` -> `()` for mixed atom-name and charlist-directory inputs
- `clear_cache` -> `()`

The five path-mutating scenarios (`add_pathz` x2, `del_path` x2,
`replace_path` x2, `set_path`) run in a fixed dependency order against
one peer node; see `crates/xtask/oracles/code/probe.erl`'s "Architecture"
note.

Runs by default; committed bytes need no live OTP at test time.

**Inline decoder and badrpc routing tests (`src/decoding.rs`).**
Per-function unit cases at a lower abstraction level, plus per-BIF `nodedown`
and `exit`-preserving badrpc routing for the original nine BIFs (18 tests).
These are the only systematic per-BIF badrpc coverage for `get_mode`,
`get_path`, `purge`, `soft_purge`, and `module_status_all`; the external
`tests/decoding.rs` carries one representative badrpc case for each of the
BIFs added since v0.1 rather than the same 2-per-BIF grid.

**Inline error tests (`src/error.rs`, 5 tests).** Per-variant `Display`
coverage for `CodeError`.

Real-OTP integration test lives in `erly-code-blocking`.

## Runtime stance

Sans-io. No threads, no async executor, no I/O handles. Pure
transformations on `erly_etf::Term` values.

## Open questions

None open.

## Notes on design choices

**Mixed read + mutate in one pair.** `purge` and `soft_purge` land here
alongside the read verbs rather than in a speculative `-control` sibling.
The BIF-codec-completeness discipline: mutating verbs belong in the codec
when they belong to the same BIF family and share the same
encode-RPC-parse-reply shape. Future feature flags can carve out a
read-only subset for callers who need that guarantee statically;
speculative ergonomics, not v0.1 scope.

**`SoftPurgeResult` is a sum type, not a boolean.** OTP's `soft_purge/1`
returns `boolean()` at the Erlang level, but the two values have distinct
caller-facing semantics: `true` means "done," `false` means "a process is
still there; you need to decide what to do next." Collapsing this into a
`bool` or, worse, surfacing it as an error forces callers to unpack that
meaning themselves or -- the failure mode we are preventing -- mistake a
normal "blocked" response for a protocol error. `SoftPurgeResult::Purged |
BlockedByProcess` makes the distinction explicit and enforced by type.

**`PurgeResult { did_kill: bool }` is a struct, not a sum.** Both
outcomes of `purge/1` are success; the distinction is informational (did
the purge kill any processes that were running old code?). A bool field
on a struct is the clearest representation: it names the field
(`did_kill`) and does not imply error semantics on either value. The
field captures `DidKill` from OTP's `{WasOld, DidKill}` tuple --
`code_server:do_purge/1` discards `WasOld` (see
`lib/kernel/src/code_server.erl:1202-1204`).

**Future `erly-cluster-mutate` umbrella.** The roadmap notes a future
cross-family orchestration crate that composes per-family mutating verbs
for cluster-wide hot-code-reload operations. The `purge` and `soft_purge`
verbs here are the substrate for that. Nothing about the current design
prevents composing them; the codec is pure functions and the live client
holds no module-specific state.

**`DeleteResult { deleted: bool }` mirrors `PurgeResult`'s shape.** Same
reasoning: both outcomes of `delete/1` are success (the current version
became old, or old code already existed and must be purged first / the
module was not loaded); a named bool field on a struct is clearer than a
sum type when the distinction is purely informational, not two branches
a caller must handle differently.

**`LoadOutcome` and `LoadErrorReason` are shared across five decoders
rather than five bespoke result types.** `load_file/1`, `load_abs/1,2`,
`load_binary/3`, and `ensure_loaded/1` all return the identical `{module,
Module} | {error, Reason}` OTP shape (`load_ret()`,
`lib/kernel/src/code.erl:464-465`); giving each its own enum would be
five copies of the same two variants. The one wrinkle: `Reason`'s atom
set is call-dependent (`ensure_loaded/1` alone reaches `embedded`;
`load_binary/3` alone reaches `badarg`). `LoadErrorReason` is the union
of every reachable atom across all five calls rather than five
per-call-scoped enums, because the decoder does not have (and should
not fabricate) a way to know from the wire reply alone which call
produced it beyond what the `call` field on `CodeError` already
provides; a caller who receives, say, `Failed(Embedded)` from
`load_file/1` learns something real happened (OTP's contract changed or
this decoder is being reused somewhere the caller did not expect) rather
than a value the codec quietly reshaped into a call-narrowed subset.

**`ReplacePathOutcome::BadArg` drops the `[Name, Dir]` payload.** OTP's
`{error, {badarg, [Name, Dir]}}` echoes back the caller's own arguments;
the caller already has them. Preserving the tuple would mean re-decoding
a term the caller supplied and gets no new information from -- the same
"drop the OTP-internal echo, keep the caller-facing outcome" call
`PurgeResult` makes for `WasOld`.

**`ReplacePathOutcome::BadName` is reachable even for directories that
have never been on the path.** `code_server.erl`'s `check_pars/2`
requires `Name` to equal the application name `get_name/1` derives from
`Dir`'s basename -- unconditionally, before checking whether `Name` is
currently in the path. The `replace_path` doc prose ("If Name does not
exist, it adds the new directory Dir last in the code path") describes
what happens *after* that check passes, not an alternative to it; reading
the prose in isolation suggests any `Name` is accepted when absent from
the path, which is not what the source does. Verified against
`code_server.erl:925-963` rather than trusted from the doc string alone;
see the oracle probe's `replace_path_added` / `replace_path_bad_directory`
scenario comments for the concrete Name/Dir pairs that exercise each
branch.

**`EnsureModulesLoadedOutcome::Failed` carries only the modules that
failed.** Mirrors OTP's own contract (`{error, [{Module, What}]}` lists
only failures, not a full per-module status map) rather than synthesising
a "succeeded" entry for every module not present in the failure list --
that would require a second RPC (or trusting the input list matches what
was actually attempted) to reconstruct, and OTP does not offer that
information back.

**`PathCache` and `PathNameOrDir` are the only new argument-shaping
types.** `PathCache` maps OTP's `cache | nocache` flag (accepted by
`add_path/2`, `add_patha/2`, `add_pathz/2`, `set_path/2`,
`replace_path/3`); `PathNameOrDir` maps `del_path/1`'s `Name | Dir`
argument union (`lib/kernel/src/code.erl:1204-1208`) so callers can
delete by application name atom or by full directory path without the
codec silently picking one and forcing the other through string
formatting.
