//! `dreamvm-tokenboard`: the Rust natives behind the Tokenboard acceptance
//! demo's ported NIF package, `ex_tokenize` (v0.8 E5, elements 1 + 3).
//!
//! ## What this crate is
//!
//! `ex_tokenize` is a *pretend hex package*: an Elixir wrapper module whose
//! source is byte-identical to what would run on stock BEAM (an `@on_load`
//! that calls `:erlang.load_nif/2`, and function bodies that are nothing but
//! `:erlang.nif_error/1` stubs), plus a Rust half that supplies the real
//! implementations. On stock BEAM the Rust half is a `.so`; on DREAM it is
//! this crate, compiled into a native assembly binary (ADR 0025: no dynamic
//! loading). The stock `dreamvm` CLI does not carry demo code.
//!
//! That the Elixir side does not change IS the wedge the acceptance test
//! exists to prove. The wrapper lives at
//! `acceptance/phoenix_app/lib/ex_tokenize.ex`.
//!
//! ## How the interception works (two independent halves)
//!
//! 1. **The `load_nif/2` fake-ok.** `ex_tokenize`'s `@on_load` calls
//!    `:erlang.load_nif(".../ex_tokenize", 0)`. DREAM has no `.so` to load, so
//!    the interpreter answers `ok` for any `.so` basename registered in
//!    `dreamvm_code_server::nif_interception::NIF_INTERCEPTIONS`. Without that
//!    entry the `@on_load` returns `{error, {load, not_supported}}` and the
//!    module is rolled back (undef) -- exactly as C BEAM would treat a failed
//!    on_load. The `ex_tokenize` entry is registered there.
//!
//! 2. **The MFA dispatch.** Every function below registers as a `#[bif]` under
//!    the module name `Elixir.ExTokenize`. The loader resolves a cross-module
//!    `call_ext` to a `BifRef` at IR-lowering time, so when the Tokenboard
//!    LiveView calls `ExTokenize.tokenize/1` the native body runs and the
//!    `nif_error` stub in the wrapper is never reached.
//!
//! ## Why the heavy entries are `dirty_cpu`
//!
//! Tokenizing a multi-megabyte document is unbounded CPU work: run it on a
//! scheduler thread and every other BEAM process on that scheduler stalls.
//! `schedule = "dirty_cpu"` moves the body onto the blocking pool behind a
//! cancellable trap, which is what makes the demo's third element observable:
//! `dreamvm:blocking_pool_info/0` reports the in-flight count while the job
//! runs, and killing the calling process mid-flight frees the pool thread.
//!
//! Cancellation is **cooperative, not magic** (`dreamvm-resources`'s
//! `cancel` module says so, and the demo says so out loud). Killing the caller
//! drops the trap future, which drops the `CancelOnDrop` guard, which flips the
//! token. A closure that never looks at its token still runs to completion. So
//! both heavy bodies check `token.is_cancelled()` at a **chunk boundary** every
//! [`CANCEL_CHECK_BYTES`] bytes of input consumed. That is the entire contract.
//!
//! ## The version rule (what Stage 3's crate upgrade will change)
//!
//! `ex_tokenize` **1.2** splits tokens on ASCII whitespace and nothing else.
//! Stage 3 rolls the crate to **1.3**, which additionally splits `camelCase`
//! boundaries -- so `"parseHTTPResponse"` tokenizes to one token under 1.2 and
//! three under 1.3. The rule is deliberately visible in the dashboard's own
//! output, so the mixed-version window during a rolling restart is something
//! the demo SHOWS rather than asserts in a log. [`version`] reports which rule
//! a node is carrying.

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_nif::Bytes;
use dreamvm_resources::cancel::CancelToken;
use dreamvm_term::Term;

pub mod config_cache;
pub mod dispatch;
pub mod doc_watcher;
pub mod pool_manager;
pub mod rules;
pub mod timers;

pub use config_cache::ConfigCall;
pub use dispatch::{BIF_REGISTRY, BifEntry};
pub use doc_watcher::{DocWatcher, WatchCall, WatchReply};
pub use pool_manager::{IDLE_TIMEOUT_MS, PoolCall, PoolManager, PoolReply};

/// The tokenization rule this build carries. Stage 3 rolls it to `"1.3.0"`
/// together with the camelCase split in [`split_tokens`].
pub const VERSION: &str = "1.2.0";

/// Input bytes consumed between cancel-token checks.
///
/// The dirty bodies below are cancellable only at these boundaries: 64 KiB of
/// tokenization is a fraction of a millisecond, so a killed request frees its
/// pool thread promptly, while the check itself costs one relaxed atomic load
/// per 64 KiB and does not show up in the throughput numbers.
pub const CANCEL_CHECK_BYTES: usize = 64 * 1024;

