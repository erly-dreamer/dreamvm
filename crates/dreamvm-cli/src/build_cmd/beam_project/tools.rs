//! Producer-tool resolution and the pinned-tool cache.
//!
//! Resolves the rebar3, Gleam, and Mix executables a producer runs. Pinned
//! tools come from a content-addressed cache seeded from hardcoded release
//! URLs and SHA-256 digests; the version pins are read from `mise.toml`.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::exec::render_command;
use super::{BuildError, hex_digest, sha256_hex};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedMixTool {
    pub(super) program: PathBuf,
    pub(super) prefix_args: Vec<std::ffi::OsString>,
}

impl ResolvedMixTool {
    pub(super) fn invocation(&self, args: &[&str]) -> String {
        let mut invocation_args = self.prefix_args.clone();
        invocation_args.extend(args.iter().map(std::ffi::OsString::from));
        render_command(&self.program, &invocation_args)
    }
}

pub(super) fn resolve_tool(
    manifest_dir: &Path,
    tool: &Path,
    host_path: &std::ffi::OsStr,
    label: &str,
) -> Result<PathBuf, BuildError> {
    if tool.is_absolute() {
        return Ok(tool.to_path_buf());
    }
    if tool.components().count() > 1 {
        return Ok(manifest_dir.join(tool));
    }
    resolve_bare_tool(tool, host_path).ok_or_else(|| {
        BuildError::BadProducer(format!(
            "cannot find configured {label} tool {:?} on the build-host PATH; install it or set `tool` to an executable path",
            tool.as_os_str()
        ))
    })
}

