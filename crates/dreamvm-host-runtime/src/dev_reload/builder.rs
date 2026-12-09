#![forbid(unsafe_code)]

//! Zero-config Rustler (`native/*/Cargo.toml`) & workspace leaf-crate discovery and incremental
//! dev `cdylib` compilation (`ADR 0066`).

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn command_output(cmd: &mut Command) -> std::io::Result<Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(feature = "ports")]
    let child = dreamvm_bif_io::port::spawn_command_cloexec(cmd)?;
    #[cfg(not(feature = "ports"))]
    let child = cmd.spawn()?;
    child.wait_with_output()
}

/// Discovered native Rust crate inside a Mix, Gleam, rebar3, or Cargo workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredLeafCrate {
    /// Cargo package name (`name` in `[package]`).
    pub package_name: String,
    /// Name of the library target by Cargo's rule: `[lib] name`, or the
    /// package name with `-` replaced by `_`. Loaded generations are registered
    /// under it, so `my-leaf` and its `libmy_leaf` agree.
    pub crate_ident: String,
    /// Absolute path to the crate's `Cargo.toml`.
    pub manifest_path: PathBuf,
    /// Absolute path to the crate's root directory.
    pub crate_dir: PathBuf,
    /// The library target's root source file: `[lib] path`, or `src/lib.rs`.
    pub lib_root: PathBuf,
    /// Whether the crate depends on `rustler`.
    pub uses_rustler: bool,
    /// Whether the crate depends on a DREAM SDK crate; see [`SdkDependencies::sdk`].
    pub uses_dream_sdk: bool,
    /// The 1-based `Cargo.toml` line of a `[lib] crate-type` that lists no
    /// `rlib`; see [`missing_rlib_crate_type`].
    pub crate_type_without_rlib: Option<usize>,
    /// Directories of the SDK crates the crate depends on by `path`.
    pub sdk_path_deps: Vec<PathBuf>,
    /// Repository URLs of the SDK crates the crate depends on by `git`.
    pub sdk_git_deps: Vec<String>,
}

impl DiscoveredLeafCrate {
    /// The [`crate_ident`](Self::crate_ident) of the leaf that
    /// [`build_dev_leaf_cdylib`] built `cdylib` from, read from its file name.
    /// `None` for a library that function did not build.
    #[must_use]
    pub fn crate_ident_of_cdylib(cdylib: &Path) -> Option<&str> {
        // `libdreamvm_dev_shim_<crate_ident>_<manifest hash>`
        let stem = cdylib.file_stem()?.to_str()?;
        let (ident, _hash) = stem
            .strip_prefix("libdreamvm_dev_shim_")?
            .rsplit_once('_')?;
        Some(ident)
    }
}

/// What one package's dependencies ask of the DREAM SDK, read the same way
/// for `dreamvm build` and for the dev builds of `dreamvm run`, `test`, and
/// `dev`: from `[dependencies]` and `[target.*.dependencies]`, through
/// `package =` renames and `{ workspace = true }` entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SdkDependencies {
    /// Depends on `rustler`.
    pub rustler: bool,
    /// Depends on `dreamvm`, `dreamvm-nif`, or `dreamvm-core-bif`.
    pub sdk: bool,
    /// Directories of the SDK crates depended on by `path`.
    pub sdk_path_deps: Vec<PathBuf>,
    /// Repository URLs of the SDK crates depended on by `git`.
    pub sdk_git_deps: Vec<String>,
}

/// Reads [`SdkDependencies`] from the package manifest `pkg_doc` in `pkg_dir`,
/// resolving `{ workspace = true }` entries against `ws_deps`, the
/// `[workspace.dependencies]` of `workspace_root`.
#[must_use]
pub fn sdk_dependencies(
    pkg_doc: &toml::Table,
    pkg_dir: &Path,
    ws_deps: &toml::Table,
    workspace_root: &Path,
) -> SdkDependencies {
    let mut usage = SdkDependencies::default();
    let mut tables = Vec::new();
    if let Some(deps) = pkg_doc.get("dependencies").and_then(toml::Value::as_table) {
        tables.push(deps);
    }
    if let Some(targets) = pkg_doc.get("target").and_then(toml::Value::as_table) {
        for target_cfg in targets.values().filter_map(toml::Value::as_table) {
            if let Some(deps) = target_cfg
                .get("dependencies")
                .and_then(toml::Value::as_table)
            {
                tables.push(deps);
            }
        }
    }
    for deps in tables {
        for (key, val) in deps {
            let mut actual_pkg = key.as_str();
            let mut path_dep = None;
            let mut git_dep = None;
            if let Some(tbl) = val.as_table() {
                if let Some(p) = tbl.get("package").and_then(toml::Value::as_str) {
                    actual_pkg = p;
                } else if tbl.get("workspace").and_then(toml::Value::as_bool) == Some(true)
                    && let Some(ws_tbl) = ws_deps.get(key).and_then(toml::Value::as_table)
                {
                    if let Some(p) = ws_tbl.get("package").and_then(toml::Value::as_str) {
                        actual_pkg = p;
                    }
                    if let Some(path) = ws_tbl.get("path").and_then(toml::Value::as_str) {
                        path_dep = Some(workspace_root.join(path));
                    }
                    git_dep = ws_tbl.get("git").and_then(toml::Value::as_str);
                }
                if let Some(path) = tbl.get("path").and_then(toml::Value::as_str) {
                    path_dep = Some(pkg_dir.join(path));
                }
                git_dep = tbl.get("git").and_then(toml::Value::as_str).or(git_dep);
            }
            match actual_pkg {
                "rustler" => {
                    usage.rustler = true;
                    continue;
                }
                "dreamvm" | "dreamvm-nif" | "dreamvm-core-bif" => {}
                _ => continue,
            }
            usage.sdk = true;
            usage.sdk_path_deps.extend(path_dep);
            usage.sdk_git_deps.extend(git_dep.map(str::to_owned));
        }
    }
    usage
}

/// The Cargo workspace a package manifest belongs to.
#[derive(Debug, Clone, Default)]
pub struct CargoWorkspace {
    /// The directory of the workspace's root manifest; its `Cargo.lock` is the
    /// lockfile for every member.
    pub root: PathBuf,
    /// The root manifest's `[workspace.dependencies]`.
    pub dependencies: toml::Table,
    /// The root manifest's `[patch]`, by source and then package name.
    pub patches: toml::Table,
}

/// The workspace of the package manifest `manifest_path`, as Cargo resolves it:
/// an explicit `package.workspace`, an enclosing `[workspace]`, or the package
/// itself. Cargo's own diagnostics are returned for a manifest it rejects.
///
/// # Errors
///
/// Returns Cargo's message when it cannot locate the workspace, or the read or
/// parse error of the root manifest it names.
pub fn cargo_workspace(manifest_path: &Path) -> Result<CargoWorkspace, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = command_output(
        Command::new(cargo)
            .args(["locate-project", "--workspace", "--message-format", "plain"])
            .arg("--manifest-path")
            .arg(manifest_path),
    )
    .map_err(|e| {
        format!(
            "cannot run cargo to locate the workspace of {}: {e}",
            manifest_path.display()
        )
    })?;
    if !output.status.success() {
        return Err(format!(
            "cargo cannot locate the workspace of {}: {}",
            manifest_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let located = String::from_utf8_lossy(&output.stdout);
    let root_manifest = PathBuf::from(located.trim());
    let root = root_manifest
        .parent()
        .ok_or_else(|| {
            format!(
                "cargo reported no workspace manifest for {}",
                manifest_path.display()
            )
        })?
        .to_path_buf();
    read_workspace(root)
}

/// What the root manifest in `root` declares for its members.
fn read_workspace(root: PathBuf) -> Result<CargoWorkspace, String> {
    let root_manifest = root.join("Cargo.toml");
    let raw = std::fs::read_to_string(&root_manifest)
        .map_err(|e| format!("cannot read {}: {e}", root_manifest.display()))?;
    let mut doc: toml::Table = toml::from_str(&raw)
        .map_err(|e| format!("cannot parse {}: {e}", root_manifest.display()))?;
    let patches = match doc.remove("patch") {
        Some(toml::Value::Table(patches)) => patches,
        _ => toml::Table::new(),
    };
    let dependencies = doc
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(toml::Value::as_table)
        .cloned()
        .unwrap_or_default();
    Ok(CargoWorkspace {
        root,
        dependencies,
        patches,
    })
}

/// The DREAM checkout that `sdk_crate_dir`, the target of a `path`
/// dependency on an SDK crate such as `dreamvm`, belongs to: the directory
/// whose `crates/` also holds the host runtime and the Rustler shim.
///
/// Cargo cannot redirect a path dependency, so a crate that depends on the
/// SDK this way builds against that checkout's crates and no others.
#[must_use]
pub fn sdk_checkout(sdk_crate_dir: &Path) -> Option<PathBuf> {
    let crates = sdk_crate_dir.parent()?;
    let is_checkout = crates.file_name()? == "crates"
        && crates.join("dreamvm-host-runtime/Cargo.toml").is_file()
        && crates.join("dreamvm-rustler-shim/Cargo.toml").is_file();
    is_checkout.then(|| crates.parent().map(Path::to_path_buf))?
}

/// Whether `sdk_crate_dir` lies in the DREAM checkout `checkout`, compared
/// canonically.
#[must_use]
pub fn in_checkout(sdk_crate_dir: &Path, checkout: &Path) -> bool {
    let canonical = |path: &Path| path.canonicalize().ok();
    sdk_checkout(sdk_crate_dir)
        .and_then(|found| canonical(&found))
        .is_some_and(|found| canonical(checkout) == Some(found))
}

/// The error for a crate that depends on the SDK by path outside the DREAM
/// source this `dreamvm` was built from. Such a crate would link a second
/// copy of every SDK crate, or types whose layout this `dreamvm` does not
/// share.
#[must_use]
pub fn foreign_sdk_path_message(package: &str, sdk_crate_dir: &Path) -> String {
    format!(
        "Rust crate {package:?} depends on {} by path, which is not the DREAM source this \
         `dreamvm` was built from; depend on the SDK by version instead (for example \
         `dreamvm = \"={}\"`), and `dreamvm` supplies it",
        sdk_crate_dir.display(),
        env!("CARGO_PKG_VERSION"),
    )
}

/// The 1-based line of a `[lib] crate-type` in `manifest_text` that lists no
/// linkable Rust library (`rlib` or `lib`), such as Rustler's default
/// `["cdylib"]`.
///
/// DREAM links a native crate into the VM as a Rust library, so such a crate
/// needs `crate-type = ["cdylib", "rlib"]`; the `cdylib` keeps it loadable by
/// stock Erlang/OTP.
#[must_use]
pub fn missing_rlib_crate_type(manifest_text: &str) -> Option<usize> {
    #[derive(serde::Deserialize)]
    struct Manifest {
        lib: Option<Lib>,
    }
    #[derive(serde::Deserialize)]
    struct Lib {
        #[serde(rename = "crate-type")]
        crate_type: Option<toml::Spanned<Vec<String>>>,
    }
    let types = toml::from_str::<Manifest>(manifest_text)
        .ok()?
        .lib?
        .crate_type?;
    if types
        .get_ref()
        .iter()
        .any(|kind| matches!(kind.as_str(), "rlib" | "lib"))
    {
        return None;
    }
    let start = types.span().start;
    Some(manifest_text[..start].matches('\n').count() + 1)
}

/// A compiler diagnostic extracted from `cargo --message-format=json`. The
/// collector skips cargo's `aborting due to ...` cascade summaries and keeps
/// the primary errors it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevCompileDiagnostic {
    /// Source file path.
    pub file: String,
    /// 1-based line number.
    pub line: usize,
    /// 1-based column number.
    pub column: usize,
    /// Primary compiler message.
    pub message: String,
    /// Rendered rustc/elixir snippet.
    pub rendered: String,
}

impl fmt::Display for DevCompileDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.rendered.is_empty() {
            write!(
                f,
                "{}:{}:{}: {}",
                self.file, self.line, self.column, self.message
            )
        } else {
            write!(f, "{}", self.rendered.trim_end())
        }
    }
}

