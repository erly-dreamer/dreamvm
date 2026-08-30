//! Structural guard for the selected init stop and heart boundary.

use std::fs;
use std::path::{Path, PathBuf};

fn source(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).expect("guarded Rust source")
}

fn preceding_cfg<'a>(source: &'a str, signature: &str) -> &'a str {
    let offset = source
        .find(signature)
        .unwrap_or_else(|| panic!("missing guarded function: {signature}"));
    &source[offset.saturating_sub(96)..offset]
}

#[test]
fn selected_init_intercept_has_no_legacy_stop_or_heart_authority() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let interp = source(manifest.join("../dreamvm-interp/src/lib.rs"));
    let production = interp
        .split_once("\n#[cfg(test)]\nmod tests {")
        .expect("interpreter test boundary")
        .0;

    for signature in [
        "fn deliver_heart_shutdown(",
        "fn stop_heart(ctx: &mut ProcessBifCtx<'_>)",
        "fn dispatch_init<P: SchedulingPolicy>(",
    ] {
        assert!(
            preceding_cfg(production, signature)
                .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
            "selected production must not compile the legacy init stop helper: {signature}",
        );
    }

    assert_eq!(
        production.matches("deliver_heart_shutdown(").count(),
        2,
        "the default helper must retain only its definition and stop_heart caller",
    );
    assert_eq!(
        production.matches("stop_heart(ctx)").count(),
        2,
        "only default init:stop/0,1 may call the heart shutdown helper",
    );

    let init_intercept = production
        .split_once("    fn try_intercept_init(\n")
        .expect("init intercept")
        .1
        .split_once("\n    /// Try the `net_kernel:*` intercept")
        .expect("init intercept boundary")
        .0;
    let selected_init = init_intercept
        .split_once("#[cfg(feature = \"term-heap-kernel-migration\")]\n        {")
        .expect("selected init intercept")
        .1;
    assert!(selected_init.contains("func_name != \"get_argument\" || arity != 1"));
    assert!(!selected_init.contains("stop_heart"));
    assert!(!selected_init.contains("deliver_heart_shutdown"));
}
