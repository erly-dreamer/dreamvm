# erly-code-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-code`, `erly-erldist-blocking`, and their
transitive deps)
Peer-OTP: 26.0+ (see `erly-code` scope doc)

## What this crate is

The blocking client half of the ADR-0017 pair for OTP's `code` module BIFs.
Pairs with the sans-io codec in `erly-code`: the codec owns the wire
shapes and decoders; this crate owns the connection-driving client.

A tool builder calls `CodeClient::connect` and gets typed code-server
information back without hand-assembling RPC envelopes or per-reply term
decoding. The methods cover every BIF `erly-code` exposes:

Read-only (remote-state semantics -- these BIFs do not mutate the
peer's code server; the receiver is `&mut self` because the underlying
blocking client mutates connection state):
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
- `purge(module)` -- remove old code. See *Destructive verbs* note.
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
HCR safety auditors, module-state dashboards. The blocking client is the
default way to reach those tools; the sans-io codec is available for
callers with their own I/O strategy.

This crate is the blocking client half of the `erly-code` capability
triplet (ADR 0029). The sans-io codec is `erly-code`; the tokio sibling
client is `erly-code-tokio`. All three share the same wire shape and
method names.

Reference: `docs/crates/erly-code.md` (codec scope);
`lib/kernel/src/code.erl`.

See `docs/stewardship/capability-family-shape.md` for the cross-crate
shape conventions (entry points, BadRpc lifting, group-leader handling,
test strategy).

## Scope

### Crate-wide shape

One struct (`CodeClient<A: Adapter>`), three entry-point constructors,
forty-five BIF-wrapper methods, one error type (`CodeClientError`), and
re-exports of the codec's public surface.

### Entry points

- **`CodeClient::connect(local, peer, cookie, options)`** -- standalone
  Mode-A caller per ADR 0022. Fabricates the local caller identity from
  the `HandshakeIdentity`; no `erly-node-blocking` needed. Returns
  `CodeClient<DistConnection>`.
- **`CodeClient::with_adapter(adapter, rpc, peer_info)`** -- generic over
  the adapter; the first-class entry point for TLS, bespoke adapters, and
  tests using `MockAdapter`.
- **`rpc_timeout() -> Duration` / `set_rpc_timeout(Duration)`** -- per-client
  RPC timeout (default 5 s). Applies to every BIF method.
- **Node-bound construction** lives on the host crate as
  [`Node::start_code_blocking`](erly-node-blocking.md), **shipped** per
  ADR 0025. Multiple `-blocking` clients from different BIF families share
  one dist connection through the Node; identity is real (peer-side
  `process_info` sees a live pid, IO routing is honest). The entry point
  cannot live on `CodeClient` itself without violating the layer rule
  (`erly-node-blocking` is layer 7, this crate is layer 5).

### Destructive verbs

`purge`, `soft_purge`, and the full code-path and code-loading families are
exposed here with explicit doc-comments marking them as destructive. The
method signatures are not restricted by type; tool builders calling them
have already opted into the `CodeClient` client. The distinction from
`port_info`-style read-only pairs is documented in each method's
doc-comment.

`soft_purge` returns `Ok(SoftPurgeResult::BlockedByProcess)` when a
process is still using the old version. This is NOT an error variant in
`CodeClientError`. Callers must handle `BlockedByProcess` explicitly; the
type system enforces it. The same non-error-outcome discipline applies to
`AddPathOutcome::BadDirectory`, `DelPathOutcome::NotFound` /
`BadName`, `SetPathOutcome::BadDirectory`, `ReplacePathOutcome::BadName` /
`BadDirectory` / `BadArg`, `LoadOutcome::Failed(reason)`,
`EnsureModulesLoadedOutcome::Failed(failures)`, and
`DeleteResult { deleted: false }` -- every one of these is a domain result
carried in `Ok`, never coerced into `CodeClientError`.

