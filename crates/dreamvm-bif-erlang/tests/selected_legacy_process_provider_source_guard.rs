//! Selected process-provider admission guard.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_ONLY: &str = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
const SELECTED_ONLY: &str = "#[cfg(feature = \"term-heap-kernel-migration\")]";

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

fn assert_default_only(source: &str, declaration: &str) {
    let offset = source
        .find(declaration)
        .unwrap_or_else(|| panic!("provider declaration exists: {declaration}"));
    assert!(
        source[..offset]
            .lines()
            .rev()
            .take(4)
            .any(|line| line.trim() == DEFAULT_ONLY),
        "selected provider still exposes: {declaration}"
    );
}

fn assert_selected_only(source: &str, declaration: &str) {
    let offset = source
        .find(declaration)
        .unwrap_or_else(|| panic!("provider declaration exists: {declaration}"));
    assert!(
        source[..offset]
            .lines()
            .rev()
            .take(4)
            .any(|line| line.trim() == SELECTED_ONLY),
        "provider surface is not selected-only: {declaration}"
    );
}

fn attribute_string(attribute: &str, key: &str) -> String {
    let prefix = format!("{key} = \"");
    let value = attribute
        .split_once(&prefix)
        .unwrap_or_else(|| panic!("BIF attribute carries {key}: {attribute}"))
        .1;
    value
        .split_once('"')
        .expect("quoted BIF attribute value terminates")
        .0
        .to_owned()
}

fn attribute_u32(attribute: &str, key: &str) -> u32 {
    let prefix = format!("{key} = ");
    let value = attribute
        .split_once(&prefix)
        .unwrap_or_else(|| panic!("BIF attribute carries {key}: {attribute}"))
        .1;
    value
        .split(|character: char| !character.is_ascii_digit())
        .next()
        .expect("numeric BIF attribute value exists")
        .parse()
        .expect("numeric BIF attribute value parses")
}

fn process_provider_mfas(selector: &str) -> BTreeSet<String> {
    let root = workspace().join("crates/dreamvm-bif-erlang/src");
    let mut mfas = BTreeSet::new();
    for entry in fs::read_dir(&root).expect("read BIF source directory") {
        let path = entry.expect("read BIF source entry").path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
            continue;
        }
        let source = fs::read_to_string(&path).expect("read BIF source file");
        let lines: Vec<_> = source.lines().collect();
        let mut line = 0;
        while line < lines.len() {
            let trimmed = lines[line].trim();
            if !(trimmed.starts_with("#[bif(") || trimmed.starts_with("#[dreamvm_bif_macro::bif("))
            {
                line += 1;
                continue;
            }
            let start = line;
            let mut attribute = String::new();
            loop {
                attribute.push_str(lines[line]);
                attribute.push('\n');
                if lines[line].contains(")]") {
                    break;
                }
                line += 1;
                assert!(line < lines.len(), "unterminated BIF attribute in {path:?}");
            }
            if attribute.contains("wants_process = true") || attribute.contains("wants_env = true")
            {
                let provider = lines[..start]
                    .iter()
                    .rev()
                    .find(|candidate| !candidate.trim().is_empty())
                    .map(|candidate| candidate.trim());
                if provider == Some(selector) {
                    let module = attribute_string(&attribute, "module");
                    let function = attribute_string(&attribute, "name");
                    let arity = attribute_u32(&attribute, "arity");
                    assert!(
                        mfas.insert(format!("{module}:{function}/{arity}")),
                        "duplicate {selector} process-provider MFA in {path:?}"
                    );
                }
            }
            line += 1;
        }
    }
    mfas
}

