//! Selected native-child spawner retirement contract.

use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("bif traits crate belongs to the workspace")
        .to_path_buf()
}

fn read(relative: &str) -> String {
    std::fs::read_to_string(workspace_root().join(relative))
        .unwrap_or_else(|error| panic!("read {relative}: {error}"))
}

fn prefix_before_at(source: &str, offset: usize) -> &str {
    &source[offset.saturating_sub(800)..offset]
}

fn prefix_before<'a>(source: &'a str, marker: &str) -> &'a str {
    let offset = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing source marker: {marker}"));
    prefix_before_at(source, offset)
}

fn assert_default_only(source: &str, marker: &str) {
    let offsets: Vec<_> = source
        .match_indices(marker)
        .map(|(offset, _)| offset)
        .collect();
    assert!(!offsets.is_empty(), "missing source marker: {marker}");
    for offset in offsets {
        assert!(
            prefix_before_at(source, offset)
                .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
            "{marker} must remain absent from the selected graph"
        );
    }
}

#[test]
fn selected_graph_has_no_native_spawn_producer_or_installer() {
    let bif = read("crates/dreamvm-bif-erlang/src/dreamvm_mod.rs");
    for marker in [
        "pub fn bif_dreamvm_native_types_0(",
        "pub fn bif_dreamvm_spawn_native_2(",
        "pub fn bif_dreamvm_spawn_native_3(",
        "fn spawn_native(",
        "async fn await_native_spawn(",
    ] {
        assert_default_only(&bif, marker);
    }

    let traits = read("crates/dreamvm-bif-traits/src/lib.rs");
    assert_default_only(&traits, "mod native_spawn;");
    assert_default_only(&traits, "pub use native_spawn::{");
    assert_default_only(&traits, "fn native_types(&mut self, _ctx:");
    assert_default_only(
        &traits,
        "fn request_native_spawn(\n        &mut self,\n        _ctx:",
    );

    let host = read("crates/dreamvm-host-runtime/src/lib.rs");
    assert!(
        prefix_before(&host, "mod native_spawn_host;")
            .contains("all(feature = \"beam\", not(feature = \"term-heap-kernel-migration\"))"),
        "the selected host graph must not compile the detached native-spawn registry"
    );
    assert!(
        prefix_before(&host, "pub use native_spawn_host::{")
            .contains("all(feature = \"beam\", not(feature = \"term-heap-kernel-migration\"))"),
        "the selected host graph must not export the detached native-spawn registry"
    );

    let cli = read("crates/dreamvm-cli/src/daemon_cmd.rs");
    assert_default_only(
        &cli,
        "dreamvm_host_runtime::install_native_spawner(\n        &mut scheduler,",
    );
    let embed = read("crates/dreamvm-host-runtime/src/embed.rs");
    assert_default_only(&embed, "crate::install_native_spawner(scheduler, handle);");
}

#[test]
fn selected_process_and_scheduler_carry_no_retired_spawner_slot() {
    let process = read("crates/dreamvm-process/src/table.rs");
    assert_default_only(&process, "native_spawner: Option<Arc<dyn NativeSpawner>>,");
    assert_default_only(
        &process,
        "pub fn set_native_spawner(&mut self, spawner: Arc<dyn NativeSpawner>)",
    );
    assert_default_only(
        &process,
        "pub fn native_spawner(&self) -> Option<&Arc<dyn NativeSpawner>>",
    );

    let resident = read("crates/dreamvm-process/src/resident_ops.rs");
    for marker in [
        "pub type NativeSpawnerCallback<C> =",
        "pub struct NativeSpawnAuthority {",
        "pub fn native_types(&self) -> Vec<String>",
        "pub fn request_native_spawn(\n        &self,",
    ] {
        assert_default_only(&resident, marker);
    }

    let kernel = read("crates/dreamvm-sched/src/process_kernel.rs");
    assert_default_only(
        &kernel,
        "pub fn install_native_spawner(&mut self, spawner: Arc<dyn dreamvm_bif_traits::NativeSpawner>)",
    );
    let scheduler = read("crates/dreamvm-sched/src/beam.rs");
    assert_default_only(
        &scheduler,
        "pub fn install_native_spawner(&mut self, spawner: Arc<dyn dreamvm_bif_traits::NativeSpawner>)",
    );
    assert_default_only(&scheduler, "pub fn has_native_spawner(&self) -> bool");
}

#[test]
fn selected_sdk_closes_registration_while_rust_started_services_remain_live() {
    let native_manifest = read("crates/dreamvm-native/Cargo.toml");
    let selected = native_manifest
        .split_once("term-heap-kernel-migration = [")
        .expect("native facade selected feature")
        .1
        .split_once(']')
        .expect("native facade selected feature terminator")
        .0;
    assert!(
        selected.contains("dreamvm-host-runtime/term-heap-kernel-migration"),
        "the native facade must share the host runtime's selected cfg"
    );
    assert!(
        selected.contains("dreamvm-node/term-heap-kernel-migration"),
        "the native facade must share the named node's selected cfg"
    );

    let native = read("crates/dreamvm-native/src/lib.rs");
    for marker in [
        "pub use dreamvm_host_runtime::register_native_typed_gen_server;",
        "NativeFiber, register_native_fiber, register_native_gen_server,",
    ] {
        assert!(
            prefix_before(&native, marker)
                .contains("all(feature = \"beam\", not(feature = \"term-heap-kernel-migration\"))"),
            "selected SDK registration escape remains live: {marker}"
        );
    }

    let service_spec = read("crates/dreamvm-host-runtime/src/service_spec.rs");
    assert!(service_spec.contains("pub fn gen_server"));
    assert!(service_spec.contains("pub fn typed"));

    let process_spec = read("crates/dreamvm-host-runtime/src/process_tier.rs");
    assert!(process_spec.contains("pub fn fiber"));

    let node = read("crates/dreamvm-host-runtime/src/node.rs");
    assert!(node.contains("pub async fn spawn_typed_gen_server"));
    assert!(node.contains("pub async fn spawn_service_once"));
}
