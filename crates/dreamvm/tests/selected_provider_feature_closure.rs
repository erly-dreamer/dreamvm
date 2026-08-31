//! Selected facade provider-feature closure.

use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("dreamvm crate belongs to the workspace")
        .to_path_buf()
}

fn manifest(crate_name: &str) -> String {
    std::fs::read_to_string(
        workspace_root()
            .join("crates")
            .join(crate_name)
            .join("Cargo.toml"),
    )
    .unwrap_or_else(|error| panic!("read {crate_name} manifest: {error}"))
}

fn selected_feature_body(manifest: &str) -> &str {
    manifest
        .split_once("term-heap-kernel-migration = [")
        .expect("selected feature declaration")
        .1
        .split_once(']')
        .expect("selected feature list terminator")
        .0
}

#[test]
fn facade_providers_are_unconditional_across_compositions() {
    let facade = manifest("dreamvm");
    let selected = selected_feature_body(&facade);

    assert!(
        !facade.contains("default-only-providers"),
        "the retired provider selector must not remain in the facade"
    );
    assert!(
        facade.contains("default = [\"unsafe-arena\"]"),
        "the default facade must not select a provider-only composition"
    );

    for provider in ["dreamvm-bif-jiffy", "dreamvm-bif-zstd"] {
        let dependency = facade
            .lines()
            .find(|line| line.starts_with(&format!("{provider} = ")))
            .unwrap_or_else(|| panic!("facade dependency for {provider}"));
        assert!(
            !dependency.contains("optional = true"),
            "{provider} must remain linked in every facade composition"
        );
        assert!(
            !selected.contains(&format!("\"dep:{provider}\"")),
            "selected composition must forward {provider} without activating it"
        );
    }
}

#[test]
fn selected_facade_forwards_every_live_provider_boundary() {
    let facade = manifest("dreamvm");
    let selected = selected_feature_body(&facade);
    for provider in [
        "dreamvm-bif-asn1",
        "dreamvm-bif-crypto",
        "dreamvm-bif-erlang",
        "dreamvm-bif-file",
        "dreamvm-bif-inet",
        "dreamvm-bif-jiffy",
        "dreamvm-bif-zstd",
        "dreamvm-bif-lists",
        "dreamvm-bif-maps",
        "dreamvm-bif-os-mon",
        "dreamvm-bif-password",
        "dreamvm-bif-ssl",
        "dreamvm-code-server",
        "dreamvm-error",
        "dreamvm-ets",
        "dreamvm-interp",
        "dreamvm-logging",
        "dreamvm-persistent-term",
        "dreamvm-resources",
        "dreamvm-sched",
        "dreamvm-term",
    ] {
        let provider_manifest = manifest(provider);
        assert!(
            provider_manifest.contains("term-heap-kernel-migration = ["),
            "{provider} must expose the selected boundary before facade forwarding"
        );
        assert!(
            selected.contains(&format!("\"{provider}/term-heap-kernel-migration\"")),
            "selected facade omitted {provider}"
        );
    }
}

#[test]
fn selected_scheduler_tests_use_the_selected_facade_graph() {
    let harness = manifest("dreamvm-test-harness");
    let harness_selected = selected_feature_body(&harness);
    for forwarded in ["dreamvm", "dreamvm-error", "dreamvm-interp", "dreamvm-term"] {
        assert!(
            harness_selected.contains(&format!("\"{forwarded}/term-heap-kernel-migration\"")),
            "selected test harness omitted {forwarded}"
        );
    }
    assert!(harness_selected.contains("\"runtime\""));

    let scheduler = manifest("dreamvm-sched");
    let scheduler_selected = selected_feature_body(&scheduler);
    assert!(
        scheduler_selected.contains("\"dreamvm-test-harness/term-heap-kernel-migration\""),
        "selected scheduler tests must not reintroduce the default facade graph"
    );
    assert!(
        scheduler.contains(
            "dreamvm-test-harness = { path = \"../dreamvm-test-harness\", default-features = false, features = [\"runtime\"] }"
        ),
        "scheduler dev composition must name its runtime harness explicitly"
    );
}

#[test]
fn selected_facade_dev_tests_keep_the_node_graph_on_one_boundary() {
    let facade = manifest("dreamvm");
    let selected = selected_feature_body(&facade);
    assert!(
        facade.contains("dreamvm-node = { path = \"../dreamvm-node\", default-features = false }"),
        "the dev-only node edge must not select a second default graph"
    );
    assert!(
        selected.contains("\"dreamvm-node/term-heap-kernel-migration\""),
        "selected facade tests must select the real node composition"
    );

    let node = manifest("dreamvm-node");
    let node_selected = selected_feature_body(&node);
    for forwarded in ["dreamvm-distribution", "dreamvm-host-runtime"] {
        assert!(
            node_selected.contains(&format!("\"{forwarded}/term-heap-kernel-migration\"")),
            "selected node composition omitted {forwarded}"
        );
    }
}

#[test]
fn selected_cli_keeps_its_direct_node_graph_on_one_boundary() {
    let cli = manifest("dreamvm-cli");
    let selected = selected_feature_body(&cli);
    assert!(
        cli.contains("dreamvm-node = { path = \"../dreamvm-node\" }"),
        "the CLI must retain its direct node composition edge"
    );
    assert!(
        selected.contains("\"dreamvm-node/term-heap-kernel-migration\""),
        "selected CLI must select the node and distribution boundary directly"
    );
}