#[test]
fn every_process_or_environment_registration_has_one_explicit_provider() {
    let root = workspace().join("crates/dreamvm-bif-erlang/src");
    for entry in fs::read_dir(&root).expect("read BIF source directory") {
        let path = entry.expect("read BIF source entry").path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
            continue;
        }
        let source = fs::read_to_string(&path).expect("read BIF source file");
        let lines: Vec<_> = source.lines().collect();
        let mut line = 0;
        while line < lines.len() {
            let trimmed = lines[line].trim();
            if !(trimmed.starts_with("#[bif(") || trimmed.starts_with("#[dreamvm_bif_macro::bif("))
            {
                line += 1;
                continue;
            }
            let start = line;
            let mut attribute = String::new();
            loop {
                attribute.push_str(lines[line]);
                attribute.push('\n');
                if lines[line].contains(")]") {
                    break;
                }
                line += 1;
                assert!(line < lines.len(), "unterminated BIF attribute in {path:?}");
            }
            if attribute.contains("wants_process = true") || attribute.contains("wants_env = true")
            {
                let selector = lines[..start]
                    .iter()
                    .rev()
                    .find(|candidate| !candidate.trim().is_empty())
                    .map(|candidate| candidate.trim());
                assert!(
                    matches!(selector, Some(DEFAULT_ONLY | SELECTED_ONLY)),
                    "process-context BIF lacks an explicit provider selector in {path:?}: {attribute}"
                );
            }
            line += 1;
        }
    }
}

#[test]
fn selected_process_table_admits_only_lexical_rows() {
    let process = read("crates/dreamvm-bif-erlang/src/process.rs");
    let dispatch = read("crates/dreamvm-bif-erlang/src/dispatch.rs");

    for declaration in [
        "pub static PROCESS_BIF_REGISTRY",
        "pub static ENV_BIF_REGISTRY",
        "pub fn cost(&self, idx: usize, args: &[Term])",
        "pub fn dispatch(\n",
        "pub fn dispatch_env(",
    ] {
        assert_default_only(&process, declaration);
    }

    assert!(
        process
            .contains("Self::build(SELECTED_PROCESS_BIF_REGISTRY.iter().copied(), cost_overlay)")
    );
    assert!(!process.contains("ProcessBifBody::Legacy"));
    assert!(!process.contains("SelectedProcessBifCostModel::Legacy"));
    assert!(!process.contains("legacy_cost_model"));

    let selected_resolver = dispatch
        .split("#[cfg(feature = \"term-heap-kernel-migration\")]\n        let registrations =")
        .nth(1)
        .expect("selected process resolver branch")
        .split("        for (offset")
        .next()
        .expect("selected resolver loop");
    assert!(selected_resolver.contains("SELECTED_PROCESS_BIF_REGISTRY"));
    assert!(!selected_resolver.contains("crate::process::PROCESS_BIF_REGISTRY"));
    assert!(!selected_resolver.contains("crate::process::ENV_BIF_REGISTRY"));
}

#[test]
fn selected_provider_test_graph_does_not_enable_the_legacy_arena() {
    let cargo = read("crates/dreamvm-bif-erlang/Cargo.toml");
    assert!(cargo.contains(
        "dreamvm-test-harness = { path = \"../dreamvm-test-harness\", default-features = false }"
    ));
}

#[test]
fn selected_lexical_replacement_manifest_is_exact() {
    let expected = BTreeSet::from([
        "erlang:is_process_alive/1".to_owned(),
        "erlang:node/0".to_owned(),
        "erlang:process_info/1".to_owned(),
        "erlang:process_info/2".to_owned(),
        "erlang:self/0".to_owned(),
        "erts_internal:dist_spawn_request/4".to_owned(),
        "erts_internal:request_system_task/3".to_owned(),
        "erts_internal:request_system_task/4".to_owned(),
    ]);
    let selected = process_provider_mfas(SELECTED_ONLY);
    assert_eq!(selected, expected);

    let default = process_provider_mfas(DEFAULT_ONLY);
    assert!(
        selected.is_subset(&default),
        "every selected lexical row replaces an explicit default provider row"
    );
}

