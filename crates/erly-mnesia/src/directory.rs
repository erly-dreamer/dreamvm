//! Directory walker. Reads a mnesia data directory from disk via
//! [`std::fs`], parses the schema, classifies tables, and surfaces
//! a per-table reader.

use std::fs;
use std::path::{Path, PathBuf};

use erly_dets::DetsObject;
use erly_etf::Term;
use erly_symbols::Atom;

use crate::cstruct::{Cstruct, Schema, Storage};
use crate::dcd::parse_dcd_for;
use crate::dcl::{DclOp, parse_dcl_for};
use crate::disc_only::parse_disc_only_for;
use crate::error::MnesiaError;
use crate::schema::parse_schema;

/// A parsed mnesia data directory.
#[derive(Debug, Clone)]
pub struct MnesiaDirectory {
    root: PathBuf,
    schema: Schema,
    state: DirectoryState,
}

impl MnesiaDirectory {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    pub fn state(&self) -> &DirectoryState {
        &self.state
    }

    /// Read the contents of one table by name. Reads the
    /// underlying file(s) on demand.
    ///
    /// # Errors
    ///
    /// Returns [`MnesiaError::UnknownTable`] when `name` is not in
    /// the schema. For `disc_copies` and `disc_only_copies` tables,
    /// propagates the file-read and parse errors of the relevant
    /// per-file parser (see [`parse_dcd`], [`parse_dcl`],
    /// [`parse_disc_only`]).
    ///
    /// [`parse_dcd`]: crate::parse_dcd
    /// [`parse_dcl`]: crate::parse_dcl
    /// [`parse_disc_only`]: crate::parse_disc_only
    pub fn read_table(&self, name: &Atom) -> Result<TableView, MnesiaError> {
        let cstruct = self
            .schema
            .get(name)
            .ok_or_else(|| MnesiaError::UnknownTable { name: name.clone() })?;
        match &cstruct.storage {
            Storage::RamCopies { .. } => Ok(TableView::RamCopies),
            Storage::DiscCopies { .. } => self.read_disc_copies(cstruct),
            Storage::DiscOnlyCopies { .. } => self.read_disc_only(cstruct),
            Storage::External { backend, nodes } => Ok(TableView::External {
                backend: backend.clone(),
                nodes: nodes.clone(),
            }),
        }
    }

    fn read_disc_copies(&self, cstruct: &Cstruct) -> Result<TableView, MnesiaError> {
        let dcd_path = self.root.join(format!("{}.DCD", cstruct.name));
        let records = if dcd_path.exists() {
            let bytes = read_file(&dcd_path)?;
            parse_dcd_for(&bytes, &cstruct.name)?
        } else {
            Vec::new()
        };

        // OTP's dcd2ets/2 (mnesia_log.erl:942-994) loads the DCD into
        // the table first (insert_dcdchunk, :975-976) and only then
        // reads the DCL via load_dcl/2; a DCL that is missing or
        // unreadable contributes zero ops (:992-993) without discarding
        // the already-loaded DCD. Mirror that best-effort behaviour: a
        // DCL read/parse failure surfaces as a typed value in
        // `dcl_recovery` rather than discarding the DCD `records`.
        let dcl_path = self.root.join(format!("{}.DCL", cstruct.name));
        let (ops, dcl_recovery) = if dcl_path.exists() {
            match read_file(&dcl_path).and_then(|bytes| parse_dcl_for(&bytes, &cstruct.name)) {
                Ok(ops) => (ops, None),
                Err(err) => (Vec::new(), Some(Box::new(err))),
            }
        } else {
            (Vec::new(), None)
        };

        Ok(TableView::DiscCopies {
            records,
            ops,
            dcl_recovery,
        })
    }

    fn read_disc_only(&self, cstruct: &Cstruct) -> Result<TableView, MnesiaError> {
        let dat_path = self.root.join(format!("{}.DAT", cstruct.name));
        let objects = if dat_path.exists() {
            let bytes = read_file(&dat_path)?;
            parse_disc_only_for(&bytes, &cstruct.name)?
        } else {
            Vec::new()
        };
        Ok(TableView::DiscOnlyCopies { objects })
    }
}

/// Filesystem-state report.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DirectoryState {
    pub latest_log_present: bool,
    pub previous_log_present: bool,
    pub fallback_bup_present: bool,
    pub schema_tmp_present: bool,
    pub staging_files: Vec<PathBuf>,
    pub legacy_decision_log_present: bool,
    /// Table-specific `.LOG` files (i.e. `<tab>.LOG` produced by
    /// `mnesia_lib:tab2log/1`). Does not include `LATEST.LOG` or
    /// `PREVIOUS.LOG`, which are surfaced in their own flags.
    /// OTP lists `.LOG` as a standard real suffix alongside `.DAT`,
    /// `.BUP`, `.DCL`, `.DCD` in `mnesia_schema:real_suffixes/1`
    /// (mnesia_schema.erl:3097).
    pub table_logs: Vec<PathBuf>,
}

