# erly-code-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-code`, `erly-rpc-tokio`, `erly-erldist-tokio`,
and their transitive deps; same-layer DAG over `erly-erldist-tokio` per
ADR 0009)
Peer-OTP: 26.0+ (see `erly-code` scope doc)

## What this crate is

The async tokio client half of the ADR-0029 capability triplet for OTP's
`code` module BIFs. Pairs with the sans-io codec in `erly-code`: the codec
owns the wire shapes and decoders; this crate owns the async
connection-driving client.

A tool builder calls `CodeTokioClient::connect(...).await` and gets typed
code-server information back without hand-assembling RPC envelopes or
per-reply term decoding. The methods cover every BIF `erly-code` exposes:

Read-only:
- `all_loaded()` -- list all loaded modules with source locations.
- `which(module)` -- locate a module's object code.
- `module_status(module)` -- check module / on-disk file consistency.
- `module_status_all()` -- bulk status for all tracked modules.
- `get_path()` -- the code server's current load path.
- `get_mode()` -- `Interactive` or `Embedded` boot mode.
- `get_object_code(module)` -- return transferable BEAM bytes.
- `get_doc(module)` / `get_doc_with_sources(module, sources)` -- return
  EEP-48 docs using default or caller-selected source order.
- `modified_modules()`, `get_debug_info(module)`, `module_md5(beam)`,
  `get_chunk(beam, chunk)`, and `clash()` -- inspect module state, BEAM
  metadata, and code-path collisions.

Destructive:
- `purge(module)` -- remove old code. See *Destructive verbs* note in
  `docs/crates/erly-code-blocking.md`.
- `soft_purge(module)` -- conditionally remove old code. Returns a typed
  sum (`SoftPurgeResult`) not a boolean.
- `add_path(dir)` / `add_patha(dir)` / `add_pathz(dir)` -- add a directory
  to the code path. Returns `AddPathOutcome`. `add_path_cache(dir, cache)`
  / `add_patha_cache(dir, cache)` / `add_pathz_cache(dir, cache)` are the
  explicit-cache-flag siblings.
- `del_path(name_or_dir)` -- remove a directory from the code path.
  Returns `DelPathOutcome`.
- `set_path(paths)` -- replace the entire code path. Returns
  `SetPathOutcome`. `set_path_cache(paths, cache)` is the explicit-cache-
  flag sibling.
- `replace_path(name, dir)` / `replace_path_cache(name, dir, cache)` --
  replace one code-path entry by application name. Returns
  `ReplacePathOutcome`.
- `load_file(module)`, `load_abs(file)` / `load_abs2(file, module)`,
  `load_binary(module, filename, binary)`, `ensure_loaded(module)` -- load
  object code for a module. Return `LoadOutcome`.
- `ensure_modules_loaded(modules)` -- load a list of modules, collecting
  per-module failures. Returns `EnsureModulesLoadedOutcome`.
- `atomic_load(items)` -- load an all-or-nothing module batch. Returns
  `AtomicLoadOutcome`.
- `delete(module)` -- mark the current version of a module as old.
  Returns `DeleteResult`.

Caller profile: same as `erly-code` -- deployment orchestration tools,
HCR safety auditors, module-state dashboards. The tokio client serves the
same caller profile as the blocking sibling but in an async runtime
context; both clients are available per ADR 0029.

This crate is the tokio client half of the `erly-code` capability triplet.
The sans-io codec is `erly-code`; the blocking sibling client is
`erly-code-blocking`. All three share the same wire shape and method names.

Reference: `docs/crates/erly-code.md` (codec scope);
`lib/kernel/src/code.erl`.

See `docs/stewardship/capability-family-shape.md` for the cross-crate
shape conventions (entry points, BadRpc lifting, group-leader handling,
test strategy).

## Scope

### Crate-wide shape

One struct (`CodeTokioClient<A: AsyncAdapter + Send + 'static>`), two
entry-point constructors, forty-five async BIF-wrapper methods, two timeout
accessors, one peer accessor, one graceful shutdown method, one error type
(`CodeTokioClientError`), and re-exports of the codec's public surface.

### Entry points

