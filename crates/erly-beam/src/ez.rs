//! Sans-I/O `.ez` OTP application archive (ZIP container) reader.
//!
//! OTP bundles applications as `.ez` files: ZIP archives containing an
//! `<app>-<vsn>/ebin/` directory tree. This module provides pure path splitting,
//! archive entry listing, and bounded entry decompression over caller-supplied
//! bytes or `Read + Seek` streams without process/VM runtime dependencies.

use std::fmt;
use std::io::{self, Cursor, Read, Seek};
use std::path::{Component, Path, PathBuf};

use zip::ZipArchive;
use zip::result::ZipError;

/// The archive extension OTP uses for bundled applications (`".ez"`).
pub const ARCHIVE_EXTENSION: &str = ".ez";

/// Default upper bound (`128 MiB`) on inflated `.ez` archive entry size.
pub const MAX_EZ_ENTRY_BYTES: u64 = 128 * 1024 * 1024;

/// Failure reading or validating a `.ez` archive or one of its entries.
#[derive(Debug)]
pub enum EzError {
    /// Underlying ZIP container error.
    Zip(ZipError),
    /// I/O failure inflating an entry.
    Io(io::Error),
    /// Entry declared or inflated beyond the configured byte limit.
    EntryTooLarge {
        /// Bytes observed or declared.
        size: u64,
        /// Configured limit in bytes.
        limit: u64,
    },
    /// Buffer allocation for an entry exceeded available memory.
    Allocation,
}

impl fmt::Display for EzError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Zip(err) => err.fmt(f),
            Self::Io(err) => err.fmt(f),
            Self::EntryTooLarge { size, limit } => {
                write!(
                    f,
                    ".ez archive entry is {size} bytes; limit is {limit} bytes"
                )
            }
            Self::Allocation => f.write_str(".ez archive entry allocation failed"),
        }
    }
}

impl std::error::Error for EzError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Zip(err) => Some(err),
            Self::Io(err) => Some(err),
            Self::EntryTooLarge { .. } | Self::Allocation => None,
        }
    }
}

/// Split a code-path entry at its first `.ez` archive component.
///
/// Returns `(archive_path, in_archive_prefix)`, where `in_archive_prefix` is
/// empty when `path` names the `.ez` archive directly. Archive-internal
/// names are UTF-8, so a path whose components after the archive are not
/// valid Unicode has no in-archive name and the split fails (`None`)
/// rather than aliasing lossy replacement characters onto a real entry.
#[must_use]
pub fn archive_split(path: &Path) -> Option<(PathBuf, String)> {
    let mut components = path.components();
    let index = components.by_ref().position(component_is_archive)?;
    let archive: PathBuf = path
        .components()
        .take(index + 1)
        .map(|component| component.as_os_str())
        .collect();
    let mut suffix = String::new();
    for component in components {
        let part = component.as_os_str().to_str()?;
        if !suffix.is_empty() {
            suffix.push('/');
        }
        suffix.push_str(part);
    }
    Some((archive, suffix))
}

fn component_is_archive(component: Component<'_>) -> bool {
    component
        .as_os_str()
        .to_string_lossy()
        .ends_with(ARCHIVE_EXTENSION)
}

