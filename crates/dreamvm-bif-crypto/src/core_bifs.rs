//! Direct `CoreBifRegistration` entries for all 44 OTP `crypto` NIF leaves,
//! backed by `CoreBifEnv`, `SharedColdResourceTable` (`HDR_COLD_HANDLE`),
//! and the crate's pure-Rust cryptographic engines.

use std::sync::{Mutex, MutexGuard};

use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::term_ops::MAX_BINARY_BYTES;
use dreamvm_core_bif::yielding::{ExcClass, raise_cold_raw, raise_nif_error_raw};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_heap::binary::{read_binary, try_alloc_binary_raw};
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_ERROR, ATOM_FALSE, ATOM_TRUE, ATOM_UNDEFINED, RawWord, SPACE_YOUNG, TAG_TUPLE,
};
use dreamvm_resources::CancelToken;
use erly_symbols::Atom;
use num_bigint::BigUint;
use num_traits::Zero as _;

use crate::cipher_selected::{
    AeadAlgorithm, AeadAppendedDirectOutput, AeadAppendedOutput, AeadDirectOutput, AeadOutput,
    AeadState, AeadTag, CipherDirection, CipherFailure, CipherOptions, CipherPadding, StreamState,
    aead_badarg, aead_cipher_valid, aead_error, aead_run_direct, aead_run_resolved, api_badarg,
    init_stream_state_raw, run_one_time_cipher, run_one_time_cipher_direct,
};
use crate::generate_key::{
    KeyFailure, RsaRequest, RsaWorkError, RsaWorkResult, compute_ec_named, compute_evp_key,
    generate_ec_named, generate_evp_key, rsa_generate_work,
};
use crate::mac::{MacFailure, compute_mac};
use crate::mlkem::{KemFailure, Variant as MlKemVariant, decapsulate, encapsulate};
use crate::pbkdf2::{Digest as Pbkdf2Digest, Job as Pbkdf2Job, WorkError as Pbkdf2WorkError};
use crate::pkey_selected::{
    PkeyFailure, PssSalt, RsaOptions, RsaPadding, SignInput, backend_failure, check_algorithm,
    check_digest, check_prehashed_size, digest_len, ecdsa_sign, ecdsa_verify, eddsa_sign,
    eddsa_verify, mldsa_failure, resolve_input, rsa_private_from_parts, rsa_sign_pkcs1,
    rsa_sign_pss, rsa_sign_unpadded, rsa_verify_pkcs1, rsa_verify_pss, rsa_verify_pss_custom,
    rsa_verify_unpadded,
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
    slot: Mutex<CipherSlot>,
}

/// A cipher context's state and the count of changes made to it. Every change
/// goes through a method that bumps the count, and the slot is only reachable
/// through the context's lock, so an update that ran in slices can tell
/// whether another call changed the context while it was parked.
struct CipherSlot {
    state: StreamState,
    epoch: u64,
}

impl CipherSlot {
    fn state(&self) -> &StreamState {
        &self.state
    }

    fn epoch(&self) -> u64 {
        self.epoch
    }

    fn reset_direction(&mut self, encrypt: bool) {
        self.state.reset_direction(encrypt);
        self.epoch += 1;
    }

    /// Adopts the metadata a failed operation left on `failed`.
    fn keep_failure_metadata(&mut self, failed: &StreamState) {
        self.state.keep_failure_metadata(failed);
        self.epoch += 1;
    }

    fn publish(&mut self, next: StreamState) {
        self.state = next;
        self.epoch += 1;
    }
}

impl CoreCipherRes {
    fn new(state: StreamState) -> Self {
        Self {
            slot: Mutex::new(CipherSlot { state, epoch: 0 }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, CipherSlot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct CoreAeadRes {
    state: AeadState,
}

fn flatten_iodata_ref(env: &mut CoreBifEnv<'_, '_, '_>, root: RawWord) -> Option<Vec<u8>> {
    if let Some(bytes) = env.as_aligned_bytes(root) {
        return Some(bytes.into_vec());
    }
    if root.is_nil() {
        return Some(Vec::new());
    }
    let _ = env.as_cons(root)?;
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(cur) = stack.pop() {
        if cur.is_nil() {
            continue;
        }
        if let Some(bytes) = env.as_aligned_bytes(cur) {
            out.extend_from_slice(&bytes);
            continue;
        }
        let mut iter = cur;
        while let Some((head, tail)) = env.as_cons(iter) {
            if !tail.is_nil() {
                stack.push(tail);
            }
            if let Some(byte) = env.as_u64(head).and_then(|v| u8::try_from(v).ok()) {
                out.push(byte);
                break;
            } else if let Some(bytes) = env.as_aligned_bytes(head) {
                out.extend_from_slice(&bytes);
                break;
            } else if head.is_nil() {
                break;
            } else if env.as_cons(head).is_some() {
                iter = head;
            } else {
                return None;
            }
        }
        if env.as_cons(iter).is_none() && !iter.is_nil() && env.as_aligned_bytes(iter).is_none() {
            return None;
        }
    }
    Some(out)
}

fn read_u32_ref(env: &CoreBifEnv<'_, '_, '_>, term: RawWord) -> Option<u32> {
    if let Some(u) = env.as_u64(term) {
        return u32::try_from(u).ok();
    }
    let (neg, limbs) = env.as_integer_sign_magnitude(term)?;
    if neg {
        return None;
    }
    match limbs.as_slice() {
        [] => Some(0),
        [w] => u32::try_from(*w).ok(),
        _ => None,
    }
}

fn read_i32_ref(env: &CoreBifEnv<'_, '_, '_>, term: RawWord) -> Option<i32> {
    env.as_i64(term).and_then(|i| i32::try_from(i).ok())
}

fn read_u64_positive(env: &CoreBifEnv<'_, '_, '_>, term: RawWord) -> Result<u64, bool> {
    // Ok(n > 0), Err(true) => zero, Err(false) => non-integer / negative / > u64
    if let Some(u) = env.as_u64(term) {
        return if u == 0 { Err(true) } else { Ok(u) };
    }
    if env.is_integer(term)
        && let Some((neg, limbs)) = env.as_integer_sign_magnitude(term)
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

/// Refuses a binary result the common publisher would refuse (the absolute
/// binary cap, then the isolate's off-heap binary quota), so callers decide
/// before they reserve or generate the output rather than after.
pub(crate) fn admit_binary_result(len: usize) -> Result<(), BifErr> {
    if len > MAX_BINARY_BYTES
        || (len > dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT
            && dreamvm_core_heap::binary::check_offheap_binary_quota(len).is_err())
    {
        return Err(BifErr::SystemLimit);
    }
    Ok(())
}

/// Admits a `len`-byte binary result and reserves exactly that much tracked
/// backing for it. The admission reserves the bytes in flight and the
/// allocation consumes that reservation, so the output is charged to the
/// isolate once, from now until it is dropped or published. Publishing moves
/// the same backing into the heap without another charge.
pub(crate) fn reserve_tracked_output(
    len: usize,
) -> Result<dreamvm_core_heap::region::TrackedBinVec, BifErr> {
    admit_binary_result(len)?;
    let mut out: dreamvm_core_heap::region::TrackedBinVec =
        Vec::new_in(dreamvm_core_heap::OriginAlloc::new());
    out.try_reserve_exact(len)
        .map_err(|_| BifErr::SystemLimit)?;
    Ok(out)
}

/// Publishes a finished tracked output as a binary, moving its backing into
/// the heap.
fn publish_tracked_output(
    heap: &mut dreamvm_core_heap::HeapMut<'_>,
    out: dreamvm_core_heap::region::TrackedBinVec,
) -> Result<RawWord, BifErr> {
    crate::cipher_selected::DirectBinOut::Tracked(out)
        .alloc_on_heap(heap)
        .map_err(|_| BifErr::SystemLimit)
}

fn raise_error_name<'call>(env: &CoreBifEnv<'_, 'call, '_>, name: &str) -> BifRet<'call> {
    raise_cold_raw(ExcClass::Error, RawWord::atom(env.meta.atoms.intern(name)))
}

fn raise_crypto_nif_error<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    file: &str,
    kind: &str,
    line: i64,
    argument: i64,
    message: &str,
) -> BifRet<'call> {
    let kind_atom = RawWord::atom(env.meta.atoms.intern(kind));
    let Ok(file_list) = env.alloc_charlist(file) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let k_file = RawWord::atom(env.meta.atoms.intern("c_file_name"));
    let k_line = RawWord::atom(env.meta.atoms.intern("c_file_line_num"));
    let k_arg = RawWord::atom(env.meta.atoms.intern("c_function_arg_num"));
    let Ok(loc) = env.alloc_map_from_pairs(&[
        (k_file, file_list),
        (k_line, RawWord::small(line)),
        (k_arg, RawWord::small(argument)),
    ]) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let Ok(msg_list) = env.alloc_charlist(message) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let reason = match env.alloc_tuple(&[kind_atom, loc, msg_list]) {
        Ok(r) => r,
        Err(e) => return BifRet::err(e),
    };
    raise_nif_error_raw(reason)
}

fn raise_hash_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    kind: CryptoHashNifErrorKind,
) -> BifRet<'call> {
    raise_crypto_nif_error(
        env,
        "hash.c",
        kind.reason_id(),
        kind.c_line(),
        kind.c_argument(),
        kind.message(),
    )
}

fn raise_cipher<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    failure: CipherFailure,
) -> BifRet<'call> {
    match failure {
        CipherFailure::Badarg => BifRet::err(BifErr::BadArg),
        CipherFailure::Allocation => BifRet::err(BifErr::SystemLimit),
        CipherFailure::Api {
            file,
            kind,
            line,
            argument,
            message,
        } => raise_crypto_nif_error(env, file, kind, line, argument, message),
    }
}

// ============================================================================
// 1. Streaming & One-Shot Hashes + XOF
// ============================================================================

fn impl_hash_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [algo_v, data_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(mut state) = env
        .atom_str(algo_v.raw(BIF_RAW))
        .and_then(|s| new_hash_state(&s))
    else {
        return raise_hash_nif(env, CryptoHashNifErrorKind::OneShotBadDigestType);
    };
    let Some(bytes) = env.as_aligned_bytes(data_v.raw(BIF_RAW)) else {
        return raise_hash_nif(env, CryptoHashNifErrorKind::OneShotNotIolist);
    };
    state.update(&bytes);
    env.ret_bytes(state.finalize_default().as_bytes())
}

fn impl_hash_init_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [algo_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(algo_str) = env.atom_str(algo_v.raw(BIF_RAW)) else {
        return raise_hash_nif(env, CryptoHashNifErrorKind::InitBadDigestType);
    };
    let Some(inner) = new_hash_state(&algo_str) else {
        return raise_hash_nif(env, CryptoHashNifErrorKind::InitBadDigestType);
    };
    let res = env.alloc_resource(CoreHashRes { inner });
    env.ret_raw(res)
}

fn impl_hash_update_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [state_v, data_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(mut state) =
        env.with_resource::<CoreHashRes, _>(state_v.raw(BIF_RAW), |r| r.inner.clone())
    else {
        return raise_hash_nif(env, CryptoHashNifErrorKind::UpdateBadState);
    };
    let Some(bytes) = env.as_aligned_bytes(data_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    state.update(&bytes);
    let res = env.alloc_resource(CoreHashRes { inner: state });
    env.ret_raw(res)
}

fn impl_hash_final_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [state_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(state) =
        env.with_resource::<CoreHashRes, _>(state_v.raw(BIF_RAW), |r| r.inner.clone())
    else {
        return raise_hash_nif(env, CryptoHashNifErrorKind::FinalBadState);
    };
    env.ret_bytes(state.finalize_default().as_bytes())
}

/// An XOF read of more bytes than this runs in slices that yield to other
/// processes between them. OTP generates the whole output in the call
/// (`hash_final_xof_nif` is an ordinary NIF) without accounting for it; this
/// runtime keeps long reads from holding a scheduler and bills them as it goes.
const XOF_SLICE_THRESHOLD: usize = 64 * 1024;
/// Output bytes one reduction of an XOF read covers.
const XOF_BYTES_PER_REDUCTION: usize = 16;

/// An XOF read running in slices. The context is untouched: the reader works on
/// a copy of its state, and the output is published after the last slice.
struct SlicedXofRead {
    reader: crate::streaming::XofReaderInner,
    /// The output so far, in backing reserved (and charged to the isolate) in
    /// full when the read began; the last slice moves it into the heap.
    out: dreamvm_core_heap::region::TrackedBinVec,
    total: usize,
}

impl dreamvm_core_bif::yielding::CoreYieldingBif for SlicedXofRead {
    fn step(
        &mut self,
        ctx: &mut dreamvm_core_bif::BifCtx<'_>,
        _atoms: &dreamvm_core_word::AtomTable,
        _resources: &mut dreamvm_core_heap::cold_resources::ColdResourceTable,
        _roots: &mut dreamvm_core_heap::ProcWordVec,
        reductions_budget: u32,
    ) -> dreamvm_core_bif::yielding::CoreYieldStep {
        use dreamvm_core_bif::yielding::CoreYieldStep;

        let start = self.out.len();
        let end = (reductions_budget.max(1) as usize)
            .saturating_mul(XOF_BYTES_PER_REDUCTION)
            .saturating_add(start)
            .min(self.total);
        // Within the reserved capacity: no reallocation, no further charge.
        self.out.resize(end, 0);
        self.reader.read(&mut self.out[start..end]);
        let reductions = u32::try_from((end - start).div_ceil(XOF_BYTES_PER_REDUCTION))
            .unwrap_or(u32::MAX)
            .max(1);
        if end < self.total {
            return CoreYieldStep::BudgetExhausted { reductions };
        }
        let out = core::mem::replace(
            &mut self.out,
            Vec::new_in(dreamvm_core_heap::OriginAlloc::new()),
        );
        match publish_tracked_output(&mut ctx.heap, out) {
            Ok(result) => CoreYieldStep::Complete { result, reductions },
            Err(err) => CoreYieldStep::Failed {
                err,
                culprit: RawWord::nil(),
                reductions,
            },
        }
    }
}

fn impl_hash_final_xof_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [state_v, bits_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(state) =
        env.with_resource::<CoreHashRes, _>(state_v.raw(BIF_RAW), |r| r.inner.clone())
    else {
        return raise_hash_nif(env, CryptoHashNifErrorKind::XofBadState);
    };
    let Some(out_bits) = read_u32_ref(env, bits_v.raw(BIF_RAW)) else {
        return raise_hash_nif(env, CryptoHashNifErrorKind::XofBadLength);
    };
    let out_len = (out_bits >> 3) as usize;
    match state {
        HashOrXofInner::Fixed(hash) => {
            let digest = hash.finalize();
            if digest.as_bytes().len() != out_len {
                raise_hash_nif(env, CryptoHashNifErrorKind::XofLowLevel)
            } else {
                env.ret_bytes(digest.as_bytes())
            }
        }
        HashOrXofInner::Xof(hash) => {
            if out_len > XOF_SLICE_THRESHOLD {
                let out = match reserve_tracked_output(out_len) {
                    Ok(out) => out,
                    Err(e) => return BifRet::err(e),
                };
                return dreamvm_core_bif::yielding::yield_core_bif(
                    Box::new(SlicedXofRead {
                        reader: hash.into_reader(),
                        out,
                        total: out_len,
                    }),
                    dreamvm_core_heap::ProcWordVec::new_in(dreamvm_core_heap::OriginAlloc::new()),
                );
            }
            if let Err(e) = admit_binary_result(out_len) {
                return BifRet::err(e);
            }
            let mut buf = Vec::new();
            if buf.try_reserve_exact(out_len).is_err() {
                return BifRet::err(BifErr::SystemLimit);
            }
            buf.resize(out_len, 0);
            let mut reader = hash.into_reader();
            reader.read(&mut buf);
            env.ctx.charge_work(
                u32::try_from(out_len.div_ceil(XOF_BYTES_PER_REDUCTION)).unwrap_or(u32::MAX),
            );
            env.ret_bytes(&buf)
        }
    }
}

// ============================================================================
// 2. Ciphers & AEAD
// ============================================================================

fn parse_cipher_options(
    env: &CoreBifEnv<'_, '_, '_>,
    root: RawWord,
    option_index: i64,
) -> Result<CipherOptions, CipherFailure> {
    let mut options = CipherOptions {
        direction: CipherDirection::Encrypt,
        padding: CipherPadding::Undefined,
    };
    if let Some(atom) = env.atom_str(root) {
        return match atom.as_str() {
            "true" => Ok(options),
            "false" => {
                options.direction = CipherDirection::Decrypt;
                Ok(options)
            }
            "undefined" => {
                options.direction = CipherDirection::Undefined;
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
    let Some(elems) = env
        .try_fold_list(root, Vec::new(), |mut acc, item| {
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
        if env.tuple_len(elem) != Some(2) {
            return Err(api_badarg(
                141,
                option_index,
                "Options must be a property list!",
            ));
        }
        let Some(k) = env.tuple_element(elem, 0).and_then(|t| env.atom_str(t)) else {
            return Err(api_badarg(176, option_index, "Bad tag in option!"));
        };
        let v_atom = env.tuple_element(elem, 1).and_then(|t| env.atom_str(t));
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
                options.direction = match v_atom.as_deref() {
                    Some("true") => CipherDirection::Encrypt,
                    Some("false") => CipherDirection::Decrypt,
                    Some("undefined") => CipherDirection::Undefined,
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

fn init_cipher_from_args(
    env: &mut CoreBifEnv<'_, '_, '_>,
    args: &[BifVal<'_>],
    cipher_override: Option<&str>,
    option_index: usize,
) -> Result<StreamState, CipherFailure> {
    let opt_raw = args
        .get(option_index)
        .map(|v| v.raw(BIF_RAW))
        .ok_or(CipherFailure::Badarg)?;
    let options = parse_cipher_options(env, opt_raw, option_index as i64)?;
    let key = args
        .get(1)
        .and_then(|v| flatten_iodata_ref(env, v.raw(BIF_RAW)))
        .ok_or_else(|| api_badarg(230, 1, "Bad key"))?;
    let owned_name;
    let cipher_name = match cipher_override {
        Some(s) => s,
        None => {
            owned_name = args
                .first()
                .and_then(|v| env.atom_str(v.raw(BIF_RAW)))
                .ok_or_else(|| api_badarg(237, 0, "Cipher id is not an atom"))?;
            owned_name.as_str()
        }
    };
    let iv_raw = args
        .get(2)
        .map(|v| v.raw(BIF_RAW))
        .ok_or(CipherFailure::Badarg)?;
    let iv_is_undef = env.is_atom_str(iv_raw, "undefined");
    let iv_bytes = flatten_iodata_ref(env, iv_raw);
    init_stream_state_raw(cipher_name, &key, iv_bytes.as_deref(), iv_is_undef, options)
}

fn impl_ng_crypto_init_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg0) = args.first() else {
        return BifRet::err(BifErr::BadArg);
    };
    if let Some(cipher_name) = env.atom_str(arg0.raw(BIF_RAW)) {
        return match init_cipher_from_args(env, args, Some(&cipher_name), 3) {
            Ok(state) => {
                let res = env.alloc_resource(CoreCipherRes::new(state));
                env.ret_raw(res)
            }
            Err(f) => raise_cipher(env, f),
        };
    }
    let Some(encrypt) = args
        .get(3)
        .and_then(|v| env.atom_str(v.raw(BIF_RAW)))
        .and_then(|s| match s.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        })
    else {
        let has_res = env
            .with_resource::<CoreCipherRes, _>(arg0.raw(BIF_RAW), |_| ())
            .is_some();
        if !has_res {
            return raise_cipher(env, api_badarg(707, 0, "Expected cipher name atom"));
        }
        return raise_cipher(env, api_badarg(695, 3, "Expected true or false"));
    };
    // Take the context, not the resource table's shard lock, before waiting
    // on the context's own mutex.
    let Some(res) = env.get_resource_arc::<CoreCipherRes>(arg0.raw(BIF_RAW)) else {
        return raise_cipher(env, api_badarg(707, 0, "Expected cipher name atom"));
    };
    res.lock().reset_direction(encrypt);
    BifRet::ok(*arg0)
}

fn run_cipher_state_and_publish<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    state_raw: RawWord,
    bad_state_line: i64,
    max_output_len: impl FnOnce(&StreamState) -> usize,
    op: impl FnOnce(&mut StreamState) -> Result<Vec<u8>, CipherFailure>,
) -> BifRet<'call> {
    // Hold the context itself, not the resource table's shard lock, while the
    // cipher runs: that lock would stall every other resource lookup or
    // allocation in the shard for as long as the update takes. The context's
    // own mutex still orders concurrent calls on one state.
    let Some(res) = env.get_resource_arc::<CoreCipherRes>(state_raw) else {
        return raise_cipher(env, api_badarg(bad_state_line, 0, "Bad State"));
    };
    let mut guard = res.lock();
    // Refuse an output that cannot be published before producing any of it.
    if let Err(e) = admit_binary_result(max_output_len(guard.state())) {
        return BifRet::err(e);
    }
    let mut next = guard.state().clone();
    let output = match op(&mut next) {
        Ok(bytes) => bytes,
        Err(f) => {
            guard.keep_failure_metadata(&next);
            return raise_cipher(env, f);
        }
    };
    let Ok(word) = try_alloc_binary_raw(&mut env.ctx.heap, &output) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    guard.publish(next);
    env.ret_raw(word)
}

fn check_update_input_len(len: usize) -> Result<(), CipherFailure> {
    if len > i32::MAX as usize {
        Err(api_badarg(748, 1, "too long data"))
    } else {
        Ok(())
    }
}

/// An update of more bytes than this runs in slices that yield to other
/// processes between them. OTP hands such updates to a dirty CPU scheduler
/// (`api_ng.c`); this runtime keeps the work on the calling process's own turns.
const CIPHER_UPDATE_SLICE_THRESHOLD: usize = 20_000;
/// Input bytes one reduction of a sliced update covers.
const CIPHER_BYTES_PER_REDUCTION: usize = 64;

/// A cipher update running in slices. It works on a copy of the context's
/// state taken when the call started, and publishes the output and that state
/// together after the last slice, so a failure or refusal anywhere leaves the
/// context as it was. A call that changed the context meanwhile makes the
/// update fail rather than lose that change.
struct SlicedCipherUpdate {
    context: dreamvm_core_heap::cold_resources::ResourceArc<CoreCipherRes>,
    epoch: u64,
    next: Option<StreamState>,
    input: Vec<u8>,
    consumed: usize,
    output: Vec<u8>,
}

impl dreamvm_core_bif::yielding::CoreYieldingBif for SlicedCipherUpdate {
    fn step(
        &mut self,
        ctx: &mut dreamvm_core_bif::BifCtx<'_>,
        _atoms: &dreamvm_core_word::AtomTable,
        _resources: &mut dreamvm_core_heap::cold_resources::ColdResourceTable,
        _roots: &mut dreamvm_core_heap::ProcWordVec,
        reductions_budget: u32,
    ) -> dreamvm_core_bif::yielding::CoreYieldStep {
        use dreamvm_core_bif::yielding::CoreYieldStep;

        let failed = |err| CoreYieldStep::Failed {
            err,
            culprit: RawWord::nil(),
            reductions: 1,
        };
        // Give up before more work if another call already changed the context.
        if self.context.lock().epoch() != self.epoch {
            return failed(BifErr::BadArg);
        }
        let Some(next) = self.next.as_mut() else {
            return failed(BifErr::BadArg);
        };
        let start = self.consumed;
        let end = (reductions_budget.max(1) as usize)
            .saturating_mul(CIPHER_BYTES_PER_REDUCTION)
            .saturating_add(start)
            .min(self.input.len());
        match next.update(&self.input[start..end]) {
            Ok(bytes) => self.output.extend_from_slice(&bytes),
            // An update fails only for state it cannot rebuild or memory.
            Err(CipherFailure::Allocation) => return failed(BifErr::SystemLimit),
            Err(_) => return failed(BifErr::BadArg),
        }
        self.consumed = end;
        let reductions = u32::try_from((end - start).div_ceil(CIPHER_BYTES_PER_REDUCTION))
            .unwrap_or(u32::MAX)
            .max(1);
        if end < self.input.len() {
            return CoreYieldStep::BudgetExhausted { reductions };
        }

        // Copy the output into the heap before taking the context's lock, which
        // is then held only to check the epoch and swap the state in. A copy
        // that fails, or loses the race, leaves the context as it was.
        let Ok(result) = try_alloc_binary_raw(&mut ctx.heap, &self.output) else {
            return failed(BifErr::SystemLimit);
        };
        let mut slot = self.context.lock();
        if slot.epoch() != self.epoch {
            return failed(BifErr::BadArg);
        }
        slot.publish(self.next.take().expect("state present until published"));
        CoreYieldStep::Complete { result, reductions }
    }
}

/// Starts an update of more than [`CIPHER_UPDATE_SLICE_THRESHOLD`] bytes. It
/// changes nothing itself: the work and its publication happen in the slices.
fn start_sliced_cipher_update<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    state_raw: RawWord,
    input: Vec<u8>,
) -> BifRet<'call> {
    let Some(context) = env.get_resource_arc::<CoreCipherRes>(state_raw) else {
        return raise_cipher(env, api_badarg(729, 0, "Bad State"));
    };
    let (next, epoch) = {
        let guard = context.lock();
        (guard.state().clone(), guard.epoch())
    };
    let max_output = next.max_update_output_len(input.len());
    if let Err(e) = admit_binary_result(max_output) {
        return BifRet::err(e);
    }
    let mut output = Vec::new();
    if output.try_reserve_exact(max_output).is_err() {
        return BifRet::err(BifErr::SystemLimit);
    }
    dreamvm_core_bif::yielding::yield_core_bif(
        Box::new(SlicedCipherUpdate {
            context,
            epoch,
            next: Some(next),
            input,
            consumed: 0,
            output,
        }),
        dreamvm_core_heap::ProcWordVec::new_in(dreamvm_core_heap::OriginAlloc::new()),
    )
}

fn impl_ng_crypto_update_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(data) = args
        .get(1)
        .and_then(|v| flatten_iodata_ref(env, v.raw(BIF_RAW)))
    else {
        return raise_cipher(env, api_badarg(745, 1, "expected binary"));
    };
    if let Err(err) = check_update_input_len(data.len()) {
        return raise_cipher(env, err);
    }
    let Some(state_v) = args.first() else {
        return raise_cipher(env, api_badarg(729, 0, "Bad State"));
    };
    if data.len() > CIPHER_UPDATE_SLICE_THRESHOLD {
        return start_sliced_cipher_update(env, state_v.raw(BIF_RAW), data);
    }
    run_cipher_state_and_publish(
        env,
        state_v.raw(BIF_RAW),
        729,
        |state| state.max_update_output_len(data.len()),
        |next| next.update(&data),
    )
}

fn impl_ng_crypto_final_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(state_v) = args.first() else {
        return raise_cipher(env, api_badarg(771, 0, "Bad State"));
    };
    run_cipher_state_and_publish(
        env,
        state_v.raw(BIF_RAW),
        771,
        StreamState::max_final_output_len,
        StreamState::finalize,
    )
}

