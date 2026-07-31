# erly-mnesia

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `erly-dets`,
`erly-disk-log`, `erly-etf`, `erly-symbols`)

## What this crate is

A read-only reader for an OTP mnesia data directory. Input is a
filesystem path (or, for the per-file parsers, raw bytes); output
is a typed `MnesiaDirectory` value carrying the schema, per-table
storage classification, and a thin lazy reader for table contents.
The crate composes `erly-dets` (DETS v9, used for `schema.DAT`,
`<tab>.DAT` disc-only tables, and the historical `.DAT` index
sidecars) and `erly-disk-log` (used for `<tab>.DCD` snapshots and
`<tab>.DCL` redo logs).

This is the first crate of phase 9's mnesia slice. Forcing
function: anyone analysing a node's persistent state offline
-- forensic tools, mnesia migration validators, point-in-time
recovery tooling, cluster-state comparators -- reaches for "open
this mnesia directory, give me each table" as the first hour of
work. The OTP-side path is `mnesia:start/0` followed by
`mnesia:dirty_match_object/2`; programmatic Rust callers want a
typed view over a directory snapshot, not a live node.

References:
`~/github/erlang/otp/lib/mnesia/src/mnesia_lib.erl` (per-table
filename builders at lines 320-336: `tab2dat`, `tab2dcd`,
`tab2dcl`, etc.; `dets_to_ets/6` at lines 1338-1348 -- the
canonical schema-load using `keypos = 2`);
`~/github/erlang/otp/lib/mnesia/src/mnesia_schema.erl`
(`real_suffixes/1` at line 3097 -- enumerated file-extension list;
`do_read_disc_schema/2` at lines 565-580 -- canonical
schema.DAT load; `cs2list/1` at lines 742-763 -- the
record-to-proplist serializer; `list2cs/2` at lines 790-887 --
the inverse with default supply for missing keys);
`~/github/erlang/otp/lib/mnesia/src/mnesia_log.erl` (`dcd2ets/2`
at lines 942-994 -- canonical DCD reader; `load_dcl/2` at lines
977-994 -- canonical DCL replay; `#log_header{}` shapes at lines
209-216 -- pinned versions for each log kind);
`~/github/erlang/otp/lib/mnesia/src/mnesia.hrl` (`#cstruct{}` at
lines 85-103; `#log_header{}` at lines 114-118; `#commit{}` at
lines 121-128).

Oracle posture follows ADR 0008 (differential testing not optional
for crates over a wire format; mnesia composes two formats whose
oracles are inherited per ADR 0010, but the directory-walk and
cstruct-extraction layers add their own oracle pins). The probe
drives `mnesia:start/0` against the fixture directory, then for
each table emits `(name, type, storage, sorted
term_to_binary digests of the records and ops)`. The oracle
sorts digests before pinning for stability; this is an oracle
artifact, not a property of the on-disk format.

## Scope

A composition crate exposing two parallel surfaces:

- **Directory entry point.** `MnesiaDirectory::open(path)` reads
  `schema.DAT`, classifies each table by storage type, and
  exposes lazy per-table readers. Uses `std::fs` for the directory
  walk and per-file reads. ADR 0002's sans-io ban is on
  foundation and protocol crates only; this is a layer-3
  composition crate where filesystem orchestration is the point.
- **Per-file parsers.** `parse_schema(bytes)`, `parse_dcd(bytes)`,
  `parse_dcl(bytes)`, `parse_disc_only(bytes)` are sans-io and
  re-exported. Callers who already hold the bytes (tarballs,
  in-memory snapshots, network-fetched buffers) bypass the
  directory walker.

The two surfaces share their typed value shapes; the directory
walker is a thin convenience over the per-file parsers plus a
filesystem-state report.

### Public API

```text
// ----- directory entry point ----------------------------------------

/// Open a mnesia data directory and parse its schema. Returns
/// a typed [`MnesiaDirectory`] holding the parsed schema and a
/// directory-state report. Per-table contents are read lazily
/// via [`MnesiaDirectory::read_table`]. Total over the directory
/// shape; never panics. Errors are recoverable
/// (typed [`MnesiaError`]).
pub fn open(path: impl AsRef<Path>)
    -> Result<MnesiaDirectory, MnesiaError>;

/// A parsed mnesia data directory.
#[derive(Debug, Clone)]
pub struct MnesiaDirectory {
    root: PathBuf,
    schema: Schema,
    state: DirectoryState,
}

impl MnesiaDirectory {
    /// The directory root passed to [`open`].
    pub fn root(&self) -> &Path;

    /// Parsed schema: every table the schema declares, including
    /// the schema's own row.
    pub fn schema(&self) -> &Schema;

    /// Filesystem-state report: presence of transaction-log
    /// files, fallback files, and rename-staging files. Surfaces
    /// the staleness condition without forcing the caller to
    /// list the directory themselves.
    pub fn state(&self) -> &DirectoryState;

    /// Read the contents of one table by name. Returns a
    /// [`TableView`] whose variant matches the table's storage
    /// type. Returns [`MnesiaError::UnknownTable`] when the name
    /// is not in the schema.
    pub fn read_table(&self, name: &Atom)
        -> Result<TableView, MnesiaError>;
}

// ----- schema -------------------------------------------------------

/// Parsed schema. Includes the schema's own row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schema {
    /// Every table in declaration order, keyed by name.
    pub tables: Vec<Cstruct>,
}

impl Schema {
    /// Lookup a cstruct by name.
    pub fn get(&self, name: &Atom) -> Option<&Cstruct>;
}

/// One table's structural definition. Mirrors mnesia's `#cstruct{}`
/// record (see `mnesia.hrl:85-103`) with load-bearing fields
/// surfaced as typed values and forward-compat keys preserved in
/// `extras`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cstruct {
    /// Table name (atom).
    pub name: Atom,
    /// Set / bag / ordered_set.
    pub table_type: TableType,
    /// Table-level *dominant* storage class (lossy convenience; see
    /// `storage_for_node` for the faithful per-node answer).
    pub storage: Storage,
    /// Every per-class node list, retained verbatim. Drives
    /// `storage_for_node`.
    pub storage_layout: StorageLayout,
    /// Tuple field at which the key sits. 1-based, mirrors
    /// mnesia's record convention. Default is 2 (record name at
    /// position 1, key at 2).
    pub keypos: u32,
    /// Field names in tuple order. The atom at index 0 is the
    /// record name (typically the table name unless overridden).
    pub attributes: Vec<Atom>,
    /// Record name. May differ from `name` when a table aliases
    /// a different record shape.
    pub record_name: Atom,
    /// Per-attribute index positions (1-based field positions
    /// that mnesia maintains a secondary index for). Empty when
    /// no indexes are declared.
    pub index: Vec<IndexSpec>,
    /// Startup sort key. OTP `load_order` (default `0`).
    pub load_order: i64,
    /// `read_write` (default) or `read_only`.
    pub access_mode: AccessMode,
    /// Majority-write requirement (default `false`).
    pub majority: bool,
    /// Each node holds an independent copy (default `false`).
    pub local_content: bool,
    /// SNMP ustruct (`[]` or `[{key, Types}]`); raw `Term`.
    pub snmp: erly_etf::Term,
    /// User-defined `[Record]` properties (sorted); raw `Term`.
    pub user_properties: erly_etf::Term,
    /// Fragmentation `[{Key, Val}]` proplist (sorted); raw `Term`.
    pub frag_properties: erly_etf::Term,
    /// Backend `[{Key, Val}]` (ets/dets) proplist (sorted); raw
    /// `Term`.
    pub storage_properties: erly_etf::Term,
    /// Replica-conflict version: `{{Major, Minor}, [Node]}`.
    /// Surfaced as raw `Term` to avoid coupling to mnesia's
    /// version arithmetic.
    pub version: erly_etf::Term,
    /// Cookie used for table-replica matching. Raw `Term` for the
    /// same reason as `version`.
    pub cookie: erly_etf::Term,
    /// Forward-compat extras: cstruct keys we didn't recognise.
    /// Preserved verbatim so a future OTP that adds a key does
    /// not silently drop it.
    pub extras: Vec<(Atom, erly_etf::Term)>,
}

