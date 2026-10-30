# dreamvm-bif-file

Read-only opens of embedded or archive filenames use the canonical virtual
reader through the original raw descriptor as well as native file devices.
The booted OTP file server therefore reaches the same byte authority when its
file_io_server opens a raw descriptor.
`file:consult/1` therefore streams the original archive bytes through its
loaded parser. Immutable write and append opens return `eacces`; descriptor
writes and truncation return `ebadf`. Sequential and positioned reads and seeks use the
original immutable bytes and shared descriptor close/owner-down protocol.
Operations requiring a host FD, including sendfile duplication, native-handle
extraction and handle metadata, return a typed unsupported result for this
backing rather than fabricating a host descriptor or metadata.

The selected open continuation retains the executing VM's loader source at
original call admission. Path and mode validation precede virtual lookup on
the existing dirty-I/O worker. OTP `file.erl` consult/open and
`file_io_server.erl` raw opening retain their existing parser and device
process; no separate consult implementation or server replacement is used.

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

On Unix, `prim_file:internal_name2native/1` is the selected filename codec
used by OTP's `encode_path/1`. It retains the original argument in the existing
bounded path continuation, accepts raw binary names or nested proper character
lists, and rejects atoms, embedded NUL, improper lists, and invalid codepoints.
Character lists use the VM's resolved UTF8 or Latin1 filename policy; binary
names preserve raw bytes. The result has exactly one trailing NUL. Completed
bytes survive destination refusal, so retry does not repeat conversion or add
another terminator. Windows native wide-character conversion is not provided
by this Unix leaf.

On Unix, the selected private `prim_file` metadata leaves retain a bounded
encoded-path projection and offload each owner, permissions, or time syscall
separately. OTP's wrapper retains operation ordering and partial failures.
Numeric arguments are checked before path marshaling; encoded paths accept
only a binary with OTP's exact private NIF termination rule. Permission masking and
retry follow OTP, and creation time is checked but not applied on Unix.
No combined write-info helper replays earlier metadata effects.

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

The selected raw-file read cache uses the canonical `prim_buffer` resource
from `dreamvm-resources`. Sequential reads, seek, write and truncate borrow
those same bytes. Positioned writes clear that cache before their syscall;
generation refusal preserves the original cache and prevents the effect.

The private `prim_file:ipread_s32bu_p32bu_nif/3` leaf retains the
canonical resource and numeric roles through dirty-worker admission. OTP's
wrapper owns descriptor Data and controller qualification. The worker holds
the same pending-close guard across header and payload reads, preserving file
position, unsigned big-endian header words, maximum-size and partial-EOF
semantics. Numeric and allocation errors follow the pinned NIF contract.

Handle metadata uses only `prim_file:read_handle_info_nif/1`. Its worker
borrows the canonical live handle and returns the bare file-info record with
POSIX times. The shipped OTP wrapper owns descriptor Data matching, option
parsing, time conversion and its `error:_` catch. Public `read_handle_info`
interception does not duplicate those rules.

## Native surface

