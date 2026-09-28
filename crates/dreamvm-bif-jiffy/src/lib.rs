//! Encode and decode JSON through the selected `jiffy` BIF provider.
//!
//! BEAM applications call `jiffy:encode/{1,2}` and `jiffy:decode/{1,2}` with
//! the EJSON values and options supported by jiffy 2.0.1. For example:
//!
//! ```erlang
//! jiffy:decode(jiffy:encode(#{answer => 42}), [return_maps]).
//! ```
//!
//! The selected provider registers these functions through the BIF inventory.
//! It retains process values as opaque roots while encoding and decoding in
//! bounded continuation slices. Unknown options raise `badarg`; malformed JSON
//! raises jiffy's position and fault-atom reason. Finite float output uses
//! serde_json's formatter, so some equivalent values have a different decimal
//! spelling from jiffy.

mod selected;

pub use selected::{DECODE_COST, ENCODE_COST};

/// Retain the selected Jiffy lexical provider in the final binary.
///
/// The facade calls this link anchor before collecting the BIF inventory.
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        selected::bif_encode_selected_shim as *const (),
        selected::bif_encode2_selected_shim as *const (),
        selected::bif_decode_selected_shim as *const (),
        selected::bif_decode2_selected_shim as *const (),
    ];
    core::hint::black_box(providers).len()
}
