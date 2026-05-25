# rizer-file-live

Status: ready
Release: v0.1
Layer: 5 (depends on `rizer-file`, `rizer-symbols`, `rizer-etf`,
`rizer-rpc`, `rizer-erldist`, `rizer-erldist-blocking`)
Peer-OTP: 26.0+ (inherits from `rizer-file`)

## What this crate is

The live client half of the ADR-0017 pair for OTP's file-system
inspection BIFs. Pairs with `rizer-file` (the sans-io codec, layer 4);
this crate owns the connection-driving wrapper:

- `FileLive<A: Adapter>` -- a connection-owning client generic over the
  `rizer-erldist::Adapter` trait (re-exported via
  `rizer-erldist-blocking`).
- `FileLive::connect(local, peer, cookie, options)` -- standalone Mode-A
  constructor per ADR 0022; opens its own `rizer-erldist-blocking`
  connection and fabricates `LocalCaller` identity.
- `FileLive::with_adapter(adapter, rpc, peer_info)` -- caller-built
  adapter, fabricated identity. First-class entry point for TLS dist
  and tests per ADR 0024.
- Five typed methods: `read_file`, `read_file_with_max`, `list_dir`,
  `read_file_info`, `read_file_info_with_opts`. Each encodes its arguments
  via the sans-io sibling's encoder, drives the RPC round trip, and
  decodes the reply via the sibling's decoder.
- `FileLiveError` -- wraps `FileError` (the sans-io codec error) via
  `#[from]` plus the live-only variants: `Connect`, `Adapter`,
  `RpcTimeout`, `NodeDown`.

Per ADR 0017, the sans-io codec is `rizer-file`. Tool builders that want
only the encoders / decoders without the I/O stack compose against that
crate directly.

Reference: `kernel/src/file.erl:1075-1076`, `1044-1045`, `665-666` and
`kernel/include/file.hrl`.

## Entry points

Per ADR 0024, three constructors serve three distinct consumer profiles:

1. **`FileLive::connect(local, peer, cookie, options)`** -- standalone
   Mode-A. Opens its own `rizer-erldist-blocking` connection, fabricates
   `LocalCaller` identity, owns the adapter. Simplest path; the right
   shape for one-shot tools and CLI invocations.

2. **`FileLive::with_adapter(adapter, rpc, peer_info)`** -- caller-built
   adapter, fabricated identity. First-class entry point for TLS dist
   (`rizer_erldist_tls_blocking::TlsDistConnection`) and tests
   (`MockAdapter`). TLS does not live inside this crate; the `Adapter`
   trait at the sans-io tier is the seam.

3. **Node-bound construction** lives on the host crate as
   [`Node::start_file_live`](rizer-node.md), per ADR 0025. Multiple
   `-live` clients from different BIF families share one dist
   connection through the Node; identity is real. The entry point
   cannot live on `FileLive` itself without violating the layer rule
   (`rizer-node` is layer 7, this crate is layer 5). Lands when the
   first Node-hosted consumer materialises.

## Scope

This crate adds only the I/O drive loop on top of `rizer-file`. The BIF
coverage, reply shapes, error type rationale, `FileType` / `Access` /
`PosixError` design notes, and performance budget live in
`docs/crates/rizer-file.md`; they are not duplicated here.

What this crate adds:

- `FileLive<A>` and its constructors.
- `read_file(&mut self, path: &str) -> Result<Vec<u8>, FileLiveError>`
  -- applies the 16 MiB default cap (`DEFAULT_MAX_BYTES`). The cap is a
  correctness bound, not a security limit; it prevents accidentally
  consuming unbounded heap when reading files whose size is not known in
  advance.
- `read_file_with_max(&mut self, path: &str, max_bytes: usize) -> Result<Vec<u8>, FileLiveError>`
  -- caller-supplied cap. For callers who know their file size is bounded
  by something other than 16 MiB.
- `list_dir(&mut self, path: &str) -> Result<Vec<String>, FileLiveError>`
  -- directory entries decoded from charlists.
- `read_file_info(&mut self, path: &str) -> Result<FileInfo, FileLiveError>`
  -- file metadata including time fields as `FileTime::Calendar` (local
  calendar tuple form; OTP default for the one-argument form).
- `read_file_info_with_opts(&mut self, path: &str, time_format: FileTimeFormat) -> Result<FileInfo, FileLiveError>`
  -- two-argument form with explicit time representation. Use
  `FileTimeFormat::Posix` to receive POSIX epoch seconds (`FileTime::Posix
  { seconds }`) in the `atime`, `mtime`, and `ctime` fields -- more useful
  for cross-machine / cross-timezone comparisons. Reference:
  `kernel/src/file.erl:342-343, 655-666`.
- `peer(&self) -> &PeerInfo` -- identity of the remote peer.
- `close(self)` -- explicit drop for symmetry with `DistConnection`.
- `FileLiveError` with the full variant set.
- Re-exports of the sans-io sibling's public surface (`FileInfo`,
  `FileType`, `Access`, `FileTime`, `FileTimeFormat`, `PosixError`,
  `FileError`) so live-client consumers do not need a second dep.

