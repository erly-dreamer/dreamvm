//! `rules` -- acceptance element 6, the INLINE rung: a typed BEAM import called
//! from a native hot path, and the R6 fault contract it lives under
//! (`docs/rust-interop/06-imports.md`, `09-acceptance.md`).
//!
//! # The seam
//!
//! `#[beam_module]` / `#[import]` turn a body-less Rust signature into a typed
//! call INTO Elixir. The Tokenboard's scoring rule -- how much a token is worth
//! -- is POLICY, so it lives in Elixir (`DreamAcceptance.Rules`) where it can be
//! reloaded on a running node; the tokenizer that applies it, thousands of times
//! per document, is Rust. That split is the entire point of the element: the hot
//! loop is native, the rule it consults is live BEAM code.
//!
//! [`score`] is the hot path. It runs the import on **Rung 1**
//! ([`#[import(inline)]`]): the callee executes on the CALLER's process, the
//! caller's reductions, and the caller's fate -- no helper process, no message
//! round trip. The host is [`EnvImportHost`], the in-scheduler import host, which
//! is reachable precisely because [`score`] is a `#[bif(wants_env = true)]` body
//! holding an `Env`.
//!
//! # The R6 fault contract, exercised rather than described
//!
//! An inline callee runs on the caller's own stack, so it has nowhere to park:
//! a `receive` (or any trap) inside it is a genuine, catchable user error --
//! `error:{inline_apply_suspended, {M, F, A}}` (substrate delta R6). The
//! `EnvImportHost` recognises that reason structurally and hands the Rust caller
//! [`ImportInfraError::InlineSuspended`], whose message says what to do about it
//! ("demote it off `inline`").
//!
//! [`score_suspending`] deliberately calls an Elixir function that DOES suspend
//! (`DreamAcceptance.Rules.suspending_weight/1` blocks in a `receive`), so the
//! demo can show the fault firing rather than assert that it would. A contract
//! nothing ever exercises is a comment.

use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::EnvOps;
use dreamvm_error::Exception;
use dreamvm_messaging::EnvImportHost;
use dreamvm_nif::{Bytes, ImportError, ImportInfraError, beam_module};
use dreamvm_term::{ReprView, Term};

// The scoring policy, in Elixir. Its Rust face is a body-less signature; the
// bodies live in `acceptance/phoenix_app/lib/dream_acceptance/rules.ex`.
//
// Both imports are declared `inline` (Rung 1): they are called from a native hot
// loop and must not pay a process hop per token. `weight/1` is the real policy;
// `suspending_weight/1` blocks in a `receive` and exists to fire the R6 fault
// (see `score_suspending`).
//
// (The doc comments live out here rather than on the items: `#[beam_module]`
// parses the module body itself and expects bare signatures.)
#[beam_module("Elixir.DreamAcceptance.Rules")]
mod policy {
    #[import(inline)]
    fn weight(token: dreamvm_nif::Bytes) -> i64;

    #[import(inline)]
    fn suspending_weight(token: dreamvm_nif::Bytes) -> i64;
}

/// `ExTokenize.score/1` -- score a document by summing its tokens' weights.
///
/// The hot path: tokenize natively, then call the Elixir scoring policy ONCE PER
/// TOKEN through an `#[import(inline)]`. On a stock BEAM NIF this loop would be
/// impossible (a NIF cannot call back into Erlang without scheduling), which is
/// exactly the ergonomic v0.8 exists to deliver.
///
/// stability: experimental (demo surface, not a `dreamvm:*` API)
#[bif(
    module = "Elixir.ExTokenize",
    name = "score",
    arity = 1,
    cost = 200,
    wants_env = true
)]
fn score(env: &mut dyn EnvOps, doc: Term) -> Result<Term, Exception> {
    let ReprView::Binary(bytes) = doc.view() else {
        return Err(Exception::badarg_no_interner());
    };
    let tokens: Vec<Vec<u8>> = bytes
        .split(|b| b.is_ascii_whitespace())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_vec())
        .collect();

    let host = EnvImportHost::new(env);
    let mut total: i64 = 0;
    for token in tokens {
        match policy::weight(&host, Bytes::from(token)) {
            Ok(w) => total += w,
            // The import boundary failed (the module was reloaded without the
            // export, the callee crashed, the callee suspended). A scoring pass
            // that silently skipped tokens would be worse than an error, so this
            // surfaces as the raise the caller can see.
            Err(e) => return Err(import_error_to_exception(&e)),
        }
    }
    Ok(Term::int(total))
}