/// Read an archive entry into a `Vec<u8>`, enforcing `limit` both before
/// allocation and while streaming compressed bytes.
///
/// # Errors
///
/// Returns [`EzError::EntryTooLarge`] if `declared_size` or the actual inflated
/// byte stream exceeds `limit`, [`EzError::Allocation`] on memory exhaustion, or
/// [`EzError::Io`] if reading fails.
pub fn read_archive_entry_bounded(
    reader: &mut impl Read,
    declared_size: u64,
    limit: u64,
) -> Result<Vec<u8>, EzError> {
    if declared_size > limit {
        return Err(EzError::EntryTooLarge {
            size: declared_size,
            limit,
        });
    }

    // The limit guard above already rejected values past `limit`; a
    // failed conversion here means the size cannot be buffered on this
    // platform's `usize`, which is an allocation-representability
    // condition, not evidence that the configured limit was exceeded.
    let initial_capacity = usize::try_from(declared_size).map_err(|_| EzError::Allocation)?;
    let limit_usize = usize::try_from(limit).map_err(|_| EzError::Allocation)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(initial_capacity)
        .map_err(|_| EzError::Allocation)?;

    let mut chunk = [0u8; 8192];
    loop {
        let remaining = limit_usize.saturating_sub(bytes.len());
        if remaining == 0 {
            let mut extra = [0u8; 1];
            let read = reader.read(&mut extra).map_err(EzError::Io)?;
            if read != 0 {
                return Err(EzError::EntryTooLarge {
                    size: limit + 1,
                    limit,
                });
            }
            break;
        }

        let read_len = remaining.min(chunk.len());
        let read = reader.read(&mut chunk[..read_len]).map_err(EzError::Io)?;
        if read == 0 {
            break;
        }
        let needed = bytes.len() + read;
        if bytes.capacity() < needed {
            let target_capacity = bytes
                .capacity()
                .max(1)
                .saturating_mul(2)
                .max(needed)
                .min(limit_usize);
            bytes
                .try_reserve_exact(target_capacity - bytes.len())
                .map_err(|_| EzError::Allocation)?;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }

    Ok(bytes)
}

/// Read a named entry from an open [`ZipArchive`], returning `Ok(None)` if absent.
///
/// The inflated byte count is verified against the entry's declared
/// uncompressed size before returning, so a central directory that
/// misreports the extent is a typed error rather than silently
/// truncated or padded bytes.
///
/// # Errors
///
/// Returns [`EzError`] on corrupt ZIP entries, oversized decompression, a
/// declared-size mismatch, or I/O failure.
pub fn read_entry_from_zip<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    entry_path: &str,
) -> Result<Option<Vec<u8>>, EzError> {
    let mut file = match zip.by_name(entry_path) {
        Ok(file) => file,
        Err(ZipError::FileNotFound) => return Ok(None),
        Err(err) => return Err(EzError::Zip(err)),
    };
    let size = file.size();
    let bytes = read_archive_entry_bounded(&mut file, size, MAX_EZ_ENTRY_BYTES)?;
    if bytes.len() as u64 != size {
        return Err(EzError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                ".ez entry {entry_path:?} inflated to {} bytes but the archive declares {size}",
                bytes.len()
            ),
        )));
    }
    Ok(Some(bytes))
}

/// Read a named entry from an in-memory `.ez` archive slice, returning `Ok(None)` if absent.
///
/// # Errors
///
/// Returns [`EzError`] if `archive_bytes` is not a valid ZIP archive or reading fails.
pub fn read_entry(archive_bytes: &[u8], entry_path: &str) -> Result<Option<Vec<u8>>, EzError> {
    let mut zip = ZipArchive::new(Cursor::new(archive_bytes)).map_err(EzError::Zip)?;
    read_entry_from_zip(&mut zip, entry_path)
}

/// Find the `<top_dir>/ebin/<filename>` entry path in an open [`ZipArchive`].
///
/// When several top-level directories contain the target, the
/// lexicographically smallest entry path is selected so the result is
/// deterministic over any archive iteration order.
#[must_use]
pub fn top_level_ebin_entry<R: Read + Seek>(zip: &ZipArchive<R>, filename: &str) -> Option<String> {
    let target_suffix = format!("/ebin/{filename}");
    zip.file_names()
        .filter(|name| {
            let Some(prefix) = name.strip_suffix(&target_suffix) else {
                return false;
            };
            !prefix.is_empty() && !prefix.contains('/')
        })
        .min()
        .map(str::to_owned)
}

/// Resolve and read `<top_dir>/ebin/<module>.beam` from an in-memory `.ez` archive.
///
/// Returns `Ok(Some((entry_path, beam_bytes)))` when found, or `Ok(None)` when absent.
///
/// # Errors
///
/// Returns [`EzError`] if `archive_bytes` is malformed or the entry exceeds bounds.
pub fn find_module_beam(
    archive_bytes: &[u8],
    module: &str,
) -> Result<Option<(String, Vec<u8>)>, EzError> {
    let mut zip = ZipArchive::new(Cursor::new(archive_bytes)).map_err(EzError::Zip)?;
    let filename = format!("{module}.beam");
    let Some(entry_path) = top_level_ebin_entry(&zip, &filename) else {
        return Ok(None);
    };
    let Some(bytes) = read_entry_from_zip(&mut zip, &entry_path)? else {
        return Ok(None);
    };
    Ok(Some((entry_path, bytes)))
}