fn impl_ng_crypto_get_data_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(data) = args
        .first()
        .and_then(|v| env.get_resource_arc::<CoreCipherRes>(v.raw(BIF_RAW)))
        .map(|res| res.lock().state().data())
    else {
        return raise_cipher(env, api_badarg(882, 0, "Bad State"));
    };
    let k_enc = RawWord::atom(env.meta.atoms.intern("encrypt"));
    let v_enc = RawWord::atom(
        env.meta
            .atoms
            .intern(if data.encrypt { "true" } else { "false" }),
    );
    let k_ps = RawWord::atom(env.meta.atoms.intern("padding_size"));
    let v_ps = env.alloc_i64(data.padding_size);
    let k_pt = RawWord::atom(env.meta.atoms.intern("padding_type"));
    let v_pt = RawWord::atom(env.meta.atoms.intern(match data.padding {
        CipherPadding::Undefined => "undefined",
        CipherPadding::None => "none",
        CipherPadding::Pkcs => "pkcs_padding",
        CipherPadding::Zero => "zero",
        CipherPadding::Random => "random",
    }));
    let k_sz = RawWord::atom(env.meta.atoms.intern("size"));
    let v_sz = env.alloc_i64(data.size);
    match env.alloc_map_from_pairs(&[(k_enc, v_enc), (k_ps, v_ps), (k_pt, v_pt), (k_sz, v_sz)]) {
        Ok(m) => env.ret_raw(m),
        Err(e) => BifRet::err(e),
    }
}

fn impl_ng_crypto_one_time_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(data) = args
        .get(3)
        .and_then(|v| flatten_iodata_ref(env, v.raw(BIF_RAW)))
    else {
        return raise_cipher(env, api_badarg(851, 3, "expected binary as data"));
    };
    if data.len() > i32::MAX as usize {
        return raise_cipher(env, api_badarg(854, 3, "too long data"));
    }
    let state = match init_cipher_from_args(env, args, None, 4) {
        Ok(s) => s,
        Err(f) => return raise_cipher(env, f),
    };
    match run_one_time_cipher(state, &data) {
        Ok(bytes) => env.ret_bytes(&bytes),
        Err(f) => raise_cipher(env, f),
    }
}

fn impl_aead_cipher_nif_7<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let encrypt = match args
        .get(6)
        .and_then(|v| env.atom_str(v.raw(BIF_RAW)))
        .as_deref()
    {
        Some("true" | "undefined") => true,
        Some("false") => false,
        _ => return raise_cipher(env, aead_badarg(180, 6, "Bad enc flag")),
    };
    let Some(cipher) = args.first().and_then(|v| env.atom_str(v.raw(BIF_RAW))) else {
        return raise_cipher(env, aead_badarg(187, 0, "non-atom cipher type"));
    };
    let Some(key) = args
        .get(1)
        .and_then(|v| flatten_iodata_ref(env, v.raw(BIF_RAW)))
    else {
        return raise_cipher(env, aead_badarg(189, 1, "non-binary key"));
    };
    let Some(iv) = args
        .get(2)
        .and_then(|v| flatten_iodata_ref(env, v.raw(BIF_RAW)))
    else {
        return raise_cipher(env, aead_badarg(191, 2, "non-binary iv"));
    };
    let Some(data) = args
        .get(3)
        .and_then(|v| flatten_iodata_ref(env, v.raw(BIF_RAW)))
    else {
        return raise_cipher(env, aead_badarg(193, 3, "non-binary text"));
    };
    let Some(aad) = args
        .get(4)
        .and_then(|v| flatten_iodata_ref(env, v.raw(BIF_RAW)))
    else {
        return raise_cipher(env, aead_badarg(197, 4, "non-binary AAD"));
    };
    let tag_vec: Option<Vec<u8>>;
    let tag_len_opt: Option<usize>;
    if encrypt {
        let Some(len) = args.get(5).and_then(|v| read_u32_ref(env, v.raw(BIF_RAW))) else {
            return raise_cipher(env, aead_badarg(201, 5, "Bad Tag length"));
        };
        tag_len_opt = Some(len as usize);
        tag_vec = None;
    } else {
        let Some(t) = args
            .get(5)
            .and_then(|v| flatten_iodata_ref(env, v.raw(BIF_RAW)))
        else {
            return raise_cipher(env, aead_badarg(205, 5, "non-binary Tag"));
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
        return raise_cipher(env, aead_badarg(215, 5, "binary too long"));
    }
    let algo = match aead_cipher_valid(&cipher, key.len(), false) {
        Ok(a) => a,
        Err(f) => return raise_cipher(env, f),
    };
    match aead_run_resolved(algo, &key, &iv, &data, &aad, &tag) {
        Ok(AeadOutput::Encrypted { ciphertext, tag }) => {
            let Ok(ct) = env.alloc_bytes(&ciphertext) else {
                return BifRet::err(BifErr::SystemLimit);
            };
            let Ok(tg) = env.alloc_bytes(&tag) else {
                return BifRet::err(BifErr::SystemLimit);
            };
            let tup = alloc_tuple2_on_heap(&mut env.ctx.heap, ct, tg);
            env.ret_raw(tup)
        }
        Ok(AeadOutput::Plain(plain)) => env.ret_bytes(&plain),
        Ok(AeadOutput::AuthenticationFailed) => env.ret_raw(RawWord::atom(ATOM_ERROR)),
        Err(f) => raise_cipher(env, f),
    }
}

fn impl_aead_cipher_init_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let encrypt = match args
        .get(3)
        .and_then(|v| env.atom_str(v.raw(BIF_RAW)))
        .as_deref()
    {
        Some("true") => true,
        Some("false") => false,
        _ => return raise_cipher(env, aead_badarg(95, 3, "Bad enc flag")),
    };
    let Some(cipher) = args.first().and_then(|v| env.atom_str(v.raw(BIF_RAW))) else {
        return raise_cipher(env, aead_badarg(102, 0, "non-atom cipher type"));
    };
    let Some(key) = args
        .get(1)
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return raise_cipher(env, aead_badarg(105, 1, "non-binary key"));
    };
    let Some(tag_len_u32) = args.get(2).and_then(|v| read_u32_ref(env, v.raw(BIF_RAW))) else {
        return raise_cipher(env, aead_badarg(109, 2, "Bad Tag length"));
    };
    let tag_len = tag_len_u32 as usize;
    if tag_len > i32::MAX as usize || key.len() > i32::MAX as usize {
        return raise_cipher(env, aead_badarg(113, 1, "key or tag too long"));
    }
    let algo = match aead_cipher_valid(&cipher, key.len(), true) {
        Ok(a) => a,
        Err(f) => return raise_cipher(env, f),
    };
    let state = AeadState::new(algo, key.into_vec(), tag_len, encrypt);
    let res = env.alloc_resource(CoreAeadRes { state });
    env.ret_raw(res)
}

fn impl_aead_cipher_nif_4<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(state_v) = args.first() else {
        return raise_cipher(env, aead_badarg(244, 0, "Bad State"));
    };
    let has_state = env
        .with_resource::<CoreAeadRes, _>(state_v.raw(BIF_RAW), |_| true)
        .unwrap_or(false);
    let Some(iv) = args
        .get(1)
        .and_then(|v| flatten_iodata_ref(env, v.raw(BIF_RAW)))
    else {
        // Validate state first per aead.c::aead_cipher_nif/4
        if !has_state {
            return raise_cipher(env, aead_badarg(244, 0, "Bad State"));
        }
        return raise_cipher(env, aead_badarg(249, 1, "non-binary iv"));
    };
    if !has_state {
        return raise_cipher(env, aead_badarg(244, 0, "Bad State"));
    }
    let Some(data) = args
        .get(2)
        .and_then(|v| flatten_iodata_ref(env, v.raw(BIF_RAW)))
    else {
        return raise_cipher(env, aead_badarg(251, 2, "non-binary text"));
    };
    if data.len() > i32::MAX as usize {
        return raise_cipher(env, aead_badarg(251, 2, "non-binary text"));
    }
    let Some(aad) = args
        .get(3)
        .and_then(|v| flatten_iodata_ref(env, v.raw(BIF_RAW)))
    else {
        return raise_cipher(env, aead_badarg(256, 3, "non-binary AAD"));
    };
    let Some(outcome) = env.with_resource::<CoreAeadRes, _>(state_v.raw(BIF_RAW), |res| {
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
    }) else {
        return raise_cipher(env, aead_badarg(244, 0, "Bad State"));
    };
    match outcome {
        Ok(AeadAppendedOutput::Bytes(bytes)) => env.ret_bytes(&bytes),
        Ok(AeadAppendedOutput::AuthenticationFailed) => env.ret_raw(RawWord::atom(ATOM_ERROR)),
        Err(f) => raise_cipher(env, f),
    }
}

// ============================================================================
// 3. Binary Utilities, FIPS, Info, Supports, Random, ModExp, MAC, PBKDF2
// ============================================================================

fn impl_hash_equals_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [a_v, b_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(a), Some(b)) = (
        env.as_aligned_bytes(a_v.raw(BIF_RAW)),
        env.as_aligned_bytes(b_v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    if a.len() != b.len() {
        return BifRet::err(BifErr::BadArg);
    }
    let eq = crate::hash_equals::constant_time_eq(&a, &b);
    env.ret_raw(RawWord::atom(if eq { ATOM_TRUE } else { ATOM_FALSE }))
}

fn impl_do_exor<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [a_v, b_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(a), Some(b)) = (
        env.as_aligned_bytes(a_v.raw(BIF_RAW)),
        env.as_aligned_bytes(b_v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    if a.len() != b.len() {
        return BifRet::err(BifErr::BadArg);
    }
    let out: Vec<u8> = a.iter().zip(b.iter()).map(|(x, y)| x ^ y).collect();
    env.ret_bytes(&out)
}

fn impl_info_fips<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    env.ret_atom_str("not_supported")
}

fn impl_enable_fips_mode_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    match args
        .first()
        .and_then(|v| env.atom_str(v.raw(BIF_RAW)))
        .as_deref()
    {
        Some("true") => env.ret_raw(RawWord::atom(ATOM_FALSE)),
        Some("false") => env.ret_raw(RawWord::atom(ATOM_TRUE)),
        _ => BifRet::err(BifErr::BadArg),
    }
}

fn impl_cipher_info_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(info) = args
        .first()
        .and_then(|v| env.atom_str(v.raw(BIF_RAW)))
        .and_then(|s| crate::info::lookup_cipher_info(&s))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let kb = RawWord::atom(env.meta.atoms.intern("block_size"));
    let vb = env.alloc_i64(i64::from(info.block_size));
    let ki = RawWord::atom(env.meta.atoms.intern("iv_length"));
    let vi = env.alloc_i64(i64::from(info.iv_length));
    let kk = RawWord::atom(env.meta.atoms.intern("key_length"));
    let vk = env.alloc_i64(i64::from(info.key_length));
    let km = RawWord::atom(env.meta.atoms.intern("mode"));
    let vm = RawWord::atom(env.meta.atoms.intern(info.mode));
    let kp = RawWord::atom(env.meta.atoms.intern("prop_aead"));
    let vp = RawWord::atom(if info.prop_aead {
        ATOM_TRUE
    } else {
        ATOM_FALSE
    });
    let kt = RawWord::atom(env.meta.atoms.intern("type"));
    let vt = match info.nid {
        Some(n) => env.alloc_i64(n),
        None => RawWord::atom(ATOM_UNDEFINED),
    };
    match env.alloc_map_from_pairs(&[(kb, vb), (ki, vi), (kk, vk), (km, vm), (kp, vp), (kt, vt)]) {
        Ok(m) => env.ret_raw(m),
        Err(e) => BifRet::err(e),
    }
}

fn impl_hash_info<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(info) = args
        .first()
        .and_then(|v| env.atom_str(v.raw(BIF_RAW)))
        .and_then(|s| crate::info::lookup_hash_info(&s))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let kb = RawWord::atom(env.meta.atoms.intern("block_size"));
    let vb = env.alloc_i64(i64::from(info.block_size));
    let ks = RawWord::atom(env.meta.atoms.intern("size"));
    let vs = env.alloc_i64(i64::from(info.size));
    let kt = RawWord::atom(env.meta.atoms.intern("type"));
    let vt = match info.nid {
        Some(n) => env.alloc_i64(n),
        None => RawWord::atom(ATOM_UNDEFINED),
    };
    match env.alloc_map_from_pairs(&[(kb, vb), (ks, vs), (kt, vt)]) {
        Ok(m) => env.ret_raw(m),
        Err(e) => BifRet::err(e),
    }
}

fn return_erly_atoms<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    atoms: Vec<Atom>,
) -> BifRet<'call> {
    let mut elems = Vec::with_capacity(atoms.len());
    for a in &atoms {
        let Ok(w) = env.intern_atom(a.as_str()) else {
            return BifRet::err(BifErr::SystemLimit);
        };
        elems.push(w);
    }
    match env.alloc_proper_list(&elems) {
        Ok(list) => env.ret_raw(list),
        Err(e) => BifRet::err(e),
    }
}

fn impl_hash_algorithms<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    return_erly_atoms(env, crate::supports::hash_atoms())
}

fn impl_pubkey_algorithms<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    return_erly_atoms(env, crate::supports::public_key_atoms())
}

fn impl_cipher_algorithms<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    return_erly_atoms(env, crate::supports::cipher_atoms())
}

fn impl_kem_algorithms_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    return_erly_atoms(env, crate::supports::kem_atoms())
}

fn impl_mac_algorithms<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    return_erly_atoms(env, crate::supports::mac_atoms())
}

fn impl_curve_algorithms<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    return_erly_atoms(env, crate::supports::curve_atoms())
}

fn impl_rsa_opts_algorithms<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    return_erly_atoms(env, crate::supports::rsa_opt_atoms())
}

fn impl_strong_rand_bytes_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    strong_rand_bytes(env, args, crate::rand_selected::fill_random_bytes)
}

/// `crypto:strong_rand_bytes/1`, drawing the bytes from `fill` only once the
/// result is known to be publishable.
fn strong_rand_bytes<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    fill: impl FnOnce(&mut [u8]) -> Result<(), ()>,
) -> BifRet<'call> {
    let Some(count) = args.first().and_then(|v| env.as_i64(v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    if !(0..=i64::from(i32::MAX)).contains(&count) {
        return BifRet::err(BifErr::BadArg);
    }
    let count = count as usize;
    if let Err(e) = admit_binary_result(count) {
        return BifRet::err(e);
    }
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(count).is_err() {
        return env.ret_raw(RawWord::atom(ATOM_FALSE));
    }
    bytes.resize(count, 0);
    if fill(&mut bytes).is_err() {
        return env.ret_raw(RawWord::atom(ATOM_FALSE));
    }
    env.ret_bytes(&bytes)
}

fn impl_strong_rand_range_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(range) = args
        .first()
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    if range.len() > i32::MAX as usize {
        return BifRet::err(BifErr::BadArg);
    }
    let bound = BigUint::from_bytes_be(&range);
    let Some(result) = rand_below(&bound) else {
        return env.ret_raw(RawWord::atom(ATOM_FALSE));
    };
    env.ret_bytes(&bn_bytes(&result))
}

