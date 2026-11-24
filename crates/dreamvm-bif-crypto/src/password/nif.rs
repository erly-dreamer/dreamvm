//! Pure parameter validation, PHC parsing, base64/hex, and error-message helpers
//! shared by `:bcrypt_elixir` and `:argon2_elixir` `core_bifs`.

use argon2::{Algorithm, Params};
use base64::Engine;

const BCRYPT_SALTSPACE: usize = 29;
const ARGON2_VERSION_13: u32 = 0x13;

const ARGON2_OUTPUT_TOO_SHORT: i64 = -2;
const ARGON2_OUTPUT_TOO_LONG: i64 = -3;
const ARGON2_SALT_TOO_SHORT: i64 = -6;
const ARGON2_SALT_TOO_LONG: i64 = -7;
const ARGON2_TIME_TOO_SMALL: i64 = -12;
const ARGON2_MEMORY_TOO_LITTLE: i64 = -14;
const ARGON2_LANES_TOO_FEW: i64 = -16;
const ARGON2_LANES_TOO_MANY: i64 = -17;
const ARGON2_MEMORY_ALLOCATION_ERROR: i64 = -22;
const ARGON2_INCORRECT_TYPE: i64 = -26;
const ARGON2_ENCODING_FAIL: i64 = -31;
const ARGON2_DECODING_FAIL: i64 = -32;
#[cfg(test)]
const ARGON2_VERIFY_MISMATCH: i64 = -35;

fn try_default_vec<T: Clone + Default>(len: usize) -> Result<Vec<T>, ()> {
    let mut values = Vec::new();
    values.try_reserve_exact(len).map_err(|_| ())?;
    values.resize(len, T::default());
    Ok(values)
}

fn try_empty_vec<T>(capacity: usize) -> Result<Vec<T>, ()> {
    let mut values = Vec::new();
    values.try_reserve_exact(capacity).map_err(|_| ())?;
    Ok(values)
}

/// Parse a 29-byte bcrypt salt string `$2{minor}${NN}${22-char-b64}` into
/// `(minor_char, cost, raw_16_byte_salt)`.
pub(crate) fn parse_bcrypt_salt(salt: &str) -> Option<(u8, u32, [u8; 16])> {
    let b = salt.as_bytes();
    if b.len() != BCRYPT_SALTSPACE || b[0] != b'$' || b[1] != b'2' || b[3] != b'$' || b[6] != b'$' {
        return None;
    }
    let minor_char = b[2];
    if minor_char != b'a' && minor_char != b'b' {
        return None;
    }
    let cost: u32 = salt.get(4..6)?.parse().ok()?;
    let raw = bcrypt::BASE_64.decode(salt.get(7..)?).ok()?;
    let arr: [u8; 16] = raw.try_into().ok()?;
    Some((minor_char, cost, arr))
}

pub(crate) fn validate_argon2_hash(
    t_cost: u32,
    m_cost: u32,
    parallelism: u32,
    salt_len: usize,
    hash_len: u32,
    type_int: u32,
) -> Option<i64> {
    if hash_len < Params::MIN_OUTPUT_LEN as u32 {
        return Some(ARGON2_OUTPUT_TOO_SHORT);
    }
    if salt_len < 8 {
        return Some(ARGON2_SALT_TOO_SHORT);
    }
    if m_cost < Params::MIN_M_COST || m_cost < parallelism.wrapping_mul(8) {
        return Some(ARGON2_MEMORY_TOO_LITTLE);
    }
    if t_cost == 0 {
        return Some(ARGON2_TIME_TOO_SMALL);
    }
    if parallelism == 0 {
        return Some(ARGON2_LANES_TOO_FEW);
    }
    if parallelism > Params::MAX_P_COST {
        return Some(ARGON2_LANES_TOO_MANY);
    }
    if argon2_algo(type_int).is_none() {
        return Some(ARGON2_INCORRECT_TYPE);
    }
    None
}

pub(crate) struct ParsedArgon2Phc {
    pub(crate) version: u32,
    pub(crate) m_cost: u32,
    pub(crate) t_cost: u32,
    pub(crate) parallelism: u32,
    pub(crate) salt: Vec<u8>,
    pub(crate) expected: Vec<u8>,
}

