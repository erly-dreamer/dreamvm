//! Immutable ZIP-backed file trees served from synthetic runtime roots.
//!
//! OTP, Elixir, and assembled applications all use the same archive handle.
//! Each archive owns one disjoint virtual root. Module lookup, `.app` loading,
//! boot scripts, headers, and `priv` reads therefore use the ordinary code-path
//! resolver without requiring loose runtime files.
//!
//! # The virtual-root convention
//!
//! Files are keyed by normalized paths relative to the virtual root, with `/`
//! separators. A lookup strips the root and reads the remaining ZIP entry. The
//! central directory is parsed once and cached. Compressed entries are inflated
//! on demand. Independent readers allow concurrent inflation without holding
//! the reader-pool lock.
//!
//! # Compression
//!
//! The bundled OTP archive stores its boot BEAM closure uncompressed by
//! default and deflates most other entries. Reads can borrow Stored bytes
//! after the archive verifies their CRC, and the archive caches that result.
//! Deflate reads inflate into a fresh buffer on each read. Higher-level
//! module caches can reuse loaded code without reading the archive again.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Cursor;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use sha2::{Digest, Sha256};

use crate::archive_entry::{MAX_ARCHIVE_ENTRY_BYTES, read_archive_entry};
use crate::code_path::{ModuleReadError, ModuleReadErrorKind, ModuleSourceKind};
use crate::runtime_bundle::RuntimeArchiveError;

/// The sentinel virtual OTP root for the embedded set.
///
/// Chosen to be an absolute, clearly-synthetic path that cannot collide with a
/// real on-disk OTP install. Code-path entries and `$ROOT`-expanded boot paths
/// that begin with this prefix are served from the embedded ZIP rather than the
/// filesystem.
pub const EMBEDDED_OTP_ROOT: &str = "/__dream_embedded_otp__";

/// The sentinel virtual root for the embedded Elixir set.
///
/// Elixir ships as a set of OTP applications (`elixir`, `eex`, `ex_unit`,
/// `iex`, `logger`, `mix`) under `<install>/lib/<app>/ebin`, the same layout
/// as OTP's own `lib/`. The embedded Elixir blob therefore reuses
/// [`EmbeddedArchive`] verbatim, distinguished only by this root: code-path
/// entries and `-elixir_root`-expanded paths that begin with this prefix are
/// served from the embedded Elixir ZIP. Kept disjoint from [`EMBEDDED_OTP_ROOT`]
/// so a single [`CodePath`](crate::CodePath) can register both blobs and route
/// each virtual path to the archive that owns it.
pub const EMBEDDED_ELIXIR_ROOT: &str = "/__dream_embedded_elixir__";

/// The embedded Elixir `lib` directory, spelled as Elixir's own launcher
/// spells it.
///
/// `bin/elixir` passes `-elixir_root "$SCRIPT_PATH"/../lib` and
/// `-pa "$SCRIPT_PATH"/../lib/elixir/ebin`, so every Elixir application's
/// code-path entry reads `<install>/bin/../lib/<app>/ebin`. Code that runs on
/// the VM acts on those strings: Mix deletes the `Path.expand/1` form of the
/// entries a project does not need, and OTP's `code:del_path/1` compares
/// strings exactly, so the unexpanded entries stay. Every embedded Elixir
/// code-path entry uses this spelling, and the archive resolves it to its
/// `lib/` members.
pub const EMBEDDED_ELIXIR_LIB: &str = "/__dream_embedded_elixir__/bin/../lib";

/// Owns an `Arc` clone of the blob so the cached [`zip::ZipArchive`] is not
/// self-referential (it would otherwise borrow `EmbeddedArchive::blob`). Derefs to
/// the byte slice, satisfying `Cursor`'s `AsRef<[u8]>` bound.
#[derive(Clone)]
pub(crate) struct BlobBytes(Arc<std::borrow::Cow<'static, [u8]>>);

impl AsRef<[u8]> for BlobBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.as_ref().as_ref()
    }
}

/// The cached, parsed-once ZIP reader over the embedded blob.
pub(crate) type CachedArchive = zip::ZipArchive<Cursor<BlobBytes>>;

/// Readers share immutable ZIP metadata, but have independent cursor positions.
struct CachedArchivePool {
    primary: CachedArchive,
    idle: Vec<CachedArchive>,
}

/// Returns a reader to the pool even when entry reading fails or unwinds.
struct ArchiveReader<'a> {
    pool: &'a Mutex<CachedArchivePool>,
    archive: Option<CachedArchive>,
}

impl std::ops::Deref for ArchiveReader<'_> {
    type Target = CachedArchive;

    fn deref(&self) -> &Self::Target {
        self.archive.as_ref().expect("checked-out archive reader")
    }
}

impl std::ops::DerefMut for ArchiveReader<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.archive.as_mut().expect("checked-out archive reader")
    }
}

impl Drop for ArchiveReader<'_> {
    fn drop(&mut self) {
        if let Ok(mut pool) = self.pool.lock() {
            pool.idle
                .push(self.archive.take().expect("checked-out archive reader"));
        }
    }
}

/// Render bytes as lowercase hex into one exactly-sized allocation.
///
/// Shared by every digest surface in the crate so provenance strings agree on
/// their spelling and none of them formats a byte at a time.
pub(crate) fn hex_lowercase(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(DIGITS[usize::from(byte >> 4)] as char);
        output.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    output
}

/// The two entry kinds an embedded archive can expose.
///
/// Runtime and application archives contain regular files. Directories are
/// also visible when implied by a file path, even though the ZIP has no
/// explicit directory entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EmbeddedFileType {
    /// A regular file stored in the archive.
    Regular,
    /// An explicit or implied directory.
    Directory,
}

/// Metadata the embedded archive can state without pretending to be a host
/// filesystem.
///
/// Size and permission bits come from a regular file's ZIP entry. The mode
/// includes the POSIX file-type bits expected by `#file_info{}`. Implied
/// directories have size zero and mode `0o040755`. Timestamps and host
/// identity fields are deliberately absent; the BEAM file facade renders
/// those as `undefined` and zero respectively.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EmbeddedFileMetadata {
    /// Uncompressed file size, or zero for a directory.
    pub size: u64,
    /// Whether this path names a regular file or directory.
    pub file_type: EmbeddedFileType,
    /// POSIX-style file mode, including file-type and permission bits.
    pub mode: u32,
}

// Bound the derived tree before allocating maps and duplicating path prefixes.
const MAX_INDEX_ENTRIES: usize = 100_000;
const MAX_INDEX_PATH_COMPONENTS: usize = 64;
const MAX_INDEX_PATH_BYTES: usize = 64 * 1024 * 1024;

const STORED_CRC_UNCHECKED: u8 = 0;
const STORED_CRC_VERIFIED: u8 = 1;
const STORED_CRC_BAD: u8 = 2;

#[derive(Clone, Copy, Debug)]
struct IndexedZipEntry {
    size: u64,
    mode: u32,
    expected_crc32: u32,
    crc_slot: u32,
    local_header_offset: u64,
    is_dir: bool,
    is_stored: bool,
}

impl IndexedZipEntry {
    fn to_metadata(self) -> EmbeddedFileMetadata {
        EmbeddedFileMetadata {
            size: if self.is_dir { 0 } else { self.size },
            file_type: if self.is_dir {
                EmbeddedFileType::Directory
            } else {
                EmbeddedFileType::Regular
            },
            mode: self.mode,
        }
    }
}

struct CentralDirEntry<'a> {
    name: &'a str,
    is_dir: bool,
    size: u64,
    compressed_size: u64,
    expected_crc32: u32,
    unix_mode: Option<u32>,
    is_stored: bool,
    local_header_offset: u64,
}