The ordinary crate build uses the canonical lexical term boundary. Native
bodies publish `BifRegistration` through macro inventory. The replaced static
registry, raw operation modules, owning reply builder, and callback trap-send
helpers are absent. Workers return semantic replies for construction on the
resumed caller's heap.
Raw descriptors publish OTP's Data map with `handle` and `owner`, and
readable descriptors also publish `r_buffer` and the exact `r_ahead_size`
term. Each selected operation qualifies the current map owner, then projects
source-free handle, buffer and numeric facts while its original descriptor
and Data roots remain occupied. Decoding refusal retains those same roots;
completed argument facts remain in the existing continuation until worker
admission. The handle contains host-file lifetime and its original owner-death
hook, not a second read capability or policy. Copied descriptors use their
current Data fields. The shipped OTP `internal_get_nif_resource/1` wrapper
owns resource extraction and controlling-process errors, including arbitrary
handle terms and closed resources.
Numeric projection reuses the canonical synchronous RegionSet number
contract. Observed traversal work is debited, but that does not make the
traversal resumable or the number library's final allocation independently
fallible. Read-ahead terms are retained exactly at open, not numerically
normalized before OTP's read operation inspects them.
The scheduler-facing `duplicate_selected_sendfile_resource` operation locks
the existing file resource and duplicates its live descriptor only after
socket writer admission. A closed resource returns the host `EINVAL` error.
This operation does not install a second file resource or retain a callback
adapter. The socket sendfile consumer owns and retires the returned
`std::fs::File` through its selected writer lifecycle. Classic transfer uses
that file directly; the modern Unix socket converts it to its descriptor type
at consumption.
`prim_file:list_dir/1` has one canonical lexical ProcessBIF registration in
the ordinary authority. Its process-owned continuation retains the caller
identity and projects the path before dirty-I/O admission;
the scheduler supplies the later group-leader, logger, and term-building
authority. `prim_file:list_dir_all/1` shares that rooted path and terminal,
but keeps undecodable filenames as binaries independently of the warning
policy.

The selected `prim_file:get_cwd/0` and `erl_prim_loader:get_cwd/0`
providers run the host query on the blocking pool and build their replies
in the resumed process. The loader retains its bare `error` result for a
host failure; `prim_file` returns the POSIX reason.
The selected `prim_file:set_cwd/1` continuation retains the path as a resident
root while it applies the bytecode wrapper's filename checks in bounded byte
slices. For a binary under native UTF-8,
it checks translatability before the NUL check, matching the order in OTP's
`is_path_translatable/1` and `encode_path/1`; an untranslatable binary returns
`{error, no_translation}`. Invalid paths return `{error, badarg}`. A Latin-1
charlist encodes one byte per code point and rejects code points above 255.
Only the validated host path enters the blocking worker. The caller receives
bare `ok` or the exact POSIX error through the destination-owned file reply.
The former owning-term `set_cwd/1` callback and static registry row are gone.
`prim_file:delete/1`, `make_dir/1`, and `del_dir/1` share a selected rooted
one-path continuation. It applies `encode_path/1` validation without
`set_cwd/1`'s extra translatability precheck, sends only the validated path to
the blocking worker, and builds bare `ok` or the POSIX error in the caller.
The host adapter retains OTP's directory removal error mapping. Their old
owning-term callbacks and static rows are gone.
`prim_file:rename/2`, `make_link/2`, and `make_symlink/2` use a selected
two-path continuation. It validates and encodes the source path first, then
the destination, as the pinned OTP `prim_file.erl` wrappers do. Both arguments
remain process roots until projection ends, and no host operation runs when
either path fails. The dirty worker receives only the two validated host
paths; the resumed process builds `ok` or `{error, Posix}`. The host adapter
retains OTP's rename errno adjustment and Unix link behavior. Their old
owning-term callbacks and static rows are gone.

On Unix, `prim_file:altname/1` uses the same rooted one-path collector.
Pinned OTP evaluates `encode_path/1` and marshals the native path before its
Unix NIF returns `ENOTSUP`, so a malformed name returns `{error, badarg}`
first. A valid path takes the dirty-I/O terminal and returns `{error, enotsup}`
without querying the filesystem. The former owning-term callback returned
`enotsup` before validating the name and has been removed.

`prim_file:read_link/1` and `read_link_all/1` also use the rooted one-path
collector. The worker reads a symlink target as raw host bytes and the resumed
process builds the result under the boot-resolved filename encoding. A target
that cannot be decoded returns `{error, einval}` from `read_link/1`; the
`read_link_all/1` form retains those bytes as `{ok, Binary}`. Under Latin-1,
each byte decodes to one list element. Their owning-term callbacks and static
rows are gone.

