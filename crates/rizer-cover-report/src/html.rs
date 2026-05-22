//! HTML summary renderer.
//!
//! Produces a self-contained (no external CSS/JS references) summary page
//! with a per-file table (file, lines found/hit/%, functions hit/%, branches
//! hit/% when present) and an overall totals row.
//!
//! All user-supplied strings (file names, module names) are HTML-escaped.
//! No annotated-source view: that requires access to source files, which a
//! pure coverage-data consumer does not have. See scope doc for the deferral.

use std::fmt::Write as FmtWrite;

use crate::model::CoverageReport;

/// Render `report` as a self-contained HTML summary string.
pub fn to_html(report: &CoverageReport) -> String {
    let has_branches = report.files.iter().any(|f| !f.branches.is_empty());

    let mut out = String::with_capacity(estimate_capacity(report));

    out.push_str(
        "<!DOCTYPE html>\n\
         <html lang=\"en\">\n\
         <head>\n\
         <meta charset=\"UTF-8\">\n\
         <title>Coverage Report</title>\n\
         <style>\n\
         body { font-family: monospace; margin: 2em; }\n\
         table { border-collapse: collapse; width: 100%; }\n\
         th, td { border: 1px solid #ccc; padding: 4px 8px; text-align: right; }\n\
         th { background: #eee; }\n\
         td.name { text-align: left; }\n\
         tr.total { font-weight: bold; background: #f8f8f8; }\n\
         </style>\n\
         </head>\n\
         <body>\n\
         <h1>Coverage Summary</h1>\n\
         <table>\n\
         <thead><tr>\n\
         <th>File</th>\n\
         <th>Lines&nbsp;Found</th>\n\
         <th>Lines&nbsp;Hit</th>\n\
         <th>Line&nbsp;%</th>\n\
         <th>Functions&nbsp;Found</th>\n\
         <th>Functions&nbsp;Hit</th>\n\
         <th>Function&nbsp;%</th>\n",
    );

    if has_branches {
        out.push_str(
            "<th>Branches&nbsp;Found</th>\n\
             <th>Branches&nbsp;Hit</th>\n\
             <th>Branch&nbsp;%</th>\n",
        );
    }

    out.push_str("</tr></thead>\n<tbody>\n");

    // Per-file rows.
    let mut total_lf = 0usize;
    let mut total_lh = 0usize;
    let mut total_fnf = 0usize;
    let mut total_fnh = 0usize;
    let mut total_brf = 0usize;
    let mut total_brh = 0usize;

    for file in &report.files {
        let lf = file.lines.len();
        let lh = file.lines.iter().filter(|lc| lc.count > 0).count();
        let fnf = file.functions.len();
        let fnh = file.functions.iter().filter(|f| f.count > 0).count();
        let brf = file.branches.len();
        let brh = file.branches.iter().filter(|bc| bc.taken > 0).count();

        total_lf += lf;
        total_lh += lh;
        total_fnf += fnf;
        total_fnh += fnh;
        total_brf += brf;
        total_brh += brh;

        render_row(
            &mut out,
            &file.name,
            lf,
            lh,
            fnf,
            fnh,
            brf,
            brh,
            has_branches,
        );
    }

    // Totals row.
    out.push_str("<tr class=\"total\">\n");
    out.push_str("<td class=\"name\">TOTAL</td>\n");
    render_count_cells(&mut out, total_lf, total_lh);
    render_count_cells(&mut out, total_fnf, total_fnh);
    if has_branches {
        render_count_cells(&mut out, total_brf, total_brh);
    }
    out.push_str("</tr>\n");

    out.push_str("</tbody>\n</table>\n</body>\n</html>\n");
    out
}

// Nine arguments: the alternative (a struct) would obscure a one-site, two-
// line call that reads cleanly as positional counts. The suppress is local.
#[allow(clippy::too_many_arguments)]
fn render_row(
    out: &mut String,
    name: &str,
    lf: usize,
    lh: usize,
    fnf: usize,
    fnh: usize,
    brf: usize,
    brh: usize,
    has_branches: bool,
) {
    out.push_str("<tr>\n");
    let _ = writeln!(out, "<td class=\"name\">{}</td>", html_escape(name));
    render_count_cells(out, lf, lh);
    render_count_cells(out, fnf, fnh);
    if has_branches {
        render_count_cells(out, brf, brh);
    }
    out.push_str("</tr>\n");
}

fn render_count_cells(out: &mut String, found: usize, hit: usize) {
    let pct = if found == 0 {
        0.0
    } else {
        hit as f64 / found as f64 * 100.0
    };
    let _ = writeln!(out, "<td>{found}</td><td>{hit}</td><td>{pct:.1}%</td>");
}

// ---------------------------------------------------------------------------
// HTML escaping
// ---------------------------------------------------------------------------

/// Escape HTML special characters (`& < > " '`) for use in text content and
/// attribute values.
fn html_escape(s: &str) -> impl std::fmt::Display + '_ {
    HtmlEscape(s)
}

struct HtmlEscape<'a>(&'a str);

impl std::fmt::Display for HtmlEscape<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for ch in self.0.chars() {
            match ch {
                '&' => f.write_str("&amp;")?,
                '<' => f.write_str("&lt;")?,
                '>' => f.write_str("&gt;")?,
                '"' => f.write_str("&quot;")?,
                '\'' => f.write_str("&#39;")?,
                c => f.write_char(c)?,
            }
        }
        Ok(())
    }
}

fn estimate_capacity(report: &CoverageReport) -> usize {
    // Header + per-file rows + footer.
    2000 + report.files.len() * 300
}
