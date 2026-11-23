//! Direct Micro-Core `CoreBifRegistration` entries for all 45 OTP `crypto` NIF leaves,
//! backed by `CompatNativeCall` (`compat_v1_shim`), `SharedColdResourceTable` (`HDR_COLD_HANDLE`),
//! and the crate's pure-Rust cryptographic engines.

use std::sync::Mutex;

use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatExceptionSpec, CompatListItem, CompatNativeCall, CompatOutcome,
    CompatTermRef, CompatV1BifKind, dispatch_v1_as_core_bif,
};
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BifRet, BifVal};
use dreamvm_core_heap::binary::read_binary;
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_TRUE, ATOM_UNDEFINED, RawWord, SPACE_YOUNG, TAG_TUPLE,
};
use dreamvm_resources::CancelToken;
use erly_symbols::Atom;
use num_bigint::BigUint;
use num_traits::Zero as _;

use crate::cipher_selected::{
    AeadAlgorithm, AeadAppendedDirectOutput, AeadAppendedOutput, AeadDirectOutput, AeadOutput,
    AeadState, AeadTag, CipherFailure, CipherOptions, CipherPadding, StreamState, aead_badarg,
    aead_cipher_valid, aead_error, aead_run_direct, aead_run_resolved, api_badarg,
    init_stream_state_raw, run_one_time_cipher, run_one_time_cipher_direct,
};
use crate::generate_key::{
    KeyFailure, RsaRequest, RsaWorkError, compute_ec_named, compute_evp_key, generate_ec_named,
    generate_evp_key, rsa_generate_work,
};
use crate::mac::{MacFailure, compute_mac};
use crate::mlkem::{KemFailure, Variant as MlKemVariant, decapsulate, encapsulate};
use crate::pbkdf2::{Digest as Pbkdf2Digest, WorkError as Pbkdf2WorkError, derive_key};
use crate::pkey_selected::{
    PkeyFailure, RsaOptions, RsaPadding, SignInput, backend_failure, check_algorithm, check_digest,
    check_prehashed_size, digest_len, ecdsa_sign, ecdsa_verify, eddsa_sign, eddsa_verify,
    mldsa_failure, resolve_input, rsa_private_from_parts, rsa_sign_pkcs1, rsa_sign_pss,
    rsa_sign_pss_custom, rsa_verify_pkcs1, rsa_verify_pss, rsa_verify_pss_custom,
};
use crate::rand_selected::{bn_bytes, rand_below, unsigned_mpint};
use crate::rsa_crypt_selected::{
    CryptFailure, CryptOptions, OaepOptions, Padding as RsaCryptPadding, crypt as rsa_crypt_op,
    nif_badarg as rsa_nif_badarg, supported_digest,
};
use crate::streaming::{HashOrXofInner, new_hash_state};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CryptoHashNifErrorKind {
    OneShotBadDigestType,
    OneShotNotIolist,
    InitBadDigestType,
    UpdateBadState,
    FinalBadState,
    XofBadState,
    XofBadLength,
    XofLowLevel,
}

impl CryptoHashNifErrorKind {
    const fn reason_id(self) -> &'static str {
        match self {
            Self::XofLowLevel => "error",
            Self::OneShotBadDigestType
            | Self::OneShotNotIolist
            | Self::InitBadDigestType
            | Self::UpdateBadState
            | Self::FinalBadState
            | Self::XofBadState
            | Self::XofBadLength => "badarg",
        }
    }

    const fn c_argument(self) -> i64 {
        match self {
            Self::OneShotBadDigestType => 0,
            Self::OneShotNotIolist => 1,
            Self::InitBadDigestType
            | Self::UpdateBadState
            | Self::FinalBadState
            | Self::XofBadState => 0,
            Self::XofBadLength => 1,
            Self::XofLowLevel => -1,
        }
    }

    const fn c_line(self) -> i64 {
        match self {
            Self::OneShotBadDigestType => 111,
            Self::OneShotNotIolist => 118,
            Self::InitBadDigestType => 175,
            Self::UpdateBadState => 219,
            Self::FinalBadState => 253,
            Self::XofBadState => 571,
            Self::XofBadLength => 573,
            Self::XofLowLevel => 583,
        }
    }

    const fn message(self) -> &'static str {
        match self {
            Self::OneShotBadDigestType | Self::InitBadDigestType => "Bad digest type",
            Self::OneShotNotIolist => "Not iolist",
            Self::UpdateBadState | Self::FinalBadState | Self::XofBadState => "Bad state",
            Self::XofBadLength => "Bad len",
            Self::XofLowLevel => "Low-level call EVP_DigestFinalXOF failed",
        }
    }
}

struct CoreHashRes {
    inner: HashOrXofInner,
}

struct CoreCipherRes {
    state: Mutex<Option<StreamState>>,
}

struct CoreAeadRes {
    state: AeadState,
}

fn flatten_iodata_ref(root: CompatTermRef<'_>) -> Option<Vec<u8>> {
    if let Some(bytes) = root.as_aligned_bytes() {
        return Some(bytes.into_owned());
    }
    if root.is_nil() {
        return Some(Vec::new());
    }
    let _ = root.list_head_tail()?;
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(cur) = stack.pop() {
        if cur.is_nil() {
            continue;
        }
        if let Some(bytes) = cur.as_aligned_bytes() {
            out.extend_from_slice(&bytes);
            continue;
        }
        let mut iter = cur;
        while let Some((head, tail)) = iter.list_head_tail() {
            if !tail.is_nil() {
                stack.push(tail);
            }
            if let Some(byte) = head.as_u64().and_then(|v| u8::try_from(v).ok()) {
                out.push(byte);
                break;
            } else if let Some(bytes) = head.as_aligned_bytes() {
                out.extend_from_slice(&bytes);
                break;
            } else if head.is_nil() {
                break;
            } else if head.list_head_tail().is_some() {
                iter = head;
            } else {
                return None;
            }
        }
        if iter.list_head_tail().is_none() && !iter.is_nil() && iter.as_aligned_bytes().is_none() {
            return None;
        }
    }
    Some(out)
}

fn read_u32_ref(term: CompatTermRef<'_>) -> Option<u32> {
    if let Some(u) = term.as_u64() {
        return u32::try_from(u).ok();
    }
    let (neg, limbs) = term.as_integer_sign_magnitude()?;
    if neg {
        return None;
    }
    match limbs.as_slice() {
        [] => Some(0),
        [w] => u32::try_from(*w).ok(),
        _ => None,
    }
}

fn read_i32_ref(term: CompatTermRef<'_>) -> Option<i32> {
    if let Some(i) = term.as_i64() {
        return i32::try_from(i).ok();
    }
    None
}

fn read_u64_positive(term: CompatTermRef<'_>) -> Result<u64, bool> {
    // Ok(n > 0), Err(true) => zero, Err(false) => non-integer / negative / > u64
    if let Some(u) = term.as_u64() {
        return if u == 0 { Err(true) } else { Ok(u) };
    }
    if term.is_integer()
        && let Some((neg, limbs)) = term.as_integer_sign_magnitude()
    {
        if !neg && limbs.is_empty() {
            return Err(true);
        }
        if !neg && limbs.len() == 1 {
            return if limbs[0] == 0 {
                Err(true)
            } else {
                Ok(limbs[0])
            };
        }
    }
    Err(false)
}

fn raise_hash_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    kind: CryptoHashNifErrorKind,
) -> CompatOutcome<'call> {
    call.raise(CompatExceptionSpec::CryptoNifError {
        file: "hash.c",
        kind: kind.reason_id(),
        line: kind.c_line(),
        argument: kind.c_argument(),
        message: kind.message(),
    })
}

fn raise_cipher<'call>(
    call: &mut CompatNativeCall<'call>,
    failure: CipherFailure,
) -> CompatOutcome<'call> {
    let spec = match failure {
        CipherFailure::Badarg => CompatExceptionSpec::Badarg,
        CipherFailure::Allocation => CompatExceptionSpec::SystemLimit,
        CipherFailure::Api {
            file,
            kind,
            line,
            argument,
            message,
        } => CompatExceptionSpec::CryptoNifError {
            file,
            kind,
            line,
            argument,
            message,
        },
    };
    call.raise(spec)
}

// ============================================================================
// 1. Streaming & One-Shot Hashes + XOF
// ============================================================================

fn impl_hash_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(algo_ref) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(data_ref) = args.get(1) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(mut state) = algo_ref.as_atom_str().and_then(|s| new_hash_state(&s)) else {
        return raise_hash_nif(call, CryptoHashNifErrorKind::OneShotBadDigestType);
    };
    let Some(bytes) = data_ref.as_aligned_bytes() else {
        return raise_hash_nif(call, CryptoHashNifErrorKind::OneShotNotIolist);
    };
    state.update(&bytes);
    call.return_bytes(state.finalize_default().as_bytes())
}

fn impl_hash_init_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(algo_str) = args.get(0).and_then(|t| t.as_atom_str()) else {
        return raise_hash_nif(call, CryptoHashNifErrorKind::InitBadDigestType);
    };
    let Some(inner) = new_hash_state(&algo_str) else {
        return raise_hash_nif(call, CryptoHashNifErrorKind::InitBadDigestType);
    };
    call.return_built(|b| b.resource(CoreHashRes { inner }))
}

fn impl_hash_update_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(mut state) = args
        .get(0)
        .and_then(|t| t.with_resource::<CoreHashRes, _>(|r| r.inner.clone()))
    else {
        return raise_hash_nif(call, CryptoHashNifErrorKind::UpdateBadState);
    };
    let Some(bytes) = args.get(1).and_then(|t| t.as_aligned_bytes()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    state.update(&bytes);
    call.return_built(|b| b.resource(CoreHashRes { inner: state }))
}

fn impl_hash_final_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(state) = args
        .get(0)
        .and_then(|t| t.with_resource::<CoreHashRes, _>(|r| r.inner.clone()))
    else {
        return raise_hash_nif(call, CryptoHashNifErrorKind::FinalBadState);
    };
    call.return_bytes(state.finalize_default().as_bytes())
}

fn impl_hash_final_xof_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(state) = args
        .get(0)
        .and_then(|t| t.with_resource::<CoreHashRes, _>(|r| r.inner.clone()))
    else {
        return raise_hash_nif(call, CryptoHashNifErrorKind::XofBadState);
    };
    let Some(out_bits) = args.get(1).and_then(read_u32_ref) else {
        return raise_hash_nif(call, CryptoHashNifErrorKind::XofBadLength);
    };
    let out_len = (out_bits >> 3) as usize;
    match state {
        HashOrXofInner::Fixed(hash) => {
            let digest = hash.finalize();
            if digest.as_bytes().len() != out_len {
                raise_hash_nif(call, CryptoHashNifErrorKind::XofLowLevel)
            } else {
                call.return_bytes(digest.as_bytes())
            }
        }
        HashOrXofInner::Xof(hash) => {
            let mut buf = Vec::new();
            if buf.try_reserve_exact(out_len).is_err() {
                return call.raise(CompatExceptionSpec::SystemLimit);
            }
            buf.resize(out_len, 0);
            hash.into_reader().read(&mut buf);
            call.charge_extra_reductions(u32::try_from(out_len.div_ceil(16)).unwrap_or(u32::MAX));
            call.return_bytes(&buf)
        }
    }
}

// ============================================================================
// 2. Ciphers & AEAD
// ============================================================================

fn parse_cipher_options(
    root: CompatTermRef<'_>,
    option_index: i64,
) -> Result<CipherOptions, CipherFailure> {
    let mut options = CipherOptions {
        encrypt: true,
        padding: CipherPadding::Undefined,
    };
    if let Some(atom) = root.as_atom_str() {
        return match atom.as_str() {
            "true" => Ok(options),
            "false" | "undefined" => {
                options.encrypt = false;
                Ok(options)
            }
            _ => Err(api_badarg(
                122,
                option_index,
                "Options are not a boolean or a proper list",
            )),
        };
    }
    if root.is_nil() {
        return Ok(options);
    }
    let Some(elems) = root
        .try_fold_list(Vec::new(), |mut acc, item| {
            acc.push(item);
            Ok::<_, ()>(acc)
        })
        .ok()
        .flatten()
    else {
        return Err(api_badarg(
            122,
            option_index,
            "Options are not a boolean or a proper list",
        ));
    };
    let mut saw_encrypt = false;
    let mut saw_padding = false;
    for elem in elems {
        if elem.tuple_len() != Some(2) {
            return Err(api_badarg(
                141,
                option_index,
                "Options must be a property list!",
            ));
        }
        let Some(k) = elem.tuple_element(0).and_then(|t| t.as_atom_str()) else {
            return Err(api_badarg(176, option_index, "Bad tag in option!"));
        };
        let v_atom = elem.tuple_element(1).and_then(|t| t.as_atom_str());
        match k.as_str() {
            "encrypt" => {
                if saw_encrypt {
                    return Err(api_badarg(
                        146,
                        option_index,
                        "'encrypt' option is present more than once!",
                    ));
                }
                saw_encrypt = true;
                options.encrypt = match v_atom.as_deref() {
                    Some("true") => true,
                    Some("false" | "undefined") => false,
                    _ => {
                        return Err(api_badarg(
                            154,
                            option_index,
                            "The 'encrypt' option must be a boolean!",
                        ));
                    }
                };
            }
            "padding" => {
                if saw_padding {
                    return Err(api_badarg(
                        159,
                        option_index,
                        "The 'padding' option is present more than once!",
                    ));
                }
                saw_padding = true;
                options.padding = match v_atom.as_deref() {
                    Some("undefined") => CipherPadding::Undefined,
                    Some("none") => CipherPadding::None,
                    Some("pkcs_padding") => CipherPadding::Pkcs,
                    Some("zero") => CipherPadding::Zero,
                    Some("random") => CipherPadding::Random,
                    _ => {
                        return Err(api_badarg(170, option_index, "Bad 'padding' option value"));
                    }
                };
            }
            _ => return Err(api_badarg(176, option_index, "Bad tag in option!")),
        }
    }
    Ok(options)
}