/// `ExTokenize.score_suspending/1` -- the R6 FAULT PROBE.
///
/// Identical to [`score`] except that it imports the Elixir weight function that
/// blocks in a `receive`. An inline callee has nowhere to park, so the
/// interpreter raises `error:{inline_apply_suspended, {M, F, A}}`, the host types
/// it as [`ImportInfraError::InlineSuspended`], and this body re-raises it as the
/// atom `inline_apply_suspended` so BEAM code (and the acceptance test) can see
/// the contract fire.
///
/// It answers `{error, inline_apply_suspended}` rather than raising, because the
/// demo's point is that the fault is CATCHABLE and NAMED -- a VM that deadlocked,
/// or that killed the caller with an opaque reason, would be the failure this
/// exists to rule out.
///
/// stability: experimental (demo surface, not a `dreamvm:*` API)
#[bif(
    module = "Elixir.ExTokenize",
    name = "score_suspending",
    arity = 1,
    cost = 200,
    wants_env = true
)]
fn score_suspending(env: &mut dyn EnvOps, doc: Term) -> Result<Term, Exception> {
    let ReprView::Binary(bytes) = doc.view() else {
        return Err(Exception::badarg_no_interner());
    };
    let token = Bytes::from(bytes.to_vec());

    let host = EnvImportHost::new(env);
    match policy::suspending_weight(&host, token) {
        Ok(w) => Ok(Term::tuple2(atom("ok"), Term::int(w))),
        Err(ImportError::Eval(ImportInfraError::InlineSuspended { .. })) => {
            Ok(Term::tuple2(atom("error"), atom("inline_apply_suspended")))
        }
        Err(e) => Err(import_error_to_exception(&e)),
    }
}

/// Map an import-boundary failure onto the exception BEAM sees.
///
/// Each infrastructure failure keeps its own name: a caller that gets `undef`
/// knows a reload broke its import, and one that gets `inline_apply_suspended`
/// knows to demote the import off `inline`. Flattening them all into `badarg`
/// would throw away the entire point of the composite error type.
fn import_error_to_exception<E>(e: &ImportError<E>) -> Exception {
    let reason = match e {
        ImportError::Business(_) => atom("import_failed"),
        ImportError::Eval(ImportInfraError::Undef { .. }) => atom("undef"),
        ImportError::Eval(ImportInfraError::InlineSuspended { .. }) => {
            atom("inline_apply_suspended")
        }
        ImportError::Eval(ImportInfraError::Timeout) => atom("timeout"),
        ImportError::Eval(_) => atom("import_failed"),
    };
    Exception::error(reason)
}

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::known(name))
}

#[cfg(test)]
mod tests {
    use dreamvm_nif::imports::registered_imports;

    /// Both imports reach the `inventory` set that boot / reload validation and
    /// `dreamvm:native_info` walk -- and both are declared INLINE, which is the
    /// property that puts them on Rung 1 (the caller's own reductions) rather
    /// than on an eval-backed helper.
    #[test]
    fn the_scoring_imports_are_registered_as_inline() {
        let ours: Vec<_> = registered_imports()
            .filter(|r| r.module == "Elixir.DreamAcceptance.Rules")
            .collect();
        assert_eq!(ours.len(), 2, "both scoring imports must register");
        assert!(
            ours.iter().all(|r| r.inline),
            "the hot path is Rung 1: every scoring import is `#[import(inline)]`"
        );
        assert!(ours.iter().any(|r| r.function == "weight" && r.arity == 1));
        assert!(
            ours.iter()
                .any(|r| r.function == "suspending_weight" && r.arity == 1)
        );
    }
}
