//! Run ecosystem packages' own test suites against DREAM.
//!
//! The corpus tier asks whether DREAM behaves the way the *toolchain's* suites
//! say it should. This tier asks a different question: does the code people
//! actually deploy work? A package's suite is a good VM oracle in proportion to
//! how much of its assertion is VM behaviour rather than package logic, which
//! is why the manifest is short and each entry has to earn its place.
//!
//! ## Not part of any gate
//!
//! `just ecosystem` is explicitly triggered. These suites are heavier than the
//! corpus tier and several bind ports, so they run on their own cadence rather
//! than inside `just gate` or `just preflight`.
//!
//! ## Flakiness is a finding, not a filter
//!
//! Phoenix, Plug and Cowboy run these suites in CI on every release; if they
//! were flaky against OTP their authors would be fixing them. So a suite that
//! is stable on C BEAM and unstable on DREAM is a **DREAM defect**, and one in
//! the areas a deterministic differential cannot reach: socket lifecycle,
//! scheduler fairness, timer accuracy, port handling, teardown ordering. The
//! only thing to exclude is a suite unstable on C BEAM *itself*, and that is
//! worth recording too.

use std::path::Path;
use std::process::Command;

use crate::oracle::workspace_root;

/// One ecosystem package's coordinates.
#[derive(Debug)]
pub(crate) struct Package {
    /// Table key: `rustler`, `phoenix`, ...
    pub(crate) name: String,
    pub(crate) repo: String,
    /// The release to fetch. Written by refresh, checked against `anchor`.
    pub(crate) tag: String,
    /// `tag` dereferenced to an immutable commit.
    pub(crate) commit: String,
    /// Cone sparse-checkout roots.
    pub(crate) paths: Vec<String>,
    /// Which harness drives the suite.
    pub(crate) runner: String,
    /// The in-tree file whose version `tag` must agree with.
    pub(crate) anchor: Anchor,
}

/// Where a package's pinned version is anchored in this repository.
///
/// A tag that tracks something already in the tree gets bumped when that thing
/// does. A tag that tracks nothing rots silently, which is the whole failure
/// mode this manifest exists to avoid.
#[derive(Debug)]
pub(crate) struct Anchor {
    /// Repo-relative path, e.g. `crates/dreamvm-rustler-shim/Cargo.toml`.
    pub(crate) file: String,
    /// Dotted field within it, e.g. `package.version`.
    pub(crate) field: String,
    /// How the tag is spelled from that version, e.g. `rustler-{version}`.
    pub(crate) rule: String,
}

impl Anchor {
    /// The tag this anchor's current value implies.
    fn expected_tag(&self, root: &Path) -> Result<String, String> {
        let path = root.join(&self.file);
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("reading {}: {error}", path.display()))?;
        // A `mix.lock` is Elixir source, not TOML, and it is the anchor this
        // repository already has for every Hex package it pins -- three of them
        // holding 17 packages by exact version and content hash. `field` names
        // the package.
        if path.file_name().and_then(|f| f.to_str()) == Some("mix.lock") {
            let version = mix_lock_version(&text, &self.field)
                .ok_or_else(|| format!("{}: no {} entry", path.display(), self.field))?;
            return Ok(self.rule.replace("{version}", &version));
        }
        let parsed: toml::Value = toml::from_str(&text)
            .map_err(|error| format!("parsing {}: {error}", path.display()))?;
        let mut cursor = &parsed;
        for segment in self.field.split('.') {
            cursor = cursor
                .get(segment)
                .ok_or_else(|| format!("{} has no {}", path.display(), self.field))?;
        }
        let version = cursor
            .as_str()
            .ok_or_else(|| format!("{}: {} is not a string", path.display(), self.field))?;
        Ok(self.rule.replace("{version}", version))
    }
}

