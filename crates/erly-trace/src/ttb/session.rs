//! Session walker. Reads a TTB session directory, classifies
//! per-node entries, and exposes a per-node + merged event
//! reader.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::events::{Timestamp, TraceEvent};

use crate::ttb::error::TtbError;
use crate::ttb::integrity::{IntegrityIssue, SessionIntegrity, inspect};
use crate::ttb::metadata::{PidInfo, TtbMetadata};
use erly_symbols::{Atom, Pid};

/// One node's entry in a TTB session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeEntry {
    pub node: Atom,
    pub trace_path: PathBuf,
    pub metadata: Arc<TtbMetadata>,
}

/// One trace event tagged with its source node.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NodeTraceEvent {
    pub node: Atom,
    pub event: TraceEvent,
}

/// A parsed TTB session.
#[derive(Debug, Clone)]
pub struct TtbSession {
    root: PathBuf,
    nodes: Vec<NodeEntry>,
    integrity: SessionIntegrity,
    pid_index: HashMap<Pid, PidLocation>,
}

#[derive(Debug, Clone, Copy)]
struct PidLocation {
    node: usize,
    entry: usize,
}

impl TtbSession {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn nodes(&self) -> &[NodeEntry] {
        &self.nodes
    }

    /// The full integrity report for this session. Always present:
    /// strict `open` and `open_best_effort` both walk the directory
    /// once and attach the report.
    pub fn integrity(&self) -> &SessionIntegrity {
        &self.integrity
    }

    pub fn read_node(&self, node: &Atom) -> Result<Vec<TraceEvent>, TtbError> {
        let mut matched = 0usize;
        let mut all = Vec::new();
        for entry in self.nodes.iter().filter(|n| &n.node == node) {
            matched += 1;
            let events = read_node_events(entry)?;
            if matched == 1 {
                all = events;
            } else {
                all.extend(events);
            }
        }
        if matched == 0 {
            return Err(TtbError::UnknownNode { name: node.clone() });
        }
        if matched > 1 {
            all.sort_by_cached_key(event_timestamp);
        }
        Ok(all)
    }

    /// Look up a pid's recorded process info from the session's
    /// captured pid-info table.
    ///
    /// The lookup is by exact [`Pid`] match (no node-name fuzzing or
    /// partial-field comparison). Returns the *last* recorded entry
    /// for that pid across all nodes, matching OTP's last-wins
    /// semantics from `ttb:prepare/1` (`ttb.erl:1645`): "The last
    /// definition for a Pid will overwrite any previous definitions."
    ///
    /// Returns `None` if the pid does not appear in any node's
    /// captured pid-info table. This happens for pids that were not
    /// active when the tracer registered them, pids that exited
    /// before registration, or pids in trace events that were emitted
    /// outside the registered window.
    ///
    /// Sessions build an immutable last-wins index when opened, so
    /// enriching many trace events does not rescan every metadata
    /// record for each pid.
    ///
    /// The three [`PidInfo`] cases a caller may encounter:
    /// - [`PidInfo::Registered`] -- the pid held a registered name at
    ///   capture time (e.g. `init`, `kernel_sup`).
    /// - [`PidInfo::Global`] -- the pid was registered in
    ///   `:global`'s table under a global name.
    /// - [`PidInfo::Mfa`] -- the pid's initial call was captured as
    ///   `{Module, Function, Arity}` (anonymous processes and
    ///   spawn-return interception via `observer_backend.erl:768-791`).
    /// - [`PidInfo::Other`] -- a pid-info shape not covered by the
    ///   above; preserved verbatim for forward-compatibility.
    pub fn resolve_pid(&self, pid: &Pid) -> Option<&PidInfo> {
        let location = self.pid_index.get(pid)?;
        pid_info_at(&self.nodes, *location)
    }

