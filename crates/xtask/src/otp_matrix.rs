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
        if let Some(table) = canonical.get("corpus").and_then(toml::Value::as_table) {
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
                let paths = entry
                    .get("paths")
                    .and_then(toml::Value::as_array)
                    .ok_or_else(|| {
                        format!("{}: [canonical.corpus.{name}] has no paths", path.display())
                    })?
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_owned))
                    .collect();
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
        if let Some(table) = value.get("corpus_tool").and_then(toml::Value::as_table) {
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
                let paths = entry
                    .get("paths")
                    .and_then(toml::Value::as_array)
                    .ok_or_else(|| {
                        format!("{}: [corpus_tool.{name}] has no paths", path.display())
                    })?
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_owned))
                    .collect();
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
        if let Some(arr) = value.get("erlang").and_then(toml::Value::as_array) {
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
                erlang_rows.push(ErlangRow { major, version });
            }
        }
        erlang_rows.sort_by_key(|r| r.major);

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
    pub(crate) fn resolve_tag(&self, corpus: &Corpus) -> String {
        corpus
            .tag_rule
            .replace("{erlang}", &self.erlang)
            .replace("{elixir_base}", self.elixir_base())
            .replace("{elixir}", &self.elixir)
            .replace("{gleam}", &self.gleam)
    }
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
            let resolved = matrix.resolve_tag(corpus);
            assert_ne!(
                resolved, corpus.tag_rule,
                "corpus `{}` tag_rule `{}` interpolates nothing, so it cannot track the pin",
                corpus.name, corpus.tag_rule
            );
        }
    }
}
