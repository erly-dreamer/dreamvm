//! Reject a committed `dream.build.lock` that no longer matches the dependency
//! graph the workspace currently resolves.
//!
//! The nine committed build locks (`examples/*/dream.build.lock`,
//! `examples/ported-nif/dream.build.rustler.lock`, and one per manifest under
//! `acceptance/`) are generated artifacts. `dreamvm build --locked` seeds the
//! assembled crate with the committed lock and then refuses any resolution
//! change, so one moved dependency edge anywhere in the runtime invalidates all
//! of them at once. Before this check, that surfaced only at assembly time: the
//! five `examples/` locks each have their own late preflight stage, so they
//! failed one at a time, a full assembly apart, and the three under
//! `acceptance/` are only assembled by `just acceptance` and so were never
//! reached at all. Nothing in `just gate` looked at any of them.
//!
//! This check resolves without assembling. For each committed lock it writes a
//! throwaway crate whose `[dependencies]` and `[patch.crates-io]` mirror what
//! `dreamvm-cli`'s `generate_cargo_toml` emits, seeds it with the committed
//! lock, and runs `cargo metadata --locked --offline`. That is the same
//! verification `--locked` performs during assembly, minus the compile, so the
//! verdict is the assembly's verdict rather than an approximation of it.
//!
//! ## Why the probe points at the checkout rather than a vendored copy
//!
//! A real assembly unpacks the runtime sources into
//! `.dreamvm/source/dreamvm/` and depends on that copy by path. The copy is
//! this checkout, zipped into the CLI at its build time, so the two resolve the
//! same graph -- and a Cargo lockfile records a path dependency by name and
//! version with no `source` field, so the entries are identical either way.
//! Pointing at `crates/` directly means the check never has to build a
//! distribution CLI to unpack an archive it already has on disk.
//!
//! ## Why anything short of a full comparison would be dishonest
//!
//! `--locked` fails on *any* resolution delta, including a dependency edge
//! moving between two packages that both stay at the same version. On
//! 2026-08-19 the nine locks were stale by exactly one added package
//! (`page_size`) and thirteen changed edges; a check that compared only the
//! package sets -- the narrower shape the backlog entry originally sketched --
//! would have reported `page_size` and stayed silent about `imbl` leaving
//! `dreamvm-bif-maps`, `dreamvm-native-code` reaching three more crates, and
//! ten others. Had that day's `Cargo.toml` churn not happened to add a package,
//! the narrow check would have been green while every assembly stage was red.
//! So the comparison here is the whole graph.
//!
//! ## Drift between this probe and the generator
//!
//! The probe manifest duplicates `build_cmd.rs`'s dependency and patch
//! selection, which is a real coupling: if the generator gains a root
//! dependency or changes the feature set it enables on `dreamvm-cli`, this file
//! must follow. The failure mode is safe by construction, though. A probe that
//! resolves a different graph than the assembly cannot report a stale lock as
//! fresh -- `--locked` rejects extra entries and missing entries alike -- so
//! drift shows up as a stale report that regenerating does not clear, and the
//! failure message says so.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Features `dreamvm build` always enables on the assembled crate's
/// `dreamvm-cli` dependency, whatever the runtime profile.
const CLI_BASE_FEATURES: &[&str] = &["unsafe-arena", "unsafe-jit", "alloc-jemalloc"];

/// The generated crate's package name, fixed by `generate_cargo_toml`.
const ASSEMBLED_PACKAGE: &str = "dreamvm-assembled";

/// The additional `dreamvm-cli` features each `[runtime] profile` selects.
fn profile_features(profile: &str) -> Option<&'static [&'static str]> {
    match profile {
        "minimal" => Some(&[]),
        "otp" => Some(&["embedded-otp"]),
        "elixir" => Some(&["embedded-otp", "embedded-elixir"]),
        _ => None,
    }
}

/// A package identity as a lockfile records it.
type PackageId = (String, String);

/// A resolved lockfile: each package mapped to the dependency names it records.
type LockGraph = BTreeMap<PackageId, BTreeSet<String>>;

