//! Compile-fail: a derived `DecodeRef` view still borrows its input term and
//! cannot move to a dirty BIF's blocking worker.

use dreamvm_bif_macro::bif;
use dreamvm_nif::DecodeRef;

#[derive(DecodeRef)]
struct Header<'a> {
    payload: &'a [u8],
}

#[bif(module = "codec", name = "header_size", arity = 1, cost = 1, schedule = "dirty_cpu")]
fn header_size(
    header: Header<'_>,
    _token: dreamvm_resources::cancel::CancelToken,
) -> u64 {
    header.payload.len() as u64
}

fn main() {}