/// The directories of `project_root` that hold Rust crates by convention:
/// `native`, `crates`, and each directory in them. Symlinks are not followed.
#[must_use]
pub fn conventional_crate_dirs(project_root: &Path) -> Vec<PathBuf> {
    let is_real_dir = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    let mut dirs = Vec::new();
    for group in ["crates", "native"].map(|name| project_root.join(name)) {
        if !is_real_dir(&group) {
            continue;
        }
        let mut members: Vec<PathBuf> = std::fs::read_dir(&group)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| is_real_dir(path))
            .collect();
        members.sort();
        dirs.push(group);
        dirs.extend(members);
    }
    dirs
}

/// The `Cargo.toml` in `dir`, unless it is a link to a file outside
/// `project_root`. Only a configured manifest may name a crate elsewhere.
#[must_use]
pub fn manifest_inside(project_root: &Path, dir: &Path) -> Option<PathBuf> {
    let manifest = dir.join("Cargo.toml");
    let physical = manifest.canonicalize().ok()?;
    let root = project_root.canonicalize().ok()?;
    (physical.is_file() && physical.starts_with(root)).then_some(manifest)
}

/// Discovers zero-config leaf Rust crates under `project_root` (`native/*/Cargo.toml` and
/// `crates/*/Cargo.toml`). Symlinks that leave the project, and symlinked directories, are not
/// followed; name such a crate in `[rust] manifest` instead.
///
/// # Errors
///
/// Returns the first leaf manifest that cannot be read, parsed or placed in a
/// Cargo workspace, with the reason.
pub fn discover_leaf_rust_crates(project_root: &Path) -> Result<Vec<DiscoveredLeafCrate>, String> {
    let mut out = Vec::new();
    for dir in conventional_crate_dirs(project_root) {
        if dir.parent() != Some(project_root)
            && let Some(manifest) = manifest_inside(project_root, &dir)
        {
            out.extend(parse_leaf_manifest(&manifest)?);
        }
    }
    Ok(out)
}

/// Parses a single `Cargo.toml` into a [`DiscoveredLeafCrate`]; `Ok(None)` for
/// a manifest that is not a library package (a virtual workspace or a binary).
///
/// # Errors
///
/// Returns the reason when the manifest cannot be read or parsed, or Cargo
/// rejects it or its workspace.
pub fn parse_leaf_manifest(manifest_path: &Path) -> Result<Option<DiscoveredLeafCrate>, String> {
    if read_manifest(manifest_path)?.1.contains_key("package") {
        leaf_in_workspace(manifest_path, &workspace_metadata(manifest_path)?)
    } else {
        Ok(None)
    }
}

fn read_manifest(manifest_path: &Path) -> Result<(String, toml::Table), String> {
    let raw = std::fs::read_to_string(manifest_path)
        .map_err(|e| format!("cannot read {}: {e}", manifest_path.display()))?;
    let doc = toml::from_str(&raw)
        .map_err(|e| format!("cannot parse {}: {e}", manifest_path.display()))?;
    Ok((raw, doc))
}

/// The package at `manifest_path` as a leaf crate, when `metadata`, the
/// [`workspace_metadata`] of its workspace, lists a library target for it.
/// Cargo decides whether there is one and what it is called, so `autolib` and
/// `[lib]` mean what they mean to `cargo build`.
///
/// # Errors
///
/// Returns the reason when the manifest or its workspace's cannot be read.
pub fn leaf_in_workspace(
    manifest_path: &Path,
    metadata: &serde_json::Value,
) -> Result<Option<DiscoveredLeafCrate>, String> {
    let Some(crate_dir) = manifest_path.parent().map(Path::to_path_buf) else {
        return Ok(None);
    };
    let Some(package) = package_at(metadata, manifest_path) else {
        return Ok(None);
    };
    // A procedural macro runs inside the compiler; there is nothing to link.
    let library = package["targets"].as_array().and_then(|targets| {
        targets.iter().find(|target| {
            ["lib", "rlib", "cdylib", "dylib", "staticlib"]
                .iter()
                .any(|kind| lists(&target["kind"], kind))
        })
    });
    let (Some(library), Some(package_name)) = (library, package["name"].as_str()) else {
        return Ok(None);
    };
    let (Some(target_name), Some(source)) =
        (library["name"].as_str(), library["src_path"].as_str())
    else {
        return Ok(None);
    };
    // Cargo reports absolute paths; keep the caller's spelling of the crate.
    let lib_root = package["manifest_path"]
        .as_str()
        .and_then(|manifest| {
            Path::new(source)
                .strip_prefix(Path::new(manifest).parent()?)
                .ok()
        })
        .map_or_else(|| PathBuf::from(source), |inside| crate_dir.join(inside));

    let (raw, doc) = read_manifest(manifest_path)?;
    let root = metadata["workspace_root"]
        .as_str()
        .map_or_else(|| crate_dir.clone(), PathBuf::from);
    let workspace = read_workspace(root)?;
    let deps = sdk_dependencies(&doc, &crate_dir, &workspace.dependencies, &workspace.root);
    let linkable = ["lib", "rlib"]
        .iter()
        .any(|kind| lists(&library["crate_types"], kind));

    Ok(Some(DiscoveredLeafCrate {
        // Older Cargo versions report the package's hyphens.
        crate_ident: target_name.replace('-', "_"),
        package_name: package_name.to_owned(),
        manifest_path: manifest_path.to_path_buf(),
        crate_dir,
        lib_root,
        uses_rustler: deps.rustler,
        uses_dream_sdk: deps.sdk,
        crate_type_without_rlib: (!linkable).then(|| missing_rlib_crate_type(&raw).unwrap_or(1)),
        sdk_path_deps: deps.sdk_path_deps,
        sdk_git_deps: deps.sdk_git_deps,
    }))
}

/// Whether the JSON array `list` holds `value`.
fn lists(list: &serde_json::Value, value: &str) -> bool {
    list.as_array()
        .is_some_and(|items| items.iter().any(|item| item == value))
}

/// The package of `metadata` whose manifest is `manifest_path`.
fn package_at<'a>(
    metadata: &'a serde_json::Value,
    manifest_path: &Path,
) -> Option<&'a serde_json::Value> {
    let manifest = manifest_path.canonicalize().ok()?;
    metadata["packages"].as_array()?.iter().find(|package| {
        package["manifest_path"]
            .as_str()
            .and_then(|path| Path::new(path).canonicalize().ok())
            .is_some_and(|path| path == manifest)
    })
}

/// `cargo metadata --no-deps`: the members of the workspace `manifest_path`
/// belongs to, with their targets. It resolves no dependencies.
///
/// # Errors
///
/// Returns Cargo's message when it cannot read the workspace.
pub fn workspace_metadata(manifest_path: &Path) -> Result<serde_json::Value, String> {
    cargo_metadata(manifest_path, &["--no-deps"])
}

/// `cargo metadata` for `manifest_path`. Without `--no-deps` it resolves every
/// dependency.
fn cargo_metadata(manifest_path: &Path, options: &[&str]) -> Result<serde_json::Value, String> {
    run_cargo_metadata(manifest_path, options, &mut cargo_command())
}

fn cargo_command() -> Command {
    Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
}