The selected `prim_file:read_file/1` continuation retains the filename as a
process root until it becomes a host path. The cancellable dirty-I/O worker
reads raw bytes in chunks and returns a typed success, POSIX failure, or
cancelled result; the caller builds `{ok, Binary}` or `{error, Reason}`. The
owning-term callback and static row are gone. A top-level atom returns
`{error, badarg}`, as OTP's `internal_name2native/1` requires. The public
`file:read_file/1` route must reach OTP `file.beam` for atom names so its
`file_name/1` conversion runs before this private provider.

The host-file branch of `erl_prim_loader:read_file/1` uses that same rooted
path collector and cancellable worker. Its destination reply is `{ok, Binary}`
on success and the bare atom `error` for malformed paths, filesystem failure,
or cancellation, as OTP's `check_file_result/3` specifies. The old owning-term
callback and static row are gone. The interpreter still serves paths owned by
the primary or embedded archive before this host BIF is selected.

Selected `erl_prim_loader:get_file/1` retains the caller's filename root while
its process-aware lexical BIF takes one ordered code-path snapshot. Its
cancellable worker reads each basename candidate in order, joining the path
and filename with OTP's literal `/`. Each candidate may come from a host
directory or the primary, embedded, or `.ez` archive. It stops at the first
success or `emfile`; after other errors it tries the next path. The reply is
`{ok, Binary, FullName}` with the winning candidate name, or the bare atom
`error`. Atom filenames follow OTP's `atom_to_list/1` conversion. The filename
collector and `FullName` reply use the boot-resolved native encoding,
including Latin-1. The owning-term callback and static row are gone.

For a final POSIX error other than `enoent`, `enotdir`, or `einval`, the
worker returns a rootless logger description with the bare `error` reply.
The scheduler resolves the current registered logger and publishes its one
event before releasing the parked caller. When no logger is registered, it
prints OTP's fixed label tuple and the Report charlist to stdout in that order
before releasing the caller.
For a registered port, the scheduler publishes OTP's `badsig` signal to its
connected process while leaving the port alive.

Selected `erl_prim_loader:list_dir/1` uses the rooted
`prim_file:list_dir/1` path collector and cancellable directory worker for
host directories. The loader owns a frozen virtual-directory source, so an
`.ez` directory is listed on that worker rather than probed as a host
directory. The interpreter answers embedded and primary archive paths from
their in-memory snapshots. Host success retains OTP's directory-name order
and filename warning policy; translation failure and ordinary host errors
become the bare atom `error`. An uncommon POSIX error publishes the typed
`list_dir` logger event before the caller's bare error return. The old
owning-term callback and static registry row are gone.

The host-file branch of `erl_prim_loader:read_file_info/1` now uses the same
rooted path collector and dirty-I/O terminal as selected private metadata.
It builds `{ok, #file_info{}}` with local timestamps or the bare atom `error`.
The owning-term callback and static row are gone. Pinned OTP
`erl_prim_loader.erl` routes this request through `prim_read_file_info/3` and
`check_file_result/3`; the existing real BEAM application bundle probe covers
the loader's success and missing-file result. The interpreter still answers
primary and embedded archive paths before selecting the host BIF. Its direct
host fallback also needs the `check_file_result/3` logger side effect for
uncommon filesystem errors.

Selected `prim_file:read_file_info/{1,2}` and `read_link_info/{1,2}` retain
the path as a process root and build `{ok, #file_info{}}` or `{error, Posix}`
from the dirty-I/O terminal. The `/1` forms use local-time `stat` or `lstat`.
The `/2` forms also retain the options root while walking OTP's
`proplist_get_value(time, Opts, local)` grammar. A malformed list raises
`function_clause` before the path is inspected. The first `time` entry wins;
`posix`, `local`, and `universal` select the corresponding timestamp shape.
An unknown value reaches the filesystem first, so a missing file yields
`{error, enoent}` and an existing file yields `{error, badarg}`. All four
owning-term callbacks and static rows are gone. A bare atom path returns
`{error, badarg}` on these private paths. Public `file:read_file_info` and
`file:read_link_info` atom calls must enter OTP `file.beam` so its filename
conversion runs first.

