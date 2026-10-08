# erly-file-host-core

An embedding may supply a canonical immutable virtual-file reader to
`PreparedFileEvent::execute_with_virtual_file_reader`. Recognized read-only
files use the original streaming device state machine with owned cursor bytes.
Owner monitoring, get_until callbacks, position, replies and close remain the
same device protocol. Write and append opens on that backing return `eacces`;
unrecognized paths retain rooted filesystem handling.

Status: ready
Release: v0.1
Layer: 8 (host tier; ADR 0031). Generic over `NodeSubstrate` (layer 6,
ADR 0034); depends additionally on the `erly-file` codec (layer 4) for
the shared typed shapes. **Never bound to a concrete `erly-node`.**

**Dependencies:** `erly-node-substrate` (the `NodeSubstrate` seam -- this host
is generic over the substrate, never bound to concrete `erly-node`; ADR 0034),
`erly-file` (the codec sibling: `FileInfo` / `PosixError` / `FileType` /
`Access` / `FileTimeFormat` / `FileTime` typed shapes, reused on the serving
side), `erly-symbols` (`Atom` / `Pid`), `erly-etf` (`Term`). `std::fs` for the
actual local file access (this host *is* the file-system side; unlike the codec
it performs real OS I/O, permitted at the host tier per ADR 0028, like
`erly-pg-host`'s network I/O). `libc` (Unix FFI: `gmtime_r` / `localtime_r` for
the `{time, local | universal}` calendar-tuple conversion -- the crate's single
audited `unsafe` block; see *OTP behaviour* below).

**Peer-OTP:** 26.0+. The `file_server_2` / `prim_file` request shapes covered
are stable across the supported range; opcodes are pinned against
`kernel/src/file_server.erl` + `prim_file` at build time.

## Why a `-core` crate (the family split)

The `erly-file-host` family ships as **three** crates, not the usual two:

- **`erly-file-host-core`** (this crate) -- the substrate-generic
  `FileHost<S: NodeSubstrate>`, request routing, `std::fs` handlers, reply
  encoding, `FileRoot`, `FileHostConfig`, `FileHostError<E>`. No concrete-Node
  dependency.
- **`erly-file-host-blocking`** -- a thin bridge: the `MailboxEvent` ->
  `SubstrateEvent` adaptor for `erly-node-blocking`'s drive loop, plus
  blocking-runtime tests.
- **`erly-file-host-tokio`** -- the bridge for `erly-node-tokio`'s
  `NodeSubstrateGuard` drive loop. It runs the substrate-free filesystem
  step on Tokio's blocking pool and returns to the node lock only to
  apply host state and reply.

This is the first `-host-core` in the fleet, and the split is deliberate.
ADR 0031 provides for `erly-<capability>-host-core` "if the seam is
load-bearing"; for file-host it is, for two reasons the existing hosts
(`erpc`, `pg`, `code`) did not face:

1. **One semantic core, narrow runtime-divergent execution.**
   Request decoding, path policy, filesystem semantics, reply encoding,
   and device state live once. The core exposes prepare / execute /
   complete steps: blocking and BYO runtimes compose them synchronously,
   while Tokio offloads only `execute`. Duplicating the full host body
   across runtime crates would fork OTP behavior for one scheduling
   decision.
2. **a BYO-substrate runtime consumes `-core` directly.** The named near-term caller is a
   BYO cooperative scheduler that implements `NodeSubstrate` on its own VM
   process table (ADR 0034). It must consume the host machinery *without*
   pulling in `erly-node-blocking` or `erly-node-tokio`. Only a node-agnostic
   crate satisfies that -- which is exactly `-core`. A two-crate split would
   force a BYO-substrate runtime to depend on a concrete-node crate it does not want, breaking
   the BYO-runtime promise.

So `-core` is not optional structure; it is the artifact the BYO-runtime
caller depends on, with the two runtime crates as thin conveniences for
the `erly-node-*` callers.

**Streaming-device drive note.** The `file_io_server` device (see *In scope --
the streaming device*) spawns a device pid with its own mailbox.
`FileHost::handle_device_event` routes one device-pid mailbox event into the
device; a caller's drive loop must read each device pid's mailbox and call it.
the BYO caller does this directly against its own process table. The
`-blocking` / `-tokio` bridges currently drive only the `file_server_2`
mailbox; wiring their drive loops to also drain device-pid mailboxes is a
thin **bridge-tier follow-on**: deferred until an `erly-node-*`
caller needs `file:open`-style streaming (the BYO caller already
drives `-core` directly).

## What this crate is

