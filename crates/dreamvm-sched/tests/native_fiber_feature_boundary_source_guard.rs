//! Source guards for the native-fiber feature boundary.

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
        .expect("dreamvm-sched must remain under <workspace>/crates")
        .to_path_buf()
}

fn rust_item<'a>(source: &'a str, marker: &str) -> &'a str {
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

fn assert_feature_negative_item(source: &str, marker: &str) {
    let item = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing native-only item: {marker}"));
    let prefix = &source[item.saturating_sub(96)..item];
    assert!(
        prefix.contains("#[cfg(not(feature = \"beam\"))]"),
        "{marker} must not compile into the BEAM scheduler"
    );
}

#[test]
fn beam_native_fiber_park_has_no_raw_wait_authority() {
    let kernel = read(workspace_root().join("crates/dreamvm-sched/src/process_kernel.rs"));
    let park = rust_item(&kernel, "enum NativeFiberPark {");

    for variant in [
        "Sleep(u64)",
        "RecvAny(Option<u64>)",
        "RecvRefs",
        "GenCall {",
    ] {
        let at = park
            .find(variant)
            .unwrap_or_else(|| panic!("native fiber park lost {variant}"));
        assert!(
            park[at.saturating_sub(64)..at].contains("#[cfg(not(feature = \"beam\"))]"),
            "{variant} must remain absent from the BEAM owner shape"
        );
    }

    let contract = rust_item(&kernel, "impl NativeFiberPark {");
    assert!(contract.contains("let Self::Ready = self;"));
    assert!(!contract.contains("OffHeapTerm"));
    assert!(!contract.contains("DreamRef"));
    assert!(!park.contains("    MultiCall {"));
}

#[test]
fn raw_native_poll_graph_is_recursively_feature_negative() {
    let kernel = read(workspace_root().join("crates/dreamvm-sched/src/process_kernel.rs"));

    for marker in [
        "fn get_mut(&mut self, pid: &DreamPid)",
        "fn drive_fibers(&mut self)",
        "fn fiber_drive_allowed(&self, pid: &DreamPid)",
        "fn resolve_fiber_wake(&mut self, pid: &DreamPid)",
        "fn restore_fiber_park(&mut self, pid: &DreamPid",
        "fn install_fiber_ref_await(",
        "fn resolve_fiber_ref_await(&mut self, pid: &DreamPid)",
        "fn start_fiber_gen_call(",
        "fn resolve_fiber_dest(&self, destination: &Term)",
        "fn fiber_dest_is_remote(&self, destination: &Term)",
        "fn wire_out_gen_call(",
        "fn atom_term(name: &str)",
        "fn unwrap_ok_reply(reply: Term)",
        "fn gen_call_reply_outcome(message: Term)",
        "fn is_gen_call_down(message: &Term)",
        "fn local_name_on_node_call_resolves_in_the_native_process_kernel()",
        "fn remote_name_on_node_is_unroutable_in_the_native_process_kernel()",
    ] {
        assert_feature_negative_item(&kernel, marker);
    }

    let multi_call_start = kernel
        .find("fn start_fiber_multi_call(")
        .expect("selected native multi-call retains its entry");
    assert!(
        kernel[multi_call_start.saturating_sub(120)..multi_call_start].contains(
            "#[cfg(all(not(feature = \"beam\"), feature = \"term-heap-kernel-migration\"))]"
        )
    );

    let run_one = rust_item(&kernel, "pub fn run_one(&mut self)");
    let drive = run_one
        .find("progressed |= self.drive_fibers();")
        .expect("native run loop retains its fiber driver");
    assert!(run_one[drive.saturating_sub(96)..drive].contains("#[cfg(not(feature = \"beam\"))]"));
}

#[test]
fn native_processes_retains_its_direct_heap_sizing_dependency() {
    let root = workspace_root();
    let manifest = read(root.join("crates/dreamvm-sched/Cargo.toml"));
    assert!(manifest.contains("native-processes = [\"dep:dreamvm-gc\"]"));

    let scope = read(root.join("docs/crates/dreamvm-sched.md"));
    assert!(scope.contains("It retains the shared `dreamvm-gc`\n  process-heap sizing dependency"));
}
