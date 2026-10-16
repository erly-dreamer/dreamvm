//! Selected private `crypto:mac_nif/4` behind OTP's `crypto.beam:mac/4`.
//!
//! The BEAM wrapper converts the key to a binary and resolves cipher aliases.
//! The NIF accepts nested iodata for its text and key, then computes HMAC,
//! CMAC, or Poly1305. OTP moves text above 20,000 bytes to a dirty CPU worker.

use aes::{Aes128, Aes192, Aes256};
use blake2::{Blake2b512, Blake2s256};
use cmac::{Cmac, Mac as CmacTrait};
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, RegionSetTermWalkControl, RegionSetTermWalkEdge, RegionSetTermWalkVisit,
    TermRefWalkEvent,
};
use dreamvm_error::{ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_resources::CancelToken;
use dreamvm_resources::native_trap::trap_blocking_resume_future_with;
use dreamvm_term::{
    LexicalTermClass, OwnedBinaryBytes, RegionSetTermBuildRejection,
    RegionSetTermProjectionRejection,
};
use hmac::Hmac;
use md4::Md4;
use md5::Md5;
use poly1305::Poly1305;
use ripemd::Ripemd160;
use sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512};
use sm3::Sm3;

const DIRECT_TEXT_MAX: usize = 20_000;

#[derive(Clone, Copy, Debug)]
enum MacFailure {
    Badarg,
    Error,
    Allocation,
    Cancelled,
}

type MacResult = Result<Vec<u8>, MacFailure>;

fn exception(failure: MacFailure) -> ExceptionSpec {
    match failure {
        MacFailure::Badarg => ExceptionSpec::Badarg,
        MacFailure::Error => ExceptionSpec::ErrorName("error"),
        MacFailure::Allocation => ExceptionSpec::SystemLimit,
        MacFailure::Cancelled => ExceptionSpec::RustPanic,
    }
}

fn raise<'call>(call: &mut NativeCall<'call>, failure: MacFailure) -> NativeOutcome<'call> {
    call.raise(exception(failure))
        .expect("a rejected MAC call leaves its exception terminal available")
}

fn projection_error(error: RegionSetTermProjectionRejection) -> MacFailure {
    match error {
        RegionSetTermProjectionRejection::Allocation => MacFailure::Allocation,
        _ => MacFailure::Cancelled,
    }
}

fn access_error(error: BifArgAccessRejection) -> MacFailure {
    match error {
        BifArgAccessRejection::Projection(error) => projection_error(error),
        _ => MacFailure::Cancelled,
    }
}

fn read_atom(args: BifArgs<'_>, index: usize) -> Result<String, MacFailure> {
    match args.with_term_ref(index, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => Ok(atom.as_str().to_owned()),
        Ok(Ok(None)) => Err(MacFailure::Badarg),
        Ok(Err(error)) => Err(projection_error(error)),
        Err(error) => Err(access_error(error)),
    }
}

/// Flatten nested iodata with the resident owner's stackless lexical walk.
/// An integer is valid only as a list head; a binary is valid at any edge.
fn read_iodata(args: BifArgs<'_>, index: usize) -> Result<Vec<u8>, MacFailure> {
    let read = args.with_term_ref(index, |root| {
        let mut bytes = Vec::new();
        let mut failure = None;
        let visit = root.walk_selected(|event| {
            let TermRefWalkEvent::Enter { edge, value } = event else {
                return RegionSetTermWalkControl::Skip;
            };
            let class = match value.class() {
                Ok(class) => class,
                Err(error) => {
                    failure = Some(projection_error(error));
                    return RegionSetTermWalkControl::Stop;
                }
            };
            match class {
                LexicalTermClass::ListCell => RegionSetTermWalkControl::ListCell,
                LexicalTermClass::Nil => RegionSetTermWalkControl::Skip,
                LexicalTermClass::Integer if edge == RegionSetTermWalkEdge::ListHead => {
                    match value.as_small() {
                        Some(byte @ 0..=255) => {
                            if bytes.try_reserve(1).is_err() {
                                failure = Some(MacFailure::Allocation);
                                return RegionSetTermWalkControl::Stop;
                            }
                            bytes.push(byte as u8);
                        }
                        _ => {
                            failure = Some(MacFailure::Badarg);
                            return RegionSetTermWalkControl::Stop;
                        }
                    }
                    RegionSetTermWalkControl::Skip
                }
                LexicalTermClass::Binary { .. } => {
                    match value.with_binary_bytes(|chunk| {
                        bytes
                            .try_reserve(chunk.len())
                            .map_err(|_| MacFailure::Allocation)?;
                        bytes.extend_from_slice(chunk);
                        Ok(())
                    }) {
                        Ok(Some(Ok(()))) => {}
                        Ok(Some(Err(error))) => {
                            failure = Some(error);
                            return RegionSetTermWalkControl::Stop;
                        }
                        Ok(None) => {
                            failure = Some(MacFailure::Badarg);
                            return RegionSetTermWalkControl::Stop;
                        }
                        Err(error) => {
                            failure = Some(projection_error(error));
                            return RegionSetTermWalkControl::Stop;
                        }
                    }
                    RegionSetTermWalkControl::Skip
                }
                _ => {
                    failure = Some(MacFailure::Badarg);
                    RegionSetTermWalkControl::Stop
                }
            }
        });
        if let Some(failure) = failure {
            return Err(failure);
        }
        match visit {
            Ok(RegionSetTermWalkVisit::Complete { .. }) => Ok(bytes),
            Ok(RegionSetTermWalkVisit::Stopped { .. } | RegionSetTermWalkVisit::Cycle { .. }) => {
                Err(MacFailure::Badarg)
            }
            Err(error) => Err(projection_error(error)),
        }
    });
    read.map_err(access_error)?
}