pub(crate) fn parse_argon2_phc(
    encoded: &str,
    algorithm: Algorithm,
    password_len: usize,
) -> Result<ParsedArgon2Phc, i64> {
    let fields: Vec<&str> = encoded.split('$').collect();
    if fields.first() != Some(&"") {
        return Err(ARGON2_DECODING_FAIL);
    }
    let expected_ident = match algorithm {
        Algorithm::Argon2d => "argon2d",
        Algorithm::Argon2i => "argon2i",
        Algorithm::Argon2id => "argon2id",
    };
    if fields.get(1) != Some(&expected_ident) {
        return Err(ARGON2_DECODING_FAIL);
    }

    let (version, params_index, salt_index, hash_index) = match fields.as_slice() {
        [_, _, version, _, _, _] if version.starts_with("v=") => {
            (parse_argon2_decimal(&version[2..])?, 3, 4, 5)
        }
        [_, _, _, _, _] => (0x10, 2, 3, 4),
        _ => return Err(ARGON2_DECODING_FAIL),
    };
    if !matches!(version, 0x10 | ARGON2_VERSION_13) {
        return Err(ARGON2_INCORRECT_TYPE);
    }
    let mut params = fields[params_index].split(',');
    let m_cost = parse_argon2_parameter(params.next(), "m=")?;
    let t_cost = parse_argon2_parameter(params.next(), "t=")?;
    let parallelism = parse_argon2_parameter(params.next(), "p=")?;
    if params.next().is_some() {
        return Err(ARGON2_DECODING_FAIL);
    }

    let salt = decode_argon2_base64(fields[salt_index])?;
    let expected = decode_argon2_base64(fields[hash_index])?;
    if password_len > u32::MAX as usize {
        return Err(-5);
    }
    if let Some(code) = validate_argon2_hash(
        t_cost,
        m_cost,
        parallelism,
        salt.len(),
        u32::try_from(expected.len()).map_err(|_| ARGON2_OUTPUT_TOO_LONG)?,
        algorithm as u32,
    ) {
        return Err(code);
    }

    Ok(ParsedArgon2Phc {
        version,
        m_cost,
        t_cost,
        parallelism,
        salt,
        expected,
    })
}

fn parse_argon2_parameter(field: Option<&str>, prefix: &str) -> Result<u32, i64> {
    let field = field
        .and_then(|field| field.strip_prefix(prefix))
        .ok_or(ARGON2_DECODING_FAIL)?;
    parse_argon2_decimal(field)
}

fn parse_argon2_decimal(value: &str) -> Result<u32, i64> {
    if value.is_empty() || (value.starts_with('0') && value.len() != 1) {
        return Err(ARGON2_DECODING_FAIL);
    }
    value.parse().map_err(|_| ARGON2_DECODING_FAIL)
}

fn decode_argon2_base64(value: &str) -> Result<Vec<u8>, i64> {
    let capacity = value
        .len()
        .checked_mul(3)
        .and_then(|len| len.checked_div(4))
        .and_then(|len| len.checked_add(3))
        .ok_or(ARGON2_MEMORY_ALLOCATION_ERROR)?;
    let mut decoded = try_default_vec(capacity).map_err(|()| ARGON2_MEMORY_ALLOCATION_ERROR)?;
    let length = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode_slice(value, &mut decoded)
        .map_err(|_| ARGON2_DECODING_FAIL)?;
    decoded.truncate(length);
    Ok(decoded)
}

pub(crate) fn encode_argon2_base64(value: &[u8]) -> Result<Vec<u8>, i64> {
    let capacity = value
        .len()
        .checked_add(2)
        .and_then(|len| len.checked_div(3))
        .and_then(|len| len.checked_mul(4))
        .ok_or(ARGON2_MEMORY_ALLOCATION_ERROR)?;
    let mut encoded = try_default_vec(capacity).map_err(|()| ARGON2_MEMORY_ALLOCATION_ERROR)?;
    let length = base64::engine::general_purpose::STANDARD_NO_PAD
        .encode_slice(value, &mut encoded)
        .map_err(|_| ARGON2_ENCODING_FAIL)?;
    encoded.truncate(length);
    Ok(encoded)
}

pub(crate) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

pub(crate) fn argon2_compute_error(error: argon2::Error) -> i64 {
    match error {
        argon2::Error::MemoryTooLittle => ARGON2_MEMORY_TOO_LITTLE,
        argon2::Error::MemoryTooMuch => -15,
        argon2::Error::OutputTooShort => ARGON2_OUTPUT_TOO_SHORT,
        argon2::Error::OutputTooLong => ARGON2_OUTPUT_TOO_LONG,
        argon2::Error::PwdTooLong => -5,
        argon2::Error::SaltTooShort => ARGON2_SALT_TOO_SHORT,
        argon2::Error::SaltTooLong => ARGON2_SALT_TOO_LONG,
        argon2::Error::ThreadsTooFew => -28,
        argon2::Error::ThreadsTooMany => -29,
        argon2::Error::TimeTooSmall => ARGON2_TIME_TOO_SMALL,
        argon2::Error::AlgorithmInvalid => ARGON2_INCORRECT_TYPE,
        _ => ARGON2_MEMORY_ALLOCATION_ERROR,
    }
}