fn init_cipher_from_compat_args(
    args: CompatBifArgs<'_>,
    cipher_override: Option<&str>,
    option_index: usize,
) -> Result<StreamState, CipherFailure> {
    let opt_ref = args.get(option_index).ok_or(CipherFailure::Badarg)?;
    let options = parse_cipher_options(opt_ref, option_index as i64)?;
    let key = args
        .get(1)
        .and_then(flatten_iodata_ref)
        .ok_or_else(|| api_badarg(230, 1, "Bad key"))?;
    let owned_name;
    let cipher_name = match cipher_override {
        Some(s) => s,
        None => {
            owned_name = args
                .get(0)
                .and_then(|t| t.as_atom_str())
                .ok_or_else(|| api_badarg(237, 0, "Cipher id is not an atom"))?;
            owned_name.as_str()
        }
    };
    let iv_ref = args.get(2).ok_or(CipherFailure::Badarg)?;
    let iv_is_undef = iv_ref.is_atom_str("undefined");
    let iv_bytes = flatten_iodata_ref(iv_ref);
    init_stream_state_raw(cipher_name, &key, iv_bytes.as_deref(), iv_is_undef, options)
}

fn impl_ng_crypto_init_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(arg0) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if let Some(cipher_name) = arg0.as_atom_str() {
        return match init_cipher_from_compat_args(args, Some(&cipher_name), 3) {
            Ok(state) => call.return_built(|b| {
                b.resource(CoreCipherRes {
                    state: Mutex::new(Some(state)),
                })
            }),
            Err(f) => raise_cipher(call, f),
        };
    }
    let Some(encrypt) = args
        .get(3)
        .and_then(|t| t.as_atom_str())
        .and_then(|s| match s.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        })
    else {
        let has_res = arg0.with_resource::<CoreCipherRes, _>(|_| ()).is_some();
        if !has_res {
            return raise_cipher(call, api_badarg(707, 0, "Expected cipher name atom"));
        }
        return raise_cipher(call, api_badarg(695, 3, "Expected true or false"));
    };
    let reset_ok = arg0.with_resource::<CoreCipherRes, _>(|res| {
        let mut guard = res.state.lock().unwrap_or_else(|e| e.into_inner());
        let current = guard.as_ref()?;
        let mut next = current.clone();
        next.reset_direction(encrypt);
        *guard = Some(next);
        Some(())
    });
    if matches!(reset_ok, Some(Some(()))) {
        call.return_arg(args, 0)
    } else {
        raise_cipher(call, api_badarg(707, 0, "Expected cipher name atom"))
    }
}

fn impl_ng_crypto_update_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(data) = args.get(1).and_then(flatten_iodata_ref) else {
        return raise_cipher(call, api_badarg(745, 1, "expected binary"));
    };
    if data.len() > i32::MAX as usize {
        return raise_cipher(call, api_badarg(745, 1, "too long data"));
    }
    let Some(res_out) = args.get(0).and_then(|t| {
        t.with_resource::<CoreCipherRes, _>(|res| {
            let mut guard = res.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(current) = guard.as_ref() else {
                return Err(api_badarg(729, 0, "Bad State"));
            };
            let mut next = current.clone();
            let output = next.update(&data)?;
            *guard = Some(next);
            Ok(output)
        })
    }) else {
        return raise_cipher(call, api_badarg(729, 0, "Bad State"));
    };
    match res_out {
        Ok(bytes) => call.return_bytes(&bytes),
        Err(f) => raise_cipher(call, f),
    }
}

fn impl_ng_crypto_final_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(res_out) = args.get(0).and_then(|t| {
        t.with_resource::<CoreCipherRes, _>(|res| {
            let mut guard = res.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(current) = guard.as_ref() else {
                return Err(api_badarg(771, 0, "Bad State"));
            };
            let mut next = current.clone();
            let output = next.finalize()?;
            *guard = Some(next);
            Ok(output)
        })
    }) else {
        return raise_cipher(call, api_badarg(771, 0, "Bad State"));
    };
    match res_out {
        Ok(bytes) => call.return_bytes(&bytes),
        Err(f) => raise_cipher(call, f),
    }
}

fn impl_ng_crypto_get_data_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(Some(data)) = args.get(0).and_then(|t| {
        t.with_resource::<CoreCipherRes, _>(|res| {
            let guard = res.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(StreamState::data)
        })
    }) else {
        return raise_cipher(call, api_badarg(882, 0, "Bad State"));
    };
    call.return_built(|b| {
        let k_enc = b.atom_str("encrypt")?;
        let v_enc = b.atom_str(if data.encrypt { "true" } else { "false" })?;
        let k_ps = b.atom_str("padding_size")?;
        let v_ps = b.i64(data.padding_size)?;
        let k_pt = b.atom_str("padding_type")?;
        let v_pt = b.atom_str(match data.padding {
            CipherPadding::Undefined => "undefined",
            CipherPadding::None => "none",
            CipherPadding::Pkcs => "pkcs_padding",
            CipherPadding::Zero => "zero",
            CipherPadding::Random => "random",
        })?;
        let k_sz = b.atom_str("size")?;
        let v_sz = b.i64(data.size)?;
        b.map_from_pairs(&[(k_enc, v_enc), (k_ps, v_ps), (k_pt, v_pt), (k_sz, v_sz)])
    })
}

fn impl_ng_crypto_one_time_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(data) = args.get(3).and_then(flatten_iodata_ref) else {
        return raise_cipher(call, api_badarg(851, 3, "expected binary as data"));
    };
    if data.len() > i32::MAX as usize {
        return raise_cipher(call, api_badarg(854, 3, "too long data"));
    }
    let state = match init_cipher_from_compat_args(args, None, 4) {
        Ok(s) => s,
        Err(f) => return raise_cipher(call, f),
    };
    match run_one_time_cipher(state, &data) {
        Ok(bytes) => call.return_bytes(&bytes),
        Err(f) => raise_cipher(call, f),
    }
}

fn impl_aead_cipher_nif_7<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let encrypt = match args.get(6).and_then(|t| t.as_atom_str()).as_deref() {
        Some("true" | "undefined") => true,
        Some("false") => false,
        _ => return raise_cipher(call, aead_badarg(180, 6, "Bad enc flag")),
    };
    let Some(cipher) = args.get(0).and_then(|t| t.as_atom_str()) else {
        return raise_cipher(call, aead_badarg(187, 0, "non-atom cipher type"));
    };
    let Some(key) = args.get(1).and_then(flatten_iodata_ref) else {
        return raise_cipher(call, aead_badarg(189, 1, "non-binary key"));
    };
    let Some(iv) = args.get(2).and_then(flatten_iodata_ref) else {
        return raise_cipher(call, aead_badarg(191, 2, "non-binary iv"));
    };
    let Some(data) = args.get(3).and_then(flatten_iodata_ref) else {
        return raise_cipher(call, aead_badarg(193, 3, "non-binary text"));
    };
    let Some(aad) = args.get(4).and_then(flatten_iodata_ref) else {
        return raise_cipher(call, aead_badarg(197, 4, "non-binary AAD"));
    };
    let tag_vec: Option<Vec<u8>>;
    let tag_len_opt: Option<usize>;
    if encrypt {
        let Some(len) = args.get(5).and_then(read_u32_ref) else {
            return raise_cipher(call, aead_badarg(201, 5, "Bad Tag length"));
        };
        tag_len_opt = Some(len as usize);
        tag_vec = None;
    } else {
        let Some(t) = args.get(5).and_then(flatten_iodata_ref) else {
            return raise_cipher(call, aead_badarg(205, 5, "non-binary Tag"));
        };
        tag_len_opt = None;
        tag_vec = Some(t);
    }
    let tag = match (tag_len_opt, tag_vec.as_deref()) {
        (Some(l), None) => AeadTag::Length(l),
        (None, Some(b)) => AeadTag::Bytes(b),
        _ => unreachable!(),
    };
    let tag_len = match &tag {
        AeadTag::Length(l) => *l,
        AeadTag::Bytes(b) => b.len(),
    };
    if [tag_len, key.len(), iv.len(), data.len(), aad.len()]
        .into_iter()
        .any(|l| l > i32::MAX as usize)
    {
        return raise_cipher(call, aead_badarg(215, 5, "binary too long"));
    }
    let algo = match aead_cipher_valid(&cipher, key.len(), false) {
        Ok(a) => a,
        Err(f) => return raise_cipher(call, f),
    };
    match aead_run_resolved(algo, &key, &iv, &data, &aad, &tag) {
        Ok(AeadOutput::Encrypted { ciphertext, tag }) => call.return_built(|b| {
            let ct = b.bytes(&ciphertext)?;
            let tg = b.bytes(&tag)?;
            b.tuple(&[ct, tg])
        }),
        Ok(AeadOutput::Plain(plain)) => call.return_bytes(&plain),
        Ok(AeadOutput::AuthenticationFailed) => call.return_atom_str("error"),
        Err(f) => raise_cipher(call, f),
    }
}

fn impl_aead_cipher_init_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let encrypt = match args.get(3).and_then(|t| t.as_atom_str()).as_deref() {
        Some("true") => true,
        Some("false") => false,
        _ => return raise_cipher(call, aead_badarg(95, 3, "Bad enc flag")),
    };
    let Some(cipher) = args.get(0).and_then(|t| t.as_atom_str()) else {
        return raise_cipher(call, aead_badarg(102, 0, "non-atom cipher type"));
    };
    let Some(key) = args.get(1).and_then(|t| t.as_aligned_bytes()) else {
        return raise_cipher(call, aead_badarg(105, 1, "non-binary key"));
    };
    let Some(tag_len_u32) = args.get(2).and_then(read_u32_ref) else {
        return raise_cipher(call, aead_badarg(109, 2, "Bad Tag length"));
    };
    let tag_len = tag_len_u32 as usize;
    if tag_len > i32::MAX as usize || key.len() > i32::MAX as usize {
        return raise_cipher(call, aead_badarg(113, 1, "key or tag too long"));
    }
    let algo = match aead_cipher_valid(&cipher, key.len(), true) {
        Ok(a) => a,
        Err(f) => return raise_cipher(call, f),
    };
    let state = AeadState::new(algo, key.into_owned(), tag_len, encrypt);
    call.return_built(|b| b.resource(CoreAeadRes { state }))
}

fn impl_aead_cipher_nif_4<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(iv) = args.get(1).and_then(flatten_iodata_ref) else {
        // Validate state first per aead.c::aead_cipher_nif/4
        let has_state = args
            .get(0)
            .and_then(|t| t.with_resource::<CoreAeadRes, _>(|_| true))
            .unwrap_or(false);
        if !has_state {
            return raise_cipher(call, aead_badarg(244, 0, "Bad State"));
        }
        return raise_cipher(call, aead_badarg(249, 1, "non-binary iv"));
    };
    let has_state = args
        .get(0)
        .and_then(|t| t.with_resource::<CoreAeadRes, _>(|_| true))
        .unwrap_or(false);
    if !has_state {
        return raise_cipher(call, aead_badarg(244, 0, "Bad State"));
    }
    let Some(data) = args.get(2).and_then(flatten_iodata_ref) else {
        return raise_cipher(call, aead_badarg(251, 2, "non-binary text"));
    };
    if data.len() > i32::MAX as usize {
        return raise_cipher(call, aead_badarg(251, 2, "non-binary text"));
    }
    let Some(aad) = args.get(3).and_then(flatten_iodata_ref) else {
        return raise_cipher(call, aead_badarg(256, 3, "non-binary AAD"));
    };
    let Some(outcome) = args.get(0).and_then(|t| {
        t.with_resource::<CoreAeadRes, _>(|res| {
            let state = &res.state;
            let split = if state.encrypt {
                None
            } else {
                let Some(s) = data.len().checked_sub(state.tag_len) else {
                    return Err(aead_error(270, "Bad in data"));
                };
                Some(s)
            };
            state.run_appended(&iv, &data, &aad, split)
        })
    }) else {
        return raise_cipher(call, aead_badarg(244, 0, "Bad State"));
    };
    match outcome {
        Ok(AeadAppendedOutput::Bytes(bytes)) => call.return_bytes(&bytes),
        Ok(AeadAppendedOutput::AuthenticationFailed) => call.return_atom_str("error"),
        Err(f) => raise_cipher(call, f),
    }
}

// ============================================================================
// 3. Binary Utilities, FIPS, Info, Supports, Random, ModExp, MAC, PBKDF2
// ============================================================================

fn impl_hash_equals_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (Some(a), Some(b)) = (
        args.get(0).and_then(|t| t.as_aligned_bytes()),
        args.get(1).and_then(|t| t.as_aligned_bytes()),
    ) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if a.len() != b.len() {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let eq = crate::hash_equals::constant_time_eq(&a, &b);
    call.return_atom_str(if eq { "true" } else { "false" })
}

fn impl_do_exor<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (Some(a), Some(b)) = (
        args.get(0).and_then(|t| t.as_aligned_bytes()),
        args.get(1).and_then(|t| t.as_aligned_bytes()),
    ) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if a.len() != b.len() {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let out: Vec<u8> = a.iter().zip(b.iter()).map(|(x, y)| x ^ y).collect();
    call.return_bytes(&out)
}

fn impl_info_fips<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_atom_str("not_supported")
}

fn impl_enable_fips_mode_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    match args.get(0).and_then(|t| t.as_atom_str()).as_deref() {
        Some("true") => call.return_atom_str("false"),
        Some("false") => call.return_atom_str("true"),
        _ => call.raise(CompatExceptionSpec::Badarg),
    }
}

