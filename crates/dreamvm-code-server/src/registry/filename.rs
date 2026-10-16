//! Loaded-from filename semantics for a module generation.

use std::path::PathBuf;

// ---------------------------------------------------------------------------
// LoadedFilename
// ---------------------------------------------------------------------------

/// The loaded-from filename recorded for a module generation.
///
/// OTP's `loaded_filename()` type is `file:filename() | 'cover_compiled' |
/// 'preloaded'`. The filename is stored verbatim in the module database and
/// surfaced unchanged by `code:which/1` and `code:is_loaded/1`. Crucially, the
/// term type is preserved: a charlist path stays a charlist; an atom filename
/// stays an atom.
///
/// `Option<PathBuf>` alone could not represent this: an atom filename (for
/// example the `cover` tool's `code:load_binary(Mod, cover_compiled, Bin)`)
/// was coerced to a path string, so `code:which(Mod)` returned a charlist
/// where OTP returns the atom `cover_compiled`. That broke `cover`'s
/// `get_compiled_still_loaded`, which filters on
/// `code:which(Module) =:= cover_compiled`.
#[derive(Debug, Clone)]
pub enum LoadedFilename {
    /// A filesystem path (a charlist in OTP, e.g. from `ensure_loaded` or a
    /// `code:load_binary/3` call whose `Filename` argument was a charlist).
    Path(PathBuf),
    /// A `code:load_binary/3` filename list, preserved as exact Erlang
    /// integers. OTP accepts every proper integer list, including negative
    /// and arbitrary-precision elements, and reports it unchanged.
    IntegerList(Vec<num_bigint::BigInt>),
    /// An advisory filename list retained exactly as an immutable owned graph.
    ///
    /// Atomic loading accepts arbitrary list elements. Cloning this metadata
    /// shares its canonical Fragment capability without copying the graph or
    /// changing native process, reference, or resource identities.
    Term(dreamvm_term::OwnedTerm),
    /// An atom filename, preserved verbatim. OTP uses `cover_compiled`
    /// (the `cover` tool) and `preloaded`; user code may pass any atom to
    /// `code:load_binary/3`.
    Atom(String),
}

impl LoadedFilename {
    /// A reference to the static `preloaded` atom filename value.
    ///
    /// Used by `CodeServer::source_path` to return a borrowed `&LoadedFilename`
    /// for ERTS preloaded modules that have no heap-allocated `source_path` entry.
    pub(crate) fn preloaded_ref() -> &'static LoadedFilename {
        static PRELOADED: std::sync::OnceLock<LoadedFilename> = std::sync::OnceLock::new();
        PRELOADED.get_or_init(|| LoadedFilename::Atom("preloaded".to_owned()))
    }
}
