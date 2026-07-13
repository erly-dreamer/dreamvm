//! Secure Remote Password key generation and agreement.
//!
//! OTP implements the public orchestration in `crypto.erl` and the modular
//! arithmetic in `lib/crypto/c_src/srp.c`. DREAM follows that split: this
//! module owns SRP-3/6/6a parameter derivation and public term shapes, while
//! the optional OpenSSL backend owns the constant-time BIGNUM operations.

#[cfg(not(feature = "c-openssl"))]
use crate::hash::atom_notsup;
#[cfg(not(feature = "c-openssl"))]
use dreamvm_error::Exception;
#[cfg(not(feature = "c-openssl"))]
use dreamvm_term::Term;

#[cfg(not(feature = "c-openssl"))]
fn notsup() -> Exception {
    Exception::error(Term::atom(atom_notsup().clone()))
}

/// Implement `crypto:generate_key(srp, Params, Private)`.
#[cfg(not(feature = "c-openssl"))]
pub(crate) fn generate(_params: &Term, _private: &Term) -> Result<Term, Exception> {
    Err(notsup())
}

/// Implement `crypto:compute_key(srp, OtherPublic, MyKeys, Params)`.
#[cfg(not(feature = "c-openssl"))]
pub(crate) fn compute(
    _other_public: &Term,
    _my_keys: &Term,
    _params: &Term,
) -> Result<Term, Exception> {
    Err(notsup())
}

#[cfg(feature = "c-openssl")]
pub(crate) use imp::{compute, generate};

#[cfg(feature = "c-openssl")]
mod imp {
    use std::sync::OnceLock;

    use dreamvm_error::Exception;
    use dreamvm_term::{ReprView, Term};
    use erly_symbols::Atom;
    use rand::RngCore;
    use sha1::{Digest, Sha1};

    use crate::backend;
    use crate::hash::atom_badarg;
    use crate::pubkey::key_integer_to_biguint;