fn impl_cipher_info_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(info) = args
        .get(0)
        .and_then(|t| t.as_atom_str())
        .and_then(|s| crate::info::lookup_cipher_info(&s))
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_built(|b| {
        let kb = b.atom_str("block_size")?;
        let vb = b.i64(i64::from(info.block_size))?;
        let ki = b.atom_str("iv_length")?;
        let vi = b.i64(i64::from(info.iv_length))?;
        let kk = b.atom_str("key_length")?;
        let vk = b.i64(i64::from(info.key_length))?;
        let km = b.atom_str("mode")?;
        let vm = b.atom_str(info.mode)?;
        let kp = b.atom_str("prop_aead")?;
        let vp = b.atom_str(if info.prop_aead { "true" } else { "false" })?;
        let kt = b.atom_str("type")?;
        let vt = match info.nid {
            Some(n) => b.i64(n)?,
            None => b.atom_str("undefined")?,
        };
        b.map_from_pairs(&[(kb, vb), (ki, vi), (kk, vk), (km, vm), (kp, vp), (kt, vt)])
    })
}

fn impl_hash_info<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(info) = args
        .get(0)
        .and_then(|t| t.as_atom_str())
        .and_then(|s| crate::info::lookup_hash_info(&s))
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    call.return_built(|b| {
        let kb = b.atom_str("block_size")?;
        let vb = b.i64(i64::from(info.block_size))?;
        let ks = b.atom_str("size")?;
        let vs = b.i64(i64::from(info.size))?;
        let kt = b.atom_str("type")?;
        let vt = match info.nid {
            Some(n) => b.i64(n)?,
            None => b.atom_str("undefined")?,
        };
        b.map_from_pairs(&[(kb, vb), (ks, vs), (kt, vt)])
    })
}

fn return_erly_atoms<'call>(
    call: &mut CompatNativeCall<'call>,
    atoms: Vec<Atom>,
) -> CompatOutcome<'call> {
    call.return_built(|b| {
        let mut elems = Vec::with_capacity(atoms.len());
        for a in &atoms {
            elems.push(b.atom_str(a.as_str())?);
        }
        b.proper_list(&elems)
    })
}

fn impl_hash_algorithms<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    return_erly_atoms(call, crate::supports::hash_atoms())
}

fn impl_pubkey_algorithms<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    return_erly_atoms(call, crate::supports::public_key_atoms())
}

fn impl_cipher_algorithms<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    return_erly_atoms(call, crate::supports::cipher_atoms())
}

fn impl_kem_algorithms_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    return_erly_atoms(call, crate::supports::kem_atoms())
}

fn impl_mac_algorithms<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    return_erly_atoms(call, crate::supports::mac_atoms())
}

fn impl_curve_algorithms<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    return_erly_atoms(call, crate::supports::curve_atoms())
}

fn impl_rsa_opts_algorithms<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    return_erly_atoms(call, crate::supports::rsa_opt_atoms())
}

fn impl_strong_rand_bytes_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(count) = args.get(0).and_then(|t| t.as_i64()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if !(0..=i64::from(i32::MAX)).contains(&count) {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let count = count as usize;
    if count > dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT
        && dreamvm_core_heap::binary::check_offheap_binary_quota(count).is_err()
    {
        return call.raise(CompatExceptionSpec::SystemLimit);
    }
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(count).is_err() {
        return call.return_atom_str("false");
    }
    bytes.resize(count, 0);
    if crate::rand_selected::fill_random_bytes(&mut bytes).is_err() {
        return call.return_atom_str("false");
    }
    call.return_bytes(&bytes)
}

fn impl_strong_rand_range_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(range) = args.get(0).and_then(|t| t.as_aligned_bytes()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if range.len() > i32::MAX as usize {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let bound = BigUint::from_bytes_be(&range);
    let Some(result) = rand_below(&bound) else {
        return call.return_atom_str("false");
    };
    call.return_bytes(&bn_bytes(&result))
}

fn impl_rand_uniform_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (Some(from_b), Some(to_b)) = (
        args.get(0).and_then(|t| t.as_aligned_bytes()),
        args.get(1).and_then(|t| t.as_aligned_bytes()),
    ) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let (Some(from), Some(to)) = (unsigned_mpint(&from_b), unsigned_mpint(&to_b)) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if from >= to {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let Some(offset) = rand_below(&(&to - &from)) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let result = bn_bytes(&(from + offset));
    let Ok(length) = u32::try_from(result.len()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let mut mpint = Vec::with_capacity(4 + result.len());
    mpint.extend_from_slice(&length.to_be_bytes());
    mpint.extend_from_slice(&result);
    call.return_bytes(&mpint)
}

fn impl_mod_exp_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(base) = args.get(0).and_then(|t| t.as_aligned_bytes()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(exp) = args.get(1).and_then(|t| t.as_aligned_bytes()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(mod_b) = args.get(2).and_then(|t| t.as_aligned_bytes()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if base.len() > i32::MAX as usize
        || exp.len() > i32::MAX as usize
        || mod_b.len() > i32::MAX as usize
    {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let Some(format @ (0 | 4)) = args.get(3).and_then(|t| t.as_i64()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let modulus = BigUint::from_bytes_be(&mod_b);
    if modulus.is_zero() {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let result = BigUint::from_bytes_be(&base).modpow(&BigUint::from_bytes_be(&exp), &modulus);
    let digits = if result.is_zero() {
        Vec::new()
    } else {
        result.to_bytes_be()
    };
    if digits.len() > (i32::MAX as usize / 8) {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    if format == 0 {
        return call.return_bytes(&digits);
    }
    let extra_zero = digits.first().is_some_and(|b| b & 0x80 != 0);
    let encoded_len = digits.len() + usize::from(extra_zero);
    let Ok(encoded_len_u32) = u32::try_from(encoded_len) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let mut encoded = Vec::with_capacity(4 + encoded_len);
    encoded.extend_from_slice(&encoded_len_u32.to_be_bytes());
    if extra_zero {
        encoded.push(0);
    }
    encoded.extend_from_slice(&digits);
    call.return_bytes(&encoded)
}

fn impl_mac_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(data) = args.get(3).and_then(flatten_iodata_ref) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if data.len() > i32::MAX as usize {
        return call.raise(CompatExceptionSpec::Badarg);
    }
    let Some(key) = args.get(2).and_then(flatten_iodata_ref) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let Some(mac_type) = args.get(0).and_then(|t| t.as_atom_str()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let subtype = match mac_type.as_str() {
        "hmac" | "cmac" => match args.get(1).and_then(|t| t.as_atom_str()) {
            Some(s) => s,
            None => return call.raise(CompatExceptionSpec::Badarg),
        },
        _ => String::new(),
    };
    match compute_mac(&mac_type, &subtype, &key, &data, &CancelToken::never()) {
        Ok(bytes) => call.return_bytes(&bytes),
        Err(MacFailure::Badarg) => call.raise(CompatExceptionSpec::Badarg),
        Err(MacFailure::Error) => call.raise(CompatExceptionSpec::ErrorName("error")),
        Err(MacFailure::Cancelled) => call.raise(CompatExceptionSpec::RustPanic),
    }
}

fn impl_pbkdf2_hmac_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let pbkdf2_badarg =
        |line: i64, arg: i64, message: &'static str| CompatExceptionSpec::CryptoNifError {
            file: "pbkdf2_hmac.c",
            kind: "badarg",
            line,
            argument: arg,
            message,
        };
    let iter_count = match args.get(3).map(read_u64_positive) {
        Some(Ok(v)) => v,
        Some(Err(true)) => return call.raise(pbkdf2_badarg(79, 3, "Must be > 0")),
        _ => return call.raise(pbkdf2_badarg(77, 3, "Not integer")),
    };
    let out_len = match args.get(4).map(read_u64_positive) {
        Some(Ok(v)) => v,
        Some(Err(true)) => return call.raise(pbkdf2_badarg(84, 4, "Must be > 0")),
        _ => return call.raise(pbkdf2_badarg(82, 4, "Not integer")),
    };
    let digest = match args.get(0).and_then(|t| t.as_atom_str()) {
        Some(name) => match Pbkdf2Digest::public(&name) {
            Some(d) => d,
            None if Pbkdf2Digest::registered_but_ineligible(&name) => {
                return call.raise(pbkdf2_badarg(40, 0, "Not eligible digest type"));
            }
            None => return call.raise(pbkdf2_badarg(36, 0, "Bad digest type")),
        },
        None => return call.raise(pbkdf2_badarg(36, 0, "Bad digest type")),
    };
    let Some(pw) = args.get(1).and_then(|t| t.as_aligned_bytes()) else {
        return call.raise(pbkdf2_badarg(43, 1, "Not binary"));
    };
    let Some(salt) = args.get(2).and_then(|t| t.as_aligned_bytes()) else {
        return call.raise(pbkdf2_badarg(46, 2, "Not binary"));
    };
    match derive_key(
        digest,
        &pw,
        &salt,
        iter_count,
        out_len,
        &CancelToken::never(),
    ) {
        Ok(bytes) => call.return_bytes(&bytes),
        Err(Pbkdf2WorkError::LowLevel) => call.raise(CompatExceptionSpec::CryptoNifError {
            file: "pbkdf2_hmac.c",
            kind: "error",
            line: 63,
            argument: -1,
            message: "Low-level call failed",
        }),
        Err(Pbkdf2WorkError::Allocation) => call.raise(CompatExceptionSpec::CryptoNifError {
            file: "pbkdf2_hmac.c",
            kind: "error",
            line: 56,
            argument: -1,
            message: "Can't allocate binary",
        }),
        Err(Pbkdf2WorkError::Cancelled) => call.raise(CompatExceptionSpec::RustPanic),
    }
}

// ============================================================================
// 4. Key Generation, Key Agreement, ML-KEM, PKEY Sign/Verify, & RSA Crypt
// ============================================================================

fn raise_key_failure<'call>(
    call: &mut CompatNativeCall<'call>,
    failure: KeyFailure,
) -> CompatOutcome<'call> {
    let spec = match failure {
        KeyFailure::Badarg => CompatExceptionSpec::Badarg,
        KeyFailure::Notsup => CompatExceptionSpec::ErrorName("notsup"),
        KeyFailure::Error => CompatExceptionSpec::ErrorName("error"),
        KeyFailure::UnknownKeyType => CompatExceptionSpec::CryptoNifError {
            file: "evp.c",
            kind: "badarg",
            line: 259,
            argument: 0,
            message: "Bad key type",
        },
        KeyFailure::GenerateCurveDefinition => CompatExceptionSpec::CryptoNifError {
            file: "ec.c",
            kind: "badarg",
            line: 391,
            argument: 0,
            message: "Couldn't get Curve definition",
        },
        KeyFailure::ComputeCurveDefinition => CompatExceptionSpec::CryptoNifError {
            file: "ec.c",
            kind: "error",
            line: 84,
            argument: 1,
            message: "Bad curve def. Expect 5-tuple.",
        },
    };
    call.raise(spec)
}

fn read_opt_bin_key(term: CompatTermRef<'_>) -> Result<Option<Vec<u8>>, KeyFailure> {
    if let Some(b) = term.as_aligned_bytes() {
        return Ok(Some(b.into_owned()));
    }
    if term.is_atom_str("undefined") {
        Ok(None)
    } else {
        Err(KeyFailure::Badarg)
    }
}

fn read_dh_params_ref(term: CompatTermRef<'_>) -> Result<(BigUint, BigUint), KeyFailure> {
    let Some(elems) = term.try_fold_list(Vec::new(), |mut acc, item| {
        let b = item.as_aligned_bytes().ok_or(KeyFailure::Badarg)?;
        acc.push(BigUint::from_bytes_be(&b));
        Ok::<_, KeyFailure>(acc)
    })?
    else {
        return Err(KeyFailure::Badarg);
    };
    let [p, g] = <[BigUint; 2]>::try_from(elems).map_err(|_| KeyFailure::Badarg)?;
    Ok((p, g))
}

fn return_bin_pair<'call>(
    call: &mut CompatNativeCall<'call>,
    public: &[u8],
    private: &[u8],
) -> CompatOutcome<'call> {
    call.return_built(|b| {
        let pub_b = b.bytes(public)?;
        let priv_b = b.bytes(private)?;
        b.tuple(&[pub_b, priv_b])
    })
}

fn impl_rsa_generate_key_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(bits @ 256..) = args.get(0).and_then(read_u32_ref) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    let Some(exp_b) = args.get(1).and_then(|t| t.as_aligned_bytes()) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    let req = RsaRequest {
        modulus_bits: bits as usize,
        exponent: rsa::BigUint::from_bytes_be(&exp_b),
    };
    match rsa_generate_work(req, CancelToken::never()) {
        Ok(key) => call.return_built(|b| {
            let mut vals = Vec::with_capacity(key.components.len());
            for comp in &key.components {
                vals.push(b.bytes(comp)?);
            }
            b.proper_list(&vals)
        }),
        Err(RsaWorkError::LowLevel) => call.raise(CompatExceptionSpec::ErrorName("error")),
        Err(RsaWorkError::Cancelled) => call.raise(CompatExceptionSpec::RustPanic),
    }
}

fn impl_dh_generate_key_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let _priv = match args
        .get(0)
        .ok_or(KeyFailure::Badarg)
        .and_then(read_opt_bin_key)
    {
        Ok(v) => v,
        Err(f) => return raise_key_failure(call, f),
    };
    let (prime, generator) = match args
        .get(1)
        .ok_or(KeyFailure::Badarg)
        .and_then(read_dh_params_ref)
    {
        Ok(v) => v,
        Err(f) => return raise_key_failure(call, f),
    };
    let Some(mpint) = args.get(2).and_then(read_u32_ref) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    let Some(length) = args.get(3).and_then(read_u32_ref) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    if mpint != 0 || prime < BigUint::from(5_u8) {
        return raise_key_failure(call, KeyFailure::Badarg);
    }
    let private = {
        use rand::RngCore as _;
        let width = if length == 0 {
            prime.to_bytes_be().len()
        } else {
            (length as usize).div_ceil(8)
        };
        let mut bytes = vec![0; width];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        let range = &prime - BigUint::from(3_u8);
        BigUint::from_bytes_be(&bytes) % range + BigUint::from(2_u8)
    };
    let public = generator.modpow(&private, &prime);
    return_bin_pair(call, &public.to_bytes_be(), &private.to_bytes_be())
}

fn impl_dh_compute_key_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(other_b) = args.get(0).and_then(|t| t.as_aligned_bytes()) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    let Some(priv_b) = args.get(1).and_then(|t| t.as_aligned_bytes()) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    let (prime, _) = match args
        .get(2)
        .ok_or(KeyFailure::Badarg)
        .and_then(read_dh_params_ref)
    {
        Ok(v) => v,
        Err(f) => return raise_key_failure(call, f),
    };
    if prime < BigUint::from(2_u8) {
        return raise_key_failure(call, KeyFailure::Badarg);
    }
    let shared = BigUint::from_bytes_be(&other_b)
        .modpow(&BigUint::from_bytes_be(&priv_b), &prime)
        .to_bytes_be();
    call.return_bytes(&shared)
}