- **`CodeTokioClient::connect(local, peer, cookie, options).await`** --
  standalone Mode-A caller per ADR 0022. Performs EPMD lookup + dist
  handshake via `erly-erldist-tokio`, fabricates the local caller identity
  from the `HandshakeIdentity`, spawns the inner `AsyncClient` driver task.
  Returns `CodeTokioClient<DistConnection>`.
- **`CodeTokioClient::with_adapter(adapter, rpc, peer_info)`** -- generic
  over the adapter; ADR-0024 entry point for sharing an adapter across
  BIF families or wiring a non-default transport (TLS, bespoke). Also
  backs the `MockAsyncAdapter` lifecycle tests.
- **`rpc_timeout() -> Duration` / `set_rpc_timeout(Duration)`** -- per-client
  RPC timeout (default 5 s). Applies to every async BIF method.
- **Node-bound construction** lives on the node crate per ADR 0025 (the
  layer rule prevents this crate at layer 5 from depending on
  `erly-node-tokio` at layer 7). The shipped entry point is
  `erly_node_tokio::Node::start_code_tokio`.

### Async BIF methods

All methods are `async fn`, taking `&self`. Each encodes via the codec's
encoder, drives the round trip via `AsyncClient::run_rpc`, and decodes the
reply via the codec's decoder. Return types mirror the blocking sibling
exactly:

- `all_loaded(&self) -> Result<Vec<ModuleEntry>, CodeTokioClientError>`
- `which(&self, module: &Atom) -> Result<Option<ModuleSource>, CodeTokioClientError>`
- `module_status(&self, module: &Atom) -> Result<ModuleStatus, CodeTokioClientError>`
- `module_status_all(&self) -> Result<Vec<(Atom, ModuleStatus)>, CodeTokioClientError>`
- `get_path(&self) -> Result<Vec<String>, CodeTokioClientError>`
- `get_mode(&self) -> Result<CodeMode, CodeTokioClientError>`
- `where_is_file(&self, filename: &str) -> Result<Option<String>, CodeTokioClientError>`
- `is_loaded(&self, module: &Atom) -> Result<Option<ModuleSource>, CodeTokioClientError>`
- `clear_cache(&self) -> Result<(), CodeTokioClientError>` -- **DESTRUCTIVE**
- `purge(&self, module: &Atom) -> Result<PurgeResult, CodeTokioClientError>` -- **DESTRUCTIVE**
- `soft_purge(&self, module: &Atom) -> Result<SoftPurgeResult, CodeTokioClientError>` -- **DESTRUCTIVE, safe**
- `add_path` / `add_patha` / `add_pathz(&self, dir: &str) -> Result<AddPathOutcome, CodeTokioClientError>` -- **DESTRUCTIVE**
- `add_path_cache` / `add_patha_cache` / `add_pathz_cache(&self, dir: &str, cache: PathCache) -> Result<AddPathOutcome, CodeTokioClientError>` -- **DESTRUCTIVE**
- `add_paths` / `add_pathsa` / `add_pathsz(&self, dirs: &[String]) -> Result<(), CodeTokioClientError>` -- **DESTRUCTIVE**
- `add_paths_cache` / `add_pathsa_cache` / `add_pathsz_cache(&self, dirs: &[String], cache: PathCache) -> Result<(), CodeTokioClientError>` -- **DESTRUCTIVE**
- `del_path(&self, name_or_dir: &PathNameOrDir) -> Result<DelPathOutcome, CodeTokioClientError>` -- **DESTRUCTIVE**
- `del_paths(&self, names_or_dirs: &[PathNameOrDir]) -> Result<(), CodeTokioClientError>` -- **DESTRUCTIVE**
- `set_path(&self, paths: &[String]) -> Result<SetPathOutcome, CodeTokioClientError>` -- **DESTRUCTIVE**
- `set_path_cache(&self, paths: &[String], cache: PathCache) -> Result<SetPathOutcome, CodeTokioClientError>` -- **DESTRUCTIVE**
- `replace_path(&self, name: &Atom, dir: &str) -> Result<ReplacePathOutcome, CodeTokioClientError>` -- **DESTRUCTIVE**
- `replace_path_cache(&self, name: &Atom, dir: &str, cache: PathCache) -> Result<ReplacePathOutcome, CodeTokioClientError>` -- **DESTRUCTIVE**
- `load_file(&self, module: &Atom) -> Result<LoadOutcome, CodeTokioClientError>` -- **DESTRUCTIVE**
- `load_abs(&self, file: &str) -> Result<LoadOutcome, CodeTokioClientError>` -- **DESTRUCTIVE**
- `load_abs2(&self, file: &str, module: &Atom) -> Result<LoadOutcome, CodeTokioClientError>` -- **DESTRUCTIVE**
- `load_binary(&self, module: &Atom, filename: &str,
  binary: impl Into<Vec<u8>>) -> Result<LoadOutcome, CodeTokioClientError>`
  -- **DESTRUCTIVE**
