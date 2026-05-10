# rizer-ets-snapshot

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `rizer-disk-log`,
`rizer-etf`, `rizer-symbols`)

## What this crate is

A read-only reader for the binary file format that OTP's
`ets:tab2file/2,3` writes (and `ets:file2tab/1,2` reads back).
Input is a single `.ets` file (path or bytes); output is a
typed [`EtsSnapshot`] carrying the header metadata, the
sequence of stored objects (as [`rizer_etf::Term`] values --
the objects' shape depends on user-defined keypos and is not
typed at this layer), and the optional trailer (`object_count`
plus `md5sum` digest).

The on-disk shape is **a `disk_log` halt-log with internal
format**. The first item is the ETS metadata tuple; subsequent
items are the table objects; the last item -- when
`extended_info` is non-empty -- is the
`['$end_of_table', [{count, N}, {md5, Digest}]]` trailer.
This crate composes [`rizer_disk_log::parse_segment`] for
framing and decodes the ETS-specific item shape on top.

This is the second forensic-reader crate in phase 9 (after
`rizer-dets`, which reads the DETS table format -- the
on-disk-during-runtime sibling of ETS). Forcing function:
forensic tools, post-mortem inspectors, and data-migration
utilities that need to read an ETS snapshot without spinning
up an OTP node.

References:
`~/github/erlang/otp/lib/stdlib/src/ets.erl` (`tab2file/2,3`
at lines 2870-2970, `file2tab/1,2` and the validation
helpers `get_header_data` / `verify_header_mandatory` /
`md5_*` at lines 3140-3340 -- the canonical write and read
paths);
`~/github/erlang/otp/lib/kernel/src/disk_log_1.erl` (the
underlying framing layer this crate inherits via
`rizer-disk-log`);
`~/github/erlang/otp/lib/kernel/include/disk_log.hrl` (the
disk_log magic bytes and item-header layout).

Oracle posture follows ADR 0008. The differential oracle pins
the parser's output against `ets:tabfile_info/1` -- the
public OTP entry point that returns the snapshot's header
metadata as a proplist. The probe drives `tabfile_info/1` per
fixture and emits a TOML reduction; the rizer parser's output
is collapsed to the same shape and compared.

## Scope

Two surfaces: a path entry point that reads a single .ets
file and a sans-io byte-slice parser.

### Public API

```text
// ----- entry points ------------------------------------------------

/// Open an ETS snapshot file. Returns a typed [`EtsSnapshot`]
/// with the header, objects, and (when present) the trailer.
/// Total over the file shape; never panics. Errors are
/// recoverable (typed [`EtsSnapshotError`]).
pub fn open(path: impl AsRef<Path>)
    -> Result<EtsSnapshot, EtsSnapshotError>;

/// Parse ETS snapshot bytes (sans-io). Same parse path
/// `open` uses.
pub fn parse(bytes: &[u8])
    -> Result<EtsSnapshot, EtsSnapshotError>;

// ----- types -------------------------------------------------------

/// A parsed ETS snapshot.
#[derive(Debug, Clone)]
pub struct EtsSnapshot {
    path: Option<PathBuf>,
    header: EtsHeader,
    /// Each object as the ETF-decoded term that was written.
    /// The shape is user-dependent (a tuple whose `keypos`-th
    /// element is the key); we do not project further.
    objects: Vec<rizer_etf::Term>,
    /// Trailer (when `extended_info` was non-empty).
    trailer: Option<EtsTrailer>,
}

impl EtsSnapshot {
    pub fn path(&self) -> Option<&Path>;
    pub fn header(&self) -> &EtsHeader;
    pub fn objects(&self) -> &[rizer_etf::Term];
    pub fn trailer(&self) -> Option<&EtsTrailer>;

    /// Verify the trailer's `{count, N}` against the actual
    /// object count. Returns `Ok(true)` on match, `Ok(false)`
    /// if no count trailer was recorded.
    pub fn verify_count(&self) -> bool;
}

/// Header metadata, parsed from the first item.
///
/// The on-disk header is a tuple of 2-tuples
/// `{ {k1, v1}, {k2, v2}, ... }` -- the result of
/// `list_to_tuple/1` over a proplist of pairs. We surface
/// the canonical keys as typed fields and the rest as an
/// `extras` map for forward compatibility (OTP versions add
/// runtime-specific keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EtsHeader {
    /// Table name (atom).
    pub name: Atom,
    /// Table type. `set` / `bag` / `duplicate_bag` /
    /// `ordered_set`.
    pub kind: EtsKind,
    /// Access protection: `public` / `protected` / `private`.
    pub protection: EtsProtection,
    /// Whether the table was named.
    pub named_table: bool,
    /// Key position (1-based per Erlang convention).
    pub keypos: u32,
    /// Object count at dump start (informational; may differ
    /// from actual object count for `public` tables modified
    /// mid-dump).
    pub size: u64,
    /// File-format major version (always `1` since STDLIB
    /// 1.5.1; older files report `0`).
    pub major_version: u32,
    /// File-format minor version.
    pub minor_version: u32,
    /// `extended_info` keys requested at write time.
    pub extended_info: Vec<EtsExtendedInfo>,
    /// Any other keys present in the header tuple. ETF terms
    /// stored verbatim. Includes runtime-specific values like
    /// `node`, `owner`, `heir`, `memory`, `compressed`, and
    /// any keys added in future OTP versions we do not name
    /// directly.
    pub extras: Vec<(Atom, rizer_etf::Term)>,
}

/// ETS table type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EtsKind { Set, Bag, DuplicateBag, OrderedSet }

/// ETS access protection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EtsProtection { Public, Protected, Private }

/// `extended_info` flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EtsExtendedInfo { ObjectCount, Md5Sum }

/// Trailer item: `['$end_of_table', [{count,N}, {md5,Digest}]]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EtsTrailer {
    /// Object count from `{count, N}`. `None` when
    /// `extended_info` did not request `object_count`.
    pub object_count: Option<u64>,
    /// MD5 digest from `{md5, <<16-byte>>}`. `None` when
    /// `extended_info` did not request `md5sum`.
    pub md5: Option<[u8; 16]>,
}

