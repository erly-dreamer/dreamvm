//! Testable support for the `dreamvm-embedded-bundles` build script's runtime archives.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

/// The source-tree packing policy for the embedded OTP ZIP.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OtpZipPolicy {
    /// Compress every archive entry. This remains the explicit compact opt-out.
    Deflated,
    /// Store the boot BEAMs (`no_dot_erlang.script` `primLoad`), `.boot` and
    /// `.app` metadata, and the OTP startup/compiler BEAM spine uncompressed.
    BootBeamsStored,
}

impl OtpZipPolicy {
    pub(crate) const DEFAULT: Self = Self::BootBeamsStored;

    pub(crate) fn parse(value: Option<&OsStr>) -> Result<Self, String> {
        match value {
            None => Ok(Self::DEFAULT),
            Some(value) if value == "deflated" => Ok(Self::Deflated),
            Some(value) if value == "boot-beams-stored" => Ok(Self::BootBeamsStored),
            Some(value) => Err(format!(
                "unknown DREAMVM_EMBED_OTP_ZIP_POLICY {value:?}; expected \"deflated\" or \"boot-beams-stored\""
            )),
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Deflated => "deflated",
            Self::BootBeamsStored => "boot-beams-stored",
        }
    }
}

/// The source-tree packing policy for the embedded Elixir ZIP.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ElixirZipPolicy {
    /// Compress every archive entry (`DREAMVM_EMBED_ELIXIR_ZIP_POLICY=deflated`).
    Deflated,
    /// Store all `lib/*/ebin/*.{beam,app}` entries uncompressed for zero-copy startup.
    EbinStored,
}

impl ElixirZipPolicy {
    pub(crate) const DEFAULT: Self = Self::EbinStored;

    pub(crate) fn parse(value: Option<&OsStr>) -> Result<Self, String> {
        match value {
            None => Ok(Self::DEFAULT),
            Some(value) if value == "deflated" => Ok(Self::Deflated),
            Some(value) if value == "ebin-stored" => Ok(Self::EbinStored),
            Some(value) => Err(format!(
                "unknown DREAMVM_EMBED_ELIXIR_ZIP_POLICY {value:?}; expected \"deflated\" or \"ebin-stored\""
            )),
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Deflated => "deflated",
            Self::EbinStored => "ebin-stored",
        }
    }
}

/// Sorted OTP startup/eval/compiler BEAM module stems marked `Stored` alongside `no_dot_erlang`.
pub(crate) const OTP_EXTRA_STORED_BEAM_STEMS: &[&str] = &[
    "beam_asm",
    "beam_dict",
    "beam_lib",
    "beam_validator",
    "compile",
    "epp",
    "erl_anno",
    "erl_internal",
    "erl_lint",
    "erl_parse",
    "erl_scan",
    "eval_bits",
    "logger_olp",
    "logger_proxy",
    "ordsets",
    "os",
    "peer",
    "proplists",
    "queue",
    "re",
    "string",
    "unicode_util",
    "v3_core",
];

/// True when an OTP archive relative entry name is additionally `Stored` under [`OtpZipPolicy::BootBeamsStored`].
pub(crate) fn is_otp_extra_stored_entry(name: &str) -> bool {
    let mut parts = name.split('/');
    match (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) {
        (Some("bin"), Some(file), None, None, None) => file.ends_with(".boot"),
        (Some("releases"), Some(rel), Some(file), None, None) => {
            !rel.is_empty() && file.ends_with(".boot")
        }
        (Some("lib"), Some(app), Some("ebin"), Some(file), None) if !app.is_empty() => {
            if file.ends_with(".app") {
                return true;
            }
            if let Some(stem) = file.strip_suffix(".beam") {
                return app == "compiler"
                    || app.starts_with("compiler-")
                    || stem.starts_with("beam_ssa")
                    || OTP_EXTRA_STORED_BEAM_STEMS.binary_search(&stem).is_ok();
            }
            false
        }
        _ => false,
    }
}

/// True when an Elixir archive relative entry name is `Stored` under [`ElixirZipPolicy::EbinStored`].
pub(crate) fn is_elixir_stored_entry(name: &str) -> bool {
    let mut parts = name.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next()),
        (Some("lib"), Some(app), Some("ebin"), Some(file), None)
            if !app.is_empty() && (file.ends_with(".beam") || file.ends_with(".app"))
    )
}

/// Aggregate ZIP metadata used to identify a measured archive exactly.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct MethodStats {
    pub(crate) entries: u64,
    pub(crate) compressed_bytes: u64,
    pub(crate) uncompressed_bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ArchiveStats {
    pub(crate) stored: MethodStats,
    pub(crate) deflated: MethodStats,
}

pub(crate) fn archive_stamp_named(
    script_hash: u64,
    root: &Path,
    version: &str,
    licenses_key: u64,
    policy_str: &str,
) -> String {
    format!(
        "h{script_hash:016x}\n{:?}\n{version}\n{licenses_key}\n{policy_str}\n",
        // Debug escapes non-UTF-8 path bytes, so distinct roots stay distinct.
        root,
    )
}

