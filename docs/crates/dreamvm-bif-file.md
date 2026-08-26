# dreamvm-bif-file

Layer: 6 (`crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-bif-file` is DREAM's native `prim_file` boundary. It registers the
file BIFs the interpreter can call and translates between DREAM terms and the
typed file results provided by erly.

The crate is deliberately a narrow adapter. `erly-file-host-core` owns host
filesystem operations and `std::io::Error` to POSIX error mapping;
`erly-file` owns the file types and POSIX error vocabulary. This crate owns BIF
registration, argument decoding, OTP reply envelopes, filename policy, and
file-descriptor resources.

Application authors normally reach this behavior through Erlang's `file` and
`io` modules. Rust application code should use the public DREAM facade rather
than depending on this crate directly.

## Ownership boundaries

The file stack crosses several crates:

- `dreamvm-bif-file` implements the native `prim_file` operations,
  `erl_prim_loader:read_file/1`, and `file:native_name_encoding/0`.
- `dreamvm-interp` provides selected `file:*` fast paths and the bridge from
  embedded application archives to the ordinary file API. Calls not handled by
  a fast path continue into OTP's `file.beam`.
- `dreamvm-host-runtime` installs the VM-local `file_server_2` host and the
  per-open file device processes used by non-raw `file:open/2` and the I/O
  protocol.
- `dreamvm-code-server` owns the embedded runtime and application archives,
  their virtual roots, and their metadata index.
- `erly-file-host-core` performs host filesystem operations and maps operating
  system errors to `erly_file::PosixError`.

Keeping the BIF crate below the process table is important: it can be tested as
a term-and-filesystem adapter, while process ownership and device mailboxes
remain in the runtime layer.

## Native surface

`BIF_REGISTRY` in `src/dispatch.rs` carries the stateless entries.
`prim_file:list_dir/1` joins the same runtime surface through the Env-BIF
inventory because its `+fnuw` behavior needs the caller's pid, group leader,
and access to the registered `logger` process. Together they include:

- whole-file and path operations: read, write, delete, rename, directory
  listing, directory creation and removal, links, current directory, Unix
  per-drive current-directory rejection, and file metadata;
- raw handles: open, close, write, read, read-line, position, truncate, sync,
  datasync, and handle metadata;
- positioned and bulk I/O: `pread`, `pwrite`, `copy`, `sendfile`,
  `ipread_s32bu_p32bu`, `advise`, and `allocate`;
- loader access through `erl_prim_loader:read_file/1`; and
- VM-local filename encoding through `file:native_name_encoding/0`.

The exact Erlang arities matter. In particular, the supported allocation hints
are `prim_file:advise/4` and `prim_file:allocate/3`, matching the pinned OTP
surface.

`prim_file:open/2` honors the mode atoms that reach the operating system:
`read`, `write`, `append`, and `exclusive` shape the access and creation flags,
`sync` opens with `O_SYNC`, and `directory` opens with `O_DIRECTORY` so a
regular file is refused with `{error, enotdir}`. Opening a directory for
reading is `{error, eisdir}` unless the caller asked for it with either
`directory` or `skip_type_check`. Modes handled above this layer, such as
`raw`, `binary`, and `delayed_write`, are accepted and inert. As in
`efile_translate_modelist`, every unknown proper-list element is ignored,
including non-atoms. An improper tail is still rejected by the wrapper as
`function_clause`, with `prim_file:build_fd_data/5` at the top of the trace.
Modes compose: `append` plus `exclusive` creates a new append-only target but
returns `{error, eexist}` without changing an existing target.

## BEAM compatibility contracts

The adapter preserves the distinction between an Erlang exception and a
returned error value. For example, malformed paths generally produce
`{error, badarg}`, while a non-list metadata options argument raises
`function_clause`.

On a supported Unix host, `file:get_cwd("c:")` and
`prim_file:get_cwd("c:")` return `{error, enotsup}`. The `prim_file`
bytecode validates the two-character drive form before it calls the native
boundary, so longer lists return `{error, einval}` and non-lists return
`{error, badarg}`. These calls are ordinary replies and leave the same
`file_server_2` process alive. The NIF helper remains private to the loaded
`prim_file` module: `module_info(exports)` omits it and an external call raises
`undef`, while the local bytecode call reaches the registered body. C BEAM
implements per-drive current directories
on Windows instead; DREAM's native file crate currently supports Unix hosts,
and the device-cwd entry is compiled and registered only there. The Unix reply
is not a claim of Windows parity.

Time options follow OTP's evaluation order, which differs between the read and
write sides. On the read side the stat runs first, so an existing path produces
`{error, badarg}` while a missing path stays `{error, enoent}`. On the write
side the timestamps are converted before the path is touched, so a bad time
option produces `{error, badarg}` even for a missing path. A bare `time` atom in
the options list resolves to the flag value `true`, which is not a time type;
it therefore reaches the same `{error, badarg}` as an unknown `{time, Value}`.

A filename whose bytes contain a NUL is rejected before any syscall runs, in
every accepted name shape. Both of C BEAM's filename encoders check for it, so
`prim_file:read_file(<<"foo\0bar">>)` and its charlist form are `{error,
badarg}`; passing the name through would hand the kernel a name silently
truncated at the zero byte.

Handle operations that receive something other than a `#file_descriptor{}`
raise `error:function_clause`. That is what `prim_file` does: its operations
reach the descriptor through `get_fd_data/1`, whose only clause heads on the
record, and a `function_clause` is not caught by the surrounding
`catch error:badarg`. The `{error, badarg}` value is the `file` module's own
wrapper answer, not `prim_file`'s.

`prim_file:read/2` checks the descriptor, its controlling process, and the
sequential-read mode before classifying the requested size. An explicit
`write` mode without `read` omits the sequential buffer and therefore returns
`{error, ebadf}` for every size without an allocation or syscall. Although
`append` and `exclusive` imply write access in the native open flags, OTP's
wrapper ignores those atoms when choosing its read buffer. Without an explicit
`write`, they retain default sequential-read admission: zero and malformed
sizes resolve in the wrapper, while an ordinary positive integer read reaches
the write-only host descriptor and returns `{error, ebadf}`. Once admitted, a
non-number raises `error:badarith`; a negative integer or non-positive float
returns `{error, badarg}`; and a positive float or positive integer outside the
signed 64-bit range returns `{error, einval}`. A non-negative integer in range
is a byte count. If its binary buffer cannot be allocated, the result is
`{error, enomem}` rather than a process abort, and no read has advanced the file
position.

A raw descriptor is controlled by the BEAM process which opened it. Sending the
opaque `#file_descriptor{}` term to a sibling does not transfer that authority:
`read`, `write`, positioned I/O, seek, sync, truncate, allocation advice,
copy, sendfile handle extraction, and close all raise
`error:not_on_controlling_process` before cloning the host descriptor or
performing a filesystem effect. `read_handle_info/{1,2}` retains its broader
OTP catch and turns that extraction error into `{error, badarg}`. Controller
matching uses DREAM's exact VM-local PID identity rather than wire-level PID
equality, so colliding numeric fields from another co-resident VM cannot gain
access. The current runtime keeps the controlling process on its fixed
admission scheduler.
There is no raw-file ownership-transfer extension because OTP exposes none.
Closing a tombstone returns `{error, einval}`.

Every `{error, Reason}` that reports an OS failure names the errno the syscall
actually set, the way `erl_errno_id()` does for C BEAM. A socket error crossing
`sendfile/8` therefore stays `econnreset` rather than collapsing to `eio`, and
an errno the platform does not name becomes `errno_<N>` rather than a
plausible-looking neighbour.

One known divergence remains. OTP's `prim_file` rejects a bare atom filename
outright, so `prim_file:read_file(foo)` is `{error, badarg}`; DREAM instead
reads the file named `foo`. Atom filenames belong to the `file` module, whose
`file_name_1/2` normalises them before `prim_file` sees them. DREAM's
interpreter delegates `file:read_file/1` and its siblings directly to these
BIFs, so that normalisation never runs and the atom arm cannot be removed here
in isolation: doing so would move the divergence from an internal ERTS module
onto the documented public API. Closing it requires the delegating intercept to
normalise the filename first.

`erl_prim_loader:read_file/1` deliberately collapses filesystem failures to the
loader's bare `error` atom. Other operations return their documented
`{ok, Value}`, `ok`, `eof`, or `{error, Reason}` shapes.

Public `file:sendfile/2,5` calls over classic TCP sockets cross a narrow
interpreter seam before OTP's `file.erl` socket-shape case. DREAM's classic
socket is a resource rather than a port or `{'$inet', Module, Handle}` tuple,
but the existing native `prim_file:sendfile/8` backend can consume it. The seam
handles only that classic resource representation: modern `socket` handles and
functional fallbacks continue through `file.erl`. The filename form opens,
transfers, and closes the source on one dirty-I/O worker; the raw-handle form
preserves `file:sendfile/5`'s `{chunk_size, Integer}` proplist validation before
using the same blocking transfer. Both return the exact `{ok, Bytes}` or
`{error, Reason}` wrapper shapes.

File positions and bulk-transfer byte counts stay in the host's unsigned
64-bit domain. Results that exceed DREAM's immediate integer range become
positive BEAM bignums, matching OTP's unsigned NIF constructors and Erlang-side
copy accumulation.

Open-handle `prim_file:copy/3` follows its Erlang clause guard before examining
either descriptor. A negative or non-integer length therefore raises
`function_clause` from `prim_file:copy/3`; any atom is a valid copy-to-EOF
sentinel, not only the conventional `infinity` atom.

Every typed `FileInfo` field keeps erly's optionality at the BEAM boundary.
An absent value becomes OTP's `undefined` atom, while a present value retains
its exact type and magnitude. DREAM does not invent zero, a timestamp, or an
enum value for metadata the host did not report.

Write-side iodata is flattened with an explicit heap work stack. Deeply nested
lists therefore do not consume one native stack frame per cons cell. Byte
integers are accepted only in list-head positions; binaries and improper
byte-aligned binary tails retain their existing shapes. A root byte integer,
an improper integer tail, partial bitstrings, and other leaves remain invalid.
Output and traversal-vector representability and reservation are checked before
growth so malformed or unrepresentable input fails at the typed BIF boundary.
This check does not claim that the operating system can always satisfy an
otherwise representable allocation.
The public `file:write_file` and `prim_file` write boundaries report invalid
iodata as `{error, badarg}`, matching OTP rather than leaking an internal
conversion exception. Their filesystem ordering intentionally differs:
`file:write_file/{2,3}` validates before opening and therefore leaves the path
unchanged, while `prim_file:write_file/2` opens first and may create or truncate
the path before returning `badarg`.

The filename encoding and undecodable-name policy live in per-VM settings, so
independent VMs in one process may use different `+fn` policies. The resolved
behavior is:

- `+fnl` uses Latin-1;
- `+fnu` uses UTF-8;
- `+fna`, or no explicit flag, resolves from the locale; and
- the `w`, `i`, and `e` suffix controls whether an undecodable name sends the
  OTP logger warning and is skipped, is skipped silently, or is returned as
  `{error, {no_translation, RawName}}`.

`list_dir_all/1` keeps undecodable names as binaries, independent of the warning
mode. The filename-policy tests compare these cases with the pinned OTP.

## Scheduler behavior

Selected frequent raw-handle operations run synchronously. This includes
bounded handle reads, seeks, and truncation. They never call
`Handle::block_on` from a scheduler thread.

Operations that may hold a thread for a long time use DREAM's dirty-I/O trap
path. Whole-file reads and writes, `open`, handle `write`, path metadata,
mutation, directory, and link calls, cwd operations, file-info writes,
`read_line`, `pread`, `pwrite`, `sync`, `datasync`, `advise`, `allocate`,
`copy`, and `sendfile` move their blocking work off the scheduler and park the
BEAM process until the result is ready. Path operations decode filenames and
options before parking. File-info writes additionally validate and convert the
complete record before worker admission. Workers return typed metadata, raw
paths, bytes, or POSIX results, and the process-owned reply term is built at
resume. Open validates the filename and modes before parking, then performs
the host open and post-open type check on the worker. Handle and whole-file
writes check cancellation between partial host writes. Public
`file:write_file/{2,3}` validates iodata before worker admission.
`prim_file:write_file/{2,3}` retains OTP's observable open-before-iodata-error
ordering by carrying the validated byte result to the worker and opening the
path before choosing between the write and `badarg` result. Directory workers
return raw names; `list_dir/1` converts them and stages any `+fnuw` logger send
when the original process resumes.
`prim_file:open/2` captures its VM-scoped controller before parking and carries
that capability to resource construction on the worker. The generic resource
owner registry marks the descriptor closed when the opener exits. If dirty I/O
currently holds the file guard, owner-down records a pending close without
blocking the scheduler; the worker completes the close as it releases the
guard.
`prim_file:read_line/1` keeps scanning until newline or EOF with no fixed
line-size cap, so the complete scan runs on the worker and checks cancellation
between reads. For `file:copy/2,3`, the interpreter performs only the pure
filename-shape check; opening both paths and transferring their bytes run
together on the worker. Open-handle `prim_file:copy/3` uses the same offload
boundary. Tokio-backed drives use Tokio's blocking pool.
No-runtime drives share four reusable standard workers per VM and a bounded
waiting queue; saturation raises `error:system_limit` instead of creating an
unbounded number of host threads. Both runtime flavors share cancellation,
completion wakeups, and per-VM blocking-pool accounting. Their result carrier
depends on whether that operation has joined the selected destination-build
boundary. A direct call outside a scheduler slot stays synchronous because
there is no process to park and resume.

### Selected sync and datasync resume

Under `term-heap-kernel-migration`, `prim_file:sync/1` and
`prim_file:datasync/1` are the first file operations on the destination-scoped
resume path. Descriptor validation and `File::try_clone` happen before worker
admission. A malformed descriptor still raises `function_clause`, and an
already closed descriptor still returns `{error, einval}` without parking.

An attributed scheduler call sends only the cloned file handle and plain
`Result<(), rustix::io::Errno>` worker result across the blocking boundary. The
future retains cancellation and a constructor for one move-only
`SyncResumeRecipe`; it contains no DREAM `Term`, execution word, root handle,
or process-heap borrow. A worker that terminates without publishing its result
selects the operation's dead recipe, which resumes as `{error, closed}`.

The scheduler consumes the recipe under one `ResumeContext`. Success builds
the `ok` atom. An operating-system error builds `{error, Reason}` from the
canonical POSIX atom. Worker death builds `{error, closed}`. All three use the
destination `TermBuilder` and one `PreparedTermBuildPlan`, then publish X0 only
after the complete root inventory and destination install succeed. Build,
atom-resolution, stale or dead destination, and install rejection leave no
partially published result. The shared trap terminal converts a consumed
failed recipe into the scheduler's defined resident failure outcome rather
than running post-call bytecode with an empty X0.

Dropping a parked trap cancels queued work and prevents later publication.
`fsync` and `fdatasync` are single host syscalls, so cancellation does not
claim to interrupt a syscall already executing. A call with no scheduler-slot
attribution runs the operation and legacy term builder synchronously with a
never-cancelled token. The trap helper rejects treating a live scheduler with
missing attribution as that off-slot case.

This is a bounded producer cut, not a claim that every file trap has migrated.
Open, read, write, path, metadata, directory, copy, sendfile, and the remaining
manual file producers retain their existing result paths until each complete
producer and consumer boundary joins the selected resume protocol.

The portable `copy` and `sendfile` write loops retry short writes but require
each successful write to consume at least one byte. A non-empty zero-progress
write follows erly's ordinary `WriteZero` to `enospc` mapping, releasing the
worker with a typed error instead of spinning indefinitely.
The portable `copy` fallback allocates at most its 128 KiB transfer chunk and
bounds that buffer by a smaller finite byte limit. A zero-byte copy allocates no
transfer buffer.

The `dirty_offload` benchmark measures the handoff cost and the point at which
offloading becomes worthwhile:

```console
cargo bench -p dreamvm-bif-file --bench dirty_offload
```

## Embedded application files

This crate exposes the term conversion for virtual file metadata. The
interpreter uses it when a path belongs to an embedded runtime or application
archive; the code server remains the source of archive bytes and metadata.

Embedded entries report their exact uncompressed size, file or directory type,
and normalized mode. They are read-only, with `access = read`, unavailable
timestamps set to `undefined`, one link, and zero-valued device, inode, uid, and
gid fields. Application bundles reject symlinks, so archive stat and lstat have
the same result. Paths outside a registered virtual root continue to the host
filesystem.

## Platform notes

`read_handle_info/{1,2}` borrows the open `File` and delegates to
`erly-file-host-core`'s handle-metadata operation. The host asks the handle for
metadata directly rather than resolving its path again, so an open file remains
inspectable after unlink and reports a zero link count on Unix. The shared erly
conversion keeps its `#file_info{}` and time rendering aligned with path
metadata without depending on Linux procfs.

Under `+fnuw`, the process-aware `prim_file:list_dir/1` sends the same
five-element warning event as OTP's `prim_file:list_dir_convert/3`, including
the caller pid, group leader, microsecond timestamp, and legacy error-logger
tag. The send is best-effort because `logger` may not exist during early boot.

Linux `sendfile/8` uses the kernel's zero-copy `sendfile(2)` path. Other Unix
targets use a functionally equivalent chunked `pread` and `write` fallback.

## Verification

The crate's integration tests exercise registered BIF entries against real
temporary files. They cover reply shapes, error ordering, filename policies,
raw handles (including closed, malformed, and open-unlinked metadata),
positioned I/O, copying, sendfile, and virtual metadata. The workspace
differential test runs representative `file:*` and `prim_file:*` behavior on
DREAM and the `mise.toml`-pinned C BEAM:

```console
cargo test -p dreamvm-bif-file
cargo test -p dreamvm --test file_diff_oracle
cargo test -p dreamvm-cli --test dream_prim_file_controller_diff
just gate
```

The `sync_datasync` unit rows pin successful `sync` and `datasync` calls and
the closed-descriptor `{error, einval}` boundary on the off-slot path. The
selected migration additionally compiles those operations through
`trap_io_cancellable_resume_with`. Shared native-trap evidence proves that an
attributed worker result carries only a `ResumeRecipe`, cancellation retires
the parked owner, and an empty or dead worker selects the caller's dead recipe.
Shared `ResumeContext` and scheduler destination evidence covers one-shot
terminal latching, build and install rejection, stale or dead destinations,
complete root inventory, atomic X0 publication, and retirement after process
exit. Those shared rows prove the generic terminal law; they do not imply that
the other file producers named above have migrated.

When changing BEAM-visible behavior, verify the contract in the pinned OTP
source and add the failing DREAM case before the fix. Prefer a real file or
compiled `.beam` consumer over a fabricated interpreter result.

## Dependencies

- `dreamvm-term`, `dreamvm-error`, `dreamvm-atom-table`, and
  `dreamvm-resources` provide terms, exceptions, atom access, and VM-local
  runtime state.
- `dreamvm-bif-traits` and `dreamvm-bif-macro` define the native BIF surface.
- `dreamvm-bif-inet` supplies the socket resource used by `sendfile/8`.
- `erly-file-host-core` and `erly-file` own filesystem behavior and typed
  results.
- `erly-symbols` owns canonical atom identity.