fn impl_rand_uniform_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [from_v, to_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Some(from_b), Some(to_b)) = (
        env.as_aligned_bytes(from_v.raw(BIF_RAW)),
        env.as_aligned_bytes(to_v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (Some(from), Some(to)) = (unsigned_mpint(&from_b), unsigned_mpint(&to_b)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if from >= to {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(offset) = rand_below(&(&to - &from)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let result = bn_bytes(&(from + offset));
    let Ok(length) = u32::try_from(result.len()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut mpint = Vec::with_capacity(4 + result.len());
    mpint.extend_from_slice(&length.to_be_bytes());
    mpint.extend_from_slice(&result);
    env.ret_bytes(&mpint)
}

fn impl_mod_exp_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [base_v, exp_v, mod_v, fmt_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(base) = env.as_aligned_bytes(base_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(exp) = env.as_aligned_bytes(exp_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(mod_b) = env.as_aligned_bytes(mod_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if base.len() > i32::MAX as usize
        || exp.len() > i32::MAX as usize
        || mod_b.len() > i32::MAX as usize
    {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(format @ (0 | 4)) = env.as_i64(fmt_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let modulus = BigUint::from_bytes_be(&mod_b);
    if modulus.is_zero() {
        return BifRet::err(BifErr::BadArg);
    }
    let result = BigUint::from_bytes_be(&base).modpow(&BigUint::from_bytes_be(&exp), &modulus);
    let digits = if result.is_zero() {
        Vec::new()
    } else {
        result.to_bytes_be()
    };
    if digits.len() > (i32::MAX as usize / 8) {
        return BifRet::err(BifErr::BadArg);
    }
    if format == 0 {
        return env.ret_bytes(&digits);
    }
    let extra_zero = digits.first().is_some_and(|b| b & 0x80 != 0);
    let encoded_len = digits.len() + usize::from(extra_zero);
    let Ok(encoded_len_u32) = u32::try_from(encoded_len) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut encoded = Vec::with_capacity(4 + encoded_len);
    encoded.extend_from_slice(&encoded_len_u32.to_be_bytes());
    if extra_zero {
        encoded.push(0);
    }
    encoded.extend_from_slice(&digits);
    env.ret_bytes(&encoded)
}

fn impl_mac_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(data) = args
        .get(3)
        .and_then(|v| flatten_iodata_ref(env, v.raw(BIF_RAW)))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    if data.len() > i32::MAX as usize {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(key) = args
        .get(2)
        .and_then(|v| flatten_iodata_ref(env, v.raw(BIF_RAW)))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(mac_type) = args.first().and_then(|v| env.atom_str(v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let subtype = match mac_type.as_str() {
        "hmac" | "cmac" => match args.get(1).and_then(|v| env.atom_str(v.raw(BIF_RAW))) {
            Some(s) => s,
            None => return BifRet::err(BifErr::BadArg),
        },
        _ => String::new(),
    };
    match compute_mac(&mac_type, &subtype, &key, &data, &CancelToken::never()) {
        Ok(bytes) => env.ret_bytes(&bytes),
        Err(MacFailure::Badarg) => BifRet::err(BifErr::BadArg),
        Err(MacFailure::Error) => raise_error_name(env, "error"),
        Err(MacFailure::Cancelled) => raise_cold_raw(ExcClass::Error, RawWord::atom(ATOM_BADARG)),
    }
}

/// Reductions billed for one round of a sliced PBKDF2 derivation: an HMAC round
/// or two compressions of the password or salt being hashed. Two hash
/// compressions at this price keep a slice near the time budget a scheduler
/// turn gives other work.
const PBKDF2_REDUCTIONS_PER_ROUND: u32 = 4;

/// A PBKDF2 derivation running in slices. OTP hands a request over its direct
/// threshold to a dirty CPU scheduler (`pbkdf2_hmac.c`); this runtime keeps the
/// work on the calling process's own turns and publishes the key when the last
/// slice completes.
struct SlicedPbkdf2 {
    job: Pbkdf2Job,
}

impl dreamvm_core_bif::yielding::CoreYieldingBif for SlicedPbkdf2 {
    fn step(
        &mut self,
        ctx: &mut dreamvm_core_bif::BifCtx<'_>,
        _atoms: &dreamvm_core_word::AtomTable,
        _resources: &mut dreamvm_core_heap::cold_resources::ColdResourceTable,
        _roots: &mut dreamvm_core_heap::ProcWordVec,
        reductions_budget: u32,
    ) -> dreamvm_core_bif::yielding::CoreYieldStep {
        use dreamvm_core_bif::yielding::CoreYieldStep;

        let rounds = self.job.advance(u64::from(
            (reductions_budget / PBKDF2_REDUCTIONS_PER_ROUND).max(1),
        ));
        let reductions = u32::try_from(rounds)
            .unwrap_or(u32::MAX)
            .saturating_mul(PBKDF2_REDUCTIONS_PER_ROUND);
        if !self.job.is_done() {
            return CoreYieldStep::BudgetExhausted { reductions };
        }
        match self.job.take_key().alloc_on_heap(&mut ctx.heap) {
            Ok(result) => CoreYieldStep::Complete { result, reductions },
            Err(_) => CoreYieldStep::Failed {
                err: BifErr::SystemLimit,
                culprit: RawWord::nil(),
                reductions,
            },
        }
    }
}

fn impl_pbkdf2_hmac_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (mut job, direct) = match pbkdf2_job(env, args) {
        Ok(started) => started,
        Err(raised) => return raised,
    };
    if direct {
        job.advance(u64::MAX);
        return env.ret_bytes(job.key());
    }
    dreamvm_core_bif::yielding::yield_core_bif(
        Box::new(SlicedPbkdf2 { job }),
        dreamvm_core_heap::ProcWordVec::new_in(dreamvm_core_heap::OriginAlloc::new()),
    )
}

/// `crypto:pbkdf2_hmac/5`'s checks, in OTP's order, and the derivation they admit,
/// not yet run, with whether OTP would run it without a dirty scheduler. A request
/// whose result cannot be published is refused here, before any round runs.
fn pbkdf2_job<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> Result<(Pbkdf2Job, bool), BifRet<'call>> {
    let iter_count = match args.get(3).map(|v| read_u64_positive(env, v.raw(BIF_RAW))) {
        Some(Ok(v)) => v,
        Some(Err(true)) => {
            return Err(raise_crypto_nif_error(
                env,
                "pbkdf2_hmac.c",
                "badarg",
                79,
                3,
                "Must be > 0",
            ));
        }
        _ => {
            return Err(raise_crypto_nif_error(
                env,
                "pbkdf2_hmac.c",
                "badarg",
                77,
                3,
                "Not integer",
            ));
        }
    };
    let out_len = match args.get(4).map(|v| read_u64_positive(env, v.raw(BIF_RAW))) {
        Some(Ok(v)) => v,
        Some(Err(true)) => {
            return Err(raise_crypto_nif_error(
                env,
                "pbkdf2_hmac.c",
                "badarg",
                84,
                4,
                "Must be > 0",
            ));
        }
        _ => {
            return Err(raise_crypto_nif_error(
                env,
                "pbkdf2_hmac.c",
                "badarg",
                82,
                4,
                "Not integer",
            ));
        }
    };
    let digest = match args.first().and_then(|v| env.atom_str(v.raw(BIF_RAW))) {
        Some(name) => match Pbkdf2Digest::public(&name) {
            Some(d) => d,
            None if Pbkdf2Digest::registered_but_ineligible(&name) => {
                return Err(raise_crypto_nif_error(
                    env,
                    "pbkdf2_hmac.c",
                    "badarg",
                    40,
                    0,
                    "Not eligible digest type",
                ));
            }
            None => {
                return Err(raise_crypto_nif_error(
                    env,
                    "pbkdf2_hmac.c",
                    "badarg",
                    36,
                    0,
                    "Bad digest type",
                ));
            }
        },
        None => {
            return Err(raise_crypto_nif_error(
                env,
                "pbkdf2_hmac.c",
                "badarg",
                36,
                0,
                "Bad digest type",
            ));
        }
    };
    let Some(pw) = args
        .get(1)
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return Err(raise_crypto_nif_error(
            env,
            "pbkdf2_hmac.c",
            "badarg",
            43,
            1,
            "Not binary",
        ));
    };
    let Some(salt) = args
        .get(2)
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return Err(raise_crypto_nif_error(
            env,
            "pbkdf2_hmac.c",
            "badarg",
            46,
            2,
            "Not binary",
        ));
    };
    // OTP allocates the output binary before deriving into it; refuse an
    // unpublishable length here, before the iterated work.
    if let Err(e) = usize::try_from(out_len)
        .map_err(|_| BifErr::SystemLimit)
        .and_then(admit_binary_result)
    {
        return Err(BifRet::err(e));
    }
    let direct = Pbkdf2Job::is_direct(iter_count, out_len, pw.len().saturating_add(salt.len()));
    match Pbkdf2Job::new(digest, &pw, &salt, iter_count, out_len) {
        Ok(job) => Ok((job, direct)),
        Err(Pbkdf2WorkError::LowLevel) => Err(raise_crypto_nif_error(
            env,
            "pbkdf2_hmac.c",
            "error",
            63,
            -1,
            "Low-level call failed",
        )),
        Err(Pbkdf2WorkError::Allocation) => Err(raise_crypto_nif_error(
            env,
            "pbkdf2_hmac.c",
            "error",
            56,
            -1,
            "Can't allocate binary",
        )),
    }
}

// ============================================================================
// 4. Key Generation, Key Agreement, ML-KEM, PKEY Sign/Verify, & RSA Crypt
// ============================================================================

fn raise_key_failure<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    failure: KeyFailure,
) -> BifRet<'call> {
    match failure {
        KeyFailure::Badarg => BifRet::err(BifErr::BadArg),
        KeyFailure::Notsup => raise_error_name(env, "notsup"),
        KeyFailure::Error => raise_error_name(env, "error"),
        KeyFailure::ImportPrivateKey => raise_crypto_nif_error(
            env,
            "evp.c",
            "error",
            273,
            1,
            "Can't EVP_PKEY_new_raw_private_key",
        ),
        KeyFailure::PrivateKeyNotBinary => {
            raise_crypto_nif_error(env, "evp.c", "error", 271, 1, "Can't get max size")
        }
        KeyFailure::UnknownKeyType => {
            raise_crypto_nif_error(env, "evp.c", "badarg", 259, 0, "Bad key type")
        }
        KeyFailure::DhPrivateKey => {
            raise_crypto_nif_error(env, "dh.c", "badarg", 63, 0, "PrivKeyIn")
        }
        KeyFailure::GenerateCurveDefinition => raise_crypto_nif_error(
            env,
            "ec.c",
            "badarg",
            391,
            0,
            "Couldn't get Curve definition",
        ),
        KeyFailure::ComputeCurveDefinition => raise_crypto_nif_error(
            env,
            "ec.c",
            "error",
            84,
            1,
            "Bad curve def. Expect 5-tuple.",
        ),
    }
}

fn read_opt_bin_key(
    env: &mut CoreBifEnv<'_, '_, '_>,
    term: RawWord,
) -> Result<Option<Vec<u8>>, KeyFailure> {
    if let Some(b) = env.as_aligned_bytes(term) {
        return Ok(Some(b.into_vec()));
    }
    if env.is_atom_str(term, "undefined") {
        Ok(None)
    } else {
        Err(KeyFailure::Badarg)
    }
}

fn read_dh_params_ref(
    env: &mut CoreBifEnv<'_, '_, '_>,
    term: RawWord,
) -> Result<(BigUint, BigUint), KeyFailure> {
    let mut elems = Vec::new();
    let mut cur = term;
    loop {
        if cur.is_nil() {
            break;
        }
        let Some((head, tail)) = env.as_cons(cur) else {
            return Err(KeyFailure::Badarg);
        };
        let b = env.as_aligned_bytes(head).ok_or(KeyFailure::Badarg)?;
        elems.push(BigUint::from_bytes_be(&b));
        cur = tail;
    }
    let [p, g] = <[BigUint; 2]>::try_from(elems).map_err(|_| KeyFailure::Badarg)?;
    Ok((p, g))
}

fn return_bin_pair<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    public: &[u8],
    private: &[u8],
) -> BifRet<'call> {
    let Ok(pub_b) = env.alloc_bytes(public) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let Ok(priv_b) = env.alloc_bytes(private) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let tup = alloc_tuple2_on_heap(&mut env.ctx.heap, pub_b, priv_b);
    env.ret_raw(tup)
}

/// `crypto:rsa_generate_key_nif/2`: OTP registers it as a dirty CPU job
/// (`rsa.c`), since prime search can run for seconds. The arguments are checked
/// on the caller's turn; the key is generated on the dirty CPU pool from owned
/// inputs and its components are built on the caller's turn.
fn impl_rsa_generate_key_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(bits @ 256..) = args.first().and_then(|v| read_u32_ref(env, v.raw(BIF_RAW))) else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    let Some(exp_b) = args
        .get(1)
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    let req = RsaRequest {
        modulus_bits: bits as usize,
        exponent: rsa::BigUint::from_bytes_be(&exp_b),
    };
    dreamvm_nif::typed_bif::run_dirty_job(
        env,
        args,
        dreamvm_nif::typed_bif::TypedDirtySchedule::Cpu,
        move || rsa_generate_work(req, CancelToken::never()),
        finish_rsa_generate_key,
    )
}

fn finish_rsa_generate_key<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    generated: RsaWorkResult,
) -> BifRet<'call> {
    match generated {
        Ok(key) => {
            let mut vals = Vec::with_capacity(key.components.len());
            for comp in &key.components {
                let Ok(w) = env.alloc_bytes(comp) else {
                    return BifRet::err(BifErr::SystemLimit);
                };
                vals.push(w);
            }
            match env.alloc_proper_list(&vals) {
                Ok(list) => env.ret_raw(list),
                Err(e) => BifRet::err(e),
            }
        }
        Err(RsaWorkError::LowLevel) => raise_error_name(env, "error"),
        Err(RsaWorkError::Cancelled) => raise_cold_raw(ExcClass::Error, RawWord::atom(ATOM_BADARG)),
    }
}

fn impl_dh_generate_key_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    // OTP admits the supplied private key (a binary or `undefined`, else the
    // `dh.c` "PrivKeyIn" error) but hands it only to the provider's parameter
    // import; the key pair it returns is always freshly generated (`dh.c`'s
    // EVP_PKEY_generate, observable on the pinned OTP: the returned private key
    // never equals the supplied one). So the term is validated here, without
    // copying it, and then not used.
    if let Some(private) = args.first()
        && !env.is_binary(private.raw(BIF_RAW))
        && !env.is_atom_str(private.raw(BIF_RAW), "undefined")
    {
        return raise_key_failure(env, KeyFailure::DhPrivateKey);
    }
    let (prime, generator) = match args
        .get(1)
        .ok_or(KeyFailure::Badarg)
        .and_then(|v| read_dh_params_ref(env, v.raw(BIF_RAW)))
    {
        Ok(v) => v,
        Err(f) => return raise_key_failure(env, f),
    };
    let Some(mpint) = args.get(2).and_then(|v| read_u32_ref(env, v.raw(BIF_RAW))) else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    // `dh.c` takes any unsigned length up to `LONG_MAX` and clamps it below.
    let Some(length) = args
        .get(3)
        .and_then(|v| env.as_u64(v.raw(BIF_RAW)))
        .filter(|&length| length <= i64::MAX as u64)
    else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    if mpint != 0 || prime < BigUint::from(5_u8) {
        return raise_key_failure(env, KeyFailure::Badarg);
    }
    let private = {
        use rand::RngCore as _;
        // As in OTP, a requested private-key length is clamped below the
        // modulus size before anything is generated.
        let bits = match length {
            0 => prime.bits(),
            wanted => wanted.clamp(2, prime.bits() - 1),
        };
        let width = bits.div_ceil(8) as usize;
        let mut bytes = Vec::new();
        if bytes.try_reserve_exact(width).is_err() {
            return BifRet::err(BifErr::SystemLimit);
        }
        bytes.resize(width, 0);
        if rand::rngs::OsRng.try_fill_bytes(&mut bytes).is_err() {
            return raise_key_failure(env, KeyFailure::Error);
        }
        if length == 0 {
            let range = &prime - BigUint::from(3_u8);
            BigUint::from_bytes_be(&bytes) % range + BigUint::from(2_u8)
        } else {
            // Drop the bits past the requested length, so the exponent has at
            // most that many; 2 is the least valid exponent.
            bytes[0] &= u8::MAX >> (width as u64 * 8 - bits);
            BigUint::from_bytes_be(&bytes).max(BigUint::from(2_u8))
        }
    };
    let public = generator.modpow(&private, &prime);
    return_bin_pair(env, &public.to_bytes_be(), &private.to_bytes_be())
}

fn impl_dh_compute_key_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(other_b) = args
        .first()
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    let Some(priv_b) = args
        .get(1)
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    let (prime, _) = match args
        .get(2)
        .ok_or(KeyFailure::Badarg)
        .and_then(|v| read_dh_params_ref(env, v.raw(BIF_RAW)))
    {
        Ok(v) => v,
        Err(f) => return raise_key_failure(env, f),
    };
    if prime < BigUint::from(2_u8) {
        return raise_key_failure(env, KeyFailure::Badarg);
    }
    let shared = BigUint::from_bytes_be(&other_b)
        .modpow(&BigUint::from_bytes_be(&priv_b), &prime)
        .to_bytes_be();
    env.ret_bytes(&shared)
}

fn impl_ec_generate_key_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(curve_t) = args.first().map(|v| v.raw(BIF_RAW)) else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    let Some(curve) = env.tuple_element(curve_t, 1).and_then(|t| env.atom_str(t)) else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    let private = match args
        .get(1)
        .ok_or(KeyFailure::Badarg)
        .and_then(|v| read_opt_bin_key(env, v.raw(BIF_RAW)))
    {
        Ok(v) => v,
        Err(f) => return raise_key_failure(env, f),
    };
    if private.is_none() {
        let Some(def) = env.tuple_element(curve_t, 0) else {
            return raise_key_failure(env, KeyFailure::Badarg);
        };
        if env.tuple_len(def) != Some(5) {
            return raise_key_failure(env, KeyFailure::GenerateCurveDefinition);
        }
    }
    match generate_ec_named(&curve, private.as_deref()) {
        Ok((pub_b, priv_b)) => return_bin_pair(env, &pub_b, &priv_b),
        Err(f) => raise_key_failure(env, f),
    }
}

fn impl_ecdh_compute_key_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(other) = args
        .first()
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    let Some(curve_t) = args.get(1).map(|v| v.raw(BIF_RAW)) else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    let Some(def) = env.tuple_element(curve_t, 0) else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    if env.tuple_len(def) != Some(5) {
        return raise_key_failure(env, KeyFailure::ComputeCurveDefinition);
    }
    let Some(curve) = env.tuple_element(curve_t, 1).and_then(|t| env.atom_str(t)) else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    let Some(private) = args
        .get(2)
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    match compute_ec_named(&curve, &other, &private) {
        Ok(secret) => env.ret_bytes(&secret),
        Err(f) => raise_key_failure(env, f),
    }
}

fn impl_evp_generate_key_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(curve) = args.first().and_then(|v| env.atom_str(v.raw(BIF_RAW))) else {
        return raise_key_failure(env, KeyFailure::Badarg);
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
        return raise_key_failure(env, KeyFailure::UnknownKeyType);
    }
    let private = match args
        .get(1)
        .ok_or(KeyFailure::Badarg)
        .and_then(|v| read_opt_bin_key(env, v.raw(BIF_RAW)))
    {
        Ok(v) => v,
        // OTP reads the private key as a binary for every `evp.c` key type.
        Err(KeyFailure::Badarg) => return raise_key_failure(env, KeyFailure::PrivateKeyNotBinary),
        Err(f) => return raise_key_failure(env, f),
    };
    match generate_evp_key(&curve, private.as_deref()) {
        Ok((pub_b, priv_b)) => return_bin_pair(env, &pub_b, &priv_b),
        Err(f) => raise_key_failure(env, f),
    }
}

fn impl_evp_compute_key_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(curve) = args.first().and_then(|v| env.atom_str(v.raw(BIF_RAW))) else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    let Some(other) = args
        .get(1)
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    let Some(private) = args
        .get(2)
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return raise_key_failure(env, KeyFailure::Badarg);
    };
    match compute_evp_key(&curve, &other, &private) {
        Ok(shared) => env.ret_bytes(&shared),
        Err(f) => raise_key_failure(env, f),
    }
}

fn impl_encapsulate_key_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(variant) = args
        .first()
        .and_then(|v| env.atom_str(v.raw(BIF_RAW)))
        .and_then(|s| MlKemVariant::from_atom(&s))
    else {
        return raise_error_name(env, "error");
    };
    let Some(public) = args
        .get(1)
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return raise_error_name(env, "error");
    };
    match encapsulate(variant, &public) {
        Ok((secret, ciphertext)) => return_bin_pair(env, &secret, &ciphertext),
        Err(KemFailure::Provider) => raise_error_name(env, "error"),
    }
}

fn impl_decapsulate_key_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(variant) = args
        .first()
        .and_then(|v| env.atom_str(v.raw(BIF_RAW)))
        .and_then(|s| MlKemVariant::from_atom(&s))
    else {
        return raise_error_name(env, "error");
    };
    let Some(private) = args
        .get(1)
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return raise_error_name(env, "error");
    };
    let Some(ciphertext) = args
        .get(2)
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return raise_error_name(env, "error");
    };
    match decapsulate(variant, &private, &ciphertext) {
        Ok(secret) => env.ret_bytes(&secret),
        Err(KemFailure::Provider) => raise_error_name(env, "error"),
    }
}

fn raise_pkey<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, failure: PkeyFailure) -> BifRet<'call> {
    match failure {
        PkeyFailure::Badarg => BifRet::err(BifErr::BadArg),
        PkeyFailure::BadDigestType(argument) => {
            raise_crypto_nif_error(env, "pkey.c", "badarg", 278, argument, "Bad digest type")
        }
        PkeyFailure::BadDigestList => {
            raise_crypto_nif_error(env, "pkey.c", "badarg", 329, 2, "Bad list")
        }
        PkeyFailure::ExpectedDigestHead => {
            raise_crypto_nif_error(env, "pkey.c", "badarg", 331, 2, "Expected 'digest' as head")
        }
        PkeyFailure::BadDigestElement => {
            raise_crypto_nif_error(env, "pkey.c", "badarg", 333, 2, "Bad 2nd element in list")
        }
        PkeyFailure::BadDigestSize => raise_crypto_nif_error(
            env,
            "pkey.c",
            "badarg",
            338,
            2,
            "Bad binary size for the algorithm",
        ),
        PkeyFailure::UnknownAlgorithm => raise_crypto_nif_error(
            env,
            "pkey.c",
            "error",
            616,
            -1,
            "Can't create PKEY_CTX from name",
        ),
        PkeyFailure::Notsup => raise_error_name(env, "notsup"),
        PkeyFailure::Provider => raise_error_name(env, "error"),
        PkeyFailure::Nif { line, message } => {
            raise_crypto_nif_error(env, "pkey.c", "error", line, -1, message)
        }
        PkeyFailure::Allocation => BifRet::err(BifErr::SystemLimit),
    }
}