/// [`cargo_metadata`] with the directory and environment of `cargo`.
fn run_cargo_metadata(
    manifest_path: &Path,
    options: &[&str],
    cargo: &mut Command,
) -> Result<serde_json::Value, String> {
    let output = command_output(
        cargo
            .args(["metadata", "--format-version", "1"])
            .args(options)
            .arg("--manifest-path")
            .arg(manifest_path),
    )
    .map_err(|e| {
        format!(
            "cannot run `cargo metadata` for {}: {e}; install Rust from https://rustup.rs",
            manifest_path.display()
        )
    })?;
    if !output.status.success() {
        return Err(format!(
            "cargo cannot read {}: {}",
            manifest_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("`cargo metadata` printed invalid JSON: {e}"))
}

#[derive(Clone, Debug, PartialEq)]
struct LeafCargoProfileSpec {
    /// Profile section name written into the wrapper's `Cargo.toml` (`[profile.<section>]`).
    toml_section: String,
    /// Optional `inherits = "..."` line for custom Cargo profiles (omitted for built-in profiles).
    inherits: Option<&'static str>,
    /// `opt-level`: an integer, or `"s"` or `"z"`.
    opt_level: toml::Value,
    /// `debug-assertions` matching the host binary.
    debug_assertions: bool,
    /// Extra `cargo build` profile arguments (`[]`, `["--release"]`, or `["--profile", name]`).
    cargo_args: Vec<String>,
    /// Whether `dreamvm-host-runtime` needs `force-dev-reload` in this profile.
    force_dev_reload: bool,
}

impl LeafCargoProfileSpec {
    fn from_host_flags(profile_flags: &str, host_debug_assertions: bool) -> Self {
        let (host_profile, raw_opt) = profile_flags
            .split_once(":opt=")
            .unwrap_or((profile_flags, "0"));
        let opt_level = match raw_opt.parse::<i64>() {
            Ok(level) => toml::Value::Integer(level),
            Err(_) if raw_opt.is_empty() => toml::Value::Integer(0),
            Err(_) => toml::Value::String(raw_opt.to_owned()),
        };
        match host_profile {
            "" | "debug" | "dev" => Self {
                toml_section: "dev".to_owned(),
                inherits: None,
                opt_level,
                debug_assertions: host_debug_assertions,
                cargo_args: Vec::new(),
                force_dev_reload: !host_debug_assertions,
            },
            "release" => Self {
                toml_section: "release".to_owned(),
                inherits: None,
                opt_level,
                debug_assertions: host_debug_assertions,
                cargo_args: vec!["--release".to_owned()],
                force_dev_reload: true,
            },
            "test" => Self {
                toml_section: "test".to_owned(),
                inherits: None,
                opt_level,
                debug_assertions: host_debug_assertions,
                cargo_args: vec!["--profile".to_owned(), "test".to_owned()],
                force_dev_reload: !host_debug_assertions,
            },
            "bench" => Self {
                toml_section: "bench".to_owned(),
                inherits: None,
                opt_level,
                debug_assertions: host_debug_assertions,
                cargo_args: vec!["--profile".to_owned(), "bench".to_owned()],
                force_dev_reload: true,
            },
            custom => Self {
                toml_section: custom.to_owned(),
                inherits: Some(if host_debug_assertions {
                    "dev"
                } else {
                    "release"
                }),
                opt_level,
                debug_assertions: host_debug_assertions,
                cargo_args: vec!["--profile".to_owned(), custom.to_owned()],
                force_dev_reload: !host_debug_assertions,
            },
        }
    }

    /// The `[profile]` table holding this one profile.
    fn profile_table(&self) -> toml::Table {
        let mut profile = toml::Table::new();
        if let Some(base) = self.inherits {
            profile.insert("inherits".to_owned(), base.into());
        }
        profile.insert("opt-level".to_owned(), self.opt_level.clone());
        profile.insert("debug-assertions".to_owned(), self.debug_assertions.into());
        toml::Table::from_iter([(self.toml_section.clone(), profile.into())])
    }
}

/// The SDK packages a leaf may name, and each one's directory under the DREAM
/// `crates/`. The wrapper supplies these from the host's sources.
const SUPPLIED_PACKAGES: &[(&str, &str)] = &[
    ("rustler", "dreamvm-rustler-shim"),
    ("dreamvm", "dreamvm"),
    ("dreamvm-nif", "dreamvm-nif"),
    ("dreamvm-core-bif", "dreamvm-core-bif"),
    ("dreamvm-resources", "dreamvm-resources"),
];

/// DREAM's public repository, without scheme or `.git`.
const DREAM_REPOSITORY: &str = "github.com/erly-dreamer/dreamvm";

/// Whether `url` names [`DREAM_REPOSITORY`] over HTTPS or SSH.
fn is_dream_repository(url: &str) -> bool {
    let Some(location) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("ssh://git@"))
    else {
        return false;
    };
    let location = location.trim_end_matches('/');
    location
        .strip_suffix(".git")
        .unwrap_or(location)
        .eq_ignore_ascii_case(DREAM_REPOSITORY)
}

/// A `{ path = ... }` dependency on `dir`.
fn path_dependency(dir: &Path) -> Result<toml::Table, String> {
    let path = dir.to_str().ok_or_else(|| {
        format!(
            "{} is not valid UTF-8, which Cargo.toml requires",
            dir.display()
        )
    })?;
    Ok(toml::Table::from_iter([("path".to_owned(), path.into())]))
}

/// The wrapper's `[patch]`: the `[patch]` of the leaf's own workspace, which
/// Cargo reads only from a root manifest, with the SDK packages replaced by the
/// host's for crates.io and for every DREAM Git URL the leaf names.
fn wrapper_patches(
    leaf: &DiscoveredLeafCrate,
    workspace: CargoWorkspace,
    dream_crates_dir: &Path,
) -> Result<toml::Table, String> {
    let mut patches = workspace.patches;
    for source in patches
        .iter_mut()
        .filter_map(|(_, source)| source.as_table_mut())
    {
        source.retain(|name, spec| {
            let package = spec.get("package").and_then(toml::Value::as_str);
            let package = package.unwrap_or(name);
            !is_supplied_package(package)
        });
        for (_, spec) in source.iter_mut() {
            if let Some(path) = spec.get("path").and_then(toml::Value::as_str) {
                let absolute = path_dependency(&workspace.root.join(path))?;
                if let Some(spec) = spec.as_table_mut() {
                    spec.extend(absolute);
                }
            }
        }
    }
    let mut supplied = toml::Table::new();
    for (package, dir) in SUPPLIED_PACKAGES {
        let dependency = path_dependency(&dream_crates_dir.join(dir))?;
        supplied.insert((*package).to_owned(), dependency.into());
    }
    let sources = std::iter::once("crates-io").chain(leaf.sdk_git_deps.iter().map(String::as_str));
    for source in sources {
        let table = patches
            .entry(source)
            .or_insert_with(|| toml::Table::new().into());
        if let Some(table) = table.as_table_mut() {
            table.extend(supplied.clone());
        }
    }
    patches.retain(|_, source| source.as_table().is_none_or(|table| !table.is_empty()));
    Ok(patches)
}

/// The wrapper's `Cargo.toml`.
fn wrapper_manifest(
    leaf: &DiscoveredLeafCrate,
    workspace: CargoWorkspace,
    wrapper_pkg: &str,
    dream_crates_dir: &Path,
    profile: &LeafCargoProfileSpec,
) -> Result<String, String> {
    // The runtime crate carries exactly the host's layout-relevant features,
    // so the two agree on every type that crosses the boundary.
    // `dev-reload-leaf` leaves the host's allocator table out of the leaf, so
    // the leaf's allocator can only find the host's.
    let mut features = vec!["dev-reload", "dev-reload-leaf"];
    if profile.force_dev_reload {
        features.push("force-dev-reload");
    }
    features.extend(
        crate::dev_reload::abi::ABI_FEATURES
            .split(',')
            .filter(|name| !name.is_empty()),
    );
    let mut runtime = path_dependency(&dream_crates_dir.join("dreamvm-host-runtime"))?;
    runtime.insert("default-features".to_owned(), false.into());
    runtime.insert("features".to_owned(), features.into());

    let mut user_leaf = path_dependency(&leaf.crate_dir)?;
    user_leaf.insert("package".to_owned(), leaf.package_name.as_str().into());

    let mut dependencies = toml::Table::from_iter([
        ("user_leaf".to_owned(), user_leaf.into()),
        ("dreamvm-host-runtime".to_owned(), runtime.into()),
    ]);
    let linked = ["dreamvm-core-bif", "dreamvm-resources"]
        .into_iter()
        .chain(leaf.uses_rustler.then_some("rustler"));
    for (package, dir) in linked.filter_map(|name| {
        SUPPLIED_PACKAGES
            .iter()
            .find(|(package, _)| *package == name)
    }) {
        let dependency = path_dependency(&dream_crates_dir.join(dir))?;
        dependencies.insert((*package).to_owned(), dependency.into());
    }

    let package = toml::Table::from_iter([
        ("name".to_owned(), wrapper_pkg.into()),
        ("version".to_owned(), env!("CARGO_PKG_VERSION").into()),
        ("edition".to_owned(), "2024".into()),
        ("publish".to_owned(), false.into()),
    ]);
    let lib = toml::Table::from_iter([("crate-type".to_owned(), vec!["cdylib"].into())]);
    let manifest = toml::Table::from_iter([
        ("package".to_owned(), package.into()),
        ("workspace".to_owned(), toml::Table::new().into()),
        ("profile".to_owned(), profile.profile_table().into()),
        ("lib".to_owned(), lib.into()),
        ("dependencies".to_owned(), dependencies.into()),
        (
            "patch".to_owned(),
            wrapper_patches(leaf, workspace, dream_crates_dir)?.into(),
        ),
    ]);
    toml::to_string(&manifest).map_err(|e| format!("cannot render the dev build wrapper: {e}"))
}

/// Why the packages Cargo resolved for a wrapper cannot be loaded into this
/// host: an SDK package that comes from somewhere other than
/// `dream_crates_dir`, so its types would not be the host's.
fn foreign_sdk_package(
    metadata: &serde_json::Value,
    leaf: &DiscoveredLeafCrate,
    dream_crates_dir: &Path,
) -> Option<String> {
    let host = dream_crates_dir.canonicalize().ok()?;
    let packages = metadata["packages"].as_array()?;
    let is_host_package = |package: &serde_json::Value| {
        package["manifest_path"].as_str().is_some_and(|path| {
            Path::new(path)
                .canonicalize()
                .is_ok_and(|manifest| manifest.starts_with(&host))
        })
    };
    packages.iter().find_map(|package| {
        let name = package["name"].as_str()?;
        let is_sdk = is_supplied_package(name)
            || packages
                .iter()
                .any(|other| other["name"] == name && is_host_package(other));
        let manifest = Path::new(package["manifest_path"].as_str()?);
        if !is_sdk || is_host_package(package) {
            return None;
        }
        let version = package["version"].as_str().unwrap_or("?");
        let source = package["source"]
            .as_str()
            .map_or_else(|| manifest.display().to_string(), str::to_owned);
        let supplied_dir = if name == "rustler" {
            "dreamvm-rustler-shim"
        } else {
            name
        };
        let wanted = metadata["packages"]
            .as_array()?
            .iter()
            .find(|other| {
                other["manifest_path"].as_str().is_some_and(|path| {
                    Path::new(path).parent().and_then(Path::file_name)
                        == Some(std::ffi::OsStr::new(supplied_dir))
                }) && other["source"].is_null()
            })
            .and_then(|other| other["version"].as_str())
            .unwrap_or(env!("CARGO_PKG_VERSION"));
        Some(format!(
            "Rust crate {:?} resolves `{name}` {version} from {source}, which is not the copy \
             this `dreamvm` was built with; depend on it by version so `dreamvm` can supply \
             it, for example `{name} = \"={wanted}\"`, in this crate and in any crate it uses",
            leaf.package_name
        ))
    })
}

/// The Git revision of the DREAM checkout `checkout`, or `None` for sources
/// that are not a Git checkout of their own, such as the ones an installed
/// `dreamvm` unpacks inside a user's project.
fn checkout_revision(checkout: &Path) -> Option<String> {
    let output = command_output(
        Command::new("git")
            .arg("-C")
            .arg(checkout)
            .args(["rev-parse", "--show-toplevel", "HEAD"])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE"),
    )
    .ok()
    .filter(|output| output.status.success())?;
    let text = String::from_utf8(output.stdout).ok()?;
    let (toplevel, revision) = text.trim_end().rsplit_once('\n')?;
    (Path::new(toplevel).canonicalize().ok()? == checkout.canonicalize().ok()?)
        .then(|| revision.to_owned())
}

fn is_supplied_package(name: &str) -> bool {
    SUPPLIED_PACKAGES
        .iter()
        .any(|(package, _)| *package == name)
}

/// Whether a `[patch]` in `patches` takes an SDK package from Git.
fn patches_sdk_from_git(patches: &toml::Table) -> bool {
    patches
        .values()
        .filter_map(toml::Value::as_table)
        .flatten()
        .any(|(name, spec)| {
            let package = spec.get("package").and_then(toml::Value::as_str);
            let package = package.unwrap_or(name);
            spec.get("git").is_some() && package != "rustler" && is_supplied_package(package)
        })
}

/// Refuse a leaf whose own workspace resolves an SDK package from Git at a
/// revision other than the host's, whether a dependency or a `[patch]` names
/// the repository.
///
/// Cargo runs in the leaf's directory, so its `.cargo/config.toml` counts as it
/// does for the user. A workspace that Cargo cannot resolve is refused only
/// when it names a Git SDK: one that names a version which is not on crates.io
/// resolves once the wrapper supplies it.
fn check_git_sdk(
    leaf: &DiscoveredLeafCrate,
    workspace: &CargoWorkspace,
    dream_crates_dir: &Path,
) -> Result<(), String> {
    let names_git = !leaf.sdk_git_deps.is_empty() || patches_sdk_from_git(&workspace.patches);
    let manifest = std::path::absolute(&leaf.manifest_path)
        .map_err(|e| format!("cannot resolve {}: {e}", leaf.manifest_path.display()))?;
    let mut cargo = cargo_command();
    cargo.current_dir(&leaf.crate_dir);
    if !names_git {
        // Working offline should not delay every build.
        cargo.env("CARGO_NET_RETRY", "0");
    }
    let metadata = match run_cargo_metadata(&manifest, &[], &mut cargo) {
        Ok(metadata) => metadata,
        Err(message) if names_git => return Err(message),
        Err(_) => return Ok(()),
    };
    let host_revision = dream_crates_dir.parent().and_then(checkout_revision);
    match foreign_git_sdk(&metadata, leaf, dream_crates_dir, host_revision.as_deref()) {
        Some(message) => Err(message),
        None => Ok(()),
    }
}

/// Why a leaf that takes the SDK from Git did not ask for the SDK this host
/// supplies. `metadata` is Cargo's resolution of the leaf's own manifest: the
/// wrapper replaces every SDK package, so only here are the requested sources
/// and revisions still visible. A leaf with no SDK package from Git asks for
/// none in particular.
fn foreign_git_sdk(
    metadata: &serde_json::Value,
    leaf: &DiscoveredLeafCrate,
    dream_crates_dir: &Path,
    host_revision: Option<&str>,
) -> Option<String> {
    let by_id = |list: &'static str, key: &str, id: &str| {
        metadata
            .pointer(list)?
            .as_array()?
            .iter()
            .find(|item| item[key] == id)
    };
    // The leaf's own dependencies, not those of its workspace neighbours.
    let mut pending: Vec<&str> = package_at(metadata, &leaf.manifest_path)
        .and_then(|package| package["id"].as_str())
        .into_iter()
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    let mut requested = std::collections::BTreeMap::new();
    let mut from_git = false;
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        if let Some(package) = by_id("/packages", "id", id)
            && let Some(name) = package["name"].as_str()
        {
            let source = package["source"].as_str();
            let (url, revision) = source
                .and_then(|source| source.strip_prefix("git+"))
                .and_then(|source| source.rsplit_once('#'))
                .map_or((None, None), |(url, revision)| {
                    (url.split('?').next(), Some(revision))
                });
            let from_dream = url.is_some_and(is_dream_repository);
            let is_host_path = source.is_none()
                && package["manifest_path"].as_str().is_some_and(|manifest| {
                    dream_crates_dir.canonicalize().is_ok_and(|host| {
                        Path::new(manifest)
                            .canonicalize()
                            .is_ok_and(|manifest| manifest.starts_with(host))
                    })
                });
            // A leaf can ask for upstream Rustler before the wrapper supplies
            // the compatible shim. A package from DREAM's own Git repo still
            // carries that repo's revision.
            let is_sdk = from_dream || (name != "rustler" && is_supplied_package(name));
            from_git |= is_sdk && url.is_some();
            let matches_host =
                is_host_path || (from_dream && revision.is_some() && revision == host_revision);
            if is_sdk && !matches_host {
                let shown = source.or(package["manifest_path"].as_str()).unwrap_or("?");
                requested.entry(shown).or_insert(name);
            }
        }
        let dependencies =
            by_id("/resolve/nodes", "id", id).and_then(|node| node["deps"].as_array());
        pending.extend(dependencies.into_iter().flatten().filter_map(|dependency| {
            let linked = dependency["dep_kinds"]
                .as_array()
                .is_none_or(|kinds| kinds.iter().any(|kind| kind["kind"] != "dev"));
            dependency["pkg"].as_str().filter(|_| linked)
        }));
    }
    if !from_git || requested.is_empty() {
        return None;
    }
    let requested: Vec<String> = requested
        .iter()
        .map(|(source, name)| format!("`{name}` from {source}"))
        .collect();
    let host = host_revision.map_or_else(
        || "has no Git revision to compare with".to_owned(),
        |revision| format!("was built from revision {revision}"),
    );
    Some(format!(
        "Rust crate {:?} resolves {}, but this `dreamvm` {host}; depend on the SDK by version \
         instead (for example `dreamvm = \"={}\"`), and `dreamvm` supplies it",
        leaf.package_name,
        requested.join(" and "),
        env!("CARGO_PKG_VERSION"),
    ))
}

