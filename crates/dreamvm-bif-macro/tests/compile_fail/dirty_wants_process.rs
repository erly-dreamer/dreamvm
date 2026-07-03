//! Compile-fail: `schedule = "dirty_*"` is incompatible with
//! `wants_process = true`. A dirty closure crosses a thread boundary and cannot
//! borrow the calling process / table; it carries owned args + the cancel token
//! only.

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_resources::cancel::CancelToken;
use dreamvm_term::Term;

#[bif(
    module = "zstd",
    name = "compress",
    arity = 1,
    cost = 1,
    schedule = "dirty_cpu",
    wants_process = true
)]
fn bif_compress(data: Vec<u8>, _token: CancelToken) -> Result<Term, Exception> {
    Ok(Term::binary(data))
}

fn main() {}