fn read_pkey_input(
    env: &mut CoreBifEnv<'_, '_, '_>,
    root: RawWord,
) -> Result<SignInput, PkeyFailure> {
    if let Some(arity) = env.tuple_len(root) {
        if arity != 2 {
            return Err(PkeyFailure::BadDigestList);
        }
        let tag = env
            .tuple_element(root, 0)
            .and_then(|t| env.atom_str(t))
            .ok_or(PkeyFailure::ExpectedDigestHead)?;
        if tag != "digest" {
            return Err(PkeyFailure::ExpectedDigestHead);
        }
        let bytes = env
            .tuple_element(root, 1)
            .and_then(|t| flatten_iodata_ref(env, t))
            .ok_or(PkeyFailure::BadDigestElement)?;
        Ok(SignInput {
            bytes,
            prehashed: true,
        })
    } else {
        let bytes = flatten_iodata_ref(env, root).ok_or(PkeyFailure::Badarg)?;
        Ok(SignInput {
            bytes,
            prehashed: false,
        })
    }
}

fn read_bin_list(
    env: &mut CoreBifEnv<'_, '_, '_>,
    root: RawWord,
    max: usize,
) -> Result<Vec<Vec<u8>>, PkeyFailure> {
    let mut parts = Vec::new();
    let mut cur = root;
    loop {
        if cur.is_nil() {
            return Ok(parts);
        }
        let Some((elem, tail)) = env.as_cons(cur) else {
            return Err(PkeyFailure::Badarg);
        };
        if parts.len() >= max {
            return Err(PkeyFailure::Badarg);
        }
        let b = env.as_aligned_bytes(elem).ok_or(PkeyFailure::Badarg)?;
        parts.push(b.into_vec());
        cur = tail;
    }
}

fn read_pkey_options(
    env: &CoreBifEnv<'_, '_, '_>,
    root: RawWord,
    index: usize,
    algorithm: &str,
    digest: &str,
) -> Result<RsaOptions, PkeyFailure> {
    let Some(elems) = env.try_fold_list(root, Vec::new(), |mut acc, elem| {
        acc.push(elem);
        Ok::<_, PkeyFailure>(acc)
    })?
    else {
        return Err(PkeyFailure::Badarg);
    };
    if !elems.is_empty() && algorithm != "rsa" {
        return Err(PkeyFailure::Badarg);
    }
    #[derive(Clone, Copy)]
    enum Padding {
        Pkcs1,
        X931,
        Pss,
        None,
    }
    let mut padding = Padding::Pkcs1;
    let mut salt = None;
    let mut mgf1_digest = None;
    for elem in elems {
        if env.tuple_len(elem) != Some(2) {
            return Err(PkeyFailure::Badarg);
        }
        let name = env
            .tuple_element(elem, 0)
            .and_then(|t| env.atom_str(t))
            .ok_or(PkeyFailure::Badarg)?;
        let val = env.tuple_element(elem, 1).ok_or(PkeyFailure::Badarg)?;
        match name.as_str() {
            "rsa_padding" => {
                // Each occurrence is checked where OTP walks it, ahead of
                // whatever option follows.
                padding = match env.atom_str(val).as_deref() {
                    Some("rsa_pkcs1_padding") => Padding::Pkcs1,
                    Some("rsa_x931_padding") => Padding::X931,
                    Some("rsa_pkcs1_pss_padding") => Padding::Pss,
                    Some("rsa_no_padding") => Padding::None,
                    _ => return Err(PkeyFailure::Badarg),
                };
            }
            "rsa_mgf1_md" => {
                let md = env.atom_str(val).ok_or(PkeyFailure::Badarg)?;
                if digest_len(&md).is_none() {
                    return Err(PkeyFailure::BadDigestType(index as i64));
                }
                mgf1_digest = Some(md);
            }
            "rsa_pss_saltlen" => {
                let v = read_i32_ref(env, val).ok_or(PkeyFailure::Badarg)?;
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
    let padding = match padding {
        Padding::Pkcs1 => RsaPadding::Pkcs1,
        Padding::X931 => RsaPadding::X931,
        Padding::None => RsaPadding::None,
        Padding::Pss => {
            digest_len(digest).ok_or(PkeyFailure::Badarg)?;
            // OTP leaves the salt length unset for an omitted option and for
            // -2, which differs from -1 until the provider knows the modulus.
            let salt = match salt {
                None | Some(-2) => PssSalt::Unset,
                Some(-1) => PssSalt::Digest,
                Some(v) => PssSalt::Explicit(v as usize),
            };
            RsaPadding::Pss { salt, mgf1_digest }
        }
    };
    Ok(RsaOptions { padding })
}

fn read_ec_key_ref(
    env: &mut CoreBifEnv<'_, '_, '_>,
    root: RawWord,
) -> Result<(String, Vec<u8>), PkeyFailure> {
    if env.tuple_len(root) != Some(2) {
        return Err(PkeyFailure::Badarg);
    }
    let curve = env
        .tuple_element(root, 0)
        .and_then(|p| env.tuple_element(p, 1))
        .and_then(|n| env.atom_str(n))
        .ok_or(PkeyFailure::Badarg)?;
    let key = env
        .tuple_element(root, 1)
        .and_then(|k| env.as_aligned_bytes(k))
        .ok_or(PkeyFailure::Badarg)?;
    Ok((curve, key.into_vec()))
}

fn read_eddsa_key_ref(
    env: &mut CoreBifEnv<'_, '_, '_>,
    root: RawWord,
) -> Result<(String, Vec<u8>), PkeyFailure> {
    let Some(elems) = env.try_fold_list(root, Vec::new(), |mut acc, elem| {
        acc.push(elem);
        Ok::<_, PkeyFailure>(acc)
    })?
    else {
        return Err(PkeyFailure::Badarg);
    };
    if elems.len() != 2 {
        return Err(PkeyFailure::Badarg);
    }
    let key = env.as_aligned_bytes(elems[0]).ok_or(PkeyFailure::Badarg)?;
    let curve = env.atom_str(elems[1]).ok_or(PkeyFailure::Badarg)?;
    Ok((curve, key.into_vec()))
}

fn read_mldsa_priv_ref(
    env: &mut CoreBifEnv<'_, '_, '_>,
    root: RawWord,
) -> Result<(crate::mldsa::PrivateEncoding, Vec<u8>), PkeyFailure> {
    if let Some(b) = env.as_aligned_bytes(root) {
        return Ok((crate::mldsa::PrivateEncoding::Expanded, b.into_vec()));
    }
    if env.tuple_len(root) != Some(2) {
        return Err(PkeyFailure::Badarg);
    }
    let kind = match env
        .tuple_element(root, 0)
        .and_then(|t| env.atom_str(t))
        .as_deref()
    {
        Some("seed") => crate::mldsa::PrivateEncoding::Seed,
        Some("expandedkey") => crate::mldsa::PrivateEncoding::Expanded,
        _ => return Err(PkeyFailure::Badarg),
    };
    let bytes = env
        .tuple_element(root, 1)
        .and_then(|t| env.as_aligned_bytes(t))
        .ok_or(PkeyFailure::Badarg)?;
    Ok((kind, bytes.into_vec()))
}

fn run_pkey_sign(
    env: &mut CoreBifEnv<'_, '_, '_>,
    args: &[BifVal<'_>],
) -> Result<Vec<u8>, PkeyFailure> {
    let algorithm = args
        .first()
        .and_then(|v| env.atom_str(v.raw(BIF_RAW)))
        .ok_or(PkeyFailure::Badarg)?;
    let digest = args
        .get(1)
        .and_then(|v| env.atom_str(v.raw(BIF_RAW)))
        .ok_or(PkeyFailure::Badarg)?;
    check_digest(&algorithm, &digest)?;
    let source = read_pkey_input(
        env,
        args.get(2)
            .map(|v| v.raw(BIF_RAW))
            .ok_or(PkeyFailure::Badarg)?,
    )?;
    let prehashed = source.prehashed;
    let input = if algorithm == "dss" {
        check_prehashed_size(&digest, &source)?;
        source.bytes
    } else {
        resolve_input(&algorithm, &digest, source)?
    };
    let options = read_pkey_options(
        env,
        args.get(4)
            .map(|v| v.raw(BIF_RAW))
            .ok_or(PkeyFailure::Badarg)?,
        4,
        &algorithm,
        &digest,
    )?;
    check_algorithm(&algorithm)?;
    let key_ref = args
        .get(3)
        .map(|v| v.raw(BIF_RAW))
        .ok_or(PkeyFailure::Badarg)?;
    match algorithm.as_str() {
        "rsa" => {
            let key = rsa_private_from_parts(&read_bin_list(env, key_ref, 16)?)?;
            match options.padding {
                RsaPadding::Pkcs1 => rsa_sign_pkcs1(&digest, &input, key),
                RsaPadding::Pss { salt, mgf1_digest } => {
                    rsa_sign_pss(&digest, mgf1_digest.as_deref(), &input, &key, salt)
                }
                RsaPadding::None => rsa_sign_unpadded(&digest, &input, &key),
                RsaPadding::X931 => {
                    use rsa::pkcs1::EncodeRsaPrivateKey as _;
                    let der = key.to_pkcs1_der().map_err(|_| PkeyFailure::Badarg)?;
                    crate::backend::rsa_x931_sign(&digest, &input, der.as_bytes())
                        .map_err(backend_failure)
                }
            }
        }
        "ecdsa" => {
            let (curve, private) = read_ec_key_ref(env, key_ref)?;
            ecdsa_sign(&curve, &input, &private)
        }
        "eddsa" => {
            let (curve, private) = read_eddsa_key_ref(env, key_ref)?;
            eddsa_sign(&input, &curve, &private)
        }
        "dss" => {
            let components = read_bin_list(env, key_ref, 4)?;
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
            let (encoding, private) = read_mldsa_priv_ref(env, key_ref)?;
            crate::mldsa::sign(variant, &input, &private, encoding).map_err(mldsa_failure)
        }
    }
}

fn run_pkey_verify(
    env: &mut CoreBifEnv<'_, '_, '_>,
    args: &[BifVal<'_>],
) -> Result<bool, PkeyFailure> {
    let algorithm = args
        .first()
        .and_then(|v| env.atom_str(v.raw(BIF_RAW)))
        .ok_or(PkeyFailure::Badarg)?;
    let digest = args
        .get(1)
        .and_then(|v| env.atom_str(v.raw(BIF_RAW)))
        .ok_or(PkeyFailure::Badarg)?;
    check_digest(&algorithm, &digest)?;
    let source = read_pkey_input(
        env,
        args.get(2)
            .map(|v| v.raw(BIF_RAW))
            .ok_or(PkeyFailure::Badarg)?,
    )?;
    let prehashed = source.prehashed;
    let input = if algorithm == "dss" {
        check_prehashed_size(&digest, &source)?;
        source.bytes
    } else {
        resolve_input(&algorithm, &digest, source)?
    };
    let options = read_pkey_options(
        env,
        args.get(5)
            .map(|v| v.raw(BIF_RAW))
            .ok_or(PkeyFailure::Badarg)?,
        5,
        &algorithm,
        &digest,
    )?;
    let signature = args
        .get(3)
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
        .ok_or(PkeyFailure::Badarg)?;
    check_algorithm(&algorithm)?;
    let key_ref = args
        .get(4)
        .map(|v| v.raw(BIF_RAW))
        .ok_or(PkeyFailure::Badarg)?;
    match algorithm.as_str() {
        "rsa" => {
            let parts = read_bin_list(env, key_ref, 2)?;
            if parts.len() != 2 {
                return Err(PkeyFailure::Badarg);
            }
            let e = rsa::BigUint::from_bytes_be(&parts[0]);
            let n = rsa::BigUint::from_bytes_be(&parts[1]);
            let key = rsa::RsaPublicKey::new(n, e).map_err(|_| PkeyFailure::Badarg)?;
            match options.padding {
                RsaPadding::Pkcs1 => rsa_verify_pkcs1(&digest, &input, &signature, key),
                RsaPadding::Pss { salt, mgf1_digest } => {
                    match (mgf1_digest, salt.expected(&digest)) {
                        (Some(mgf), expected) if mgf != digest => {
                            rsa_verify_pss_custom(&digest, &mgf, &input, &signature, &key, expected)
                        }
                        (_, Some(len)) => rsa_verify_pss(&digest, &input, &signature, key, len),
                        (_, None) => {
                            rsa_verify_pss_custom(&digest, &digest, &input, &signature, &key, None)
                        }
                    }
                }
                RsaPadding::None => rsa_verify_unpadded(&digest, &input, &signature, &key),
                RsaPadding::X931 => {
                    use rsa::pkcs1::EncodeRsaPublicKey as _;
                    let der = key.to_pkcs1_der().map_err(|_| PkeyFailure::Badarg)?;
                    crate::backend::rsa_x931_verify(&digest, &input, &signature, der.as_bytes())
                        .map_err(backend_failure)
                }
            }
        }
        "ecdsa" => {
            let (curve, public) = read_ec_key_ref(env, key_ref)?;
            ecdsa_verify(&curve, &input, &signature, &public)
        }
        "eddsa" => {
            let (curve, public) = read_eddsa_key_ref(env, key_ref)?;
            eddsa_verify(&input, &signature, &curve, &public)
        }
        "dss" => {
            let components = read_bin_list(env, key_ref, 4)?;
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
            let public = env.as_aligned_bytes(key_ref).ok_or(PkeyFailure::Badarg)?;
            crate::mldsa::verify(variant, &input, &signature, &public).map_err(mldsa_failure)
        }
    }
}

fn impl_pkey_sign_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    match run_pkey_sign(env, args) {
        Ok(sig) => env.ret_bytes(&sig),
        Err(f) => raise_pkey(env, f),
    }
}

fn impl_pkey_verify_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    match run_pkey_verify(env, args) {
        Ok(ok) => env.ret_raw(RawWord::atom(if ok { ATOM_TRUE } else { ATOM_FALSE })),
        Err(f) => raise_pkey(env, f),
    }
}

fn raise_crypt<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, failure: CryptFailure) -> BifRet<'call> {
    match failure {
        CryptFailure::Nif {
            kind,
            line,
            argument,
            message,
        } => raise_crypto_nif_error(env, "pkey.c", kind, line, argument, message),
        CryptFailure::Notsup => raise_error_name(env, "notsup"),
    }
}

fn read_rsa_crypt_parts(
    env: &mut CoreBifEnv<'_, '_, '_>,
    root: RawWord,
    private: bool,
) -> Result<Vec<Vec<u8>>, CryptFailure> {
    let min = if private { 3 } else { 2 };
    let max = if private { 8 } else { 2 };
    if !root.is_nil() && env.as_cons(root).is_none() {
        return Err(rsa_nif_badarg(1185, 2, "Expected a list of binaries"));
    }
    let mut parts = Vec::new();
    let mut cur = root;
    loop {
        if cur.is_nil() {
            break;
        }
        let Some((elem, tail)) = env.as_cons(cur) else {
            return Err(rsa_nif_badarg(1185, 2, "Expected a list of binaries"));
        };
        if parts.len() >= max {
            return Err(rsa_nif_badarg(1185, 2, "Expected a list of binaries"));
        }
        let b = env
            .as_aligned_bytes(elem)
            .ok_or_else(|| rsa_nif_badarg(1185, 2, "Expected a list of binaries"))?;
        parts.push(b.into_vec());
        cur = tail;
    }
    if parts.len() < min {
        return Err(rsa_nif_badarg(1185, 2, "Expected a list of binaries"));
    }
    Ok(parts)
}

fn read_rsa_crypt_options(
    env: &mut CoreBifEnv<'_, '_, '_>,
    root: RawWord,
) -> Result<CryptOptions, CryptFailure> {
    if !root.is_nil() && env.as_cons(root).is_none() {
        return Err(rsa_nif_badarg(1185, 3, "Expected a list"));
    }
    #[derive(Clone, Copy)]
    enum Padding {
        Pkcs1,
        Oaep,
        None,
        X931,
    }
    let mut padding = Padding::Pkcs1;
    let mut digest = None;
    let mut mgf_digest = None;
    let mut label = Vec::new();
    let mut signature_md = None;
    // Each element is checked as the walk reaches it, as `pkey.c` does, so an
    // unsupported option cannot be masked by a later one; an improper tail
    // ends the walk.
    let mut rest = root;
    while let Some((value, tail)) = env.as_cons(rest) {
        rest = tail;
        if env.tuple_len(value) != Some(2) {
            return Err(rsa_nif_badarg(
                1214,
                3,
                "Expect only two-tuples in the list",
            ));
        }
        let option_name = env
            .tuple_element(value, 0)
            .and_then(|k| env.atom_str(k))
            .ok_or_else(|| rsa_nif_badarg(1287, 3, "Unknown option"))?;
        let opt_val = env
            .tuple_element(value, 1)
            .ok_or_else(|| rsa_nif_badarg(1287, 3, "Unknown option"))?;
        match option_name.as_str() {
            "rsa_padding" | "rsa_pad" => {
                // The pinned provider lacks `rsa_sslv23_padding`, which OTP
                // rejects here like any unknown padding.
                padding = match env.atom_str(opt_val).as_deref() {
                    Some("rsa_pkcs1_padding") => Padding::Pkcs1,
                    Some("rsa_pkcs1_oaep_padding") => Padding::Oaep,
                    Some("rsa_no_padding") => Padding::None,
                    Some("rsa_x931_padding") => Padding::X931,
                    _ => {
                        return Err(rsa_nif_badarg(
                            1239,
                            3,
                            "Bad padding type in option rsa_padding",
                        ));
                    }
                };
            }
            "rsa_oaep_md" | "rsa_mgf1_md" | "signature_md" => {
                let wrong_type = if option_name == "signature_md" {
                    "Atom expected as argument to option signature_md"
                } else if option_name == "rsa_mgf1_md" {
                    "Atom expected as argument to option rsa_mgf1_md"
                } else {
                    "Atom expected as argument to option rsa_oaep_md"
                };
                let md = env
                    .atom_str(opt_val)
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
                label = env
                    .as_aligned_bytes(opt_val)
                    .ok_or_else(|| {
                        rsa_nif_badarg(1268, 3, "Binary expected for option rsa_oaep_label")
                    })?
                    .into_vec();
            }
            _ => return Err(rsa_nif_badarg(1287, 3, "Unknown option")),
        }
    }
    let padding = match padding {
        Padding::Pkcs1 => RsaCryptPadding::Pkcs1,
        Padding::Oaep => {
            let d = digest.unwrap_or_else(|| "sha".to_string());
            RsaCryptPadding::Oaep(OaepOptions {
                mgf_digest: mgf_digest.unwrap_or_else(|| d.clone()),
                digest: d,
                label,
            })
        }
        Padding::None => RsaCryptPadding::None,
        Padding::X931 => RsaCryptPadding::X931,
    };
    Ok(CryptOptions {
        padding,
        signature_md,
    })
}

fn impl_pkey_crypt_nif<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    match args
        .first()
        .and_then(|v| env.atom_str(v.raw(BIF_RAW)))
        .as_deref()
    {
        Some("rsa") => {}
        Some("dss" | "ecdsa" | "eddsa") => return raise_crypt(env, CryptFailure::Notsup),
        _ => return raise_crypt(env, rsa_nif_badarg(244, 0, "Bad algorithm")),
    }
    let Some(input) = args
        .get(1)
        .and_then(|v| env.as_aligned_bytes(v.raw(BIF_RAW)))
    else {
        return raise_crypt(env, rsa_nif_badarg(1348, 1, "Expected binary"));
    };
    let private = args
        .get(4)
        .is_some_and(|v| env.is_atom_str(v.raw(BIF_RAW), "true"));
    let encrypt = args
        .get(5)
        .is_some_and(|v| env.is_atom_str(v.raw(BIF_RAW), "true"));
    let parts = match args
        .get(2)
        .ok_or_else(|| rsa_nif_badarg(1185, 2, "Expected a list of binaries"))
        .and_then(|r| read_rsa_crypt_parts(env, r.raw(BIF_RAW), private))
    {
        Ok(p) => p,
        Err(f) => return raise_crypt(env, f),
    };
    let options = match args
        .get(3)
        .ok_or_else(|| rsa_nif_badarg(1185, 3, "Expected a list"))
        .and_then(|v| read_rsa_crypt_options(env, v.raw(BIF_RAW)))
    {
        Ok(o) => o,
        Err(f) => return raise_crypt(env, f),
    };
    match rsa_crypt_op(
        &input,
        &parts,
        &options.padding,
        options.signature_md.as_deref(),
        private,
        encrypt,
    ) {
        Ok(bytes) => env.ret_bytes(&bytes),
        Err(f) => raise_crypt(env, f),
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
            $impl_fn(env, args)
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
                reentrant: None,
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
    let encrypt = match opt_v.raw(BIF_RAW).as_atom() {
        Some(ATOM_TRUE) => true,
        Some(ATOM_FALSE) => false,
        _ => return None,
    };
    let cipher_atom = cipher_v.raw(BIF_RAW).as_atom()?;
    let iv_is_undef = iv_v.raw(BIF_RAW).as_atom() == Some(ATOM_UNDEFINED);
    let direct_out = {
        let read = env.turn_read();
        let key_view = read_binary(&read, read.brand(key_v.raw(BIF_RAW)))?;
        let iv_view = if iv_is_undef {
            None
        } else {
            Some(read_binary(&read, read.brand(iv_v.raw(BIF_RAW)))?)
        };
        let data_view = read_binary(&read, read.brand(data_v.raw(BIF_RAW)))?;
        let data = data_view.as_slice();
        if data.len() > i32::MAX as usize {
            return None;
        }
        let fast_name = CRYPTO_ATOM_TLS.with(|c| {
            c.borrow_mut()
                .resolve_fast_stream(env.meta.atoms, cipher_atom)
        });
        let direct = match fast_name {
            Some(name) => match run_one_time_cipher_direct(
                name,
                key_view.as_slice(),
                iv_view.as_ref().map(|v| v.as_slice()),
                iv_is_undef,
                data,
            ) {
                Ok(out) => out,
                Err(CipherFailure::Allocation) => return Some(BifRet::err(BifErr::SystemLimit)),
                Err(_) => return None,
            },
            None => None,
        };
        if let Some(out) = direct {
            out
        } else {
            let options = CipherOptions {
                direction: CipherDirection::from_bool(encrypt),
                padding: CipherPadding::Undefined,
            };
            let state = env
                .meta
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
            match run_one_time_cipher(state, data) {
                Ok(out) => crate::cipher_selected::DirectBinOut::Owned(out),
                Err(CipherFailure::Allocation) => return Some(BifRet::err(BifErr::SystemLimit)),
                Err(_) => return None,
            }
        }
    };
    let Ok(w) = direct_out.alloc_on_heap(&mut env.ctx.heap) else {
        return Some(BifRet::err(BifErr::SystemLimit));
    };
    Some(BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w)))
}