/// Builds a synthetic `dreamvm_dev_reload` wrapper `cdylib` around `leaf` inside `work_dir`
/// (`$CARGO_TARGET_DIR/dream-dev-rustler/`), patching `rustler` to `dream_workspace_crates_dir`
/// without requiring any `unsafe` inside the user's crate (`#![forbid(unsafe_code)]` stays intact!).
///
/// # Errors
///
/// Returns [`DevCompileDiagnostic`] entries when `cargo build` fails; cargo's
/// `aborting due to ...` cascade summaries are filtered and the primary
/// errors are kept.
pub fn build_dev_leaf_cdylib(
    leaf: &DiscoveredLeafCrate,
    dream_crates_dir: &Path,
    work_dir: &Path,
    cargo_target_dir: &Path,
) -> Result<PathBuf, Vec<DevCompileDiagnostic>> {
    build_dev_leaf_cdylib_with(
        leaf,
        dream_crates_dir,
        work_dir,
        cargo_target_dir,
        |cdylib, _| Ok(cdylib.to_path_buf()),
    )
}

/// [`build_dev_leaf_cdylib`], handing the library to `capture` before another
/// process may rebuild it, along with Cargo's resolved wrapper metadata.
/// The next build of the same leaf replaces the file,
/// so a caller that shares its Cargo target with others links or copies it
/// there.
///
/// # Errors
///
/// As [`build_dev_leaf_cdylib`], and the message `capture` returns.
pub fn build_dev_leaf_cdylib_with<T>(
    leaf: &DiscoveredLeafCrate,
    dream_crates_dir: &Path,
    work_dir: &Path,
    cargo_target_dir: &Path,
    capture: impl FnOnce(&Path, serde_json::Value) -> Result<T, String>,
) -> Result<T, Vec<DevCompileDiagnostic>> {
    if let Some(line) = leaf.crate_type_without_rlib {
        return Err(vec![DevCompileDiagnostic {
            file: leaf.manifest_path.display().to_string(),
            line,
            column: 1,
            message: format!(
                "`{}` builds no Rust library for DREAM to link into the VM; add \"rlib\" to its \
                 [lib] crate-type, for example `crate-type = [\"cdylib\", \"rlib\"]`",
                leaf.package_name
            ),
            rendered: String::new(),
        }]);
    }
    // A leaf may name the SDK by path only inside the checkout whose crates
    // the wrapper links; any other copy would not share this host's types.
    if let Some(path) = leaf.sdk_path_deps.iter().find(|path| {
        !dream_crates_dir
            .parent()
            .is_some_and(|checkout| in_checkout(path, checkout))
    }) {
        return Err(manifest_diagnostic(
            leaf,
            foreign_sdk_path_message(&leaf.package_name, path),
        ));
    }
    if let Some(url) = leaf
        .sdk_git_deps
        .iter()
        .find(|url| !is_dream_repository(url))
    {
        return Err(manifest_diagnostic(
            leaf,
            format!(
                "Rust crate {:?} depends on the DREAM SDK from {url}, which is not DREAM's \
                 repository (https://{DREAM_REPOSITORY}); depend on the SDK by version instead \
                 (for example `dreamvm = \"={}\"`), and `dreamvm` supplies it",
                leaf.package_name,
                env!("CARGO_PKG_VERSION"),
            ),
        ));
    }
    // A workspace Cargo cannot read fails the build below with Cargo's reason.
    let workspace = cargo_workspace(&leaf.manifest_path).unwrap_or_default();
    check_git_sdk(leaf, &workspace, dream_crates_dir)
        .map_err(|message| manifest_diagnostic(leaf, message))?;
    let wrapper_pkg = wrapper_package_name(leaf);
    let wrapper_ident = wrapper_pkg.replace('-', "_");
    let wrapper_dir = work_dir.join(&wrapper_pkg);
    let src_dir = wrapper_dir.join("src");
    if let Err(e) = std::fs::create_dir_all(&src_dir) {
        return Err(vec![DevCompileDiagnostic {
            file: wrapper_dir.display().to_string(),
            line: 1,
            column: 1,
            message: format!("failed to create dev build directory: {e}"),
            rendered: String::new(),
        }]);
    }
    // Another `dreamvm` may be building the same leaf with other features or
    // sources. It waits until this build's library has been captured.
    let _wrapper_lock = lock_wrapper(&wrapper_dir).map_err(|e| {
        manifest_diagnostic(leaf, format!("cannot lock {}: {e}", wrapper_dir.display()))
    })?;

    // The leaf's `.dreamvm_abi_stamp` must carry the host's exact profile and
    // optimization flags, including custom Cargo profiles (`release-fast`, `bench`, etc.).
    let profile_spec = LeafCargoProfileSpec::from_host_flags(
        env!("DREAMVM_DEV_PROFILE_FLAGS"),
        cfg!(debug_assertions),
    );
    let cargo_toml = wrapper_manifest(
        leaf,
        workspace,
        &wrapper_pkg,
        dream_crates_dir,
        &profile_spec,
    )
    .map_err(|message| manifest_diagnostic(leaf, message))?;

    let rustler_glue = if leaf.uses_rustler {
        r#"
    if vtable.host_rustler_dispatch_fn != 0 {
        let proxy: rustler::__private::HostNifDispatchFn =
            unsafe { core::mem::transmute(vtable.host_rustler_dispatch_fn) };
        rustler::__private::install_host_nif_dispatch_proxy(proxy);
    }
    if vtable.host_rustler_current_domain_fn != 0 && vtable.host_rustler_alloc_erased_fn != 0 {
        let cur_dom: rustler::__private::HostCurrentDomainFn =
            unsafe { core::mem::transmute(vtable.host_rustler_current_domain_fn) };
        let alloc_erased: rustler::__private::HostAllocErasedFn =
            unsafe { core::mem::transmute(vtable.host_rustler_alloc_erased_fn) };
        rustler::__private::install_host_resource_proxies(cur_dom, alloc_erased);
    }
    // The host publishes what is staged here once it accepts this load.
    if vtable.host_rustler_register_resource_fn != 0 {
        let reg_res: fn(&'static str, &'static str, &'static str, fn(&mut rustler::core_rustler::runtime::CoreModuleNifLoader), u32) =
            unsafe { core::mem::transmute(vtable.host_rustler_register_resource_fn) };
        for r in ::dreamvm_resources::inventory::iter::<rustler::__private::CoreRustlerResourceInit> {
            reg_res(r.module, r.native_impl, r.registration.name(), r.register_fn, vtable.dylib_gen);
        }
    }
    if vtable.host_rustler_register_module_fn != 0 {
        let reg_mod: fn(&'static str, &'static str, Option<rustler::__private::CoreModuleLoadFn>, u32) =
            unsafe { core::mem::transmute(vtable.host_rustler_register_module_fn) };
        for m in ::dreamvm_resources::inventory::iter::<rustler::__private::CoreRustlerModuleInit> {
            reg_mod(m.module, m.native_impl, m.load, vtable.dylib_gen);
        }
    }
"#
    } else {
        ""
    };

    let pkg_lit = &leaf.crate_ident;
    let lib_rs = format!(
        r#"#![allow(unsafe_code)]
use user_leaf as _;

#[global_allocator]
static __DREAMVM_DEV_ALLOC: dreamvm_host_runtime::dev_reload::DevHostProxyAlloc =
    dreamvm_host_runtime::dev_reload::DevHostProxyAlloc::new();

#[unsafe(no_mangle)]
pub static __DREAMVM_ABI_STAMP: dreamvm_host_runtime::dev_reload::AbiStamp =
    dreamvm_host_runtime::dev_reload::AbiStamp::HOST;

#[unsafe(no_mangle)]
pub extern "C" fn __dreamvm_dev_register(
    vtable_ptr: *const dreamvm_host_runtime::dev_reload::DreamDevHostVtable,
) -> i32 {{
    let Some(vtable) = (unsafe {{ vtable_ptr.as_ref() }}) else {{
        return -1;
    }};
    __DREAMVM_DEV_ALLOC.bind_host(vtable);
    if !__DREAMVM_DEV_ALLOC.is_bound_to_host() {{
        return -2;
    }}
    let reg_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {{
        let crate_str = dreamvm_host_runtime::dev_reload::DevStaticStr::from_static({pkg_lit:?});
        for reg in ::dreamvm_resources::inventory::iter::<dreamvm_core_bif::CoreBifRegistration> {{
            // `dreamvm_liveview` calls reach this leaf through its provider below.
            if reg.reentrant.is_some() || reg.module == "dreamvm_liveview" {{
                continue;
            }}
            (vtable.submit_bif)(vtable.collector_ctx, crate_str, core::ptr::from_ref(reg));
        }}
        for factory in ::dreamvm_resources::inventory::iter::<dreamvm_core_bif::dev_abi::DevReentrantBifFactory> {{
            let rreg = (factory.build)();
            unsafe {{
                (vtable.submit_reentrant_bif)(vtable.collector_ctx, crate_str, core::ptr::from_ref(&rreg));
            }}
        }}
        for rlayout in ::dreamvm_resources::inventory::iter::<dreamvm_resources::DevResourceLayoutInfo> {{
            if let Some(install) = rlayout.install_reborrower {{
                install();
            }}
            dreamvm_resources::register_dev_resource_layout_shaped(
                (rlayout.rust_type)(),
                rlayout.label,
                rlayout.layout_hash,
                vtable.dylib_gen,
                rlayout.size,
                rlayout.align,
                Some(rlayout.live),
            );
            let rty = dreamvm_host_runtime::dev_reload::DevStaticStr::from_static((rlayout.rust_type)());
            let lbl = dreamvm_host_runtime::dev_reload::DevStaticStr::from_static(rlayout.label);
            (vtable.submit_resource_layout)(
                vtable.collector_ctx,
                rty,
                lbl,
                rlayout.layout_hash,
                rlayout.size,
                rlayout.align,
                None,
            );
        }}
        for slayout in ::dreamvm_resources::inventory::iter::<dreamvm_resources::DevServiceLayoutInfo> {{
            let svc = dreamvm_host_runtime::dev_reload::DevStaticStr::from_static(slayout.service_name);
            let rty = dreamvm_host_runtime::dev_reload::DevStaticStr::from_static((slayout.rust_type)());
            (vtable.submit_service_layout)(
                vtable.collector_ctx,
                svc,
                rty,
                slayout.layout_hash,
                slayout.supports_state_migration,
            );
        }}
        for view in ::dreamvm_resources::inventory::iter::<dreamvm_core_bif::dev_abi::DevLiveViewSpec> {{
            let name = dreamvm_host_runtime::dev_reload::DevStaticStr::from_static(view.name);
            (vtable.submit_liveview)(vtable.collector_ctx, name, (view.fingerprint)());
        }}
        for factory in ::dreamvm_resources::inventory::iter::<dreamvm_core_bif::dev_abi::DevLiveViewProviderFactory> {{
            let provider: &'static _ = Box::leak(Box::new((factory.build)()));
            (vtable.submit_liveview_provider)(vtable.collector_ctx, core::ptr::from_ref(provider));
        }}
        dreamvm_host_runtime::dev_reload::submit_native_children(vtable);
        {rustler_glue}
    }}));
    match reg_res {{
        Ok(()) => 0,
        Err(payload) => {{
            let mut cur = Some(payload);
            for _ in 0..4 {{
                let Some(p) = cur.take() else {{ break; }};
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(p))) {{
                    Ok(()) => break,
                    Err(next) => cur = Some(next),
                }}
            }}
            if let Some(p) = cur {{
                core::mem::forget(p);
            }}
            -3
        }}
    }}
}}
"#
    );

    // The lockfile seeds the wrapper with the versions the host was built
    // with; a stale copy left by an earlier build would pin others.
    let ws_lock = dream_crates_dir
        .parent()
        .map(|r| r.join("Cargo.lock"))
        .filter(|lock| lock.is_file())
        .and_then(|lock| std::fs::read_to_string(lock).ok());
    let generated = [
        (wrapper_dir.join("Cargo.toml"), Some(cargo_toml)),
        (src_dir.join("lib.rs"), Some(lib_rs)),
        (wrapper_dir.join("Cargo.lock"), ws_lock),
    ];
    for (path, content) in generated {
        let Some(content) = content else { continue };
        if let Err(e) = write_if_changed(&path, &content) {
            return Err(vec![DevCompileDiagnostic {
                file: path.display().to_string(),
                line: 1,
                column: 1,
                message: format!("failed to write the dev build wrapper: {e}"),
                rendered: String::new(),
            }]);
        }
    }

    // Cargo's own resolution decides what the leaf links, including crates it
    // reaches indirectly, so it is checked before anything is compiled.
    let wrapper_toml = wrapper_dir.join("Cargo.toml");
    let metadata = cargo_metadata(&wrapper_toml, &[]).map_err(|message| {
        manifest_diagnostic(
            leaf,
            format!(
                "{message}\nnote: this `dreamvm` supplies DREAM SDK {} to `{}`",
                env!("CARGO_PKG_VERSION"),
                leaf.package_name
            ),
        )
    })?;
    if let Some(message) = foreign_sdk_package(&metadata, leaf, dream_crates_dir) {
        return Err(manifest_diagnostic(leaf, message));
    }

    let mut cmd = Command::new("cargo");
    cmd.arg("build")
        .arg("--manifest-path")
        .arg(&wrapper_toml)
        .arg("--message-format=json")
        .env("CARGO_TARGET_DIR", cargo_target_dir);
    for arg in &profile_spec.cargo_args {
        cmd.arg(arg);
    }
    configure_dev_reload_rustflags(
        &mut cmd,
        std::env::var("CARGO_ENCODED_RUSTFLAGS").ok().as_deref(),
        std::env::var("RUSTFLAGS").ok().as_deref(),
        profile_spec.force_dev_reload,
    );

    let output = command_output(&mut cmd).map_err(|e| {
        vec![DevCompileDiagnostic {
            file: leaf.manifest_path.display().to_string(),
            line: 1,
            column: 1,
            message: format!("failed to spawn cargo build: {e}"),
            rendered: String::new(),
        }]
    })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut built_artifact: Option<PathBuf> = None;
    let mut diagnostics = Vec::new();

    for line in stdout.lines() {
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match val.get("reason").and_then(|r| r.as_str()) {
            Some("compiler-artifact") => {
                if val
                    .get("target")
                    .and_then(|t| t.get("name"))
                    .and_then(|n| n.as_str())
                    == Some(wrapper_ident.as_str())
                    && let Some(filenames) = val.get("filenames").and_then(|f| f.as_array())
                {
                    for f in filenames {
                        if let Some(p) = f.as_str()
                            && (p.ends_with(".so") || p.ends_with(".dylib"))
                        {
                            built_artifact = Some(PathBuf::from(p));
                        }
                    }
                }
            }
            Some("compiler-message") => {
                if let Some(msg) = val.get("message")
                    && msg.get("level").and_then(|l| l.as_str()) == Some("error")
                {
                    let text = msg
                        .get("message")
                        .and_then(|m| m.as_str())
                        .unwrap_or("compile error")
                        .to_owned();
                    // Filter cargo's cascade summary: it repeats the abort
                    // once per failed unit, and the primary errors above
                    // already name the causes.
                    if text.starts_with("aborting due to ") {
                        continue;
                    }
                    let rendered = msg
                        .get("rendered")
                        .and_then(|r| r.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let (file, line_no, col_no) = msg
                        .get("spans")
                        .and_then(|s| s.as_array())
                        .and_then(|arr| {
                            arr.iter()
                                .find(|sp| {
                                    sp.get("is_primary").and_then(|b| b.as_bool()) == Some(true)
                                })
                                .or_else(|| arr.first())
                        })
                        .map_or_else(
                            || (leaf.manifest_path.display().to_string(), 1, 1),
                            |sp| {
                                (
                                    sp.get("file_name")
                                        .and_then(|f| f.as_str())
                                        .unwrap_or("<unknown>")
                                        .to_owned(),
                                    sp.get("line_start").and_then(|n| n.as_u64()).unwrap_or(1)
                                        as usize,
                                    sp.get("column_start").and_then(|n| n.as_u64()).unwrap_or(1)
                                        as usize,
                                )
                            },
                        );
                    diagnostics.push(DevCompileDiagnostic {
                        file,
                        line: line_no,
                        column: col_no,
                        message: text,
                        rendered,
                    });
                }
            }
            _ => {}
        }
    }

    if output.status.success()
        && let Some(path) = built_artifact
    {
        return capture(&path, metadata).map_err(|message| manifest_diagnostic(leaf, message));
    }

    if diagnostics.is_empty() {
        diagnostics.push(DevCompileDiagnostic {
            file: leaf.manifest_path.display().to_string(),
            line: 1,
            column: 1,
            message: missing_artifact_message(output.status.success(), &output.stderr),
            rendered: String::new(),
        });
    }
    Err(diagnostics)
}

