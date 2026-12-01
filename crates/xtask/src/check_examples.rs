//! `cargo xtask check-examples`: the shared shape of the `examples/` projects.
//!
//! Every directory under `examples/` is a numbered teaching project. This
//! static check (no builds, no network) keeps them consistent:
//!
//! - directories are named `NN-name` and numbered `01`, `02`, ... without gaps;
//! - each one has a tracked `dreamvm.toml` that parses as TOML;
//! - `examples/README.md` links each one, and the root `README.md` links
//!   `examples/README.md`;
//! - each `README.md` has exactly the five `## ` sections in [`SECTIONS`] order
//!   (headings inside fenced code blocks do not count);
//! - every path in the first column of the `## File Map` table is a tracked
//!   file or directory of that example (glob summaries are skipped);
//! - the `Step N` markers in `## Step-by-Step Walkthrough` run `1..=K` and are
//!   the same set as the `Step N:` comments (`//`, `#`, `%`) in the
//!   example's code.
//!
//! Running the examples is left to `dreamvm run` and `dreamvm test`, and prose
//! style to `check-doc-style`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use crate::check_doc_links::extract_links_from_markdown;
use crate::workspace::workspace_root;

/// The five top-level sections of every example `README.md`, in order.
const SECTIONS: [&str; 5] = [
    "The Everyday Problem",
    "New Concepts in Plain English",
    "Step-by-Step Walkthrough",
    "File Map",
    "Run and Test",
];

pub(crate) fn cmd_check_examples() -> Result<(), String> {
    let root = workspace_root()?;
    let tracked = tracked_example_files(&root)?;
    let read = |rel: &str| std::fs::read_to_string(root.join(rel));

    let mut errors = Vec::new();
    let mut examples: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for path in &tracked {
        let rest = &path["examples/".len()..];
        match rest.split_once('/') {
            Some((dir, file)) => examples.entry(dir).or_default().push(file),
            None if rest == "README.md" => {}
            None => errors.push(format!(
                "{path}: only README.md belongs directly in examples/; move it into an example"
            )),
        }
    }

    if !read("README.md")
        .ok()
        .is_some_and(|readme| links_to(&readme, "examples/README.md"))
    {
        errors.push("README.md: add a link to `examples/README.md`".to_owned());
    }
    let index = read("examples/README.md").unwrap_or_default();
    for (position, (dir, files)) in examples.iter().enumerate() {
        let expected = position + 1;
        match example_number(dir) {
            Some(number) if number == expected => {}
            Some(number) => errors.push(format!(
                "examples/{dir}: numbered {number:02}, but the next number is {expected:02}"
            )),
            None => errors.push(format!(
                "examples/{dir}: name example directories `NN-name` (two digits, then lowercase \
                 letters, digits, and hyphens)"
            )),
        }
        if !links_to(&index, &format!("{dir}/README.md")) {
            errors.push(format!(
                "examples/README.md: add a link to `{dir}/README.md`"
            ));
        }
        errors.extend(check_example(dir, files, &read));
    }

    if errors.is_empty() {
        println!("check-examples: {} examples ok", examples.len());
        return Ok(());
    }
    let mut message =
        String::from("check-examples: the examples do not share the expected shape:\n");
    for error in &errors {
        message.push_str("  - ");
        message.push_str(error);
        message.push('\n');
    }
    Err(message)
}

/// Whether `markdown` has a link (outside code) whose destination, without a
/// `#fragment` or a leading `./`, is exactly `target`.
fn links_to(markdown: &str, target: &str) -> bool {
    extract_links_from_markdown(markdown).iter().any(|link| {
        let path = link.dest.split('#').next().unwrap_or_default();
        path.strip_prefix("./").unwrap_or(path) == target
    })
}