/// One table's content, shape-determined by storage type.
///
/// Not `PartialEq`/`Eq`/`Clone`: [`TableView::DiscCopies`] carries an
/// optional typed [`MnesiaError`] (`dcl_recovery`), whose `Io` variant
/// wraps a non-clonable `std::io::Error`. Preserving the typed source
/// chain (per the resilience discipline) takes priority over the
/// derives, which had no consumer.
#[derive(Debug)]
pub enum TableView {
    RamCopies,
    DiscCopies {
        records: Vec<Term>,
        ops: Vec<DclOp>,
        /// Best-effort DCL recovery, mirroring OTP's `dcd2ets/2`
        /// (`mnesia_log.erl:942-994`): the DCD snapshot loads
        /// independently of the DCL redo log, so a DCL that fails to
        /// read does not discard the DCD `records`. When the DCL read
        /// or parse failed, the DCD records are still returned and the
        /// DCL error is surfaced here rather than swallowed; `ops` is
        /// then empty. `None` means the DCL read cleanly (or was
        /// absent, which OTP treats as zero ops at
        /// `mnesia_log.erl:992-993`).
        dcl_recovery: Option<Box<MnesiaError>>,
    },
    DiscOnlyCopies {
        objects: Vec<DetsObject>,
    },
    External {
        backend: Atom,
        nodes: Vec<Atom>,
    },
}

/// Open a mnesia data directory and parse its schema.
///
/// # Errors
///
/// Returns [`MnesiaError::SchemaMissing`] when the directory has no
/// `schema.DAT`, [`MnesiaError::Io`] for filesystem failures while
/// reading the schema or listing the directory, and
/// [`MnesiaError::Schema`] / [`MnesiaError::SchemaRowShape`] (and
/// related cstruct errors) when the schema bytes fail to parse.
pub fn open(path: impl AsRef<Path>) -> Result<MnesiaDirectory, MnesiaError> {
    let root = path.as_ref().to_path_buf();
    let schema_path = root.join("schema.DAT");
    if !schema_path.exists() {
        return Err(MnesiaError::SchemaMissing { root });
    }

    let schema_bytes = read_file(&schema_path)?;
    let schema = parse_schema(&schema_bytes)?;
    let state = scan_state(&root)?;

    Ok(MnesiaDirectory {
        root,
        schema,
        state,
    })
}

fn scan_state(root: &Path) -> Result<DirectoryState, MnesiaError> {
    let entries = fs::read_dir(root).map_err(|source| MnesiaError::Io {
        path: root.to_path_buf(),
        source,
    })?;

    let mut state = DirectoryState::default();
    for entry in entries {
        let entry = entry.map_err(|source| MnesiaError::Io {
            path: root.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        match name {
            "LATEST.LOG" => state.latest_log_present = true,
            "PREVIOUS.LOG" => state.previous_log_present = true,
            "FALLBACK.BUP" => state.fallback_bup_present = true,
            "schema.DAT.tmp" => state.schema_tmp_present = true,
            "DECISION.LOG" | "PDECISION.LOG" => {
                state.legacy_decision_log_present = true;
            }
            _ => {
                if has_staging_suffix(name) {
                    state.staging_files.push(path);
                } else if name.ends_with(".LOG") {
                    // Catch-all for table-level .LOG files (e.g.
                    // `<tab>.LOG` from mnesia_lib:tab2log/1). OTP
                    // lists .LOG as a standard real suffix in
                    // mnesia_schema:real_suffixes/1 (mnesia_schema.erl:3097).
                    state.table_logs.push(path);
                }
            }
        }
    }

    Ok(state)
}

fn has_staging_suffix(name: &str) -> bool {
    // OTP's mnesia_schema:tmp_suffixes/1 (mnesia_schema.erl:3101):
    // [".TMP", ".BUPTMP", ".RET", ".DMP", "."].
    // ".LOGTMP" is NOT in OTP's taxonomy; tab2logtmp/1 in mnesia_lib
    // produces such files as intermediate log artefacts, but they are
    // not classified as staging/temporary by OTP's suffix taxonomy.
    // The trailing "." (bare-dot files) is deferred -- it is in OTP's
    // list but its meaning in a forensic scan is ambiguous; see
    // docs/crates/erly-mnesia.md Open Questions.
    let suffixes = [".TMP", ".BUPTMP", ".RET", ".DMP"];
    suffixes.iter().any(|suffix| name.ends_with(suffix))
}

fn read_file(path: &Path) -> Result<Vec<u8>, MnesiaError> {
    fs::read(path).map_err(|source| MnesiaError::Io {
        path: path.to_path_buf(),
        source,
    })
}
