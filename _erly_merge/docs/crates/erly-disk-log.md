# erly-disk-log

Status: ready
Release: v0.1
Layer: 2 (see xtask layer map; depends on `erly-etf`, which
transitively brings `erly-symbols`)

## What this crate is

A parser for OTP's `disk_log` on-disk file format
(internal-format halt-logs and wrap-logs), plus the index
(`.idx`) and size (`.siz`) sidecar files that wrap-logs use to
record orchestration state, and a whole-file writer for
internal-format halt-logs (the byte-exact inverse of the
segment parser; see `encode_halt_log` / `write_halt_log`).
Mnesia transaction-log files
(`.DCL`) are halt-logs in this format and parse identically;
their per-entry payload shape (commit tuples plus a leading
`#log_header{}` term) is caller-interpreted.

This is the second crate of phase 9's storage slice, pairing
with `erly-dets` (already at v0.1). Forcing function: anyone
inspecting an OTP node's persistent state -- forensic tools,
mnesia migration validators, SASL log triage, audit-log
walkers -- reaches for "open this file, give me the terms"
as the first hour of work. The OTP-side path is
`disk_log:open/1` followed by a `disk_log:chunk/2` loop over
the resulting `chunk_continuation()` values; programmatic
Rust callers want a typed iterator over a byte slice, not
a stateful subprocess.

References:
`~/github/erlang/otp/lib/kernel/src/disk_log.hrl` (constants:
`?LOGMAGIC = <<1,2,3,4>>`, `?BIGMAGICHEAD = <<98,87,76,65>>`,
`?MAX_CHUNK_SIZE = 65536`, `?MIN_MD5_TERM = 65528`,
`?HEADSZ = 8`, `?HEADERSZ = 8`);
`~/github/erlang/otp/lib/kernel/src/disk_log_1.erl`
(`is_head/1` at lines 621-627 -- the file-header predicate;
`chunk_read_only/5` at lines 221-230 -- the canonical
read-only chunker; `handle_chunk_ro/4` at lines 265-306 --
the entry-frame parser; `read_index_file/1` at lines 1248-1292
-- the `.idx` decoder; `read_size_file_version/1` at lines
1453-1462 -- the `.siz` decoder);
`~/github/erlang/otp/lib/mnesia/src/mnesia_log.erl` (`.DCL`
files are standard internal-format halt-logs -- `open_log/6`
at line 336 omits both `{type, _}` and `{format, _}` and so
takes the defaults).

Oracle posture follows ADR 0008 (differential testing not
optional for format crates). The probe drives
`disk_log:open/1` + `disk_log:chunk/2` against committed
binaries built from the `mise.toml`-pinned OTP toolchain; the
digest is a per-fixture TOML pinning (entry count, sorted hex
of `term_to_binary` per entry, status flag).

## Scope

A single crate exposing three parser entry points and a
halt-log writer:

- `parse_segment` -- one halt-log file or one wrap-log
  segment file; caller iterates entries.
- `parse_index` -- a wrap-log `.idx` sidecar.
- `parse_size` -- a wrap-log `.siz` sidecar.
- `encode_halt_log` -- frame a sequence of already-encoded
  item payloads into a cleanly-closed internal-format halt-log
  (sans-io: bytes in, bytes out). The byte-exact inverse of
  `parse_segment`'s frame layout, matching OTP's `logl/3`
  (`disk_log_1.erl:95-107`) plus the `[?LOGMAGIC][?CLOSED]`
  file header a cleanly-closed log carries.
- `write_halt_log` -- `encode_halt_log` plus a whole-file
  `std::fs::write` (truncate-and-replace, no buddy-style
  in-place updates).

All three are sans-io: byte slice in, typed value out.
Wrap-log multi-segment orchestration (which segment is
oldest, how to walk segments in arrival order) is composed
*on top of* the index reader by callers; v0.1 does not
take a directory or thread filesystem I/O into the crate.

