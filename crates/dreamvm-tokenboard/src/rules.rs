//! Tokenboard's typed calls into its Elixir scoring policy.
//!
//! # Calling Elixir from Rust
//!
//! `#[beam_module]` / `#[import]` turn a body-less Rust signature into a typed
//! call into Elixir. The scoring rule lives in Elixir
//! (`DreamAcceptance.Rules`) where it can be
//! reloaded on a running node; the tokenizer that applies it, thousands of times
//! per document, is Rust.
//!
//! The `score` BIF uses `#[import(inline)]`: the callee executes in the caller's
//! process and is charged to the caller's reductions, without a helper process
//! or message round trip. [`EnvImportHost`] provides that in-scheduler call path
//! to a `#[bif(wants_env = true)]` body. The document and token limits below
//! keep the surrounding native loop bounded on that scheduler.
//!
//! # Suspended inline calls
//!
//! An inline callee runs on the caller's own stack, so it has nowhere to park:
//! a `receive` (or any trap) inside it is a genuine, catchable user error,
//! `error:{inline_apply_suspended, {M, F, A}}`. The
//! `EnvImportHost` recognises that reason structurally and hands the Rust caller
//! [`ImportError::InlineSuspended`], whose message says what to do about it
//! ("demote it off `inline`").
//!
//! `score_suspending` deliberately calls an Elixir function that suspends
//! (`DreamAcceptance.Rules.suspending_weight/1` blocks in a `receive`), so the
//! example exercises this error path.

use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::EnvOps;
use dreamvm_error::Exception;
use dreamvm_messaging::EnvImportHost;
use dreamvm_nif::{Bytes, ImportError, beam_module};
use dreamvm_term::{ReprView, Term};

const MAX_INLINE_SCORE_BYTES: usize = 16 * 1024;
const MAX_INLINE_SCORE_TOKENS: usize = 128;

// The scoring policy, in Elixir. Its Rust face is a body-less signature; the
// bodies live in `acceptance/phoenix_app/lib/dream_acceptance/rules.ex`.
//
// Both imports are inline because they are called from a native hot loop and
// should not pay for a process hop per token. `weight/1` is the real policy;
// `suspending_weight/1` blocks in a `receive` so the example can demonstrate the
// inline-suspension error (see `score_suspending`).
#[beam_module("Elixir.DreamAcceptance.Rules")]
mod policy {
    /// Score one token through the live Elixir policy.
    #[import(inline)]
    pub(super) fn weight(token: dreamvm_nif::Bytes) -> i64;

    /// Exercise the inline-suspension error path.
    #[import(inline)]
    pub(super) fn suspending_weight(token: dreamvm_nif::Bytes) -> i64;
}

/// `ExTokenize.score/1`: score a document by summing its tokens' weights.
///
/// Tokenizes natively, then calls the Elixir scoring policy once per token
/// through an `#[import(inline)]`. A stock BEAM NIF cannot call back into Erlang
/// this way without scheduling, while DREAM can keep the loop in the caller's
/// process.
///
/// stability: experimental (demo surface, not a `dreamvm:*` API)
///
/// # Errors
///
/// Returns `badarg` if `doc` is not a binary. If the Elixir policy call fails
/// the import boundary (the module was reloaded without the export, the callee
/// crashed, or the callee suspended), the failure is raised as the matching
/// exception: `undef`, `inline_apply_suspended`, `timeout`, or `import_failed`.
/// Documents larger than 16 KiB or containing more than 128 tokens raise
/// `system_limit`; inline imports need the caller's scheduler environment and
/// therefore cannot move to a dirty worker.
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
    let Some(tokens) = bounded_score_tokens(bytes) else {
        return Err(Exception::system_limit_no_interner());
    };

    let host = EnvImportHost::new(env);
    let mut total: i64 = 0;
    for token in tokens {
        match policy::weight(&host, Bytes::from(token.to_vec())) {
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

fn bounded_score_tokens(doc: &[u8]) -> Option<Vec<&[u8]>> {
    if doc.len() > MAX_INLINE_SCORE_BYTES {
        return None;
    }
    let tokens: Vec<_> = doc
        .split(|b| b.is_ascii_whitespace())
        .filter(|t| !t.is_empty())
        .take(MAX_INLINE_SCORE_TOKENS + 1)
        .collect();
    if tokens.len() > MAX_INLINE_SCORE_TOKENS {
        return None;
    }
    Some(tokens)
}

/// `ExTokenize.score_suspending/1`: demonstrate an inline call that suspends.
///
/// Identical to [`score`] except that it imports the Elixir weight function that
/// blocks in a `receive`. An inline callee has nowhere to park, so the
/// interpreter raises `error:{inline_apply_suspended, {M, F, A}}`, the host types
/// it as [`ImportError::InlineSuspended`], and this body re-raises it as the
/// atom `inline_apply_suspended` so BEAM code can handle the failure explicitly.
///
/// It answers `{error, inline_apply_suspended}` rather than raising, because the
/// example can show that the fault is catchable and named.
///
/// stability: experimental (demo surface, not a `dreamvm:*` API)
///
/// # Errors
///
/// Returns `badarg` if `doc` is not a binary. A non-suspension import failure is
/// raised as the matching exception, like [`score`]. The inline-suspension case
/// itself is returned as `{error, inline_apply_suspended}`, not raised.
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
        Err(ImportError::InlineSuspended { .. }) => {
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
/// would throw away the useful detail carried by the import error.
fn import_error_to_exception(e: &ImportError) -> Exception {
    let reason = match e {
        ImportError::Undef { .. } => atom("undef"),
        ImportError::InlineSuspended { .. } => atom("inline_apply_suspended"),
        ImportError::Timeout => atom("timeout"),
        _ => atom("import_failed"),
    };
    Exception::error(reason)
}

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::known(name))
}

#[cfg(test)]
mod tests {
    use super::{MAX_INLINE_SCORE_BYTES, MAX_INLINE_SCORE_TOKENS, bounded_score_tokens};
    use dreamvm_nif::imports::registered_imports;

    #[test]
    fn the_scoring_imports_are_registered_as_inline() {
        let ours: Vec<_> = registered_imports()
            .filter(|r| r.module == "Elixir.DreamAcceptance.Rules")
            .collect();
        assert_eq!(ours.len(), 2, "both scoring imports must register");
        assert!(
            ours.iter().all(|r| r.inline),
            "every scoring import must remain `#[import(inline)]`"
        );
        assert!(ours.iter().any(|r| r.function == "weight" && r.arity == 1));
        assert!(
            ours.iter()
                .any(|r| r.function == "suspending_weight" && r.arity == 1)
        );
    }

    #[test]
    fn inline_scoring_accepts_exact_scheduler_resident_bounds() {
        let max_bytes = vec![b'x'; MAX_INLINE_SCORE_BYTES];
        assert_eq!(bounded_score_tokens(&max_bytes).unwrap().len(), 1);

        let max_tokens = std::iter::repeat_n("x", MAX_INLINE_SCORE_TOKENS)
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            bounded_score_tokens(max_tokens.as_bytes()).unwrap().len(),
            MAX_INLINE_SCORE_TOKENS
        );
    }

    #[test]
    fn inline_scoring_rejects_inputs_beyond_either_bound() {
        assert!(bounded_score_tokens(&vec![b'x'; MAX_INLINE_SCORE_BYTES + 1]).is_none());

        let too_many_tokens = std::iter::repeat_n("x", MAX_INLINE_SCORE_TOKENS + 1)
            .collect::<Vec<_>>()
            .join(" ");
        assert!(bounded_score_tokens(too_many_tokens.as_bytes()).is_none());
    }
}
