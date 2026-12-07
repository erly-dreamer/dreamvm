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

/// Exit 3 (the load-error status): the scan did not cover all of its input, so a
/// clean result cannot be trusted. It is reported when skipped inputs left no file scanned,
/// and, under `--deny-lints`, when any input was skipped.
const EXIT_LINT_INCOMPLETE: u8 = crate::EXIT_LOAD_ERROR;

/// The explain page for a lint ID or slug (`DVM-L001`, `l1`,
/// `blocking-call-in-fiber`), or `None` for an unknown lint.
pub(crate) fn explain(query: &str) -> Option<String> {
    catalog::find(query).map(catalog::render_explain)
}

/// Scan `paths`, print skipped inputs, findings and a coverage summary to stderr, and return
/// the exit status (see [`exit_code`]).
pub(crate) fn lint_paths(paths: &[PathBuf], advisory: bool, deny: bool) -> u8 {
    let report = scan_paths(paths, advisory);
    print_skipped(&report.skipped);
    print_findings(&report.findings, deny);
    print_summary(&report, deny);
    exit_code(&report, deny)
}

/// The exit code for a finished lint run, factored out so the decision is unit-testable
/// without building the binary:
///
/// * `--deny-lints` with a surviving finding: [`EXIT_LINT_DENIED`];
/// * skipped inputs left no file scanned, or `--deny-lints` with any skipped input:
///   [`EXIT_LINT_INCOMPLETE`], so an unchecked tree is never a clean pass in CI (a readable
///   tree with no Rust files skips nothing and succeeds);
/// * otherwise success. Without `--deny-lints` a partly skipped scan still succeeds; its
///   summary says the coverage was incomplete.
fn exit_code(report: &ScanReport, deny: bool) -> u8 {
    if deny && !report.findings.is_empty() {
        EXIT_LINT_DENIED
    } else if !report.skipped.is_empty() && (deny || report.scanned_files == 0) {
        EXIT_LINT_INCOMPLETE
    } else {
        EXIT_SUCCESS
    }
}

/// An input the scan could not cover, and why.
pub(crate) struct SkippedInput {
    pub path: PathBuf,
    pub reason: String,
}

/// The result of scanning a set of paths: the surviving findings (advisory
/// lints already filtered per the flag), how many files were fully scanned, and every
/// input that was not.
pub(crate) struct ScanReport {
    pub findings: Vec<Finding>,
    pub scanned_files: usize,
    pub skipped: Vec<SkippedInput>,
}

/// Scan `paths` (files or directories) and return the findings that survive
/// the advisory filter, plus the coverage of the scan.
pub(crate) fn scan_paths(paths: &[PathBuf], advisory: bool) -> ScanReport {
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    for p in paths {
        collect_rs_files(p, &mut files, &mut skipped);
    }
    files.sort();
    files.dedup();

    let mut findings = Vec::new();
    let mut scanned_files = 0;
    for file in &files {
        let src = match std::fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                skipped.push(SkippedInput {
                    path: file.clone(),
                    reason: format!("cannot read: {e}"),
                });
                continue;
            }
        };
        match scan::scan_file(file, &src) {
            Ok(fs) => {
                scanned_files += 1;
                findings.extend(fs);
            }
            Err(e) => skipped.push(SkippedInput {
                path: file.clone(),
                reason: format!("parse error: {e}"),
            }),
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
        scanned_files,
        skipped,
    }
}

fn is_advisory(lint_id: &str) -> bool {
    catalog::find(lint_id).is_some_and(|d| d.default == DefaultLevel::Advisory)
}

/// Print findings in `file:line:col: sev [ID] slug: detail` form, then a
/// one-line count. `deny` promotes the severity word to `error`.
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
    if !findings.is_empty() {
        eprintln!(
            "dreamvm check --lint: {} {sev}{}",
            findings.len(),
            if findings.len() == 1 { "" } else { "s" },
        );
    }
}