`erly-file` is **codec + `-blocking` client only**: it lets a Rust tool
*call out* to a remote BEAM node's `file` module. There is **no local
file-server / `prim_file` host** -- nothing that lets a Rust-side BEAM node
*be* the thing that answers `file:` / `prim_file:` requests against its own
local filesystem. That host is exactly what a BEAM VM needs to boot a real OTP
application: `application:load/1` reads the `.app` resource (via
`application_controller:prim_consult/1` ->
`erl_prim_loader:read_file/1` -> the file primitives), and without a local file
host that read dies.

`erly-file-host-core` is that missing half: the server-side counterpart to
`erly-file`, the same way `erly-pg-host` is the server side of `erly-pg`. The
codec encodes/decodes the wire shape; the host *answers* the requests, backed
by the local filesystem, and replies on the node's behalf.

Per the erly-first leaf-primitive policy (file I/O is a generic BEAM-world
primitive any Rust tool builder would want -- a deployment agent that serves
files to a peer, a test harness that fakes a file node), it belongs in erly.
a BYO-substrate runtime consumes it with a thin VM-side wrapper that registers the `file:` /
`prim_file:` BIFs and the `file_server_2` process.

## The serving layer: `prim_file`, not `file`

The host sits at the **`prim_file` / `file_server_2`** boundary, not the
`file.erl` boundary. This is the key fidelity decision and it simplifies the
host:

- `file_server_2`'s `handle_call({read_file_info, Name}, ...)` delegates to
  `prim_file:read_file_info(Name)` (`kernel/src/file_server.erl`), and
  `handle_call({read_file_info, Name, Opts}, ...)` to
  `prim_file:read_file_info(Name, Opts)`. The calendar-tuple / posix-integer
  choice happens **inside `prim_file`**, not on the client: `read_file_info/1`
  -> `read_info_1(Name, 1, local)` and `read_file_info/2` ->
  `read_info_1(Name, 1, proplist_get_value(time, Opts, local))`. `read_info_1`
  stats first, then `adjust_times(FileInfo, TimeType)`
  (`erts/preloaded/src/prim_file.erl`). So the **default** (and `{time, local}`)
  yields a local `{{Y,M,D},{H,Mi,S}}` calendar tuple; `{time, universal}`
  yields a UTC calendar tuple; `{time, posix}` yields the raw integer seconds.
- The host therefore honours the `{time, T}` option and **defaults to
  `local`** (matching OTP). It renders calendar tuples with the same mechanism
  OTP uses (`from_posix_seconds` ultimately calls the OS
  `universaltime_to_localtime`): the libc `gmtime_r` (universal) /
  `localtime_r` (local) broken-down-time functions, which are DST-correct and
  timezone-aware. This is the crate's single audited `unsafe` FFI
  (`fs_ops::broken_down_time`), scoped behind a `#[allow(unsafe_code)]` under a
  crate-level `#![deny(unsafe_code)]`. **Unix-only** -- the crate is already
  Unix-specific (`MetadataExt`). **Soundness invariant:** `localtime_r` is
  sound provided the process does not concurrently mutate `TZ`; under edition
  2024 `std::env::set_var` is itself `unsafe`, so that obligation sits with any
  would-be `setenv("TZ")` caller -- erly / a BYO-substrate runtime do not mutate `TZ` at runtime.
- An unrecognised `{time, Atom}` (e.g. `{time, bogus}`) is **not** coerced to
  `local`: OTP's `adjust_times` clause-errors on an unknown atom, which
  `read_info_1`'s `catch error:_ -> {error, badarg}` turns into
  `{error, badarg}` -- but only after a successful stat. The host mirrors this:
  it stats first (so a missing path still surfaces `{error, enoent}`), and only
  on a successful stat replies `{error, badarg}`. The bad atom is carried
  through decode as `TimeOption::Badarg` rather than being silently fabricated
  into `local` (the coerce-on-malformed antipattern).
- The `erly-file` codec's `parse_read_file_info_reply` accepts both shapes
  (`decode_file_time` tries the posix integer first, then the calendar tuple),
  so the encode-then-decode round-trip closes for every `{time, T}` value.
- `#file_info{}` permits `undefined` in every field. The shared `FileInfo`
  represents each field with `Option`, and the reply encoder writes `None`
  back as the atom `undefined`; host metadata reads currently produce
  `Some(...)` for every field they can obtain.

`read_file_info` follows symlinks (`std::fs::metadata`, stat);
`read_link_info` does not (`std::fs::symlink_metadata`, lstat).

## Scope

### In scope -- the non-streaming `file_server_2` / `prim_file` request surface

Routed from inbound `SubstrateEvent::GenCall` envelopes whose `request` is the
`file_server_2` tuple, dispatched by the leading atom, served by `std::fs`,
re-encoded to the OTP wire reply, and answered via
`NodeSubstrate::reply_gen_call`.

**Read surface (always available):**

