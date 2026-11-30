#![forbid(unsafe_code)]

//! Zero-config Rustler (`native/*/Cargo.toml`) & workspace leaf-crate discovery, AST struct
//! layout-signature extraction, and incremental dev `cdylib` compilation (`ADR 0066`).

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_core_heap::cold_resources::LayoutHasher;
use quote::ToTokens;

/// Discovered native Rust crate inside a Mix, Gleam, rebar3, or Cargo workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredLeafCrate {
    /// Cargo package name (`name` in `[package]`).
    pub package_name: String,
    /// Valid Rust identifier (`-` replaced with `_`).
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
}

/// What one package's dependencies ask of the DREAM SDK, read the same way
/// for `dreamvm build` and for the dev builds of `dreamvm run`, `test`, and
/// `dev`: from `[dependencies]` and `[target.*.dependencies]`, through
/// `package =` renames and `{ workspace = true }` entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SdkDependencies {
    /// Depends on `rustler`.
    pub rustler: bool,
    /// Depends on `dreamvm` by version rather than by path.
    pub dreamvm: bool,
    /// Depends on `dreamvm-liveview` by version rather than by path.
    pub dreamvm_liveview: bool,
    /// Depends on any SDK crate: `dreamvm`, `dreamvm-liveview`, `dreamvm-nif`,
    /// or `dreamvm-core-bif`.
    pub sdk: bool,
    /// Directories of the SDK crates depended on by `path`.
    pub sdk_path_deps: Vec<PathBuf>,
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
                }
                if let Some(path) = tbl.get("path").and_then(toml::Value::as_str) {
                    path_dep = Some(pkg_dir.join(path));
                }
            }
            let by_version = path_dep.is_none();
            match actual_pkg {
                "rustler" => {
                    usage.rustler = true;
                    continue;
                }
                "dreamvm" => usage.dreamvm |= by_version,
                "dreamvm-liveview" => usage.dreamvm_liveview |= by_version,
                "dreamvm-nif" | "dreamvm-core-bif" => {}
                _ => continue,
            }
            usage.sdk = true;
            usage.sdk_path_deps.extend(path_dep);
        }
    }
    usage
}