pub(super) const PRODUCER_TOOL_CACHE_ENV: &str = "DREAM_BUILD_TOOL_CACHE";
static CACHE_WRITE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy)]
pub(super) struct PinnedTool {
    name: &'static str,
    label: &'static str,
    pin_key: &'static str,
    version_args: &'static [&'static str],
    version_prefix: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RemotePayload {
    Executable,
    TarGz,
    Zip,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RemoteToolArtifact {
    pub(super) url: String,
    pub(super) sha256: &'static str,
    pub(super) payload: RemotePayload,
}

const MAX_REMOTE_TOOL_ARCHIVE_BYTES: usize = 128 * 1024 * 1024;
const MAX_REMOTE_TOOL_EXECUTABLE_BYTES: u64 = 64 * 1024 * 1024;

pub(super) const REBAR3_TOOL: PinnedTool = PinnedTool {
    name: "rebar3",
    label: "rebar3",
    pin_key: "rebar",
    version_args: &["version"],
    version_prefix: "rebar ",
};

pub(super) const GLEAM_TOOL: PinnedTool = PinnedTool {
    name: "gleam",
    label: "Gleam",
    pin_key: "gleam",
    version_args: &["--version"],
    version_prefix: "gleam ",
};

pub(super) fn resolve_external_tool(
    manifest_dir: &Path,
    configured: Option<&Path>,
    host_path: &std::ffi::OsStr,
    producer_path: &std::ffi::OsStr,
    tool: &PinnedTool,
) -> Result<PathBuf, BuildError> {
    if let Some(configured) = configured {
        return resolve_tool(manifest_dir, configured, host_path, tool.label);
    }

    let cache_root = configured_producer_tool_cache()?;
    let candidate = resolve_bare_tool(Path::new(tool.name), host_path);
    resolve_pinned_tool_from(tool, &cache_root, candidate.as_deref(), producer_path)
}

fn configured_producer_tool_cache() -> Result<PathBuf, BuildError> {
    select_producer_tool_cache(
        std::env::var_os(PRODUCER_TOOL_CACHE_ENV).as_deref(),
        std::env::var_os("XDG_CACHE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
    .map_err(BuildError::BadProducer)
}

pub(super) fn select_producer_tool_cache(
    configured: Option<&std::ffi::OsStr>,
    xdg_cache_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    if let Some(root) = configured {
        if root.is_empty() {
            return Err(format!("{PRODUCER_TOOL_CACHE_ENV} must not be empty"));
        }
        return std::path::absolute(root).map_err(|error| {
            format!(
                "cannot resolve {PRODUCER_TOOL_CACHE_ENV}={}: {error}",
                Path::new(root).display()
            )
        });
    }
    if let Some(root) = xdg_cache_home.filter(|root| !root.is_empty()) {
        let root = PathBuf::from(root);
        if !root.is_absolute() {
            return Err(format!(
                "XDG_CACHE_HOME must be absolute to store pinned producer tools, got {}; set {PRODUCER_TOOL_CACHE_ENV}=DIR",
                root.display()
            ));
        }
        return Ok(root.join("dreamvm/tools"));
    }
    if let Some(root) = home.filter(|root| !root.is_empty()) {
        let root = PathBuf::from(root);
        if !root.is_absolute() {
            return Err(format!(
                "HOME must be absolute to store pinned producer tools, got {}; set {PRODUCER_TOOL_CACHE_ENV}=DIR",
                root.display()
            ));
        }
        return Ok(root.join(".cache/dreamvm/tools"));
    }
    Err(format!(
        "cannot choose a persistent producer-tool cache because XDG_CACHE_HOME and HOME are unset; set {PRODUCER_TOOL_CACHE_ENV}=DIR"
    ))
}

pub(super) fn resolve_pinned_tool_from(
    tool: &PinnedTool,
    cache_root: &Path,
    candidate: Option<&Path>,
    producer_path: &std::ffi::OsStr,
) -> Result<PathBuf, BuildError> {
    resolve_pinned_tool(tool, cache_root, candidate, producer_path, true)
}

pub(super) fn resolve_pinned_tool(
    tool: &PinnedTool,
    cache_root: &Path,
    candidate: Option<&Path>,
    producer_path: &std::ffi::OsStr,
    allow_download: bool,
) -> Result<PathBuf, BuildError> {
    let version = pinned_tool_version(tool.pin_key).ok_or_else(|| {
        BuildError::BadProducer(format!(
            "the DREAM distribution has no {} pin for {}; rebuild it from a complete source bundle",
            tool.pin_key, tool.label
        ))
    })?;
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let reference = cache_root
        .join("tools")
        .join(tool.name)
        .join(&version)
        .join(format!("{platform}.sha256"));

    let cache_problem = match cached_tool(cache_root, tool, &reference) {
        Ok(Some(path)) => return Ok(path),
        Ok(None) => None,
        Err(error) => Some(error),
    };

    let Some(candidate) = candidate else {
        if allow_download {
            return acquire_remote_tool(
                cache_root,
                tool,
                &version,
                &reference,
                producer_path,
            )
            .map_err(|remote_error| {
                let cache_detail = cache_problem
                    .map(|problem| format!(" The cached entry is unusable: {problem}."))
                    .unwrap_or_default();
                BuildError::BadProducer(format!(
                    "cannot acquire the pinned {} {version}.{cache_detail} {remote_error}. Set this [[beam_projects]] entry's `tool` to use a local executable",
                    tool.label
                ))
            });
        }
        let cache_detail = cache_problem
            .map(|problem| format!(" The cached entry is unusable: {problem}."))
            .unwrap_or_default();
        return Err(BuildError::BadProducer(format!(
            "the pinned {} {version} is not available in {} and `{}` was not found on the build-host PATH.{cache_detail} Run `mise install` and rebuild once to seed the cache, set {PRODUCER_TOOL_CACHE_ENV}=DIR to use another cache, or set this [[beam_projects]] entry's `tool` explicitly",
            tool.label,
            cache_root.display(),
            tool.name,
        )));
    };

    match verify_tool_version(tool, &version, candidate, producer_path) {
        Ok(()) => import_tool(cache_root, tool, &version, candidate, &reference),
        Err(candidate_error) if allow_download => acquire_remote_tool(
            cache_root,
            tool,
            &version,
            &reference,
            producer_path,
        )
        .map_err(|remote_error| {
            BuildError::BadProducer(format!(
                "cannot acquire the pinned {} {version}: the build-host executable is unusable ({candidate_error}); {remote_error}. Set this [[beam_projects]] entry's `tool` to use a local executable",
                tool.label
            ))
        }),
        Err(error) => Err(error),
    }
}

pub(super) fn remote_tool_artifact(
    tool: &PinnedTool,
    version: &str,
) -> Result<RemoteToolArtifact, String> {
    // Keep these versions and published release-asset digests paired with the
    // repository pins. An unknown pin or platform fails closed.
    if tool.name == "rebar3" && version == "3.25.1" && std::env::consts::OS != "windows" {
        return Ok(RemoteToolArtifact {
            url: format!("https://github.com/erlang/rebar3/releases/download/{version}/rebar3"),
            sha256: "924576737f0d3098e1fa4691e6f542bf61036d234c61ebdc18aafef8e2bccf67",
            payload: RemotePayload::Executable,
        });
    }

    let (target, sha256, payload) = match (
        tool.name,
        version,
        std::env::consts::OS,
        std::env::consts::ARCH,
    ) {
        ("gleam", "1.16.0", "linux", "x86_64") => (
            "x86_64-unknown-linux-musl",
            "1ca1183719a32c2cfb15a845ff6192bd2cb4eaf4d8913bfad9662349f8d9a7ff",
            RemotePayload::TarGz,
        ),
        ("gleam", "1.16.0", "linux", "aarch64") => (
            "aarch64-unknown-linux-musl",
            "e7af3677a04a1b88f19896b7b351f407784c62e97078fe680f90a91a5da162d8",
            RemotePayload::TarGz,
        ),
        ("gleam", "1.16.0", "macos", "x86_64") => (
            "x86_64-apple-darwin",
            "25a76ae6299f8e45c10da6fc7b3592062c3fe9bd45a29078e197a975c590b327",
            RemotePayload::TarGz,
        ),
        ("gleam", "1.16.0", "macos", "aarch64") => (
            "aarch64-apple-darwin",
            "a1a2bb4611d379ad8d95c6ef5d0ba8e8e8a8ee1ec9e9619f9198898096eb0d41",
            RemotePayload::TarGz,
        ),
        ("gleam", "1.16.0", "windows", "x86_64") => (
            "x86_64-pc-windows-msvc",
            "72ea481f45d819536b068e31b601c96747aeaf44add97c9855d5c9bca2367175",
            RemotePayload::Zip,
        ),
        ("gleam", "1.16.0", "windows", "aarch64") => (
            "aarch64-pc-windows-msvc",
            "249730535ff673a8ff70d96ee4eafe2303f699d305ca3ec84a654b033bb1e74b",
            RemotePayload::Zip,
        ),
        _ => {
            return Err(format!(
                "DREAM has no checked official download for {} {version} on {}-{}",
                tool.label,
                std::env::consts::OS,
                std::env::consts::ARCH
            ));
        }
    };
    let extension = if payload == RemotePayload::Zip {
        "zip"
    } else {
        "tar.gz"
    };
    Ok(RemoteToolArtifact {
        url: format!(
            "https://github.com/gleam-lang/gleam/releases/download/v{version}/gleam-v{version}-{target}.{extension}"
        ),
        sha256,
        payload,
    })
}

fn acquire_remote_tool(
    cache_root: &Path,
    tool: &PinnedTool,
    version: &str,
    reference: &Path,
    producer_path: &std::ffi::OsStr,
) -> Result<PathBuf, String> {
    let artifact = remote_tool_artifact(tool, version)?;
    eprintln!(
        "dreamvm build: downloading pinned {} {version} from {}",
        tool.label, artifact.url
    );
    let archive = download_remote_tool(&artifact.url)?;
    let actual = sha256_hex(&archive);
    if actual != artifact.sha256 {
        return Err(format!(
            "downloaded {} has SHA-256 {actual}, expected {}",
            artifact.url, artifact.sha256
        ));
    }
    let executable = extract_remote_tool(tool, artifact.payload, &archive)?;
    let temporary = tempfile::Builder::new()
        .prefix("dreamvm-tool-")
        .tempdir()
        .map_err(|error| format!("cannot create a temporary tool directory: {error}"))?;
    let mut file_name = std::ffi::OsString::from(tool.name);
    file_name.push(std::env::consts::EXE_SUFFIX);
    let candidate = temporary.path().join(file_name);
    std::fs::write(&candidate, executable)
        .map_err(|error| format!("cannot stage {}: {error}", candidate.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("cannot make {} executable: {error}", candidate.display()))?;
    }
    verify_tool_version(tool, version, &candidate, producer_path)
        .map_err(|error| error.to_string())?;
    import_tool(cache_root, tool, version, &candidate, reference).map_err(|error| error.to_string())
}

pub(super) fn download_remote_tool(url: &str) -> Result<Vec<u8>, String> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5 * 60)))
        .user_agent("dreamvm-build")
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut response = agent
        .get(url)
        .call()
        .map_err(|error| format!("cannot download {url}: {error}"))?;
    response
        .body_mut()
        .with_config()
        .limit(MAX_REMOTE_TOOL_ARCHIVE_BYTES as u64 + 1)
        .read_to_vec()
        .map_err(|error| format!("cannot read {url}: {error}"))
        .and_then(|bytes| {
            if bytes.len() > MAX_REMOTE_TOOL_ARCHIVE_BYTES {
                Err(format!(
                    "{url} exceeds the {} byte tool archive limit",
                    MAX_REMOTE_TOOL_ARCHIVE_BYTES
                ))
            } else {
                Ok(bytes)
            }
        })
}

