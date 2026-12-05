//! Public `DetsFile` value, `parse` / `parse_permissive` entry
//! points, and the `DetsObject` shape produced by iteration.

use crate::dets::error::DetsError;
use crate::dets::header::{ClosedStatus, DetsHeader, HashMethod, parse_header, read_trailer};
use crate::dets::iter::ObjectIter;
use erly_etf::{Term, portable_hash};
use md5::{Digest as _, Md5};

// Constants from dets.hrl. ?HEADSZ = 56 + 28*4 + 16 + 4 = 188;
// ?MD5SZ = 16; ?FL_BASE = 4. Digested span per dets_v9.erl line 477:
//   <<_:12/binary, MD5DigestedPart:(?HEADSZ-?MD5SZ-?FL_BASE-12)/binary, _/binary>> = Bin
// Span start: 12; length: 188 - 16 - 4 - 12 = 156.
const MD5_DIGEST_SPAN_START: usize = 12;
const MD5_DIGEST_SPAN_LEN: usize = 156; // HEADSZ(188) - MD5SZ(16) - FL_BASE(4) - 12
/// OTP `dets_v9.erl`'s `?BIG`, the range passed to legacy `phash/2`.
const LEGACY_DETS_PHASH_RANGE: u64 = 0x03ff_ffff;

/// One DETS object with access to its key at `header.keypos`.
///
/// The decoded tuple is stored once. A validated private index lets
/// [`DetsObject::key`] borrow the key without cloning its term tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetsObject {
    pub(crate) key_index: usize,
    pub(crate) object: Term,
}

impl DetsObject {
    /// Borrow the key tuple element selected by the DETS `keypos`.
    pub fn key(&self) -> &Term {
        let Term::Tuple(elements) = &self.object else {
            unreachable!("DetsObject construction validates tuple shape");
        };
        &elements[self.key_index]
    }

    /// Borrow the full stored object tuple.
    pub fn object(&self) -> &Term {
        &self.object
    }

    /// Consume this value and return the full stored object tuple.
    pub fn into_object(self) -> Term {
        self.object
    }
}

/// A parsed DETS v9 file.
///
/// Header is eagerly parsed; objects are iterated lazily on demand
/// via [`DetsFile::objects`]. The value borrows the supplied byte
/// slice for the duration of iteration.
#[derive(Debug, Clone)]
pub struct DetsFile<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) header: DetsHeader,
}

impl<'a> DetsFile<'a> {
    /// Parsed file header fields.
    pub fn header(&self) -> &DetsHeader {
        &self.header
    }

