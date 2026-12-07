#![forbid(unsafe_code)]

//! ABI contracts that keep a dev leaf `cdylib` compatible with its loading
//! `dreamvm` host: the `64`-byte `.dreamvm_abi_stamp` ([`AbiStamp`]) that a
//! file preflight verifies byte-for-byte before `dlopen` maps the library and
//! the pinned loader re-verifies on the mapped `__DREAMVM_ABI_STAMP` symbol
//! before registration, plus the versioned `#[repr(C)]`
//! [`DreamDevHostVtable`] the leaf calls back through (`ADR 0066`). Digests
//! use the pure `const fn` single-chunk BLAKE3 below.

use core::any::Any;
use core::ffi::c_void;
use core::fmt;

use dreamvm_core_bif::CoreBifRegistration;
pub use dreamvm_core_bif::dev_abi::DevStaticStr;
use dreamvm_core_bif::dev_abi::{
    DEV_ABI_CONSTANTS_WORD_COUNT, DEV_ABI_LAYOUT_WORD_COUNT, DevReentrantBifRegistration,
    dev_abi_constants_words, dev_abi_layout_words,
};
use dreamvm_core_heap::cold_resources::ResourceLayoutMeta;
use dreamvm_core_word::{HeaderWord, RawWord, TAG_MASK};

/// Exact magic prefix at bytes `0..8` of every `.dreamvm_abi_stamp`.
pub const ABI_STAMP_MAGIC: [u8; 8] = *b"DRMDEV01";

/// Current `.dreamvm_abi_stamp` wire revision.
pub const ABI_STAMP_FORMAT_VERSION: u32 = 5;

/// Enabled `dreamvm-host-runtime` features that change type layouts across the
/// dev-reload boundary (comma-separated, sorted). A leaf `cdylib` must be
/// built with exactly this set.
pub const ABI_FEATURES: &str = env!("DREAMVM_DEV_ABI_FEATURES");

/// Target, profile, SDK version, and [`ABI_FEATURES`] folded into
/// [`AbiStamp::target_profile_digest`].
const HOST_BUILD_IDENTITY: &str = concat!(
    env!("DREAMVM_DEV_TARGET"),
    "::",
    env!("DREAMVM_DEV_PROFILE_FLAGS"),
    "::dreamvm=",
    env!("CARGO_PKG_VERSION"),
    "::features=",
    env!("DREAMVM_DEV_ABI_FEATURES")
);

const _: () = assert!(
    HOST_BUILD_IDENTITY.len() <= 1024,
    "the build identity must fit one BLAKE3 chunk"
);

/// Current `DreamDevHostVtable` wire revision.
pub const DEV_HOST_VTABLE_VERSION: u32 = 6;

/// Layout revision of the Rustler shim's `CoreResourceDomain`, which a leaf
/// reads in the host's own allocation. The shim depends on this crate, so the
/// stamp cannot measure the type itself. Bump this whenever the fields of
/// `CoreResourceDomain`, or of a shim type it holds, change.
pub const RUSTLER_DOMAIN_LAYOUT_REVISION: u64 = 2;

/// Symbol name exported by every `dreamvm_dev_reload` leaf `cdylib` carrying its `64 B` [`AbiStamp`].
pub const ABI_STAMP_SYMBOL: &str = "__DREAMVM_ABI_STAMP";

/// Symbol name exported by every `dreamvm_dev_reload` leaf `cdylib` to register its callbacks.
pub const DEV_REGISTER_SYMBOL: &str = "__dreamvm_dev_register";

// ============================================================================
// Spec-Exact Single-Chunk (`<= 64 B` block loop, up to `1024 B`) `const fn` BLAKE3
// ============================================================================

const BLAKE3_IV: [u32; 8] = [
    0x6A09_E667,
    0xBB67_AE85,
    0x3C6E_F372,
    0xA54F_F53A,
    0x510E_527F,
    0x9B05_688C,
    0x1F83_D9AB,
    0x5BE0_CD19,
];

const CHUNK_START: u32 = 1 << 0;
const CHUNK_END: u32 = 1 << 1;
const ROOT: u32 = 1 << 3;

const MSG_PERM: [usize; 16] = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];