- `{read_file, Name}` -> `{ok, Binary} | {error, Posix}`
- `{read_file_info, Name}` / `{read_file_info, Name, Opts}` ->
  `{ok, #file_info{}} | {error, Posix}`. Honours the `{time, posix | universal
  | local}` option, defaulting to `local` (calendar-tuple times) -- see *OTP
  behaviour* above. An unknown `{time, _}` atom replies `{error, badarg}` after
  a successful stat.
- `{read_link_info, Name}` / `{read_link_info, Name, Opts}` -> lstat variant
  (same `{time, T}` handling as `read_file_info`)
- `{read_link, Name}` -> `{ok, Charlist} | {error, Posix}`. Decodable UTF-8
  target: `{ok, Charlist}`; undecodable target: `{error, einval}`. Reference:
  `erts/preloaded/src/prim_file.erl` `translate_raw_name/1`
  (`AcceptRawNames=false`).
- `{read_link_all, Name}` -> `{ok, Charlist | Binary} | {error, Posix}`.
  Decodable target: `{ok, Charlist}`; undecodable target: `{ok, Binary}`
  carrying the raw bytes. Reference: `prim_file.erl` `read_link_1/2`
  (`AcceptRawNames=true`).
- `{list_dir, Name}` -> `{ok, [Charlist, ...]} | {error, Posix}`. Decodable
  UTF-8 names: charlist. Undecodable names: **skipped** (consistent with OTP's
  default `+fnuw` behaviour). Reference: `prim_file.erl`
  `list_dir_convert/2` (`SkipInvalid=true`).
- `{list_dir_all, Name}` -> `{ok, [Charlist | Binary, ...]} | {error, Posix}`.
  Decodable names: charlist. Undecodable names: `Term::Binary` carrying raw
  bytes (included, not skipped). Reference: `prim_file.erl` `list_dir_1/2`
  (`SkipInvalid=false`).

  **Encoding scope note:** the UTF-8 native encoding case (`+fnw` / `+fnuw`)
  is modelled; latin-1 (`+fnl`) and no_translation (`+fnue`) are
  deferred (see *Out of scope*). `get_cwd` renders
  the caller-supplied `FileRoot` path via `to_string_lossy` -- a
  caller-controlled path tracked as a known edge case under Deferred.
- `get_cwd` / `{get_cwd}` -> `{ok, Cwd} | {error, Posix}` (the `FileRoot`)
- `{altname, Name}` -> `{error, enotsup}` (faithful to OTP on Linux/macOS:
  `unix_prim_file.c` `efile_altname` unconditionally returns ENOTSUP on
  non-Windows; the Windows 8.3 short-name surface is out-of-domain for this
  host).

**Write surface (behind `FileHostConfig` opt-in; read-only is the default):**

- `{write_file, Name, Bin}` -> `ok | {error, Posix}`
- `{make_dir, Name}` / `{del_dir, Name}` -> `ok | {error, Posix}`
- `{delete, Name}` -> `ok | {error, Posix}`
- `{rename, From, To}` -> `ok | {error, Posix}`
- `{make_symlink, Existing, New}` / `{make_link, Existing, New}` ->
  `ok | {error, Posix}`
