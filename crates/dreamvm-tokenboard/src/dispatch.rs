//! BIF registry for `dreamvm-tokenboard`.
//!
//! Mirrors `dreamvm-bif-zstd::dispatch`: a static [`BIF_REGISTRY`] slice that
//! the top-level `dreamvm::build_bif_table` explicitly `extend()`s into the
//! merged dispatch table. The `#[bif]` macro also emits an `inventory::submit!`
//! per BIF, so `BifTable::new()` finds them once the crate is linked; the
//! explicit extend defeats linker dead-stripping (nothing else references this
//! crate) and is insert-or-skip, so the two mechanisms never double-register.
//!
//! Every entry is an `Elixir.ExTokenize` MFA whose Elixir body is a bare
//! `:erlang.nif_error/1` stub. A cross-module `call_ext` into one of these
//! resolves to a `BifRef` at IR-lowering time, so the native body runs and the
//! stub is never reached.

use dreamvm_error::BifFn;

use crate::{cancelled_jobs_shim, term_frequency_shim, tokenize_shim, version_shim};

/// One `Elixir.ExTokenize` BIF's MFA + cost + entry pointer. Same shape as
/// `dreamvm-bif-zstd::BifEntry` so `build_bif_table` extends it identically.
pub struct BifEntry {
    /// The Erlang-visible module name (`"Elixir.ExTokenize"`).
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// The per-arity shim (`fn(&[Term]) -> NativeOutcome`).
    pub func: BifFn,
}

/// The `ex_tokenize` native surface -- the MFAs the Elixir wrapper declares as
/// NIF stubs.
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "Elixir.ExTokenize",
        function: "tokenize",
        arity: 1,
        cost: 200,
        func: tokenize_shim,
    },
    BifEntry {
        module: "Elixir.ExTokenize",
        function: "term_frequency",
        arity: 1,
        cost: 200,
        func: term_frequency_shim,
    },
    BifEntry {
        module: "Elixir.ExTokenize",
        function: "version",
        arity: 0,
        cost: 1,
        func: version_shim,
    },
    BifEntry {
        module: "Elixir.ExTokenize",
        function: "cancelled_jobs",
        arity: 0,
        cost: 1,
        func: cancelled_jobs_shim,
    },
];
