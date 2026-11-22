# Send immutable application assets through existing file and socket owners

Status: implemented across `dreamvm-resources`, `dreamvm-bif-file`,
`dreamvm-bif-inet`, `dreamvm-port`, and `dreamvm-host-runtime`; verified against
pinned OTP 29.0.5 by `application_bundle_sendfile`.

## Problem and evidence

An offline packaged Phoenix application loads modules, reads asset metadata, and
renders its signed initial HTML, while `Plug.Static` serves bundled static
assets through ThousandIsland TCP `sendfile`: open the path with
`[:read, :raw, :binary]`, call `file:sendfile/5` (or `socket:sendfile/5`), and
close the original descriptor. That flow must work for immutable
application-bundle `priv` files without extracting temporary files to the host
filesystem.

Previously, `CoreFileRegistry::duplicate_descriptor` returned `Option<OwnedFd>`,
which could only clone a host OS file descriptor and returned `None` for
in-memory archive-backed files. Both `prim_socket:nif_sendfile` and classic
`tcp_inet` `TCP_REQ_SENDFILE` therefore rejected immutable bundled assets.

## Desired contract

Use one file-resource authority (`CoreFileRegistry` / `CoreFileResource`) and
each socket's existing writer FIFO (`CoreSocketResource` in `dreamvm-bif-inet`
and `Desc` in `dreamvm-port`'s `tcp_inet` driver). Preserve source controlling
PID validation (`error:not_on_controlling_process` in `prim_file`), close and
owner-down order, select cancellation, writer queueing, and partial-progress
semantics. `sendfile` must not change the original file cursor. Offsets, zero
count, EOF, and error shapes follow the pinned OTP contract for equivalent host
files. Immutable bundled files are an additive source kind, not an alternate
socket or file API.

No extraction to a hidden host directory, alternate asset route, custom HTTP
sender, new VM-global source registry, `erly` change, or `unsafe` code is
introduced.

## Architecture and producer/consumer cut

`CoreFileResource` backs open raw files with `CoreFileBacking`:

- `Host(std::fs::File)` for ordinary OS files, and
- `Immutable(std::io::Cursor<Arc<[u8]>>)` for read-only embedded runtime and
  application archive entries.

Opening an archive entry converts the loader's `Vec<u8>` into `Arc<[u8]>` once.
Subsequent sendfile source selections clone that `Arc<[u8]>` in constant time,
so admitted transfers survive `file:close/1` without copying the asset again or
holding a file mutex across socket waits. Write and append opens on immutable
archive paths return `{error, eacces}`; descriptor writes and truncation return
`{error, ebadf}`; `read_handle_info_nif/1` returns `{error, enotsup}`.

`dreamvm-resources::sendfile_source` defines `SendfileSource`:

- `SendfileSource::OsFd(OwnedFd)` for duplicated host descriptors, and
- `SendfileSource::ImmutableBytes(Arc<[u8]>)` for shared immutable archive
  bytes,

alongside `SendfileSourceLookup` (`Arc<dyn Fn(ColdHandleId) -> Option<SendfileSource> + Send + Sync>`)
and the `12`-byte immutable handle token (`IMMUTABLE_SENDFILE_HANDLE_MAGIC`)
returned by `prim_file:get_handle_nif/1` for immutable handles so OTP's
unmodified `prim_file:sendfile/8` and `prim_inet:sendfile/4` pass the handle
through `TCP_REQ_SENDFILE` while already-closed handles still return
`{error, einval}` from `get_handle_nif/1` and `{error, badarg}` from
`prim_inet:sendfile/4`.

On the modern `socket` path (`crates/dreamvm-bif-inet/src/core_inet.rs`):

- `CoreSocketResource::sendfile_source` retains `Option<SendfileSource>` across
  `{select, BytesSent}` continuations, releasing it on completion, error,
  `prim_socket:nif_sendfile/1` deferred close, or socket close.
- Closed raw file handles return `{error, einval}` and negative offsets return
  `{error, einval}`, matching pinned OTP 29.0.5.
- `SendfileSource::ImmutableBytes` writes bounded windows of at most `64 KiB`
  and four `send(2)` attempts per scheduler turn (`MSG_NOSIGNAL`), returning
  `{ok, 0}` immediately on an empty/at-EOF window without touching unconnected
  or datagram sockets, and yielding `{select, Sent}` via
  `handle_socket_would_block` on `EAGAIN` or quantum exhaustion while retaining
  the socket's writer turn in `CoreRequestQueues`.

On the classic `gen_tcp` path (`crates/dreamvm-port/src/inet/tcp.rs`):

- `TCP_REQ_SENDFILE` resolves `4`-byte host FDs via `pidfd_getfd` into
  `SendfileSource::OsFd` and `12`-byte immutable tokens via `InetHost`'s
  `SendfileSourceLookup` into `SendfileSource::ImmutableBytes`.
- `write_sendfile` drains `ioq_skip` queued output bytes before streaming the
  file source in bounded `64 KiB` / four-attempt turns, arming `SEL_WRITE` on
  `EAGAIN` or quantum exhaustion, leaving `send_oct` statistics untouched as
  `sendfile(2)` does, and delivering `{sendfile, S, {ok, Low, High}}` upon
  completion.

## Verification

`crates/dreamvm-host-runtime/tests/application_bundle_sendfile.rs` compiles and
packages `asset_sendfile_probe` into a deflated `EmbeddedApplication` bundle
with a `256 KiB` `priv/asset.bin` payload, runs pinned stock OTP 29.0.5 as the
live oracle over all 27 cases (classic and modern offset/count matrix, cursor
and read-ahead preservation, unconnected/listener/datagram/connected-datagram
roles, wrong-owner `error:not_on_controlling_process` and closed-handle errors,
and `nowait` continuation after `file:close/1` with a concurrent `socket:send`
queued behind the active transfer), and asserts exact parity for both host and
immutable bundled files.