#[inline]
const fn g(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, mx: u32, my: u32) {
    s[a] = s[a].wrapping_add(s[b]).wrapping_add(mx);
    s[d] = (s[d] ^ s[a]).rotate_right(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_right(12);
    s[a] = s[a].wrapping_add(s[b]).wrapping_add(my);
    s[d] = (s[d] ^ s[a]).rotate_right(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_right(7);
}

#[inline]
const fn round(s: &mut [u32; 16], m: &[u32; 16]) {
    g(s, 0, 4, 8, 12, m[0], m[1]);
    g(s, 1, 5, 9, 13, m[2], m[3]);
    g(s, 2, 6, 10, 14, m[4], m[5]);
    g(s, 3, 7, 11, 15, m[6], m[7]);
    g(s, 0, 5, 10, 15, m[8], m[9]);
    g(s, 1, 6, 11, 12, m[10], m[11]);
    g(s, 2, 7, 8, 13, m[12], m[13]);
    g(s, 3, 4, 9, 14, m[14], m[15]);
}

#[inline]
const fn permute(m: &mut [u32; 16]) {
    let prev = *m;
    let mut i = 0;
    while i < 16 {
        m[i] = prev[MSG_PERM[i]];
        i += 1;
    }
}

#[inline]
const fn compress(cv: &[u32; 8], block_words: &[u32; 16], block_len: u32, flags: u32) -> [u32; 16] {
    let mut s = [
        cv[0],
        cv[1],
        cv[2],
        cv[3],
        cv[4],
        cv[5],
        cv[6],
        cv[7],
        BLAKE3_IV[0],
        BLAKE3_IV[1],
        BLAKE3_IV[2],
        BLAKE3_IV[3],
        0,
        0,
        block_len,
        flags,
    ];
    let mut m = *block_words;
    let mut r = 0;
    while r < 7 {
        round(&mut s, &m);
        if r < 6 {
            permute(&mut m);
        }
        r += 1;
    }
    let mut i = 0;
    while i < 8 {
        s[i] ^= s[i + 8];
        s[i + 8] ^= cv[i];
        i += 1;
    }
    s
}

/// Computes the spec-exact 32-byte BLAKE3 digest of `input` (`<= 1024` bytes) at `const` time.
///
/// # Panics
///
/// Panics if `input.len() > 1024`.
#[must_use]
pub const fn blake3_single_chunk(input: &[u8]) -> [u8; 32] {
    assert!(
        input.len() <= 1024,
        "AbiStamp BLAKE3 input must fit in a single 1024-byte chunk"
    );
    let mut cv = BLAKE3_IV;
    let total = input.len();
    let mut offset = 0usize;

    loop {
        let take = if total - offset > 64 {
            64
        } else {
            total - offset
        };
        let is_first = offset == 0;
        let is_last = offset + take == total;

        let mut block = [0u8; 64];
        let mut b = 0;
        while b < take {
            block[b] = input[offset + b];
            b += 1;
        }
        let mut words = [0u32; 16];
        let mut w = 0;
        while w < 16 {
            words[w] = u32::from_le_bytes([
                block[w * 4],
                block[w * 4 + 1],
                block[w * 4 + 2],
                block[w * 4 + 3],
            ]);
            w += 1;
        }
        let mut flags = 0u32;
        if is_first {
            flags |= CHUNK_START;
        }
        if is_last {
            flags |= CHUNK_END | ROOT;
            let out_words = compress(&cv, &words, take as u32, flags);
            let mut out = [0u8; 32];
            let mut i = 0;
            while i < 8 {
                let le = out_words[i].to_le_bytes();
                out[i * 4] = le[0];
                out[i * 4 + 1] = le[1];
                out[i * 4 + 2] = le[2];
                out[i * 4 + 3] = le[3];
                i += 1;
            }
            return out;
        }
        let next = compress(&cv, &words, take as u32, flags);
        let mut i = 0;
        while i < 8 {
            cv[i] = next[i];
            i += 1;
        }
        offset += take;
    }
}

#[inline]
const fn blake3_16(input: &[u8]) -> [u8; 16] {
    let full = blake3_single_chunk(input);
    let mut out = [0u8; 16];
    let mut i = 0;
    while i < 16 {
        out[i] = full[i];
        i += 1;
    }
    out
}

const DEV_ABI_LAYOUT_BYTES: usize = DEV_ABI_LAYOUT_WORD_COUNT * 8;
const DEV_ABI_CONSTANTS_BYTES: usize = DEV_ABI_CONSTANTS_WORD_COUNT * 8;
const REBORROWED_RUST_LAYOUT_WORDS: usize = 16;
const REBORROWED_RUST_LAYOUT_BYTES: usize = REBORROWED_RUST_LAYOUT_WORDS * 8;
const RUSTLER_DOMAIN_REVISION_OFFSET: usize = 40 + 16 + 16 + REBORROWED_RUST_LAYOUT_BYTES;
const CORE_WORD_DIGEST_INPUT_BYTES: usize = RUSTLER_DOMAIN_REVISION_OFFSET + 8;

const _: () = assert!(
    DEV_ABI_LAYOUT_BYTES <= 1024,
    "dev_abi layout words must fit in one 1024-byte BLAKE3 chunk"
);
const _: () = assert!(
    DEV_ABI_CONSTANTS_BYTES <= 1024,
    "dev_abi constants words must fit in one 1024-byte BLAKE3 chunk"
);
const _: () = assert!(
    CORE_WORD_DIGEST_INPUT_BYTES <= 1024,
    "core_word_abi_digest input must fit in one 1024-byte BLAKE3 chunk"
);

#[inline]
const fn reborrowed_rust_layout_words() -> [u64; REBORROWED_RUST_LAYOUT_WORDS] {
    #[cfg(feature = "beam-core")]
    {
        use core::mem::{align_of, size_of};
        use std::sync::Arc;

        use dreamvm_core_bif::dev_abi::DevLiveViewProvider;
        use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
        use dreamvm_core_heap::region::{OffHeapBinTable, TrackedBinBox};
        use dreamvm_core_word::{AtomTable, NodeIdentityTable};
        use dreamvm_resources::core_resource::CoreResourceOwner;

        [
            size_of::<AtomTable>() as u64,
            align_of::<AtomTable>() as u64,
            size_of::<NodeIdentityTable>() as u64,
            align_of::<NodeIdentityTable>() as u64,
            size_of::<SharedColdResourceTable>() as u64,
            align_of::<SharedColdResourceTable>() as u64,
            size_of::<CoreResourceOwner>() as u64,
            align_of::<CoreResourceOwner>() as u64,
            size_of::<TrackedBinBox>() as u64,
            align_of::<TrackedBinBox>() as u64,
            size_of::<Arc<TrackedBinBox>>() as u64,
            align_of::<Arc<TrackedBinBox>>() as u64,
            size_of::<OffHeapBinTable>() as u64,
            align_of::<OffHeapBinTable>() as u64,
            size_of::<DevLiveViewProvider>() as u64,
            align_of::<DevLiveViewProvider>() as u64,
        ]
    }
    #[cfg(not(feature = "beam-core"))]
    {
        [0u64; REBORROWED_RUST_LAYOUT_WORDS]
    }
}

#[inline]
const fn u64_words_to_le_bytes<const N: usize, const B: usize>(words: [u64; N]) -> [u8; B] {
    assert!(B == N * 8, "byte buffer length must equal N * 8");
    let mut out = [0u8; B];
    let mut i = 0;
    while i < N {
        let le = words[i].to_le_bytes();
        let mut j = 0;
        while j < 8 {
            out[i * 8 + j] = le[j];
            j += 1;
        }
        i += 1;
    }
    out
}

/// Computes a `16`-byte BLAKE3 digest over the recorded `dreamvm-core-word`
/// layout dimensions (`RawWord` size and alignment, `HeaderWord` size,
/// `TAG_MASK`, `CoreBifRegistration`'s size), the `dreamvm_core_bif::dev_abi`
/// reentrant C-ABI layout and discriminant snapshots, reborrowed Rust handle
/// layouts, and [`RUSTLER_DOMAIN_LAYOUT_REVISION`]. Other type revisions that
/// these dimensions cannot see are covered by the stamp's format versions.
#[must_use]
pub const fn core_word_abi_digest() -> [u8; 16] {
    blake3_16(&core_word_digest_input())
}

const fn core_word_digest_input() -> [u8; CORE_WORD_DIGEST_INPUT_BYTES] {
    let layout_bytes: [u8; DEV_ABI_LAYOUT_BYTES] = u64_words_to_le_bytes(dev_abi_layout_words());
    let const_bytes: [u8; DEV_ABI_CONSTANTS_BYTES] =
        u64_words_to_le_bytes(dev_abi_constants_words());
    let layout_digest = blake3_16(&layout_bytes);
    let const_digest = blake3_16(&const_bytes);

    let mut buf = [0u8; CORE_WORD_DIGEST_INPUT_BYTES];
    let sz_word = (core::mem::size_of::<RawWord>() as u64).to_le_bytes();
    let al_word = (core::mem::align_of::<RawWord>() as u64).to_le_bytes();
    let sz_hdr = (core::mem::size_of::<HeaderWord>() as u64).to_le_bytes();
    let tag_mask = TAG_MASK.to_le_bytes();
    let sz_reg = (core::mem::size_of::<CoreBifRegistration>() as u64).to_le_bytes();
    let mut i = 0;
    while i < 8 {
        buf[i] = sz_word[i];
        buf[8 + i] = al_word[i];
        buf[16 + i] = sz_hdr[i];
        buf[24 + i] = tag_mask[i];
        buf[32 + i] = sz_reg[i];
        i += 1;
    }
    let mut k = 0;
    while k < 16 {
        buf[40 + k] = layout_digest[k];
        buf[56 + k] = const_digest[k];
        k += 1;
    }
    let rust_layout_bytes: [u8; REBORROWED_RUST_LAYOUT_BYTES] =
        u64_words_to_le_bytes(reborrowed_rust_layout_words());
    let mut r = 0;
    while r < REBORROWED_RUST_LAYOUT_BYTES {
        buf[72 + r] = rust_layout_bytes[r];
        r += 1;
    }
    let domain_revision = RUSTLER_DOMAIN_LAYOUT_REVISION.to_le_bytes();
    let mut d = 0;
    while d < 8 {
        buf[RUSTLER_DOMAIN_REVISION_OFFSET + d] = domain_revision[d];
        d += 1;
    }
    buf
}

/// Exact `64`-byte `.dreamvm_abi_stamp` verified before invoking `__dreamvm_dev_register` (`ADR 0066`).
#[repr(C, align(8))]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct AbiStamp {
    /// Fixed `"DRMDEV01"` magic header.
    pub magic: [u8; 8],
    /// Stamp layout revision (`ABI_STAMP_FORMAT_VERSION`).
    pub format_version: u32,
    /// Host vtable ABI revision (`DEV_HOST_VTABLE_VERSION`).
    pub vtable_version: u32,
    /// Truncated 128-bit BLAKE3 digest of `rustc -vV` (compiler version + commit hash + LLVM).
    pub rustc_digest: [u8; 16],
    /// Truncated 128-bit BLAKE3 digest of `TARGET` + `PROFILE` + `OPT_LEVEL`,
    /// the SDK version, and the layout-relevant runtime features.
    pub target_profile_digest: [u8; 16],
    /// Truncated 128-bit BLAKE3 digest of the layouts host and leaf share
    /// ([`core_word_abi_digest`]).
    pub core_word_digest: [u8; 16],
}

const _: () = assert!(core::mem::size_of::<AbiStamp>() == 64);

/// Detailed reason why a candidate `cdylib`'s `.dreamvm_abi_stamp` was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AbiStampMismatch {
    /// Missing or corrupted `"DRMDEV01"` magic header.
    InvalidMagic {
        /// Observed 8-byte header.
        found: [u8; 8],
    },
    /// `.dreamvm_abi_stamp` or `DreamDevHostVtable` format version mismatch.
    VersionMismatch {
        /// Host `(format_version, vtable_version)`.
        expected: (u32, u32),
        /// Candidate `(format_version, vtable_version)`.
        found: (u32, u32),
    },
    /// Leaf `cdylib` was compiled with a different `rustc` version or commit hash.
    RustcMismatch,
    /// Leaf `cdylib` was compiled for a different target triple, profile, SDK
    /// version, or runtime feature set.
    BuildMismatch,
    /// A layout covered by [`core_word_abi_digest`] diverged.
    CoreWordAbiMismatch,
}

