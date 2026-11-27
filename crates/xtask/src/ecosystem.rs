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
use std::time::Duration;

use crate::workspace::workspace_root;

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
    /// `recipe` (run both engines and print, read by a human) or `baselined`
    /// (record per-case verdicts and diff them, like the corpus tier).
    pub(crate) tier: String,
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
        if path.file_name().and_then(|f| f.to_str()) == Some("manifest.toml") {
            let parsed: toml::Value = toml::from_str(&text)
                .map_err(|error| format!("parsing {}: {error}", path.display()))?;
            let version = parsed
                .get("packages")
                .and_then(toml::Value::as_array)
                .and_then(|packages| {
                    packages.iter().find_map(|entry| {
                        let name = entry.get("name").and_then(toml::Value::as_str)?;
                        if name == self.field {
                            entry.get("version").and_then(toml::Value::as_str)
                        } else {
                            None
                        }
                    })
                })
                .ok_or_else(|| {
                    format!("{}: no package {} in packages", path.display(), self.field)
                })?;
            return Ok(self.rule.replace("{version}", version));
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
            // `recipe` is the default: a package earns per-case recording once
            // it runs well enough for the verdicts to mean something.
            tier: field("tier").unwrap_or_else(|_| "recipe".to_owned()),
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
        Some("cross") => {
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
                     `cargo xtask ecosystem cross rustler test/atom_test.exs`"
                        .to_owned(),
                );
            }
            for package in selected {
                cross_package(&root, package, selector)?;
            }
            Ok(())
        }
        Some("refresh") => refresh(&root, &packages),
        _ => Err(
            "usage: cargo xtask ecosystem <run|list|refresh|cross> [package] [selector]".to_owned(),
        ),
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
    let gleam = dreamvm_test::toolchain::gleam_executable().map_err(|e| e.to_string())?;
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().map_err(|e| e.to_string())?;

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
            .env("DREAMVM_LOG", "off")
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
    collect_test_files(&tests, &tests, &package.runner, &mut found);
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