/// Include the policy in the incremental archive identity.
pub(crate) fn archive_stamp(
    script_hash: u64,
    root: &Path,
    version: &str,
    licenses_key: u64,
    policy: OtpZipPolicy,
) -> String {
    archive_stamp_named(script_hash, root, version, licenses_key, policy.as_str())
}

/// Per-application directories packed whole, beside the flat `ebin`.
///
/// `include` and `priv` are the two an OTP application declares to the world.
/// `proper_ext` is the third, and it is a *code* directory rather than a data
/// one: `ct_property_test:init_tool_extensions/1` does
///
/// ```erlang
/// true = code:add_patha(filename:join(code:lib_dir(common_test), proper_ext)),
/// ```
///
/// unconditionally as soon as it finds PropEr or QuickCheck on the path, and
/// the `true =` makes a missing directory a `{badmatch,{error,bad_directory}}`
/// crash rather than a degradation. Only `common_test` ships one: of the
/// pinned install's per-application directories outside `ebin`, `include`, and
/// `priv`, this and `wx/doc` are the only two holding `.beam` files, and
/// `wx/doc`'s are example programs nothing loads.
const APP_SUBDIRS: [&str; 3] = ["include", "priv", "proper_ext"];

/// The one ERTS executable an embedded OTP root ships: `inet_gethost_native`'s port program.
pub(crate) const BINDIR_PROGRAM: &str = "inet_gethost";

/// Pack an OTP-shaped tree using the production archive implementation.
///
/// The archive contains every application's flat `ebin`, its recursive
/// [`APP_SUBDIRS`] (non-native `priv` files only), release and named-boot
/// artifacts, the `erts-<vsn>/bin/inet_gethost` port program (mode 0755), install
/// attribution, and the supplied repository license directory. Native shared
/// objects stay excluded. Entries are ordered lexically
/// and use ZIP's stable default metadata; the policy changes only the method of
/// its selected BEAM entries.
pub(crate) fn pack_tree(
    root: &Path,
    repo_licenses: &[(String, Vec<u8>)],
    archive_license_subdir: &str,
    policy: OtpZipPolicy,
) -> std::io::Result<Vec<u8>> {
    let boot_beams = match policy {
        OtpZipPolicy::Deflated => BTreeSet::new(),
        OtpZipPolicy::BootBeamsStored => boot_resident_beams(root)?,
    };
    pack_tree_with_selector(root, repo_licenses, archive_license_subdir, |rel, name| {
        policy == OtpZipPolicy::BootBeamsStored
            && (boot_beams.contains(rel) || is_otp_extra_stored_entry(name))
    })
}

pub(crate) fn pack_elixir_tree(
    root: &Path,
    repo_licenses: &[(String, Vec<u8>)],
    archive_license_subdir: &str,
    policy: ElixirZipPolicy,
) -> std::io::Result<Vec<u8>> {
    pack_elixir_tree_with_extra(root, repo_licenses, archive_license_subdir, policy, &[])
}

pub(crate) fn pack_elixir_tree_with_extra(
    root: &Path,
    repo_licenses: &[(String, Vec<u8>)],
    archive_license_subdir: &str,
    policy: ElixirZipPolicy,
    extra_ebin_files: &[(&str, &[u8])],
) -> std::io::Result<Vec<u8>> {
    pack_tree_with_selector_and_extra(
        root,
        repo_licenses,
        archive_license_subdir,
        extra_ebin_files,
        |_, name| policy == ElixirZipPolicy::EbinStored && is_elixir_stored_entry(name),
    )
}

fn pack_tree_with_selector(
    root: &Path,
    repo_licenses: &[(String, Vec<u8>)],
    archive_license_subdir: &str,
    should_store: impl FnMut(&Path, &str) -> bool,
) -> std::io::Result<Vec<u8>> {
    pack_tree_with_selector_and_extra(
        root,
        repo_licenses,
        archive_license_subdir,
        &[],
        should_store,
    )
}

