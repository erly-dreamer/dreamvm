//! OTP's match-specification compiler checks and a reference evaluator.
//!
//! [`term`] is the owned term model, [`lint`] ports the compiler's checks and
//! their messages from OTP's `erl_db_util.c`, [`eval`] runs a spec that passed
//! them, and [`codec`] moves terms between a process heap and that model.
//! [`checked_spec`] is the front door the ETS and trace compilers in
//! [`crate::ets_full`] use.

mod bif;
pub mod codec;
pub mod eval;
pub mod lint;
pub mod term;

use dreamvm_core_word::{AtomTable, RawWord};

use crate::region::HeapMut;
use codec::{Codec, CodecError};
use lint::{Dialect, Permissions};

/// Runs OTP's compile-time checks on the spec at `spec`, for `dialect` and the
/// trace forms `permissions` allow. Returns the spec to compile: `spec` itself,
/// or, when OTP's compiler renumbers the variables, the renumbered copy, which it
/// allocates in `heap`.
///
/// # Errors
/// [`CodecError::BadArg`] when the spec fails a check, as the ETS and trace BIFs
/// report it; [`CodecError::SystemLimit`] when it nests too deep.
pub fn checked_spec(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    spec: RawWord,
    dialect: Dialect,
    permissions: Permissions,
) -> Result<RawWord, CodecError> {
    let mut codec = Codec::new(atoms);
    let mut term = codec.decode(heap, spec, 0)?;
    let program = lint::lint_with(&term, dialect, permissions).map_err(|_| CodecError::BadArg)?;
    match program.renumbered {
        None => Ok(spec),
        Some(sorted) => {
            lint::rename_variables(&mut term, &sorted);
            codec.encode(heap, &term)
        }
    }
}
