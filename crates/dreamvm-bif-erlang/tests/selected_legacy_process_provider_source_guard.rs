//! Selected process-provider admission guard.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_ONLY: &str = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
const SELECTED_ONLY: &str = "#[cfg(feature = \"term-heap-kernel-migration\")]";
const INTERP_OVERRIDE_MARKER: &str = "// #[interp_override_ok]";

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

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("declaration body must open");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
        match *byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..body_start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("declaration body must close: {declaration}")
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

fn process_provider_selector<'line>(lines: &[&'line str], start: usize) -> Option<&'line str> {
    let mut candidates = lines[..start]
        .iter()
        .rev()
        .map(|candidate| candidate.trim())
        .filter(|candidate| !candidate.is_empty());
    let candidate = candidates.next()?;
    if candidate == INTERP_OVERRIDE_MARKER {
        candidates.next()
    } else {
        Some(candidate)
    }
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
                let provider = process_provider_selector(&lines, start);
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
                let selector = process_provider_selector(&lines, start);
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
        "dreamvm_native:get_state/1".to_owned(),
        "dreamvm_native:get_state/2".to_owned(),
        "erlang:function_exported/3".to_owned(),
        "erlang:is_process_alive/1".to_owned(),
        "erlang:list_to_atom/1".to_owned(),
        "erlang:node/0".to_owned(),
        "erlang:node/1".to_owned(),
        "erlang:process_flag/2".to_owned(),
        "erlang:process_info/1".to_owned(),
        "erlang:process_info/2".to_owned(),
        "erlang:self/0".to_owned(),
        "erlang:trace_delivered/1".to_owned(),
        "erlang:whereis/1".to_owned(),
        "erlang:yield/0".to_owned(),
        "erts_internal:dist_spawn_request/4".to_owned(),
        "erts_internal:garbage_collect/1".to_owned(),
        "erts_internal:request_system_task/3".to_owned(),
        "erts_internal:request_system_task/4".to_owned(),
    ]);
    let selected = process_provider_mfas(SELECTED_ONLY);
    assert_eq!(selected, expected);

    let default = process_provider_mfas(DEFAULT_ONLY);
    let selected_only = selected
        .difference(&default)
        .cloned()
        .collect::<BTreeSet<_>>();
    assert_eq!(
        selected_only,
        BTreeSet::from([
            "erlang:list_to_atom/1".to_owned(),
            "erlang:yield/0".to_owned(),
        ])
    );
    let default_replacements = selected
        .difference(&selected_only)
        .cloned()
        .collect::<BTreeSet<_>>();
    assert!(
        default_replacements.is_subset(&default),
        "selected rows other than list_to_atom/1 and yield/0 replace explicit default providers"
    );

    let stdlib = read("crates/dreamvm-bif-erlang/src/stdlib.rs");
    assert_default_only(&stdlib, "pub fn bif_yield_0()");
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

#[test]
fn selected_call_ext_process_bifs_reach_the_direct_resident_terminal() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let kernel = read("crates/dreamvm-sched/src/process_kernel.rs");
    let run_loop = read("crates/dreamvm-sched/src/run_loop/mod.rs");

    assert_default_only(&interp, "fn dispatch_process_bif_slot<");
    assert_default_only(&interp, "fn copy_process_bif_args(");

    let dispatch = declaration_body(&interp, "fn dispatch_resolved_mfa_after_preflight(");
    let process_bif = dispatch
        .split_once("if let Some(idx) = process_bif_idx {")
        .expect("resolved process BIF branch remains present")
        .1
        .split_once(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            if module_name == \"lists\"",
        )
        .expect("process BIF branch remains bounded before lists higher-order dispatch")
        .0;
    let default_tail = format!("{DEFAULT_ONLY}\n                {{");
    let (selected, default) = process_bif
        .split_once(&default_tail)
        .expect("selected direct branch precedes one default raw tail");
    for required in [
        ".selected_index(idx)",
        "selected process table contains only lexical registrations",
        "ResidentStatelessBifSite::CallExtOnly",
        "ResidentStatelessBifSite::CallExt",
        "dispatch_direct_process_bif_x_prefix(",
        "InterpError::ProcessBifNotHandled",
    ] {
        assert!(
            selected.contains(required),
            "selected CallExt process BIF retains direct law: {required}"
        );
    }
    assert!(!selected.contains("dispatch_process_bif_slot("));
    assert!(default.contains("dispatch_process_bif_slot("));
    assert!(default.contains("NativeOutcome::Return(value)"));

    let direct = declaration_body(&interp, "fn dispatch_direct_process_bif(");
    assert!(direct.contains("invoke_direct_process_bif("));
    assert!(direct.contains("InterpError::ProcessBifSettlementReady"));
    assert!(!direct.contains("Vec<Term>"));

    let invoke = declaration_body(&interp, "pub fn invoke_direct_process_bif(");
    for required in [
        "BifArgs::from_scope(term_scope)",
        "dispatch_selected(call.bif",
        "ResidentStatelessBifInvocation::Synchronous",
        "process.take_effect()",
    ] {
        assert!(
            invoke.contains(required),
            "direct invocation retains lexical law: {required}"
        );
    }
    for forbidden in ["Vec<Term>", "OffHeapTerm", "dispatch_process_bif_slot"] {
        assert!(
            !invoke.contains(forbidden),
            "direct invocation must not recover old authority: {forbidden}"
        );
    }

    let settlement = declaration_body(&kernel, "pub(crate) fn settle_running_direct_process_bif(");
    for required in [
        "ResidentStatelessBifStagedTerminal::ReturnBuild",
        "ResidentStatelessBifStagedTerminal::Exception",
        "finish_direct_process_bif_return_build",
        "finish_direct_process_bif_exception",
    ] {
        assert!(
            settlement.contains(required),
            "ProcessKernel retains destination-owned terminal: {required}"
        );
    }
    assert!(run_loop.contains("Err(InterpError::ProcessBifSettlementReady { completion })"));
    assert!(run_loop.contains("settle_running_direct_process_bif("));
}
