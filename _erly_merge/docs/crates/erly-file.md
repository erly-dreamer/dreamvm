# erly-file

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-etf`, `erly-rpc`)
Peer-OTP: 26.0+ (per `docs/stewardship/peer-otp-range.md` default)

## What this crate is

The sans-io codec in the OTP file capability triplet. It covers
whole-file, directory, metadata, and link operations:

- `file:read_file/1` -- read a file's byte contents.
- `file:write_file/2,3` -- replace, append, or exclusively create a file.
- `file:list_dir/1` -- list a directory's entries.
- `file:read_file_info/1,2` -- stat a file or directory.
- `file:delete/1`, `rename/2`, `make_dir/1`, `del_dir/1` -- mutate paths.
- `file:change_owner/2`, `change_mode/2`, `change_time/2` -- update metadata.
- `file:read_link/1`, `read_link_info/1,2`, `make_link/2`,
  `make_symlink/2` -- inspect and create links.

No static-analysis counterpart. The wire shapes are straightforward
enough that this crate is at once the codec and the offline
representation. The live callers `erly-file-blocking` and
`erly-file-tokio` drive the RPC round trips.

Caller profile: tool builders writing deployment agents, observability
sidecars, forensic tools, configuration introspection utilities, or any
Rust service that needs to read files or inspect file-system metadata on
a remote BEAM node. The sans-io shape lets the same encoders and
decoders appear in offline / replayed contexts without pulling in the
blocking-I/O stack.

Reference: pinned OTP 29.0.1 `kernel/src/file.erl:201-227`,
`481-623`, `655-1017`, `1120-1235`, `2604-2673`, and
`kernel/include/file.hrl`.

## Scope

### Crate-wide shape

Public encoders cover every operation listed above. Decoders return
`Vec<u8>`, `Vec<String>`, `String`, `FileInfo`, or `()`. Supporting
types include `FileType`, `Access`, `FileTime`, `FileTimeFormat`,
`FileInfoOptions`, `FileDateTime`, `WriteFileOption`, and
`PosixError`. All functions are pure. No I/O, no `Adapter`, no
connection management.

The blocking and tokio clients call these encoders, drive one round
trip, and feed replies to these decoders.

### Encoders

- `encode_read_file_call(path: &str) -> RpcEnvelope` -- the
  `file:read_file(Path)` call. Path is encoded as a charlist (list of
  Unicode codepoints), which is the canonical form that OTP's
  `file_name/1` coercion accepts over dist connections.
- `encode_list_dir_call(path: &str) -> RpcEnvelope` -- the
  `file:list_dir(Dir)` call. Dir is encoded as a charlist.
- `encode_read_file_info_call(path: &str) -> RpcEnvelope` -- the
  `file:read_file_info(Path)` call (one-argument form; uses the
  default `{time, local}` option). Path is encoded as a charlist.
- `encode_read_file_info_with_opts_call(path: &str, time_format: FileTimeFormat) -> RpcEnvelope`
  -- the `file:read_file_info(Path, [Opts])` two-argument form. Encodes
  a `{time, local | universal | posix}` option. Use
  `FileTimeFormat::Posix` to request POSIX epoch seconds in the time
  fields. Reference: `kernel/src/file.erl:342-343, 655-666`.
- `encode_read_file_info_with_options_call` and
  `encode_read_link_info_with_options_call` encode `{time, Format}` and
  optional `raw` file-info options.
- `encode_write_file_call` and `encode_write_file_with_options_call`
  encode bytes as an Erlang binary. `WriteFileOption` covers append,
  exclusive, raw, sync, delayed-write, and compression modes. OTP
  implicitly adds `write` and `binary`.
- Path mutation and link encoders use charlist paths. Two-path
  operations preserve OTP argument order.
- `FileDateTime` encodes the calendar tuple accepted by
  `change_time/2`; invalid values remain peer-side `badarg` results.

### Mutation and link replies

`parse_mutation_reply` decodes the bare `ok | {error, Reason}` shape
shared by file mutations. The caller supplies the exact call label so
errors retain the originating function and arity.

`parse_read_link_reply` decodes `{ok, Filename}` to `String`.
`read_link/1` does not return raw binary names; OTP reports `einval`
when a target cannot be translated. Malformed apparent successes
become `FileError::InvalidFilename`.

`parse_file_info_reply` handles both stat and lstat replies.
`read_link_info` reports `FileType::Symlink` instead of following the
link.

### Per-BIF reply shapes

**`read_file/1`**

OTP returns `{ok, Binary}` on success or `{error, Reason}` on failure.
`Binary` is a binary term; `Reason` is a posix atom (see `PosixError`)
or occasionally a non-posix atom such as `system_limit`.

The `max_bytes` parameter on `parse_read_file_reply` is a correctness
bound on the returned payload (not a security limit, not a hard ceiling
on transient heap during ETF decode -- the wire bytes have already been
materialised into `Term::Binary` by the time the check runs). Passing
`None` accepts any size. Exceeding the cap returns
`FileError::FileTooLarge { size, cap }` rather than handing the caller
data it asked us to reject.

**`list_dir/1`**

OTP returns `{ok, [Filename]}` or `{error, Reason}`. In default mode
(no `+fnu` flag), filenames are charlists (lists of Unicode codepoint
integers). Each filename is decoded to a Rust `String`.

The list does not include `.` or `..` entries (OTP guarantees this).

**`read_file_info/1` and `read_file_info/2`**

OTP returns `{ok, #file_info{}}` or `{error, Reason}`. On the dist
wire `#file_info{}` arrives as a 14-field tuple:
`{file_info, Size, Type, Access, Atime, Mtime, Ctime, Mode, Links,
MajorDevice, MinorDevice, Inode, Uid, Gid}`.
`parse_read_file_info_reply` handles both the one- and two-argument
encoder outputs; it detects the time representation from the wire
term (calendar tuple vs integer) rather than needing a separate decoder.

Time fields are either calendar tuples `{{Y,M,D},{H,Mi,S}}` or POSIX
epoch integers, depending on the `{time, ...}` option used at call time.
The `FileTime` enum carries both shapes:
- `FileTime::Calendar { year, month, day, hour, minute, second }` --
  produced by `{time, local}` (default) or `{time, universal}`.
- `FileTime::Posix { seconds }` -- produced by `{time, posix}`.

The `FileTimeFormat` enum encodes the option: `Local | Universal | Posix`.
Pass `FileTimeFormat::Posix` to `encode_read_file_info_with_opts_call` for
cross-machine / cross-timezone comparisons.

No conversion to `SystemTime` is attempted (calendar-to-unix-epoch
conversion requires a timezone, which we do not assume; posix-to-SystemTime
is a one-liner for callers who want it).

`FileInfo` has 13 fields, mirroring the 13 data fields in OTP's
`#file_info{}` record (the `file_info` tag atom is wire-format only).
`kernel/include/file.hrl` permits the atom `undefined` in every slot, so every
Rust field is an `Option`. `None` means the peer reported `undefined`; the
decoder never substitutes zero or a guessed enum value.
- `size: Option<u64>` -- file size in bytes.
- `file_type: Option<FileType>` -- see `FileType` enum.
- `access: Option<Access>` -- see `Access` enum.
- `atime: Option<FileTime>` -- last access time.
- `mtime: Option<FileTime>` -- last modification time.
- `ctime: Option<FileTime>` -- last status-change time on Unix; creation time
  on Windows.
- `mode: Option<u32>` -- Unix permission bits (or Windows approximation).
- `links: Option<u32>` -- number of hard links.
- `major_device: Option<u64>` -- filesystem id (Unix) or drive number
  (Windows).
- `minor_device: Option<u64>` -- minor device.
- `inode: Option<u64>` -- inode number.
- `uid: Option<u32>` -- owner uid.
- `gid: Option<u32>` -- owner gid.

**`FileType` enum**

Covers the documented OTP atom set from the `type` field of the
`#file_info{}` record in `kernel/include/file.hrl`:
`Device | Directory | Other | Regular | Symlink`. An additional
`Unknown(String)` variant carries forward-compat atoms that OTP might
add in future releases. Note: `Other` is a *valid* OTP value (FIFOs,
sockets, etc.); `Unknown` is the erly-side "unrecognised atom" bucket.
These are distinct roles.

**`Access` enum**

Covers the closed set from the `access` field of the `#file_info{}`
record in `kernel/include/file.hrl`:
`Read | Write | ReadWrite | None`. Unknown access atoms surface as
`WrongFieldType` rather than a passthrough variant; the access-mode
set is not expected to grow.

### Error type

`FileError` covers the codec-side failure modes:
- `BadRpc { call, reason }` -- `{badrpc, Reason}` remote-crash envelope
  from `rpc:call/4`; moves the full reason term into the error verbatim,
  preserving its nested storage.
- `BadArg { call }` -- OTP returned `{error, badarg}` (API misuse on
  the remote side). Distinct from the posix set per `file.erl:1073`.
- `Terminated { call }` -- OTP returned `{error, terminated}` (the file
  process or port was terminated mid-call). Distinct from the posix set
  per `file.erl:1073`.
- `SystemLimit { call }` -- OTP returned `{error, system_limit}` (e.g.
  too many open file descriptors). Distinct from the posix set per
  `file.erl:1073`.
- `Posix { call, reason: PosixError }` -- OTP returned `{error, atom}`
  where the atom is in the `posix()` type from `file.erl:315-333`.
- `FileTooLarge { call, size, cap }` -- `max_bytes` cap exceeded.
- `UnexpectedReply { call, got }` -- wrong top-level reply shape.
- `ExpectedBinary { call, got }` -- `{ok, X}` where X is not a binary.
- `InvalidFilename { call, got }` -- a filename entry in `list_dir` is
  not a decodable charlist.
- `MalformedFileInfo { call, got }` -- `file_info` tuple has wrong arity
  or wrong tag atom.
- `WrongFieldType { field, call, got }` -- a `file_info` field has the
  wrong type or value for its position.
- `UnexpectedErrorReason { call, got }` -- `{error, X}` where X is
  not a recognised atom and not a documented tuple shape (the
  catch-all bucket for genuinely unclassified reasons; carries
  `TermDescription` for diagnosis). Atom routing: `badarg` ->
  `BadArg`; `terminated` -> `Terminated`; `system_limit` ->
  `SystemLimit`; posix atoms (the full `posix()` set from
  `file.erl:315-333`) -> `Posix` (typed `PosixError` variants for
  the documented set, `PosixError::Other(atom)` for atoms outside
  that set). This variant fires for non-atom reasons (e.g. an
  unexpected tuple) or atoms outside all of the above recognised
  sets.
- `NoTranslation { call, filename }` -- `list_dir/1`'s documented
  filename-encoding-mismatch failure mode (`kernel/src/file.erl:1041`).
  Carries the original `unicode:latin1_binary()` bytes verbatim.

Six variants carry `TermDescription` (from `erly-etf`) for diagnostics
where the decoder couldn't match an expected shape (`UnexpectedReply`,
`ExpectedBinary`, `InvalidFilename`, `MalformedFileInfo`,
`WrongFieldType`, `UnexpectedErrorReason`); the remaining variants carry
typed data (`PosixError`, `Term`, `usize`, `&[u8]`) appropriate to their
case, or are tagged with the call name only.
The blocking client's `FileClientError` lifts `BadRpc` into its
family-uniform top-level variant and wraps every other `FileError` in
`Codec`.

