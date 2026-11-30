//! Read `otp-matrix.toml`, the toolchain version manifest.
//!
//! `[canonical]` is the source of truth for the pinned toolchain; `mise.toml`
//! is a derived view of it that mise can read. The corpus tables underneath
//! carry upstream conformance-suite coordinates for those same versions.
//!
//! The manifest deliberately stores no second version literal for a corpus.
//! Each corpus names a `tag_rule` that is *derived* from `[canonical]`, so a
//! toolchain bump is one edit and a stale corpus tag is a check failure rather
//! than a silent mismatch.

use std::path::{Path, PathBuf};

/// One supported peer OTP major row (`[[erlang]]`).
#[derive(Debug, Clone)]
pub(crate) struct ErlangRow {
    pub(crate) major: u32,
    pub(crate) version: String,
}

impl ErlangRow {
    pub(crate) fn tool(&self) -> String {
        format!("erlang@{}", self.version)
    }
}

/// The canonical toolchain pin plus its corpus coordinates.
#[derive(Debug)]
pub(crate) struct OtpMatrix {
    pub(crate) erlang: String,
    pub(crate) elixir: String,
    pub(crate) gleam: String,
    pub(crate) erlang_rows: Vec<ErlangRow>,
    pub(crate) corpora: Vec<Corpus>,
    pub(crate) corpus_tools: Vec<CorpusTool>,
}

/// A tool an upstream corpus needs in order to run itself.
///
/// Separate from [`Corpus`] because it carries no `tag_rule`: a corpus is the
/// pinned toolchain's own test suite and so derives its tag from
/// `[canonical]`, while a tool versions on its own schedule and has to name a
/// literal release. The commit is still recorded, so acquisition is immutable
/// and `upstream-corpus refresh` can re-resolve the pair.
#[derive(Debug)]
pub(crate) struct CorpusTool {
    /// Table key and, for a BEAM tool, its OTP application name.
    pub(crate) name: String,
    pub(crate) repo: String,
    pub(crate) tag: String,
    pub(crate) commit: String,
    /// Cone sparse-checkout roots.
    pub(crate) paths: Vec<String>,
}

/// One upstream conformance corpus.
#[derive(Debug)]
pub(crate) struct Corpus {
    /// Table key: `otp`, `elixir`, ...
    pub(crate) name: String,
    pub(crate) repo: String,
    /// Tag template resolved against `[canonical]`, e.g. `OTP-{erlang}`.
    pub(crate) tag_rule: String,
    /// The tag `commit` was resolved from, recorded at refresh time.
    ///
    /// This is what makes a stale corpus detectable without network access:
    /// the gate re-derives `tag_rule` against `[canonical]` and compares.
    pub(crate) tag: String,
    /// The tag dereferenced to an immutable commit.
    pub(crate) commit: String,
    /// Cone sparse-checkout roots.
    pub(crate) paths: Vec<String>,
}

impl OtpMatrix {
    /// Parse the manifest at the workspace root.
    pub(crate) fn load(workspace_root: &Path) -> Result<Self, String> {
        let path = manifest_path(workspace_root);
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("reading {}: {error}", path.display()))?;
        let value: toml::Value = toml::from_str(&text)
            .map_err(|error| format!("parsing {}: {error}", path.display()))?;
        let canonical = value
            .get("canonical")
            .ok_or_else(|| format!("{} has no [canonical] table", path.display()))?;

