//! Session walker. Reads a TTB session directory, classifies
//! per-node entries, and exposes a per-node + merged event
//! reader.

use std::fs;
use std::path::{Path, PathBuf};

use rizer_etf::Term;
use rizer_symbols::Atom;
use rizer_trace_events::{Timestamp, TraceEvent};

use crate::error::TtbError;
use crate::metadata::{TtbMetadata, parse_metadata};

/// One node's entry in a TTB session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeEntry {
    pub node: Atom,
    pub trace_path: PathBuf,
    pub metadata: TtbMetadata,
}

/// One trace event tagged with its source node.
///
/// `PartialEq`/`Eq` are not derived because [`TraceEvent`]
/// (`rizer_trace_events::TraceEvent`) does not derive them. When
/// rizer-trace-events upstream gains those derives, this struct
/// inherits them.
#[derive(Debug, Clone)]
pub struct NodeTraceEvent {
    pub node: Atom,
    pub event: TraceEvent,
}

/// A parsed TTB session.
#[derive(Debug, Clone)]
pub struct TtbSession {
    root: PathBuf,
    nodes: Vec<NodeEntry>,
}

impl TtbSession {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn nodes(&self) -> &[NodeEntry] {
        &self.nodes
    }

    pub fn read_node(&self, node: &Atom) -> Result<Vec<TraceEvent>, TtbError> {
        let entry = self
            .nodes
            .iter()
            .find(|n| &n.node == node)
            .ok_or_else(|| TtbError::UnknownNode { name: node.clone() })?;
        read_node_events(entry)
    }

    /// Read all events across all nodes, merged in timestamp
    /// order. Events without a timestamp sort to the front
    /// (matching `ttb:format/1`'s `timestamp/1` returning `0`
    /// for untimestamped events).
    pub fn read_merged(&self) -> Result<Vec<NodeTraceEvent>, TtbError> {
        let mut all: Vec<NodeTraceEvent> = Vec::new();
        for entry in &self.nodes {
            let events = read_node_events(entry)?;
            for event in events {
                all.push(NodeTraceEvent {
                    node: entry.node.clone(),
                    event,
                });
            }
        }
        // Stable sort by timestamp; events without timestamps
        // (Drop, plain trace messages without seq_trace) sort
        // first.
        all.sort_by_key(|nte| event_timestamp(&nte.event));
        Ok(all)
    }
}

fn read_node_events(entry: &NodeEntry) -> Result<Vec<TraceEvent>, TtbError> {
    let bytes = fs::read(&entry.trace_path).map_err(|source| TtbError::Io {
        path: entry.trace_path.clone(),
        source,
    })?;
    let mut out = Vec::new();
    for ev in rizer_trace_events::events(&bytes) {
        let ev = ev.map_err(|source| TtbError::Trace {
            node: entry.node.clone(),
            source: Box::new(source),
        })?;
        out.push(ev);
    }
    Ok(out)
}

/// Extract a sortable timestamp key from a trace event. Returns
/// `(i128::MIN, 0)` for events with no timestamp so untimestamped
/// events sort to the front (matching `ttb:timestamp/1` returning
/// `0` for unstamped events). The first key element is signed
/// because `Timestamp::Monotonic` is signed; the second is a
/// tie-breaker for `StrictMonotonic`'s unique-integer field.
fn event_timestamp(ev: &TraceEvent) -> (i128, i128) {
    let ts = match ev {
        TraceEvent::Trace(msg) => msg.timestamp.as_ref(),
        TraceEvent::SeqTrace(msg) => msg.timestamp.as_ref(),
        TraceEvent::Drop(_) => None,
    };
    match ts {
        None => (i128::MIN, 0),
        Some(Timestamp::NowStyle {
            mega_seconds,
            seconds,
            micro_seconds,
        }) => {
            // Combine into a single microsecond-since-epoch key.
            let total_us = (*mega_seconds as i128) * 1_000_000_000_000
                + (*seconds as i128) * 1_000_000
                + (*micro_seconds as i128);
            (total_us, 0)
        }
        // Plain Monotonic carries no unique component; the second
        // tuple element is unused but kept for type-uniformity
        // with StrictMonotonic. The sort is stable, so equal
        // monotonic values preserve insertion order.
        Some(Timestamp::Monotonic(t)) => (*t as i128, 0),
        Some(Timestamp::StrictMonotonic { monotonic, unique }) => {
            (*monotonic as i128, *unique as i128)
        }
    }
}

// ---------------------------------------------------------------------
// Directory open
// ---------------------------------------------------------------------

/// Open a TTB session directory.
pub fn open(path: impl AsRef<Path>) -> Result<TtbSession, TtbError> {
    let root = path.as_ref().to_path_buf();
    let entries = fs::read_dir(&root).map_err(|source| TtbError::Io {
        path: root.clone(),
        source,
    })?;

    let mut ti_paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| TtbError::Io {
            path: root.clone(),
            source,
        })?;
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) == Some("ti") {
            ti_paths.push(p);
        }
    }
    if ti_paths.is_empty() {
        return Err(TtbError::NoNodes { root });
    }
    ti_paths.sort();

    let mut nodes = Vec::with_capacity(ti_paths.len());
    for ti_path in ti_paths {
        let bytes = fs::read(&ti_path).map_err(|source| TtbError::Io {
            path: ti_path.clone(),
            source,
        })?;
        let metadata = parse_metadata(&bytes)?;
        let node = extract_node_atom(&metadata).ok_or_else(|| TtbError::NodeKeyMissing {
            path: ti_path.clone(),
        })?;

        // Trace file path: strip `.ti`. Wrap-segment files would
        // be `<root>.0.wrp` etc.; v0.1 reads only the base
        // (non-wrap) shape (see scope doc deferred entry).
        let trace_path = ti_path.with_extension("");
        nodes.push(NodeEntry {
            node,
            trace_path,
            metadata,
        });
    }
    Ok(TtbSession { root, nodes })
}

fn extract_node_atom(metadata: &TtbMetadata) -> Option<Atom> {
    metadata
        .config
        .iter()
        .find(|(k, _)| k.as_str() == "node")
        .and_then(|(_, v)| match v {
            Term::Atom(a) => Some(a.clone()),
            _ => None,
        })
}