### Public API

```text
/// Returns true if bytes look like a disk_log segment file.
/// Checks bytes[0..4] == [0x01, 0x02, 0x03, 0x04] (?LOGMAGIC).
/// Minimum probe length: 4 bytes. Never panics. Per ADR 0018.
/// Note: ETS snapshot files share this magic; both
/// erly-disk-log::probe and erly-ets-snapshot::probe return
/// true for ETS bytes. Disambiguation is parse territory.
pub fn probe(bytes: &[u8]) -> bool;

// ----- segment file (halt-log or one wrap-log file) ----------------

/// Parse a single disk_log segment file (halt-log file or one
/// wrap-log segment file -- they share the same on-disk shape).
/// Total over the input shape; never panics. Errors are
/// recoverable (typed [`DiskLogError`]).
pub fn parse_segment(bytes: &[u8])
    -> Result<DiskLogSegment<'_>, DiskLogError>;

/// Incrementally frame already-encoded item payloads into one halt log.
pub struct HaltLogEncoder { ... }

impl HaltLogEncoder {
    pub fn new() -> Self;
    pub fn append_item(&mut self, payload: &[u8]);
    pub fn finish(self) -> Vec<u8>;
}

/// A parsed disk_log segment. Header is eagerly parsed; entries
/// are iterated lazily on demand.
#[derive(Debug, Clone)]
pub struct DiskLogSegment<'a> {
    bytes: &'a [u8],
    header: SegmentHeader,
}

impl<'a> DiskLogSegment<'a> {
    /// Parsed file-header fields.
    pub fn header(&self) -> &SegmentHeader;

    /// The underlying byte slice, returned at the original
    /// borrow lifetime. Useful for forensic tools rendering raw
    /// regions alongside parsed values.
    pub fn bytes(&self) -> &'a [u8];

    /// Iterate every entry after the 8-byte file header. Each
    /// entry is one decoded ETF term. Entries that fail magic
    /// or MD5 checks are surfaced as `Err` items; the iterator
    /// does not stop on the first error (matching OTP's
    /// `read_only` mode that increments `Bad` and continues).
    pub fn entries(&self)
        -> impl Iterator<Item = Result<DiskLogEntry, DiskLogError>> + '_;

    // Large-entry MD5 verification happens inline during `entries()`
    // iteration, matching OTP's `handle_chunk_ro`
    // (`disk_log_1.erl:276-290`). Per `disk_log.hrl:39` and the OTP
    // write path at `disk_log_1.erl:96-104`, large entries (declared
    // size >= `MIN_MD5_TERM = 65528`) carry a 16-byte `md5(<<Size:32>>)`
    // digest between the frame header and the ETF payload.
    //
    // **What this digest actually covers.** The MD5 is computed over
    // the 4-byte size word ONLY -- *not* the payload bytes. This is what
    // OTP itself does; the digest protects the size header from silent
    // corruption (a corrupted size would cascade into framing failures
    // for every following entry) but does NOT protect the ETF payload
    // from corruption. A caller that wants payload-integrity
    // verification must hash the payload bytes themselves and compare
    // against an out-of-band digest.
    //
    // **Recovery posture (matches OTP).** The scanner verifies the
    // stored MD5 against `md5(<<Size:32>>)` before trusting the size
    // word. A match yields a normal `DiskLogEntry` (whose `stored_md5`
    // is therefore always valid). A mismatch surfaces
    // `DiskLogError::EntryBadMd5` and the scanner resumes 25 bytes past
    // the entry start (8-byte header + 16-byte MD5 + 1 byte), exactly as
    // OTP's `<<_BadMD5:16/binary, _:1/unit:8, Tail2/binary>>` clause does
    // (`disk_log_1.erl:286`). A wrong-MD5 frame never escapes iteration
    // as a valid entry.
    //
    // Per ADR 0013 (workspace hash-crate policy): uses `md-5 = "0.10"`
    // from RustCrypto/hashes.
}

/// Parsed segment-file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentHeader {
    /// Status flag from the 4-byte status word at offset 4.
    pub status: SegmentStatus,
}

/// Segment open/closed status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentStatus {
    /// `?CLOSED = <<99,88,77,11>>`. The log was cleanly closed.
    Closed,
    /// `?OPENED = <<6,7,8,9>>`. The log was not cleanly closed
    /// (process crashed mid-write or log is currently open).
    Opened,
}

/// One parsed entry from an internal-format segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskLogEntry {
    /// The decoded ETF term.
    pub term: erly_etf::Term,
    /// On-disk byte offset of the entry header (the 4-byte size
    /// word). Useful for forensic tools that want to correlate
    /// entries with raw byte regions.
    pub offset: u64,
    /// File-absolute start offset of the raw ETF payload bytes.
    /// Immediately follows the frame header (and MD5 bytes, for
    /// large entries).
    pub payload_offset: u64,
    /// Byte length of the raw ETF payload.
    pub payload_size: u32,
    /// The 16-byte MD5 stored in the frame header, present only
    /// for large entries (declared size >= `MIN_MD5_TERM = 65528`).
    /// `None` for small entries and legacy frames.
    pub stored_md5: Option<[u8; 16]>,
}

// ----- index sidecar (wrap-log `.idx`) -----------------------------

/// Parse a wrap-log `.idx` sidecar. Recognises versions 0, 1,
/// and 2 (v2 is the current format introduced post-R12).
pub fn parse_index(bytes: &[u8]) -> Result<DiskLogIndex, DiskLogError>;

/// Parsed `.idx` content. The `cur_file` field names the
/// currently-being-written segment; the oldest segment to read
/// from is `inc(cur_file, max_files)` per
/// `disk_log_1:find_first_file/1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskLogIndex {
    /// On-disk format version (0, 1, or 2).
    pub version: u8,
    /// 1-based current-file number.
    pub cur_file: u32,
    /// Per-segment entry-count counters in segment-number order.
    /// In v0 / v1 these are `u32`s; in v2 they are `u64`s.
    /// Surfaced as `u64` regardless to keep the public API
    /// version-agnostic.
    pub file_counters: Vec<u64>,
}