pub(super) fn extract_remote_tool(
    tool: &PinnedTool,
    payload: RemotePayload,
    bytes: &[u8],
) -> Result<Vec<u8>, String> {
    match payload {
        RemotePayload::Executable => read_remote_executable(bytes),
        RemotePayload::TarGz => extract_tar_gz_executable(tool, bytes),
        RemotePayload::Zip => extract_zip_executable(tool, bytes),
    }
}

fn read_remote_executable(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.len() as u64 > MAX_REMOTE_TOOL_EXECUTABLE_BYTES {
        return Err(format!(
            "downloaded executable exceeds the {MAX_REMOTE_TOOL_EXECUTABLE_BYTES} byte limit"
        ));
    }
    Ok(bytes.to_vec())
}

fn extract_tar_gz_executable(tool: &PinnedTool, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(bytes));
    let mut archive = tar::Archive::new(decoder);
    let mut executable = None;
    for entry in archive
        .entries()
        .map_err(|error| format!("cannot read downloaded {} archive: {error}", tool.label))?
    {
        let mut entry = entry
            .map_err(|error| format!("cannot read downloaded {} entry: {error}", tool.label))?;
        let path = entry
            .path()
            .map_err(|error| format!("cannot read downloaded {} path: {error}", tool.label))?;
        if path != Path::new(tool.name) {
            continue;
        }
        if !entry.header().entry_type().is_file() {
            return Err(format!("downloaded {} entry is not a file", tool.label));
        }
        if executable.is_some() {
            return Err(format!(
                "downloaded {} archive contains more than one {} entry",
                tool.label, tool.name
            ));
        }
        executable = Some(read_limited_executable(&mut entry, tool.label)?);
    }
    executable.ok_or_else(|| {
        format!(
            "downloaded {} archive does not contain {}",
            tool.label, tool.name
        )
    })
}