impl fmt::Display for AbiStampMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic { found } => {
                write!(f, "invalid .dreamvm_abi_stamp magic header: {found:02x?}")
            }
            Self::VersionMismatch { expected, found } => write!(
                f,
                ".dreamvm_abi_stamp version mismatch: host expects {:?}, library has {:?}",
                expected, found
            ),
            Self::RustcMismatch => write!(
                f,
                "rustc version/commit mismatch between running `dreamvm` host and leaf dev cdylib \
                 (rebuild with matching rustc {})",
                env!("DREAMVM_DEV_RUSTC_VV")
            ),
            Self::BuildMismatch => write!(
                f,
                "leaf cdylib was built for a different target, profile, DREAM version, or \
                 runtime feature set (host target={}, profile family:opt={}, dreamvm={}, \
                 features={}); rebuild it with exactly these `dreamvm-host-runtime` features",
                env!("DREAMVM_DEV_TARGET"),
                env!("DREAMVM_DEV_PROFILE_FLAGS"),
                env!("CARGO_PKG_VERSION"),
                ABI_FEATURES
            ),
            Self::CoreWordAbiMismatch => {
                write!(
                    f,
                    "leaf cdylib was built from DREAM sources whose shared type layouts differ \
                     from the running host's (ABI layout digest mismatch); rebuild both from \
                     the same sources"
                )
            }
        }
    }
}

impl std::error::Error for AbiStampMismatch {}

impl AbiStamp {
    /// Compile-time stamp of the running host process.
    pub const HOST: Self = Self::from_parts(
        env!("DREAMVM_DEV_RUSTC_VV").as_bytes(),
        HOST_BUILD_IDENTITY.as_bytes(),
    );

    /// Deterministically constructs an [`AbiStamp`] from raw `rustc` and build-identity
    /// (target, profile, SDK version, runtime features) slices.
    ///
    /// # Panics
    ///
    /// Panics when either slice exceeds the 1024-byte single-BLAKE3-chunk
    /// limit [`blake3_single_chunk`] enforces.
    #[must_use]
    pub const fn from_parts(rustc_vv: &[u8], target_and_profile: &[u8]) -> Self {
        Self {
            magic: ABI_STAMP_MAGIC,
            format_version: ABI_STAMP_FORMAT_VERSION,
            vtable_version: DEV_HOST_VTABLE_VERSION,
            rustc_digest: blake3_16(rustc_vv),
            target_profile_digest: blake3_16(target_and_profile),
            core_word_digest: core_word_abi_digest(),
        }
    }

    /// Encodes this stamp into its exact `64`-byte wire array.
    #[must_use]
    pub const fn to_bytes(self) -> [u8; 64] {
        let mut out = [0u8; 64];
        let mut i = 0;
        while i < 8 {
            out[i] = self.magic[i];
            i += 1;
        }
        let fv = self.format_version.to_le_bytes();
        let vv = self.vtable_version.to_le_bytes();
        let mut j = 0;
        while j < 4 {
            out[8 + j] = fv[j];
            out[12 + j] = vv[j];
            j += 1;
        }
        let mut k = 0;
        while k < 16 {
            out[16 + k] = self.rustc_digest[k];
            out[32 + k] = self.target_profile_digest[k];
            out[48 + k] = self.core_word_digest[k];
            k += 1;
        }
        out
    }