pub(crate) fn argon2_algo(type_int: u32) -> Option<Algorithm> {
    match type_int {
        0 => Some(Algorithm::Argon2d),
        1 => Some(Algorithm::Argon2i),
        2 => Some(Algorithm::Argon2id),
        _ => None,
    }
}

pub(crate) fn hex_lower(bytes: &[u8]) -> Result<Vec<u8>, ()> {
    use std::fmt::Write;

    let capacity = bytes.len().checked_mul(2).ok_or(())?;
    let mut s = String::from_utf8(try_empty_vec(capacity)?).expect("empty UTF-8 string");
    for b in bytes {
        write!(&mut s, "{b:02x}").expect("writing to a String cannot fail");
    }
    Ok(s.into_bytes())
}

pub(crate) fn argon2_encodedlen(
    t_cost: u32,
    m_cost: u32,
    parallelism: u32,
    saltlen: u32,
    hashlen: u32,
    type_int: u32,
) -> i64 {
    fn b64len(len: u32) -> u64 {
        let olen = u64::from(len.div_ceil(3)) * 4;
        match len % 3 {
            1 => olen - 2,
            2 => olen - 1,
            _ => olen,
        }
    }
    fn numlen(mut n: u32) -> u64 {
        let mut l = 1;
        while n >= 10 {
            n /= 10;
            l += 1;
        }
        l
    }
    let type_str_len = match type_int {
        0 => "argon2d".len() as u64,
        1 => "argon2i".len() as u64,
        _ => "argon2id".len() as u64,
    };
    let total = 1
        + type_str_len
        + 3
        + numlen(ARGON2_VERSION_13)
        + 3
        + numlen(m_cost)
        + 3
        + numlen(t_cost)
        + 3
        + numlen(parallelism)
        + 1
        + b64len(saltlen)
        + 1
        + b64len(hashlen)
        + 1;
    i64::from(total as i32)
}

pub(crate) fn argon2_error_message(code: i64) -> &'static str {
    match code {
        0 => "OK",
        -1 => "Output pointer is NULL",
        -2 => "Output is too short",
        -3 => "Output is too long",
        -4 => "Password is too short",
        -5 => "Password is too long",
        -6 => "Salt is too short",
        -7 => "Salt is too long",
        -8 => "Associated data is too short",
        -9 => "Associated data is too long",
        -10 => "Secret is too short",
        -11 => "Secret is too long",
        -12 => "Time cost is too small",
        -13 => "Time cost is too large",
        -14 => "Memory cost is too small",
        -15 => "Memory cost is too large",
        -16 => "Too few lanes",
        -17 => "Too many lanes",
        -18 => "Password pointer is NULL, but password length is not 0",
        -19 => "Salt pointer is NULL, but salt length is not 0",
        -20 => "Secret pointer is NULL, but secret length is not 0",
        -21 => "Associated data pointer is NULL, but ad length is not 0",
        -22 => "Memory allocation error",
        -23 => "The free memory callback is NULL",
        -24 => "The allocate memory callback is NULL",
        -25 => "Argon2_Context context is NULL",
        -26 => "There is no such version of Argon2",
        -27 => "Output pointer mismatch",
        -28 => "Not enough threads",
        -29 => "Too many threads",
        -30 => "Missing arguments",
        -31 => "Encoding failed",
        -32 => "Decoding failed",
        -33 => "Threading failure",
        -34 => "Some of encoded parameters are too long or too short",
        -35 => "The password does not match the supplied hash",
        _ => "Unknown error code",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bcrypt_salt_parser_preserves_pinned_shape() {
        let salt = bcrypt::BASE_64.encode([0x42_u8; 16]);
        let parsed = parse_bcrypt_salt(&format!("$2b$04${salt}"));
        assert_eq!(parsed, Some((b'b', 4, [0x42; 16])));
        assert!(parse_bcrypt_salt("$2x$04$invalid").is_none());
    }

    #[test]
    fn argon2_encoded_length_includes_c_terminator() {
        let length = argon2_encodedlen(2, 256, 1, 16, 32, 2);
        let phc = format!(
            "$argon2id$v=19$m=256,t=2,p=1${}${}",
            "A".repeat(22),
            "A".repeat(43)
        );
        assert_eq!(length as usize, phc.len() + 1);
    }

    #[test]
    fn argon2_encoded_length_sums_without_overflow_and_truncates_to_int() {
        let base = argon2_encodedlen(1, 256, 1, 0, 32, 2);
        assert_eq!(
            argon2_encodedlen(1, 256, 1, u32::MAX, 32, 2),
            base + 1_431_655_764
        );
        assert!(argon2_encodedlen(1, 256, 1, u32::MAX, u32::MAX, 2) < 0);
        assert_eq!(
            argon2_error_message(ARGON2_VERIFY_MISMATCH),
            "The password does not match the supplied hash"
        );
    }
}
