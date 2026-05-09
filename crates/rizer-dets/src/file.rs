//! Public `DetsFile` value, `parse` / `parse_permissive` entry
//! points, and the `DetsObject` shape produced by iteration.

use crate::error::DetsError;
use crate::header::{ClosedStatus, DetsHeader, parse_header, read_trailer};
use crate::iter::ObjectIter;
use rizer_etf::Term;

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
}

/// Parse a DETS v9 file. Strict variant: rejects files with
/// `closed_properly = NotProperlyClosed` and trailer mismatches.
/// Consumers wanting to inspect a possibly-corrupt file call
/// [`parse_permissive`].
pub fn parse(bytes: &[u8]) -> Result<DetsFile<'_>, DetsError> {
    parse_inner(bytes, /* permissive = */ false)
}

/// Permissive variant of [`parse`]. Accepts files with
/// `NotProperlyClosed` and trailer mismatches; the caller
/// inspects `header().closed_properly` to discover the
/// condition.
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

    Ok(DetsFile { bytes, header })
}