/// The version `mix.lock` records for `package`.
///
/// Entries look like:
///
/// ```text
///   "phoenix": {:hex, :phoenix, "1.8.9", "a63ed09...", [:mix], [...], "hexpm", "3477e2d..."},
/// ```
///
/// The version is the third element -- the first quoted string AFTER the two
/// atoms -- so a plain "first quoted value on the line" read would return the
/// package name instead.
fn mix_lock_version(text: &str, package: &str) -> Option<String> {
    let needle = format!("\"{package}\": {{:hex, :{package}, \"");
    let rest = text.split_once(&needle)?.1;
    let (version, _) = rest.split_once('"')?;
    Some(version.to_owned())
}

pub(crate) fn manifest_path(root: &Path) -> std::path::PathBuf {
    root.join("ecosystem-matrix.toml")
}

/// Parse `ecosystem-matrix.toml`.
pub(crate) fn load(root: &Path) -> Result<Vec<Package>, String> {
    let path = manifest_path(root);
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("reading {}: {error}", path.display()))?;
    let parsed: toml::Value =
        toml::from_str(&text).map_err(|error| format!("parsing {}: {error}", path.display()))?;
    let table = parsed
        .get("package")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("{} has no [package.*] tables", path.display()))?;

    let mut packages = Vec::new();
    for (name, entry) in table {
        let field = |key: &str| -> Result<String, String> {
            entry
                .get(key)
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("{}: [package.{name}] has no {key}", path.display()))
        };
        let anchor_table = entry
            .get("anchor")
            .ok_or_else(|| format!("{}: [package.{name}] has no anchor", path.display()))?;
        let anchor_field = |key: &str| -> Result<String, String> {
            anchor_table
                .get(key)
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("{}: [package.{name}].anchor has no {key}", path.display()))
        };
        packages.push(Package {
            name: name.clone(),
            repo: field("repo")?,
            tag: field("tag")?,
            commit: field("commit")?,
            paths: entry
                .get("paths")
                .and_then(toml::Value::as_array)
                .ok_or_else(|| format!("{}: [package.{name}] has no paths", path.display()))?
                .iter()
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect(),
            runner: field("runner")?,
            anchor: Anchor {
                file: anchor_field("file")?,
                field: anchor_field("field")?,
                rule: anchor_field("rule")?,
            },
        });
    }
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(packages)
}

/// `cargo xtask check-ecosystem-anchors` -- every pinned tag still agrees with
/// the in-tree version it tracks.
///
/// Offline and cheap, so it belongs in the integrity tier. It cannot catch a
/// package whose upstream moved without our anchor moving; that is what refresh
/// is for.
pub(crate) fn check_anchors() -> Result<(), String> {
    let root = workspace_root()?;
    let packages = load(&root)?;
    let mut stale = Vec::new();
    for package in &packages {
        // A rule that interpolates nothing tracks nothing: it would agree with
        // itself forever and the entry would be an orphan literal wearing an
        // anchor's name. The corpus manifest enforces the same property on its
        // `tag_rule`.
        if !package.anchor.rule.contains("{version}") {
            stale.push(format!(
                "  {}: anchor rule {:?} interpolates nothing, so it cannot track {} {}",
                package.name, package.anchor.rule, package.anchor.file, package.anchor.field
            ));
            continue;
        }
        let expected = package.anchor.expected_tag(&root)?;
        if expected != package.tag {
            stale.push(format!(
                "  {}: tag is {:?} but {} {} implies {:?}",
                package.name, package.tag, package.anchor.file, package.anchor.field, expected
            ));
        }
    }
    if stale.is_empty() {
        eprintln!(
            "check-ecosystem-anchors: {} package(s) agree with their anchors -- ok",
            packages.len()
        );
        return Ok(());
    }
    Err(format!(
        "ecosystem package tags disagree with the in-tree versions they track:\n{}\n\
         Bump the anchor and the tag together, then re-resolve the commit with \
         `cargo xtask ecosystem refresh`.",
        stale.join("\n")
    ))
}

