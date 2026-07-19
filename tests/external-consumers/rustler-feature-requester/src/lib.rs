//! External proof for the safe explicit Rustler 0.37.4 feature spellings.

/// Root and `types` paths exist when feature unification enables `big_integer`.
pub fn big_integer_paths() -> (rustler::BigInt, rustler::types::BigInt) {
    (
        rustler::BigInt::from(1_u8),
        rustler::types::BigInt::from(2_u8),
    )
}

/// The complete high-level serde topology resolves when feature unification
/// enables `serde`, including both the module and root wrapper paths.
pub fn serde_paths<'a>(
    env: rustler::Env<'a>,
    term: rustler::Term<'a>,
) -> Result<(rustler::Term<'a>, bool), rustler::serde::Error> {
    let decoded = rustler::serde::from_term::<bool>(term)?;
    let encoded = rustler::serde::to_term(env, decoded)?;
    let _: rustler::serde::Deserializer<'a> = term.into();
    let _: rustler::serde::Serializer<'a> = env.into();
    let _: rustler::Atom = rustler::serde::atoms::nil();
    let rustler::SerdeTerm(wrapped) = rustler::SerdeTerm(decoded);
    Ok((encoded, wrapped))
}
