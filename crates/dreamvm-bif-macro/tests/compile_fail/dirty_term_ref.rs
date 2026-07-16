//! Compile-fail: `TermRef` borrows a scheduler-owned term and therefore cannot
//! move to a dirty BIF's blocking worker. Detach it into `OwnedTerm` first.

use dreamvm_bif_macro::bif;
use dreamvm_nif::TermRef;
use dreamvm_resources::cancel::CancelToken;

#[bif(module = "codec", name = "inspect", arity = 1, cost = 1, schedule = "dirty_cpu")]
fn inspect(term: TermRef<'_>, _token: CancelToken) -> u64 {
    term.decode::<u64>().unwrap_or_default()
}

fn main() {}