fn pack_tree_with_selector_and_extra(
    root: &Path,
    repo_licenses: &[(String, Vec<u8>)],
    archive_license_subdir: &str,
    extra_ebin_files: &[(&str, &[u8])],
    mut should_store: impl FnMut(&Path, &str) -> bool,
) -> std::io::Result<Vec<u8>> {
    let mut extra_map: BTreeMap<&str, &[u8]> = BTreeMap::new();
    for &(name, bytes) in extra_ebin_files {
        extra_map.insert(name, bytes);
    }

    let mut buf = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));

        // Per app, pack ebin/* (flat) + include/**, priv/** and proper_ext/**
        // (recursed).
        let lib = root.join("lib");
        if lib.is_dir() {
            for app in sorted_dir(&lib)? {
                let app_name = app.file_name().and_then(OsStr::to_str).unwrap_or_default();
                let ebin = app.join("ebin");
                if ebin.is_dir() {
                    for file in sorted_dir(&ebin)? {
                        if file.is_file() {
                            let rel_str =
                                archive_name(file.strip_prefix(root).expect("file is under root"))?;
                            if extra_map.contains_key(rel_str.as_str()) {
                                continue;
                            }
                            add_file_selected(&mut zip, root, &file, &mut should_store)?;
                        }
                    }
                    if app_name == "elixir" {
                        for (&entry_name, &bytes) in &extra_map {
                            let method = if should_store(Path::new(entry_name), entry_name) {
                                zip::CompressionMethod::Stored
                            } else {
                                zip::CompressionMethod::Deflated
                            };
                            let options =
                                zip::write::FileOptions::default().compression_method(method);
                            zip.start_file(entry_name, options)?;
                            zip.write_all(bytes)?;
                        }
                    }
                }
                for sub in APP_SUBDIRS {
                    let dir = app.join(sub);
                    if dir.is_dir() {
                        add_tree(&mut zip, root, &dir)?;
                    }
                }
            }
        }

        // releases/*/{*.boot,*.script,OTP_VERSION}
        let releases = root.join("releases");
        if releases.is_dir() {
            for rel in sorted_dir(&releases)? {
                if !rel.is_dir() {
                    continue;
                }
                for file in sorted_dir(&rel)? {
                    if is_boot_artifact(&file) || is_release_metadata(&file) {
                        add_file_selected(&mut zip, root, &file, &mut should_store)?;
                    }
                }
            }
        }

        // bin/*.boot
        let bin = root.join("bin");
        if bin.is_dir() {
            for file in sorted_dir(&bin)? {
                if file
                    .extension()
                    .is_some_and(|extension| extension == "boot")
                {
                    add_file_selected(&mut zip, root, &file, &mut should_store)?;
                }
            }
        }

        // erts-<vsn>/bin/inet_gethost: the port program `inet_gethost_native` runs from
        // `init:get_argument(bindir)`. The runtime writes it out to disk to execute it.
        for erts in sorted_dir(root)? {
            let is_erts = erts
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("erts-"));
            let program = erts.join("bin").join(BINDIR_PROGRAM);
            if is_erts && program.is_file() {
                let name =
                    archive_name(program.strip_prefix(root).expect("program is under root"))?;
                let options = zip::write::FileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated)
                    .unix_permissions(0o755);
                zip.start_file(name, options)?;
                zip.write_all(&std::fs::read(&program)?)?;
            }
        }

        for name in ["LICENSE.txt", "LICENSE", "NOTICE", "NOTICE.md"] {
            let path = root.join(name);
            if path.is_file() {
                add_file(&mut zip, root, &path, &BTreeSet::new())?;
            }
        }

        for (name, bytes) in repo_licenses {
            let options = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zip.start_file(format!("licenses/{archive_license_subdir}/{name}"), options)?;
            zip.write_all(bytes)?;
        }

        zip.finish()?;
    }
    Ok(buf)
}

/// Validate and summarize an archive without rewriting its bytes.
pub(crate) fn inspect_archive(bytes: &[u8]) -> Result<ArchiveStats, String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|error| format!("not a readable ZIP: {error}"))?;
    if archive.is_empty() {
        return Err("archive is empty".to_string());
    }

    let mut stats = ArchiveStats::default();
    let mut names = BTreeSet::new();
    for index in 0..archive.len() {
        let file = archive
            .by_index_raw(index)
            .map_err(|error| format!("cannot inspect ZIP entry {index}: {error}"))?;
        if !names.insert(file.name().to_string()) {
            return Err(format!("duplicate ZIP entry name {:?}", file.name()));
        }
        let method = match file.compression() {
            zip::CompressionMethod::Stored => &mut stats.stored,
            zip::CompressionMethod::Deflated => &mut stats.deflated,
            method => {
                return Err(format!(
                    "entry {:?} uses unsupported ZIP method {method:?}",
                    file.name()
                ));
            }
        };
        method.entries += 1;
        method.compressed_bytes += file.compressed_size();
        method.uncompressed_bytes += file.size();
    }
    Ok(stats)
}

/// Classify an OTP archive from its actual methods and entry-name set.
///
/// An archive with no Stored entries is all-Deflated. Any archive with Stored
/// entries must contain one authoritative `releases/*/no_dot_erlang.script`,
/// and its Stored names must be exactly the script-derived boot BEAM set.
pub(crate) fn classify_otp_archive_policy(bytes: &[u8]) -> Result<OtpZipPolicy, String> {
    let stats = inspect_archive(bytes)?;
    if stats.stored.entries == 0 {
        return Ok(OtpZipPolicy::Deflated);
    }

    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|error| format!("not a readable ZIP: {error}"))?;
    let mut stored = BTreeSet::new();
    let mut names = Vec::with_capacity(archive.len());
    let mut script_positions = Vec::new();
    for index in 0..archive.len() {
        let file = archive
            .by_index_raw(index)
            .map_err(|error| format!("cannot inspect ZIP entry {index}: {error}"))?;
        let name = file.name().to_string();
        if file.compression() == zip::CompressionMethod::Stored {
            stored.insert(name.clone());
        }
        if is_embedded_no_dot_script(&name) {
            script_positions.push(index);
        }
        names.push(name);
    }
    if script_positions.len() != 1 {
        return Err(format!(
            "hybrid archive must contain exactly one releases/*/no_dot_erlang.script; found {}",
            script_positions.len()
        ));
    }

    let mut script = String::new();
    archive
        .by_index(script_positions[0])
        .map_err(|error| format!("cannot read embedded no-dot script: {error}"))?
        .read_to_string(&mut script)
        .map_err(|error| format!("embedded no-dot script is not UTF-8 text: {error}"))?;
    let modules = parse_prim_load_modules(&script).map_err(|error| error.to_string())?;
    let ebin_dirs = parse_boot_paths(&script).map_err(|error| error.to_string())?;
    let mut expected = boot_beam_names_from_entries(&names, &modules, &ebin_dirs)?;
    for name in &names {
        if is_otp_extra_stored_entry(name) {
            expected.insert(name.clone());
        }
    }
    if stored != expected {
        let missing: Vec<_> = expected.difference(&stored).cloned().collect();
        let extra: Vec<_> = stored.difference(&expected).cloned().collect();
        return Err(format!(
            "Stored entries do not match the no-dot boot BEAM set (must be Stored: {missing:?}; unexpected Stored: {extra:?})"
        ));
    }
    Ok(OtpZipPolicy::BootBeamsStored)
}

