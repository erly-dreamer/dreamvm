//! Acquire upstream conformance corpora named by `otp-matrix.toml`.
//!
//! The corpora are the upstream projects' own test suites, used as a parity
//! oracle. They are never vendored: each is fetched from the official
//! repository at an immutable commit and cached outside the source tree.
//!
//! Acquisition is a blobless, depth-1 fetch of the recorded commit plus a cone
//! sparse-checkout of the declared paths. That matters for three reasons:
//!
//! - a commit is content-addressed, so there is no digest to record and no
//!   digest to go stale when an upstream re-rolls a generated archive;
//! - nothing depends on how — or whether — the toolchain itself was installed,
//!   so a machine with no Erlang, Elixir, or Gleam can still obtain the corpus
//!   (most tests use committed `.beam` and recorded oracles, not a live
//!   engine); and
//! - only the declared paths are materialized, which is why a corpus costs
//!   seconds and tens of megabytes rather than a full clone.
//!
//! Two subcommands:
//!
//! - `refresh` re-resolves each corpus tag to its current commit and rewrites
//!   the manifest. Run after a toolchain bump; `check-version-stamps` fails
//!   until the tags derive from the new `[canonical]`.
//! - `path <name>` materializes one corpus if needed and prints its directory.
//!   This is what the corpus test tier calls.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::otp_matrix::{Corpus, OtpMatrix, manifest_path};
use crate::workspace::workspace_root;

pub(crate) fn cmd_upstream_corpus(action: Option<&str>, name: Option<&str>) -> Result<(), String> {
    let root = workspace_root()?;
    let matrix = OtpMatrix::load(&root)?;
    match action {
        Some("refresh") => refresh(&root, &matrix),
        Some("path") => {
            let name = name.ok_or("usage: cargo xtask upstream-corpus path <name>")?;
            let corpus = matrix
                .corpora
                .iter()
                .find(|corpus| corpus.name == name)
                .ok_or_else(|| format!("otp-matrix.toml has no [canonical.corpus.{name}]"))?;
            let dir = materialize(&root, corpus)?;
            println!("{}", dir.display());
            Ok(())
        }
        _ => Err("usage: cargo xtask upstream-corpus <refresh|path> [name]".to_owned()),
    }
}

/// Re-resolve every corpus tag and rewrite the recorded commits.
fn refresh(root: &Path, matrix: &OtpMatrix) -> Result<(), String> {
    let path = manifest_path(root);
    let mut text = std::fs::read_to_string(&path)
        .map_err(|error| format!("reading {}: {error}", path.display()))?;
    let mut moved = Vec::new();

    for corpus in &matrix.corpora {
        let tag = matrix.resolve_tag(corpus)?;
        let resolved = resolve_tag_commit(&corpus.repo, &tag)?;
        if resolved == corpus.commit && tag == corpus.tag {
            eprintln!(
                "upstream-corpus: {} {tag} unchanged ({resolved})",
                corpus.name
            );
            continue;
        }
        let header = format!("[canonical.corpus.{}]", corpus.name);
        text = replace_field(&text, &header, "tag", &corpus.tag, &tag)?;
        text = replace_field(&text, &header, "commit", &corpus.commit, &resolved)?;
        moved.push(format!(
            "  {}: {tag} {} -> {resolved}",
            corpus.name, corpus.commit
        ));
    }

    // Corpus tools carry a literal tag rather than a derived one, so refresh
    // cannot move the tag for them -- but it can keep the recorded commit
    // honest. Re-resolving is what stops a hand-edited `tag` from sitting
    // beside the previous release's commit.
    for tool in &matrix.corpus_tools {
        let resolved = resolve_tag_commit(&tool.repo, &tool.tag)?;
        if resolved == tool.commit {
            eprintln!(
                "upstream-corpus: tool {} {} unchanged ({resolved})",
                tool.name, tool.tag
            );
            continue;
        }
        let header = format!("[corpus_tool.{}]", tool.name);
        text = replace_field(&text, &header, "commit", &tool.commit, &resolved)?;
        moved.push(format!(
            "  {} (tool): {} {} -> {resolved}",
            tool.name, tool.tag, tool.commit
        ));
    }

    if moved.is_empty() {
        eprintln!("upstream-corpus: all corpora already at their canonical tags");
        return Ok(());
    }
    std::fs::write(&path, text).map_err(|error| format!("writing {}: {error}", path.display()))?;
    eprintln!(
        "upstream-corpus: recorded new commits:\n{}\n\
         regenerate the corpus baselines before committing.",
        moved.join("\n")
    );
    Ok(())
}