/// `cargo xtask ecosystem <run|list|refresh> [package] [selector]`.
///
/// `selector` narrows the run WITHIN a package and is passed to that package's
/// runner in its own vocabulary -- for `exunit-mix` a test path, optionally
/// with `:line`, exactly as `mix test` takes it. Chasing one failure should not
/// mean re-running everything.
///
/// It narrows which TESTS run, not which code compiles: `mix test` builds the
/// project first, and for a package with native crates that is the dominant
/// cost. Narrowing that further would mean editing the upstream project's
/// `mix.exs`, which defeats the point of running its suite unmodified.
pub(crate) fn cmd_ecosystem(
    action: Option<&str>,
    name: Option<&str>,
    selector: Option<&str>,
) -> Result<(), String> {
    let root = workspace_root()?;
    let packages = load(&root)?;
    match action {
        Some("list") => {
            // With a package named, list what can be selected inside it rather
            // than repeating the one-line summary.
            if let Some(wanted) = name {
                let package = packages
                    .iter()
                    .find(|p| p.name == wanted)
                    .ok_or_else(|| format!("no ecosystem package named {wanted:?}"))?;
                return list_selectors(&root, package);
            }
            for package in &packages {
                eprintln!(
                    "{:<12} {} @ {} ({}, {})",
                    package.name,
                    package.repo,
                    package.tag,
                    package.runner,
                    package.paths.join(", ")
                );
            }
            Ok(())
        }
        Some("run") => {
            let selected: Vec<&Package> = match name {
                Some(wanted) => packages.iter().filter(|p| p.name == wanted).collect(),
                None => packages.iter().collect(),
            };
            if selected.is_empty() {
                return Err(format!(
                    "no ecosystem package named {:?}; `cargo xtask ecosystem list` shows them",
                    name.unwrap_or("")
                ));
            }
            if selected.len() > 1 && selector.is_some() {
                return Err(
                    "a selector narrows one package; name the package too, e.g. \
                     `cargo xtask ecosystem run rustler test/atom_test.exs`"
                        .to_owned(),
                );
            }
            for package in selected {
                run_package(&root, package, selector)?;
            }
            Ok(())
        }
        Some("refresh") => refresh(&root, &packages),
        _ => Err("usage: cargo xtask ecosystem <run|list|refresh> [package] [selector]".to_owned()),
    }
}

/// Re-resolve every package's tag to a commit and rewrite the manifest.
fn refresh(root: &Path, packages: &[Package]) -> Result<(), String> {
    let path = manifest_path(root);
    let mut text = std::fs::read_to_string(&path)
        .map_err(|error| format!("reading {}: {error}", path.display()))?;
    for package in packages {
        // The tag comes from the anchor, so a bumped shim moves the tag here.
        let tag = package.anchor.expected_tag(root)?;
        let commit = crate::upstream_corpus::resolve_tag_commit(&package.repo, &tag)?;
        let header = format!("[package.{}]", package.name);
        text = crate::upstream_corpus::replace_field(&text, &header, "tag", &package.tag, &tag)?;
        text = crate::upstream_corpus::replace_field(
            &text,
            &header,
            "commit",
            &package.commit,
            &commit,
        )?;
        eprintln!("ecosystem: {} -> {tag} ({commit})", package.name);
    }
    std::fs::write(&path, text).map_err(|error| format!("writing {}: {error}", path.display()))?;
    Ok(())
}

