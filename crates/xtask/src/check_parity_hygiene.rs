//! `cargo xtask check-parity-hygiene`: mechanical anti-drift guard preventing
//! ERTS internal mirroring, over-pinned differential test assertions, and
//! retired legacy architecture references from creeping back into DREAM.
//!
//! ## Three scan passes
//!
//! 1. **Code surface (`crates/*/src/**/*.rs`, excluding `crates/xtask/`):**
//!    flags non-comment Rust code referencing Bucket-3 ERTS-costume symbols
//!    (`OtpExtent`, `otp_extent`, `otp_extra_words`, `place_message_as_otp`,
//!    `LayoutRecount`, `OTP_BOOT_ATOMS`, `otp_map_hash`,
//!    `small_result_out_of_range`, `PaidWork`, `yielding_paid`,
//!    `term_to_binary_units`, `from_list_tenths_per_pair`,
//!    `TAIL_BIF_RETURNED`, `stops_before_bif_body`, `pdict_words`,
//!    `otp_signal_count`, `AvlShape`, `ets_tree`).
//! 2. **Test oracles (`crates/*/tests/**/*.rs`):**
//!    flags test files pinning unspecified ERTS internals (`term_to_binary_trap`,
//!    `binary_to_term_trap`, `bif_return_trap`, `merge_trap`,
//!    `test_long_gc_sleep`, `flag_bit_values_match_otp`, `otp_extent`,
//!    `gc_cost`, `sequence_boxing_boundaries_match_otp`,
//!    `rebuilt_integer_boxing_identity_matches_otp`, `erts_debug:map_info`)
//!    unless a line carries `// parity-hygiene: ok (<reason>)`.
//! 3. **Active documentation (`CLAUDE.md`, `docs/{stewardship,process,plans,crates}/**/*.md`,
//!    `docs/perf/inside-out-optimization-map.md`, `docs/reference/otp-parity-gaps.md`):**
//!    flags prohibited drift phrases (`exact OTP reductions`, `exact BEAM behavior`),
//!    local user paths (`/home/`, `/Users/`, `dreamvm-docs`), and retired Wave-6
//!    crate/type names (`dreamvm-sched`, `dreamvm_sched`, `dreamvm-interp`,
//!    `dreamvm-term`, `dreamvm-bif-traits`, `RegionSetOwner`,
//!    `NifCallTermDocument`, `DREAMVM_ENGINE=core`) on lines that do not mark
//!    them as retired/deleted/superseded/former.
//!
//! ## Shrink-only baseline
//!
//! `crates/xtask/parity-hygiene-baseline.txt` lists tracked files still carrying
//! transitional debt as `<path> # <reason>`. Like `doc-style-baseline.txt` and
//! `doc-links-baseline.txt`, the ledger only shrinks: cleaning a listed file
//! fails the check until its baseline line is removed, and any new unlisted
//! offender fails immediately.

use crate::workspace::workspace_root;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

const BASELINE: &str = "crates/xtask/parity-hygiene-baseline.txt";

const CODE_TOKENS: &[&str] = &[
    "OtpExtent",
    "otp_extent",
    "otp_extra_words",
    "place_message_as_otp",
    "LayoutRecount",
    "OTP_BOOT_ATOMS",
    "otp_map_hash",
    "small_result_out_of_range",
    "PaidWork",
    "yielding_paid",
    "term_to_binary_units",
    "from_list_tenths_per_pair",
    "TAIL_BIF_RETURNED",
    "stops_before_bif_body",
    "pdict_words",
    "otp_signal_count",
    "AvlShape",
    "ets_tree",
];

const TEST_TOKENS: &[&str] = &[
    "term_to_binary_trap",
    "binary_to_term_trap",
    "bif_return_trap",
    "merge_trap",
    "test_long_gc_sleep",
    "flag_bit_values_match_otp",
    "otp_extent",
    "gc_cost",
    "sequence_boxing_boundaries_match_otp",
    "rebuilt_integer_boxing_identity_matches_otp",
    "erts_debug:map_info",
];

const DOC_DRIFT_PHRASES: &[&str] = &[
    "exact OTP reductions",
    "exact BEAM behavior",
    "/home/",
    "/Users/",
    "dreamvm-docs",
];