fn cbif_ng_crypto_one_time_nif_5<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if let Some(ret) = try_ng_crypto_one_time_nif_5_fast(env, args) {
        return ret;
    }
    impl_ng_crypto_one_time_nif(env, args)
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
        reentrant: None,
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
    let encrypt = match enc_v.raw(BIF_RAW).as_atom() {
        Some(ATOM_TRUE | ATOM_UNDEFINED) => true,
        Some(ATOM_FALSE) => false,
        _ => return None,
    };
    let cipher_atom = cipher_v.raw(BIF_RAW).as_atom()?;
    let out = {
        let read = env.turn_read();
        let key_view = read_binary(&read, read.brand(key_v.raw(BIF_RAW)))?;
        let iv_view = read_binary(&read, read.brand(iv_v.raw(BIF_RAW)))?;
        let data_view = read_binary(&read, read.brand(data_v.raw(BIF_RAW)))?;
        let aad_view = read_binary(&read, read.brand(aad_v.raw(BIF_RAW)))?;
        let key = key_view.as_slice();
        let iv = iv_view.as_slice();
        let data = data_view.as_slice();
        let aad = aad_view.as_slice();
        let (tag_len_opt, tag_view) = if encrypt {
            let n = tag_v.raw(BIF_RAW).as_small()?;
            let len = u32::try_from(n).ok()? as usize;
            (Some(len), None)
        } else {
            let tv = read_binary(&read, read.brand(tag_v.raw(BIF_RAW)))?;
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
                .resolve_aead(env.meta.atoms, cipher_atom, key.len())
        })?;
        match aead_run_direct(algo, key, iv, data, aad, &tag) {
            Ok(out) => out,
            Err(CipherFailure::Allocation) => return Some(BifRet::err(BifErr::SystemLimit)),
            Err(_) => return None,
        }
    };
    match out {
        AeadDirectOutput::Encrypted { ciphertext, tag } => {
            let (Ok(ct_w), Ok(tg_w)) = (
                ciphertext.alloc_on_heap(&mut env.ctx.heap),
                tag.alloc_on_heap(&mut env.ctx.heap),
            ) else {
                return Some(BifRet::err(BifErr::SystemLimit));
            };
            let tup = alloc_tuple2_on_heap(&mut env.ctx.heap, ct_w, tg_w);
            Some(BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup)))
        }
        AeadDirectOutput::Plain(plain) => {
            let Ok(w) = plain.alloc_on_heap(&mut env.ctx.heap) else {
                return Some(BifRet::err(BifErr::SystemLimit));
            };
            Some(BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w)))
        }
        AeadDirectOutput::AuthenticationFailed => Some(BifRet::ok(
            BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_ERROR)),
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
    impl_aead_cipher_nif_7(env, args)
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
        reentrant: None,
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
    let id = read_cold_handle_in_heap(&env.ctx.heap, state_v.raw(BIF_RAW))?;
    if id.kind != ColdKind::Resource {
        return None;
    }
    let out = {
        let read = env.turn_read();
        let iv_view = read_binary(&read, read.brand(iv_v.raw(BIF_RAW)))?;
        let data_view = read_binary(&read, read.brand(data_v.raw(BIF_RAW)))?;
        let aad_view = read_binary(&read, read.brand(aad_v.raw(BIF_RAW)))?;
        let data = data_view.as_slice();
        if data.len() > i32::MAX as usize {
            return None;
        }
        env.meta.resources.with_resource::<CoreAeadRes, _>(
            id.slot_idx,
            id.generation,
            |res| {
                let state = &res.state;
                let split = if state.encrypt {
                    None
                } else {
                    Some(data.len().checked_sub(state.tag_len)?)
                };
                match state.run_appended_direct(
                    iv_view.as_slice(),
                    data,
                    aad_view.as_slice(),
                    split,
                ) {
                    Ok(out) => Some(Ok(out)),
                    Err(CipherFailure::Allocation) => Some(Err(())),
                    Err(_) => None,
                }
            },
        )??
    };
    let Ok(out) = out else {
        return Some(BifRet::err(BifErr::SystemLimit));
    };
    match out {
        AeadAppendedDirectOutput::Bytes(bytes) => {
            let Ok(w) = bytes.alloc_on_heap(&mut env.ctx.heap) else {
                return Some(BifRet::err(BifErr::SystemLimit));
            };
            Some(BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w)))
        }
        AeadAppendedDirectOutput::AuthenticationFailed => Some(BifRet::ok(
            BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_ERROR)),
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
    impl_aead_cipher_nif_4(env, args)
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
        reentrant: None,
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
// A dirty CPU job that parks its caller, so it runs only through synchronized dispatch.
inventory::submit! {
    dreamvm_core_bif::CoreBifParksCaller {
        module: "crypto",
        function: "rsa_generate_key_nif",
        arity: 2,
    }
}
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
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::{AtomTable, HDR_HEAP_BIN, HDR_REFC_BIN, HDR_SUBTAG_MASK, TAG_BOXED};

    #[test]
    fn direct_aead_and_one_time_cipher_fast_paths_roundtrip_heap_refc_and_sub_bins() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let resources = SharedColdResourceTable::new();
        let mut owner = RegionOwner::with_capacity(1 << 16, 1024);

        let (_, ov) = owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv {
                    ctx,
                    meta: dreamvm_core_bif::CoreBifMeta {
                        raise_term: dreamvm_core_bif::yielding::raise_bif_term,
                        self_pid: RawWord::nil(),
                        atoms: &atoms,
                        ets: &ets,
                        resources: &resources,
                        persistent_terms: None,
                        regex_cache: None,
                        extensions: None,
                        is_dev_leaf: false,
                        schedulers: 1,
                        sandbox_surface: dreamvm_core_bif::SandboxSurface::TrustedNode,
                        bif_visibility: &dreamvm_core_bif::TRUSTED_BIF_VISIBILITY_MASK,
                    },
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
                        BifVal::from_raw_unchecked_call(BIF_RAW, cipher_aes_gcm),
                        BifVal::from_raw_unchecked_call(BIF_RAW, k_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, pt_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, aad_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(16)),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_TRUE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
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
                        BifVal::from_raw_unchecked_call(BIF_RAW, cipher_aes_gcm),
                        BifVal::from_raw_unchecked_call(BIF_RAW, k_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, ct_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, aad_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, tg_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_FALSE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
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
                        BifVal::from_raw_unchecked_call(BIF_RAW, cipher_aes_gcm),
                        BifVal::from_raw_unchecked_call(BIF_RAW, k_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, ct_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, aad_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, bad_tg),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_FALSE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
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
                        BifVal::from_raw_unchecked_call(BIF_RAW, cipher_chacha),
                        BifVal::from_raw_unchecked_call(BIF_RAW, k32_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, sub_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, aad_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(16)),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_TRUE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
                let btup = env.ctx.heap.object_tail(enc_big, TAG_TUPLE).unwrap();
                let (bct_w, btg_w) = (btup[1], btup[2]);
                assert_eq!(
                    env.ctx.heap.object_tail(bct_w, TAG_BOXED).unwrap()[0].0 & HDR_SUBTAG_MASK,
                    HDR_REFC_BIN
                );
                let bdec_w = cbif_aead_cipher_nif_7(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, cipher_chacha),
                        BifVal::from_raw_unchecked_call(BIF_RAW, k32_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, bct_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, aad_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, btg_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_FALSE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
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
                        BifVal::from_raw_unchecked_call(BIF_RAW, cipher_ctr),
                        BifVal::from_raw_unchecked_call(BIF_RAW, k32_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv16_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, sub_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_TRUE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
                let ctr_pt = cbif_ng_crypto_one_time_nif_5(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, cipher_ctr),
                        BifVal::from_raw_unchecked_call(BIF_RAW, k32_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv16_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, ctr_ct),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_FALSE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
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
                            BifVal::from_raw_unchecked_call(BIF_RAW, cipher_aes256_gcm),
                            BifVal::from_raw_unchecked_call(BIF_RAW, k_dyn),
                            BifVal::from_raw_unchecked_call(BIF_RAW, iv_w),
                            BifVal::from_raw_unchecked_call(BIF_RAW, pt_w),
                            BifVal::from_raw_unchecked_call(BIF_RAW, aad_w),
                            BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(16)),
                            BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_TRUE)),
                        ],
                    )
                    .into_result()
                    .unwrap()
                    .raw(dreamvm_core_bif::BIF_RAW);
                    let et = env.ctx.heap.object_tail(enc, TAG_TUPLE).unwrap();
                    let (c_w, t_w) = (et[1], et[2]);
                    let dec = cbif_aead_cipher_nif_7(
                        &mut env,
                        &[
                            BifVal::from_raw_unchecked_call(BIF_RAW, cipher_aes256_gcm),
                            BifVal::from_raw_unchecked_call(BIF_RAW, k_dyn),
                            BifVal::from_raw_unchecked_call(BIF_RAW, iv_w),
                            BifVal::from_raw_unchecked_call(BIF_RAW, c_w),
                            BifVal::from_raw_unchecked_call(BIF_RAW, aad_w),
                            BifVal::from_raw_unchecked_call(BIF_RAW, t_w),
                            BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_FALSE)),
                        ],
                    )
                    .into_result()
                    .unwrap()
                    .raw(dreamvm_core_bif::BIF_RAW);
                    let read = env.turn_read();
                    assert_eq!(
                        read_binary(&read, read.brand(dec)).unwrap().as_slice(),
                        small_pt
                    );
                }

                let enc_state = cbif_aead_cipher_init_nif_4(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, cipher_aes256_gcm),
                        BifVal::from_raw_unchecked_call(BIF_RAW, k32_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(16)),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_TRUE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
                let dec_state = cbif_aead_cipher_init_nif_4(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, cipher_aes256_gcm),
                        BifVal::from_raw_unchecked_call(BIF_RAW, k32_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(16)),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_FALSE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
                let tls_sealed = cbif_aead_cipher_nif_4(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, enc_state),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, sub_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, aad_w),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
                let tls_opened = cbif_aead_cipher_nif_4(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, dec_state),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, tls_sealed),
                        BifVal::from_raw_unchecked_call(BIF_RAW, aad_w),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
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
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(chacha_id_in_1)),
                        BifVal::from_raw_unchecked_call(BIF_RAW, key_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, pt_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, aad_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(16)),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_TRUE)),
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
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(aes_id_in_2)),
                        BifVal::from_raw_unchecked_call(BIF_RAW, key_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, pt_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, aad_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(16)),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_TRUE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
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
                        p.alloc_on_heap(&mut env.ctx.heap).unwrap()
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
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(aes_id_in_2)),
                        BifVal::from_raw_unchecked_call(BIF_RAW, key_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, ct_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, aad_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, bad_tag_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_FALSE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
                assert_eq!(auth_fail.as_atom(), Some(atoms.intern("error")));
            })
            .unwrap();
    }

    #[test]
    fn crypto_nif_errors_include_c_location_and_arg_num_map() {
        use dreamvm_core_bif::RegionOwnerBifExt as _;
        use dreamvm_core_bif::yielding::{BifColdOutcome, take_pending_cold_outcome};
        use dreamvm_core_heap::binary::alloc_binary_raw;
        use dreamvm_core_heap::ets::EtsRegistry;
        use dreamvm_core_heap::flatmap::flatmap_or_hamt_get_in_heap;
        use dreamvm_core_heap::region::RegionOwner;
        use dreamvm_core_word::{AtomTable, TAG_TUPLE};

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(4096, 256);

        let _ = take_pending_cold_outcome();
        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let bad_algo = RawWord::atom(atoms.intern("blake3"));
                let data_w = alloc_binary_raw(&mut env.ctx.heap, b"abc");
                let ret = cbif_hash_nif_2(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, bad_algo),
                        BifVal::from_raw_unchecked_call(BIF_RAW, data_w),
                    ],
                );
                assert!(ret.is_cold_outcome());
                let Some(outcome) = take_pending_cold_outcome() else {
                    panic!("expected cold exception outcome");
                };
                let BifColdOutcome::Exception {
                    reason_raw,
                    is_nif_error,
                    ..
                } = *outcome
                else {
                    panic!("expected Exception outcome");
                };
                assert!(is_nif_error);
                let tup = env.ctx.heap.object_tail(reason_raw, TAG_TUPLE).unwrap();
                assert_eq!(tup.len(), 4);
                assert_eq!(tup[1], RawWord::atom(atoms.intern("badarg")));
                let meta_w = tup[2];
                let k_file = RawWord::atom(atoms.intern("c_file_name"));
                let k_line = RawWord::atom(atoms.intern("c_file_line_num"));
                let k_arg = RawWord::atom(atoms.intern("c_function_arg_num"));
                assert!(
                    flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, meta_w, k_file).is_ok(),
                    "error meta must be a map with c_file_name"
                );
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, meta_w, k_line),
                    Ok(RawWord::small(111))
                );
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, meta_w, k_arg),
                    Ok(RawWord::small(0))
                );

                // Verify pbkdf2_hmac_nif preserves 0-indexed argument attribution (iter = arg 3).
                let sha256_atom = RawWord::atom(atoms.intern("sha256"));
                let pw_w = alloc_binary_raw(&mut env.ctx.heap, b"pw");
                let salt_w = alloc_binary_raw(&mut env.ctx.heap, b"salt");
                let ret_pbkdf2 = cbif_pbkdf2_hmac_nif_5(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, sha256_atom),
                        BifVal::from_raw_unchecked_call(BIF_RAW, pw_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, salt_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(0)),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(16)),
                    ],
                );
                assert!(ret_pbkdf2.is_cold_outcome());
                let BifColdOutcome::Exception {
                    reason_raw: pbkdf2_reason,
                    ..
                } = *take_pending_cold_outcome().expect("pbkdf2 cold outcome")
                else {
                    panic!("expected pbkdf2 Exception");
                };
                let ptup = env.ctx.heap.object_tail(pbkdf2_reason, TAG_TUPLE).unwrap();
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, ptup[2], k_arg),
                    Ok(RawWord::small(3))
                );

                // Verify ecdh_compute_key_nif preserves 0-indexed argument attribution (Curve = arg 1).
                let other_w = alloc_binary_raw(&mut env.ctx.heap, &[1u8; 32]);
                let my_w = alloc_binary_raw(&mut env.ctx.heap, &[2u8; 32]);
                let bad_curve = env
                    .alloc_tuple(&[RawWord::atom(atoms.intern("bad_curve"))])
                    .unwrap();
                let ret_ecdh = cbif_ecdh_compute_key_nif_3(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, other_w),
                        BifVal::from_raw_unchecked_call(BIF_RAW, bad_curve),
                        BifVal::from_raw_unchecked_call(BIF_RAW, my_w),
                    ],
                );
                assert!(ret_ecdh.is_cold_outcome());
                let BifColdOutcome::Exception {
                    reason_raw: ecdh_reason,
                    ..
                } = *take_pending_cold_outcome().expect("ecdh cold outcome")
                else {
                    panic!("expected ecdh Exception");
                };
                let etup = env.ctx.heap.object_tail(ecdh_reason, TAG_TUPLE).unwrap();
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, etup[2], k_arg),
                    Ok(RawWord::small(1))
                );
            })
            .unwrap();
    }

    #[test]
    fn ng_crypto_init_undefined_decrypts_while_reporting_encrypt_true() {
        use dreamvm_core_bif::RegionOwnerBifExt as _;
        use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary};
        use dreamvm_core_heap::ets::EtsRegistry;
        use dreamvm_core_heap::flatmap::flatmap_or_hamt_get_in_heap;
        use dreamvm_core_heap::region::RegionOwner;
        use dreamvm_core_word::{ATOM_FALSE, ATOM_TRUE, ATOM_UNDEFINED, AtomTable};

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(8192, 256);

        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let cipher = RawWord::atom(atoms.intern("aes_128_cbc"));
                let key = alloc_binary_raw(&mut env.ctx.heap, &[0u8; 16]);
                let iv = alloc_binary_raw(&mut env.ctx.heap, &[0u8; 16]);
                let data = alloc_binary_raw(&mut env.ctx.heap, &[0u8; 16]);

                let st_false = cbif_ng_crypto_init_nif_4(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, cipher),
                        BifVal::from_raw_unchecked_call(BIF_RAW, key),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_FALSE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
                let dec_expected = cbif_ng_crypto_update_nif_2(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, st_false),
                        BifVal::from_raw_unchecked_call(BIF_RAW, data),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);

                let st_undef = cbif_ng_crypto_init_nif_4(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, cipher),
                        BifVal::from_raw_unchecked_call(BIF_RAW, key),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_UNDEFINED)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
                let info = cbif_ng_crypto_get_data_nif_1(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, st_undef)],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
                let k_enc = RawWord::atom(atoms.intern("encrypt"));
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, info, k_enc),
                    Ok(RawWord::atom(ATOM_TRUE)),
                    "OTP crypto_get_data reports encrypt => true for undefined"
                );

                let undef_out = cbif_ng_crypto_update_nif_2(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, st_undef),
                        BifVal::from_raw_unchecked_call(BIF_RAW, data),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
                {
                    let read = env.turn_read();
                    assert_eq!(
                        read_binary(&read, read.brand(undef_out))
                            .unwrap()
                            .as_slice(),
                        read_binary(&read, read.brand(dec_expected))
                            .unwrap()
                            .as_slice()
                    );
                }

                // Resetting direction with a concrete boolean updates metadata to `false`.
                let empty_bin = alloc_binary_raw(&mut env.ctx.heap, &[]);
                let _ = cbif_ng_crypto_init_nif_4(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, st_undef),
                        BifVal::from_raw_unchecked_call(BIF_RAW, empty_bin),
                        BifVal::from_raw_unchecked_call(BIF_RAW, empty_bin),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_FALSE)),
                    ],
                )
                .into_result()
                .unwrap();
                let info_after_reset = cbif_ng_crypto_get_data_nif_1(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, st_undef)],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, info_after_reset, k_enc),
                    Ok(RawWord::atom(ATOM_FALSE))
                );

                // Property-list form `[{encrypt, undefined}]` behaves identically.
                let opt_pair =
                    alloc_tuple2_on_heap(&mut env.ctx.heap, k_enc, RawWord::atom(ATOM_UNDEFINED));
                let opt_list = env.ctx.heap.alloc_cons(opt_pair, RawWord::nil());
                let st_prop_undef = cbif_ng_crypto_init_nif_4(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, cipher),
                        BifVal::from_raw_unchecked_call(BIF_RAW, key),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv),
                        BifVal::from_raw_unchecked_call(BIF_RAW, opt_list),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
                let info_prop = cbif_ng_crypto_get_data_nif_1(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, st_prop_undef)],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, info_prop, k_enc),
                    Ok(RawWord::atom(ATOM_TRUE))
                );
            })
            .unwrap();
    }

    #[test]
    fn ng_crypto_update_does_not_commit_state_when_binary_publication_fails() {
        use std::sync::Arc;

        use dreamvm_core_bif::RegionOwnerBifExt as _;
        use dreamvm_core_heap::binary::alloc_binary_raw;
        use dreamvm_core_heap::ets::EtsRegistry;
        use dreamvm_core_heap::flatmap::flatmap_or_hamt_get_in_heap;
        use dreamvm_core_heap::quota::{
            IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota,
        };
        use dreamvm_core_heap::region::RegionOwner;
        use dreamvm_core_word::{ATOM_TRUE, AtomTable};

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(8192, 256);

        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let cipher = RawWord::atom(atoms.intern("aes_128_cbc"));
                let key = alloc_binary_raw(&mut env.ctx.heap, &[0x11u8; 16]);
                let iv = alloc_binary_raw(&mut env.ctx.heap, &[0x22u8; 16]);
                let payload = alloc_binary_raw(&mut env.ctx.heap, &[0x33u8; 128]);
                let st = cbif_ng_crypto_init_nif_4(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, cipher),
                        BifVal::from_raw_unchecked_call(BIF_RAW, key),
                        BifVal::from_raw_unchecked_call(BIF_RAW, iv),
                        BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(ATOM_TRUE)),
                    ],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);

                let tight = Arc::new(IsolateQuotaAccount::new(IsolateMemoryQuota {
                    max_binary_bytes: 32,
                    ..IsolateMemoryQuota::default()
                }));
                let err = with_isolate_quota(Some(&tight), || {
                    cbif_ng_crypto_update_nif_2(
                        &mut env,
                        &[
                            BifVal::from_raw_unchecked_call(BIF_RAW, st),
                            BifVal::from_raw_unchecked_call(BIF_RAW, payload),
                        ],
                    )
                    .into_result()
                });
                assert_eq!(err, Err(BifErr::SystemLimit));

                let info = cbif_ng_crypto_get_data_nif_1(
                    &mut env,
                    &[BifVal::from_raw_unchecked_call(BIF_RAW, st)],
                )
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
                let k_size = RawWord::atom(atoms.intern("size"));
                assert_eq!(
                    flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, info, k_size),
                    Ok(RawWord::small(0))
                );
            })
            .unwrap();
    }

    /// The zero-copy result owners publish through the same quota-checked path as the
    /// ordinary owner: a result over the isolate's binary quota is `system_limit`.
    #[test]
    fn direct_result_owners_honor_the_binary_quota() {
        use dreamvm_core_bif::RegionOwnerBifExt as _;
        use dreamvm_core_heap::binary::alloc_binary_raw;
        use dreamvm_core_heap::ets::EtsRegistry;
        use dreamvm_core_heap::quota::{
            IsolateMemoryQuota, IsolateQuotaAccount, IsolateQuotaAuditEvent, with_isolate_quota,
        };
        use dreamvm_core_heap::region::RegionOwner;
        use dreamvm_core_word::{ATOM_TRUE, AtomTable};

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(8192, 256);
        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let key = alloc_binary_raw(&mut env.ctx.heap, &[0x11u8; 16]);
                let iv = alloc_binary_raw(&mut env.ctx.heap, &[0x22u8; 12]);
                let payload = alloc_binary_raw(&mut env.ctx.heap, &[0x33u8; 128]);
                let aad = alloc_binary_raw(&mut env.ctx.heap, b"aad");
                let ctr = RawWord::atom(atoms.intern("aes_128_ctr"));
                let gcm = RawWord::atom(atoms.intern("aes_128_gcm"));
                let ctr_iv = alloc_binary_raw(&mut env.ctx.heap, &[0x22u8; 16]);
                let tight = std::sync::Arc::new(IsolateQuotaAccount::new(IsolateMemoryQuota {
                    max_binary_bytes: 32,
                    ..IsolateMemoryQuota::default()
                }));
                fn call<'call>(
                    env: &mut CoreBifEnv<'_, 'call, '_>,
                    nif: for<'a> fn(&mut CoreBifEnv<'_, 'a, '_>, &[BifVal<'a>]) -> BifRet<'a>,
                    args: &[RawWord],
                ) -> Result<(), BifErr> {
                    let args: Vec<BifVal<'call>> = args
                        .iter()
                        .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, *w))
                        .collect();
                    nif(env, &args).into_result().map(|_| ())
                }
                let t = RawWord::atom(ATOM_TRUE);
                let one_time_args = [ctr, key, ctr_iv, payload, t];
                let aead_args = [gcm, key, iv, payload, aad, RawWord::small(16), t];
                let one_time = |env: &mut CoreBifEnv<'_, '_, '_>| {
                    call(env, cbif_ng_crypto_one_time_nif_5, &one_time_args)
                };
                let aead = |env: &mut CoreBifEnv<'_, '_, '_>| {
                    call(env, cbif_aead_cipher_nif_7, &aead_args)
                };
                // Controls: without a quota both owners publish.
                assert_eq!(one_time(&mut env), Ok(()));
                assert_eq!(aead(&mut env), Ok(()));
                // Under a tight quota the 128-byte results are refused.
                with_isolate_quota(Some(&tight), || {
                    assert_eq!(one_time(&mut env), Err(BifErr::SystemLimit));
                    assert_eq!(aead(&mut env), Err(BifErr::SystemLimit));
                });
                // A refusal inside a direct fast path is final: the helper answers
                // `system_limit` itself, recording one refusal, instead of declining
                // and letting the untracked ordinary path run the cipher and refuse again.
                let state_args = |enc: bool| {
                    [
                        gcm,
                        key,
                        RawWord::small(16),
                        RawWord::atom(if enc { ATOM_TRUE } else { ATOM_FALSE }),
                    ]
                };
                let state = {
                    let args: Vec<BifVal<'_>> = state_args(true)
                        .iter()
                        .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, *w))
                        .collect();
                    cbif_aead_cipher_init_nif_4(&mut env, &args)
                        .into_result()
                        .unwrap()
                        .raw(dreamvm_core_bif::BIF_RAW)
                };
                type Fast =
                    for<'a> fn(&mut CoreBifEnv<'_, 'a, '_>, &[BifVal<'a>]) -> Option<BifRet<'a>>;
                let fast_paths: [(Fast, Vec<RawWord>); 3] = [
                    (try_ng_crypto_one_time_nif_5_fast, one_time_args.to_vec()),
                    (try_aead_cipher_nif_7_fast, aead_args.to_vec()),
                    (try_aead_cipher_nif_4_fast, vec![state, iv, payload, aad]),
                ];
                for (fast, args) in fast_paths {
                    let refusals = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                    let counted = std::sync::Arc::clone(&refusals);
                    let counting = IsolateQuotaAccount::new(IsolateMemoryQuota {
                        max_binary_bytes: 32,
                        ..IsolateMemoryQuota::default()
                    });
                    counting.set_audit_hook(Some(std::sync::Arc::new(move |event| {
                        if matches!(event, IsolateQuotaAuditEvent::MemoryHardRefusal { .. }) {
                            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                    })));
                    let args: Vec<BifVal<'_>> = args
                        .iter()
                        .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, *w))
                        .collect();
                    let ret = with_isolate_quota(Some(&counting), || fast(&mut env, &args));
                    assert_eq!(
                        ret.map(|r| r.into_result().map(|_| ())),
                        Some(Err(BifErr::SystemLimit))
                    );
                    assert_eq!(refusals.load(std::sync::atomic::Ordering::SeqCst), 1);
                }
                // A result that fits is charged once: 192 bytes of headroom hold a
                // 128-byte result (the output is admitted before it is allocated and
                // moves into the heap without a second charge).
                for run in [&one_time as &dyn Fn(&mut _) -> _, &aead] {
                    let roomy = std::sync::Arc::new(IsolateQuotaAccount::new(IsolateMemoryQuota {
                        max_binary_bytes: 192,
                        ..IsolateMemoryQuota::default()
                    }));
                    with_isolate_quota(Some(&roomy), || {
                        assert_eq!(run(&mut env), Ok(()));
                    });
                }
            })
            .unwrap();
    }

    #[test]
    fn ng_crypto_update_length_limit_uses_line_748() {
        assert!(check_update_input_len(i32::MAX as usize).is_ok());
        assert_eq!(
            check_update_input_len(i32::MAX as usize + 1),
            Err(api_badarg(748, 1, "too long data"))
        );
    }
}

