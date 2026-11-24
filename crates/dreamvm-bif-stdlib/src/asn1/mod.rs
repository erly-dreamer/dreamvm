//! BER/DER TLV encode and decode, plus PER bit-stream packing, for OTP's
//! `asn1rt_nif` BIF surface (`decode_ber_tlv/1`, `encode_ber_tlv/1`,
//! `encode_per_complete/1`).

#![forbid(unsafe_code)]

mod ber;
mod ber_document;
#[doc(hidden)]
pub mod core_bifs;
mod per;

#[doc(hidden)]
pub use core_bifs::core_bif_link_anchor;
