//! Source guard for selected UTF-16/32 Unicode bytecode admission.

#[test]
fn selected_unicode_deferral_uses_exact_resident_encoding_projection() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let start = interp
        .find("fn unicode_bif_defers_to_bytecode(")
        .expect("unicode bytecode-deferral predicate");
    let end = interp[start..]
        .find("\n    fn try_intercept_unicode_encoding_trap(")
        .map(|offset| start + offset)
        .expect("end of unicode encoding classifier");
    let classifier = &interp[start..end];

    assert!(classifier.contains("ctx.term_context"));
    assert!(classifier.contains("with_selected_resident_term("));
    assert!(classifier.contains("selected_is_utf16_or_utf32_encoding"));
    assert!(classifier.contains("encoding.tuple_arity()"));
    assert_eq!(classifier.matches(".with_tuple_element(0").count(), 1);
    assert_eq!(classifier.matches(".with_tuple_element(1").count(), 1);
    assert!(classifier.contains("family.atom_name_is(\"utf16\")"));
    assert!(classifier.contains("family.atom_name_is(\"utf32\")"));
    assert!(classifier.contains("byte_order.atom_name_is(\"big\")"));
    assert!(classifier.contains("byte_order.atom_name_is(\"little\")"));
    assert!(classifier.contains("cfg(not(feature = \"term-heap-kernel-migration\"))"));
}

#[test]
fn unicode_deferral_evidence_uses_committed_beam_and_otp_oracle() {
    let fixtures = include_str!("../../dreamvm-test-fixtures/src/lib.rs");
    let oracle = include_str!("../../dreamvm/tests/unicode_conversion_oracle.rs");

    assert!(fixtures.contains("UNICODE_CONV_WRAPPER_BEAM"));
    assert!(oracle.contains("fixture_bytes(\"unicode_conv_wrapper\")"));
    assert!(oracle.contains("fn out_utf16_big()"));
    assert!(oracle.contains("fn out_utf16_surrogate_pair()"));
    assert!(oracle.contains("fn in_utf32_big_supplementary()"));
    assert!(oracle.contains("OTP 29.0.5"));
}