        let field = |name: &str| -> Result<String, String> {
            canonical
                .get(name)
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("{} has no [canonical] {name}", path.display()))
        };

        let mut corpora = Vec::new();
        if let Some(table) = optional_table(canonical, "corpus", &path, "[canonical.corpus]")? {
            for (name, entry) in table {
                let text_field = |key: &str| -> Result<String, String> {
                    entry
                        .get(key)
                        .and_then(toml::Value::as_str)
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            format!("{}: [canonical.corpus.{name}] has no {key}", path.display())
                        })
                };
                let paths = string_paths(entry, &path, &format!("[canonical.corpus.{name}]"))?;
                corpora.push(Corpus {
                    name: name.clone(),
                    repo: text_field("repo")?,
                    tag_rule: text_field("tag_rule")?,
                    tag: text_field("tag")?,
                    commit: text_field("commit")?,
                    paths,
                });
            }
        }
        corpora.sort_by(|a, b| a.name.cmp(&b.name));

        let mut corpus_tools = Vec::new();
        if let Some(table) = optional_table(&value, "corpus_tool", &path, "[corpus_tool]")? {
            for (name, entry) in table {
                let text_field = |key: &str| -> Result<String, String> {
                    entry
                        .get(key)
                        .and_then(toml::Value::as_str)
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            format!("{}: [corpus_tool.{name}] has no {key}", path.display())
                        })
                };
                let paths = string_paths(entry, &path, &format!("[corpus_tool.{name}]"))?;
                corpus_tools.push(CorpusTool {
                    name: name.clone(),
                    repo: text_field("repo")?,
                    tag: text_field("tag")?,
                    commit: text_field("commit")?,
                    paths,
                });
            }
        }
        corpus_tools.sort_by(|a, b| a.name.cmp(&b.name));

        let mut erlang_rows = Vec::new();
        if let Some(arr) = match value.get("erlang") {
            None => None,
            Some(v) => Some(v.as_array().ok_or_else(|| {
                format!("{}: `erlang` is not an array of tables", path.display())
            })?),
        } {
            for entry in arr {
                let major = entry
                    .get("major")
                    .and_then(toml::Value::as_integer)
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| format!("{}: [[erlang]] row missing major", path.display()))?;
                let version = entry
                    .get("version")
                    .and_then(toml::Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| format!("{}: [[erlang]] row missing version", path.display()))?;
                if version
                    .split('.')
                    .next()
                    .and_then(|m| m.parse::<u32>().ok())
                    != Some(major)
                {
                    return Err(format!(
                        "{}: [[erlang]] row version {version:?} does not start with major {major}",
                        path.display()
                    ));
                }
                erlang_rows.push(ErlangRow { major, version });
            }
        }
        erlang_rows.sort_by_key(|r| r.major);
        if let Some(pair) = erlang_rows.windows(2).find(|w| w[0].major == w[1].major) {
            return Err(format!(
                "{}: two [[erlang]] rows share major {}",
                path.display(),
                pair[0].major
            ));
        }

        Ok(Self {
            erlang: field("erlang")?,
            elixir: field("elixir")?,
            gleam: field("gleam")?,
            erlang_rows,
            corpora,
            corpus_tools,
        })
    }

    /// The manifest entry for one corpus tool.
    pub(crate) fn corpus_tool(&self, name: &str) -> Result<&CorpusTool, String> {
        self.corpus_tools
            .iter()
            .find(|tool| tool.name == name)
            .ok_or_else(|| format!("otp-matrix.toml has no [corpus_tool.{name}]"))
    }

    /// The Elixir version without its `-otp-NN` suffix, which upstream tags omit.
    pub(crate) fn elixir_base(&self) -> &str {
        self.elixir
            .split_once("-otp-")
            .map_or(self.elixir.as_str(), |(base, _)| base)
    }

    /// Resolve a corpus tag rule against the canonical versions.
    pub(crate) fn resolve_tag(&self, corpus: &Corpus) -> Result<String, String> {
        let tag = corpus
            .tag_rule
            .replace("{erlang}", &self.erlang)
            .replace("{elixir_base}", self.elixir_base())
            .replace("{elixir}", &self.elixir)
            .replace("{gleam}", &self.gleam);
        if tag.contains('{') {
            return Err(format!(
                "corpus {}: tag rule {:?} has an unknown placeholder (resolved to {tag:?})",
                corpus.name, corpus.tag_rule
            ));
        }
        Ok(tag)
    }
}

/// A table that may be absent but must be a table when present.
fn optional_table<'a>(
    parent: &'a toml::Value,
    key: &str,
    path: &Path,
    label: &str,
) -> Result<Option<&'a toml::map::Map<String, toml::Value>>, String> {
    match parent.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_table()
            .map(Some)
            .ok_or_else(|| format!("{}: {label} is not a table", path.display())),
    }
}

/// The `paths` array of a corpus entry: required, every member a string.
fn string_paths(entry: &toml::Value, path: &Path, label: &str) -> Result<Vec<String>, String> {
    entry
        .get("paths")
        .and_then(toml::Value::as_array)
        .ok_or_else(|| format!("{}: {label} has no paths array", path.display()))?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{}: {label} paths has a non-string member", path.display()))
        })
        .collect()
}