#[inline]
fn read_u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let slice = bytes.get(off..off + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[inline]
fn read_u64_le(bytes: &[u8], off: usize) -> Option<u64> {
    let slice = bytes.get(off..off + 8)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

/// Parses ONLY the trailing ZIP Central Directory from `blob` without touching
/// local file headers scattered across the archive payload.
///
/// Returns `None` if the archive uses an uncommon encoding (e.g. non-UTF-8
/// CP437 filenames) so the caller can fall back to `zip::ZipArchive`.
fn parse_central_directory_entries(blob: &[u8]) -> Option<Vec<CentralDirEntry<'_>>> {
    const EOCD_SIG: u32 = 0x0605_4b50;
    const ZIP64_LOCATOR_SIG: u32 = 0x0706_4b50;
    const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;
    const CD_ENTRY_SIG: u32 = 0x0201_4b50;
    const EOCD_MIN_LEN: usize = 22;
    const MAX_COMMENT_LEN: usize = 0xFFFF;

    if blob.len() < EOCD_MIN_LEN {
        return None;
    }
    let min_pos = blob.len().saturating_sub(EOCD_MIN_LEN + MAX_COMMENT_LEN);
    let mut eocd_pos = None;
    for pos in (min_pos..=blob.len() - EOCD_MIN_LEN).rev() {
        if read_u32_le(blob, pos) == Some(EOCD_SIG) {
            let comment_len = usize::from(read_u16_le(blob, pos + 20)?);
            if pos + EOCD_MIN_LEN + comment_len == blob.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd_pos = eocd_pos?;

    let mut total_entries = u64::from(read_u16_le(blob, eocd_pos + 10)?);
    let mut cd_size = u64::from(read_u32_le(blob, eocd_pos + 12)?);
    let mut cd_offset = u64::from(read_u32_le(blob, eocd_pos + 16)?);
    let mut cd_end_marker = eocd_pos as u64;

    if eocd_pos >= 20 && read_u32_le(blob, eocd_pos - 20) == Some(ZIP64_LOCATOR_SIG) {
        let loc_pos = eocd_pos - 20;
        let z64_off = usize::try_from(read_u64_le(blob, loc_pos + 8)?).ok()?;
        if read_u32_le(blob, z64_off) != Some(ZIP64_EOCD_SIG) {
            return None;
        }
        if total_entries == 0xFFFF {
            total_entries = read_u64_le(blob, z64_off + 32)?;
        }
        if cd_size == 0xFFFF_FFFF {
            cd_size = read_u64_le(blob, z64_off + 40)?;
        }
        if cd_offset == 0xFFFF_FFFF {
            cd_offset = read_u64_le(blob, z64_off + 48)?;
        }
        cd_end_marker = z64_off as u64;
    }

    let entry_count = usize::try_from(total_entries).ok()?;
    if entry_count > MAX_INDEX_ENTRIES {
        return None;
    }
    let base_offset = cd_end_marker.checked_sub(cd_offset.checked_add(cd_size)?)?;
    let mut pos = usize::try_from(base_offset.checked_add(cd_offset)?).ok()?;
    let cd_end = pos.checked_add(usize::try_from(cd_size).ok()?)?;
    if cd_end > blob.len() {
        return None;
    }

    let mut out = Vec::with_capacity(entry_count);
    for _ in 0..entry_count {
        if pos + 46 > cd_end || read_u32_le(blob, pos) != Some(CD_ENTRY_SIG) {
            return None;
        }
        let version_made_by = read_u16_le(blob, pos + 4)?;
        let flags = read_u16_le(blob, pos + 8)?;
        let compression = read_u16_le(blob, pos + 10)?;
        let expected_crc32 = read_u32_le(blob, pos + 16)?;
        let mut compressed_size = u64::from(read_u32_le(blob, pos + 20)?);
        let mut size = u64::from(read_u32_le(blob, pos + 24)?);
        let name_len = usize::from(read_u16_le(blob, pos + 28)?);
        let extra_len = usize::from(read_u16_le(blob, pos + 30)?);
        let comment_len = usize::from(read_u16_le(blob, pos + 32)?);
        let external_attr = read_u32_le(blob, pos + 38)?;
        let mut rel_local_off = u64::from(read_u32_le(blob, pos + 42)?);

        let name_start = pos + 46;
        let name_end = name_start.checked_add(name_len)?;
        let extra_end = name_end.checked_add(extra_len)?;
        let next_pos = extra_end.checked_add(comment_len)?;
        if next_pos > cd_end {
            return None;
        }
        let name = core::str::from_utf8(blob.get(name_start..name_end)?).ok()?;

        if size == 0xFFFF_FFFF || compressed_size == 0xFFFF_FFFF || rel_local_off == 0xFFFF_FFFF {
            let mut ep = name_end;
            while ep + 4 <= extra_end {
                let id = read_u16_le(blob, ep)?;
                let sz = usize::from(read_u16_le(blob, ep + 2)?);
                let field_start = ep + 4;
                let field_end = field_start.checked_add(sz)?;
                if field_end > extra_end {
                    return None;
                }
                if id == 0x0001 {
                    let mut fp = field_start;
                    if size == 0xFFFF_FFFF {
                        if fp + 8 > field_end {
                            return None;
                        }
                        size = read_u64_le(blob, fp)?;
                        fp += 8;
                    }
                    if compressed_size == 0xFFFF_FFFF {
                        if fp + 8 > field_end {
                            return None;
                        }
                        compressed_size = read_u64_le(blob, fp)?;
                        fp += 8;
                    }
                    if rel_local_off == 0xFFFF_FFFF {
                        if fp + 8 > field_end {
                            return None;
                        }
                        rel_local_off = read_u64_le(blob, fp)?;
                    }
                    break;
                }
                ep = field_end;
            }
        }

        let host_os = version_made_by >> 8;
        let unix_mode = if host_os == 3 || host_os == 19 {
            Some(external_attr >> 16)
        } else {
            None
        };
        let is_dir = name.ends_with('/') || name.ends_with('\\');
        let local_header_offset = base_offset.checked_add(rel_local_off)?;
        // Stored (method 0), unencrypted (bit 0 clear), bounded size.
        let is_stored = !is_dir
            && compression == 0
            && (flags & 0x1) == 0
            && size <= MAX_ARCHIVE_ENTRY_BYTES
            && compressed_size == size;

        out.push(CentralDirEntry {
            name,
            is_dir,
            size,
            compressed_size,
            expected_crc32,
            unix_mode,
            is_stored,
            local_header_offset,
        });
        pos = next_pos;
    }

    Some(out)
}

/// Computes the byte slice of a `Stored` entry lazily from its local file
/// header at `info.local_header_offset`, touching only that single header page.
#[inline]
fn resolve_stored_payload<'a>(
    blob: &'a [u8],
    info: &IndexedZipEntry,
) -> Result<&'a [u8], &'static str> {
    const LOCAL_HEADER_SIG: u32 = 0x0403_4b50;
    let off = usize::try_from(info.local_header_offset)
        .map_err(|_| "invalid Zip archive: Invalid local file header")?;
    if read_u32_le(blob, off) != Some(LOCAL_HEADER_SIG) {
        return Err("invalid Zip archive: Invalid local file header");
    }
    let name_len = usize::from(
        read_u16_le(blob, off + 26).ok_or("invalid Zip archive: Invalid local file header")?,
    );
    let extra_len = usize::from(
        read_u16_le(blob, off + 28).ok_or("invalid Zip archive: Invalid local file header")?,
    );
    let start = off
        .checked_add(30)
        .and_then(|v| v.checked_add(name_len))
        .and_then(|v| v.checked_add(extra_len))
        .ok_or("invalid Zip archive: Invalid local file header")?;
    let byte_len =
        usize::try_from(info.size).map_err(|_| "invalid Zip archive: Invalid local file header")?;
    let end = start
        .checked_add(byte_len)
        .ok_or("invalid Zip archive: Invalid local file header")?;
    blob.get(start..end)
        .ok_or("invalid Zip archive: Invalid local file header")
}

/// Lock-free central-directory index built once per [`EmbeddedArchive`].
struct EmbeddedArchiveIndex {
    entries: HashMap<Box<str>, IndexedZipEntry>,
    dir_modules: HashMap<Box<str>, HashMap<Box<str>, IndexedZipEntry>>,
    dir_children: HashMap<Box<str>, Vec<Box<str>>>,
    dir_beam_stems: HashMap<Box<str>, Vec<Box<str>>>,
    lib_ebin_apps: Vec<Box<str>>,
    crc_states: Box<[AtomicU8]>,
}

impl EmbeddedArchiveIndex {
    fn from_zip(zip: &mut CachedArchive, blob: &[u8]) -> Result<Self, CachedEmbeddedArchiveError> {
        let len = zip.len();
        if len > MAX_INDEX_ENTRIES {
            return Err(CachedEmbeddedArchiveError::layout(
                RuntimeArchiveError::InvalidZip(format!(
                    "archive exceeds the {MAX_INDEX_ENTRIES} entry limit"
                )),
            ));
        }
        if let Some(cd_entries) = parse_central_directory_entries(blob)
            && cd_entries.len() == len
        {
            return Self::from_cd_entries(&cd_entries);
        }
        Self::from_zip_fallback(zip, blob)
    }

    fn from_cd_entries(
        cd_entries: &[CentralDirEntry<'_>],
    ) -> Result<Self, CachedEmbeddedArchiveError> {
        let mut path_budget = MAX_INDEX_PATH_BYTES;
        let mut entries: HashMap<Box<str>, IndexedZipEntry> =
            HashMap::with_capacity(cd_entries.len());
        let mut dir_modules: HashMap<Box<str>, HashMap<Box<str>, IndexedZipEntry>> = HashMap::new();
        let mut dir_children_sets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut dir_stems_map: HashMap<String, Vec<Box<str>>> = HashMap::new();
        let mut apps = BTreeSet::new();
        let mut next_crc_slot: u32 = 0;

        for entry in cd_entries {
            let name = entry.name;
            let is_dir = entry.is_dir;
            let path = name.strip_suffix('/').unwrap_or(name);
            let mut depth = 0;
            if path.contains(['\\', '\0'])
                || path.split('/').any(|part| {
                    depth += 1;
                    depth > MAX_INDEX_PATH_COMPONENTS || matches!(part, "" | "." | "..")
                })
            {
                return Err(CachedEmbeddedArchiveError::layout(
                    RuntimeArchiveError::InvalidPath(name.to_owned()),
                ));
            }
            path_budget = path_budget.checked_sub(path.len() * depth).ok_or_else(|| {
                CachedEmbeddedArchiveError::layout(RuntimeArchiveError::InvalidZip(
                    "archive exceeds the 64 MiB index path budget".to_owned(),
                ))
            })?;
            if let Some(previous) = entries.get(path) {
                let error = if previous.is_dir == is_dir {
                    RuntimeArchiveError::DuplicatePath(name.to_owned())
                } else {
                    RuntimeArchiveError::InvalidPath(path.to_owned())
                };
                return Err(CachedEmbeddedArchiveError::layout(error));
            }
            if !is_dir && dir_children_sets.contains_key(path) {
                return Err(CachedEmbeddedArchiveError::layout(
                    RuntimeArchiveError::InvalidPath(path.to_owned()),
                ));
            }
            let size = if is_dir { 0 } else { entry.size };
            let (type_bits, default_permissions) = if is_dir {
                (0o040000, 0o755)
            } else {
                (0o100000, 0o644)
            };
            let unix_mode = entry.unix_mode.unwrap_or(default_permissions);
            let unix_type = unix_mode & 0o170000;
            if unix_type != 0 && unix_type != type_bits {
                return Err(CachedEmbeddedArchiveError::layout(
                    RuntimeArchiveError::NonRegularFile(name.to_owned()),
                ));
            }
            let mode = type_bits | (unix_mode & 0o777);
            let is_stored = entry.is_stored && entry.compressed_size == size;
            let crc_slot = if is_stored {
                let s = next_crc_slot;
                next_crc_slot = next_crc_slot.saturating_add(1);
                s
            } else {
                0
            };
            let info = IndexedZipEntry {
                size,
                mode,
                expected_crc32: entry.expected_crc32,
                crc_slot,
                local_header_offset: entry.local_header_offset,
                is_dir,
                is_stored,
            };
            Self::insert_indexed_entry(
                name,
                path,
                is_dir,
                info,
                &mut entries,
                &mut dir_modules,
                &mut dir_children_sets,
                &mut dir_stems_map,
                &mut apps,
            )?;
        }

        Ok(Self::finish_index(
            entries,
            dir_modules,
            dir_children_sets,
            dir_stems_map,
            apps,
            next_crc_slot,
        ))
    }

    fn from_zip_fallback(
        zip: &mut CachedArchive,
        blob: &[u8],
    ) -> Result<Self, CachedEmbeddedArchiveError> {
        let len = zip.len();
        let mut path_budget = MAX_INDEX_PATH_BYTES;
        let mut entries: HashMap<Box<str>, IndexedZipEntry> = HashMap::with_capacity(len);
        let mut dir_modules: HashMap<Box<str>, HashMap<Box<str>, IndexedZipEntry>> = HashMap::new();
        let mut dir_children_sets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut dir_stems_map: HashMap<String, Vec<Box<str>>> = HashMap::new();
        let mut apps = BTreeSet::new();
        let mut next_crc_slot: u32 = 0;

        for i in 0..len {
            let file = zip.by_index_raw(i).map_err(cached_archive_error)?;
            let name = file.name();
            let is_dir = file.is_dir();
            let path = name.strip_suffix('/').unwrap_or(name);
            let mut depth = 0;
            if path.contains(['\\', '\0'])
                || path.split('/').any(|part| {
                    depth += 1;
                    depth > MAX_INDEX_PATH_COMPONENTS || matches!(part, "" | "." | "..")
                })
            {
                return Err(CachedEmbeddedArchiveError::layout(
                    RuntimeArchiveError::InvalidPath(name.to_owned()),
                ));
            }
            path_budget = path_budget.checked_sub(path.len() * depth).ok_or_else(|| {
                CachedEmbeddedArchiveError::layout(RuntimeArchiveError::InvalidZip(
                    "archive exceeds the 64 MiB index path budget".to_owned(),
                ))
            })?;
            if let Some(previous) = entries.get(path) {
                let error = if previous.is_dir == is_dir {
                    RuntimeArchiveError::DuplicatePath(name.to_owned())
                } else {
                    RuntimeArchiveError::InvalidPath(path.to_owned())
                };
                return Err(CachedEmbeddedArchiveError::layout(error));
            }
            if !is_dir && dir_children_sets.contains_key(path) {
                return Err(CachedEmbeddedArchiveError::layout(
                    RuntimeArchiveError::InvalidPath(path.to_owned()),
                ));
            }
            let size = if is_dir { 0 } else { file.size() };
            let compressed_size = file.compressed_size();
            let expected_crc32 = file.crc32();
            let (type_bits, default_permissions) = if is_dir {
                (0o040000, 0o755)
            } else {
                (0o100000, 0o644)
            };
            let unix_mode = file.unix_mode().unwrap_or(default_permissions);
            let unix_type = unix_mode & 0o170000;
            if unix_type != 0 && unix_type != type_bits {
                return Err(CachedEmbeddedArchiveError::layout(
                    RuntimeArchiveError::NonRegularFile(name.to_owned()),
                ));
            }
            let mode = type_bits | (unix_mode & 0o777);
            let local_header_offset = file.header_start();
            let is_stored = !is_dir
                && file.compression() == zip::CompressionMethod::Stored
                && size <= MAX_ARCHIVE_ENTRY_BYTES
                && compressed_size == size
                && usize::try_from(file.data_start())
                    .ok()
                    .and_then(|start| start.checked_add(usize::try_from(size).ok()?))
                    .is_some_and(|end| end <= blob.len());
            let crc_slot = if is_stored {
                let s = next_crc_slot;
                next_crc_slot = next_crc_slot.saturating_add(1);
                s
            } else {
                0
            };
            let info = IndexedZipEntry {
                size,
                mode,
                expected_crc32,
                crc_slot,
                local_header_offset,
                is_dir,
                is_stored,
            };
            Self::insert_indexed_entry(
                name,
                path,
                is_dir,
                info,
                &mut entries,
                &mut dir_modules,
                &mut dir_children_sets,
                &mut dir_stems_map,
                &mut apps,
            )?;
        }

        Ok(Self::finish_index(
            entries,
            dir_modules,
            dir_children_sets,
            dir_stems_map,
            apps,
            next_crc_slot,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_indexed_entry(
        name: &str,
        path: &str,
        is_dir: bool,
        info: IndexedZipEntry,
        entries: &mut HashMap<Box<str>, IndexedZipEntry>,
        dir_modules: &mut HashMap<Box<str>, HashMap<Box<str>, IndexedZipEntry>>,
        dir_children_sets: &mut BTreeMap<String, BTreeSet<String>>,
        dir_stems_map: &mut HashMap<String, Vec<Box<str>>>,
        apps: &mut BTreeSet<String>,
    ) -> Result<(), CachedEmbeddedArchiveError> {
        if is_dir {
            dir_children_sets.entry(path.to_owned()).or_default();
        }
        let mut parent = String::new();
        for part in path.split('/') {
            if entries
                .get(parent.as_str())
                .is_some_and(|entry| !entry.is_dir)
            {
                return Err(CachedEmbeddedArchiveError::layout(
                    RuntimeArchiveError::InvalidPath(parent),
                ));
            }
            dir_children_sets
                .entry(parent.clone())
                .or_default()
                .insert(part.to_owned());
            if !parent.is_empty() {
                parent.push('/');
            }
            parent.push_str(part);
        }
        entries.insert(path.into(), info);

        if !is_dir {
            let (parent_dir, file_name) = match name.rsplit_once('/') {
                Some((d, f)) => (d, f),
                None => ("", name),
            };
            if let Some(stem) = file_name.strip_suffix(".beam")
                && !stem.is_empty()
            {
                dir_modules
                    .entry(parent_dir.into())
                    .or_default()
                    .insert(stem.into(), info);
                dir_stems_map
                    .entry(parent_dir.to_owned())
                    .or_default()
                    .push(stem.into());
            }
        }

        let mut parts = name.split('/');
        if parts.next() == Some("lib")
            && let Some(app) = parts.next()
            && parts.next() == Some("ebin")
            && parts.next().is_some()
        {
            apps.insert(app.to_owned());
        }
        Ok(())
    }

    fn finish_index(
        entries: HashMap<Box<str>, IndexedZipEntry>,
        dir_modules: HashMap<Box<str>, HashMap<Box<str>, IndexedZipEntry>>,
        dir_children_sets: BTreeMap<String, BTreeSet<String>>,
        dir_stems_map: HashMap<String, Vec<Box<str>>>,
        apps: BTreeSet<String>,
        next_crc_slot: u32,
    ) -> Self {
        let dir_children = dir_children_sets
            .into_iter()
            .map(|(k, set)| {
                (
                    k.into_boxed_str(),
                    set.into_iter().map(String::into_boxed_str).collect(),
                )
            })
            .collect();
        let dir_beam_stems = dir_stems_map
            .into_iter()
            .map(|(k, mut v)| {
                v.sort_unstable();
                (k.into_boxed_str(), v)
            })
            .collect();
        let lib_ebin_apps = apps.into_iter().map(String::into_boxed_str).collect();
        let crc_states = (0..next_crc_slot as usize)
            .map(|_| AtomicU8::new(STORED_CRC_UNCHECKED))
            .collect::<Vec<_>>()
            .into_boxed_slice();

        Self {
            entries,
            dir_modules,
            dir_children,
            dir_beam_stems,
            lib_ebin_apps,
            crc_states,
        }
    }

    #[inline]
    fn lookup_module(&self, rel_trimmed: &str, module: &str) -> Option<&IndexedZipEntry> {
        if module.is_empty() || module.starts_with('/') || module.contains('\\') {
            return None;
        }
        if let Some((sub_dir, base_mod)) = module.rsplit_once('/') {
            if base_mod.is_empty()
                || sub_dir
                    .split('/')
                    .any(|seg| seg.is_empty() || seg == "." || seg == "..")
            {
                return None;
            }
            let full_dir = if rel_trimmed.is_empty() {
                Cow::Borrowed(sub_dir)
            } else {
                Cow::Owned(format!("{rel_trimmed}/{sub_dir}"))
            };
            self.dir_modules.get(full_dir.as_ref())?.get(base_mod)
        } else {
            self.dir_modules.get(rel_trimmed)?.get(module)
        }
    }

    #[inline]
    fn verify_stored_slice<'a>(
        &self,
        blob: &'a [u8],
        info: &IndexedZipEntry,
    ) -> Option<Result<&'a [u8], &'static str>> {
        if !info.is_stored {
            return None;
        }
        let slice = match resolve_stored_payload(blob, info) {
            Ok(slice) => slice,
            Err(err) => return Some(Err(err)),
        };
        let Some(slot) = self.crc_states.get(info.crc_slot as usize) else {
            return Some(Err("invalid Zip archive: Invalid checksum"));
        };
        match slot.load(Ordering::Acquire) {
            STORED_CRC_VERIFIED => return Some(Ok(slice)),
            STORED_CRC_BAD => return Some(Err("invalid Zip archive: Invalid checksum")),
            _ => {}
        }
        let mut crc = flate2::Crc::new();
        crc.update(slice);
        if crc.sum() == info.expected_crc32 {
            slot.store(STORED_CRC_VERIFIED, Ordering::Release);
            Some(Ok(slice))
        } else {
            slot.store(STORED_CRC_BAD, Ordering::Release);
            Some(Err("invalid Zip archive: Invalid checksum"))
        }
    }
}

/// An immutable file tree served from a synthetic runtime root.
///
/// Cheap to clone (the blob and the parsed central directory are held behind
/// [`Arc`]s). OTP, Elixir, and assembled applications all use this type; only
/// their virtual roots and archive layouts differ.
#[derive(Clone)]
pub struct EmbeddedArchive {
    /// The virtual root this archive answers to. A path is "owned" by this
    /// archive only when it lives under this prefix; the prefix is stripped to
    /// form the in-archive entry key.
    root: Arc<str>,
    /// The ZIP blob: entries keyed by path relative to `root`.
    blob: Arc<std::borrow::Cow<'static, [u8]>>,
    /// SHA-256 of the exact compressed blob, computed at most once across all
    /// clones.
    sha256: Arc<OnceLock<[u8; 32]>>,
    /// The ZIP central directory, parsed once and shared across clones.
    ///
    /// Entry reads hold the pool mutex only for checkout and return. Each
    /// checked-out reader inflates independently. Parse failures are cached too.
    archive: Arc<OnceLock<Result<Mutex<CachedArchivePool>, CachedEmbeddedArchiveError>>>,
    /// Lock-free lookup index populated alongside [`Self::archive`].
    index: Arc<OnceLock<Result<EmbeddedArchiveIndex, CachedEmbeddedArchiveError>>>,
    /// Runtime layout validation is shared by every clone of this handle.
    runtime_validation: Arc<OnceLock<Result<(), RuntimeArchiveError>>>,
    /// Per-archive source parse count for regression tests.
    /// Clones share this counter exactly as they share [`Self::archive`].
    #[cfg(test)]
    parse_count: Arc<AtomicUsize>,
    #[cfg(test)]
    poisoned: Arc<AtomicBool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedEmbeddedArchiveError {
    kind: ModuleReadErrorKind,
    layout: RuntimeArchiveError,
}

impl CachedEmbeddedArchiveError {
    fn layout(layout: RuntimeArchiveError) -> Self {
        Self {
            kind: ModuleReadErrorKind::InvalidArchive,
            layout,
        }
    }

    fn into_detail(self) -> String {
        match self.layout {
            RuntimeArchiveError::InvalidZip(detail) => detail,
            error => error.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CachedEmbeddedArchiveAccessError {
    Archive(CachedEmbeddedArchiveError),
    Poisoned,
}

/// Failure to access the shared parsed archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParsedEmbeddedArchiveError {
    /// The ZIP parse or common file-tree admission failed.
    Unreadable(RuntimeArchiveError),
    /// The cached reader mutex was poisoned.
    Poisoned,
}

fn parsed_archive_error(error: CachedEmbeddedArchiveAccessError) -> ParsedEmbeddedArchiveError {
    match error {
        CachedEmbeddedArchiveAccessError::Archive(error) => {
            ParsedEmbeddedArchiveError::Unreadable(error.layout)
        }
        CachedEmbeddedArchiveAccessError::Poisoned => ParsedEmbeddedArchiveError::Poisoned,
    }
}

fn cached_archive_error(error: zip::result::ZipError) -> CachedEmbeddedArchiveError {
    let kind = match &error {
        zip::result::ZipError::Io(error) => ModuleReadErrorKind::Io(error.kind()),
        zip::result::ZipError::InvalidArchive(_) => ModuleReadErrorKind::InvalidArchive,
        zip::result::ZipError::UnsupportedArchive(_) => ModuleReadErrorKind::UnsupportedArchive,
        zip::result::ZipError::FileNotFound => ModuleReadErrorKind::InvalidArchive,
    };
    CachedEmbeddedArchiveError {
        kind,
        layout: RuntimeArchiveError::InvalidZip(error.to_string()),
    }
}

impl std::fmt::Debug for EmbeddedArchive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbeddedArchive")
            .field("root", &self.root)
            .field("blob_len", &self.blob.len())
            .finish()
    }
}

impl PartialEq for EmbeddedArchive {
    /// Identity comparison: two handles are equal when they name the same root
    /// and share the same blob `Arc` allocation. The blob is immutable, so
    /// pointer identity is the meaningful equality and avoids comparing tens of
    /// megabytes. Clones of one handle compare equal; distinct allocations
    /// carrying the same bytes compare unequal. That fits both the standard
    /// embedded bundles (one handle built once, shared by cloning) and
    /// coexisting host-constructed archives, which are distinct handles even
    /// over identical bytes.
    fn eq(&self, other: &Self) -> bool {
        self.root == other.root && Arc::ptr_eq(&self.blob, &other.blob)
    }
}

impl Eq for EmbeddedArchive {}

impl EmbeddedArchive {
    /// Build an archive handle from ZIP bytes and a virtual root.
    ///
    /// The first lookup admits up to 100,000 ZIP entries with normalized
    /// relative paths of up to 64 components and a 64 MiB path-index budget.
    /// It rejects duplicate paths, file and directory conflicts, and entries
    /// whose kind is neither a regular file nor a directory. Typed module
    /// resolution reports admission errors. Optional file and directory
    /// lookups return no result for a rejected archive.
    ///
    /// Both embedded byte slices and owned byte vectors are supported.
    pub fn from_zip_bytes(
        bytes: impl Into<std::borrow::Cow<'static, [u8]>>,
        root: impl Into<Arc<str>>,
    ) -> Self {
        Self {
            root: root.into(),
            blob: Arc::new(bytes.into()),
            sha256: Arc::new(OnceLock::new()),
            archive: Arc::new(OnceLock::new()),
            index: Arc::new(OnceLock::new()),
            runtime_validation: Arc::new(OnceLock::new()),
            #[cfg(test)]
            parse_count: Arc::new(AtomicUsize::new(0)),
            #[cfg(test)]
            poisoned: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Build an archive under `root` holding `files`, each a path relative to
    /// `root` and its bytes. The entries are stored uncompressed; this suits
    /// a handful of small modules assembled at runtime.
    ///
    /// # Panics
    ///
    /// Panics if writing to the in-memory archive fails, which happens only
    /// for an entry name the ZIP format cannot hold.
    #[must_use]
    pub fn from_files(root: impl Into<Arc<str>>, files: &[(&str, &[u8])]) -> Self {
        use std::io::Write as _;
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (path, bytes) in files {
            zip.start_file(*path, options)
                .and_then(|()| zip.write_all(bytes).map_err(Into::into))
                .expect("an in-memory ZIP accepts every entry");
        }
        let bytes = zip
            .finish()
            .expect("an in-memory ZIP finishes")
            .into_inner();
        Self::from_zip_bytes(bytes, root)
    }

    /// Build an archive handle whose SHA-256 was computed when the blob was built.
    ///
    /// `sha256` must be the digest of exactly `bytes`; the handle reports it
    /// without hashing the blob. A build script that writes the archive writes
    /// the digest beside it.
    pub fn from_zip_bytes_with_sha256(
        bytes: impl Into<std::borrow::Cow<'static, [u8]>>,
        root: impl Into<Arc<str>>,
        sha256: [u8; 32],
    ) -> Self {
        Self {
            sha256: Arc::new(OnceLock::from(sha256)),
            ..Self::from_zip_bytes(bytes, root)
        }
    }

    /// The virtual root this archive answers to.
    pub fn root(&self) -> &str {
        &self.root
    }

    fn parse_source_archive(&self) -> Result<CachedArchive, CachedEmbeddedArchiveError> {
        #[cfg(test)]
        self.parse_count.fetch_add(1, Ordering::Relaxed);
        let cursor = Cursor::new(BlobBytes(Arc::clone(&self.blob)));
        zip::ZipArchive::new(cursor).map_err(cached_archive_error)
    }

    /// Parse the immutable source bytes independently of the shared cache.
    ///
    /// Runtime validation uses this only to preserve its prior independence if
    /// the shared parsed reader has been poisoned.
    pub(crate) fn reparse_source_archive(&self) -> Result<CachedArchive, String> {
        self.parse_source_archive()
            .map_err(|error| error.into_detail())
    }

    fn archive_cell(&self) -> &Result<Mutex<CachedArchivePool>, CachedEmbeddedArchiveError> {
        self.archive
            .get_or_init(|| match self.parse_source_archive() {
                Ok(mut primary) => {
                    match EmbeddedArchiveIndex::from_zip(&mut primary, self.blob.as_ref().as_ref())
                    {
                        Ok(idx) => {
                            let _ = self.index.set(Ok(idx));
                            Ok(Mutex::new(CachedArchivePool {
                                primary,
                                idle: Vec::new(),
                            }))
                        }
                        Err(error) => {
                            let _ = self.index.set(Err(error.clone()));
                            Err(error)
                        }
                    }
                }
                Err(error) => {
                    let _ = self.index.set(Err(error.clone()));
                    Err(error)
                }
            })
    }

    #[inline]
    fn ensure_index(&self) -> &Result<EmbeddedArchiveIndex, CachedEmbeddedArchiveError> {
        if let Some(res) = self.index.get() {
            return res;
        }
        let _ = self.archive_cell();
        self.index.get().expect("archive_cell initializes index")
    }

    fn archive_pool(&self) -> Result<&Mutex<CachedArchivePool>, CachedEmbeddedArchiveAccessError> {
        self.archive_cell()
            .as_ref()
            .map_err(|error| CachedEmbeddedArchiveAccessError::Archive(error.clone()))
    }

    fn checkout_archive(&self) -> Result<ArchiveReader<'_>, CachedEmbeddedArchiveAccessError> {
        let pool = self.archive_pool()?;
        let archive = {
            let mut guard = pool
                .lock()
                .map_err(|_| CachedEmbeddedArchiveAccessError::Poisoned)?;
            // zip 0.6 shares central-directory metadata in an Arc. Keep a
            // template for pool growth; sequential reads reuse the first clone.
            guard.idle.pop().unwrap_or_else(|| guard.primary.clone())
        };
        Ok(ArchiveReader {
            pool,
            archive: Some(archive),
        })
    }

    /// Run `f` using an independent reader without holding the pool lock.
    fn with_archive<R>(&self, f: impl FnOnce(&mut CachedArchive) -> Option<R>) -> Option<R> {
        let mut reader = self.checkout_archive().ok()?;
        f(&mut reader)
    }

    /// Traverse the primary reader without cloning it. Runtime validation uses
    /// this once, before installing paths; subsequent calls use its cached result.
    pub(crate) fn with_parsed_archive<R>(
        &self,
        f: impl FnOnce(&mut CachedArchive) -> R,
    ) -> Result<R, ParsedEmbeddedArchiveError> {
        let pool = self.archive_pool().map_err(parsed_archive_error)?;
        let mut guard = pool
            .lock()
            .map_err(|_| ParsedEmbeddedArchiveError::Poisoned)?;
        Ok(f(&mut guard.primary))
    }

    pub(super) fn runtime_validation_cached(&self) -> bool {
        self.runtime_validation.get().is_some()
    }

    pub(crate) fn validate_runtime(&self) -> Result<(), RuntimeArchiveError> {
        self.runtime_validation
            .get_or_init(|| crate::runtime_bundle::validate_runtime_archive(self))
            .clone()
    }

    #[cfg(test)]
    pub(crate) fn parse_count(&self) -> usize {
        self.parse_count.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn poison_archive_reader(&self) {
        let archive = self
            .archive_cell()
            .as_ref()
            .expect("test archive must parse before poisoning");
        self.poisoned.store(true, Ordering::Release);
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let _guard = archive.lock().expect("test archive lock");
                    panic!("poison embedded archive reader for regression test");
                })
                .join()
                .expect_err("poisoning thread must panic");
        });
    }

    /// Number of bytes in the embedded (compressed) blob.
    pub fn blob_len(&self) -> usize {
        self.blob.len()
    }

    /// The archive's SHA-256 identity as lowercase hex.
    ///
    /// For [`Self::from_zip_bytes`] this is computed over the exact compressed
    /// archive bytes. [`Self::from_zip_bytes_with_sha256`] records a digest
    /// supplied by its caller instead of hashing; the identity promise
    /// belongs to that constructor's contract. Generated build provenance and
    /// `dreamvm doctor` use the same digest so a copied executable can verify
    /// which archive it carries.
    pub fn sha256(&self) -> String {
        hex_lowercase(&self.sha256_bytes())
    }

    /// SHA-256 of the exact compressed archive bytes in canonical byte form.
    pub(crate) fn sha256_bytes(&self) -> [u8; 32] {
        *self
            .sha256
            .get_or_init(|| Sha256::digest(self.blob.as_ref().as_ref()).into())
    }

    /// Read the `.beam` bytes for `module` under the virtual code-path entry
    /// `dir`, borrowing directly from the archive slice when stored uncompressed.
    ///
    /// `None` covers every miss the typed resolver reports: `dir` not under
    /// this archive's root, an absent entry, and also an unreadable archive,
    /// a failed checksum, or a poisoned shared reader. This convenience API
    /// does not distinguish absent entries from unusable bytes.
    pub fn read_module_cow<'a>(&'a self, dir: &Path, module: &str) -> Option<Cow<'a, [u8]>> {
        self.resolve_module_cow(dir, module).ok().flatten()
    }

    /// Read the `.beam` bytes for `module` under the virtual code-path entry
    /// `dir`, or `None` per [`Self::read_module_cow`] (absent entries and read
    /// failures both erase to `None`).
    ///
    /// `dir` is a code-path entry such as
    /// `<EMBEDDED_OTP_ROOT>/lib/kernel-11.0.1/ebin`; the in-archive entry is
    /// `lib/kernel-11.0.1/ebin/<module>.beam`.
    pub fn read_module_bytes(&self, dir: &Path, module: &str) -> Option<Vec<u8>> {
        self.read_module_cow(dir, module).map(Cow::into_owned)
    }

    /// Zero-copy module resolution borrowing `Stored` entries directly from `self.blob`.
    pub(crate) fn resolve_module_cow<'a>(
        &'a self,
        dir: &Path,
        module: &str,
    ) -> Result<Option<Cow<'a, [u8]>>, ModuleReadError> {
        let Some(rel) = self.strip_root_cow(dir) else {
            return Ok(None);
        };
        let rel = rel.trim_end_matches('/');
        let entry_name = || {
            if rel.is_empty() {
                format!("{module}.beam")
            } else {
                format!("{rel}/{module}.beam")
            }
        };
        #[cfg(test)]
        if self.poisoned.load(Ordering::Acquire) {
            return Err(ModuleReadError::unavailable(
                ModuleSourceKind::EmbeddedArchive,
                Path::new(self.root.as_ref()),
                Some(entry_name()),
                "shared archive reader lock is poisoned",
            ));
        }

        let idx = self
            .ensure_index()
            .as_ref()
            .map_err(|error| ModuleReadError {
                source_kind: ModuleSourceKind::EmbeddedArchive,
                path: PathBuf::from(self.root.as_ref()),
                entry: Some(entry_name()),
                kind: error.kind,
                detail: error.clone().into_detail(),
            })?;
        let Some(info) = idx.lookup_module(rel, module) else {
            return Ok(None);
        };
        if let Some(verified) = idx.verify_stored_slice(self.blob.as_ref().as_ref(), info) {
            let slice = verified.map_err(|detail| ModuleReadError {
                source_kind: ModuleSourceKind::EmbeddedArchive,
                path: PathBuf::from(self.root.as_ref()),
                entry: Some(entry_name()),
                kind: ModuleReadErrorKind::InvalidArchive,
                detail: detail.to_owned(),
            })?;
            tracing::trace!(
                target: "dreamvm_code_server::load",
                module,
                entry = entry_name(),
                compression = "stored",
                compressed_bytes = info.size,
                uncompressed_bytes = info.size,
                entry_read_us = 0u128,
                "embedded module read (zero-copy slice)"
            );
            return Ok(Some(Cow::Borrowed(slice)));
        }

        self.inflate_module_entry(module, entry_name())
            .map(|opt| opt.map(Cow::Owned))
    }

    fn inflate_module_entry(
        &self,
        module: &str,
        entry: String,
    ) -> Result<Option<Vec<u8>>, ModuleReadError> {
        let source = Path::new(self.root.as_ref());
        let mut archive = self.checkout_archive().map_err(|error| match error {
            CachedEmbeddedArchiveAccessError::Archive(error) => ModuleReadError {
                source_kind: ModuleSourceKind::EmbeddedArchive,
                path: source.to_path_buf(),
                entry: Some(entry.clone()),
                kind: error.kind,
                detail: error.into_detail(),
            },
            CachedEmbeddedArchiveAccessError::Poisoned => ModuleReadError::unavailable(
                ModuleSourceKind::EmbeddedArchive,
                source,
                Some(entry.clone()),
                "shared archive reader lock is poisoned",
            ),
        })?;
        let mut file = match archive.by_name(&entry) {
            Ok(file) => file,
            Err(zip::result::ZipError::FileNotFound) => return Ok(None),
            Err(error) => {
                return Err(ModuleReadError::archive(
                    ModuleSourceKind::EmbeddedArchive,
                    source,
                    Some(entry),
                    error,
                ));
            }
        };
        let compression = if file.compression() == zip::CompressionMethod::Stored {
            "stored"
        } else if file.compression() == zip::CompressionMethod::Deflated {
            "deflated"
        } else {
            "other"
        };
        let compressed_bytes = file.compressed_size();
        let uncompressed_bytes = file.size();
        let timed = tracing::enabled!(
            target: "dreamvm_code_server::load",
            tracing::Level::TRACE
        );
        let read_started = timed.then(std::time::Instant::now);
        let size = file.size();
        let bytes = read_archive_entry(&mut file, size).map_err(|error| {
            ModuleReadError::archive_entry_read(
                ModuleSourceKind::EmbeddedArchive,
                source,
                Some(entry.clone()),
                &error,
            )
        })?;
        if let Some(read_started) = read_started {
            tracing::trace!(
                target: "dreamvm_code_server::load",
                module,
                entry,
                compression,
                compressed_bytes,
                uncompressed_bytes,
                entry_read_us = read_started.elapsed().as_micros(),
                "embedded module read"
            );
        }
        Ok(Some(bytes))
    }

    /// Typed module read used by archive regression tests.
    #[cfg(test)]
    pub(crate) fn resolve_module_bytes(
        &self,
        dir: &Path,
        module: &str,
    ) -> Result<Option<Vec<u8>>, ModuleReadError> {
        self.resolve_module_cow(dir, module)
            .map(|opt| opt.map(Cow::into_owned))
    }

    /// Whether `<dir>/<module>.beam` exists in the embedded set, answered
    /// lock-free in `O(1)` from the parsed central-directory index.
    pub fn contains_module(&self, dir: &Path, module: &str) -> bool {
        let Some(rel) = self.strip_root_cow(dir) else {
            return false;
        };
        let Ok(idx) = self.ensure_index() else {
            return false;
        };
        idx.lookup_module(rel.trim_end_matches('/'), module)
            .is_some()
    }

    /// Read an arbitrary file (e.g. a `.app` resource or a `.boot` script) at
    /// the virtual path `path`, borrowing zero-copy when stored uncompressed.
    ///
    /// `None` covers `path` not under this archive's root, an absent entry, a
    /// directory entry, and read failures (unreadable archive, failed checksum,
    /// poisoned shared reader); absence and unusable bytes are not
    /// distinguished.
    pub fn read_file_cow<'a>(&'a self, path: &Path) -> Option<Cow<'a, [u8]>> {
        let rel = self.strip_root_cow(path)?;
        if rel.is_empty() {
            return None;
        }
        #[cfg(test)]
        if self.poisoned.load(Ordering::Acquire) {
            return None;
        }
        let key = rel.trim_end_matches('/');
        let idx = self.ensure_index().as_ref().ok()?;
        let info = idx.entries.get(key)?;
        if info.is_dir {
            return None;
        }
        if let Some(verified) = idx.verify_stored_slice(self.blob.as_ref().as_ref(), info) {
            return verified.ok().map(Cow::Borrowed);
        }
        self.read_entry(key).map(Cow::Owned)
    }

    /// Read an arbitrary file (e.g. a `.app` resource or a `.boot` script) at
    /// the virtual path `path`, or `None` per [`Self::read_file_cow`] (absent
    /// entries and read failures both erase to `None`).
    pub fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
        self.read_file_cow(path).map(Cow::into_owned)
    }

    /// Return the metadata available for a virtual file or directory.
    ///
    /// Regular files use their central-directory size and permission bits.
    /// Directories may be explicit ZIP entries or may exist only because a
    /// file is stored below them. The archive root reports directory metadata
    /// for every successfully indexed archive. The archive does not invent
    /// timestamps, inode numbers, owners, or device identifiers.
    pub fn metadata(&self, path: &Path) -> Option<EmbeddedFileMetadata> {
        let rel = self.strip_root_cow(path)?;
        let idx = self.ensure_index().as_ref().ok()?;
        if rel.is_empty() {
            return Some(EmbeddedFileMetadata {
                size: 0,
                file_type: EmbeddedFileType::Directory,
                mode: 0o040755,
            });
        }
        let entry = rel.trim_end_matches('/');
        if let Some(info) = idx.entries.get(entry) {
            return Some(info.to_metadata());
        }
        idx.dir_children
            .contains_key(entry)
            .then_some(EmbeddedFileMetadata {
                size: 0,
                file_type: EmbeddedFileType::Directory,
                mode: 0o040755,
            })
    }

    /// True when `path` is or lives under this archive's virtual root.
    #[inline]
    pub fn owns(&self, path: &Path) -> bool {
        self.strip_root_cow(path).is_some()
    }

    /// The virtual `<root>/lib/<app>-<vsn>/ebin` directories present in the
    /// embedded set, sorted. The CLI adds these to the code path (and sticks
    /// them) exactly as it does for a discovered on-disk install, so kernel /
    /// stdlib / etc. resolve on first reference. The Elixir archive's
    /// directories are spelled under [`EMBEDDED_ELIXIR_LIB`].
    pub fn lib_ebin_dirs(&self) -> Vec<std::path::PathBuf> {
        let lib = if self.root.as_ref() == EMBEDDED_ELIXIR_ROOT {
            Path::new(EMBEDDED_ELIXIR_LIB).to_path_buf()
        } else {
            Path::new(self.root.as_ref()).join("lib")
        };
        let to_paths = |apps: &[Box<str>]| {
            apps.iter()
                .map(|app| lib.join(format!("{app}/ebin")))
                .collect()
        };
        if let Ok(idx) = self.ensure_index() {
            return to_paths(&idx.lib_ebin_apps);
        }
        Vec::new()
    }

    /// List the immediate children of the virtual directory `dir` (the
    /// `erl_prim_loader:list_dir/1` shape), or `None` if `dir` is not an
    /// embedded directory. The archive root is a directory for every
    /// successfully indexed archive, so it lists even when the archive has no
    /// members at all (answering empty, matching [`Self::metadata`]).
    /// Returns bare entry names (no path), de-duplicated and
    /// sorted, covering both files and subdirectories. `code_server:init/3`
    /// drives interactive boot off `list_dir("<Root>/lib")`.
    pub fn list_dir(&self, dir: &Path) -> Option<Vec<String>> {
        let rel = self.strip_root_cow(dir)?;
        let idx = self.ensure_index().as_ref().ok()?;
        let key = rel.trim_end_matches('/');
        let children = match idx.dir_children.get(key) {
            Some(children) => &children[..],
            // No member created a root child record, but the root itself is a
            // directory whenever the index built.
            None if key.is_empty() => &[],
            None => return None,
        };
        Some(children.iter().map(|s| s.as_ref().to_owned()).collect())
    }

    /// The `.beam` module stems present in the virtual ebin dir `dir`, or an
    /// empty vec if `dir` is not an embedded dir. Used to seed code-server
    /// stickiness / preloaded registration without a filesystem `read_dir`.
    pub fn module_stems_in_dir(&self, dir: &Path) -> Vec<String> {
        let Some(rel) = self.strip_root_cow(dir) else {
            return Vec::new();
        };
        let Ok(idx) = self.ensure_index() else {
            return Vec::new();
        };
        idx.dir_beam_stems
            .get(rel.trim_end_matches('/'))
            .map(|stems| stems.iter().map(|s| s.as_ref().to_owned()).collect())
            .unwrap_or_default()
    }

    /// Strip the embedded-root prefix from `path`, borrowing directly on the
    /// common UTF-8 `/` path without `Path::components` iteration or allocation.
    ///
    /// Path-key contract: entry keys are UTF-8, `/`-separated, and never
    /// contain a backslash, `NUL`, or an empty, `.`, or `..` component, because
    /// index construction rejects them. The fast route matches clean UTF-8
    /// `/`-separated caller paths literally. Otherwise, the fallback strips
    /// `self.root` component-wise via [`Path::strip_prefix`], converts the
    /// remainder with [`Path::to_string_lossy`] (replacing invalid UTF-8 bytes
    /// with `U+FFFD`), and normalizes `\` to `/` (so a backslash in a caller
    /// path always acts as a separator, and non-UTF-8 bytes only match a ZIP
    /// key containing `U+FFFD` at the same position).
    ///
    /// The Elixir archive also answers for [`EMBEDDED_ELIXIR_LIB`]: a leading
    /// `bin/../lib` names its `lib` directory. No other `..` component
    /// resolves.
    #[inline]
    fn strip_root_cow<'a>(&self, path: &'a Path) -> Option<Cow<'a, str>> {
        if let Some(s) = path.to_str()
            && !s.starts_with('.')
            && !self.root.starts_with('.')
            && !s.contains('\\')
            && !s.contains("//")
            && !self.root.contains('\\')
            && !self.root.contains("//")
        {
            let root = self.root.trim_end_matches('/');
            if !root.is_empty() {
                let has_cur_dir = |p: &str| p.contains("/./") || p.ends_with("/.");
                match s.strip_prefix(root) {
                    Some("") => return Some(Cow::Borrowed("")),
                    Some(rest) => {
                        if let Some(after_slash) = rest.strip_prefix('/') {
                            let after_slash = self.resolve_launcher_lib(after_slash);
                            if !after_slash.starts_with('.') && !after_slash.contains("/.") {
                                return Some(Cow::Borrowed(after_slash));
                            }
                        }
                    }
                    // The component-wise fallback skips `.` components and
                    // nothing else, so without one a path that does not start
                    // with the root is not under it. This keeps the miss for
                    // another archive's `bin/../lib` entries allocation-free.
                    None if !has_cur_dir(s) && !has_cur_dir(root) => return None,
                    None => {}
                }
            }
        }
        let rel = path.strip_prefix(self.root.as_ref()).ok()?;
        let mut rel = rel.to_string_lossy().replace('\\', "/");
        let launcher_prefix = rel.len() - self.resolve_launcher_lib(&rel).len();
        rel.drain(..launcher_prefix);
        Some(Cow::Owned(rel))
    }

    /// `lib[/...]` for a root-relative `bin/../lib[/...]` in the Elixir
    /// archive; any other path unchanged.
    fn resolve_launcher_lib<'a>(&self, rel: &'a str) -> &'a str {
        if self.root.as_ref() == EMBEDDED_ELIXIR_ROOT
            && let Some(lib) = rel.strip_prefix("bin/../")
            && (lib == "lib" || lib.starts_with("lib/"))
        {
            lib
        } else {
            rel
        }
    }

    /// Read a single named entry from the blob, inflating it on demand against
    /// the parsed-once central directory.
    fn read_entry(&self, entry: &str) -> Option<Vec<u8>> {
        self.with_archive(|zip| {
            let mut file = zip.by_name(entry).ok()?;
            let size = file.size();
            read_archive_entry(&mut file, size).ok()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Build a tiny in-memory deflate ZIP with the given (entry, bytes) pairs.
    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut w = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, bytes) in entries {
                w.start_file(*name, opts).unwrap();
                w.write_all(bytes).unwrap();
            }
            w.finish().unwrap();
        }
        buf
    }

    #[test]
    fn an_archive_built_from_files_serves_its_modules() {
        let archive = EmbeddedArchive::from_files(
            "/__support__",
            &[
                ("lib/app/ebin/m.beam", b"BEAM-M"),
                ("lib/app/ebin/n.beam", b"BEAM-N"),
            ],
        );
        let ebin = Path::new("/__support__/lib/app/ebin");
        assert_eq!(
            archive.read_module_bytes(ebin, "m").as_deref(),
            Some(&b"BEAM-M"[..])
        );
        assert!(archive.contains_module(ebin, "n"));
        assert!(!archive.contains_module(ebin, "o"));
    }

    /// An explicitly stored empty directory lists as empty, not as absent.
    ///
    /// `erl_prim_loader:prim_list_dir/2` folds the archive entries and its
    /// `RevName =:= ""` clause ("the listed directory") flips the accumulator
    /// to `ok` with whatever names it has collected, so a directory entry with
    /// no children answers `{ok, []}`. Reporting a miss instead would surface
    /// as `{error, enotdir}` through `file:list_dir/1`.
    #[test]
    fn an_explicitly_empty_directory_lists_as_empty() {
        let mut buf = Vec::new();
        {
            let mut w = zip::ZipWriter::new(Cursor::new(&mut buf));
            let opts = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.add_directory("lib/empty_app-1.0/ebin", opts).unwrap();
            w.start_file("lib/kernel-11.0.1/ebin/kernel.beam", opts)
                .unwrap();
            w.write_all(b"K").unwrap();
            w.finish().unwrap();
        }
        let otp = EmbeddedArchive::from_zip_bytes(buf, EMBEDDED_OTP_ROOT);

        let empty = Path::new(EMBEDDED_OTP_ROOT).join("lib/empty_app-1.0/ebin");
        assert_eq!(
            otp.list_dir(&empty),
            Some(Vec::new()),
            "a stored empty directory exists and holds nothing"
        );

        // A path with no entry at all is still a miss.
        let absent = Path::new(EMBEDDED_OTP_ROOT).join("lib/not_here/ebin");
        assert_eq!(otp.list_dir(&absent), None);
    }

    #[test]
    fn reads_module_bytes_under_virtual_lib_ebin() {
        let blob = make_zip(&[("lib/kernel-11.0.1/ebin/kernel.beam", b"BEAMfake")]);
        let otp = EmbeddedArchive::from_zip_bytes(blob, EMBEDDED_OTP_ROOT);
        let dir = Path::new(EMBEDDED_OTP_ROOT).join("lib/kernel-11.0.1/ebin");
        assert_eq!(
            otp.read_module_bytes(&dir, "kernel").as_deref(),
            Some(&b"BEAMfake"[..])
        );
        // A module absent from the archive resolves to None.
        assert!(otp.read_module_bytes(&dir, "nonexistent").is_none());
    }

    /// The ZIP central directory is parsed exactly once and reused across
    /// reads (the regression guard for the per-lookup `ZipArchive::new`
    /// re-parse that made embedded cold boot slow). Deterministic: the lazy
    /// `OnceLock` is empty until the first read, then populated, and a second
    /// read of a different entry reuses it.
    #[test]
    fn central_directory_is_parsed_once_and_cached() {
        let blob = make_zip(&[
            ("lib/kernel-11.0.1/ebin/kernel.beam", b"K"),
            ("lib/stdlib-7.0/ebin/lists.beam", b"L"),
        ]);
        let otp = EmbeddedArchive::from_zip_bytes(blob, EMBEDDED_OTP_ROOT);
        // Lazy: nothing parsed until the first lookup.
        assert!(otp.archive.get().is_none(), "archive must be parsed lazily");
        assert_eq!(otp.parse_count(), 0);

        let kdir = Path::new(EMBEDDED_OTP_ROOT).join("lib/kernel-11.0.1/ebin");
        assert_eq!(
            otp.read_module_bytes(&kdir, "kernel").as_deref(),
            Some(&b"K"[..])
        );
        // First read populated the one-time parse.
        assert!(
            otp.archive.get().is_some(),
            "first read must populate the cache"
        );
        assert_eq!(otp.parse_count(), 1);

        // A second read of a different entry reuses the SAME cached archive.
        let sdir = Path::new(EMBEDDED_OTP_ROOT).join("lib/stdlib-7.0/ebin");
        assert_eq!(
            otp.read_module_bytes(&sdir, "lists").as_deref(),
            Some(&b"L"[..])
        );
        assert_eq!(otp.parse_count(), 1);

        // A clone shares the parsed archive (the cache is behind an `Arc`).
        let clone = otp.clone();
        assert!(
            clone.archive.get().is_some(),
            "clones share the parsed archive"
        );
        assert_eq!(clone.parse_count(), 1, "clones share the parse counter");
    }

    fn mixed_compression_archive() -> (EmbeddedArchive, Vec<Vec<u8>>) {
        let payloads: Vec<Vec<u8>> = (0..8)
            .map(|entry| (0..131_072).map(|offset| (offset + entry) as u8).collect())
            .collect();
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (index, payload) in payloads.iter().enumerate() {
            let compression = if index % 2 == 0 {
                zip::CompressionMethod::Deflated
            } else {
                zip::CompressionMethod::Stored
            };
            writer
                .start_file(
                    format!("lib/test/ebin/module{index}.beam"),
                    zip::write::FileOptions::default().compression_method(compression),
                )
                .unwrap();
            writer.write_all(payload).unwrap();
        }
        let bytes = writer.finish().unwrap().into_inner();
        (
            EmbeddedArchive::from_zip_bytes(bytes, EMBEDDED_OTP_ROOT),
            payloads,
        )
    }

    #[test]
    fn concurrent_module_reads_share_one_parse_for_stored_and_deflated_entries() {
        let (archive, payloads) = mixed_compression_archive();
        let start = std::sync::Barrier::new(8);
        let dir = Path::new(EMBEDDED_OTP_ROOT).join("lib/test/ebin");
        std::thread::scope(|scope| {
            for thread in 0..8 {
                let archive = archive.clone();
                let (start, dir, payloads) = (&start, &dir, &payloads);
                scope.spawn(move || {
                    start.wait();
                    for iteration in 0..16 {
                        for (index, expected) in payloads.iter().enumerate() {
                            let module = format!("module{index}");
                            let bytes = if (thread + iteration + index) % 2 == 0 {
                                archive.resolve_module_bytes(dir, &module).unwrap()
                            } else {
                                archive.read_module_bytes(dir, &module)
                            };
                            assert_eq!(bytes.as_deref(), Some(expected.as_slice()));
                        }
                    }
                    assert_eq!(archive.parse_count(), 1);
                });
            }
        });
        assert_eq!(archive.parse_count(), 1);
    }

    #[test]
    fn reader_pool_allows_simultaneous_checkouts_and_reuses_returned_readers() {
        let (archive, payloads) = mixed_compression_archive();
        // Every thread must hold a reader at once, before any can return it
        // (holding the pool lock across a read deadlocks). A plain barrier
        // would hang forever if one checkout failed first, so the
        // coordinator waits with a deadline and names the lost checkout.
        let rendezvous = std::time::Duration::from_secs(10);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let mut go_txs: Vec<std::sync::mpsc::Sender<()>> = Vec::new();
        std::thread::scope(|scope| {
            for (index, expected) in payloads.iter().enumerate() {
                let (go_tx, go_rx) = std::sync::mpsc::channel();
                go_txs.push(go_tx);
                let (archive, ready_tx) = (&archive, &ready_tx);
                scope.spawn(move || {
                    let mut reader = archive
                        .checkout_archive()
                        .expect("checkout a pool archive reader");
                    ready_tx
                        .send(())
                        .expect("coordinator waiting for checkouts");
                    go_rx
                        .recv_timeout(rendezvous)
                        .expect("all readers checked out in time");
                    let mut file = reader
                        .by_name(&format!("lib/test/ebin/module{index}.beam"))
                        .unwrap();
                    let size = file.size();
                    assert_eq!(read_archive_entry(&mut file, size).unwrap(), *expected);
                });
            }
            for arrived in 1..=payloads.len() {
                if ready_rx.recv_timeout(rendezvous).is_err() {
                    panic!(
                        "only {} of {} threads checked out a pool reader within 10s",
                        arrived - 1,
                        payloads.len()
                    );
                }
            }
            for go_tx in &go_txs {
                go_tx.send(()).expect("reader thread alive to release");
            }
        });
        let pool = archive.archive_pool().unwrap();
        assert_eq!(pool.lock().unwrap().idle.len(), 8);
        for _ in 0..16 {
            let _reader = archive.checkout_archive().unwrap();
            assert_eq!(pool.lock().unwrap().idle.len(), 7);
        }
        assert_eq!(pool.lock().unwrap().idle.len(), 8);
        assert_eq!(archive.parse_count(), 1);
    }

    #[test]
    fn reader_returns_to_pool_after_missing_entry_or_unwind() {
        let (archive, payloads) = mixed_compression_archive();
        assert!(archive.read_entry("missing").is_none());
        assert_eq!(
            archive.archive_pool().unwrap().lock().unwrap().idle.len(),
            1
        );
        let panic = std::panic::catch_unwind(|| {
            let _reader = archive.checkout_archive().unwrap();
            panic!("unwind outside the pool lock");
        });
        assert!(panic.is_err());
        assert_eq!(
            archive.archive_pool().unwrap().lock().unwrap().idle.len(),
            1
        );
        assert_eq!(
            archive.read_entry("lib/test/ebin/module0.beam"),
            Some(payloads[0].clone())
        );
        assert_eq!(archive.parse_count(), 1);
    }

    #[test]
    fn elixir_validation_progresses_while_otp_reader_is_locked() {
        use crate::{ApplicationBundle, RuntimeBundle, RuntimeProfile};
        let (otp, _) = mixed_compression_archive();
        let elixir = EmbeddedArchive::from_zip_bytes(
            make_zip(&[("lib/elixir/ebin/Elixir.Enum.beam", b"ELIXIR")]),
            EMBEDDED_ELIXIR_ROOT,
        );
        std::thread::scope(|scope| {
            let (worker, progressed) = otp
                .with_parsed_archive(|_| {
                    let worker = scope.spawn(|| {
                        RuntimeBundle::from_archives(
                            RuntimeProfile::Elixir,
                            Some(otp.clone()),
                            Some(elixir.clone()),
                            ApplicationBundle::empty(),
                        )
                    });
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    while elixir.runtime_validation.get().is_none()
                        && std::time::Instant::now() < deadline
                    {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    (worker, elixir.runtime_validation.get().is_some())
                })
                .unwrap();
            worker.join().unwrap().unwrap();
            assert!(
                progressed,
                "Elixir validation must not wait for the OTP reader"
            );
        });
        assert_eq!(otp.parse_count(), 1);
        assert_eq!(elixir.parse_count(), 1);
    }

    #[test]
    fn non_embedded_dir_is_not_owned() {
        let otp = EmbeddedArchive::from_zip_bytes(make_zip(&[]), EMBEDDED_OTP_ROOT);
        assert!(!otp.owns(Path::new("/usr/lib/erlang/lib/kernel/ebin")));
        assert!(
            otp.read_module_bytes(Path::new("/real/ebin"), "lists")
                .is_none()
        );
    }

    #[test]
    fn archive_digest_hashes_the_exact_compressed_bytes() {
        let archive = EmbeddedArchive::from_zip_bytes(b"abc".as_slice(), EMBEDDED_OTP_ROOT);
        assert_eq!(
            archive.sha256(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn reads_app_resource_file() {
        let blob = make_zip(&[(
            "lib/stdlib-8.0/ebin/stdlib.app",
            b"{application,stdlib,[]}.",
        )]);
        let otp = EmbeddedArchive::from_zip_bytes(blob, EMBEDDED_OTP_ROOT);
        let p = Path::new(EMBEDDED_OTP_ROOT).join("lib/stdlib-8.0/ebin/stdlib.app");
        assert_eq!(
            otp.read_file(&p).as_deref(),
            Some(&b"{application,stdlib,[]}."[..])
        );
    }

    #[test]
    fn metadata_distinguishes_files_implied_directories_and_missing_paths() {
        let blob = make_zip(&[("priv/templates/welcome.txt", b"hello")]);
        let archive = EmbeddedArchive::from_zip_bytes(blob, "/bundle");

        assert_eq!(
            archive.metadata(Path::new("/bundle/priv/templates/welcome.txt")),
            Some(EmbeddedFileMetadata {
                size: 5,
                file_type: EmbeddedFileType::Regular,
                mode: 0o100644,
            })
        );
        assert_eq!(
            archive.metadata(Path::new("/bundle/priv/templates")),
            Some(EmbeddedFileMetadata {
                size: 0,
                file_type: EmbeddedFileType::Directory,
                mode: 0o040755,
            })
        );
        assert_eq!(
            archive.metadata(Path::new("/bundle")),
            Some(EmbeddedFileMetadata {
                size: 0,
                file_type: EmbeddedFileType::Directory,
                mode: 0o040755,
            })
        );
        assert_eq!(archive.metadata(Path::new("/bundle/priv/missing")), None);
        assert_eq!(archive.metadata(Path::new("/outside/priv")), None);
    }

    #[test]
    fn reads_boot_script_under_releases() {
        let blob = make_zip(&[("releases/29/no_dot_erlang.boot", b"\x83fakebootetf")]);
        let otp = EmbeddedArchive::from_zip_bytes(blob, EMBEDDED_OTP_ROOT);
        let p = Path::new(EMBEDDED_OTP_ROOT).join("releases/29/no_dot_erlang.boot");
        assert_eq!(otp.read_file(&p).as_deref(), Some(&b"\x83fakebootetf"[..]));
    }

    #[test]
    fn lib_ebin_dirs_enumerates_apps_sorted() {
        let blob = make_zip(&[
            ("lib/stdlib-8.0/ebin/lists.beam", b"x"),
            ("lib/kernel-11.0.1/ebin/kernel.beam", b"y"),
            ("lib/kernel-11.0.1/ebin/code.beam", b"z"),
            ("releases/29/start.boot", b"b"),
        ]);
        let otp = EmbeddedArchive::from_zip_bytes(blob, EMBEDDED_OTP_ROOT);
        let dirs = otp.lib_ebin_dirs();
        assert_eq!(
            dirs,
            vec![
                Path::new(EMBEDDED_OTP_ROOT).join("lib/kernel-11.0.1/ebin"),
                Path::new(EMBEDDED_OTP_ROOT).join("lib/stdlib-8.0/ebin"),
            ],
            "one entry per app, sorted, releases/ excluded"
        );
    }

    /// An archive built under [`EMBEDDED_ELIXIR_ROOT`] serves its entries from
    /// that prefix and disowns the OTP prefix, so an OTP and an Elixir blob
    /// registered side by side never shadow each other.
    #[test]
    fn elixir_root_archive_owns_only_its_prefix() {
        let blob = make_zip(&[("lib/elixir/ebin/Elixir.Enum.beam", b"ENUM")]);
        let elixir = EmbeddedArchive::from_zip_bytes(blob, EMBEDDED_ELIXIR_ROOT);
        assert_eq!(elixir.root(), EMBEDDED_ELIXIR_ROOT);

        let dir = Path::new(EMBEDDED_ELIXIR_ROOT).join("lib/elixir/ebin");
        assert_eq!(
            elixir.read_module_bytes(&dir, "Elixir.Enum").as_deref(),
            Some(&b"ENUM"[..])
        );
        // The same logical entry under the OTP root is NOT owned.
        let otp_dir = Path::new(EMBEDDED_OTP_ROOT).join("lib/elixir/ebin");
        assert!(elixir.read_module_bytes(&otp_dir, "Elixir.Enum").is_none());
        assert!(!elixir.owns(&otp_dir));
        assert!(elixir.owns(&dir));
    }

    /// The Elixir archive serves its applications under the launcher's
    /// `bin/../lib` spelling and lists its code-path entries that way. The
    /// spelling is that one leading prefix, not `..` resolution: every other
    /// path through `..` stays unowned content, as does the same prefix in an
    /// archive under another root.
    #[test]
    fn elixir_archive_resolves_only_the_launcher_lib_spelling() {
        let blob = make_zip(&[
            ("lib/elixir/ebin/Elixir.Enum.beam", b"ENUM"),
            ("lib/elixir/ebin/elixir.app", b"APP"),
            ("lib/mix/ebin/Elixir.Mix.beam", b"MIX"),
            ("library/note", b"NOTE"),
        ]);
        let elixir = EmbeddedArchive::from_zip_bytes(blob.clone(), EMBEDDED_ELIXIR_ROOT);
        let lib = Path::new(EMBEDDED_ELIXIR_LIB);
        assert_eq!(
            elixir.lib_ebin_dirs(),
            vec![lib.join("elixir/ebin"), lib.join("mix/ebin")]
        );

        let ebin = lib.join("elixir/ebin");
        assert_eq!(
            elixir.read_module_bytes(&ebin, "Elixir.Enum").as_deref(),
            Some(&b"ENUM"[..])
        );
        assert_eq!(
            elixir.read_file(&ebin.join("elixir.app")).as_deref(),
            Some(&b"APP"[..])
        );
        assert_eq!(elixir.module_stems_in_dir(&ebin), vec!["Elixir.Enum"]);
        assert_eq!(
            elixir.list_dir(lib),
            Some(vec!["elixir".to_owned(), "mix".to_owned()])
        );
        for lib_dir in [lib.to_path_buf(), lib.join("")] {
            assert!(
                elixir
                    .metadata(&lib_dir)
                    .is_some_and(|m| m.file_type == EmbeddedFileType::Directory),
                "{}",
                lib_dir.display()
            );
        }
        let windows_separators = format!("{EMBEDDED_ELIXIR_ROOT}/bin\\..\\lib\\elixir\\ebin");
        assert_eq!(
            elixir
                .read_module_bytes(Path::new(&windows_separators), "Elixir.Enum")
                .as_deref(),
            Some(&b"ENUM"[..])
        );

        let root = Path::new(EMBEDDED_ELIXIR_ROOT);
        for unresolved in [
            "lib/../lib/elixir/ebin",
            "bin/../lib/mix/../elixir/ebin",
            "bin/../lib/elixir/ebin/..",
            "bin/../../lib/elixir/ebin",
            "sbin/../lib/elixir/ebin",
            "bin//../lib/elixir/ebin",
            "bin/./../lib/elixir/ebin",
            "bin/../library",
            "bin/..",
        ] {
            let path = root.join(unresolved);
            assert!(elixir.metadata(&path).is_none(), "{unresolved}");
            assert!(elixir.list_dir(&path).is_none(), "{unresolved}");
            assert!(
                elixir.read_module_bytes(&path, "Elixir.Enum").is_none(),
                "{unresolved}"
            );
        }

        let otp = EmbeddedArchive::from_zip_bytes(blob, EMBEDDED_OTP_ROOT);
        let otp_spelled = Path::new(EMBEDDED_OTP_ROOT).join("bin/../lib/elixir/ebin");
        assert!(otp.read_module_bytes(&otp_spelled, "Elixir.Enum").is_none());
        assert_eq!(
            otp.lib_ebin_dirs(),
            vec![
                Path::new(EMBEDDED_OTP_ROOT).join("lib/elixir/ebin"),
                Path::new(EMBEDDED_OTP_ROOT).join("lib/mix/ebin"),
            ]
        );
    }

    #[test]
    fn ptr_eq_identity() {
        let a = EmbeddedArchive::from_zip_bytes(make_zip(&[]), EMBEDDED_OTP_ROOT);
        let b = a.clone();
        assert_eq!(a, b, "clone shares the Arc -> equal");
        let c = EmbeddedArchive::from_zip_bytes(make_zip(&[]), EMBEDDED_OTP_ROOT);
        assert_ne!(a, c, "distinct allocations compare unequal");
    }

    #[test]
    fn an_archive_root_lists_as_a_directory_even_without_members() {
        let root = Path::new(EMBEDDED_OTP_ROOT);
        let directory = EmbeddedFileMetadata {
            size: 0,
            file_type: EmbeddedFileType::Directory,
            mode: 0o040755,
        };

        let empty = EmbeddedArchive::from_zip_bytes(make_zip(&[]), EMBEDDED_OTP_ROOT);
        assert_eq!(empty.metadata(root), Some(directory));
        assert_eq!(empty.list_dir(root), Some(Vec::new()));

        let populated = EmbeddedArchive::from_zip_bytes(
            make_zip(&[("lib/kernel-11.0.1/ebin/kernel.beam", b"K")]),
            EMBEDDED_OTP_ROOT,
        );
        assert_eq!(populated.metadata(root), Some(directory));
        assert_eq!(populated.list_dir(root), Some(vec!["lib".to_owned()]));
    }

    #[test]
    fn stored_crc32_mismatch_is_rejected_on_typed_and_untyped_reads() {
        use std::io::Write as _;
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
        writer
            .start_file("lib/test/ebin/corrupt_mod.beam", opts)
            .unwrap();
        writer.write_all(b"STORED_BEAM_PAYLOAD_OK").unwrap();
        writer.start_file("releases/29/start.boot", opts).unwrap();
        writer.write_all(b"STORED_BOOT_PAYLOAD_OK").unwrap();
        let mut raw = writer.finish().unwrap().into_inner();

        for needle in [
            &b"STORED_BEAM_PAYLOAD_OK"[..],
            &b"STORED_BOOT_PAYLOAD_OK"[..],
        ] {
            let pos = raw
                .windows(needle.len())
                .position(|w| w == needle)
                .expect("stored payload present");
            raw[pos] ^= 0xFF;
        }

        let archive = EmbeddedArchive::from_zip_bytes(raw, EMBEDDED_OTP_ROOT);
        let ebin = Path::new(EMBEDDED_OTP_ROOT).join("lib/test/ebin");
        for _ in 0..2 {
            let err = archive
                .resolve_module_bytes(&ebin, "corrupt_mod")
                .expect_err("corrupt Stored CRC32 must fail");
            assert_eq!(err.kind, ModuleReadErrorKind::InvalidArchive);
            assert!(archive.read_module_bytes(&ebin, "corrupt_mod").is_none());
        }
        let boot_path = Path::new(EMBEDDED_OTP_ROOT).join("releases/29/start.boot");
        assert!(archive.read_file(&boot_path).is_none());
    }

    #[test]
    fn corrupt_local_file_header_surfaces_invalid_archive_error() {
        let mut raw = make_zip(&[("lib/test/ebin/broken_hdr.beam", b"HEADER_TEST")]);
        // Corrupt the local file header signature at offset 0 while leaving the
        // central directory at the tail intact so `ZipArchive::new` succeeds and
        // lazy local-header validation fails on read.
        raw[..4].copy_from_slice(b"BAD!");
        let archive = EmbeddedArchive::from_zip_bytes(raw, EMBEDDED_OTP_ROOT);
        let ebin = Path::new(EMBEDDED_OTP_ROOT).join("lib/test/ebin");
        let err = archive
            .resolve_module_bytes(&ebin, "broken_hdr")
            .expect_err("corrupt local header must surface InvalidArchive, not Ok(None)");
        assert_eq!(err.kind, ModuleReadErrorKind::InvalidArchive);
    }

    #[test]
    fn central_directory_index_computes_stored_offsets_lazily_without_touching_unread_headers() {
        use std::io::Write as _;
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
        writer
            .start_file("lib/test/ebin/unread_corrupt.beam", opts)
            .unwrap();
        writer.write_all(b"UNREAD_PAYLOAD").unwrap();
        writer
            .start_file("lib/test/ebin/read_ok.beam", opts)
            .unwrap();
        writer.write_all(b"READ_OK_PAYLOAD").unwrap();
        let mut raw = writer.finish().unwrap().into_inner();
        // Corrupt ONLY the first entry's local file header at offset 0 while
        // keeping the trailing Central Directory and second entry intact.
        raw[..4].copy_from_slice(b"BAD!");

        let archive = EmbeddedArchive::from_zip_bytes(raw, EMBEDDED_OTP_ROOT);
        let ebin = Path::new(EMBEDDED_OTP_ROOT).join("lib/test/ebin");
        // Reading the second entry succeeds without ever touching the first
        // entry's local header during index construction.
        assert_eq!(
            archive
                .resolve_module_bytes(&ebin, "read_ok")
                .expect("reading healthy entry must not touch unread local headers")
                .as_deref(),
            Some(&b"READ_OK_PAYLOAD"[..])
        );
        // Opening the first entry validates its local header lazily and fails.
        let err = archive
            .resolve_module_bytes(&ebin, "unread_corrupt")
            .expect_err("corrupt stored local header must fail lazily on open");
        assert_eq!(err.kind, ModuleReadErrorKind::InvalidArchive);
    }

    #[test]
    fn nested_relative_module_names_and_dot_slash_roots_resolve_cleanly() {
        let blob = make_zip(&[("lib/app-1.0/ebin/nested/item.beam", b"NESTED_BEAM")]);
        let archive = EmbeddedArchive::from_zip_bytes(blob.clone(), EMBEDDED_OTP_ROOT);
        let ebin = Path::new(EMBEDDED_OTP_ROOT).join("lib/app-1.0/ebin");
        assert!(archive.contains_module(&ebin, "nested/item"));
        assert!(!archive.contains_module(&ebin, "/nested/item"));
        assert!(!archive.contains_module(&ebin, "nested/../item"));
        assert_eq!(
            archive.read_module_bytes(&ebin, "nested/item").as_deref(),
            Some(&b"NESTED_BEAM"[..])
        );

        let rel_archive = EmbeddedArchive::from_zip_bytes(blob, "./rel_bundle");
        assert!(rel_archive.owns(Path::new("./rel_bundle/lib/app-1.0/ebin")));
        assert!(rel_archive.owns(Path::new("././rel_bundle/lib/app-1.0/ebin")));
        assert!(!rel_archive.owns(Path::new("rel_bundle/lib/app-1.0/ebin")));
        assert_eq!(
            rel_archive
                .read_module_bytes(Path::new("././rel_bundle/lib/app-1.0/ebin"), "nested/item")
                .as_deref(),
            Some(&b"NESTED_BEAM"[..])
        );
    }
}