    /// Decodes a `64`-byte `.dreamvm_abi_stamp` array without `unsafe` casts.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 64]) -> Self {
        let mut magic = [0u8; 8];
        let mut i = 0;
        while i < 8 {
            magic[i] = bytes[i];
            i += 1;
        }
        let format_version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let vtable_version = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let mut rustc_digest = [0u8; 16];
        let mut target_profile_digest = [0u8; 16];
        let mut core_word_digest = [0u8; 16];
        let mut k = 0;
        while k < 16 {
            rustc_digest[k] = bytes[16 + k];
            target_profile_digest[k] = bytes[32 + k];
            core_word_digest[k] = bytes[48 + k];
            k += 1;
        }
        Self {
            magic,
            format_version,
            vtable_version,
            rustc_digest,
            target_profile_digest,
            core_word_digest,
        }
    }

    /// Verifies `candidate` byte-for-byte against `expected` (usually [`AbiStamp::HOST`]).
    ///
    /// # Errors
    ///
    /// Returns [`AbiStampMismatch`] describing the exact field that diverged.
    pub fn verify(&self, candidate: &Self) -> Result<(), AbiStampMismatch> {
        if candidate.magic != ABI_STAMP_MAGIC {
            return Err(AbiStampMismatch::InvalidMagic {
                found: candidate.magic,
            });
        }
        if (candidate.format_version, candidate.vtable_version)
            != (self.format_version, self.vtable_version)
        {
            return Err(AbiStampMismatch::VersionMismatch {
                expected: (self.format_version, self.vtable_version),
                found: (candidate.format_version, candidate.vtable_version),
            });
        }
        if candidate.rustc_digest != self.rustc_digest {
            return Err(AbiStampMismatch::RustcMismatch);
        }
        if candidate.target_profile_digest != self.target_profile_digest {
            return Err(AbiStampMismatch::BuildMismatch);
        }
        if candidate.core_word_digest != self.core_word_digest {
            return Err(AbiStampMismatch::CoreWordAbiMismatch);
        }
        debug_assert_eq!(self.to_bytes(), candidate.to_bytes());
        Ok(())
    }

    /// Locates and verifies the `64`-byte `__DREAMVM_ABI_STAMP` record in raw `.so` / `.dylib`
    /// file bytes on disk **before** `libc::dlopen` maps or initializes the library (`ADR 0066`).
    ///
    /// For ELF and Mach-O shared libraries with symbol tables, resolves `__DREAMVM_ABI_STAMP`
    /// directly by symbol address and section file offset so unrelated `"DRMDEV01"` strings in
    /// `.rodata` or debuginfo never trigger false-positive rejections. When no binary symbol table
    /// is present (such as raw test fixtures), scans for `"DRMDEV01"` candidates and accepts if
    /// any 64-byte record matches `self`.
    ///
    /// # Errors
    ///
    /// Returns [`PinnedDlopenError::MissingSymbol`] if no 64-byte stamp is present, or
    /// [`PinnedDlopenError::AbiMismatch`] if the stamp mismatches `self`.
    pub fn verify_cdylib_bytes_before_dlopen(
        &self,
        file_bytes: &[u8],
    ) -> Result<(), PinnedDlopenError> {
        if file_bytes.len() < 64 {
            return Err(PinnedDlopenError::MissingSymbol {
                symbol: ABI_STAMP_SYMBOL,
                detail: format!(
                    "shared library is truncated ({} bytes < 64-byte .dreamvm_abi_stamp)",
                    file_bytes.len()
                ),
            });
        }

        // 1. Prefer exact symbol-table lookup for ELF and Mach-O shared libraries so
        //    `.rodata` / debuginfo strings containing `"DRMDEV01"` cannot cause false positives.
        if let Some(symbol_lookup) = locate_abi_stamp_symbol_bytes(file_bytes) {
            return match symbol_lookup {
                Ok(raw) => self
                    .verify(&Self::from_bytes(raw))
                    .map_err(PinnedDlopenError::AbiMismatch),
                Err(detail) => Err(PinnedDlopenError::MissingSymbol {
                    symbol: ABI_STAMP_SYMBOL,
                    detail,
                }),
            };
        }

        // 2. Fallback scan for synthetic test images or stripped binaries without a symbol table:
        //    succeed if any `"DRMDEV01"` 64-byte window matches `self`, otherwise report the most
        //    specific mismatch observed.
        let mut best_mismatch: Option<(u8, AbiStampMismatch)> = None;
        let mut pos = 0usize;
        while pos + 64 <= file_bytes.len() {
            if file_bytes[pos..pos + 8] == ABI_STAMP_MAGIC {
                let mut raw = [0u8; 64];
                raw.copy_from_slice(&file_bytes[pos..pos + 64]);
                match self.verify(&Self::from_bytes(raw)) {
                    Ok(()) => return Ok(()),
                    Err(err) => {
                        let rank = mismatch_specificity(&err);
                        if best_mismatch.as_ref().is_none_or(|(r, _)| rank > *r) {
                            best_mismatch = Some((rank, err));
                        }
                    }
                }
                pos += 8;
            } else {
                pos += 1;
            }
        }
        if let Some((_, err)) = best_mismatch {
            return Err(PinnedDlopenError::AbiMismatch(err));
        }
        Err(PinnedDlopenError::MissingSymbol {
            symbol: ABI_STAMP_SYMBOL,
            detail: "no 64-byte .dreamvm_abi_stamp found in binary before dlopen".to_owned(),
        })
    }
}

fn mismatch_specificity(err: &AbiStampMismatch) -> u8 {
    match err {
        AbiStampMismatch::InvalidMagic { .. } => 0,
        AbiStampMismatch::VersionMismatch { .. } => 1,
        AbiStampMismatch::RustcMismatch => 2,
        AbiStampMismatch::BuildMismatch => 3,
        AbiStampMismatch::CoreWordAbiMismatch => 4,
    }
}

/// Attempts to locate the 64-byte `__DREAMVM_ABI_STAMP` symbol in an ELF or Mach-O image.
///
/// Returns `None` when `bytes` does not carry a parseable ELF or Mach-O symbol table (allowing
/// callers to fall back to a magic scan). Returns `Some(Ok(stamp_bytes))` when found, or
/// `Some(Err(detail))` when a valid binary has a symbol table but omits `__DREAMVM_ABI_STAMP`.
fn locate_abi_stamp_symbol_bytes(bytes: &[u8]) -> Option<Result<[u8; 64], String>> {
    if bytes.starts_with(b"\x7fELF") {
        return locate_elf_abi_stamp(bytes);
    }
    if bytes.len() >= 4 {
        let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if magic == 0xFEED_FACF || magic == 0xCFFA_EDFE {
            return locate_macho64_abi_stamp(bytes, magic == 0xFEED_FACF);
        }
    }
    None
}

fn read_u16_end(bytes: &[u8], off: usize, le: bool) -> Option<u16> {
    let slice: [u8; 2] = bytes.get(off..off + 2)?.try_into().ok()?;
    Some(if le {
        u16::from_le_bytes(slice)
    } else {
        u16::from_be_bytes(slice)
    })
}

fn read_u32_end(bytes: &[u8], off: usize, le: bool) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
    Some(if le {
        u32::from_le_bytes(slice)
    } else {
        u32::from_be_bytes(slice)
    })
}

fn read_u64_end(bytes: &[u8], off: usize, le: bool) -> Option<u64> {
    let slice: [u8; 8] = bytes.get(off..off + 8)?.try_into().ok()?;
    Some(if le {
        u64::from_le_bytes(slice)
    } else {
        u64::from_be_bytes(slice)
    })
}

fn cstr_at(table: &[u8], offset: usize) -> Option<&str> {
    let tail = table.get(offset..)?;
    let nul = tail.iter().position(|&b| b == 0)?;
    core::str::from_utf8(&tail[..nul]).ok()
}

