//! Source guards for selected SSL registration and trap ownership.

const MANIFEST: &str = include_str!("../Cargo.toml");
const LIB_SOURCE: &str = include_str!("../src/lib.rs");
const DISPATCH_SOURCE: &str = include_str!("../src/dispatch.rs");
const HO_SOURCE: &str = include_str!("../src/ho_dispatch.rs");
const TLS_SOURCE: &str = include_str!("../src/tls.rs");

#[test]
fn selected_ssl_forwards_the_complete_lower_feature_cohort() {
    let feature = MANIFEST
        .split("term-heap-kernel-migration = [")
        .nth(1)
        .expect("selected SSL feature")
        .split(']')
        .next()
        .expect("selected SSL feature body");
    for dependency in [
        "dreamvm-term",
        "dreamvm-error",
        "dreamvm-bif-traits",
        "dreamvm-bif-inet",
        "dreamvm-bif-crypto",
        "dreamvm-process",
        "dreamvm-resources",
    ] {
        assert!(
            feature.contains(dependency),
            "missing {dependency} forwarding"
        );
    }
}

#[test]
fn selected_ssl_hides_only_the_legacy_stateless_table() {
    let gate = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    let module = LIB_SOURCE.find("mod dispatch;").expect("legacy module");
    let export = LIB_SOURCE
        .find("pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};")
        .expect("legacy exports");
    assert!(LIB_SOURCE[..module].ends_with(&format!("{gate}\n")));
    assert!(LIB_SOURCE[..export].ends_with(&format!("{gate}\n")));
    assert!(LIB_SOURCE.contains("pub use ho_dispatch::SslHoBifTable;"));
    assert!(HO_SOURCE.contains("ssl_filter_cipher_suites_2_ho"));
    assert!(DISPATCH_SOURCE.contains("pub use dreamvm_error::BifFn;"));
}

#[test]
fn selected_ssl_traps_carry_only_host_replies() {
    let selected_surface = TLS_SOURCE
        .split("#[cfg(all(test, not(feature = \"term-heap-kernel-migration\")))]")
        .next()
        .expect("selected production surface");
    assert!(TLS_SOURCE.contains("enum SslTrapReply"));
    assert!(TLS_SOURCE.contains("dreamvm_bif_inet::trap_io(\n        future,"));
    assert!(TLS_SOURCE.contains("struct ListenResumeRecipe"));
    assert!(TLS_SOURCE.contains("trap_blocking_resume_with"));
    assert!(TLS_SOURCE.contains("CancelToken"));
    assert!(TLS_SOURCE.contains("impl ResumeRecipe for SslResumeRecipe"));
    let legacy_blocking = TLS_SOURCE
        .find("dreamvm_resources::native_trap::trap_blocking_with(")
        .expect("default blocking adapter");
    let selected_listen = TLS_SOURCE
        .find("fn trap_ssl_listen<OP>")
        .expect("selected listener adapter");
    assert!(legacy_blocking < selected_listen);
    assert_eq!(
        TLS_SOURCE
            .matches("native_trap::trap_blocking_with(")
            .count(),
        1
    );
    assert!(!selected_surface.contains("trap_io(async move"));
    assert!(!selected_surface.contains("OffHeapTerm"));
    assert!(!selected_surface.contains("ExecutionWord"));
}

#[test]
fn selected_listener_reserves_before_commit_and_publishes_afterward() {
    let recipe = TLS_SOURCE
        .split("impl ResumeRecipe for ListenResumeRecipe")
        .nth(1)
        .expect("listener recipe")
        .split("fn trap_ssl_listen")
        .next()
        .expect("listener recipe body");
    let reserve = recipe.find("try_reserve(1)").expect("capacity reservation");
    let commit = reserve
        + recipe[reserve..]
            .find("context.return_term")
            .expect("successful term commit");
    let publish = recipe
        .find("listeners.insert")
        .expect("registry publication");
    assert!(reserve < commit && commit < publish);
    assert!(recipe.contains("listeners.contains_key(&key)"));
}