The Unix-only private `prim_file:get_device_cwd_nif/1` has a selected lexical
registration. It classifies the entire resident integer without copying a
boxed bignum, rejects values outside C `int` and non-integers with `badarg`,
then builds `{error, enotsup}` in the caller's destination. No raw callback or
separate private registry row remains for this helper.

Together the native entries include:

- whole-file and path operations: read, write, delete, rename, directory
  listing, directory creation and removal, links, current directory, Unix
  per-drive current-directory rejection, and file metadata;
- raw handles: open, close, write, read, read-line, position, truncate, sync,
  datasync, and handle metadata;
- positioned and bulk I/O: `pread`, `pwrite`, `copy`, `sendfile`,
  `ipread_s32bu_p32bu`, `advise`, and `allocate`;
- loader access through `erl_prim_loader:read_file/1`; and
- VM-local filename encoding through `file:native_name_encoding/0`.

`file:native_name_encoding/0` is a scalar terminal in the ordinary runtime. Its body reads the same VM-local resolved policy and
returns the canonical `utf8` or `latin1` atom directly. It retains no argument
or owning term role and does not route through an interpreter fast path.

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
The selected private registration follows the local loaded NIF stub, keeping
the helper absent from ordinary MFA lookup and `module_info(exports)`.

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

Raw positioned I/O is part of the canonical provider inventory in the selected
composition. `prim_file:pread/{2,3}` and `prim_file:pwrite/{2,3}` retain the
descriptor, list spine, tuple fields, and iodata as process-owned roots while
they classify the request. Iodata copying is bounded to 64 KiB per yielding
slice. Only the projected descriptor resource, numeric plan, and owned bytes
enter the blocking worker, which locks the original descriptor rather than a
cloned host file. Close and controller-down ordering retain that exact resource.

Positioned writes wipe the descriptor's sequential-read cache without
rewinding its physical position. The scalar form converts iodata before that
wipe; the list form wipes before traversing requests, including an empty or
malformed list. Record admission checks the descriptor tag and resource owner;
the module field does not restrict private `prim_file` operations, matching
OTP's `get_fd_data/1`.

The list forms preserve OTP's progressive effects. Each valid pwrite pair is
performed in order, and writes before a later malformed pair remain visible.
The returned `{error, {N, Reason}}` counts only complete preceding pairs.
Empty vectors return before consulting a closed descriptor. A structurally
invalid leading pair raises `function_clause`; invalid iodata is the value
`{error, badarg}`; and numeric type and range failures remain distinct as
`badarg` and `einval`. Blocking-pool rejection raises `system_limit` without
opening, reading, or writing the descriptor. Dropping a parked operation
cancels its worker and releases the exact retained handle, allowing a pending
controller-down close to complete.

Every `{error, Reason}` that reports an OS failure names the errno the syscall
actually set, the way `erl_errno_id()` does for C BEAM. A socket error crossing
`sendfile/8` therefore stays `econnreset` rather than collapsing to `eio`, and
an errno the platform does not name becomes `errno_<N>` rather than a
plausible-looking neighbour.

Private filename providers reject bare atoms. Public `file` atom filenames
enter the loaded OTP wrapper for its filename normalization before reaching
the native provider.

`erl_prim_loader:read_file/1` deliberately collapses filesystem failures to the
loader's bare `error` atom. Other operations return their documented
`{ok, Value}`, `ok`, `eof`, or `{error, Reason}` shapes.

