//! Source-law guard for the selected hidden fiber bootstrap.

fn occurrences(haystack: &str, needle: &str) -> usize {
    haystack.match_indices(needle).count()
}

#[test]
fn selected_bootstrap_uses_the_lexical_bif_abi() {
    let registry = include_str!("../../dreamvm-fiber/src/registry.rs");
    let selected = registry
        .split("pub fn fiber_bootstrap<'call>(")
        .nth(1)
        .expect("selected bootstrap body")
        .split("#[cfg(all(test,")
        .next()
        .expect("selected bootstrap test boundary");
    assert!(selected.contains("call: &mut NativeCall<'call>"));
    assert!(selected.contains("args: BifArgs<'call>"));
    assert!(selected.contains("argument.as_small()"));
    assert!(selected.contains("NativeOutcome::TrapFuture(Box::pin(fiber))"));
    for forbidden in ["&[Term]", "ReprView", "OffHeapTerm", "NativeOutcome::Trap("] {
        assert!(
            !selected.contains(forbidden),
            "selected bootstrap must not retain legacy authority: {forbidden}"
        );
    }
}

#[test]
fn selected_registration_has_no_manual_bif_row() {
    let fiber = include_str!("../src/fiber.rs");
    let registration = fiber
        .split("#[cfg(feature = \"term-heap-kernel-migration\")]\n    bif_table.extend_entries")
        .nth(1)
        .expect("selected registration");
    let registration = registration
        .split("/// Build the synthetic")
        .next()
        .expect("selected registration boundary");
    for required in [
        "dreamvm_bif_traits::BifRegistration",
        "dreamvm_bif_traits::BifCostModel::Constant(0)",
        "func: dreamvm_fiber::fiber_bootstrap as BifFn",
        "NativeAuthoringSurface::DreamBif",
    ] {
        assert!(registration.contains(required), "missing {required}");
    }
    assert!(!registration.contains("BifRegistration::manual"));
}

#[test]
fn direct_and_pending_startup_install_only_the_scalar_token() {
    let fiber = include_str!("../src/fiber.rs");
    let run_loop = include_str!("../src/run_loop/mod.rs");
    let table = include_str!("../../dreamvm-process/src/table.rs");
    let resident_store = include_str!("../src/resident_store.rs");
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");

    assert!(fiber.contains("spawn_selected_beam_fiber_entry(module, boot_fn, token"));
    assert!(fiber.contains("with_pending_beam_fiber_bootstrap_term_scope("));
    assert!(run_loop.contains("fn reserve_selected_beam_fiber_process"));
    assert!(run_loop.contains("with_selected_fiber_bootstrap_term_scope(|scope|"));
    assert!(table.contains("pub fn with_selected_fiber_bootstrap_term_scope"));
    assert!(resident_store.contains("fn with_pending_beam_fiber_bootstrap_term_scope"));
    assert!(interp.contains("pub fn new_selected_fiber_bootstrap_in_term_scope"));
    assert!(interp.contains("process.x_regs[0] = token;"));

    assert_eq!(
        occurrences(run_loop, "with_selected_fiber_bootstrap_term_scope("),
        1,
        "the fresh-owner terminal has one scheduler caller"
    );
    assert_eq!(
        occurrences(fiber, "with_pending_beam_fiber_bootstrap_term_scope("),
        1,
        "the pending-resident terminal has one scheduler caller"
    );
    assert_eq!(
        occurrences(run_loop, "new_selected_fiber_bootstrap_in_term_scope(")
            + occurrences(fiber, "new_selected_fiber_bootstrap_in_term_scope("),
        2,
        "the purpose constructor serves direct and pending startup only"
    );
}

#[test]
fn selected_startup_never_rebuilds_a_legacy_term_argument() {
    let fiber = include_str!("../src/fiber.rs");
    let selected_direct = fiber
        .split("let pid = sched.spawn_selected_beam_fiber_entry")
        .nth(1)
        .expect("selected direct startup")
        .split("sched.track_pending_fiber_bootstrap")
        .next()
        .expect("direct startup boundary");
    let selected_pending = fiber
        .split("let mut interp = match lease.with_pending_beam_fiber_bootstrap_term_scope")
        .nth(1)
        .expect("selected pending startup")
        .split("interp.ip = entry_ip")
        .next()
        .expect("pending startup boundary");
    for selected in [selected_direct, selected_pending] {
        for forbidden in ["Term::int", "set_args", "OffHeapTerm", "ExecutionWord"] {
            assert!(
                !selected.contains(forbidden),
                "selected startup must not use {forbidden}"
            );
        }
    }
}