#[cfg(feature = "borrow-direct-binary-data")]
enum MacData {
    DirectBinary { len: usize },
    Owned(Vec<u8>),
}

#[cfg(feature = "borrow-direct-binary-data")]
impl MacData {
    fn len(&self) -> usize {
        match self {
            Self::DirectBinary { len } => *len,
            Self::Owned(bytes) => bytes.len(),
        }
    }
}

#[cfg(feature = "borrow-direct-binary-data")]
fn read_mac_data(args: BifArgs<'_>, index: usize) -> Result<MacData, MacFailure> {
    let binary_len = args
        .with_term_ref(index, |value| {
            if !matches!(value.class()?, LexicalTermClass::Binary { .. }) {
                return Ok(None);
            }
            value.with_binary_bytes(<[u8]>::len)
        })
        .map_err(access_error)?
        .map_err(projection_error)?;
    match binary_len {
        Some(len) if len <= DIRECT_TEXT_MAX => Ok(MacData::DirectBinary { len }),
        _ => read_iodata(args, index).map(MacData::Owned),
    }
}

#[cfg(feature = "borrow-direct-binary-data")]
fn with_mac_data(
    args: BifArgs<'_>,
    index: usize,
    data: &MacData,
    read: impl FnOnce(&[u8]) -> MacResult,
) -> MacResult {
    match data {
        MacData::Owned(bytes) => read(bytes),
        // This branded argument stays immutable through the intervening
        // argument projections. No source loan spans those projections.
        MacData::DirectBinary { .. } => args
            .with_term_ref(index, |value| value.with_binary_bytes(read))
            .map_err(access_error)?
            .map_err(projection_error)?
            .ok_or(MacFailure::Badarg)?,
    }
}

#[cfg(all(test, feature = "borrow-direct-binary-data"))]
#[test]
fn direct_mac_data_retains_original_match_context_refusal() {
    crate::direct_data_test_source::with_match_context(|args| {
        assert!(matches!(read_iodata(args, 0), Err(MacFailure::Cancelled)));
        assert!(matches!(read_mac_data(args, 0), Err(MacFailure::Cancelled)));
    });
}

fn return_binary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    bytes: Vec<u8>,
) -> NativeOutcome<'call> {
    match call.return_binary(args, bytes) {
        Ok(outcome) => outcome,
        Err(
            NativeCallInstallRejection::Allocation
            | NativeCallInstallRejection::Build(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
            ),
        ) => raise(call, MacFailure::Allocation),
        Err(_) => raise(call, MacFailure::Cancelled),
    }
}

struct MacResumeRecipe {
    result: MacResult,
}