    /// Read all events across all nodes by merging the per-file
    /// heads. This mirrors `ttb.erl`'s collector
    /// (`init_collector`/`collector`/`sort`): the pending file heads
    /// are kept in stable publish order, the smallest head is
    /// published and only then is that file advanced, and each newly
    /// advanced head is inserted at the front of the pending list
    /// (OTP prepends it before the stable keysort), so it wins
    /// ties against the heads it passes. Each file's recorded
    /// sequence therefore survives even where its timestamps are not
    /// monotonic.
    ///
    /// Head keys follow Erlang term ordering (see the module-level
    /// description of `event_timestamp`): untimestamped events and
    /// plain monotonic integers are numbers, while now-style and
    /// strict-monotonic timestamps are tuples, and numbers sort
    /// before tuples.
    pub fn read_merged(&self) -> Result<Vec<NodeTraceEvent>, TtbError> {
        let mut queues: Vec<VecDeque<NodeTraceEvent>> = Vec::with_capacity(self.nodes.len());
        for entry in &self.nodes {
            let events = read_node_events(entry)?;
            let mut queue = VecDeque::with_capacity(events.len());
            for event in events {
                queue.push_back(NodeTraceEvent {
                    node: entry.node.clone(),
                    event,
                });
            }
            queues.push(queue);
        }

        // Pending file heads, in publish order. A file leaves the
        // list when its events are exhausted, exactly like the
        // collector's `Rest`.
        let mut pending: Vec<usize> = (0..queues.len())
            .filter(|&index| !queues[index].is_empty())
            .collect();

        let mut merged = Vec::new();
        while let Some(pos) = smallest_pending_head(&queues, &pending) {
            let queue_index = pending.remove(pos);
            merged.push(
                queues[queue_index]
                    .pop_front()
                    .expect("pending head was just inspected"),
            );
            if queues[queue_index].front().is_some() {
                pending.insert(0, queue_index);
            }
        }
        Ok(merged)
    }

    /// Construct from an `inspect()` result. Pulls readable `NodeEntry`
    /// values out of `integrity.nodes` and keeps the integrity inside.
    pub(crate) fn from_integrity(integrity: SessionIntegrity) -> TtbSession {
        let root = integrity.root.clone();
        let nodes: Vec<NodeEntry> = integrity
            .nodes
            .iter()
            .filter_map(|n| n.entry.clone())
            .collect();
        let pid_index = build_pid_index(&nodes);
        TtbSession {
            root,
            nodes,
            integrity,
            pid_index,
        }
    }
}

/// Build the same last-wins table as `ttb:prepare/1`: later pid-info
/// records replace earlier records, both within one metadata file and
/// across files in session order. The index stores only locations;
/// `PidInfo` remains owned once by the parsed node metadata.
fn build_pid_index(nodes: &[NodeEntry]) -> HashMap<Pid, PidLocation> {
    let record_count = nodes.iter().map(|node| node.metadata.pid_info.len()).sum();
    let mut index = HashMap::with_capacity(record_count);
    for (node_index, node) in nodes.iter().enumerate() {
        for (entry_index, (pid, _)) in node.metadata.pid_info.iter().enumerate() {
            index.insert(
                pid.clone(),
                PidLocation {
                    node: node_index,
                    entry: entry_index,
                },
            );
        }
    }
    index
}

fn pid_info_at(nodes: &[NodeEntry], location: PidLocation) -> Option<&PidInfo> {
    nodes
        .get(location.node)?
        .metadata
        .pid_info
        .get(location.entry)
        .map(|(_, info)| info)
}

fn read_node_events(entry: &NodeEntry) -> Result<Vec<TraceEvent>, TtbError> {
    let bytes = fs::read(&entry.trace_path).map_err(|source| TtbError::Io {
        path: entry.trace_path.clone(),
        source,
    })?;
    let mut out = Vec::new();
    for ev in crate::events::events(&bytes) {
        let ev = ev.map_err(|source| TtbError::Trace {
            node: entry.node.clone(),
            source: Box::new(source),
        })?;
        out.push(ev);
    }
    Ok(out)
}

/// Sortable merge key for a trace event, following the term ordering
/// `ttb.erl`'s collector sorts by: `ttb:timestamp/1` returns the
/// number `0` for untimestamped events and passes a timestamp term
/// through otherwise, and Erlang sorts numbers before tuples.
///
/// Shape: `(class, first, second, third)` where `class` `0` is a
/// bare number and `class` `1` is a timestamp tuple.
/// - Untimestamped (drop): number `0`.
/// - Plain `Monotonic(t)`: number `t`.
/// - `StrictMonotonic { monotonic, unique }`: tuple
///   `(monotonic, unique)`; the trailing `-1` marks the shorter
///   tuple so it sorts first against an equal two-element prefix
///   (`micro_seconds` is a non-negative `u32`, so `-1` is below every
///   real third element).
/// - `NowStyle { mega_seconds, seconds, micro_seconds }`: tuple
///   `(mega, sec, micro)` compared element-wise like Erlang compares
///   tuples.
fn event_timestamp(ev: &TraceEvent) -> (i8, i128, i128, i128) {
    let ts = match ev {
        TraceEvent::Trace(msg) => msg.timestamp.as_ref(),
        TraceEvent::SeqTrace(msg) => msg.timestamp.as_ref(),
        TraceEvent::Drop(_) => None,
    };
    match ts {
        None => (0, 0, 0, 0),
        Some(Timestamp::NowStyle {
            mega_seconds,
            seconds,
            micro_seconds,
        }) => (
            1,
            i128::from(*mega_seconds),
            i128::from(*seconds),
            i128::from(*micro_seconds),
        ),
        Some(Timestamp::Monotonic(t)) => (0, i128::from(*t), 0, 0),
        Some(Timestamp::StrictMonotonic { monotonic, unique }) => {
            (1, i128::from(*monotonic), i128::from(*unique), -1)
        }
    }
}

