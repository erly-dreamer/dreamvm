# erly-dets

Status: ready
Release: v0.1
Layer: 2 (see xtask layer map; depends on `erly-etf`, which
transitively brings `erly-symbols`)

## What this crate is

A read-only parser and typed reader for OTP's DETS (Disk-based
Erlang Term Storage) v9 file format. Input is raw bytes; output
is a typed `DetsFile` value carrying the file header plus a
lazy iterator over decoded `(key, object)` pairs. Mnesia
`disc_copies` `.DCD` files are DETS v9 under another extension
and parse identically; mnesia `.DCL` transaction-log files are
disk_log format and belong to `erly-disk-log`.

This is the second crate of phase 9's storage slice, pairing
with the deferred `erly-disk-log`. Forcing function: anyone
inspecting an OTP node's persistent state -- crashdump
analysers, cluster explorers, mnesia migration validators,
forensic tools -- reaches for "open this file, give me the
tuples" as the first hour of work. The OTP-side path is
`dets:open_file/2` followed by `dets:traverse/2`; programmatic
Rust callers want a value-shaped iterator, not a subprocess.

References:
`~/github/erlang/otp/lib/stdlib/src/dets_v9.erl` (the v9 layout
ASCII art at lines 50-110 is the canonical layout reference;
`read_file_header/2` at lines 470-519 is the canonical header
parse; `check_file_header/2` at lines 522-574 is the canonical
validity predicate);
`~/github/erlang/otp/lib/stdlib/src/dets.hrl` (constants:
`?MAGIC = 16#0abcdef`, `?ACTIVE = 16#12345678`,
`?FREE = 16#3abcdef`, type codes 1=set, 2=bag, 3=duplicate_bag);
`~/github/erlang/otp/lib/stdlib/src/dets.erl` (public API
surface: `open_file`, `lookup`, `traverse`, `info`, `to_ets`).

Oracle posture follows ADR 0008 (differential testing not
optional for format crates). The probe drives `dets:open_file`
+ `dets:traverse` against committed DETS binaries built from
the `mise.toml`-pinned OTP toolchain; the digest is a
sorted-by-key TOML of decoded tuples per fixture.

## Scope

A single crate exposing one parser entry point and one typed
value with a small set of accessors. The parser is sans-io:
byte slice in, typed value out. Random-access patterns over
multi-gigabyte DETS files are served by the caller mmap'ing
the file and passing a slice; the crate itself performs no I/O.

### Public API