    fn atom_error() -> &'static Atom {
        static ATOM: OnceLock<Atom> = OnceLock::new();
        ATOM.get_or_init(|| Atom::from_utf8(b"error").expect("ascii atom"))
    }

    fn badarg() -> Exception {
        Exception::error(Term::atom(atom_badarg().clone()))
    }

    fn function_clause() -> Exception {
        Exception::function_clause_no_interner()
    }

    fn is_undefined(term: &Term) -> bool {
        matches!(term.view(), ReprView::Atom(atom) if atom.atom().as_str() == "undefined")
    }

    fn list(items: impl IntoIterator<Item = Term>) -> Term {
        let items: Vec<_> = items.into_iter().collect();
        items
            .into_iter()
            .rev()
            .fold(Term::nil(), |tail, head| Term::cons(head, tail))
    }

    fn collect_list(term: &Term) -> Result<Vec<Term>, Exception> {
        let mut items = Vec::new();
        let mut cursor = term;
        loop {
            match cursor.view() {
                ReprView::Nil => return Ok(items),
                ReprView::Cons(head, tail) => {
                    items.push(head.clone());
                    cursor = tail;
                }
                _ => return Err(function_clause()),
            }
        }
    }

    fn role_and_items(params: &Term) -> Result<(String, Vec<Term>), Exception> {
        match params.view() {
            ReprView::Tuple(parts) if parts.len() == 2 => {
                let role = match parts[0].view() {
                    ReprView::Atom(atom) => atom.atom().as_str().to_owned(),
                    _ => return Err(function_clause()),
                };
                Ok((role, collect_list(&parts[1])?))
            }
            _ => Err(function_clause()),
        }
    }

    fn tuple2_parts(term: &Term) -> Result<(Term, Term), Exception> {
        match term.view() {
            ReprView::Tuple(parts) if parts.len() == 2 => Ok((parts[0].clone(), parts[1].clone())),
            _ => Err(function_clause()),
        }
    }

    /// Binary check corresponding to an Erlang clause guard.
    fn guarded_binary(term: &Term) -> Result<&[u8], Exception> {
        match term.view() {
            ReprView::Binary(bytes) => Ok(bytes),
            _ => Err(function_clause()),
        }
    }

    /// Binary check corresponding to `get_bn_from_bin` inside OTP's NIF.
    fn backend_binary(term: &Term) -> Result<&[u8], Exception> {
        match term.view() {
            ReprView::Binary(bytes) => Ok(bytes),
            _ => Err(badarg()),
        }
    }

    fn atom_name(term: &Term) -> Result<&str, Exception> {
        match term.view() {
            ReprView::Atom(atom) => Ok(atom.atom().as_str()),
            _ => Err(function_clause()),
        }
    }

    fn ensure_integer_binary(term: &Term) -> Result<Vec<u8>, Exception> {
        match term.view() {
            ReprView::Binary(bytes) => Ok(bytes.to_vec()),
            _ => Ok(key_integer_to_biguint(term)?.to_bytes_be()),
        }
    }

    fn random_private() -> Vec<u8> {
        let mut private = vec![0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut private);
        private
    }

    fn pad_to(width: usize, value: &[u8]) -> Result<Vec<u8>, Exception> {
        if width == 0 {
            return Err(badarg());
        }
        let padding = (width - value.len() % width) % width;
        let mut padded = vec![0u8; padding];
        padded.extend_from_slice(value);
        Ok(padded)
    }

    fn multiplier(version: &str, generator: &[u8], prime: &[u8]) -> Result<Vec<u8>, Exception> {
        match version {
            "3" => Ok(vec![1]),
            "6" => Ok(vec![3]),
            "6a" => {
                let mut hash = Sha1::new();
                hash.update(prime);
                hash.update(pad_to(prime.len(), generator)?);
                Ok(hash.finalize().to_vec())
            }
            _ => Err(function_clause()),
        }
    }

    fn default_scrambler(
        version: &str,
        user_public: &[u8],
        host_public: &[u8],
        prime_width: usize,
    ) -> Result<Vec<u8>, Exception> {
        match version {
            "3" => Ok(Sha1::digest(host_public)[..4].to_vec()),
            "6" | "6a" => {
                let mut hash = Sha1::new();
                hash.update(pad_to(prime_width, user_public)?);
                hash.update(pad_to(prime_width, host_public)?);
                Ok(hash.finalize().to_vec())
            }
            _ => Err(function_clause()),
        }
    }

    fn scrambler(
        tail: &[Term],
        version: &str,
        user_public: &[u8],
        host_public: &[u8],
        prime_width: usize,
    ) -> Result<Vec<u8>, Exception> {
        match tail {
            [] => default_scrambler(version, user_public, host_public, prime_width),
            [value] => Ok(backend_binary(value)?.to_vec()),
            values => Err(Exception::case_clause_no_interner(list(
                values.iter().cloned(),
            ))),
        }
    }

    fn computation_result(value: Option<Vec<u8>>) -> Term {
        match value {
            Some(bytes) => Term::binary(bytes),
            None => Term::atom(atom_error().clone()),
        }
    }

    /// Implement `crypto:generate_key(srp, Params, Private)`.
    pub(crate) fn generate(params: &Term, private: &Term) -> Result<Term, Exception> {
        let (role, items) = role_and_items(params)?;
        match (role.as_str(), items.as_slice()) {
            ("user", [generator_term, prime_term, version_term]) => {
                let generator = guarded_binary(generator_term)?;
                let prime = guarded_binary(prime_term)?;
                let _version = atom_name(version_term)?;
                let (private_bytes, private_out) = if is_undefined(private) {
                    let bytes = random_private();
                    (bytes.clone(), Term::binary(bytes))
                } else {
                    (ensure_integer_binary(private)?, private.clone())
                };
                match backend::srp_user_public(generator, &private_bytes, prime) {
                    Some(public) => Ok(Term::tuple(vec![Term::binary(public), private_out])),
                    None => Ok(Term::atom(atom_error().clone())),
                }
            }
            ("host", [verifier_term, generator_term, prime_term, version_term]) => {
                let verifier = guarded_binary(verifier_term)?;
                let generator = guarded_binary(generator_term)?;
                let prime = guarded_binary(prime_term)?;
                let version = atom_name(version_term)?;
                let multiplier = multiplier(version, generator, prime)?;
                let private_bytes = if is_undefined(private) {
                    random_private()
                } else {
                    ensure_integer_binary(private)?
                };
                match backend::srp_host_public(
                    &multiplier,
                    verifier,
                    generator,
                    &private_bytes,
                    prime,
                ) {
                    Some(public) => Ok(Term::tuple(vec![
                        Term::binary(public),
                        Term::binary(private_bytes),
                    ])),
                    None => Ok(Term::atom(atom_error().clone())),
                }
            }
            _ => Err(function_clause()),
        }
    }

    /// Implement `crypto:compute_key(srp, OtherPublic, MyKeys, Params)`.
    pub(crate) fn compute(
        other_public: &Term,
        my_keys: &Term,
        params: &Term,
    ) -> Result<Term, Exception> {
        let (my_public, my_private) = tuple2_parts(my_keys)?;
        let (role, items) = role_and_items(params)?;

        match (role.as_str(), items.as_slice()) {
            (
                "user",
                [
                    derived_term,
                    prime_term,
                    generator_term,
                    version_term,
                    tail @ ..,
                ],
            ) => {
                let derived_key = backend_binary(derived_term)?;
                let prime = guarded_binary(prime_term)?;
                let generator = guarded_binary(generator_term)?;
                let version = atom_name(version_term)?;
                let host_public = ensure_integer_binary(other_public)?;
                let user_public = ensure_integer_binary(&my_public)?;
                let private = ensure_integer_binary(&my_private)?;
                let multiplier = multiplier(version, generator, prime)?;
                let scrambler = scrambler(tail, version, &user_public, &host_public, prime.len())?;
                Ok(computation_result(backend::srp_user_secret(
                    &private,
                    &scrambler,
                    &host_public,
                    &multiplier,
                    generator,
                    derived_key,
                    prime,
                )))
            }
            ("host", [verifier_term, prime_term, version_term, tail @ ..]) => {
                let verifier = guarded_binary(verifier_term)?;
                let prime = guarded_binary(prime_term)?;
                let version = atom_name(version_term)?;
                let user_public = ensure_integer_binary(other_public)?;
                let host_public = ensure_integer_binary(&my_public)?;
                let private = ensure_integer_binary(&my_private)?;
                let scrambler = scrambler(tail, version, &user_public, &host_public, prime.len())?;
                Ok(computation_result(backend::srp_host_secret(
                    verifier,
                    &private,
                    &scrambler,
                    &user_public,
                    prime,
                )))
            }
            _ => Err(function_clause()),
        }
    }
}
