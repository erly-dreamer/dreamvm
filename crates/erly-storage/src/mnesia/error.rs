use std::path::PathBuf;

use erly_symbols::Atom;

/// Errors surfaced by [`crate::mnesia`].
#[derive(Debug, thiserror::Error)]
pub enum MnesiaError {
    /// A filesystem read, directory enumeration, or directory-entry
    /// access failed.
    #[error("filesystem access to {path:?} failed: {source}")]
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
        source: crate::dets::DetsError,
    },

    /// `schema.DAT` is not a `set` table keyed on element 2, the layout
    /// Mnesia opens its schema with.
    #[error(
        "schema.DAT is a {table_type:?} table with keypos {keypos}; expected set with keypos 2"
    )]
    SchemaTableShape {
        table_type: crate::dets::TableType,
        keypos: u32,
    },

    /// A schema row was not of shape `{schema, Atom, [{Key, Val}]}`.
    #[error("schema row is malformed: {detail}")]
    SchemaRowShape { detail: String },

    /// A cstruct field had an unexpected type.
    #[error("cstruct field `{key}` has unexpected shape: {detail}")]
    CstructFieldShape { key: &'static str, detail: String },

    /// A cstruct declared no storage location at all (every node
    /// list empty and no `external_copies`). Not a valid table.
    #[error("cstruct for `{name}` declares no storage location")]
    CstructNoStorage { name: Atom },

    /// `<tab>.DCD` parse failed at the disk_log layer.
    #[error("DCD parse for `{table}`: {source}")]
    Dcd {
        table: Atom,
        #[source]
        source: crate::disk_log::DiskLogError,
    },

    /// `<tab>.DCD` log header was missing or had the wrong kind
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
        source: crate::disk_log::DiskLogError,
    },

    /// `<tab>.DCL` log header was missing or had the wrong kind
    /// or version.
    #[error("DCL for `{table}` has bad log header (kind={kind:?}, version={version:?})")]
    DclBadHeader {
        table: Atom,
        kind: Option<Atom>,
        version: Option<String>,
    },

    /// A DCL entry's term shape was not a recognised op tuple.
    #[error("DCL op for `{table}` has unrecognised shape: {detail}")]
    DclOpShape { table: Atom, detail: String },

    /// `<tab>.DAT` parse failed at the DETS layer.
    #[error("disc-only DAT parse for `{table}`: {source}")]
    DiscOnly {
        table: Atom,
        #[source]
        source: crate::dets::DetsError,
    },

    /// Caller asked for a table that does not appear in the
    /// schema.
    #[error("unknown table: `{name}`")]
    UnknownTable { name: Atom },
}