```text
/// Returns true if bytes look like a DETS v9 file. Checks the
/// DETS cookie (?MAGIC = 0x00ab_cdef) at bytes[4..8]. Minimum
/// probe length: 8 bytes. Never panics. Per ADR 0018.
pub fn probe(bytes: &[u8]) -> bool;

/// Parse a DETS v9 file's header and prepare it for object
/// enumeration. Returns a typed [`DetsFile`] borrowing the
/// supplied bytes for the duration of iteration. Total over
/// the input shape; never panics. Errors are recoverable
/// (typed [`DetsError`]).
pub fn parse(bytes: &[u8]) -> Result<DetsFile<'_>, DetsError>;

/// A parsed DETS v9 file. Header is eagerly parsed; objects
/// are iterated lazily on demand.
#[derive(Debug, Clone)]
pub struct DetsFile<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) header: DetsHeader,
}

impl<'a> DetsFile<'a> {
    /// Parsed file header fields. See [`DetsHeader`].
    pub fn header(&self) -> &DetsHeader;

    /// The underlying byte slice, returned at the original
    /// borrow lifetime. Callers that want to render raw
    /// regions alongside parsed values (forensic tools,
    /// hex-dumpers, region annotators) reach for this.
    pub fn bytes(&self) -> &'a [u8];

    /// Iterate every active object as a decoded
    /// [`erly_etf::Term`] in slot order. Free collections
    /// are skipped silently.
    ///
    /// Resilience tiers:
    /// - *Object-level errors* (`ObjectOverflow`, `Etf`,
    ///   `ObjectNotTuple`, `KeyposOutOfRange`) are yielded as
    ///   `Err` for the offending object and iteration continues
    ///   with the next slot. Callers decide whether to halt.
    /// - *Collection-level errors* (`PointerOutOfRange`,
    ///   `CollectionOverflow`, and other framing failures from
    ///   `decode_collection`) yield an `Err` for the offending
    ///   slot's collection and iteration continues with the next
    ///   slot. Each slot has its own independent framing pointer,
    ///   so one bad pointer does not implicate later slots. This
    ///   mirrors OTP `dets_v9.erl::bin2objs2`, which processes
    ///   each slot's chain to exhaustion regardless of failures
    ///   in other slots. Callers that prefer to halt on the
    ///   first error can `take_while(Result::is_ok)` or similar.
    pub fn objects(&self)
        -> impl Iterator<Item = Result<DetsObject, DetsError>> + '_;

    /// Verify the v9(c) header MD5 digest over the 156-byte
    /// digested span (bytes 12..168 of the on-disk header).
    /// Returns `Ok(())` immediately for v9(a) and v9(b) files
    /// where `header.md5 == [0; 16]` (mirrors OTP's `has_md5
    /// = false` short-circuit in `dets_v9.erl` line 515).
    /// Returns `Err(DetsError::Md5Mismatch { stored, computed
    /// })` when the stored and recomputed digests differ;
    /// callers format the byte arrays for diagnostics as
    /// needed. Per ADR 0013, uses `md-5` (RustCrypto).
    pub fn verify_header_md5(&self)
        -> Result<(), DetsError>;

    /// Look up every object whose key equals `key` under Erlang
    /// exact equality (`=:=`). `Term`'s derived `PartialEq` is
    /// structural (not term-order), so `=:=` is a plain `==` on
    /// the extracted key -- the integer `1` never matches the
    /// float `1.0`. Results preserve slot order: a `set` table
    /// returns at most one object, `bag` / `duplicate_bag`
    /// possibly several. An absent key returns an empty vector.
    /// Reproduces OTP's phash2 / legacy phash linear-hash slot
    /// calculation, decodes only the target collection, and
    /// filters collisions by exact key equality. Native-record
    /// keys whose VM-local field order is absent from ETF retain
    /// the exact linear fallback. Surfaces typed corruption in
    /// the target slot; unrelated-slot corruption is not read.
    pub fn lookup(&self, key: &erly_etf::Term)
        -> Result<Vec<DetsObject>, DetsError>;
}

/// One DETS object with access to the key tuple element selected
/// by `header.keypos` (1-indexed). The decoded tuple is stored
/// once; the key accessor borrows from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetsObject {
    // private fields
}

impl DetsObject {
    pub fn key(&self) -> &erly_etf::Term;
    pub fn object(&self) -> &erly_etf::Term;
    pub fn into_object(self) -> erly_etf::Term;
}

/// Parsed DETS v9 file-header fields. All fields surfaced; no
/// computed accessors at v0.1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetsHeader {
    /// On-disk position of the free-lists section.
    pub freelist_pos: u32,
    /// Magic cookie. `MAGIC` (`0x0abcdef`) for a valid file;
    /// any other value is rejected as `NotADetsFile`.
    pub cookie: u32,
    /// Closed-properly flag. See [`ClosedStatus`].
    pub closed_properly: ClosedStatus,
    /// Table type. `Set`, `Bag`, or `DuplicateBag`.
    pub table_type: TableType,
    /// File-format version. Always `9`; any other value is
    /// rejected as `BadVersion`.
    pub version: u32,
    /// Current base modulus for linear hashing.
    pub m: u32,
    /// Number of allocated hash slots and exclusive traversal
    /// bound. During a split round this is greater than `m`.
    pub next: u32,
    /// 1-based position of the key within stored tuples.
    pub keypos: u32,
    /// Total number of objects on file.
    pub no_objects: u32,
    /// Distinct keys on file.
    pub no_keys: u32,
    /// Configured slot floor.
    pub min_no_slots: u32,
    /// Configured slot ceiling.
    pub max_no_slots: u32,
    /// Hash function. See [`HashMethod`].
    pub hash_method: HashMethod,
    /// Linear-hashing split counter.
    pub n: u32,
    /// 28-entry buddy-system size counters; zero in v9(a),
    /// populated in v9(b) and later.
    pub buddy_counters: [u32; 28],
    /// MD5 digest of the digested header span; zero in v9(a),
    /// populated in v9(c) and later.
    pub md5: [u8; 16],
    /// Buddy-system base offset; `0` means use the default
    /// `BASE = HEADEND + 4 * SEGARRSZ = 1336`.
    pub fl_base: u32,
}