#[cfg(test)]
mod bif_contract_tests {
    use super::*;
    use dreamvm_core_bif::RegionOwnerBifExt as _;
    use dreamvm_core_bif::yielding::take_pending_cold_outcome;
    use dreamvm_core_heap::binary::alloc_binary_raw;
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_heap::flatmap::flatmap_or_hamt_get_in_heap;
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::AtomTable;

    /// Runs `body` against a fresh environment.
    fn with_env(body: impl FnOnce(&mut CoreBifEnv<'_, '_, '_>, &AtomTable)) {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(8192, 256);
        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                body(&mut env, &atoms);
            })
            .unwrap();
    }

    /// `crypto:crypto_init(Cipher, Key, IV, [{encrypt, Encrypt}, {padding, Padding}])`.
    fn init(
        env: &mut CoreBifEnv<'_, '_, '_>,
        atoms: &AtomTable,
        cipher: &str,
        encrypt: bool,
        padding: &str,
    ) -> RawWord {
        let key = alloc_binary_raw(&mut env.ctx.heap, &[0x11; 16]);
        let iv = alloc_binary_raw(&mut env.ctx.heap, &[0x22; 16]);
        let mut options = RawWord::nil();
        for (name, value) in [
            ("padding", RawWord::atom(atoms.intern(padding))),
            (
                "encrypt",
                RawWord::atom(if encrypt { ATOM_TRUE } else { ATOM_FALSE }),
            ),
        ] {
            let pair =
                alloc_tuple2_on_heap(&mut env.ctx.heap, RawWord::atom(atoms.intern(name)), value);
            options = env.ctx.heap.alloc_cons(pair, options);
        }
        cbif_ng_crypto_init_nif_4(
            env,
            &[
                BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::atom(atoms.intern(cipher))),
                BifVal::from_raw_unchecked_call(BIF_RAW, key),
                BifVal::from_raw_unchecked_call(BIF_RAW, iv),
                BifVal::from_raw_unchecked_call(BIF_RAW, options),
            ],
        )
        .into_result()
        .unwrap()
        .raw(dreamvm_core_bif::BIF_RAW)
    }

    fn update(env: &mut CoreBifEnv<'_, '_, '_>, state: RawWord, bytes: &[u8]) {
        let data = alloc_binary_raw(&mut env.ctx.heap, bytes);
        cbif_ng_crypto_update_nif_2(
            env,
            &[
                BifVal::from_raw_unchecked_call(BIF_RAW, state),
                BifVal::from_raw_unchecked_call(BIF_RAW, data),
            ],
        )
        .into_result()
        .unwrap();
    }

    /// Finalizes `state`; `true` when the BIF raised an exception.
    fn finalize_raises(env: &mut CoreBifEnv<'_, '_, '_>, state: RawWord) -> bool {
        let ret =
            cbif_ng_crypto_final_nif_1(env, &[BifVal::from_raw_unchecked_call(BIF_RAW, state)]);
        let raised = ret.is_cold_outcome();
        if raised {
            take_pending_cold_outcome().expect("pending exception");
        }
        raised
    }

    fn metadata(
        env: &mut CoreBifEnv<'_, '_, '_>,
        atoms: &AtomTable,
        state: RawWord,
        key: &str,
    ) -> RawWord {
        let info =
            cbif_ng_crypto_get_data_nif_1(env, &[BifVal::from_raw_unchecked_call(BIF_RAW, state)])
                .into_result()
                .unwrap()
                .raw(dreamvm_core_bif::BIF_RAW);
        flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, info, RawWord::atom(atoms.intern(key)))
            .unwrap()
    }

    /// The pinned OTP reports `padding_size` after finalization as: encrypt
    /// sets it (a stream cipher's block size is 1, so PKCS padding is 1),
    /// decrypt leaves its initial -1.
    #[test]
    fn stream_cipher_final_reports_otp_padding_size() {
        with_env(|env, atoms| {
            for (encrypt, padding, expected) in [
                (true, "undefined", 0),
                (true, "none", 0),
                (true, "pkcs_padding", 1),
                (true, "zero", 0),
                (true, "random", 0),
                (false, "undefined", -1),
                (false, "pkcs_padding", -1),
                (false, "zero", -1),
            ] {
                let state = init(env, atoms, "aes_128_ctr", encrypt, padding);
                update(env, state, b"abc");
                assert!(!finalize_raises(env, state));
                assert_eq!(
                    metadata(env, atoms, state, "padding_size"),
                    RawWord::small(expected),
                    "encrypt={encrypt} padding={padding}"
                );
            }
        });
    }

    /// OTP stores `padding_size` before the provider call, so it is visible
    /// through `crypto_get_data/1` even when finalization raises.
    #[test]
    fn failed_final_keeps_padding_metadata() {
        with_env(|env, atoms| {
            let state = init(env, atoms, "aes_128_cbc", true, "none");
            update(env, state, b"x");
            assert!(finalize_raises(env, state), "unfilled last block");
            assert_eq!(
                metadata(env, atoms, state, "padding_size"),
                RawWord::small(15)
            );
            assert_eq!(metadata(env, atoms, state, "size"), RawWord::small(1));

            let state = init(env, atoms, "aes_128_cbc", false, "none");
            update(env, state, b"x");
            assert!(finalize_raises(env, state), "unfilled last block");
            assert_eq!(
                metadata(env, atoms, state, "padding_size"),
                RawWord::small(-1),
                "decrypt never assigns it"
            );
        });
    }

    fn small_quota() -> std::sync::Arc<dreamvm_core_heap::quota::IsolateQuotaAccount> {
        use dreamvm_core_heap::quota::{IsolateMemoryQuota, IsolateQuotaAccount};
        IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_binary_bytes: 1024,
            ..IsolateMemoryQuota::default()
        })
    }

    fn call<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        f: fn(&mut CoreBifEnv<'_, 'call, '_>, &[BifVal<'call>]) -> BifRet<'call>,
        args: &[RawWord],
    ) -> Result<RawWord, BifErr> {
        let args: Vec<_> = args
            .iter()
            .map(|&w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
            .collect();
        f(env, &args)
            .into_result()
            .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
    }

    /// An XOF read the isolate would refuse to publish is refused before any
    /// output is generated, so no generation work is charged for it.
    #[test]
    fn xof_final_refuses_an_unpublishable_length_before_generating() {
        with_env(|env, atoms| {
            let shake = RawWord::atom(atoms.intern("shake128"));
            let state = call(env, cbif_hash_init_nif_1, &[shake]).unwrap();
            let refused =
                dreamvm_core_heap::quota::with_isolate_quota(Some(&small_quota()), || {
                    call(
                        env,
                        cbif_hash_final_xof_nif_2,
                        &[state, RawWord::small(8 * 4096)],
                    )
                });
            assert_eq!(refused, Err(BifErr::SystemLimit));
            assert_eq!(env.ctx.extra_reds, 0, "output was generated first");

            let admitted = call(
                env,
                cbif_hash_final_xof_nif_2,
                &[state, RawWord::small(8 * 4096)],
            );
            assert!(admitted.is_ok());
        });
    }

    /// An XOF read over the slicing threshold yields instead of generating its
    /// whole output in the call, bills each slice for the bytes it produced, and
    /// publishes the bytes a direct read of the same state yields.
    #[test]
    fn large_xof_read_runs_in_slices_and_matches_a_direct_read() {
        use dreamvm_core_bif::yielding::{BifColdOutcome, CoreYieldStep};

        with_env(|env, atoms| {
            let shake = RawWord::atom(atoms.intern("shake256"));
            let data = alloc_binary_raw(&mut env.ctx.heap, b"xof input");
            let state = call(env, cbif_hash_init_nif_1, &[shake]).unwrap();
            let state = call(env, cbif_hash_update_nif_2, &[state, data]).unwrap();
            let out_len = 3 * XOF_SLICE_THRESHOLD + 5;
            let bits = RawWord::small(8 * out_len as i64);

            let mut expected = vec![0u8; out_len];
            {
                use sha3::digest::{ExtendableOutput, Update, XofReader};
                let mut h = sha3::Shake256::default();
                h.update(b"xof input");
                h.finalize_xof().read(&mut expected);
            }

            let args = [state, bits].map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
            let ret = cbif_hash_final_xof_nif_2(env, &args);
            assert!(ret.is_cold_outcome(), "a long read yields");
            let Some(BifColdOutcome::Yield { work, roots }) =
                take_pending_cold_outcome().map(|outcome| *outcome)
            else {
                panic!("expected a yield");
            };
            let mut parked: ParkedUpdate = (work, roots);
            assert_eq!(env.ctx.extra_reds, 0, "the call itself generated nothing");
            let mut slices = 0;
            let output = loop {
                slices += 1;
                match run_slice(env, atoms, &mut parked, 1000) {
                    CoreYieldStep::BudgetExhausted { reductions } => assert_eq!(reductions, 1000),
                    CoreYieldStep::Complete { result, .. } => break bytes_of(env, result),
                    _ => panic!("a read only pauses or completes"),
                }
            };
            assert_eq!(slices, out_len.div_ceil(1000 * XOF_BYTES_PER_REDUCTION));
            assert!(
                output == expected,
                "sliced output differs from a direct read"
            );

            // At the threshold the read stays in the call and is billed there.
            let bits = RawWord::small(8 * XOF_SLICE_THRESHOLD as i64);
            let args = [state, bits].map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
            let ret = cbif_hash_final_xof_nif_2(env, &args);
            assert!(!ret.is_cold_outcome());
            assert_eq!(
                env.ctx.extra_reds as usize,
                XOF_SLICE_THRESHOLD / XOF_BYTES_PER_REDUCTION
            );
        });
    }

    /// Random bytes and PBKDF2 output apply the absolute binary cap and the
    /// isolate quota to the requested length up front: a refused request never
    /// draws from the generator or admits the derivation.
    #[test]
    fn rand_and_pbkdf2_refuse_unpublishable_lengths() {
        use std::cell::Cell;
        with_env(|env, atoms| {
            let over_cap = (MAX_BINARY_BYTES + 1) as i64;
            let sha = RawWord::atom(atoms.intern("sha"));
            let password = alloc_binary_raw(&mut env.ctx.heap, b"password");
            let salt = alloc_binary_raw(&mut env.ctx.heap, b"salt");
            let fills = Cell::new(0_u32);
            let rand = |env: &mut CoreBifEnv<'_, '_, '_>, len: i64| {
                let args = [BifVal::from_raw_unchecked_call(
                    BIF_RAW,
                    RawWord::small(len),
                )];
                strong_rand_bytes(env, &args, |bytes| {
                    fills.set(fills.get() + 1);
                    bytes.fill(7);
                    Ok(())
                })
                .into_result()
                .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
            };
            // `Ok` holds whether OTP would run the request without a dirty scheduler.
            let pbkdf2 = |env: &mut CoreBifEnv<'_, '_, '_>, len: i64| {
                let args = [sha, password, salt, RawWord::small(1), RawWord::small(len)]
                    .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
                match pbkdf2_job(env, &args) {
                    Ok((_, direct)) => Ok(direct),
                    Err(refused) => Err(refused
                        .into_result()
                        .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
                        .unwrap_err()),
                }
            };

            assert_eq!(rand(env, over_cap), Err(BifErr::SystemLimit));
            assert_eq!(pbkdf2(env, over_cap), Err(BifErr::SystemLimit));

            let quota = small_quota();
            dreamvm_core_heap::quota::with_isolate_quota(Some(&quota), || {
                assert_eq!(rand(env, 4096), Err(BifErr::SystemLimit));
                assert_eq!(pbkdf2(env, 4096), Err(BifErr::SystemLimit));
            });
            assert_eq!(fills.get(), 0, "a refused request ran its generator");

            // The same calls admit a request that fits.
            dreamvm_core_heap::quota::with_isolate_quota(Some(&quota), || {
                assert!(rand(env, 16).is_ok());
                assert_eq!(pbkdf2(env, 20), Ok(true));
            });
            assert_eq!(fills.get(), 1);
        });
    }

    /// `crypto:crypto_update/2` over `bytes`: the output, or the error it raised.
    fn update_output(
        env: &mut CoreBifEnv<'_, '_, '_>,
        state: RawWord,
        bytes: &[u8],
    ) -> Result<Vec<u8>, BifErr> {
        let data = alloc_binary_raw(&mut env.ctx.heap, bytes);
        let ret = call(env, cbif_ng_crypto_update_nif_2, &[state, data])?;
        Ok(bytes_of(env, ret))
    }

    fn final_output(env: &mut CoreBifEnv<'_, '_, '_>, state: RawWord) -> Vec<u8> {
        let ret = call(env, cbif_ng_crypto_final_nif_1, &[state]).unwrap();
        bytes_of(env, ret)
    }

    type ParkedUpdate = (
        Box<dyn dreamvm_core_bif::yielding::CoreYieldingBif>,
        dreamvm_core_heap::ProcWordVec,
    );

    /// Starts `crypto:crypto_update/2` over `bytes` and takes the parked work
    /// it yields to; `Err` when the call finished or failed without yielding.
    fn start_update(
        env: &mut CoreBifEnv<'_, '_, '_>,
        state: RawWord,
        bytes: &[u8],
    ) -> Result<ParkedUpdate, BifErr> {
        use dreamvm_core_bif::yielding::BifColdOutcome;
        let data = alloc_binary_raw(&mut env.ctx.heap, bytes);
        let args = [state, data].map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
        let ret = cbif_ng_crypto_update_nif_2(env, &args);
        if !ret.is_cold_outcome() {
            return match ret.into_result() {
                Err(error) => Err(error),
                Ok(_) => panic!("the update ran inline"),
            };
        }
        match take_pending_cold_outcome().map(|outcome| *outcome) {
            Some(BifColdOutcome::Yield { work, roots }) => Ok((work, roots)),
            _ => panic!("the update raised instead of yielding"),
        }
    }

    fn run_slice(
        env: &mut CoreBifEnv<'_, '_, '_>,
        atoms: &AtomTable,
        parked: &mut ParkedUpdate,
        reductions: u32,
    ) -> dreamvm_core_bif::yielding::CoreYieldStep {
        let mut resources = dreamvm_core_heap::cold_resources::ColdResourceTable::new();
        parked
            .0
            .step(env.ctx, atoms, &mut resources, &mut parked.1, reductions)
    }

    /// Runs slices of `reductions` until the update stops pausing.
    fn run_to_end(
        env: &mut CoreBifEnv<'_, '_, '_>,
        atoms: &AtomTable,
        parked: &mut ParkedUpdate,
        reductions: u32,
    ) -> dreamvm_core_bif::yielding::CoreYieldStep {
        loop {
            match run_slice(env, atoms, parked, reductions) {
                dreamvm_core_bif::yielding::CoreYieldStep::BudgetExhausted { .. } => {}
                step => return step,
            }
        }
    }

    fn input_of(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    /// An update over the slicing threshold yields instead of running to the
    /// end on the scheduler: the call itself does nothing, each slice is a
    /// bounded amount of work, other calls see the context unchanged until
    /// the last slice publishes, and the result is what the inline updates
    /// of the same bytes produce.
    #[test]
    fn large_cipher_update_runs_in_slices_and_publishes_at_the_end() {
        use dreamvm_core_bif::yielding::CoreYieldStep;

        with_env(|env, atoms| {
            let state = init(env, atoms, "aes_128_cbc", true, "pkcs_padding");
            let reference = init(env, atoms, "aes_128_cbc", true, "pkcs_padding");
            let input = input_of(2 * CIPHER_UPDATE_SLICE_THRESHOLD + 17);
            let mut expected = Vec::new();
            for chunk in input.chunks(CIPHER_UPDATE_SLICE_THRESHOLD) {
                expected.extend(update_output(env, reference, chunk).unwrap());
            }
            expected.extend(final_output(env, reference));

            let mut parked = start_update(env, state, &input).expect("yields");
            assert_eq!(metadata(env, atoms, state, "size"), RawWord::small(0));
            let mut slices = 0;
            let output = loop {
                slices += 1;
                match run_slice(env, atoms, &mut parked, 16) {
                    CoreYieldStep::BudgetExhausted { reductions } => {
                        assert_eq!(reductions, 16);
                        assert_eq!(metadata(env, atoms, state, "size"), RawWord::small(0));
                    }
                    CoreYieldStep::Complete { result, .. } => break bytes_of(env, result),
                    _ => panic!("an update only pauses or completes"),
                }
            };
            assert_eq!(
                slices,
                input.len().div_ceil(16 * CIPHER_BYTES_PER_REDUCTION)
            );
            assert_eq!(
                metadata(env, atoms, state, "size"),
                RawWord::small(input.len() as i64)
            );
            let mut actual = output;
            actual.extend(final_output(env, state));
            assert_eq!(actual, expected);
        });
    }

    /// `crypto:pbkdf2_hmac(sha256, <<"password">>, <<"salt">>, Iterations, 32)`:
    /// the key it returned, or the work it parked.
    fn start_pbkdf2(
        env: &mut CoreBifEnv<'_, '_, '_>,
        atoms: &AtomTable,
        iterations: i64,
    ) -> Result<Vec<u8>, ParkedUpdate> {
        use dreamvm_core_bif::yielding::BifColdOutcome;
        let args = [
            RawWord::atom(atoms.intern("sha256")),
            alloc_binary_raw(&mut env.ctx.heap, b"password"),
            alloc_binary_raw(&mut env.ctx.heap, b"salt"),
            RawWord::small(iterations),
            RawWord::small(32),
        ]
        .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
        let ret = cbif_pbkdf2_hmac_nif_5(env, &args);
        if !ret.is_cold_outcome() {
            let key = ret
                .into_result()
                .expect("derivation runs inline")
                .raw(dreamvm_core_bif::BIF_RAW);
            return Ok(bytes_of(env, key));
        }
        match take_pending_cold_outcome().map(|outcome| *outcome) {
            Some(BifColdOutcome::Yield { work, roots }) => Err((work, roots)),
            _ => panic!("the derivation raised instead of yielding"),
        }
    }

    /// A PBKDF2 request over OTP's direct threshold (`pbkdf2_hmac.c`) yields
    /// instead of deriving on the scheduler: the call itself runs no round, each
    /// slice is a bounded number of rounds, and the key published at the end is
    /// the pinned OTP 29.1.2 vector for 4096 iterations of
    /// `pbkdf2_hmac(sha256, "password", "salt", 4096, 32)`; the 100-iteration
    /// inline result matches the independent `pbkdf2` crate.
    #[test]
    fn large_pbkdf2_runs_in_slices_and_matches_the_pinned_otp_vector() {
        use dreamvm_core_bif::yielding::CoreYieldStep;
        const KEY_4096: &str = "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a";

        with_env(|env, atoms| {
            // At OTP's threshold the call stays inline.
            let Ok(inline) = start_pbkdf2(env, atoms, 100) else {
                panic!("100 iterations must run inline");
            };
            let mut reference = [0u8; 32];
            pbkdf2::pbkdf2_hmac::<sha2::Sha256>(b"password", b"salt", 100, &mut reference);
            assert_eq!(inline, reference);

            let Err(mut parked) = start_pbkdf2(env, atoms, 4096) else {
                panic!("4096 iterations must yield");
            };
            let mut slices = 0;
            let key = loop {
                slices += 1;
                match run_slice(env, atoms, &mut parked, 40) {
                    CoreYieldStep::BudgetExhausted { reductions } => {
                        assert_eq!(reductions, 40, "a slice is 10 rounds of 4 reductions");
                    }
                    CoreYieldStep::Complete { result, .. } => break bytes_of(env, result),
                    _ => panic!("a derivation only pauses or completes"),
                }
            };
            assert_eq!(slices, 4096_usize.div_ceil(10));
            let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(hex, KEY_4096);
        });
    }

    /// A parked PBKDF2 or XOF output is tracked binary memory from the call
    /// that parks it: it counts against the isolate while parked (so a second
    /// request that would not fit beside it is refused), dropping the parked
    /// work gives the bytes back, and finishing moves the same backing into the
    /// heap without charging it a second time.
    #[test]
    fn parked_pbkdf2_and_xof_outputs_count_against_the_isolate_until_dropped() {
        use dreamvm_core_bif::yielding::{BifColdOutcome, CoreYieldStep};
        use dreamvm_core_heap::quota::{IsolateMemoryQuota, IsolateQuotaAccount};

        const PBKDF2_LEN: usize = 4096;
        const XOF_LEN: usize = XOF_SLICE_THRESHOLD + 1;
        let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_binary_bytes: 100_000,
            ..IsolateMemoryQuota::default()
        });
        let live = || quota.binary_live_bytes();

        fn park(ret: BifRet<'_>) -> Result<ParkedUpdate, BifErr> {
            if !ret.is_cold_outcome() {
                return Err(ret.into_result().map(|_| ()).unwrap_err());
            }
            match take_pending_cold_outcome().map(|outcome| *outcome) {
                Some(BifColdOutcome::Yield { work, roots }) => Ok((work, roots)),
                _ => panic!("expected a yield"),
            }
        }

        with_env(|env, atoms| {
            let sha = RawWord::atom(atoms.intern("sha256"));
            let password = alloc_binary_raw(&mut env.ctx.heap, b"password");
            let salt = alloc_binary_raw(&mut env.ctx.heap, b"salt");
            let shake = RawWord::atom(atoms.intern("shake256"));
            let state = call(env, cbif_hash_init_nif_1, &[shake]).unwrap();
            let pbkdf2_args = [
                sha,
                password,
                salt,
                RawWord::small(200),
                RawWord::small(PBKDF2_LEN as i64),
            ]
            .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
            let xof_args = [state, RawWord::small(8 * XOF_LEN as i64)]
                .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));

            dreamvm_core_heap::quota::with_isolate_quota(Some(&quota), || {
                assert_eq!(live(), 0);
                let mut pbkdf2 = park(cbif_pbkdf2_hmac_nif_5(env, &pbkdf2_args)).expect("parks");
                assert_eq!(live(), PBKDF2_LEN, "the parked key is charged");
                let xof = park(cbif_hash_final_xof_nif_2(env, &xof_args)).expect("parks");
                assert_eq!(live(), PBKDF2_LEN + XOF_LEN);

                // Beside the two parked outputs a second read does not fit.
                assert!(matches!(
                    park(cbif_hash_final_xof_nif_2(env, &xof_args)),
                    Err(BifErr::SystemLimit)
                ));
                assert_eq!(live(), PBKDF2_LEN + XOF_LEN, "a refusal charges nothing");

                // Abandoning a parked read releases its bytes.
                drop(xof);
                assert_eq!(live(), PBKDF2_LEN);
                let again = park(cbif_hash_final_xof_nif_2(env, &xof_args)).expect("fits again");
                drop(again);

                // Finishing publishes the same backing: one charge, not two.
                let CoreYieldStep::Complete { result, .. } =
                    run_to_end(env, atoms, &mut pbkdf2, 4000)
                else {
                    panic!("the derivation completes");
                };
                assert_eq!(bytes_of(env, result).len(), PBKDF2_LEN);
                assert_eq!(live(), PBKDF2_LEN, "the published key is charged once");
            });
        });
    }

    /// `crypto:rsa_generate_key_nif/2` generates on the dirty CPU path and builds
    /// its components on the caller's turn; arguments OTP refuses are refused
    /// before any job starts.
    #[test]
    fn rsa_generate_key_runs_as_a_dirty_job_and_refuses_bad_input_first() {
        with_env(|env, _atoms| {
            let exponent = alloc_binary_raw(&mut env.ctx.heap, &[1, 0, 1]);
            let list = call(
                env,
                cbif_rsa_generate_key_nif_2,
                &[RawWord::small(256), exponent],
            )
            .unwrap();
            let mut components = Vec::new();
            let mut cur = list;
            while let Some((head, tail)) = env.as_cons(cur) {
                components.push(bytes_of(env, head));
                cur = tail;
            }
            assert_eq!(components.len(), 8, "e, n, d, p, q, dP, dQ, qInv");
            assert_eq!(components[0], [1, 0, 1]);
            assert_eq!(components[1].len(), 32, "a 256-bit modulus");

            // Refused on the caller's turn, before a job is scheduled.
            assert_eq!(
                call(
                    env,
                    cbif_rsa_generate_key_nif_2,
                    &[RawWord::small(255), exponent]
                ),
                Err(BifErr::BadArg)
            );
            assert_eq!(
                call(
                    env,
                    cbif_rsa_generate_key_nif_2,
                    &[RawWord::small(256), RawWord::small(65537)]
                ),
                Err(BifErr::BadArg)
            );
            // An even exponent passes the argument checks and fails in the job.
            let even = alloc_binary_raw(&mut env.ctx.heap, &[2]);
            assert!(
                call(
                    env,
                    cbif_rsa_generate_key_nif_2,
                    &[RawWord::small(256), even]
                )
                .is_err()
            );
        });
    }

    /// Another call that changes the context while an update is parked makes
    /// the update fail, rather than the update overwriting that call's change.
    #[test]
    fn sliced_cipher_update_fails_if_the_context_changed_meanwhile() {
        use dreamvm_core_bif::yielding::CoreYieldStep;

        with_env(|env, atoms| {
            let state = init(env, atoms, "aes_128_ctr", true, "undefined");
            let mut parked =
                start_update(env, state, &input_of(CIPHER_UPDATE_SLICE_THRESHOLD + 1)).unwrap();
            assert!(matches!(
                run_slice(env, atoms, &mut parked, 4),
                CoreYieldStep::BudgetExhausted { .. }
            ));
            update_output(env, state, b"abc").unwrap();
            let step = run_to_end(env, atoms, &mut parked, 4000);
            assert!(matches!(
                step,
                CoreYieldStep::Failed {
                    err: BifErr::BadArg,
                    ..
                }
            ));
            assert_eq!(metadata(env, atoms, state, "size"), RawWord::small(3));
        });
    }

    /// An output the isolate would refuse to publish is refused before any
    /// cipher work, inline or sliced, and the context is left untouched.
    #[test]
    fn cipher_update_refuses_an_unpublishable_output_before_working() {
        with_env(|env, atoms| {
            let state = init(env, atoms, "aes_128_ctr", true, "undefined");
            let fresh = init(env, atoms, "aes_128_ctr", true, "undefined");
            dreamvm_core_heap::quota::with_isolate_quota(Some(&small_quota()), || {
                for len in [4096, CIPHER_UPDATE_SLICE_THRESHOLD + 1] {
                    assert!(
                        matches!(
                            start_update(env, state, &input_of(len)),
                            Err(BifErr::SystemLimit)
                        ),
                        "{len} bytes"
                    );
                }
            });
            // The cap itself is checked on the bound, not on a cap-sized input:
            // a stream cipher's update fits exactly at the cap and not past it.
            let context = env
                .get_resource_arc::<CoreCipherRes>(state)
                .expect("cipher context");
            let guard = context.lock();
            assert!(
                admit_binary_result(guard.state().max_update_output_len(MAX_BINARY_BYTES)).is_ok()
            );
            assert!(matches!(
                admit_binary_result(guard.state().max_update_output_len(MAX_BINARY_BYTES + 1)),
                Err(BifErr::SystemLimit)
            ));
            drop(guard);
            assert_eq!(metadata(env, atoms, state, "size"), RawWord::small(0));
            // The keystream did not advance.
            assert_eq!(
                update_output(env, state, b"abc"),
                update_output(env, fresh, b"abc")
            );
        });
    }

    /// If the last slice cannot publish its output, the context keeps its old
    /// state, and the same update can be run again.
    #[test]
    fn sliced_cipher_update_rolls_back_when_publication_fails() {
        use dreamvm_core_bif::yielding::CoreYieldStep;

        with_env(|env, atoms| {
            let state = init(env, atoms, "aes_128_ctr", true, "undefined");
            let fresh = init(env, atoms, "aes_128_ctr", true, "undefined");
            let input = input_of(CIPHER_UPDATE_SLICE_THRESHOLD + 1);

            let mut parked = start_update(env, state, &input).unwrap();
            let step = dreamvm_core_heap::quota::with_isolate_quota(Some(&small_quota()), || {
                run_to_end(env, atoms, &mut parked, 4000)
            });
            assert!(matches!(
                step,
                CoreYieldStep::Failed {
                    err: BifErr::SystemLimit,
                    ..
                }
            ));
            assert_eq!(metadata(env, atoms, state, "size"), RawWord::small(0));

            let mut parked = start_update(env, state, &input).unwrap();
            let CoreYieldStep::Complete { result, .. } = run_to_end(env, atoms, &mut parked, 4000)
            else {
                panic!("the retried update completes");
            };
            let published = bytes_of(env, result);
            assert_eq!(published.len(), input.len());
            // Same bytes as a context that never saw the failed attempt.
            let mut expected = update_output(env, fresh, &input[..input.len() - 1]).unwrap();
            expected.extend(update_output(env, fresh, &input[input.len() - 1..]).unwrap());
            assert_eq!(published, expected);
        });
    }

    /// A call waiting for a busy context holds the context, not the resource
    /// table's shard lock: other processes keep creating resources, which need
    /// the write lock of the shard the context lives in.
    #[test]
    fn cipher_callers_waiting_on_a_context_do_not_stall_shard_writers() {
        use std::sync::mpsc;
        use std::time::Duration;

        for caller in ["get_data", "reset", "update", "final"] {
            with_env(|env, atoms| {
                let state = init(env, atoms, "aes_128_cbc", true, "none");
                let context = env
                    .get_resource_arc::<CoreCipherRes>(state)
                    .expect("cipher context");
                let resources = env.meta.resources.clone();
                let (held, holder_ready) = mpsc::channel();
                let (written, writers_done) = mpsc::channel();
                // Plays a long update: owns the context until the writers
                // finish, or gives up waiting for them.
                let holder = std::thread::spawn(move || {
                    let guard = context.lock();
                    held.send(()).unwrap();
                    let writers_finished =
                        writers_done.recv_timeout(Duration::from_secs(5)).is_ok();
                    drop(guard);
                    writers_finished
                });
                holder_ready.recv().unwrap();
                let writer = std::thread::spawn(move || {
                    // Let the caller reach the busy context first. Allocation
                    // rotates through every shard, so one of these needs the
                    // write lock of the context's shard.
                    std::thread::sleep(Duration::from_millis(300));
                    for _ in 0..64 {
                        resources.alloc_resource(0_u8);
                    }
                    written.send(()).unwrap();
                });
                match caller {
                    "get_data" => {
                        metadata(env, atoms, state, "size");
                    }
                    "reset" => {
                        let args = [
                            state,
                            atom(atoms, "undefined"),
                            atom(atoms, "undefined"),
                            atom(atoms, "false"),
                        ];
                        call(env, cbif_ng_crypto_init_nif_4, &args).unwrap();
                    }
                    "update" => {
                        update_output(env, state, b"abc").unwrap();
                    }
                    _ => {
                        final_output(env, state);
                    }
                }
                writer.join().unwrap();
                assert!(
                    holder.join().unwrap(),
                    "{caller}: a resource allocation stalled behind a caller waiting on the context"
                );
            });
        }
    }

    fn atom(atoms: &AtomTable, name: &str) -> RawWord {
        RawWord::atom(atoms.intern(name))
    }

    fn list(env: &mut CoreBifEnv<'_, '_, '_>, items: &[RawWord]) -> RawWord {
        items.iter().rev().fold(RawWord::nil(), |tail, &item| {
            env.ctx.heap.alloc_cons(item, tail)
        })
    }

    fn binaries(env: &mut CoreBifEnv<'_, '_, '_>, parts: &[&[u8]]) -> RawWord {
        let words: Vec<_> = parts
            .iter()
            .map(|part| alloc_binary_raw(&mut env.ctx.heap, part))
            .collect();
        list(env, &words)
    }

    /// An option list of `{Name, Value}` pairs.
    fn options(
        env: &mut CoreBifEnv<'_, '_, '_>,
        atoms: &AtomTable,
        pairs: &[(&str, RawWord)],
    ) -> RawWord {
        let tuples: Vec<_> = pairs
            .iter()
            .map(|&(name, value)| alloc_tuple2_on_heap(&mut env.ctx.heap, atom(atoms, name), value))
            .collect();
        list(env, &tuples)
    }

    fn bytes_of(env: &CoreBifEnv<'_, '_, '_>, word: RawWord) -> Vec<u8> {
        let read = env.turn_read();
        dreamvm_core_heap::binary::read_binary(&read, read.brand(word))
            .unwrap()
            .as_slice()
            .to_vec()
    }

    /// `[E, N, D]` of a fresh 1024-bit key.
    fn rsa_key() -> Vec<Vec<u8>> {
        let request = RsaRequest {
            modulus_bits: 1024,
            exponent: rsa::BigUint::from(65537_u32),
        };
        let key = rsa_generate_work(request, CancelToken::never()).unwrap();
        key.components[..3].to_vec()
    }

    /// Describes a raised exception: `file:line message` for a structured
    /// `crypto.c` error, otherwise the bare reason.
    fn describe_raised(env: &mut CoreBifEnv<'_, '_, '_>, atoms: &AtomTable) -> String {
        use dreamvm_core_bif::yielding::BifColdOutcome;
        use dreamvm_core_word::TAG_CONS;
        let Some(outcome) = take_pending_cold_outcome() else {
            return "no pending exception".to_string();
        };
        let BifColdOutcome::Exception { reason_raw, .. } = *outcome else {
            return "not an exception".to_string();
        };
        let text = |env: &CoreBifEnv<'_, '_, '_>, mut list: RawWord| {
            let mut text = String::new();
            while let Some(&[head, tail]) = env
                .ctx
                .heap
                .object_tail(list, TAG_CONS)
                .and_then(|cell| cell.get(..2))
            {
                text.push(char::from(head.as_small().unwrap() as u8));
                list = tail;
            }
            text
        };
        if let Some(&[_nif_error, kind, meta, message]) =
            env.ctx.heap.object_tail(reason_raw, TAG_TUPLE)
        {
            let get = |name: &str| {
                flatmap_or_hamt_get_in_heap(&env.ctx.heap, None, meta, atom(atoms, name)).unwrap()
            };
            let kind = atoms.resolve(kind.as_atom().unwrap()).unwrap();
            let (file, line) = (get("c_file_name"), get("c_file_line_num"));
            let argument = get("c_function_arg_num").as_small().unwrap();
            return format!(
                "{kind} {}:{} arg {argument}: {}",
                text(env, file),
                line.as_small().unwrap(),
                text(env, message)
            );
        }
        match reason_raw.as_atom() {
            Some(name) => atoms.resolve(name).unwrap(),
            None => "unrecognised exception".to_string(),
        }
    }

    /// Calls `crypto:sign/5`'s native leaf with `options`; the signature, or
    /// a description of the exception it raised.
    fn sign(
        env: &mut CoreBifEnv<'_, '_, '_>,
        atoms: &AtomTable,
        (digest, message): (&str, &[u8]),
        key: &[Vec<u8>],
        options: RawWord,
    ) -> Result<Vec<u8>, String> {
        let message = alloc_binary_raw(&mut env.ctx.heap, message);
        let key = binaries(env, &[&key[0], &key[1], &key[2]]);
        let args = [
            atom(atoms, "rsa"),
            atom(atoms, digest),
            message,
            key,
            options,
        ];
        let args: Vec<_> = args
            .iter()
            .map(|&w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
            .collect();
        let ret = cbif_pkey_sign_nif_5(env, &args);
        if ret.is_cold_outcome() {
            return Err(describe_raised(env, atoms));
        }
        match ret.into_result() {
            Ok(signature) => Ok(bytes_of(env, signature.raw(dreamvm_core_bif::BIF_RAW))),
            Err(error) => Err(format!("{error:?}")),
        }
    }

    /// `crypto:verify/6`'s native leaf; the verdict, or the exception it raised.
    fn try_verify(
        env: &mut CoreBifEnv<'_, '_, '_>,
        atoms: &AtomTable,
        (digest, message): (&str, &[u8]),
        signature: &[u8],
        key: &[Vec<u8>],
        options: RawWord,
    ) -> Result<bool, String> {
        let message = alloc_binary_raw(&mut env.ctx.heap, message);
        let signature = alloc_binary_raw(&mut env.ctx.heap, signature);
        let key = binaries(env, &[&key[0], &key[1]]);
        let args = [
            atom(atoms, "rsa"),
            atom(atoms, digest),
            message,
            signature,
            key,
            options,
        ];
        let args: Vec<_> = args
            .iter()
            .map(|&w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
            .collect();
        let ret = cbif_pkey_verify_nif_6(env, &args);
        if ret.is_cold_outcome() {
            return Err(describe_raised(env, atoms));
        }
        match ret.into_result() {
            Ok(verdict) => Ok(verdict.raw(dreamvm_core_bif::BIF_RAW) == RawWord::atom(ATOM_TRUE)),
            Err(error) => Err(format!("{error:?}")),
        }
    }

    fn verify(
        env: &mut CoreBifEnv<'_, '_, '_>,
        atoms: &AtomTable,
        message: (&str, &[u8]),
        signature: &[u8],
        key: &[Vec<u8>],
        options: RawWord,
    ) -> bool {
        try_verify(env, atoms, message, signature, key, options).expect("verify must not raise")
    }

    /// In the pinned OTP an omitted `rsa_pss_saltlen` and an explicit `-2` are
    /// the same unset default: verification detects the salt length instead of
    /// requiring the digest length.
    #[test]
    fn pss_verify_treats_omitted_and_default_saltlen_alike() {
        with_env(|env, atoms| {
            let key = rsa_key();
            let pss = atom(atoms, "rsa_pkcs1_pss_padding");
            let salt = |env: &mut CoreBifEnv<'_, '_, '_>, len: Option<i64>| {
                let mut pairs = vec![("rsa_padding", pss)];
                if let Some(len) = len {
                    pairs.push(("rsa_pss_saltlen", RawWord::small(len)));
                }
                options(env, atoms, &pairs)
            };
            let msg = ("sha256", &b"message"[..]);
            let zero_salt = salt(env, Some(0));
            let signature = sign(env, atoms, msg, &key, zero_salt).unwrap();
            for (len, expected) in [
                (None, true),
                (Some(-2), true),
                (Some(0), true),
                (Some(-1), false),
                (Some(32), false),
            ] {
                let opts = salt(env, len);
                assert_eq!(
                    verify(env, atoms, msg, &signature, &key, opts),
                    expected,
                    "verify with saltlen {len:?}"
                );
            }

            let default_salt = salt(env, None);
            let signature = sign(env, atoms, msg, &key, default_salt).unwrap();
            for len in [None, Some(-2), Some(-1), Some(32)] {
                let opts = salt(env, len);
                assert!(verify(env, atoms, msg, &signature, &key, opts), "{len:?}");
            }
        });
    }

    /// The pinned OTP's sign/verify accept `rsa_no_padding`: a raw RSA
    /// operation on a modulus-sized message with digest `none`, and an error
    /// for any real digest.
    #[test]
    fn rsa_no_padding_signs_and_verifies_a_modulus_sized_message() {
        with_env(|env, atoms| {
            let key = rsa_key();
            let none = atom(atoms, "rsa_no_padding");
            let opts = options(env, atoms, &[("rsa_padding", none)]);
            let mut message = vec![7_u8; 128];
            message[0] = 1;

            let signature = sign(env, atoms, ("none", &message), &key, opts).unwrap();
            assert_eq!(signature.len(), 128);
            assert!(verify(
                env,
                atoms,
                ("none", &message),
                &signature,
                &key,
                opts
            ));
            message[1] ^= 1;
            assert!(!verify(
                env,
                atoms,
                ("none", &message),
                &signature,
                &key,
                opts
            ));
            assert!(!verify(
                env,
                atoms,
                ("none", &[1; 5]),
                &signature,
                &key,
                opts
            ));
            assert!(!verify(
                env,
                atoms,
                ("none", &message),
                &signature[1..],
                &key,
                opts
            ));

            // OTP's `pkey.c` reports a refused message at the signing call
            // and a digest at the padding option, each as a structured error.
            let signing = "error pkey.c:884 arg -1: Can't EVP_PKEY_sign";
            let padding = "error pkey.c:854 arg -1: Can't EVP_PKEY_CTX_set_rsa_padding";
            assert_eq!(
                sign(env, atoms, ("none", b"short"), &key, opts),
                Err(signing.to_string())
            );
            assert_eq!(
                sign(env, atoms, ("none", &[0xff; 128]), &key, opts),
                Err(signing.to_string())
            );
            assert_eq!(
                sign(env, atoms, ("none", &[1; 129]), &key, opts),
                Err(signing.to_string())
            );
            assert_eq!(
                sign(env, atoms, ("sha256", &message), &key, opts),
                Err(padding.to_string())
            );
            assert_eq!(
                try_verify(env, atoms, ("sha256", &message), &signature, &key, opts),
                Err("error pkey.c:1088 arg -1: Can't EVP_PKEY_CTX_set_rsa_padding".to_string())
            );
        });
    }

    /// OpenSSL's raw public operation left-pads a signature whose leading
    /// zero bytes were dropped. The vector is a raw signature from the pinned
    /// OTP whose first byte is zero.
    #[test]
    fn rsa_no_padding_verifies_a_signature_with_dropped_leading_zeroes() {
        with_env(|env, atoms| {
            let key = [
                hex::decode("010001").unwrap(),
                hex::decode(
                    "DDE230CAC1BABE0128A34720914B29C895AF5861BE9D32D56FAD59D9598156D7CB73074B\
                     0F404FD74026ACDB12A353278A329075BD01479A44274B3568D1BD4211DDD1D07EB67909\
                     093BF5E2EF135603C11985400010F4A819219B85ED4BB4106BF9C79479BCB69D7A35FB33\
                     E8515D4021B959450D243E20559BAC5849C27183",
                )
                .unwrap(),
            ];
            let message = hex::decode(
                "00BC32457E091E640D89A96E6EC60B1F1150704B512317BECD70EAC3C5D17BE9FB08F0E2\
                 89E06D4C1949C66E4B26472F6F8D0A946B924E51FBDED5189BA7121BADAB550A57142C7F\
                 160CDCF7D99B8000C5EE78EB582728673168543A3703870F2D5C6EF4C0F0C0F964085B9F\
                 950DA64051CF82D8FF9822FA49427B1807176ABD",
            )
            .unwrap();
            let signature = hex::decode(
                "007A7F84A74AA56BEB29648D9D86CB5936761E2F1BFB1C81FB1E9985FE4F012C59527952\
                 D3EBAFF1AE2703EFFEF8F01A7955DFC1BCAA8F023627268E61C0AB809C00E9838232892D\
                 331BBE6389A948F5F14A39E773E371CBABF8A8EDAC9947E63E731A4594C0764DA6A1D619\
                 C17BCEEC0448A8511D064DB46D25CD0E32A2C12D",
            )
            .unwrap();
            assert_eq!(
                (message.len(), signature.len(), signature[0]),
                (128, 128, 0)
            );
            let none = atom(atoms, "rsa_no_padding");
            let opts = options(env, atoms, &[("rsa_padding", none)]);
            let check = |env: &mut CoreBifEnv<'_, '_, '_>, signature: &[u8]| {
                verify(env, atoms, ("none", &message), signature, &key, opts)
            };
            assert!(check(env, &signature));
            assert!(check(env, &signature[1..]), "leading zero dropped");
            assert!(!check(env, &signature[2..]), "a significant byte dropped");
            assert!(!check(env, &[]));
            assert!(!check(env, &[&[0][..], &signature].concat()), "over-long");
            let mut wrong = signature.clone();
            wrong[127] ^= 1;
            assert!(!check(env, &wrong));
        });
    }

    /// With `rsa_pss_saltlen` omitted or `-2` the provider signs with
    /// `min(hLen, emLen - hLen - 2)`, so SHA-512 under a 1024-bit key uses a
    /// 62-byte salt; `-1` and larger explicit lengths do not fit and are
    /// refused with OTP's signing error, whatever their size.
    #[test]
    fn pss_signing_default_salt_fits_a_tight_modulus() {
        with_env(|env, atoms| {
            let key = rsa_key();
            let pss = atom(atoms, "rsa_pkcs1_pss_padding");
            let salted = |env: &mut CoreBifEnv<'_, '_, '_>, len: Option<i64>| {
                let mut pairs = vec![("rsa_padding", pss)];
                if let Some(len) = len {
                    pairs.push(("rsa_pss_saltlen", RawWord::small(len)));
                }
                options(env, atoms, &pairs)
            };
            let msg = ("sha512", &b"message"[..]);
            for unset in [None, Some(-2)] {
                let opts = salted(env, unset);
                let signature = sign(env, atoms, msg, &key, opts).unwrap();
                for (len, expected) in [(None, true), (Some(62), true), (Some(-1), false)] {
                    let opts = salted(env, len);
                    assert_eq!(
                        verify(env, atoms, msg, &signature, &key, opts),
                        expected,
                        "signed with {unset:?}, verified with {len:?}"
                    );
                }
            }
            for len in [-1, 63, 64, i64::from(i32::MAX)] {
                let opts = salted(env, Some(len));
                assert_eq!(
                    sign(env, atoms, msg, &key, opts),
                    Err("error pkey.c:884 arg -1: Can't EVP_PKEY_sign".to_string()),
                    "saltlen {len}"
                );
            }
            let opts = salted(env, Some(62));
            assert!(sign(env, atoms, msg, &key, opts).is_ok());
        });
    }

    /// Each `rsa_padding` option is checked where the option walk reaches it,
    /// before any option that follows.
    #[test]
    fn rsa_options_validate_padding_before_later_options() {
        with_env(|env, atoms| {
            let bogus = atom(atoms, "bogus");
            let list = options(
                env,
                atoms,
                &[("rsa_padding", bogus), ("rsa_oaep_md", bogus)],
            );
            assert!(matches!(
                read_rsa_crypt_options(env, list),
                Err(CryptFailure::Nif {
                    line: 1239,
                    argument: 3,
                    ..
                })
            ));

            let list = options(
                env,
                atoms,
                &[("rsa_padding", bogus), ("rsa_mgf1_md", bogus)],
            );
            assert!(matches!(
                read_pkey_options(env, list, 4, "rsa", "sha256"),
                Err(PkeyFailure::Badarg)
            ));
        });
    }

    /// `crypto:generate_key(Curve, [], Private)`'s native leaf: the key pair's
    /// sizes, or a description of the exception it raised.
    fn evp_generate_key(
        env: &mut CoreBifEnv<'_, '_, '_>,
        atoms: &AtomTable,
        curve: &str,
        private: Option<RawWord>,
    ) -> Result<(Vec<u8>, Vec<u8>), String> {
        let private = private.unwrap_or_else(|| atom(atoms, "undefined"));
        let args =
            [atom(atoms, curve), private].map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
        let ret = cbif_evp_generate_key_nif_2(env, &args);
        if ret.is_cold_outcome() {
            return Err(describe_raised(env, atoms));
        }
        let pair = ret
            .into_result()
            .map_err(|error| format!("{error:?}"))?
            .raw(dreamvm_core_bif::BIF_RAW);
        let tuple = env.ctx.heap.object_tail(pair, TAG_TUPLE).unwrap();
        Ok((bytes_of(env, tuple[1]), bytes_of(env, tuple[2])))
    }

    /// Importing a private key for `crypto:generate_key/3` reports OTP's
    /// `evp.c` errors: a term that is not a binary, and a key the provider
    /// refuses, both attributed to argument 1; and a malformed ML-DSA key is
    /// refused to sign with at `pkey.c`.
    #[test]
    fn post_quantum_key_import_reports_otp_diagnostics() {
        with_env(|env, atoms| {
            let not_binary = "error evp.c:271 arg 1: Can't get max size";
            let refused = "error evp.c:273 arg 1: Can't EVP_PKEY_new_raw_private_key";
            for curve in [
                "mlkem512",
                "mlkem768",
                "mlkem1024",
                "mldsa44",
                "mldsa65",
                "mldsa87",
                "x25519",
            ] {
                for bogus in [
                    atom(atoms, "not_a_binary"),
                    RawWord::small(1),
                    RawWord::nil(),
                ] {
                    assert_eq!(
                        evp_generate_key(env, atoms, curve, Some(bogus)),
                        Err(not_binary.to_string()),
                        "{curve}"
                    );
                }
            }

            for curve in [
                "mlkem512",
                "mlkem768",
                "mlkem1024",
                "mldsa44",
                "mldsa65",
                "mldsa87",
            ] {
                let (public, private) = evp_generate_key(env, atoms, curve, None).unwrap();
                let supplied = alloc_binary_raw(&mut env.ctx.heap, &private);
                assert_eq!(
                    evp_generate_key(env, atoms, curve, Some(supplied)),
                    Ok((public, private.clone())),
                    "{curve}"
                );
                // Corrupt `rho` (ML-DSA) or the embedded key hash (ML-KEM).
                let mut tampered = private;
                let at = if curve.starts_with("mldsa") {
                    0
                } else {
                    tampered.len() - 33
                };
                tampered[at] ^= 0x80;
                let supplied = alloc_binary_raw(&mut env.ctx.heap, &tampered);
                assert_eq!(
                    evp_generate_key(env, atoms, curve, Some(supplied)),
                    Err(refused.to_string()),
                    "{curve}"
                );
            }
        });
    }

    /// An ML-DSA key whose range or `t0` is off is refused when signing, as
    /// OTP refuses it, instead of being signed with.
    #[test]
    fn mldsa_signing_refuses_a_malformed_expanded_key() {
        with_env(|env, atoms| {
            let (_, private) = evp_generate_key(env, atoms, "mldsa44", None).unwrap();
            let sign = |env: &mut CoreBifEnv<'_, '_, '_>, key: &[u8]| {
                let message = alloc_binary_raw(&mut env.ctx.heap, b"message");
                let key = alloc_binary_raw(&mut env.ctx.heap, key);
                let args = [
                    atom(atoms, "mldsa44"),
                    atom(atoms, "none"),
                    message,
                    key,
                    RawWord::nil(),
                ]
                .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
                let ret = cbif_pkey_sign_nif_5(env, &args);
                if ret.is_cold_outcome() {
                    return Err(describe_raised(env, atoms));
                }
                Ok(bytes_of(
                    env,
                    ret.into_result().unwrap().raw(dreamvm_core_bif::BIF_RAW),
                )
                .len())
            };
            assert_eq!(sign(env, &private), Ok(2420));
            let refused = "error pkey.c:649 arg -1: Can't create PKEY fromdata";
            let mut out_of_range = private.clone();
            out_of_range[131] = 0xff;
            let mut wrong_t0 = private.clone();
            wrong_t0[private.len() - 1] ^= 1;
            for key in [&out_of_range, &wrong_t0, &private[..100].to_vec()] {
                assert_eq!(sign(env, key), Err(refused.to_string()));
            }
        });
    }

    /// `crypto:public_encrypt(rsa, ...)`'s native leaf with `options`: the
    /// ciphertext length, or a description of the exception it raised.
    fn rsa_public_encrypt(
        env: &mut CoreBifEnv<'_, '_, '_>,
        atoms: &AtomTable,
        key: &[Vec<u8>],
        options: RawWord,
    ) -> Result<usize, String> {
        let input = alloc_binary_raw(&mut env.ctx.heap, b"input");
        let parts = binaries(env, &[&key[0], &key[1]]);
        let args = [
            atom(atoms, "rsa"),
            input,
            parts,
            options,
            atom(atoms, "false"),
            atom(atoms, "true"),
        ];
        let args: Vec<_> = args
            .iter()
            .map(|&w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
            .collect();
        let ret = cbif_pkey_crypt_nif_6(env, &args);
        if ret.is_cold_outcome() {
            return Err(describe_raised(env, atoms));
        }
        match ret.into_result() {
            Ok(ciphertext) => Ok(bytes_of(env, ciphertext.raw(dreamvm_core_bif::BIF_RAW)).len()),
            Err(error) => Err(format!("{error:?}")),
        }
    }

    /// The registered RSA crypt BIF rejects an unsupported padding selector
    /// where the option walk reaches it, so neither a later padding option nor
    /// a later error can mask it, and a long list is walked to its end.
    #[test]
    fn rsa_crypt_reports_the_first_option_error() {
        with_env(|env, atoms| {
            let key = rsa_key();
            let pkcs1 = atom(atoms, "rsa_pkcs1_padding");
            let sslv23 = atom(atoms, "rsa_sslv23_padding");
            let bogus = atom(atoms, "bogus");
            let one = RawWord::small(1);
            let padding = "badarg pkey.c:1239 arg 3: Bad padding type in option rsa_padding";
            let unknown = "badarg pkey.c:1287 arg 3: Unknown option";

            type Case<'a> = (&'a str, &'a [(&'a str, RawWord)], &'a str);
            let cases: [Case<'_>; 5] = [
                ("sslv23", &[("rsa_padding", sslv23)], padding),
                (
                    "sslv23, then a valid padding",
                    &[("rsa_padding", sslv23), ("rsa_padding", pkcs1)],
                    padding,
                ),
                (
                    "a valid padding, then sslv23",
                    &[("rsa_padding", pkcs1), ("rsa_padding", sslv23)],
                    padding,
                ),
                (
                    "sslv23, then an unknown option",
                    &[("rsa_padding", sslv23), ("bogus", one)],
                    padding,
                ),
                (
                    "an unknown option, then sslv23",
                    &[("bogus", one), ("rsa_padding", sslv23)],
                    unknown,
                ),
            ];
            for (name, pairs, expected) in cases {
                let opts = options(env, atoms, pairs);
                assert_eq!(
                    rsa_public_encrypt(env, atoms, &key, opts),
                    Err(expected.to_string()),
                    "{name}"
                );
            }

            // An unsupported option past 1024 elements is still found.
            let valid = alloc_tuple2_on_heap(&mut env.ctx.heap, atom(atoms, "rsa_padding"), pkcs1);
            for (last, expected) in [(("bogus", one), unknown), (("rsa_padding", bogus), padding)] {
                let tail = options(env, atoms, &[last]);
                let opts = (0..1100).fold(tail, |tail, _| env.ctx.heap.alloc_cons(valid, tail));
                assert_eq!(
                    rsa_public_encrypt(env, atoms, &key, opts),
                    Err(expected.to_string())
                );
            }

            // An improper tail ends the walk without an error, as in OTP.
            let tuple = alloc_tuple2_on_heap(&mut env.ctx.heap, atom(atoms, "rsa_padding"), pkcs1);
            let improper = env.ctx.heap.alloc_cons(tuple, atom(atoms, "tail"));
            assert_eq!(rsa_public_encrypt(env, atoms, &key, improper), Ok(128));
        });
    }

    /// The pinned OTP's `crypto:generate_key(dh, Params, Priv)` checks a
    /// supplied private key but generates and returns a fresh pair.
    #[test]
    fn dh_generation_checks_but_does_not_reuse_a_supplied_private_key() {
        with_env(|env, atoms| {
            // The 768-bit MODP prime (RFC 2409 group 1) and generator 2.
            let prime = rsa::BigUint::parse_bytes(
                b"FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74\
                  020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437\
                  4FE1356D6D51C245E485B576625E7EC6F44C42E9A63A3620FFFFFFFFFFFFFFFF",
                16,
            )
            .unwrap()
            .to_bytes_be();
            let params = binaries(env, &[&prime, &[2]]);
            let supplied = [0x42_u8; 96];
            let supplied_w = alloc_binary_raw(&mut env.ctx.heap, &supplied);
            let dh = |env: &mut CoreBifEnv<'_, '_, '_>, private: RawWord| {
                let pair = call(
                    env,
                    cbif_dh_generate_key_nif_4,
                    &[private, params, RawWord::small(0), RawWord::small(0)],
                );
                pair.map(|pair| {
                    let tuple = env.ctx.heap.object_tail(pair, TAG_TUPLE).unwrap();
                    (bytes_of(env, tuple[1]), bytes_of(env, tuple[2]))
                })
            };
            let (public, private) = dh(env, supplied_w).unwrap();
            assert_ne!(private, supplied);
            let p = BigUint::from_bytes_be(&prime);
            assert_eq!(
                BigUint::from(2_u8).modpow(&BigUint::from_bytes_be(&private), &p),
                BigUint::from_bytes_be(&public)
            );
            assert!(dh(env, atom(atoms, "undefined")).is_ok());

            // A supplied private key that is not a binary is OTP's `dh.c` error.
            for bogus in [
                atom(atoms, "not_a_binary"),
                RawWord::small(7),
                RawWord::nil(),
            ] {
                let args = [bogus, params, RawWord::small(0), RawWord::small(0)]
                    .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
                let ret = cbif_dh_generate_key_nif_4(env, &args);
                assert!(ret.is_cold_outcome());
                assert_eq!(
                    describe_raised(env, atoms),
                    "badarg dh.c:63 arg 0: PrivKeyIn"
                );
            }

            // A requested private-key length beyond the modulus is clamped to
            // it, not allocated: the key still fits below the prime.
            // Repeated, so an exponent that ignored the length bound would show.
            let lengths = [1, 100, 767, 768, 100_000, u32::MAX as i64, i64::MAX];
            for length in lengths.into_iter().flat_map(|length| [length; 16]) {
                let args = [
                    atom(atoms, "undefined"),
                    params,
                    RawWord::small(0),
                    env.alloc_i64(length),
                ]
                .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
                let pair = cbif_dh_generate_key_nif_4(env, &args)
                    .into_result()
                    .unwrap()
                    .raw(dreamvm_core_bif::BIF_RAW);
                let tuple = env.ctx.heap.object_tail(pair, TAG_TUPLE).unwrap();
                let private = BigUint::from_bytes_be(&bytes_of(env, tuple[2]));
                assert!(private < p, "length {length}");
                // The request caps the exponent's size, down to the modulus's.
                assert!(
                    private.bits() <= length.clamp(2, p.bits() as i64 - 1) as u64,
                    "length {length}"
                );
            }
        });
    }
}
