//! The `-bindir` a booted VM reports to `init:get_argument(bindir)`.
//!
//! OTP's `erl` passes `-bindir <root>/erts-<vsn>/bin`, and kernel runs its port
//! programs from there: `inet_gethost_native` opens `<bindir>/inet_gethost` when
//! `inet_db` resolves the host name at startup. An installed OTP root has that
//! directory. The embedded OTP archive carries the same program, but an archive
//! entry must be materialized to be executed. Each boot verifies the
//! program in the per-user cache before returning its path.

use std::path::{Path, PathBuf};

use crate::{EMBEDDED_OTP_ROOT, EmbeddedArchive};

/// The one ERTS executable an embedded OTP root ships: `inet_gethost_native`'s
/// port program.
pub const BINDIR_PROGRAM: &str = "inet_gethost";

/// Find the `bindir` containing a usable `inet_gethost` for this runtime.
///
/// An installed root uses the ERTS version in `releases/start_erl.data`. With
/// no release metadata, the root must contain exactly one usable ERTS bin.
/// An embedded archive can identify its ERTS version through release metadata
/// or the bundled `erts.app`. With neither, it must have one usable candidate.
///
/// Embedded support is Unix-only: on non-Unix targets the embedded branch
/// returns `None` and only an installed root can supply the directory. On
/// Unix the embedded program is copied beneath
/// `<XDG_CACHE_HOME or HOME/.cache>/dreamvm/erts-bin`, or into a private
/// per-user directory (`dreamvm-erts-bin-u<uid>`) beside the system
/// temporary directory when neither cache location is set or writable.
/// Returns `None` when no usable program is found.
#[must_use]
pub fn otp_bindir(root: &Path, embedded_otp: Option<&EmbeddedArchive>) -> Option<PathBuf> {
    if root != Path::new(EMBEDDED_OTP_ROOT)
        && let Some(bin) = installed_bindir(root)
    {
        return Some(bin);
    }
    #[cfg(unix)]
    {
        embedded_bindir(embedded_otp?)
    }
    #[cfg(not(unix))]
    {
        let _ = embedded_otp;
        None
    }
}

fn installed_bindir(root: &Path) -> Option<PathBuf> {
    match std::fs::read_to_string(root.join("releases/start_erl.data")) {
        Ok(data) => {
            let bin = root.join(erts_release_dir(&data)?).join("bin");
            usable_program(&bin).then_some(bin)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut candidates = std::fs::read_dir(root)
                .ok()?
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_str().is_some_and(is_erts_dir))
                .map(|entry| entry.path().join("bin"))
                .filter(|bin| usable_program(bin));
            let bin = candidates.next()?;
            candidates.next().is_none().then_some(bin)
        }
        Err(_) => None,
    }
}