// ----- size sidecar (wrap-log `.siz`) -----------------------------

/// Parse a wrap-log `.siz` sidecar.
pub fn parse_size(bytes: &[u8]) -> Result<DiskLogSize, DiskLogError>;

/// Parsed `.siz` content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskLogSize {
    /// On-disk format version (1 or 2).
    pub version: u8,
    /// Maximum bytes per segment file.
    pub max_size: u64,
    /// Total segment count.
    pub max_files: u32,
}

// ----- error type ---------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DiskLogError {
    /// Segment header was shorter than the 8-byte minimum.
    #[error("segment header truncated ({len} bytes; need at least 8)")]
    SegmentHeaderTruncated { len: usize },
    /// Segment magic did not match `?LOGMAGIC = <<1,2,3,4>>`.
    #[error("not a disk_log segment file (magic 0x{magic:08x} \
             != 0x01020304)")]
    NotASegmentFile { magic: u32 },
    /// Status word was neither `?CLOSED` nor `?OPENED`.
    #[error("invalid disk_log status word 0x{status:08x}")]
    InvalidStatus { status: u32 },
    /// An entry's frame magic did not match `?BIGMAGICHEAD` or
    /// the legacy `?MAGICHEAD` (pre-2a). Surfaced per-entry; the
    /// iterator continues past it.
    #[error("disk_log entry at 0x{offset:08x} has bad magic \
             0x{magic:08x}")]
    EntryBadMagic { offset: u64, magic: u32 },
    /// A large entry's stored MD5 did not match `md5(<<Size:32>>)`.
    /// The scanner resumes 25 bytes past the entry start (8-byte
    /// header + 16-byte MD5 + 1 byte), matching OTP's
    /// `handle_chunk_ro` (`disk_log_1.erl:286`). Surfaced per-entry;
    /// the iterator continues past it.
    #[error("disk_log large entry at 0x{offset:08x} has wrong MD5 \
             (declared size {declared})")]
    EntryBadMd5 { offset: u64, declared: u32 },
    /// An entry's declared size exceeded the remaining file.
    #[error("disk_log entry at 0x{offset:08x} declares {declared} \
             bytes but only {remaining} remain")]
    EntrySizeOverflow {
        offset: u64,
        declared: u32,
        remaining: u64,
    },
    /// ETF decode of an entry payload failed.
    #[error("ETF decode at 0x{offset:08x}: {source}")]
    Etf {
        offset: u64,
        #[source]
        source: erly_etf::DecodeError,
    },
}
```

### Re-exports

```text
pub use erly_etf::{DecodeError, Term};
```

`DiskLogEntry::term` is a `Term` and `DiskLogError::Etf` sources the
ETF `DecodeError`; both are handed to callers by this crate, so both are
nameable from its root.

### Format details (precise)

**Segment file header.** Eight bytes, per `disk_log.hrl:31`
(`?HEADSZ = 8`):

```
offset  size  field
------  ----  -----
0       4     log_magic     (?LOGMAGIC = <<1,2,3,4>>)
4       4     status        (?CLOSED = <<99,88,77,11>> or
                             ?OPENED = <<6,7,8,9>>)