/// Closed-properly flag from the header. The file is rejected
/// at parse time when `NotProperlyClosed`; callers that want
/// to inspect a possibly-corrupt file call
/// [`parse_permissive`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosedStatus {
    /// `?CLOSED_PROPERLY = 1`. File closed cleanly.
    ClosedProperly,
    /// `?NOT_PROPERLY_CLOSED = 0`. File open or process
    /// crashed; OTP would auto-repair on open.
    NotProperlyClosed,
}

/// DETS table type. The on-disk codes are 1, 2, 3
/// respectively per `dets.hrl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableType {
    Set,
    Bag,
    DuplicateBag,
}

/// Hash function recorded in the file header.
/// [`DetsFile::lookup`] reproduces both methods exactly through
/// the canonical `erly-term-hash` implementation exposed by
/// `erly-etf`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashMethod {
    /// `0`. R8 / R9 portable-hash. Deprecated; rare in modern
    /// files but still produced when a table is upgraded from
    /// older OTP.
    Phash,
    /// `1`. R10+ portable-hash-2. The default for files
    /// created by OTP 17 onward.
    Phash2,
}

/// Permissive variant of [`parse`] that accepts headers with
/// `closed_properly = NotProperlyClosed`, trailer-mismatch
/// conditions, AND silently bypasses the MD5 digest check on the
/// 156-byte digested header span (OTP's `has_md5` validation in
/// `dets_v9.erl:515-534`). Returns the same [`DetsFile`] shape;
/// caller inspects `header().closed_properly` to discover the
/// `NotProperlyClosed` condition and can re-run
/// [`DetsFile::verify_header_md5`] manually if a deferred MD5
/// check is wanted. Iteration may surface partial collections at
/// the tail.
pub fn parse_permissive(bytes: &[u8])
    -> Result<DetsFile<'_>, DetsError>;