/// Check one example directory, given its tracked files (relative to the
/// example) and a reader for repository-relative paths.
fn check_example(
    dir: &str,
    files: &[&str],
    read: &dyn Fn(&str) -> std::io::Result<String>,
) -> Vec<String> {
    let mut errors = Vec::new();
    let base = format!("examples/{dir}");

    if files.contains(&"dreamvm.toml") {
        let path = format!("{base}/dreamvm.toml");
        match read(&path) {
            Ok(text) => {
                if let Err(error) = text.parse::<toml::Table>() {
                    errors.push(format!("{path}: not valid TOML: {error}"));
                }
            }
            Err(error) => {
                errors.push(format!("{path}: could not read file: {error}"));
            }
        }
    } else {
        errors.push(format!(
            "{base}: add a `dreamvm.toml` so `dreamvm run` works here"
        ));
    }

    let readme = if files.contains(&"README.md") {
        let path = format!("{base}/README.md");
        match read(&path) {
            Ok(text) => text,
            Err(error) => {
                errors.push(format!("{path}: could not read file: {error}"));
                return errors;
            }
        }
    } else {
        errors.push(format!("{base}: add a README.md"));
        return errors;
    };
    let readme_path = format!("{base}/README.md");

    let sections = h2_sections(&readme);
    let headings: Vec<&str> = sections.iter().map(|(heading, _)| *heading).collect();
    if headings != SECTIONS {
        errors.push(format!(
            "{readme_path}: `## ` sections are {headings:?}; use exactly {SECTIONS:?} in that order"
        ));
    }
    let section = |name: &str| {
        sections
            .iter()
            .find(|(heading, _)| *heading == name)
            .map_or("", |(_, body)| body.as_str())
    };

    let map_paths = file_map_paths(section("File Map"));
    if map_paths.is_empty() {
        errors.push(format!("{readme_path}: the File Map table lists no files"));
    }
    for path in map_paths {
        let trimmed = path.trim_end_matches('/');
        let prefix = format!("{trimmed}/");
        if !files
            .iter()
            .any(|file| *file == trimmed || file.starts_with(&prefix))
        {
            errors.push(format!(
                "{readme_path}: File Map names `{path}`, which is not a tracked file or directory \
                 of {base}"
            ));
        }
    }

    let readme_steps = step_mentions(section("Step-by-Step Walkthrough"));
    let expected: BTreeSet<u32> = (1..=readme_steps.len() as u32).collect();
    if readme_steps.is_empty() || readme_steps != expected {
        errors.push(format!(
            "{readme_path}: the walkthrough should number its steps 1..=K; found {readme_steps:?}"
        ));
    }
    let code_steps: BTreeSet<u32> = files
        .iter()
        .filter(|file| !file.ends_with(".md"))
        .filter_map(|file| read(&format!("{base}/{file}")).ok())
        .flat_map(|text| step_comments(&text))
        .collect();
    if code_steps != readme_steps {
        errors.push(format!(
            "{base}: README walkthrough steps {readme_steps:?} differ from the `Step N:` code \
             comments {code_steps:?}"
        ));
    }
    errors
}

/// Tracked files under `examples/` that exist in the working tree.
fn tracked_example_files(root: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "--", "examples"])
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
        .filter(|path| !path.is_empty() && root.join(path).exists())
        .map(str::to_string)
        .collect();
    files.sort();
    Ok(files)
}

/// The number of an `NN-name` directory.
fn example_number(dir: &str) -> Option<usize> {
    let (number, name) = dir.split_at_checked(2)?;
    let name = name.strip_prefix('-')?;
    let well_formed = number.bytes().all(|b| b.is_ascii_digit())
        && !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    well_formed.then(|| number.parse().ok()).flatten()
}

/// Each `## ` heading outside fenced code blocks, with the text up to the
/// next one.
fn h2_sections(markdown: &str) -> Vec<(&str, String)> {
    let mut sections: Vec<(&str, String)> = Vec::new();
    let mut in_fence = false;
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            in_fence = !in_fence;
        }
        match line.strip_prefix("## ") {
            Some(heading) if !in_fence => sections.push((heading.trim(), String::new())),
            _ => {
                if let Some((_, body)) = sections.last_mut() {
                    body.push_str(line);
                    body.push('\n');
                }
            }
        }
    }
    sections
}

/// The code-span paths in the first column of a File Map table, skipping the
/// header row, the alignment row, and glob summaries such as `lib/*.ex`.
fn file_map_paths(section: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let rows = section
        .lines()
        .filter(|line| line.trim_start().starts_with('|'));
    for row in rows.skip(2) {
        let first_cell = row.trim_start().trim_start_matches('|').split('|').next();
        let spans = first_cell.unwrap_or_default().split('`').skip(1).step_by(2);
        for span in spans {
            let span = span.trim();
            if !span.is_empty() && !span.contains(['*', '{', ' ']) {
                paths.push(span.to_string());
            }
        }
    }
    paths
}

/// Every `Step N` mentioned in walkthrough prose.
fn step_mentions(text: &str) -> BTreeSet<u32> {
    text.match_indices("Step ")
        .filter_map(|(at, marker)| leading_number(&text[at + marker.len()..]))
        .collect()
}

/// The `N` of every comment line that starts with `Step N:`.
fn step_comments(text: &str) -> BTreeSet<u32> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let comment = ["//", "%", "#"]
                .iter()
                .find_map(|leader| line.strip_prefix(leader))?;
            let rest = comment
                .trim_start_matches(['/', '%', '#', '!'])
                .trim_start()
                .strip_prefix("Step ")?;
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            rest[digits..]
                .starts_with(':')
                .then(|| leading_number(rest))
                .flatten()
        })
        .collect()
}

