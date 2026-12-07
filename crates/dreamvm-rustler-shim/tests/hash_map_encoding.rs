//! `HashMap` encoding rejects two Rust keys that encode to one term, as Rustler's
//! exact map constructor does, instead of keeping the later entry: Rustler unwraps
//! the constructor's error, so the call raises `error:nif_panicked`.

#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::collections::HashMap;

use dreamvm_core_bif::{BifErr, RegionOwnerBifExt};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_word::RawWord;
use rustler::core_rustler::runtime::{CoreResourceDomain, run_core_nif_with_exception};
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

/// What one NIF call that encodes a map produced.
struct Call {
    outcome: Result<(), BifErr>,
    raised: Option<RawWord>,
    /// The `(key, value)` pairs of the encoded map, sorted by key.
    entries: Vec<(String, i64)>,
    nif_panicked: RawWord,
}

fn encode_map(map: &HashMap<CaseBlind, i64>) -> Call {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let mut owner = RegionOwner::with_capacity(1024, 64);
    let mut raised = None;
    let mut entries = Vec::new();
    let (outcome, _) = owner
        .with_bif_ctx(|ctx| {
            run_core_nif_with_exception(ctx, &domain, None, &[], &mut raised, |env, _| {
                let term = map.encode(env);
                for key in ["a", "b"] {
                    if let Ok(value) = term.map_get(key.encode(env)) {
                        entries.push((key.to_owned(), value.decode::<i64>()?));
                    }
                }
                Ok(term)
            })
            .into_result()
            .map(|_| ())
        })
        .expect("with_bif_ctx");
    let nif_panicked = RawWord::atom(domain.atoms.intern("nif_panicked"));
    Call {
        outcome,
        raised,
        entries,
        nif_panicked,
    }
}

#[test]
fn distinct_keys_encode_to_a_map_holding_every_entry() {
    let distinct: HashMap<_, _> = [(CaseBlind("A"), 1), (CaseBlind("b"), 2)].into();
    let call = encode_map(&distinct);
    assert_eq!(call.outcome, Ok(()));
    assert_eq!(call.entries, [("a".to_owned(), 1), ("b".to_owned(), 2)]);
}

#[test]
fn keys_that_encode_alike_panic_the_call_as_rustler_does() {
    let colliding: HashMap<_, _> = [(CaseBlind("A"), 1), (CaseBlind("a"), 2)].into();
    let call = encode_map(&colliding);
    assert_eq!(call.outcome, Err(BifErr::BadArg));
    assert_eq!(call.raised, Some(call.nif_panicked));
}