Public `file:sendfile/2,5` calls over classic TCP sockets use the canonical
lexical `file:sendfile/5` bridge described below. Canonical classic sockets
retain their Port handles; native Rust callers can retain typed Resources.
The bridge qualifies their existing backing; modern socket handles and functional fallbacks
continue through OTP's `file.erl`. The filename form retains OTP's open,
transfer, and close sequence. Both forms return the exact `{ok, Bytes}` or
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
return raw names. The `list_dir/1` provider first projects the filename
through its process-owned yielding continuation. Its worker then carries only
raw names, filename-policy scalars, and caller identity. At resume, one
purpose-specific destination transaction samples the caller's current group
leader, registered `logger`, and time for each `+fnuw` warning, prepares every
warning and the directory return, and publishes the warnings in OTP order
before the caller can observe the return. `+fnui` drops invalid names silently,
and `+fnue` returns the exact `{error, {no_translation, RawName}}` result
without a warning.

A prepublication refusal retains the same host-only request and parked future.
It publishes neither warning nor return, and a later scheduler slot retries
without repeating the filesystem operation. The refused pid is excluded only
for the rest of that slot, so another ready trap can settle. Process exit and
cancellation retire the request without a late warning or return.
`list_dir_all/1` retains its separate directory reply path.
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
completion wakeups, and per-VM blocking-pool accounting. Workers carry plain
filesystem results and a semantic
`FileReply` graph. A single-use resume recipe builds that graph through the
exact destination's `TermBuilder`; no process-local `Term`, `OffHeapTerm`, or
reference-counted heap node crosses the worker boundary. Open carries the
resource reference itself, while file metadata, positioned I/O, directory
names, paths, and transfer counts remain typed host data until completion.
Worker death builds `{error, closed}` through the same destination recipe.
Dropping a parked trap cancels its token, and checkpointing file loops retire
without publishing a result. The lexical callback requires its admitted process capability; worker and
terminal ownership do not escape that boundary.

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
The destination terminal resolves the current registered logger and group
leader at settlement, drops a warning safely if that logger is absent or
dying, and keeps multiple invalid-name warnings in OTP's observed order.

Linux `sendfile/8` uses the kernel's zero-copy `sendfile(2)` path. Other Unix
targets use a functionally equivalent chunked `pread` and `write` fallback.

## Verification

Typed filename checks remain crate-local. Existing real `.beam` differentials
cover raw handles, positioned I/O, and directory warning order against the
`mise.toml`-pinned C BEAM. Run the affected real file, controller, or warning
consumer while iterating; follow the working loop for integration validation.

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

Positioned-I/O and reply helpers retain typed host requests and semantic replies.
Their inverse owning-term callbacks and representation-specific tests are absent.

`prim_file:open/2` projects rooted filenames and mode lists in bounded slices,
then admits a dirty-I/O worker with the exact controlling process capability.
Nested filename lists use a fallible explicit stack; binaries retain native raw
bytes. The worker publishes a semantic resource descriptor whose existing owner
hook closes the file on process death. Cancellation discards the unpublished
file or descriptor, and worker refusal precedes filesystem effects. Mode-prefix
translation preserves native filesystem-error precedence before the wrapper's
improper-list failure. Other handle-operation producer gaps remain separate.

Selected `close/1` and `write/2` project the same descriptor resource and
controlling identity before admitting dirty work. Writes retain bounded-rooted
iodata collection, including rejection of integer top-level values and improper
integer tails. Close, write, and owner-down cleanup serialize on the descriptor's
existing pending-close mutex. The improper open-mode terminal carries the
`prim_file:build_fd_data/5` synthetic frame through the existing owned-exception
cohort boundary. Sequential reads use the descriptor's same resource owner.

Sequential selected reads retain read-ahead bytes inside the existing
descriptor resource. `read/2` consumes buffered bytes before requesting the
remaining native read; `read_line/1` retains the suffix and translates CRLF
only on a complete line. Buffer-only reads remain available after native
close, as in the pinned `prim_file` wrapper. Writes restore the logical
position before replacing cached bytes. Malformed-read exception frame
validation remains part of the integrated closeout.

