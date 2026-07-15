//! Package a compiled BEAM application for inclusion in a Rust executable.
//!
//! Add `dreamvm-build` to `[build-dependencies]`, then call
//! [`pack_application`] after `erlc`, Mix, rebar3, Gleam, or another tool has
//! produced an OTP application directory. The archive uses the same format as
//! `dreamvm build` and is checked with DREAM's runtime validator.
//!
//! # Package the application in `build.rs`
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use std::path::{Path, PathBuf};
//!
//! println!("cargo:rerun-if-changed=beam");
//!
//! // Compile the language project before this step. The selected directory is
//! // the application root: it contains ebin/my_app.app and optional priv/.
//! let application_root = Path::new("target/beam/my_app");
//! let archive = dreamvm_build::pack_application(
//!     "my_app",
//!     "1.2.3",
//!     application_root,
//! )?;
//! let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
//! std::fs::write(out_dir.join("my_app.zip"), archive)?;
//! # Ok(())
//! # }
//! ```
//!
//! At runtime, include that file and validate it through the `dreamvm-native`
//! facade:
//!
//! ```rust,ignore
//! use dreamvm_native::embed::{ApplicationBundle, EmbeddedApplication};
//!
//! let application = EmbeddedApplication::from_zip_bytes(
//!     "my_app",
//!     "1.2.3",
//!     include_bytes!(concat!(env!("OUT_DIR"), "/my_app.zip")).as_slice(),
//! )?;
//! let applications = ApplicationBundle::new([application])?;
//! ```
//!
//! Pass the bundle to `RuntimeBundle::minimal`, `RuntimeBundle::otp`, or
//! `RuntimeBundle::elixir` according to the application's dependencies.
//! `minimal` is suitable only when the complete application graph needs no OTP
//! or Elixir library modules.
//!
//! `root` is the application subdirectory produced by the language tool, not
//! necessarily the project root. It must contain `ebin/<name>.app`; files below
//! `ebin` and an optional `priv` directory are included recursively. A Mix or
//! rebar3 build commonly places that shape below `_build/<profile>/lib/<name>`;
//! Gleam produces the same OTP layout below its Erlang build directory.
//!
//! One call packages one application. It does not discover the applications
//! named in the `.app` dependency list. Package each dependency and add every
//! archive to the [`ApplicationBundle`](https://docs.rs/dreamvm-native/latest/dreamvm_native/embed/struct.ApplicationBundle.html),
//! or use `dreamvm build` when manifest-driven compilation and dependency
//! discovery are a better fit. Compiler tools are build-time inputs; the
//! resulting archive does not need them at runtime.
//!
//! This crate has no Cargo features. Native libraries and executable port
//! resources may be copied as files, but packaging alone does not make them
//! runnable. See the repository's `examples/embedded-rules` project for a
//! checked build script and clean-copy runtime test.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use dreamvm_code_server::{
    APPLICATION_FILE_MODE, APPLICATION_INDEX_HEADER, ApplicationBundleError,
    MAX_APP_RESOURCE_BYTES, MAX_APPLICATION_FILE_BYTES, MAX_APPLICATION_FILES,
    MAX_APPLICATION_TOTAL_BYTES, validate_application_archive,
};
use sha2::{Digest, Sha256};

