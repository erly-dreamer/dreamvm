//! Direct zero-alloc `CoreBifRegistration` entries for `:bcrypt_elixir`
//! (`Elixir.Bcrypt.Base`) and `:argon2_elixir` (`Elixir.Argon2.Base`).

use argon2::{Argon2, Block, Params, Version};
use base64::Engine as _;
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_heap::bigint::to_i64_in_heap;
use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary};
use dreamvm_core_word::{RawWord, SPACE_YOUNG, TAG_CONS, TAG_TUPLE};

use super::nif::{
    argon2_algo, argon2_compute_error, argon2_encodedlen, argon2_error_message, constant_time_eq,
    encode_argon2_base64, hex_lower, parse_argon2_phc, parse_bcrypt_salt, validate_argon2_hash,
};

const ARGON2_MEMORY_TOO_MUCH: i64 = -15;
const ARGON2_MEMORY_ALLOCATION_ERROR: i64 = -22;
const ARGON2_INCORRECT_TYPE: i64 = -26;
const ARGON2_ENCODING_FAIL: i64 = -31;
const ARGON2_DECODING_FAIL: i64 = -32;
const ARGON2_VERIFY_MISMATCH: i64 = -35;

/// Converts Argon2's log2 memory-cost exponent `m` (`2^m` KiB) into a
/// representable `u32` KiB cost, returning `None` when `m >= 32`.
fn argon2_m_cost_from_exp(m: u32) -> Option<u32> {
    1u32.checked_shl(m)
}