fn impl_ec_generate_key_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(curve_t) = args.get(0) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    let Some(curve) = curve_t.tuple_element(1).and_then(|t| t.as_atom_str()) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    let private = match args
        .get(1)
        .ok_or(KeyFailure::Badarg)
        .and_then(read_opt_bin_key)
    {
        Ok(v) => v,
        Err(f) => return raise_key_failure(call, f),
    };
    if private.is_none() {
        let Some(def) = curve_t.tuple_element(0) else {
            return raise_key_failure(call, KeyFailure::Badarg);
        };
        if def.tuple_len() != Some(5) {
            return raise_key_failure(call, KeyFailure::GenerateCurveDefinition);
        }
    }
    match generate_ec_named(&curve, private.as_deref()) {
        Ok((pub_b, priv_b)) => return_bin_pair(call, &pub_b, &priv_b),
        Err(f) => raise_key_failure(call, f),
    }
}

fn impl_ecdh_compute_key_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(other) = args.get(0).and_then(|t| t.as_aligned_bytes()) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    let Some(curve_t) = args.get(1) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    let Some(def) = curve_t.tuple_element(0) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    if def.tuple_len() != Some(5) {
        return raise_key_failure(call, KeyFailure::ComputeCurveDefinition);
    }
    let Some(curve) = curve_t.tuple_element(1).and_then(|t| t.as_atom_str()) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    let Some(private) = args.get(2).and_then(|t| t.as_aligned_bytes()) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    match compute_ec_named(&curve, &other, &private) {
        Ok(secret) => call.return_bytes(&secret),
        Err(f) => raise_key_failure(call, f),
    }
}

fn impl_evp_generate_key_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(curve) = args.get(0).and_then(|t| t.as_atom_str()) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    if !matches!(
        curve.as_str(),
        "x25519"
            | "x448"
            | "ed25519"
            | "ed448"
            | "mlkem512"
            | "mlkem768"
            | "mlkem1024"
            | "mldsa44"
            | "mldsa65"
            | "mldsa87"
            | "slh_dsa_shake_128s"
            | "slh_dsa_shake_128f"
            | "slh_dsa_sha2_128s"
            | "slh_dsa_sha2_128f"
            | "slh_dsa_shake_192s"
            | "slh_dsa_shake_192f"
            | "slh_dsa_sha2_192s"
            | "slh_dsa_sha2_192f"
            | "slh_dsa_shake_256s"
            | "slh_dsa_shake_256f"
            | "slh_dsa_sha2_256s"
            | "slh_dsa_sha2_256f"
    ) {
        return raise_key_failure(call, KeyFailure::UnknownKeyType);
    }
    let private = match args
        .get(1)
        .ok_or(KeyFailure::Badarg)
        .and_then(read_opt_bin_key)
    {
        Ok(v) => v,
        Err(f) => return raise_key_failure(call, f),
    };
    match generate_evp_key(&curve, private.as_deref()) {
        Ok((pub_b, priv_b)) => return_bin_pair(call, &pub_b, &priv_b),
        Err(f) => raise_key_failure(call, f),
    }
}

fn impl_evp_compute_key_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(curve) = args.get(0).and_then(|t| t.as_atom_str()) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    let Some(other) = args.get(1).and_then(|t| t.as_aligned_bytes()) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    let Some(private) = args.get(2).and_then(|t| t.as_aligned_bytes()) else {
        return raise_key_failure(call, KeyFailure::Badarg);
    };
    match compute_evp_key(&curve, &other, &private) {
        Ok(shared) => call.return_bytes(&shared),
        Err(f) => raise_key_failure(call, f),
    }
}

fn impl_encapsulate_key_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(variant) = args
        .get(0)
        .and_then(|t| t.as_atom_str())
        .and_then(|s| MlKemVariant::from_atom(&s))
    else {
        return call.raise(CompatExceptionSpec::ErrorName("error"));
    };
    let Some(public) = args.get(1).and_then(|t| t.as_aligned_bytes()) else {
        return call.raise(CompatExceptionSpec::ErrorName("error"));
    };
    match encapsulate(variant, &public) {
        Ok((secret, ciphertext)) => call.return_built(|b| {
            let s = b.bytes(&secret)?;
            let c = b.bytes(&ciphertext)?;
            b.tuple(&[s, c])
        }),
        Err(KemFailure::Provider) => call.raise(CompatExceptionSpec::ErrorName("error")),
    }
}

fn impl_decapsulate_key_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(variant) = args
        .get(0)
        .and_then(|t| t.as_atom_str())
        .and_then(|s| MlKemVariant::from_atom(&s))
    else {
        return call.raise(CompatExceptionSpec::ErrorName("error"));
    };
    let Some(private) = args.get(1).and_then(|t| t.as_aligned_bytes()) else {
        return call.raise(CompatExceptionSpec::ErrorName("error"));
    };
    let Some(ciphertext) = args.get(2).and_then(|t| t.as_aligned_bytes()) else {
        return call.raise(CompatExceptionSpec::ErrorName("error"));
    };
    match decapsulate(variant, &private, &ciphertext) {
        Ok(secret) => call.return_bytes(&secret),
        Err(KemFailure::Provider) => call.raise(CompatExceptionSpec::ErrorName("error")),
    }
}

fn raise_pkey<'call>(
    call: &mut CompatNativeCall<'call>,
    failure: PkeyFailure,
) -> CompatOutcome<'call> {
    let spec = match failure {
        PkeyFailure::Badarg => CompatExceptionSpec::Badarg,
        PkeyFailure::BadDigestType(argument) => CompatExceptionSpec::CryptoNifError {
            file: "pkey.c",
            kind: "badarg",
            line: 278,
            argument,
            message: "Bad digest type",
        },
        PkeyFailure::BadDigestList => CompatExceptionSpec::CryptoNifError {
            file: "pkey.c",
            kind: "badarg",
            line: 329,
            argument: 2,
            message: "Bad list",
        },
        PkeyFailure::ExpectedDigestHead => CompatExceptionSpec::CryptoNifError {
            file: "pkey.c",
            kind: "badarg",
            line: 331,
            argument: 2,
            message: "Expected 'digest' as head",
        },
        PkeyFailure::BadDigestElement => CompatExceptionSpec::CryptoNifError {
            file: "pkey.c",
            kind: "badarg",
            line: 333,
            argument: 2,
            message: "Bad 2nd element in list",
        },
        PkeyFailure::BadDigestSize => CompatExceptionSpec::CryptoNifError {
            file: "pkey.c",
            kind: "badarg",
            line: 338,
            argument: 2,
            message: "Bad binary size for the algorithm",
        },
        PkeyFailure::UnknownAlgorithm => CompatExceptionSpec::CryptoNifError {
            file: "pkey.c",
            kind: "error",
            line: 616,
            argument: -1,
            message: "Can't create PKEY_CTX from name",
        },
        PkeyFailure::Notsup => CompatExceptionSpec::ErrorName("notsup"),
        PkeyFailure::Provider => CompatExceptionSpec::ErrorName("error"),
        PkeyFailure::Allocation => CompatExceptionSpec::SystemLimit,
    };
    call.raise(spec)
}

fn read_pkey_input(root: CompatTermRef<'_>) -> Result<SignInput, PkeyFailure> {
    if let Some(arity) = root.tuple_len() {
        if arity != 2 {
            return Err(PkeyFailure::BadDigestList);
        }
        let tag = root
            .tuple_element(0)
            .and_then(|t| t.as_atom_str())
            .ok_or(PkeyFailure::ExpectedDigestHead)?;
        if tag != "digest" {
            return Err(PkeyFailure::ExpectedDigestHead);
        }
        let bytes = root
            .tuple_element(1)
            .and_then(flatten_iodata_ref)
            .ok_or(PkeyFailure::BadDigestElement)?;
        Ok(SignInput {
            bytes,
            prehashed: true,
        })
    } else {
        let bytes = flatten_iodata_ref(root).ok_or(PkeyFailure::Badarg)?;
        Ok(SignInput {
            bytes,
            prehashed: false,
        })
    }
}

fn read_bin_list(root: CompatTermRef<'_>, max: usize) -> Result<Vec<Vec<u8>>, PkeyFailure> {
    let Some(parts) = root.try_fold_list(Vec::new(), |mut acc, elem| {
        if acc.len() >= max {
            return Err(PkeyFailure::Badarg);
        }
        let b = elem.as_aligned_bytes().ok_or(PkeyFailure::Badarg)?;
        acc.push(b.into_owned());
        Ok(acc)
    })?
    else {
        return Err(PkeyFailure::Badarg);
    };
    Ok(parts)
}

fn read_pkey_options(
    root: CompatTermRef<'_>,
    index: usize,
    algorithm: &str,
    digest: &str,
    for_verify: bool,
) -> Result<RsaOptions, PkeyFailure> {
    let Some(elems) = root.try_fold_list(Vec::new(), |mut acc, elem| {
        acc.push(elem);
        Ok::<_, PkeyFailure>(acc)
    })?
    else {
        return Err(PkeyFailure::Badarg);
    };
    if !elems.is_empty() && algorithm != "rsa" {
        return Err(PkeyFailure::Badarg);
    }
    let mut padding = String::from("rsa_pkcs1_padding");
    let mut salt = None;
    let mut mgf1_digest = None;
    for elem in elems {
        if elem.tuple_len() != Some(2) {
            return Err(PkeyFailure::Badarg);
        }
        let name = elem
            .tuple_element(0)
            .and_then(|t| t.as_atom_str())
            .ok_or(PkeyFailure::Badarg)?;
        let val = elem.tuple_element(1).ok_or(PkeyFailure::Badarg)?;
        match name.as_str() {
            "rsa_padding" => {
                padding = val.as_atom_str().ok_or(PkeyFailure::Badarg)?;
            }
            "rsa_mgf1_md" => {
                let md = val.as_atom_str().ok_or(PkeyFailure::Badarg)?;
                if digest_len(&md).is_none() {
                    return Err(PkeyFailure::BadDigestType(index as i64));
                }
                mgf1_digest = Some(md);
            }
            "rsa_pss_saltlen" => {
                let v = read_i32_ref(val).ok_or(PkeyFailure::Badarg)?;
                if v < -2 {
                    return Err(PkeyFailure::Badarg);
                }
                salt = Some(v);
            }
            _ => return Err(PkeyFailure::Badarg),
        }
    }
    if algorithm != "rsa" {
        return Ok(RsaOptions {
            padding: RsaPadding::Pkcs1,
        });
    }
    let padding = match padding.as_str() {
        "rsa_pkcs1_padding" => RsaPadding::Pkcs1,
        "rsa_x931_padding" => RsaPadding::X931,
        "rsa_pkcs1_pss_padding" => {
            let size = digest_len(digest).ok_or(PkeyFailure::Badarg)?;
            let salt_len = match salt {
                None | Some(-1) => Some(size),
                Some(-2) if !for_verify => Some(size),
                Some(-2) => None,
                Some(v) => Some(v as usize),
            };
            RsaPadding::Pss {
                salt_len,
                mgf1_digest,
            }
        }
        _ => return Err(PkeyFailure::Badarg),
    };
    Ok(RsaOptions { padding })
}

fn read_ec_key_ref(root: CompatTermRef<'_>) -> Result<(String, Vec<u8>), PkeyFailure> {
    if root.tuple_len() != Some(2) {
        return Err(PkeyFailure::Badarg);
    }
    let curve = root
        .tuple_element(0)
        .and_then(|p| p.tuple_element(1))
        .and_then(|n| n.as_atom_str())
        .ok_or(PkeyFailure::Badarg)?;
    let key = root
        .tuple_element(1)
        .and_then(|k| k.as_aligned_bytes())
        .ok_or(PkeyFailure::Badarg)?;
    Ok((curve, key.into_owned()))
}

fn read_eddsa_key_ref(root: CompatTermRef<'_>) -> Result<(String, Vec<u8>), PkeyFailure> {
    let Some(elems) = root.try_fold_list(Vec::new(), |mut acc, elem| {
        acc.push(elem);
        Ok::<_, PkeyFailure>(acc)
    })?
    else {
        return Err(PkeyFailure::Badarg);
    };
    if elems.len() != 2 {
        return Err(PkeyFailure::Badarg);
    }
    let key = elems[0].as_aligned_bytes().ok_or(PkeyFailure::Badarg)?;
    let curve = elems[1].as_atom_str().ok_or(PkeyFailure::Badarg)?;
    Ok((curve, key.into_owned()))
}