/// A failure while packaging an OTP application directory.
#[derive(Debug, thiserror::Error)]
pub enum PackApplicationError {
    /// A source path could not be inspected or read.
    #[error("cannot read application input {path}: {source}")]
    Read {
        /// Path being read.
        path: PathBuf,
        /// Filesystem failure.
        #[source]
        source: std::io::Error,
    },
    /// The input contains a symlink or another unsupported filesystem object.
    #[error("application input must be a regular file or directory: {0}")]
    UnsupportedFileType(PathBuf),
    /// A payload limit or path invariant was violated.
    #[error("invalid application input: {0}")]
    InvalidInput(String),
    /// ZIP encoding failed.
    #[error("cannot encode application archive: {0}")]
    Encode(#[from] zip::result::ZipError),
    /// Writing an archive entry failed.
    #[error("cannot write application archive: {0}")]
    Write(#[source] std::io::Error),
    /// The completed archive failed the runtime's canonical validation.
    #[error("packed application failed validation: {0}")]
    Validate(#[source] ApplicationBundleError),
}

/// Package one built OTP application into DREAM's deterministic archive format.
///
/// `root` is one application directory, not a release or project directory. It
/// contains `ebin/<name>.app` and may contain `priv/`. Files under those two
/// trees are included recursively; sibling directories such as `src`,
/// `include`, and project build metadata are not included. Only regular files
/// are accepted.
///
/// This function does not invoke a language compiler or follow application
/// dependencies. The `.app` resource, generated index, paths, sizes, and
/// declared identity are checked with the same validator used when a VM
/// installs the archive.
///
/// The returned bytes are stable when the file contents are unchanged; host
/// timestamps and permissions do not enter the archive.
///
/// # Errors
///
/// Returns [`PackApplicationError`] when an input cannot be read, contains a
/// symlink or unsupported file type, exceeds the application payload limits,
/// cannot be encoded, or does not describe `name` and `version` in its `.app`
/// resource.
pub fn pack_application(
    name: impl AsRef<str>,
    version: impl AsRef<str>,
    root: impl AsRef<Path>,
) -> Result<Vec<u8>, PackApplicationError> {
    let name = name.as_ref();
    let version = version.as_ref();
    let root = root.as_ref();
    let mut files = BTreeMap::<String, Vec<u8>>::new();
    let mut total_bytes = 0_u64;

    require_directory(root, "application root")?;
    let ebin = root.join("ebin");
    require_directory(&ebin, "application ebin")?;
    collect_application_tree(root, &ebin, &mut files, &mut total_bytes)?;
    let priv_dir = root.join("priv");
    if optional_directory(&priv_dir)? {
        collect_application_tree(root, &priv_dir, &mut files, &mut total_bytes)?;
    }

    let mut index = format!("{APPLICATION_INDEX_HEADER}\nname={name}\nversion={version}\n");
    for (path, bytes) in &files {
        index.push_str(&format!(
            "file={path}\t{}\t{APPLICATION_FILE_MODE:o}\t{}\n",
            bytes.len(),
            sha256_hex(bytes)
        ));
    }
    let index = index.into_bytes();
    enforce_file_size(".dreamvm/index", index.len() as u64)?;
    total_bytes = total_bytes.checked_add(index.len() as u64).ok_or_else(|| {
        PackApplicationError::InvalidInput("application payload aggregate size overflow".to_owned())
    })?;
    if total_bytes > MAX_APPLICATION_TOTAL_BYTES {
        return Err(PackApplicationError::InvalidInput(format!(
            "application payload is {total_bytes} uncompressed bytes; limit is {MAX_APPLICATION_TOTAL_BYTES} bytes"
        )));
    }
    files.insert(".dreamvm/index".to_owned(), index);

    let mut output = Vec::new();
    {
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(&mut output));
        let options = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(APPLICATION_FILE_MODE);
        for (path, bytes) in files {
            archive.start_file(path, options)?;
            archive
                .write_all(&bytes)
                .map_err(PackApplicationError::Write)?;
        }
        archive.finish()?;
    }

    validate_application_archive(name, version, &output).map_err(PackApplicationError::Validate)?;
    Ok(output)
}

fn collect_application_tree(
    root: &Path,
    directory: &Path,
    files: &mut BTreeMap<String, Vec<u8>>,
    total_bytes: &mut u64,
) -> Result<(), PackApplicationError> {
    if !path_is_dir(directory)? {
        return Ok(());
    }
    let mut entries = std::fs::read_dir(directory)
        .map_err(|source| PackApplicationError::Read {
            path: directory.to_owned(),
            source,
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| PackApplicationError::Read {
            path: directory.to_owned(),
            source,
        })?;
    entries.sort_by_key(std::fs::DirEntry::file_name);

    for entry in entries {
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|source| PackApplicationError::Read {
                path: path.clone(),
                source,
            })?;
        if file_type.is_dir() {
            collect_application_tree(root, &path, files, total_bytes)?;
            continue;
        }
        if !file_type.is_file() {
            return Err(PackApplicationError::UnsupportedFileType(path));
        }

        let relative = path
            .strip_prefix(root)
            .map_err(|_| {
                PackApplicationError::InvalidInput(format!(
                    "{} is outside application root {}",
                    path.display(),
                    root.display()
                ))
            })?
            .to_str()
            .ok_or_else(|| {
                PackApplicationError::InvalidInput(format!(
                    "application path is not valid UTF-8: {}",
                    path.display()
                ))
            })?
            .replace('\\', "/");
        if files.len() + 1 >= MAX_APPLICATION_FILES {
            return Err(PackApplicationError::InvalidInput(format!(
                "application payload has too many files; limit is {MAX_APPLICATION_FILES} including .dreamvm/index"
            )));
        }
        let limit = if relative.ends_with(".app") {
            MAX_APP_RESOURCE_BYTES as u64
        } else {
            MAX_APPLICATION_FILE_BYTES
        };
        let bytes = read_bounded_file(&path, limit)?;
        *total_bytes = total_bytes.checked_add(bytes.len() as u64).ok_or_else(|| {
            PackApplicationError::InvalidInput(
                "application payload aggregate size overflow".to_owned(),
            )
        })?;
        if *total_bytes > MAX_APPLICATION_TOTAL_BYTES {
            return Err(PackApplicationError::InvalidInput(format!(
                "application payload exceeds the {MAX_APPLICATION_TOTAL_BYTES} byte uncompressed limit at {relative:?}"
            )));
        }
        if files.insert(relative.clone(), bytes).is_some() {
            return Err(PackApplicationError::InvalidInput(format!(
                "duplicate application path {relative:?}"
            )));
        }
    }
    Ok(())
}

fn path_is_dir(path: &Path) -> Result<bool, PackApplicationError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(PackApplicationError::UnsupportedFileType(path.to_owned()))
        }
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(PackApplicationError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

fn require_directory(path: &Path, label: &str) -> Result<(), PackApplicationError> {
    if path_is_dir(path)? {
        Ok(())
    } else {
        Err(PackApplicationError::InvalidInput(format!(
            "{label} is not a directory: {}",
            path.display()
        )))
    }
}

fn optional_directory(path: &Path) -> Result<bool, PackApplicationError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(PackApplicationError::UnsupportedFileType(path.to_owned())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(PackApplicationError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

fn read_bounded_file(path: &Path, limit: u64) -> Result<Vec<u8>, PackApplicationError> {
    let file = std::fs::File::open(path).map_err(|source| PackApplicationError::Read {
        path: path.to_owned(),
        source,
    })?;
    let size = file
        .metadata()
        .map_err(|source| PackApplicationError::Read {
            path: path.to_owned(),
            source,
        })?
        .len();
    if size > limit {
        return Err(PackApplicationError::InvalidInput(format!(
            "{} is {size} bytes; limit is {limit} bytes",
            path.display()
        )));
    }

    let mut bytes = Vec::with_capacity(size as usize);
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| PackApplicationError::Read {
            path: path.to_owned(),
            source,
        })?;
    if bytes.len() as u64 > limit {
        return Err(PackApplicationError::InvalidInput(format!(
            "{} grew beyond the {limit} byte limit while being read",
            path.display()
        )));
    }
    Ok(bytes)
}

fn enforce_file_size(path: &str, size: u64) -> Result<(), PackApplicationError> {
    if size > MAX_APPLICATION_FILE_BYTES {
        return Err(PackApplicationError::InvalidInput(format!(
            "application file {path:?} is {size} bytes; limit is {MAX_APPLICATION_FILE_BYTES} bytes"
        )));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_code_server::EmbeddedApplication;

    fn application_tree() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("ebin")).unwrap();
        std::fs::create_dir_all(root.path().join("priv")).unwrap();
        std::fs::write(
            root.path().join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}, {modules, [probe]}, {applications, []}]}.",
        )
        .unwrap();
        std::fs::write(root.path().join("ebin/probe.beam"), b"FOR1fixture").unwrap();
        std::fs::write(root.path().join("priv/message.txt"), b"hello").unwrap();
        root
    }

    #[test]
    fn output_is_deterministic_and_runtime_validated() {
        let root = application_tree();
        let first = pack_application("probe", "1.0.0", root.path()).unwrap();
        let second = pack_application("probe", "1.0.0", root.path()).unwrap();
        assert_eq!(first, second);
        EmbeddedApplication::from_zip_bytes("probe", "1.0.0", first).unwrap();
    }

    #[test]
    fn only_ebin_and_priv_are_packaged() {
        let root = application_tree();
        std::fs::create_dir_all(root.path().join("src")).unwrap();
        std::fs::write(root.path().join("src/probe.erl"), b"not embedded").unwrap();
        std::fs::write(root.path().join("README.md"), b"not embedded").unwrap();

        let bytes = pack_application("probe", "1.0.0", root.path()).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let paths = (0..archive.len())
            .map(|index| archive.by_index(index).unwrap().name().to_owned())
            .collect::<Vec<_>>();

        assert_eq!(
            paths,
            [
                ".dreamvm/index",
                "ebin/probe.app",
                "ebin/probe.beam",
                "priv/message.txt",
            ]
        );
    }

    #[test]
    fn app_identity_must_match_the_requested_archive() {
        let root = application_tree();
        let error = pack_application("probe", "2.0.0", root.path()).unwrap_err();
        assert!(matches!(error, PackApplicationError::Validate(_)));
        assert!(error.to_string().contains("identity"));
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_are_rejected() {
        use std::os::unix::fs::symlink;

        let root = application_tree();
        symlink(
            root.path().join("priv/message.txt"),
            root.path().join("priv/alias.txt"),
        )
        .unwrap();
        let error = pack_application("probe", "1.0.0", root.path()).unwrap_err();
        assert!(matches!(
            error,
            PackApplicationError::UnsupportedFileType(_)
        ));
    }

    #[test]
    fn priv_must_be_a_directory_when_present() {
        let root = application_tree();
        std::fs::remove_dir_all(root.path().join("priv")).unwrap();
        std::fs::write(root.path().join("priv"), b"not a directory").unwrap();

        let error = pack_application("probe", "1.0.0", root.path()).unwrap_err();
        assert!(matches!(
            error,
            PackApplicationError::UnsupportedFileType(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_are_rejected() {
        use std::os::unix::ffi::OsStringExt;

        let root = application_tree();
        let name = std::ffi::OsString::from_vec(b"message-\xff.txt".to_vec());
        std::fs::write(root.path().join("priv").join(name), b"hello").unwrap();

        let error = pack_application("probe", "1.0.0", root.path()).unwrap_err();
        assert!(matches!(error, PackApplicationError::InvalidInput(_)));
        assert!(error.to_string().contains("UTF-8"));
    }
}
