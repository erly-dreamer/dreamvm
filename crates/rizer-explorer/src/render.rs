//! Output renderers for `rizer-explorer`.
//!
//! Three printer types:
//! - `KeyValueTable`: two-column `key: value` form with aligned colon column.
//!   Used by `process info`, `ets info`, `system info`, `system memory`.
//! - `Tabular`: N columns with header row. Used by `app list`, `app tree`,
//!   `nodes`.
//! - List-per-line: plain `writeln!` helpers. Used by `process list`,
//!   `process registered`, `ets list`, `system peers`.
//!
//! All printers take `&mut dyn Write` so unit tests can capture to `Vec<u8>`.
//!
//! ASCII only. No color, no Unicode.

use std::io::{self, Write};

// ---------------------------------------------------------------------------
// Human-readable byte formatting
// ---------------------------------------------------------------------------

/// Format a byte count as a human-readable string using binary multipliers.
///
/// Appends the raw byte count in parentheses for unambiguity.
/// E.g. `1.4 MiB (1503232 bytes)`.
pub fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;

    if bytes >= GIB {
        format!("{:.1} GiB ({bytes} bytes)", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MiB ({bytes} bytes)", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB ({bytes} bytes)", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} bytes")
    }
}

// ---------------------------------------------------------------------------
// KeyValueTable
// ---------------------------------------------------------------------------

/// A two-column key-value printer.
///
/// Collects rows, then prints them aligned to the longest key.
#[derive(Debug, Default)]
pub struct KeyValueTable {
    rows: Vec<(String, String)>,
}

impl KeyValueTable {
    /// Construct an empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a row.
    pub fn push(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.rows.push((key.into(), value.into()));
    }

    /// Render the table to `out`.
    ///
    /// Format: `key: value` with the colon column aligned to the longest key.
    pub fn render(&self, out: &mut dyn Write) -> io::Result<()> {
        let max_key = self.rows.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
        for (k, v) in &self.rows {
            writeln!(out, "{k:<max_key$}: {v}")?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tabular
// ---------------------------------------------------------------------------

/// A multi-column tabular printer with a header row.
///
/// Pads each column to the maximum observed width.
#[derive(Debug)]
pub struct Tabular {
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
}

impl Tabular {
    /// Construct with the given column headers.
    pub fn new(headers: Vec<String>) -> Self {
        Self {
            headers,
            rows: Vec::new(),
        }
    }

    /// Add a data row. The number of cells should match the header count;
    /// shorter rows are padded with empty strings, longer rows are truncated.
    pub fn push_row(&mut self, mut cells: Vec<String>) {
        cells.resize(self.headers.len(), String::new());
        self.rows.push(cells);
    }

    /// Render the table to `out`.
    ///
    /// Each column is padded to the maximum width in that column (including
    /// the header). Columns are separated by two spaces.
    pub fn render(&self, out: &mut dyn Write) -> io::Result<()> {
        let ncols = self.headers.len();
        let mut widths: Vec<usize> = self.headers.iter().map(|h| h.len()).collect();
        for row in &self.rows {
            for (i, cell) in row.iter().enumerate() {
                if i < ncols {
                    widths[i] = widths[i].max(cell.len());
                }
            }
        }

        // Header
        let header_line = self
            .headers
            .iter()
            .enumerate()
            .map(|(i, h)| format!("{h:<w$}", w = widths[i]))
            .collect::<Vec<_>>()
            .join("  ");
        writeln!(out, "{}", header_line.trim_end())?;

        // Separator
        let sep_line: String = widths
            .iter()
            .map(|&w| "-".repeat(w))
            .collect::<Vec<_>>()
            .join("  ");
        writeln!(out, "{}", sep_line.trim_end())?;

        // Data rows
        for row in &self.rows {
            let line = row
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    if i < ncols {
                        format!("{c:<w$}", w = widths[i])
                    } else {
                        c.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join("  ");
            writeln!(out, "{}", line.trim_end())?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_value_table_aligns_colon() {
        let mut t = KeyValueTable::new();
        t.push("short", "val1");
        t.push("longer_key", "val2");
        let mut out = Vec::new();
        t.render(&mut out).expect("render");
        let s = String::from_utf8(out).expect("utf8");
        // Both rows should have the colon at the same column.
        let lines: Vec<&str> = s.lines().collect();
        assert_eq!(lines.len(), 2);
        let col0 = lines[0].find(':').expect("colon in line 0");
        let col1 = lines[1].find(':').expect("colon in line 1");
        assert_eq!(col0, col1, "colon columns should match");
    }

    #[test]
    fn tabular_renders_header_and_rows() {
        let mut t = Tabular::new(vec!["Name".into(), "Port".into()]);
        t.push_row(vec!["foo".into(), "1234".into()]);
        t.push_row(vec!["longer_name".into(), "5678".into()]);
        let mut out = Vec::new();
        t.render(&mut out).expect("render");
        let s = String::from_utf8(out).expect("utf8");
        let lines: Vec<&str> = s.lines().collect();
        assert!(lines.len() >= 3, "header + sep + at least one row");
        assert!(lines[0].contains("Name"));
        assert!(lines[0].contains("Port"));
        // Separator line should be dashes only (and spaces).
        assert!(
            lines[1].chars().all(|c| c == '-' || c == ' '),
            "sep: {}",
            lines[1]
        );
    }

    #[test]
    fn format_bytes_gib() {
        let s = format_bytes(2 * 1024 * 1024 * 1024);
        assert!(s.starts_with("2.0 GiB"), "got: {s}");
        assert!(s.contains("bytes"));
    }

    #[test]
    fn format_bytes_mib() {
        let s = format_bytes(1_503_232);
        assert!(s.contains("MiB"), "got: {s}");
        assert!(s.contains("1503232 bytes"), "got: {s}");
    }

    #[test]
    fn format_bytes_kib() {
        let s = format_bytes(2048);
        assert!(s.contains("KiB"), "got: {s}");
    }

    #[test]
    fn format_bytes_raw() {
        let s = format_bytes(512);
        assert_eq!(s, "512 bytes");
    }
}
