//! `cargo xtask check-doc-links`: every `docs/**.md` path named in tracked
//! source must exist.
//!
//! Code refers to documentation constantly: module headers cite a design doc,
//! `dreamvm lint --explain` prints a path to the user, `surface_inventory.rs`
//! names the page it generates. Those references are invisible to a markdown
//! link checker and to the compiler, so a documentation move or deletion
//! breaks them silently.
//!
//! That has already happened. The commit that removed 32 point-in-time status
//! docs left nine tracked files pointing at `docs/process/*-investigation.md`
//! paths that no longer exist, and nothing noticed for months. This check is
//! the missing half of link hygiene: `check-doc-style` reads the prose,
//! markdown links resolve within the doc tree, and nothing until now watched
//! the code-to-doc direction.
//!
//! Scope is deliberately narrow. It scans tracked non-markdown sources for
//! `docs/<path>.md` and requires the file to exist. It does not parse markdown,
//! does not check reachability, and does not police anchors. Reachability is a
//! larger question with a 130-file backlog behind it; this check earns its
//! place in `just gate` by being exact.
//!
//! Using `git ls-files` for discovery also gives the right exclusions for
//! free: `examples/*/build/assembled/` vendors a copy of the whole workspace
//! and `.claude/agent-pool/` holds worktree clones, and neither is tracked.
//!
//! The ledger at `crates/xtask/doc-links-baseline.txt` only shrinks. Clean a
//! listed file and the check fails until its line is deleted.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const BASELINE: &str = "crates/xtask/doc-links-baseline.txt";

/// One reference to a `docs/**.md` path that does not exist.
pub struct Dangling {
    pub line: usize,
    pub target: String,
}

/// Entry point for `cargo xtask check-doc-links`.
pub fn cmd_check_doc_links() -> Result<(), String> {
    let root = workspace_root()?;
    let files = source_files(&root)?;
    let baseline = read_baseline(&root)?;

    let mut offenders: BTreeMap<String, Vec<Dangling>> = BTreeMap::new();
    for rel in &files {
        let path = root.join(rel);
        if std::fs::symlink_metadata(&path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            // Binary or non-UTF-8 tracked file; nothing to scan.
            continue;
        };
        let hits = scan(&text, &root);
        if !hits.is_empty() {
            offenders.insert(rel.clone(), hits);
        }
    }

    let mut errors: Vec<String> = Vec::new();

    for (rel, hits) in &offenders {
        if baseline.contains_key(rel) {
            continue;
        }
        for hit in hits {
            errors.push(format!(
                "{rel}:{}: `{}` does not exist",
                hit.line, hit.target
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
            "check-doc-links: {} tracked source files scanned, {} carried in the baseline",
            files.len(),
            baseline.len()
        );
        return Ok(());
    }

    let mut msg = String::from(
        "check-doc-links: tracked source refers to documentation that does not exist.\n\
         Update the reference to the current path, or drop it if the document is gone.\n\
         When a doc moves, the move and every code reference to it belong in one commit.\n\n",
    );
    for e in &errors {
        msg.push_str("  - ");
        msg.push_str(e);
        msg.push('\n');
    }
    Err(msg)
}

/// Locate the workspace root by walking up from the xtask manifest directory.
fn workspace_root() -> Result<PathBuf, String> {
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    xtask_dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").is_file() && p.join("crates").is_dir())
        .ok_or_else(|| "could not locate workspace root from xtask CARGO_MANIFEST_DIR".to_string())
        .map(|p| p.to_path_buf())
}

/// Tracked non-markdown sources that can name a documentation path.
///
/// Markdown is excluded: relative links between documents are a different
/// question, and mixing the two would make the baseline ambiguous.
fn source_files(root: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "-z",
            "*.rs",
            "*.sh",
            "*.py",
            "*.toml",
            "*.erl",
            "*.escript",
            "*.hrl",
            "*.ex",
            "*.exs",
            "justfile",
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
    Ok(files)
}

/// Read the shrink-only ledger of files allowed to still carry dangling refs.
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

/// Report every `docs/**.md` reference in one source file that does not resolve.
///
/// A path ends at the first character that cannot appear in one, so the usual
/// surroundings (backticks, quotes, parentheses, trailing prose punctuation)
/// need no special handling.
pub fn scan(text: &str, root: &Path) -> Vec<Dangling> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let mut rest = line;
        while let Some(at) = rest.find("docs/") {
            let tail = &rest[at..];
            let end = tail
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/')))
                .unwrap_or(tail.len());
            let candidate = &tail[..end];
            if candidate.ends_with(".md") && !root.join(candidate).exists() {
                out.push(Dangling {
                    line: i + 1,
                    target: candidate.to_string(),
                });
            }
            rest = &tail[end.max(1)..];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixture paths are assembled at runtime: a literal `docs/<name>.md` in
    // this file would be a real dangling reference, and the check scans its
    // own source.
    fn missing(name: &str) -> String {
        format!("docs/{name}.md")
    }

    #[test]
    fn finds_a_dangling_reference_and_ignores_a_live_one() {
        let root = workspace_root().expect("workspace root");
        let text = format!(
            "//! see {} for detail\n//! and docs/README.md which exists\n",
            missing("definitely-not-here-9f2c")
        );
        let hits = scan(&text, &root);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 1);
        assert_eq!(hits[0].target, missing("definitely-not-here-9f2c"));
    }

    #[test]
    fn reads_a_path_out_of_its_surroundings() {
        let root = workspace_root().expect("workspace root");
        // Backticks, a trailing sentence period, and a parenthesised form.
        let text = format!("`{}`, ({}).\n", missing("nope-a1"), missing("nope-b2"));
        let mut hits = scan(&text, &root);
        hits.sort_by(|a, b| a.target.cmp(&b.target));
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].target, missing("nope-a1"));
        assert_eq!(hits[1].target, missing("nope-b2"));
    }

    #[test]
    fn ignores_a_docs_path_that_is_not_markdown() {
        let root = workspace_root().expect("workspace root");
        assert!(scan("scripts/perf-rigs/pingpong.escript\n", &root).is_empty());
    }
}