/// Classify an Elixir archive from its actual methods and entry-name set.
pub(crate) fn classify_elixir_archive_policy(bytes: &[u8]) -> Result<ElixirZipPolicy, String> {
    let stats = inspect_archive(bytes)?;
    if stats.stored.entries == 0 {
        return Ok(ElixirZipPolicy::Deflated);
    }
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|error| format!("not a readable ZIP: {error}"))?;
    let mut stored = BTreeSet::new();
    let mut expected = BTreeSet::new();
    for index in 0..archive.len() {
        let file = archive
            .by_index_raw(index)
            .map_err(|error| format!("cannot inspect ZIP entry {index}: {error}"))?;
        let name = file.name().to_string();
        if file.compression() == zip::CompressionMethod::Stored {
            stored.insert(name.clone());
        }
        if is_elixir_stored_entry(&name) {
            expected.insert(name);
        }
    }
    if stored != expected {
        let missing: Vec<_> = expected.difference(&stored).cloned().collect();
        let extra: Vec<_> = stored.difference(&expected).cloned().collect();
        return Err(format!(
            "Elixir Stored entries do not match ebin set (must be Stored: {missing:?}; unexpected Stored: {extra:?})"
        ));
    }
    Ok(ElixirZipPolicy::EbinStored)
}

/// Resolve an optional explicit selector against an archive's classified bytes.
pub(crate) fn resolve_configured_policy(
    requested: Option<OtpZipPolicy>,
    actual: OtpZipPolicy,
) -> Result<OtpZipPolicy, String> {
    if let Some(requested) = requested
        && requested != actual
    {
        return Err(format!(
            "requested policy {} conflicts with actual policy {}",
            requested.as_str(),
            actual.as_str()
        ));
    }
    Ok(actual)
}

/// Read and validate a configured prepacked archive without transforming it.
pub(crate) fn read_configured_archive(path: &Path) -> Result<(Vec<u8>, ArchiveStats), String> {
    let bytes = std::fs::read(path)
        .map_err(|error| format!("cannot read configured archive {}: {error}", path.display()))?;
    let stats = inspect_archive(&bytes)?;
    Ok((bytes, stats))
}

fn is_embedded_no_dot_script(name: &str) -> bool {
    let parts: Vec<_> = name.split('/').collect();
    parts.len() == 3
        && parts[0] == "releases"
        && !parts[1].is_empty()
        && parts[2] == "no_dot_erlang.script"
}

fn boot_beam_names_from_entries(
    names: &[String],
    modules: &BTreeSet<String>,
    ebin_dirs: &BTreeSet<PathBuf>,
) -> Result<BTreeSet<String>, String> {
    let mut beam_by_module = BTreeMap::<String, String>::new();
    for name in names {
        let path = Path::new(name);
        if !ebin_dirs.iter().any(|dir| {
            path.parent() == Some(dir.as_path())
                && path.extension().and_then(OsStr::to_str) == Some("beam")
        }) {
            continue;
        }
        let module = path
            .file_stem()
            .and_then(OsStr::to_str)
            .ok_or_else(|| format!("non-UTF-8 boot BEAM entry {name:?}"))?
            .to_string();
        if let Some(previous) = beam_by_module.insert(module.clone(), name.clone()) {
            return Err(format!(
                "boot module {module} appears in both {previous:?} and {name:?}"
            ));
        }
    }

    let archived: BTreeSet<_> = beam_by_module.keys().cloned().collect();
    if &archived != modules {
        let missing: Vec<_> = modules.difference(&archived).cloned().collect();
        let extra: Vec<_> = archived.difference(modules).cloned().collect();
        return Err(format!(
            "embedded primLoad modules do not match its ebin entries (missing files: {missing:?}; unlisted files: {extra:?})"
        ));
    }
    Ok(beam_by_module.into_values().collect())
}