/// Reject committed build locks that no longer match the current resolution.
pub(crate) fn cmd_check_build_locks() -> Result<(), String> {
    let root = workspace_root()?;
    let locks = committed_build_locks(&root)?;
    if locks.is_empty() {
        return Err(
            "check-build-locks found no committed `dream.build*.lock`; the enumeration \
             (`git ls-files`) or the naming convention has changed"
                .to_owned(),
        );
    }

    let scratch = tempfile::Builder::new()
        .prefix("dream-build-lock-check-")
        .tempdir()
        .map_err(|error| format!("cannot create a scratch directory: {error}"))?;

    // Every lock is audited even after one fails: they go stale as a family, so
    // reporting the first alone would understate the work by eight.
    let mut failures = Vec::new();
    for lock in &locks {
        if let Err(report) = audit_lock(&root, lock, scratch.path()) {
            failures.push((lock.manifest.clone(), report));
        }
    }

    if failures.is_empty() {
        eprintln!(
            "check-build-locks: ok ({} committed lock(s) match the current resolution)",
            locks.len()
        );
        return Ok(());
    }

    let mut message = String::new();
    for (_, report) in &failures {
        message.push_str(report);
        message.push('\n');
    }
    let manifests: Vec<&Path> = failures
        .iter()
        .map(|(manifest, _)| manifest.as_path())
        .collect();
    message.push_str(&regeneration_guidance(&root, &manifests));
    Err(message)
}

/// The closing paragraph: what to run, and what it means if running it does not
/// help.
fn regeneration_guidance(root: &Path, manifests: &[&Path]) -> String {
    let binary = distribution_cli_path(root);
    let mut text = String::from(
        "\nA committed build lock is a generated artifact. Regenerate the ones named above \
         by re-running the assembly without `--locked`, from the workspace root:\n\n\
         \x20   cargo build -p dreamvm-cli\n",
    );
    for manifest in manifests {
        text.push_str(&format!(
            "\x20   {} build --manifest {}\n",
            binary.display(),
            manifest.display()
        ));
    }
    text.push_str(
        "\nThen review the diff and commit the updated lock(s) -- assembly writes each lock \
         beside its manifest.\n\n\
         If regenerating does NOT clear this, the probe manifest in \
         `crates/xtask/src/check_build_locks.rs` has drifted from \
         `generate_cargo_toml` in `crates/dreamvm-cli/src/build_cmd.rs`; the two describe the \
         same generated crate and must be changed together.\n",
    );
    text
}

/// Where `cargo build -p dreamvm-cli` leaves the CLI, honouring the
/// per-worktree `target-dir`.
fn distribution_cli_path(root: &Path) -> PathBuf {
    let target = cargo_target_directory(root).unwrap_or_else(|| root.join("target"));
    target
        .join("debug")
        .join(format!("dreamvm{}", std::env::consts::EXE_SUFFIX))
}

/// The workspace's configured target directory, or `None` if cargo cannot say.
fn cargo_target_directory(root: &Path) -> Option<PathBuf> {
    let output = Command::new("cargo")
        .current_dir(root)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    // Read the one field without pulling in a deserialization model, matching
    // how the rest of xtask reads generated documents.
    let key = "\"target_directory\":\"";
    let start = text.find(key)? + key.len();
    let end = start + text[start..].find('"')?;
    Some(PathBuf::from(&text[start..end]))
}

/// One committed lock and the build manifest it was generated from.
struct BuildLock {
    /// Repo-relative path of the committed lock.
    lock: PathBuf,
    /// Repo-relative path of the `dream.build*.toml` beside it.
    manifest: PathBuf,
}