/// The Cargo workspace a package manifest belongs to.
#[derive(Debug, Clone)]
pub struct CargoWorkspace {
    /// The directory of the workspace's root manifest; its `Cargo.lock` is the
    /// lockfile for every member.
    pub root: PathBuf,
    /// The root manifest's `[workspace.dependencies]`.
    pub dependencies: toml::Table,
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
    let output = std::process::Command::new(cargo)
        .args(["locate-project", "--workspace", "--message-format", "plain"])
        .arg("--manifest-path")
        .arg(manifest_path)
        .stdin(std::process::Stdio::null())
        .output()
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
    let raw = std::fs::read_to_string(&root_manifest)
        .map_err(|e| format!("cannot read {}: {e}", root_manifest.display()))?;
    let doc: toml::Table = toml::from_str(&raw)
        .map_err(|e| format!("cannot parse {}: {e}", root_manifest.display()))?;
    let dependencies = doc
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(toml::Value::as_table)
        .cloned()
        .unwrap_or_default();
    Ok(CargoWorkspace { root, dependencies })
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

/// Deduplicated compiler diagnostic extracted from `cargo --message-format=json`.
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

/// Discovers zero-config leaf Rust crates under `project_root` (`native/*/Cargo.toml`,
/// `crates/*/Cargo.toml`, or `deps/*/native/*/Cargo.toml` when `:force_build` is active).
///
/// # Errors
///
/// Returns the first leaf manifest that cannot be read, parsed or placed in a
/// Cargo workspace, with the reason.
pub fn discover_leaf_rust_crates(project_root: &Path) -> Result<Vec<DiscoveredLeafCrate>, String> {
    let mut manifests = Vec::new();
    for subdir in ["native", "crates"] {
        let base = project_root.join(subdir);
        if let Ok(entries) = std::fs::read_dir(base) {
            for entry in entries.flatten() {
                let candidate = entry.path().join("Cargo.toml");
                if candidate.is_file() {
                    manifests.push(candidate);
                }
            }
        }
    }
    manifests.sort();

    let mut out = Vec::new();
    for manifest_path in manifests {
        out.extend(parse_leaf_manifest(&manifest_path)?);
    }
    Ok(out)
}

/// Parses a single `Cargo.toml` into a [`DiscoveredLeafCrate`]; `Ok(None)` for
/// a manifest that is not a library package (a virtual workspace or a binary).
///
/// # Errors
///
/// Returns the reason when the manifest cannot be read or parsed, or Cargo
/// cannot place it in a workspace.
pub fn parse_leaf_manifest(manifest_path: &Path) -> Result<Option<DiscoveredLeafCrate>, String> {
    let raw = std::fs::read_to_string(manifest_path)
        .map_err(|e| format!("cannot read {}: {e}", manifest_path.display()))?;
    let doc: toml::Table = toml::from_str(&raw)
        .map_err(|e| format!("cannot parse {}: {e}", manifest_path.display()))?;
    let Some(pkg_name) = doc
        .get("package")
        .and_then(|package| package.get("name"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
    else {
        return Ok(None);
    };
    let Some(crate_dir) = manifest_path.parent().map(Path::to_path_buf) else {
        return Ok(None);
    };

    // Skip pure binary crates that have `src/main.rs` and no `src/lib.rs` (those are outer hosts).
    let lib_table = doc.get("lib");
    let has_lib = crate_dir.join("src/lib.rs").is_file() || lib_table.is_some();
    if !has_lib {
        return Ok(None);
    }
    let lib_root = crate_dir.join(
        lib_table
            .and_then(|lib| lib.get("path"))
            .and_then(toml::Value::as_str)
            .unwrap_or("src/lib.rs"),
    );

    let workspace = cargo_workspace(manifest_path)?;
    let deps = sdk_dependencies(&doc, &crate_dir, &workspace.dependencies, &workspace.root);

    Ok(Some(DiscoveredLeafCrate {
        crate_ident: pkg_name.replace('-', "_"),
        package_name: pkg_name,
        manifest_path: manifest_path.to_path_buf(),
        crate_dir,
        lib_root,
        uses_rustler: deps.rustler,
        uses_dream_sdk: deps.sdk,
        crate_type_without_rlib: missing_rlib_crate_type(&raw),
        sdk_path_deps: deps.sdk_path_deps,
    }))
}

struct ScannedTypeDecl {
    ident: String,
    base_hash: u64,
    referenced_idents: Vec<String>,
}

/// Computes a deterministic 64-bit layout signature for every `struct` and
/// `enum` in a library's module tree, starting at its root source file
/// `lib_root` and following `mod` declarations the way `rustc` does.
///
/// A type's signature covers its own fields and every local type reachable
/// through its field types, at any depth, so a nested edit reaches each
/// enclosing resource. The `#[resource]` derives read the result as
/// `DREAMVM_LAYOUT_<Ident>` and can name a type only by its identifier, so
/// same-named types in different modules share one signature: an edit to
/// either changes both, which errs toward quarantining a resource.
///
/// # Errors
///
/// Returns a diagnostic naming the module file that cannot be read or parsed,
/// or the `include!` or `cfg_attr`-placed module the scan cannot follow; a
/// signature computed without it would miss its types. A module whose file a
/// `cfg_attr` path selects is scanned in every candidate file.
pub fn scan_crate_type_layout_hashes(
    lib_root: &Path,
) -> Result<BTreeMap<String, u64>, DevCompileDiagnostic> {
    let mut decls = Vec::new();
    let dir = lib_root.parent().unwrap_or(Path::new("."));
    let mut visited = std::collections::BTreeSet::new();
    scan_module_file(lib_root, dir, "crate", &mut visited, &mut decls)?;

    let mut by_ident: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (idx, d) in decls.iter().enumerate() {
        by_ident.entry(d.ident.as_str()).or_default().push(idx);
    }
    let mut hashes = BTreeMap::new();
    for d in &decls {
        // Every declaration reachable through field types; a cycle ends where it closes.
        let mut reachable = std::collections::BTreeSet::new();
        let mut pending = vec![d];
        while let Some(cur) = pending.pop() {
            for dep in &cur.referenced_idents {
                for &idx in by_ident.get(dep.as_str()).into_iter().flatten() {
                    if reachable.insert(idx) {
                        pending.push(&decls[idx]);
                    }
                }
            }
        }
        let mut h = LayoutHasher::new(&d.ident).u64(d.base_hash);
        for &idx in &reachable {
            h = h.str(&decls[idx].ident).u64(decls[idx].base_hash);
        }
        let combined = h.finish();
        let entry = hashes.entry(d.ident.clone()).or_insert(0u64);
        *entry = LayoutHasher::new(&d.ident)
            .u64(*entry)
            .u64(combined)
            .finish();
    }
    Ok(hashes)
}

/// Scans `file`, the source of module `prefix`, whose out-of-line child
/// modules live in `child_dir`.
fn scan_module_file(
    file: &Path,
    child_dir: &Path,
    prefix: &str,
    visited: &mut std::collections::BTreeSet<PathBuf>,
    out: &mut Vec<ScannedTypeDecl>,
) -> Result<(), DevCompileDiagnostic> {
    if !visited.insert(file.to_path_buf()) {
        return Ok(());
    }
    let unscannable = |line: usize, column: usize, message: String| DevCompileDiagnostic {
        file: file.display().to_string(),
        line,
        column,
        message,
        rendered: String::new(),
    };
    let src = std::fs::read_to_string(file)
        .map_err(|e| unscannable(1, 1, format!("cannot read this module: {e}")))?;
    let ast = syn::parse_file(&src).map_err(|e| {
        let at = e.span().start();
        unscannable(
            at.line,
            at.column + 1,
            format!("cannot parse this module: {e}"),
        )
    })?;
    let at = ModuleSite {
        file,
        path_base: file.parent().unwrap_or(Path::new(".")).to_path_buf(),
        child_dir: child_dir.to_path_buf(),
    };
    collect_items_type_decls(&ast.items, prefix, &at, visited, out)
}

/// Where the items of one module come from: the source `file` they are in, the
/// directory a child module's `#[path]` is relative to, and the directory a
/// child module without one lives in.
struct ModuleSite<'a> {
    file: &'a Path,
    path_base: PathBuf,
    child_dir: PathBuf,
}

/// The `#[path = "..."]` values on a module: the one that applies everywhere,
/// and those that apply under a `#[cfg_attr(...)]` condition.
fn module_path_attrs(attrs: &[syn::Attribute]) -> (Option<String>, Vec<String>) {
    fn conditional(meta: &syn::Meta, out: &mut Vec<String>) {
        match meta {
            syn::Meta::NameValue(_) => out.extend(path_value(meta)),
            syn::Meta::List(list) if list.path.is_ident("cfg_attr") => {
                let parser =
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated;
                if let Ok(nested) = list.parse_args_with(parser) {
                    // The first element is the condition.
                    for meta in nested.iter().skip(1) {
                        conditional(meta, out);
                    }
                }
            }
            _ => {}
        }
    }
    fn path_value(meta: &syn::Meta) -> Option<String> {
        let syn::Meta::NameValue(nv) = meta else {
            return None;
        };
        let syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(path),
            ..
        }) = &nv.value
        else {
            return None;
        };
        nv.path.is_ident("path").then(|| path.value())
    }
    let mut always = None;
    let mut when = Vec::new();
    for attr in attrs {
        match path_value(&attr.meta) {
            Some(path) => always = Some(path),
            None => conditional(&attr.meta, &mut when),
        }
    }
    (always, when)
}