fn read_mldsa_priv_ref(
    root: CompatTermRef<'_>,
) -> Result<(crate::mldsa::PrivateEncoding, Vec<u8>), PkeyFailure> {
    if let Some(b) = root.as_aligned_bytes() {
        return Ok((crate::mldsa::PrivateEncoding::Expanded, b.into_owned()));
    }
    if root.tuple_len() != Some(2) {
        return Err(PkeyFailure::Badarg);
    }
    let kind = match root
        .tuple_element(0)
        .and_then(|t| t.as_atom_str())
        .as_deref()
    {
        Some("seed") => crate::mldsa::PrivateEncoding::Seed,
        Some("expandedkey") => crate::mldsa::PrivateEncoding::Expanded,
        _ => return Err(PkeyFailure::Badarg),
    };
    let bytes = root
        .tuple_element(1)
        .and_then(|t| t.as_aligned_bytes())
        .ok_or(PkeyFailure::Badarg)?;
    Ok((kind, bytes.into_owned()))
}

fn run_pkey_sign(args: CompatBifArgs<'_>) -> Result<Vec<u8>, PkeyFailure> {
    let algorithm = args
        .get(0)
        .and_then(|t| t.as_atom_str())
        .ok_or(PkeyFailure::Badarg)?;
    let digest = args
        .get(1)
        .and_then(|t| t.as_atom_str())
        .ok_or(PkeyFailure::Badarg)?;
    check_digest(&algorithm, &digest)?;
    let source = read_pkey_input(args.get(2).ok_or(PkeyFailure::Badarg)?)?;
    let prehashed = source.prehashed;
    let input = if algorithm == "dss" {
        check_prehashed_size(&digest, &source)?;
        source.bytes
    } else {
        resolve_input(&algorithm, &digest, source)?
    };
    let options = read_pkey_options(
        args.get(4).ok_or(PkeyFailure::Badarg)?,
        4,
        &algorithm,
        &digest,
        false,
    )?;
    check_algorithm(&algorithm)?;
    let key_ref = args.get(3).ok_or(PkeyFailure::Badarg)?;
    match algorithm.as_str() {
        "rsa" => {
            let key = rsa_private_from_parts(&read_bin_list(key_ref, 16)?)?;
            match options.padding {
                RsaPadding::Pkcs1 => rsa_sign_pkcs1(&digest, &input, key),
                RsaPadding::Pss {
                    salt_len: Some(salt_len),
                    mgf1_digest,
                } => match mgf1_digest {
                    None => rsa_sign_pss(&digest, &input, key, salt_len),
                    Some(mgf) if mgf == digest => rsa_sign_pss(&digest, &input, key, salt_len),
                    Some(mgf) => rsa_sign_pss_custom(&digest, &mgf, &input, &key, salt_len),
                },
                RsaPadding::Pss { salt_len: None, .. } => Err(PkeyFailure::Notsup),
                RsaPadding::X931 => {
                    use rsa::pkcs1::EncodeRsaPrivateKey as _;
                    let der = key.to_pkcs1_der().map_err(|_| PkeyFailure::Badarg)?;
                    crate::backend::rsa_x931_sign(&digest, &input, der.as_bytes())
                        .map_err(backend_failure)
                }
            }
        }
        "ecdsa" => {
            let (curve, private) = read_ec_key_ref(key_ref)?;
            ecdsa_sign(&curve, &input, &private)
        }
        "eddsa" => {
            let (curve, private) = read_eddsa_key_ref(key_ref)?;
            eddsa_sign(&input, &curve, &private)
        }
        "dss" => {
            let components = read_bin_list(key_ref, 4)?;
            if components.len() != 4 {
                return Err(PkeyFailure::Badarg);
            }
            crate::backend::dss_sign(
                &digest,
                &input,
                prehashed,
                &components[0],
                &components[1],
                &components[2],
                &components[3],
            )
            .map_err(backend_failure)
        }
        _ => {
            let variant =
                crate::mldsa::Variant::from_atom(&algorithm).ok_or(PkeyFailure::Badarg)?;
            let (encoding, private) = read_mldsa_priv_ref(key_ref)?;
            crate::mldsa::sign(variant, &input, &private, encoding).map_err(mldsa_failure)
        }
    }
}

fn run_pkey_verify(args: CompatBifArgs<'_>) -> Result<bool, PkeyFailure> {
    let algorithm = args
        .get(0)
        .and_then(|t| t.as_atom_str())
        .ok_or(PkeyFailure::Badarg)?;
    let digest = args
        .get(1)
        .and_then(|t| t.as_atom_str())
        .ok_or(PkeyFailure::Badarg)?;
    check_digest(&algorithm, &digest)?;
    let source = read_pkey_input(args.get(2).ok_or(PkeyFailure::Badarg)?)?;
    let prehashed = source.prehashed;
    let input = if algorithm == "dss" {
        check_prehashed_size(&digest, &source)?;
        source.bytes
    } else {
        resolve_input(&algorithm, &digest, source)?
    };
    let options = read_pkey_options(
        args.get(5).ok_or(PkeyFailure::Badarg)?,
        5,
        &algorithm,
        &digest,
        true,
    )?;
    let signature = args
        .get(3)
        .and_then(|t| t.as_aligned_bytes())
        .ok_or(PkeyFailure::Badarg)?;
    check_algorithm(&algorithm)?;
    let key_ref = args.get(4).ok_or(PkeyFailure::Badarg)?;
    match algorithm.as_str() {
        "rsa" => {
            let parts = read_bin_list(key_ref, 2)?;
            if parts.len() != 2 {
                return Err(PkeyFailure::Badarg);
            }
            let e = rsa::BigUint::from_bytes_be(&parts[0]);
            let n = rsa::BigUint::from_bytes_be(&parts[1]);
            let key = rsa::RsaPublicKey::new(n, e).map_err(|_| PkeyFailure::Badarg)?;
            match options.padding {
                RsaPadding::Pkcs1 => rsa_verify_pkcs1(&digest, &input, &signature, key),
                RsaPadding::Pss {
                    salt_len: Some(salt_len),
                    mgf1_digest,
                } => match mgf1_digest {
                    None => rsa_verify_pss(&digest, &input, &signature, key, salt_len),
                    Some(mgf) if mgf == digest => {
                        rsa_verify_pss(&digest, &input, &signature, key, salt_len)
                    }
                    Some(mgf) => rsa_verify_pss_custom(
                        &digest,
                        &mgf,
                        &input,
                        &signature,
                        &key,
                        Some(salt_len),
                    ),
                },
                RsaPadding::Pss {
                    salt_len: None,
                    mgf1_digest,
                } => rsa_verify_pss_custom(
                    &digest,
                    mgf1_digest.as_deref().unwrap_or(&digest),
                    &input,
                    &signature,
                    &key,
                    None,
                ),
                RsaPadding::X931 => {
                    use rsa::pkcs1::EncodeRsaPublicKey as _;
                    let der = key.to_pkcs1_der().map_err(|_| PkeyFailure::Badarg)?;
                    crate::backend::rsa_x931_verify(&digest, &input, &signature, der.as_bytes())
                        .map_err(backend_failure)
                }
            }
        }
        "ecdsa" => {
            let (curve, public) = read_ec_key_ref(key_ref)?;
            ecdsa_verify(&curve, &input, &signature, &public)
        }
        "eddsa" => {
            let (curve, public) = read_eddsa_key_ref(key_ref)?;
            eddsa_verify(&input, &signature, &curve, &public)
        }
        "dss" => {
            let components = read_bin_list(key_ref, 4)?;
            if components.len() != 4 {
                return Err(PkeyFailure::Badarg);
            }
            crate::backend::dss_verify(
                &digest,
                &input,
                prehashed,
                &signature,
                &components[0],
                &components[1],
                &components[2],
                &components[3],
            )
            .map_err(backend_failure)
        }
        _ => {
            let variant =
                crate::mldsa::Variant::from_atom(&algorithm).ok_or(PkeyFailure::Badarg)?;
            let public = key_ref.as_aligned_bytes().ok_or(PkeyFailure::Badarg)?;
            crate::mldsa::verify(variant, &input, &signature, &public).map_err(mldsa_failure)
        }
    }
}

fn impl_pkey_sign_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    match run_pkey_sign(args) {
        Ok(sig) => call.return_bytes(&sig),
        Err(f) => raise_pkey(call, f),
    }
}

fn impl_pkey_verify_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    match run_pkey_verify(args) {
        Ok(ok) => call.return_atom_str(if ok { "true" } else { "false" }),
        Err(f) => raise_pkey(call, f),
    }
}

fn raise_crypt<'call>(
    call: &mut CompatNativeCall<'call>,
    failure: CryptFailure,
) -> CompatOutcome<'call> {
    let spec = match failure {
        CryptFailure::Nif {
            kind,
            line,
            argument,
            message,
        } => CompatExceptionSpec::CryptoNifError {
            file: "pkey.c",
            kind,
            line,
            argument,
            message,
        },
        CryptFailure::Notsup => CompatExceptionSpec::ErrorName("notsup"),
    };
    call.raise(spec)
}

fn read_rsa_crypt_parts(
    root: CompatTermRef<'_>,
    private: bool,
) -> Result<Vec<Vec<u8>>, CryptFailure> {
    let min = if private { 3 } else { 2 };
    let max = if private { 8 } else { 2 };
    if !root.is_nil() && root.list_head_tail().is_none() {
        return Err(rsa_nif_badarg(1185, 2, "Expected a list of binaries"));
    }
    let Some(parts) = root.try_fold_list(Vec::new(), |mut acc, elem| {
        if acc.len() >= max {
            return Err(rsa_nif_badarg(1185, 2, "Expected a list of binaries"));
        }
        let b = elem
            .as_aligned_bytes()
            .ok_or_else(|| rsa_nif_badarg(1185, 2, "Expected a list of binaries"))?;
        acc.push(b.into_owned());
        Ok(acc)
    })?
    else {
        return Err(rsa_nif_badarg(1185, 2, "Expected a list of binaries"));
    };
    if parts.len() < min {
        return Err(rsa_nif_badarg(1185, 2, "Expected a list of binaries"));
    }
    Ok(parts)
}

fn read_rsa_crypt_options(root: CompatTermRef<'_>) -> Result<CryptOptions, CryptFailure> {
    if !root.is_nil() && root.list_head_tail().is_none() {
        return Err(rsa_nif_badarg(1185, 3, "Expected a list"));
    }
    let mut padding = String::from("rsa_pkcs1_padding");
    let mut digest = None;
    let mut mgf_digest = None;
    let mut label = Vec::new();
    let mut signature_md = None;
    let mut failure = None;
    root.visit_list(1024, |item| {
        let CompatListItem::Element(value) = item else {
            return true;
        };
        let res = (|| {
            if value.tuple_len() != Some(2) {
                return Err(rsa_nif_badarg(
                    1214,
                    3,
                    "Expect only two-tuples in the list",
                ));
            }
            let option_name = value
                .tuple_element(0)
                .and_then(|k| k.as_atom_str())
                .ok_or_else(|| rsa_nif_badarg(1287, 3, "Unknown option"))?;
            let opt_val = value
                .tuple_element(1)
                .ok_or_else(|| rsa_nif_badarg(1287, 3, "Unknown option"))?;
            match option_name.as_str() {
                "rsa_padding" | "rsa_pad" => {
                    padding = opt_val.as_atom_str().ok_or_else(|| {
                        rsa_nif_badarg(1239, 3, "Bad padding type in option rsa_padding")
                    })?;
                }
                "rsa_oaep_md" | "rsa_mgf1_md" | "signature_md" => {
                    let wrong_type = if option_name == "signature_md" {
                        "Atom expected as argument to option signature_md"
                    } else if option_name == "rsa_mgf1_md" {
                        "Atom expected as argument to option rsa_mgf1_md"
                    } else {
                        "Atom expected as argument to option rsa_oaep_md"
                    };
                    let md = opt_val
                        .as_atom_str()
                        .ok_or_else(|| rsa_nif_badarg(1276, 3, wrong_type))?;
                    if !supported_digest(&md) {
                        return Err(rsa_nif_badarg(278, 3, "Bad digest type"));
                    }
                    match option_name.as_str() {
                        "rsa_oaep_md" => digest = Some(md),
                        "rsa_mgf1_md" => mgf_digest = Some(md),
                        _ => signature_md = Some(md),
                    }
                }
                "rsa_oaep_label" => {
                    label = opt_val
                        .as_aligned_bytes()
                        .ok_or_else(|| {
                            rsa_nif_badarg(1268, 3, "Binary expected for option rsa_oaep_label")
                        })?
                        .into_owned();
                }
                _ => return Err(rsa_nif_badarg(1287, 3, "Unknown option")),
            }
            Ok(())
        })();
        if let Err(e) = res {
            failure = Some(e);
        }
        failure.is_none()
    });
    if let Some(f) = failure {
        return Err(f);
    }
    let padding = match padding.as_str() {
        "rsa_pkcs1_padding" => RsaCryptPadding::Pkcs1,
        "rsa_pkcs1_oaep_padding" => {
            let d = digest.unwrap_or_else(|| "sha".to_string());
            RsaCryptPadding::Oaep(OaepOptions {
                mgf_digest: mgf_digest.unwrap_or_else(|| d.clone()),
                digest: d,
                label,
            })
        }
        "rsa_no_padding" => RsaCryptPadding::None,
        "rsa_x931_padding" => RsaCryptPadding::X931,
        "rsa_sslv23_padding" => return Err(CryptFailure::Notsup),
        _ => {
            return Err(rsa_nif_badarg(
                1239,
                3,
                "Bad padding type in option rsa_padding",
            ));
        }
    };
    Ok(CryptOptions {
        padding,
        signature_md,
    })
}