/// How many tokenization bodies have ABANDONED a document after seeing their
/// cancel token flip. The demo's instrumentation, and the acceptance test's
/// only honest proof that cancellation reached the running native.
///
/// It has to be counted HERE, inside the closure, because the cancelled body's
/// return value never reaches BEAM: killing the caller abandons the trap, so the
/// process resumes with the interrupt's own `{error, closed}` rather than
/// anything the closure produced. The pool thread being freed is visible from
/// the outside; WHY it was freed -- bailed early vs ran to completion -- is not.
/// This counter is that missing bit.
static CANCELLED_JOBS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Split `doc` into tokens under the **1.2** rule: ASCII whitespace is the only
/// separator.
///
/// Returns `None` if `token` was cancelled at a chunk boundary, in which case
/// the partial work is discarded -- the caller is being killed and its return
/// value goes nowhere.
fn split_tokens(doc: &[u8], token: &CancelToken) -> Option<Vec<Vec<u8>>> {
    let mut tokens = Vec::new();
    let mut current = Vec::new();
    let mut since_check = 0usize;

    for &byte in doc {
        since_check += 1;
        if since_check >= CANCEL_CHECK_BYTES {
            if token.is_cancelled() {
                CANCELLED_JOBS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return None;
            }
            since_check = 0;
        }

        if byte.is_ascii_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(byte);
        }
    }

    if !current.is_empty() {
        tokens.push(current);
    }
    Some(tokens)
}

/// `ExTokenize.tokenize/1` -- split a document into a list of token binaries.
///
/// The package's headline call, and the one whose OUTPUT changes across the
/// 1.2 -> 1.3 roll. Dirty-CPU because a document is however large the caller
/// says it is.
#[bif(
    module = "Elixir.ExTokenize",
    name = "tokenize",
    arity = 1,
    cost = 200,
    schedule = "dirty_cpu"
)]
fn tokenize(doc: Bytes, token: CancelToken) -> Result<Term, Exception> {
    let Some(tokens) = split_tokens(doc.as_slice(), &token) else {
        return Ok(cancelled());
    };

    let mut list = Term::nil();
    for word in tokens.into_iter().rev() {
        list = Term::cons(Term::binary(word), list);
    }
    Ok(list)
}

/// `ExTokenize.term_frequency/1` -- token -> occurrence count, case-folded.
///
/// The demo's LARGE-document path. It is the honest shape for a heavy
/// tokenizer job: compute scales with the document, but the RESULT is small (a
/// map of distinct terms), so a multi-megabyte request does not also mint
/// millions of terms on the caller's heap. This is the call the demo kills
/// mid-flight.
#[bif(
    module = "Elixir.ExTokenize",
    name = "term_frequency",
    arity = 1,
    cost = 200,
    schedule = "dirty_cpu"
)]
fn term_frequency(doc: Bytes, token: CancelToken) -> Result<Term, Exception> {
    let Some(tokens) = split_tokens(doc.as_slice(), &token) else {
        return Ok(cancelled());
    };

    let mut counts: std::collections::HashMap<Vec<u8>, i64> = std::collections::HashMap::new();
    for mut word in tokens {
        word.make_ascii_lowercase();
        *counts.entry(word).or_insert(0) += 1;
    }

    // A cancelled caller can still be waiting on the fold, which is O(tokens)
    // on a document that was O(bytes) to split.
    if token.is_cancelled() {
        return Ok(cancelled());
    }

    let pairs = counts
        .into_iter()
        .map(|(word, n)| (Term::binary(word), Term::int(n)))
        .collect();
    Ok(Term::map_from_pairs(pairs))
}

/// `ExTokenize.version/0` -- the tokenization rule this node carries.
///
/// Cheap and bounded, so it is a regular BIF. Stage 3's rolling restart reads
/// it per node to show the mixed-version window.
#[bif(module = "Elixir.ExTokenize", name = "version", arity = 0, cost = 1)]
fn version() -> Term {
    Term::binary(VERSION.as_bytes().to_vec())
}

/// `ExTokenize.cancelled_jobs/0` -- how many tokenizations have bailed on their
/// cancel token since boot.
///
/// The demo's own instrumentation, not part of the package's real API. It exists
/// because a cancelled body's RETURN VALUE never reaches BEAM (see
/// [`CANCELLED_JOBS`]), so this is the only way the dashboard -- or the
/// acceptance test -- can distinguish "the pool thread was freed because the job
/// bailed" from "the pool thread was freed because the job finished."
#[bif(
    module = "Elixir.ExTokenize",
    name = "cancelled_jobs",
    arity = 0,
    cost = 1
)]
fn cancelled_jobs() -> Term {
    Term::int(CANCELLED_JOBS.load(std::sync::atomic::Ordering::Relaxed) as i64)
}

