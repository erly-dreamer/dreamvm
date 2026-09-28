//! Selected `crypto:cipher_info_nif/1` and `crypto:hash_info/1` metadata.
//!
//! Both selected leaves return maps describing algorithm parameters. OTP's
//! public `cipher_info/1` remains a BEAM wrapper; `hash_info/1` is replaced by
//! the loaded NIF despite a BEAM stub in the source.
//! Every hash and cipher returned by `crypto:supports/1` has
//! a metadata entry. A generated public-MFA differential compares the complete
//! advertised inventory and every map against pinned OTP 29.0.5.
//!
//! ## `cipher_info/1`
//!
//! Returns `#{type, mode, prop_aead, key_length, iv_length, block_size}`.
//!
//! The `type` field is the OpenSSL EVP_CIPHER NID (integer or `undefined`
//! for ciphers like AES-CTR and ChaCha20 that do not have a stable OpenSSL
//! NID in OTP's table). DREAM matches OTP's exact values.
//!
//! The `mode` field is one of: `cbc_mode`, `ctr_mode`, `ecb_mode`, `cfb_mode`,
//! `ofb_mode`, `gcm_mode`, `ccm_mode`, `stream_cipher`.
//!
//! OTP source: `lib/crypto/c_src/cipher.c:cipher_info_nif`.
//!
//! ## `hash_info/1`
//!
//! Returns `#{size, type, block_size}` (fixed output byte count, OpenSSL NID,
//! input block byte size). SHAKE is extendable-output, so its fixed `size` is
//! zero even though `crypto:hash/2` selects a convenient default output length.
//!
//! OTP source: `lib/crypto/c_src/hash.c:hash_info_nif`.
//!
//! Raises `error:badarg` for unknown cipher/hash atoms.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};
use erly_symbols::Atom;

fn raise<'call>(call: &mut NativeCall<'call>, reason: ExceptionSpec) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("a rejected metadata request leaves the exception terminal available")
}

fn access_exception(rejection: BifArgAccessRejection) -> ExceptionSpec {
    match rejection {
        BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation) => {
            ExceptionSpec::SystemLimit
        }
        BifArgAccessRejection::OutOfRange { .. }
        | BifArgAccessRejection::Resident(_)
        | BifArgAccessRejection::Projection(_)
        | BifArgAccessRejection::BackendInvariant => ExceptionSpec::RustPanic,
    }
}

fn install_exception(rejection: NativeCallInstallRejection) -> ExceptionSpec {
    match rejection {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    }
}

// ---------------------------------------------------------------------------
// cipher_info table
// ---------------------------------------------------------------------------

/// OTP cipher_info table entry.
struct CipherInfoEntry {
    /// OpenSSL EVP NID, or `undefined` if not exposed by OTP.
    nid: Option<i64>,
    /// Mode atom string.
    mode: &'static str,
    /// Whether this is an AEAD cipher.
    prop_aead: bool,
    key_length: u32,
    iv_length: u32,
    block_size: u32,
}

impl CipherInfoEntry {
    const fn new(
        nid: Option<i64>,
        mode: &'static str,
        prop_aead: bool,
        key_length: u32,
        iv_length: u32,
        block_size: u32,
    ) -> Self {
        Self {
            nid,
            mode,
            prop_aead,
            key_length,
            iv_length,
            block_size,
        }
    }
}