/// Position in `pending` of the first head carrying the smallest
/// key. Pending order breaks key ties, matching the collector's
/// stable keysort over its prepend-updated waiting list.
fn smallest_pending_head(queues: &[VecDeque<NodeTraceEvent>], pending: &[usize]) -> Option<usize> {
    let mut best: Option<(usize, (i8, i128, i128, i128))> = None;
    for (pos, &queue_index) in pending.iter().enumerate() {
        let head = queues[queue_index].front()?;
        let key = event_timestamp(&head.event);
        if best.is_none_or(|(_, best_key)| key < best_key) {
            best = Some((pos, key));
        }
    }
    best.map(|(pos, _)| pos)
}

// ------------------------------------------------------------------
// Directory open
// ------------------------------------------------------------------

/// Open a TTB session directory (strict).
///
/// Equivalent to [`inspect`] followed by failing on the first
/// per-node metadata-shape issue. Trace-file absence is
/// observational: strict `open` succeeds if every `.ti` parses and
/// names a node, regardless of whether the trace files exist; trace
/// I/O errors surface at `read_node()` time. Root-level orphan and
/// wrap-segment issues do not block the open. Returns
/// [`TtbError::NoNodes`] when the directory has no `.ti` files.
pub fn open(path: impl AsRef<Path>) -> Result<TtbSession, TtbError> {
    let mut integrity = inspect(path)?;
    if integrity.nodes.is_empty() {
        return Err(TtbError::NoNodes {
            root: integrity.root,
        });
    }
    // Metadata-shape issues block strict open; TraceFileMissing does not.
    for node in &mut integrity.nodes {
        let blocking_idx = node
            .issues
            .iter()
            .position(|i| !matches!(i, IntegrityIssue::TraceFileMissing { .. }));
        if let Some(idx) = blocking_idx {
            return Err(issue_to_strict_error(node.issues.remove(idx)));
        }
    }
    // Build session including every node with parsed metadata and a
    // node atom, regardless of trace_present. Matches v0.1's strict
    // open: trace errors surface lazily.
    let root = integrity.root.clone();
    let nodes: Vec<NodeEntry> = integrity
        .nodes
        .iter()
        .filter_map(|n| match (&n.node, &n.metadata) {
            (Some(node), Some(metadata)) => Some(NodeEntry {
                node: node.clone(),
                trace_path: n.trace_path.clone(),
                metadata: metadata.clone(),
            }),
            _ => None,
        })
        .collect();
    let pid_index = build_pid_index(&nodes);
    Ok(TtbSession {
        root,
        nodes,
        integrity,
        pid_index,
    })
}