impl Cstruct {
    /// Classify a single node's storage for this table, mirroring
    /// OTP's `mnesia_lib:cs_to_storage_type(Node, Cs)`
    /// (`mnesia_lib.erl:344-348`): check `disc_copies`, `ram_copies`,
    /// `disc_only_copies`, then each external backend, returning the
    /// first whose node list contains `node`. `None` means the node
    /// holds no replica (OTP's `unknown`). This is the faithful
    /// per-node answer; unlike `storage` it models heterogeneous
    /// clusters and reaches every external backend.
    pub fn storage_for_node(&self, node: &Atom) -> Option<Storage>;
}

/// Table access mode (OTP `access_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessMode {
    /// `read_write` (default).
    ReadWrite,
    /// `read_only`.
    ReadOnly,
}

/// Mnesia table type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableType {
    /// Mnesia `set` (one value per key, hash-ordered).
    Set,
    /// Mnesia `bag` (multiple values per key, hash-ordered).
    Bag,
    /// Mnesia `ordered_set` (one value per key, key-ordered).
    OrderedSet,
}

/// Where a table's data lives. The node lists name the cluster
/// peers that hold a copy; offline reading uses the local copy
/// only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Storage {
    /// `ram_copies`: in-memory only on the named nodes. No
    /// on-disk file in this directory.
    RamCopies { nodes: Vec<Atom> },
    /// `disc_copies`: in-memory plus DCD snapshot + DCL redo log
    /// on disk on the named nodes.
    DiscCopies { nodes: Vec<Atom> },
    /// `disc_only_copies`: DETS file on disk on the named nodes;
    /// no in-memory copy.
    DiscOnlyCopies { nodes: Vec<Atom> },
    /// `external_copies`: a third-party backend module manages
    /// the storage. v0.1 surfaces the backend name and node
    /// list; reading content is out of scope (the backend module
    /// is needed to interpret on-disk shape).
    External {
        backend: Atom,
        nodes: Vec<Atom>,
    },
}

/// The full per-class node lists for one table, retained verbatim.
/// Drives `Cstruct::storage_for_node`. `external_copies` keeps every
/// `{Backend, [Node]}` entry (a table may declare more than one).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StorageLayout {
    pub ram_copies: Vec<Atom>,
    pub disc_copies: Vec<Atom>,
    pub disc_only_copies: Vec<Atom>,
    pub external_copies: Vec<(Atom, Vec<Atom>)>,
}

/// One secondary-index declaration on a cstruct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexSpec {
    /// 1-based attribute position (or attribute name in newer
    /// OTP) that the index covers.
    pub attribute: erly_etf::Term,
    /// Index type. Modern OTP records `bag` or `ordered`; for
    /// bare-term (older OTP) index entries, `kind` is set to
    /// `ordered` (the OTP-preferred default per
    /// `mnesia_schema:prefered_index_types/1`) and the position
    /// lives in `attribute`.
    pub kind: erly_etf::Term,
}

// ----- directory state ----------------------------------------------

/// Filesystem-state report. Names of files whose presence
/// indicates a non-steady-state condition that an offline reader
/// should know about.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DirectoryState {
    /// `LATEST.LOG` exists. Indicates the active transaction log
    /// holds committed-but-not-yet-flushed records that v0.1
    /// does not replay. Callers seeing this flag should treat
    /// the table view as slightly stale.
    pub latest_log_present: bool,
    /// `PREVIOUS.LOG` exists. Indicates the previous run shut
    /// down before a successful dump; same staleness implication
    /// as `latest_log_present`.
    pub previous_log_present: bool,
    /// `FALLBACK.BUP` exists. A live mnesia would restore from
    /// this instead of reading `schema.DAT`. v0.1 reads
    /// `schema.DAT` regardless and surfaces this flag so a
    /// caller can warn or refuse.
    pub fallback_bup_present: bool,
    /// `schema.DAT.tmp` exists. Indicates a crash mid-rename of
    /// the schema; either the new schema was not yet committed
    /// or the old was not yet replaced.
    pub schema_tmp_present: bool,
    /// One or more `*.TMP`, `*.BUPTMP`, `*.RET`, or `*.DMP`
    /// staging files exist (mid-operation crash residue).
    pub staging_files: Vec<PathBuf>,
    /// One or more legacy `DECISION.LOG` / `PDECISION.LOG`
    /// files exist. Modern OTP no longer writes these; presence
    /// suggests migration from a very old node.
    pub legacy_decision_log_present: bool,
    /// Table-specific `.LOG` files (`<tab>.LOG` produced by
    /// `mnesia_lib:tab2log/1`). Does not include `LATEST.LOG` or
    /// `PREVIOUS.LOG`, which are surfaced in their own flags
    /// above. OTP lists `.LOG` as a standard real suffix alongside
    /// `.DAT`, `.BUP`, `.DCL`, `.DCD` in
    /// `mnesia_schema:real_suffixes/1`.
    pub table_logs: Vec<PathBuf>,
}

