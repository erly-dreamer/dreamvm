# erly-file-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-file`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-erldist`, `erly-erldist-blocking`)
Peer-OTP: 26.0+ (inherits from `erly-file`)

## What this crate is

The blocking client in the OTP file capability triplet. It pairs with
`erly-file` (the sans-io codec, layer 4);
this crate owns the connection-driving wrapper:

- `FileClient<A: Adapter>` -- a connection-owning client generic over the
  `erly-erldist::Adapter` trait (re-exported via
  `erly-erldist-blocking`).
- `FileClient::connect(local, peer, cookie, options)` -- standalone Mode-A
  constructor per ADR 0022; opens its own `erly-erldist-blocking`
  connection and fabricates `LocalCaller` identity.
- `FileClient::with_adapter(adapter, rpc, peer_info)` -- caller-built
  adapter, fabricated identity. First-class entry point for TLS dist
  and tests per ADR 0024.
- Typed methods cover whole-file reads and writes, path mutation,
  metadata, and hard and symbolic links. Each delegates wire work to
  the sans-io sibling.
- `FileClientError` -- lifts `FileError::BadRpc` into a family-uniform
  top-level `BadRpc` variant, wraps all other sans-io errors in `Codec`,
  and adds the live-only variants: `Connect`, `Adapter`, `RpcTimeout`,
  `NodeDown`, `ZeroCreation`.

Per ADR 0017, the sans-io codec is `erly-file`. Tool builders that want
only the encoders / decoders without the I/O stack compose against that
crate directly.

The sans-io codec is `erly-file`; `erly-file-tokio` exposes the same
operation names for async callers.

See `docs/stewardship/capability-family-shape.md` for the cross-crate shape
conventions (entry points, BadRpc lifting, group-leader handling, test strategy).

Reference: `kernel/src/file.erl:1075-1076`, `1044-1045`, `665-666` and
`kernel/include/file.hrl`.

## Entry points

Per ADR 0024, three constructors serve three distinct caller profiles:

1. **`FileClient::connect(local, peer, cookie, options)`** -- standalone
   Mode-A. Opens its own `erly-erldist-blocking` connection, fabricates
   `LocalCaller` identity, owns the adapter. Simplest path; the right
   shape for one-shot tools and CLI invocations.

2. **`FileClient::with_adapter(adapter, rpc, peer_info)`** -- caller-built
   adapter, fabricated identity. First-class entry point for TLS dist
   (`erly_erldist_tls_blocking::TlsDistConnection`) and tests
   (`MockAdapter`). TLS does not live inside this crate; the `Adapter`
   trait at the sans-io tier is the seam.

3. **Node-bound construction** lives on the host crate as
   [`Node::start_file_blocking`](erly-node-blocking.md), **shipped** per
   ADR 0025. Multiple `-blocking` clients from different BIF families
   share one dist connection through the Node; identity is real. The
   entry point cannot live on `FileClient` itself without violating the
   layer rule (`erly-node-blocking` is layer 7, this crate is layer 5).

## Scope

This crate adds only the I/O drive loop on top of `erly-file`. The BIF
coverage, reply shapes, error type rationale, `FileType` / `Access` /
`PosixError` design notes, and performance budget live in
`docs/crates/erly-file.md`; they are not duplicated here.

What this crate adds:

- `FileClient<A>` and its constructors.
- `pub const DEFAULT_MAX_BYTES: usize` -- the default cap applied by
  `read_file` (16 MiB). Re-exported at the crate root so callers
  can reference the constant without naming the internal module.
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every
  blocking method).
- `read_file(&mut self, path: &str) -> Result<Vec<u8>, FileClientError>`
  -- applies the 16 MiB default cap (`DEFAULT_MAX_BYTES`). The cap is a
  correctness bound, not a security limit; it prevents accidentally
  consuming unbounded heap when reading files whose size is not known in
  advance.