fn read_u32(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<u32> {
    let i = to_i64_in_heap(&env.ctx.heap, w)?;
    u32::try_from(i).ok()
}

fn read_i32(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<i32> {
    let i = to_i64_in_heap(&env.ctx.heap, w)?;
    i32::try_from(i).ok()
}

fn read_bin(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<Vec<u8>> {
    let read = env.turn_read();
    read_binary(&read, read.brand(w)).map(|bv| bv.as_slice().to_vec())
}

fn read_fixed_c_string(
    env: &CoreBifEnv<'_, '_, '_>,
    mut cur: RawWord,
    capacity: usize,
) -> Option<Vec<u8>> {
    let read = env.turn_read();
    let limit = capacity.saturating_sub(1);
    let mut bytes = Vec::new();
    let mut count = 0usize;
    while count < capacity && cur.tag() == TAG_CONS {
        let (h, t) = read.as_cons(read.brand(cur))?;
        let byte = h.as_small().and_then(|v| u8::try_from(v).ok())?;
        if bytes.len() < limit {
            bytes.push(byte);
        }
        count += 1;
        cur = t.raw();
    }
    if count < capacity && !cur.is_nil() {
        return None;
    }
    if let Some(nul) = bytes.iter().position(|&b| b == 0) {
        bytes.truncate(nul);
    }
    Some(bytes)
}

fn alloc_charlist(env: &mut CoreBifEnv<'_, '_, '_>, bytes: &[u8]) -> RawWord {
    let mut list = RawWord::nil();
    for &b in bytes.iter().rev() {
        let head = RawWord::small(i64::from(b));
        let top = env.ctx.heap.young_top;
        list = if let Some(dst) = env.ctx.heap.young.get_mut(top..top + 2) {
            dst[0] = head;
            dst[1] = list;
            env.ctx.heap.young_top = top + 2;
            RawWord::direct(TAG_CONS, SPACE_YOUNG, top)
        } else {
            env.ctx.heap.overflow_mut().alloc_cons(head, list)
        };
    }
    list
}

fn alloc_pair(env: &mut CoreBifEnv<'_, '_, '_>, a: RawWord, b: RawWord) -> RawWord {
    let top = env.ctx.heap.young_top;
    if let Some(dst) = env.ctx.heap.young.get_mut(top..top + 3) {
        dst[0] = RawWord::tuple_header(2);
        dst[1] = a;
        dst[2] = b;
        env.ctx.heap.young_top = top + 3;
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)
    } else {
        env.ctx.heap.overflow_mut().alloc_tuple(&[a, b])
    }
}

fn cbif_bcrypt_gensalt<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [csalt_v, rounds_v, minor_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(csalt) = read_bin(env, csalt_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    if csalt.len() != 16 {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(log_rounds) = read_u32(env, rounds_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(minor) = read_u32(env, minor_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let logr = log_rounds.clamp(4, 31);
    let b64 = bcrypt::BASE_64.encode(&csalt);
    let mut salt = Vec::with_capacity(29);
    salt.extend_from_slice(b"$2");
    salt.push(minor as u8);
    salt.extend_from_slice(format!("${logr:02}$").as_bytes());
    salt.extend_from_slice(b64.as_bytes());
    let bin_w = alloc_binary_raw(&mut env.ctx.heap, &salt);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, bin_w))
}

fn cbif_bcrypt_hash<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [pw_v, salt_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(password) = read_fixed_c_string(env, pw_v.raw(BIF_RAW), 256) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(salt) = read_fixed_c_string(env, salt_v.raw(BIF_RAW), 30) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(salt_str) = std::str::from_utf8(&salt) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((minor_char, cost, raw_salt)) = parse_bcrypt_salt(salt_str) else {
        return BifRet::err(BifErr::BadArg);
    };
    let version = if minor_char == b'a' {
        bcrypt::Version::TwoA
    } else {
        bcrypt::Version::TwoB
    };
    let Ok(parts) = bcrypt::hash_with_salt(&password, cost, raw_salt) else {
        return BifRet::err(BifErr::BadArg);
    };
    let formatted = parts.format_for_version(version);
    let bin_w = alloc_binary_raw(&mut env.ctx.heap, formatted.as_bytes());
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, bin_w))
}

fn cbif_bcrypt_checkpass<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [pw_v, stored_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(password) = read_fixed_c_string(env, pw_v.raw(BIF_RAW), 256) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(stored) = read_fixed_c_string(env, stored_v.raw(BIF_RAW), 61) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(stored_str) = std::str::from_utf8(&stored) else {
        return BifRet::err(BifErr::BadArg);
    };
    let matched = super::verify_bcrypt(&password, stored_str).unwrap_or(false);
    BifRet::ok(BifVal::small(BIF_RAW, if matched { 0 } else { -1 }))
}

fn cbif_argon2_hash<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() != 10 {
        return BifRet::err(BifErr::BadArity);
    }
    let mut nums = [0u32; 8];
    for (slot, idx) in [0usize, 1, 2, 5, 6, 7, 8, 9].into_iter().enumerate() {
        let Some(v) = read_u32(env, args[idx].raw(BIF_RAW)) else {
            return BifRet::err(BifErr::BadArg);
        };
        nums[slot] = v;
    }
    let [
        t_cost,
        m,
        parallelism,
        raw,
        hashlen,
        encodedlen,
        type_int,
        version,
    ] = nums;
    let Some(password) = read_bin(env, args[3].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(salt) = read_bin(env, args[4].raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };

    let Some(m_cost) = argon2_m_cost_from_exp(m) else {
        return BifRet::ok(BifVal::small(BIF_RAW, ARGON2_MEMORY_TOO_MUCH));
    };
    let effective_version = if version == 0 { 0x13 } else { version };
    if !matches!(effective_version, 0x10 | 0x13) {
        return BifRet::ok(BifVal::small(BIF_RAW, ARGON2_INCORRECT_TYPE));
    }
    if let Some(code) =
        validate_argon2_hash(t_cost, m_cost, parallelism, salt.len(), hashlen, type_int)
    {
        return BifRet::ok(BifVal::small(BIF_RAW, code));
    }
    let Some(algo) = argon2_algo(type_int) else {
        return BifRet::ok(BifVal::small(BIF_RAW, ARGON2_INCORRECT_TYPE));
    };
    let ver = if effective_version == 0x10 {
        Version::V0x10
    } else {
        Version::V0x13
    };
    let Ok(params) = Params::new(m_cost, t_cost, parallelism, Some(hashlen as usize)) else {
        return BifRet::ok(BifVal::small(BIF_RAW, ARGON2_MEMORY_ALLOCATION_ERROR));
    };
    let block_count = params.block_count();
    let mut raw_out = Vec::new();
    if raw_out.try_reserve_exact(hashlen as usize).is_err() {
        return BifRet::ok(BifVal::small(BIF_RAW, ARGON2_MEMORY_ALLOCATION_ERROR));
    }
    raw_out.resize(hashlen as usize, 0u8);
    let mut memory: Vec<Block> = Vec::new();
    if memory.try_reserve_exact(block_count).is_err() {
        return BifRet::ok(BifVal::small(BIF_RAW, ARGON2_MEMORY_ALLOCATION_ERROR));
    }
    memory.resize(block_count, Block::default());

    let hasher = Argon2::new(algo, ver, params);
    if let Err(err) =
        hasher.hash_password_into_with_memory(&password, &salt, &mut raw_out, &mut memory)
    {
        return BifRet::ok(BifVal::small(BIF_RAW, argon2_compute_error(err)));
    }

    let encoded = if encodedlen == 0 {
        Vec::new()
    } else {
        let salt_b64 = match encode_argon2_base64(&salt) {
            Ok(b) => b,
            Err(c) => return BifRet::ok(BifVal::small(BIF_RAW, c)),
        };
        let hash_b64 = match encode_argon2_base64(&raw_out) {
            Ok(b) => b,
            Err(c) => return BifRet::ok(BifVal::small(BIF_RAW, c)),
        };
        let prefix = format!(
            "${}$v={}$m={},t={},p={}$",
            algo.ident(),
            effective_version,
            m_cost,
            t_cost,
            parallelism,
        );
        let required = prefix
            .len()
            .saturating_add(salt_b64.len())
            .saturating_add(1)
            .saturating_add(hash_b64.len())
            .saturating_add(1);
        if required > encodedlen as usize {
            return BifRet::ok(BifVal::small(BIF_RAW, ARGON2_ENCODING_FAIL));
        }
        let mut enc = Vec::with_capacity(required);
        enc.extend_from_slice(prefix.as_bytes());
        enc.extend_from_slice(&salt_b64);
        enc.push(b'$');
        enc.extend_from_slice(&hash_b64);
        enc
    };

    let raw_hex_w = if raw != 0 {
        let Ok(hex) = hex_lower(&raw_out) else {
            return BifRet::ok(BifVal::small(BIF_RAW, ARGON2_MEMORY_ALLOCATION_ERROR));
        };
        alloc_charlist(env, &hex)
    } else {
        RawWord::nil()
    };
    let enc_w = alloc_charlist(env, &encoded);
    let pair = alloc_pair(env, raw_hex_w, enc_w);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, pair))
}