fn print_skipped(skipped: &[SkippedInput]) {
    for input in skipped {
        eprintln!(
            "dreamvm check --lint: skipped {} ({})",
            input.path.display(),
            input.reason
        );
    }
}

/// The closing line that tells a reader what a clean (or findings-only) result covered.
fn print_summary(report: &ScanReport, deny: bool) {
    let scanned = report.scanned_files;
    let skipped = report.skipped.len();
    let files = |n: usize| format!("{n} file{}", if n == 1 { "" } else { "s" });
    if skipped == 0 {
        if report.findings.is_empty() {
            eprintln!("dreamvm check --lint: no findings in {}", files(scanned));
        } else {
            eprintln!(
                "dreamvm check --lint: {} scanned, 0 skipped",
                files(scanned)
            );
        }
    } else if scanned == 0 {
        eprintln!(
            "dreamvm check --lint: no Rust source was scanned; {} skipped",
            skipped
        );
    } else {
        eprintln!(
            "dreamvm check --lint: {} scanned, {skipped} skipped; coverage is incomplete{}",
            files(scanned),
            if deny {
                " (failing under --deny-lints)"
            } else {
                ""
            },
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
        if !report.skipped.is_empty() {
            eprintln!(
                "dreamvm build: native crate `{name}`: {} input(s) could not be linted:",
                report.skipped.len()
            );
            print_skipped(&report.skipped);
        }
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
/// `.rs` file). Skips build output and hidden entries (VCS directories, editor locks). A named input that cannot
/// be read or is not Rust source, and a directory that cannot be listed, goes to
/// `skipped` instead of silently shrinking the scan.
fn collect_rs_files(path: &Path, out: &mut Vec<PathBuf>, skipped: &mut Vec<SkippedInput>) {
    let skip = |skipped: &mut Vec<SkippedInput>, path: &Path, reason: String| {
        skipped.push(SkippedInput {
            path: path.to_path_buf(),
            reason,
        });
    };
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) => return skip(skipped, path, format!("cannot read: {e}")),
    };
    if meta.is_file() {
        if path.extension().is_some_and(|e| e == "rs") {
            out.push(path.to_path_buf());
        } else {
            skip(skipped, path, "not a Rust source file (.rs)".to_owned());
        }
        return;
    }
    let entries = match std::fs::read_dir(path) {
        Ok(e) => e,
        Err(e) => return skip(skipped, path, format!("cannot list directory: {e}")),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                skip(skipped, path, format!("cannot list a directory entry: {e}"));
                continue;
            }
        };
        let p = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // Hidden entries (`.git`, editor locks such as a dangling `.#foo.rs`) are not source,
        // so they are passed over before the stat below can fail on them.
        if name.starts_with('.') {
            continue;
        }
        // `metadata` follows symlinks; a child it cannot stat is a skipped input, not a file
        // that happens not to be a directory.
        let meta = match std::fs::metadata(&p) {
            Ok(meta) => meta,
            Err(e) => {
                skip(skipped, &p, format!("cannot read: {e}"));
                continue;
            }
        };
        if meta.is_dir() {
            if name == "target" {
                continue;
            }
            collect_rs_files(&p, out, skipped);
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

    fn report(findings: usize, scanned_files: usize, skipped: usize) -> ScanReport {
        ScanReport {
            findings: (0..findings)
                .map(|_| Finding {
                    lint_id: "DVM-L010",
                    file: PathBuf::from("x.rs"),
                    line: 1,
                    col: 1,
                    message: "panic!".into(),
                })
                .collect(),
            scanned_files,
            skipped: (0..skipped)
                .map(|n| SkippedInput {
                    path: PathBuf::from(format!("skip{n}.rs")),
                    reason: "parse error".into(),
                })
                .collect(),
        }
    }

    #[test]
    fn deny_with_findings_exits_nonzero() {
        // Warn mode never fails on findings.
        assert_eq!(exit_code(&report(1, 1, 0), false), EXIT_SUCCESS);
        // Deny + a finding fails; deny + a clean, complete scan passes.
        assert_eq!(exit_code(&report(1, 1, 0), true), EXIT_LINT_DENIED);
        assert_eq!(exit_code(&report(0, 1, 0), true), EXIT_SUCCESS);
    }

    #[test]
    fn incomplete_coverage_is_never_a_clean_pass() {
        // Nothing could be scanned: a failure in either mode.
        assert_eq!(exit_code(&report(0, 0, 1), false), EXIT_LINT_INCOMPLETE);
        assert_eq!(exit_code(&report(0, 0, 1), true), EXIT_LINT_INCOMPLETE);
        // Some files scanned: warn mode passes, deny mode reports the gap distinctly.
        assert_eq!(exit_code(&report(0, 3, 1), false), EXIT_SUCCESS);
        assert_eq!(exit_code(&report(0, 3, 1), true), EXIT_LINT_INCOMPLETE);
        // A denied finding keeps its own status.
        assert_eq!(exit_code(&report(1, 3, 1), true), EXIT_LINT_DENIED);
        assert_ne!(EXIT_LINT_INCOMPLETE, EXIT_LINT_DENIED);
        // An empty but readable tree is not a skipped input.
        assert_eq!(exit_code(&report(0, 0, 0), true), EXIT_SUCCESS);
    }

    #[test]
    fn traversal_reports_unreadable_and_unsupported_inputs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ok.rs"), "fn ok() {}").unwrap();
        std::fs::write(dir.path().join("bad.rs"), "fn (").unwrap();
        let notes = dir.path().join("notes.txt");
        std::fs::write(&notes, "x").unwrap();
        let missing = dir.path().join("missing");

        let report = scan_paths(
            &[dir.path().to_path_buf(), notes.clone(), missing.clone()],
            false,
        );
        assert_eq!(report.scanned_files, 1);
        let reason = |path: &Path| {
            report
                .skipped
                .iter()
                .find(|s| s.path == path)
                .unwrap_or_else(|| panic!("{} not reported", path.display()))
                .reason
                .as_str()
        };
        assert!(reason(&dir.path().join("bad.rs")).starts_with("parse error"));
        assert!(reason(&notes).contains("not a Rust source file"));
        assert!(reason(&missing).starts_with("cannot read"));
        assert_eq!(report.skipped.len(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn unlistable_directories_and_dangling_children_are_skipped_inputs() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();

        // A child that cannot be statted (here a dangling link, whatever its name) is reported
        // rather than treated as a non-directory.
        std::os::unix::fs::symlink(dir.path().join("nowhere"), dir.path().join("dangling"))
            .unwrap();
        let mut files = Vec::new();
        let mut skipped = Vec::new();
        collect_rs_files(dir.path(), &mut files, &mut skipped);
        assert!(files.is_empty());
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].path.ends_with("dangling"));
        assert!(skipped[0].reason.starts_with("cannot read"));

        // A hidden entry is passed over before it is statted: a dangling editor lock is no input.
        std::os::unix::fs::symlink(dir.path().join("nowhere"), dir.path().join(".#edited.rs"))
            .unwrap();
        let mut files = Vec::new();
        let mut skipped = Vec::new();
        collect_rs_files(dir.path(), &mut files, &mut skipped);
        assert_eq!(skipped.len(), 1, "only `dangling` is an input");

        // A directory that cannot be listed is a skipped input, not an empty tree.
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::read_dir(&locked).is_err();
        let mut files = Vec::new();
        let mut skipped = Vec::new();
        collect_rs_files(&locked, &mut files, &mut skipped);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if unreadable {
            assert_eq!(skipped.len(), 1);
            assert!(skipped[0].reason.starts_with("cannot list directory"));
        }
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
        let mut skipped = Vec::new();
        collect_rs_files(dir.path(), &mut files, &mut skipped);
        assert!(skipped.is_empty());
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
