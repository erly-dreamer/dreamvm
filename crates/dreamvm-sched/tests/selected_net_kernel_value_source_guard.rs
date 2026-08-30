//! Source guard for selected `net_kernel` scalar value intercepts.

#[test]
fn selected_net_kernel_values_use_exact_atom_words() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let semantic_start = interp
        .find("fn dispatch_net_kernel(")
        .expect("net-kernel value classifier");
    let semantic_end = interp[semantic_start..]
        .find("\nfn round_ticktime_to_intensity(")
        .map(|offset| semantic_start + offset)
        .expect("end of net-kernel value classifier");
    let semantic = &interp[semantic_start..semantic_end];
    assert!(semantic.contains(") -> Option<erly_symbols::Atom>"));
    assert!(semantic.contains("Atom::from_utf8(answer)"));
    assert!(!semantic.contains("Term::atom"));

    let intercept_start = interp
        .find("fn try_intercept_net_kernel(")
        .expect("net-kernel intercept");
    let intercept_end = interp[intercept_start..]
        .find("\n    /// The `net_kernel:start/1,2` on-demand-distribution arm.")
        .map(|offset| intercept_start + offset)
        .expect("end of scalar net-kernel intercept");
    let intercept = &interp[intercept_start..intercept_end];
    assert!(intercept.contains(".term_context"));
    assert!(intercept.contains(".existing(result.as_str())"));
    assert!(intercept.contains(".atom_word(&result)"));
    assert!(intercept.contains("self.process.x_regs[0] = result"));
    assert!(intercept.contains("self.tail_return_step()"));
    assert!(intercept.contains("Term::atom(result)"));
}

#[test]
fn net_kernel_value_evidence_uses_committed_bytecode_and_pinned_otp() {
    let fixtures = include_str!("../../dreamvm-test-fixtures/src/lib.rs");
    let oracle = include_str!("selected_net_kernel_value_oracle.rs");

    assert!(fixtures.contains("NET_KERNEL_VALUE_PROBE_BEAM"));
    assert!(fixtures.contains("\"net_kernel_value_probe\""));
    assert!(oracle.contains("fixture_bytes(FIXTURE)"));
    assert!(oracle.contains("activate_portable_module"));
    assert!(oracle.contains("spawn_activated_module"));
    assert!(oracle.contains("OtpInstallation::discover"));
    assert!(oracle.contains("{ignored,true}\\n"));
}
