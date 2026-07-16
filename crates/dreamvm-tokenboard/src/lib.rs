//! Rust implementations for the Tokenboard example's `ex_tokenize` package.
//!
//! `ex_tokenize` has the ordinary shape of a Hex package: an Elixir wrapper
//! module that can also run on stock BEAM (an `@on_load` callback that calls
//! `:erlang.load_nif/2`, and function bodies that are nothing but
//! `:erlang.nif_error/1` stubs), plus a Rust half that supplies the real
//! implementations. Stock BEAM loads the Rust code from a shared library;
//! DREAM links this crate into the application binary. The Elixir wrapper does
//! not need a DREAM-specific branch.
//!
//! ## How dispatch works
//!
//! 1. **The `load_nif/2` request.** `ex_tokenize`'s `@on_load` calls
//!    `:erlang.load_nif(".../ex_tokenize", 0)`. DREAM has no `.so` to load, so
//!    the [`dreamvm_code_server::register_nif_interception`] declaration below
//!    tells the interpreter to answer `ok` for this library. Without it, `@on_load`
//!    returns `{error, {load, not_supported}}` and the module is rolled back
//!    (`undef`), just as it would be after any failed `on_load` callback.
//!
//! 2. **The MFA dispatch.** Every function below registers as a `#[bif]` under
//!    the module name `Elixir.ExTokenize`. The loader resolves a cross-module
//!    `call_ext` to a `BifRef` at IR-lowering time, so when the Tokenboard
//!    LiveView calls `ExTokenize.tokenize/1` the native body runs and the
//!    `nif_error` stub in the wrapper is never reached.
//!
//! ## Scheduling and cancellation
//!
//! Tokenizing a multi-megabyte document is unbounded CPU work: run it on a
//! scheduler thread and every other BEAM process on that scheduler stalls.
//! `schedule = "dirty_cpu"` moves the body onto the blocking pool behind a
//! cancellable trap, making the work observable:
//! `dreamvm:blocking_pool_info/0` reports the in-flight count while the job
//! runs, and killing the calling process mid-flight frees the pool thread.
//!
//! Cancellation is cooperative. Killing the caller drops the trap future,
//! which drops the `CancelOnDrop` guard and flips the
//! token. A closure that never looks at its token still runs to completion. So
//! both heavy bodies check `token.is_cancelled()` after every
//! [`CANCEL_CHECK_BYTES`] bytes of input.

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_nif::Bytes;
use dreamvm_resources::cancel::CancelToken;
use dreamvm_term::Term;

dreamvm_code_server::register_nif_interception! {
    package: "ex_tokenize",
    modules: ["Elixir.ExTokenize"],
    library: "ex_tokenize",
    functions: [
        TOKENIZE_BIF,
        TERM_FREQUENCY_BIF,
        VERSION_BIF,
        CANCELLED_JOBS_BIF,
        timers::ARM_REAP_BIF,
        rules::SCORE_BIF,
        rules::SCORE_SUSPENDING_BIF,
        config_cache::CONFIG_FETCH_BIF,
    ],
    load: already_loaded,
    verified: {
        min: "1.2.0",
        max: "1.3.0",
        provenance: "demo ex_tokenize 1.2.0 through 1.3.0",
    },
}

pub mod config_cache;
pub mod dispatch;
pub mod doc_watcher;
mod incarnation;
pub mod pool_manager;
pub mod rules;
pub mod timers;

pub use config_cache::ConfigCall;
pub use dispatch::{BIF_REGISTRY, BifEntry};
pub use doc_watcher::{DocWatcher, WatchCall, WatchReply};
pub use pool_manager::{IDLE_TIMEOUT, PoolCall, PoolManager, PoolReply};

/// The tokenization rule this build carries.
#[cfg(not(feature = "rule-v1-3"))]
pub const VERSION: &str = "1.2.0";

/// The tokenization rule carried by the rollout candidate.
#[cfg(feature = "rule-v1-3")]
pub const VERSION: &str = "1.3.0";

/// Input bytes consumed between cancel-token checks.
///
/// The dirty bodies below are cancellable only at these boundaries: 64 KiB of
/// tokenization is a fraction of a millisecond, so a killed request frees its
/// pool thread promptly, while the check itself costs one relaxed atomic load
/// per 64 KiB and does not show up in the throughput numbers.
pub const CANCEL_CHECK_BYTES: usize = 64 * 1024;

