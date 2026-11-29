//! The Tier-A native Rust lint scanner (`docs/reference/native-lints.md`).
//!
//! `dreamvm check --lint [PATH..]` runs it over a crate; bare `dreamvm check`
//! runs it over the project's Rust sources, and `dreamvm build` runs it over
//! the native crates its manifest names (warn-only). All share `scan.rs` (the
//! syn rules) and `catalog.rs` (the stable DVM-L0xx IDs and explain pages).
//! Warn-by-default; `--deny-lints` turns findings into a nonzero exit for CI;
//! `--advisory` opts in the allow-by-default lints.

mod catalog;
mod scan;

use scan::Finding;

use std::path::{Path, PathBuf};

use catalog::{DefaultLevel, Tier};

use crate::EXIT_SUCCESS;

/// Exit 1: `--deny-lints` was set and at least one finding survived. Mirrors
/// clippy's deny exit; distinct from a usage error (2).
const EXIT_LINT_DENIED: u8 = 1;

/// The explain page for a lint ID or slug (`DVM-L001`, `l1`,
/// `blocking-call-in-fiber`), or `None` for an unknown lint.
pub(crate) fn explain(query: &str) -> Option<String> {
    catalog::find(query).map(catalog::render_explain)
}

/// Scan `paths`, print parse problems and findings to stderr, and return the
/// exit status (`1` when `deny` is set and a finding survives).
pub(crate) fn lint_paths(paths: &[PathBuf], advisory: bool, deny: bool) -> u8 {
    let report = scan_paths(paths, advisory);
    for (file, err) in &report.parse_errors {
        // A file that does not parse is surfaced, not silently dropped, but it
        // does not fail the run: it is the author's problem to see, not a lint verdict.
        eprintln!(
            "dreamvm check --lint: skipped {} (parse error: {err})",
            file.display()
        );
    }
    print_findings(&report.findings, deny);
    exit_code(&report.findings, deny)
}

/// The exit code for a finished lint run: deny + any surviving finding is a
/// nonzero (CI) failure; otherwise success. Factored out so the decision is
/// unit-testable without building the binary.
fn exit_code(findings: &[Finding], deny: bool) -> u8 {
    if deny && !findings.is_empty() {
        EXIT_LINT_DENIED
    } else {
        EXIT_SUCCESS
    }
}

/// The result of scanning a set of paths: the surviving findings (advisory
/// lints already filtered per the flag) and any files that would not parse.
pub(crate) struct ScanReport {
    pub findings: Vec<Finding>,
    pub parse_errors: Vec<(PathBuf, String)>,
}

/// Scan `paths` (files or directories) and return the findings that survive
/// the advisory filter, plus any parse errors.
pub(crate) fn scan_paths(paths: &[PathBuf], advisory: bool) -> ScanReport {
    let mut files = Vec::new();
    for p in paths {
        collect_rs_files(p, &mut files);
    }
    files.sort();
    files.dedup();

    let mut findings = Vec::new();
    let mut parse_errors = Vec::new();
    for file in &files {
        let src = match std::fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                parse_errors.push((file.clone(), e.to_string()));
                continue;
            }
        };
        match scan::scan_file(file, &src) {
            Ok(fs) => findings.extend(fs),
            Err(e) => parse_errors.push((file.clone(), e.to_string())),
        }
    }

    // Drop advisory (allow-by-default) findings unless opted in. Everything
    // else is warn-by-default and shown.
    findings.retain(|f| advisory || !is_advisory(f.lint_id));
    findings.sort_by(|a, b| {
        (a.file.as_path(), a.line, a.col, a.lint_id).cmp(&(
            b.file.as_path(),
            b.line,
            b.col,
            b.lint_id,
        ))
    });
    ScanReport {
        findings,
        parse_errors,
    }
}

fn is_advisory(lint_id: &str) -> bool {
    catalog::find(lint_id).is_some_and(|d| d.default == DefaultLevel::Advisory)
}

/// Print findings in `file:line:col: sev [ID] slug: detail` form, then a
/// one-line summary. `deny` promotes the severity word to `error`.
fn print_findings(findings: &[Finding], deny: bool) {
    let sev = if deny { "error" } else { "warning" };
    for f in findings {
        let def = catalog::find(f.lint_id);
        let slug = def.map(|d| d.slug).unwrap_or("");
        let blessed = def.map(|d| d.blessed).unwrap_or("");
        eprintln!(
            "{}:{}:{}: {sev} [{}] {slug}: {}",
            f.file.display(),
            f.line,
            f.col,
            f.lint_id,
            f.message,
        );
        if !blessed.is_empty() {
            eprintln!("    = blessed: {blessed}");
            eprintln!("    = explain: dreamvm check --explain {}", f.lint_id);
        }
    }
    if findings.is_empty() {
        eprintln!("dreamvm check --lint: no findings");
    } else {
        eprintln!(
            "dreamvm check --lint: {} {}{}",
            findings.len(),
            if deny { "error" } else { "warning" },
            if findings.len() == 1 { "" } else { "s" },
        );
    }
}

