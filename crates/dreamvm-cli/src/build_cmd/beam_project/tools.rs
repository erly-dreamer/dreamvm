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

pub(super) const PRODUCER_TOOL_CACHE_ENV: &str = "DREAMVM_BUILD_TOOL_CACHE";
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
                    "cannot acquire the pinned {} {version}.{cache_detail} {remote_error}. Set this [[project.beam_projects]] entry's `tool` to use a local executable",
                    tool.label
                ))
            });
        }
        let cache_detail = cache_problem
            .map(|problem| format!(" The cached entry is unusable: {problem}."))
            .unwrap_or_default();
        return Err(BuildError::BadProducer(format!(
            "the pinned {} {version} is not available in {} and `{}` was not found on the build-host PATH.{cache_detail} Install the pinned version (e.g. via asdf, mise, kerl, or your system package manager) and rebuild once to seed the cache, set {PRODUCER_TOOL_CACHE_ENV}=DIR to use another cache, or set this [[project.beam_projects]] entry's `tool` explicitly",
            tool.label,
            cache_root.display(),
            tool.name,
        )));
    };

    let snapshot = match ToolSnapshot::read(tool, candidate, cache_root) {
        Ok(snapshot) => snapshot,
        Err(error) if allow_download => {
            return acquire_remote_tool(cache_root, tool, &version, &reference, producer_path)
                .map_err(|remote_error| {
                    BuildError::BadProducer(format!(
                        "cannot acquire the pinned {} {version}: the build-host executable is unusable ({error}); {remote_error}. Set this [[project.beam_projects]] entry's `tool` to use a local executable",
                        tool.label
                    ))
                });
        }
        Err(error) => return Err(error),
    };
    match verify_tool_version(tool, &version, &snapshot, producer_path) {
        Ok(()) => import_tool(cache_root, tool, &version, &snapshot, &reference),
        Err(candidate_error) if allow_download => acquire_remote_tool(
            cache_root,
            tool,
            &version,
            &reference,
            producer_path,
        )
        .map_err(|remote_error| {
            BuildError::BadProducer(format!(
                "cannot acquire the pinned {} {version}: the build-host executable is unusable ({candidate_error}); {remote_error}. Set this [[project.beam_projects]] entry's `tool` to use a local executable",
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
        ("gleam", "1.19.2", "linux", "x86_64") => (
            "x86_64-unknown-linux-musl",
            "2ba2afb66ca9f6dcc01a4a6e9169b6942963bad6483bec9571ddc078cfe6f41f",
            RemotePayload::TarGz,
        ),
        ("gleam", "1.19.2", "linux", "aarch64") => (
            "aarch64-unknown-linux-musl",
            "d1d1a9d53f6b317c0563a4806873c8ccace54291ead023373728af379402d4f1",
            RemotePayload::TarGz,
        ),
        ("gleam", "1.19.2", "macos", "x86_64") => (
            "x86_64-apple-darwin",
            "c578192530507b868c4a6c8cb7ad5d2ab0830890257f41036f17c82853f19d05",
            RemotePayload::TarGz,
        ),
        ("gleam", "1.19.2", "macos", "aarch64") => (
            "aarch64-apple-darwin",
            "fa7c6113e162ab1d979f72e7dde3e907b87e4b30c518af178768e577d180324d",
            RemotePayload::TarGz,
        ),
        ("gleam", "1.19.2", "windows", "x86_64") => (
            "x86_64-pc-windows-msvc",
            "21744a7fb040f64142c1b45b7a0149bf2c46b4aa46b435abd35848f9821ce729",
            RemotePayload::Zip,
        ),
        ("gleam", "1.19.2", "windows", "aarch64") => (
            "aarch64-pc-windows-msvc",
            "f9bb658ab191bb0f85e21045dcef36c2900ce83be50aef84dcf2a88c88cd5e32",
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
    let snapshot = ToolSnapshot::stage(
        tool,
        executable,
        remote_tool_mode(),
        PathBuf::from(&artifact.url),
        std::env::consts::EXE_SUFFIX.to_owned(),
        cache_root,
    )
    .map_err(|error| error.to_string())?;
    verify_tool_version(tool, version, &snapshot, producer_path)
        .map_err(|error| error.to_string())?;
    import_tool(cache_root, tool, version, &snapshot, reference).map_err(|error| error.to_string())
}

/// The permission bits a downloaded executable is cached with.
#[cfg(unix)]
fn remote_tool_mode() -> Option<u32> {
    Some(0o700)
}

#[cfg(not(unix))]
fn remote_tool_mode() -> Option<u32> {
    None
}

/// The file-name suffix a tool keeps when copied: its own extension (so a `.cmd` or `.bat`
/// wrapper is not run as another file type), else the platform's executable suffix.
fn executable_suffix(source: &Path) -> String {
    source
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .filter(|extension| {
            !extension.is_empty() && extension.chars().all(|ch| ch.is_ascii_alphanumeric())
        })
        .map_or_else(
            || std::env::consts::EXE_SUFFIX.to_owned(),
            |extension| format!(".{extension}"),
        )
}

/// One private copy of a tool's bytes. The version check runs the staged copy
/// and publication stores these same bytes, so what was verified is exactly
/// what is cached even if the source path changes in between. The copy is staged inside the
/// cache, beside where the tool is finally kept: the system temporary directory may be mounted
/// without permission to execute, and a tool that cannot run there could still run from the
/// cache.
struct ToolSnapshot {
    bytes: Vec<u8>,
    /// The file-name suffix the staged and cached copies carry, see [`executable_suffix`].
    suffix: String,
    /// The source's permission bits (Unix); the cached object keeps them.
    mode: Option<u32>,
    /// Where the bytes came from, for diagnostics.
    origin: PathBuf,
    staged: PathBuf,
    _directory: tempfile::TempDir,
}

impl ToolSnapshot {
    fn read(tool: &PinnedTool, source: &Path, cache_root: &Path) -> Result<Self, BuildError> {
        let unreadable = |error: &dyn std::fmt::Display| {
            BuildError::BadProducer(format!(
                "cannot read {} candidate {}: {error}",
                tool.label,
                source.display()
            ))
        };
        let file = std::fs::File::open(source).map_err(|error| unreadable(&error))?;
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt as _;
            let metadata = file.metadata().map_err(|error| unreadable(&error))?;
            Some(metadata.permissions().mode())
        };
        #[cfg(not(unix))]
        let mode = None;
        let mut bytes = Vec::new();
        file.take(MAX_REMOTE_TOOL_EXECUTABLE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| unreadable(&error))?;
        if bytes.len() as u64 > MAX_REMOTE_TOOL_EXECUTABLE_BYTES {
            return Err(unreadable(&format_args!(
                "it exceeds the {MAX_REMOTE_TOOL_EXECUTABLE_BYTES} byte limit"
            )));
        }
        Self::stage(
            tool,
            bytes,
            mode,
            source.to_path_buf(),
            executable_suffix(source),
            cache_root,
        )
    }

    fn stage(
        tool: &PinnedTool,
        bytes: Vec<u8>,
        mode: Option<u32>,
        origin: PathBuf,
        suffix: String,
        cache_root: &Path,
    ) -> Result<Self, BuildError> {
        let staging = cache_root.join("staging");
        let directory = std::fs::create_dir_all(&staging)
            .and_then(|()| {
                tempfile::Builder::new()
                    .prefix("dreamvm-tool-")
                    .tempdir_in(&staging)
            })
            .map_err(|error| {
                BuildError::BadProducer(format!(
                    "cannot create a staging directory in {}: {error}",
                    staging.display()
                ))
            })?;
        let staged = directory.path().join(format!("{}{suffix}", tool.name));
        let stage_error = |action: &str, error: std::io::Error| {
            BuildError::BadProducer(format!("cannot {action} {}: {error}", staged.display()))
        };
        std::fs::write(&staged, &bytes).map_err(|error| stage_error("stage", error))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o700))
                .map_err(|error| stage_error("make executable", error))?;
        }
        Ok(Self {
            bytes,
            suffix,
            mode,
            origin,
            staged,
            _directory: directory,
        })
    }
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
    let recorded = std::fs::read_to_string(reference)
        .map_err(|error| format!("cannot read {}: {error}", reference.display()))?;
    // The digest, then the file-name suffix when it is not the platform's executable suffix.
    let (digest, suffix) = recorded
        .trim()
        .split_at_checked(64)
        .unwrap_or((recorded.trim(), ""));
    let suffix_is_valid = suffix.is_empty()
        || suffix
            .strip_prefix('.')
            .is_some_and(|extension| extension.chars().all(|ch| ch.is_ascii_alphanumeric()));
    if digest.len() != 64
        || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        || !suffix_is_valid
    {
        return Err(format!(
            "{} does not contain a SHA-256 digest",
            reference.display()
        ));
    }
    let suffix = if suffix.is_empty() {
        std::env::consts::EXE_SUFFIX
    } else {
        suffix
    };
    let object = tool_object_path(cache_root, tool.name, digest, suffix);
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
    snapshot: &ToolSnapshot,
    producer_path: &std::ffi::OsStr,
) -> Result<(), BuildError> {
    let candidate = &snapshot.origin;
    let output = std::process::Command::new(&snapshot.staged)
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
            "{} candidate {} does not report the pinned version {version}; got {:?}. Install the pinned version (e.g. via asdf, mise, kerl, or your system package manager), fix PATH, or set this [[project.beam_projects]] entry's `tool` explicitly",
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
    snapshot: &ToolSnapshot,
    reference: &Path,
) -> Result<PathBuf, BuildError> {
    let digest = sha256_hex(&snapshot.bytes);
    let object = tool_object_path(cache_root, tool.name, &digest, &snapshot.suffix);
    write_cached_executable(&object, &snapshot.bytes, snapshot.mode).map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot cache pinned {} {version} at {}: {error}",
            tool.label,
            object.display()
        ))
    })?;
    // The suffix is recorded only when it differs from the platform default, as older entries
    // have it.
    let recorded_suffix = if snapshot.suffix == std::env::consts::EXE_SUFFIX {
        ""
    } else {
        snapshot.suffix.as_str()
    };
    write_atomic(
        reference,
        format!("{digest}{recorded_suffix}\n").as_bytes(),
        None,
    )
    .map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot record pinned {} {version} provenance at {}: {error}",
            tool.label,
            reference.display()
        ))
    })?;
    Ok(object)
}

