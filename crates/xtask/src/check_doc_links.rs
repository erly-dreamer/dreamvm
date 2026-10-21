//! `cargo xtask check-doc-links`: validates documentation link hygiene.
//!
//! 1. Scans tracked non-markdown sources for `docs/**.md` references that must exist.
//! 2. Validates Markdown destinations and heading anchors (including explicit HTML IDs).
//! 3. Validates reachability from `docs/README.md` to every documentation page.
//!
//! Using `git ls-files` with `--cached --others --exclude-standard` discovers tracked and
//! added files while respecting gitignore. Checking `is_file()` handles unstaged deletions
//! cleanly.
//!
//! The ledger at `crates/xtask/doc-links-baseline.txt` only shrinks. Clean a
//! listed file and the check fails until its line is deleted.

use crate::workspace::workspace_root;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Component, Path, PathBuf};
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

    // --- Markdown validation: destinations, anchors, and reachability ---
    let md_files = markdown_files(&root)?;
    let doc_count = check_markdown_docs(&root, &md_files, &mut errors)?;

    if errors.is_empty() {
        println!(
            "check-doc-links: {} tracked source files scanned, {} docs verified, {} carried in the baseline",
            files.len(),
            doc_count,
            baseline.len()
        );
        return Ok(());
    }

    let mut msg = String::from(
        "check-doc-links: documentation hygiene check failed.\n\
         Fix broken references, destinations, anchors, or unreachable pages.\n\n",
    );
    for e in &errors {
        msg.push_str("  - ");
        msg.push_str(e);
        msg.push('\n');
    }
    Err(msg)
}

/// Tracked and added non-markdown sources that can name a documentation path.
fn source_files(root: &Path) -> Result<Vec<String>, String> {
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
    // Exclude unstaged deletions and directories
    files.retain(|rel| root.join(rel).is_file());
    files.sort();
    Ok(files)
}

/// Tracked and added markdown files across the workspace.
fn markdown_files(root: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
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
    // Exclude unstaged deletions and directories
    files.retain(|rel| root.join(rel).is_file());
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

/// Normalize path components by resolving '.' and '..' lexically.
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut components = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                components.pop();
            }
            c => components.push(c),
        }
    }
    components.iter().collect()
}

/// Strip inline backtick code spans from a line.
pub fn strip_code_spans(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_code = false;
    for ch in line.chars() {
        if ch == '`' {
            in_code = !in_code;
        } else if !in_code {
            out.push(ch);
        }
    }
    out
}