Selected descriptor positioning, truncate, sync and datasync use the same
rooted handle producer and resource worker. Current-relative positioning
subtracts unread cached bytes before clearing that cache. Truncate restores
the logical position, while sync leaves read-ahead state intact. Offsets are
classified through canonical numeric observations; host seeks remain signed.

Selected `read_handle_info/{1,2}` reads metadata under that same descriptor
lock without reopening its path, including after unlink. Its options use the
same bounded `time` proplist parser as path metadata before descriptor
admission. The wrapper catches descriptor and controller errors as the value
`{error, badarg}`, while malformed options outside that catch still raise
`function_clause`. Invalid time formats reach native metadata before refusal.

Selected `get_handle/1` returns the native descriptor bytes under that same
owner and lock. Unix uses the native C `int` representation; Windows uses its
native handle representation, as in OTP's `efile_get_handle`. The returned
bytes remain opaque and do not duplicate the descriptor or its ownership.

Selected `prim_file:advise/4` and `allocate/3` resolve the controlling
resource before classifying their rooted range arguments. Both dirty-I/O
operations serialize with close and owner-down on the same descriptor lock,
check cancellation before a native effect, and leave the logical position
and read-ahead cache intact. Nonnumeric ranges return `badarg`; negative,
floating, or out-of-range numbers and invalid advice return `einval`.
Allocation preserves native errors and retries interrupted calls. Linux
uses safe `rustix` allocation followed by the safe `nix` POSIX fallback,
as in OTP's Unix file implementation. Windows allocation returns `enotsup`;
advice is a successful recommendation there. On Unix the pinned OTP
`efile_advise` treats positive POSIX advice errors as success, and the
selected worker preserves that result.

Apple allocation follows OTP's EOF-relative `F_PREALLOCATE` path through
safe `nix` calls: it preserves the descriptor position, succeeds without
truncation for an already covered range, tries contiguous then unrestricted
allocation of only the missing extent, and truncates to the requested end.
DragonFly uses the safe POSIX allocation call directly. Syscall references
are gated to the safe libraries' target availability; targets without the
allocation primitive return OTP's unsupported-operation result. Advice
remains a successful recommendation when no native advice primitive exists.

## Classic socket sendfile

The selected `file:sendfile/5` bridge recognizes VM-qualified classic inet
Port or Resource handles and a raw `prim_file` descriptor. A TCP socket in
its current Connected role supplies the writer. A canonical listener shares
the same socket state type but returns `enotconn` before acquiring the writer.
Listener and UDP handles retain their driver-specific refusals,
and closed typed allocations return `einval` after file-controller validation.
Other socket and descriptor shapes return `NotHandled` before argument mutation,
preserving OTP's wrapper.
The public filename `/2` continues through OTP's open, `/5`, and close sequence.
The rooted continuation performs the first-match `chunk_size` option lookup,
then validates numeric shape, the file controller, socket owner, numeric range,
and transport in that order. Range refusal precedes listener and UDP refusal.
The native path ignores the validated chunk option as OTP's native path does.

One buffer and one existing blocking-worker credit are admitted before transfer.
The async operation holds the socket's canonical write-half lock across bounded
positioned reads and ordinary readiness-driven writes. The file is duplicated
on that worker after writer admission. Each read returns the same descriptor,
buffer and worker credit. Positioned reads leave the source offset unchanged;
partial writes advance only their successfully written prefix. Cancellation
retires the async writer and leaves an in-flight read owning its own descriptor
and buffer. It cannot perform a later socket write. Results remain semantic
byte counts or errors until the resumed caller installs its reply.

Classic sendfile projects the socket through the current provider VM's typed
input qualifier. Its original socket root remains occupied through descriptor
validation and terminal publication. A qualified closed Port preserves the
existing file/controller and socket error order; an unfamiliar live linked
port retains the shipped wrapper. No Resource identity is fabricated for a
closed Port, and the transfer borrows the canonical socket's same backing.
