//! The `-bindir` a booted VM reports to `init:get_argument(bindir)`.
//!
//! OTP's `erl` passes `-bindir <root>/erts-<vsn>/bin`, and kernel runs its port
//! programs from there: `inet_gethost_native` opens `<bindir>/inet_gethost` when
//! `inet_db` resolves the host name at startup. An installed OTP root has that
//! directory. The embedded OTP archive carries the same program, but an archive
//! entry cannot be executed, so it is written once into a cache directory named
//! by its digest, and that directory is the `bindir`.

use std::path::{Path, PathBuf};

use crate::{EMBEDDED_OTP_ROOT, EmbeddedArchive};

/// The one ERTS executable an embedded OTP root ships: `inet_gethost_native`'s
/// port program.
pub const BINDIR_PROGRAM: &str = "inet_gethost";

/// The `bindir` for a VM whose `-root` is `root`: `root`'s `erts-<vsn>/bin` when
/// it exists on disk, else the cache directory holding `embedded_otp`'s
/// `inet_gethost`. `None` when neither is available; only native host lookups
/// then fail, as under an `erl` started without `-bindir`.
#[must_use]
pub fn otp_bindir(root: &Path, embedded_otp: Option<&EmbeddedArchive>) -> Option<PathBuf> {
    if root != Path::new(EMBEDDED_OTP_ROOT)
        && let Ok(entries) = std::fs::read_dir(root)
        && let Some(bin) = erts_dirs(entries.flatten().map(|entry| entry.path()))
            .map(|erts| erts.join("bin"))
            .find(|bin| bin.is_dir())
    {
        return Some(bin);
    }
    materialised_bindir(&cache_root(), embedded_otp?)
}

fn erts_dirs(paths: impl Iterator<Item = PathBuf>) -> impl Iterator<Item = PathBuf> {
    paths.filter(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("erts-"))
    })
}

/// The `cache` subdirectory, named by digest, holding `archive`'s `inet_gethost`.
#[cfg(unix)]
fn materialised_bindir(cache: &Path, archive: &EmbeddedArchive) -> Option<PathBuf> {
    use sha2::{Digest, Sha256};

    let root = Path::new(archive.root());
    let names = archive.list_dir(root)?;
    let bytes = erts_dirs(names.iter().map(|name| root.join(name)))
        .find_map(|erts| archive.read_file(&erts.join("bin").join(BINDIR_PROGRAM)))?;
    let digest = Sha256::digest(&bytes);
    let name: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    let dir = cache.join(name);
    match write_program(&dir, &bytes) {
        Ok(()) => Some(dir),
        Err(error) => {
            tracing::warn!(
                dir = %dir.display(),
                %error,
                "cannot write the embedded inet_gethost; native host lookups are unavailable"
            );
            None
        }
    }
}

#[cfg(not(unix))]
fn materialised_bindir(_cache: &Path, _archive: &EmbeddedArchive) -> Option<PathBuf> {
    None
}

/// `$XDG_CACHE_HOME/dreamvm/erts-bin`, else `$HOME/.cache/dreamvm/erts-bin`,
/// else the temporary directory.
fn cache_root() -> PathBuf {
    let absolute = |var: &str| {
        std::env::var_os(var)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    absolute("XDG_CACHE_HOME")
        .map(|root| root.join("dreamvm"))
        .or_else(|| absolute("HOME").map(|home| home.join(".cache/dreamvm")))
        .unwrap_or_else(|| std::env::temp_dir().join("dreamvm"))
        .join("erts-bin")
}

/// Writes `bytes` to `dir/inet_gethost` as an executable, unless a previous boot
/// did: the program is written beside its final name and renamed, so a present
/// file is whole.
#[cfg(unix)]
fn write_program(dir: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let program = dir.join(BINDIR_PROGRAM);
    if program.is_file() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    let partial = tempfile::NamedTempFile::with_prefix_in(format!(".{BINDIR_PROGRAM}."), dir)?;
    partial.as_file().write_all(bytes)?;
    partial
        .as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o755))?;
    partial.as_file().sync_all()?;
    partial.persist(&program).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn archive_with_program(program: &[u8]) -> EmbeddedArchive {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::FileOptions::default().unix_permissions(0o755);
        zip.start_file("erts-17.0.5/bin/inet_gethost", options)
            .expect("start entry");
        zip.write_all(program).expect("write entry");
        let bytes = zip.finish().expect("finish zip").into_inner();
        EmbeddedArchive::from_zip_bytes(bytes, EMBEDDED_OTP_ROOT)
    }

    #[test]
    fn installed_root_uses_its_erts_bin() {
        let root = tempfile::tempdir().expect("tempdir");
        let bin = root.path().join("erts-17.0.5").join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        assert_eq!(otp_bindir(root.path(), None), Some(bin));
    }

    #[test]
    fn embedded_root_writes_the_program_once_as_an_executable() {
        let cache = tempfile::tempdir().expect("tempdir");
        let archive = archive_with_program(b"#!/bin/sh\n");
        let dir = materialised_bindir(cache.path(), &archive).expect("bindir");
        let program = dir.join(BINDIR_PROGRAM);
        assert_eq!(std::fs::read(&program).expect("read"), b"#!/bin/sh\n");
        let mode = std::fs::metadata(&program)
            .expect("meta")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        write_program(&dir, b"ignored").expect("second write is a no-op");
        assert_eq!(std::fs::read(&program).expect("read"), b"#!/bin/sh\n");
    }

    #[test]
    fn embedded_root_without_the_program_has_no_bindir() {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file(
            "lib/kernel-11.0.3/ebin/kernel.app",
            zip::write::FileOptions::default(),
        )
        .expect("start entry");
        let bytes = zip.finish().expect("finish zip").into_inner();
        let archive = EmbeddedArchive::from_zip_bytes(bytes, EMBEDDED_OTP_ROOT);
        assert_eq!(
            otp_bindir(Path::new(EMBEDDED_OTP_ROOT), Some(&archive)),
            None
        );
    }
}