const DOC_RETIRED_TOKENS: &[&str] = &[
    "dreamvm-sched",
    "dreamvm_sched",
    "dreamvm-interp",
    "dreamvm-term",
    "dreamvm-bif-traits",
    "RegionSetOwner",
    "NifCallTermDocument",
    "DREAMVM_ENGINE=core",
];

#[derive(Debug, PartialEq, Eq)]
pub struct Hit {
    pub line: usize,
    pub token: &'static str,
}

/// Entry point for `cargo xtask check-parity-hygiene [--write-baseline]`.
pub fn cmd_check_parity_hygiene(write_baseline: bool) -> Result<(), String> {
    let root = workspace_root()?;
    let files = tracked_files(&root)?;
    let mut offenders: BTreeMap<String, Vec<Hit>> = BTreeMap::new();

    for rel in &files {
        let Some(kind) = classify_path(rel) else {
            continue;
        };
        let path = root.join(rel);
        if std::fs::symlink_metadata(&path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
            || !path.is_file()
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let hits = match kind {
            ScanKind::Code => scan_code(&text),
            ScanKind::Test => scan_test(&text),
            ScanKind::Doc => scan_doc(&text),
        };
        if !hits.is_empty() {
            offenders.insert(rel.clone(), hits);
        }
    }

    if write_baseline {
        write_baseline_file(&root, &offenders)?;
        println!(
            "check-parity-hygiene: wrote {} entries to {BASELINE}",
            offenders.len()
        );
        return Ok(());
    }

    let baseline = read_baseline(&root)?;
    let mut errors: Vec<String> = Vec::new();

    for (rel, hits) in &offenders {
        if baseline.contains_key(rel) {
            continue;
        }
        for hit in hits {
            errors.push(format!(
                "{rel}:{}: forbidden parity-drift or retired token `{}`",
                hit.line, hit.token
            ));
        }
    }

    for (rel, reason) in &baseline {
        if !offenders.contains_key(rel) {
            errors.push(format!(
                "{BASELINE}: `{rel}` is clean now, so delete its line (carried as: {reason})"
            ));
        }
    }

    if errors.is_empty() {
        println!(
            "check-parity-hygiene: {} files scanned, {} transitional files carried in the baseline",
            files.len(),
            baseline.len()
        );
        return Ok(());
    }

    let mut msg = String::from(
        "check-parity-hygiene: ERTS-costume, over-pinned test, or retired-authority drift detected.\n\
         See CLAUDE.md and docs/stewardship/{beam-compatibility,test-discipline}.md.\n\n",
    );
    for e in &errors {
        msg.push_str("  - ");
        msg.push_str(e);
        msg.push('\n');
    }
    Err(msg)
}

#[derive(Clone, Copy)]
enum ScanKind {
    Code,
    Test,
    Doc,
}

fn classify_path(rel: &str) -> Option<ScanKind> {
    if rel.starts_with("crates/") && !rel.starts_with("crates/xtask/") && rel.ends_with(".rs") {
        if rel.contains("/src/") {
            return Some(ScanKind::Code);
        }
        if rel.contains("/tests/") {
            return Some(ScanKind::Test);
        }
    }
    if rel == "docs/crates/xtask.md" {
        return None;
    }
    if rel == "CLAUDE.md"
        || rel == "docs/perf/inside-out-optimization-map.md"
        || rel == "docs/reference/otp-parity-gaps.md"
        || ((rel.starts_with("docs/stewardship/")
            || rel.starts_with("docs/process/")
            || rel.starts_with("docs/plans/")
            || rel.starts_with("docs/crates/"))
            && rel.ends_with(".md"))
    {
        return Some(ScanKind::Doc);
    }
    None
}

pub fn scan_code(text: &str) -> Vec<Hit> {
    let mut hits = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        if raw_line.contains("parity-hygiene: ok") {
            continue;
        }
        let code = raw_line.split("//").next().unwrap_or("");
        if code.trim().is_empty() {
            continue;
        }
        for &tok in CODE_TOKENS {
            if contains_ident_or_substr(code, tok) {
                hits.push(Hit {
                    line: idx + 1,
                    token: tok,
                });
            }
        }
    }
    hits
}

pub fn scan_test(text: &str) -> Vec<Hit> {
    if text.contains("// parity-hygiene: file-ok") {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        if raw_line.contains("parity-hygiene: ok") {
            continue;
        }
        let code = raw_line.split("//").next().unwrap_or("");
        if code.trim().is_empty() {
            continue;
        }
        for &tok in TEST_TOKENS {
            if code.contains(tok) {
                hits.push(Hit {
                    line: idx + 1,
                    token: tok,
                });
            }
        }
    }
    hits
}