/// Every tracked `dream.build*.lock`, enumerated from the repo root.
///
/// Enumerating from `git ls-files` rather than walking `examples/` is
/// deliberate: the three locks under `acceptance/` go stale on exactly the same
/// dependency edges, and nothing in preflight assembles them.
fn committed_build_locks(root: &Path) -> Result<Vec<BuildLock>, String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(["ls-files"])
        .output()
        .map_err(|error| format!("cannot list tracked files: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "`git ls-files` failed (exit {})",
            output.status.code().unwrap_or(-1)
        ));
    }
    let listing = String::from_utf8(output.stdout)
        .map_err(|error| format!("`git ls-files` produced non-UTF-8 output: {error}"))?;

    let mut locks = Vec::new();
    for line in listing.lines() {
        if !(line.ends_with(".lock") && line.contains("dream.build")) {
            continue;
        }
        let lock = PathBuf::from(line);
        let manifest = lock.with_extension("toml");
        if !root.join(&manifest).is_file() {
            return Err(format!(
                "{line} has no build manifest beside it (expected {})",
                manifest.display()
            ));
        }
        locks.push(BuildLock { lock, manifest });
    }
    locks.sort_by(|left, right| left.lock.cmp(&right.lock));
    Ok(locks)
}

/// Verify one committed lock, returning a rendered report when it is stale.
fn audit_lock(root: &Path, lock: &BuildLock, scratch: &Path) -> Result<(), String> {
    let probe = scratch.join(probe_directory_name(&lock.lock));
    std::fs::create_dir_all(probe.join("src"))
        .map_err(|error| format!("cannot create the probe crate directory: {error}"))?;
    std::fs::write(
        probe.join("Cargo.toml"),
        probe_manifest(root, &lock.manifest)?,
    )
    .map_err(|error| format!("cannot write the probe manifest: {error}"))?;
    std::fs::write(probe.join("src/main.rs"), "fn main() {}\n")
        .map_err(|error| format!("cannot write the probe entry point: {error}"))?;

    let committed_text = std::fs::read_to_string(root.join(&lock.lock))
        .map_err(|error| format!("cannot read {}: {error}", lock.lock.display()))?;
    std::fs::write(probe.join("Cargo.lock"), &committed_text)
        .map_err(|error| format!("cannot seed the probe lockfile: {error}"))?;

    let verify = resolve(&probe, true)?;
    if verify.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&verify.stderr).into_owned();
    if !stderr.contains("because --locked was passed") {
        return Err(format!(
            "{}: cargo could not resolve the assembled dependency graph offline.\n\
             Build the workspace once (`cargo fetch` or any `cargo build`) so the registry \
             cache is populated, then re-run.\n{}",
            lock.lock.display(),
            indent(stderr.trim())
        ));
    }

    // The lock is stale. Re-resolve to name what moved; the verdict above is
    // already final, so this run only supplies the diagnosis.
    let update = resolve(&probe, false)?;
    if !update.status.success() {
        return Err(format!(
            "{} is stale, and re-resolving it to report what moved also failed:\n{}",
            lock.lock.display(),
            indent(String::from_utf8_lossy(&update.stderr).trim())
        ));
    }
    let resolved_text = std::fs::read_to_string(probe.join("Cargo.lock"))
        .map_err(|error| format!("cannot read the re-resolved lockfile: {error}"))?;

    let committed = parse_lock(&committed_text, &lock.lock)?;
    let resolved = parse_lock(&resolved_text, Path::new("<re-resolved>"))?;
    Err(render_delta(&lock.lock, &committed, &resolved))
}