/// Ask the remote what a tag currently points at, dereferencing annotated tags.
///
/// OTP publishes annotated tags, so `refs/tags/<tag>` is a tag *object* and the
/// commit is under `^{}`. Recording the tag object instead would make the
/// fetch below resolve to something that is not a commit.
pub(crate) fn resolve_tag_commit(repo: &str, tag: &str) -> Result<String, String> {
    let output = Command::new("git")
        .args(["ls-remote", repo, tag, &format!("{tag}^{{}}")])
        .output()
        .map_err(|error| format!("git ls-remote {repo} {tag}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git ls-remote {repo} {tag} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let listing = String::from_utf8_lossy(&output.stdout);
    let mut plain = None;
    for line in listing.lines() {
        let Some((sha, reference)) = line.split_once('\t') else {
            continue;
        };
        if reference.ends_with("^{}") {
            return Ok(sha.to_owned());
        }
        plain = Some(sha.to_owned());
    }
    plain.ok_or_else(|| format!("{repo} has no tag {tag}"))
}

/// Rewrite one recorded field of one corpus, scoped to its own table.
pub(crate) fn replace_field(
    text: &str,
    header: &str,
    field: &str,
    old_value: &str,
    new_value: &str,
) -> Result<String, String> {
    let start = text
        .find(header)
        .ok_or_else(|| format!("manifest has no {header}"))?;
    let rest = &text[start..];
    let end = rest[header.len()..]
        .find("\n[")
        .map_or(text.len(), |offset| start + header.len() + offset);
    let section = &text[start..end];
    let old_line = format!("{field} = \"{old_value}\"");
    if !section.contains(&old_line) {
        return Err(format!("{header} has no {old_line}"));
    }
    let updated = section.replace(&old_line, &format!("{field} = \"{new_value}\""));
    Ok(format!("{}{updated}{}", &text[..start], &text[end..]))
}

/// Ensure a corpus is present in the cache, fetching it when it is not.
pub(crate) fn materialize(root: &Path, corpus: &Corpus) -> Result<PathBuf, String> {
    materialize_repo(
        root,
        &corpus.name,
        &corpus.repo,
        &corpus.commit,
        &corpus.paths,
    )
}

/// Ensure a sparse checkout of `repo` at `commit` is present in the cache.
///
/// The acquisition every upstream tier shares: `git init` + a blobless shallow
/// fetch of one commit + a cone sparse-checkout of `paths`. A commit is
/// content-addressed, so there is no digest to go stale and no dependence on
/// how -- or whether -- the toolchain itself was installed.
pub(crate) fn materialize_repo(
    root: &Path,
    name: &str,
    repo: &str,
    commit: &str,
    paths: &[String],
) -> Result<PathBuf, String> {
    let dir = cache_dir_for(root, name, commit)?;
    let stamp = dir.join(".dream-corpus-complete");
    // The stamp records the commit *and* the sparse paths. Keying on the
    // commit alone would silently reuse a cache built from a different path
    // set, so widening `paths` in the manifest would appear to do nothing.
    let want_stamp = format!("{}\n{}\n", commit, paths.join(","));
    if std::fs::read_to_string(&stamp).ok().as_deref() == Some(want_stamp.as_str()) {
        return Ok(dir);
    }
    // A partial directory from an interrupted fetch would otherwise look
    // usable; the stamp is written last, so anything without it is discarded.
    if dir.exists() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("creating {}: {error}", dir.display()))?;

    let git = |args: &[&str]| -> Result<(), String> {
        let status = Command::new("git")
            .args(args)
            .current_dir(&dir)
            .status()
            .map_err(|error| format!("git {}: {error}", args.join(" ")))?;
        if status.success() {
            return Ok(());
        }
        Err(format!(
            "git {} failed in {}",
            args.join(" "),
            dir.display()
        ))
    };

    git(&["init", "-q", object_format_arg(commit)])?;
    git(&["remote", "add", "origin", repo])?;
    git(&[
        "fetch",
        "-q",
        "--filter=blob:none",
        "--depth=1",
        "origin",
        commit,
    ])?;
    // `["."]` means the whole repository, and it has to skip sparse-checkout
    // entirely rather than pass "." as a cone. Cone mode treats "." as the root
    // DIRECTORY, so it checks out root-level files and no subdirectories at
    // all -- Phoenix arrived without `installer/` or `priv/`, and its build
    // failed copying templates between two directories neither of which
    // existed. A package whose project lives at the repository root needs
    // everything.
    let whole_repo = paths.is_empty() || paths == ["."];
    if !whole_repo {
        git(&["sparse-checkout", "init", "--cone"])?;
        let mut sparse = vec!["sparse-checkout", "set"];
        sparse.extend(paths.iter().map(String::as_str));
        git(&sparse)?;
    }
    git(&["checkout", "-q", "FETCH_HEAD"])?;

    std::fs::write(&stamp, &want_stamp)
        .map_err(|error| format!("writing {}: {error}", stamp.display()))?;
    Ok(dir)
}

/// The `git init` object-format flag matching a validated commit id.
///
/// A SHA-256 id can only be fetched into a SHA-256 repository, and plain
/// `git init` creates a SHA-1 one unless the user's Git config says
/// otherwise, so the format follows the id's width.
fn object_format_arg(commit: &str) -> &'static str {
    if commit.len() == 64 {
        "--object-format=sha256"
    } else {
        "--object-format=sha1"
    }
}

