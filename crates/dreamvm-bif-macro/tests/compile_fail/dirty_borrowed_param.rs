//! Compile-fail: a dirty BIF argument must be an OWNED type. A borrowed
//! parameter (`&[u8]`) aliases the input `Term`'s heap backing and cannot cross
//! the thread boundary onto the blocking pool, so the macro rejects it with a
//! clear, spanned error rather than let it surface as an opaque "closure is not
//! Send" failure in the generated code.

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_resources::cancel::CancelToken;
use dreamvm_term::Term;

#[bif(module = "zstd", name = "compress", arity = 1, cost = 1, schedule = "dirty_cpu")]
fn bif_compress(data: &[u8], _token: CancelToken) -> Result<Term, Exception> {
    Ok(Term::binary(data.to_vec()))
}

fn main() {}