/// The `dreamvm build` warn hook: scan each manifest-named native crate's
/// source tree and print any findings as warnings. Never fails the build and
/// never runs advisory lints -- an operator cannot fix a third-party crate, so
/// this is signal ("this native crate holds the API wrong"), not a gate.
pub(crate) fn build_warn_scan(native_src_dirs: &[(String, PathBuf)]) {
    for (name, dir) in native_src_dirs {
        let report = scan_paths(std::slice::from_ref(dir), false);
        if report.findings.is_empty() {
            continue;
        }
        eprintln!(
            "dreamvm build: {} finding(s) in native crate `{name}` (warnings; see `dreamvm check --explain`):",
            report.findings.len()
        );
        print_findings(&report.findings, false);
    }
}

/// Recursively collect `.rs` files under `path` (or `path` itself if it is a
/// `.rs` file). Skips build output, VCS, and hidden directories.
fn collect_rs_files(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_file() {
        if path.extension().is_some_and(|e| e == "rs") {
            out.push(path.to_path_buf());
        }
        return;
    }
    let entries = match std::fs::read_dir(path) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if p.is_dir() {
            if name == "target" || name == ".git" || name.starts_with('.') {
                continue;
            }
            collect_rs_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
}

/// Render the `--list-lints` catalog table.
pub(crate) fn render_catalog() -> String {
    let mut s = String::from("DVM lint catalog (docs/reference/native-lints.md)\n\n");
    for d in catalog::CATALOG {
        let tier = match d.tier {
            Tier::A => "A",
            Tier::B => "B",
        };
        let default = match d.default {
            DefaultLevel::Warn => "warn",
            DefaultLevel::Advisory => "advisory",
        };
        s.push_str(&format!(
            "{}  [{tier}/{default:<8}] {:<28} {}\n",
            d.id, d.slug, d.title
        ));
    }
    s.push_str("\n`dreamvm check --explain <ID>` for any entry. Tier-B lints are cataloged\n");
    s.push_str("(stable IDs, explain pages) but not emitted by the Tier-A scanner.\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deny_with_findings_exits_nonzero() {
        let f = vec![Finding {
            lint_id: "DVM-L010",
            file: PathBuf::from("x.rs"),
            line: 1,
            col: 1,
            message: "panic!".into(),
        }];
        // Warn mode never fails.
        assert_eq!(exit_code(&f, false), EXIT_SUCCESS);
        // Deny + a finding fails.
        assert_eq!(exit_code(&f, true), EXIT_LINT_DENIED);
        // Deny + no findings passes.
        assert_eq!(exit_code(&[], true), EXIT_SUCCESS);
    }

    #[test]
    fn advisory_findings_are_filtered_unless_opted_in() {
        let dir = tempfile::tempdir().unwrap();
        // L032 is advisory: an eval-backed #[import] called inside a loop.
        let src = r#"
            #[import]
            fn lookup(_k: u32) -> u32 { 0 }
            fn hot() {
                for k in 0..10u32 { let _ = lookup(k); }
            }
        "#;
        std::fs::write(dir.path().join("a.rs"), src).unwrap();

        let quiet = scan_paths(&[dir.path().to_path_buf()], false);
        assert!(
            !quiet.findings.iter().any(|f| f.lint_id == "DVM-L032"),
            "advisory lint must be silent by default"
        );
        let loud = scan_paths(&[dir.path().to_path_buf()], true);
        assert!(
            loud.findings.iter().any(|f| f.lint_id == "DVM-L032"),
            "--advisory must surface L032"
        );
    }

    #[test]
    fn directory_walk_skips_target_and_reads_rs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("target")).unwrap();
        std::fs::write(
            dir.path().join("target").join("junk.rs"),
            "fn drop_x(){ panic!() }",
        )
        .unwrap();
        std::fs::write(dir.path().join("keep.rs"), "fn ok() {}").unwrap();
        let mut files = Vec::new();
        collect_rs_files(dir.path(), &mut files);
        assert_eq!(files.len(), 1);
        assert!(files[0].ends_with("keep.rs"));
    }

    #[test]
    fn catalog_list_names_every_id() {
        let listed = render_catalog();
        for d in catalog::CATALOG {
            assert!(listed.contains(d.id), "list missing {}", d.id);
        }
    }

    #[test]
    fn scanner_only_emits_tier_a_lints() {
        // A kitchen-sink of footguns: whatever the scanner reports, its catalog
        // entry must be Tier A. A Tier-B lint firing here would mean a weak
        // syntactic approximation slipped in (the thing the Tier-A rules forbid).
        let dir = tempfile::tempdir().unwrap();
        let src = r#"
            struct R { env: E }
            impl Drop for R {
                fn drop(&mut self) { self.env.offload(|| {}); panic!(); }
            }
            #[bif]
            fn b(env: E) { env.call_blocking(x); let _ = std::time::Instant::now(); }
            async fn a(env: E) { env.eval_blocking(x); }
            fn spawn_it() { std::thread::spawn(|| {}); std::process::exit(1); }
            fn go() {
                ProcessSpec::fiber(|env| {
                    std::fs::read("x");
                    for _ in 0..3 { env.eval("persistent_term:put(k,v)"); }
                });
            }
        "#;
        std::fs::write(dir.path().join("k.rs"), src).unwrap();
        let report = scan_paths(&[dir.path().to_path_buf()], true);
        assert!(
            !report.findings.is_empty(),
            "the kitchen sink must fire something"
        );
        for f in &report.findings {
            let def = catalog::find(f.lint_id).expect("finding maps to a catalog entry");
            assert_eq!(def.tier, Tier::A, "{} is not Tier A but fired", f.lint_id);
        }
    }
}