- `read_file_with_max(&mut self, path: &str, max_bytes: usize) -> Result<Vec<u8>, FileClientError>`
  -- caller-supplied cap. For callers who know their file size is bounded
  by something other than 16 MiB.
- `list_dir(&mut self, path: &str) -> Result<Vec<String>, FileClientError>`
  -- directory entries decoded from charlists.
- `read_file_info(&mut self, path: &str) -> Result<FileInfo, FileClientError>`
  -- file metadata including defined time fields as
  `Some(FileTime::Calendar { .. })` (local calendar tuple form; OTP default
  for the one-argument form). Any OTP `undefined` record field is `None`.
- `read_file_info_with_opts(&mut self, path: &str, time_format: FileTimeFormat) -> Result<FileInfo, FileClientError>`
  -- two-argument form with explicit time representation. Use
  `FileTimeFormat::Posix` to receive POSIX epoch seconds
  (`Some(FileTime::Posix { seconds })` when defined) in the `atime`, `mtime`,
  and `ctime` fields -- more useful for cross-machine / cross-timezone
  comparisons. Reference:
  `kernel/src/file.erl:342-343, 655-666`.
- `peer(&self) -> &PeerInfo` -- identity of the remote peer.
- `close(self)` -- explicit drop for symmetry with `DistConnection`.
- `FileClientError` with the full variant set.
- Re-exports of the sans-io sibling's public surface (`FileInfo`,
  `FileType`, `Access`, `FileTime`, `FileTimeFormat`, `PosixError`,
  `FileError`, `TermDescription`) so live-client callers do not need a
  second dep to name the `TermDescription` carried by `FileError`
  variants they pattern-match; plus `Term` (from `erly-etf`) and
  `ZeroCreation` (from `erly-rpc`) for the `BadRpc { reason }` and
  `ZeroCreation` error variants. `RpcEnvelope` is deliberately not
  re-exported by either client: it appears in no client public
  signature, and a caller driving `erly_file::encode_*` directly
  already has `erly-file` as a dependency.

**Default cap rationale.** `read_file` applies 16 MiB by default because
deployment agents, configuration readers, and forensic tools typically
deal with small files (hostnames, version stamps, certificates,
configuration). The limit prevents runaway heap growth from a misdialled
path pointing at a large binary. `read_file_with_max` escapes the default
for callers who know their bound.

**Cleanup story.** Calls retain no peer-side handle. Drop closes the
dist connection via `DistConnection`'s `Drop`.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Adapter`, `ConnectOptions`, `DistBlockingError`, `DistConnection` (from
  `erly-erldist-blocking`) -- `DistBlockingError` is the `Connect` error
  payload; `DistConnection` is what the client's own generic parameter
  defaults to; the rest is the connection vocabulary `connect` takes.
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the `with_adapter`
  argument; `ZeroCreation` is an error-variant payload.
- `NodeName` (from `erly-symbols`) -- the identity type this crate's
  public signatures take and return.

## Out of scope

### Out of domain

- **Streaming / chunked reads.** `file:open/2` + `file:read/2` state
  machine. See `erly-file.md`; this is a separate protocol concern.
- **Native OS file handles.** Not applicable to dist-over-RPC.
- **Tokio runtime -- handled by the sibling crate `erly-file-tokio` per
  ADR 0028. This crate is blocking-only.**
- **Salsa.** ADR 0003.
- **Multi-node fan-out.** One `FileClient` per peer.
- **Embedded TLS.** A `TlsDistConnection` passed to `with_adapter`
  provides TLS; TLS machinery does not live here.
- **Cookie reading from disk.** Caller's job or `erly-cookie`.
- **Reconnection / backoff.** Same posture as `erly-erldist-blocking`.

## Definition of done for v0.1

- [x] `FileClient::connect` opens a dist connection and returns a ready
  client.
- [x] `FileClient::with_adapter` accepts a caller-supplied adapter for
  tests and non-default transports.
