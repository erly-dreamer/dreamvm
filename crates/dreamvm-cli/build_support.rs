//! Testable support for the `dreamvm-cli` build script's runtime archives.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

pub(crate) fn pack_source_workspaces(
    dream_root: &Path,
    erly_root: &Path,
) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        add_source_workspace(&mut zip, dream_root, "dreamvm", opts)?;
        add_source_workspace(&mut zip, erly_root, "erly", opts)?;
        zip.finish()?;
    }
    Ok(buf)
}

fn add_source_workspace<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    root: &Path,
    archive_root: &str,
    opts: zip::write::FileOptions,
) -> std::io::Result<()> {
    println!("cargo:rerun-if-changed={}", root.display());
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "LICENSE",
        "NOTICE",
        "rust-toolchain.toml",
    ] {
        let path = root.join(name);
        if path.is_file() {
            add_source_file(zip, root, archive_root, &path, opts)?;
        }
    }
    for name in ["mise.toml", "licenses", "crates"] {
        let path = root.join(name);
        if path.is_dir() {
            add_source_tree(zip, root, archive_root, &path, opts)?;
        } else if path.is_file() {
            add_source_file(zip, root, archive_root, &path, opts)?;
        }
    }
    Ok(())
}

fn add_source_tree<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    root: &Path,
    archive_root: &str,
    dir: &Path,
    opts: zip::write::FileOptions,
) -> std::io::Result<()> {
    println!("cargo:rerun-if-changed={}", dir.display());
    for entry in sorted_dir(dir)? {
        if entry.is_dir() {
            if is_crate_development_dir(root, &entry) {
                continue;
            }
            add_source_tree(zip, root, archive_root, &entry, opts)?;
        } else if entry.is_file()
            && !matches!(
                entry.file_name().and_then(|name| name.to_str()),
                Some("erl_crash.dump" | "erl_crash.dump.cbor")
            )
        {
            add_source_file(zip, root, archive_root, &entry, opts)?;
        }
    }
    Ok(())
}

/// The embedded bundle is a compilation source distribution, not a developer
/// checkout. Test suites, benches, examples, and fuzz corpora are intentionally
/// left out; normal crate sources, fixtures, licenses, and build-script inputs
/// remain.
fn is_crate_development_dir(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let parts: Vec<_> = relative.components().collect();
    if parts.len() != 3 || parts[0].as_os_str() != "crates" {
        return false;
    }
    matches!(
        parts[2].as_os_str().to_str(),
        Some("tests" | "benches" | "examples" | "fuzz")
    )
}

fn add_source_file<W: std::io::Write + std::io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    root: &Path,
    archive_root: &str,
    file: &Path,
    opts: zip::write::FileOptions,
) -> std::io::Result<()> {
    println!("cargo:rerun-if-changed={}", file.display());
    let rel = file
        .strip_prefix(root)
        .expect("source file is under workspace root")
        .to_string_lossy()
        .replace('\\', "/");
    zip.start_file(format!("{archive_root}/{rel}"), opts)?;
    zip.write_all(&std::fs::read(file)?)?;
    Ok(())
}

/// The source-tree packing policy for the embedded OTP ZIP.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OtpZipPolicy {
    /// Compress every archive entry. This remains the explicit compact opt-out.
    Deflated,
    /// Store only the BEAM files eagerly loaded by `no_dot_erlang.script`.
    ///
    /// This is the measured production default; every other entry remains
    /// Deflated.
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
                "unknown DREAM_EMBED_OTP_ZIP_POLICY {value:?}; expected \"deflated\" or \"boot-beams-stored\""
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

