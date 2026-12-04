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
    /// The session directory, as an absolute path (see [`inspect`]).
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

    /// True if there is at least one `.ti` file and at least one of
    /// them parsed and named its node. A directory whose `.ti` files
    /// are all malformed or identity-less returns `false`. This check
    /// favors false negatives over false positives on edge inputs.
    pub fn is_ttb_session(&self) -> bool {
        !self.nodes.is_empty()
            && self
                .nodes
                .iter()
                .any(|n| n.metadata.is_some() && n.node.is_some())
    }
}

/// Per-node diagnostic from `inspect()`.
#[derive(Debug, Clone)]
pub struct NodeIntegrity {
    pub ti_path: PathBuf,
    pub trace_path: PathBuf,
    /// Whether the per-node trace file existed as a regular file at
    /// inspect time.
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
    /// The `.ti` file has no usable `node` config key: the key is
    /// absent, or its value is not an atom.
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
/// OTP autoresume partial-result segments (`ttb_partial_result*`
/// directories beside the session files, which `ttb:stop/1` moves into
/// the session and `ttb:format/2` reads like the root) are part of
/// discovery: their `.ti` sidecars and trace companions are inspected
/// like root-level files. Only errors on `read_dir()` failure.
///
/// Every path stored in the report (the session root, per-node
/// sidecar and trace paths, orphans, wrap segments) is absolute:
/// [`std::path::absolute`] resolves the input against the current
/// working directory up front, so the deferred trace-file reads bind
/// to the directory at open time rather than re-resolving a relative
/// path against whatever the process cwd is later. An empty path is
/// rejected instead of silently resolving to the working directory.
pub fn inspect(path: impl AsRef<Path>) -> Result<SessionIntegrity, TtbError> {
    let input = path.as_ref().to_path_buf();
    let root = std::path::absolute(&input).map_err(|source| TtbError::Io {
        path: input,
        source,
    })?;
    let mut ti_paths: Vec<PathBuf> = Vec::new();
    let mut other_files: Vec<PathBuf> = Vec::new();
    scan_session_files(&root, true, &mut ti_paths, &mut other_files)?;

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
        } else if !sidecar_for(&file).is_file() {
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
/// if the directory looks like a TTB session. Delegates to the
/// [`inspect`] directory scan and reduces its report with
/// [`SessionIntegrity::is_ttb_session`]. False positives are bugs;
/// false negatives on edge inputs are accepted. Returns `Result`
/// because filesystem reads can fail. Does not call `open`.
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

/// OTP autoresume keeps fetched partial-result segments in
/// `ttb_partial_result<N>` directories beside the session files
/// (`ttb.erl` `?partial_dir`, moved into the session directory by
/// `stop/1` and read by `format/2` like the root).
const PARTIAL_RESULT_PREFIX: &str = "ttb_partial_result";

/// Collect the `.ti` sidecars and other files of one session directory
/// level. When `allow_subdirs` is true, a real (non-symlink) child
/// directory named `ttb_partial_result*` is descended into once
/// (one level, matching `ttb:format/2`'s wildcard); symlinked
/// directories, deeper nesting, and every other non-file entry are
/// skipped.
fn scan_session_files(
    dir: &Path,
    allow_subdirs: bool,
    ti_paths: &mut Vec<PathBuf>,
    other_files: &mut Vec<PathBuf>,
) -> Result<(), TtbError> {
    let entries = fs::read_dir(dir).map_err(|source| TtbError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| TtbError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let p = entry.path();
        let file_type = entry.file_type().map_err(|source| TtbError::Io {
            path: p.clone(),
            source,
        })?;
        if file_type.is_symlink() {
            if p.is_dir() {
                continue;
            }
        } else if file_type.is_dir() {
            if allow_subdirs && is_partial_result_dir(&p) {
                scan_session_files(&p, false, ti_paths, other_files)?;
            }
            continue;
        }
        if !p.is_file() {
            continue;
        }
        if p.extension().and_then(|e| e.to_str()) == Some("ti") {
            ti_paths.push(p);
        } else {
            other_files.push(p);
        }
    }
    Ok(())
}

fn is_partial_result_dir(p: &Path) -> bool {
    p.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(PARTIAL_RESULT_PREFIX))
}

/// The metadata sidecar OTP pairs with a trace file: the trace name
/// with `.ti` appended (`ttb.erl` `get_metafile/1`).
/// [`inspect_node`]'s `ti_path.with_extension("")` is the inverse, so
/// orphan detection must append rather than replace a final extension.
fn sidecar_for(trace: &Path) -> PathBuf {
    let mut name = trace.as_os_str().to_os_string();
    name.push(".ti");
    PathBuf::from(name)
}

fn inspect_node(ti_path: PathBuf) -> NodeIntegrity {
    let trace_path = ti_path.with_extension("");
    let mut issues: Vec<IntegrityIssue> = Vec::new();

    let trace_present = trace_path.is_file();
    if !trace_present {
        issues.push(IntegrityIssue::TraceFileMissing {
            path: trace_path.clone(),
        });
    }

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

    let entry = match &node {
        Some(n) if trace_present => Some(NodeEntry {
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
