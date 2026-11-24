//! Property: `diff_modules(m, m)` is empty for any constructible
//! `CompiledModule m`.
//!
//! Per scope-doc Test strategy "idempotence". The generator covers
//! synthetic shapes (real BEAM bytes are exercised in
//! `tests/realfixture.rs`); together they cover the property over
//! both real and constructed inputs.
//!
//! The `compiled_module_strategy()` now produces non-trivial values
//! for behaviours, compiler_version, source, and abstract_form
//! (including Form::Record, Form::NativeRecord, callbacks, and
//! functions), so the idempotence property is exercised across all
//! diff axes rather than passing vacuously on empty fields.

use super::beam_diff_common as common;

use proptest::prelude::*;

use erly_syntax::beam_diff::diff_modules;

proptest! {
    // Bounded run count so the test stays well inside any default
    // budget; the property is structural and a small-N sweep is enough.
    #![proptest_config(ProptestConfig {
        cases: 64,
        ..ProptestConfig::default()
    })]

    #[test]
    fn diff_self_is_empty(m in common::compiled_module_strategy()) {
        let d = diff_modules(&m, &m);
        prop_assert!(d.is_empty(), "diff_modules(m, m) must be empty");
    }
}
