# erly-code

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default; all
BIF surfaces covered here are stable since well before OTP 26.)

## What this crate is

The sans-io codec half of the ADR-0017 pair for OTP's `code` module BIFs.
Covers eight BIFs across two concerns, plus the list form of
`module_status/1`:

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

Destructive mutation (code-server side-effects):

- `code:purge/1` -- remove old (replaced) code for a module. Kills any
  process still executing old code.
- `code:soft_purge/1` -- remove old code only if no process is still
  using it. Returns a typed sum to distinguish "purged" from "blocked".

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

Nine public encoders, nine public decoders, one shared error type. All
functions are pure: `Term` in, `Result<T, CodeError>` out. No I/O, no
`Adapter`, no connection management.

The live caller `erly-code-blocking` calls these encoders, drives the
round trip through an `Adapter`, and feeds replies to these decoders.

### Encoders

- `encode_all_loaded_call() -> RpcEnvelope` -- the `code:all_loaded()`
  call. Args is `Nil` (no arguments).
- `encode_which_call(module: &Atom) -> RpcEnvelope` -- the
  `code:which(Module)` form.
- `encode_module_status_call(module: &Atom) -> RpcEnvelope` -- the
  single-atom `code:module_status(Module)` form.
  Reference: `lib/kernel/src/code.erl:2083-2089`.
- `encode_module_status_list_call(modules: &[Atom]) -> RpcEnvelope` -- the
  list `code:module_status(Modules)` form. Encodes the slice as a proper
  Erlang list passed as the single argument; OTP returns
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

### Destructive verbs

`code:purge/1` and `code:soft_purge/1` are included in this codec (not
deferred to a separate control crate) per the BIF-codec-completeness
discipline: mutating verbs belong in the codec alongside the reads
when they share the same code-server BIF family and the same
encode-RPC-parse-reply shape. Future tier-based feature flags can
carve out read-only-by-construction subsets if a caller surfaces who
needs that property. That carve-out is speculative ergonomics, not
v0.1 scope.

Trust implications: these verbs take the BEAM down a side-effect path with
real consequences. `purge` kills processes. `soft_purge` changes the
code-server state. The decoder for `soft_purge` surfaces the outcome as a
typed sum (`SoftPurgeResult`) not a boolean to make the "blocked by
process" state visible and unambiguous. See *Notes on design choices*
below.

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

### Error type

`CodeError` covers codec-side failure modes:

- `BadRpc { call, reason: Box<Term> }` -- the remote node returned
  `{badrpc, Reason}`. Detected before any success-shape matching.
- `UnexpectedReply { call, got: TermDescription }` -- the reply was not
  the shape this decoder expected for the named call.
- `WrongElementType { call, got }` -- a list element (e.g. in the
  `all_loaded` reply) was not the expected two-tuple structure.
- `WrongValueType { key, call, got }` -- a field value had an unexpected
  type for its position or key.
- `UnknownAtomValue { what, value, call }` -- an atom was received where
  a known status atom was expected. In this crate it is `module_status`-
  specific (the `module_status_atom` decoder); the `what` label
  (`"module_status"`) lets callers construct context-sensitive messages.
  `get_mode/0` uses the separate `UnknownCodeMode` variant below, not
  this one.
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
  silently mapped to a default variant.
- Paths from `all_loaded` and `which` arrive as charlists over dist
  (OTP sends only charlists for `file:filename()` paths over the
  distribution protocol); the decoder handles charlists exclusively.

## Out of scope

### Out of domain

- **`code:get_object_code/1`.** Returns the raw `.beam` bytes;
  closer to a format extraction tool than a code-server status
  query. Not the same caller profile.
- **`code:start_link/0`, `code:start/0`.** Code-server lifecycle
  verbs. The code server is always running on a functioning
  node; these are not BIF-style encode-RPC-parse-reply calls a
  tool builder reaches for.
- **`code:is_loaded/1`.** Superseded by `module_status/1` for
  callers who need to distinguish loaded/not-loaded;
  `is_loaded/1` provides less information.
- **Async / tokio.** ADR 0002 deferral. Foundation crates are
  sans-io.
- **Salsa.** ADR 0003.

### Known gaps

