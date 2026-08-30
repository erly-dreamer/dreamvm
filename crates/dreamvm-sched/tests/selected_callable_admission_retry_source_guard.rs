//! Source guard for selected old-generation callable-admission retry.

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn callable_admission_retry_rejoins_the_destination_scoped_trap_terminal() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let run_loop = include_str!("../src/run_loop/mod.rs");

    let recipe = rust_item(
        interp,
        "impl dreamvm_error::ResumeRecipe for CallableAdmissionRetryWake",
    );
    assert!(recipe.contains("context.return_term"));
    assert!(recipe.contains("debug_assert!(roots.is_empty())"));
    assert!(recipe.contains("builder.atom(erly_symbols::Atom::known(\"ok\"))"));
    assert!(recipe.contains("builder.select_result(placeholder)"));

    let future = rust_item(interp, "pub fn take_callable_admission_future(");
    assert!(future.contains("let _ = retry.wait().await"));
    assert!(future.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        return Some(Box::pin(async move"
    ));
    let selected = future
        .split("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .nth(1)
        .expect("callable admission keeps a selected completion branch");
    assert!(selected.contains("TrapCompletion::Resume(Box::new(CallableAdmissionRetryWake))"));
    assert!(!selected.contains("Term::"));
    assert!(!selected.contains("Ok("));

    assert_eq!(
        run_loop.matches("take_callable_admission_future()").count(),
        2,
        "direct and higher-order retry consumers share the same future"
    );
    for consumer in run_loop.split("take_callable_admission_future()").skip(1) {
        let install = consumer
            .find("install_pending_trap(&erl_pid, future)")
            .expect("each callable retry reaches trap publication");
        let next_consumer = consumer
            .find("take_callable_admission_future()")
            .unwrap_or(usize::MAX);
        assert!(install < next_consumer);
    }
}

#[test]
fn real_fun_generation_differential_pins_reload_and_purge_semantics() {
    let differential =
        include_str!("../../dreamvm-cli/tests/dream_fun_generation_lifecycle_diff.rs");
    assert!(differential.contains("local_fun_reload_generation_semantics_match_pinned_otp"));
    assert!(differential.contains("hard_purge_contract_matches_pinned_otp"));
    assert!(differential.contains("convergence_fun_gen_v1.beam"));
    assert!(differential.contains("convergence_fun_gen_v2.beam"));
    assert!(differential.contains("let otp = run_otp(&otp_root"));
    assert!(differential.contains("let dream = run_dream(&otp_root"));
}
