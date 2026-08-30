//! Source laws for selected `release_handler:install_release/1,2` settlement.

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("declaration body must open");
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
    panic!("declaration body must close: {declaration}")
}

fn cfg_item<'source>(source: &'source str, cfg: &str, declaration: &str) -> &'source str {
    let start = source
        .find(cfg)
        .unwrap_or_else(|| panic!("missing cfg: {cfg}"));
    declaration_body(&source[start..], declaration)
}

#[test]
fn selected_release_check_projects_and_restores_the_exact_process_words() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let selected = cfg_item(
        interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn try_intercept_release_handler_install(",
        "fn try_intercept_release_handler_install(",
    );
    assert!(selected.contains("decode_selected_term_string"));
    assert!(selected.contains("CodeServiceOperation::ReleaseInstallCheck"));
    assert!(selected.contains("project_tuple_element_into(completion, 0"));
    assert!(selected.contains("project_tuple_element_into(completion, 1"));
    assert!(selected.contains("project_tuple_element_into(completion, 2"));
    assert!(selected.contains("write_process_word(Register::X(0), original)"));
    assert!(selected.contains("prepare_selected_release_install_mismatch"));
    assert!(selected.contains("finish_resident_stateless_bif_replay"));
    for old_authority in [
        ".view()",
        "Term::",
        "term_to_string(",
        "finish_intercept_value",
        "InterpError::Exception",
        "Vec<Term>",
    ] {
        assert!(
            !selected.contains(old_authority),
            "selected release intercept retains old authority: {old_authority}"
        );
    }

    let default = cfg_item(
        interp,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn try_intercept_release_handler_install(",
        "fn try_intercept_release_handler_install(",
    );
    assert!(default.contains("term_to_string(&self.process.x_regs[0])"));
    assert!(default.contains("finish_intercept_value(error, is_tail)"));
}

#[test]
fn mismatch_uses_the_live_resident_result_build_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let prepare = declaration_body(interp, "fn prepare_selected_release_install_mismatch(");
    assert!(prepare.contains("ResidentBifTarget::ReleaseInstallMismatch"));
    assert!(prepare.contains("Register::X(0)"));
    assert!(prepare.contains("Label::NO_FAIL"));
    assert!(prepare.contains("Vec::new()"));

    let invoke = declaration_body(interp, "pub fn invoke_resident_stateless_bif(");
    assert!(invoke.contains("ResidentBifTarget::ReleaseInstallMismatch"));
    assert!(invoke.contains("PreparedTermBuildPlan::build(0"));
    assert!(invoke.contains("no_erts_upgrade_path"));
    assert!(invoke.contains("ResidentStatelessBifStagedTerminal::ReturnBuild"));

    let kernel = include_str!("../src/process_kernel.rs");
    let install = declaration_body(kernel, "fn install_running_resident_stateless_bif(");
    assert!(install.contains("build_running_resident_stateless_term"));
    assert!(install.contains("finish_resident_stateless_bif_return_build"));
    assert!(install.contains("ResidentBifTarget::ReleaseInstallMismatch"));

    for source in [
        include_str!("../src/task.rs"),
        include_str!("../src/root_inventory.rs"),
        include_str!("../src/run_loop/mod.rs"),
    ] {
        assert!(!source.contains("ReleaseInstallMismatch"));
    }
}

#[test]
fn real_beam_and_pinned_otp_pin_mismatch_and_fallthrough_behavior() {
    let source =
        include_str!("../../dreamvm-test-fixtures/sources/release_restart_intercept_test.erl");
    assert!(source.contains("release_handler:install_release(\"2\")"));
    assert!(source.contains("release_handler:install_release(\"999\")"));

    let bytes = dreamvm_test_fixtures::fixture_bytes("release_restart_intercept_test");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse pinned release restart fixture");
    let rendered = format!("{repr:?}");
    assert!(rendered.contains("install_release"));

    let oracle = include_str!("../../dreamvm/tests/release_restart_intercept_probe.rs");
    assert!(oracle.contains("install_release_ancient_or_future_erts_fails_loud"));
    assert!(oracle.contains("install_release_unknown_vsn_falls_through_to_undef"));
    assert!(oracle.contains("pinned_otp_unknown_release_reaches_the_real_handler"));
    assert!(oracle.contains("OtpInstallation::discover()"));
    assert!(oracle.contains("no_erts_upgrade_path"));
}