/// Drive a Gleam project's gleeunit suite on C BEAM and on DREAM.
///
/// `gleam test` is a native binary that compiles the project and then starts
/// the BEAM itself, so which VM runs the tests is decided entirely by what
/// `erl` resolves to on `PATH`. The DREAM side therefore runs with a link
/// directory of DREAM's own multi-call entries as the ONLY `PATH` element --
/// the same recipe `install_gleam_interop_development_tools` uses for the
/// worked example, and the reason it is `env_clear` rather than a prepend: with
/// any other entry the compiler can silently borrow the host's `erl`, `erlc` or
/// `escript` and the run would prove nothing.
///
/// `gleam test` fetches Hex dependencies on first use, so this tier needs
/// network access the same way the Mix runner does.
fn run_gleeunit(
    root: &Path,
    package: &Package,
    checkout: &Path,
    selector: Option<&str>,
) -> Result<(), String> {
    let project = package
        .paths
        .first()
        .filter(|first| first.as_str() != ".")
        .map_or_else(|| checkout.to_path_buf(), |first| checkout.join(first));
    if !project.join("gleam.toml").is_file() {
        return Err(format!(
            "package {}: {} has no gleam.toml",
            package.name,
            project.display()
        ));
    }
    let gleam = dreamvm_test_toolchain::gleam_executable().map_err(|e| e.to_string())?;
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().map_err(|e| e.to_string())?;

    // A home and cache inside the work tree: `gleam` writes package caches, and
    // a shared one would let two engines -- or two packages -- interfere.
    let home = project.join(".dream-home");
    let cache = project.join(".dream-cache");
    std::fs::create_dir_all(&home).map_err(|e| format!("creating {}: {e}", home.display()))?;
    std::fs::create_dir_all(&cache).map_err(|e| format!("creating {}: {e}", cache.display()))?;

    // DREAM's own tool entries, so `erl` under this PATH is DREAM.
    let tools = project.join(".dream-tools");
    let dream = crate::corpus::dream_binary(root)?;
    let linked = Command::new(&dream)
        .current_dir(&project)
        .arg("link")
        .arg(&tools)
        .output()
        .map_err(|e| format!("creating DREAM tool entries: {e}"))?;
    if !linked.status.success() {
        return Err(format!(
            "creating DREAM tool entries failed (exit {:?}):\n{}",
            linked.status.code(),
            String::from_utf8_lossy(&linked.stderr)
        ));
    }

    for (engine, path) in [("cbeam", otp.root().join("bin")), ("dream", tools.clone())] {
        eprintln!("ecosystem: {} under {engine} ...", package.name);
        let mut command = Command::new(&gleam);
        command.arg("test");
        // `gleam test -- <args>` forwards to the test runner; gleeunit takes a
        // module name, so a selector names a module rather than a file.
        if let Some(selector) = selector {
            command.arg("--").arg(selector);
        }
        let output = command
            .current_dir(&project)
            .env_clear()
            .env("HOME", &home)
            .env("XDG_CACHE_HOME", &cache)
            .env("PATH", &path)
            // Set on BOTH engines, so this stays a comparison of equals. See
            // `NO_INLINE_COMPILER_OPTIONS` in xtask's `main`: Gleam emits
            // `inline` on every generated module and one `gleam_stdlib` module
            // then makes DREAM allocate without bound.
            .env("ERL_COMPILER_OPTIONS", "[no_inline]")
            .env("DREAM_LOG", "off")
            .env("RUST_LOG", "off")
            .output()
            .map_err(|e| format!("running {} under {engine}: {e}", package.name))?;
        eprintln!("{}", String::from_utf8_lossy(&output.stdout));
        if !output.status.success() {
            eprintln!("{}", String::from_utf8_lossy(&output.stderr));
            eprintln!(
                "ecosystem: {} under {engine} exited {:?}",
                package.name,
                output.status.code()
            );
        }
    }
    Ok(())
}

/// List what a package offers to select, in its runner's vocabulary.
fn list_selectors(root: &Path, package: &Package) -> Result<(), String> {
    let checkout = crate::upstream_corpus::materialize_repo(
        root,
        &package.name,
        &package.repo,
        &package.commit,
        &package.paths,
    )?;
    let project = package
        .paths
        .first()
        .map(|first| checkout.join(first))
        .unwrap_or_else(|| checkout.clone());
    let tests = project.join("test");
    let mut found = Vec::new();
    collect_test_files(&tests, &tests, &mut found);
    found.sort();
    if found.is_empty() {
        eprintln!("{}: no test files under {}", package.name, tests.display());
        return Ok(());
    }
    eprintln!(
        "{}: {} selectable test file(s); pass one to `ecosystem run {}`",
        package.name,
        found.len(),
        package.name
    );
    for file in found {
        eprintln!("  test/{file}");
    }
    Ok(())
}

fn collect_test_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            collect_test_files(root, &path, out);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("exs") {
            continue;
        }
        if let Ok(relative) = path.strip_prefix(root) {
            out.push(relative.to_string_lossy().into_owned());
        }
    }
}