fn extract_zip_executable(tool: &PinnedTool, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|error| format!("cannot read downloaded {} archive: {error}", tool.label))?;
    let mut file_name = String::from(tool.name);
    file_name.push_str(std::env::consts::EXE_SUFFIX);
    let mut file = archive.by_name(&file_name).map_err(|error| {
        format!(
            "downloaded {} archive does not contain {file_name}: {error}",
            tool.label
        )
    })?;
    if !file.is_file() {
        return Err(format!(
            "downloaded {} entry {file_name} is not a file",
            tool.label
        ));
    }
    read_limited_executable(&mut file, tool.label)
}

fn read_limited_executable(reader: &mut impl Read, label: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_REMOTE_TOOL_EXECUTABLE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read downloaded {label} executable: {error}"))?;
    if bytes.len() as u64 > MAX_REMOTE_TOOL_EXECUTABLE_BYTES {
        return Err(format!(
            "downloaded {label} executable exceeds the {MAX_REMOTE_TOOL_EXECUTABLE_BYTES} byte limit"
        ));
    }
    Ok(bytes)
}

fn cached_tool(
    cache_root: &Path,
    tool: &PinnedTool,
    reference: &Path,
) -> Result<Option<PathBuf>, String> {
    let reference_type = match std::fs::symlink_metadata(reference) {
        Ok(metadata) => metadata.file_type(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot inspect {}: {error}", reference.display())),
    };
    if !reference_type.is_file() || reference_type.is_symlink() {
        return Err(format!(
            "{} is not a regular provenance reference",
            reference.display()
        ));
    }
    let digest = std::fs::read_to_string(reference)
        .map_err(|error| format!("cannot read {}: {error}", reference.display()))?
        .trim()
        .to_string();
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!(
            "{} does not contain a SHA-256 digest",
            reference.display()
        ));
    }
    let object = tool_object_path(cache_root, tool.name, &digest);
    let object_type = std::fs::symlink_metadata(&object)
        .map_err(|error| format!("cannot inspect {}: {error}", object.display()))?
        .file_type();
    if !object_type.is_file() || object_type.is_symlink() {
        return Err(format!(
            "{} is not a regular cached object",
            object.display()
        ));
    }
    let actual = sha256_file(&object)
        .map_err(|error| format!("cannot read {}: {error}", object.display()))?;
    if actual != digest {
        return Err(format!(
            "{} has SHA-256 {actual}, expected {digest}",
            object.display()
        ));
    }
    if !executable_file(&object) {
        return Err(format!("{} is not executable", object.display()));
    }
    Ok(Some(object))
}