fn locate_elf_abi_stamp(bytes: &[u8]) -> Option<Result<[u8; 64], String>> {
    let class = *bytes.get(4)?;
    let data = *bytes.get(5)?;
    let le = match data {
        1 => true,
        2 => false,
        _ => return None,
    };
    let is_64 = match class {
        1 => false,
        2 => true,
        _ => return None,
    };

    let (e_shoff, e_shentsize, e_shnum) = if is_64 {
        (
            usize::try_from(read_u64_end(bytes, 40, le)?).ok()?,
            usize::from(read_u16_end(bytes, 58, le)?),
            usize::from(read_u16_end(bytes, 60, le)?),
        )
    } else {
        (
            usize::try_from(read_u32_end(bytes, 32, le)?).ok()?,
            usize::from(read_u16_end(bytes, 46, le)?),
            usize::from(read_u16_end(bytes, 48, le)?),
        )
    };
    let min_shdr = if is_64 { 64 } else { 40 };
    if e_shoff == 0 || e_shnum == 0 || e_shentsize < min_shdr {
        return None;
    }
    let sh_end = e_shoff.checked_add(e_shentsize.checked_mul(e_shnum)?)?;
    if sh_end > bytes.len() {
        return None;
    }

    struct ElfSection {
        sh_type: u32,
        sh_addr: u64,
        sh_offset: u64,
        sh_size: u64,
        sh_link: u32,
        sh_entsize: u64,
    }

    let mut sections = Vec::with_capacity(e_shnum);
    for idx in 0..e_shnum {
        let base = e_shoff + idx * e_shentsize;
        let sec = if is_64 {
            ElfSection {
                sh_type: read_u32_end(bytes, base + 4, le)?,
                sh_addr: read_u64_end(bytes, base + 16, le)?,
                sh_offset: read_u64_end(bytes, base + 24, le)?,
                sh_size: read_u64_end(bytes, base + 32, le)?,
                sh_link: read_u32_end(bytes, base + 40, le)?,
                sh_entsize: read_u64_end(bytes, base + 56, le)?,
            }
        } else {
            ElfSection {
                sh_type: read_u32_end(bytes, base + 4, le)?,
                sh_addr: u64::from(read_u32_end(bytes, base + 12, le)?),
                sh_offset: u64::from(read_u32_end(bytes, base + 16, le)?),
                sh_size: u64::from(read_u32_end(bytes, base + 20, le)?),
                sh_link: read_u32_end(bytes, base + 24, le)?,
                sh_entsize: u64::from(read_u32_end(bytes, base + 36, le)?),
            }
        };
        sections.push(sec);
    }

    const SHT_SYMTAB: u32 = 2;
    const SHT_DYNSYM: u32 = 11;
    let mut saw_symtab = false;

    for target_type in [SHT_DYNSYM, SHT_SYMTAB] {
        for sec in &sections {
            if sec.sh_type != target_type {
                continue;
            }
            let Some(strtab_sec) = sections.get(sec.sh_link as usize) else {
                continue;
            };
            let (Ok(sym_off), Ok(sym_sz), Ok(str_off), Ok(str_sz)) = (
                usize::try_from(sec.sh_offset),
                usize::try_from(sec.sh_size),
                usize::try_from(strtab_sec.sh_offset),
                usize::try_from(strtab_sec.sh_size),
            ) else {
                continue;
            };
            let Some(strtab) = bytes.get(str_off..str_off.checked_add(str_sz)?) else {
                continue;
            };
            let default_entsize = if is_64 { 24 } else { 16 };
            let entsize = usize::try_from(sec.sh_entsize)
                .ok()
                .filter(|&e| e >= default_entsize)
                .unwrap_or(default_entsize);
            let Some(sym_end) = sym_off.checked_add(sym_sz) else {
                continue;
            };
            if sym_end > bytes.len() {
                continue;
            }
            saw_symtab = true;
            let count = sym_sz / entsize;
            for i in 0..count {
                let sbase = sym_off + i * entsize;
                let (st_name, st_shndx, st_value, st_size) = if is_64 {
                    (
                        read_u32_end(bytes, sbase, le)? as usize,
                        read_u16_end(bytes, sbase + 6, le)? as usize,
                        read_u64_end(bytes, sbase + 8, le)?,
                        read_u64_end(bytes, sbase + 16, le)?,
                    )
                } else {
                    (
                        read_u32_end(bytes, sbase, le)? as usize,
                        read_u16_end(bytes, sbase + 14, le)? as usize,
                        u64::from(read_u32_end(bytes, sbase + 4, le)?),
                        u64::from(read_u32_end(bytes, sbase + 8, le)?),
                    )
                };
                if cstr_at(strtab, st_name) != Some(ABI_STAMP_SYMBOL) {
                    continue;
                }
                if st_shndx == 0 || st_shndx >= sections.len() {
                    continue;
                }
                if st_size != 0 && st_size < 64 {
                    return Some(Err(format!(
                        "ELF symbol `{ABI_STAMP_SYMBOL}` is too small ({st_size} < 64 bytes)"
                    )));
                }
                let target_sec = &sections[st_shndx];
                let delta = st_value.checked_sub(target_sec.sh_addr)?;
                let file_off = usize::try_from(target_sec.sh_offset.checked_add(delta)?).ok()?;
                let raw: [u8; 64] = bytes.get(file_off..file_off + 64)?.try_into().ok()?;
                return Some(Ok(raw));
            }
        }
    }

    saw_symtab.then(|| {
        Err(format!(
            "ELF shared library does not export symbol `{ABI_STAMP_SYMBOL}`"
        ))
    })
}

fn locate_macho64_abi_stamp(bytes: &[u8], le: bool) -> Option<Result<[u8; 64], String>> {
    const LC_SYMTAB: u32 = 0x2;
    const LC_SEGMENT_64: u32 = 0x19;
    let ncmds = read_u32_end(bytes, 16, le)? as usize;
    let mut cmd_off = 32usize;

    let mut sections: Vec<(u64, u64, u64)> = Vec::new(); // (addr, size, offset)
    let mut symtab_cmd: Option<(usize, usize, usize, usize)> = None;

    for _ in 0..ncmds {
        let cmd = read_u32_end(bytes, cmd_off, le)?;
        let cmdsize = read_u32_end(bytes, cmd_off + 4, le)? as usize;
        if cmdsize < 8 || cmd_off.checked_add(cmdsize)? > bytes.len() {
            return None;
        }
        if cmd == LC_SEGMENT_64 && cmdsize >= 72 {
            let nsects = read_u32_end(bytes, cmd_off + 64, le)? as usize;
            let mut sect_off = cmd_off + 72;
            for _ in 0..nsects {
                if sect_off + 80 > cmd_off + cmdsize {
                    break;
                }
                let addr = read_u64_end(bytes, sect_off + 32, le)?;
                let size = read_u64_end(bytes, sect_off + 40, le)?;
                let offset = u64::from(read_u32_end(bytes, sect_off + 48, le)?);
                sections.push((addr, size, offset));
                sect_off += 80;
            }
        } else if cmd == LC_SYMTAB && cmdsize >= 24 {
            let symoff = read_u32_end(bytes, cmd_off + 8, le)? as usize;
            let nsyms = read_u32_end(bytes, cmd_off + 12, le)? as usize;
            let stroff = read_u32_end(bytes, cmd_off + 16, le)? as usize;
            let strsize = read_u32_end(bytes, cmd_off + 20, le)? as usize;
            symtab_cmd = Some((symoff, nsyms, stroff, strsize));
        }
        cmd_off += cmdsize;
    }

    let (symoff, nsyms, stroff, strsize) = symtab_cmd?;
    let strtab = bytes.get(stroff..stroff.checked_add(strsize)?)?;
    if symoff.checked_add(nsyms.checked_mul(16)?)? > bytes.len() {
        return None;
    }
    let macho_sym = format!("_{ABI_STAMP_SYMBOL}");
    for i in 0..nsyms {
        let base = symoff + i * 16;
        let n_strx = read_u32_end(bytes, base, le)? as usize;
        let n_sect = *bytes.get(base + 5)? as usize;
        let n_value = read_u64_end(bytes, base + 8, le)?;
        let Some(name) = cstr_at(strtab, n_strx) else {
            continue;
        };
        if name != macho_sym && name != ABI_STAMP_SYMBOL {
            continue;
        }
        if n_sect == 0 || n_sect > sections.len() {
            continue;
        }
        let (addr, size, offset) = sections[n_sect - 1];
        let delta = n_value.checked_sub(addr)?;
        if delta.checked_add(64)? > size {
            return Some(Err(format!(
                "Mach-O symbol `{ABI_STAMP_SYMBOL}` extends past its section"
            )));
        }
        let file_off = usize::try_from(offset.checked_add(delta)?).ok()?;
        let raw: [u8; 64] = bytes.get(file_off..file_off + 64)?.try_into().ok()?;
        return Some(Ok(raw));
    }

    Some(Err(format!(
        "Mach-O shared library does not export symbol `{ABI_STAMP_SYMBOL}`"
    )))
}

