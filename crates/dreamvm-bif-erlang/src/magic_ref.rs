//! Minting node-local MAGIC references for compiled-object BIFs.
//!
//! `re:compile/1` and `binary:compile_pattern/1` (and ETS's
//! `match_spec_compile/1`, which mints its own via the registry) return real
//! `reference()`s that carry an opaque compiled program. This helper mints a
//! fresh node-local ref and wraps it as a magic ref (see
//! [`dreamvm_term::Term::magic_reference`]).
//!
//! The ref uses the same convention as `erlang:make_ref/0` and ETS's
//! `mint_local_ref`: the `nonode@nohost` sentinel node atom, creation 0, and a
//! 3-word id from the node-wide [`dreamvm_term::next_ref_counter`] (so a magic
//! ref can never collide with a live `make_ref/0` / monitor / timer ref). A
//! creation-0 ref renders its channel slot as `0` (local), matching OTP's
//! `#Ref<0....>` for these node-local magic refs; they never legitimately cross
//! the wire as usable handles.

use dreamvm_term::{MagicPayload, Ref, Term, magic_ref_counter_words, next_ref_counter};

/// Mint a fresh node-local MAGIC reference carrying `program`.
pub(crate) fn mint_magic_ref(program: MagicPayload) -> Term {
    let counter = next_ref_counter();
    let words = magic_ref_counter_words(counter);
    let node =
        erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("nonode@nohost is a valid atom");
    // OTP magic refs use the ordinary three counter words plus the magic
    // marker in word one. Five words remain reserved for alias-pid-refs.
    let inner =
        erly_symbols::Ref::new(node, 0, &words).expect("3-element ids array is a valid magic ref");
    Term::magic_reference(Ref::new(inner), program)
}