```

All multi-byte integers are big-endian (Erlang binary syntax
default).

**Per-entry frame.** Eight bytes plus optional MD5, then the
ETF blob, per `disk_log.hrl:31-43` and the inner-loop scanner
in `disk_log_1.erl:230-310`:

```
+0   4   size       (u32; ETF blob length, not including this
                     header or the MD5)
+4   4   magic      (?BIGMAGICHEAD = <<98,87,76,65>> = 0x6257_4c41;
                     legacy ?MAGICHEAD = <<12,33,44,55>> still
                     recognised for files written by pre-2a OTP)
+8   16  md5        (only present when size >= ?MIN_MD5_TERM =
                     65528; MD5 of the 4-byte size word; absent
                     for smaller entries)
+24  N   etf_blob   (N = size; raw bytes consumed by
                     `binary_to_term/1` -- 131-prefixed ETF)
```

`?MAX_CHUNK_SIZE = 65536` is OTP's per-chunk read cap, not a
per-entry limit. v0.1 imposes no per-entry cap beyond the
remaining file size.

**Bad-byte scanning.** When an entry's magic does not match,
OTP's `read_only` chunker advances *one byte* and re-tries
(`disk_log_1.erl:303`: `<<_:1/unit:8, B2/binary>>`). v0.1
follows: a bad-magic entry is surfaced as
`DiskLogError::EntryBadMagic` and iteration continues at the
next byte boundary. This matches OTP's posture that a
mid-write tear can leave junk bytes between valid entries.

**`.idx` (wrap-log index sidecar).** Per
`disk_log_1.erl:1248-1292` and `:1396-1421`, three on-disk
versions exist; the first byte plus the immediate context
discriminates:

- *Version 0* (ancient, pre-R7): `<<CurF:8, [FileSz:32 ...]>>`.
  `CurF` is in `1..=255`; if the file is exactly 1 byte we
  treat as v0 with no segments.
- *Version 1*: `<<0:8, CurF:32, [FileSz:32 ...]>>`. The
  leading zero byte distinguishes from v0 (where a non-zero
  first byte is `CurF`).
- *Version 2* (current): `<<0:8, 0:32, 2:8, CurF:32,
  [FileSz:64 ...]>>`. The leading `0:8, 0:32, 2:8` triple is
  the v2 discriminator.

The reader detects v2 first (longest discriminator), then
v1, falling back to v0. An empty `.idx` is treated as v0;
OTP's `read_index_file/1` returns `CurFileNo = 1` for the
empty case (the empty / error fallback at the bottom of the
function in `disk_log_1.erl`), and that is the value this
crate should surface.

**`.siz` (wrap-log size sidecar).** Per
`disk_log_1.erl:1423-1462`, two versions:

- *Version 1* (8 bytes): `<<MaxSize:32, MaxFiles:32>>`.
- *Version 2* (13 bytes): `<<2:8, MaxSize:64, MaxFiles:32>>`.

Length disambiguates. Any other content (empty, wrong-length,
or 13 bytes with a non-`?VERSION` leading byte) returns the OTP
catch-all default `{max_size=0, max_files=0, version=2}` per
`disk_log_1.erl:1459-1462` rather than an error.

**External-format files.** OTP's `disk_log:chunk/2` returns
`{error, {format_external, _}}` for `format = external`
files (`disk_log.erl:963-964`). External-format files have
the same 8-byte file header but no per-entry framing -- the
remaining bytes are arbitrary user payload. v0.1 cannot
detect "external" from the header alone (OTP records this
in the disk_log_server side, not in the file). When a
caller parses an external-format file as internal, the
iterator surfaces `EntryBadMagic` from the first entry and
all subsequent bytes scan as bad. Documented; callers
that know they're handling external-format files do not
call `parse_segment` on them.

## Out of scope

### Out of domain

- **Incremental / buddy-style writing.** The crate writes a
  complete halt-log in one shot (`encode_halt_log` /
  `write_halt_log`); it does not implement OTP's stateful
  in-process append model (open log, append items over time,
  rotate wrap segments, flush/sync on a cache). A caller
  producing a snapshot has all items in hand, so whole-file
  encoding is the right shape; live append-logging is a
  runtime concern outside this format crate.
- **Wrap-log writing.** Only internal-format halt-logs are
  written. Producing a wrap-log set (`Name.1` ... `Name.N`
  plus `.idx` / `.siz` sidecars) is the same directory-
  orchestration concern called out below for reading; the
  format crate frames one segment, callers compose.
- **Repair.** OTP's `repair => force` mode rewrites the
  segment with the bad bytes removed. Sans-io discipline
  forbids in-place rewrites; `read_only`-equivalent
  behaviour (continue past bad bytes) is what we offer.
- **External-format reading.** Callers parsing external
  format want the raw bytes back; this is just `&bytes[8..]`
  with no framing involved. Out-of-domain rather than
  deferred -- there is no parsing work.
- **Wrap-log directory orchestration.** Threading filesystem
  I/O to find `Name.1`, `Name.2`, ..., `Name.idx`,
  `Name.siz` is caller territory. The crate parses each
  file given its bytes; callers compose. A blocking
  adapter that wraps the parsers with directory I/O is a
  separate crate concern, not part of this sans-io format
  crate.
- **Continuation cookies.** OTP's `chunk/2` returns a
  `Continuation` opaque value the next call passes back. The
  Rust iterator API is the natural shape; callers wanting
  to pause iteration save the byte offset themselves.
  `DiskLogEntry.offset` provides the resume position.
- **DoS hardening.** Per stewardship trust model; format
  crates fail clean on corrupt input but are not tuned to
  defeat attackers. The bad-byte scanner is O(remaining-
  bytes) worst case (one check per byte, matching OTP);
  a consecutive-bad-bytes cap would be a DoS mitigation,
  not a correctness improvement.
- **Salsa, async.** ADRs 0002 / 0003.
- **Logging.** Foundation crates return data; they do not
  log.

### Deferred (with engineering reason)

- **Criterion benchmarks.** Per the deferred-benchmark
  pattern. *Engineering reason:* disk_log reads are a cold
  path in the consuming tools (forensic snapshot once per
  case, mnesia migration once per upgrade). The
  "don't be embarrassing" budget below is conservative and
  named; benchmarks verify the claim for a cold path.

## Definition of done for v0.1

- `parse_segment`, `parse_index`, `parse_size`, plus
  `DiskLogSegment`, `DiskLogEntry`, `DiskLogIndex`,
  `DiskLogSize`, `SegmentHeader`, `SegmentStatus`,
  `DiskLogError` implemented as documented.
- Header parse rejects truncation, bad magic, and invalid
  status; `.idx` is tolerant per OTP's posture (any
  non-empty bytes parse as a best-effort version match);
  `.siz` falls back to `{max_size=0, max_files=0, version=2}`
  for unrecognised content, matching OTP's `_ ->` catch-all
  in `read_size_file_version/1` (`disk_log_1.erl:1459-1462`).
- Per-entry iterator yields decoded ETF terms with their
  on-disk offsets; bad magic / size overflow / ETF errors
  surface per-entry without halting.
- Real-fixture corpus: at minimum seven committed binary
  files under `crates/erly-disk-log/tests/fixtures/`:
  - **halt-typical.log**: a halt-log internal-format file
    with ~10 entries of varied shapes.
  - **wrap-typical.1**, **wrap-typical.2**,
    **wrap-typical.3**, **wrap-typical.idx**,
    **wrap-typical.siz**: a 3-segment wrap-log (three
    segment files with two additional filled segments) plus
    the index and size sidecars.
  - **mnesia-dcl-typical.DCL**: a mnesia DCL fixture
    carrying a `#log_header{}` plus a few commit tuples.
