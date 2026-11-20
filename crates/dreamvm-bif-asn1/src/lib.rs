//! BER/DER TLV encode and decode, plus PER bit-stream packing, for the
//! `asn1rt_nif` BIF surface that OTP's `:public_key` and `:ssl` applications
//! rely on.
//!
//! DREAM provides the three functions that OTP ships as the `asn1rt_nif`
//! NIF, registered through `CoreBifRegistration`:
//!
//! - `asn1rt_nif:decode_ber_tlv/1` decodes one BER TLV from a binary or
//!   iolist, returning `{TLV, Rest}`.
//! - `asn1rt_nif:encode_ber_tlv/1` encodes a TLV tree back to a binary.
//! - `asn1rt_nif:encode_per_complete/1` packs an OTP-internal PER instruction
//!   stream into its final byte-aligned binary.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod ber;
mod ber_document;
#[doc(hidden)]
pub mod core_bifs;
mod per;

#[doc(hidden)]
pub use core_bifs::*;