pub(crate) fn manifest_path(workspace_root: &Path) -> PathBuf {
    workspace_root.join("otp-matrix.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_committed_manifest_parses_and_carries_corpora() {
        let root = crate::workspace::workspace_root().expect("workspace root");
        let matrix = OtpMatrix::load(&root).expect("otp-matrix.toml parses");
        assert!(!matrix.erlang.is_empty());
        assert!(
            matrix.corpora.iter().any(|corpus| corpus.name == "otp"),
            "the OTP corpus is the one the conformance tier is built on"
        );
    }

    #[test]
    fn the_elixir_tag_drops_the_otp_suffix_upstream_does_not_use() {
        let root = crate::workspace::workspace_root().expect("workspace root");
        let matrix = OtpMatrix::load(&root).expect("otp-matrix.toml parses");
        assert!(
            !matrix.elixir_base().contains("-otp-"),
            "upstream Elixir tags carry no -otp-NN suffix"
        );
    }

    #[test]
    fn every_corpus_tag_derives_from_a_canonical_version() {
        // The whole point of tag_rule: no corpus may carry its own version
        // literal, so a resolved tag must actually contain the pin it derives
        // from. A rule that resolved to a constant would silently survive a
        // toolchain bump.
        let root = crate::workspace::workspace_root().expect("workspace root");
        let matrix = OtpMatrix::load(&root).expect("otp-matrix.toml parses");
        for corpus in &matrix.corpora {
            let resolved = matrix.resolve_tag(corpus).expect("tag rule resolves");
            assert_ne!(
                resolved, corpus.tag_rule,
                "corpus `{}` tag_rule `{}` interpolates nothing, so it cannot track the pin",
                corpus.name, corpus.tag_rule
            );
        }
    }

    const HEAD: &str =
        "[canonical]\nerlang = \"29.1.2\"\nelixir = \"1.19.0-otp-29\"\ngleam = \"1.0.0\"\n";

    fn load_text(extra: &str) -> Result<OtpMatrix, String> {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(manifest_path(dir.path()), format!("{extra}\n{HEAD}")).expect("write");
        OtpMatrix::load(dir.path())
    }

    #[test]
    fn a_present_but_wrongly_shaped_section_is_an_error_not_an_empty_roster() {
        assert!(load_text("").is_ok());
        let err = load_text("corpus_tool = 3\n").expect_err("scalar corpus_tool");
        assert!(err.contains("[corpus_tool] is not a table"), "{err}");
        let err = load_text("erlang = 3\n").expect_err("scalar erlang");
        assert!(err.contains("`erlang` is not an array"), "{err}");
    }

    #[test]
    fn a_non_string_corpus_path_is_an_error() {
        let tool =
            "[corpus_tool.t]\nrepo = \"r\"\ntag = \"t\"\ncommit = \"c\"\npaths = [\"a\", 3]\n";
        let err = load_text(&format!("\n{tool}")).expect_err("mixed paths");
        assert!(err.contains("non-string member"), "{err}");
    }

    #[test]
    fn erlang_rows_need_unique_majors_that_match_their_version() {
        let row = |m: u32, v: &str| format!("\n[[erlang]]\nmajor = {m}\nversion = \"{v}\"\n");
        let err = load_text(&row(27, "28.0")).expect_err("major mismatch");
        assert!(err.contains("does not start with major 27"), "{err}");
        let both = format!("{}{}", row(27, "27.1"), row(27, "27.2"));
        let err = load_text(&both).expect_err("duplicate major");
        assert!(err.contains("share major 27"), "{err}");
    }

    #[test]
    fn a_tag_rule_with_an_unknown_placeholder_does_not_resolve() {
        let corpus = |rule: &str| Corpus {
            name: "c".into(),
            repo: String::new(),
            tag_rule: rule.into(),
            tag: String::new(),
            commit: String::new(),
            paths: Vec::new(),
        };
        let matrix = load_text("").expect("loads");
        assert_eq!(
            matrix.resolve_tag(&corpus("OTP-{erlang}")).as_deref(),
            Ok("OTP-29.1.2")
        );
        let err = matrix.resolve_tag(&corpus("v{erlng}")).expect_err("typo");
        assert!(err.contains("unknown placeholder"), "{err}");
    }
}
