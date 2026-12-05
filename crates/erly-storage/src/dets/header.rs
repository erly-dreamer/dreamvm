//! DETS v9 file-header parsing.
//!
//! Layout reference: `dets_v9.erl` lines 50-93 (the ASCII art) and
//! `read_file_header/2` at line 470.

use crate::dets::error::DetsError;

/// Magic cookie, per `?MAGIC` in `dets.hrl:33`.
pub(crate) const MAGIC: u32 = 0x00ab_cdef;

/// File-format version we support, per `?FILE_FORMAT_VERSION`.
pub(crate) const FILE_FORMAT_VERSION: u32 = 9;

/// Header size excluding the reserved tail, per `?HEADSZ` =
/// 56 + 28*4 + 16 + 4 = 188.
const HEADSZ: usize = 188;

/// Reserved tail length, per `?RESERVED`.
const RESERVED: usize = 124;

/// End of header (header + reserved), per `?HEADEND`. The
/// segment-array pointers begin immediately after.
pub(crate) const HEADEND: usize = HEADSZ + RESERVED; // 312

/// `?CLOSED_PROPERLY = 1`.
const CLOSED_PROPERLY: u32 = 1;
/// `?NOT_PROPERLY_CLOSED = 0`.
const NOT_PROPERLY_CLOSED: u32 = 0;

/// Closed-properly flag from the header.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosedStatus {
    /// File closed cleanly (`closed_properly = 1`).
    ClosedProperly,
    /// File was open or the writer process crashed
    /// (`closed_properly = 0`).
    NotProperlyClosed,
}

/// DETS table type. OTP records this in the header as a code:
/// 1 = set, 2 = bag, 3 = duplicate_bag.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableType {
    /// Each key holds at most one object (OTP code 1).
    Set,
    /// Each key holds a set of objects, duplicates collapsed
    /// (OTP code 2).
    Bag,
    /// Each key holds a list of objects, duplicates kept
    /// (OTP code 3).
    DuplicateBag,
}

/// Hash function recorded in the file header.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashMethod {
    /// R8 / R9 portable hash (OTP code 0). Deprecated.
    Phash,
    /// R10+ `erlang:phash2` (OTP code 1).
    Phash2,
}

/// Parsed DETS v9 file header. All fields are surfaced verbatim
/// from disk.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetsHeader {
    /// On-disk position of the free-lists section.
    pub freelist_pos: u32,
    /// Magic cookie. `0x0abcdef` for a valid file.
    pub cookie: u32,
    /// Closed-properly flag.
    pub closed_properly: ClosedStatus,
    /// Table type.
    pub table_type: TableType,
    /// File-format version. Always `9`.
    pub version: u32,
    /// Current base modulus for linear hashing.
    pub m: u32,
    /// Number of allocated hash slots and exclusive traversal bound.
    pub next: u32,
    /// 1-based position of the key within stored tuples.
    pub keypos: u32,
    /// Total number of objects on file.
    pub no_objects: u32,
    /// Distinct keys on file.
    pub no_keys: u32,
    /// Configured slot floor.
    pub min_no_slots: u32,
    /// Configured slot ceiling.
    pub max_no_slots: u32,
    /// Hash function.
    pub hash_method: HashMethod,
    /// Linear-hashing split counter.
    pub n: u32,
    /// 28-entry buddy-system size counters; zero in v9(a).
    pub buddy_counters: [u32; 28],
    /// MD5 digest of the digested header span; zero in v9(a)
    /// and v9(b).
    pub md5: [u8; 16],
    /// Buddy-system base offset; `0` means use the default
    /// `BASE = 1336`.
    pub fl_base: u32,
}

