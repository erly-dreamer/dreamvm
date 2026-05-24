//! Public `DetsFile` value, `parse` / `parse_permissive` entry
//! points, and the `DetsObject` shape produced by iteration.

use crate::error::DetsError;
use crate::header::{ClosedStatus, DetsHeader, parse_header, read_trailer};
use crate::iter::ObjectIter;
use md5::{Digest as _, Md5};
use rizer_etf::Term;

// Constants from dets.hrl. ?HEADSZ = 56 + 28*4 + 16 + 4 = 188;
// ?MD5SZ = 16; ?FL_BASE = 4. Digested span per dets_v9.erl line 477:
//   <<_:12/binary, MD5DigestedPart:(?HEADSZ-?MD5SZ-?FL_BASE-12)/binary, _/binary>> = Bin
// Span start: 12; length: 188 - 16 - 4 - 12 = 156.
const MD5_DIGEST_SPAN_START: usize = 12;
const MD5_DIGEST_SPAN_LEN: usize = 156; // HEADSZ(188) - MD5SZ(16) - FL_BASE(4) - 12

/// One DETS object plus its key. The key is the tuple element at
/// `header.keypos` (1-indexed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetsObject {
    /// The key extracted from the stored tuple at `keypos`.
    pub key: Term,
    /// The full stored object (always a tuple).
    pub object: Term,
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

    /// Iterate every active object in slot order. Free
    /// collections are skipped silently. The iterator yields
    /// `Err` per-object for malformed payloads (it does not
    /// stop on the first error; consumers decide).
    pub fn objects(&self) -> impl Iterator<Item = Result<DetsObject, DetsError>> + '_ {
        ObjectIter::new(self)
    }

    /// Verify the v9(c) header MD5 digest.
    ///
    /// v9(a) and v9(b) files store all-zero bytes at the MD5 field.
    /// OTP short-circuits on `has_md5 = false` (`dets_v9.erl` line 515)
    /// and so do we: if `header.md5 == [0; 16]` this returns `Ok(())`
    /// immediately without computing anything.
    ///
    /// For v9(c) and later files the digest covers the byte span
    /// `bytes[12..168]` (156 bytes), which excludes the leading
    /// `FreelistsPointer`, `Cookie`, and `ClosedProperly` fields as well
    /// as the MD5 field itself and the trailing `FlBase` word --
    /// per `dets_v9.erl` line 477 and `dets.hrl` defines:
    /// `?HEADSZ(188) - ?MD5SZ(16) - ?FL_BASE(4) - 12 = 156`.
    ///
    /// Returns `Err(DetsError::Md5Mismatch { stored, computed })` when
    /// the stored and recomputed digests differ; callers format the byte
    /// arrays as needed for diagnostics.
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

/// Parse a DETS v9 file. Strict variant: rejects files with
/// `closed_properly = NotProperlyClosed`, trailer mismatches, and
/// header MD5 digest mismatches (for v9(c)/v9(d) files where the
/// stored MD5 is non-zero). Matches OTP's `dets:open_file/2` ->
/// `dets_v9.erl::check_file_header/2` lines 532-534 behaviour.
/// Consumers wanting to inspect a possibly-corrupt file call
/// [`parse_permissive`].
pub fn parse(bytes: &[u8]) -> Result<DetsFile<'_>, DetsError> {
    parse_inner(bytes, /* permissive = */ false)
}

/// Permissive variant of [`parse`]. Accepts files with
/// `NotProperlyClosed`, trailer mismatches, and MD5 digest
/// mismatches; the caller inspects `header().closed_properly` to
/// discover the unclosed condition, and may call
/// `verify_header_md5()` explicitly if it needs to distinguish
/// corruption from a v9(a)/v9(b) file.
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