#[test]
fn selected_provider_hides_default_resident_runtime_hooks() {
    let lib = read("crates/dreamvm-bif-erlang/src/lib.rs");
    let process = read("crates/dreamvm-bif-erlang/src/process.rs");
    let trace = read("crates/dreamvm-bif-erlang/src/trace.rs");
    let interp = read("crates/dreamvm-interp/src/lib.rs");

    let legacy_bif_process = interp
        .split_once("impl<P: SchedulingPolicy> dreamvm_bif_traits::BifProcess for ProcessImpl<P> {")
        .expect("interpreter BifProcess implementation exists")
        .1
        .split_once("// ProcessImpl::setup_closure_entry")
        .expect("legacy BifProcess implementation remains bounded")
        .0;
    for declaration in [
        "fn nif_send(",
        "fn send(&mut self, ctx: &mut ProcessBifCtx<'_>, to: &Term, msg: Term)",
        "fn monitor_name(",
        "fn demonitor(",
        "fn send_exit(&mut self, ctx: &mut ProcessBifCtx<'_>, target: &Pid, reason: Term)",
        "fn arm_timer(",
    ] {
        assert_default_only(legacy_bif_process, declaration);
    }

    assert!(lib.contains("pub mod seq_trace;"));
    assert_default_only(&lib, "pub mod system_profile;");
    for declaration in [
        "pub fn do_exit_2(",
        "pub fn setup_remote_name_monitor(",
        "pub fn cleanup_mailbox_await(",
        "pub fn demonitor_impl(",
        "macro_rules! submit_legacy_process_bif",
        "submit_legacy_process_bif!(\"exit\", 2",
        "submit_legacy_process_bif!(\"exit\", 3",
        "submit_legacy_process_bif!(\"exit_signal\", 2",
        "submit_legacy_process_bif!(\"exit_signal\", 3",
        "submit_legacy_process_bif!(\"alias\", 0",
        "submit_legacy_process_bif!(\"alias\", 1",
        "submit_legacy_process_bif!(\"unalias\", 1",
    ] {
        assert_default_only(&process, declaration);
    }
    for declaration in [
        "pub fn execute_nif_send(",
        "pub fn emit_send_event(",
        "pub fn emit_recv_event(",
        "pub fn emit_exit_event(",
    ] {
        assert_default_only(&trace, declaration);
    }

    let seq_trace = read("crates/dreamvm-bif-erlang/src/seq_trace.rs");
    for declaration in [
        "pub fn set_system_seq_tracer(",
        "pub fn get_system_seq_tracer(",
        "pub fn emit_seq_trace_send(",
        "pub fn emit_seq_trace_receive(",
        "pub fn apply_native_receive_semantics(",
    ] {
        assert_default_only(&seq_trace, declaration);
    }
    let selected_route = "pub fn prepare_selected_receive_event(";
    assert_selected_only(&seq_trace, selected_route);
    let selected_route = seq_trace
        .split_once(selected_route)
        .expect("selected receive route exists")
        .1
        .split_once("\n}\n\n/// Map the token's timestamp flags")
        .expect("selected receive route remains purpose-bounded")
        .0;
    for required in [
        "vm: &VmRegistries",
        "token.into_receive_event_parts()",
        "flags & SELECTED_SEQ_TRACE_RECEIVE",
        ".system_seq_tracer",
        "snapshot_timestamp(selected_timestamp_type(flags))",
        "ResidentSeqTraceReceiveRecipe::new(",
    ] {
        assert!(
            selected_route.contains(required),
            "selected receive route retains exact law: {required}"
        );
    }
    for forbidden in [
        "current_or_fallback",
        "ResidentOps",
        "OffHeap",
        ".as_term(",
        ".into_term(",
        "deliver_",
    ] {
        assert!(
            !selected_route.contains(forbidden),
            "selected receive route must not use {forbidden}"
        );
    }

    let process_inbox = read("crates/dreamvm-process/src/inbox.rs");
    let receive_parts = process_inbox
        .split_once("pub fn into_receive_event_parts(")
        .expect("selected token exposes purpose-bound receive roles")
        .1
        .split_once("\n    }\n}")
        .expect("selected receive-role projection remains bounded")
        .0;
    assert!(receive_parts.contains("Option<dreamvm_term::Pid>"));
    assert!(!receive_parts.contains("into_wire_parts(owner)"));

    let receive_recipe = process_inbox
        .split_once("impl ResidentSeqTraceReceiveRecipe {")
        .expect("selected receive recipe exists")
        .1
        .split_once("impl std::fmt::Debug for ResidentExitTraceRecipe")
        .expect("selected receive recipe remains purpose-bounded")
        .0;
    assert!(receive_recipe.contains("sender: Option<dreamvm_term::Pid>"));
    assert!(
        receive_recipe.contains("None => builder.atom(erly_symbols::Atom::known(\"undefined\"))?")
    );
}
