//! Exact source and real-fixture guard for selected `erlang:self/0`.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate directory has a workspace parent")
        .parent()
        .expect("crates directory has a workspace parent")
        .to_path_buf()
}

fn read(relative: &str) -> String {
    fs::read_to_string(workspace().join(relative))
        .unwrap_or_else(|error| panic!("read {relative}: {error}"))
}

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

#[test]
fn selected_self_returns_the_exact_current_pid_through_one_named_build() {
    let process = read("crates/dreamvm-bif-erlang/src/process.rs");
    let body = between(
        &process,
        "fn bif_self_selected",
        "// ---------------------------------------------------------------------------\n// erlang:node/0",
    );
    assert!(body.contains("NativeCall<'call>"));
    assert!(body.contains("BifArgs<'call>"));
    assert!(body.contains("ProcessBifContext<'_>"));
    assert!(body.contains("process.current_pid()"));
    assert!(body.contains("Some(pid) if pid == caller"));
    assert!(body.contains("call.return_pid(args, pid)"));
    assert!(!body.contains("Term::pid"));
    assert!(!body.contains("OffHeapTerm"));

    let default = process.find("fn bif_self(").expect("default self body");
    let prefix = &process[default.saturating_sub(240)..default];
    assert!(prefix.contains("cfg(not(feature = \"term-heap-kernel-migration\"))"));

    let traits = read("crates/dreamvm-bif-traits/src/selected.rs");
    let adapter = between(&traits, "pub fn return_pid(", "pub fn return_bool(");
    assert!(adapter.contains("self.return_built(args, &[]"));
    assert!(adapter.contains("builder.pid(value)?"));
    assert!(adapter.contains("builder.select(value)"));
}

#[test]
fn committed_apply_identity_fixture_exercises_self_across_real_call_routes() {
    let root = workspace();
    let source = fs::read_to_string(
        root.join("crates/dreamvm-test-fixtures/sources/convergence_apply_identity.erl"),
    )
    .expect("read apply identity source");
    for required in [
        "Self = self()",
        "target_self() =:= Self",
        "apply(Mod, target_self, []) =:= Self",
        "(fun() -> self() end)() =:= Self",
        "spawned_self() =/= Self",
    ] {
        assert!(
            source.contains(required),
            "missing self fixture law: {required}"
        );
    }

    let beam = fs::read(
        root.join("crates/dreamvm-test-fixtures/fixtures/convergence_apply_identity.beam"),
    )
    .expect("read apply identity BEAM fixture");
    assert!(beam.starts_with(b"FOR1"));
    assert!(beam.windows(b"self".len()).any(|window| window == b"self"));
}