fn impl_pkey_crypt_nif<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    match args.get(0).and_then(|t| t.as_atom_str()).as_deref() {
        Some("rsa") => {}
        Some("dss" | "ecdsa" | "eddsa") => return raise_crypt(call, CryptFailure::Notsup),
        _ => return raise_crypt(call, rsa_nif_badarg(244, 0, "Bad algorithm")),
    }
    let Some(input) = args.get(1).and_then(|t| t.as_aligned_bytes()) else {
        return raise_crypt(call, rsa_nif_badarg(1348, 1, "Expected binary"));
    };
    let private = args.get(4).is_some_and(|t| t.is_atom_str("true"));
    let encrypt = args.get(5).is_some_and(|t| t.is_atom_str("true"));
    let parts = match args
        .get(2)
        .ok_or_else(|| rsa_nif_badarg(1185, 2, "Expected a list of binaries"))
        .and_then(|r| read_rsa_crypt_parts(r, private))
    {
        Ok(p) => p,
        Err(f) => return raise_crypt(call, f),
    };
    let options = match args
        .get(3)
        .ok_or_else(|| rsa_nif_badarg(1185, 3, "Expected a list"))
        .and_then(read_rsa_crypt_options)
    {
        Ok(o) => o,
        Err(f) => return raise_crypt(call, f),
    };
    match rsa_crypt_op(
        &input,
        &parts,
        &options.padding,
        options.signature_md.as_deref(),
        private,
        encrypt,
    ) {
        Ok(bytes) => call.return_bytes(&bytes),
        Err(f) => raise_crypt(call, f),
    }
}

// ============================================================================
// Registration & Link Anchor
// ============================================================================

macro_rules! register_crypto_bif {
    ($fn_ident:ident, $impl_fn:ident, $name:literal, $arity:literal, $cost:literal, $is_pub:literal) => {
        fn $fn_ident<'call>(
            env: &mut CoreBifEnv<'_, 'call, '_>,
            args: &[BifVal<'call>],
        ) -> BifRet<'call> {
            dispatch_v1_as_core_bif(env, args, CompatV1BifKind::Stateless($impl_fn), None)
        }

        inventory::submit! {
            CoreBifRegistration {
                module: "crypto",
                function: $name,
                arity: $arity,
                base_cost: $cost,
                capability: None,
                is_public: $is_pub,
                wants_process: false,
                func: $fn_ident,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: concat!(module_path!(), "::", stringify!($fn_ident)),
            }
        }
    };
}

register_crypto_bif!(cbif_hash_nif_2, impl_hash_nif, "hash_nif", 2, 10, false);
register_crypto_bif!(
    cbif_hash_init_nif_1,
    impl_hash_init_nif,
    "hash_init_nif",
    1,
    5,
    false
);
register_crypto_bif!(
    cbif_hash_update_nif_2,
    impl_hash_update_nif,
    "hash_update_nif",
    2,
    10,
    false
);
register_crypto_bif!(
    cbif_hash_final_nif_1,
    impl_hash_final_nif,
    "hash_final_nif",
    1,
    8,
    false
);
register_crypto_bif!(
    cbif_hash_final_xof_nif_2,
    impl_hash_final_xof_nif,
    "hash_final_xof_nif",
    2,
    20,
    false
);
register_crypto_bif!(
    cbif_ng_crypto_init_nif_4,
    impl_ng_crypto_init_nif,
    "ng_crypto_init_nif",
    4,
    20,
    false
);
register_crypto_bif!(
    cbif_ng_crypto_update_nif_2,
    impl_ng_crypto_update_nif,
    "ng_crypto_update_nif",
    2,
    15,
    false
);
register_crypto_bif!(
    cbif_ng_crypto_final_nif_1,
    impl_ng_crypto_final_nif,
    "ng_crypto_final_nif",
    1,
    8,
    false
);
register_crypto_bif!(
    cbif_ng_crypto_get_data_nif_1,
    impl_ng_crypto_get_data_nif,
    "ng_crypto_get_data_nif",
    1,
    3,
    false
);
#[inline]
fn alloc_tuple2_on_heap(
    heap: &mut dreamvm_core_heap::HeapMut<'_>,
    a: RawWord,
    b: RawWord,
) -> RawWord {
    let top = heap.young_top;
    if let Some(dst) = heap.young.get_mut(top..top + 3) {
        dst[0] = RawWord::tuple_header(2);
        dst[1] = a;
        dst[2] = b;
        heap.young_top = top + 3;
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)
    } else {
        heap.overflow_mut().alloc_tuple(&[a, b])
    }
}

struct CryptoCipherAtomCache {
    atoms_id: u64,
    aead_slots: [(u32, AeadAlgorithm, u8); 8],
    aead_next: usize,
    stream_slots: [(u32, &'static str); 8],
    stream_next: usize,
}

impl CryptoCipherAtomCache {
    const fn new() -> Self {
        Self {
            atoms_id: 0,
            aead_slots: [(u32::MAX, AeadAlgorithm::AesGcm, 0); 8],
            aead_next: 0,
            stream_slots: [(u32::MAX, ""); 8],
            stream_next: 0,
        }
    }

    #[inline(always)]
    fn ensure_table(&mut self, atoms: &dreamvm_core_word::AtomTable) {
        let id = atoms.table_id();
        if self.atoms_id != id {
            *self = Self::new();
            self.atoms_id = id;
        }
    }

    #[inline(always)]
    fn resolve_aead(
        &mut self,
        atoms: &dreamvm_core_word::AtomTable,
        cipher_atom: u32,
        key_len: usize,
    ) -> Option<AeadAlgorithm> {
        self.ensure_table(atoms);
        for &(a, algo, req_klen) in &self.aead_slots {
            if a == cipher_atom {
                if req_klen == 0 {
                    return matches!(key_len, 16 | 24 | 32).then_some(algo);
                }
                return (usize::from(req_klen) == key_len).then_some(algo);
            }
        }
        let algo = atoms.with_str(cipher_atom, |name| {
            let a = aead_cipher_valid(name, key_len, false).ok()?;
            let req_klen = match name {
                "aes_gcm" | "aes_ccm" => 0u8,
                _ => u8::try_from(key_len).ok()?,
            };
            Some((a, req_klen))
        })??;
        let idx = self.aead_next & 7;
        self.aead_next = self.aead_next.wrapping_add(1);
        self.aead_slots[idx] = (cipher_atom, algo.0, algo.1);
        Some(algo.0)
    }

    #[inline(always)]
    fn resolve_fast_stream(
        &mut self,
        atoms: &dreamvm_core_word::AtomTable,
        cipher_atom: u32,
    ) -> Option<&'static str> {
        self.ensure_table(atoms);
        for &(a, name) in &self.stream_slots {
            if a == cipher_atom {
                return (!name.is_empty()).then_some(name);
            }
        }
        let static_name = atoms.with_str(cipher_atom, |s| match s {
            "aes_128_ctr" => "aes_128_ctr",
            "aes_192_ctr" => "aes_192_ctr",
            "aes_256_ctr" => "aes_256_ctr",
            "aes_ctr" => "aes_ctr",
            "chacha20" => "chacha20",
            _ => "",
        })?;
        let idx = self.stream_next & 7;
        self.stream_next = self.stream_next.wrapping_add(1);
        self.stream_slots[idx] = (cipher_atom, static_name);
        (!static_name.is_empty()).then_some(static_name)
    }
}

thread_local! {
    static CRYPTO_ATOM_TLS: std::cell::RefCell<CryptoCipherAtomCache> = const {
        std::cell::RefCell::new(CryptoCipherAtomCache::new())
    };
}

/// Zero-copy fast path for `crypto:ng_crypto_one_time_nif/5` (backing `crypto_one_time/4,5`).
/// Borrows `Key`, `IV`, and `Data` directly via `TurnRead` with zero input `Vec<u8>` allocations
/// and writes stream cipher outputs (`aes_*_ctr`, `chacha20`) directly into `HeapBin` / `TrackedBinVec`;
/// delegates iodata lists, proplist/map options, and all error paths to `impl_ng_crypto_one_time_nif`
/// to preserve 100% of OTP 29 `error_info`.
fn try_ng_crypto_one_time_nif_5_fast<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> Option<BifRet<'call>> {
    let [cipher_v, key_v, iv_v, data_v, opt_v] = args else {
        return None;
    };
    let encrypt = match opt_v.raw().as_atom() {
        Some(ATOM_TRUE) => true,
        Some(ATOM_FALSE) => false,
        _ => return None,
    };
    let cipher_atom = cipher_v.raw().as_atom()?;
    let iv_is_undef = iv_v.raw().as_atom() == Some(ATOM_UNDEFINED);
    let direct_out = {
        let read = env.turn_read();
        let key_view = read_binary(&read, read.brand(key_v.raw()))?;
        let iv_view = if iv_is_undef {
            None
        } else {
            Some(read_binary(&read, read.brand(iv_v.raw()))?)
        };
        let data_view = read_binary(&read, read.brand(data_v.raw()))?;
        let data = data_view.as_slice();
        if data.len() > i32::MAX as usize {
            return None;
        }
        let fast_name =
            CRYPTO_ATOM_TLS.with(|c| c.borrow_mut().resolve_fast_stream(env.atoms, cipher_atom));
        if let Some(name) = fast_name
            && let Some(out) = run_one_time_cipher_direct(
                name,
                key_view.as_slice(),
                iv_view.as_ref().map(|v| v.as_slice()),
                iv_is_undef,
                data,
            )
            .ok()?
        {
            out
        } else {
            let options = CipherOptions {
                encrypt,
                padding: CipherPadding::Undefined,
            };
            let state = env
                .atoms
                .with_str(cipher_atom, |name| {
                    init_stream_state_raw(
                        name,
                        key_view.as_slice(),
                        iv_view.as_ref().map(|v| v.as_slice()),
                        iv_is_undef,
                        options,
                    )
                })?
                .ok()?;
            crate::cipher_selected::DirectBinOut::Owned(run_one_time_cipher(state, data).ok()?)
        }
    };
    let w = direct_out.alloc_on_heap(&mut env.ctx.heap);
    Some(BifRet::ok(BifVal::from_raw_unchecked_call(w)))
}

fn cbif_ng_crypto_one_time_nif_5<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if let Some(ret) = try_ng_crypto_one_time_nif_5_fast(env, args) {
        return ret;
    }
    dispatch_v1_as_core_bif(
        env,
        args,
        CompatV1BifKind::Stateless(impl_ng_crypto_one_time_nif),
        None,
    )
}

inventory::submit! {
    CoreBifRegistration {
        module: "crypto",
        function: "ng_crypto_one_time_nif",
        arity: 5,
        base_cost: 20,
        capability: None,
        is_public: false,
        wants_process: false,
        func: cbif_ng_crypto_one_time_nif_5,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_ng_crypto_one_time_nif_5"),
    }
}

/// Zero-copy fast path for `crypto:aead_cipher_nif/7` (backing `crypto_one_time_aead/6,7`).
/// Borrows `Key`, `IV`, `InText`, `AAD`, and `Tag` directly via `TurnRead` (`0` input `Vec<u8>`
/// allocations) and writes outputs directly into `HeapBin` / `TrackedBinVec` (`0` extra copies).
/// Delegates iodata lists and all error paths to `impl_aead_cipher_nif_7` for exact OTP 29 errors.
fn try_aead_cipher_nif_7_fast<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> Option<BifRet<'call>> {
    let [cipher_v, key_v, iv_v, data_v, aad_v, tag_v, enc_v] = args else {
        return None;
    };
    let encrypt = match enc_v.raw().as_atom() {
        Some(ATOM_TRUE | ATOM_UNDEFINED) => true,
        Some(ATOM_FALSE) => false,
        _ => return None,
    };
    let cipher_atom = cipher_v.raw().as_atom()?;
    let out = {
        let read = env.turn_read();
        let key_view = read_binary(&read, read.brand(key_v.raw()))?;
        let iv_view = read_binary(&read, read.brand(iv_v.raw()))?;
        let data_view = read_binary(&read, read.brand(data_v.raw()))?;
        let aad_view = read_binary(&read, read.brand(aad_v.raw()))?;
        let key = key_view.as_slice();
        let iv = iv_view.as_slice();
        let data = data_view.as_slice();
        let aad = aad_view.as_slice();
        let (tag_len_opt, tag_view) = if encrypt {
            let n = tag_v.raw().as_small()?;
            let len = u32::try_from(n).ok()? as usize;
            (Some(len), None)
        } else {
            let tv = read_binary(&read, read.brand(tag_v.raw()))?;
            (None, Some(tv))
        };
        let tag = match (tag_len_opt, tag_view.as_ref()) {
            (Some(l), None) => AeadTag::Length(l),
            (None, Some(tv)) => AeadTag::Bytes(tv.as_slice()),
            _ => return None,
        };
        let tag_len = match &tag {
            AeadTag::Length(l) => *l,
            AeadTag::Bytes(b) => b.len(),
        };
        if [tag_len, key.len(), iv.len(), data.len(), aad.len()]
            .into_iter()
            .any(|l| l > i32::MAX as usize)
        {
            return None;
        }
        let algo = CRYPTO_ATOM_TLS.with(|c| {
            c.borrow_mut()
                .resolve_aead(env.atoms, cipher_atom, key.len())
        })?;
        aead_run_direct(algo, key, iv, data, aad, &tag).ok()?
    };
    match out {
        AeadDirectOutput::Encrypted { ciphertext, tag } => {
            let ct_w = ciphertext.alloc_on_heap(&mut env.ctx.heap);
            let tg_w = tag.alloc_on_heap(&mut env.ctx.heap);
            let tup = alloc_tuple2_on_heap(&mut env.ctx.heap, ct_w, tg_w);
            Some(BifRet::ok(BifVal::from_raw_unchecked_call(tup)))
        }
        AeadDirectOutput::Plain(plain) => {
            let w = plain.alloc_on_heap(&mut env.ctx.heap);
            Some(BifRet::ok(BifVal::from_raw_unchecked_call(w)))
        }
        AeadDirectOutput::AuthenticationFailed => Some(BifRet::ok(
            BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_ERROR)),
        )),
    }
}