- Differential oracle (ADR 0008) at
  `crates/erly-disk-log/tests/fixtures/disk_log_oracle.toml`.
  Generated by `cargo xtask gen-disk-log-oracle` driving
  `crates/xtask/oracles/disk-log/probe.erl` over the
  fixtures. Each entry pins (entry count, sorted hex of
  `term_to_binary` per entry, status flag for segments;
  cur_file + per-file counts for index; max_size +
  max_files for size).
- Halt-log writer: `encode_halt_log` / `write_halt_log` frame
  a sequence of item payloads into a cleanly-closed
  internal-format halt-log, the byte-exact inverse of the
  segment parser (small frame, large `>= MIN_MD5_TERM` frame
  with the `md5(<<Size:32>>)` digest, and the
  `[?LOGMAGIC][?CLOSED]` file header). Verified by a
  round-trip suite and by byte-for-byte re-encode of the
  committed C-BEAM `halt-typical.log` fixture.
- Per-error-variant unit tests using hand-corrupted bytes.
- Property tests (proptest): `parse_segment`,
  `parse_index`, `parse_size` never panic on arbitrary
  bytes; segment iterator terminates with bounded results.
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`.
- All five gates green (build, test, clippy, fmt,
  check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-supplied bytes from the user's own toolchain.
Same-access caveat applies. Parser is total; a malformed input
returns `Err`, never panics. Frame magic, declared sizes, and
slice indices are all bounds-checked; the bad-byte scanner
caps work at the remaining-bytes count. ETF decode inherits
`erly-etf`'s iterative stack safety and resource bounds.

## Performance budget

- Workload: forensic snapshot inspection, mnesia migration
  validation, audit-log triage. Typical sizes range from a
  few KB (a config-event log) to hundreds of MB (a busy
  mnesia commit log).
- Budget:
  - Header parse: O(1).
  - Iteration: linear in segment bytes. Per-entry overhead
    is dominated by ETF decode, which `erly-etf` measures.
  - Memory: O(1) per entry during iteration; the
    `DiskLogSegment` value borrows the input slice.
  - Index sidecars allocate the per-file counter vector once
    from the complete counter count implied by the versioned
    header and input length.
  - Batch halt-log encoding reserves the fixed file header and
    the frame headers guaranteed by the input iterator's lower
    item-count bound without buffering payloads.
- "Don't be embarrassing" target: traversal of a 100MB
  internal-format halt-log completes in well under 30
  seconds on a modern host. Cold path; benchmarks deferred.

## Test strategy

- **Unit tests.** Per-error-variant tests using
  hand-corrupted minimal segments / `.idx` / `.siz` blobs.
- **Real fixtures.** Seven committed binary files (see DoD)
  generated by `oracles/disk-log/probe.erl` against the
  pinned OTP toolchain.
- **Differential oracle.** Per ADR 0008. Probe drives
  `disk_log:open/1` + `disk_log:chunk/2` for segments and
  reads `.idx` / `.siz` directly from disk; emits a TOML
  digest pinning structural and content fields.
- **Property tests.** Arbitrary bytes never panic for any
  of the three parser entry points.
- **ADR 0018 probe tests.** `tests/probe.rs` (17 tests):
  positive cases for the three fixture file types (halt-log,
  wrap-log, mnesia DCL); negative cases for 14 foreign
  formats.

## Runtime stance

Sans-io per ADR 0002. Pure data + parser. No salsa
(ADR 0003). Std-only at the public surface plus
`erly-etf`, `thiserror`, `md-5` (ADR 0013).
`#![forbid(unsafe_code)]`.

