//! Inverse-profile key-integer projection retained only for the old SRP
//! callback until that callback is removed. RSA crypt entry is owned by
//! `rsa_crypt_selected` in the selected runtime.

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};
use num_bigint::{BigUint, Sign};

/// Decode OTP's binary or integer key component for the remaining SRP caller.
pub(crate) fn key_integer_to_biguint(term: &Term) -> Result<BigUint, Exception> {
    match term.view() {
        ReprView::Binary(bytes) => Ok(BigUint::from_bytes_be(bytes)),
        ReprView::Int(value) if value >= 0 => Ok(BigUint::from(value as u64)),
        ReprView::Int(value) => Ok(BigUint::from_bytes_be(
            &num_bigint::BigInt::from(value).to_signed_bytes_be(),
        )),
        ReprView::BigInt(value) if value.sign() != Sign::Minus => Ok(value
            .to_biguint()
            .expect("a non-negative BigInt has an unsigned magnitude")),
        ReprView::BigInt(value) => Ok(BigUint::from_bytes_be(&value.to_signed_bytes_be())),
        _ => Err(Exception::error(Term::atom(
            "badarg".parse().expect("known atom"),
        ))),
    }
}