/// The atom a cancelled dirty body returns.
///
/// In practice BEAM never sees it: killing the caller abandons the trap, so the
/// process resumes with `{error, closed}` from the interrupt instead. The body
/// still has to hand back a term, and returning something honest costs nothing.
fn cancelled() -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(b"cancelled").expect("static atom"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linking_tokenboard_publishes_only_its_declared_native_surface() {
        let mut child_types: Vec<_> = inventory::iter::<dreamvm_host_runtime::NativeChildType>()
            .map(|registration| registration.name)
            .collect();
        child_types.sort_unstable();
        assert_eq!(child_types, ["doc_watcher", "pool_manager"]);

        let mut bifs: Vec<_> = inventory::iter::<dreamvm_error::BifRegistration>()
            .filter(|registration| registration.module == "Elixir.ExTokenize")
            .map(|registration| (registration.function, registration.arity))
            .collect();
        bifs.sort_unstable();
        assert_eq!(
            bifs,
            [
                ("cancelled_jobs", 0),
                ("term_frequency", 1),
                ("tokenize", 1),
                ("version", 0),
            ]
        );
    }

    #[test]
    fn the_1_2_rule_splits_on_whitespace_and_nothing_else() {
        let token = CancelToken::never();
        let tokens = split_tokens(b"the quick\tbrown\nfox", &token).expect("not cancelled");
        assert_eq!(
            tokens,
            vec![
                b"the".to_vec(),
                b"quick".to_vec(),
                b"brown".to_vec(),
                b"fox".to_vec()
            ],
        );
    }

    /// The rule Stage 3's 1.3 roll will CHANGE: under 1.2 a camelCase
    /// identifier is one token. Pinning it here means the roll has something to
    /// visibly break.
    #[test]
    fn the_1_2_rule_leaves_camel_case_as_one_token() {
        let token = CancelToken::never();
        let tokens = split_tokens(b"parseHTTPResponse", &token).expect("not cancelled");
        assert_eq!(tokens, vec![b"parseHTTPResponse".to_vec()]);
        assert_eq!(
            VERSION, "1.2.0",
            "the camelCase rule and VERSION move together"
        );
    }

    #[test]
    fn runs_of_whitespace_do_not_produce_empty_tokens() {
        let token = CancelToken::never();
        let tokens = split_tokens(b"  a   b  ", &token).expect("not cancelled");
        assert_eq!(tokens, vec![b"a".to_vec(), b"b".to_vec()]);
    }

    /// The cooperative-cancellation contract: a body whose token is ALREADY
    /// cancelled bails at its first chunk boundary rather than tokenizing the
    /// whole document. The doc must exceed one chunk for a boundary to exist --
    /// which is exactly the documented limitation, not a workaround for it.
    #[test]
    fn an_already_cancelled_token_bails_at_the_first_chunk_boundary() {
        let token = CancelToken::new();
        let guard = dreamvm_resources::cancel::CancelOnDrop::new(token.clone());
        drop(guard); // the only way to arm cancellation: drop the guard
        assert!(token.is_cancelled());

        let doc = vec![b'a'; CANCEL_CHECK_BYTES * 2];
        assert!(
            split_tokens(&doc, &token).is_none(),
            "a cancelled token must abandon the split at the first chunk boundary"
        );
    }

    /// ...and the flip side, which is the honest half of the contract: a
    /// document SMALLER than one chunk has no boundary, so it runs to
    /// completion even under a cancelled token. Cooperative, as documented.
    #[test]
    fn a_sub_chunk_document_completes_even_when_cancelled() {
        let token = CancelToken::new();
        let guard = dreamvm_resources::cancel::CancelOnDrop::new(token.clone());
        drop(guard);
        assert!(token.is_cancelled());

        assert_eq!(
            split_tokens(b"small", &token).expect("no chunk boundary to bail at"),
            vec![b"small".to_vec()],
        );
    }

    #[test]
    fn term_frequency_case_folds_and_counts() {
        let token = CancelToken::never();
        let tokens = split_tokens(b"Fox fox FOX dog", &token).expect("not cancelled");
        let mut counts: std::collections::HashMap<Vec<u8>, i64> = std::collections::HashMap::new();
        for mut word in tokens {
            word.make_ascii_lowercase();
            *counts.entry(word).or_insert(0) += 1;
        }
        assert_eq!(counts.get(b"fox".as_slice()), Some(&3));
        assert_eq!(counts.get(b"dog".as_slice()), Some(&1));
    }
}