/// Waits for exclusive use of a wrapper directory, until the returned file is
/// dropped. A filesystem without locks gives none.
fn lock_wrapper(wrapper_dir: &Path) -> std::io::Result<std::fs::File> {
    let file = std::fs::File::create(wrapper_dir.join(".lock"))?;
    match file.lock() {
        Err(error) if error.kind() != std::io::ErrorKind::Unsupported => Err(error),
        _ => Ok(file),
    }
}

/// A diagnostic about the leaf's `Cargo.toml` as a whole.
fn manifest_diagnostic(leaf: &DiscoveredLeafCrate, message: String) -> Vec<DevCompileDiagnostic> {
    vec![DevCompileDiagnostic {
        file: leaf.manifest_path.display().to_string(),
        line: 1,
        column: 1,
        message,
        rendered: String::new(),
    }]
}

/// The single diagnostic for a cargo run that produced no recognized cdylib
/// artifact and no `compiler-message` errors. A successful exit is its own
/// outcome and takes precedence over stderr (which then holds warnings, not
/// the reason); a failed exit reports cargo's stderr, or the plain wording
/// when stderr is empty.
fn missing_artifact_message(status_success: bool, stderr: &[u8]) -> String {
    if status_success {
        return "cargo build succeeded without producing a cdylib artifact".to_owned();
    }
    let lossy = String::from_utf8_lossy(stderr);
    let trimmed = lossy.trim();
    if trimmed.is_empty() {
        "cargo build failed without producing a cdylib".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// The wrapper crate's package (and directory) name. Two projects sharing one
/// Cargo target can each have a leaf with the same library name, so the name
/// also carries a short FNV-1a hash of the leaf's canonical manifest path.
/// [`DiscoveredLeafCrate::crate_ident_of_cdylib`] reads the library name back.
fn wrapper_package_name(leaf: &DiscoveredLeafCrate) -> String {
    let manifest =
        std::fs::canonicalize(&leaf.manifest_path).unwrap_or_else(|_| leaf.manifest_path.clone());
    let hash = manifest
        .to_string_lossy()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("dreamvm-dev-shim-{}-{:08x}", leaf.crate_ident, hash as u32)
}

fn configure_dev_reload_rustflags(
    cmd: &mut Command,
    encoded_env: Option<&str>,
    plain_env: Option<&str>,
    force_dev_reload: bool,
) {
    let mut flags: Vec<&str> = match encoded_env {
        Some(enc) => enc.split('\x1f').filter(|s| !s.is_empty()).collect(),
        None => plain_env
            .map(|plain| plain.split_whitespace().collect())
            .unwrap_or_default(),
    };
    let already_set = flags.contains(&"--cfg=dreamvm_dev_reload")
        || flags
            .windows(2)
            .any(|w| w == ["--cfg", "dreamvm_dev_reload"]);
    if !already_set {
        flags.push("--cfg");
        flags.push("dreamvm_dev_reload");
    }
    let check_cfg_set = flags.contains(&"--check-cfg=cfg(dreamvm_dev_reload)")
        || flags
            .windows(2)
            .any(|w| w == ["--check-cfg", "cfg(dreamvm_dev_reload)"]);
    if !check_cfg_set {
        flags.push("--check-cfg=cfg(dreamvm_dev_reload)");
    }
    let force_check_cfg_set = flags.contains(&"--check-cfg=cfg(dreamvm_force_dev_reload)")
        || flags
            .windows(2)
            .any(|w| w == ["--check-cfg", "cfg(dreamvm_force_dev_reload)"]);
    if !force_check_cfg_set {
        flags.push("--check-cfg=cfg(dreamvm_force_dev_reload)");
    }
    if force_dev_reload {
        let force_set = flags.contains(&"--cfg=dreamvm_force_dev_reload")
            || flags
                .windows(2)
                .any(|w| w == ["--cfg", "dreamvm_force_dev_reload"]);
        if !force_set {
            flags.push("--cfg");
            flags.push("dreamvm_force_dev_reload");
        }
    }
    cmd.env_remove("RUSTFLAGS")
        .env("CARGO_ENCODED_RUSTFLAGS", flags.join("\x1f"));
}

fn write_if_changed(path: &Path, content: &str) -> std::io::Result<()> {
    if let Ok(existing) = std::fs::read_to_string(path)
        && existing == content
    {
        return Ok(());
    }
    std::fs::write(path, content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn collect_flag_envs(cmd: &Command) -> (Option<Option<String>>, Option<Option<String>>) {
        let mut rustflags = None;
        let mut encoded = None;
        for (k, v) in cmd.get_envs() {
            if k == OsStr::new("RUSTFLAGS") {
                rustflags = Some(v.map(|s| s.to_string_lossy().into_owned()));
            } else if k == OsStr::new("CARGO_ENCODED_RUSTFLAGS") {
                encoded = Some(v.map(|s| s.to_string_lossy().into_owned()));
            }
        }
        (rustflags, encoded)
    }

    #[test]
    fn same_named_leaves_of_different_projects_get_distinct_wrappers() {
        let leaf = |dir: &str| DiscoveredLeafCrate {
            package_name: "native_math".to_owned(),
            crate_ident: "native_math".to_owned(),
            manifest_path: PathBuf::from(dir).join("Cargo.toml"),
            crate_dir: PathBuf::from(dir),
            lib_root: PathBuf::from(dir).join("src/lib.rs"),
            uses_rustler: false,
            uses_dream_sdk: true,
            crate_type_without_rlib: None,
            sdk_path_deps: Vec::new(),
            sdk_git_deps: Vec::new(),
        };
        let first = wrapper_package_name(&leaf("/projects/a/native/native_math"));
        let second = wrapper_package_name(&leaf("/projects/b/native/native_math"));
        assert_ne!(first, second);
        assert!(
            first.starts_with("dreamvm-dev-shim-native_math-"),
            "{first}"
        );
        assert_eq!(
            first,
            wrapper_package_name(&leaf("/projects/a/native/native_math"))
        );
    }

    #[test]
    fn a_leaf_cargo_rejects_is_reported_rather_than_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let leaf = dir.path().join("native/broken");
        std::fs::create_dir_all(&leaf).unwrap();
        std::fs::write(
            leaf.join("Cargo.toml"),
            "[package]\nname = \"broken\"\nversion = \"0.1.0\"\n[lib]\ncrate-type = [\"rlib\"]\n",
        )
        .unwrap();
        // No `src/lib.rs`: Cargo cannot place the package, and says why.
        let error = discover_leaf_rust_crates(dir.path()).unwrap_err();
        assert!(error.contains("broken") && error.contains("lib"), "{error}");

        std::fs::write(leaf.join("Cargo.toml"), "[package\nname").unwrap();
        let error = discover_leaf_rust_crates(dir.path()).unwrap_err();
        assert!(error.contains("cannot parse"), "{error}");
    }

    #[test]
    fn a_cdylib_only_leaf_reports_the_crate_type_fix_without_building() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("Cargo.toml");
        std::fs::write(
            &manifest,
            "[package]\nname = \"legacy\"\nversion = \"0.1.0\"\n\n[lib]\ncrate-type = [\"cdylib\"]\n\n\
             [dependencies]\nrustler = \"0.37\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "").unwrap();
        let leaf = parse_leaf_manifest(&manifest)
            .unwrap()
            .expect("a library crate");
        assert_eq!(leaf.crate_type_without_rlib, Some(6));
        let diagnostics =
            build_dev_leaf_cdylib(&leaf, dir.path(), dir.path(), dir.path()).unwrap_err();
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].line, 6);
        assert!(
            diagnostics[0]
                .message
                .contains("crate-type = [\"cdylib\", \"rlib\"]"),
            "{}",
            diagnostics[0].message
        );

        assert_eq!(
            missing_rlib_crate_type(
                "[package]\nname = \"q\"\n[lib]\n\"crate-type\" = [\"cdylib\"]\n"
            ),
            Some(4),
            "a quoted key is the same key"
        );
        for linkable in ["[\"cdylib\", \"rlib\"]", "[\"lib\"]"] {
            assert_eq!(
                missing_rlib_crate_type(&format!("[lib]\ncrate-type = {linkable}\n")),
                None
            );
        }
        assert_eq!(
            missing_rlib_crate_type("[package]\nname = \"plain\"\n"),
            None
        );
    }

    #[test]
    fn a_leaf_may_name_the_sdk_by_path_only_in_the_host_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let checkout = |name: &str| {
            let root = dir.path().join(name);
            for krate in ["dreamvm", "dreamvm-host-runtime", "dreamvm-rustler-shim"] {
                let crate_dir = root.join("crates").join(krate);
                std::fs::create_dir_all(&crate_dir).unwrap();
                std::fs::write(crate_dir.join("Cargo.toml"), "").unwrap();
            }
            root
        };
        let host = checkout("host");
        checkout("other");
        let leaf = |sdk: &str| {
            let leaf_dir = dir.path().join("app/native").join(sdk);
            std::fs::create_dir_all(leaf_dir.join("src")).unwrap();
            std::fs::write(leaf_dir.join("src/lib.rs"), "").unwrap();
            std::fs::write(
                leaf_dir.join("Cargo.toml"),
                format!(
                    "[package]\nname = \"leaf_{sdk}\"\nversion = \"0.1.0\"\n\n[dependencies]\n\
                     dreamvm = {{ path = \"../../../{sdk}/crates/dreamvm\" }}\n"
                ),
            )
            .unwrap();
            parse_leaf_manifest(&leaf_dir.join("Cargo.toml"))
                .unwrap()
                .expect("a library crate")
        };
        let work = dir.path().join("work");
        let target = dir.path().join("target");
        let host_crates = host.join("crates");

        let foreign = leaf("other");
        let diagnostics =
            build_dev_leaf_cdylib(&foreign, &host_crates, &work, &target).unwrap_err();
        assert_eq!(diagnostics.len(), 1);
        assert!(
            diagnostics[0]
                .message
                .contains("by path, which is not the DREAM source")
                && diagnostics[0].message.contains("other/crates/dreamvm"),
            "{}",
            diagnostics[0].message
        );
        assert!(!work.join(wrapper_package_name(&foreign)).exists());

        // A leaf in the host's own checkout builds against the host's crates.
        let own = leaf("host");
        let _ = build_dev_leaf_cdylib(&own, &host_crates, &work, &target);
        let wrapper =
            std::fs::read_to_string(work.join(wrapper_package_name(&own)).join("Cargo.toml"))
                .expect("generated wrapper manifest");
        let wrapper: toml::Table = toml::from_str(&wrapper).expect("wrapper manifest parses");
        assert_eq!(
            wrapper["dependencies"]["dreamvm-host-runtime"]["path"].as_str(),
            host_crates.join("dreamvm-host-runtime").to_str()
        );

        let unrelated = dir.path().join("vendored/crates/dreamvm");
        std::fs::create_dir_all(&unrelated).unwrap();
        assert_eq!(sdk_checkout(&unrelated), None);
    }

    #[test]
    fn dev_leaves_read_workspace_renamed_and_nif_sdk_dependencies() {
        let dir = tempfile::tempdir().unwrap();
        let native = dir.path().join("native");
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"native/*\"]\n[workspace.dependencies]\n\
             dreamvm = { path = \"sdk/crates/dreamvm\" }\n",
        )
        .unwrap();
        let sdk = dir.path().join("sdk/crates/dreamvm");
        std::fs::create_dir_all(sdk.join("src")).unwrap();
        std::fs::write(sdk.join("src/lib.rs"), "").unwrap();
        std::fs::write(
            sdk.join("Cargo.toml"),
            "[package]\nname = \"dreamvm\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let leaf = |name: &str, deps: &str| {
            let crate_dir = native.join(name);
            std::fs::create_dir_all(crate_dir.join("src")).unwrap();
            std::fs::write(crate_dir.join("src/lib.rs"), "").unwrap();
            std::fs::write(
                crate_dir.join("Cargo.toml"),
                format!(
                    "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n[dependencies]\n{deps}"
                ),
            )
            .unwrap();
            parse_leaf_manifest(&crate_dir.join("Cargo.toml"))
                .unwrap()
                .expect("a library crate")
        };

        let inherited = leaf("inherited", "dreamvm = { workspace = true }\n");
        assert!(inherited.uses_dream_sdk);
        assert_eq!(
            inherited.sdk_path_deps,
            [dir.path().join("sdk/crates/dreamvm")]
        );
        let renamed = leaf(
            "renamed",
            "sdk = { package = \"dreamvm\", version = \"=0.1.0\" }\n",
        );
        assert!(renamed.uses_dream_sdk && renamed.sdk_path_deps.is_empty());
        assert!(leaf("nif", "dreamvm-nif = \"=0.1.0\"\n").uses_dream_sdk);
        let plain = leaf("plain", "serde = \"1\"\n");
        assert!(!plain.uses_dream_sdk && !plain.uses_rustler);
    }

    #[test]
    fn configure_dev_reload_rustflags_preserves_cargo_encoded_rustflags_and_removes_plain() {
        let mut cmd = Command::new("cargo");
        configure_dev_reload_rustflags(
            &mut cmd,
            Some("-D\x1fwarnings\x1f-C\x1ftarget-cpu=generic"),
            Some("--ignored-plain-flag"),
            false,
        );
        let (plain, encoded) = collect_flag_envs(&cmd);
        assert_eq!(plain, Some(None), "RUSTFLAGS must be explicitly removed");
        assert_eq!(
            encoded,
            Some(Some(
                "-D\x1fwarnings\x1f-C\x1ftarget-cpu=generic\x1f--cfg\x1fdreamvm_dev_reload\x1f--check-cfg=cfg(dreamvm_dev_reload)\x1f--check-cfg=cfg(dreamvm_force_dev_reload)"
                    .to_owned()
            ))
        );

        let mut cmd_plain = Command::new("cargo");
        configure_dev_reload_rustflags(
            &mut cmd_plain,
            None,
            Some("-C debuginfo=1 -D warnings"),
            true,
        );
        let (plain2, encoded2) = collect_flag_envs(&cmd_plain);
        assert_eq!(plain2, Some(None));
        assert_eq!(
            encoded2,
            Some(Some(
                "-C\x1fdebuginfo=1\x1f-D\x1fwarnings\x1f--cfg\x1fdreamvm_dev_reload\x1f--check-cfg=cfg(dreamvm_dev_reload)\x1f--check-cfg=cfg(dreamvm_force_dev_reload)\x1f--cfg\x1fdreamvm_force_dev_reload"
                    .to_owned()
            ))
        );

        let mut cmd_empty_enc = Command::new("cargo");
        configure_dev_reload_rustflags(&mut cmd_empty_enc, Some(""), Some("-D warnings"), false);
        let (_, encoded3) = collect_flag_envs(&cmd_empty_enc);
        assert_eq!(
            encoded3,
            Some(Some(
                "--cfg\x1fdreamvm_dev_reload\x1f--check-cfg=cfg(dreamvm_dev_reload)\x1f--check-cfg=cfg(dreamvm_force_dev_reload)".to_owned()
            )),
            "explicit empty CARGO_ENCODED_RUSTFLAGS must take precedence over RUSTFLAGS"
        );

        // A cfg already present in either accepted spelling must survive in
        // the encoded output without a duplicate appended.
        let mut cmd_one_token_cfg = Command::new("cargo");
        configure_dev_reload_rustflags(
            &mut cmd_one_token_cfg,
            Some("-D\x1fwarnings\x1f--cfg=dreamvm_dev_reload"),
            None,
            false,
        );
        let (_, encoded4) = collect_flag_envs(&cmd_one_token_cfg);
        assert_eq!(
            encoded4,
            Some(Some(
                "-D\x1fwarnings\x1f--cfg=dreamvm_dev_reload\x1f--check-cfg=cfg(dreamvm_dev_reload)\x1f--check-cfg=cfg(dreamvm_force_dev_reload)".to_owned()
            )),
            "an existing `--cfg=dreamvm_dev_reload` token is preserved, not duplicated"
        );

        let mut cmd_two_token_cfg = Command::new("cargo");
        configure_dev_reload_rustflags(
            &mut cmd_two_token_cfg,
            Some("--cfg\x1fdreamvm_dev_reload"),
            None,
            false,
        );
        let (_, encoded5) = collect_flag_envs(&cmd_two_token_cfg);
        assert_eq!(
            encoded5,
            Some(Some(
                "--cfg\x1fdreamvm_dev_reload\x1f--check-cfg=cfg(dreamvm_dev_reload)\x1f--check-cfg=cfg(dreamvm_force_dev_reload)".to_owned()
            )),
            "an existing two-token `--cfg dreamvm_dev_reload` pair is preserved"
        );

        // The plain RUSTFLAGS path receives the same treatment after
        // whitespace splitting.
        let mut cmd_plain_cfg = Command::new("cargo");
        configure_dev_reload_rustflags(
            &mut cmd_plain_cfg,
            None,
            Some("-D warnings --cfg=dreamvm_dev_reload"),
            false,
        );
        let (plain6, encoded6) = collect_flag_envs(&cmd_plain_cfg);
        assert_eq!(plain6, Some(None));
        assert_eq!(
            encoded6,
            Some(Some(
                "-D\x1fwarnings\x1f--cfg=dreamvm_dev_reload\x1f--check-cfg=cfg(dreamvm_dev_reload)\x1f--check-cfg=cfg(dreamvm_force_dev_reload)".to_owned()
            ))
        );
    }

    #[test]
    fn missing_artifact_messages_follow_the_cargo_exit_status() {
        // A successful exit without a recognized artifact is its own outcome;
        // stderr there carries warnings, not the reason.
        assert_eq!(
            missing_artifact_message(true, b"warning: unused import\n"),
            "cargo build succeeded without producing a cdylib artifact"
        );
        assert_eq!(
            missing_artifact_message(true, b""),
            "cargo build succeeded without producing a cdylib artifact"
        );
        assert_eq!(
            missing_artifact_message(false, b"error: failed to select a workspace\n"),
            "error: failed to select a workspace"
        );
        assert_eq!(
            missing_artifact_message(false, b"  \n"),
            "cargo build failed without producing a cdylib"
        );
    }

    #[test]
    fn leaf_cargo_profile_spec_matches_builtin_and_custom_profiles() {
        let dev = LeafCargoProfileSpec::from_host_flags("debug:opt=0", true);
        assert_eq!(dev.toml_section, "dev");
        assert_eq!(dev.inherits, None);
        assert!(dev.cargo_args.is_empty());
        assert!(!dev.force_dev_reload);

        let rel = LeafCargoProfileSpec::from_host_flags("release:opt=3", false);
        assert_eq!(rel.toml_section, "release");
        assert_eq!(rel.inherits, None);
        assert_eq!(rel.cargo_args, vec!["--release"]);
        assert!(rel.force_dev_reload);

        let custom = LeafCargoProfileSpec::from_host_flags("release-fast:opt=3", false);
        assert_eq!(custom.toml_section, "release-fast");
        assert_eq!(custom.inherits, Some("release"));
        assert_eq!(custom.cargo_args, vec!["--profile", "release-fast"]);
        assert!(custom.force_dev_reload);
        let profile = &custom.profile_table()["release-fast"];
        assert_eq!(profile["inherits"].as_str(), Some("release"));
        assert_eq!(profile["opt-level"].as_integer(), Some(3));

        let size_opt = LeafCargoProfileSpec::from_host_flags("minsize:opt=z", false);
        assert_eq!(size_opt.opt_level.as_str(), Some("z"));
        assert_eq!(size_opt.cargo_args, vec!["--profile", "minsize"]);

        let bench = LeafCargoProfileSpec::from_host_flags("bench:opt=3", false);
        assert_eq!(bench.toml_section, "bench");
        assert_eq!(bench.inherits, None);
        assert_eq!(bench.cargo_args, vec!["--profile", "bench"]);
        assert!(bench.force_dev_reload);
    }

    /// Writes a library crate and reads it back as a leaf.
    fn library_leaf(crate_dir: &Path, manifest: &str) -> DiscoveredLeafCrate {
        std::fs::create_dir_all(crate_dir.join("src")).unwrap();
        std::fs::write(crate_dir.join("src/lib.rs"), "").unwrap();
        std::fs::write(crate_dir.join("Cargo.toml"), manifest).unwrap();
        parse_leaf_manifest(&crate_dir.join("Cargo.toml"))
            .unwrap()
            .expect("library leaf")
    }

    fn rendered_wrapper(leaf: &DiscoveredLeafCrate, dream_crates_dir: &Path) -> toml::Table {
        let text = wrapper_manifest(
            leaf,
            cargo_workspace(&leaf.manifest_path).unwrap(),
            &wrapper_package_name(leaf),
            dream_crates_dir,
            &LeafCargoProfileSpec::from_host_flags("debug:opt=0", true),
        )
        .unwrap();
        toml::from_str(&text).expect("wrapper manifest parses")
    }

    #[test]
    fn the_wrapper_supplies_the_sdk_and_keeps_the_leafs_own_patches() {
        let dir = tempfile::tempdir().unwrap();
        // A quote in a path is what text interpolation got wrong.
        let root = dir.path().join("it's \"quoted\" \u{e9}");
        let leaf = library_leaf(
            &root.join("app"),
            "[package]\nname = \"sample\"\nversion = \"0.1.0\"\n[workspace]\n\
             [dependencies]\n\
             dreamvm = { git = \"https://github.com/erly-dreamer/dreamvm.git\" }\n\
             [patch.crates-io]\nhelper = { path = \"vendor/helper\" }\n\
             dreamvm = { path = \"vendor/dreamvm\" }\n\
             sdk = { package = \"dreamvm-nif\", path = \"vendor/nif\" }\n\
             [patch.\"https://example.com/forks\"]\nother = { git = \"https://example.com/other\" }\n",
        );
        let crates = root.join("checkout/crates");
        let wrapper = rendered_wrapper(&leaf, &crates);

        assert_eq!(wrapper["lib"]["crate-type"], vec!["cdylib"].into());
        assert_eq!(
            wrapper["dependencies"]["user_leaf"]["path"].as_str(),
            leaf.crate_dir.to_str()
        );
        for source in ["crates-io", "https://github.com/erly-dreamer/dreamvm.git"] {
            for (package, supplied) in SUPPLIED_PACKAGES {
                assert_eq!(
                    wrapper["patch"][source][package]["path"].as_str(),
                    crates.join(supplied).to_str(),
                    "{source} {package}"
                );
            }
        }
        let patches = wrapper["patch"]["crates-io"].as_table().unwrap();
        assert_eq!(
            patches["helper"]["path"].as_str(),
            leaf.crate_dir.join("vendor/helper").to_str(),
            "a relative patch path follows the leaf's workspace"
        );
        assert!(!patches.contains_key("sdk"), "{patches:?}");
        assert!(
            wrapper["patch"]["https://example.com/forks"]
                .get("other")
                .is_some()
        );
    }

    #[test]
    fn an_sdk_git_dependency_must_name_the_dream_repository() {
        for url in [
            "https://github.com/erly-dreamer/dreamvm",
            "https://github.com/Erly-Dreamer/dreamvm.git/",
            "ssh://git@github.com/erly-dreamer/dreamvm.git",
        ] {
            assert!(is_dream_repository(url), "{url}");
        }
        for url in [
            "https://github.com/someone/dreamvm",
            "https://github.com.example.com/erly-dreamer/dreamvm",
            "http://github.com/erly-dreamer/dreamvm",
        ] {
            assert!(!is_dream_repository(url), "{url}");
        }

        let dir = tempfile::tempdir().unwrap();
        let leaf = library_leaf(
            &dir.path().join("leaf"),
            "[package]\nname = \"forked\"\nversion = \"0.1.0\"\n[dependencies]\n\
             dreamvm = { git = \"https://github.com/someone/dreamvm\" }\n",
        );
        let work = dir.path().join("work");
        let diagnostics =
            build_dev_leaf_cdylib(&leaf, dir.path(), &work, &dir.path().join("target"))
                .unwrap_err();
        assert!(
            diagnostics[0]
                .message
                .contains("github.com/someone/dreamvm")
                && diagnostics[0].message.contains("dreamvm = \"="),
            "{diagnostics:?}"
        );
        assert!(!work.exists(), "a refused leaf writes no wrapper");
    }

    fn package(path: &Path, name: &str, deps: &str) -> DiscoveredLeafCrate {
        library_leaf(
            path,
            &format!("[package]\nname = {name:?}\nversion = \"0.1.0\"\n{deps}"),
        )
    }

    /// Empty stand-ins for the crates a wrapper links: they resolve, and do
    /// not compile with it.
    fn empty_host_crates(crates: &Path) {
        for (name, supplied) in SUPPLIED_PACKAGES {
            package(&crates.join(supplied), name, "");
        }
        let features: String = ["dev-reload", "dev-reload-leaf", "force-dev-reload"]
            .into_iter()
            .chain(crate::dev_reload::abi::ABI_FEATURES.split(','))
            .filter(|name| !name.is_empty())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|name| format!("{name} = []\n"))
            .collect();
        package(
            &crates.join("dreamvm-host-runtime"),
            "dreamvm-host-runtime",
            &format!("[features]\n{features}"),
        );
    }

    #[test]
    fn dev_reload_wrapper_keeps_an_external_liveview_and_patches_its_sdk() {
        let dir = tempfile::tempdir().unwrap();
        let crates = dir.path().join("host/crates");
        empty_host_crates(&crates);
        package(&crates.join("dreamvm-liveview"), "dreamvm-liveview", "");
        let ecosystem = package(
            &dir.path().join("ecosystem"),
            "dreamvm-liveview",
            "[dependencies]\ndreamvm = \"=0.1.0\"\n",
        );
        let leaf = package(
            &dir.path().join("leaf"),
            "leaf",
            "[dependencies]\ndreamvm-liveview = { path = \"../ecosystem\" }\n",
        );
        assert!(leaf.sdk_path_deps.is_empty());
        let wrapper = rendered_wrapper(&leaf, &crates);
        assert!(
            wrapper["patch"]["crates-io"]
                .get("dreamvm-liveview")
                .is_none()
        );
        let wrapper = library_leaf(
            &dir.path().join("wrapper"),
            &toml::to_string(&wrapper).unwrap(),
        );
        let metadata = cargo_metadata(&wrapper.manifest_path, &["--offline"]).unwrap();
        assert_eq!(foreign_sdk_package(&metadata, &leaf, &crates), None);
        assert!(package_at(&metadata, &ecosystem.manifest_path).is_some());
        assert!(package_at(&metadata, &crates.join("dreamvm/Cargo.toml")).is_some());
    }

    #[test]
    fn concurrent_builds_of_one_leaf_each_use_their_own_wrapper() {
        let dir = tempfile::tempdir().unwrap();
        let leaf = package(&dir.path().join("leaf"), "leaf", "");
        let (work, target) = (dir.path().join("work"), dir.path().join("target"));
        let hosts = ["one", "two"].map(|name| dir.path().join(name).join("crates"));
        hosts.iter().for_each(|crates| empty_host_crates(crates));
        let start = std::sync::Barrier::new(hosts.len());
        let build = |crates: &Path| {
            start.wait();
            (0..4)
                .flat_map(|_| build_dev_leaf_cdylib(&leaf, crates, &work, &target).unwrap_err())
                .collect::<Vec<_>>()
        };
        let diagnostics: Vec<_> = std::thread::scope(|scope| {
            let builds = hosts.each_ref().map(|crates| scope.spawn(|| build(crates)));
            builds.into_iter().flat_map(|b| b.join().unwrap()).collect()
        });
        // The other host's manifest would resolve its SDK, and a half-written
        // one would not parse. Both are reported against the leaf's manifest.
        let manifest = leaf.manifest_path.display().to_string();
        assert!(
            diagnostics.iter().all(|found| found.file != manifest),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn a_git_sdk_must_resolve_to_the_revision_the_host_was_built_from() {
        const URL: &str = "https://github.com/erly-dreamer/dreamvm";
        let dir = tempfile::tempdir().unwrap();
        let crates = dir.path().join("host/crates");
        empty_host_crates(&crates);
        let leaf = package(&dir.path().join("leaf"), "leaf", "");
        let git = |revision: &str| format!("git+{URL}?branch=main#{revision}");
        // The leaf uses `dreamvm`, which uses `dreamvm-core-bif`; a workspace
        // neighbour and a dev-dependency use other revisions.
        let check = |sdk: &str, core: &str, host: Option<&str>| {
            let package = |id: &str, name: &str, source: Option<&str>| {
                serde_json::json!({"id": id, "name": name, "source": source,
                    "manifest_path": leaf.crate_dir.join(id).join("Cargo.toml")})
            };
            let needs = |pkg: &str, kind: Option<&str>| serde_json::json!({"pkg": pkg, "dep_kinds": [{"kind": kind}]});
            let mut metadata = serde_json::json!({
                "packages": [
                    package("leaf", "leaf", None),
                    package("sdk", "dreamvm", Some(sdk)),
                    package("core", "dreamvm-core-bif", Some(core)),
                    package("other", "dreamvm", Some(&git("ccc"))),
                    package("rustler", "rustler", Some("registry+https://example.com/index")),
                ],
                "resolve": {"nodes": [
                    {"id": "leaf", "deps": [
                        needs("sdk", None), needs("rustler", None), needs("other", Some("dev"))]},
                    {"id": "sdk", "deps": [needs("core", None)]},
                    {"id": "neighbour", "deps": [needs("other", None)]},
                ]},
            });
            metadata["packages"][0]["manifest_path"] = leaf.manifest_path.to_str().into();
            foreign_git_sdk(&metadata, &leaf, &crates, host)
        };
        assert_eq!(check(&git("aaa"), &git("aaa"), Some("aaa")), None);

        let mismatched = check(&git("bbb"), &git("bbb"), Some("aaa")).unwrap();
        assert!(
            mismatched.contains("`dreamvm`") || mismatched.contains("`dreamvm-core-bif`"),
            "{mismatched}"
        );
        assert!(
            mismatched.contains("#bbb") && mismatched.contains("built from revision aaa"),
            "{mismatched}"
        );
        let mixed = check(&git("aaa"), &git("bbb"), Some("aaa")).unwrap();
        assert!(mixed.contains("`dreamvm-core-bif` from git+"), "{mixed}");
        let registry = "registry+https://github.com/rust-lang/crates.io-index";
        let mixed = check(&git("aaa"), registry, Some("aaa")).unwrap();
        assert!(mixed.contains(registry), "{mixed}");
        let unknown = check(&git("aaa"), &git("aaa"), None).unwrap();
        assert!(unknown.contains("no Git revision"), "{unknown}");
        // The wrapper replaces registry packages, whatever their version.
        assert_eq!(check(registry, registry, Some("aaa")), None);
    }

    /// A versioned dependency that `[patch.crates-io]`, in the manifest or in
    /// Cargo's configuration, sends to a Git repository.
    #[test]
    fn a_patch_that_takes_the_sdk_from_git_is_refused_before_the_wrapper_hides_it() {
        let dir = tempfile::tempdir().unwrap();
        let crates = dir.path().join("host/crates");
        empty_host_crates(&crates);
        let fork = dir.path().join("fork");
        package(&fork, "dreamvm", "");
        let git = |args: &[&str]| {
            let output = command_output(
                Command::new("git")
                    .arg("-C")
                    .arg(&fork)
                    .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                    .args(["-c", "commit.gpgsign=false"])
                    .args(args),
            )
            .expect("git runs");
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "--quiet"]);
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", "fork"]);
        let revision = git(&["rev-parse", "HEAD"]);
        let url = format!("file://{}", fork.display());
        let patch = format!("[patch.crates-io]\ndreamvm = {{ git = {url:?} }}\n");

        for in_manifest in [true, false] {
            let root = dir.path().join(format!("leaf-{in_manifest}"));
            let manifest_patch = if in_manifest { patch.as_str() } else { "" };
            let leaf = package(
                &root,
                "leaf",
                &format!("[dependencies]\ndreamvm = \"0.1\"\n{manifest_patch}"),
            );
            assert!(leaf.sdk_git_deps.is_empty());
            if !in_manifest {
                std::fs::create_dir(root.join(".cargo")).unwrap();
                std::fs::write(root.join(".cargo/config.toml"), &patch).unwrap();
            }
            // With a lock, Cargo does not ask crates.io about `dreamvm`.
            std::fs::write(
                root.join("Cargo.lock"),
                format!(
                    "version = 4\n\n[[package]]\nname = \"dreamvm\"\nversion = \"0.1.0\"\n\
                     source = \"git+{url}#{revision}\"\n\n[[package]]\nname = \"leaf\"\n\
                     version = \"0.1.0\"\ndependencies = [\n \"dreamvm\",\n]\n"
                ),
            )
            .unwrap();
            let work = dir.path().join("work");
            let diagnostics =
                build_dev_leaf_cdylib(&leaf, &crates, &work, &dir.path().join("target"))
                    .unwrap_err();
            assert!(
                diagnostics[0]
                    .message
                    .contains(&format!("resolves `dreamvm` from git+{url}"))
                    && diagnostics[0].message.contains(&revision),
                "{diagnostics:?}"
            );
            assert!(!work.exists(), "a refused leaf writes no wrapper");
        }
    }

    #[test]
    fn only_a_checkout_of_its_own_has_a_revision() {
        let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        if repository.join(".git").exists() {
            let revision = checkout_revision(&repository).expect("this checkout's revision");
            assert!(revision.len() >= 40, "{revision}");
        }
        // Sources unpacked inside a user's repository are not that repository.
        assert_eq!(
            checkout_revision(Path::new(env!("CARGO_MANIFEST_DIR"))),
            None
        );
    }

    #[test]
    fn cargo_decides_whether_a_package_has_a_library() {
        let dir = tempfile::tempdir().unwrap();
        let write = |manifest: &str| {
            std::fs::create_dir_all(dir.path().join("src")).unwrap();
            std::fs::write(dir.path().join("src/lib.rs"), "").unwrap();
            std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
            let path = dir.path().join("Cargo.toml");
            std::fs::write(
                &path,
                format!("[package]\nname = \"my-tool\"\nversion = \"0.1.0\"\n{manifest}"),
            )
            .unwrap();
            parse_leaf_manifest(&path).unwrap()
        };
        // A leftover `src/lib.rs` is not a target.
        assert_eq!(write("autolib = false\n"), None);
        assert_eq!(write("[lib]\nproc-macro = true\n"), None);

        let renamed = write("[lib]\nname = \"tool_core\"\npath = \"src/main.rs\"\n").unwrap();
        assert_eq!(renamed.crate_ident, "tool_core");
        assert_eq!(renamed.lib_root, dir.path().join("src/main.rs"));
        let shared = write("[lib]\ncrate-type = [\"staticlib\"]\n").unwrap();
        assert_eq!(shared.crate_type_without_rlib, Some(5));
    }

    #[test]
    fn an_sdk_copy_reached_through_another_crate_is_refused_before_building() {
        let dir = tempfile::tempdir().unwrap();
        let crates = dir.path().join("host/crates");
        empty_host_crates(&crates);
        package(&dir.path().join("other/dreamvm"), "dreamvm", "");
        package(
            &dir.path().join("helper"),
            "helper",
            "[dependencies]\ndreamvm = { path = \"../other/dreamvm\" }\n",
        );
        let leaf = package(
            &dir.path().join("leaf"),
            "leaf",
            "[dependencies]\nhelper = { path = \"../helper\" }\n",
        );
        let target = dir.path().join("target");
        let diagnostics =
            build_dev_leaf_cdylib(&leaf, &crates, &dir.path().join("work"), &target).unwrap_err();
        assert!(
            diagnostics[0].message.contains("resolves `dreamvm` 0.1.0")
                && diagnostics[0].message.contains("other/dreamvm"),
            "{diagnostics:?}"
        );
        assert!(!target.exists(), "nothing was compiled");
    }

    #[test]
    fn a_hyphenated_or_renamed_library_keeps_one_name_through_its_cdylib() {
        let dir = tempfile::tempdir().unwrap();
        for (package, lib, ident) in [
            ("my-leaf", "", "my_leaf"),
            (
                "my-other-leaf",
                "[lib]\nname = \"renamed_lib\"\n",
                "renamed_lib",
            ),
        ] {
            let leaf = library_leaf(
                &dir.path().join(package),
                &format!("[package]\nname = {package:?}\nversion = \"0.1.0\"\n{lib}"),
            );
            assert_eq!(leaf.package_name, package);
            assert_eq!(leaf.crate_ident, ident);
            let cdylib = PathBuf::from(format!(
                "/target/debug/lib{}.so",
                wrapper_package_name(&leaf).replace('-', "_")
            ));
            assert_eq!(
                DiscoveredLeafCrate::crate_ident_of_cdylib(&cdylib),
                Some(ident)
            );
        }
        assert_eq!(
            DiscoveredLeafCrate::crate_ident_of_cdylib(Path::new("/lib/libssl.so")),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_crate_directory_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = |name: &str| format!("[package]\nname = {name:?}\nversion = \"0.1.0\"\n");
        library_leaf(&dir.path().join("elsewhere"), &manifest("elsewhere"));
        let own = library_leaf(&dir.path().join("app/native/own"), &manifest("own"));
        std::os::unix::fs::symlink(
            dir.path().join("elsewhere"),
            dir.path().join("app/native/linked"),
        )
        .unwrap();
        assert_eq!(
            discover_leaf_rust_crates(&dir.path().join("app")).unwrap(),
            [own]
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_that_leave_the_project_are_not_crates() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        package(&outside.join("whole_group"), "whole_group", "");
        package(&outside.join("manifest"), "manifest", "");
        let app = dir.path().join("app");
        let linked = app.join("native/linked_manifest");
        std::fs::create_dir_all(linked.join("src")).unwrap();
        std::fs::write(linked.join("src/lib.rs"), "").unwrap();
        for (target, link) in [
            (outside.clone(), app.join("crates")),
            (
                outside.join("manifest/Cargo.toml"),
                linked.join("Cargo.toml"),
            ),
        ] {
            std::os::unix::fs::symlink(target, link).unwrap();
        }
        assert_eq!(discover_leaf_rust_crates(&app).unwrap(), []);

        // A project reached through a link of its own is still inside itself.
        let own = package(&app.join("native/own"), "own", "");
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&app, &alias).unwrap();
        let found = discover_leaf_rust_crates(&alias).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].package_name, own.package_name);
    }

    #[test]
    fn a_wrapper_file_that_cannot_be_written_stops_the_build_before_cargo() {
        let dir = tempfile::tempdir().unwrap();
        let crate_dir = dir.path().join("native/leaf");
        std::fs::create_dir_all(crate_dir.join("src")).unwrap();
        std::fs::write(crate_dir.join("src/lib.rs"), "").unwrap();
        let leaf = DiscoveredLeafCrate {
            package_name: "leaf".to_owned(),
            crate_ident: "leaf".to_owned(),
            manifest_path: crate_dir.join("Cargo.toml"),
            lib_root: crate_dir.join("src/lib.rs"),
            crate_dir,
            uses_rustler: false,
            uses_dream_sdk: false,
            crate_type_without_rlib: None,
            sdk_path_deps: Vec::new(),
            sdk_git_deps: Vec::new(),
        };
        let work = dir.path().join("work");
        // A directory where the generated `src/lib.rs` goes.
        let blocked = work.join(wrapper_package_name(&leaf)).join("src/lib.rs");
        std::fs::create_dir_all(&blocked).unwrap();

        let diags = build_dev_leaf_cdylib(
            &leaf,
            &dir.path().join("checkout/crates"),
            &work,
            &dir.path().join("target"),
        )
        .unwrap_err();
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].file, blocked.display().to_string());
        assert!(
            diags[0]
                .message
                .contains("failed to write the dev build wrapper"),
            "{diags:?}"
        );
    }
}