fn verify_tool_version(
    tool: &PinnedTool,
    version: &str,
    candidate: &Path,
    producer_path: &std::ffi::OsStr,
) -> Result<(), BuildError> {
    let output = std::process::Command::new(candidate)
        .args(tool.version_args)
        .env("PATH", producer_path)
        .output()
        .map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot inspect {} candidate {}: {error}; set `tool` explicitly to bypass pinned acquisition",
                tool.label,
                candidate.display()
            ))
        })?;
    let rendered = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = format!("{}{version}", tool.version_prefix);
    let reports_expected_version = rendered.lines().any(|line| {
        line == expected
            || line
                .strip_prefix(&expected)
                .and_then(|tail| tail.chars().next())
                .is_some_and(char::is_whitespace)
    });
    if !output.status.success() || !reports_expected_version {
        return Err(BuildError::BadProducer(format!(
            "{} candidate {} does not report the pinned version {version}; got {:?}. Run `mise install`, fix PATH, or set this [[beam_projects]] entry's `tool` explicitly",
            tool.label,
            candidate.display(),
            rendered.trim()
        )));
    }
    Ok(())
}

fn import_tool(
    cache_root: &Path,
    tool: &PinnedTool,
    version: &str,
    candidate: &Path,
    reference: &Path,
) -> Result<PathBuf, BuildError> {
    let bytes = std::fs::read(candidate).map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot read {} candidate {}: {error}",
            tool.label,
            candidate.display()
        ))
    })?;
    let digest = sha256_hex(&bytes);
    let object = tool_object_path(cache_root, tool.name, &digest);
    write_cached_executable(&object, &bytes, candidate).map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot cache pinned {} {version} at {}: {error}",
            tool.label,
            object.display()
        ))
    })?;
    write_atomic(reference, format!("{digest}\n").as_bytes()).map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot record pinned {} {version} provenance at {}: {error}",
            tool.label,
            reference.display()
        ))
    })?;
    Ok(object)
}