fn lookup_cipher_info(name: &str) -> Option<CipherInfoEntry> {
    // Data captured from OTP 29.0.5 via escript:
    // `crypto:cipher_info(Cipher)` for each atom.
    // NID values are the OpenSSL EVP_CIPHER type integers; `undefined` for
    // ciphers OTP reports as `type => undefined`.
    // mode atoms: cbc_mode, ctr_mode, ecb_mode, cfb_mode, ofb_mode,
    //             gcm_mode, ccm_mode, stream_cipher.
    match name {
        // ----------------------------------------------------------------
        // AES-CBC
        // ----------------------------------------------------------------
        "aes_128_cbc" => Some(CipherInfoEntry::new(
            Some(419),
            "cbc_mode",
            false,
            16,
            16,
            16,
        )),
        "aes_192_cbc" => Some(CipherInfoEntry::new(
            Some(423),
            "cbc_mode",
            false,
            24,
            16,
            16,
        )),
        "aes_256_cbc" => Some(CipherInfoEntry::new(
            Some(427),
            "cbc_mode",
            false,
            32,
            16,
            16,
        )),
        // ----------------------------------------------------------------
        // AES-CTR  (OTP reports type => undefined for CTR)
        // ----------------------------------------------------------------
        "aes_128_ctr" => Some(CipherInfoEntry::new(None, "ctr_mode", false, 16, 16, 1)),
        "aes_192_ctr" => Some(CipherInfoEntry::new(None, "ctr_mode", false, 24, 16, 1)),
        "aes_256_ctr" => Some(CipherInfoEntry::new(None, "ctr_mode", false, 32, 16, 1)),
        // ----------------------------------------------------------------
        // AES-ECB
        // ----------------------------------------------------------------
        "aes_128_ecb" => Some(CipherInfoEntry::new(
            Some(418),
            "ecb_mode",
            false,
            16,
            0,
            16,
        )),
        "aes_192_ecb" => Some(CipherInfoEntry::new(
            Some(422),
            "ecb_mode",
            false,
            24,
            0,
            16,
        )),
        "aes_256_ecb" => Some(CipherInfoEntry::new(
            Some(426),
            "ecb_mode",
            false,
            32,
            0,
            16,
        )),
        // ----------------------------------------------------------------
        // AES-CFB8
        // ----------------------------------------------------------------
        "aes_128_cfb8" => Some(CipherInfoEntry::new(
            Some(421),
            "cfb_mode",
            false,
            16,
            16,
            1,
        )),
        "aes_192_cfb8" => Some(CipherInfoEntry::new(
            Some(425),
            "cfb_mode",
            false,
            24,
            16,
            1,
        )),
        "aes_256_cfb8" => Some(CipherInfoEntry::new(
            Some(429),
            "cfb_mode",
            false,
            32,
            16,
            1,
        )),
        // ----------------------------------------------------------------
        // AES-CFB128
        // ----------------------------------------------------------------
        "aes_128_cfb128" => Some(CipherInfoEntry::new(
            Some(421),
            "cfb_mode",
            false,
            16,
            16,
            1,
        )),
        "aes_192_cfb128" => Some(CipherInfoEntry::new(
            Some(425),
            "cfb_mode",
            false,
            24,
            16,
            1,
        )),
        "aes_256_cfb128" => Some(CipherInfoEntry::new(
            Some(429),
            "cfb_mode",
            false,
            32,
            16,
            1,
        )),
        // ----------------------------------------------------------------
        // AES-OFB
        // ----------------------------------------------------------------
        "aes_128_ofb" => Some(CipherInfoEntry::new(
            Some(420),
            "ofb_mode",
            false,
            16,
            16,
            1,
        )),
        "aes_192_ofb" => Some(CipherInfoEntry::new(
            Some(424),
            "ofb_mode",
            false,
            24,
            16,
            1,
        )),
        "aes_256_ofb" => Some(CipherInfoEntry::new(
            Some(428),
            "ofb_mode",
            false,
            32,
            16,
            1,
        )),
        // ----------------------------------------------------------------
        // AES-GCM (prop_aead=true, iv_length=12, block_size=1)
        // ----------------------------------------------------------------
        "aes_128_gcm" => Some(CipherInfoEntry::new(Some(895), "gcm_mode", true, 16, 12, 1)),
        "aes_192_gcm" => Some(CipherInfoEntry::new(Some(898), "gcm_mode", true, 24, 12, 1)),
        "aes_256_gcm" => Some(CipherInfoEntry::new(Some(901), "gcm_mode", true, 32, 12, 1)),
        // ----------------------------------------------------------------
        // AES-CCM (prop_aead=true, iv_length=12, block_size=1)
        // ----------------------------------------------------------------
        "aes_128_ccm" => Some(CipherInfoEntry::new(Some(896), "ccm_mode", true, 16, 12, 1)),
        "aes_192_ccm" => Some(CipherInfoEntry::new(Some(899), "ccm_mode", true, 24, 12, 1)),
        "aes_256_ccm" => Some(CipherInfoEntry::new(Some(902), "ccm_mode", true, 32, 12, 1)),
        // ----------------------------------------------------------------
        // SM4 AEAD (provider ciphers have no legacy OpenSSL NID)
        // ----------------------------------------------------------------
        "sm4_gcm" => Some(CipherInfoEntry::new(None, "gcm_mode", true, 16, 12, 1)),
        "sm4_ccm" => Some(CipherInfoEntry::new(None, "ccm_mode", true, 16, 12, 1)),
        // ----------------------------------------------------------------
        // ChaCha20 (standalone, OTP type => undefined, stream_cipher)
        // ----------------------------------------------------------------
        "chacha20" => Some(CipherInfoEntry::new(
            None,
            "stream_cipher",
            false,
            32,
            16,
            1,
        )),
        // ----------------------------------------------------------------
        // ChaCha20-Poly1305 (AEAD, OTP type => undefined)
        // ----------------------------------------------------------------
        "chacha20_poly1305" => Some(CipherInfoEntry::new(None, "stream_cipher", true, 32, 12, 1)),
        // ----------------------------------------------------------------
        // 3-key Triple-DES CBC
        // ----------------------------------------------------------------
        "des_ede3_cbc" => Some(CipherInfoEntry::new(Some(44), "cbc_mode", false, 24, 8, 8)),
        // ----------------------------------------------------------------
        // Legacy ciphers advertised by the pinned OTP build
        // ----------------------------------------------------------------
        "rc4" => Some(CipherInfoEntry::new(
            Some(5),
            "stream_cipher",
            false,
            16,
            0,
            1,
        )),
        "des_cbc" => Some(CipherInfoEntry::new(Some(31), "cbc_mode", false, 8, 8, 8)),
        "des_ecb" => Some(CipherInfoEntry::new(Some(29), "ecb_mode", false, 8, 0, 8)),
        "des_cfb" => Some(CipherInfoEntry::new(Some(30), "cfb_mode", false, 8, 8, 1)),
        "des_ede3_cfb" => Some(CipherInfoEntry::new(Some(61), "cfb_mode", false, 24, 8, 1)),
        "blowfish_cbc" => Some(CipherInfoEntry::new(Some(91), "cbc_mode", false, 16, 8, 8)),
        "blowfish_ecb" => Some(CipherInfoEntry::new(None, "ecb_mode", false, 16, 0, 8)),
        "blowfish_cfb64" => Some(CipherInfoEntry::new(None, "cfb_mode", false, 16, 8, 1)),
        "blowfish_ofb64" => Some(CipherInfoEntry::new(None, "ofb_mode", false, 16, 8, 1)),
        "rc2_cbc" => Some(CipherInfoEntry::new(Some(37), "cbc_mode", false, 16, 8, 8)),
        // ----------------------------------------------------------------
        // SM4 block and stream modes
        // ----------------------------------------------------------------
        "sm4_cbc" => Some(CipherInfoEntry::new(
            Some(1134),
            "cbc_mode",
            false,
            16,
            16,
            16,
        )),
        "sm4_ecb" => Some(CipherInfoEntry::new(
            Some(1133),
            "ecb_mode",
            false,
            16,
            0,
            16,
        )),
        "sm4_cfb" => Some(CipherInfoEntry::new(
            Some(1137),
            "cfb_mode",
            false,
            16,
            16,
            1,
        )),
        "sm4_ofb" => Some(CipherInfoEntry::new(
            Some(1135),
            "ofb_mode",
            false,
            16,
            16,
            1,
        )),
        "sm4_ctr" => Some(CipherInfoEntry::new(
            Some(1139),
            "ctr_mode",
            false,
            16,
            16,
            1,
        )),
        _ => None,
    }
}

