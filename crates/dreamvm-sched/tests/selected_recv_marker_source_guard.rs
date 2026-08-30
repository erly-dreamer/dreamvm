//! Source guard for selected receive-marker settlement.

#[test]
fn selected_receive_marker_reserve_writes_one_exact_atom_word() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let start = interp
        .find("fn op_recv_marker_reserve(")
        .expect("receive-marker reserve opcode");
    let end = interp[start..]
        .find("\n    /// recv_marker_bind")
        .map(|offset| start + offset)
        .expect("end of receive-marker reserve opcode");
    let reserve = &interp[start..end];

    assert!(reserve.contains(".term_context"));
    assert!(reserve.contains(".existing(\"undefined\")"));
    assert!(reserve.contains(".atom_word(&undefined)"));
    assert!(reserve.contains("write_process_word(*dst, undefined)"));
    assert!(reserve.contains("cfg(not(feature = \"term-heap-kernel-migration\"))"));
    assert!(reserve.contains("store_register(*dst, Term::atom(undefined)"));
}

#[test]
fn selected_receive_marker_family_keeps_inert_lifecycle_and_real_evidence() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    for marker in [
        "fn op_recv_marker_bind(",
        "fn op_recv_marker_clear(",
        "fn op_recv_marker_use(",
    ] {
        let start = interp
            .find(marker)
            .expect("receive-marker lifecycle opcode");
        let body = &interp[start..start + 420.min(interp.len() - start)];
        assert!(body.contains("self.process.ip += 1"));
        assert!(!body.contains("Term::"));
    }

    let fixtures = include_str!("../../dreamvm-test-fixtures/src/lib.rs");
    let oracle = include_str!("selected_recv_marker_oracle.rs");
    assert!(fixtures.contains("RECV_MARKER_TEST_BEAM"));
    assert!(fixtures.contains("\"recv_marker_test\""));
    assert!(oracle.contains("fixture_bytes(FIXTURE)"));
    assert!(oracle.contains("activate_portable_module"));
    assert!(oracle.contains("spawn_activated_module"));
    assert!(oracle.contains("OtpInstallation::discover"));
}