fn tool_object_path(cache_root: &Path, name: &str, digest: &str) -> PathBuf {
    let mut executable = std::ffi::OsString::from(name);
    executable.push(std::env::consts::EXE_SUFFIX);
    cache_root
        .join("objects/sha256")
        .join(digest)
        .join(executable)
}

/// Digest a file without holding its contents in memory.
///
/// The cached-tool verification path runs on every build that hits the cache
/// and only needs the digest, so it streams through a fixed buffer rather than
/// materialising the whole executable (`gleam` is tens of megabytes).
fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut reader = std::io::BufReader::new(std::fs::File::open(path)?);
    std::io::copy(&mut reader, &mut hasher)?;
    Ok(hex_digest(hasher.finalize()))
}

fn write_cached_executable(path: &Path, bytes: &[u8], source: &Path) -> std::io::Result<()> {
    write_atomic(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let source_mode = std::fs::metadata(source)?.permissions().mode();
        let mut permissions = std::fs::metadata(path)?.permissions();
        permissions.set_mode(source_mode | 0o500);
        std::fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().expect("cache entry has a parent");
    std::fs::create_dir_all(parent)?;
    let sequence = CACHE_WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(".dreamvm-write-{}-{sequence}", std::process::id()));
    std::fs::write(&temporary, bytes)?;
    match std::fs::rename(&temporary, path) {
        Ok(()) => Ok(()),
        Err(_error) if path.is_file() => {
            if std::fs::read(path)? == bytes {
                let _ = std::fs::remove_file(&temporary);
                Ok(())
            } else {
                std::fs::remove_file(path)?;
                std::fs::rename(&temporary, path)
            }
        }
        Err(error) => {
            let _ = std::fs::remove_file(&temporary);
            Err(error)
        }
    }
}

/// The `mise.toml` pin for a producer tool, captured by `dreamvm-embedded-bundles`.
pub(super) fn pinned_tool_version(key: &str) -> Option<String> {
    let pin = match key {
        "rebar" => dreamvm_embedded_bundles::MISE_PIN_REBAR,
        "gleam" => dreamvm_embedded_bundles::MISE_PIN_GLEAM,
        _ => return None,
    };
    (!pin.is_empty()).then(|| pin.to_owned())
}

pub(super) fn resolve_mix_tool(
    manifest_dir: &Path,
    configured: Option<&Path>,
    host_path: &std::ffi::OsStr,
) -> Result<ResolvedMixTool, BuildError> {
    match configured {
        Some(tool) => Ok(ResolvedMixTool {
            program: resolve_tool(manifest_dir, tool, host_path, "Mix")?,
            prefix_args: Vec::new(),
        }),
        None => Ok(ResolvedMixTool {
            program: std::env::current_exe().map_err(|error| {
                BuildError::BadProducer(format!(
                    "cannot locate the current DREAM executable for the default Mix tool: {error}; set `tool` explicitly"
                ))
            })?,
            prefix_args: vec![std::ffi::OsString::from("mix")],
        }),
    }
}

fn resolve_bare_tool(tool: &Path, host_path: &std::ffi::OsStr) -> Option<PathBuf> {
    for directory in std::env::split_paths(host_path) {
        for name in executable_names(tool) {
            let candidate = directory.join(name);
            if executable_file(&candidate) {
                return std::path::absolute(candidate).ok();
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn executable_names(tool: &Path) -> Vec<std::ffi::OsString> {
    vec![tool.as_os_str().to_owned()]
}

#[cfg(windows)]
fn executable_names(tool: &Path) -> Vec<std::ffi::OsString> {
    if tool.extension().is_some() {
        return vec![tool.as_os_str().to_owned()];
    }
    let extensions = std::env::var_os("PATHEXT")
        .unwrap_or_else(|| std::ffi::OsString::from(".COM;.EXE;.BAT;.CMD"));
    extensions
        .to_string_lossy()
        .split(';')
        .filter(|extension| !extension.is_empty())
        .map(|extension| {
            let mut name = tool.as_os_str().to_owned();
            name.push(extension);
            name
        })
        .collect()
}

#[cfg(unix)]
fn executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable_file(path: &Path) -> bool {
    path.is_file()
}
