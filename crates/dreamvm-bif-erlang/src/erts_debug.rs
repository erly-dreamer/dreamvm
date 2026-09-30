//! `erts_debug:*` BIFs: debug and inspection surface.
//!
//! # Coverage
//!
//! OTP exports 20 BIFs from `erts_debug` (plus 6 Erlang-implemented helpers).
//! DREAM implements the ones with real production callers here; the rest are
//! `error:undef` stubs so callers that catch errors degrade gracefully.
//! The selected build currently implements `same/2` at the lexical resident
//! boundary. The other raw owning-term BIF bodies remain inverse-only.
//!
//! # Sizing approximation
//!
//! DREAM's in-memory representation does not match BEAM's `Eterm` word layout,
//! so the exact word counts diverge. The BEAM-compatible contract is "a finite
//! non-negative integer" reported consistently across runs; many BEAM tools use
//! these values comparatively (smaller vs larger). We return an approximation
//! derived from the `Repr` tree:
//!
//! - Int / Atom / SmallPid / SmallRef / Float / Nil: 1 word.
//! - Tuple of N: 2 + N + sum of element flat sizes (header + arity + body).
//! - Cons: 2 + flat_size(head) + flat_size(tail).
//! - Map (SortedMap / HamtMap): 4 + sum of {Key, Val} flat sizes per entry.
//! - Binary: 4 + ceil(bytes / 8) words (header + data).
//! - BigInt: 3 + ceil(bits / 64) (rough; actual BEAM bignum layout).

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