**`PosixError` enum**

`PosixError` provides typed variants for every error reason atom in
OTP's current `file:posix()` typespec (`kernel/src/file.erl:315-333`).
Atoms outside that set (e.g., a future OTP addition not yet represented)
surface as `PosixError::Other(String)` so the caller still sees the
raw reason; they are never silently mapped to a known variant.

### Behavioural guarantees

- **No fabrication.** Any unexpected wire shape returns a typed error.
- **No fabricated metadata.** An OTP `undefined` file-info field becomes
  `None`, never zero or a guessed enum variant.
- **No silent posix-atom mapping.** Unknown posix atoms become
  `PosixError::Other(atom)`, never coerced to the nearest known variant.
- **`FileType::Unknown` is forward-compat, not a fabrication.** An OTP
  file-type atom we don't recognise becomes `FileType::Unknown(atom)`;
  `Access` unknown atoms are an error because the access-mode set is
  closed in OTP's ABI.
- **`max_bytes` is a correctness bound.** `FileTooLarge` is not a
  security rejection; it lets the caller avoid allocating more heap than
  expected when reading bounded files.

## Notes on design choices

**Why both a default-cap and an explicit-cap shape for `read_file`?**

The live client `erly-file-blocking` applies a 16 MiB default cap via
`read_file(path)` to protect callers who do not know the file size in
advance. This is the common case for deployment agents checking config
files, hostname files, version files, etc. The `read_file_with_max`
method exists for callers that know their file is bounded by something
other than 16 MiB -- log fragments, certificate files, binary blobs --
and want to express that bound explicitly. Exposing both shapes avoids
the "magic constant or no cap at all" false choice.

