//! `HashMap` encoding rejects two Rust keys that encode to one term, as Rustler's
//! exact map constructor does, instead of keeping the later entry.

#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::collections::HashMap;

use dreamvm_core_bif::RegionOwnerBifExt;
use dreamvm_core_heap::RegionOwner;
use rustler::core_rustler::runtime::{CoreResourceDomain, run_core_nif};
use rustler::core_rustler::{Encoder, Env, Term};

/// A key whose encoding ignores ASCII case, so `"A"` and `"a"` are distinct Rust
/// keys but one term.
#[derive(PartialEq, Eq, Hash)]
struct CaseBlind(&'static str);

impl Encoder for CaseBlind {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.0.to_ascii_lowercase().encode(env)
    }
}

/// Encode `map` in one NIF call; `None` when the call failed.
fn encode_len(map: &HashMap<CaseBlind, i64>) -> Option<usize> {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let mut owner = RegionOwner::with_capacity(1024, 64);
    let mut len = None;
    let (failed, _) = owner
        .with_bif_ctx(|ctx| {
            run_core_nif(ctx, &domain, None, &[], |env, _| {
                let term = map.encode(env);
                len = term.map_size().ok();
                Ok(term)
            })
            .is_err()
        })
        .expect("with_bif_ctx");
    (!failed).then_some(len?)
}

#[test]
fn keys_that_encode_alike_are_a_badarg_not_an_overwrite() {
    let distinct: HashMap<_, _> = [(CaseBlind("A"), 1), (CaseBlind("b"), 2)].into();
    assert_eq!(encode_len(&distinct), Some(2));

    let colliding: HashMap<_, _> = [(CaseBlind("A"), 1), (CaseBlind("a"), 2)].into();
    assert_eq!(encode_len(&colliding), None);
}