fn cbif_aead_cipher_nif_7<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if let Some(ret) = try_aead_cipher_nif_7_fast(env, args) {
        return ret;
    }
    dispatch_v1_as_core_bif(
        env,
        args,
        CompatV1BifKind::Stateless(impl_aead_cipher_nif_7),
        None,
    )
}

inventory::submit! {
    CoreBifRegistration {
        module: "crypto",
        function: "aead_cipher_nif",
        arity: 7,
        base_cost: 25,
        capability: None,
        is_public: false,
        wants_process: false,
        func: cbif_aead_cipher_nif_7,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_aead_cipher_nif_7"),
    }
}

register_crypto_bif!(
    cbif_aead_cipher_init_nif_4,
    impl_aead_cipher_init_nif,
    "aead_cipher_init_nif",
    4,
    20,
    false
);

/// Zero-copy fast path for stateful `crypto:aead_cipher_nif/4` (`ssl` / `tls_record`).
fn try_aead_cipher_nif_4_fast<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> Option<BifRet<'call>> {
    use dreamvm_core_heap::cold_resources::{ColdKind, read_cold_handle_in_heap};

    let [state_v, iv_v, data_v, aad_v] = args else {
        return None;
    };
    let id = read_cold_handle_in_heap(&env.ctx.heap, state_v.raw())?;
    if id.kind != ColdKind::Resource {
        return None;
    }
    let out = {
        let read = env.turn_read();
        let iv_view = read_binary(&read, read.brand(iv_v.raw()))?;
        let data_view = read_binary(&read, read.brand(data_v.raw()))?;
        let aad_view = read_binary(&read, read.brand(aad_v.raw()))?;
        let data = data_view.as_slice();
        if data.len() > i32::MAX as usize {
            return None;
        }
        env.resources
            .with_resource::<CoreAeadRes, _>(id.slot_idx, id.generation, |res| {
                let state = &res.state;
                let split = if state.encrypt {
                    None
                } else {
                    Some(data.len().checked_sub(state.tag_len)?)
                };
                state
                    .run_appended_direct(iv_view.as_slice(), data, aad_view.as_slice(), split)
                    .ok()
            })??
    };
    match out {
        AeadAppendedDirectOutput::Bytes(bytes) => {
            let w = bytes.alloc_on_heap(&mut env.ctx.heap);
            Some(BifRet::ok(BifVal::from_raw_unchecked_call(w)))
        }
        AeadAppendedDirectOutput::AuthenticationFailed => Some(BifRet::ok(
            BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_ERROR)),
        )),
    }
}

fn cbif_aead_cipher_nif_4<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if let Some(ret) = try_aead_cipher_nif_4_fast(env, args) {
        return ret;
    }
    dispatch_v1_as_core_bif(
        env,
        args,
        CompatV1BifKind::Stateless(impl_aead_cipher_nif_4),
        None,
    )
}

inventory::submit! {
    CoreBifRegistration {
        module: "crypto",
        function: "aead_cipher_nif",
        arity: 4,
        base_cost: 25,
        capability: None,
        is_public: false,
        wants_process: false,
        func: cbif_aead_cipher_nif_4,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_aead_cipher_nif_4"),
    }
}
register_crypto_bif!(
    cbif_hash_equals_nif_2,
    impl_hash_equals_nif,
    "hash_equals_nif",
    2,
    10,
    false
);
register_crypto_bif!(cbif_do_exor_2, impl_do_exor, "do_exor", 2, 5, false);
register_crypto_bif!(cbif_info_fips_0, impl_info_fips, "info_fips", 0, 1, true);
register_crypto_bif!(
    cbif_enable_fips_mode_nif_1,
    impl_enable_fips_mode_nif,
    "enable_fips_mode_nif",
    1,
    1,
    false
);
register_crypto_bif!(
    cbif_cipher_info_nif_1,
    impl_cipher_info_nif,
    "cipher_info_nif",
    1,
    2,
    false
);
register_crypto_bif!(cbif_hash_info_1, impl_hash_info, "hash_info", 1, 2, true);
register_crypto_bif!(
    cbif_strong_rand_bytes_nif_1,
    impl_strong_rand_bytes_nif,
    "strong_rand_bytes_nif",
    1,
    10,
    false
);
register_crypto_bif!(
    cbif_strong_rand_range_nif_1,
    impl_strong_rand_range_nif,
    "strong_rand_range_nif",
    1,
    15,
    false
);
register_crypto_bif!(
    cbif_rand_uniform_nif_2,
    impl_rand_uniform_nif,
    "rand_uniform_nif",
    2,
    15,
    false
);
register_crypto_bif!(
    cbif_hash_algorithms_0,
    impl_hash_algorithms,
    "hash_algorithms",
    0,
    1,
    false
);
register_crypto_bif!(
    cbif_pubkey_algorithms_0,
    impl_pubkey_algorithms,
    "pubkey_algorithms",
    0,
    1,
    false
);
register_crypto_bif!(
    cbif_cipher_algorithms_0,
    impl_cipher_algorithms,
    "cipher_algorithms",
    0,
    1,
    false
);
register_crypto_bif!(
    cbif_kem_algorithms_nif_0,
    impl_kem_algorithms_nif,
    "kem_algorithms_nif",
    0,
    1,
    false
);
register_crypto_bif!(
    cbif_mac_algorithms_0,
    impl_mac_algorithms,
    "mac_algorithms",
    0,
    1,
    false
);
register_crypto_bif!(
    cbif_curve_algorithms_0,
    impl_curve_algorithms,
    "curve_algorithms",
    0,
    1,
    false
);
register_crypto_bif!(
    cbif_rsa_opts_algorithms_0,
    impl_rsa_opts_algorithms,
    "rsa_opts_algorithms",
    0,
    1,
    false
);
register_crypto_bif!(
    cbif_mod_exp_nif_4,
    impl_mod_exp_nif,
    "mod_exp_nif",
    4,
    50,
    false
);
register_crypto_bif!(
    cbif_pbkdf2_hmac_nif_5,
    impl_pbkdf2_hmac_nif,
    "pbkdf2_hmac_nif",
    5,
    100,
    false
);
register_crypto_bif!(cbif_mac_nif_4, impl_mac_nif, "mac_nif", 4, 50, false);
register_crypto_bif!(
    cbif_rsa_generate_key_nif_2,
    impl_rsa_generate_key_nif,
    "rsa_generate_key_nif",
    2,
    200,
    false
);
register_crypto_bif!(
    cbif_dh_generate_key_nif_4,
    impl_dh_generate_key_nif,
    "dh_generate_key_nif",
    4,
    200,
    false
);
register_crypto_bif!(
    cbif_dh_compute_key_nif_3,
    impl_dh_compute_key_nif,
    "dh_compute_key_nif",
    3,
    200,
    false
);
register_crypto_bif!(
    cbif_ec_generate_key_nif_2,
    impl_ec_generate_key_nif,
    "ec_generate_key_nif",
    2,
    200,
    false
);
register_crypto_bif!(
    cbif_ecdh_compute_key_nif_3,
    impl_ecdh_compute_key_nif,
    "ecdh_compute_key_nif",
    3,
    200,
    false
);
register_crypto_bif!(
    cbif_evp_generate_key_nif_2,
    impl_evp_generate_key_nif,
    "evp_generate_key_nif",
    2,
    200,
    false
);
register_crypto_bif!(
    cbif_evp_compute_key_nif_3,
    impl_evp_compute_key_nif,
    "evp_compute_key_nif",
    3,
    200,
    false
);
register_crypto_bif!(
    cbif_encapsulate_key_nif_2,
    impl_encapsulate_key_nif,
    "encapsulate_key_nif",
    2,
    200,
    false
);
register_crypto_bif!(
    cbif_decapsulate_key_nif_3,
    impl_decapsulate_key_nif,
    "decapsulate_key_nif",
    3,
    200,
    false
);
register_crypto_bif!(
    cbif_pkey_sign_nif_5,
    impl_pkey_sign_nif,
    "pkey_sign_nif",
    5,
    100,
    false
);
register_crypto_bif!(
    cbif_pkey_verify_nif_6,
    impl_pkey_verify_nif,
    "pkey_verify_nif",
    6,
    100,
    false
);
register_crypto_bif!(
    cbif_pkey_crypt_nif_6,
    impl_pkey_crypt_nif,
    "pkey_crypt_nif",
    6,
    100,
    false
);

/// Link anchor retaining all 44 `crypto` `CoreBifRegistration`s in the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    let fns = [
        cbif_hash_nif_2 as *const (),
        cbif_hash_init_nif_1 as *const (),
        cbif_hash_update_nif_2 as *const (),
        cbif_hash_final_nif_1 as *const (),
        cbif_hash_final_xof_nif_2 as *const (),
        cbif_ng_crypto_init_nif_4 as *const (),
        cbif_ng_crypto_update_nif_2 as *const (),
        cbif_ng_crypto_final_nif_1 as *const (),
        cbif_ng_crypto_get_data_nif_1 as *const (),
        cbif_ng_crypto_one_time_nif_5 as *const (),
        cbif_aead_cipher_nif_7 as *const (),
        cbif_aead_cipher_init_nif_4 as *const (),
        cbif_aead_cipher_nif_4 as *const (),
        cbif_hash_equals_nif_2 as *const (),
        cbif_do_exor_2 as *const (),
        cbif_info_fips_0 as *const (),
        cbif_enable_fips_mode_nif_1 as *const (),
        cbif_cipher_info_nif_1 as *const (),
        cbif_hash_info_1 as *const (),
        cbif_strong_rand_bytes_nif_1 as *const (),
        cbif_strong_rand_range_nif_1 as *const (),
        cbif_rand_uniform_nif_2 as *const (),
        cbif_hash_algorithms_0 as *const (),
        cbif_pubkey_algorithms_0 as *const (),
        cbif_cipher_algorithms_0 as *const (),
        cbif_kem_algorithms_nif_0 as *const (),
        cbif_mac_algorithms_0 as *const (),
        cbif_curve_algorithms_0 as *const (),
        cbif_rsa_opts_algorithms_0 as *const (),
        cbif_mod_exp_nif_4 as *const (),
        cbif_pbkdf2_hmac_nif_5 as *const (),
        cbif_mac_nif_4 as *const (),
        cbif_rsa_generate_key_nif_2 as *const (),
        cbif_dh_generate_key_nif_4 as *const (),
        cbif_dh_compute_key_nif_3 as *const (),
        cbif_ec_generate_key_nif_2 as *const (),
        cbif_ecdh_compute_key_nif_3 as *const (),
        cbif_evp_generate_key_nif_2 as *const (),
        cbif_evp_compute_key_nif_3 as *const (),
        cbif_encapsulate_key_nif_2 as *const (),
        cbif_decapsulate_key_nif_3 as *const (),
        cbif_pkey_sign_nif_5 as *const (),
        cbif_pkey_verify_nif_6 as *const (),
        cbif_pkey_crypt_nif_6 as *const (),
    ];
    core::hint::black_box(fns).len()
}

#[cfg(test)]
mod zero_copy_aead_tests {
    use super::*;
    use dreamvm_core_bif::RegionOwnerBifExt as _;
    use dreamvm_core_heap::binary::{alloc_binary_raw, alloc_sub_bin_raw, read_binary};
    use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_heap::persistent_term::CorePersistentTermTable;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::{AtomTable, HDR_HEAP_BIN, HDR_REFC_BIN, HDR_SUBTAG_MASK, TAG_BOXED};

    #[test]
    fn direct_aead_and_one_time_cipher_fast_paths_roundtrip_heap_refc_and_sub_bins() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let resources = SharedColdResourceTable::new();
        let pterms = CorePersistentTermTable::new();
        let mut owner = RegionOwner::with_capacity(1 << 16, 1024);

        let (_, ov) = owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv {
                    ctx,
                    self_pid: RawWord::nil(),
                    atoms: &atoms,
                    ets: &ets,
                    resources: &resources,
                    persistent_terms: &pterms,
                    schedulers: 1,
                    bad_culprit: RawWord::nil(),
                };

                let key16 = [0x11u8; 16];
                let key32 = [0x22u8; 32];
                let iv12 = [0x33u8; 12];
                let iv16 = [0x44u8; 16];
                let aad = b"tls-header-aad";
                let small_pt = b"short-aead-record";
                let big_pt = vec![0x7Au8; 4096];