impl ResumeRecipe for MacResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match self.result {
            Ok(bytes) => context.return_term(|builder, roots| {
                debug_assert!(roots.is_empty());
                let binary = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
                builder.select_result(binary)
            }),
            Err(failure) => {
                let atom = match failure {
                    MacFailure::Badarg => "badarg",
                    MacFailure::Error => "error",
                    MacFailure::Allocation => "system_limit",
                    MacFailure::Cancelled => "rust_panic",
                };
                crate::trap_resume::raise_atom(context, erly_symbols::Atom::known(atom))
            }
        }
    }
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "mac_nif",
    arity = 4,
    cost = 50,
    visibility = "private_nif"
)]
pub fn bif_mac_nif_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    // The NIF checks text before key or algorithms. The public BEAM wrapper
    // already converted Key0 to binary before reaching this private leaf.
    #[cfg(not(feature = "borrow-direct-binary-data"))]
    let data = match read_iodata(args, 3) {
        Ok(data) if data.len() <= i32::MAX as usize => data,
        Ok(_) => return raise(call, MacFailure::Badarg),
        Err(failure) => return raise(call, failure),
    };
    #[cfg(feature = "borrow-direct-binary-data")]
    let data = match read_mac_data(args, 3) {
        Ok(data) if data.len() <= i32::MAX as usize => data,
        Ok(_) => return raise(call, MacFailure::Badarg),
        Err(failure) => return raise(call, failure),
    };
    let key = match read_iodata(args, 2) {
        Ok(key) => key,
        Err(failure) => return raise(call, failure),
    };
    let mac_type = match read_atom(args, 0) {
        Ok(mac_type) => mac_type,
        Err(failure) => return raise(call, failure),
    };
    let subtype = match mac_type.as_str() {
        "hmac" | "cmac" => match read_atom(args, 1) {
            Ok(subtype) => subtype,
            Err(failure) => return raise(call, failure),
        },
        _ => String::new(),
    };
    if data.len() <= DIRECT_TEXT_MAX {
        #[cfg(not(feature = "borrow-direct-binary-data"))]
        return match compute_mac(&mac_type, &subtype, &key, &data, &CancelToken::never()) {
            Ok(bytes) => return_binary(call, args, bytes),
            Err(failure) => raise(call, failure),
        };
        #[cfg(feature = "borrow-direct-binary-data")]
        return match with_mac_data(args, 3, &data, |bytes| {
            compute_mac(&mac_type, &subtype, &key, bytes, &CancelToken::never())
        }) {
            Ok(bytes) => return_binary(call, args, bytes),
            Err(failure) => raise(call, failure),
        };
    }
    #[cfg(feature = "borrow-direct-binary-data")]
    let MacData::Owned(data) = data else {
        unreachable!("direct binary is bounded by the direct threshold")
    };
    let work = move |cancel| compute_mac(&mac_type, &subtype, &key, &data, &cancel);
    match trap_blocking_resume_future_with(
        work,
        |result| -> Box<dyn ResumeRecipe + Send> { Box::new(MacResumeRecipe { result }) },
        || -> Box<dyn ResumeRecipe + Send> {
            Box::new(MacResumeRecipe {
                result: Err(MacFailure::Cancelled),
            })
        },
    ) {
        Ok(future) => NativeOutcome::TrapFuture(future),
        Err(_) => raise(call, MacFailure::Allocation),
    }
}

fn compute_mac(
    mac_type: &str,
    subtype: &str,
    key: &[u8],
    data: &[u8],
    cancel: &CancelToken,
) -> MacResult {
    if cancel.is_cancelled() {
        return Err(MacFailure::Cancelled);
    }
    let result = match mac_type {
        "hmac" => hmac_bytes(subtype, key, data),
        "cmac" => cmac_bytes(subtype, key, data),
        "poly1305" => poly1305_bytes(key, data),
        _ => Err(MacFailure::Badarg),
    }?;
    if cancel.is_cancelled() {
        Err(MacFailure::Cancelled)
    } else {
        Ok(result)
    }
}

macro_rules! hmac_digest {
    ($digest:ty, $key:expr, $data:expr) => {{
        let mut mac = Hmac::<$digest>::new_from_slice($key).map_err(|_| MacFailure::Badarg)?;
        mac.update($data);
        Ok(mac.finalize().into_bytes().to_vec())
    }};
}

fn hmac_bytes(subtype: &str, key: &[u8], data: &[u8]) -> MacResult {
    match subtype {
        "sha" => {
            let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key);
            Ok(ring::hmac::sign(&key, data).as_ref().to_vec())
        }
        "sha224" => hmac_digest!(Sha224, key, data),
        "sha256" => hmac_digest!(Sha256, key, data),
        "sha384" => hmac_digest!(Sha384, key, data),
        "sha512" => hmac_digest!(Sha512, key, data),
        "sha512_224" => hmac_digest!(Sha512_224, key, data),
        "sha512_256" => hmac_digest!(Sha512_256, key, data),
        "sha3_224" => hmac_digest!(Sha3_224, key, data),
        "sha3_256" => hmac_digest!(Sha3_256, key, data),
        "sha3_384" => hmac_digest!(Sha3_384, key, data),
        "sha3_512" => hmac_digest!(Sha3_512, key, data),
        "md5" => hmac_digest!(Md5, key, data),
        "ripemd160" => hmac_digest!(Ripemd160, key, data),
        "sm3" => hmac_digest!(Sm3, key, data),
        "md4" => hmac_digest!(Md4, key, data),
        "blake2b" => Ok(hmac_rfc2104::<Blake2b512>(key, data, 128)),
        "blake2s" => Ok(hmac_rfc2104::<Blake2s256>(key, data, 64)),
        "shake128" | "shake256" => Err(MacFailure::Error),
        _ => Err(MacFailure::Badarg),
    }
}