// ----- error type --------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum EtsSnapshotError {
    /// Filesystem read failed.
    #[error("filesystem read of {path:?} failed: {source}")]
    Io { path: PathBuf, #[source] source: std::io::Error },

    /// disk_log framing layer rejected the bytes.
    #[error("disk_log framing error: {0}")]
    DiskLog(rizer_disk_log::DiskLogError),

    /// ETF decode of an item failed.
    #[error("ETF decode of item {item_index} failed: {source}")]
    Etf { item_index: usize, #[source] source: rizer_etf::DecodeError },

    /// Header item missing or wrong shape.
    #[error("invalid header item: {detail}")]
    InvalidHeader { detail: String },

    /// Header missing one of the mandatory keys
    /// (`name`, `type`, `protection`, `named_table`, `keypos`,
    /// `size`).
    #[error("header missing mandatory key `{key}`")]
    MissingHeaderKey { key: &'static str },

    /// File-format major version is greater than 1 -- newer
    /// than this reader supports. Replicates ets.erl's
    /// `unsupported_file_version` throw.
    #[error("unsupported file version: major={major}, minor={minor}")]
    UnsupportedVersion { major: u32, minor: u32 },

    /// Trailer item present but its shape is invalid (not the
    /// expected `['$end_of_table', InfoList]` cons).
    #[error("invalid trailer: {detail}")]
    InvalidTrailer { detail: String },

    /// File declared `extended_info != []` but the trailer is
    /// missing.
    #[error("expected trailer item for extended_info={extended_info:?} but file ended")]
    MissingTrailer { extended_info: Vec<EtsExtendedInfo> },
}
```

### Format details (precise)

**File framing.** Inherited from `rizer-disk-log` -- a halt-log
with internal format. 8-byte file header (`LOGMAGIC` then
status). Each item: 4-byte size (u32be) + 4-byte
`BIGMAGICHEAD` magic + ETF payload. Items >= 65528 bytes have
a 16-byte per-item MD5 inserted between magic and payload.

**Header item.** First item; ETF-decodes to a tuple of
2-tuples `{ {k1, v1}, {k2, v2}, ... }` (the result of
`list_to_tuple/1` over `ets:info/1`'s proplist). Mandatory
keys (per ets.erl
`verify_header_mandatory/1`): `name`, `type`, `protection`,
`named_table`, `keypos`, `size`. Optional canonical keys
read by this crate: `major_version`, `minor_version`,
`extended_info`. Everything else is preserved in
`EtsHeader::extras`.

**Object items.** Items 1..N. Each ETF-decodes to a single
term (the object as written). For `ordered_set` tables the
order is key-ascending; for hash-based table types the
order is hash-table order (unspecified).

**Trailer item.** When `extended_info` is non-empty, the last
item ETF-decodes to `['$end_of_table', InfoList]`. Cons cell
shape: a 2-element proper list whose head is
`'$end_of_table'` and whose tail wraps a single-element
proper list of the info proplist. `InfoList` is a proper
list of `{count, N}` and/or `{md5, <<16-byte>>}` tuples.

**MD5 coverage.** The hash is computed over the raw header
ETF bytes followed by each object's raw ETF bytes, in file
order. The trailer item itself is excluded. To verify, the
reader retains the original ETF byte slices alongside the
decoded terms and re-feeds them in order.

**Version discriminator.** `major_version > 1` raises
`UnsupportedVersion` at parse time, replicating ets.erl's
`unsupported_file_version` throw. Files without an explicit
`major_version` key (pre-STDLIB-1.5.1) default to
major=0/minor=0 and parse as best-effort.

## Out of scope

### Out of domain

- **Writing.** v0.1 is read-only. Writing requires the
  in-process buddy-style file management that has no
  consumer in this toolbox.
- **Loading into a live ETS table.** `ets:file2tab/1`
  side-effects: `ets:new` + `ets:insert` per object. That
  is a runtime concern; this crate decodes the snapshot
  without touching ETS.
- **Salsa, async.** ADR 0002 / 0003.
- **Logging.** Foundation crates return data; they do not
  log.

### Deferred (with engineering reason)

- **MD5 trailer verification.** The trailer's `{md5, Digest}`
  value is exposed via [`EtsTrailer::md5`] but the parser
  does not verify it. *Engineering reason:* same as the
  rizer-dets / rizer-disk-log MD5-deferral pattern -- no
  rizer crate has adopted a hash dependency yet, so picking
  one unilaterally would commit the workspace to a default
  without evidence. Consumers who care can re-walk the
  source bytes themselves (the disk_log framing is public)
  and feed them through their hash of choice. Lands together
  with the workspace-wide hash-crate adoption when the third
  deferring crate forces the ADR (see plan.md open question).
- **Per-large-item MD5 verification.** disk_log items >=
  65528 bytes carry a per-item MD5 inserted between the
  magic and the ETF payload. Verifying that hash is the
  disk_log layer's job, not ours; v0.1 trusts
  rizer-disk-log here. Same posture rizer-disk-log v0.1
  takes for its own per-item MD5 (deferred there per the
  hash-crate ADR question).
- **Streaming object iterator.** v0.1 returns
  `Vec<rizer_etf::Term>`. *Engineering reason:* ETS
  snapshots fit comfortably in memory for typical
  forensic workloads (millions of small tuples = tens of
  MB). A `objects_iter() -> impl Iterator<...>` lands when
  a consumer surfaces with multi-GB tables.
- **Verifying mid-dump consistency for `public` tables.**
  ets.erl line 3240-3251 checks `size == count(rows)` only
  when `extended_info=[]`; this is best-effort because
  `public` tables can be modified during the dump. v0.1
  exposes both values via the API; consumers decide.
- **Criterion benchmarks.** Per the deferred-benchmark
  pattern.

## Definition of done for v0.1

- `open`, `parse`, `EtsSnapshot`, `EtsHeader`, `EtsKind`,
  `EtsProtection`, `EtsExtendedInfo`, `EtsTrailer`,
  `EtsSnapshotError` implemented as documented.
- `EtsSnapshot::verify_count` implemented.
- Real-fixture corpus committed under
  `crates/rizer-ets-snapshot/tests/fixtures/`:
  - **set-typical/**: a `set` table with a handful of
    `{Key, Value}` rows, default options.
  - **ordered-set-typical/**: an `ordered_set` table with
    rows; `extended_info=[object_count, md5sum]` so the
    trailer is present.
  - **bag-typical/**: a `bag` table.
  - **empty-set/**: a `set` table with zero rows.
  - **named-table/**: a named table; covers the
    `named_table=true` case.
- Differential oracle (ADR 0008) at
  `crates/rizer-ets-snapshot/tests/fixtures/ets_oracle.toml`,
  generated by `cargo xtask gen-ets-snapshot-oracle`
  driving `crates/xtask/oracles/ets-snapshot/probe.erl`.
  The probe drives `ets:tabfile_info/1` per fixture and
  emits TOML pinning: name, kind, protection, named_table,
  keypos, size, major_version, minor_version,
  extended_info, plus object count and MD5 trailer values
  when present.
- Per-error-variant unit tests using hand-corrupted bytes.
- Property test (proptest): `parse` never panics on
  arbitrary bytes.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
- xtask subcommands `gen-ets-snapshot-fixtures`,
  `gen-ets-snapshot-oracle` with usage strings.
- All five gates green (build, test, clippy, fmt,
  check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-supplied filesystem paths and bytes from
the user's own ETS snapshot. Same-access caveat applies.
Layer-2 framing trust inherited from rizer-disk-log;
ETF-decode trust inherited from rizer-etf. Shape errors
(missing mandatory keys, bad version, bad trailer shape)
surface as typed `EtsSnapshotError` without panicking.

## Performance budget

- Workload: post-mortem inspection of an ETS snapshot.
  Sizes range from a few KB (small lookup table) to a few
  GB (large analytic dump).
- Budget: linear in input bytes; per-item ETF decode
  dominates. Memory is O(objects).
- "Don't be embarrassing": a 100MB snapshot with 1M
  objects parses in well under 30 seconds on a modern
  host. Cold path; benchmarks deferred per the
  deferred-benchmark pattern.

## Test strategy

- **Unit tests.** Hand-built byte sequences exercising
  every error variant: bad disk_log magic, missing
  mandatory header key, unsupported version, malformed
  trailer, trailer-expected-but-missing.
- **Real fixtures.** Five committed `.ets` files generated
  by `oracles/ets-snapshot/probe.erl` against the pinned
  OTP toolchain (two-step `gen-ets-snapshot-fixtures` /
  `gen-ets-snapshot-oracle` pattern).
- **Differential oracle.** Per ADR 0008. Probe drives
  `ets:tabfile_info/1` on each fixture and emits the
  same comparison shape as the parser produces (header
  metadata + trailer values).
- **Property tests.** `proptest`: arbitrary bytes never
  panic for `parse`.

## Runtime stance

Layer 3 composition crate. `parse` is sans-io; `open` uses
`std::fs` synchronously. No tokio, no async-std, no salsa
(ADR 0003). Std-only at the public surface plus
`rizer-disk-log`, `rizer-etf`, `rizer-symbols`,
`thiserror`. `#![forbid(unsafe_code)]`.

## Open questions

1. **MD5 verification deferral.** v0.1 exposes the
   trailer's `{md5, Digest}` value but does not verify
   it -- same posture rizer-dets and rizer-disk-log
   already take. This is now the third crate deferring
   for the same engineering reason; per the open
   question on plan.md, this should trigger the
   workspace-wide hash-crate adoption ADR. Done as a
   follow-on, not v0.1.
2. **Header `id` and `owner` opacity.** The on-disk
   header contains a `reference()` (`id`) and `pid()`
   (`owner`) that are runtime-coupled and not meaningful
   on the reading side. v0.1 stores both verbatim in
   `extras`; consumers ignore them. Exposing them as
   typed fields would imply meaning they do not have.
3. **Mid-dump `size` mismatch reporting.** A `public`
   table modified during dump may report `size != actual
   object count`. v0.1 surfaces both via the API and lets
   consumers decide; we do not promote the mismatch to an
   error.

## Notes on design choices

- **Layer 3, composing rizer-disk-log.** The on-disk
  framing is identical to disk_log halt-log internal
  format; reusing rizer-disk-log keeps the framing
  oracle in one place (per ADR 0010's view-crate
  inheritance).
- **Objects as `Vec<rizer_etf::Term>`.** The shape of
  each object depends on user-defined `keypos` and the
  table's record schema. Typing further would require
  per-snapshot schema information we do not have. The
  `Term` is faithful to what the file contains.
- **Header `extras` map.** Forward-compatible with future
  OTP additions (e.g. new `write_concurrency` modes,
  decentralized counters). The canonical keys we name
  cover the v0.1 contract; the rest stays accessible
  without us claiming to understand them.
- **MD5 surfaced but not verified.** `parse` always
  succeeds when the bytes decode; the trailer's md5
  digest is exposed as a `[u8; 16]` value but verifying
  it requires a hash crate the workspace has not yet
  adopted (rizer-dets and rizer-disk-log are deferring
  for the same reason). Consumers who care can hash
  themselves.