/// Extract link destinations from a single line of markdown outside code spans.
pub fn extract_links_from_line(line: &str) -> Vec<String> {
    let stripped = strip_code_spans(line);
    let mut links = Vec::new();

    // Check reference link definition: ^\s*\[([^\]]+)\]:\s*(\S+)
    let trimmed = stripped.trim();
    if trimmed.starts_with('[') {
        if let Some(idx) = trimmed.find("]:") {
            let rest = trimmed[idx + 2..].trim();
            if !rest.is_empty() {
                let dest = rest.split_whitespace().next().unwrap_or("");
                if !dest.is_empty() {
                    links.push(dest.to_string());
                }
            }
        }
    }

    // Check inline links: [label](dest)
    let bytes = stripped.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(close_b_rel) = stripped[i + 1..].find(']') {
                let close_b = i + 1 + close_b_rel;
                if close_b + 1 < bytes.len() && bytes[close_b + 1] == b'(' {
                    if let Some(close_p_rel) = stripped[close_b + 2..].find(')') {
                        let close_p = close_b + 2 + close_p_rel;
                        let raw_dest = stripped[close_b + 2..close_p].trim();
                        let dest = raw_dest.split_whitespace().next().unwrap_or("");
                        if !dest.is_empty() {
                            links.push(dest.to_string());
                        }
                        i = close_p + 1;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    links
}

/// Strip markdown links `[text](url)` -> `text` from a string.
pub fn strip_markdown_links(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '[' {
            let mut label = String::new();
            let mut found_close_bracket = false;
            for c in chars.by_ref() {
                if c == ']' {
                    found_close_bracket = true;
                    break;
                }
                label.push(c);
            }
            if found_close_bracket && chars.peek() == Some(&'(') {
                chars.next(); // consume '('
                let mut found_close_paren = false;
                for c in chars.by_ref() {
                    if c == ')' {
                        found_close_paren = true;
                        break;
                    }
                }
                if found_close_paren {
                    out.push_str(&label);
                    continue;
                }
            }
            out.push('[');
            out.push_str(&label);
            if found_close_bracket {
                out.push(']');
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Generate a GitHub-style slug for a heading.
pub fn github_slug(heading: &str) -> String {
    let text = strip_markdown_links(heading);
    let text = text.replace('`', "").replace('*', "");
    let text = text.to_lowercase();
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if ch.is_ascii_whitespace() {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

/// Collect all valid heading slugs and explicit HTML IDs from markdown text.
pub fn collect_anchors(content: &str) -> BTreeSet<String> {
    let mut anchors = BTreeSet::new();
    let mut slug_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut in_fence = false;

    for line in content.lines() {
        let s = line.trim();
        if s.starts_with("```") || s.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }

        // Check for markdown heading: 1..=6 '#' followed by whitespace
        let hash_count = s.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&hash_count) {
            let rest = &s[hash_count..];
            if rest.starts_with(' ') || rest.starts_with('\t') {
                let mut heading = rest.trim();
                // Check for custom heading anchor {#custom-id} at end
                if let Some(brace_start) = heading.rfind("{#") {
                    if heading.ends_with('}') {
                        let custom_id = heading[brace_start + 2..heading.len() - 1].trim();
                        if !custom_id.is_empty() {
                            anchors.insert(custom_id.to_string());
                        }
                        heading = heading[..brace_start].trim();
                    }
                }
                let slug = github_slug(heading);
                if !slug.is_empty() {
                    let count = slug_counts.entry(slug.clone()).or_insert(0);
                    let final_slug = if *count > 0 {
                        format!("{slug}-{}", *count)
                    } else {
                        slug
                    };
                    *count += 1;
                    anchors.insert(final_slug);
                }
            }
        }

        // Check explicit HTML id="..." / name="..."
        for tag in ["id=\"", "id='", "name=\"", "name='"] {
            let mut rest = s;
            while let Some(idx) = rest.find(tag) {
                let quote = tag.chars().last().unwrap();
                let after = &rest[idx + tag.len()..];
                if let Some(end_idx) = after.find(quote) {
                    let id_val = &after[..end_idx];
                    if !id_val.is_empty() {
                        anchors.insert(id_val.to_string());
                    }
                    rest = &after[end_idx + 1..];
                } else {
                    break;
                }
            }
        }
    }

    anchors
}

/// Validate destinations, heading anchors, and reachability for docs under `docs/`.
fn check_markdown_docs(
    root: &Path,
    all_md_files: &[String],
    errors: &mut Vec<String>,
) -> Result<usize, String> {
    // Collect anchors for all markdown files in workspace so cross-links work
    let mut file_anchors: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    for rel in all_md_files {
        let abs = root.join(rel);
        if let Ok(content) = std::fs::read_to_string(&abs) {
            file_anchors.insert(abs, collect_anchors(&content));
        }
    }

    let docs_list: Vec<PathBuf> = all_md_files
        .iter()
        .filter(|p| p.starts_with("docs/"))
        .map(PathBuf::from)
        .collect();

    let docs_set: BTreeSet<PathBuf> = docs_list.iter().cloned().collect();
    let mut doc_graph: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    for doc in &docs_list {
        doc_graph.insert(doc.clone(), BTreeSet::new());
    }

    for rel_doc in &docs_list {
        let abs_doc = root.join(rel_doc);
        let doc_dir = abs_doc.parent().unwrap_or(root);
        let Ok(content) = std::fs::read_to_string(&abs_doc) else {
            continue;
        };

        let mut in_fence = false;
        for (line_no, line) in content.lines().enumerate() {
            let s = line.trim();
            if s.starts_with("```") || s.starts_with("~~~") {
                in_fence = !in_fence;
                continue;
            }
            if in_fence {
                continue;
            }

            let links = extract_links_from_line(line);
            for dest in links {
                // Ignore external and placeholder destinations
                if dest.starts_with("http:")
                    || dest.starts_with("https:")
                    || dest.starts_with("mailto:")
                    || dest.starts_with("file:")
                    || dest.contains('<')
                    || dest.contains('>')
                {
                    continue;
                }

                let (target, fragment) = match dest.split_once('#') {
                    Some((t, f)) => (t, Some(f)),
                    None => (dest.as_str(), None),
                };

                let target_path = if target.is_empty() {
                    abs_doc.clone()
                } else {
                    normalize_path(&doc_dir.join(target))
                };

                if !target_path.exists() {
                    errors.push(format!(
                        "{}:{}: destination `{dest}` does not exist",
                        rel_doc.display(),
                        line_no + 1
                    ));
                } else {
                    // Record reachability edge if target is in docs_set
                    if let Ok(rel_target) = target_path.strip_prefix(root) {
                        let rel_target_buf = rel_target.to_path_buf();
                        if docs_set.contains(&rel_target_buf) {
                            if let Some(edges) = doc_graph.get_mut(rel_doc) {
                                edges.insert(rel_target_buf);
                            }
                        }
                    }

                    // Check heading anchor if present and target is markdown
                    if let Some(fragment) = fragment {
                        if target_path.extension().and_then(|s| s.to_str()) == Some("md") {
                            let anchors = file_anchors.get(&target_path);
                            if let Some(anchors) = anchors {
                                if !anchors.contains(fragment) {
                                    let rel_target_disp = target_path
                                        .strip_prefix(root)
                                        .unwrap_or(&target_path)
                                        .display();
                                    errors.push(format!(
                                        "{}:{}: heading anchor `#{fragment}` not found in `{rel_target_disp}`",
                                        rel_doc.display(),
                                        line_no + 1
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Reachability BFS starting from docs/README.md
    let readme_rel = PathBuf::from("docs/README.md");
    if !root.join(&readme_rel).is_file() {
        errors.push("docs/README.md does not exist".to_string());
    } else {
        let mut visited: BTreeSet<PathBuf> = BTreeSet::new();
        let mut queue: VecDeque<PathBuf> = VecDeque::new();
        visited.insert(readme_rel.clone());
        queue.push_back(readme_rel);

        while let Some(curr) = queue.pop_front() {
            if let Some(neighbors) = doc_graph.get(&curr) {
                for neighbor in neighbors {
                    if visited.insert(neighbor.clone()) {
                        queue.push_back(neighbor.clone());
                    }
                }
            }
        }

        for doc in &docs_list {
            if !visited.contains(doc) {
                errors.push(format!(
                    "{}: document unreachable from docs/README.md",
                    doc.display()
                ));
            }
        }
    }

    Ok(docs_list.len())
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn extracts_inline_and_reference_links() {
        let line = "See [intro](intro.md), [external](https://example.com), and [ref][myref].";
        let links = extract_links_from_line(line);
        assert_eq!(links, vec!["intro.md", "https://example.com"]);

        let ref_def = "[myref]: target.md#heading";
        let links2 = extract_links_from_line(ref_def);
        assert_eq!(links2, vec!["target.md#heading"]);
    }

    #[test]
    fn ignores_links_in_inline_code_spans() {
        let line = "Do not parse `[ignored](nope.md)` inside backticks, but parse [valid](yes.md).";
        let links = extract_links_from_line(line);
        assert_eq!(links, vec!["yes.md"]);
    }

    #[test]
    fn slugifies_headings_with_github_rules() {
        assert_eq!(
            github_slug("## `get_parameter/2` fidelity (OTP 29 oracle-verified)"),
            "get_parameter2-fidelity-otp-29-oracle-verified"
        );
        assert_eq!(
            github_slug("Allocation totals under `call_memory`"),
            "allocation-totals-under-call_memory"
        );
        assert_eq!(
            github_slug("5. Break / signal mode"),
            "5-break--signal-mode"
        );
    }

    #[test]
    fn collects_heading_slugs_and_explicit_html_ids() {
        let doc = r#"
# Main Title
## Duplicate
## Duplicate
### Custom {#my-custom-anchor}
<a id="explicit-link"></a>
<div name="another-anchor"></div>
```
# In code fence (should be ignored)
```
"#;
        let anchors = collect_anchors(doc);
        assert!(anchors.contains("main-title"));
        assert!(anchors.contains("duplicate"));
        assert!(anchors.contains("duplicate-1"));
        assert!(anchors.contains("my-custom-anchor"));
        assert!(anchors.contains("explicit-link"));
        assert!(anchors.contains("another-anchor"));
        assert!(!anchors.contains("in-code-fence-should-be-ignored"));
    }

    #[test]
    fn strips_markdown_links_from_headings() {
        assert_eq!(
            strip_markdown_links("See [link 1](url1) and [link 2](url2) here"),
            "See link 1 and link 2 here"
        );
        assert_eq!(strip_markdown_links("[foo]"), "[foo]");
    }
}
