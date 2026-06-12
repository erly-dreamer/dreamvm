//! `erlang:get_module_info/{1,2}` answer builder.
//!
//! `module_info_answer` is a pure function called by `dispatch_code_loading_bif`
//! for the `get_module_info` arms, and tested directly from the lib.rs test
//! module. `extract_prepared_code_bytes` is a helper for `finish_loading/1`.

use dreamvm_error::Exception;
use dreamvm_ir::DreamModule;
use dreamvm_term::{Repr, Term};

/// Compute the answer for `erlang:get_module_info/{1,2}` against a loaded
/// module.
///
/// Pure function: takes the requested module atom, the resolved module, the
/// arity (1 = full proplist, 2 = single-key value), and the optional Key
/// argument for /2. Returns the BEAM-faithful answer or a `badarg` exception
/// on invalid Key shape or unknown Key (for /2).
///
/// Data sources:
/// - `module`: the resolved atom (arg 0).
/// - `exports`: `module.metadata.exports` -- the ExpT chunk subset, in
///   chunk order (`{Name, Arity}` tuples).
/// - `functions`: ALL functions from `module.functions` -- distinct from
///   `exports` per OTP `module_info(functions)` semantics; the previous
///   implementation aliased them which silently lost the public/private
///   distinction.
/// - `attributes`: `module.metadata.attributes` -- the lowered Attr-chunk
///   term. `None` (chunk absent / stripped) maps to `[]`, which is the
///   OTP-faithful answer for a stripped module.
/// - `compile`: `module.metadata.compile` -- same shape as `attributes`,
///   from the CInf chunk. Lifted from `ParsedBeam::compile_info()`
///   during Phase 3 once `get_module_info` surfaced as a real consumer.
/// - `md5`: `module.metadata.md5` -- the `beam_lib:md5/1` digest from
///   the loader. 16-zero-byte `[u8; 16]` if the module was hand-
///   synthesised without a loader pass (rare; only test modules).
/// - `native`: always `false` -- DREAM has no native (HiPE / JIT-ahead)
///   modules at v0.5.
/// - `nifs` / `deprecated`: empty list -- no NIFs at v0.5; deprecated
///   attribute decode is a separate concern that runs off `attributes`.
///
/// Unknown Key on /2 raises `badarg` (BEAM-compat: OTP's
/// `module_info(unknown_key)` raises BADARG).
pub(crate) fn module_info_answer(
    module_atom: &erly_symbols::Atom,
    module: &DreamModule,
    arity: u32,
    key_arg: Option<&Term>,
) -> Result<Term, Exception> {
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));

    // Build the {Name, Arity}-pair list from an iterator of (Term, Arity).
    // Iterates in reverse so the cons-built list ends in source order.
    let pair_list = |pairs: Vec<(Term, u32)>| -> Term {
        let mut acc = Term(Repr::Nil);
        for (name, arity) in pairs.into_iter().rev() {
            let pair = Term(Repr::Tuple(Box::new(vec![
                name,
                Term::from(i64::from(arity)),
            ])));
            acc = Term(Repr::Cons(Box::new((pair, acc))));
        }
        acc
    };

    let exports_list = || -> Term {
        pair_list(
            module
                .metadata
                .exports
                .iter()
                .map(|(name, arity)| (Term::atom(name.atom().clone()), *arity))
                .collect(),
        )
    };

    let functions_list = || -> Term {
        pair_list(
            module
                .functions
                .iter()
                .map(|f| (Term::atom(f.name.atom().clone()), f.arity))
                .collect(),
        )
    };

    let answer_for = |key: &str| -> Option<Term> {
        match key {
            "module" => Some(Term::atom(module_atom.clone())),
            "exports" => Some(exports_list()),
            "functions" => Some(functions_list()),
            "attributes" => Some(
                module
                    .metadata
                    .attributes
                    .clone()
                    .unwrap_or_else(|| Term(Repr::Nil)),
            ),
            "compile" => Some(
                module
                    .metadata
                    .compile
                    .clone()
                    .unwrap_or_else(|| Term(Repr::Nil)),
            ),
            "md5" => Some(Term::binary(module.metadata.md5.to_vec())),
            "native" => Some(atom("false")),
            "nifs" | "deprecated" => Some(Term(Repr::Nil)),
            _ => None,
        }
    };

    if arity == 1 {
        // /1 returns the canonical proplist in OTP's order:
        // module, exports, attributes, compile, native, md5.
        let pairs: Vec<(&str, Term)> = vec![
            ("module", answer_for("module").unwrap()),
            ("exports", answer_for("exports").unwrap()),
            ("attributes", answer_for("attributes").unwrap()),
            ("compile", answer_for("compile").unwrap()),
            ("native", answer_for("native").unwrap()),
            ("md5", answer_for("md5").unwrap()),
        ];
        let mut list = Term(Repr::Nil);
        for (k, v) in pairs.into_iter().rev() {
            let pair = Term(Repr::Tuple(Box::new(vec![atom(k), v])));
            list = Term(Repr::Cons(Box::new((pair, list))));
        }
        Ok(list)
    } else {
        // /2 -- single-key answer.
        let key = match key_arg.map(|t| &t.0) {
            Some(Repr::Atom(a)) => a.atom().as_str().to_string(),
            _ => return Err(Exception::badarg_no_interner()),
        };
        match answer_for(&key) {
            Some(v) => Ok(v),
            None => Err(Exception::badarg_no_interner()),
        }
    }
}

/// Extract the BEAM bytes and module atom from a `{'$dream_prepared_code', Mod,
/// Binary}` handle produced by `erlang:prepare_loading/2`.
///
/// Returns `(bytes, module_atom)` on success. Returns `Err(())` on shape mismatch;
/// the caller maps this to `badarg`.
pub(crate) fn extract_prepared_code_bytes(
    handle: &Term,
) -> Result<(Vec<u8>, erly_symbols::Atom), ()> {
    let Repr::Tuple(elems) = &handle.0 else {
        return Err(());
    };
    if elems.len() != 3 {
        return Err(());
    }
    let Repr::Atom(sentinel) = &elems[0].0 else {
        return Err(());
    };
    if sentinel.atom().as_str() != "$dream_prepared_code" {
        return Err(());
    }
    let Repr::Atom(mod_atom_idx) = &elems[1].0 else {
        return Err(());
    };
    let mod_atom = mod_atom_idx.atom().clone();
    match &elems[2].0 {
        Repr::Binary(b) => Ok(((**b).clone(), mod_atom)),
        _ => Err(()),
    }
}