// ----- per-table reader ---------------------------------------------

/// One table's content, shape-determined by storage type.
///
/// Not `PartialEq`/`Eq`/`Clone`: `DiscCopies` carries an optional
/// typed `MnesiaError` (`dcl_recovery`), whose `Io` variant wraps a
/// non-clonable `std::io::Error`. Preserving the typed source chain
/// takes priority over derives that had no caller.
#[derive(Debug)]
pub enum TableView {
    /// `ram_copies` table: no on-disk content. Surfaced for
    /// uniformity so callers iterating every table get a
    /// consistent shape.
    RamCopies,
    /// `disc_copies` table: snapshot records from `<tab>.DCD`
    /// plus replay ops from `<tab>.DCL` (when the DCL is
    /// present). Records and ops are both surfaced raw for
    /// audit-trail callers; `TableView::current_state` folds the
    /// redo log over the snapshot for callers that want the current
    /// committed view. `table_type` (from the schema `#cstruct{}`)
    /// drives that fold: `set`/`ordered_set` replace a same-key
    /// record on write, `bag` accumulates distinct objects per key.
    /// It also selects the key-comparison operator, as OTP does
    /// (`stdlib/src/ets.erl:3761-3764`): `ordered_set` identifies
    /// keys with `==` (so `1` and `1.0` are one key), `set` and
    /// `bag` with `=:=` (so they are two).
    /// Mirroring OTP's `dcd2ets/2` (`mnesia_log.erl:942-994`), the
    /// DCD loads independently of the DCL: a DCL that fails to read
    /// or parse does not discard the DCD `records`; the DCL error is
    /// surfaced (typed) in `dcl_recovery` with `ops` left empty,
    /// rather than swallowed.
    DiscCopies {
        table_type: TableType,
        records: Vec<erly_etf::Term>,
        ops: Vec<DclOp>,
        dcl_recovery: Option<Box<MnesiaError>>,
    },
    /// `disc_only_copies` table: every object as a decoded
    /// `(key, term)` pair from the underlying DETS file.
    DiscOnlyCopies {
        objects: Vec<erly_dets::DetsObject>,
    },
    /// `external_copies` table. v0.1 cannot decode external
    /// backends; the variant carries the backend name and node
    /// list for reporting.
    External {
        backend: Atom,
        nodes: Vec<Atom>,
    },
}

impl TableView {
    /// The table's current committed records: the DCL redo log
    /// folded over the DCD snapshot (`disc_copies`), the stored
    /// objects directly (`disc_only_copies`), or empty
    /// (`ram_copies` / `external_copies`). The raw `records` /
    /// `ops` fields stay available for audit-trail callers. See
    /// the *Apply DCL over DCD* open question for semantics and
    /// the ordered-set ordering deferral.
    pub fn current_state(&self) -> Vec<erly_etf::Term>;
}

/// One op from a `<tab>.DCL` redo log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DclOp {
    /// `{{Tab, Key}, Value, write}`. Insert or replace.
    Write {
        tab: Atom,
        key: erly_etf::Term,
        value: erly_etf::Term,
    },
    /// `{{Tab, Key}, _, delete}`. Delete by key. Mnesia ignores
    /// the value field during replay; v0.1 captures it verbatim.
    Delete {
        tab: Atom,
        key: erly_etf::Term,
        value: erly_etf::Term,
    },
    /// `{{Tab, Key}, Value, delete_object}`. Delete a specific
    /// object (relevant for `bag` tables).
    DeleteObject {
        tab: Atom,
        key: erly_etf::Term,
        value: erly_etf::Term,
    },
    /// `{{Tab, Key}, {RecName, Incr}, update_counter}`. Atomic
    /// counter-increment op. Value is decomposed into typed
    /// `record_name: Atom` and `increment: i64`.
    UpdateCounter {
        tab: Atom,
        key: erly_etf::Term,
        record_name: Atom,
        increment: i64,
    },
    /// `{{Tab, '_'}, _, clear_table}`. Truncate.
    ClearTable { tab: Atom },
}

// ----- per-file parsers (sans-io) -----------------------------------

/// Parse a `schema.DAT` byte slice (a DETS v9 file with
/// `keypos = 2` and rows of shape `{schema, Atom, [{Key,
/// Val}]}`). Returns the typed schema. Total over input shape;
/// never panics.
pub fn parse_schema(bytes: &[u8]) -> Result<Schema, MnesiaError>;

/// Parse a `<tab>.DCD` byte slice (a disk_log halt-log internal
/// file with first term `#log_header{log_kind = dcd_log,
/// log_version = "1.0"}` and remaining terms full records).
/// Returns the records in on-disk order.
pub fn parse_dcd(bytes: &[u8])
    -> Result<Vec<erly_etf::Term>, MnesiaError>;

/// Parse a `<tab>.DCL` byte slice (a disk_log halt-log
/// internal file with first term `#log_header{log_kind =
/// dcl_log, log_version = "1.0"}` and remaining terms op
/// tuples). Returns the typed op stream in on-disk order.
pub fn parse_dcl(bytes: &[u8]) -> Result<Vec<DclOp>, MnesiaError>;

/// Parse a `<tab>.DAT` byte slice (a `disc_only_copies` table:
/// raw DETS v9). Equivalent to `erly_dets::parse(bytes)?
/// .objects().collect()` with the result cast through
/// `MnesiaError`.
pub fn parse_disc_only(bytes: &[u8])
    -> Result<Vec<erly_dets::DetsObject>, MnesiaError>;