    /// The underlying byte slice. Useful for tools rendering raw
    /// regions alongside parsed values.
    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Iterate every active object in slot order. Free collections
    /// are skipped silently. The iterator yields `Err` per-object
    /// for malformed payloads (it does not stop on the first
    /// error; callers decide whether to halt).
    pub fn objects(&self) -> impl Iterator<Item = Result<DetsObject, DetsError>> + '_ {
        ObjectIter::new(self)
    }

    /// Look up every object whose key equals `key`.
    ///
    /// The key is compared under Erlang exact equality (`=:=`): two
    /// terms match only when they are structurally identical, so the
    /// integer `1` never matches the float `1.0`. [`Term`]'s derived
    /// `PartialEq` already models `=:=` (it is structural, not term-
    /// order), so this is a plain `==` on the extracted key term --
    /// there is no term-ordering comparison involved.
    ///
    /// Results preserve collection order. For a `set` table at most one
    /// object can match; for `bag` / `duplicate_bag` several may, and
    /// all are returned in the order [`DetsFile::objects`] yields
    /// them. A key that is absent returns an empty vector.
    ///
    /// Lookup reproduces OTP's v9 linear-hash slot calculation and decodes
    /// only the selected collection. Hash collisions are filtered by the
    /// exact key comparison above. ETF does not preserve enough VM-local
    /// information to hash a multi-field native record, and legacy `phash`
    /// cannot reconstruct any native-record definition. Those intrinsic
    /// portability boundaries retain the exact full-file scan.
    ///
    /// # Errors
    ///
    /// Surfaces corruption in the selected slot. Corruption in an unrelated
    /// slot is not consulted, matching OTP point lookup. The exact fallback
    /// for nonportable native-record keys surfaces the first error encountered
    /// by [`DetsFile::objects`], because any slot might carry the requested
    /// key.
    /// Returns the same variants as iteration ([`DetsError::Etf`],
    /// [`DetsError::ObjectNotTuple`], [`DetsError::KeyposOutOfRange`],
    /// and the structural pointer / overflow errors).
    pub fn lookup(&self, key: &Term) -> Result<Vec<DetsObject>, DetsError> {
        let Some(slot) = self.lookup_slot(key)? else {
            return self.lookup_linear(key);
        };

        let mut hits = Vec::new();
        for object in ObjectIter::for_slot(self, slot) {
            let object = object?;
            if object.key() == key {
                hits.push(object);
            }
        }
        Ok(hits)
    }

    fn lookup_linear(&self, key: &Term) -> Result<Vec<DetsObject>, DetsError> {
        let mut hits = Vec::new();
        for object in self.objects() {
            let object = object?;
            if object.key() == key {
                hits.push(object);
            }
        }
        Ok(hits)
    }

    /// Return `None` only when portable hashing is intrinsically unavailable
    /// for this key shape and exact linear fallback is required.
    fn lookup_slot(&self, key: &Term) -> Result<Option<u32>, DetsError> {
        let header = &self.header;
        let Some(m2) = header.m.checked_mul(2) else {
            return Err(invalid_hash_state(header));
        };
        if header.m < 256
            || !header.m.is_power_of_two()
            || !header.n.is_multiple_of(256)
            || !header.next.is_multiple_of(256)
            || header.n >= header.m
            // OTP starts at next=m,n=0, advances next and n together
            // for each split, then doubles m and resets n at rollover.
            || header.next != header.m + header.n
        {
            return Err(invalid_hash_state(header));
        }

        let hash = match self.header.hash_method {
            HashMethod::Phash2 => match portable_hash::phash2(key) {
                Ok(hash) => u64::from(hash),
                Err(error) if hash_requires_linear_fallback(&error) => return Ok(None),
                Err(source) => return Err(DetsError::PortableHash { source }),
            },
            HashMethod::Phash => match portable_hash::phash_range(key, LEGACY_DETS_PHASH_RANGE) {
                Ok(Some(one_based)) => one_based - 1,
                Ok(None) => unreachable!("the DETS legacy phash range is a valid constant"),
                Err(error) if hash_requires_linear_fallback(&error) => return Ok(None),
                Err(source) => return Err(DetsError::PortableHash { source }),
            },
        };

        let base = match header.hash_method {
            HashMethod::Phash2 => (hash as u32) & (header.m - 1),
            HashMethod::Phash => (hash % u64::from(header.m)) as u32,
        };
        let slot = if base < header.n {
            match header.hash_method {
                HashMethod::Phash2 => (hash as u32) & (m2 - 1),
                HashMethod::Phash => (hash % u64::from(m2)) as u32,
            }
        } else {
            base
        };
        if slot >= header.next {
            return Err(invalid_hash_state(header));
        }
        Ok(Some(slot))
    }

    /// Verify the v9(c) header MD5 digest.
    ///
    /// v9(a) and v9(b) files store all-zero bytes at the MD5 field.
    /// OTP sets `has_md5 = false` when that field is all-zero
    /// (`dets_v9.erl` line 514) and gates verification on the flag
    /// (`dets_v9.erl` lines 532-533). This method short-circuits the
    /// same way: if `header.md5 == [0; 16]` it returns `Ok(())`
    /// immediately without computing anything.
    ///
    /// For v9(c) and later files the digest covers the byte span
    /// `bytes[12..168]` (156 bytes), which excludes the leading
    /// freelist pointer, cookie, and `closed_properly` fields, as
    /// well as the MD5 field itself and the trailing `fl_base`
    /// word. The 156-byte length follows from the OTP header
    /// layout: `HEADSZ (188) - MD5SZ (16) - FL_BASE (4) - 12`.
    ///
    /// # Errors
    ///
    /// Returns [`DetsError::Md5Mismatch`] `{ stored, computed }`
    /// when the stored and recomputed digests differ; callers
    /// format the byte arrays for diagnostics as needed.
    pub fn verify_header_md5(&self) -> Result<(), DetsError> {
        let stored = self.header.md5;
        if stored == [0u8; 16] {
            // v9(a) or v9(b): no digest recorded. OTP's has_md5 = false.
            return Ok(());
        }
        let span = &self.bytes[MD5_DIGEST_SPAN_START..MD5_DIGEST_SPAN_START + MD5_DIGEST_SPAN_LEN];
        let computed: [u8; 16] = Md5::digest(span).into();
        if stored == computed {
            Ok(())
        } else {
            Err(DetsError::Md5Mismatch { stored, computed })
        }
    }
}

