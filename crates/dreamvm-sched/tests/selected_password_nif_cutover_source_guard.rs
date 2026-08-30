//! Source laws for selected password NIF dispatch.

use std::fs;
use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body_start..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body_start + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

fn cfg_item<'source>(source: &'source str, cfg: &str, marker: &str) -> &'source str {
    let cfg_start = source
        .find(cfg)
        .unwrap_or_else(|| panic!("missing cfg: {cfg}"));
    rust_item(&source[cfg_start..], marker)
}

fn assert_no_old_authority(item_name: &str, item: &str) {
    for forbidden in [
        "Vec<Term>",
        "ExecutionWord",
        "InterpError::Exception",
        "NativeOutcome::Except",
        ".view()",
    ] {
        assert!(
            !item.contains(forbidden),
            "selected password NIF item {item_name} retains {forbidden}"
        );
    }
}

#[test]
fn selected_password_nifs_have_no_dispatch_level_intercept() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let default = cfg_item(
        &interp,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn try_intercept_password_nif(",
        "fn try_intercept_password_nif(",
    );

    assert!(default.contains("let args: Vec<Term>"));
    assert!(default.contains("self.dispatch_bif(bif_ref, &args)"));
    assert!(default.contains("NativeOutcome::Except(exc)"));
    assert!(default.contains("InterpError::Exception(exc)"));

    let call =
        "self.try_intercept_password_nif(module_name, func_name, dest_arity, arity, is_tail)";
    assert_eq!(interp.matches(call).count(), 1);
    assert!(interp.contains(&format!(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if let Some(res) =\n            {call}"
    )));
}

#[test]
fn selected_registered_password_kernels_use_resident_holders() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let external = cfg_item(
        &interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    #[allow(clippy::too_many_arguments)]\n    fn dispatch_static_bif_call(",
        "fn dispatch_static_bif_call(",
    );
    let local = cfg_item(
        &interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn op_nif_start_bif_intercept(",
        "fn op_nif_start_bif_intercept(",
    );
    let replay = rust_item(&interp, "fn finish_resident_stateless_bif_replay(");

    assert!(external.contains("prepare_resident_stateless_bif_x_prefix("));
    assert!(external.contains("finish_resident_stateless_bif_replay()"));
    assert!(local.contains("ResidentStatelessBifSite::NifStartBifIntercept"));
    assert!(local.contains("prepare_resident_stateless_bif_x_prefix("));
    assert!(local.contains("finish_resident_stateless_bif_replay()"));

    assert_no_old_authority("dispatch_static_bif_call", external);
    assert_no_old_authority("op_nif_start_bif_intercept", local);
    assert_no_old_authority("finish_resident_stateless_bif_replay", replay);
}

#[test]
fn unregistered_password_wrapper_functions_stay_in_bytecode() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let dispatch = rust_item(&interp, "fn dispatch_resolved_mfa_after_preflight(");
    let call_ext = rust_item(&interp, "fn op_call_ext<const JIT: bool>(");

    let intercept = dispatch
        .find("self.run_intercept_chain(")
        .expect("resolved MFA dispatch consults its intercepts");
    let static_bif = dispatch[intercept..]
        .find("self.dispatch_static_bif_call(")
        .map(|offset| intercept + offset)
        .expect("resolved MFA dispatch consults resident static BIFs after intercepts");
    let fallthrough = dispatch[static_bif..]
        .rfind("FallThrough")
        .map(|offset| static_bif + offset)
        .expect("an unregistered MFA falls through after native lookup");
    assert!(intercept < static_bif && static_bif < fallthrough);
    assert!(call_ext.contains("self.op_call_ext_user_module_fallback::<JIT>(dest, module)"));

    let password = read(root.join("crates/dreamvm-bif-password/src/dispatch.rs"));
    assert!(password.contains("\"Elixir.Pbkdf2.Base\""));
    assert!(password.contains("the whole all-bytecode `Pbkdf2.Base` surface"));
}

#[test]
fn real_beam_pins_password_outputs_fairness_and_cancellation() {
    let root = workspace_root();
    let oracle = read(root.join("crates/dreamvm/tests/password_fairness.rs"));
    assert!(oracle.contains("fixture_bytes(\"password_bcrypt_stub\")"));
    assert!(oracle.contains("fixture_bytes(\"password_argon2_stub\")"));
    assert!(oracle.contains("fixture_bytes(\"password_fairness_probe\")"));
    assert!(
        oracle.contains("fn password_nif_bytes_outputs_and_errors_match_the_pinned_packages()")
    );
    assert!(oracle.contains("fn bcrypt_and_argon2_hash_and_verify_let_other_processes_run()"));
    assert!(
        oracle.contains("fn killing_a_password_caller_does_not_resume_it_with_worker_output()")
    );

    let fixture =
        read(root.join("crates/dreamvm-test-fixtures/sources/password_fairness_probe.erl"));
    assert!(fixture.contains("running their C NIFs on the mise-pinned OTP release"));
    assert!(fixture.contains("$2b$04$OiHAOiHAOiHAOiHAOiHAOethgRQWT3HBna4CEt5G9tr.doHoJSJHy"));
    assert!(fixture.contains("$argon2id$v=19$m=256,t=1,p=1"));
    assert!(fixture.contains("cancelled_bcrypt_discards_output()"));
    assert!(fixture.contains("{unexpected_hash, _} -> leaked_output"));
}