/// Native metadata for OTP's `crypto.beam:cipher_info/1` wrapper.
///
/// The private NIF accepts provider cipher atoms. OTP's wrapper catches
/// `badarg` and resolves public aliases through `alias1/2`.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "cipher_info_nif",
    arity = 1,
    cost = 2,
    visibility = "private_nif"
)]
pub fn bif_cipher_info_nif_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let info = match args.with_term_ref(0, |value| {
        value
            .as_atom()
            .map(|atom| atom.and_then(|atom| lookup_cipher_info(atom.as_str())))
    }) {
        Ok(Ok(Some(info))) => info,
        Ok(Ok(None)) => return raise(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) => return raise(call, ExceptionSpec::RustPanic),
        Err(rejection) => return raise(call, access_exception(rejection)),
    };
    match call.return_built(args, &[], move |builder| {
        let block_size = builder.signed_integer(i64::from(info.block_size))?;
        let iv_length = builder.signed_integer(i64::from(info.iv_length))?;
        let key_length = builder.signed_integer(i64::from(info.key_length))?;
        let mode = builder.atom(Atom::known(info.mode))?;
        let prop_aead = builder.atom(Atom::known(if info.prop_aead { "true" } else { "false" }))?;
        let type_value = match info.nid {
            Some(nid) => builder.signed_integer(nid)?,
            None => builder.atom(Atom::known("undefined"))?,
        };
        let map = builder.ordered_atom_map(&[
            (Atom::known("block_size"), block_size),
            (Atom::known("iv_length"), iv_length),
            (Atom::known("key_length"), key_length),
            (Atom::known("mode"), mode),
            (Atom::known("prop_aead"), prop_aead),
            (Atom::known("type"), type_value),
        ])?;
        builder.select(map)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => raise(call, install_exception(rejection)),
    }
}

