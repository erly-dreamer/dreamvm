//! `erts_debug:*` BIFs: debug and inspection surface.
//!
//! # Coverage
//!
//! `same/2` compares exact tagged-word identity under the process's lexical
//! resident authority. Other debug operations remain unsupported and raise
//! `error:undef`.

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};

use erly_symbols::Atom;

/// Compare exact resident word identity, as OTP's `BIF_ARG_1 == BIF_ARG_2`.
///
/// Both values remain borrowed under one process owner. Equal but separately
/// allocated compounds return false, while aliases and equal immediates
/// return true (`beam_debug.c::erts_debug_same_2`).

#[dreamvm_bif_macro::bif(module = "erts_debug", name = "same", arity = 2, cost = 1)]
pub fn bif_erts_debug_same_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let same = match args.with_term_ref_pair(0, 1, |left, right| left.same_tagged_word(right)) {
        Ok(Ok(same)) => same,
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected word comparison leaves an exception terminal");
        }
    };
    call.return_atom(args, Atom::known(if same { "true" } else { "false" }))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a rejected boolean return leaves an exception terminal")
        })
}
