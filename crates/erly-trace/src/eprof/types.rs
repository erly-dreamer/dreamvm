use std::fmt;
use std::path::{Path, PathBuf};

use erly_symbols::{Atom, Mfa, Pid};

/// A parsed eprof analysis file.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EprofAnalysis {
    pub(crate) path: Option<PathBuf>,
    pub(crate) mode: EprofMode,
    /// One entry per process for `procs` mode; a single
    /// synthetic aggregate entry for `total` mode.
    pub(crate) processes: Vec<EprofProcess>,
}

impl EprofAnalysis {
    /// The filesystem path this analysis was loaded from, if any.
    /// `None` when constructed via [`crate::eprof::parse`].
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Which `eprof:analyze/1,2` mode the file was parsed as.
    ///
    /// Empty (or all-whitespace) input carries no mode header; the
    /// parser reports it as `Procs` with no processes. That is a
    /// parser fallback, not a statement about the producer.
    pub fn mode(&self) -> EprofMode {
        self.mode
    }

    /// Per-process blocks. In Procs mode: one per pid. In Total
    /// mode: a single synthetic aggregate entry.
    pub fn processes(&self) -> &[EprofProcess] {
        &self.processes
    }

    /// Programmatic constructor for downstream simulators / test
    /// harnesses. `path` is set to `None`; for analyses loaded from
    /// a file, use [`crate::eprof::open`].
    pub fn new(mode: EprofMode, processes: Vec<EprofProcess>) -> Self {
        Self {
            path: None,
            mode,
            processes,
        }
    }

    /// Total `(call_count, time_us)` across the analysis: the sum of
    /// the per-block `Total:` rows.
    ///
    /// eprof computes those footer totals before any display
    /// filtering, so the sum can exceed what the surviving detail
    /// rows show (a filtered-empty block has no rows yet a nonzero
    /// total).
    ///
    /// Both sums saturate at `u64::MAX`: each per-process total is
    /// independently bounded, so a wide Procs-mode report can carry
    /// aggregates whose true sum exceeds the field width.
    pub fn totals(&self) -> (u64, u64) {
        let mut calls = 0u64;
        let mut time = 0u64;
        for proc in &self.processes {
            calls = calls.saturating_add(proc.total.calls);
            time = time.saturating_add(proc.total.time_us);
        }
        (calls, time)
    }
}

/// Which `eprof:analyze/1,2` layout the parser detected.
///
/// Empty or all-whitespace input has no mode header and is reported
/// as `Procs` with no processes; that is a parser fallback, not a
/// statement about the producer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EprofMode {
    /// `eprof:analyze(procs, _)`: one block per pid with a
    /// `****** Process <Pid> ...` header.
    Procs,
    /// `eprof:analyze(total, _)`: no per-process header; the
    /// file starts with the column header.
    Total,
}

/// One process block (Procs mode) or the single aggregate block
/// (Total mode).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EprofProcess {
    /// `Some(pid)` for Procs mode; `None` for Total mode.
    pub(crate) pid: Option<EprofPid>,
    /// Percentage of profiled time the eprof header line
    /// reports for this process. `None` for Total mode (no
    /// header line).
    pub(crate) pct_of_total: Option<f64>,
    /// One row per MFA, in the order they appeared in the file.
    pub(crate) rows: Vec<EprofRow>,
    /// Total row at the bottom of each block.
    pub(crate) total: EprofTotalRow,
}

impl EprofProcess {
    /// The process pid. `None` in Total mode.
    pub fn pid(&self) -> Option<EprofPid> {
        self.pid
    }

    /// Percentage of profiled time this process used, per the
    /// process header. `None` in Total mode.
    pub fn pct_of_total(&self) -> Option<f64> {
        self.pct_of_total
    }

    /// Per-MFA data rows in file order.
    pub fn rows(&self) -> &[EprofRow] {
        &self.rows
    }

    /// The `Total:` row at the bottom of this block.
    pub fn total(&self) -> &EprofTotalRow {
        &self.total
    }

    /// Programmatic constructor for downstream simulators / test
    /// harnesses.
    pub fn new(
        pid: Option<EprofPid>,
        pct_of_total: Option<f64>,
        rows: Vec<EprofRow>,
        total: EprofTotalRow,
    ) -> Self {
        Self {
            pid,
            pct_of_total,
            rows,
            total,
        }
    }
}

/// One data row in an eprof block.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EprofRow {
    /// The MFA this row describes.
    pub mfa: Mfa,
    /// Call count.
    pub calls: u64,
    /// `~.2f` percentage from the row, no `%` sign.
    pub pct: f64,
    /// Microseconds, integer.
    pub time_us: u64,
    /// `~.2f` microseconds-per-call from the row.
    pub us_per_call: f64,
}

/// The `Total:` row at the bottom of each block. The pct slot
/// is always the literal `100.00%` in eprof output; this type
/// omits it (callers do not need to read it).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EprofTotalRow {
    /// Total call count eprof reports for this block. Computed by
    /// eprof before display filtering, so it can exceed the sum of
    /// the rows this parser retained.
    pub calls: u64,
    /// Total microseconds eprof reports for this block, with the
    /// same before-filtering caveat as `calls`.
    pub time_us: u64,
    /// `~.2f` average microseconds per call for this block.
    pub us_per_call: f64,
}

/// Pid as eprof prints it: `<NodeIndex.Id.Serial>` via `~w`.
/// eprof's text loses the node atom (only the local node index
/// appears, always 0 for non-distributed runs). The raw triple
/// is surfaced; callers that know the local node atom can build a
/// [`erly_symbols::Pid`] via [`EprofPid::with_node`], but the result
/// is a placeholder identity (see [`EprofPid::with_node`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EprofPid {
    /// Node index (always 0 for local non-distributed runs).
    pub node_index: u32,
    /// Process identifier.
    pub id: u32,
    /// Serial number.
    pub serial: u32,
}

impl EprofPid {
    /// Build a [`erly_symbols::Pid`] using the supplied node atom.
    ///
    /// `creation` is `0`: a placeholder, since eprof text carries no
    /// creation value, so the result matches the printed identity but
    /// cannot be guaranteed to be the original full pid.
    pub fn with_node(self, node: Atom) -> Pid {
        Pid::new(node, self.id, self.serial, 0u32)
    }
}

impl fmt::Display for EprofPid {
    /// Writes the eprof-text shape `<node_index.id.serial>`. This
    /// is the format eprof uses when printing local pids; `node_index`
    /// is always 0 for non-distributed runs. Note: this is **not**
    /// the same as [`erly_symbols::Pid`]'s `Display`, which includes
    /// the node atom.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{}.{}.{}>", self.node_index, self.id, self.serial)
    }
}
