//! Native Rust services and NIF interception behind the Tokenboard reference
//! application, a clustered Phoenix LiveView demo assembled and driven entirely
//! through public DREAM interfaces.
//!
//! Tokenboard shows Rust and BEAM code sharing ordinary OTP protocols: an Elixir
//! supervisor starts native processes, `GenServer.call/2` crosses the language
//! boundary, Rust calls back into live Elixir policy, and native work runs on
//! DREAM's scheduler with cooperative cancellation. This crate is the Rust half;
//! the Phoenix application lives in `acceptance/phoenix_app/`.
//!
//! It is a reference implementation, not a library to depend on. Read it to see
//! how a real Phoenix application embeds native Rust services through the public
//! SDK, then adapt the patterns to your own application.
//!
//! # Quick start
//!
//! The crate is not called directly. It is linked into an assembled application
//! executable (selected by a build manifest) and started from an Elixir
//! supervision tree, where a native service is indistinguishable from a
//! `GenServer`:
//!
//! ```elixir
//! %{id: :pool_manager,
//!   start: {:dreamvm, :spawn_native, [:pool_manager, 2, :pool_manager]},
//!   restart: :permanent}
//! ```
//!
//! # Background
//!
//! `ExTokenize` is an ordinary NIF-shaped Elixir package: an `@on_load` callback
//! calls `:erlang.load_nif/2`, and each function body is a `:erlang.nif_error/1`
//! stub. On stock BEAM the stubs are backed by a compiled shared library. DREAM
//! instead links this crate into the application binary and answers the
//! `load_nif/2` request itself, so the same Elixir wrapper runs unchanged on
//! either runtime. Each declared Rust body replaces its stub through a
//! cross-module call resolved at IR-lowering time.
//!
//! # Main entry points
//!
//! - [`PoolManager`]: a native gen server the Elixir supervisor starts and
//!   LiveView calls through `GenServer.call/2`.
//! - [`DocWatcher`]: a native fiber process started from the same supervision
//!   tree, demonstrating straight-line Rust on a VM-owned coroutine.
//! - [`PoolCall`] and [`PoolReply`]: the typed request and reply protocol for
//!   the pool manager.
//! - [`WatchCall`] and [`WatchReply`]: the protocol for the document watcher.
//! - [`BifEntry`] and [`BIF_REGISTRY`]: the manifest of `Elixir.ExTokenize` BIFs.
//! - [`VERSION`] and [`CANCEL_CHECK_BYTES`]: the build's tokenizer rule and the
//!   cancellation check cadence.
//!
//! # Related crates
//!
//! - `dreamvm-tokenboard-liveview`: the LiveView-side companion to this crate.
//! - `dreamvm-liveview`: the LiveView runtime support both consume.
//! - `dreamvm-native`: the public SDK facade that assembles applications like
//!   Tokenboard, and the primary crate external applications depend on.
//!
//! # Runtime stance and limitations
//!
//! Runtime-bound: every service runs on DREAM's scheduler, mailboxes, and timer
//! wheel, with no standalone core. The `rule-v1-3` Cargo feature selects the
//! next tokenizer rule, producing a separately linked executable for the
//! process-level rollout scenario. Heavy tokenization runs as dirty-CPU work on
//! the blocking pool behind a cooperatively cancellable trap, so killing the
//! calling process frees its pool thread.
//!
//! Both supervised Rust services use fixed registered names, so a second
//! Tokenboard application instance inside one `Vm` is not supported. Incarnation
//! counters survive a child restart but are scoped to the owning `Vm`;
//! independent `Vm` instances do not share a sequence.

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
/// the partial work is discarded: the caller is being killed and its return
/// value goes nowhere.
fn split_tokens(doc: &[u8], token: &CancelToken) -> Option<Vec<Vec<u8>>> {
    let mut tokens = Vec::new();
    let mut token_start = None;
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
            if let Some(start) = token_start.take() {
                tokens.push(doc[start..index].to_vec());
            }
        } else if let Some(start) = token_start {
            if camel_case_boundary(doc, index) {
                tokens.push(doc[start..index].to_vec());
                token_start = Some(index);
            }
        } else {
            token_start = Some(index);
        }
    }

    if let Some(start) = token_start {
        tokens.push(doc[start..].to_vec());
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

/// `ExTokenize.tokenize/1`: split a document into a list of token binaries.
///
/// The package's main call, and the one whose output changes between rule 1.2
/// and rule 1.3. Dirty-CPU because a document is however large the caller says
/// it is.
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

/// `ExTokenize.term_frequency/1`: occurrence count per token, case-folded.
///
/// The example's large-document path, suitable for a heavy tokenizer job:
/// compute scales with the document, but the result is small (a map of distinct
/// terms), so a multi-megabyte request does not also mint millions of terms on
/// the caller's heap. This is the call the demo kills mid-flight.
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

/// `ExTokenize.version/0`: the tokenization rule this node carries.
///
/// Cheap and bounded, so it is a regular BIF.
#[bif(module = "Elixir.ExTokenize", name = "version", arity = 0, cost = 1)]
fn version() -> Term {
    Term::binary(VERSION.as_bytes().to_vec())
}

/// `ExTokenize.cancelled_jobs/0`: how many tokenizations have bailed on their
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
    fn token_buffers_are_allocated_at_their_exact_final_size() {
        let token = CancelToken::never();
        let tokens =
            split_tokens(b"a medium considerably-longer token", &token).expect("not cancelled");
        assert!(
            tokens.iter().all(|word| word.capacity() == word.len()),
            "token buffers must not retain geometric growth capacity"
        );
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