                // 1. Small <= 64B AES-128-GCM via aead_cipher_nif/7 -> HeapBin outputs
                let cipher_aes_gcm = RawWord::atom(atoms.intern("aes_128_gcm"));
                let k_w = alloc_binary_raw(&mut env.ctx.heap, &key16);
                let iv_w = alloc_binary_raw(&mut env.ctx.heap, &iv12);
                let pt_w = alloc_binary_raw(&mut env.ctx.heap, small_pt);
                let aad_w = alloc_binary_raw(&mut env.ctx.heap, aad);
                let enc_res = cbif_aead_cipher_nif_7(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(cipher_aes_gcm),
                        BifVal::from_raw_unchecked_call(k_w),
                        BifVal::from_raw_unchecked_call(iv_w),
                        BifVal::from_raw_unchecked_call(pt_w),
                        BifVal::from_raw_unchecked_call(aad_w),
                        BifVal::from_raw_unchecked_call(RawWord::small(16)),
                        BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_TRUE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                let tup = env.ctx.heap.object_tail(enc_res, TAG_TUPLE).unwrap();
                let (ct_w, tg_w) = (tup[1], tup[2]);
                assert_eq!(
                    env.ctx.heap.object_tail(ct_w, TAG_BOXED).unwrap()[0].0 & HDR_SUBTAG_MASK,
                    HDR_HEAP_BIN
                );
                assert_eq!(
                    env.ctx.heap.object_tail(tg_w, TAG_BOXED).unwrap()[0].0 & HDR_SUBTAG_MASK,
                    HDR_HEAP_BIN
                );
                let dec_w = cbif_aead_cipher_nif_7(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(cipher_aes_gcm),
                        BifVal::from_raw_unchecked_call(k_w),
                        BifVal::from_raw_unchecked_call(iv_w),
                        BifVal::from_raw_unchecked_call(ct_w),
                        BifVal::from_raw_unchecked_call(aad_w),
                        BifVal::from_raw_unchecked_call(tg_w),
                        BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_FALSE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                {
                    let read = env.turn_read();
                    assert_eq!(
                        read_binary(&read, read.brand(dec_w)).unwrap().as_slice(),
                        small_pt
                    );
                }

                // Auth failure returns `error` atom directly.
                let bad_tg = alloc_binary_raw(&mut env.ctx.heap, &[0u8; 16]);
                let fail_w = cbif_aead_cipher_nif_7(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(cipher_aes_gcm),
                        BifVal::from_raw_unchecked_call(k_w),
                        BifVal::from_raw_unchecked_call(iv_w),
                        BifVal::from_raw_unchecked_call(ct_w),
                        BifVal::from_raw_unchecked_call(aad_w),
                        BifVal::from_raw_unchecked_call(bad_tg),
                        BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_FALSE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                assert_eq!(fail_w, RawWord::atom(ATOM_ERROR));

                // 2. Large > 64B ChaCha20-Poly1305 from byte-aligned SubBin -> RefcBin output
                let cipher_chacha = RawWord::atom(atoms.intern("chacha20_poly1305"));
                let k32_w = alloc_binary_raw(&mut env.ctx.heap, &key32);
                let parent_w = alloc_binary_raw(&mut env.ctx.heap, &big_pt);
                let sub_w =
                    alloc_sub_bin_raw(&mut env.ctx.heap, 0, 0, parent_w, 128, 2048).unwrap();
                let enc_big = cbif_aead_cipher_nif_7(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(cipher_chacha),
                        BifVal::from_raw_unchecked_call(k32_w),
                        BifVal::from_raw_unchecked_call(iv_w),
                        BifVal::from_raw_unchecked_call(sub_w),
                        BifVal::from_raw_unchecked_call(aad_w),
                        BifVal::from_raw_unchecked_call(RawWord::small(16)),
                        BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_TRUE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                let btup = env.ctx.heap.object_tail(enc_big, TAG_TUPLE).unwrap();
                let (bct_w, btg_w) = (btup[1], btup[2]);
                assert_eq!(
                    env.ctx.heap.object_tail(bct_w, TAG_BOXED).unwrap()[0].0 & HDR_SUBTAG_MASK,
                    HDR_REFC_BIN
                );
                let bdec_w = cbif_aead_cipher_nif_7(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(cipher_chacha),
                        BifVal::from_raw_unchecked_call(k32_w),
                        BifVal::from_raw_unchecked_call(iv_w),
                        BifVal::from_raw_unchecked_call(bct_w),
                        BifVal::from_raw_unchecked_call(aad_w),
                        BifVal::from_raw_unchecked_call(btg_w),
                        BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_FALSE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                {
                    let read = env.turn_read();
                    assert_eq!(
                        read_binary(&read, read.brand(bdec_w)).unwrap().as_slice(),
                        &big_pt[128..128 + 2048]
                    );
                }

                // 3. One-shot symmetric cipher `ng_crypto_one_time_nif/5` (AES-256-CTR)
                let cipher_ctr = RawWord::atom(atoms.intern("aes_256_ctr"));
                let iv16_w = alloc_binary_raw(&mut env.ctx.heap, &iv16);
                let ctr_ct = cbif_ng_crypto_one_time_nif_5(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(cipher_ctr),
                        BifVal::from_raw_unchecked_call(k32_w),
                        BifVal::from_raw_unchecked_call(iv16_w),
                        BifVal::from_raw_unchecked_call(sub_w),
                        BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_TRUE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                let ctr_pt = cbif_ng_crypto_one_time_nif_5(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(cipher_ctr),
                        BifVal::from_raw_unchecked_call(k32_w),
                        BifVal::from_raw_unchecked_call(iv16_w),
                        BifVal::from_raw_unchecked_call(ctr_ct),
                        BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_FALSE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                {
                    let read = env.turn_read();
                    assert_eq!(
                        read_binary(&read, read.brand(ctr_pt)).unwrap().as_slice(),
                        &big_pt[128..128 + 2048]
                    );
                }

                // 4. Exercise 4-entry AEAD & AES-CTR key-schedule cache + eviction (> 4 keys)
                //    and lock-free `aead_cipher_init_nif/4` + `aead_cipher_nif/4`.
                let cipher_aes256_gcm = RawWord::atom(atoms.intern("aes_256_gcm"));
                for kbyte in 1u8..=6 {
                    let k_dyn = alloc_binary_raw(&mut env.ctx.heap, &[kbyte; 32]);
                    let enc = cbif_aead_cipher_nif_7(
                        &mut env,
                        &[
                            BifVal::from_raw_unchecked_call(cipher_aes256_gcm),
                            BifVal::from_raw_unchecked_call(k_dyn),
                            BifVal::from_raw_unchecked_call(iv_w),
                            BifVal::from_raw_unchecked_call(pt_w),
                            BifVal::from_raw_unchecked_call(aad_w),
                            BifVal::from_raw_unchecked_call(RawWord::small(16)),
                            BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_TRUE)),
                        ],
                    )
                    .into_result()
                    .unwrap()
                    .raw();
                    let et = env.ctx.heap.object_tail(enc, TAG_TUPLE).unwrap();
                    let (c_w, t_w) = (et[1], et[2]);
                    let dec = cbif_aead_cipher_nif_7(
                        &mut env,
                        &[
                            BifVal::from_raw_unchecked_call(cipher_aes256_gcm),
                            BifVal::from_raw_unchecked_call(k_dyn),
                            BifVal::from_raw_unchecked_call(iv_w),
                            BifVal::from_raw_unchecked_call(c_w),
                            BifVal::from_raw_unchecked_call(aad_w),
                            BifVal::from_raw_unchecked_call(t_w),
                            BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_FALSE)),
                        ],
                    )
                    .into_result()
                    .unwrap()
                    .raw();
                    let read = env.turn_read();
                    assert_eq!(
                        read_binary(&read, read.brand(dec)).unwrap().as_slice(),
                        small_pt
                    );
                }

                let enc_state = cbif_aead_cipher_init_nif_4(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(cipher_aes256_gcm),
                        BifVal::from_raw_unchecked_call(k32_w),
                        BifVal::from_raw_unchecked_call(RawWord::small(16)),
                        BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_TRUE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                let dec_state = cbif_aead_cipher_init_nif_4(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(cipher_aes256_gcm),
                        BifVal::from_raw_unchecked_call(k32_w),
                        BifVal::from_raw_unchecked_call(RawWord::small(16)),
                        BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_FALSE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                let tls_sealed = cbif_aead_cipher_nif_4(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(enc_state),
                        BifVal::from_raw_unchecked_call(iv_w),
                        BifVal::from_raw_unchecked_call(sub_w),
                        BifVal::from_raw_unchecked_call(aad_w),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                let tls_opened = cbif_aead_cipher_nif_4(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(dec_state),
                        BifVal::from_raw_unchecked_call(iv_w),
                        BifVal::from_raw_unchecked_call(tls_sealed),
                        BifVal::from_raw_unchecked_call(aad_w),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                {
                    let read = env.turn_read();
                    assert_eq!(
                        read_binary(&read, read.brand(tls_opened))
                            .unwrap()
                            .as_slice(),
                        &big_pt[128..128 + 2048]
                    );
                }
            })
            .unwrap();
        assert!(ov.is_none());
    }

    #[test]
    fn crypto_atom_tls_cache_distinguishes_sequential_atom_tables_at_same_address() {
        use dreamvm_core_bif::RegionOwnerBifExt;
        use dreamvm_core_heap::RegionOwner;
        use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary};
        use dreamvm_core_heap::ets::EtsRegistry;
        use dreamvm_core_word::{ATOM_FALSE, ATOM_TRUE, AtomTable, TAG_TUPLE};

        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(4096, 256);

        // Place `atoms` in a single stack slot and overwrite it in place so `&atoms` has the
        // EXACT same memory address across two distinct `AtomTable` instances while dynamic
        // cipher atom IDs swap between `"chacha20_poly1305"` and `"aes_256_gcm"`!
        let mut atoms = AtomTable::with_bootstrap();
        let id1 = atoms.table_id();
        let chacha_id_in_1 = atoms.intern("chacha20_poly1305");
        let _ = atoms.intern("aes_256_gcm");
        let addr_1 = core::ptr::from_ref(&atoms) as usize;

        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let key_w = alloc_binary_raw(&mut env.ctx.heap, &[0x42; 32]);
                let iv_w = alloc_binary_raw(&mut env.ctx.heap, &[0x11; 12]);
                let pt_w = alloc_binary_raw(&mut env.ctx.heap, b"aba-test-payload");
                let aad_w = alloc_binary_raw(&mut env.ctx.heap, b"aad");
                let _ = cbif_aead_cipher_nif_7(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(RawWord::atom(chacha_id_in_1)),
                        BifVal::from_raw_unchecked_call(key_w),
                        BifVal::from_raw_unchecked_call(iv_w),
                        BifVal::from_raw_unchecked_call(pt_w),
                        BifVal::from_raw_unchecked_call(aad_w),
                        BifVal::from_raw_unchecked_call(RawWord::small(16)),
                        BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_TRUE)),
                    ],
                )
                .into_result()
                .unwrap();
            })
            .unwrap();

        // Replace `atoms` in place at the exact same address with reversed dynamic atom order!
        atoms = AtomTable::with_bootstrap();
        let id2 = atoms.table_id();
        let addr_2 = core::ptr::from_ref(&atoms) as usize;
        assert_eq!(addr_1, addr_2, "in-place stack slot reuses exact address");
        assert!(
            id2 > id1,
            "monotonic table_id must advance across AtomTables"
        );
        let aes_id_in_2 = atoms.intern("aes_256_gcm");
        assert_eq!(
            aes_id_in_2, chacha_id_in_1,
            "first dynamic atom ID matches previous table's chacha20_poly1305 ID"
        );

        // Encrypt via `CRYPTO_ATOM_TLS` fast path and decrypt via explicit `aead_run_direct(AesGcm)`
        // to prove `CRYPTO_ATOM_TLS` invalidated on `table_id` and ran AES-256-GCM, not ChaCha20-Poly1305!
        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let key_w = alloc_binary_raw(&mut env.ctx.heap, &[0x42; 32]);
                let iv_w = alloc_binary_raw(&mut env.ctx.heap, &[0x11; 12]);
                let pt_w = alloc_binary_raw(&mut env.ctx.heap, b"aba-test-payload");
                let aad_w = alloc_binary_raw(&mut env.ctx.heap, b"aad");
                let sealed = cbif_aead_cipher_nif_7(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(RawWord::atom(aes_id_in_2)),
                        BifVal::from_raw_unchecked_call(key_w),
                        BifVal::from_raw_unchecked_call(iv_w),
                        BifVal::from_raw_unchecked_call(pt_w),
                        BifVal::from_raw_unchecked_call(aad_w),
                        BifVal::from_raw_unchecked_call(RawWord::small(16)),
                        BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_TRUE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                let tup = env.ctx.heap.object_tail(sealed, TAG_TUPLE).unwrap();
                let (ct_w, tag_w) = (tup[1], tup[2]);
                // Verify directly against explicit `AesGcm` decryption:
                let dec = {
                    let read = env.turn_read();
                    let ct_b = read_binary(&read, read.brand(ct_w)).unwrap();
                    let tag_b = read_binary(&read, read.brand(tag_w)).unwrap();
                    crate::cipher_selected::aead_run_direct(
                        AeadAlgorithm::AesGcm,
                        &[0x42; 32],
                        &[0x11; 12],
                        ct_b.as_slice(),
                        b"aad",
                        &crate::cipher_selected::AeadTag::Bytes(tag_b.as_slice()),
                    )
                    .unwrap()
                };
                let plain_w = match dec {
                    crate::cipher_selected::AeadDirectOutput::Plain(p) => {
                        p.alloc_on_heap(&mut env.ctx.heap)
                    }
                    _ => panic!("expected AesGcm authentication success"),
                };
                {
                    let read = env.turn_read();
                    assert_eq!(
                        read_binary(&read, read.brand(plain_w)).unwrap().as_slice(),
                        b"aba-test-payload"
                    );
                }
                // Also verify tampered tag fails authentication cleanly:
                let bad_tag_w = alloc_binary_raw(&mut env.ctx.heap, &[0xFF; 16]);
                let auth_fail = cbif_aead_cipher_nif_7(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(RawWord::atom(aes_id_in_2)),
                        BifVal::from_raw_unchecked_call(key_w),
                        BifVal::from_raw_unchecked_call(iv_w),
                        BifVal::from_raw_unchecked_call(ct_w),
                        BifVal::from_raw_unchecked_call(aad_w),
                        BifVal::from_raw_unchecked_call(bad_tag_w),
                        BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_FALSE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw();
                assert_eq!(auth_fail.as_atom(), Some(atoms.intern("error")));
            })
            .unwrap();
    }
}