/// Derive the exact stored set from the authoritative installed boot script.
///
/// Every unique `$ROOT/.../ebin` path named by a `path` action is scanned, and
/// its `.beam` stems must equal the union of all `primLoad` module atoms. This
/// keeps the selector version-independent while failing loud if OTP changes the
/// script shape or an installation is incomplete.
fn boot_resident_beams(root: &Path) -> std::io::Result<BTreeSet<PathBuf>> {
    let script_path = no_dot_boot_script(root)?;
    let script = std::fs::read_to_string(&script_path)?;
    let modules = parse_prim_load_modules(&script)?;
    let ebin_dirs = parse_boot_paths(&script)?;

    let mut beam_by_module = BTreeMap::<String, PathBuf>::new();
    for relative_dir in ebin_dirs {
        let dir = root.join(&relative_dir);
        if !dir.is_dir() {
            return Err(invalid_data(format!(
                "{} names missing ebin directory {}",
                script_path.display(),
                dir.display()
            )));
        }
        for file in sorted_dir(&dir)? {
            if !file.is_file() || file.extension().and_then(OsStr::to_str) != Some("beam") {
                continue;
            }
            let module = file
                .file_stem()
                .and_then(OsStr::to_str)
                .ok_or_else(|| invalid_data(format!("non-UTF-8 BEAM path {}", file.display())))?
                .to_string();
            let relative = file
                .strip_prefix(root)
                .expect("boot ebin is under OTP root")
                .to_path_buf();
            if let Some(previous) = beam_by_module.insert(module.clone(), relative) {
                return Err(invalid_data(format!(
                    "boot module {module} appears in both {} and {}",
                    previous.display(),
                    file.display()
                )));
            }
        }
    }

    let installed: BTreeSet<_> = beam_by_module.keys().cloned().collect();
    if installed != modules {
        let missing: Vec<_> = modules.difference(&installed).cloned().collect();
        let extra: Vec<_> = installed.difference(&modules).cloned().collect();
        return Err(invalid_data(format!(
            "{} primLoad modules do not match its ebin paths (missing files: {missing:?}; unlisted files: {extra:?})",
            script_path.display()
        )));
    }
    Ok(beam_by_module.into_values().collect())
}

fn no_dot_boot_script(root: &Path) -> std::io::Result<PathBuf> {
    let start_erl = std::fs::read_to_string(root.join("releases/start_erl.data"))?;
    let release = start_erl
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| invalid_data("releases/start_erl.data has no release field"))?;
    let script = root
        .join("releases")
        .join(release)
        .join("no_dot_erlang.script");
    if !script.is_file() {
        return Err(invalid_data(format!(
            "authoritative no-dot boot script is missing: {}",
            script.display()
        )));
    }
    Ok(script)
}

fn parse_prim_load_modules(script: &str) -> std::io::Result<BTreeSet<String>> {
    let lists = action_lists(script, "primLoad")?;
    let mut modules = BTreeSet::new();
    for list in lists {
        for token in list
            .split(',')
            .map(str::trim)
            .filter(|token| !token.is_empty())
        {
            if !token.chars().all(|character| {
                character.is_ascii_alphanumeric() || character == '_' || character == '@'
            }) {
                return Err(invalid_data(format!(
                    "unsupported primLoad module atom {token:?}"
                )));
            }
            if !modules.insert(token.to_string()) {
                return Err(invalid_data(format!("duplicate primLoad module {token:?}")));
            }
        }
    }
    if modules.is_empty() {
        return Err(invalid_data("no primLoad modules in no-dot boot script"));
    }
    Ok(modules)
}

fn parse_boot_paths(script: &str) -> std::io::Result<BTreeSet<PathBuf>> {
    let lists = action_lists(script, "path")?;
    let mut paths = BTreeSet::new();
    for list in lists {
        let mut rest = list;
        while let Some(start) = rest.find('"') {
            rest = &rest[start + 1..];
            let end = rest
                .find('"')
                .ok_or_else(|| invalid_data("unterminated path string in boot script"))?;
            let value = &rest[..end];
            rest = &rest[end + 1..];
            let relative = value.strip_prefix("$ROOT/").ok_or_else(|| {
                invalid_data(format!("boot path is not rooted at $ROOT: {value:?}"))
            })?;
            let path = PathBuf::from(relative);
            if path
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
                || path.file_name().and_then(OsStr::to_str) != Some("ebin")
            {
                return Err(invalid_data(format!(
                    "unsupported boot ebin path {value:?}"
                )));
            }
            paths.insert(path);
        }
    }
    if paths.is_empty() {
        return Err(invalid_data("no ebin paths in no-dot boot script"));
    }
    Ok(paths)
}

fn action_lists<'a>(script: &'a str, action: &str) -> std::io::Result<Vec<&'a str>> {
    let needle = format!("{{{action},");
    let mut rest = script;
    let mut lists = Vec::new();
    while let Some(position) = rest.find(&needle) {
        rest = &rest[position + needle.len()..];
        let start = rest
            .find('[')
            .ok_or_else(|| invalid_data(format!("{action} action has no list")))?;
        rest = &rest[start + 1..];
        let end = rest
            .find(']')
            .ok_or_else(|| invalid_data(format!("{action} action has an unterminated list")))?;
        lists.push(&rest[..end]);
        rest = &rest[end + 1..];
    }
    if lists.is_empty() {
        return Err(invalid_data(format!("boot script has no {action} actions")));
    }
    Ok(lists)
}