fn collect_test_files(root: &Path, dir: &Path, runner: &str, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let target_ext = if runner == "gleeunit" { "gleam" } else { "exs" };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            collect_test_files(root, &path, runner, out);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some(target_ext) {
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

/// Fetch a package and drive the 4-cell crossed-artifact compilation/execution matrix.
fn cross_package(root: &Path, package: &Package, selector: Option<&str>) -> Result<(), String> {
    let checkout = crate::upstream_corpus::materialize_repo(
        root,
        &package.name,
        &package.repo,
        &package.commit,
        &package.paths,
    )?;
    match package.runner.as_str() {
        "exunit-mix" => cross_exunit_mix(root, package, &checkout, selector),
        "gleeunit" => cross_gleeunit(root, package, &checkout, selector),
        other => Err(format!(
            "package {}: unknown runner {other:?}; add it to `cross_package`",
            package.name
        )),
    }
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("creating {}: {e}", to.display()))?;
    for entry in std::fs::read_dir(from)
        .map_err(|e| format!("reading {}: {e}", from.display()))?
        .filter_map(Result::ok)
    {
        let path = entry.path();
        let target = to.join(entry.file_name());
        if path.is_dir() {
            copy_tree(&path, &target)?;
        } else {
            std::fs::copy(&path, &target)
                .map_err(|e| format!("copying {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

fn cross_exunit_mix(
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
        dreamvm_test::toolchain::ElixirInstallation::discover().map_err(|e| e.to_string())?;
    fetch_package_deps(package, &project, &elixir)?;

    // Precompile under both engines
    compile_package(root, package, &project, &elixir, "cbeam")?;
    compile_package(root, package, &project, &elixir, "dream")?;

    let cells = [
        ("cbeam", "cbeam"),
        ("dream", "dream"),
        ("cbeam", "dream"),
        ("dream", "cbeam"),
    ];

    let mut outcomes: std::collections::BTreeMap<(&str, &str), bool> =
        std::collections::BTreeMap::new();

    for (compile_engine, run_engine) in cells {
        eprintln!(
            "ecosystem cross: {} [compiled by {compile_engine}, run by {run_engine}] ...",
            package.name
        );
        let mut command = if run_engine == "cbeam" {
            let mut c = Command::new(elixir.executable("mix").map_err(|e| e.to_string())?);
            c.arg("test");
            c
        } else {
            let mut c = Command::new(crate::corpus::dream_binary(root)?);
            c.args(["mix", "test"]);
            c
        };
        if compile_engine != run_engine {
            command.arg("--no-compile");
        }
        if let Some(selector) = selector {
            command.arg(selector);
        }
        let output = command
            .current_dir(&project)
            .env("MIX_ENV", "test")
            .env("MIX_BUILD_ROOT", build_root(compile_engine))
            .env("DREAMVM_LOG", "off")
            .env("RUST_LOG", "off")
            .output()
            .map_err(|error| {
                format!(
                    "running {} compiled by {compile_engine} under {run_engine}: {error}",
                    package.name
                )
            })?;
        let success = output.status.success();
        eprintln!("{}", String::from_utf8_lossy(&output.stdout));
        if !success {
            eprintln!("{}", String::from_utf8_lossy(&output.stderr));
            eprintln!(
                "ecosystem cross: {} [compiled by {compile_engine}, run by {run_engine}] exited {:?}",
                package.name,
                output.status.code()
            );
        }
        outcomes.insert((compile_engine, run_engine), success);
    }

    let cbeam_cbeam = outcomes[&("cbeam", "cbeam")];
    let dream_dream = outcomes[&("dream", "dream")];
    let cbeam_dream = outcomes[&("cbeam", "dream")];
    let dream_cbeam = outcomes[&("dream", "cbeam")];

    let mut mismatches = Vec::new();
    if cbeam_dream != cbeam_cbeam {
        mismatches.push(format!(
            "crossed cell (cbeam -> dream) result ({cbeam_dream}) disagreed with (cbeam -> cbeam) ({cbeam_cbeam})"
        ));
    }
    if dream_cbeam != dream_dream {
        mismatches.push(format!(
            "crossed cell (dream -> cbeam) result ({dream_cbeam}) disagreed with (dream -> dream) ({dream_dream})"
        ));
    }

    if !mismatches.is_empty() {
        return Err(format!(
            "ecosystem cross for {} detected crossed-artifact divergence:\n{}",
            package.name,
            mismatches.join("\n")
        ));
    }

    Ok(())
}

fn cross_gleeunit(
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
    let gleam = dreamvm_test::toolchain::gleam_executable().map_err(|e| e.to_string())?;
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().map_err(|e| e.to_string())?;

    let home = project.join(".dream-home");
    let cache = project.join(".dream-cache");
    std::fs::create_dir_all(&home).map_err(|e| format!("creating {}: {e}", home.display()))?;
    std::fs::create_dir_all(&cache).map_err(|e| format!("creating {}: {e}", cache.display()))?;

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

    let cbeam_path = otp.root().join("bin");
    let dream_path = tools.clone();

    let build_dir = project.join("build");
    let cbeam_saved = project.join(".dream-build-cbeam");
    let dream_saved = project.join(".dream-build-dream");

    for (engine, path, saved) in [
        ("cbeam", &cbeam_path, &cbeam_saved),
        ("dream", &dream_path, &dream_saved),
    ] {
        let _ = std::fs::remove_dir_all(&build_dir);
        let output = Command::new(&gleam)
            .args(["build", "--target", "erlang"])
            .current_dir(&project)
            .env_clear()
            .env("HOME", &home)
            .env("XDG_CACHE_HOME", &cache)
            .env("PATH", path)
            .env("DREAMVM_LOG", "off")
            .env("RUST_LOG", "off")
            .output()
            .map_err(|e| format!("building {} under {engine}: {e}", package.name))?;
        if !output.status.success() {
            return Err(format!(
                "building {} under {engine} failed (exit {:?}):\n{}",
                package.name,
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let _ = std::fs::remove_dir_all(saved);
        if build_dir.is_dir() {
            copy_tree(&build_dir, saved)
                .map_err(|e| format!("saving build tree for {engine}: {e}"))?;
        }
    }

    let cells = [
        ("cbeam", "cbeam"),
        ("dream", "dream"),
        ("cbeam", "dream"),
        ("dream", "cbeam"),
    ];

    let mut outcomes: std::collections::BTreeMap<(&str, &str), bool> =
        std::collections::BTreeMap::new();

    for (compile_engine, run_engine) in cells {
        eprintln!(
            "ecosystem cross: {} [compiled by {compile_engine}, run by {run_engine}] ...",
            package.name
        );
        let saved = if compile_engine == "cbeam" {
            &cbeam_saved
        } else {
            &dream_saved
        };
        let _ = std::fs::remove_dir_all(&build_dir);
        if saved.is_dir() {
            copy_tree(saved, &build_dir)
                .map_err(|e| format!("restoring build tree for {compile_engine}: {e}"))?;
        }
        let run_path = if run_engine == "cbeam" {
            &cbeam_path
        } else {
            &dream_path
        };
        let mut command = Command::new(&gleam);
        command.arg("test");
        if let Some(selector) = selector {
            command.arg("--").arg(selector);
        }
        let output = command
            .current_dir(&project)
            .env_clear()
            .env("HOME", &home)
            .env("XDG_CACHE_HOME", &cache)
            .env("PATH", run_path)
            .env("DREAMVM_LOG", "off")
            .env("RUST_LOG", "off")
            .output()
            .map_err(|e| {
                format!(
                    "running {} compiled by {compile_engine} under {run_engine}: {e}",
                    package.name
                )
            })?;
        let success = output.status.success();
        eprintln!("{}", String::from_utf8_lossy(&output.stdout));
        if !success {
            eprintln!("{}", String::from_utf8_lossy(&output.stderr));
            eprintln!(
                "ecosystem cross: {} [compiled by {compile_engine}, run by {run_engine}] exited {:?}",
                package.name,
                output.status.code()
            );
        }
        outcomes.insert((compile_engine, run_engine), success);
    }

    let cbeam_cbeam = outcomes[&("cbeam", "cbeam")];
    let dream_dream = outcomes[&("dream", "dream")];
    let cbeam_dream = outcomes[&("cbeam", "dream")];
    let dream_cbeam = outcomes[&("dream", "cbeam")];

    let mut mismatches = Vec::new();
    if cbeam_dream != cbeam_cbeam {
        mismatches.push(format!(
            "crossed cell (cbeam -> dream) result ({cbeam_dream}) disagreed with (cbeam -> cbeam) ({cbeam_cbeam})"
        ));
    }
    if dream_cbeam != dream_dream {
        mismatches.push(format!(
            "crossed cell (dream -> cbeam) result ({dream_cbeam}) disagreed with (dream -> dream) ({dream_dream})"
        ));
    }

    if !mismatches.is_empty() {
        return Err(format!(
            "ecosystem cross for {} detected crossed-artifact divergence:\n{}",
            package.name,
            mismatches.join("\n")
        ));
    }

    Ok(())
}

/// Drive a Mix project's ExUnit suite on C BEAM and on DREAM.
///
/// Two tiers, one runner. `recipe` prints both engines' output for a human to
/// read. `baselined` runs each test FILE separately under `--trace`, parses
/// per-case verdicts with the corpus tier's own ExUnit parser, and records
/// them into the same baseline tree -- so an ecosystem package gets the same
/// per-case discipline as an upstream suite, under `oracles/corpus/<package>/`.
///
/// Per file rather than per run, because that is what a baseline is keyed by:
/// one file's verdicts must be re-recordable without disturbing the rest, and
/// a suite that aborts must not erase the files that already passed.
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
        dreamvm_test::toolchain::ElixirInstallation::discover().map_err(|e| e.to_string())?;

    fetch_package_deps(package, &project, &elixir)?;

    if package.tier == "baselined" {
        return record_exunit_mix(root, package, &project, &elixir, selector);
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
            .env("MIX_BUILD_ROOT", build_root(engine))
            .env("DREAMVM_LOG", "off")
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

/// Record per-case verdicts for every selected test file, on both engines.
///
/// `mix test --trace <file>` prints one line per case, which is the shape the
/// corpus tier's `parse_exunit_trace` already reads -- the ExUnit output
/// format is the same whether the suite belongs to Elixir or to a package, so
/// this reuses that parser rather than growing a second one to keep in step.
fn record_exunit_mix(
    root: &Path,
    package: &Package,
    project: &Path,
    elixir: &dreamvm_test::toolchain::ElixirInstallation,
    selector: Option<&str>,
) -> Result<(), String> {
    let files = match selector {
        Some(selector) => vec![selector.to_owned()],
        None => {
            let tests = project.join("test");
            let mut found = Vec::new();
            collect_test_files(&tests, &tests, &package.runner, &mut found);
            found.sort();
            // Only `_test.exs`: `test/` also holds helpers, fixtures and
            // support modules that `mix test` never runs on their own.
            found
                .into_iter()
                .filter(|file| file.ends_with("_test.exs"))
                .map(|file| format!("test/{file}"))
                .collect()
        }
    };
    if files.is_empty() {
        return Err(format!("package {}: no test files to record", package.name));
    }
    // Both roots before the first measurement, not inside it: each engine
    // compiles its own tree, and a compile that lands in a timed run is
    // recorded as that suite's cost and committed as its budget.
    for engine in ["cbeam", "dream"] {
        eprintln!("ecosystem: compiling {} under {engine} ...", package.name);
        compile_package(root, package, project, elixir, engine)?;
    }
    eprintln!(
        "ecosystem: recording {} file(s) for {} on both engines",
        files.len(),
        package.name
    );

    let mut failures = Vec::new();
    for file in &files {
        match record_one_file(root, package, project, elixir, file) {
            Ok(()) => {}
            Err(error) => {
                eprintln!("  {file}: {error}");
                failures.push(file.clone());
            }
        }
    }
    if failures.is_empty() {
        return Ok(());
    }
    // A file that could not be recorded is reported, not fatal: the rest of
    // the harvest is still worth having, and the named files are the work.
    eprintln!(
        "ecosystem: {} file(s) could not be recorded:\n  {}",
        failures.len(),
        failures.join("\n  ")
    );
    Ok(())
}

/// The `_build` root holding what `engine` compiled, relative to the project.
///
/// Running a package suite is really two engine choices, not one: which engine
/// *compiled* the tree and which engine *runs* it. That makes four cells --
/// compile and run on C BEAM, compile and run on DREAM, and the two crossed
/// pairs. Only the first two are a self-consistent engine; the crossed pairs
/// are the drop-in claim, that a tree built by either engine runs on the other.
///
/// A shared `_build` does not choose between those cells, it *collapses* them.
/// Mix decides "was this built by something else?" from
/// `{System.version(), :erlang.system_info(:otp_release)}`, recorded in
/// `.mix/compile.elixir_scm` and compared by `Mix.Tasks.Loadpaths` and
/// `Mix.Dep.Loader`. DREAM reports exactly what C BEAM reports -- measured
/// `{"1.20.3", ~c"29"}` on both -- so on an engine switch nothing looks stale
/// and nothing is recompiled. Whichever engine reached the directory first
/// compiled the tree and the other simply ran its artifacts. With the recorder
/// running C BEAM first, that put every recorded verdict in the *crossed*
/// cell while the baseline named it DREAM: DREAM's own compile path was never
/// exercised, so a defect in it could not be seen here at all.
///
/// Keying the root by the compiling engine puts the default back on the
/// diagonal -- each engine compiles what it runs -- and leaves the crossed
/// cells reachable on purpose rather than by accident, by pointing one
/// engine's run at the other's root.
///
/// `MIX_BUILD_ROOT` is the documented lever (`Mix.Project.build_path/1` reads
/// it before falling back to `_build`). Mix still appends the `MIX_ENV`
/// subdirectory underneath, so `test` stays separated from any other
/// environment, and nesting the roots inside `_build/` keeps them under the
/// ignore rule the package checkout already has for build output.
fn build_root(engine: &str) -> String {
    format!("_build/{engine}")
}

/// The bare `@moduletag :atom` tags a test file declares about itself.
///
/// A project's `test_helper.exs` may `ExUnit.start(exclude: [...])` a tag that
/// one of its own files then carries, on the understanding that whoever wants
/// that file passes `--include`. Phoenix does exactly this: `test_helper.exs`
/// excludes `:mix_phx_new` and `test/mix/tasks/phx.gen.auth_test.exs` opens
/// with `@moduletag :mix_phx_new`. Naming the file on the command line is NOT
/// enough to defeat the exclude, so the run reported `0 tests, 33 excluded` on
/// both engines: a file present in the corpus, counting for coverage, and
/// measuring nothing.
///
/// Only bare atom tags are returned. `@moduletag capture_log: true` and
/// friends are keyword configuration rather than a selector, and passing them
/// to `--include` would be meaningless.
///
/// A missing or unreadable file yields no tags: this is a convenience read for
/// building the command, and the run itself is where a bad path must be
/// reported.
fn module_tags(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut tags = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("@moduletag :") else {
            continue;
        };
        let tag: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        // `@moduletag :foo` and nothing else on the line. A trailing `,` or
        // `:` means the tag was a keyword key, not a selector.
        if !tag.is_empty() && rest[tag.len()..].trim().is_empty() && !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

/// One test file on ONE engine, as per-case verdicts.
///
/// Shared by recording (which calls it twice) and by `cargo xtask corpus run`
/// (which calls it once, for DREAM, and diffs against the committed baseline)
/// -- so a package suite is verified through exactly the harness that recorded
/// it.
///
/// `compile_engine` selects the `build_root` (`_build/cbeam` or `_build/dream`),
/// while `run_engine` selects the execution binary. Diagonal calls pass
/// `(engine, engine)`; crossed calls pass `("cbeam", "dream")` or `("dream", "cbeam")`
/// with `--no-compile`.
pub(crate) fn run_package_file(
    root: &Path,
    package: &Package,
    project: &Path,
    elixir: &dreamvm_test::toolchain::ElixirInstallation,
    compile_engine: &str,
    run_engine: &str,
    file: &str,
) -> Result<
    (
        std::collections::BTreeMap<String, crate::corpus::Verdict>,
        Duration,
    ),
    String,
> {
    let started = std::time::Instant::now();
    let mut command = if run_engine == "cbeam" {
        let mut c = Command::new(elixir.executable("mix").map_err(|e| e.to_string())?);
        c.arg("test");
        c
    } else {
        let mut c = Command::new(crate::corpus::dream_binary(root)?);
        c.args(["mix", "test"]);
        c
    };
    if compile_engine != run_engine {
        command.arg("--no-compile");
    }
    for tag in module_tags(&project.join(file)) {
        command.arg("--include").arg(tag);
    }
    let output = command
        .arg("--trace")
        .arg(file)
        .current_dir(project)
        .env("MIX_ENV", "test")
        .env("MIX_BUILD_ROOT", build_root(compile_engine))
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .map_err(|error| {
            format!("running {file} compiled by {compile_engine} under {run_engine}: {error}")
        })?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed = crate::corpus::parse_exunit_trace(&text);
    if parsed.is_empty() {
        return Err(format!(
            "{file} compiled by {compile_engine} under {run_engine} produced no per-test lines:\n{text}"
        ));
    }
    let _ = package;
    Ok((parsed, started.elapsed()))
}

/// Resolve a package's Hex dependencies, once, on C BEAM.
///
/// A package's own suite is written against its own deps, and fetching them is
/// not the thing under test -- doing it under DREAM would confuse a
/// dependency-resolution failure with a VM one.
pub(crate) fn fetch_package_deps(
    package: &Package,
    project: &Path,
    elixir: &dreamvm_test::toolchain::ElixirInstallation,
) -> Result<(), String> {
    let deps = Command::new(elixir.executable("mix").map_err(|e| e.to_string())?)
        .arg("deps.get")
        .current_dir(project)
        .env("MIX_ENV", "test")
        // Fetching is engine-independent, but `deps.get` still reads build
        // manifests to decide what is already there, so point it at a root
        // that exists rather than letting it create a third, unused one.
        .env("MIX_BUILD_ROOT", build_root("cbeam"))
        .status()
        .map_err(|error| format!("mix deps.get for {}: {error}", package.name))?;
    if deps.success() {
        return Ok(());
    }
    Err(format!(
        "package {}: `mix deps.get` failed (exit {:?}); this tier fetches from Hex and \
         needs network access",
        package.name,
        deps.code()
    ))
}

/// Compile a package into one engine's build root, so no timed run has to.
///
/// Two reasons this is separate from running a suite, and both are correctness
/// rather than speed.
///
/// A recorded baseline carries a wall budget derived from what the suite
/// actually took. Each engine now compiles its own tree, so whichever suite
/// arrives first would otherwise carry a whole project compile inside its
/// timed region -- Phoenix's is about ten minutes under DREAM -- and commit a
/// budget two orders of magnitude off the suite's real cost. The compile has
/// to happen outside the measurement for the measurement to mean anything.
///
/// The other reason is the parallel fan-out. `corpus-regen-all` starts N
/// workers at once, and with an empty root that is N suites all compiling the
/// same project. Mix guards a build directory with an inter-process lock
/// (`Mix.Project.with_build_lock/2`), so the result is correct rather than
/// racy -- but the losers sit blocked for a full compile printing `Waiting for
/// lock on the build directory`. Compiling up front is the same shape as
/// materialising the corpora before the threads start.
///
/// Idempotent and cheap once warm: Mix finds nothing stale and returns in
/// about a second.
pub(crate) fn compile_package(
    root: &Path,
    package: &Package,
    project: &Path,
    elixir: &dreamvm_test::toolchain::ElixirInstallation,
    engine: &str,
) -> Result<(), String> {
    let mut command = if engine == "cbeam" {
        let mut c = Command::new(elixir.executable("mix").map_err(|e| e.to_string())?);
        c.arg("compile");
        c
    } else {
        let mut c = Command::new(crate::corpus::dream_binary(root)?);
        c.args(["mix", "compile"]);
        c
    };
    let output = command
        .current_dir(project)
        .env("MIX_ENV", "test")
        .env("MIX_BUILD_ROOT", build_root(engine))
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .map_err(|error| format!("compiling {} under {engine}: {error}", package.name))?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "package {} failed to compile under {engine} (exit {:?}); \
         `cargo xtask ecosystem run {}` fetches its dependencies if that is what is \
         missing:\n{}{}",
        package.name,
        output.status.code(),
        package.name,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

/// Resolve a baselined package's checkout and Mix project directory.
pub(crate) fn package_project(
    root: &Path,
    package: &Package,
) -> Result<std::path::PathBuf, String> {
    let checkout = crate::upstream_corpus::materialize_repo(
        root,
        &package.name,
        &package.repo,
        &package.commit,
        &package.paths,
    )?;
    Ok(package
        .paths
        .first()
        .filter(|first| first.as_str() != ".")
        .map_or(checkout.clone(), |first| checkout.join(first)))
}

/// One test file, both engines, into one baseline.
fn record_one_file(
    root: &Path,
    package: &Package,
    project: &Path,
    elixir: &dreamvm_test::toolchain::ElixirInstallation,
    file: &str,
) -> Result<(), String> {
    let (otp, otp_took) = run_package_file(root, package, project, elixir, "cbeam", "cbeam", file)?;
    let (dream, dream_took) =
        run_package_file(root, package, project, elixir, "dream", "dream", file)?;
    let budget = (otp_took.max(dream_took) * 3).max(std::time::Duration::from_secs(120));
    let suite = crate::corpus::SuiteId::new(package.name.clone(), file);
    // Both runs above are `?`, so reaching here means both engines completed:
    // there is no abort to record. ExUnit's trace line carries no
    // machine-readable reason, so the package runner records verdicts alone
    // and the reason comparison stands down for these suites.
    crate::corpus::write_baseline(
        root,
        &suite,
        &crate::corpus::SuiteLog::verdicts_only(otp),
        &crate::corpus::SuiteLog::verdicts_only(dream),
        budget,
        &[],
    )
}

#[cfg(test)]
mod tests {
    use super::mix_lock_version;
    use super::module_tags;

    /// A bare `@moduletag :atom` is a selector and has to reach `--include`;
    /// a keyword `@moduletag key: value` is configuration and must not.
    #[test]
    fn module_tags_reads_selectors_and_skips_keyword_configuration() {
        let dir = std::env::temp_dir().join(format!("dvm-moduletag-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let path = dir.join("some_test.exs");
        std::fs::write(
            &path,
            "defmodule SomeTest do\n  use ExUnit.Case\n\n  @moduletag :mix_phx_new\n  \
             @moduletag capture_log: true\n  @moduletag :slow\n  @moduletag :mix_phx_new\nend\n",
        )
        .expect("write");
        assert_eq!(module_tags(&path), vec!["mix_phx_new", "slow"]);
        // An absent file is not an error here: the run reports a bad path.
        assert!(module_tags(&dir.join("absent_test.exs")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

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

    #[test]
    fn gleam_manifest_anchor_reads_version_from_packages_array() {
        use super::Anchor;
        use std::path::Path;
        let dir = std::env::temp_dir().join(format!("dvm-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let path = dir.join("manifest.toml");
        std::fs::write(
            &path,
            r#"packages = [
  { name = "gleam_otp", version = "1.2.0", build_tools = ["gleam"] },
  { name = "gleam_stdlib", version = "1.0.5", build_tools = ["gleam"] },
]
"#,
        )
        .expect("write");
        let anchor_otp = Anchor {
            file: path.to_string_lossy().into_owned(),
            field: "gleam_otp".to_owned(),
            rule: "v{version}".to_owned(),
        };
        let anchor_stdlib = Anchor {
            file: path.to_string_lossy().into_owned(),
            field: "gleam_stdlib".to_owned(),
            rule: "v{version}".to_owned(),
        };
        assert_eq!(anchor_otp.expected_tag(Path::new("/")).unwrap(), "v1.2.0");
        assert_eq!(
            anchor_stdlib.expected_tag(Path::new("/")).unwrap(),
            "v1.0.5"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_root_distinguishes_engines() {
        use super::build_root;
        assert_eq!(build_root("cbeam"), "_build/cbeam");
        assert_eq!(build_root("dream"), "_build/dream");
    }

    #[test]
    fn collect_test_files_discovers_gleam_tests_for_gleeunit() {
        use super::collect_test_files;
        let dir = std::env::temp_dir().join(format!("dvm-gleeunit-tests-{}", std::process::id()));
        let test_dir = dir.join("test");
        std::fs::create_dir_all(&test_dir).expect("scratch dir");
        std::fs::write(test_dir.join("actor_test.gleam"), "").expect("write");
        std::fs::write(test_dir.join("helper.erl"), "").expect("write");
        std::fs::write(test_dir.join("exs_test.exs"), "").expect("write");
        let mut found_gleam = Vec::new();
        collect_test_files(&dir, &test_dir, "gleeunit", &mut found_gleam);
        assert_eq!(found_gleam, vec!["test/actor_test.gleam"]);
        let mut found_exs = Vec::new();
        collect_test_files(&dir, &test_dir, "exunit-mix", &mut found_exs);
        assert_eq!(found_exs, vec!["test/exs_test.exs"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