/// Fetch a package and drive its suite on both engines.
fn run_package(root: &Path, package: &Package, selector: Option<&str>) -> Result<(), String> {
    let checkout = crate::upstream_corpus::materialize_repo(
        root,
        &package.name,
        &package.repo,
        &package.commit,
        &package.paths,
    )?;
    match package.runner.as_str() {
        "exunit-mix" => run_exunit_mix(root, package, &checkout, selector),
        "gleeunit" => run_gleeunit(root, package, &checkout, selector),
        other => Err(format!(
            "package {}: unknown runner {other:?}; add it to `run_package`",
            package.name
        )),
    }
}

/// Drive a Mix project's ExUnit suite on C BEAM and on DREAM.
///
/// Output is reported rather than diffed per case: these are `recipe`-tier
/// entries, read by a human. Promoting one to `baselined` means recording
/// per-case verdicts the way the corpus tier does, which is worth doing only
/// once a package has a measured stability record.
fn run_exunit_mix(
    root: &Path,
    package: &Package,
    checkout: &Path,
    selector: Option<&str>,
) -> Result<(), String> {
    let project = package
        .paths
        .first()
        .map(|first| checkout.join(first))
        .unwrap_or_else(|| checkout.to_path_buf());
    if !project.join("mix.exs").is_file() {
        return Err(format!(
            "package {}: {} has no mix.exs",
            package.name,
            project.display()
        ));
    }
    let elixir =
        dreamvm_test_toolchain::ElixirInstallation::discover().map_err(|e| e.to_string())?;

    // Resolve Hex dependencies once, on C BEAM. A package's own suite is
    // written against its own deps, and fetching them is not the thing under
    // test -- doing it under DREAM would confuse a dependency-resolution
    // failure with a VM one.
    let deps = Command::new(elixir.executable("mix").map_err(|e| e.to_string())?)
        .arg("deps.get")
        .current_dir(&project)
        .env("MIX_ENV", "test")
        .status()
        .map_err(|error| format!("mix deps.get for {}: {error}", package.name))?;
    if !deps.success() {
        return Err(format!(
            "package {}: `mix deps.get` failed (exit {:?}); this tier fetches from Hex and \
             needs network access",
            package.name,
            deps.code()
        ));
    }

    for engine in ["cbeam", "dream"] {
        eprintln!("ecosystem: {} under {engine} ...", package.name);
        let mut command = if engine == "cbeam" {
            let mut c = Command::new(elixir.executable("mix").map_err(|e| e.to_string())?);
            c.arg("test");
            c
        } else {
            let mut c = Command::new(crate::corpus::dream_binary(root)?);
            c.args(["mix", "test"]);
            c
        };
        // `mix test <path[:line]>` -- the runner's own vocabulary, passed
        // through rather than reinvented, so anything `mix test` accepts works.
        if let Some(selector) = selector {
            command.arg(selector);
        }
        let output = command
            .current_dir(&project)
            .env("MIX_ENV", "test")
            .env("DREAM_LOG", "off")
            .env("RUST_LOG", "off")
            .output()
            .map_err(|error| format!("running {} under {engine}: {error}", package.name))?;
        eprintln!("{}", String::from_utf8_lossy(&output.stdout));
        if !output.status.success() {
            eprintln!("{}", String::from_utf8_lossy(&output.stderr));
            eprintln!(
                "ecosystem: {} under {engine} exited {:?}",
                package.name,
                output.status.code()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::mix_lock_version;

    /// The version is the THIRD element of the tuple, after the two atoms. A
    /// naive "first quoted string" read returns the package name.
    #[test]
    fn mix_lock_version_reads_the_version_not_the_name() {
        let lock = r#"%{
  "phoenix": {:hex, :phoenix, "1.8.9", "a63ed09", [:mix], [], "hexpm", "3477e2d"},
  "plug": {:hex, :plug, "1.20.3", "deadbeef", [:mix], [], "hexpm", "cafe"},
}
"#;
        assert_eq!(mix_lock_version(lock, "phoenix").as_deref(), Some("1.8.9"));
        assert_eq!(mix_lock_version(lock, "plug").as_deref(), Some("1.20.3"));
        assert_eq!(mix_lock_version(lock, "absent"), None);
    }
}
