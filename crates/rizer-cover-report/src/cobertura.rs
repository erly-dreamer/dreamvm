//! Cobertura XML renderer.
//!
//! Format reference: Cobertura `coverage-04.dtd`.
//!
//! Structure:
//!   <coverage line-rate=.. branch-rate=.. lines-covered=.. lines-valid=..>
//!     <packages>
//!       <package name="" ...>
//!         <classes>
//!           <class filename=.. name=..>
//!             <lines>
//!               <line number= hits= branch=/>
//!             </lines>
//!           </class>
//!         </classes>
//!       </package>
//!     </packages>
//!   </coverage>
//!
//! Rates: covered/valid (0.0 when valid=0).
//! XML special characters (`& < > " '`) are escaped in all attribute values.

use std::fmt::Write as FmtWrite;

use crate::model::{CoverageReport, FileCoverage};

/// Render `report` as a Cobertura XML string.
pub fn to_cobertura(report: &CoverageReport) -> String {
    // Compute workspace-level totals for the top-level <coverage> element.
    let total_lines: usize = report.files.iter().map(|f| f.lines.len()).sum();
    let covered_lines: usize = report
        .files
        .iter()
        .flat_map(|f| f.lines.iter())
        .filter(|lc| lc.count > 0)
        .count();
    let total_branches: usize = report.files.iter().map(|f| f.branches.len()).sum();
    let covered_branches: usize = report
        .files
        .iter()
        .flat_map(|f| f.branches.iter())
        .filter(|bc| bc.taken > 0)
        .count();

    let line_rate = rate(covered_lines, total_lines);
    let branch_rate = rate(covered_branches, total_branches);

    let mut out = String::with_capacity(estimate_capacity(report));
    // `version` and `timestamp` are `#REQUIRED` by coverage-04.dtd. Both are
    // fixed (version "0", timestamp "0") so output is deterministic for
    // golden comparison; the timestamp carries no information consumers act on.
    let _ = write!(
        out,
        "<?xml version=\"1.0\" ?>\n\
         <coverage line-rate=\"{line_rate:.4}\" branch-rate=\"{branch_rate:.4}\" \
         lines-covered=\"{covered_lines}\" lines-valid=\"{total_lines}\" \
         branches-covered=\"{covered_branches}\" branches-valid=\"{total_branches}\" \
         version=\"0\" timestamp=\"0\">\n\
         \t<packages>\n\
         \t\t<package name=\"\" line-rate=\"{line_rate:.4}\" branch-rate=\"{branch_rate:.4}\">\n\
         \t\t\t<classes>\n"
    );

    for file in &report.files {
        render_class(&mut out, file);
    }

    out.push_str("\t\t\t</classes>\n\t\t</package>\n\t</packages>\n</coverage>\n");
    out
}

fn render_class(out: &mut String, file: &FileCoverage) {
    let file_lines = file.lines.len();
    let file_covered = file.lines.iter().filter(|lc| lc.count > 0).count();
    let file_branches = file.branches.len();
    let file_covered_branches = file.branches.iter().filter(|bc| bc.taken > 0).count();
    let lr = rate(file_covered, file_lines);
    let br = rate(file_covered_branches, file_branches);

    let _ = write!(
        out,
        "\t\t\t\t<class filename=\"{}\" name=\"{}\" \
         line-rate=\"{lr:.4}\" branch-rate=\"{br:.4}\">\n\
         \t\t\t\t\t<lines>\n",
        xml_attr(&file.name),
        xml_attr(file.module.as_str())
    );

    // Aggregate branch arms per source line: (covered arms, total arms).
    // A line is a branch point only if it actually has branch arms; only
    // those lines get branch="true" + condition-coverage (the DTD/consumers
    // expect the attribute whenever branch="true").
    //
    // Prefer `bc.total` (from BranchLabel::Clause::total) as the denominator
    // because it reflects what the instrumentation declared. Fall back to
    // arm-counting only when total is zero (defensive; not a realistic value
    // from OTP instrumentation -- the cover-types contract is that total is
    // populated for all Clause arms).
    let mut per_line: std::collections::BTreeMap<u32, (u32, u32)> =
        std::collections::BTreeMap::new();
    for bc in &file.branches {
        let e = per_line.entry(bc.line).or_insert((0, 0));
        if bc.total > 0 {
            // total is declared: use it directly and track covered arms.
            // Avoid double-counting total if multiple arms share the same line
            // entry; total is the same for all arms in a node, so set rather
            // than add only when it would increase (max is safe here).
            e.1 = e.1.max(bc.total);
        } else {
            // Legacy / zero total: fall back to counting arms encountered.
            e.1 += 1;
        }
        if bc.taken > 0 {
            e.0 += 1;
        }
    }

    for lc in &file.lines {
        match per_line.get(&lc.line) {
            Some(&(covered, total)) => {
                let pct = if total == 0 { 0 } else { covered * 100 / total };
                let _ = writeln!(
                    out,
                    "\t\t\t\t\t\t<line number=\"{}\" hits=\"{}\" branch=\"true\" \
                     condition-coverage=\"{pct}% ({covered}/{total})\"/>",
                    lc.line, lc.count
                );
            }
            None => {
                let _ = writeln!(
                    out,
                    "\t\t\t\t\t\t<line number=\"{}\" hits=\"{}\" branch=\"false\"/>",
                    lc.line, lc.count
                );
            }
        }
    }

    out.push_str("\t\t\t\t\t</lines>\n\t\t\t\t</class>\n");
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Rate as f64: covered/valid, or 0.0 when valid == 0.
fn rate(covered: usize, valid: usize) -> f64 {
    if valid == 0 {
        0.0
    } else {
        covered as f64 / valid as f64
    }
}

/// Escape the five XML special characters that must be escaped in attribute
/// values: `& < > " '`.
fn xml_attr(s: &str) -> impl std::fmt::Display + '_ {
    XmlAttr(s)
}

struct XmlAttr<'a>(&'a str);

impl std::fmt::Display for XmlAttr<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for ch in self.0.chars() {
            match ch {
                '&' => f.write_str("&amp;")?,
                '<' => f.write_str("&lt;")?,
                '>' => f.write_str("&gt;")?,
                '"' => f.write_str("&quot;")?,
                '\'' => f.write_str("&apos;")?,
                c => f.write_char(c)?,
            }
        }
        Ok(())
    }
}

fn estimate_capacity(report: &CoverageReport) -> usize {
    200 + report
        .files
        .iter()
        .map(|f| 200 + f.name.len() + f.lines.len() * 60)
        .sum::<usize>()
}