/// Include the policy in the incremental archive identity.
pub(crate) fn archive_stamp(
    script_hash: u64,
    root: &Path,
    version: &str,
    licenses_mtime: u128,
    policy: OtpZipPolicy,
) -> String {
    format!(
        "h{script_hash:016x}\n{}\n{version}\n{licenses_mtime}\n{}\n",
        root.display(),
        policy.as_str()
    )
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
/// crash rather than a degradation. Only `common_test` ships one -- of the
/// pinned install's per-application directories outside `ebin`, `include` and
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
    repo_licenses: &Path,
    archive_license_subdir: &str,
    policy: OtpZipPolicy,
) -> std::io::Result<Vec<u8>> {
    let stored_entries = match policy {
        OtpZipPolicy::Deflated => BTreeSet::new(),
        OtpZipPolicy::BootBeamsStored => boot_resident_beams(root)?,
    };

    let mut buf = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));

        // Per app, pack ebin/* (flat) + include/**, priv/** and proper_ext/**
        // (recursed).
        let lib = root.join("lib");
        if lib.is_dir() {
            for app in sorted_dir(&lib)? {
                let ebin = app.join("ebin");
                if ebin.is_dir() {
                    for file in sorted_dir(&ebin)? {
                        if file.is_file() {
                            add_file(&mut zip, root, &file, &stored_entries)?;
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
                        add_file(&mut zip, root, &file, &BTreeSet::new())?;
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
                    add_file(&mut zip, root, &file, &BTreeSet::new())?;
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
                let name = program
                    .strip_prefix(root)
                    .expect("program is under root")
                    .to_string_lossy()
                    .replace('\\', "/");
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

        if repo_licenses.is_dir() {
            for file in sorted_dir(repo_licenses)? {
                if file.is_file() {
                    let name = file.file_name().unwrap_or_default().to_string_lossy();
                    let options = zip::write::FileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated);
                    zip.start_file(format!("licenses/{archive_license_subdir}/{name}"), options)?;
                    zip.write_all(&std::fs::read(&file)?)?;
                }
            }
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
    let expected = boot_beam_names_from_entries(&names, &modules, &ebin_dirs)?;
    if stored != expected {
        let missing: Vec<_> = expected.difference(&stored).cloned().collect();
        let extra: Vec<_> = stored.difference(&expected).cloned().collect();
        return Err(format!(
            "Stored entries do not match the no-dot boot BEAM set (must be Stored: {missing:?}; unexpected Stored: {extra:?})"
        ));
    }
    Ok(OtpZipPolicy::BootBeamsStored)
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

/// One exact BEAM entry selected from the finalized embedded OTP archive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BootImageModuleSource {
    pub(crate) entry: String,
    pub(crate) bytes: Vec<u8>,
}

/// The authoritative no-dot boot selection and full OTP release identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OtpBootImageSource {
    pub(crate) otp_release: String,
    pub(crate) modules: Vec<BootImageModuleSource>,
}

/// Select the exact no-dot `primLoad` set from finalized compressed ZIP bytes.
///
/// The no-dot script and `OTP_VERSION` inside the archive are authoritative.
/// Every selected module must have exactly one BEAM entry under the script's
/// `$ROOT/.../ebin` paths. Returned modules are ordered by canonical archive
/// entry, independent of `primLoad` action order.
pub(crate) fn select_otp_boot_image_source(bytes: &[u8]) -> Result<OtpBootImageSource, String> {
    inspect_archive(bytes)?;
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|error| format!("not a readable ZIP: {error}"))?;
    let mut names = Vec::with_capacity(archive.len());
    let mut script_positions = Vec::new();
    for index in 0..archive.len() {
        let file = archive
            .by_index_raw(index)
            .map_err(|error| format!("cannot inspect ZIP entry {index}: {error}"))?;
        let name = file.name().to_string();
        if is_embedded_no_dot_script(&name) {
            script_positions.push((index, name.clone()));
        }
        names.push(name);
    }
    if script_positions.len() != 1 {
        return Err(format!(
            "boot image requires exactly one releases/*/no_dot_erlang.script; found {}",
            script_positions.len()
        ));
    }

    let (script_index, script_name) = &script_positions[0];
    let release_dir = script_name
        .split('/')
        .nth(1)
        .expect("matched no-dot script has a release directory");
    let mut script = String::new();
    archive
        .by_index(*script_index)
        .map_err(|error| format!("cannot read embedded no-dot script: {error}"))?
        .read_to_string(&mut script)
        .map_err(|error| format!("embedded no-dot script is not UTF-8 text: {error}"))?;
    let prim_load_modules = parse_prim_load_modules(&script).map_err(|error| error.to_string())?;
    let ebin_dirs = parse_boot_paths(&script).map_err(|error| error.to_string())?;
    let entries = boot_beam_names_from_entries(&names, &prim_load_modules, &ebin_dirs)?;

    let version_entry = format!("releases/{release_dir}/OTP_VERSION");
    let mut otp_release = String::new();
    archive
        .by_name(&version_entry)
        .map_err(|error| format!("boot image requires {version_entry:?}: {error}"))?
        .read_to_string(&mut otp_release)
        .map_err(|error| format!("{version_entry:?} is not UTF-8 text: {error}"))?;
    let otp_release = otp_release.trim().to_owned();
    if otp_release.is_empty() {
        return Err(format!("{version_entry:?} contains an empty OTP release"));
    }
    if otp_release.split('.').next() != Some(release_dir) {
        return Err(format!(
            "{version_entry:?} release {otp_release:?} disagrees with release directory {release_dir:?}"
        ));
    }

    let mut selected = Vec::with_capacity(entries.len());
    for entry in entries {
        let mut module = Vec::new();
        archive
            .by_name(&entry)
            .map_err(|error| format!("cannot read selected boot module {entry:?}: {error}"))?
            .read_to_end(&mut module)
            .map_err(|error| {
                format!("cannot decompress selected boot module {entry:?}: {error}")
            })?;
        selected.push(BootImageModuleSource {
            entry,
            bytes: module,
        });
    }
    Ok(OtpBootImageSource {
        otp_release,
        modules: selected,
    })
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
    let relative = file
        .strip_prefix(root)
        .expect("file is under root")
        .to_path_buf();
    let name = relative.to_string_lossy().replace('\\', "/");
    let method = if stored_entries.contains(&relative) {
        zip::CompressionMethod::Stored
    } else {
        zip::CompressionMethod::Deflated
    };
    let options = zip::write::FileOptions::default().compression_method(method);
    zip.start_file(name, options)?;
    zip.write_all(&std::fs::read(file)?)?;
    Ok(())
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