fn is_erts_dir(name: &str) -> bool {
    name.strip_prefix("erts-").is_some_and(|version| {
        !version.is_empty()
            && version
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

fn erts_release_dir(start_erl_data: &str) -> Option<String> {
    let name = format!("erts-{}", start_erl_data.split_whitespace().next()?);
    is_erts_dir(&name).then_some(name)
}

fn usable_program(bin: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(bin.join(BINDIR_PROGRAM)) else {
        return false;
    };
    if !metadata.is_file() || metadata.len() == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(unix)]
fn embedded_bindir(archive: &EmbeddedArchive) -> Option<PathBuf> {
    let bytes = embedded_program(archive)?;
    embedded_bindir_with_cache(cache_root().as_deref(), &temp_dir_base(), &bytes)
}

#[cfg(unix)]
fn embedded_bindir_with_cache(
    primary_cache: Option<&Path>,
    temp_base: &Path,
    bytes: &[u8],
) -> Option<PathBuf> {
    if let Some(cache) = primary_cache
        && let Ok(dir) = try_materialised_bindir(cache, bytes)
    {
        return Some(dir);
    }
    let (dir, error) = match temp_cache_root_in(temp_base, current_uid(temp_base)) {
        Ok(temp_cache) => match try_materialised_bindir(&temp_cache, bytes) {
            Ok(dir) => return Some(dir),
            Err(failure) => failure,
        },
        Err(error) => (temp_base.to_path_buf(), error),
    };
    tracing::warn!(
        dir = %dir.display(),
        %error,
        "cannot write the embedded inet_gethost; native host lookups are unavailable"
    );
    None
}

#[cfg(unix)]
fn cache_root() -> Option<PathBuf> {
    let absolute = |var: &str| {
        std::env::var_os(var)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    absolute("XDG_CACHE_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".cache")))
        .map(|base| base.join("dreamvm/erts-bin"))
}

#[cfg(unix)]
fn temp_dir_base() -> PathBuf {
    let dir = std::env::temp_dir();
    if dir.is_absolute() {
        dir
    } else {
        PathBuf::from("/tmp")
    }
}

#[cfg(unix)]
fn current_uid(probe_dir: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    if let Ok(meta) = std::fs::metadata("/proc/self") {
        return Some(meta.uid());
    }
    static CACHED_UID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    if let Some(&uid) = CACHED_UID.get() {
        return Some(uid);
    }
    let uid = tempfile::NamedTempFile::new_in(probe_dir)
        .ok()
        .and_then(|file| file.as_file().metadata().ok())
        .map(|meta| meta.uid())?;
    let _ = CACHED_UID.set(uid);
    Some(uid)
}

#[cfg(unix)]
fn is_private_owned_dir(dir: &Path, expected_uid: u32) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let Ok(metadata) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    metadata.is_dir()
        && metadata.uid() == expected_uid
        && metadata.permissions().mode() & 0o777 == 0o700
}

#[cfg(unix)]
struct FallbackTempCacheStore {
    dirs: std::sync::Mutex<std::collections::HashMap<PathBuf, tempfile::TempDir>>,
}

#[cfg(unix)]
impl FallbackTempCacheStore {
    fn new() -> std::sync::Arc<Self> {
        let store = std::sync::Arc::new(Self {
            dirs: std::sync::Mutex::new(std::collections::HashMap::new()),
        });
        dreamvm_resources::process_exit::register(&store);
        store
    }

    fn get_or_create(&self, base: &Path, expected_uid: Option<u32>) -> std::io::Result<PathBuf> {
        use std::os::unix::fs::PermissionsExt;

        let mut dirs = self.dirs.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(existing) = dirs.get(base) {
            let path = existing.path();
            let valid = expected_uid
                .or_else(|| current_uid(path))
                .is_some_and(|uid| is_private_owned_dir(path, uid));
            if valid {
                return Ok(path.to_path_buf());
            }
            dirs.remove(base);
        }
        let created = tempfile::Builder::new()
            .prefix("dreamvm-erts-bin-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(base)?;
        let path = created.path().to_path_buf();
        dirs.insert(base.to_path_buf(), created);
        Ok(path)
    }
}

#[cfg(unix)]
impl dreamvm_resources::process_exit::ProcessExitCleanup for FallbackTempCacheStore {
    fn cleanup_before_process_exit(&self) {
        let dirs =
            std::mem::take(&mut *self.dirs.lock().unwrap_or_else(|error| error.into_inner()));
        for (_, dir) in dirs {
            let _ = dir.close();
        }
    }
}

#[cfg(unix)]
fn fallback_temp_cache_store() -> &'static std::sync::Arc<FallbackTempCacheStore> {
    static STORE: std::sync::OnceLock<std::sync::Arc<FallbackTempCacheStore>> =
        std::sync::OnceLock::new();
    STORE.get_or_init(FallbackTempCacheStore::new)
}

#[cfg(unix)]
fn temp_cache_root_in(base: &Path, uid: Option<u32>) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;

    if let Some(uid) = uid {
        let per_uid = base.join(format!("dreamvm-erts-bin-u{uid}"));
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&per_uid);
        if is_private_owned_dir(&per_uid, uid) {
            return Ok(per_uid);
        }
    }
    fallback_temp_cache_store().get_or_create(base, uid)
}

#[cfg(unix)]
fn embedded_program(archive: &EmbeddedArchive) -> Option<std::borrow::Cow<'_, [u8]>> {
    let root = Path::new(archive.root());
    let program = |name: &str| root.join(name).join("bin").join(BINDIR_PROGRAM);
    let usable = |path: &Path| {
        archive.metadata(path).is_some_and(|metadata| {
            metadata.file_type == crate::EmbeddedFileType::Regular
                && metadata.size != 0
                && metadata.mode & 0o111 != 0
        })
    };
    let release = root.join("releases/start_erl.data");
    let selected = if archive.metadata(&release).is_some() {
        let data = archive.read_file_cow(&release)?;
        Some(erts_release_dir(std::str::from_utf8(&data).ok()?)?)
    } else {
        // Bundled OTP carries the installed ERTS application under lib/.
        let lib = root.join("lib");
        let mut applications = archive.list_dir(&lib).into_iter().flatten().filter(|name| {
            is_erts_dir(name)
                && archive
                    .metadata(&lib.join(name).join("ebin/erts.app"))
                    .is_some_and(|entry| entry.file_type == crate::EmbeddedFileType::Regular)
        });
        let selected = applications.next();
        if applications.next().is_some() {
            return None;
        }
        selected
    };
    if let Some(name) = selected {
        let path = program(&name);
        if !usable(&path) {
            return None;
        }
        return archive.read_file_cow(&path);
    }
    let names = archive.list_dir(root)?;
    let mut candidates = names
        .iter()
        .filter(|name| is_erts_dir(name))
        .map(|name| program(name))
        .filter(|path| usable(path));
    let path = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    archive.read_file_cow(&path)
}

#[cfg(unix)]
fn try_materialised_bindir(
    cache: &Path,
    bytes: &[u8],
) -> Result<PathBuf, (PathBuf, std::io::Error)> {
    use sha2::{Digest, Sha256};

    let dir = cache.join(crate::embedded::hex_lowercase(&Sha256::digest(bytes)));
    match write_program(&dir, bytes) {
        Ok(()) => Ok(dir),
        Err(error) => Err((dir, error)),
    }
}

#[cfg(all(test, unix))]
fn materialised_bindir(cache: &Path, bytes: &[u8]) -> Option<PathBuf> {
    try_materialised_bindir(cache, bytes).ok()
}

/// Reuse a verified executable or atomically replace it from the archive.
#[cfg(unix)]
fn write_program(dir: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    write_program_with_uid(dir, bytes, current_uid(dir))
}

#[cfg(unix)]
fn write_program_with_uid(
    dir: &Path,
    bytes: &[u8],
    expected_uid: Option<u32>,
) -> std::io::Result<()> {
    use std::io::{Read, Write};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let Some(expected_uid) = expected_uid else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "cannot determine current user for embedded ERTS bindir",
        ));
    };
    if !is_private_owned_dir(dir, expected_uid) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "embedded ERTS bindir must be a private directory",
        ));
    }

    let program = dir.join(BINDIR_PROGRAM);
    if let Ok(metadata) = std::fs::symlink_metadata(&program)
        && metadata.is_file()
        && metadata.uid() == expected_uid
        && metadata.permissions().mode() & 0o7777 == 0o755
        && metadata.len() == bytes.len() as u64
    {
        let mut existing = Vec::new();
        if let Ok(file) = std::fs::File::open(&program)
            && file
                .take(bytes.len() as u64 + 1)
                .read_to_end(&mut existing)
                .is_ok()
            && existing == bytes
        {
            return Ok(());
        }
    }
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

    fn install_program(bin: &Path) {
        std::fs::create_dir_all(bin).unwrap();
        let program = bin.join(BINDIR_PROGRAM);
        std::fs::write(&program, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn installed_root_uses_its_erts_bin() {
        let root = tempfile::tempdir().expect("tempdir");
        let bin = root.path().join("erts-17.0.5").join("bin");
        install_program(&bin);
        assert_eq!(otp_bindir(root.path(), None), Some(bin));
    }

    #[test]
    fn installed_bare_bin_does_not_supply_a_bindir() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("erts-17.0.5/bin")).unwrap();
        assert_eq!(otp_bindir(root.path(), None), None);
    }

    #[test]
    fn installed_release_metadata_selects_the_program() {
        let root = tempfile::tempdir().unwrap();
        let releases = root.path().join("releases");
        std::fs::create_dir(&releases).unwrap();
        std::fs::write(releases.join("start_erl.data"), "17.1.1 29\n").unwrap();
        let unrelated = root.path().join("erts-17.2/bin");
        let selected = root.path().join("erts-17.1.1/bin");
        install_program(&unrelated);
        install_program(&selected);
        assert_eq!(otp_bindir(root.path(), None), Some(selected.clone()));
        std::fs::remove_file(selected.join(BINDIR_PROGRAM)).unwrap();
        assert_eq!(otp_bindir(root.path(), None), None);
    }

    #[test]
    fn bundled_erts_application_selects_its_native_helper() {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::FileOptions::default().unix_permissions(0o755);
        for (name, bytes) in [
            ("erts-17.1.0/bin/inet_gethost", &b"other"[..]),
            ("erts-17.1.1/bin/inet_gethost", &b"selected"[..]),
            (
                "lib/erts-17.1.1/ebin/erts.app",
                &b"{application,erts,[]}."[..],
            ),
        ] {
            zip.start_file(name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        let archive =
            EmbeddedArchive::from_zip_bytes(zip.finish().unwrap().into_inner(), EMBEDDED_OTP_ROOT);
        assert_eq!(
            embedded_program(&archive).as_deref(),
            Some(&b"selected"[..])
        );
    }

    #[test]
    fn embedded_root_reuses_and_repairs_its_executable() {
        let cache = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let archive = archive_with_program(b"#!/bin/sh\n");
        let bytes = embedded_program(&archive).expect("program");
        let dir = materialised_bindir(cache.path(), &bytes).expect("bindir");
        let program = dir.join(BINDIR_PROGRAM);
        assert_eq!(std::fs::read(&program).expect("read"), b"#!/bin/sh\n");
        let mode = std::fs::metadata(&program)
            .expect("meta")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        use std::os::unix::fs::MetadataExt;
        let identity = std::fs::metadata(&program).unwrap().ino();
        assert_eq!(materialised_bindir(cache.path(), &bytes), Some(dir.clone()));
        assert_eq!(std::fs::metadata(&program).unwrap().ino(), identity);

        // A wrong payload of the same length must be replaced even with the right mode.
        std::fs::write(&program, b"#!/bin/xx\n").unwrap();
        assert_eq!(materialised_bindir(cache.path(), &bytes), Some(dir.clone()));
        assert_eq!(std::fs::read(&program).unwrap(), b"#!/bin/sh\n");

        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(materialised_bindir(cache.path(), &bytes), Some(dir));
        assert_eq!(
            std::fs::metadata(&program).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[test]
    fn embedded_cache_refuses_a_nonprivate_program_directory() {
        let cache = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let dir = cache.path().join("program");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = write_program(&dir, b"#!/bin/sh\n").unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(!dir.join(BINDIR_PROGRAM).exists());
    }

    #[test]
    fn embedded_cache_allows_a_0755_parent_cache_directory() {
        let cache = tempfile::tempdir().unwrap();
        std::fs::set_permissions(cache.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let bytes = b"#!/bin/sh\n";
        let dir = materialised_bindir(cache.path(), bytes).expect("bindir");
        let dir_meta = std::fs::symlink_metadata(&dir).unwrap();
        assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::read(dir.join(BINDIR_PROGRAM)).unwrap(), bytes);
    }

    #[test]
    fn temp_cache_fallback_creates_and_reuses_a_private_per_uid_dir() {
        let temp_base = tempfile::tempdir().unwrap();
        let bytes = b"#!/bin/sh\n";
        let first = embedded_bindir_with_cache(None, temp_base.path(), bytes).expect("first");
        let second = embedded_bindir_with_cache(None, temp_base.path(), bytes).expect("second");
        assert_eq!(first, second);
        let parent = first.parent().expect("per-uid cache parent");
        assert_eq!(parent.parent(), Some(temp_base.path()));
        let parent_meta = std::fs::symlink_metadata(parent).unwrap();
        assert_eq!(parent_meta.permissions().mode() & 0o777, 0o700);
        let dir_meta = std::fs::symlink_metadata(&first).unwrap();
        assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);
        let program_meta = std::fs::symlink_metadata(first.join(BINDIR_PROGRAM)).unwrap();
        assert_eq!(program_meta.permissions().mode() & 0o7777, 0o755);
    }

    #[test]
    fn temp_cache_fallback_avoids_a_squatted_nonprivate_per_uid_dir() {
        let temp_base = tempfile::tempdir().unwrap();
        let uid = current_uid(temp_base.path()).expect("current uid");
        let squatted = temp_base.path().join(format!("dreamvm-erts-bin-u{uid}"));
        std::fs::create_dir(&squatted).unwrap();
        std::fs::set_permissions(&squatted, std::fs::Permissions::from_mode(0o755)).unwrap();

        let bytes = b"#!/bin/sh\n";
        let first = embedded_bindir_with_cache(None, temp_base.path(), bytes).expect("first");
        let second = embedded_bindir_with_cache(None, temp_base.path(), bytes).expect("second");
        assert_eq!(first, second);
        assert!(!first.starts_with(&squatted));
        assert!(first.starts_with(temp_base.path()));
        let dir_meta = std::fs::symlink_metadata(&first).unwrap();
        assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::read(first.join(BINDIR_PROGRAM)).unwrap(), bytes);
    }

    #[test]
    fn write_program_rejects_mismatched_or_undetermined_uid() {
        let cache = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let uid = current_uid(cache.path()).expect("current uid");
        let wrong_uid = uid.wrapping_add(1);
        assert!(is_private_owned_dir(cache.path(), uid));
        assert!(!is_private_owned_dir(cache.path(), wrong_uid));

        let mismatch =
            write_program_with_uid(cache.path(), b"#!/bin/sh\n", Some(wrong_uid)).unwrap_err();
        assert_eq!(mismatch.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(!cache.path().join(BINDIR_PROGRAM).exists());

        let unknown = write_program_with_uid(cache.path(), b"#!/bin/sh\n", None).unwrap_err();
        assert_eq!(unknown.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(!cache.path().join(BINDIR_PROGRAM).exists());
    }

    #[test]
    fn fallback_temp_cache_store_cleans_up_on_process_exit() {
        use dreamvm_resources::process_exit::ProcessExitCleanup;

        let temp_base = tempfile::tempdir().unwrap();
        let uid = current_uid(temp_base.path()).expect("current uid");
        let store = FallbackTempCacheStore::new();
        let first = store
            .get_or_create(temp_base.path(), Some(uid))
            .expect("first");
        let second = store
            .get_or_create(temp_base.path(), Some(uid))
            .expect("second");
        assert_eq!(first, second);
        assert!(is_private_owned_dir(&first, uid));

        store.cleanup_before_process_exit();
        assert!(!first.exists());
    }

    #[test]
    fn embedded_bindir_falls_back_when_primary_cache_is_unwritable() {
        let primary = tempfile::tempdir().unwrap();
        let blocked = primary.path().join("blocked");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let temp_base = tempfile::tempdir().unwrap();
        let bytes = b"#!/bin/sh\n";
        let dir = embedded_bindir_with_cache(Some(&blocked), temp_base.path(), bytes)
            .expect("temp fallback");
        assert!(dir.starts_with(temp_base.path()));
        assert_eq!(std::fs::read(dir.join(BINDIR_PROGRAM)).unwrap(), bytes);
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