/// A filesystem-safe directory name for a repo-relative lock path.
fn probe_directory_name(lock: &Path) -> String {
    lock.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// Run cargo's resolver over the probe crate, with or without `--locked`.
///
/// `--offline` keeps an integrity check off the network. Every package the
/// assembled graph needs is also in the workspace's own lock, so any build of
/// the workspace leaves the cache warm enough; a cold cache fails loudly rather
/// than silently resolving something else.
fn resolve(probe: &Path, locked: bool) -> Result<std::process::Output, String> {
    let mut args = vec!["metadata", "--offline", "--format-version", "1"];
    if locked {
        args.push("--locked");
    }
    Command::new("cargo")
        .current_dir(probe)
        .args(&args)
        .output()
        .map_err(|error| format!("cannot run cargo in the probe crate: {error}"))
}

/// Build the probe crate's `Cargo.toml` from a `dream.build*.toml`.
///
/// Mirrors `generate_cargo_toml` in `crates/dreamvm-cli/src/build_cmd.rs`:
/// the same two runtime root dependencies with the same features, the same
/// native crate entries, and the same three conditional `[patch.crates-io]`
/// redirects. Paths point at this checkout rather than an unpacked copy, which
/// a lockfile cannot distinguish.
fn probe_manifest(root: &Path, manifest_rel: &Path) -> Result<String, String> {
    let manifest_path = root.join(manifest_rel);
    let manifest_dir = manifest_path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", manifest_rel.display()))?
        .to_path_buf();
    let text = std::fs::read_to_string(&manifest_path)
        .map_err(|error| format!("cannot read {}: {error}", manifest_rel.display()))?;
    let manifest: toml::Value = text
        .parse()
        .map_err(|error| format!("cannot parse {}: {error}", manifest_rel.display()))?;

    let profile = manifest
        .get("runtime")
        .and_then(|runtime| runtime.get("profile"))
        .and_then(toml::Value::as_str)
        .ok_or_else(|| format!("{} has no `[runtime] profile`", manifest_rel.display()))?;
    let mut cli_features: Vec<String> = CLI_BASE_FEATURES.iter().map(|f| (*f).to_owned()).collect();
    cli_features.extend(
        profile_features(profile)
            .ok_or_else(|| {
                format!(
                    "{} names an unknown runtime profile {profile:?}",
                    manifest_rel.display()
                )
            })?
            .iter()
            .map(|f| (*f).to_owned()),
    );

    let version = workspace_version(root)?;
    let mut dependencies = format!(
        "dreamvm-cli = {{ version = \"={version}\", path = {}, default-features = false, \
         features = [{}] }}\n\
         dreamvm-native-code = {{ version = \"={version}\", path = {} }}\n",
        toml_string(&root.join("crates/dreamvm-cli").to_string_lossy()),
        cli_features
            .iter()
            .map(|feature| toml_string(feature))
            .collect::<Vec<_>>()
            .join(", "),
        toml_string(&root.join("crates/dreamvm-native-code").to_string_lossy()),
    );

    let entries = manifest
        .get("native")
        .and_then(|native| native.get("crates"))
        .and_then(toml::Value::as_array)
        .map(|array| array.as_slice())
        .unwrap_or_default();

    let mut needs_facade_patch = false;
    let mut needs_liveview_patch = false;
    let mut needs_rustler_patch = false;

    for entry in entries {
        let name = entry
            .get("name")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("{}: a native crate has no name", manifest_rel.display()))?;
        let rustler_shim = entry
            .get("rustler_shim")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        let path = entry
            .get("path")
            .and_then(toml::Value::as_str)
            .map(|path| absolute(&manifest_dir, Path::new(path)));

        let mut parts = Vec::new();
        match (
            entry.get("version").and_then(toml::Value::as_str),
            entry.get("git").and_then(toml::Value::as_str),
            path.as_deref(),
        ) {
            (Some(version), _, _) => parts.push(format!("version = {}", toml_string(version))),
            (None, Some(git), _) => {
                parts.push(format!("git = {}", toml_string(git)));
                if let Some(rev) = entry.get("rev").and_then(toml::Value::as_str) {
                    parts.push(format!("rev = {}", toml_string(rev)));
                }
            }
            (None, None, Some(path)) => {
                parts.push(format!("path = {}", toml_string(&path.to_string_lossy())));
            }
            (None, None, None) => {
                return Err(format!(
                    "{}: native crate {name} names no version, git, or path source",
                    manifest_rel.display()
                ));
            }
        }
        if entry.get("default_features").and_then(toml::Value::as_bool) == Some(false) {
            parts.push("default-features = false".to_owned());
        }
        if let Some(features) = entry.get("features").and_then(toml::Value::as_array) {
            let rendered: Vec<String> = features
                .iter()
                .filter_map(toml::Value::as_str)
                .map(toml_string)
                .collect();
            if !rendered.is_empty() {
                parts.push(format!("features = [{}]", rendered.join(", ")));
            }
        }
        dependencies.push_str(&format!("{name} = {{ {} }}\n", parts.join(", ")));

        // A native crate living outside the runtime's own `crates/` tree names
        // the public SDK the way an external application would, so it resolves
        // `dreamvm-native` (and `dreamvm-liveview`) through a patch. A
        // `rustler_shim` crate reaches the SDK through the shim patch instead,
        // and injecting an unused facade patch would warn.
        let external = path
            .as_deref()
            .is_none_or(|path| !is_runtime_crate(root, path));
        if external && !rustler_shim {
            needs_facade_patch = true;
        }
        if external
            && let Some(path) = path.as_deref()
            && crate_depends_on(path, "dreamvm-liveview")
        {
            needs_liveview_patch = true;
        }
        if rustler_shim {
            needs_rustler_patch = true;
        }
    }

    let mut patches = String::new();
    if needs_facade_patch {
        patches.push_str(&format!(
            "dreamvm-native = {{ version = \"={version}\", path = {} }}\n",
            toml_string(&root.join("crates/dreamvm-native").to_string_lossy())
        ));
    }
    if needs_liveview_patch {
        patches.push_str(&format!(
            "dreamvm-liveview = {{ version = \"={version}\", path = {} }}\n",
            toml_string(&root.join("crates/dreamvm-liveview").to_string_lossy())
        ));
    }
    if needs_rustler_patch {
        patches.push_str(&format!(
            "rustler = {{ path = {} }}\n",
            toml_string(&root.join("crates/dreamvm-rustler-shim").to_string_lossy())
        ));
    }

    let patch_section = if patches.is_empty() {
        String::new()
    } else {
        format!("\n[patch.crates-io]\n{patches}")
    };

    Ok(format!(
        "# GENERATED by `cargo xtask check-build-locks` -- a resolution probe, never built.\n\
         [workspace]\n\
         \n\
         [package]\n\
         name = \"{ASSEMBLED_PACKAGE}\"\n\
         version = \"0.0.0\"\n\
         edition = \"2024\"\n\
         publish = false\n\
         \n\
         [[bin]]\n\
         name = \"dreamvm\"\n\
         path = \"src/main.rs\"\n\
         \n\
         [dependencies]\n\
         {dependencies}{patch_section}"
    ))
}