fn hash_requires_linear_fallback(error: &portable_hash::HashError) -> bool {
    matches!(
        error,
        portable_hash::HashError::NonPortableNativeRecordOrder { .. }
            | portable_hash::HashError::LegacyNativeRecord
    )
}

fn invalid_hash_state(header: &DetsHeader) -> DetsError {
    DetsError::InvalidHashState {
        m: header.m,
        n: header.n,
        next: header.next,
    }
}

/// Parse a DETS v9 file. Strict variant: rejects files with
/// `closed_properly = NotProperlyClosed`, trailer mismatches, and
/// header MD5 digest mismatches (for v9(c)/v9(d) files where the
/// stored MD5 is non-zero).
///
/// This mirrors the header checks OTP performs when `dets:open_file/2`
/// opens an existing file (`dets_v9:check_file_header/2`); it is an
/// offline validation, not OTP's open path itself -- OTP can
/// additionally enter repair/recovery for an unclosed file or a bad
/// free list, which this parser never does.
///
/// Callers wanting to inspect a possibly-corrupt file (one OTP
/// would refuse to open) call [`parse_permissive`].
///
/// # Errors
///
/// Returns [`DetsError::NotClosed`] when the file was not closed
/// cleanly, [`DetsError::TrailerMismatch`] when the trailing file
/// size word is inconsistent with the recorded base offset, and
/// [`DetsError::Md5Mismatch`] when the recomputed header digest
/// differs from the stored value.
pub fn parse(bytes: &[u8]) -> Result<DetsFile<'_>, DetsError> {
    parse_inner(bytes, /* permissive = */ false)
}

/// Permissive variant of [`parse`]. Accepts files with
/// [`ClosedStatus::NotProperlyClosed`], trailer mismatches, and
/// MD5 digest mismatches; the caller inspects
/// [`DetsFile::header`] -> `closed_properly` to discover the
/// unclosed condition, and may call [`DetsFile::verify_header_md5`]
/// explicitly to distinguish corruption from a v9(a)/v9(b) file
/// with no stored digest.
///
/// # Errors
///
/// Still returns structural errors that mean the bytes are not a
/// DETS file at all: [`DetsError::HeaderTruncated`],
/// [`DetsError::NotADetsFile`], [`DetsError::BadVersion`], and
/// similar header-shape failures.
pub fn parse_permissive(bytes: &[u8]) -> Result<DetsFile<'_>, DetsError> {
    parse_inner(bytes, /* permissive = */ true)
}

fn parse_inner(bytes: &[u8], permissive: bool) -> Result<DetsFile<'_>, DetsError> {
    let header = parse_header(bytes)?;

    if !permissive {
        if let ClosedStatus::NotProperlyClosed = header.closed_properly {
            return Err(DetsError::NotClosed);
        }
        let trailer = read_trailer(bytes)?;
        let eof = bytes.len() as u64;
        let expected = eof.checked_sub(u64::from(header.fl_base));
        if expected != Some(u64::from(trailer)) {
            return Err(DetsError::TrailerMismatch {
                trailer,
                eof,
                fl_base: header.fl_base,
            });
        }
    }

    let file = DetsFile { bytes, header };

    // OTP's dets:open_file/2 mandatorily validates the header MD5 digest
    // when has_md5 = true (stored MD5 is non-zero). Per dets_v9.erl
    // check_file_header/2 lines 532-534, mismatches surface as
    // {error, not_a_dets_file}. Strict parse matches this behaviour;
    // permissive parse skips the check so callers can inspect corrupt files.
    if !permissive {
        file.verify_header_md5()?;
    }

    Ok(file)
}