fn is_boot_artifact(path: &Path) -> bool {
    matches!(
        path.extension().and_then(OsStr::to_str),
        Some("boot") | Some("script")
    )
}

/// Release-directory metadata read at runtime by name (no extension). Today just
/// `OTP_VERSION`, the full patch-level OTP version read via
/// `file:read_file($ROOT/releases/<otp_release>/OTP_VERSION)` (OTP only).
fn is_release_metadata(path: &Path) -> bool {
    path.file_name().and_then(OsStr::to_str) == Some("OTP_VERSION")
}

fn is_native_lib(path: &Path) -> bool {
    matches!(
        path.extension().and_then(OsStr::to_str),
        Some("so") | Some("dll") | Some("dylib") | Some("a")
    )
}

fn add_tree<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    root: &Path,
    dir: &Path,
) -> std::io::Result<()> {
    for entry in sorted_dir(dir)? {
        if entry.is_dir() {
            add_tree(zip, root, &entry)?;
        } else if entry.is_file() && !is_native_lib(&entry) {
            add_file(zip, root, &entry, &BTreeSet::new())?;
        }
    }
    Ok(())
}

fn add_file<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    root: &Path,
    file: &Path,
    stored_entries: &BTreeSet<PathBuf>,
) -> std::io::Result<()> {
    add_file_selected(zip, root, file, |rel, _| stored_entries.contains(rel))
}

fn add_file_selected<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    root: &Path,
    file: &Path,
    mut should_store: impl FnMut(&Path, &str) -> bool,
) -> std::io::Result<()> {
    let relative = file
        .strip_prefix(root)
        .expect("file is under root")
        .to_path_buf();
    let name = archive_name(&relative)?;
    let method = if should_store(&relative, &name) {
        zip::CompressionMethod::Stored
    } else {
        zip::CompressionMethod::Deflated
    };
    let options = zip::write::FileOptions::default().compression_method(method);
    zip.start_file(name, options)?;
    zip.write_all(&std::fs::read(file)?)?;
    Ok(())
}

/// The ZIP entry name for `relative`: its components joined by `/`.
///
/// The path must be non-empty, relative and made only of normal components: the
/// runtime refuses empty, `.`, `..` and rooted names. A component that is not
/// UTF-8 has no faithful ZIP spelling (a lossy one could merge two distinct
/// files into one entry name), and one containing `\` or NUL would be rejected
/// when the runtime indexes the archive, so all are refused here. So is a path
/// deeper than the runtime's 64-component index limit.
pub(crate) fn archive_name(relative: &Path) -> std::io::Result<String> {
    /// Mirrors the runtime's embedded-archive index limit on path depth.
    const MAX_PATH_COMPONENTS: usize = 64;
    let mut name = String::new();
    for (depth, component) in relative.components().enumerate() {
        if depth >= MAX_PATH_COMPONENTS {
            return Err(invalid_data(format!(
                "{} is deeper than {MAX_PATH_COMPONENTS} components and the runtime would refuse it",
                relative.display()
            )));
        }
        let Component::Normal(part) = component else {
            return Err(invalid_data(format!(
                "{} is not a plain relative path and cannot be named in an archive",
                relative.display()
            )));
        };
        let Some(part) = part.to_str() else {
            return Err(invalid_data(format!(
                "{} is not valid UTF-8 and cannot be named in an archive",
                relative.display()
            )));
        };
        if part.contains(['\\', '\0']) {
            return Err(invalid_data(format!(
                "{} has a backslash or NUL in a component and cannot be named in an archive",
                relative.display()
            )));
        }
        if !name.is_empty() {
            name.push('/');
        }
        name.push_str(part);
    }
    if name.is_empty() {
        return Err(invalid_data(
            "an archive entry needs a non-empty relative name",
        ));
    }
    Ok(name)
}

fn sorted_dir(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    entries.sort();
    Ok(entries)
}

fn invalid_data(message: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message.into())
}

/// Deterministic `.stamp` identity for `$OUT_DIR/frozen_atoms.bin`, keyed on the build
/// script hash and the SHA-256 digests of the packed OTP and optional Elixir archives.
pub(crate) fn frozen_atoms_stamp(
    script_hash: u64,
    otp_sha256: &[u8],
    elixir_sha256: &[u8],
) -> String {
    use std::fmt::Write as _;
    let mut out = format!("frozen-atoms-v1\nh{script_hash:016x}\notp=");
    for b in otp_sha256 {
        let _ = write!(out, "{b:02x}");
    }
    out.push_str("\nelixir=");
    for b in elixir_sha256 {
        let _ = write!(out, "{b:02x}");
    }
    out.push('\n');
    out
}

