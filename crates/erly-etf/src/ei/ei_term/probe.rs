//! Weak format probe for the `ei_format` term dialect.

use super::scan::is_term_starter_after_space;

/// Returns `true` if `bytes` look like an `ei_format` term: after
/// skipping leading ASCII whitespace, the first bytes are a legal term
/// starter (`[`, `{`, `"`, `'`, `#{` as a two-character prefix, a
/// digit, a sign-then-digit, or an ASCII lowercase letter).
///
/// This is a **weak probe**: many byte strings that are not valid
/// `ei_format` terms still start with an accepted byte. Callers
/// must run it last, after all binary-format probes. Never panics;
/// no allocation.
pub fn probe(bytes: &[u8]) -> bool {
    is_term_starter_after_space(bytes)
}
