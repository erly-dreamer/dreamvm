//! `erlang:get_module_info/{1,2}` answer builder.
//!
//! `module_info_answer` is a pure function called by `dispatch_code_loading_bif`
//! for the `get_module_info` arms, and tested directly from the lib.rs test
//! module. `extract_prepared_code_bytes` is a helper for `finish_loading/1`.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_error::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_ir::PortableModuleTermRef;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::ReprView;
use dreamvm_term::Term;

/// Compute the answer for `erlang:get_module_info/{1,2}` against a loaded
/// module.
///
/// Pure function: takes the requested module atom, the resolved module, the
/// arity (1 = full proplist, 2 = single-key value), and the optional Key
/// argument for /2. Returns the BEAM answer or a `badarg` exception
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
///   the OTP answer for a stripped module.
/// - `compile`: `module.metadata.compile`, same shape as `attributes`,
///   from the CInf chunk. Lifted from `ParsedBeam::compile_info()`.
/// - `md5`: `module.metadata.md5` -- the `beam_lib:md5/1` digest from
///   the loader. 16-zero-byte `[u8; 16]` if the module was hand-
///   synthesised without a loader pass (rare; only test modules).
/// - `native`: always `false`: DREAM has no native (HiPE or JIT-ahead)
///   modules.
/// - `nifs` / `native_addresses`: empty lists; DREAM publishes no NIF or
///   native-address rows through module metadata.
///
/// Unknown Key on /2 raises `badarg` (BEAM-compat: OTP's
/// `module_info(unknown_key)` raises BADARG).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn module_info_answer(
    module_atom: &erly_symbols::Atom,
    owner: &ActivatedExecutionModule,
    stripped: bool,
    arity: u32,
    key_arg: Option<&Term>,
) -> Result<Term, Exception> {
    let module = owner.module();
    let atom = |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"));

    let exports_list = || -> Term {
        module
            .metadata
            .exports
            .iter()
            .rev()
            .fold(Term::nil(), |list, (name, arity)| {
                let pair = Term::tuple(vec![
                    Term::atom_indexed(
                        owner
                            .atom(*name)
                            .expect("an export name was activated with its module")
                            .clone(),
                    ),
                    Term::from(i64::from(*arity)),
                ]);
                Term::cons(pair, list)
            })
    };

    let functions_list = || -> Term {
        module
            .functions
            .iter()
            .rev()
            .fold(Term::nil(), |list, function| {
                let pair = Term::tuple(vec![
                    Term::atom_indexed(
                        owner
                            .atom(function.name)
                            .expect("a function name was activated with its module")
                            .clone(),
                    ),
                    Term::from(i64::from(function.arity)),
                ]);
                Term::cons(pair, list)
            })
    };

    let answer_for = |key: &str| -> Option<Term> {
        let metadata = |index| {
            let PortableModuleTermRef::Etf(value) = module.literal_image.get(index)? else {
                return None;
            };
            dreamvm_etf::etf_to_dream_unindexed(value).ok()
        };
        match key {
            "module" => Some(Term::atom(module_atom.clone())),
            "exports" => Some(exports_list()),
            "functions" => Some(functions_list()),
            "attributes" if stripped => Some(Term::nil()),
            "attributes" => Some(
                module
                    .metadata
                    .attributes
                    .and_then(metadata)
                    .unwrap_or_else(Term::nil),
            ),
            "compile" if stripped => Some(Term::nil()),
            "compile" => Some(
                module
                    .metadata
                    .compile
                    .and_then(metadata)
                    .unwrap_or_else(Term::nil),
            ),
            "md5" => Some(Term::binary(module.metadata.md5.to_vec())),
            "native" => Some(atom("false")),
            "nifs" | "native_addresses" => Some(Term::nil()),
            _ => None,
        }
    };

    if arity == 1 {
        // /1 returns the canonical proplist in OTP's order:
        // module, exports, attributes, compile, md5.
        let pairs = [
            ("module", answer_for("module").unwrap()),
            ("exports", answer_for("exports").unwrap()),
            ("attributes", answer_for("attributes").unwrap()),
            ("compile", answer_for("compile").unwrap()),
            ("md5", answer_for("md5").unwrap()),
        ];
        let mut list = Term::nil();
        for (k, v) in pairs.into_iter().rev() {
            let pair = Term::tuple(vec![atom(k), v]);
            list = Term::cons(pair, list);
        }
        Ok(list)
    } else {
        // /2 -- single-key answer.
        let Some(key_arg) = key_arg else {
            return Err(Exception::badarg_no_interner());
        };
        let ReprView::Atom(key) = key_arg.view() else {
            return Err(Exception::badarg_no_interner());
        };
        match answer_for(key.atom().as_str()) {
            Some(v) => Ok(v),
            None => Err(Exception::badarg_no_interner()),
        }
    }
}

/// CONSUME the prepared-code REFERENCE `erlang:prepare_loading/2` returned,
/// yielding the validated image it names.
///
/// The handle is a reference (OTP: `-opaque prepared_code() :: reference()`), and
/// the loader state lives in the supplied VM-owned registry -- the same shape
/// as OTP's magic ref onto an `erts_alloc_loader_state` allocation. Passing the
/// registry explicitly keeps the load correct after a yield or scheduler move.
/// The load spends it exactly once.
///
/// Returns `(bytes, module_atom)` on success. `Err(())` if the term is not a
/// reference or names no live entry (a double `finish_loading` on one handle);
/// the caller maps that to `badarg`.
pub(crate) fn extract_prepared_code_bytes(
    registry: &dreamvm_bif_erlang::prepared_code::PreparedCodeRegistry,
    handle: &Term,
) -> Result<(Vec<u8>, erly_symbols::Atom), ()> {
    let ReprView::Ref(r) = handle.view() else {
        return Err(());
    };
    registry
        .take(r)
        .map(|(module, beam)| (beam, module))
        .ok_or(())
}
