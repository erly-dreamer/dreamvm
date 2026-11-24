//! Directory-aware integrity inspection for TTB session directories.
//!
//! Provides [`inspect`] (diagnostic walker), [`probe`] (quick
//! plausibility check), and [`open_best_effort`] (permissive open
//! that returns whatever is readable). The strict `open` shares the
//! same walker; it converts the first per-node issue to a typed
//! [`TtbError`] instead of accumulating.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use erly_symbols::Atom;

use crate::ttb::error::TtbError;
use crate::ttb::metadata::{TtbMetadata, parse_metadata};
use crate::ttb::session::{NodeEntry, TtbSession};

// ------------------------------------------------------------------
// Public types
// ------------------------------------------------------------------

/// Diagnostic report for a TTB session directory.
///
/// `inspect()` never short-circuits: every `.ti` file is visited
/// even if earlier ones are broken.
#[derive(Debug, Clone)]
pub struct SessionIntegrity {
    pub root: PathBuf,
    pub nodes: Vec<NodeIntegrity>,
    /// Files that have no matching `.ti` sidecar.
    pub orphan_trace_files: Vec<PathBuf>,
    /// `.wrp` / `.idx` wrap-log segment files. Listed but not
    /// parsed by this crate.
    pub wrap_segment_files: Vec<PathBuf>,
    /// Root-level issues: `NoMetadataFiles`, `OrphanTraceFile`,
    /// `UnsupportedWrapSegment`. Per-node issues live on
    /// `NodeIntegrity::issues`. Use `all_issues()` for both.
    pub issues: Vec<IntegrityIssue>,
}

impl SessionIntegrity {
    /// True iff there are no root-level issues and no per-node issues.
    pub fn is_complete(&self) -> bool {
        self.issues.is_empty() && self.nodes.iter().all(|n| n.issues.is_empty())
    }

    /// Iterate over all issues: root-level first, then per-node in
    /// node order.
    pub fn all_issues(&self) -> impl Iterator<Item = &IntegrityIssue> {
        self.issues
            .iter()
            .chain(self.nodes.iter().flat_map(|n| n.issues.iter()))
    }

    /// Total number of `.ti` files found.
    pub fn metadata_files(&self) -> usize {
        self.nodes.len()
    }

    /// `.ti` files that parsed successfully.
    pub fn readable_metadata_files(&self) -> usize {
        self.nodes.iter().filter(|n| n.metadata.is_some()).count()
    }

    /// Nodes for which both the `.ti` was readable and the trace file
    /// exists.
    pub fn readable_nodes(&self) -> usize {
        self.nodes.iter().filter(|n| n.entry.is_some()).count()
    }

    /// Nodes whose trace file was present at `inspect()` time.
    /// Cached at walk time; no per-call filesystem stat.
    pub fn trace_roots(&self) -> usize {
        self.nodes.iter().filter(|n| n.trace_present).count()
    }

    /// True if there is at least one `.ti` file and at least one
    /// readable node or readable metadata file. A directory whose
    /// `.ti` files are all malformed returns `false`. This check
    /// favors false negatives over false positives on edge inputs.
    pub fn is_ttb_session(&self) -> bool {
        !self.nodes.is_empty() && (self.readable_nodes() > 0 || self.readable_metadata_files() > 0)
    }
}

/// Per-node diagnostic from `inspect()`.
#[derive(Debug, Clone)]
pub struct NodeIntegrity {
    pub ti_path: PathBuf,
    pub trace_path: PathBuf,
    /// Whether the per-node trace file was present at inspect time.
    pub trace_present: bool,
    /// The `node` atom from the `.ti` file, if successfully extracted.
    pub node: Option<Atom>,
    /// The parsed `.ti` metadata, if the file was readable.
    pub metadata: Option<Arc<TtbMetadata>>,
    /// A complete, usable `NodeEntry` -- `Some` only when both `node`
    /// and the trace file are present.
    pub entry: Option<NodeEntry>,
    pub issues: Vec<IntegrityIssue>,
}

/// An issue found during `inspect()`.
#[derive(Debug, Clone)]
pub enum IntegrityIssue {
    /// The session directory contains no `.ti` metadata files.
    NoMetadataFiles { root: PathBuf },
    /// Filesystem read of a `.ti` file failed.
    MetadataReadFailed {
        path: PathBuf,
        source: Arc<std::io::Error>,
    },
    /// ETF decode of a `.ti` file failed.
    MetadataParseFailed {
        path: PathBuf,
        source: Arc<TtbError>,
    },
    /// The `.ti` file has no `node` config key.
    NodeKeyMissing { path: PathBuf },
    /// The per-node trace file is absent.
    TraceFileMissing { path: PathBuf },
    /// A file has no matching `.ti` sidecar.
    OrphanTraceFile { path: PathBuf },
    /// A `.wrp` / `.idx` wrap-log segment. Multi-segment wrap logs
    /// are detected and reported here but not parsed.
    UnsupportedWrapSegment { path: PathBuf },
}

// ------------------------------------------------------------------
// Public functions
// ------------------------------------------------------------------