/// DETS parse / decode error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DetsError {
    /// Input is shorter than the v9 header (312 bytes).
    #[error("input is too short for a v9 header ({len} bytes; need at least {needed})")]
    HeaderTruncated { len: usize, needed: usize },
    /// Input is too short to hold the 4-byte trailer after the header.
    #[error("input is too short for a v9 trailer ({len} bytes; need at least {needed})")]
    TrailerTruncated { len: usize, needed: usize },
    /// Magic cookie did not match `?MAGIC`. Either the bytes
    /// are not a DETS file or the file is some other format
    /// (mnesia `.DCL` log, disk_log, ...).
    #[error("not a DETS file (cookie 0x{cookie:08x} \
             != 0x0abcdef)")]
    NotADetsFile { cookie: u32 },
    /// File-format version was not 9. v8 was a different
    /// on-disk shape and is not supported.
    #[error("unsupported DETS version {version} (only \
             version 9 is supported)")]
    BadVersion { version: u32 },
    /// Table-type byte was not 1, 2, or 3.
    #[error("invalid DETS table-type code {code}")]
    InvalidTableType { code: u32 },
    /// Hash-method byte was not 0 or 1.
    #[error("invalid DETS hash-method code {code}")]
    InvalidHashMethod { code: u32 },
    /// `m`, `n`, and `next` cannot describe a valid OTP
    /// linear-hash split state.
    #[error("invalid DETS linear-hash state (m={m}, n={n}, next={next})")]
    InvalidHashState { m: u32, n: u32, next: u32 },
    /// `closed_properly` flag was neither 0 nor 1. OTP rejects
    /// this as `not_a_dets_file` (header corruption); we follow.
    #[error("invalid DETS closed_properly code {code} (must be 0 or 1)")]
    InvalidClosedFlag { code: u32 },
    /// `closed_properly` flag was zero. Strict parser rejects;
    /// permissive parser surfaces.
    #[error("DETS file was not closed properly (caller \
             may retry with parse_permissive)")]
    NotClosed,
    /// Header trailer self-consistency check failed: the
    /// 4-byte trailer at end-of-file did not match
    /// `eof - fl_base`. Strict parser rejects; permissive
    /// parser silently accepts (surfacing the condition
    /// through the iterator is deferred; see the
    /// surface-permissive-warnings entry).
    #[error("DETS trailer mismatch (trailer={trailer}, \
             eof={eof}, fl_base={fl_base})")]
    TrailerMismatch { trailer: u32, eof: u64, fl_base: u32 },
    /// A segment-array part pointer or slot pointer pointed
    /// outside the byte slice.
    #[error("DETS pointer 0x{offset:08x} exceeds input \
             length {len}")]
    PointerOutOfRange { offset: u32, len: usize },
    /// An object collection's declared size exceeded its
    /// container.
    #[error("DETS collection size {declared} at \
             0x{offset:08x} exceeds container")]
    CollectionOverflow { declared: u32, offset: u32 },
    /// An object's declared size exceeded its collection.
    #[error("DETS object size {declared} at 0x{offset:08x} \
             exceeds collection")]
    ObjectOverflow { declared: u32, offset: u32 },
    /// ETF decode of a stored object failed.
    #[error("ETF decode at 0x{offset:08x}: {source}")]
    Etf { offset: u32, #[source] source: erly_etf::DecodeError },
    /// A stored object was an atom or other non-tuple shape;
    /// DETS object semantics require tuples (the key is a
    /// tuple element at `keypos`).
    #[error("DETS object at 0x{offset:08x} is not a tuple \
             (got: {kind})")]
    ObjectNotTuple { offset: u32, kind: &'static str },
    /// `keypos` was outside the tuple's arity.
    #[error("DETS keypos {keypos} out of range for arity \
             {arity} at 0x{offset:08x}")]
    KeyposOutOfRange { keypos: u32, arity: usize, offset: u32 },
    /// The v9(c) header MD5 digest did not match the
    /// recomputed value. v9(a)/v9(b) files (all-zero stored
    /// digest) never trigger this.
    #[error("DETS header MD5 mismatch")]
    Md5Mismatch { stored: [u8; 16], computed: [u8; 16] },
    /// The ETF-to-portable-hash adapter violated its source
    /// contract. Intrinsically nonportable native-record shapes
    /// take the exact linear fallback instead.
    #[error("portable hash failed: {source}")]
    PortableHash {
        #[source]
        source: erly_etf::portable_hash::HashError,
    },
}
```

### Re-exports

```text
pub use erly_etf::{DecodeError, HashError, Term};
```

`DetsObject::key` / `value` hand back `Term`s, `DetsError::Etf` sources
the ETF `DecodeError`, and `DetsError::PortableHash` sources the
`HashError` (defined in `erly-term-hash`, re-exported by `erly-etf`).
A caller matching those variants needs no direct `erly-etf` dependency.

### Format details (precise)

**File header.** 312 bytes total, all big-endian unsigned
integers (Erlang's `<<X:32>>` produces big-endian). The layout
mirrors `dets_v9.erl` lines 50-93 verbatim:

```
offset  size  field
------  ----  -----
0       4     freelist_pos
4       4     cookie         (?MAGIC = 0x0abcdef)
8       4     closed_properly  (0 or 1)
12      4     type           (1=set, 2=bag, 3=duplicate_bag)
16      4     version        (9)
20      4     m
24      4     next
28      4     keypos
32      4     no_objects
36      4     no_keys
40      4     min_no_slots
44      4     max_no_slots
48      4     hash_method    (0=phash, 1=phash2)
52      4     n
56      112   buddy_counters (28 x u32; zero in 9(a))
168     16    md5            (zero in 9(a) and 9(b))
184     4     fl_base        (0 means use BASE = 1336;
                              non-zero in 9(d))
188     124   reserved
312     ----- end of header ------
```

Endianness: `<<FreeList:32, ..., FlBase:32>>` in `dets_v9.erl`
line 472-476 is the Erlang big-endian default. This crate
parses big-endian throughout.

**Trailer.** The last 4 bytes of the file are a `u32` file-size
trailer. `check_file_header/2` rejects when
`trailer != eof - fl_base` (`dets_v9.erl` line 535-536); we
follow.

**Segment-array layout.** After the 312-byte header:

```
HEADEND        4 * 256 = 1024 bytes  SegmentArray Pointers
HEADEND+1024   ...                    Variable region:
                                      SegmentArray Parts (4 x 512
                                      bytes each), Segments (8 x
                                      256 bytes each), and object
                                      collections, interleaved.
```

A slot index `s` (`0 <= s < next`) maps to a disk offset by:

1. `seg_no = s >> 8` (each segment holds 256 slots).
2. `part_no = seg_no >> 9` (each part holds 512 segment
   pointers).
3. `part_ptr_offset = HEADEND + 4 * part_no`. Read u32 there;
   that's the file offset of the SegmentArray Part.
4. `seg_ptr_offset = part_base + 4 * (seg_no mod 512)`. Read
   u32 there; that's the file offset of the Segment.
5. `slot_offset = seg_base + 8 * (s mod 256)`. Read 8 bytes
   there: a 4-byte size and a 4-byte pointer to the object
   collection (zero pointer = empty slot).

For pure traversal, we walk slots `0..next`
in order, skip zero pointers, and parse each pointed-to
collection.

**Indexed lookup.** OTP's persisted linear-hash state obeys
`next = m + n`, where `m` is a power of two at least 256,
`0 <= n < m`, and all three values are multiples of OTP's
256-slot segment size.
New tables start at `next = m, n = 0`; each split increments
`next` and `n` together, and round completion doubles `m` while
resetting `n` to zero. `lookup` validates that state before
hashing.

For `phash2`, let `h = erlang:phash2(key)`. The base slot is
`h band (m - 1)`; when that slot is below `n`, the split slot is
`h band (2*m - 1)`. Legacy `phash` uses
`h = erlang:phash(key, 0x03ffffff) - 1`, modulo `m` and `2*m`
at the same decision points. These are OTP
`dets_v9.erl::db_hash/2` semantics, not Rust's `Hash` and not a
hash of serialized ETF bytes.

Only the selected collection is decoded, followed by exact key
comparison to filter same-slot collisions. Multi-field native
records are the deliberate exception: ETF preserves the record
and its fields but not the VM-local declaration order needed by
`phash2`; legacy `phash` cannot reconstruct native-record
definitions at all. Those keys take the exact full traversal.
Other hash adapter failures remain typed errors rather than
silently widening the fallback.

**Object collection.** At the pointed-to offset:

```
+0   4   total_size  (header + body; body = total_size - 8)
+4   4   status      (?ACTIVE = 0x12345678; ?FREE = 0x3abcdef)
+8   ...  body       (variable; layout depends on table_type)
```

`FREE` collections are skipped during traversal. `ACTIVE`
collections are decoded.

**Object collection body.** Per `dets_v9.erl` lines 119-156:

- For `set` tables, the body is a sequence of one
  `[u32 size | object_bytes]` per key, where each `object_bytes`
  is a 131-prefixed ETF term (a tuple with the key at
  `keypos`). `size` includes the 4-byte size prefix
  (`size = 4 + len(object_bytes)`).
- For `bag` and `duplicate_bag` tables, the body is a
  sequence per key: each key has a `[u32 group_size]` header
  followed by `group_size - 4` bytes of
  `[u32 obj_size | object_bytes]` entries. A key may map to
  multiple objects; v0.1 surfaces each object as a separate
  `DetsObject` with the same key.

**Object encoding.** Stored objects are `term_to_binary/1`
output with the 131 prefix preserved (`dets_v9.erl` lines 656,
1252, 2344). Decoded via `erly_etf::decode_with_prefix`.

## Out of scope

### Out of domain

- **Writing.** This crate is a read-only parser. Writing DETS
  files requires buddy-system allocation, locking, and
  incremental flushes: a different responsibility that belongs
  in a write-side crate, not layered onto a sans-io reader.
  Callers that need to produce DETS files drive `dets:open_file/2`
  against a real OTP node and re-read the result with this crate.
- **Repair.** OTP rewrites `NOT_PROPERLY_CLOSED` files in
  place. Sans-io discipline forbids in-place rewrites.
  Callers wanting repair drive `dets:open_file/2` against
  a real OTP node (which performs the repair) and re-read
  the cleaned file with this crate.
- **DETS v8 file-format version.** No code path in OTP 24+
  produces v8; v9 has been the on-disk shape since R8.
  Reading legacy v8 files belongs to a forensic-archeology
  follow-on, not v0.1.
- **The bchunk format.** `dets:bchunk/2` is a streaming
  inter-node format used for table copies between live
  nodes; not an on-disk format.
- **Mnesia `.DCL` files.** Disk-log on-disk format. Belongs
  to `erly-disk-log`.
- **Mnesia `.DAT` schema files.** Mnesia-specific structural
  layer above DETS; belongs to a hypothetical `erly-mnesia`
  crate.
- **Mnesia `.LOG` / `.BUP` files.** Disk-log and backup
  formats; not DETS.
- **Free-list parsing.** The buddy-system free-lists section
  (between the segment region and the trailer) is allocator
  state for the write path. A read-only traversal parser
  reaches active collections directly via the slot table and
  has no need for allocator internals.
- **Streaming `parse(&mut Read)`.** The layout requires random
  access (header at front, slots in the middle, trailer at
  end). A streaming variant would add an I/O API to a sans-io
  crate, crossing the layer boundary this crate is defined by.
  Callers with files larger than RAM mmap and pass a slice;
  callers with piped input buffer to a temp file first.
- **DoS hardening.** Per stewardship trust model, this crate
  trusts user-supplied bytes from the user's own toolchain.
  Pointer bounds-checking and declared-size guards keep us
  panic-free on any input; we do not harden against
  attacker-tuned inputs.
- **Salsa and async.** ADRs 0002 / 0003. A `erly-dets-salsa`
  adapter would be a separate crate with its own scope doc;
  not layered onto a sans-io foundation crate.
- **Logging.** Foundation crates return data; they do not
  log.

### Deferred (with engineering reason)

- **Surface permissive-mode warnings (speculative ergonomics).**
  When `parse_permissive` accepts a `NotProperlyClosed` flag
  or a trailer mismatch, v0.1 silently allows iteration
  without flagging the condition through the iterator surface.
  Callers that want to know whether the parse was strict vs
  permissive inspect `header().closed_properly` and recompute
  the trailer themselves. *Engineering reason:* emitting
  warnings via the iterator requires either (a) injecting an
  extra `Result::Err` item at iteration start, which mixes
  cardinality of "objects" with "diagnostics", or (b) a
  parallel `warnings()` accessor on `DetsFile`. This is sugar
  on an already-complete surface (the header exposes the raw
  fields); the shape choice waits for a real caller's read
  pattern to anchor it.
- **Criterion benchmarks.** Per the stewardship deferred-
  benchmark pattern. *Engineering reason:* DETS reads are
  a cold path in the consuming tools (cluster explorer
  inspecting state once, forensic snapshot import once per
  case). Workload-budget framing in *Performance budget*
  below establishes the "don't be embarrassing" bar; the
  budget is conservative and named. Benchmarks verify the
  claim but the claim stands without them for a cold path.

## Definition of done for v0.1

- `parse`, `parse_permissive`, `DetsFile`, `DetsObject`,
  `DetsHeader`, `ClosedStatus`, `TableType`, `HashMethod`,
  `DetsError` implemented as documented.
- Header parse rejects truncation, bad cookie, bad version,
  invalid type / hash-method codes, mismatched trailer, and
  (in strict mode) `NotProperlyClosed`.
- Slot-table walk + collection decode for `set`, `bag`, and
  `duplicate_bag`.
- Real-fixture corpus: six committed binary
  files under `crates/erly-dets/tests/fixtures/`:
  - **set-typical.dets**: a `set` table with 15 entries
    using a mix of tuple sizes and value shapes.
  - **set-grown.dets**: a `set` table large enough to enter a
    linear-hash split round (`next > m`), proving traversal
    and point lookup include slots beyond the current base
    modulus.
  - **set-indexed-phash2.dets**: an OTP-written current-hash
    set covering a collision, compound and identity keys, and
    an OTP-persisted native-record key.
  - **set-indexed-phash.dets**: the same indexed corpus written
    through OTP's retained legacy-phash v9 path. The generator
    compiles the pinned OTP `dets_v9.erl` with only new-file
    hash selection changed, then creates, closes, and reopens
    the file through OTP's public DETS API.
  - **bag-typical.dets**: a `bag` table with multiple objects
    per key.
  - **duplicate-bag-typical.dets**: a `duplicate_bag` table
    with both unique and duplicated entries.
- Differential oracle (ADR 0008) at
  `crates/erly-dets/tests/fixtures/dets_oracle.toml`. Generated
  by `cargo xtask gen-dets-oracle` driving
  `crates/xtask/oracles/dets/probe.erl` over the committed
  fixtures. Each entry pins (fixture-name, table-type, keypos,
  no_objects, no_keys, sorted list of decoded tuples). Test
  asserts: parse + iterate + sort matches oracle.
- Per-error-variant unit tests for each `DetsError` variant
  (header truncation, bad cookie, bad version, etc.) using
  hand-corrupted bytes.
- Property test (proptest): never panics on arbitrary bytes
  (`parse` returns `Err` or a `DetsFile` whose iterator returns
  bounded results without panicking).
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`.
- All five gates green (build, test, clippy, fmt,
  check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-supplied bytes from the user's own toolchain
(DETS files an OTP node wrote, mnesia disc-copies dumps).
Same-access caveat applies. Parser is total; a malformed input
returns `Err`, never panics. The 312-byte header is bounds-
checked; every dereferenced segment / part / slot pointer is
bounds-checked against the slice length; declared collection
and object sizes are bounds-checked against their containers.
A maliciously crafted segment graph cannot induce unbounded
recursion (the slot walk is `0..next` linear; collection decode
is bounded by declared sizes; ETF decoding uses explicit
heap continuations rather than recursive descent).

## Performance budget

- Workload: the consuming pattern is "read once, iterate"
  for a forensic snapshot or cluster-inspector pass. Typical
  DETS sizes range from a few KB (a config-flag table) to
  hundreds of MB (a mnesia disc-copy of an event log).
- Budget:
  - Header parse: O(1), well under 1 microsecond.
  - Iteration: linear in `no_objects`. Per-object cost is
    dominated by ETF decode, which `erly-etf` measures.
    Slot-table walk overhead is O(next) reads of 8 bytes each
    plus a small constant. The iterator retains its decoded-
    result queue allocation between active slot collections.
  - Portable-key lookup: O(1) slot-table reads plus decode of
    one target collection; exact equality filters collisions.
    Native-record keys whose portable field order cannot be
    reconstructed from ETF fall back to O(no_objects).
  - Memory: O(1) per object during iteration; the `DetsFile`
    value itself borrows the input slice (no copies).
- "Don't be embarrassing" target: traversal of a 100MB DETS
  file with 1M small objects completes in well under 30
  seconds on a modern host. Cold path; benchmarks deferred.

## Test strategy

- **Unit tests.** Per-error-variant tests for each
  `DetsError` variant using hand-corrupted minimal headers.
- **Real fixtures.** Six committed binary files (see DoD)
  generated by `oracles/dets/gen.erl` against the OTP
  toolchain pinned in `mise.toml`. Indexed fixtures cover both
  v9 hash methods, same-slot collisions, compound / identity /
  native-record keys, and a grown split table.
- **Lookup locality.** Tests mutate target and unrelated slot
  pointers in a real OTP fixture. The target produces a typed
  pointer error; the unrelated corruption is not consulted.
- **Differential oracle.** Per ADR 0008. Probe drives
  `dets:open_file/2` + `dets:traverse/2` and emits a TOML
  digest pinning (table_type, keypos, no_objects, no_keys,
  sorted decoded tuples). Test asserts: our parse + iterate
  + sort matches oracle, byte-for-byte after Erlang-source
  rendering.
- **Property tests.** `proptest`: arbitrary bytes never
  panic (`parse` returns either `Ok` or `Err`; if `Ok`, the
  iterator yields a bounded sequence of `Result<DetsObject,
  DetsError>` without panicking).
- **ADR 0018 probe tests.** `tests/probe.rs` (16 tests):
  positive cases for the three committed DETS fixture types;
  negative cases for seven foreign-format fixtures (BEAM IFF,
  cprof ETF, msacc ETF, boot script, disk-log halt-log,
  ETS snapshot, Gleam cache); and six constructed-input edge
  cases (empty bytes, all-zeros, 7-byte truncation, wrong
  offset, plain text, exact 8-byte magic prefix).

## Runtime stance

Sans-io per ADR 0002. Pure data + parser. No salsa
(ADR 0003). Std-only at the public surface plus
`erly-symbols`, `erly-etf`, `thiserror`, `md-5`
(RustCrypto, workspace dep, per ADR 0013).
`#![forbid(unsafe_code)]`.

## Open questions

1. **Strict vs permissive default.** v0.1 makes `parse`
   strict (rejects `NotProperlyClosed`) and offers
   `parse_permissive` as the opt-in. The alternative is
   `parse` always returns `Ok` with the status surfaced and
   callers branch. The strict default mirrors OTP's
   `dets:open_file/2`, which refuses to open a not-properly-
   closed file without `repair => force`. If a real caller
   surfaces a workload where most files in their corpus are
   in-progress writes (e.g. crash-snapshot inspection), we
   loosen to surface-by-default.
2. **`DetsObject` shape vs raw `Term` iterator.** v0.1
   surfaces key and object access through a value that stores
   one tuple plus its validated `keypos` index.
   A simpler alternative is to return the raw `Term` and let
   the caller extract. The pair shape is ergonomic for the
   common "filter by key" pattern; the raw shape is one
   less abstraction. This is reversible -- promoting
   `DetsObject` to public-only or demoting to a `terms()`
   method as well. A second caller pattern would anchor the
   choice; absent one, the pair shape ships as the more
   ergonomic default.
3. **Linear hashing's `n`/`m`/`next` exposure.** v0.1
   surfaces all three on `DetsHeader` since they're free
   information callers may want for correctness checks.
   `m` is the base modulus for the current split round,
   `n` is the number of completed splits, and `next` is the
   allocated slot count and exclusive traversal bound. A grown
   table can therefore have `next > m`. If a future API takes
   a higher-level `slot_count() -> u32` accessor, it returns
   `next`; the raw fields remain available for hash diagnostics.

## Notes on design choices

Four load-bearing decisions:

- **Big-endian on-disk parse.** OTP's `<<X:32>>` is big-endian
  by default; DETS files written on any host are big-endian on
  disk regardless of BEAM's native-endian in-memory term
  representation. We parse big-endian throughout. Pinning this
  decision here so a future "should we follow host endianness"
  proposal has the prior reasoning at hand.
- **Read-only.** The toolbox-test for DETS reads is "give me
  the tuples". Repair, write, and bchunk are write-shape
  concerns or live-node concerns that don't fit a sans-io
  reader. The crate ships full traversal (`objects()`) and
  OTP-indexed by-key lookup (`lookup()`). Exact linear fallback
  is reserved for native-record keys whose VM-local field order
  is not present in ETF.
- **Pair `(key, object)` instead of raw tuples.** DETS's
  on-disk model already separates the key-prefixed
  collection from the per-object body; surfacing the pair
  matches the on-disk shape. Callers that want the raw
  tuple call `obj.object` directly.
- **Strict default + permissive opt-in.** Mirrors OTP's
  default. `parse_permissive` is named the same way OTP
  names its `repair => force` opt-in: explicit, asks the
  caller to acknowledge the risk.