fn tool_object_path(cache_root: &Path, name: &str, digest: &str, suffix: &str) -> PathBuf {
    cache_root
        .join("objects/sha256")
        .join(digest)
        .join(format!("{name}{suffix}"))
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

/// Publish `bytes` at `path` with the source's permission bits (plus owner
/// read/execute), so the object is never visible without its final mode.
fn write_cached_executable(
    path: &Path,
    bytes: &[u8],
    source_mode: Option<u32>,
) -> std::io::Result<()> {
    write_atomic(path, bytes, source_mode.map(|mode| mode | 0o500))
}

/// Write `bytes` to a sibling temporary file, give it `mode` (Unix only), and
/// rename it over `path`.
fn write_atomic(path: &Path, bytes: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    let parent = path.parent().expect("cache entry has a parent");
    std::fs::create_dir_all(parent)?;
    let sequence = CACHE_WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(".dreamvm-write-{}-{sequence}", std::process::id()));
    std::fs::write(&temporary, bytes)?;
    if let Err(error) = set_cache_mode(&temporary, mode) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    match std::fs::rename(&temporary, path) {
        Ok(()) => Ok(()),
        Err(_error) if path.is_file() => {
            if std::fs::read(path)? == bytes {
                let _ = std::fs::remove_file(&temporary);
                set_cache_mode(path, mode)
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

#[cfg(unix)]
fn set_cache_mode(path: &Path, mode: Option<u32>) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    match mode {
        Some(mode) => std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)),
        None => Ok(()),
    }
}

#[cfg(not(unix))]
fn set_cache_mode(_path: &Path, _mode: Option<u32>) -> std::io::Result<()> {
    Ok(())
}

/// The `mise.toml` pin for a producer tool, captured by `dreamvm-core-code`.
pub(super) fn pinned_tool_version(key: &str) -> Option<String> {
    let pin = match key {
        "rebar" => dreamvm_core_code::MISE_PIN_REBAR,
        "gleam" => dreamvm_core_code::MISE_PIN_GLEAM,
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn write_gleam(path: &Path, version: &str, mode: u32) {
        std::fs::write(path, format!("#!/bin/sh\necho 'gleam {version}'\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// The bytes that passed the version check are the bytes that get cached,
    /// even when the source path changes between the check and publication.
    #[test]
    fn import_publishes_the_verified_snapshot_not_the_changed_source() {
        let host = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let source = host.path().join("gleam");
        write_gleam(&source, "1.19.2", 0o755);
        let verified = std::fs::read(&source).unwrap();
        let path = std::env::join_paths([host.path()]).unwrap();

        let snapshot = ToolSnapshot::read(&GLEAM_TOOL, &source, cache.path()).unwrap();
        verify_tool_version(&GLEAM_TOOL, "1.19.2", &snapshot, &path).unwrap();
        write_gleam(&source, "9.9.9", 0o755);
        let reference = cache.path().join("gleam.ref");
        let object =
            import_tool(cache.path(), &GLEAM_TOOL, "1.19.2", &snapshot, &reference).unwrap();

        assert_eq!(std::fs::read(&object).unwrap(), verified);
        assert_eq!(
            std::fs::read_to_string(&reference).unwrap().trim(),
            sha256_hex(&verified)
        );
    }

    /// The cached object carries the source's mode, and no staging file is
    /// left beside it.
    #[test]
    fn cached_object_has_its_final_mode_and_no_staging_leftovers() {
        let host = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let source = host.path().join("gleam");
        write_gleam(&source, "1.19.2", 0o640);
        let snapshot = ToolSnapshot::read(&GLEAM_TOOL, &source, cache.path()).unwrap();
        let reference = cache.path().join("gleam.ref");
        let object =
            import_tool(cache.path(), &GLEAM_TOOL, "1.19.2", &snapshot, &reference).unwrap();

        let mode = std::fs::metadata(&object).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640 | 0o500);
        let names = std::fs::read_dir(object.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(names, [std::ffi::OsString::from("gleam")]);
    }

    /// Verification runs a copy staged inside the cache, not in the system temporary directory,
    /// and a wrapper keeps the extension it was found with through staging and caching.
    #[test]
    fn staging_is_inside_the_cache_and_keeps_the_candidates_extension() {
        let host = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let source = host.path().join("gleam.cmd");
        write_gleam(&source, "1.19.2", 0o755);
        let path = std::env::join_paths([host.path()]).unwrap();

        let snapshot = ToolSnapshot::read(&GLEAM_TOOL, &source, cache.path()).unwrap();
        assert!(
            snapshot.staged.starts_with(cache.path()),
            "{:?}",
            snapshot.staged
        );
        assert_eq!(snapshot.staged.file_name().unwrap(), "gleam.cmd");
        verify_tool_version(&GLEAM_TOOL, "1.19.2", &snapshot, &path).unwrap();

        let reference = cache.path().join("tools/gleam/ref.sha256");
        let object =
            import_tool(cache.path(), &GLEAM_TOOL, "1.19.2", &snapshot, &reference).unwrap();
        assert_eq!(object.file_name().unwrap(), "gleam.cmd");
        assert_eq!(
            cached_tool(cache.path(), &GLEAM_TOOL, &reference),
            Ok(Some(object)),
            "a later build finds the wrapper under the extension it was cached with"
        );
        drop(snapshot);
        assert_eq!(
            std::fs::read_dir(cache.path().join("staging"))
                .unwrap()
                .count(),
            0,
            "the staged copy is removed with its snapshot"
        );
    }

    #[test]
    fn unreadable_candidate_is_reported_before_any_cache_write() {
        let host = tempfile::tempdir().unwrap();
        let error = ToolSnapshot::read(&GLEAM_TOOL, &host.path().join("missing"), host.path())
            .err()
            .expect("a missing candidate cannot be snapshotted")
            .to_string();
        assert!(error.contains("cannot read Gleam candidate"), "{error}");
    }
}
