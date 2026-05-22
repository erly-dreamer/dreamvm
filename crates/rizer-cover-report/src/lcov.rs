//! lcov tracefile renderer.
//!
//! Format reference: `geninfo(1)` / lcov tracefile format.
//!
//! Per file:
//!   TN:<test-name>          (empty test name)
//!   SF:<source-path>
//!   FN:<line>,<name>/<arity>    (one per function)
//!   FNDA:<count>,<name>/<arity> (one per function)
//!   FNF:<total>
//!   FNH:<hit-count>
//!   DA:<line>,<count>           (one per instrumented line, ascending)
//!   LF:<total-lines>
//!   LH:<hit-lines>
//!   BRDA:<line>,<block>,<branch>,<taken|->  (one per branch arm)
//!   BRF:<total-branches>
//!   BRH:<hit-branches>
//!   end_of_record
//!
//! Function names are rendered as `name/arity` (Erlang convention;
//! deliberate divergence from C-name lcov, documented in scope doc).
//! Lines are emitted in ascending order. `BRDA` uses `-` for taken=0
//! (not taken) and the count for taken>0, following geninfo convention.

use std::fmt::Write as FmtWrite;

use crate::model::{CoverageReport, FileCoverage};

/// Render `report` as an lcov tracefile.
pub fn to_lcov(report: &CoverageReport) -> String {
    let mut out = String::with_capacity(estimate_lcov_capacity(report));

    for file in &report.files {
        render_file(&mut out, file);
    }

    out
}

fn render_file(out: &mut String, file: &FileCoverage) {
    out.push_str("TN:\n");
    out.push_str("SF:");
    out.push_str(&file.name);
    out.push('\n');

    // FN / FNDA lines.
    for f in &file.functions {
        let _ = writeln!(out, "FN:{},{}/{}", f.line, f.name.as_str(), f.arity);
    }
    for f in &file.functions {
        let _ = writeln!(out, "FNDA:{},{}/{}", f.count, f.name.as_str(), f.arity);
    }

    let fnf = file.functions.len();
    let fnh = file.functions.iter().filter(|f| f.count > 0).count();
    let _ = writeln!(out, "FNF:{fnf}");
    let _ = writeln!(out, "FNH:{fnh}");

    // DA lines -- already in ascending order from the adapter.
    for lc in &file.lines {
        let _ = writeln!(out, "DA:{},{}", lc.line, lc.count);
    }

    let lf = file.lines.len();
    let lh = file.lines.iter().filter(|lc| lc.count > 0).count();
    let _ = writeln!(out, "LF:{lf}");
    let _ = writeln!(out, "LH:{lh}");

    // BRDA lines.
    for bc in &file.branches {
        if bc.taken == 0 {
            let _ = writeln!(out, "BRDA:{},{},{},-", bc.line, bc.block, bc.branch);
        } else {
            let _ = writeln!(
                out,
                "BRDA:{},{},{},{}",
                bc.line, bc.block, bc.branch, bc.taken
            );
        }
    }

    let brf = file.branches.len();
    let brh = file.branches.iter().filter(|bc| bc.taken > 0).count();
    let _ = writeln!(out, "BRF:{brf}");
    let _ = writeln!(out, "BRH:{brh}");
    out.push_str("end_of_record\n");
}

fn estimate_lcov_capacity(report: &CoverageReport) -> usize {
    report
        .files
        .iter()
        .map(|f| 50 + f.name.len() + f.lines.len() * 20 + f.functions.len() * 60)
        .sum::<usize>()
        .max(64)
}