/// How many tokenization bodies stopped after observing cancellation.
///
/// It is counted inside the closure because the cancelled body's
/// return value never reaches BEAM: killing the caller abandons the trap, so the
/// process resumes with the interrupt's own `{error, closed}` rather than
/// anything the closure produced. An idle pool thread does not distinguish
/// early cancellation from ordinary completion; this counter does.
static CANCELLED_JOBS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Split `doc` into tokens under the rule selected for this build.
///
/// Version 1.2 uses ASCII whitespace only. Version 1.3 additionally splits
/// camel-case and acronym transitions (`parseHTTPResponse` becomes `parse`,
/// `HTTP`, `Response`).
///
/// Returns `None` if `token` was cancelled at a chunk boundary, in which case
/// the partial work is discarded -- the caller is being killed and its return
/// value goes nowhere.
fn split_tokens(doc: &[u8], token: &CancelToken) -> Option<Vec<Vec<u8>>> {
    let mut tokens = Vec::new();
    let mut current = Vec::new();
    let mut since_check = 0usize;

    for (index, &byte) in doc.iter().enumerate() {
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
            if !current.is_empty() && camel_case_boundary(doc, index) {
                tokens.push(std::mem::take(&mut current));
            }
            current.push(byte);
        }
    }

    if !current.is_empty() {
        tokens.push(current);
    }
    Some(tokens)
}

#[cfg(not(feature = "rule-v1-3"))]
#[inline]
fn camel_case_boundary(_doc: &[u8], _index: usize) -> bool {
    false
}

#[cfg(feature = "rule-v1-3")]
fn camel_case_boundary(doc: &[u8], index: usize) -> bool {
    let byte = doc[index];
    if !byte.is_ascii_uppercase() || index == 0 {
        return false;
    }
    let previous = doc[index - 1];
    previous.is_ascii_lowercase()
        || previous.is_ascii_digit()
        || (previous.is_ascii_uppercase()
            && doc
                .get(index + 1)
                .is_some_and(|next| next.is_ascii_lowercase()))
}

/// `ExTokenize.tokenize/1` -- split a document into a list of token binaries.
///
/// The package's main call, and the one whose output changes across the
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
/// The example's large-document path. It is suitable for a heavy
/// tokenizer job: compute scales with the document, but the result is small (a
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
/// Cheap and bounded, so it is a regular BIF.
#[bif(module = "Elixir.ExTokenize", name = "version", arity = 0, cost = 1)]
fn version() -> Term {
    Term::binary(VERSION.as_bytes().to_vec())
}

/// `ExTokenize.cancelled_jobs/0` -- how many tokenizations have bailed on their
/// cancel token since boot.
///
/// The demo's own instrumentation, not part of the package's real API. It exists
/// because a cancelled body's return value never reaches BEAM (see
/// [`CANCELLED_JOBS`]). It lets the dashboard distinguish a job that observed
/// cancellation from one that completed normally.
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
/// still has to hand back a term, so it returns `cancelled`.
fn cancelled() -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(b"cancelled").expect("static atom"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linking_tokenboard_adds_only_its_declared_native_surface() {
        let mut child_types: Vec<_> = inventory::iter::<dreamvm_host_runtime::NativeChildType>()
            .map(|registration| registration.name)
            .collect();
        child_types.sort_unstable();
        assert_eq!(
            child_types,
            [
                "doc_watcher",
                "dreamvm_os_mon_cpu_sup",
                "dreamvm_os_mon_disksup",
                "dreamvm_os_mon_memsup",
                "pool_manager",
            ],
            "Tokenboard may add its declared child types to DREAM's platform services"
        );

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
    #[cfg(not(feature = "rule-v1-3"))]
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

    #[test]
    #[cfg(not(feature = "rule-v1-3"))]
    fn the_1_2_rule_leaves_camel_case_as_one_token() {
        let token = CancelToken::never();
        let tokens = split_tokens(b"parseHTTPResponse", &token).expect("not cancelled");
        assert_eq!(tokens, vec![b"parseHTTPResponse".to_vec()]);
        assert_eq!(
            VERSION, "1.2.0",
            "the camelCase rule and VERSION move together"
        );
    }

    #[cfg(feature = "rule-v1-3")]
    #[test]
    fn the_1_3_rule_splits_camel_case_and_acronyms() {
        let token = CancelToken::never();
        let tokens = split_tokens(b"parseHTTPResponse", &token).expect("not cancelled");
        assert_eq!(
            tokens,
            vec![b"parse".to_vec(), b"HTTP".to_vec(), b"Response".to_vec()]
        );
        assert_eq!(
            VERSION, "1.3.0",
            "the camel-case rule and VERSION move together"
        );
    }

    #[test]
    fn runs_of_whitespace_do_not_produce_empty_tokens() {
        let token = CancelToken::never();
        let tokens = split_tokens(b"  a   b  ", &token).expect("not cancelled");
        assert_eq!(tokens, vec![b"a".to_vec(), b"b".to_vec()]);
    }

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