/// Collects the type declarations of `items` in module `prefix`.
fn collect_items_type_decls(
    items: &[syn::Item],
    prefix: &str,
    at: &ModuleSite<'_>,
    visited: &mut std::collections::BTreeSet<PathBuf>,
    out: &mut Vec<ScannedTypeDecl>,
) -> Result<(), DevCompileDiagnostic> {
    let unscannable = |span: proc_macro2::Span, message: String| {
        let start = span.start();
        DevCompileDiagnostic {
            file: at.file.display().to_string(),
            line: start.line,
            column: start.column + 1,
            message,
            rendered: String::new(),
        }
    };
    for item in items {
        match item {
            syn::Item::Struct(s) => {
                let mut h = LayoutHasher::new(&format!("{prefix}::{}", s.ident));
                let mut refs = Vec::new();
                for attr in &s.attrs {
                    if attr.path().is_ident("repr") {
                        h = h.str(&attr.to_token_stream().to_string());
                    }
                }
                for (idx, field) in s.fields.iter().enumerate() {
                    let fname = field
                        .ident
                        .as_ref()
                        .map_or_else(|| idx.to_string(), ToString::to_string);
                    let fty = canonical_type_tokens(&field.ty);
                    h = h.field(&fname, &fty, idx as u64);
                    collect_referenced_type_idents(&field.ty, &mut refs);
                }
                refs.sort();
                refs.dedup();
                out.push(ScannedTypeDecl {
                    ident: s.ident.to_string(),
                    base_hash: h.finish(),
                    referenced_idents: refs,
                });
            }
            syn::Item::Enum(e) => {
                let mut h = LayoutHasher::new(&format!("{prefix}::{}", e.ident));
                let mut refs = Vec::new();
                for attr in &e.attrs {
                    if attr.path().is_ident("repr") {
                        h = h.str(&attr.to_token_stream().to_string());
                    }
                }
                for (v_idx, v) in e.variants.iter().enumerate() {
                    h = h.str(&v.ident.to_string()).u64(v_idx as u64);
                    if let Some((_, disc)) = &v.discriminant {
                        h = h.str(&disc.to_token_stream().to_string());
                    }
                    for (f_idx, field) in v.fields.iter().enumerate() {
                        let fname = field
                            .ident
                            .as_ref()
                            .map_or_else(|| f_idx.to_string(), ToString::to_string);
                        let fty = canonical_type_tokens(&field.ty);
                        h = h.field(&fname, &fty, f_idx as u64);
                        collect_referenced_type_idents(&field.ty, &mut refs);
                    }
                }
                refs.sort();
                refs.dedup();
                out.push(ScannedTypeDecl {
                    ident: e.ident.to_string(),
                    base_hash: h.finish(),
                    referenced_idents: refs,
                });
            }
            syn::Item::Mod(m) => {
                let name = syn::ext::IdentExt::unraw(&m.ident).to_string();
                let nested = format!("{prefix}::{name}");
                let (always, when) = module_path_attrs(&m.attrs);
                if let Some((_, inner)) = &m.content {
                    if always.is_none() && !when.is_empty() {
                        return Err(unscannable(
                            m.ident.span(),
                            format!(
                                "the layout scan cannot follow inline module `{name}`, whose \
                                 directory depends on `cfg_attr`; give it an unconditional \
                                 `#[path]` or move its child modules inline"
                            ),
                        ));
                    }
                    let dir =
                        always.map_or_else(|| at.child_dir.join(&name), |p| at.path_base.join(p));
                    let inline = ModuleSite {
                        file: at.file,
                        path_base: dir.clone(),
                        child_dir: dir,
                    };
                    collect_items_type_decls(inner, &nested, &inline, visited, out)?;
                    continue;
                }
                // A file named by `#[path]`, or `name/mod.rs`, owns the
                // directory it is in; `name.rs` keeps its children in `name/`.
                // Under a `cfg_attr` path, every file the module may come from
                // is scanned.
                let named = |p: &String| {
                    let file = at.path_base.join(p);
                    let dir = file.parent().unwrap_or(Path::new(".")).to_path_buf();
                    (file, dir)
                };
                let mut candidates: Vec<(PathBuf, PathBuf)> = Vec::new();
                if let Some(p) = &always {
                    candidates.push(named(p));
                } else {
                    candidates.extend(when.iter().map(named));
                    candidates.push((
                        at.child_dir.join(format!("{name}.rs")),
                        at.child_dir.join(&name),
                    ));
                    candidates.push((
                        at.child_dir.join(&name).join("mod.rs"),
                        at.child_dir.join(&name),
                    ));
                }
                // A module whose file is absent is configured out; `rustc`
                // reports one that is not.
                for (file, grandchild_dir) in candidates {
                    if file.is_file() {
                        scan_module_file(&file, &grandchild_dir, &nested, visited, out)?;
                    }
                }
            }
            syn::Item::Macro(m) if m.mac.path.is_ident("include") => {
                let Ok(path) = m.mac.parse_body::<syn::LitStr>() else {
                    return Err(unscannable(
                        m.mac
                            .path
                            .get_ident()
                            .map_or_else(proc_macro2::Span::call_site, syn::Ident::span),
                        "the layout scan cannot follow an `include!` whose path is not a \
                         string literal, so types it brings in would escape layout checks \
                         across reloads"
                            .to_owned(),
                    ));
                };
                let file = at
                    .file
                    .parent()
                    .unwrap_or(Path::new("."))
                    .join(path.value());
                if visited.insert(file.clone()) {
                    let src = std::fs::read_to_string(&file).map_err(|e| {
                        unscannable(
                            path.span(),
                            format!("cannot read included {}: {e}", file.display()),
                        )
                    })?;
                    let ast = syn::parse_file(&src).map_err(|e| {
                        unscannable(
                            path.span(),
                            format!("cannot parse included {}: {e}", file.display()),
                        )
                    })?;
                    let included = ModuleSite {
                        file: &file,
                        path_base: at.path_base.clone(),
                        child_dir: at.child_dir.clone(),
                    };
                    collect_items_type_decls(&ast.items, prefix, &included, visited, out)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn collect_referenced_type_idents(ty: &syn::Type, out: &mut Vec<String>) {
    match ty {
        syn::Type::Path(tp) => {
            if let Some(qself) = &tp.qself {
                collect_referenced_type_idents(&qself.ty, out);
            }
            if let Some(last) = tp.path.segments.last() {
                out.push(last.ident.to_string());
            }
            for seg in &tp.path.segments {
                if let syn::PathArguments::AngleBracketed(args) = &seg.arguments {
                    for arg in &args.args {
                        if let syn::GenericArgument::Type(inner) = arg {
                            collect_referenced_type_idents(inner, out);
                        } else if let syn::GenericArgument::AssocType(assoc) = arg {
                            collect_referenced_type_idents(&assoc.ty, out);
                        }
                    }
                }
            }
        }
        syn::Type::Reference(r) => collect_referenced_type_idents(&r.elem, out),
        syn::Type::Ptr(p) => collect_referenced_type_idents(&p.elem, out),
        syn::Type::Slice(s) => collect_referenced_type_idents(&s.elem, out),
        syn::Type::Array(a) => collect_referenced_type_idents(&a.elem, out),
        syn::Type::Paren(p) => collect_referenced_type_idents(&p.elem, out),
        syn::Type::Group(g) => collect_referenced_type_idents(&g.elem, out),
        syn::Type::Tuple(t) => {
            for elem in &t.elems {
                collect_referenced_type_idents(elem, out);
            }
        }
        _ => {}
    }
}

fn canonical_type_tokens(ty: &syn::Type) -> String {
    let mut out = String::new();
    for ch in ty.to_token_stream().to_string().chars() {
        if !ch.is_whitespace() {
            out.push(ch);
        }
    }
    out
}

/// Builds a synthetic `dreamvm_dev_reload` wrapper `cdylib` around `leaf` inside `work_dir`
/// (`$CARGO_TARGET_DIR/dream-dev-rustler/`), patching `rustler` to `dream_workspace_crates_dir`
/// without requiring any `unsafe` inside the user's crate (`#![forbid(unsafe_code)]` stays intact!).
///
/// # Errors
///
/// Returns deduplicated [`DevCompileDiagnostic`] entries when `cargo build` fails.
pub fn build_dev_leaf_cdylib(
    leaf: &DiscoveredLeafCrate,
    dream_crates_dir: &Path,
    work_dir: &Path,
    cargo_target_dir: &Path,
) -> Result<PathBuf, Vec<DevCompileDiagnostic>> {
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
        return Err(vec![DevCompileDiagnostic {
            file: leaf.manifest_path.display().to_string(),
            line: 1,
            column: 1,
            message: foreign_sdk_path_message(&leaf.package_name, path),
            rendered: String::new(),
        }]);
    }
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

    let host_runtime_crate = dream_crates_dir.join("dreamvm-host-runtime");
    let rustler_shim_crate = dream_crates_dir.join("dreamvm-rustler-shim");
    let native_crate = dream_crates_dir.join("dreamvm");
    let core_bif_crate = dream_crates_dir.join("dreamvm-core-bif");
    let resources_crate = dream_crates_dir.join("dreamvm-resources");

    let mut extra_deps = String::new();
    if leaf.uses_rustler {
        extra_deps.push_str(&format!(
            "rustler = {{ path = {:?} }}\n",
            rustler_shim_crate
        ));
    }

    // The leaf's `.dreamvm_abi_stamp` must carry the host's profile flags, so a
    // release host builds its leaves with `--release` and forced dlopen support.
    let host_is_release = env!("DREAMVM_DEV_PROFILE_FLAGS").starts_with("release:");
    // Its runtime crate also carries exactly the host's layout-relevant
    // features, so the two agree on every type that crosses the boundary.
    let cargo_profile = if host_is_release { "release" } else { "dev" };
    let host_runtime_features = {
        // `dev-reload-leaf` leaves the host's allocator table out of the leaf,
        // so the leaf's allocator can only find the host's.
        let mut features = vec!["dev-reload", "dev-reload-leaf"];
        if host_is_release {
            features.push("force-dev-reload");
        }
        features.extend(
            crate::dev_reload::abi::ABI_FEATURES
                .split(',')
                .filter(|name| !name.is_empty()),
        );
        format!("{features:?}")
    };
    let host_opt_toml = env!("DREAMVM_DEV_PROFILE_FLAGS")
        .split_once(":opt=")
        .map_or_else(
            || "1".to_owned(),
            |(_, opt)| {
                if opt.chars().all(|c| c.is_ascii_digit()) {
                    opt.to_owned()
                } else {
                    format!("{opt:?}")
                }
            },
        );

    let cargo_toml = format!(
        r#"[package]
name = "{wrapper_pkg}"
version = "0.1.0-dev"
edition = "2024"
publish = false

[workspace]

[profile.{cargo_profile}]
opt-level = {host_opt_toml}

[lib]
crate-type = ["cdylib"]

[dependencies]
user_leaf = {{ package = "{}", path = {:?} }}
dreamvm-host-runtime = {{ path = {:?}, default-features = false, features = {host_runtime_features} }}
dreamvm-core-bif = {{ path = {:?} }}
dreamvm-resources = {{ path = {:?} }}
{extra_deps}
[patch.crates-io]
rustler = {{ path = {:?} }}
dreamvm = {{ path = {:?} }}
"#,
        leaf.package_name,
        leaf.crate_dir,
        host_runtime_crate,
        core_bif_crate,
        resources_crate,
        rustler_shim_crate,
        native_crate,
    );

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
    // Resources are staged first; each module row then publishes with its
    // complete resource list.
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

    let pkg_lit = &leaf.package_name;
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
    let crate_str = dreamvm_host_runtime::dev_reload::DevStaticStr::from_static({pkg_lit:?});
    for reg in ::dreamvm_resources::inventory::iter::<dreamvm_core_bif::CoreBifRegistration> {{
        (vtable.submit_bif)(vtable.collector_ctx, crate_str, core::ptr::from_ref(reg));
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
    dreamvm_host_runtime::dev_reload::submit_native_children(vtable);
    {rustler_glue}
    0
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

    let type_hashes = scan_crate_type_layout_hashes(&leaf.lib_root).map_err(|d| vec![d])?;
    let mut cmd = Command::new("cargo");
    cmd.arg("build")
        .arg("--manifest-path")
        .arg(wrapper_dir.join("Cargo.toml"))
        .arg("--message-format=json")
        .env("CARGO_TARGET_DIR", cargo_target_dir);
    if host_is_release {
        cmd.arg("--release");
    }
    configure_dev_reload_rustflags(
        &mut cmd,
        std::env::var("CARGO_ENCODED_RUSTFLAGS").ok().as_deref(),
        std::env::var("RUSTFLAGS").ok().as_deref(),
    );
    for (ident, hash) in &type_hashes {
        cmd.env(format!("DREAMVM_LAYOUT_{ident}"), format!("{hash:016x}"));
    }

    let output = cmd.output().map_err(|e| {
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
                    // Deduplicate cascading "aborting due to N previous errors" noise!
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
        return Ok(path);
    }

    if diagnostics.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        diagnostics.push(DevCompileDiagnostic {
            file: leaf.manifest_path.display().to_string(),
            line: 1,
            column: 1,
            message: if stderr.is_empty() {
                "cargo build failed without producing a cdylib".to_owned()
            } else {
                stderr
            },
            rendered: String::new(),
        });
    }
    Err(diagnostics)
}

/// The wrapper crate's package (and directory) name. Two projects sharing one
/// Cargo target can each have a leaf with the same package name, so the name
/// also carries a short FNV-1a hash of the leaf's canonical manifest path.
fn wrapper_package_name(leaf: &DiscoveredLeafCrate) -> String {
    let manifest =
        std::fs::canonicalize(&leaf.manifest_path).unwrap_or_else(|_| leaf.manifest_path.clone());
    let hash = manifest
        .to_string_lossy()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("dreamvm-dev-shim-{}-{:08x}", leaf.package_name, hash as u32)
}

fn configure_dev_reload_rustflags(
    cmd: &mut Command,
    encoded_env: Option<&str>,
    plain_env: Option<&str>,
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
        let runtime = host_crates.join("dreamvm-host-runtime");
        assert!(wrapper.contains(&format!("{runtime:?}")), "{wrapper}");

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
            "sdk = { package = \"dreamvm\", version = \"=0.1.0-dev\" }\n",
        );
        assert!(renamed.uses_dream_sdk && renamed.sdk_path_deps.is_empty());
        assert!(leaf("nif", "dreamvm-nif = \"=0.1.0-dev\"\n").uses_dream_sdk);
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
        );
        let (plain, encoded) = collect_flag_envs(&cmd);
        assert_eq!(plain, Some(None), "RUSTFLAGS must be explicitly removed");
        assert_eq!(
            encoded,
            Some(Some(
                "-D\x1fwarnings\x1f-C\x1ftarget-cpu=generic\x1f--cfg\x1fdreamvm_dev_reload"
                    .to_owned()
            ))
        );

        let mut cmd_plain = Command::new("cargo");
        configure_dev_reload_rustflags(&mut cmd_plain, None, Some("-C debuginfo=1 -D warnings"));
        let (plain2, encoded2) = collect_flag_envs(&cmd_plain);
        assert_eq!(plain2, Some(None));
        assert_eq!(
            encoded2,
            Some(Some(
                "-C\x1fdebuginfo=1\x1f-D\x1fwarnings\x1f--cfg\x1fdreamvm_dev_reload".to_owned()
            ))
        );

        let mut cmd_empty_enc = Command::new("cargo");
        configure_dev_reload_rustflags(&mut cmd_empty_enc, Some(""), Some("-D warnings"));
        let (_, encoded3) = collect_flag_envs(&cmd_empty_enc);
        assert_eq!(
            encoded3,
            Some(Some("--cfg\x1fdreamvm_dev_reload".to_owned())),
            "explicit empty CARGO_ENCODED_RUSTFLAGS must take precedence over RUSTFLAGS"
        );
    }

    fn scan(lib_root: &Path) -> BTreeMap<String, u64> {
        scan_crate_type_layout_hashes(lib_root).expect("scannable module tree")
    }

    #[test]
    fn a_layout_edit_reaches_a_type_any_number_of_references_away() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("lib.rs");
        let chain = |leaf_ty: &str| {
            let mut src = String::new();
            for depth in 0..12 {
                src.push_str(&format!("pub struct T{depth}(pub T{});\n", depth + 1));
            }
            src.push_str(&format!("pub struct T12(pub {leaf_ty});\n"));
            src
        };
        std::fs::write(&lib, chain("u32")).unwrap();
        let before = scan(&lib)["T0"];
        std::fs::write(&lib, chain("f32")).unwrap();
        assert_ne!(before, scan(&lib)["T0"]);
    }

    #[test]
    fn mutually_referencing_types_get_a_stable_signature() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("lib.rs");
        std::fs::write(
            &lib,
            "pub struct A(pub Option<Box<B>>);\npub struct B(pub Option<Box<A>>, pub u8);\n",
        )
        .unwrap();
        let first = scan(&lib);
        assert_eq!(first, scan(&lib));
        std::fs::write(
            &lib,
            "pub struct A(pub Option<Box<B>>);\npub struct B(pub Option<Box<A>>, pub u16);\n",
        )
        .unwrap();
        assert_ne!(first["A"], scan(&lib)["A"]);
    }

    #[test]
    fn the_scan_follows_the_library_target_and_its_modules() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("Cargo.toml");
        std::fs::write(
            &manifest,
            "[package]\nname = \"custom_root\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [lib]\npath = \"native_src/root.rs\"\n",
        )
        .unwrap();
        let root = dir.path().join("native_src");
        std::fs::create_dir_all(root.join("inner")).unwrap();
        std::fs::write(
            root.join("root.rs"),
            "mod inner;\n#[path = \"elsewhere.rs\"]\nmod moved;\n#[cfg(any())]\nmod absent;\n\
             pub struct Outer(pub inner::Deep, pub moved::Moved);\n",
        )
        .unwrap();
        std::fs::write(
            root.join("inner.rs"),
            "mod deeper;\npub use deeper::Deep;\n",
        )
        .unwrap();
        std::fs::write(root.join("inner/deeper.rs"), "pub struct Deep(pub u8);\n").unwrap();
        std::fs::write(root.join("elsewhere.rs"), "pub struct Moved(pub u8);\n").unwrap();
        // Not in the module tree, and not valid Rust: never read.
        std::fs::write(root.join("scratch.rs"), "fn {").unwrap();

        let leaf = parse_leaf_manifest(&manifest)
            .unwrap()
            .expect("a library crate");
        assert_eq!(leaf.lib_root, root.join("root.rs"));
        let before = scan(&leaf.lib_root);
        assert!(
            ["Outer", "Deep", "Moved"]
                .iter()
                .all(|t| before.contains_key(*t))
        );

        std::fs::write(root.join("inner/deeper.rs"), "pub struct Deep(pub i8);\n").unwrap();
        let after_deep = scan(&leaf.lib_root);
        assert_ne!(before["Outer"], after_deep["Outer"]);
        std::fs::write(root.join("elsewhere.rs"), "pub struct Moved(pub i8);\n").unwrap();
        assert_ne!(after_deep["Outer"], scan(&leaf.lib_root)["Outer"]);
    }

    #[test]
    fn a_same_size_edit_in_a_cfg_attr_path_module_changes_the_signature() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("lib.rs");
        std::fs::write(
            &lib,
            "#[cfg_attr(unix, path = \"linux.rs\")]\n#[cfg_attr(windows, path = \"windows.rs\")]\n\
             mod detail;\npub struct Outer(pub detail::Inner);\n",
        )
        .unwrap();
        let inner = |ty: &str| format!("#[repr(transparent)]\npub struct Inner(pub {ty});\n");
        std::fs::write(dir.path().join("linux.rs"), inner("u32")).unwrap();
        let before = scan(&lib)["Outer"];
        // Same size and alignment, but a payload of 0 is no longer valid.
        std::fs::write(dir.path().join("linux.rs"), inner("core::num::NonZeroU32")).unwrap();
        assert_ne!(before, scan(&lib)["Outer"]);
    }

    #[test]
    fn included_source_is_scanned_and_an_unresolvable_include_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("lib.rs");
        std::fs::write(
            &lib,
            "include!(\"parts.rs\");\npub struct Outer(pub Part);\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("parts.rs"), "pub struct Part(pub u32);\n").unwrap();
        let before = scan(&lib)["Outer"];
        std::fs::write(dir.path().join("parts.rs"), "pub struct Part(pub i32);\n").unwrap();
        assert_ne!(before, scan(&lib)["Outer"]);

        std::fs::write(
            &lib,
            "include!(concat!(env!(\"OUT_DIR\"), \"/gen.rs\"));\npub struct Outer(pub u8);\n",
        )
        .unwrap();
        let diag = scan_crate_type_layout_hashes(&lib).unwrap_err();
        assert_eq!((diag.line, diag.column), (1, 1), "{diag:?}");
        assert!(diag.message.contains("include!"), "{diag:?}");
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

    #[test]
    fn a_module_the_scan_cannot_parse_is_reported_with_its_location() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("lib.rs");
        std::fs::write(&lib, "mod broken;\npub struct Fine(pub u8);\n").unwrap();
        std::fs::write(
            dir.path().join("broken.rs"),
            "pub struct Ok;\n\npub struct {\n",
        )
        .unwrap();
        let diag = scan_crate_type_layout_hashes(&lib).unwrap_err();
        assert!(diag.file.ends_with("broken.rs"), "{diag:?}");
        assert_eq!(diag.line, 3, "{diag:?}");
        assert!(diag.message.contains("cannot parse"), "{diag:?}");
    }
}