/// Deterministically scans every `.beam` `AtU8`/`Atom` chunk across `archives` in sorted
/// archive-entry order, deduplicating after `BOOTSTRAP_ATOMS` (`1..=48`) and serializing
/// a canonical `FrozenAtomBase` (`frozen_atoms.bin`).
pub(crate) fn build_frozen_atoms_from_archives(archives: &[&[u8]]) -> Result<Vec<u8>, String> {
    let mut atoms = BTreeSet::<String>::new();
    let mut raw_buf = Vec::new();
    let mut gz_buf = Vec::new();

    for (archive_idx, zip_bytes) in archives.iter().enumerate() {
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes))
            .map_err(|err| format!("cannot open archive #{archive_idx} for atom scan: {err}"))?;
        let mut beam_entries: Vec<(String, usize)> = Vec::new();
        for idx in 0..archive.len() {
            let file = archive.by_index_raw(idx).map_err(|err| {
                format!("cannot inspect archive #{archive_idx} entry {idx}: {err}")
            })?;
            let name = file.name();
            if Path::new(name).extension().and_then(OsStr::to_str) == Some("beam") {
                beam_entries.push((name.to_owned(), idx));
            }
        }
        beam_entries.sort_by(|a, b| a.0.cmp(&b.0));

        for (entry_name, idx) in beam_entries {
            raw_buf.clear();
            archive
                .by_index(idx)
                .map_err(|err| format!("cannot read BEAM entry {entry_name:?}: {err}"))?
                .read_to_end(&mut raw_buf)
                .map_err(|err| format!("cannot decompress ZIP entry {entry_name:?}: {err}"))?;
            let iff_bytes: &[u8] = if raw_buf.starts_with(b"\x1f\x8b") {
                gz_buf.clear();
                flate2::read::MultiGzDecoder::new(raw_buf.as_slice())
                    .read_to_end(&mut gz_buf)
                    .map_err(|err| format!("cannot gunzip BEAM entry {entry_name:?}: {err}"))?;
                gz_buf.as_slice()
            } else {
                raw_buf.as_slice()
            };
            dreamvm_core_word::scan_beam_iff_atoms(iff_bytes, &mut atoms)
                .map_err(|err| format!("failed to scan atom chunk in {entry_name:?}: {err}"))?;
        }
    }

    let frozen = dreamvm_core_word::FrozenAtomBase::from_atoms(atoms)
        .map_err(|err| format!("failed to build FrozenAtomBase: {err}"))?;
    Ok(frozen.to_bytes())
}

/// Picks the Elixir root to embed: the mise install named by the exact pin
/// (`<version>-otp-<major>`), else the first PATH root whose `VERSION` matches
/// the pin's version, else the first PATH root. Two builds of one Elixir
/// version for different OTP majors share a `VERSION`, so only the mise
/// directory name identifies the pinned OTP build.
pub(crate) fn choose_elixir_root(
    pin: Option<&str>,
    mise_install: Option<PathBuf>,
    path_roots: Vec<PathBuf>,
    version_of: impl Fn(&Path) -> String,
) -> Option<PathBuf> {
    if mise_install.is_some() {
        return mise_install;
    }
    let matching = path_roots
        .iter()
        .find(|root| pin.is_none_or(|pin| elixir_version_matches_pin(&version_of(root), pin)));
    matching.or(path_roots.first()).cloned()
}

/// Whether an Elixir install whose `VERSION` file reads `version` is the one a
/// mise `elixir` pin names.
pub(crate) fn elixir_version_matches_pin(version: &str, pin: &str) -> bool {
    version == normalize_elixir_pin(pin)
}

/// Strip a trailing `-otp-<digits>` from a mise Elixir pin so it compares to the
/// install's own `VERSION`. mise names Elixir versions `<x.y.z[-rc.N]>-otp-<N>`
/// (e.g. `1.20.2-otp-29`); the install carries only `1.20.2`. A pin without the
/// suffix passes through unchanged. The optional `-rc.N` is part of the version
/// proper and must survive normalization: a pre-release pin like
/// `1.20.0-rc.6-otp-29` normalizes to `1.20.0-rc.6`, not to `1.20.0`.
fn normalize_elixir_pin(pin: &str) -> String {
    if let Some(idx) = pin.rfind("-otp-") {
        let (head, tail) = pin.split_at(idx);
        let suffix = &tail["-otp-".len()..];
        if !head.is_empty() && !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) {
            return head.to_string();
        }
    }
    pin.to_string()
}

/// Read the top-level files of a license directory once, sorted by name. The
/// same capture keys the cache and feeds the packer, so the key always names
/// the bytes that were packed.
pub(crate) fn read_licenses(dir: &Path) -> std::io::Result<Vec<(String, Vec<u8>)>> {
    let mut licenses = Vec::new();
    for file in sorted_dir(dir)? {
        if file.is_file() {
            let name = archive_name(Path::new(file.file_name().unwrap_or_default()))?;
            licenses.push((name, std::fs::read(&file)?));
        }
    }
    Ok(licenses)
}

/// A cache-key hash of captured license names and bytes.
pub(crate) fn licenses_key(licenses: &[(String, Vec<u8>)]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    licenses.hash(&mut hasher);
    hasher.finish()
}