pub fn scan_doc(text: &str) -> Vec<Hit> {
    let mut hits = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        for &phrase in DOC_DRIFT_PHRASES {
            if line.contains(phrase) {
                hits.push(Hit {
                    line: idx + 1,
                    token: phrase,
                });
            }
        }
        let lower = line.to_ascii_lowercase();
        let marks_historical = lower.contains("retire")
            || lower.contains("delet")
            || lower.contains("supersed")
            || lower.contains("former")
            || lower.contains("removed");
        if !marks_historical {
            for &tok in DOC_RETIRED_TOKENS {
                if line.contains(tok) {
                    hits.push(Hit {
                        line: idx + 1,
                        token: tok,
                    });
                }
            }
        }
    }
    hits
}

fn contains_ident_or_substr(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let nbytes = needle.as_bytes();
    if nbytes.is_empty() || nbytes.len() > bytes.len() {
        return false;
    }
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut pos = 0;
    while let Some(rel) = haystack[pos..].find(needle) {
        let start = pos + rel;
        let end = start + nbytes.len();
        let before_ok = start == 0 || !is_ident(bytes[start - 1]);
        let after_ok = end == bytes.len() || !is_ident(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn tracked_files(root: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "*.rs",
            "*.md",
        ])
        .output()
        .map_err(|e| format!("could not run `git ls-files`: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`git ls-files` failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let mut files: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

fn read_baseline(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let path = root.join(BASELINE);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{BASELINE}: could not read: {e}")),
    };
    let mut map = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (file, reason) = line
            .split_once('#')
            .ok_or_else(|| format!("{BASELINE}:{}: entry needs `<path> # <reason>`", n + 1))?;
        map.insert(file.trim().to_string(), reason.trim().to_string());
    }
    Ok(map)
}

fn write_baseline_file(root: &Path, offenders: &BTreeMap<String, Vec<Hit>>) -> Result<(), String> {
    let mut out = String::from(
        "# Shrink-only ledger of tracked files still carrying transitional ERTS-mirroring,\n\
         # over-pinned test assertions, or stale pre-Wave-6 crate references.\n\
         #\n\
         # Format: <path> # <reason>\n\
         #\n\
         # `cargo xtask check-parity-hygiene` fails when a listed file becomes clean\n\
         # without deleting its entry here, and fails immediately when any unlisted file\n\
         # introduces a new violation.\n\n",
    );
    for (rel, hits) in offenders {
        let mut tokens: Vec<&str> = hits.iter().map(|h| h.token).collect();
        tokens.sort_unstable();
        tokens.dedup();
        out.push_str(&format!("{rel} # transitional ({})\n", tokens.join(", ")));
    }
    std::fs::write(root.join(BASELINE), out)
        .map_err(|e| format!("{BASELINE}: could not write: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_scanner_catches_identifiers_and_ignores_comments() {
        let src = "// OtpExtent is retired\nlet x = OtpExtent::default();\nlet ok = my_otp_extent_free;\n";
        let hits = scan_code(src);
        assert_eq!(
            hits,
            vec![Hit {
                line: 2,
                token: "OtpExtent"
            }]
        );
    }

    #[test]
    fn test_scanner_honours_inline_exemption() {
        let src = "assert!(trace.contains(\"term_to_binary_trap\"));\n\
                   assert!(trace.contains(\"bif_return_trap\")); // parity-hygiene: ok (explicit test)\n";
        let hits = scan_test(src);
        assert_eq!(
            hits,
            vec![Hit {
                line: 1,
                token: "term_to_binary_trap"
            }]
        );
    }

    #[test]
    fn doc_scanner_flags_drift_and_allows_explicit_retirement_sentences() {
        let doc = "The retired dreamvm-sched crate is gone.\n\
                   See dreamvm-sched for active scheduling.\n\
                   Requires exact OTP reductions.\n";
        let hits = scan_doc(doc);
        assert_eq!(
            hits,
            vec![
                Hit {
                    line: 2,
                    token: "dreamvm-sched"
                },
                Hit {
                    line: 3,
                    token: "exact OTP reductions"
                },
            ]
        );
    }
}