- `{write_file_info, Name, Info}` / `{write_file_info, Name, Info, Opts}` ->
  `ok | {error, Reason}`. Sets `mode` (chmod), `uid`/`gid` (chown), and
  `atime`/`mtime` (utime) from the inbound `#file_info{}` record; `undefined`
  fields are left unchanged. Honours the `{time, posix | universal | local}`
  option (default `local`), interpreting integer times only under `posix` and
  `{{Y,Mo,D},{H,Mi,S}}` calendar tuples only under `local` / `universal`, per
  OTP's `to_posix_seconds/2`. A malformed `#file_info{}` record, a non-integer
  `mode`/`uid`/`gid`, an unknown `{time, _}` atom, or a time whose shape does
  not match the time type all reply `{error, badarg}` (OTP's
  `write_file_info_1/3` `catch`). `ctime` is decoded but not settable via
  `utime(2)` (OTP's `efile_set_time` also drops it). Reference:
  `erts/preloaded/src/prim_file.erl` `write_file_info_1/3` and
  `erts/emulator/nifs/unix/unix_prim_file.c`
  `efile_set_{owner,permissions,time}`.

### In scope -- the streaming device (`file_io_server`)

`{open, Name, ModeList}` -> `{ok, DevicePid} | {error, Reason}`. This is the
server-side `file_io_server` device that unblocks `file:open/2`,
`file:path_consult/2`, `file:consult/1`, and `net_adm:host_file/0` -- the BEAM
verbs that open a file and *stream* it through a device process rather than
reading it whole.

OTP's `file_server_2` answers `{open, ...}` (`file_server.erl:100-105`) by
spawning a `file_io_server` process owned by the caller and replying
`{ok, DevicePid}`; the caller then drives the device by sending
`{io_request, From, ReplyAs, Req}` / `{file_request, From, ReplyAs, Req}` and
matching `{io_reply, ReplyAs, Reply}` / `{file_reply, ReplyAs, Reply}`. erly's
foreign-substrate model has no per-process driver loop, so the host spawns the
device pid via `NodeSubstrate::spawn_local`, monitors the owner, keys the
device state by its pid, and routes the device pid's mailbox events back in via
`FileHost::handle_device_event` (the caller's drive loop reads each device
pid's mailbox and hands the event to this method). The device state machine
itself (`FileIoDevice`) is pure over the request protocol -- it never reaches
back to the substrate.

**Open semantics** (faithful to `file_server.erl` / `file_io_server.erl`):

- `{open, Name, ModeList}` with a proper-list `ModeList` -> spawn + monitor +
  `{ok, DevicePid}` once the OS open succeeds.
- A non-list `Mode` -> `{error, einval}` (`file_server.erl:104`).
- A `{encoding, E}` naming an unsupported encoding (or utf16/utf32, deferred)
  -> `{error, badarg}` (`file_io_server.erl` `valid_enc(_)`).
- An OS open failure (missing path, etc.) -> `{error, Posix}`; no device is
  spawned. A `write`/`append` open under the read-only `FileHostConfig` ->
  `{error, eacces}` (the write surface's read-only gate applies to opens too).
- The owner going down (`'DOWN'`) tears the device down
  (`file_io_server.erl:216`).

**io_request protocol served** (the boot-path core):

- `get_line` (R13 `{get_line, OutEnc, Prompt}` + bc `{get_line, Prompt}`) ->
  the next line up to and including `\n`, or the atom `eof`.
- `get_chars` (`{get_chars, OutEnc, Prompt, N}` + bc) -> N characters
  (latin1: bytes; unicode: codepoints), or `eof`; a non-integer N ->
  `{error, get_chars}`.
- `put_chars` (`{put_chars, Enc, Chars}` + bc) -> writes chardata to the
  handle; a read-only handle -> `{error, ebadf}`; latin1 over-range chardata ->
  the `no_translation` error shape.
- `setopts` (`binary` / `list` / `{binary, Bool}` / `{encoding, E}`) and
  `getopts` -> the current `binary` / `encoding` options.
- `{requests, [Req]}` -> a batch, short-circuiting on the first failure.
- `get_until` (`{get_until, Enc, Prompt, Mod, Func, Xtra}` + bc
  `{get_until, Prompt, Mod, Func, Xtra}`) -> the VM-apply trampoline. The loop
  reads a chunk, encoding-converts it, and yields the single
  `catch io_lib:get_until(Cont, Data, Enc, {Mod, Func, Xtra})` step to the
  substrate via `NodeSubstrate::request_apply`. The apply target is ALWAYS
  `io_lib:get_until` (file_io_server.erl:362-364); the request's user tokenizer
  `{Mod, Func, Xtra}` (e.g. `{erl_scan, tokens, [1]}` for `io:read`) is bundled
  as `get_until`'s 4th argument, not applied directly -- `erl_scan:tokens/4` of
  that shape raises `function_clause` on a real VM. Only `io_lib:get_until` is
  loaded bytecode that cannot be served in pure Rust. The result re-delivered as
  `{'$file_io_apply_result', Token, Result}` (built by the public
  `apply_result_message`) resumes the loop via `FileHost::handle_device_event`.
  `{stop, Result, Buf}` replies `Result` verbatim and buffers `Buf`;
  `{'EXIT', _}` replies `{error, Func}` (the user tokenizer Func, e.g. `tokens`,
  per `err_func`) and stops the device; any other term is a continuation that
  reads the next chunk.
  Unblocks `file:consult/1`, `path_consult/2`, `io:read/2`, and dets on the
  native host. One get_until is outstanding per device (the caller blocks).
  Requires a VM-backed substrate; this is the one device step that reaches back
  to the VM. The pragmatic-v0.6 invalid-unicode reply is OTP's catch-all
  `{error, Func}`; the location-precise `{error, {Loc, file_io_server,
  invalid_unicode}, Loc}` variant (needs `erl_scan:continuation_location`, a VM
  call) is a filed follow-on, not a consult/dets correctness gate.

**file_request protocol served:** `close` (stop the device), `{position, At}`
(seek, buffer-aware), `{pread, At, Sz}` / `{pwrite, At, Data}` (seek-then-
read/write, cursor left moved, OTP `file_io_server.erl` semantics), `datasync`
/ `sync`.

The read modes (`list` -> charlist, `binary` -> binary) and the latin1 / utf8
encodings are honoured; utf16 / utf32 and the remaining io/file_requests are
deferred (see *Out of scope -- Deferred*).

Unrecognised requests follow OTP's `file_server` catch-all
(`error_logger:error_msg` + `{noreply, State}`): the host sends **no reply**
(matching the `code-host` no-reply faithfulness for unhandled shapes). It does
**not** fabricate an error reply.

**`FileRoot` / sandbox root** -- the host serves a caller-chosen root; every
path argument resolves relative to it. A correctness bound (don't read outside
the configured root by accident), **not** a security sandbox (trust model
below). Traversal outside the root surfaces a posix error
(`eacces` / `enoent`), never a real escape.

**`FileHostError<E>`** -- typed errors. The `Substrate(E)` variant wraps the
substrate's own error; filesystem failures are mapped from `std::io::Error`
onto OTP's posix atom set (reusing `erly-file::PosixError`) and encoded into
the `{error, Posix}` reply, never stringified.

### Lower seam: `pub mod fs_ops` and `pub mod posix`

The host's filesystem-operation core is exposed as two public modules so a
BYO-substrate caller can use the file-host semantics without instantiating
`FileHost`:

- `pub mod fs_ops` -- the OTP-faithful `prim_file` operations as standalone
  functions over `&Path`: `read_file`, `read_file_info`, `read_link_info`,
  `read_link`, `list_dir`, `write_file`, `make_dir`, `del_dir`, `delete`,
  `rename`, `make_symlink`, `make_link`; and `read_handle_info` over an open
  `&std::fs::File`. Each returns `Result<T, PosixError>` mapped from
  `std::io::Error` via the same table the host uses internally. The handle
  form calls `File::metadata`, so on Unix it continues to describe an open
  file after unlink and reports its zero link count. Callers like the caller's
  host runtime call these directly rather than driving the gen_server request
  loop; the caller enforces its own sandbox (path-resolution against
  `FileRoot` lives in the host).

  **Note on `_all` variants, `get_cwd`, and `altname`:** the `read_link_all`
  and `list_dir_all` request shapes reuse `fs_ops::read_link` and
  `fs_ops::list_dir` respectively; the difference between the `_all` and
  non-`_all` forms is entirely in the reply encoding (handled in
  `encoding.rs` via `encode_read_link_all_reply` /
  `encode_list_dir_all_ok`) rather than in the filesystem operation. They
  do not have separate `fs_ops` entry points. `get_cwd` and `altname` are
  dispatched inline by the host (`host.rs`) without a `std::fs` backend
  call: `get_cwd` returns the configured `FileRoot` path as a charlist;
  `altname` returns `{error, enotsup}` unconditionally on non-Windows
  platforms. BYO-substrate callers handling `ReadLinkAll` / `ListDirAll`
  call `fs_ops::read_link` / `fs_ops::list_dir` and encode the reply
  themselves using the `encoding` module helpers.
- `pub mod posix` -- the `std::io::Error` -> OTP posix-atom mapping
  (`io_error_to_posix`) exposed for callers building their own file-style
  surfaces (e.g. an analyser that wants posix-atom errors without hosting a
  file_server).

The two modules are intentional API surface; their evolution follows the
same pre-1.0 rename-freely posture as the rest of the crate. See the
`code-host-core` `code_ops` module for the sibling pattern.

### Re-exports

Every workspace type this crate's public surface hands back or demands is
nameable from the crate root, so a consumer needs no direct dependency on
the defining crate:

- `FileInfo`, `FileTimeFormat`, `PosixError` (from `erly-file`) -- the
  vocabulary every `fs_ops` and `posix` signature speaks in.
- `NodeSubstrate`, `SubstrateEvent` (from `erly-node-substrate`) -- the
  substrate contract the drive methods are bounded on, and the event
  `handle_event` / `handle_device_event` take.
- `Term` (from `erly-etf`) -- `apply_result_message`'s argument and return.
- `Atom`, `MonitorTarget`, `Pid`, `Ref` (from `erly-symbols`) -- the device
  pid `handle_device_event` routes by, plus the identity half of the
  substrate vocabulary below.
- `GenCallEnvelope`, `LinkTarget`, `SendTarget`, `SpawnOptions`,
  `SpawnResponse`, `TimerError` (from `erly-node-substrate`) -- the
  vocabulary `NodeSubstrate`'s own methods speak in. The trait is
  re-exported here as an *authoring* surface -- a bring-your-own-runtime
  caller writes `impl NodeSubstrate for MyNode` against this root -- so an
  implementor has to be able to spell every one of them.

### Runtime execution seam

`FileHost::handle_event` remains the convenient synchronous entry
point. It composes:

1. `prepare_event` -- decode the event and capture immutable root /
   configuration state;
2. `PreparedFileEvent::execute` -- perform `std::fs` work with no
   substrate reference;
3. `complete_event` -- briefly use the substrate to install an opened
   device, update host state, and send the reply.

Runtime bridges choose where step 2 runs without copying request
dispatch or extending `NodeSubstrate` with a waiting operation.
`PreparedFileEvent` and `CompletedFileEvent` are opaque carriers;
callers cannot alter the decoded request or reply.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `FileInfo`, `FileTimeFormat`, `PosixError` (from `erly-file`) -- the
  typed filesystem shapes the public `fs_ops` surface returns.
- `NodeSubstrate`, `SubstrateEvent` (from `erly-node-substrate`) -- the
  substrate trait and event types this crate's public methods are generic
  over.
- `Pid` (from `erly-symbols`) -- the identity type this crate's public
  signatures take and return.

## Out of scope

### Deferred (with engineering reason)

- **`{set_cwd, Name}`** -- a faithful `set_cwd` needs a *cwd* tracked
  separately from the immovable sandbox *root* (relative paths resolve
  against the cwd; the root stays the escape boundary). Collapsing cwd
  into root -- the obvious shortcut -- is broken: it narrows the
  sandbox irreversibly (after `set_cwd` into a subdir you could never
  reach a sibling or climb back, since `..` would escape the new,
  smaller root). The host recognises and answers `set_cwd` with
  `{error, enotsup}` (fail-fast, never dropped) and defers the
  cwd/root split. *Engineering reason:* the cwd/root design has
  correctness pitfalls (irreversible narrowing) that need careful
  treatment beyond a v0.1 implementation window. (`get_cwd` continues
  to report the fixed root.)

- **`{copy, ...}`** (the `file:copy/2,3` request that opens both a
  source and a destination device and streams between them). *Engineering
  reason:* it composes two `file_io_server` devices plus a copy loop, a
  distinct protocol with its own coordination concerns (cross-device
  error handling, partial-copy cleanup). The boot path does not
  exercise it.

- **Streaming-device io_requests beyond the boot core** -- the
  `file_io_server` device (`{open, Name, ModeList}` -> device pid) is in
  scope (see *In scope -- the streaming device*), serving the boot-path
  protocol core. The remaining io_requests / file_requests are deferred,
  each answered with a typed error so a `gen_server`-style caller fails
  fast rather than hangs:
  - `{get_until, ...}` / `getopts`-driven custom scanners beyond
    `get_line` / `get_chars` -- `{error, {request, _}}`
    (`file_io_server.erl:405-408`).
  - `advise` / `allocate` / `truncate` / `read_handle_info` file_requests
    -- `{error, enotsup}`. The lower `fs_ops::read_handle_info` operation is
    available; routing the device request remains deferred. (`close`,
    `position`, `pread`, `pwrite`, `datasync`/`sync` are served.)
  - utf16 / utf32 device encodings (`{encoding, {utf16, _}}` etc.) --
    carried as `BadEncoding` -> `{error, badarg}` at open, and
    `{error, badarg}` from `setopts`. latin1 + utf8 are served.

- **Latin-1 native filename encoding (`+fnl`) and no_translation error
  mode (`+fnue`)** -- the codec models the UTF-8 path (`+fnw` /
  `+fnuw`); latin-1 needs the encoder to translate between Erlang's
  latin-1 byte sequences and Rust's `OsStr`/`PathBuf` representations
  on POSIX. *Engineering reason:* the translation is bounded
  encode/decode work, but the boot path runs under UTF-8 in all
  currently-supported deployment shapes; testing the latin-1 paths
  requires a fixture set from a `+fnl`-configured peer that does not
  yet exist in the workspace.

- **`get_cwd` lossy filename conversion** -- the caller-supplied
  `FileRoot` path is rendered through `to_string_lossy`, which replaces
  non-UTF-8 bytes with the Unicode replacement character before sending
  to the peer. The caller controls the FileRoot it constructs, so a
  non-UTF-8 root is a caller choice; the lossy rendering is a graceful
  fallback rather than an error. *Engineering reason:* lossless
  non-UTF-8 `get_cwd` requires encoding the FileRoot as raw bytes per
  the peer's filename-encoding config, which dovetails with the `+fnl`
  deferral above (same fixture-set gap).

### Out of domain

- **`file:consult/1`'s term scan** -- out-of-domain here. Resolved Open
  question: the host serves whole-file `read_file`; the term scan is the
  *caller's* job, faithful to OTP, where `application_controller:make_appl`
  reads the bytes via `erl_prim_loader:read_file` and scans them client-side
  with `erl_scan`/`erl_parse` (it explicitly avoids `file:consult/1` -- see
  the "We can't use file:consult/1 here. Too bad." comment in
  `application_controller.erl`). The host has no `{consult, ...}` request
  because `file_server_2` has none.

- **The VM-side BIF / process wiring** -- out-of-domain: registering the
  `file:` / `prim_file:` BIFs and lazy-loading `file.beam` /
  `file_server.beam` is the caller's thin wrapper, not this crate. erly provides
  the host; the VM wires it to its dispatch table.

- **Windows-specific surface** (`{get_cwd, DriveLetter}`, `altname`) --
  out-of-domain on the supported platforms.

- **Salsa** (ADR 0003) -- out-of-domain; adapter crates only.

## Definition of done

v0.1 ships:

- **Read surface**: the non-streaming read verbs routed and answered
  (`read_file`, `read_file_info`, `read_link_info`, `read_link`,
  `read_link_all`, `list_dir`, `list_dir_all`, `get_cwd`, `altname`).
- **Write surface** behind `FileHostConfig` opt-in, disabled by default:
  `write_file`, `make_dir`, `del_dir`, `delete`, `rename`, `make_symlink`,
  `make_link`.
- **Streaming device** (`file_io_server`): `{open, Name, ModeList}` spawns a
  device pid (`spawn_local` + owner monitor) and replies `{ok, DevicePid}`;
  the device serves the io_request core (`get_line` / `get_chars` /
  `put_chars` / `setopts` / `getopts` / `{requests, _}`) and the file_request
  core (`close` / `{position, _}` / `sync`); `close` and owner-`'DOWN'` tear
  the device down. Mode-list error outcomes (`einval` non-list, `badarg` bad
  encoding, `{error, Posix}` open failure) are faithful to OTP. The remaining
  io/file_requests and utf16/utf32 encodings are deferred (see *Out of
  scope*).
- **`FileRoot`** and **`FileHostConfig`**: sandbox root + read/write opt-in.
- **Typed errors**: `FileHostError<E>` with `Substrate(E)` variant and
  `std::io::Error` -> `PosixError` -> `{error, Atom}` mapping; no
  stringification at format boundaries.
- **No-reply on unrecognised requests**: faithful to `file_server` catch-all.
- **Split execution seam**: prepare and completion perform no
  filesystem I/O; execution performs no substrate operation. The
  synchronous handler composes all three for blocking / BYO callers.
- **Unit tests via `StubSubstrate`**: each request shape exercised against a
  `tempfile`-backed root; reply term asserted without any concrete-Node
  dependency.
- **Codec round-trip tests**: for `read_file`, `list_dir`, and
  `read_file_info` -- encode on the host side, decode with
  `erly_file::parse_*_reply`, assert value round-trips; this pins the wire
  shape against the codec as interim differential. The `read_file_info`
  `{time, T}` coverage asserts the default/`universal` slots are
  `{{Y,M,D},{H,Mi,S}}` calendar tuples and `posix` slots round-trip
  through the codec as `Some(FileTime::Posix { .. })`, and pins a known POSIX
  instant against its exact UTC tuple (timezone-independent, proving the
  conversion rather than just the shape). `read_link_info` uses the same `{time, T}`
  path through `lstat`, and symlink tests pin the stat/lstat split:
  `read_file_info` follows the target, while `read_link_info` reports the
  link itself. An unknown `{time, _}` atom round-trips to
  `FileError::BadArg`, and the stat-first ordering is pinned
  (missing path -> `enoent`, not `badarg`).
- **Re-exports**: `FileInfo`, `FileTimeFormat`, `PosixError` (from
  `erly-file`); `NodeSubstrate`, `SubstrateEvent` (from
  `erly-node-substrate`); `Term` (from `erly-etf`); `Pid` (from
  `erly-symbols`).
- **Posix mapping coverage**: `std::io::Error` kinds -> `PosixError` ->
  atom round-trip (`PosixError::from_atom_str(to_atom_str(p)) == p`);
  asserted against the documented OTP posix set.

## Performance budget

**Workload.** Boot-path file reads (one `.app` per application, `.beam` reads
on demand), occasional `list_dir` / `read_file_info`. Realistic N:
tens-to-hundreds per boot. **Budget:** "don't be embarrassing" -- file I/O is
dominated by the OS, not the host plumbing. Fixed response atoms (including
the known POSIX errno set) are allocated lazily once and then share their
`Arc<str>` backing across replies; only the forward-compatible
`PosixError::Other` and `FileType::Unknown` escape hatches allocate dynamic
atom text. Streaming reads append directly into the device's retained buffer
so repeated fills reuse capacity rather than allocating and copying through a
temporary chunk. `get_until` streaming uses that same buffer as scratch after
consuming its semantic bytes, including in-place UTF-8 carry recombination,
and retains at most 16 KiB of capacity. No benchmark at v0.1 (ADR 0015
cold-path deferral). Runtime bridges must not compound OS latency by
holding unrelated runtime-global state across the filesystem step;
the split execution seam exists to make that enforceable.

## Runtime stance

Substrate-generic via `NodeSubstrate` (ADR 0034), with no runtime
dependency. `handle_event` performs synchronous `std::fs` on the
caller's chosen thread. Runtime bridges may move the owned
`PreparedFileEvent::execute` step to a worker and return its
`CompletedFileEvent` to the substrate-owning thread.

## Trust model

Host tier. The host serves a caller-chosen `FileRoot`; path resolution is
relative to it. This is a **correctness bound** (don't read outside the
configured root by accident), **not** an adversarial sandbox -- erly does not
defend against a malicious peer crafting path-traversal requests (the
caller's deployment-shape decision per the trust-model discipline).
Same-access caveat applies. The write surface is gated behind an explicit
`FileHostConfig` opt-in because a host that writes its own filesystem on peer
request is a capability the caller must enable deliberately.

## Test strategy

- **Local-handler unit tests:** drive each request shape against a
  `tempfile`-backed root through the spike's `StubSubstrate` (node-agnostic,
  keeping `-core` free of any concrete-Node dependency even in tests); assert
  the recorded `reply_gen_call` term.
- **Streaming-device integration tests** (`tests/device_tests.rs`): open a
  `tempfile`-backed file through the host, then drive the spawned device pid's
  io_request / file_request protocol via `handle_device_event` and assert the
  `{io_reply, _}` / `{file_reply, _}` payloads (`get_line` reads lines then
  `eof`; `get_chars` reads N; `put_chars` writes; `close` and owner-`'DOWN'`
  free the device slot; non-list mode -> `einval`, bad encoding -> `badarg`,
  missing path -> `enoent`). The pure mode-list / encoding / position decoding
  is unit-tested in `device.rs`.
- **Round-trip against the `erly-file` codec (the wire-shape pin):** for the
  three shapes the codec decodes (`read_file`, `list_dir`,
  `read_file_info`), encode on the host then decode with
  `erly_file::parse_*_reply` and assert the value round-trips. This is the
  interim differential; the real-OTP-as-client harness is not yet built
  (ADR 0036).
- **Posix mapping:** `std::io::Error` kinds -> `PosixError` -> atom; assert
  against the documented OTP posix set, and round-trip
  `PosixError::from_atom_str(to_atom_str(p)) == p`.
- **Differential oracle (ADR 0008):** a real OTP peer issues `file_server_2`
  requests against the host; assert our replies match a real OTP
  `file_server`. Deferred per ADR 0036 (host-crate oracle carve-out):
  the "real-OTP-as-client" host harness shape
  (`06-concurrency-direction.md`) is not yet built; the codec
  round-trip pins the wire shape in the interim.

## Design notes

### Generic over `NodeSubstrate` (ADR 0034) -- non-negotiable

`FileHost` **must** be generic over `S: NodeSubstrate`, never bound to
concrete `erly-node`. It allocates and stores its own pid (`spawn_local`),
registers `file_server_2` (`register`), routes inbound gen_call envelopes, and
replies (`reply_gen_call`) entirely through the substrate's coarse operation
surface. A BYO-runtime  implements `NodeSubstrate` once and gets this
host for free. See ADR 0034.

### Split blocking execution from substrate completion

`NodeSubstrate` remains synchronous and non-blocking. File operations
do not belong on that trait: blocking runtimes deliberately execute
them on their drive thread, cooperative runtimes choose their own
worker/yield policy, and Tokio uses `spawn_blocking`. The owned
prepare / execute / complete pipeline lets each runtime make that
choice while preserving one request implementation and returning
replies on the substrate-owning thread.

## Open questions

1. **Write opt-in shape** -- a `FileHostConfig::read_only` flag (chosen
   default) vs a separate `FileHostWriter` capability type. Settled at v0.1 as
   the flag; revisit only if a caller needs finer per-op write gating.
2. **`set_cwd` semantics under a sandbox** -- *resolved*: deferred, answered
   `{error, enotsup}` (see Out of scope). The rebind-within-root model
   considered at draft time is broken (irreversible sandbox narrowing); a
   faithful impl needs a cwd tracked separately from the root.
3. **Differential oracle** -- deferred per ADR 0036 (host-crate oracle
   carve-out): the real-OTP-as-client host harness shape
   (`docs/design/06-concurrency-direction.md`) is not yet built. Codec
   round-trip + `StubSubstrate` unit tests pin the wire shape in the
   interim.
