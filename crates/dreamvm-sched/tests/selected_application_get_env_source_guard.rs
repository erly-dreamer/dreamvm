//! Source guard for selected bare-node `application_controller:get_env/2,3`.

#[test]
fn selected_get_env_uses_only_exact_process_words() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let start = interp
        .find("fn try_intercept_application_controller(")
        .expect("application-controller intercept");
    let end = interp[start..]
        .find("\n    fn try_intercept_heart(")
        .map(|offset| start + offset)
        .expect("end of application-controller intercept");
    let intercept = &interp[start..end];

    assert!(intercept.contains("let result: ProcessWord"));
    assert!(intercept.contains("let terms = ctx"));
    assert!(intercept.contains(".term_context"));
    assert!(intercept.contains(".existing(\"undefined\")"));
    assert!(intercept.contains(".atom_word(&undefined)"));
    assert!(intercept.contains("self.process.x_regs[2]"));
    assert!(intercept.contains("self.process.x_regs[0] = result"));
    assert!(intercept.contains("self.tail_return_step()"));
    assert!(!intercept.contains("let atom ="));
    assert!(!intercept.contains("Term::atom(erly_symbols::Atom::from_utf8"));
}

#[test]
fn get_env_evidence_uses_committed_bytecode_and_pinned_otp() {
    let fixtures = include_str!("../../dreamvm-test-fixtures/src/lib.rs");
    let oracle = include_str!("selected_application_get_env_oracle.rs");

    assert!(fixtures.contains("APPLICATION_GET_ENV_PROBE_BEAM"));
    assert!(fixtures.contains("\"application_get_env_probe\""));
    assert!(oracle.contains("fixture_bytes(FIXTURE)"));
    assert!(oracle.contains("activate_portable_module"));
    assert!(oracle.contains("spawn_activated_module"));
    assert!(oracle.contains("OtpInstallation::discover"));
    assert!(oracle.contains("{undefined,fallback}\\n"));
}