impl fmt::Debug for AbiStamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AbiStamp")
            .field("format_version", &self.format_version)
            .field("vtable_version", &self.vtable_version)
            .field("rustc_digest", &self.rustc_digest)
            .field("target_profile_digest", &self.target_profile_digest)
            .field("core_word_digest", &self.core_word_digest)
            .finish()
    }
}

/// C-ABI host callback table passed to `extern "C" fn __dreamvm_dev_register` (`ADR 0066`).
#[repr(C)]
pub struct DreamDevHostVtable {
    /// Informational copy of `size_of::<DreamDevHostVtable>()`. Compatibility
    /// is enforced by the `.dreamvm_abi_stamp` version fields before
    /// registration, not by a receiver-side comparison of this member.
    pub vtable_size: usize,
    /// Informational copy of `DEV_HOST_VTABLE_VERSION`; the stamp's
    /// `vtable_version` field carries the enforced check.
    pub abi_version: u32,
    /// Monotonic `dylib_gen` assigned to the candidate `cdylib` being registered.
    pub dylib_gen: u32,
    /// Opaque host collector pointer valid for the duration of `__dreamvm_dev_register`.
    pub collector_ctx: *mut c_void,

    /// Host global allocator `alloc(size, align)` bridge (`OriginAlloc` / `jemalloc`).
    pub host_alloc: extern "C" fn(size: usize, align: usize) -> *mut u8,
    /// Host global allocator `dealloc(ptr, size, align)` bridge.
    pub host_dealloc: extern "C" fn(ptr: *mut u8, size: usize, align: usize),
    /// Host global allocator `alloc_zeroed(size, align)` bridge.
    pub host_alloc_zeroed: extern "C" fn(size: usize, align: usize) -> *mut u8,
    /// Host global allocator `realloc(ptr, old_size, align, new_size)` bridge.
    pub host_realloc:
        extern "C" fn(ptr: *mut u8, old_size: usize, align: usize, new_size: usize) -> *mut u8,

    /// Registers a `CoreBifRegistration` (`#[bif]` or lowered `#[rustler::nif]`) under `crate_name`.
    pub submit_bif:
        extern "C" fn(ctx: *mut c_void, crate_name: DevStaticStr, reg: *const CoreBifRegistration),
    /// Registers a same-pid BEAM-reentrant `#[bif(typed)]` 3-op C-ABI descriptor under `crate_name`.
    ///
    /// # Safety
    ///
    /// `crate_name` and `reg` (including static strings inside `reg`) must point to valid
    /// `RTLD_NODELETE`-pinned memory matching the verified ABI stamp.
    pub submit_reentrant_bif: unsafe extern "C" fn(
        ctx: *mut c_void,
        crate_name: DevStaticStr,
        reg: *const DevReentrantBifRegistration,
    ),
    /// Registers a `#[resource]` or `#[derive(Resource)]` compile-time `layout_hash` + shape.
    pub submit_resource_layout: extern "C" fn(
        ctx: *mut c_void,
        rust_type_name: DevStaticStr,
        resource_label: DevStaticStr,
        layout_hash: u64,
        size: usize,
        align: usize,
        live_fn: Option<extern "C" fn() -> usize>,
    ),
    /// Registers a stateful `#[derive(Service)]` / `TypedGenServer` compile-time `layout_hash`.
    pub submit_service_layout: extern "C" fn(
        ctx: *mut c_void,
        service_name: DevStaticStr,
        rust_type_name: DevStaticStr,
        layout_hash: u64,
        supports_state_migration: bool,
    ),
    /// Registers a `#[beam_module]` import declaration for dangling-import verification.
    pub submit_beam_import:
        extern "C" fn(ctx: *mut c_void, module: DevStaticStr, function: DevStaticStr, arity: u32),
    /// Registers a `dreamvm-liveview` view name and its static template fingerprint.
    pub submit_liveview: extern "C" fn(ctx: *mut c_void, view_name: DevStaticStr, fingerprint: u64),
    /// Registers the [`DevLiveViewProvider`](dreamvm_core_bif::dev_abi::DevLiveViewProvider)
    /// serving this leaf's views. `provider` must stay valid for the process lifetime.
    pub submit_liveview_provider: extern "C" fn(
        ctx: *mut c_void,
        provider: *const dreamvm_core_bif::dev_abi::DevLiveViewProvider,
    ),
    /// Registers a `dreamvm::register_service!` type (a pointer to its
    /// `CompiledNativeChildRegistration`) so BEAM code can start it.
    pub submit_native_child: extern "C" fn(ctx: *mut c_void, registration: *const c_void),
    /// Optional function pointer (`usize`) to the host's `rustler::__private::host_dispatch_boxed_core_nif`.
    pub host_rustler_dispatch_fn: usize,
    /// Optional function pointer (`usize`) to the host's `rustler::__private::register_dev_rustler_module_init`.
    pub host_rustler_register_module_fn: usize,
    /// Optional function pointer (`usize`) to the host's `rustler::__private::register_dev_rustler_resource_init`.
    pub host_rustler_register_resource_fn: usize,
    /// Optional function pointer (`usize`) to the host's `rustler::__private::host_current_core_resource_domain`.
    pub host_rustler_current_domain_fn: usize,
    /// Optional function pointer (`usize`) to the host's `rustler::__private::host_alloc_erased_resource`.
    pub host_rustler_alloc_erased_fn: usize,
}

/// Submit every `dreamvm::register_service!` type linked into this leaf
/// `cdylib` to the loading host through `vtable`.
pub fn submit_native_children(vtable: &DreamDevHostVtable) {
    #[cfg(all(feature = "runtime-base", feature = "beam-core"))]
    for registration in inventory::iter::<crate::CompiledNativeChildRegistration> {
        (vtable.submit_native_child)(
            vtable.collector_ctx,
            core::ptr::from_ref(registration).cast(),
        );
    }
    #[cfg(not(all(feature = "runtime-base", feature = "beam-core")))]
    let _ = vtable;
}

/// Entrypoint signature exported by a `dreamvm_dev_reload` leaf `cdylib`.
pub type DevRegisterEntryFn = extern "C" fn(vtable: *const DreamDevHostVtable) -> i32;

/// Error returned while loading, verifying, or registering a pinned leaf `cdylib`.
#[derive(Debug)]
pub enum PinnedDlopenError {
    /// Library path contains an interior NUL byte.
    InvalidPath,
    /// `dlopen` failed with OS loader message.
    DlopenFailed(String),
    /// Required symbol (`__DREAMVM_ABI_STAMP` or `__dreamvm_dev_register`) missing.
    MissingSymbol {
        /// Symbol name.
        symbol: &'static str,
        /// Loader error detail.
        detail: String,
    },
    /// `.dreamvm_abi_stamp` failed byte-for-byte verification before registration.
    AbiMismatch(AbiStampMismatch),
    /// `__dreamvm_dev_register` returned non-zero status.
    RegisterFailed(i32),
}

