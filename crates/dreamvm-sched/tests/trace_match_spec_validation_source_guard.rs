//! Source guard for the trace match-spec compiler's ownership boundaries.
//!
//! These are structural invariants no runtime test can watch: a second
//! compiler definition, an extra installer of a resident trace capability, or
//! a trace-pattern funnel that bypasses the single validation-and-publication
//! gate would each compile and pass every behavioral test while quietly
//! forking the authority. The guard asserts ownership shape only; behavioral
//! ordering, error precedence, and publication semantics are pinned by the
//! `dream_trace_pattern_profile_diff` differential against pinned OTP, and
//! implementation details deliberately stay unasserted so a semantically
//! equivalent refactor does not trip a text mirror.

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

fn collect_rust_sources(path: &Path, sources: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
    {
        let path = entry.expect("workspace directory entry").path();
        if path.is_dir() {
            collect_rust_sources(&path, sources);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            sources.push(path);
        }
    }
}

/// Production sources only: the `src/` trees of every crate, excluding tests.
fn production_sources(root: &Path) -> Vec<PathBuf> {
    let mut sources = Vec::new();
    collect_rust_sources(&root.join("crates"), &mut sources);
    sources
        .into_iter()
        .filter(|path| path.components().any(|part| part.as_os_str() == "src"))
        .collect()
}

#[test]
fn trace_match_spec_compilation_has_one_owner_and_one_publication_gate() {
    let root = workspace_root();
    let sources = production_sources(&root);

    // One compiler implementation owner: the trace dialect lives beside the
    // table dialect in dreamvm-ets, exactly as OTP shares `db_match_compile`
    // between ETS and tracing (`erl_db_util.c`).
    let compiler_definitions: Vec<_> = sources
        .iter()
        .filter(|path| read(path).contains("fn compile_trace_match_spec("))
        .cloned()
        .collect();
    assert_eq!(
        compiler_definitions,
        vec![root.join("crates/dreamvm-ets/src/match_spec.rs")],
        "trace match-spec compilation must retain one implementation owner"
    );

    // One installer per resident trace capability: only scheduler assembly may
    // populate the compiler validator and the post-publication code barrier.
    // A second installer would let a partial runtime publish unchecked source
    // or mutate patterns without the code-generation bump.
    for setter in [
        ".set_trace_match_spec_validator(",
        ".set_trace_code_barrier(",
    ] {
        let callers: Vec<_> = sources
            .iter()
            .filter(|path| read(path).contains(setter))
            .cloned()
            .collect();
        assert_eq!(
            callers,
            vec![root.join("crates/dreamvm-sched/src/beam.rs")],
            "only scheduler assembly may install the resident capability via {setter}"
        );
    }

    // The BIF layer must consume the compiler through the typed capability,
    // never by reaching into dreamvm-ets directly (layering: the compiler is
    // installed by the layer-7 runtime, and bare constructed process tables
    // must reject rather than publish unchecked source).
    let bif = read(root.join("crates/dreamvm-bif-erlang/src/trace.rs"));
    assert!(
        !bif.contains("dreamvm_ets"),
        "dreamvm-bif-erlang must not bypass the installed compiler capability"
    );

    // Every trace-pattern funnel routes through the single validation and
    // publication gate, resolving a bare `meta` option to the calling process.
    for funnel in [
        "bif_erts_internal_trace_pattern_3",
        "bif_erlang_trace_pattern_2",
        "bif_erlang_trace_pattern_3",
        "bif_erts_internal_trace_pattern_4_impl",
    ] {
        let marker = format!("pub fn {funnel}(");
        let start = bif
            .find(&marker)
            .unwrap_or_else(|| panic!("missing trace-pattern funnel {funnel}"));
        let rest = &bif[start..];
        let end = rest
            .find("\n}\n")
            .unwrap_or_else(|| panic!("trace-pattern funnel {funnel} must have a body boundary"));
        let body = &rest[..end];
        assert!(
            body.contains("apply_trace_pattern_body_with_exports("),
            "{funnel} must use the sole validation and publication gate"
        );
        assert!(
            body.contains("Some(caller)"),
            "{funnel} must resolve a bare meta option to the calling process"
        );
    }

    // A failed live compile suppresses the event rather than emitting an
    // unfiltered one: emitting would turn a malformed stored program into a
    // firehose C BEAM never produces.
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    assert!(interp.contains("dreamvm_ets::compile_trace_match_spec(ms_term)"));
    assert!(interp.contains("Err(_) => return CallTraceDecision::suppress()"));
    assert!(!interp.contains("Err(_) => return CallTraceDecision::emit()"));

    // Both differentials oracle against the pinned canonical OTP; a
    // compatibility-install fallback would let the oracle drift.
    for differential in [
        "dream_ets_match_spec_nesting_diff.rs",
        "dream_trace_pattern_profile_diff.rs",
    ] {
        let source = read(root.join("crates/dreamvm-cli/tests").join(differential));
        assert!(source.contains("OtpInstallation::discover()"));
        assert!(source.contains("require_pinned_version()"));
        assert!(source.contains("require_canonical_beam()"));
        assert!(
            !source.contains("let Some(otp_root) = otp_root()"),
            "{differential} must not self-oracle against a compatibility install"
        );
    }
}
