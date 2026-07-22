//! Structural guard for the production-default cold-start spot row.

const BENCH_SOURCE: &str = include_str!("../benches/embedded_cold_start.rs");

#[test]
fn production_default_spot_does_not_construct_the_enabled_bundle() {
    let (_, after_production) = BENCH_SOURCE
        .split_once("let production = embedded_otp_bundle_without_image();")
        .expect("benchmark must construct its detached production bundle");
    let (setup, rows) = after_production
        .split_once("let mut group = c.benchmark_group")
        .expect("benchmark must separate shared setup from Criterion rows");

    assert!(
        !setup.contains("embedded_otp_bundle()"),
        "shared setup must not attach the image before Criterion filters rows"
    );
    assert!(
        !setup.contains("BootImage::decode"),
        "shared setup must not decode the image before Criterion filters rows"
    );

    let (_, disabled_and_after) = rows
        .split_once("group.bench_function(\"embedded_otp_boot_to_ready_image_disabled\"")
        .expect("benchmark must retain the production-default spot row");
    let (disabled, _) = disabled_and_after
        .split_once("group.finish();")
        .expect("production-default row must end before the group");
    assert!(
        disabled.contains("runtime_bundle(production.clone())"),
        "production-default row must clone the already detached bundle"
    );
    assert!(
        !disabled.contains("embedded_otp_bundle()"),
        "production-default row must not construct the image-enabled bundle"
    );

    for enabled_row in [
        "embedded_otp_bundle_construct",
        "embedded_otp_boot_to_ready\"",
    ] {
        let (_, enabled_and_after) = rows
            .split_once(&format!("group.bench_function(\"{enabled_row}"))
            .unwrap_or_else(|| panic!("benchmark must retain enabled row {enabled_row}"));
        let (enabled, _) = enabled_and_after
            .split_once("group.bench_function")
            .expect("enabled rows must precede another benchmark row");
        assert!(
            enabled.contains("embedded_otp_bundle()"),
            "enabled row {enabled_row} must attach the image only inside its selected closure"
        );
    }
}
