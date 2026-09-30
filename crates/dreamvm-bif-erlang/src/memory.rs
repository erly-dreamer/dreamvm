//! Memory queries report unavailable allocator accounting explicitly.
//!
//! DREAM does not maintain the complete per-VM allocator accounting required
//! by `erlang:memory/{0,1}`. These calls raise `error:notsup` instead of returning
//! estimates. For `memory/1`, non-atom and non-list inputs raise `error:badarg`.
//! Atom and list-shaped inputs reach the unsupported-accounting check before
//! category or element validation, including empty and improper lists.

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
use dreamvm_term::LexicalTermClass;

/// Query VM allocator totals, raising `error:notsup` when accounting is unavailable.
///
/// OTP source: `erts/preloaded/src/erlang.erl::memory/0`, `au_mem_data/2`, and
/// `aa_mem_data/1`. Any unavailable required allocator makes the query unsupported.
#[dreamvm_bif_macro::bif(module = "erlang", name = "memory", arity = 0, cost = 1)]
pub fn bif_memory_0_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.raise(ExceptionSpec::ErrorName("notsup"))
        .expect("unsupported memory accounting retains its exception terminal")
}

/// Query one category or a list of categories, with OTP's capability precedence.
///
/// The top-level atom or list guard runs first. Allocator capability is then
/// checked before category, element, or improper-tail validation. DREAM lacks
/// the required accounting and therefore raises `error:notsup` for guarded
/// inputs, and `error:badarg` for other inputs.
///
/// OTP source: `erts/preloaded/src/erlang.erl::memory/1` and `au_mem_data/2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "memory", arity = 1, cost = 1)]
pub fn bif_memory_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let exception = match args.with_term_ref(0, |value| value.class()) {
        Ok(Ok(LexicalTermClass::Atom | LexicalTermClass::Nil | LexicalTermClass::ListCell)) => {
            ExceptionSpec::ErrorName("notsup")
        }
        Ok(Ok(_)) => ExceptionSpec::Badarg,
        Ok(Err(rejection)) => crate::arith::selected_projection_exception(rejection),
        Err(rejection) => crate::arith::selected_access_exception(rejection),
    };
    call.raise(exception)
        .expect("memory validation retains its exception terminal")
}