## Open questions

1. **Surface `Opened` as a warning vs accept silently.**
   v0.1 surfaces `SegmentStatus::Opened` on the header
   without rejecting at parse time; callers branch on
   `status` themselves. The alternative is a strict
   `parse_segment` (rejects `Opened`) plus a
   `parse_segment_permissive` (accepts) mirroring
   `erly-dets`. The single-mode shape here is justified
   because OTP itself defaults to accepting `Opened` files
   in read-only mode (`disk_log_1.erl:384-387`); the strict
   variant would only mirror an explicit `dets`-style
   `repair => force` pattern that disk_log lacks. A
   `parse_segment_strict` follow-on is reversible if a
   caller wants fail-at-parse on uncleanly closed.
2. **Mnesia commit-tuple decoding helper.** A `.DCL`
   caller always wants the leading `#log_header{}` and
   the per-entry `{{Tab, Key}, Value, Op}` shape. v0.1
   surfaces raw `Term` values; mnesia-aware decoding is
   downstream. Resolution: a `erly-mnesia` crate (deferred
   per the roadmap).
3. **`.idx` v0 detection edge case.** A 1-byte `.idx` could
   in principle be either v0 (with `CurF` in `1..=255`) or
   a corrupt v1 (where the leading `0` byte exists but the
   rest is missing). v0.1 treats a non-zero-leading-byte
   `.idx` as v0 per OTP's `print_index_file/1` fallback;
   the parser is tolerant rather than strict, matching OTP.
   A strict-mode variant is reversible if a caller's corpus
   makes the detection ambiguity material.

## Notes on design choices

Three load-bearing decisions:

- **Segment-file granularity, not log-name granularity.**
  v0.1 takes one segment-file's bytes. Wrap-log
  multi-segment orchestration (which file is oldest,
  walk in arrival order) is a caller's job. This keeps
  the crate sans-io and sidesteps the directory-scanning
  surface OTP's `mf_int_chunk_read_only/4` opens.
- **One iterator over `Result<DiskLogEntry, _>` rather
  than `(Vec<Term>, Vec<BadRange>)`.** OTP's `chunk/2`
  returns `(Continuation, Terms, BadBytes)` -- terms in
  one list, bad-byte counts in another. The Rust iterator
  surfaces both interleaved as `Ok` and `Err` items in
  source order; callers building per-region forensic
  views need the position information that the Erlang
  shape elides.
- **`DiskLogIndex.file_counters` widened to `u64`.** v0
  and v1 use 32-bit counts; v2 uses 64-bit. v0.1 widens
  unconditionally so callers do not branch on version
  to read counts. The `version` field is preserved for
  callers that genuinely care about the original
  encoding.