- `ensure_loaded(&self, module: &Atom) -> Result<LoadOutcome, CodeTokioClientError>` -- **DESTRUCTIVE (conditionally)**
- `ensure_modules_loaded(&self, modules: impl IntoIterator<Item = Atom>) ->
  Result<EnsureModulesLoadedOutcome, CodeTokioClientError>` --
  **DESTRUCTIVE (conditionally)**
- `delete(&self, module: &Atom) -> Result<DeleteResult, CodeTokioClientError>` -- **DESTRUCTIVE**

`soft_purge` returns `Ok(SoftPurgeResult::BlockedByProcess)` for a `false`
wire reply; `BlockedByProcess` is not an error variant in
`CodeTokioClientError`. Callers must handle it explicitly; the type system
enforces it. The same non-error-outcome discipline applies to the
`AddPathOutcome`, `DelPathOutcome`, `SetPathOutcome`, `ReplacePathOutcome`,
`LoadOutcome`, `EnsureModulesLoadedOutcome`, and `DeleteResult` error-shaped
variants -- every one is a domain result carried in `Ok`.

`clash()` writes through the remote RPC worker's group leader. Standalone
Mode-A clients do not serve distributed I/O requests, so OTP can return a
typed `BadRpc` with an `io:terminated` reason. A node-bound caller with a
real group leader can receive the report.

### Error type

`CodeTokioClientError` mirrors `CodeClientError` from the blocking sibling,
replacing `DistBlockingError` with `DistTokioError` and adding two variants:
`SpawnNotNegotiated` for an erpc call made without a negotiated spawn flag,
and `DriverGone` for async driver-task failure. Nine variants:

- `Connect(DistTokioError)` -- dist handshake failed.
- `Adapter(Box<dyn Error + Send + Sync>)` -- mid-call control-plane
  failure from the underlying `AsyncAdapter`.
- `BadRpc { call, reason: Box<Term> }` -- the remote node returned a
  `{badrpc, Reason}` envelope. Lifted top-level from
  `CodeError::BadRpc` for caller-uniform retry logic across the
  `-tokio` family (see `docs/stewardship/capability-family-shape.md`).
- `Codec(CodeError)` -- transparent; codec-side decode failure for any
  non-BadRpc codec error.
- `SpawnNotNegotiated(erly_rpc::SpawnNotNegotiated)` -- an erpc entry
  point was invoked against an `Rpc` built with `spawn_negotiated =
  false`. erpc requires `DFLAG_SPAWN` to have been negotiated at the
  dist handshake; construct the `Rpc` via `Rpc::new(local, true)` only
  when the adapter's `negotiated_flags()` contains `DFlag::Spawn`.
- `RpcTimeout { call }` -- round-trip exceeded the per-call timeout (default 5s).
- `NodeDown { call }` -- dist channel closed before reply arrived, or
  adapter send error drained wakers (async-specific path; see *Notes on
  design choices*).
- `ZeroCreation(erly_rpc::ZeroCreation)` -- the supplied
  `HandshakeIdentity` carried `creation == 0`, which is invalid per ADR 0012.
- `DriverGone { call }` -- the async driver task exited unexpectedly
  while a call was in flight. Not present in the blocking sibling's
  error type.