/// List every `.beam` entry path inside an in-memory `.ez` archive.
///
/// # Errors
///
/// Returns [`EzError::Zip`] if `archive_bytes` is not a valid ZIP archive.
pub fn list_beam_entries(archive_bytes: &[u8]) -> Result<Vec<String>, EzError> {
    let zip = ZipArchive::new(Cursor::new(archive_bytes)).map_err(EzError::Zip)?;
    Ok(zip
        .file_names()
        .filter(|name| name.ends_with(".beam"))
        .map(str::to_owned)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn splits_direct_and_virtual_ez_paths() {
        assert_eq!(
            archive_split(Path::new("/lib/app-1.0.ez")),
            Some((PathBuf::from("/lib/app-1.0.ez"), String::new()))
        );
        assert_eq!(
            archive_split(Path::new("/lib/app-1.0.ez/app-1.0/ebin")),
            Some((PathBuf::from("/lib/app-1.0.ez"), "app-1.0/ebin".to_owned()))
        );
        assert_eq!(archive_split(Path::new("/lib/app/ebin")), None);
    }

    #[test]
    fn reads_and_lists_beam_entries_in_memory() {
        let mut buf = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts = zip::write::FileOptions::default();
            zw.start_file("demo-1.0/ebin/demo_mod.beam", opts).unwrap();
            zw.write_all(b"FOR1\x00\x00\x00\x04BEAM").unwrap();
            zw.finish().unwrap();
        }
        assert_eq!(
            list_beam_entries(&buf).unwrap(),
            vec!["demo-1.0/ebin/demo_mod.beam"]
        );
        let (path, bytes) = find_module_beam(&buf, "demo_mod").unwrap().unwrap();
        assert_eq!(path, "demo-1.0/ebin/demo_mod.beam");
        assert_eq!(bytes, b"FOR1\x00\x00\x00\x04BEAM");
        assert_eq!(read_entry(&buf, "missing").unwrap(), None);
    }

    /// Build an in-memory ZIP archive from `(name, bytes)` entries, stored
    /// uncompressed so entry bytes and CRC stay valid under direct edits.
    fn stored_archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for (name, bytes) in entries {
                zw.start_file(*name, opts).unwrap();
                zw.write_all(bytes).unwrap();
            }
            zw.finish().unwrap();
        }
        buf
    }

    #[test]
    fn top_level_ebin_entry_requires_a_top_directory() {
        // A leading-slash entry names no top-level directory: stripping
        // "/ebin/loose.beam" leaves an empty prefix, which must not
        // satisfy the lookup contract.
        let buf = stored_archive(&[("/ebin/loose.beam", b"FOR1\x00\x00\x00\x04BEAM")]);
        let zip = ZipArchive::new(Cursor::new(&buf)).unwrap();
        assert_eq!(
            top_level_ebin_entry(&zip, "loose.beam"),
            None,
            "an entry with no top-level directory must not match"
        );
    }

    #[cfg(target_family = "unix")]
    #[test]
    fn archive_split_fails_on_non_unicode_inner_components() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        // A path whose components after the archive carry invalid UTF-8
        // has no in-archive name: the split must fail rather than alias
        // a lossy replacement-character string onto a real ZIP entry.
        let path = Path::new("/lib").join("app-1.0.ez");
        let path = path.join(Path::new(OsStr::from_bytes(b"app-1.0/ebin/bad\xFFname")));
        assert_eq!(archive_split(&path), None);
        // The archive component itself may still split cleanly.
        assert_eq!(
            archive_split(Path::new("/lib/app-1.0.ez")),
            Some((PathBuf::from("/lib/app-1.0.ez"), String::new()))
        );
    }

    #[test]
    fn top_level_ebin_entry_selects_deterministically() {
        // Three top-level directories all carry the target; HashMap-backed
        // iteration order makes `find` arbitrary, so verify across several
        // freshly opened archives that the smallest entry always wins.
        let buf = stored_archive(&[
            ("b-1.0/ebin/dup.beam", b"b"),
            ("a-1.0/ebin/dup.beam", b"a"),
            ("c-1.0/ebin/dup.beam", b"c"),
        ]);
        for _ in 0..32 {
            let zip = ZipArchive::new(Cursor::new(&buf)).unwrap();
            assert_eq!(
                top_level_ebin_entry(&zip, "dup.beam"),
                Some(String::from("a-1.0/ebin/dup.beam")),
            );
        }
    }

    #[test]
    fn zip_entry_read_rejects_a_misreported_extent() {
        let mut buf =
            stored_archive(&[("demo-1.0/ebin/demo_mod.beam", b"FOR1\x00\x00\x00\x04BEAM")]);
        // Patch the central-directory record's uncompressed-size field
        // (offset 24 in the PK\x01\x02 header) to a smaller lie while the
        // stored bytes and CRC stay valid: zip's own CRC reader does not
        // compare lengths, so only the read boundary can catch this.
        let cd = buf
            .windows(4)
            .rposition(|w| w == [0x50, 0x4b, 0x01, 0x02])
            .expect("central directory signature");
        buf[cd + 24..cd + 28].copy_from_slice(&4u32.to_le_bytes());
        let mut zip = ZipArchive::new(Cursor::new(&buf)).unwrap();
        let err = read_entry_from_zip(&mut zip, "demo-1.0/ebin/demo_mod.beam")
            .expect_err("a central directory that lies about the extent must be rejected");
        assert!(
            err.to_string().contains("inflated to 12 bytes"),
            "unexpected error: {err}"
        );
    }
}