/// Whether `path` is one of the runtime's own `crates/` members.
///
/// Mirrors `dream_workspace_relative`: a native entry pointing inside
/// `crates/` is carried by the assembled project itself and needs no patch,
/// while anything else (an example, an out-of-tree application) is external.
fn is_runtime_crate(root: &Path, path: &Path) -> bool {
    let (Ok(root), Ok(path)) = (root.canonicalize(), path.canonicalize()) else {
        return false;
    };
    path.strip_prefix(&root)
        .ok()
        .and_then(|relative| {
            relative
                .components()
                .next()
                .map(|first| first.as_os_str() == "crates")
        })
        .unwrap_or(false)
}

/// Whether the crate at `dir` declares a dependency on `package`.
fn crate_depends_on(dir: &Path, package: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(dir.join("Cargo.toml")) else {
        return false;
    };
    let Ok(manifest) = text.parse::<toml::Value>() else {
        return false;
    };
    manifest
        .get("dependencies")
        .and_then(toml::Value::as_table)
        .is_some_and(|dependencies| {
            dependencies.iter().any(|(name, dependency)| {
                name == package
                    || dependency
                        .get("package")
                        .and_then(toml::Value::as_str)
                        .is_some_and(|declared| declared == package)
            })
        })
}

/// Resolve `path` against `base` unless it is already absolute.
fn absolute(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

/// The `[workspace.package] version` the runtime crates share.
fn workspace_version(root: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(root.join("Cargo.toml"))
        .map_err(|error| format!("cannot read the workspace manifest: {error}"))?;
    let manifest: toml::Value = text
        .parse()
        .map_err(|error| format!("cannot parse the workspace manifest: {error}"))?;
    manifest
        .get("workspace")
        .and_then(|workspace| workspace.get("package"))
        .and_then(|package| package.get("version"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "the workspace manifest has no `[workspace.package] version`".to_owned())
}

/// Parse a lockfile into package identities and the edges each records.
fn parse_lock(text: &str, path: &Path) -> Result<LockGraph, String> {
    let document: toml::Value = text
        .parse()
        .map_err(|error| format!("cannot parse {}: {error}", path.display()))?;
    let packages = document
        .get("package")
        .and_then(toml::Value::as_array)
        .ok_or_else(|| format!("{} has no [[package]] entries", path.display()))?;

    let mut graph = LockGraph::new();
    for package in packages {
        let name = package
            .get("name")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("{}: a package entry has no name", path.display()))?;
        let version = package
            .get("version")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("{}: package {name} has no version", path.display()))?;
        let dependencies = package
            .get("dependencies")
            .and_then(toml::Value::as_array)
            .map(|array| {
                array
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        graph.insert((name.to_owned(), version.to_owned()), dependencies);
    }
    Ok(graph)
}

/// Render the difference between a committed lock and the current resolution.
///
/// Version moves are reported as moves rather than as an unrelated addition and
/// removal, because that is what a reader needs to recognise.
fn render_delta(lock: &Path, committed: &LockGraph, resolved: &LockGraph) -> String {
    let added: Vec<&PackageId> = resolved
        .keys()
        .filter(|id| !committed.contains_key(*id))
        .collect();
    let removed: Vec<&PackageId> = committed
        .keys()
        .filter(|id| !resolved.contains_key(*id))
        .collect();

    let moved: Vec<(&str, &str, &str)> = added
        .iter()
        .filter_map(|(name, new_version)| {
            removed
                .iter()
                .find(|(other, _)| other == name)
                .map(|(_, old_version)| (name.as_str(), old_version.as_str(), new_version.as_str()))
        })
        .collect();
    let moved_names: BTreeSet<&str> = moved.iter().map(|(name, _, _)| *name).collect();

    let mut report = format!("{} is stale.\n", lock.display());

    let purely_added: Vec<String> = added
        .iter()
        .filter(|(name, _)| !moved_names.contains(name.as_str()))
        .map(|(name, version)| format!("{name} {version}"))
        .collect();
    if !purely_added.is_empty() {
        report.push_str(&format!(
            "  packages added:   {}\n",
            purely_added.join(", ")
        ));
    }
    let purely_removed: Vec<String> = removed
        .iter()
        .filter(|(name, _)| !moved_names.contains(name.as_str()))
        .map(|(name, version)| format!("{name} {version}"))
        .collect();
    if !purely_removed.is_empty() {
        report.push_str(&format!(
            "  packages removed: {}\n",
            purely_removed.join(", ")
        ));
    }
    if !moved.is_empty() {
        let rendered: Vec<String> = moved
            .iter()
            .map(|(name, old, new)| format!("{name} {old} -> {new}"))
            .collect();
        report.push_str(&format!("  versions moved:   {}\n", rendered.join(", ")));
    }

    let mut edges = Vec::new();
    for (id, committed_deps) in committed {
        let Some(resolved_deps) = resolved.get(id) else {
            continue;
        };
        if committed_deps == resolved_deps {
            continue;
        }
        let gained: Vec<String> = resolved_deps
            .difference(committed_deps)
            .map(|dep| format!("+{dep}"))
            .collect();
        let lost: Vec<String> = committed_deps
            .difference(resolved_deps)
            .map(|dep| format!("-{dep}"))
            .collect();
        edges.push(format!(
            "    {} {}: {}",
            id.0,
            id.1,
            gained
                .into_iter()
                .chain(lost)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !edges.is_empty() {
        report.push_str("  dependency edges changed:\n");
        for edge in edges {
            report.push_str(&edge);
            report.push('\n');
        }
    }
    report
}

/// Indent a block of borrowed text for inclusion in a report.
fn indent(text: &str) -> String {
    text.lines()
        .map(|line| format!("    {line}\n"))
        .collect::<String>()
}

/// Quote a string as a TOML basic string.
fn toml_string(value: &str) -> String {
    format!("{}", toml::Value::String(value.to_owned()))
}

fn workspace_root() -> Result<PathBuf, String> {
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    xtask_dir
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "could not locate workspace root from xtask CARGO_MANIFEST_DIR".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every profile the build manifest accepts must map to a feature set. An
    /// unmapped profile would make the probe resolve a different runtime than
    /// the assembly does.
    #[test]
    fn every_manifest_runtime_profile_selects_cli_features() {
        assert_eq!(profile_features("minimal"), Some([].as_slice()));
        assert_eq!(profile_features("otp"), Some(["embedded-otp"].as_slice()));
        assert_eq!(
            profile_features("elixir"),
            Some(["embedded-otp", "embedded-elixir"].as_slice())
        );
        assert_eq!(profile_features("turbo"), None);
    }

    /// The committed manifests are the check's real input; a profile appearing
    /// there that the probe cannot map is a hard failure, not a skip.
    #[test]
    fn committed_manifests_only_name_profiles_the_probe_understands() {
        let root = workspace_root().expect("workspace root");
        for lock in committed_build_locks(&root).expect("enumerate committed build locks") {
            probe_manifest(&root, &lock.manifest)
                .unwrap_or_else(|error| panic!("{}: {error}", lock.manifest.display()));
        }
    }

    /// The enumeration must reach `acceptance/`, whose locks nothing in
    /// preflight assembles and which were the reason for enumerating from the
    /// repo root rather than walking `examples/`.
    #[test]
    fn enumeration_reaches_acceptance_locks_not_only_examples() {
        let root = workspace_root().expect("workspace root");
        let locks = committed_build_locks(&root).expect("enumerate committed build locks");
        assert!(
            locks.iter().any(|lock| lock.lock.starts_with("acceptance")),
            "no acceptance/ build lock enumerated: {:?}",
            locks.iter().map(|lock| &lock.lock).collect::<Vec<_>>()
        );
        assert!(
            locks.iter().any(|lock| lock.lock.starts_with("examples")),
            "no examples/ build lock enumerated"
        );
        // The Rustler variant shares a directory with `dream.build.lock` and is
        // reached only because the manifest name is derived from the lock's,
        // not hardcoded.
        assert!(
            locks
                .iter()
                .any(|lock| lock.manifest.ends_with("dream.build.rustler.toml")),
            "the Rustler-shim manifest variant was not paired with its lock"
        );
    }

    /// A moved dependency edge with no package-set change is the case a
    /// package-set comparison misses, and the case `--locked` still rejects.
    #[test]
    fn an_edge_that_moves_without_changing_the_package_set_is_reported() {
        let committed = parse_lock(
            "version = 4\n\
             [[package]]\nname = \"a\"\nversion = \"1.0.0\"\ndependencies = [\"c\"]\n\
             [[package]]\nname = \"b\"\nversion = \"1.0.0\"\n\
             [[package]]\nname = \"c\"\nversion = \"1.0.0\"\n",
            Path::new("committed"),
        )
        .expect("parse committed");
        let resolved = parse_lock(
            "version = 4\n\
             [[package]]\nname = \"a\"\nversion = \"1.0.0\"\n\
             [[package]]\nname = \"b\"\nversion = \"1.0.0\"\ndependencies = [\"c\"]\n\
             [[package]]\nname = \"c\"\nversion = \"1.0.0\"\n",
            Path::new("resolved"),
        )
        .expect("parse resolved");

        assert_eq!(
            committed.keys().collect::<Vec<_>>(),
            resolved.keys().collect::<Vec<_>>(),
            "the package sets must be identical for this test to mean anything"
        );
        let report = render_delta(Path::new("x/dream.build.lock"), &committed, &resolved);
        assert!(report.contains("dependency edges changed"), "{report}");
        assert!(report.contains("a 1.0.0: -c"), "{report}");
        assert!(report.contains("b 1.0.0: +c"), "{report}");
        assert!(!report.contains("packages added"), "{report}");
        assert!(!report.contains("packages removed"), "{report}");
    }

    /// A version move reads as one move, not as an unrelated add and remove.
    #[test]
    fn a_version_move_is_reported_as_a_move() {
        let committed = parse_lock(
            "version = 4\n[[package]]\nname = \"yoke\"\nversion = \"0.8.2\"\n",
            Path::new("committed"),
        )
        .expect("parse committed");
        let resolved = parse_lock(
            "version = 4\n[[package]]\nname = \"yoke\"\nversion = \"0.8.3\"\n",
            Path::new("resolved"),
        )
        .expect("parse resolved");
        let report = render_delta(Path::new("x/dream.build.lock"), &committed, &resolved);
        assert!(
            report.contains("versions moved:   yoke 0.8.2 -> 0.8.3"),
            "{report}"
        );
        assert!(!report.contains("packages added"), "{report}");
        assert!(!report.contains("packages removed"), "{report}");
    }

    /// The report has to name the file to regenerate; naming a path inside a
    /// scratch build directory is what made the original failure unactionable.
    #[test]
    fn a_stale_report_names_the_committed_lock() {
        let committed = parse_lock(
            "version = 4\n[[package]]\nname = \"a\"\nversion = \"1.0.0\"\n",
            Path::new("committed"),
        )
        .expect("parse committed");
        let resolved = parse_lock(
            "version = 4\n[[package]]\nname = \"a\"\nversion = \"1.0.0\"\n\
             [[package]]\nname = \"page_size\"\nversion = \"0.6.0\"\n",
            Path::new("resolved"),
        )
        .expect("parse resolved");
        let report = render_delta(
            Path::new("examples/supervised-counter/dream.build.lock"),
            &committed,
            &resolved,
        );
        assert!(
            report.starts_with("examples/supervised-counter/dream.build.lock is stale."),
            "{report}"
        );
        assert!(
            report.contains("packages added:   page_size 0.6.0"),
            "{report}"
        );
    }

    /// The probe must reproduce the generator's conditional patches: a native
    /// crate outside `crates/` resolves the SDK through `[patch.crates-io]`.
    #[test]
    fn an_example_native_crate_gets_the_sdk_facade_patch() {
        let root = workspace_root().expect("workspace root");
        let probe = probe_manifest(
            &root,
            Path::new("examples/supervised-counter/dream.build.toml"),
        )
        .expect("probe manifest");
        assert!(probe.contains("[patch.crates-io]"), "{probe}");
        assert!(probe.contains("dreamvm-native = {"), "{probe}");
        assert!(probe.contains("\"embedded-elixir\""), "{probe}");
        assert!(!probe.contains("rustler = {"), "{probe}");
    }

    /// A `rustler_shim` entry redirects `rustler` and deliberately does not
    /// pull in the facade patch.
    #[test]
    fn a_rustler_shim_entry_patches_rustler_instead_of_the_facade() {
        let root = workspace_root().expect("workspace root");
        let probe = probe_manifest(
            &root,
            Path::new("examples/ported-nif/dream.build.rustler.toml"),
        )
        .expect("probe manifest");
        assert!(probe.contains("rustler = {"), "{probe}");
        assert!(!probe.contains("dreamvm-native = {"), "{probe}");
    }

    /// Tokenboard's LiveView native crate depends on `dreamvm-liveview`, which
    /// the generator patches alongside the facade.
    #[test]
    fn a_liveview_native_crate_gets_the_liveview_patch() {
        let root = workspace_root().expect("workspace root");
        let probe = probe_manifest(&root, Path::new("acceptance/tokenboard.dream.build.toml"))
            .expect("probe manifest");
        assert!(probe.contains("dreamvm-liveview = {"), "{probe}");
        assert!(probe.contains("dreamvm-native = {"), "{probe}");
    }

    /// Per-crate features declared in the manifest reach the probe; dropping
    /// them could resolve a different optional dependency set.
    #[test]
    fn native_crate_features_reach_the_probe() {
        let root = workspace_root().expect("workspace root");
        let probe = probe_manifest(
            &root,
            Path::new("acceptance/tokenboard-v2.dream.build.toml"),
        )
        .expect("probe manifest");
        assert!(probe.contains("features = [\"rule-v1-3\"]"), "{probe}");
    }
}
