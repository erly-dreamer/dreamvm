//! Private storage for whole-byte BEAM binaries.
//!
//! Value-facing APIs project a byte slice. The backing window stays private so
//! offsets cannot leak into codecs, comparison, hashing, or native APIs. A
//! large whole-byte value repacked from an unaligned bit offset also retains
//! its original root: OTP exposes that ownership through
//! `binary:referenced_byte_size/1` even though consumers need aligned bytes.

use std::sync::Arc;

/// OTP's largest on-heap binary, in bytes (`ERL_ONHEAP_BINARY_LIMIT`).
pub(crate) const ON_HEAP_BINARY_LIMIT: usize = 64;

type BinaryMatchParts = (Arc<[u8]>, usize, usize, Option<Arc<[u8]>>);

/// One whole-byte binary value over immutable shared storage.
#[derive(Clone)]
pub(crate) struct BinaryData {
    backing: Arc<[u8]>,
    byte_offset: usize,
    byte_len: usize,
    /// Original refcounted storage retained by an unaligned repack.
    ///
    /// `backing` remains the canonical aligned value bytes. This additional
    /// owner exists only above OTP's small-binary threshold, where ERTS keeps
    /// the original `BinRef` even though `enif_inspect_binary` must present an
    /// aligned temporary byte view.
    retained_root: Option<Arc<[u8]>>,
}

impl BinaryData {
    #[inline]
    pub(crate) fn from_vec(bytes: Vec<u8>) -> Self {
        let backing: Arc<[u8]> = bytes.into();
        let byte_len = backing.len();
        Self {
            backing,
            byte_offset: 0,
            byte_len,
            retained_root: None,
        }
    }

    #[inline]
    pub(crate) fn from_arc(backing: Arc<[u8]>) -> Self {
        let byte_len = backing.len();
        Self {
            backing,
            byte_offset: 0,
            byte_len,
            retained_root: None,
        }
    }

    /// Build canonical aligned bytes while retaining an unaligned source root.
    ///
    /// The caller applies this only above [`ON_HEAP_BINARY_LIMIT`]. Smaller
    /// extracted values must use [`Self::from_vec`] so the original root can be
    /// released, matching `erts_build_sub_bitstring`.
    #[inline]
    pub(crate) fn from_repacked(bytes: Vec<u8>, retained_root: Arc<[u8]>) -> Self {
        debug_assert!(bytes.len() > ON_HEAP_BINARY_LIMIT);
        let backing: Arc<[u8]> = bytes.into();
        let byte_len = backing.len();
        Self {
            backing,
            byte_offset: 0,
            byte_len,
            retained_root: Some(retained_root),
        }
    }

    /// Build the byte-aligned value at `offset..offset + len`.
    ///
    /// OTP's `erts_build_sub_bitstring` copies values of at most 64 bytes into
    /// an on-heap binary. Larger values retain the original refcounted binary.
    /// Mirroring that threshold is observable through
    /// `binary:referenced_byte_size/1` and prevents tiny slices from retaining
    /// arbitrarily large parents.
    #[inline]
    pub(crate) fn subrange(&self, offset: usize, len: usize) -> Option<Self> {
        let end = offset.checked_add(len)?;
        if end > self.byte_len {
            return None;
        }

        if len <= ON_HEAP_BINARY_LIMIT {
            return Some(Self::from_vec(self.as_slice()[offset..end].to_vec()));
        }

        Some(Self {
            backing: Arc::clone(&self.backing),
            byte_offset: self
                .byte_offset
                .checked_add(offset)
                .expect("validated binary subrange offset must not overflow"),
            byte_len: len,
            retained_root: self.retained_root.clone(),
        })
    }

    /// Build an aligned byte range while preserving an earlier unaligned root.
    ///
    /// A small result always copies and releases `retained_root`. A larger
    /// result keeps it, so nested subranges continue to report and retain the
    /// same original allocation.
    #[inline]
    pub(crate) fn from_arc_range_with_retained(
        backing: Arc<[u8]>,
        byte_offset: usize,
        byte_len: usize,
        retained_root: Option<Arc<[u8]>>,
    ) -> Self {
        let range_end = byte_offset
            .checked_add(byte_len)
            .expect("validated binary byte range must not overflow");
        assert!(
            range_end <= backing.len(),
            "validated binary byte range must fit its backing"
        );
        if byte_offset == 0 && byte_len == backing.len() && retained_root.is_none() {
            return Self::from_arc(backing);
        }
        if byte_len <= ON_HEAP_BINARY_LIMIT {
            return Self::from_vec(backing[byte_offset..range_end].to_vec());
        }
        Self {
            backing,
            byte_offset,
            byte_len,
            retained_root,
        }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[u8] {
        let range_end = self
            .byte_offset
            .checked_add(self.byte_len)
            .expect("binary window invariant must not overflow");
        &self.backing[self.byte_offset..range_end]
    }

    #[inline]
    pub(crate) fn referenced_byte_size(&self) -> usize {
        self.retained_root.as_ref().unwrap_or(&self.backing).len()
    }

    #[inline]
    pub(crate) fn match_parts(&self) -> BinaryMatchParts {
        (
            Arc::clone(&self.backing),
            self.byte_offset,
            self.byte_len,
            self.retained_root.clone(),
        )
    }
}

impl std::fmt::Debug for BinaryData {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_slice().fmt(formatter)
    }
}