The query surface also includes `where_is_file` and `is_loaded`. Bulk
path mutation is exposed as `add_paths`, `add_pathsa`, `add_pathsz`, and
`del_paths`, with explicit-cache siblings for each bulk addition.
`add_pathsa` follows OTP by inserting at the front in reverse input order.
Every bulk operation returns `Result<(), CodeClientError>` because OTP
reports `ok` after processing the list rather than returning per-path
outcomes. `clear_cache` has the same typed `()` success.
`ensure_modules_loaded` consumes `impl IntoIterator<Item = Atom>` so bulk
module names move directly into the request envelope.
`load_binary` accepts `impl Into<Vec<u8>>`; passing an owned vector moves
the BEAM allocation into the request without copying it.

`clash()` writes through the remote RPC worker's group leader. A standalone
Mode-A client has no live local process serving distributed I/O requests, so
OTP can return `BadRpc` with an `io:terminated` reason. Node-bound callers
with a real group leader can receive the report; the client preserves either
OTP result without synthesising output.

### Error type

`CodeClientError` wraps `CodeError` via an explicit `From<CodeError>` impl
and adds blocking-layer failure modes. Seven variants:

- `Connect(DistBlockingError)` -- dist handshake failed.
- `Adapter(Box<dyn Error + Send + Sync>)` -- mid-call control-plane
  failure from the underlying `Adapter`.
- `BadRpc { call, reason: Box<Term> }` -- the remote node returned a
  `{badrpc, Reason}` envelope. Lifted top-level from
  `CodeError::BadRpc` for caller-uniform retry logic across the
  `-blocking` family (see `docs/stewardship/capability-family-shape.md`).
- `Codec(CodeError)` -- transparent; codec-side decode failure for any
  non-BadRpc codec error.
- `RpcTimeout { call }` -- round-trip exceeded the 5-second budget.
- `NodeDown { call }` -- dist channel closed before reply arrived.
- `ZeroCreation(erly_rpc::ZeroCreation)` -- the supplied
  `HandshakeIdentity` carried `creation == 0`, which is invalid per ADR 0012.

No `ModuleNotLoaded` or similar BIF-specific error variants: BIF-side
outcomes (module not found, blocked by process) are typed reply values in
the codec, not errors at this layer.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `ConnectOptions`, `DistBlockingError`, `DistConnection` (from
  `erly-erldist-blocking`) -- `DistBlockingError` is the `Connect` error
  payload; `DistConnection` is what the client's own generic parameter
  defaults to; the rest is the connection vocabulary `connect` takes.
- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the `with_adapter`
  argument; `ZeroCreation` is an error-variant payload.
- `Atom`, `NodeName` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

See `docs/crates/erly-code.md` *Out of scope*; all entries there apply
here. The blocking client does not add new verbs beyond what the codec
exposes.

**Tokio runtime** -- handled by the sibling crate `erly-code-tokio` per ADR 0028.
This crate is blocking-only.

## Definition of done for v0.1

- [x] `CodeClient::connect`, `with_adapter` present; `connect` uses
  fabricated `LocalCaller` per ADR 0022.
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
- [x] `soft_purge` returns `Ok(BlockedByProcess)` for a `false` wire
  reply; `BlockedByProcess` is not an error variant in `CodeClientError`.
- [x] `CodeClientError` wraps `CodeError` via explicit `From<CodeError>`; lifts
  `BadRpc` top-level; adds `Connect`, `Adapter`, `RpcTimeout`, `NodeDown`.
- [x] `tests/lifecycle.rs` -- reentrant-in-sequence, drop, codec-error
  recovery, adapter-failure, peer accessor, NodeDown routing.
- [x] `tests/reply_unwrapping.rs` -- happy-path drive-loop tests for every
  method family, including `soft_purge false -> BlockedByProcess` (not
  error), options, malformed replies, and `BadRpc`.
- [x] `tests/realotp.rs` -- self-skipping; covers reads, bulk path and
  cache mutations, and purge / soft-purge compile-and-load round trips.
- [x] Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- [x] `just gate` passes.
- [x] `cargo clippy -p erly-code-blocking --all-targets -- -D warnings`
  passes.
- [x] This scope doc present, sections complete.

