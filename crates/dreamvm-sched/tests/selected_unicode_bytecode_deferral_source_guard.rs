//! Source guard for selected UTF-16/32 Unicode bytecode admission.

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("declaration body opens");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
        match *byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..body_start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("declaration body closes: {declaration}")
}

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
fn selected_unicode_redirect_uses_the_resident_undef_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let request = declaration_body(interp, "fn request_synthetic_undef_materialization(");
    for required in [
        "PreparedTermBuildPlan::build(arity",
        "ResidentExceptionRootSelection::x_prefix(arity)",
        "ResidentExceptionInstallMetadata::undef_with_synthetic_frame()",
        "ResidentExceptionInstallMetadata::undef_with_synthetic_frame_omitting_raise_site()",
    ] {
        assert!(
            request.contains(required),
            "resident undef transaction lost {required}"
        );
    }
    for forbidden in ["ExecutionWord", "OffHeapTerm", "OwnedTerm", "Exception::"] {
        assert!(
            !request.contains(forbidden),
            "resident undef transaction regained {forbidden}"
        );
    }

    let redirect = declaration_body(interp, "fn dispatch_synthetic_user_mfa(");
    assert_eq!(
        redirect
            .matches("request_synthetic_undef_materialization(")
            .count(),
        2,
        "both absent-module and absent-export paths use the resident terminal"
    );
    assert!(redirect.contains("InterpError::ModuleNotLoaded"));
    assert!(redirect.contains("selected_call_trace_preflight"));
    assert!(redirect.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            return self.signal_autoload("
    ));
    assert!(redirect.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            let exception = Exception::undef_with_mfa_no_interner("
    ));
    assert_eq!(
        redirect.matches("InterpError::Exception").count(),
        1,
        "only the cfg-default missing-export arm retains raw Exception authority"
    );

    let error = include_str!("../../dreamvm-error/src/exception.rs");
    let tail = declaration_body(
        error,
        "pub fn undef_with_synthetic_frame_omitting_raise_site()",
    );
    assert!(tail.contains("Self::undef_with_synthetic_frame()"));
    assert!(tail.contains("metadata.omit_raise_site_frame = true"));
}

#[test]
fn unicode_deferral_evidence_uses_committed_beam_and_otp_oracle() {
    let fixtures = include_str!("../../dreamvm-test-fixtures/src/lib.rs");
    let oracle = include_str!("../../dreamvm/tests/unicode_conversion_oracle.rs");

    assert!(fixtures.contains("UNICODE_CONV_WRAPPER_BEAM"));
    assert!(oracle.contains("fixture_bytes(\"unicode_conv_wrapper\")"));
    assert!(oracle.contains("fn out_utf16_big()"));
    assert!(oracle.contains("fn out_utf16_surrogate_pair()"));
    assert!(oracle.contains("fn binary_2_utf16_traps_to_bytecode()"));
    assert!(oracle.contains("fn utf16_lone_high_surrogate_error()"));
    assert!(oracle.contains("fn utf16_truncated_high_surrogate_incomplete()"));
    assert!(oracle.contains("fn in_utf32_big_supplementary()"));
    assert!(oracle.contains("fn utf32_oversize_error()"));
    assert!(oracle.contains("fn utf32_truncated_tail_incomplete()"));
    assert!(oracle.contains("OTP 29.0.5"));
}