The following `code` module BIFs share the same codec shape as
the v0.1 surface (encode args, send RPC, parse typed reply) and
belong in this codec per the BIF-codec-completeness discipline.
The v0.1 reasoning that excluded them ("cross the boundary from
inspection into code-server mutation," "belongs in a separate
control crate") is the exact mutation-split pattern the
discipline rejects: `purge` and `soft_purge` are also mutations,
and no `-control` sibling exists or is on the roadmap.

- **Module loading: `code:load_file/1`, `code:load_binary/3`,
  `code:load_abs/1`.** Encode a module name (and binary for
  `load_binary/3`), parse `{module, _}` success or
  `{error, Reason}` failure.
- **Code-path management: `code:add_path/1`, `code:add_pathz/1`,
  `code:add_patha/1`, `code:del_path/1`, `code:replace_path/2`,
  `code:set_path/1`.** Encode path string(s), parse `true` /
  `false` / `{error, bad_directory}` reply.
- **Load-on-demand: `code:ensure_loaded/1`,
  `code:ensure_modules_loaded/1`.** Encode module name(s),
  parse `{module, _}` / `{error, _}` reply. Same shape as
  `load_file/1`.

The `module_status/0` bulk form, `code:get_path/0`, and
`code:get_mode/0` are implemented in the v0.1 surface and pass
the tool-builder test. The differential oracle landed in the
same release pass.

## Definition of done for v0.1

- [x] `encode_all_loaded_call`, `encode_which_call`,
  `encode_module_status_call`, `encode_module_status_list_call`,
  `encode_module_status_all_call`, `encode_purge_call`,
  `encode_soft_purge_call`, `encode_get_path_call`, `encode_get_mode_call`
  produce correct `RpcEnvelope` values (module, function, args, label).
- [x] `parse_all_loaded_reply` decodes module/source lists and typed
  errors including the three `ModuleSource` variants.
- [x] `parse_which_reply` decodes `non_existing` as `None`, file charlists
  as `File(path)`, and the two special atoms.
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
- [x] `CodeError` covers all codec failure modes with `TermDescription`
  payloads; display strings name the call and shape.
- [x] `tests/encoding.rs` -- encoder shape tests; no `Adapter`.
- [x] `tests/decoding.rs` -- decoder happy path + typed-error paths for
  all eight parse functions.
- [x] Layer 4 entry in `crates/xtask/src/main.rs::layer_map`.
- [x] No `erly-erldist-blocking` dep in `Cargo.toml`.
- [x] `just gate` passes (fmt-check + check-layers).
- [x] `cargo clippy -p erly-code --all-targets -- -D warnings` passes.
- [x] ADR 0008 differential oracle committed (`tests/fixtures/code_oracle.toml`,
  10 scenarios, generated by `cargo xtask gen-code-oracle`); oracle test
  runs by default in `tests/oracle.rs`.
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
path lengths; `Vec::with_capacity` on known-length lists.

**Benchmarks.** Deferred-with-trigger per ADR 0015: trigger is a second
caller whose performance profile makes the codec a bottleneck.

## Test strategy

**Unit tests in `tests/encoding.rs` (30 tests).** Verify module, function,
args, and label for all nine encoders. Pure-function; no `Adapter`, no
`CodeClient`.

**Unit tests in `tests/decoding.rs` (55 tests).** Verify happy paths and
typed-error paths for all nine parse functions. Covers:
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
mise-pinned OTP (generated by `cargo xtask gen-code-oracle`). 10 scenarios
covering all distinct decoder branches:

- `all_loaded` -> `Vec<ModuleEntry>` non-empty (kernel and lists present)
- `which` -> `Some(ModuleSource::File(...))` (kernel, file-loaded)
- `which` -> `None` (non_existing sentinel for absent module)
- `which` -> `Some(ModuleSource::Preloaded)` (erlang, preloaded)
- `module_status` -> `Loaded` (kernel)
- `module_status` -> `NotLoaded` (absent module)
- `get_path` -> `Vec<String>` non-empty
- `get_mode` -> `CodeMode::Interactive` (default peer mode)
- `purge` -> `PurgeResult { did_kill: false }` (no old-code slot)
- `soft_purge` -> `SoftPurgeResult::Purged` (no blocking processes)

Runs by default; committed bytes need no live OTP at test time.

**Inline decoder and badrpc routing tests (`src/decoding.rs`, 59 tests).**
Per-function unit cases at a lower abstraction level, plus per-BIF `nodedown`
and `exit`-preserving badrpc routing for all nine BIFs (18 tests). These
are the only systematic per-BIF badrpc coverage for `get_mode`, `get_path`,
`purge`, `soft_purge`, and `module_status_all`; the external
`tests/decoding.rs` does not carry the same 2-per-BIF badrpc grid.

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