/// Parse the fixed file header: 188 bytes of fields (`?HEADSZ`)
/// followed by a 124-byte reserved tail (`?RESERVED`), so the slice
/// needs all 312 leading bytes (`?HEADEND`). Reading the trailing
/// 4-byte file-size word is a separate step (`read_trailer`), owned
/// by the strict parse in `file.rs`; this function never touches the
/// trailer.
pub(crate) fn parse_header(bytes: &[u8]) -> Result<DetsHeader, DetsError> {
    if bytes.len() < HEADEND {
        return Err(DetsError::HeaderTruncated {
            len: bytes.len(),
            needed: HEADEND,
        });
    }

    fn read_u32(bytes: &[u8], cursor: &mut usize) -> u32 {
        let v = u32::from_be_bytes([
            bytes[*cursor],
            bytes[*cursor + 1],
            bytes[*cursor + 2],
            bytes[*cursor + 3],
        ]);
        *cursor += 4;
        v
    }

    let mut cursor = 0usize;
    let freelist_pos = read_u32(bytes, &mut cursor);
    let cookie = read_u32(bytes, &mut cursor);
    if cookie != MAGIC {
        return Err(DetsError::NotADetsFile { cookie });
    }
    let closed_raw = read_u32(bytes, &mut cursor);
    let type_raw = read_u32(bytes, &mut cursor);
    let version = read_u32(bytes, &mut cursor);
    if version != FILE_FORMAT_VERSION {
        return Err(DetsError::BadVersion { version });
    }
    let m = read_u32(bytes, &mut cursor);
    let next = read_u32(bytes, &mut cursor);
    let keypos = read_u32(bytes, &mut cursor);
    let no_objects = read_u32(bytes, &mut cursor);
    let no_keys = read_u32(bytes, &mut cursor);
    let min_no_slots = read_u32(bytes, &mut cursor);
    let max_no_slots = read_u32(bytes, &mut cursor);
    let hash_raw = read_u32(bytes, &mut cursor);
    let n = read_u32(bytes, &mut cursor);

    let mut buddy_counters = [0u32; 28];
    for slot in &mut buddy_counters {
        *slot = read_u32(bytes, &mut cursor);
    }

    let mut md5 = [0u8; 16];
    md5.copy_from_slice(&bytes[cursor..cursor + 16]);
    cursor += 16;

    let fl_base = read_u32(bytes, &mut cursor);
    debug_assert_eq!(cursor, HEADSZ);

    let table_type = match type_raw {
        1 => TableType::Set,
        2 => TableType::Bag,
        3 => TableType::DuplicateBag,
        code => return Err(DetsError::InvalidTableType { code }),
    };
    let hash_method = match hash_raw {
        0 => HashMethod::Phash,
        1 => HashMethod::Phash2,
        code => return Err(DetsError::InvalidHashMethod { code }),
    };
    let closed_properly = match closed_raw {
        CLOSED_PROPERLY => ClosedStatus::ClosedProperly,
        NOT_PROPERLY_CLOSED => ClosedStatus::NotProperlyClosed,
        // OTP's `check_file_header/2` (`dets_v9.erl:541-544`)
        // rejects any other value as `not_a_dets_file`. We follow:
        // a stomped flag byte is a corrupt header, not an unclosed
        // file -- routing it to `parse_permissive` would otherwise
        // accept files OTP would refuse outright.
        code => return Err(DetsError::InvalidClosedFlag { code }),
    };

    Ok(DetsHeader {
        freelist_pos,
        cookie,
        closed_properly,
        table_type,
        version,
        m,
        next,
        keypos,
        no_objects,
        no_keys,
        min_no_slots,
        max_no_slots,
        hash_method,
        n,
        buddy_counters,
        md5,
        fl_base,
    })
}

/// Read the trailing 4-byte file-size word and return the
/// declared trailer value.
pub(crate) fn read_trailer(bytes: &[u8]) -> Result<u32, DetsError> {
    if bytes.len() < HEADEND + 4 {
        return Err(DetsError::TrailerTruncated {
            len: bytes.len(),
            needed: HEADEND + 4,
        });
    }
    let off = bytes.len() - 4;
    Ok(u32::from_be_bytes([
        bytes[off],
        bytes[off + 1],
        bytes[off + 2],
        bytes[off + 3],
    ]))
}