// ----- error type ---------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum MnesiaError {
    /// Filesystem read failed. Wraps the underlying `io::Error`
    /// with the path that failed.
    #[error("filesystem read of {path:?} failed: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// `schema.DAT` was missing from the directory.
    #[error("mnesia directory at {root:?} has no schema.DAT")]
    SchemaMissing { root: PathBuf },
    /// `schema.DAT` parse failed at the DETS layer.
    #[error("schema.DAT parse: {source}")]
    Schema {
        #[source]
        source: erly_dets::DetsError,
    },
    /// A schema row was not of shape `{schema, Atom, [{Key, Val}]}`.
    #[error("schema row is malformed: {detail}")]
    SchemaRowShape { detail: String },
    /// A cstruct field had an unexpected type. Surfaces the key
    /// and the unexpected term shape so a caller can debug a
    /// truly novel mnesia encoding.
    #[error("cstruct field `{key}` has unexpected shape: {detail}")]
    CstructFieldShape {
        key: &'static str,
        detail: String,
    },
    /// A cstruct declared no storage location at all (every node
    /// list empty and no `external_copies`). Not a valid table.
    #[error("cstruct for `{name}` declares no storage location")]
    CstructNoStorage { name: Atom },
    /// `<tab>.DCD` parse failed at the disk_log layer.
    #[error("DCD parse for `{table}`: {source}")]
    Dcd {
        table: Atom,
        #[source]
        source: erly_disk_log::DiskLogError,
    },
    /// `<tab>.DCD` log-header was missing or had the wrong kind
    /// or version.
    #[error("DCD for `{table}` has bad log header (kind={kind:?}, version={version:?})")]
    DcdBadHeader {
        table: Atom,
        kind: Option<Atom>,
        version: Option<String>,
    },
    /// `<tab>.DCL` parse failed at the disk_log layer.
    #[error("DCL parse for `{table}`: {source}")]
    Dcl {
        table: Atom,
        #[source]
        source: erly_disk_log::DiskLogError,
    },
    /// `<tab>.DCL` log-header was missing or had the wrong kind
    /// or version.
    #[error("DCL for `{table}` has bad log header (kind={kind:?}, version={version:?})")]
    DclBadHeader {
        table: Atom,
        kind: Option<Atom>,
        version: Option<String>,
    },
    /// A DCL entry's term shape was not a recognised op tuple.
    #[error("DCL op for `{table}` has unrecognised shape: {detail}")]
    DclOpShape {
        table: Atom,
        detail: String,
    },
    /// `<tab>.DAT` parse failed at the DETS layer.
    #[error("disc-only DAT parse for `{table}`: {source}")]
    DiscOnly {
        table: Atom,
        #[source]
        source: erly_dets::DetsError,
    },
    /// Caller asked for a table that does not appear in the
    /// schema.
    #[error("unknown table: `{name}`")]
    UnknownTable { name: Atom },
}
```

### Re-exports

```text
pub use erly_dets::{DetsError, DetsObject};
pub use erly_disk_log::DiskLogError;
pub use erly_etf::Term;
pub use erly_symbols::Atom;
```

`parse_disc_only` hands back `DetsObject`s, `Cstruct::extras` carries
`(Atom, Term)` pairs, `MnesiaError::UnknownTable` names an `Atom`, and
`MnesiaError::{Schema, Dcd}` source the DETS and disk-log errors. All
are nameable from this crate's root.

### Format details (precise)

**`schema.DAT` shape.** A DETS v9 file with `keypos = 2`. Each
row is a 3-tuple `{schema, TableName, CreateList}` where
`CreateList` is a proplist of `{Key, Value}` pairs (the
record-to-list serialisation of mnesia's `#cstruct{}` record
produced by `mnesia_schema:cs2list/1`). Required keys per OTP's
defaults supply (`mnesia_schema:list2cs/2`):

```
{name,            atom()}
{type,            set | bag | ordered_set}
{ram_copies,      [atom()]}     % node names
{disc_copies,     [atom()]}     % node names
{disc_only_copies,[atom()]}     % node names
{external_copies, [{Backend :: atom(), [atom()]}, ...] | []}
{load_order,      integer()}
{access_mode,     read_write | read_only}
{majority,        boolean()}
{index,           [pos_integer() | atom() | {atom(), bag|ordered}]}
{snmp,            [] | [atom()]}
{local_content,   boolean()}
{record_name,     atom()}
{attributes,      [atom()]}
{user_properties, [{atom(), term()}]}
{frag_properties, [{atom(), term()}]}
{storage_properties,[{atom(), term()}]}
{cookie,          term()}
{version,         {{integer(), integer()}, [atom()]}}
```

`keypos` is implicit in mnesia (always 2: record name in slot 1,
key in slot 2). v0.1 surfaces it on `Cstruct` for parity with
DETS-style callers.

Storage is exposed two ways. Mnesia concatenates all storage node
lists without enforcing mutual exclusivity
(`mnesia_schema.erl:1256-1262`: `Ram ++ Disc ++ DiscOnly ++ Ext`),
so a table can legitimately have nodes in more than one class, and
storage is fundamentally a *per-node* property:
`mnesia_lib:cs_to_storage_type(Node, Cs)` (`mnesia_lib.erl:344-348`
via `search_key/2` at `:377-380`) answers it per node.

- `Cstruct::storage_for_node(node)` is the faithful accessor: it
  reads the full `StorageLayout` (every per-class node list,
  retained verbatim) and returns the node's class -- `disc_copies`
  -> `ram_copies` -> `disc_only_copies` -> external backends (each
  checked in turn), first membership match wins, `None` for a node
  that holds no replica. This is correct for heterogeneous clusters
  (`ram_copies=[a@h]`, `disc_copies=[b@h]` classifies `b@h` as disc
  and `a@h` as ram) and reaches every declared external backend.
- `Cstruct::storage` is a lossy table-level convenience: the
  highest-priority non-empty list (same order), discarding the rest
  and any external backend past the first. Sufficient for
  single-node and homogeneous-cluster schemas, and the basis for
  picking the on-disk reader; it cannot represent per-node
  divergence. Prefer `storage_for_node` for cluster topology.

An empty table-with-no-storage is rejected.

Forward-compat keys not in the recognised set above are preserved
in `Cstruct.extras` verbatim.

**Cstruct tuple-size compatibility.** `mnesia_schema:cs2list/1`
has clauses for tuple-size 19 (vsn-4.6, pre-OTP 17 era) and 20
(current, with `external_copies`). v0.1 takes the proplist form
that mnesia writes to `schema.DAT` -- not the raw tuple -- so the
tuple-size discriminator is never encountered at the
schema-reading boundary. Cross-OTP fixtures cover both eras.