/// Map a per-node `IntegrityIssue` to a `TtbError` for strict
/// `open()`.
///
/// By construction, the only variants that can appear in a
/// `NodeIntegrity::issues` vec are `MetadataReadFailed`,
/// `MetadataParseFailed`, `NodeKeyMissing`, and `TraceFileMissing`.
/// Root-level variants (`NoMetadataFiles`, `OrphanTraceFile`,
/// `UnsupportedWrapSegment`) are constructed directly on
/// `SessionIntegrity` and never enter per-node issue lists; they are
/// structurally absent from the input, not filtered away by the
/// caller. The caller's filter (`!matches!(i, IntegrityIssue::
/// TraceFileMissing { .. })`) additionally excludes `TraceFileMissing`
/// because a missing trace file is non-blocking at open time (trace
/// I/O is lazy). The three remaining variants are the only reachable
/// arms below; the `unreachable!()` arm is sound because the
/// unreachable variants never appear in per-node issue lists.
fn issue_to_strict_error(issue: IntegrityIssue) -> TtbError {
    match issue {
        IntegrityIssue::MetadataReadFailed { path, source } => {
            // Arc refcount is 1 here (integrity was just constructed
            // and the issue moved out of the only Vec that held it).
            let source = Arc::try_unwrap(source).unwrap_or_else(|_| {
                unreachable!(
                    "MetadataReadFailed Arc had refcount > 1 at strict-error \
                     hoist; construction invariant violated"
                )
            });
            TtbError::Io { path, source }
        }
        IntegrityIssue::MetadataParseFailed { path, source } => {
            // The `source` Arc was just moved out of `integrity.nodes` by
            // this caller -- refcount is 1 and `try_unwrap` always succeeds.
            // A failure here would mean the construction invariant has been
            // violated (the Arc was cloned somewhere it should not have been);
            // fail loud rather than fabricate a misleading `MetadataFrameShape`
            // with offset 0 and a synthesized detail string.
            let source = Arc::try_unwrap(source).unwrap_or_else(|_| {
                unreachable!(
                    "MetadataParseFailed Arc had refcount > 1 at strict-error \
                     hoist; construction invariant violated"
                )
            });
            // Keep the sidecar path: the bare parse variants carry
            // offsets and causes but no file context, and a caller
            // with several nodes needs to know which `.ti` failed.
            TtbError::MetadataParse {
                path,
                source: Box::new(source),
            }
        }
        IntegrityIssue::NodeKeyMissing { path } => TtbError::NodeKeyMissing { path },
        // These variants never appear in per-node issue lists
        // (root-level variants) or are excluded by the caller's
        // TraceFileMissing filter. Reaching here means the filter
        // or the construction invariant is broken.
        IntegrityIssue::TraceFileMissing { .. }
        | IntegrityIssue::NoMetadataFiles { .. }
        | IntegrityIssue::OrphanTraceFile { .. }
        | IntegrityIssue::UnsupportedWrapSegment { .. } => {
            unreachable!("non-blocking issue reached strict-error map")
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn pid(number: u32) -> Pid {
        Pid::new(Atom::known("nonode@nohost"), number, 0, 1)
    }

    fn nodes_from_records(records: &[Vec<(u32, u8)>]) -> Vec<NodeEntry> {
        records
            .iter()
            .enumerate()
            .map(|(node_index, entries)| NodeEntry {
                node: format!("node_{node_index}@host")
                    .parse()
                    .expect("generated node atom is valid"),
                trace_path: PathBuf::from(format!("node_{node_index}.trace")),
                metadata: Arc::new(TtbMetadata {
                    config: Vec::new(),
                    pid_info: entries
                        .iter()
                        .map(|(number, info)| {
                            (
                                pid(*number),
                                PidInfo::Registered(
                                    format!("info_{info}")
                                        .parse()
                                        .expect("generated info atom is valid"),
                                ),
                            )
                        })
                        .collect(),
                }),
            })
            .collect()
    }

    fn resolve_pid_linear<'a>(nodes: &'a [NodeEntry], pid: &Pid) -> Option<&'a PidInfo> {
        let mut found = None;
        for node in nodes {
            for (candidate, info) in &node.metadata.pid_info {
                if candidate == pid {
                    found = Some(info);
                }
            }
        }
        found
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn pid_index_matches_last_wins_linear_reference(
            records in prop::collection::vec(
                prop::collection::vec((0u32..32, any::<u8>()), 0..64),
                0..8,
            ),
        ) {
            let nodes = nodes_from_records(&records);
            let index = build_pid_index(&nodes);

            for number in 0..40 {
                let query = pid(number);
                let indexed = index
                    .get(&query)
                    .and_then(|location| pid_info_at(&nodes, *location));
                prop_assert_eq!(indexed, resolve_pid_linear(&nodes, &query));
            }
        }
    }

    #[test]
    fn pid_index_points_into_retained_metadata_without_copying_info() {
        let nodes = nodes_from_records(&[vec![(1, 10), (2, 20), (1, 11)], vec![(2, 21), (3, 30)]]);
        let index = build_pid_index(&nodes);

        assert_eq!(index.len(), 3);
        for (query, expected_node, expected_entry) in [(1, 0, 2), (2, 1, 0), (3, 1, 1)] {
            let location = index.get(&pid(query)).expect("pid was indexed");
            assert_eq!(location.node, expected_node);
            assert_eq!(location.entry, expected_entry);
            let resolved = pid_info_at(&nodes, *location).expect("location is valid");
            let retained = &nodes[expected_node].metadata.pid_info[expected_entry].1;
            assert!(std::ptr::eq(resolved, retained));
        }
    }
}