fn cbif_argon2_verify<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [stored_v, pw_v, type_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(stored) = read_fixed_c_string(env, stored_v.raw(BIF_RAW), 1024) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(password) = read_bin(env, pw_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(type_int) = read_u32(env, type_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(algo) = argon2_algo(type_int) else {
        return BifRet::ok(BifVal::small(BIF_RAW, ARGON2_INCORRECT_TYPE));
    };
    let Ok(stored_str) = std::str::from_utf8(&stored) else {
        return BifRet::ok(BifVal::small(BIF_RAW, ARGON2_DECODING_FAIL));
    };
    let parsed = match parse_argon2_phc(stored_str, algo, password.len()) {
        Ok(p) => p,
        Err(code) => return BifRet::ok(BifVal::small(BIF_RAW, code)),
    };
    let Ok(params) = Params::new(
        parsed.m_cost,
        parsed.t_cost,
        parsed.parallelism,
        Some(parsed.expected.len()),
    ) else {
        return BifRet::ok(BifVal::small(BIF_RAW, ARGON2_MEMORY_ALLOCATION_ERROR));
    };
    let block_count = params.block_count();
    let ver = if parsed.version == 0x10 {
        Version::V0x10
    } else {
        Version::V0x13
    };
    let mut computed = Vec::new();
    if computed.try_reserve_exact(parsed.expected.len()).is_err() {
        return BifRet::ok(BifVal::small(BIF_RAW, ARGON2_MEMORY_ALLOCATION_ERROR));
    }
    computed.resize(parsed.expected.len(), 0u8);
    let mut memory: Vec<Block> = Vec::new();
    if memory.try_reserve_exact(block_count).is_err() {
        return BifRet::ok(BifVal::small(BIF_RAW, ARGON2_MEMORY_ALLOCATION_ERROR));
    }
    memory.resize(block_count, Block::default());

    let hasher = Argon2::new(algo, ver, params);
    if let Err(err) =
        hasher.hash_password_into_with_memory(&password, &parsed.salt, &mut computed, &mut memory)
    {
        return BifRet::ok(BifVal::small(BIF_RAW, argon2_compute_error(err)));
    }
    let code = if constant_time_eq(&computed, &parsed.expected) {
        0
    } else {
        ARGON2_VERIFY_MISMATCH
    };
    BifRet::ok(BifVal::small(BIF_RAW, code))
}

fn cbif_argon2_error<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [code_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(code) = read_i32(env, code_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let msg = argon2_error_message(i64::from(code)).as_bytes();
    let cl = alloc_charlist(env, msg);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, cl))
}

fn cbif_argon2_encodedlen<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() != 6 {
        return BifRet::err(BifErr::BadArity);
    }
    let mut vals = [0u32; 6];
    for (i, slot) in vals.iter_mut().enumerate() {
        let Some(v) = read_u32(env, args[i].raw(BIF_RAW)) else {
            return BifRet::err(BifErr::BadArg);
        };
        *slot = v;
    }
    let [t_cost, m, parallelism, saltlen, hashlen, type_int] = vals;
    let Some(m_cost) = argon2_m_cost_from_exp(m) else {
        return BifRet::err(BifErr::BadArg);
    };
    let len = argon2_encodedlen(t_cost, m_cost, parallelism, saltlen, hashlen, type_int);
    BifRet::ok(BifVal::small(BIF_RAW, len))
}