- [x] `read_file(path)` -- encodes, drives RPC, decodes binary with
  default 16 MiB cap.
- [x] `read_file_with_max(path, max_bytes)` -- same with explicit cap.
- [x] `list_dir(path)` -- encodes, drives RPC, decodes charlist
  filenames to `Vec<String>`.
- [x] `read_file_info(path)` -- encodes, drives RPC, decodes `FileInfo`
  with typed time, file-type, and access.
- [x] `read_file_info_with_opts(path, time_format)` -- two-argument form
  with `FileTimeFormat`; surfaces `Some(FileTime::Posix { seconds })` for
  defined posix times and `Some(FileTime::Calendar { .. })` for defined
  local/universal times.
- [x] `FileClientError` variants cover all live-drive-loop failure modes,
  lift `FileError::BadRpc`, and explicitly map ordinary `FileError`
  values to `Codec`.
- [x] `tests/lifecycle.rs` -- sequential calls, drop-no-envelope,
  decode-error-recovery, send-failure, NodeDown-after-close,
  FileTooLarge cap, exact-fit cap OK, list_dir entry decoding.
- [x] `tests/reply_unwrapping.rs` -- happy paths + malformed reply +
  live-only error paths + enoent routing + FileTooLarge routing.
- [x] `tests/realotp.rs` -- real-OTP round trip:
  `read_file("/etc/hostname")` non-empty ending in `\n`,
  `read_file("/nonexistent/xyzzy")` typed Enoent,
  `list_dir("/")` non-empty containing "etc",
  `read_file_info("/etc/hostname")` FileType::Regular size > 0.
- [x] Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- [x] `just gate` passes.
- [x] `cargo clippy -p erly-file-blocking --all-targets -- -D warnings`
  passes.
- [x] This scope doc present, sections complete.

## Trust model

Same-access caveat. The remote node is one the caller chose to connect
to; authentication is at the dist layer. RPC replies are typed-error-
mapped without panics. No defence against a hostile peer.

## Performance budget

**Workload.** Same as the codec: a handful of file reads / stat queries
per tool invocation. N is typically small (tens per cycle).

**Budget.** Each call owns exactly one RPC round trip. Default timeout is
5s (`DEFAULT_RPC_TIMEOUT`). No per-query connection overhead after the
initial handshake.

**Benchmarks.** Deferred per ADR 0015 (cold path; codec is not a
bottleneck for any current caller).

## Test strategy

No separate oracle file. Per ADR 0016 (adapter-crate oracle carve-out),
the wire-format oracle lives in `erly-file` and `erly-etf`. This crate's
added value is the drive loop and typed client surface.

**Lifecycle unit tests** (`tests/lifecycle.rs`, 9 tests): mock-adapter
tests for the drive loop: sequential-call ordering, drop-no-envelope,
codec-error-then-recovery, send-failure (`Adapter` variant), NodeDown,
default-cap enforcement, exact-fit-cap, list_dir entry decoding,
read_file_info path.

**Reply-unwrapping unit tests** (`tests/reply_unwrapping.rs`, 19
tests): end-to-end encode -> drive -> decode sanity tests for each
method. Happy paths, enoent routing through `Codec(Posix(Enoent))`,
`FileTooLarge` routing through `Codec(FileTooLarge)`, malformed reply,
adapter send failure, `NodeDown` display.

**Real-OTP integration tests** (`tests/realotp.rs`, 2 tests):
self-skipping via `OtpFixture::start` returning `None`. Against a real
OTP node: `read_file(/etc/hostname)`, `read_file(/nonexistent)`,
`list_dir(/)`, `read_file_info(/etc/hostname)`. Verifies the complete
encode -> dist -> OTP -> decode pipeline.

**Inline error tests** (`src/error.rs`, 8 tests): per-`FileClientError`-
variant `Display` coverage plus explicit `BadRpc` lifting and ordinary
codec mapping.

## Open questions