/// Where a corpus is cached.
///
/// Under the Cargo target directory so per-worktree build isolation and the
/// never-on-tmpfs rule both apply with no new mechanism. Keyed by the complete
/// commit, so a bump lands beside the old corpus rather than corrupting it and
/// two revisions sharing a prefix keep separate checkouts.
///
/// `commit` must be a full git object id (40 hex digits, or 64 for a SHA-256
/// repository). It names a directory, so anything else, including an
/// abbreviation that would not identify one revision, is refused.
fn cache_dir_for(root: &Path, name: &str, commit: &str) -> Result<PathBuf, String> {
    if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "corpus {name}: commit {commit:?} is not a full 40- or 64-digit hex object id"
        ));
    }
    Ok(crate::target_dir(root)
        .join("upstream-corpus")
        .join(format!("{name}-{commit}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_rewrite_stays_inside_its_own_corpus_table() {
        // Two corpora sharing a commit string must not both be rewritten when
        // one moves -- the scoping is the whole correctness of this function.
        let text = "\
[canonical.corpus.otp]
repo = \"a\"
commit = \"aaaa\"

[canonical.corpus.elixir]
repo = \"b\"
commit = \"aaaa\"
";
        let updated = replace_field(text, "[canonical.corpus.otp]", "commit", "aaaa", "bbbb")
            .expect("otp table rewritten");
        assert!(updated.contains("repo = \"a\"\ncommit = \"bbbb\""));
        assert!(
            updated.contains("repo = \"b\"\ncommit = \"aaaa\""),
            "the sibling corpus must keep its own commit"
        );
    }

    #[test]
    fn revisions_sharing_a_prefix_keep_separate_cache_directories() {
        let root = Path::new("/nonexistent-root");
        let a = "d199a49a01a2079afb6f2c5c9ae047cd4555e68d";
        let b = "d199a49a01a2ffffffffffffffffffffffffffff";
        assert_eq!(a[..12], b[..12]);
        let dir_a = cache_dir_for(root, "otp", a).expect("full commit");
        let dir_b = cache_dir_for(root, "otp", b).expect("full commit");
        assert_ne!(dir_a, dir_b);
        assert!(dir_a.ends_with(format!("otp-{a}")));
        // A SHA-256 object id is accepted too.
        assert!(cache_dir_for(root, "otp", &"a".repeat(64)).is_ok());
    }

    #[test]
    fn the_repository_object_format_follows_the_commit_id_width() {
        assert_eq!(object_format_arg(&"a".repeat(40)), "--object-format=sha1");
        assert_eq!(object_format_arg(&"a".repeat(64)), "--object-format=sha256");
        for (commit, format) in [("a".repeat(40), "sha1"), ("a".repeat(64), "sha256")] {
            let dir = tempfile::tempdir().expect("temp dir");
            let status = Command::new("git")
                .args(["init", "-q", object_format_arg(&commit)])
                .current_dir(dir.path())
                .status()
                .expect("git runs");
            assert!(status.success(), "git init for a {format} id");
            let reported = Command::new("git")
                .args(["rev-parse", "--show-object-format"])
                .current_dir(dir.path())
                .output()
                .expect("git runs");
            assert_eq!(String::from_utf8_lossy(&reported.stdout).trim(), format);
        }
    }

    #[test]
    fn a_commit_that_is_not_a_full_object_id_has_no_cache_directory() {
        let root = Path::new("/nonexistent-root");
        for bad in [
            "",
            "d199a49a01a2",
            "../../escape",
            &format!("{}/x", "a".repeat(38)),
            &"g".repeat(40),
            &"a".repeat(41),
        ] {
            assert!(cache_dir_for(root, "otp", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn rewriting_an_absent_commit_is_an_error_not_a_silent_noop() {
        let text = "[canonical.corpus.otp]\ncommit = \"aaaa\"\n";
        assert!(replace_field(text, "[canonical.corpus.otp]", "commit", "cccc", "bbbb").is_err());
    }
}