macro_rules! submit_pw {
    ($mod_name:literal, $fn_name:literal, $arity:literal, $cost:literal, $func:ident) => {
        inventory::submit! {
            CoreBifRegistration {
                module: $mod_name,
                function: $fn_name,
                arity: $arity,
                base_cost: $cost,
                capability: None,
                is_public: true,
                wants_process: false,
                func: $func,
                reentrant: None,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: concat!(module_path!(), "::", stringify!($func)),
            }
        }
    };
}

submit_pw!(
    "Elixir.Bcrypt.Base",
    "gensalt_nif",
    3,
    10,
    cbif_bcrypt_gensalt
);
submit_pw!("Elixir.Bcrypt.Base", "hash_nif", 2, 100, cbif_bcrypt_hash);
submit_pw!(
    "Elixir.Bcrypt.Base",
    "checkpass_nif",
    2,
    100,
    cbif_bcrypt_checkpass
);
submit_pw!("Elixir.Argon2.Base", "hash_nif", 10, 300, cbif_argon2_hash);
submit_pw!(
    "Elixir.Argon2.Base",
    "verify_nif",
    3,
    300,
    cbif_argon2_verify
);
submit_pw!("Elixir.Argon2.Base", "error_nif", 1, 5, cbif_argon2_error);
submit_pw!(
    "Elixir.Argon2.Base",
    "encodedlen_nif",
    6,
    5,
    cbif_argon2_encodedlen
);

/// Link anchor retaining `:bcrypt_elixir` and `:argon2_elixir` `CoreBifRegistration`s.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    let fns = [
        cbif_bcrypt_gensalt as *const (),
        cbif_bcrypt_hash as *const (),
        cbif_bcrypt_checkpass as *const (),
        cbif_argon2_hash as *const (),
        cbif_argon2_verify as *const (),
        cbif_argon2_error as *const (),
        cbif_argon2_encodedlen as *const (),
    ];
    core::hint::black_box(fns).len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_bif::{BifCtx, RegionOwnerBifExt};
    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_word::AtomTable;

    fn run_argon2_hash_with_m(m: i64) -> BifRet<'static> {
        let mut owner = RegionOwner::with_capacity(1024, 64);
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let (raw_ret, _) = owner
            .with_bif_ctx(|ctx: &mut BifCtx<'_>| {
                let pw = BifVal::from_raw_unchecked_call(
                    BIF_RAW,
                    alloc_binary_raw(&mut ctx.heap, b"password"),
                );
                let salt = BifVal::from_raw_unchecked_call(
                    BIF_RAW,
                    alloc_binary_raw(&mut ctx.heap, b"saltsalt12345678"),
                );
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                let args = [
                    BifVal::small(BIF_RAW, 1),
                    BifVal::small(BIF_RAW, m),
                    BifVal::small(BIF_RAW, 1),
                    pw,
                    salt,
                    BifVal::small(BIF_RAW, 0),
                    BifVal::small(BIF_RAW, 32),
                    BifVal::small(BIF_RAW, 128),
                    BifVal::small(BIF_RAW, 2),
                    BifVal::small(BIF_RAW, 0x13),
                ];
                cbif_argon2_hash(&mut env, &args)
                    .into_result()
                    .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
            })
            .unwrap();
        match raw_ret {
            Ok(w) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w)),
            Err(e) => BifRet::err(e),
        }
    }

    #[test]
    fn argon2_hash_and_encodedlen_reject_out_of_range_memory_exponent() {
        for m in [32_i64, 40_i64] {
            assert_eq!(
                run_argon2_hash_with_m(m)
                    .into_result()
                    .ok()
                    .and_then(|v| v.as_small()),
                Some(ARGON2_MEMORY_TOO_MUCH),
                "m={m} must not wrap into a smaller valid m_cost"
            );

            let mut owner = RegionOwner::with_capacity(256, 32);
            let atoms = AtomTable::with_bootstrap();
            let ets = EtsRegistry::new();
            let (enc_res, _) = owner
                .with_bif_ctx(|ctx| {
                    let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), &atoms, &ets);
                    let args = [
                        BifVal::small(BIF_RAW, 1),
                        BifVal::small(BIF_RAW, m),
                        BifVal::small(BIF_RAW, 1),
                        BifVal::small(BIF_RAW, 16),
                        BifVal::small(BIF_RAW, 32),
                        BifVal::small(BIF_RAW, 2),
                    ];
                    cbif_argon2_encodedlen(&mut env, &args)
                        .into_result()
                        .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
                })
                .unwrap();
            assert_eq!(enc_res, Err(BifErr::BadArg));
        }
    }
}
