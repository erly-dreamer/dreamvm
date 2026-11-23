#![forbid(unsafe_code)]

//! `64`-byte `.dreamvm_abi_stamp` (`AbiStamp`), pure `const fn` BLAKE3 single-chunk digest,
//! and versioned `#[repr(C)]` `DreamDevHostVtable` (`ADR 0066`).

use core::ffi::c_void;
use core::fmt;

use dreamvm_core_bif::CoreBifRegistration;
use dreamvm_core_word::{HeaderWord, RawWord, TAG_MASK};

/// Exact magic prefix at bytes `0..8` of every `.dreamvm_abi_stamp`.
pub const ABI_STAMP_MAGIC: [u8; 8] = *b"DRMDEV01";

/// Current `.dreamvm_abi_stamp` wire revision.
pub const ABI_STAMP_FORMAT_VERSION: u32 = 1;

/// Current `DreamDevHostVtable` wire revision.
pub const DEV_HOST_VTABLE_VERSION: u32 = 1;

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

/// Computes a `16`-byte BLAKE3 digest of `dreamvm-core-word`'s physical layout constants.
#[must_use]
pub const fn core_word_abi_digest() -> [u8; 16] {
    let mut buf = [0u8; 40];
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
    blake3_16(&buf)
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
    /// Truncated 128-bit BLAKE3 digest of `TARGET` + `PROFILE` + `OPT_LEVEL`.
    pub target_profile_digest: [u8; 16],
    /// Truncated 128-bit BLAKE3 digest of `dreamvm-core-word` + `CoreBifRegistration` layout.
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
    /// Leaf `cdylib` was compiled for a different target triple or incompatible profile flags.
    TargetOrProfileMismatch,
    /// `dreamvm-core-word` or `CoreBifRegistration` layout constants diverged.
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
            Self::TargetOrProfileMismatch => write!(
                f,
                "target triple or profile flags mismatch (host target={}, profile={})",
                env!("DREAMVM_DEV_TARGET"),
                env!("DREAMVM_DEV_PROFILE_FLAGS")
            ),
            Self::CoreWordAbiMismatch => {
                write!(
                    f,
                    "dreamvm-core-word / CoreBifRegistration ABI layout digest mismatch"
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
        concat!(
            env!("DREAMVM_DEV_TARGET"),
            "::",
            env!("DREAMVM_DEV_PROFILE_FLAGS")
        )
        .as_bytes(),
    );

    /// Deterministically constructs an [`AbiStamp`] from raw `rustc` and `target/profile` slices.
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
            return Err(AbiStampMismatch::TargetOrProfileMismatch);
        }
        if candidate.core_word_digest != self.core_word_digest {
            return Err(AbiStampMismatch::CoreWordAbiMismatch);
        }
        debug_assert_eq!(self.to_bytes(), candidate.to_bytes());
        Ok(())
    }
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

/// Static UTF-8 slice descriptor passed across `#[repr(C)]` [`DreamDevHostVtable`] callbacks.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DevStaticStr {
    /// Pointer to static UTF-8 bytes inside a `RTLD_NODELETE`-pinned `cdylib` or host image.
    pub ptr: *const u8,
    /// Byte length of `ptr`.
    pub len: usize,
}

impl DevStaticStr {
    /// Wraps a `'static` string slice.
    #[inline]
    #[must_use]
    pub const fn from_static(s: &'static str) -> Self {
        Self {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }
}

/// C-ABI host callback table passed to `extern "C" fn __dreamvm_dev_register` (`ADR 0066`).
#[repr(C)]
pub struct DreamDevHostVtable {
    /// `size_of::<DreamDevHostVtable>()` sanity guard.
    pub vtable_size: usize,
    /// `DEV_HOST_VTABLE_VERSION`.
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
    /// Registers a `#[resource]` or `#[derive(Resource)]` compile-time `layout_hash`.
    pub submit_resource_layout: extern "C" fn(
        ctx: *mut c_void,
        rust_type_name: DevStaticStr,
        resource_label: DevStaticStr,
        layout_hash: u64,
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
    /// Registers a `dreamvm-liveview` view's static template fingerprint.
    pub submit_liveview: extern "C" fn(ctx: *mut c_void, view_name: DevStaticStr, fingerprint: u64),
    /// Optional function pointer (`usize`) to the host's `rustler::__private::host_dispatch_boxed_core_nif`.
    pub host_rustler_dispatch_fn: usize,
    /// Optional function pointer (`usize`) to the host's `rustler::__private::register_dev_rustler_module_init`.
    pub host_rustler_register_module_fn: usize,
    /// Optional function pointer (`usize`) to the host's `rustler::__private::register_dev_rustler_resource_init`.
    pub host_rustler_register_resource_fn: usize,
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

/// Proxy `GlobalAlloc` state forwarding post-init leaf `cdylib` allocations to the host vtable.
pub struct DevHostProxyAlloc {
    pub(crate) alloc_fn: core::sync::atomic::AtomicUsize,
    pub(crate) dealloc_fn: core::sync::atomic::AtomicUsize,
}

impl DevHostProxyAlloc {
    /// Creates an unattached proxy allocator (`System` fallback before `__dreamvm_dev_register`).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            alloc_fn: core::sync::atomic::AtomicUsize::new(0),
            dealloc_fn: core::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Binds this proxy allocator to the host's `alloc` and `dealloc` callbacks.
    pub fn bind_host(&self, vtable: &DreamDevHostVtable) {
        self.dealloc_fn.store(
            vtable.host_dealloc as usize,
            core::sync::atomic::Ordering::Release,
        );
        self.alloc_fn.store(
            vtable.host_alloc as usize,
            core::sync::atomic::Ordering::Release,
        );
    }
}

impl Default for DevHostProxyAlloc {
    fn default() -> Self {
        Self::new()
    }
}