At the codec level, `parse_read_file_reply(term, max_bytes)` takes an
`Option<usize>` so that sans-io callers can apply their own policy
independently of the live client's defaults.

**Why `FileType::Unknown` for forward-compat file types but not for
`Access`?**

OTP's file-type atom set (`device | directory | other | regular |
symlink`) has historically grown (e.g. symlink was added later than the
others). A future OTP could introduce new filesystem objects. Tool
builders inspecting file metadata should not crash when a new type
appears; passing the raw atom through as `Unknown(String)` is safer.

The access-mode set (`read | write | read_write | none`) is part of the
kernel ABI and has been stable since OTP R7. There is no plausible
forward extension that a tool builder should silently ignore; an unknown
access mode likely indicates a decoder bug or a very surprising OTP
change. Surfacing it as `WrongFieldType` forces the caller to notice.

**Why charlist encoding for path arguments?**

OTP's `file_name/1` coercion (used internally by the path BIFs) accepts
both charlists and binaries for named paths, but charlists are the
canonical dist-safe form and are used consistently by all existing
live-node codec crates in this codebase. Binaries would also work for
ASCII paths, but mixing encoding strategies across crates adds reader
cost without benefit.

**Why `FileTime` rather than `SystemTime`?**

Converting calendar tuples to `SystemTime` requires knowing the timezone
(is "local" UTC, CET, JST?). The `{time, posix}` option returns epoch
seconds which are timezone-agnostic; callers who want `SystemTime` can
convert with `UNIX_EPOCH + Duration::from_secs(seconds as u64)`. Baking
in a broken calendar-to-epoch conversion (which would silently produce
wrong results under any non-local or non-UTC timezone) is worse than
handing the typed value to the caller. The `FileTime` enum is honest:
`Calendar` when the caller asked for a calendar representation, `Posix`
when they asked for epoch seconds.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.

## Out of scope

### Out of domain

- **Streaming / chunked reads.** `file:open/2` + `file:read/2` introduce
  a file-handle state machine, a server-side file descriptor, and
  explicit close semantics. This is a separate protocol concern, not a
  codec variant of `read_file/1`. A streaming reader crate would be a
  separate, well-scoped ADR-0017 pair.
- **Native OS file handles.** `std::fs` or OS-level file I/O. This crate
  is a BEAM distribution protocol codec; direct OS I/O is not in scope.
- **`file:altname/1`.** Windows alternate-name lookup is outside the
  portable whole-file and path surface.
- **Salsa.** ADR 0003.

### Known gaps

- **`file:list_dir_all/1`.** In-domain (same `file` module, same
  encode-parse codec shape as `list_dir/1`; a tool builder using
  `list_dir/1` would expect the `_all` variant). Not yet implemented.
  The reply mixes `string` and `binary` filename entries (the
  `filename_all()` shape) so callers see every directory entry even
  when bytes are not valid under the current filename encoding.
  `list_dir/1` itself never returns binaries -- per `file.erl`, "the
  functions `list_dir/1` and `read_link/1` never return raw
  filenames," and under the default `+fnue` flag the decoder already
  surfaces unconvertible entries as
  `{error, {no_translation, Binary}}`. The `+fnui` (silently drop) and
  `+fnuw` (warn and drop) flags change server-side behaviour for
  unconvertible entries and need no client-side decoder change. The
  gap is a decoder variant for the mixed-element list, not a
  fundamentally different codec architecture.

## Definition of done for v0.1

- [x] `encode_read_file_call`, `encode_list_dir_call`,
  `encode_read_file_info_call` produce correct `RpcEnvelope` values
  (module, function, args charlist-encoded, label).
- [x] `parse_read_file_reply` decodes `{ok, Binary}`, enforces
  `max_bytes` cap, and decodes `{error, atom}` to typed `PosixError`.
- [x] `tests/oracle.rs` and `tests/fixtures/file_oracle.toml` pin read,
  directory, metadata-option, mutation, and link replies to OTP 29.0.1;
  regenerate with `cargo xtask gen-file-oracle`.
- [x] `parse_list_dir_reply` decodes charlist filenames to `Vec<String>`
  and typed posix errors.
- [x] `parse_read_file_info_reply` decodes the `{file_info, ...}` 14-
  field tuple to `FileInfo` including typed time, file-type, and access
  fields.
- [x] `FileError` covers all codec failure modes with `TermDescription`
  payloads; display strings name the call and shape.
- [x] `PosixError` covers the full `posix()` atom set; unknown atoms
  produce `PosixError::Other(String)`.
- [x] `FileType::Unknown` carries forward-compat file-type atoms.
- [x] `tests/encoding.rs` -- encoder shape tests; no `Adapter`.
- [x] `tests/decoding.rs` -- decoder happy path + typed-error paths for
  all three parse functions, including posix coverage sweep,
  `FileTooLarge`, `Unknown` file type, and `WrongFieldType` access.
- [x] Layer 4 entry in `crates/xtask/src/main.rs::layer_map`.
- [x] No `erly-erldist-blocking` dep in `Cargo.toml`.
- [x] `just gate` passes (fmt-check + check-layers).
- [x] `cargo clippy -p erly-file --all-targets -- -D warnings` passes.
- [x] This scope doc present, sections complete.

## Trust model

Format-crate tier. The decoder trusts that the remote node is one the
caller chose to connect to; it does not defend against adversarial
BEAM replies. Decode errors surface as typed `FileError` values; no
panics on malformed input. The `max_bytes` cap is a correctness bound,
not a security limit.

Same-access caveat: a user attacking their own toolchain is out of scope.

## Performance budget

**Workload.** Typical calls: a handful of `read_file` calls per
deployment check, `list_dir` on a handful of directories, and
`read_file_info` for individual file stat queries. Realistic N: tens per
query cycle.

**Budget.** "Don't be embarrassing" for cold paths. The decoders are
allocation-proportional to the content (binary bytes, charlist-to-string
filename decoding, 14-field tuple). Reply tuple tags decode to a private
enum without allocating an intermediate string. The decoder moves a
`no_translation` filename binary from its owned error reply. No
unnecessary clones. Path encoders reserve the UTF-8 byte length as an
upper bound for charlist elements, avoiding vector growth for ASCII
paths.

**Benchmarks.** Deferred per ADR 0015 (cold path; no caller has
surfaced a workload where the codec is the bottleneck).

## Test strategy

**Encoder unit tests** (`tests/encoding.rs`, 24 tests): verify module,
function, args (charlist round-trip), and label for all three encoders.
Includes Unicode path and empty path cases.

**Decoder unit tests** (`tests/decoding.rs`, 72 tests): happy paths and
typed-error paths for all three parse functions. Covers:
- `read_file`: ok with bytes, empty binary, `max_bytes` cap cases
  (at-cap OK, over-cap errors), posix atom coverage sweep, unknown
  posix atom, shape mismatches.
- `list_dir`: empty list, single entry, multiple entries, unicode
  filename, posix errors, non-list payload, non-charlist filename.
- `read_file_info`: regular file, directory, symlink, device, other,
  all-`undefined` record fields,
  unknown file type (forward-compat), unknown access (error),
  time fields, posix errors, shape mismatches, wrong tag.

**Inline error tests** (`src/error.rs`, 8 tests): per-`FileError`-
variant `Display` and `From` impl coverage.

**Realotp integration tests** live in the sibling `erly-file-blocking`
crate (`erly-file-blocking/tests/realotp.rs`), not here. This sans-io
codec crate carries only the constructed-input unit tests
(`tests/encoding.rs`, `tests/decoding.rs`); the BIF-against-real-BEAM
differential runs through the `-blocking` client, which owns the
transport and the `OtpNodeSpec` self-skip wiring.

**Round-trip property tests are not the discipline here.** The encoders
produce `RpcEnvelope` (a request to send); the decoders consume `Term`
(a reply received). These operate on different protocol layers --
request vs reply -- and are not a symmetric encode/decode pair. The
ADR-0017 / ADR-0029 codec / `-blocking` split is the canonical shape
for this crate family; round-trip properties test the wrong invariant.

**Differential oracle against OTP** is deferred per ADR 0008. See the
Deferred section above for the engineering reason and the interim
coverage story.

## Runtime stance

Sans-io. No threads, no async executor, no I/O handles. Pure
transformations on `erly_etf::Term` values.

## Open questions