`From<DriveError<A::Error>>` and `From<CodeError>` are both implemented;
`BadRpc` is lifted top-level by the `From<CodeError>` impl.

No `ModuleNotLoaded` or similar BIF-specific error variants: BIF-side
outcomes (module not found, blocked by process) are typed reply values in
the codec, not errors at this layer.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `ConnectOptions`, `DistTokioError` (from `erly-erldist-tokio`) --
  `DistTokioError` is the `Connect` error payload; `ConnectOptions` is a
  `connect` argument.
- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the `with_adapter`
  argument; `ZeroCreation` is an error-variant payload.
- `Atom`, `NodeName` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

See `docs/crates/erly-code.md` *Out of scope*; all entries there apply
here. The tokio client does not add new verbs beyond what the codec
exposes.

### Out of domain

- **Blocking I/O.** Handled by the sibling crate `erly-code-blocking`.
  This crate is tokio-only.
- **Connection pooling.** Out of domain; compose with `erly-dist-pool-tokio`.
- **TLS transport.** Out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.

### Deferred (with engineering reason)

- **Differential oracle against OTP.** ADR 0016 carve-out: `erly-code-tokio`
  is an adapter crate that threads `AsyncClient` RPC over the `erly-code`
  codec without reinterpreting the wire format. Wire-format correctness is
  pinned by `erly-code`'s committed oracle. No duplicate oracle file is
  needed at this adapter tier.
## Definition of done for v0.1

- [x] `CodeTokioClient::connect`, `with_adapter` present; `connect`
  validates the local caller before network I/O, then performs the dist
  handshake via `erly-erldist-tokio` per ADR 0022.
- [x] `all_loaded`, `which`, `module_status`, `module_status_all`,
  `get_path`, `get_mode`, `where_is_file`, `is_loaded`, `purge`,
  `soft_purge`, `clear_cache` methods implemented and tested.
- [x] `add_path`, `add_patha`, `add_pathz`, `add_path_cache`,
  `add_patha_cache`, `add_pathz_cache`, `del_path`, `set_path`,
  `set_path_cache`, `replace_path`, `replace_path_cache`, `load_file`,
  `load_abs`, `load_abs2`, `load_binary`, `ensure_loaded`,
  `ensure_modules_loaded`, `delete` methods implemented and tested.
- [x] `add_paths`, `add_paths_cache`, `add_pathsa`,
  `add_pathsa_cache`, `add_pathsz`, `add_pathsz_cache`, and `del_paths`
  methods implemented and tested with both cache options and mixed
  name/directory deletion inputs.
- [x] `purge`, `soft_purge`, and the code-path / code-loading family
  methods have doc-comments marking them destructive.
- [x] `soft_purge` returns `Ok(SoftPurgeResult::BlockedByProcess)` for a
  `false` wire reply; `BlockedByProcess` is not an error variant in
  `CodeTokioClientError`.
- [x] `CodeTokioClientError` implements `From<DriveError<A::Error>>` and
  `From<CodeError>`; lifts `BadRpc` top-level; adds `Connect`, `Adapter`,
  `RpcTimeout`, `NodeDown`, `SpawnNotNegotiated`, `DriverGone`.
- [x] `tests/reply_unwrapping.rs` -- happy-path drive-loop tests for every
  method family plus options, malformed replies, adapter-send-error
  (`NodeDown`), and `BadRpc` detection.
- [x] `tests/lifecycle.rs` -- sequential ordering, decode-error recovery,
  and graceful driver shutdown without an RPC.
- [x] `tests/zero_creation.rs` -- invalid local identity fails before
  network I/O.
- [x] `tests/realotp.rs` -- async transport and representative query,
  path-mutation, cache, and shutdown paths against pinned OTP.
- [x] `src/error.rs` inline tests (10) -- `From` impl round-trips, display
  assertions, and timeout / node-down mapping.
- [x] Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- [x] `just gate` passes.
- [x] `cargo clippy -p erly-code-tokio --all-targets -- -D warnings`
  passes.
- [x] This scope doc present, sections complete.

## Trust model

Inherits from `erly-code` (format-crate tier) and from
`erly-erldist-tokio` (authenticated-peer tier for the connection).
The tokio client trusts the remote node is one the caller chose to
connect to. Decode errors surface as typed values; no panics on malformed
replies.