/// Diagnostic walk of a TTB session directory. Returns a structured
/// report of every per-node and root-level issue without short-circuiting.
/// Only errors on `read_dir()` failure on the root.
pub fn inspect(path: impl AsRef<Path>) -> Result<SessionIntegrity, TtbError> {
    let root = path.as_ref().to_path_buf();
    let entries = fs::read_dir(&root).map_err(|source| TtbError::Io {
        path: root.clone(),
        source,
    })?;

    let mut ti_paths: Vec<PathBuf> = Vec::new();
    let mut other_files: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| TtbError::Io {
            path: root.clone(),
            source,
        })?;
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        if p.extension().and_then(|e| e.to_str()) == Some("ti") {
            ti_paths.push(p);
        } else {
            other_files.push(p);
        }
    }
    ti_paths.sort();
    other_files.sort();

    let mut root_issues: Vec<IntegrityIssue> = Vec::new();
    if ti_paths.is_empty() {
        root_issues.push(IntegrityIssue::NoMetadataFiles { root: root.clone() });
    }

    let nodes: Vec<NodeIntegrity> = ti_paths.into_iter().map(inspect_node).collect();

    let mut orphan_trace_files: Vec<PathBuf> = Vec::new();
    let mut wrap_segment_files: Vec<PathBuf> = Vec::new();
    for file in other_files {
        if is_wrap_segment(&file) {
            wrap_segment_files.push(file.clone());
            root_issues.push(IntegrityIssue::UnsupportedWrapSegment { path: file });
        } else if !file.with_extension("ti").exists() {
            orphan_trace_files.push(file.clone());
            root_issues.push(IntegrityIssue::OrphanTraceFile { path: file });
        }
    }

    Ok(SessionIntegrity {
        root,
        nodes,
        orphan_trace_files,
        wrap_segment_files,
        issues: root_issues,
    })
}

/// Quick plausibility check at the directory level. Returns `true`
/// if the directory looks like a TTB session. False positives are
/// bugs; false negatives on edge inputs are accepted. Returns
/// `Result` because filesystem reads can fail. Does not call `open`.
pub fn probe(path: impl AsRef<Path>) -> Result<bool, TtbError> {
    Ok(inspect(path)?.is_ttb_session())
}

/// Permissive open: returns a `TtbSession` with only the readable
/// nodes. The full integrity report (including broken nodes) is
/// attached and reachable via `TtbSession::integrity()`.
pub fn open_best_effort(path: impl AsRef<Path>) -> Result<TtbSession, TtbError> {
    Ok(TtbSession::from_integrity(inspect(path)?))
}

// ------------------------------------------------------------------
// Private helpers
// ------------------------------------------------------------------

fn inspect_node(ti_path: PathBuf) -> NodeIntegrity {
    let trace_path = ti_path.with_extension("");
    let mut issues: Vec<IntegrityIssue> = Vec::new();

    let trace_present = trace_path.exists();

    let bytes = match fs::read(&ti_path) {
        Ok(b) => b,
        Err(e) => {
            issues.push(IntegrityIssue::MetadataReadFailed {
                path: ti_path.clone(),
                source: Arc::new(e),
            });
            return NodeIntegrity {
                ti_path,
                trace_path,
                trace_present,
                node: None,
                metadata: None,
                entry: None,
                issues,
            };
        }
    };

    let metadata = match parse_metadata(&bytes) {
        Ok(m) => Arc::new(m),
        Err(e) => {
            issues.push(IntegrityIssue::MetadataParseFailed {
                path: ti_path.clone(),
                source: Arc::new(e),
            });
            return NodeIntegrity {
                ti_path,
                trace_path,
                trace_present,
                node: None,
                metadata: None,
                entry: None,
                issues,
            };
        }
    };

    let node = extract_node_atom(&metadata);
    if node.is_none() {
        issues.push(IntegrityIssue::NodeKeyMissing {
            path: ti_path.clone(),
        });
    }

    if !trace_present {
        issues.push(IntegrityIssue::TraceFileMissing {
            path: trace_path.clone(),
        });
    }

    let entry = match (&node, trace_present) {
        (Some(n), true) => Some(NodeEntry {
            node: n.clone(),
            trace_path: trace_path.clone(),
            metadata: Arc::clone(&metadata),
        }),
        _ => None,
    };

    NodeIntegrity {
        ti_path,
        trace_path,
        trace_present,
        node,
        metadata: Some(metadata),
        entry,
        issues,
    }
}

fn is_wrap_segment(p: &Path) -> bool {
    matches!(
        p.extension().and_then(|e| e.to_str()),
        Some("wrp") | Some("idx")
    )
}

/// Extract the `node` atom from parsed `.ti` metadata.
pub(crate) fn extract_node_atom(metadata: &TtbMetadata) -> Option<Atom> {
    metadata
        .config
        .iter()
        .find(|(k, _)| matches!(k, erly_etf::Term::Atom(a) if a.as_str() == "node"))
        .and_then(|(_, v)| match v {
            erly_etf::Term::Atom(a) => Some(a.clone()),
            _ => None,
        })
}