## Trust model

Inherits from `erly-code` (format-crate tier) and from
`erly-erldist-blocking` (authenticated-peer tier for the connection).
The blocking client trusts the remote node is one the caller chose to
connect to. Decode errors surface as typed values; no panics on malformed
replies.

## Performance budget

Same workload as `erly-code`. The blocking layer adds one round-trip latency
per call (5-second timeout, 200ms poll interval). No caching; stateless
per-call. Benchmarks deferred-with-trigger per ADR 0015.

## Test strategy

No separate oracle file. Per ADR 0016 (adapter-crate oracle carve-out),
the wire-format oracle lives in `erly-code` and `erly-etf`. This crate's
added value is the drive loop and typed client surface.

**`tests/lifecycle.rs` (7 tests)** (MockAdapter). Reentrant-in-sequence
invariant for sequential calls, drop-does-not-send, codec-error recovery,
adapter failure, peer accessor, NodeDown routing.

**`tests/reply_unwrapping.rs` (50 tests)** (MockAdapter). Happy-path
drive-loop sanity tests for every BIF method, including the explicit-cache
arities (`add_path_cache`, `set_path_cache`). Includes the critical
`soft_purge false -> BlockedByProcess` test: a `false` wire reply must
produce `Ok(SoftPurgeResult::BlockedByProcess)`, not an error; and the
matching non-error-outcome checks for `add_path`/`add_patha`, `del_path`,
`replace_path`/`replace_path_cache`, `load_file`, and `delete`.

**`tests/realotp.rs` (5 tests)** (real BEAM). Self-skipping when the pinned
OTP toolchain is absent. Coverage:
- `all_loaded()` returns a non-empty list containing `kernel`.
- `which(kernel)` returns `Some(_)`.
- `which(nonexistent_xyzzy)` returns `None`.
- `module_status(kernel)` returns `Ok(Loaded)`.
- `purge(trivial_module)` after first compile-and-load returns
  `Ok(PurgeResult { did_kill: false })`.
- `soft_purge(trivial_module)` after two compile-and-loads (to leave an
  old version in place) returns `Ok(SoftPurgeResult::Purged)`.

**Inline error tests (`src/error.rs`, 7 tests).** Per-variant `Display` and
`From` impl coverage for `CodeClientError`, including
`from_code_error_lifts_bad_rpc` and
`from_code_error_non_badrpc_goes_to_codec`.

**Test gap: `SoftPurgeResult::BlockedByProcess` via real BEAM.** Exercising
this path via the integration test harness requires a live process on the
remote node executing old code during the `soft_purge` call. This is
achievable (spawn a process via `rpc:call`, have it loop in the old
version, then soft_purge while it's alive) but requires harness support for
spawning monitored remote processes that is not yet in `erly-otp-harness`.
The path is covered at the unit-test level via `MockAdapter` returning a
`false` wire reply; the real-OTP path is noted as a gap. When
`OtpFixture::spawn_process` or equivalent lands, the gap can be closed.

## Runtime stance

I/O-allowed (layer 5). Blocking std I/O only: `std::net::TcpStream` via
`erly-erldist-blocking`. No tokio, no async-std.

## Open questions

None open.

## Notes on design choices

**`soft_purge BlockedByProcess` is `Ok`, not `Err`.** See *Notes on design
choices* in `docs/crates/erly-code.md` for the full reasoning. The short
version: `false` from `soft_purge/1` is a meaningful, recoverable outcome
("come back later or alert"), not a transport or codec failure. Surfacing
it as an error variant would force callers to treat a normal condition as
an exception-path and make them write matching logic against a
`CodeClientError` variant rather than reading a clear sum-type result.

**`erly-cluster-mutate` substrate.** The roadmap notes a future
cross-family orchestration crate that composes per-family mutating verbs
for cluster-wide hot-code-reload sequences. `CodeClient::purge` and
`soft_purge` are the per-node substrate for that orchestration layer.
Nothing about the current design prevents composition; `CodeClient` is
generic over the adapter and holds no module-specific state across calls.
