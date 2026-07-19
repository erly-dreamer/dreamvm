//! External proof for the safe explicit Rustler 0.37.4 feature spellings.

/// Root and `types` paths exist when feature unification enables `big_integer`.
pub fn big_integer_paths() -> (rustler::BigInt, rustler::types::BigInt) {
    (
        rustler::BigInt::from(1_u8),
        rustler::types::BigInt::from(2_u8),
    )
}