**Default cap rationale.** `read_file` applies 16 MiB by default because
deployment agents, configuration readers, and forensic tools typically
deal with small files (hostnames, version stamps, certificates,
configuration). The limit prevents runaway heap growth from a misdialled
path pointing at a large binary. `read_file_with_max` escapes the default
for callers who know their bound.

**Cleanup story.** File queries are read-only; no cleanup RPCs are
issued. Drop closes the dist connection via `DistConnection`'s `Drop`.

## Out of scope

### Out of domain

- **Write operations.** `file:write_file/2`, `file:make_dir/1`,
  `file:delete/1`, etc. Read-only crate. Permanently out of domain.
- **Streaming / chunked reads.** `file:open/2` + `file:read/2` state
  machine. See `rizer-file.md`; this is a separate protocol concern.
- **Native OS file handles.** Not applicable to dist-over-RPC.
- **Async / tokio.** Out of scope for this crate; the tokio
  sibling `rizer-file-tokio` is planned Wave 4 work per ADR
  0028 / ADR 0029 (the capability triplet).
- **Salsa.** ADR 0003.
- **Multi-node fan-out.** One `FileLive` per peer.
- **Embedded TLS.** A `TlsDistConnection` passed to `with_adapter`
  provides TLS; TLS machinery does not live here.
- **Cookie reading from disk.** Consumer's job or `rizer-cookie`.
- **Reconnection / backoff.** Same posture as `rizer-erldist-blocking`.

### Deferred (with engineering reason)

- **`Node::start_file_live` constructor.** Per ADR 0025, the Node-bound
  entry point lives on `rizer-node` rather than `FileLive`. It lands in
  a sweep across `rizer-node`'s `Node::start_X_live` surface once Wave 4
  ships the adapter-borrow primitive. The entry-point shape is
  documented above; implementation is blocked on `rizer-node`'s
  buildout.
- **`+fnu` binary filename mode for `list_dir`.** Blocked on the codec
  sibling's strategy for detecting the OTP flag; see `rizer-file.md`.

## Definition of done for v0.1

- [x] `FileLive::connect` opens a dist connection and returns a ready
  client.
- [x] `FileLive::with_adapter` accepts a caller-supplied adapter for
  tests and non-default transports.
- [x] `read_file(path)` -- encodes, drives RPC, decodes binary with
  default 16 MiB cap.
- [x] `read_file_with_max(path, max_bytes)` -- same with explicit cap.
- [x] `list_dir(path)` -- encodes, drives RPC, decodes charlist
  filenames to `Vec<String>`.
- [x] `read_file_info(path)` -- encodes, drives RPC, decodes `FileInfo`
  with typed time, file-type, and access.
- [x] `read_file_info_with_opts(path, time_format)` -- two-argument form
  with `FileTimeFormat`; surfaces `FileTime::Posix { seconds }` for
  `FileTimeFormat::Posix` and `FileTime::Calendar` for local/universal.
- [x] `FileLiveError` variants cover all live-drive-loop failure modes
  and wrap `FileError` via `#[from]`.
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
- [x] `cargo clippy -p rizer-file-live --all-targets -- -D warnings`
  passes.
- [x] This scope doc present, sections complete.

## Trust model

Same-access caveat. The remote node is one the consumer chose to connect
to; authentication is at the dist layer. RPC replies are typed-error-
mapped without panics. No defence against a hostile peer.

## Performance budget

**Workload.** Same as the codec: a handful of file reads / stat queries
per tool invocation. N is typically small (tens per cycle).

**Budget.** Each call owns exactly one RPC round trip. Default timeout is
5s (`DEFAULT_RPC_TIMEOUT`). No per-query connection overhead after the
initial handshake.

**Benchmarks.** Deferred-with-trigger per ADR 0015.

## Test strategy

**Unit tests in `tests/lifecycle.rs`.** Mock-adapter tests for the drive
loop: sequential-call ordering, drop-no-envelope, codec-error-then-
recovery, send-failure (`Adapter` variant), NodeDown, default-cap
enforcement, exact-fit-cap, list_dir entry decoding.

**Unit tests in `tests/reply_unwrapping.rs`.** End-to-end encode ->
drive -> decode sanity tests for each method. Happy paths, enoent
routing through `Codec(Posix(Enoent))`, `FileTooLarge` routing through
`Codec(FileTooLarge)`, malformed reply, adapter send failure, `NodeDown`
display.

**Integration tests in `tests/realotp.rs`.** Self-skipping. Against a
real OTP node: `read_file(/etc/hostname)`, `read_file(/nonexistent)`,
`list_dir(/)`, `read_file_info(/etc/hostname)`. Verifies the complete
encode -> dist -> OTP -> decode pipeline.

## Open questions
