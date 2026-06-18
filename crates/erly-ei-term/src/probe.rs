//! Weak format probe for the `ei_format` term dialect (ADR 0018).

use crate::scan::is_term_starter_after_space;

/// Returns `true` if `bytes` look like an `ei_format` term: after
/// skipping leading ASCII whitespace, the first byte is a legal
/// `eiformat` term starter (`[`, `{`, `"`, `'`, `#`, a digit, a
/// sign-then-digit, or an ASCII lowercase letter).
///
/// This is a **weak probe**: many byte strings that are not valid
/// `ei_format` terms still start with an accepted byte. Consumers must
/// run it last, after all binary-format probes. Never panics; no
/// allocation. Per ADR 0018.
pub fn probe(bytes: &[u8]) -> bool {
    is_term_starter_after_space(bytes)
}
