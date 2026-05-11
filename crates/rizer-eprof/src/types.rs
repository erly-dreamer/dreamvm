use std::fmt;
use std::path::{Path, PathBuf};

use rizer_symbols::{Atom, Pid, push_atom_name};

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
    /// `None` when constructed via [`crate::parse`].
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Which `eprof:analyze/1,2` mode produced this file.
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
    /// a file, use [`crate::open`].
    pub fn new(mode: EprofMode, processes: Vec<EprofProcess>) -> Self {
        Self {
            path: None,
            mode,
            processes,
        }
    }

    /// Total `(call_count, time_us)` summed across all rows in
    /// all processes.
    pub fn totals(&self) -> (u64, u64) {
        let mut calls = 0u64;
        let mut time = 0u64;
        for proc in &self.processes {
            calls += proc.total.calls;
            time += proc.total.time_us;
        }
        (calls, time)
    }
}

/// Which `eprof:analyze/1,2` mode produced the file.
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
    pub mfa: EprofMfa,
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
/// omits it (consumers do not need to read it).
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EprofTotalRow {
    /// Total call count across all rows in this block.
    pub calls: u64,
    /// Total microseconds across all rows in this block.
    pub time_us: u64,
    /// `~.2f` average microseconds per call for this block.
    pub us_per_call: f64,
}

/// MFA as eprof renders it: `module:function/arity`. eprof
/// formats with `"~w:~tw/~w"`, so `module` and `function` are
/// atom strings (possibly single-quoted) and `arity` is an
/// integer 0..=255 (Erlang arity range; the type uses `u32` to
/// keep the parser permissive on unusual input).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EprofMfa {
    /// The module atom as printed. Quotes stripped.
    pub module: Atom,
    /// The function atom as printed. Quotes stripped. May
    /// contain Unicode codepoints when the file was written
    /// with `{encoding, utf8}` (always true for `eprof:log/1`).
    pub function: Atom,
    /// Function arity.
    pub arity: u32,
}

impl EprofMfa {
    /// Format as `module:function/arity`, matching eprof's printed
    /// representation (`~w:~tw/~w`): atoms that require quoting are
    /// wrapped in single quotes, bare atoms are unquoted.
    pub fn to_mfa_string(&self) -> String {
        let mut out = String::new();
        push_atom_name(&mut out, self.module.as_str());
        out.push(':');
        push_atom_name(&mut out, self.function.as_str());
        out.push('/');
        out.push_str(&self.arity.to_string());
        out
    }
}

impl fmt::Display for EprofMfa {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_mfa_string())
    }
}

/// Pid as eprof prints it: `<NodeIndex.Id.Serial>` via `~w`.
/// eprof's text loses the node atom (only the local node index
/// appears -- always 0 for non-distributed runs). The raw triple
/// is surfaced; callers that know the local node atom can
/// assemble a [`rizer_symbols::Pid`] via [`EprofPid::with_node`].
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
    /// Build a [`rizer_symbols::Pid`] using the supplied node
    /// atom. `creation` is set to `0` (eprof has no creation
    /// info; ADR 0012 permits creation==0).
    pub fn with_node(self, node: Atom) -> Pid {
        Pid::new(node, self.id, self.serial, 0u32)
    }
}

impl fmt::Display for EprofPid {
    /// Writes the eprof-text shape `<node_index.id.serial>`. This
    /// is the format eprof uses when printing local pids; `node_index`
    /// is always 0 for non-distributed runs. Note: this is **not**
    /// the same as [`rizer_symbols::Pid`]'s `Display`, which includes
    /// the node atom.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{}.{}.{}>", self.node_index, self.id, self.serial)
    }
}