**`<tab>.DCD` shape.** A `disk_log` halt-log internal-format
file (parsed by `erly-disk-log`). The first entry is a
`#log_header{log_kind = dcd_log, log_version = "1.0"}` -- a
6-element tuple `{log_header, LogVersion, LogKind, MnesiaVersion,
Node, Now}` per the `#log_header{}` record defined in
`mnesia.hrl:114-118` and constructed by `mnesia_log.erl:202-207`.
Remaining entries are full records, one term per entry, in
arbitrary order (insertion-order during the ets-to-dcd dump).

**`<tab>.DCL` shape.** Same disk_log halt-log format. First
entry is `#log_header{log_kind = dcl_log, log_version = "1.0"}`.
Remaining entries are op tuples per `mnesia_log.erl:1002-1033`:

```
{{Tab, Key},      Value,            write}
{{Tab, Key},      _,                delete}
{{Tab, Key},      Value,            delete_object}
{{Tab, Key},      {RecName, Incr},  update_counter}
{{Tab, '_'},      _,                clear_table}
```

For `delete`, mnesia ignores the value field during replay
(matched as `_Val` in `mnesia_log.erl:1005-1006`); v0.1
captures it verbatim for forensic analysis.

For `update_counter`, the value is a `{RecName, Incr}` 2-tuple
per `mnesia_log.erl:1011-1014`. v0.1 decomposes it into typed
`record_name: Atom` and `increment: i64` fields; bigints are
rejected with `DclOpShape`.

The `Tab` field is the atom name of the owning table. v0.1
captures it verbatim and does not cross-check it against the
file's table-name component (the caller is trusted). A future
fidelity improvement could validate Tab against the filename;
deferred because forensic tools may read files whose name has
been changed.

**`<tab>.DAT` shape (disc_only_copies).** Raw DETS v9. Mnesia
opens it with `keypos = 2` matching the cstruct's implicit
record-key convention. v0.1 surfaces `DetsObject` values
verbatim from `erly-dets`; the caller applies their own
record-name validation.

**Directory walk.** `MnesiaDirectory::open` enumerates the root
directory once, classifying entries by suffix:

- `schema.DAT` -> required; absence is `SchemaMissing`.
- `schema.DAT.tmp` -> sets `schema_tmp_present`.
- `<name>.DCD`, `<name>.DCL`, `<name>.DAT` -> per-table files
  matched against schema entries by `<name>`.
- `LATEST.LOG`, `PREVIOUS.LOG` -> set the corresponding flags.
- `FALLBACK.BUP` -> set `fallback_bup_present`.
- `*.TMP`, `*.BUPTMP`, `*.RET`, `*.DMP` -> append to
  `staging_files`.
- `DECISION.LOG`, `PDECISION.LOG` -> set
  `legacy_decision_log_present`.