/// A stable hash of the named files' bytes (relative to `base`), folded into
/// archive stamps so any change to the packing logic forces a repack.
/// `DefaultHasher` is not portable across toolchains, but the stamp is
/// per-`OUT_DIR` build state and never travels. An unreadable input is an
/// error rather than an empty file.
pub(crate) fn source_hash(base: &Path, names: &[&str]) -> Result<u64, String> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for name in names {
        let path = base.join(name);
        std::fs::read(&path)
            .map_err(|error| format!("cannot read build input {}: {error}", path.display()))?
            .hash(&mut hasher);
    }
    Ok(hasher.finish())
}

/// The completion stamp for a published generation: the cache `key` followed by
/// the SHA-256 of every output file. A later stamp comparison therefore fails
/// when any output was replaced, edited, or copied from another build.
/// `None` when an output cannot be read.
pub(crate) fn generation_stamp(key: &str, outputs: &[&Path]) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let mut stamp = format!("{key}generation\n");
    for path in outputs {
        let digest = Sha256::digest(std::fs::read(path).ok()?);
        let name = path.file_name()?.to_string_lossy();
        let _ = write!(stamp, "{name} ");
        for byte in digest {
            let _ = write!(stamp, "{byte:02x}");
        }
        stamp.push('\n');
    }
    Some(stamp)
}

/// Parse the cached OTP policy and statistics sidecar. Each method row must
/// hold exactly three numbers and no further rows may follow.
pub(crate) fn parse_otp_meta(text: &str) -> Option<(OtpZipPolicy, ArchiveStats)> {
    let mut lines = text.lines();
    let policy = OtpZipPolicy::parse(Some(OsStr::new(lines.next()?))).ok()?;
    let parse_method = |line: &str| -> Option<MethodStats> {
        let mut parts = line.split('\t');
        let stats = MethodStats {
            entries: parts.next()?.parse().ok()?,
            compressed_bytes: parts.next()?.parse().ok()?,
            uncompressed_bytes: parts.next()?.parse().ok()?,
        };
        parts.next().is_none().then_some(stats)
    };
    let stored = parse_method(lines.next()?)?;
    let deflated = parse_method(lines.next()?)?;
    if lines.next().is_some() {
        return None;
    }
    Some((policy, ArchiveStats { stored, deflated }))
}

/// Write `bytes` to `path` only if the content differs, to avoid touching the
/// file's mtime (and thus a needless `include_bytes!` recompile) when nothing
/// changed. Changed content is staged beside the destination and renamed, so a
/// failed write never leaves a truncated file at `path`. Returns `true` when
/// the file was written.
pub(crate) fn write_if_changed(path: &Path, bytes: &[u8]) -> bool {
    if std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() == bytes.len() as u64)
        && std::fs::read(path).ok().as_deref() == Some(bytes)
    {
        return false;
    }
    let mut staged = path.as_os_str().to_owned();
    staged.push(".tmp");
    let staged = PathBuf::from(staged);
    std::fs::write(&staged, bytes).expect("write build output");
    std::fs::rename(&staged, path).expect("publish build output");
    true
}

/// Remove `path`, tolerating only its absence.
pub(crate) fn remove_if_present(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!(
            "dreamvm-embedded-bundles: cannot remove stale build output {}: {error}",
            path.display()
        ),
    }
}

/// Resolve a path against the current directory (the crate directory in a
/// build script) so it stays valid after a child changes directory.
pub(crate) fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Captured result of [`run_bounded`].
pub(crate) struct BoundedRun {
    /// The exit status, or `None` when the child outlived the limit and was killed.
    pub(crate) status: Option<std::process::ExitStatus>,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

/// Run `cmd` to completion within `limit` in total, child exit and output
/// draining included. A descendant that keeps the pipes open after the child
/// exits cannot extend the run: whatever was captured by the limit is returned.
/// A pipe read error is appended to its stream as text. When waiting on the
/// child fails the child is killed and reaped before the error is returned.
pub(crate) fn run_bounded(
    cmd: &mut std::process::Command,
    limit: std::time::Duration,
) -> std::io::Result<BoundedRun> {
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn drain<R: Read + Send + 'static>(
        mut pipe: R,
        is_stderr: bool,
        tx: mpsc::Sender<(bool, Vec<u8>)>,
    ) {
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send((is_stderr, buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = tx.send((is_stderr, format!("\n[read error: {error}]").into()));
                        break;
                    }
                }
            }
        });
    }

    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (tx, rx) = mpsc::channel();
    drain(
        child.stdout.take().expect("piped stdout"),
        false,
        tx.clone(),
    );
    drain(child.stderr.take().expect("piped stderr"), true, tx);

    let deadline = Instant::now() + limit;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut status = None;
    let mut pipes_open = true;
    let mut take = |(is_stderr, chunk): (bool, Vec<u8>)| {
        if is_stderr { &mut stderr } else { &mut stdout }.extend_from_slice(&chunk);
    };
    while Instant::now() < deadline && (status.is_none() || pipes_open) {
        if status.is_none() {
            match child.try_wait() {
                Ok(done) => status = done,
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
            }
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(chunk) => take(chunk),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => pipes_open = false,
        }
    }
    if status.is_none() {
        status = child.try_wait().unwrap_or(None);
    }
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    while let Ok(chunk) = rx.try_recv() {
        take(chunk);
    }
    Ok(BoundedRun {
        status,
        stdout,
        stderr,
    })
}