// ---------------------------------------------------------------------------
// hash_info table
// ---------------------------------------------------------------------------

struct HashInfoEntry {
    /// Output digest size in bytes.
    size: u32,
    /// OpenSSL EVP_MD NID (integer or `undefined`).
    nid: Option<i64>,
    /// Input block size in bytes.
    block_size: u32,
}

impl HashInfoEntry {
    const fn new(size: u32, nid: Option<i64>, block_size: u32) -> Self {
        Self {
            size,
            nid,
            block_size,
        }
    }
}

fn lookup_hash_info(name: &str) -> Option<HashInfoEntry> {
    // Data captured from OTP 29.0.5 via `crypto:hash_info(Algo)`.
    // NID `type` field: the OpenSSL EVP_MD NID.
    // For SHA-1: OTP returns `#{size => 20, type => 64, block_size => 64}`.
    // Note: sha512_224 / sha512_256 output sizes are 28 and 32 bytes.
    match name {
        "sha" => Some(HashInfoEntry::new(20, Some(64), 64)),
        "sha224" => Some(HashInfoEntry::new(28, Some(675), 64)),
        "sha256" => Some(HashInfoEntry::new(32, Some(672), 64)),
        "sha384" => Some(HashInfoEntry::new(48, Some(673), 128)),
        "sha512" => Some(HashInfoEntry::new(64, Some(674), 128)),
        "sha512_224" => Some(HashInfoEntry::new(28, Some(1094), 128)),
        "sha512_256" => Some(HashInfoEntry::new(32, Some(1095), 128)),
        "sha3_224" => Some(HashInfoEntry::new(28, Some(1096), 144)),
        "sha3_256" => Some(HashInfoEntry::new(32, Some(1097), 136)),
        "sha3_384" => Some(HashInfoEntry::new(48, Some(1098), 104)),
        "sha3_512" => Some(HashInfoEntry::new(64, Some(1099), 72)),
        "md5" => Some(HashInfoEntry::new(16, Some(4), 64)),
        "md4" => Some(HashInfoEntry::new(16, Some(257), 64)),
        "ripemd160" => Some(HashInfoEntry::new(20, Some(117), 64)),
        "sm3" => Some(HashInfoEntry::new(32, Some(1143), 64)),
        "blake2b" => Some(HashInfoEntry::new(64, Some(1056), 128)),
        "blake2s" => Some(HashInfoEntry::new(32, Some(1057), 64)),
        // OpenSSL reports a zero fixed digest size for extendable-output
        // functions. `crypto:hash/2`'s 16/32-byte defaults are a separate
        // wrapper policy and do not change hash_info/1.
        "shake128" => Some(HashInfoEntry::new(0, Some(1100), 168)),
        "shake256" => Some(HashInfoEntry::new(0, Some(1101), 136)),
        _ => None,
    }
}

/// Native metadata for OTP's loaded `crypto:hash_info/1` NIF.
#[dreamvm_bif_macro::bif(module = "crypto", name = "hash_info", arity = 1, cost = 2)]
pub fn bif_hash_info_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let info = match args.with_term_ref(0, |value| {
        value
            .as_atom()
            .map(|atom| atom.and_then(|atom| lookup_hash_info(atom.as_str())))
    }) {
        Ok(Ok(Some(info))) => info,
        Ok(Ok(None)) => return raise(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) => return raise(call, ExceptionSpec::RustPanic),
        Err(rejection) => return raise(call, access_exception(rejection)),
    };
    match call.return_built(args, &[], move |builder| {
        let block_size = builder.signed_integer(i64::from(info.block_size))?;
        let size = builder.signed_integer(i64::from(info.size))?;
        let type_value = match info.nid {
            Some(nid) => builder.signed_integer(nid)?,
            None => builder.atom(Atom::known("undefined"))?,
        };
        let map = builder.ordered_atom_map(&[
            (Atom::known("block_size"), block_size),
            (Atom::known("size"), size),
            (Atom::known("type"), type_value),
        ])?;
        builder.select(map)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => raise(call, install_exception(rejection)),
    }
}
