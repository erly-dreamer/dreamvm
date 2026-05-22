//! Coveralls JSON renderer.
//!
//! Format reference: coveralls.io JSON API `source_files`.
//!
//! Output shape:
//!   {
//!     "source_files": [
//!       {
//!         "name": "<path-or-module-name>",
//!         "coverage": [null | count, ...],  // dense 1-based, null = not instrumented
//!         "branches": [line, block, branch, taken, ...]  // flattened quads
//!       }
//!     ]
//!   }
//!
//! `source_digest` is omitted: no source text is available (it is optional
//! in the API). Lines not instrumented are `null` (JSON null / Rust `None`).
//! The output must round-trip through `serde_json`.

use serde::Serialize;

use crate::model::{CoverageReport, FileCoverage};

// ---------------------------------------------------------------------------
// Serde types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct CoverallsReport<'a> {
    source_files: Vec<SourceFile<'a>>,
}

#[derive(Serialize)]
struct SourceFile<'a> {
    name: &'a str,
    coverage: Vec<Option<u64>>,
    branches: Vec<u32>,
}

// ---------------------------------------------------------------------------
// Renderer
// ---------------------------------------------------------------------------

/// Render `report` as a Coveralls JSON string.
pub fn to_coveralls(report: &CoverageReport) -> String {
    let source_files: Vec<SourceFile<'_>> = report.files.iter().map(build_source_file).collect();
    let payload = CoverallsReport { source_files };
    // serde_json::to_string on these well-typed structures cannot fail.
    serde_json::to_string(&payload).expect("CoverallsReport serializes to JSON")
}

fn build_source_file(file: &FileCoverage) -> SourceFile<'_> {
    // Build a dense coverage array from line 1 to the max instrumented line.
    // Lines not in `file.lines` are null (None); lines in `file.lines` carry
    // their count (Some(count)).
    let coverage = if file.lines.is_empty() {
        Vec::new()
    } else {
        let max_line = file.lines.iter().map(|lc| lc.line).max().unwrap_or(0);
        let mut cov: Vec<Option<u64>> = vec![None; max_line as usize];
        for lc in &file.lines {
            // line is 1-based; index = line - 1.
            if lc.line > 0 && (lc.line as usize) <= cov.len() {
                cov[(lc.line - 1) as usize] = Some(lc.count);
            }
        }
        cov
    };

    // Flatten branch quads: [line, block, branch, taken, ...].
    let branches: Vec<u32> = file
        .branches
        .iter()
        .flat_map(|bc| {
            [
                bc.line,
                bc.block,
                bc.branch,
                // taken is u64; truncate to u32 for the Coveralls wire format.
                // The spec uses u32 for taken in the branches array. Very large
                // counts are clamped to u32::MAX.
                bc.taken.min(u64::from(u32::MAX)) as u32,
            ]
        })
        .collect();

    SourceFile {
        name: &file.name,
        coverage,
        branches,
    }
}