Same-access caveat: a user attacking their own toolchain is out of scope.

## Performance budget

Same workload as `erly-code` and `erly-code-blocking`. The tokio layer
adds one round-trip latency per call (5-second default timeout); the async
runtime overhead is negligible compared to the network cost. No caching;
stateless per-call. The async driver task is spawned once at `connect` and
held for the lifetime of the client. Benchmarks deferred-with-trigger per
ADR 0015.

## Test strategy

**`tests/reply_unwrapping.rs`** (`MockAsyncAdapter`). Happy-path
drive-loop sanity tests for every BIF method via `MockAsyncAdapter`,
including the explicit-cache arities (`add_path_cache`, `set_path_cache`).
Mirrors the blocking sibling's `tests/reply_unwrapping.rs` with async
shapes. Also covers the critical async-specific failure paths:
- Adapter send error surfaces as `NodeDown` (the async tier drains wakers
  on send failure; see *Notes on design choices*).
- `BadRpc` surfaces when OTP wraps the reply in `{badrpc, Reason}`.

**`src/error.rs` inline tests (10).** Unit-level coverage of `From` impl
round-trips (`DriveError::Timeout -> RpcTimeout`, `DriveError::NodeDown ->
NodeDown`, `CodeError::BadRpc -> BadRpc`, non-BadRpc `CodeError -> Codec`),
display assertions, and `Connect` error propagation.

**`tests/lifecycle.rs`.** Verifies that sequential calls share one driver
and preserve request order, a decode failure does not poison the next
request, and graceful close sends no RPC.

**`tests/zero_creation.rs`.** Verifies that an invalid local identity
returns `ZeroCreation` before EPMD lookup or dist connection.

**`tests/realotp.rs`.** Drives the Tokio dist adapter against the
mise-pinned OTP. It covers loaded-module and code-path queries, bulk path
and cache mutations, and graceful driver shutdown.

**Oracle posture.** ADR 0016 carve-out: this crate is an adapter over the
`erly-code` codec's encode/decode surface. The codec's committed oracle
covers the wire-format boundary. No duplicate oracle file is needed at
this tier.

## Runtime stance

Tokio async. `CodeTokioClient::connect` spawns an `AsyncClient<A, _>` driver
task at construction time. Each BIF method call awaits `AsyncClient::run_rpc`
through the spawned task's channel. `close()` gracefully shuts down the
driver task via `AsyncClient::shutdown`. No blocking std I/O; no sync
primitives. Cancellation-state-safe: dropping a future in flight leaves
the driver task consistent (per `erly-rpc-tokio`'s contract); the dropped
call's reply is discarded on the driver side.

## Open questions

None open.

## Notes on design choices

**`NodeDown` on async adapter send failure.** In the blocking client, an
adapter send error surfaces as `CodeClientError::Adapter` (the typed error
propagates up directly). In the async client, a send failure causes the
`AsyncClient` driver to drain all pending wakers with `Status::Unknown`,
which callers receive as `NodeDown`. This asymmetry is intentional: the
async driver task cannot propagate a typed per-caller send error through
the channel; it signals channel-closed instead. The `tests/reply_unwrapping.rs`
test `adapter_send_error_surfaces_as_node_down` pins this behaviour. It is
not a bug; the distinction from the blocking sibling is documented here and
in the test file.

**`DriverGone` is a tokio-only variant.** The blocking client has no driver
task; all I/O is synchronous and either succeeds or fails in the call frame.
The async `AsyncClient` spawns a background task; if that task panics or
exits for any reason other than `NodeDown` or a timeout, outstanding calls
receive `DriveError::DriverGone`. Surfacing this as a distinct variant lets
callers distinguish "channel is down" from "our own driver crashed" for
retry logic.

**`soft_purge BlockedByProcess` is `Ok`, not `Err`.** See *Notes on design
choices* in `docs/crates/erly-code.md` for the full reasoning. The
`Ok(BlockedByProcess)` contract is identical to the blocking sibling; the
async surface does not change the semantics.