fn leading_number(text: &str) -> Option<u32> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    text[..digits].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const README: &str = "# Example\n\n\
        ## The Everyday Problem\n\nText.\n\n```bash\n## not a heading\n```\n\n\
        ## New Concepts in Plain English\n\n- Term.\n\n\
        ## Step-by-Step Walkthrough\n\n1. **Step 1 - Start:** go.\n2. **Step 2 - Stop:** done.\n\n\
        ## File Map\n\n| File | Role | What It Does |\n| :--- | :--- | :--- |\n\
        | `src/main.rs` | **Entrypoint** | Runs Steps 1-2 |\n\
        | `Cargo.toml`, `lib/` | **Build Manifest** | Deps |\n\
        | `lib/*.ex` | **DREAM** | Glob summary |\n\n\
        ## Run and Test\n\n```bash\ndreamvm run\n```\n";

    fn reader(files: &[(&str, &str)]) -> impl Fn(&str) -> std::io::Result<String> + use<> {
        let files: Vec<(String, String)> = files
            .iter()
            .map(|(path, text)| (format!("examples/01-demo/{path}"), (*text).to_string()))
            .collect();
        move |path| {
            files
                .iter()
                .find(|(p, _)| p == path)
                .map(|(_, t)| t.clone())
                .ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::NotFound, format!("missing {path}"))
                })
        }
    }

    #[test]
    fn links_to_matches_only_a_real_link_to_the_target() {
        assert!(links_to(
            "See [examples](examples/README.md).",
            "examples/README.md"
        ));
        assert!(links_to(
            "[x](./examples/README.md#start)",
            "examples/README.md"
        ));
        assert!(!links_to(
            "```md\n[examples](examples/README.md)\n```\n",
            "examples/README.md"
        ));
        assert!(!links_to(
            "`[examples](examples/README.md)`",
            "examples/README.md"
        ));
        assert!(!links_to("[code](01-a/src/main.rs)", "01-a/README.md"));
    }

    #[test]
    fn a_conforming_example_passes() {
        let main =
            "fn main() {\n    // Step 1: Start.\n    #[allow(unused)]\n    // Step 2: Stop.\n}\n";
        let read = reader(&[
            ("README.md", README),
            ("dreamvm.toml", "[project]\nname = \"demo\"\n"),
            ("src/main.rs", main),
        ]);
        let files = [
            "Cargo.toml",
            "README.md",
            "dreamvm.toml",
            "lib/a.ex",
            "src/main.rs",
        ];
        assert_eq!(
            check_example("01-demo", &files, &read),
            Vec::<String>::new()
        );
    }

    #[test]
    fn missing_step_comment_and_file_are_reported() {
        let read = reader(&[
            ("README.md", README),
            ("dreamvm.toml", ""),
            ("src/main.rs", "// Step 1: Start.\n// see Step 2 later\n"),
        ]);
        let errors = check_example(
            "01-demo",
            &["README.md", "dreamvm.toml", "src/main.rs"],
            &read,
        );
        assert_eq!(errors.len(), 3, "{errors:#?}");
        assert!(errors[0].contains("`Cargo.toml`"), "{errors:#?}");
        assert!(errors[1].contains("`lib/`"), "{errors:#?}");
        assert!(errors[2].contains("differ"), "{errors:#?}");
    }

    #[test]
    fn headings_in_fences_do_not_count() {
        let headings: Vec<&str> = h2_sections(README).into_iter().map(|(h, _)| h).collect();
        assert_eq!(headings, SECTIONS);
    }

    #[test]
    fn example_names_carry_two_digit_numbers() {
        assert_eq!(example_number("07-rust-bifs"), Some(7));
        assert_eq!(example_number("7-rust"), None);
        assert_eq!(example_number("07_rust"), None);
        assert_eq!(example_number("07-Rust"), None);
        assert_eq!(example_number("tokenboard"), None);
    }

    #[test]
    fn step_comments_need_a_leading_marker() {
        let text = "% Step 2: Single-percent Erlang.\n%% Step 3: Erlang.\n  # Step 4: Elixir.\n/// Step 5: doc.\nlet x = 1; // Step 6: trailing\n// Step 7 without colon\n";
        assert_eq!(step_comments(text), BTreeSet::from([2, 3, 4, 5]));
    }

    #[test]
    fn unreadable_dreamvm_toml_reports_read_error() {
        let read = |path: &str| -> std::io::Result<String> {
            if path.ends_with("dreamvm.toml") {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "permission denied",
                ))
            } else if path.ends_with("README.md") {
                Ok(README.to_string())
            } else {
                Ok("// Step 1: Start.\n// Step 2: Stop.\n".to_string())
            }
        };
        let files = [
            "Cargo.toml",
            "README.md",
            "dreamvm.toml",
            "lib/a.ex",
            "src/main.rs",
        ];
        let errors = check_example("01-demo", &files, &read);
        assert!(
            errors
                .iter()
                .any(|e| e.contains("dreamvm.toml") && e.contains("could not read file")),
            "expected read error on dreamvm.toml, got {errors:#?}"
        );
    }
}