impl fmt::Display for PinnedDlopenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath => write!(f, "cdylib path contains interior NUL byte"),
            Self::DlopenFailed(msg) => write!(f, "dlopen failed: {msg}"),
            Self::MissingSymbol { symbol, detail } => {
                write!(f, "missing symbol `{symbol}`: {detail}")
            }
            Self::AbiMismatch(err) => write!(f, "{err}"),
            Self::RegisterFailed(code) => {
                write!(f, "__dreamvm_dev_register failed with code {code}")
            }
        }
    }
}

impl std::error::Error for PinnedDlopenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::AbiMismatch(err) => Some(err),
            _ => None,
        }
    }
}

/// Host global-allocator function table exported via `__DREAMVM_DEV_HOST_ALLOC` (`ADR 0066`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct HostAllocFns {
    /// Host `std::alloc::alloc(size, align)`.
    pub alloc: extern "C" fn(usize, usize) -> *mut u8,
    /// Host `std::alloc::dealloc(ptr, size, align)`.
    pub dealloc: extern "C" fn(*mut u8, usize, usize),
    /// Host `std::alloc::alloc_zeroed(size, align)`.
    pub alloc_zeroed: extern "C" fn(usize, usize) -> *mut u8,
    /// Host `std::alloc::realloc(ptr, old_size, align, new_size)`.
    pub realloc: extern "C" fn(*mut u8, usize, usize, usize) -> *mut u8,
}

/// Proxy `GlobalAlloc` state forwarding leaf `cdylib` allocations to a single immutable backend
/// (`Host` via `RTLD_DEFAULT` / `DreamDevHostVtable`, or `System` if standalone; never switches
/// once resolved).
pub struct DevHostProxyAlloc {
    fns: std::sync::OnceLock<Option<HostAllocFns>>,
}

impl DevHostProxyAlloc {
    /// Creates an uninitialized proxy allocator resolved once before its first allocation.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            fns: std::sync::OnceLock::new(),
        }
    }

    /// Commits the host vtable allocator callbacks while the proxy is still
    /// uninitialized. The proxy's backend is chosen once per allocator
    /// instance: the first `bind_host` call or allocation-time host probe
    /// commits it, and every later call is ignored.
    pub fn bind_host(&self, vtable: &DreamDevHostVtable) {
        let _ = self.fns.set(Some(HostAllocFns {
            alloc: vtable.host_alloc,
            dealloc: vtable.host_dealloc,
            alloc_zeroed: vtable.host_alloc_zeroed,
            realloc: vtable.host_realloc,
        }));
    }

    #[cfg(all(
        unix,
        feature = "dev-reload",
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    #[inline]
    pub(crate) fn host_fns(&self) -> Option<&HostAllocFns> {
        self.fns
            .get_or_init(crate::dev_reload::dlopen_ffi::probe_rtld_default_host_alloc)
            .as_ref()
    }

    /// Returns `true` when this allocator is bound to the host's global allocator callbacks.
    #[must_use]
    pub fn is_bound_to_host(&self) -> bool {
        self.fns.get().is_some_and(Option::is_some)
    }
}

impl Default for DevHostProxyAlloc {
    fn default() -> Self {
        Self::new()
    }
}