- Unknown files -> ignored (mnesia backends can add their own
  suffixes via `mnesia_schema:ext_real_suffixes/1`; ignoring
  unknowns matches mnesia's tolerance).

`MnesiaDirectory::read_table` opens the relevant file(s) on
demand using `std::fs::read`. For `disc_copies` tables, both DCD
and DCL files are read in one call; the DCL is optional and a
missing file is interpreted as "no pending replay ops".

## Out of scope

### Out of domain

- **Writing.** v0.1 is read-only. Writing into a mnesia
  directory means coordinating DETS allocator state, disk_log
  framing, schema-version arithmetic, and (transitively)
  cluster-wide commit protocols. None has a caller in this
  toolbox.
- **Distributed-transaction reconciliation.** Mnesia's
  cross-node commit protocol uses `DECISION_TAB.LOG` and
  in-flight commit records in `LATEST.LOG`. Replaying these
  faithfully requires consensus with peer nodes the offline
  reader cannot reach.
- **Live cluster-state replay.** Same blocker as
  reconciliation: an offline reader cannot ask peer nodes
  about their views.
- **Salsa, async.** ADRs 0002 / 0003. Filesystem orchestration
  belongs at this layer; runtime-async adapters
  (`erly-mnesia-tokio`) ship when a caller asks.
- **Logging.** Composition crates return data; they do not log.

### Deferred (with engineering reason)

- **Replay `LATEST.LOG` / `PREVIOUS.LOG` `#commit{}` records.**
  The transaction log carries committed-but-not-yet-dumped
  records. v0.1 surfaces `latest_log_present` /
  `previous_log_present` flags on `DirectoryState` and reads
  the steady-state DCD+DCL view; a caller seeing the flags
  knows the view is potentially stale by the contents of the
  trans log. *Engineering reason:* the `#commit{}` grammar
  (the per-storage-type triple of `ram_copies` / `disc_copies`
  / `disc_only_copies` work-lists, plus snmp / ext / ram / disc
  side effects) is wide and not publicly stable across OTP
  releases; faithfully replaying it without the
  `mnesia_decision` ETS state to filter aborted transactions
  is unsound. Lands when a forensic caller surfaces a
  workload where the staleness gap matters and either (a)
  presents the decision-tab to the reader or (b) accepts
  best-effort replay with explicit "may include aborted
  transactions" warnings.
- **Read `FALLBACK.BUP` and `mnesia:backup/1` output.** Same
  disk_log layer as DCD/DCL but a distinct term grammar
  (`{schema, Tab, CreateList}` / `{schema, Tab}` / `{Tab, Key}`
  / record tuples per `mnesia_bup.erl:209-225`). v0.1 surfaces
  `fallback_bup_present` so a caller can warn-or-refuse
  rather than silently presenting a `schema.DAT` view that a
  running node would override. *Engineering reason:* the
  backup grammar is a separate parsing surface from the
  DCD/DCL/DAT grammar this crate's per-file parsers handle.
  The caller profile is the same (any directory inspector
  reading a mnesia directory where FALLBACK.BUP exists must
  read it, because a running mnesia restores from FALLBACK.BUP
  instead of schema.DAT -- presenting the schema.DAT view
  while ignoring FALLBACK.BUP gives wrong data). The gap is
  real; the blocker is the additional grammar plus its own
  oracle pins against `mnesia_bup`'s term shapes. A
  `parse_backup(bytes) -> Vec<BackupItem>` entry point closes
  the gap when the grammar work is done.
- **Read secondary indexes (`<tab>_<Pos>.DAT`,
  `<tab>_-<Attr>-.DAT`).** mnesia maintains DETS index files
  for `disc_only_copies` tables with declared indexes
  (`mnesia_index.erl:254-258`). v0.1 surfaces the index
  declaration on `Cstruct.index` but does not parse the index
  files. *Engineering reason:* the index files are internal
  optimization structures that duplicate the primary table's
  records under an alternate key. The primary `.DAT` reader
  already serves the data-access workload ("show me the
  table's data") completely; the index files add no new data,
  only an alternate access path. The distinct workload that
  needs the index files directly is forensic index-consistency
  verification (are the indexes consistent with the primary
  data?), which is in-domain but narrow and would need its
  own oracle pins against OTP's `mnesia_index` module. The
  index declarations on `Cstruct.index` are surfaced so a
  caller knows the indexes exist.
- **`external_copies` backend support.** v0.1 surfaces
  `Storage::External { backend, nodes }` in the cstruct and
  `TableView::External { backend, nodes }` for the table
  view; reading content fails because the backend module is
  needed to interpret the on-disk shape. *Engineering reason:*
  the backend is plug-in code (Erlang modules implementing
  `mnesia_backend_type` callbacks); supporting one means
  picking a specific backend to commit fixtures against and
  generating oracle pins from its on-disk format. Without a
  committed backend module, there is no oracle to test a
  reader against. Candidates: `mnesia_rocksdb`,
  `mnesia_eleveldb`.
- **Parse the schema row's `frag_properties` and
  `user_properties` deeply.** v0.1 surfaces these (with `snmp`
  and `storage_properties`) as typed fields holding the raw
  `Term` -- they are no longer in `extras`, but they are not
  structurally decomposed. *Engineering reason:* both fields
  are open shape -- mnesia does not constrain their contents
  (`user_properties` is `[Record]`, arbitrary tuples; `snmp`
  is a ustruct, not a general proplist). The raw `Term` is
  the honest surface for an unconstrained proplist; a typed
  decomposition would impose structure mnesia itself does not
  guarantee. Callers that need deep structure parse the raw
  `Term` themselves.
- **Differential-oracle coverage for a populated `snmp`
  ustruct and external-backend per-node classification.** The
  `cstruct-fields` fixture directory now differentially covers
  seven of the eight audit-added typed fields against OTP 29 via
  the `kind = "cstruct"` oracle entries: `access_mode`
  (`read_only` on `ro`), `load_order` + `majority` (on `props`),
  `local_content` (on `localc`), `user_properties` +
  `storage_properties` (on `userprops`), and `frag_properties`
  (the full expanded hash-state cstruct on `fragged` plus the
  `fragged_frag2..4` subtables). `Cstruct::storage_for_node` is
  differentially covered via the `kind = "node"` entries against
  `mnesia_lib:storage_type_at_node/2`, including the genuine
  heterogeneous `hetero` table (OTP-written `disc_copies` on the
  local node, `ram_copies` on a foreign node name, classified
  per-node). What remains uncovered: (a) a *populated* `snmp`
  ustruct -- the fixtures pin only its default `[]` shape, since
  declaring a real SNMP index requires the `snmp` application
  configured at table-creation time; and (b)
  `Storage::External` / external-alias per-node classification,
  which is gated on the same blocker as the `external_copies`
  deferred entry above (a committed backend plugin module to
  generate fixtures against). *Engineering reason:* both gaps
  carry a real toolchain blocker (snmp app wiring; an external
  backend module to commit fixtures against), not an
  authoring-effort gap. The non-blocked fields are now
  OTP-differential, not merely unit-tested. Close (a) when a
  caller needs SNMP-backed table introspection; close (b)
  alongside the `external_copies` backend support entry.
- **Mid-stream `log_header` skip in DCD/DCL readers.** OTP's
  `disk_log` can write a `log_header` term mid-stream when a
  wrap-log rolls over to a new segment. `erly-disk-log` surfaces
  this as a `DiskLogEntry::Header` variant so callers can skip
  it. *Engineering reason:* DCD and DCL are halt-type disk_logs
  (not wrap-type); they never roll over, so a mid-stream
  `log_header` is unreachable under normal operation. The
  `erly-disk-log` variant is already available if it ever
  surfaces. Lands when a real corrupted-halt-log corpus
  demonstrates the need.
- **Criterion benchmarks.** Per the deferred-benchmark
  pattern. *Engineering reason:* mnesia reads are a cold path
  (forensic snapshot once per case, migration once per
  upgrade).

## Definition of done for v0.1

- `open`, `MnesiaDirectory`, `Schema`, `Cstruct`, `TableType`,
  `Storage`, `IndexSpec`, `DirectoryState`, `TableView`,
  `DclOp`, `MnesiaError`, plus `parse_schema`, `parse_dcd`,
  `parse_dcl`, `parse_disc_only` implemented as documented.
- `MnesiaDirectory::open` rejects directories without
  `schema.DAT`; surfaces presence of LATEST.LOG, PREVIOUS.LOG,
  FALLBACK.BUP, schema.DAT.tmp, staging files, legacy decision
  logs.
- `Cstruct` extraction handles every required key from the
  schema-row proplist, surfaces `Storage` per the priority
  order documented, preserves unknown keys in `extras`.
- `TableView::DiscCopies` reads DCD records and DCL ops with
  log-header validation; `TableView::DiscOnlyCopies` reads
  DETS objects; `TableView::RamCopies` and
  `TableView::External` are constructed from cstruct alone.
- `TableView::current_state(&self) -> Vec<erly_etf::Term>`
  folds the DCL redo log over the DCD snapshot to yield a
  table's committed records, mirroring OTP's
  `mnesia_log:dcd2ets/2` + `load_dcl/2` and applying
  `write` / `delete` / `delete_object` / `update_counter` /
  `clear_table` per the table's `set` / `bag` / `ordered_set`
  semantics. Key identity follows the operator OTP selects by
  table type (`stdlib/src/ets.erl:3761-3764`): `ordered_set`
  keys compare with `==` via `erly_etf::compare_terms`, so a
  write of `1.0` replaces the record held under `1` and a delete
  of `1` removes a record held under `1.0`; `set` / `bag` keys
  match with `=:=` and keep the two distinct. Whole objects
  (`delete_object`, and the `bag` write dedup) compare with
  `=:=` in every table type. `disc_only_copies` returns its stored objects
  directly; `ram_copies` / `external_copies` return empty. The
  raw `records` / `ops` stay available for audit-trail callers.
  `ordered_set` records are returned sorted by key in Erlang
  standard term order via the canonical `erly_etf::compare_terms`
  comparator; `set` / `bag` keep deterministic first-seen order
  (mnesia leaves their intra-table order unspecified).
  Differentially covered against OTP via
  `oracle_matches_every_fixture`.
- Real-fixture corpus: at minimum six committed mnesia
  directories under `crates/erly-mnesia/tests/fixtures/`:
  - **schema-only/**: a directory with `schema.DAT` only,
    declaring two tables (one `ram_copies`, one
    `disc_copies`), no actual data files for either (covers
    the "no DCD" disc_copies edge case).
  - **disc-copies-typical/**: a `disc_copies` table with ~10
    writes and ~1 delete in the DCL, on top of a DCD with
    ~50 records.
  - **disc-only-typical/**: a `disc_only_copies` table with
    ~30 entries.
  - **bag-typical/**: a `disc_copies` bag-typed table with
    multiple values per key in both the DCD and the DCL.
  - **cstruct-fields/**: tables exercising the audit-added
    typed `#cstruct{}` fields -- `ro` (`access_mode =
    read_only`), `props` (`load_order` + `majority`), `localc`
    (`local_content`; OTP rejects combining it with
    `majority`), `userprops` (`user_properties` +
    `storage_properties`), `fragged` (`frag_properties`, with
    its `fragged_frag2..4` subtables), and `hetero` (a
    heterogeneous `disc_copies` local / `ram_copies` foreign
    cstruct for per-node `storage_for_node` classification).
  - **ordered-set-numeric-keys/**: the table-type key-equality
    split. `oskeys` (`ordered_set`), `setkeys` (`set`), and
    `bagkeys` (`bag`) take the *same* DCL op sequence over the
    same DCD snapshot -- a write of `1.0` where `1` is stored, a
    delete of `2.0` where `2` is stored, and a `delete_object`
    of `{_,3,three}` where `{_,3.0,three}` is stored -- so the
    oracle records the divergence directly: the `ordered_set`
    keeps two records, the `set` and `bag` keep four, and the
    `delete_object` matches in none of them. `oscount`
    (`ordered_set`) pins `update_counter` reaching a row keyed
    `1` through the float `1.0`, leaving the stored key alone.
- Differential oracle (ADR 0008) at
  `crates/erly-mnesia/tests/fixtures/mnesia_oracle.toml`.
  Generated by `cargo xtask gen-mnesia-oracle` driving
  `crates/xtask/oracles/mnesia/probe.erl`. Probe starts mnesia
  against each fixture directory and emits per-entry-tagged TOML:
  - `kind = "table"` pins (table name, type, storage, sorted
    hex of `term_to_binary` per record / op; oracle sorts
    before pinning for digest stability).
  - `kind = "cstruct"` pins the audit-added typed fields
    (`access_mode`, `load_order`, `majority`, `local_content`,
    and `term_to_binary` hex of `snmp` / `user_properties` /
    `frag_properties` / `storage_properties`).
  - `kind = "node"` pins OTP's
    `mnesia_lib:storage_type_at_node/2` class per node, the
    differential oracle for `Cstruct::storage_for_node`.
  Test asserts: our walker output matches each.
- Per-error-variant unit tests covering each `MnesiaError`
  variant (missing schema, malformed schema row, bad cstruct
  field, bad DCD header, bad DCL header, unknown DCL op shape,
  unknown table).
- Property test (proptest): `parse_schema`, `parse_dcd`,
  `parse_dcl`, `parse_disc_only` never panic on arbitrary
  bytes.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
- All five gates green (build, test, clippy, fmt,
  check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-supplied filesystem paths and bytes from the
user's own toolchain (mnesia data directories produced by an OTP
node the user controls). Same-access caveat applies. The directory
walker performs `std::fs::read_dir` and `std::fs::read`; both
return `io::Error` on failure and the crate maps to
`MnesiaError::Io` without panicking. Per-file parsers inherit the
trust model of `erly-dets` and `erly-disk-log` -- bounds-checked,
total over input shape, never panic.

## Performance budget

- Workload: forensic snapshot inspection, mnesia migration
  validation, point-in-time cluster state extraction. Typical
  directory sizes range from a few MB (a config-only mnesia
  install) to tens of GB (a busy production node). v0.1 is
  read-once-per-table; callers iterate as needed.
- Budget:
  - `MnesiaDirectory::open`: O(directory entries) for the
    walk, plus O(schema-table-count) for cstruct extraction.
    Schema parse cost is dominated by `erly-dets`'s
    iteration cost over the schema table.
  - `MnesiaDirectory::read_table`: O(file size) for the table
    being read; no whole-directory scan. DCL parsing moves keys,
    values, and operation atoms from each decoded entry into the
    typed operation without cloning their term trees. Schema and
    disc-only readers reserve output storage from the DETS object
    count, capped by the input length for malformed headers.
    Schema decoding also moves raw create-list property terms
    into each `Cstruct` without intermediate deep clones.
  - `TableView::current_state` builds one key-to-live-slots index
    over the DCD snapshot and maintains it while replaying the DCL.
    Set / ordered-set writes and counter updates use a keyed
    lookup instead of scanning every record. `set` / `bag` index
    on the structural hash their `=:=` key equality already is;
    `ordered_set` needs `==`, which no hash can express, so it
    indexes an ordered map under `erly_etf::compare_terms` --
    still logarithmic, at one probe-key clone per operation
    (a borrowed lookup would need `unsafe`). Bag writes and
    `delete_object` inspect only the objects sharing the target
    object's key; key deletes necessarily visit every object at
    that key. Each live distinct indexed key has one owned map key,
    while lookup, record-key extraction, and the ordered-set
    comparator borrow the existing term. Replay is near-linear in
    snapshot records plus log operations, apart from per-key
    multiplicity and the final ordered-set sort. Counter values
    outside the `i32` range reserve the fixed `i64` byte width
    once for their base-256 magnitude.
  - Memory: `MnesiaDirectory` holds the schema and state
    report only; per-table reads return an owned `TableView`.
    Current-state replay uses one tombstoned slot per snapshot /
    appended record plus one ordered slot set per distinct key,
    then compacts once into the returned vector.
- "Don't be embarrassing" target: opening a mnesia directory
  with 50 tables and a 100MB DCD completes in well under
  60 seconds on a modern host. Cold path; benchmarks deferred.

## Test strategy

- **Unit tests.** Per-error-variant tests using hand-corrupted
  schema rows, malformed log headers, and bad DCL op tuples. A
  512-case replay property compares the indexed fold with the
  former simple ordered fold across set / ordered_set / bag,
  duplicate and non-record snapshot terms, every DCL operation,
  typed ops whose explicit key disagrees with the value's
  embedded key, and keys drawn half as integers and half as
  floats of the same value so the `ordered_set` key-equality
  collapse is reachable. The two folds share the key-equality
  predicate, so the property pins the *index* against the scan,
  not the equality rule -- the `ordered-set-numeric-keys`
  fixture is the oracle for that.
- **Real fixtures.** Six committed mnesia directories (see
  DoD) generated by `oracles/mnesia/probe.erl` against the
  pinned OTP toolchain. Two-step pattern per
  `stewardship/test-discipline.md`:
  `cargo xtask gen-mnesia-fixtures` writes the directory
  contents; `cargo xtask gen-mnesia-oracle` drives the probe
  over those directories and writes the oracle TOML.
- **Differential oracle.** Per ADR 0008 / 0010. Probe drives
  `mnesia:start/0` + `mnesia:dirty_match_object/2` against
  each fixture directory; oracle pins per-table sorted-hex
  digests of records and ops (`kind = "table"`), the typed
  `#cstruct{}` fields (`kind = "cstruct"`), and OTP's per-node
  storage class via `mnesia_lib:storage_type_at_node/2`
  (`kind = "node"`, the oracle for `Cstruct::storage_for_node`).
- **Inline unit tests** (`src/cstruct.rs`, 22 tests):
  `dominant_storage` pairwise-precedence rules (disc_copies
  beats ram_copies / disc_only_copies / external; heterogeneous
  sets resolve to highest-precedence member); `storage_for_node`
  single-type and heterogeneous multi-node layouts; unknown-node
  `None` returns; end-to-end `Cstruct::dominant_storage`
  integration from a constructed value.
- **Property tests.** `proptest`: arbitrary bytes never panic
  for any of the four per-file parsers.

## Runtime stance

Layer 3 composition crate. Per-file parsers are sans-io
(byte slice in, typed value out). Directory walker uses
`std::fs` synchronously. No tokio, no async-std, no salsa
(ADR 0003). Std-only at the public surface plus `erly-dets`,
`erly-disk-log`, `erly-etf`, `erly-symbols`, `thiserror`.
`#![forbid(unsafe_code)]`.

## Open questions

1. **Apply DCL over DCD as a built-in.** *Resolved.*
   `TableView::current_state` folds the DCL redo log over the
   DCD snapshot per mnesia's `set` / `bag` / `ordered_set`
   semantics (the OTP-faithful `mnesia:dirty_match_object`
   shape), and is differentially covered against OTP 29. The
   raw `records` / `ops` fields stay for audit-trail callers.
   `ordered_set` output is sorted by key in Erlang term order
   via the canonical `erly_etf::compare_terms`; `set` / `bag`
   keep first-seen order.
2. **Streaming per-table reads.** v0.1 returns
   `Vec<erly_etf::Term>` and `Vec<DclOp>` for `DiscCopies` --
   eagerly materialised. A streaming variant (`Iterator` over
   `Result<Term, MnesiaError>`) is in domain and avoids loading
   a multi-GB DCD into a single Vec. v0.1 ships eager because
   the disk_log inputs already require the whole-file byte
   buffer (mmap is the caller's responsibility) and the
   per-record overhead beyond that is bounded. Streaming
   lands when a caller demonstrates a workload where the
   eager Vec is the bottleneck, not the file read.
3. **Schema-row tolerance.** v0.1 fails parse on any
   recognised cstruct key that has an unexpected term shape
   (e.g. `attributes` not a list of atoms). The strict default
   matches mnesia's `mnesia_schema:verify_cstruct/1`. A
   permissive variant that surfaces `Cstruct` with `extras`
   instead of erroring lands when a forensic caller surfaces
   a corpus of corrupt-but-readable schemas.
4. **`std::fs` vs `Path` vs bytes.** v0.1 takes a path on the
   directory entry point and uses `std::fs::read`. Two
   reversible follow-ons: (a) a `MnesiaDirectory::from_files(map:
   HashMap<String, Vec<u8>>)` constructor for in-memory testing
   harnesses; (b) a `erly-mnesia-async` adapter for tokio. Both
   land when a caller asks.

## Notes on design choices

Five load-bearing decisions:

- **Layer 3, std::fs allowed.** ADR 0002's sans-io ban is on
  foundation and protocol crates; layer 3 composition crates
  reach for `std::fs` when filesystem orchestration is the
  point. Forcing tools to pre-load every file in a mnesia
  directory before calling erly-mnesia would push a real
  cost onto every caller for no architectural benefit.
- **Records and ops surfaced separately.** A `disc_copies`
  table is a snapshot plus a redo log; callers diverge on
  which they want. Eager folding picks the snapshot caller
  by default and silently penalises audit-trail callers;
  separate fields serve both.
- **`extras` for forward-compat cstruct keys.** Mnesia's
  cstruct has grown over time (the `external_copies` field
  was added circa OTP 17). v0.1 preserves unknown keys
  verbatim so a future OTP that adds, say, an
  `encryption_key` field does not silently lose it across the
  reader-toolchain boundary.
- **`schema_tmp_present` and `staging_files` as state, not
  errors.** A mid-rename crash leaves recoverable evidence; a
  reader that errors out unhelpfully forces every caller to
  catch-and-classify. Surfacing the state lets the caller
  decide (warn, refuse, or proceed) per their use case.
- **`TableView::External` carries metadata, not content.**
  v0.1 cannot read external backends, but it can name them.
  A caller reporting "this table is in mnesia_rocksdb on
  nodes [...]" has more value than an opaque error.