/// HMAC over variable-output BLAKE2 cores with OpenSSL's native block sizes.
fn hmac_rfc2104<D: digest::Digest>(key: &[u8], data: &[u8], block_size: usize) -> Vec<u8> {
    let mut block_key = vec![0u8; block_size];
    if key.len() > block_size {
        let hashed = D::digest(key);
        block_key[..hashed.len()].copy_from_slice(&hashed);
    } else {
        block_key[..key.len()].copy_from_slice(key);
    }
    let mut inner = D::new();
    let ipad: Vec<u8> = block_key.iter().map(|byte| byte ^ 0x36).collect();
    inner.update(&ipad);
    inner.update(data);
    let inner_digest = inner.finalize();
    let mut outer = D::new();
    let opad: Vec<u8> = block_key.iter().map(|byte| byte ^ 0x5c).collect();
    outer.update(&opad);
    outer.update(&inner_digest);
    outer.finalize().to_vec()
}

macro_rules! cmac_digest {
    ($cipher:ty, $key:expr, $data:expr) => {{
        let mut mac =
            <Cmac<$cipher> as CmacTrait>::new_from_slice($key).map_err(|_| MacFailure::Badarg)?;
        CmacTrait::update(&mut mac, $data);
        Ok(mac.finalize().into_bytes().to_vec())
    }};
}

fn cmac_bytes(subtype: &str, key: &[u8], data: &[u8]) -> MacResult {
    match (subtype, key.len()) {
        ("aes_128_cbc" | "aes_cbc", 16) => cmac_digest!(Aes128, key, data),
        ("aes_192_cbc" | "aes_cbc", 24) => cmac_digest!(Aes192, key, data),
        ("aes_256_cbc" | "aes_cbc", 32) => cmac_digest!(Aes256, key, data),
        _ => Err(MacFailure::Badarg),
    }
}

fn poly1305_bytes(key: &[u8], data: &[u8]) -> MacResult {
    use poly1305::universal_hash::KeyInit;

    let key: &[u8; 32] = key.try_into().map_err(|_| MacFailure::Badarg)?;
    let mac = Poly1305::new(key.into());
    Ok(mac.compute_unpadded(data).as_slice().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_otp_cmac_and_poly1305_vectors() {
        let message = b"The quick brown fox jumps over the lazy dog";
        let key16 = b"0123456789abcdef";
        let key32 = b"0123456789abcdef0123456789abcdef";
        let cases = [
            (
                "cmac",
                "aes_128_cbc",
                key16.as_slice(),
                "38cef7fe48d6631669575482020db661",
            ),
            (
                "cmac",
                "aes_256_cbc",
                key32.as_slice(),
                "7685318dbe78cad7894155a5c9b298a5",
            ),
            (
                "poly1305",
                "undefined",
                key32.as_slice(),
                "db43e12c7422262b2b1a0d7802892735",
            ),
        ];
        for (kind, subtype, key, expected) in cases {
            let bytes = compute_mac(kind, subtype, key, message, &CancelToken::never()).unwrap();
            let got: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            assert_eq!(got, expected, "{kind}/{subtype}");
        }
    }

    #[test]
    fn pinned_otp_hmac_sha256_vector() {
        let bytes = compute_mac(
            "hmac",
            "sha256",
            b"testkey",
            b"hello world",
            &CancelToken::never(),
        )
        .unwrap();
        let got: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(
            got,
            "15c20fd44861395effc1d2ea3190fb7e56717be406e3de0b080443853e17c877"
        );
    }

    #[test]
    fn direct_worker_threshold_and_digest_errors() {
        assert_eq!(DIRECT_TEXT_MAX, 20_000);
        assert!(matches!(
            hmac_bytes("sha1", b"k", b"d"),
            Err(MacFailure::Badarg)
        ));
        assert!(matches!(
            hmac_bytes("shake128", b"k", b"d"),
            Err(MacFailure::Error)
        ));
        assert!(hmac_bytes("sha", b"k", b"d").is_ok());
    }
}