/// Borrows `&'a T` from a type-erased resource payload using safe `<dyn Any>::downcast_ref`.
///
/// Cross-`cdylib` reloads fence on `dylib_gen` before downcasting, surfacing a structured
/// `{stale_dev_resource, Type, OldGen, NewGen}` quarantine instead of casting across incompatible
/// `#[repr(Rust)]` layouts.
#[must_use]
pub fn borrow_verified_dev_resource<'a, T: Any + Send + Sync + 'static>(
    any: &'a (dyn Any + Send + Sync),
    stored: &ResourceLayoutMeta,
    expected: &ResourceLayoutMeta,
) -> Option<&'a T> {
    if (stored.is_cdylib || expected.is_cdylib)
        && stored.dylib_gen > 0
        && expected.dylib_gen > 0
        && stored.dylib_gen != expected.dylib_gen
    {
        return None;
    }
    any.downcast_ref::<T>()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_minimal_elf64_with_stamp(stamp: [u8; 64], extra_rodata: &[u8]) -> Vec<u8> {
        // Layout:
        //   0x000..0x040: ELF64 header (64 B)
        //   0x040..0x080: .rodata (stamp at 0x040, followed by extra_rodata)
        //   dynstr: "\0__DREAMVM_ABI_STAMP\0"
        //   dynsym: [null sym (24 B), __DREAMVM_ABI_STAMP sym (24 B)]
        //   shdr[0..4]: null, .rodata, .dynstr, .dynsym
        let mut buf = vec![0u8; 64];
        let rodata_off = buf.len();
        buf.extend_from_slice(&stamp);
        buf.extend_from_slice(extra_rodata);
        let rodata_sz = buf.len() - rodata_off;

        let dynstr_off = buf.len();
        let mut dynstr = Vec::new();
        dynstr.push(0);
        let name_off = dynstr.len() as u32;
        dynstr.extend_from_slice(ABI_STAMP_SYMBOL.as_bytes());
        dynstr.push(0);
        buf.extend_from_slice(&dynstr);
        let dynstr_sz = dynstr.len();

        while !buf.len().is_multiple_of(8) {
            buf.push(0);
        }
        let dynsym_off = buf.len();
        buf.extend_from_slice(&[0u8; 24]); // STN_UNDEF
        let mut sym = [0u8; 24];
        sym[0..4].copy_from_slice(&name_off.to_le_bytes());
        sym[4] = (1 << 4) | 1; // STB_GLOBAL | STT_OBJECT
        sym[6..8].copy_from_slice(&1u16.to_le_bytes()); // shndx = 1 (.rodata)
        let rodata_vaddr = 0x1000u64;
        sym[8..16].copy_from_slice(&rodata_vaddr.to_le_bytes());
        sym[16..24].copy_from_slice(&64u64.to_le_bytes());
        buf.extend_from_slice(&sym);
        let dynsym_sz = 48usize;

        while !buf.len().is_multiple_of(8) {
            buf.push(0);
        }
        let shoff = buf.len() as u64;
        let write_shdr = |buf: &mut Vec<u8>,
                          sh_type: u32,
                          sh_addr: u64,
                          sh_offset: u64,
                          sh_size: u64,
                          sh_link: u32,
                          sh_entsize: u64| {
            let mut sh = [0u8; 64];
            sh[4..8].copy_from_slice(&sh_type.to_le_bytes());
            sh[16..24].copy_from_slice(&sh_addr.to_le_bytes());
            sh[24..32].copy_from_slice(&sh_offset.to_le_bytes());
            sh[32..40].copy_from_slice(&sh_size.to_le_bytes());
            sh[40..44].copy_from_slice(&sh_link.to_le_bytes());
            sh[56..64].copy_from_slice(&sh_entsize.to_le_bytes());
            buf.extend_from_slice(&sh);
        };
        write_shdr(&mut buf, 0, 0, 0, 0, 0, 0); // [0] NULL
        write_shdr(
            &mut buf,
            1,
            rodata_vaddr,
            rodata_off as u64,
            rodata_sz as u64,
            0,
            0,
        ); // [1] .rodata
        write_shdr(&mut buf, 3, 0, dynstr_off as u64, dynstr_sz as u64, 0, 0); // [2] .dynstr
        write_shdr(&mut buf, 11, 0, dynsym_off as u64, dynsym_sz as u64, 2, 24); // [3] .dynsym

        // Fill ELF64 header
        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[4] = 2; // ELFCLASS64
        buf[5] = 1; // ELFDATA2LSB
        buf[6] = 1; // EV_CURRENT
        buf[40..48].copy_from_slice(&shoff.to_le_bytes());
        buf[58..60].copy_from_slice(&64u16.to_le_bytes());
        buf[60..62].copy_from_slice(&4u16.to_le_bytes());
        buf
    }

    #[test]
    fn the_stamp_carries_only_layout_relevant_runtime_features() {
        let features: Vec<&str> = ABI_FEATURES.split(',').collect();
        assert!(
            !features.iter().any(|f| f.starts_with("dev-reload")
                || *f == "force-dev-reload"
                || f.starts_with("embedded-")),
            "{ABI_FEATURES}"
        );
        assert!(HOST_BUILD_IDENTITY.ends_with(&format!("::features={ABI_FEATURES}")));
        assert!(HOST_BUILD_IDENTITY.contains(concat!("::dreamvm=", env!("CARGO_PKG_VERSION"))));
    }

    #[test]
    fn a_leaf_built_with_other_runtime_features_is_rejected_before_loading() {
        let rustc = env!("DREAMVM_DEV_RUSTC_VV").as_bytes();
        let host = AbiStamp::from_parts(
            rustc,
            b"x86_64::debug:opt=0::dreamvm=1::features=actors,beam-core,ets",
        );
        let leaf =
            AbiStamp::from_parts(rustc, b"x86_64::debug:opt=0::dreamvm=1::features=beam-core");
        let mismatch = host.verify(&leaf).expect_err("feature sets differ");
        assert_eq!(mismatch, AbiStampMismatch::BuildMismatch);
        assert!(mismatch.to_string().contains("features="), "{mismatch}");
        assert_eq!(host.verify(&host), Ok(()));
    }

    #[test]
    fn rodata_magic_string_does_not_cause_false_positive_rejection() {
        let host = AbiStamp::HOST;
        let rodata_noise = b"error: no 64-byte DRMDEV01 .dreamvm_abi_stamp found in binary\0padding-padding-padding-padding-padding";

        // 1. Real ELF64 with __DREAMVM_ABI_STAMP symbol + stray DRMDEV01 string in .rodata.
        let elf = build_minimal_elf64_with_stamp(host.to_bytes(), rodata_noise);
        host.verify_cdylib_bytes_before_dlopen(&elf)
            .expect("valid ELF symbol must pass even with DRMDEV01 in .rodata");

        // 2. ELF64 whose __DREAMVM_ABI_STAMP symbol has a mismatched digest must still fail
        //    even if a valid stamp happens to appear elsewhere in .rodata.
        let mut bad_stamp = host;
        bad_stamp.core_word_digest[0] ^= 0xFF;
        let bad_elf = build_minimal_elf64_with_stamp(bad_stamp.to_bytes(), &host.to_bytes());
        assert!(matches!(
            host.verify_cdylib_bytes_before_dlopen(&bad_elf),
            Err(PinnedDlopenError::AbiMismatch(
                AbiStampMismatch::CoreWordAbiMismatch
            ))
        ));

        // 3. Synthetic non-ELF bytes containing both stray DRMDEV01 text and a valid stamp.
        let mut synthetic = Vec::new();
        synthetic.extend_from_slice(rodata_noise);
        synthetic.extend_from_slice(&host.to_bytes());
        host.verify_cdylib_bytes_before_dlopen(&synthetic)
            .expect("fallback scan accepts when a valid 64-byte stamp is present");
    }

    #[test]
    fn abi_stamp_v5_and_vtable_v6_fold_dev_abi_subdigests() {
        assert_eq!(ABI_STAMP_FORMAT_VERSION, 5);
        assert_eq!(DEV_HOST_VTABLE_VERSION, 6);
        assert_eq!(AbiStamp::HOST.format_version, 5);
        assert_eq!(AbiStamp::HOST.vtable_version, 6);
        assert_eq!(AbiStamp::HOST.core_word_digest, core_word_abi_digest());
        let rust_layouts = reborrowed_rust_layout_words();
        #[cfg(feature = "beam-core")]
        assert!(rust_layouts.iter().all(|&w| w > 0));
        #[cfg(not(feature = "beam-core"))]
        assert_eq!(rust_layouts, [0u64; REBORROWED_RUST_LAYOUT_WORDS]);
    }

    #[test]
    fn a_stamp_with_another_rustler_domain_layout_is_rejected_both_ways() {
        let current = AbiStamp::HOST;
        let input = core_word_digest_input();
        let (unrevised, revision) = input.split_at(RUSTLER_DOMAIN_REVISION_OFFSET);
        assert_eq!(revision, RUSTLER_DOMAIN_LAYOUT_REVISION.to_le_bytes());
        let older = [
            unrevised,
            &(RUSTLER_DOMAIN_LAYOUT_REVISION - 1).to_le_bytes(),
        ]
        .concat();

        // Stamps made before the digest covered the domain end at `unrevised`.
        for old_input in [unrevised, &older] {
            let old = AbiStamp {
                core_word_digest: blake3_16(old_input),
                ..current
            };
            for (host, leaf) in [(current, old), (old, current)] {
                let image = build_minimal_elf64_with_stamp(leaf.to_bytes(), &[]);
                assert!(matches!(
                    host.verify_cdylib_bytes_before_dlopen(&image),
                    Err(PinnedDlopenError::AbiMismatch(
                        AbiStampMismatch::CoreWordAbiMismatch
                    ))
                ));
            }
        }
    }

    #[test]
    fn borrow_verified_dev_resource_uses_only_safe_any_downcast() {
        #[derive(Debug, PartialEq)]
        struct A(u64);
        #[derive(Debug, PartialEq)]
        struct B(u64);

        let a: Box<dyn Any + Send + Sync> = Box::new(A(42));
        let meta = ResourceLayoutMeta {
            type_name: "same_name",
            layout_hash: 0x1234,
            dylib_gen: 1,
            size: core::mem::size_of::<A>(),
            align: core::mem::align_of::<A>(),
            is_cdylib: true,
        };
        assert_eq!(
            borrow_verified_dev_resource::<A>(&*a, &meta, &meta),
            Some(&A(42))
        );
        assert_eq!(borrow_verified_dev_resource::<B>(&*a, &meta, &meta), None);
    }

    #[test]
    fn an_abi_mismatch_reports_the_mismatch_as_its_source() {
        let err = PinnedDlopenError::AbiMismatch(AbiStampMismatch::RustcMismatch);
        let source = std::error::Error::source(&err).expect("AbiMismatch carries its mismatch");
        assert_eq!(
            source.downcast_ref::<AbiStampMismatch>(),
            Some(&AbiStampMismatch::RustcMismatch)
        );
    }
}
