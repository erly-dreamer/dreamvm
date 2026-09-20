//! Source guards for the selected file provider and trap boundary.

const LIB_SOURCE: &str = include_str!("../src/lib.rs");
const OPS_SOURCE: &str = include_str!("../src/ops.rs");
const SELECTED_SOURCE: &str = include_str!("../src/selected.rs");
const REPLY_SOURCE: &str = include_str!("../src/reply.rs");
const TRAP_SOURCE: &str = include_str!("../src/trap.rs");
const INTERP_SOURCE: &str = include_str!("../../dreamvm-interp/src/lib.rs");
const NATIVE_TRAP_SOURCE: &str = include_str!("../../dreamvm-resources/src/native_trap.rs");
const HANDLE_SOURCE: &str = include_str!("../src/handles.rs");
const PREAD_SOURCE: &str = include_str!("../src/pread_pwrite.rs");
const READ_LINE_SOURCE: &str = include_str!("../src/read_line.rs");

#[test]
fn selected_provider_excludes_the_legacy_registry() {
    let gate = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    let module = LIB_SOURCE.find("mod dispatch;").expect("dispatch module");
    let registry = LIB_SOURCE
        .find("pub use dispatch::{BIF_REGISTRY, BifEntry};")
        .expect("default registry export");

    assert!(LIB_SOURCE[..module].ends_with(&format!("{gate}\n")));
    assert!(LIB_SOURCE[..registry].ends_with(&format!("{gate}\n")));
}

#[test]
fn selected_trap_crosses_workers_with_a_semantic_reply() {
    let selected = TRAP_SOURCE
        .split("/// Selected cancellable file trap")
        .nth(1)
        .expect("selected file trap helper");
    assert!(selected.contains("FnOnce(CancelToken) -> FileReply"));
    assert!(TRAP_SOURCE.contains("struct FileResumeRecipe"));
    assert!(TRAP_SOURCE.contains("context.return_term"));
    assert!(TRAP_SOURCE.contains("reply.build(builder)?"));
    assert!(TRAP_SOURCE.contains("trap_blocking_resume_with"));
    assert!(TRAP_SOURCE.contains("CancelToken"));
    assert!(!selected.contains("OffHeapTerm::detach"));
    assert!(!selected.contains("ExecutionWord"));
}

#[test]
fn selected_file_workers_return_host_dtos() {
    assert!(HANDLE_SOURCE.contains("enum OpenResult"));
    assert!(HANDLE_SOURCE.contains("enum WriteResult"));
    assert!(PREAD_SOURCE.contains("Result<PreadItem, Atom>"));
    assert!(PREAD_SOURCE.contains("enum IpReadResult"));
    assert!(READ_LINE_SOURCE.contains("enum ReadLineResult"));

    assert!(
        !PREAD_SOURCE
            .contains("fn blocking_pread_once(file: &File, offset: u64, size: usize) -> Term")
    );
    let read_line_worker = READ_LINE_SOURCE
        .split("fn blocking_read_line")
        .nth(1)
        .expect("read-line worker")
        .split("fn read_line_result_term")
        .next()
        .expect("read-line worker body");
    assert!(read_line_worker.contains(") -> ReadLineResult"));
    assert!(!read_line_worker.contains(") -> Term"));
}

#[test]
fn selected_list_dir_trap_has_no_raw_resume_send_channel() {
    let selected_list_dir = SELECTED_SOURCE
        .split("/// Selected lexical `prim_file:list_dir/1` provider.")
        .nth(1)
        .expect("selected list_dir provider")
        .split("#[dreamvm_bif_macro::bif(\n    module = \"prim_file\",\n    name = \"pread\"")
        .next()
        .expect("selected list_dir provider end");
    for marker in [
        "name = \"list_dir\"",
        "charge_owner = \"continuation\"",
        "wants_process = true",
        "YieldingBifStart::new(ListDirSeed",
        "list_dir_invalid_name()",
        "resolve_native_name_encoding()",
    ] {
        assert!(
            selected_list_dir.contains(marker),
            "selected list_dir provider lost {marker}"
        );
    }
    assert!(SELECTED_SOURCE.contains("YieldingRootSeed::Argument(0)"));
    assert!(SELECTED_SOURCE.contains("blocking_selected_list_dir"));
    assert!(!selected_list_dir.contains("stage_resume_send"));
    assert!(!selected_list_dir.contains("filename_warning_event"));
    assert!(!selected_list_dir.contains("group_leader"));
    assert!(!selected_list_dir.contains("filename_warning_time_us"));
    assert!(!selected_list_dir.contains("ExecutionWord"));

    let worker = OPS_SOURCE
        .split("pub(crate) fn blocking_selected_list_dir")
        .nth(1)
        .expect("selected list_dir worker")
        .split("#[cfg(unix)]\nfn os_name_bytes")
        .next()
        .expect("selected list_dir worker end");
    assert!(!worker.contains("resolve_native_name_encoding"));
    assert!(!worker.contains("resolve_filename_warning_mode"));
    assert!(!worker.contains("list_dir_invalid_name"));

    let legacy_list_dir = OPS_SOURCE
        .split("// prim_file:list_dir/1")
        .nth(1)
        .expect("legacy list_dir provider")
        .split("fn list_dir_with_warning")
        .next()
        .expect("legacy list_dir provider end");
    assert!(legacy_list_dir.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));
    assert!(legacy_list_dir.contains("wants_env = true"));
    assert!(!legacy_list_dir.contains("wants_process = true"));

    let selected_file_route = INTERP_SOURCE
        .split("#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn try_intercept_file")
        .nth(1)
        .expect("selected file route")
        .split("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn try_intercept_file")
        .next()
        .expect("selected file route end");
    for marker in [
        "ResidentStatelessBifSite::CallExtOnly",
        "ResidentStatelessBifSite::CallExt",
        "process_bif_table.lookup(\"prim_file\", \"list_dir\", 1)",
        "dispatch_direct_process_bif_x_prefix",
    ] {
        assert!(
            selected_file_route.contains(marker),
            "selected file:list_dir route lost {marker}"
        );
    }

    assert!(REPLY_SOURCE.contains("struct SelectedListDirReply"));
    assert!(TRAP_SOURCE.contains("FileTrapTerminal::PrimFileListDir"));
    assert!(TRAP_SOURCE.contains("return_prim_file_list_dir"));
    let return_source = TRAP_SOURCE
        .split("impl PrimFileListDirReturnPlan for FileListDirReturnPlan")
        .nth(1)
        .expect("purpose-specific list_dir return source")
        .split("impl ResumeRecipe for FileResumeRecipe")
        .next()
        .expect("list_dir return source end");
    assert!(return_source.contains("PreparedTermBuildPlan::build(0"));
    assert!(return_source.contains("self.reply.clone()"));
    assert!(!return_source.contains("ExecutionWord"));
    assert!(!return_source.contains("Term::"));

    let legacy_gate = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    for declaration in [
        "pub struct TrapResumeSend",
        "pub enum TrapResultResidency",
        "pub fn stage_resume_send",
    ] {
        let position = NATIVE_TRAP_SOURCE
            .find(declaration)
            .unwrap_or_else(|| panic!("missing legacy declaration {declaration}"));
        assert!(
            NATIVE_TRAP_SOURCE[..position]
                .rsplit_once('\n')
                .is_some_and(|(prefix, _)| prefix.ends_with(legacy_gate)),
            "{declaration} must remain inverse-cfg from selected traps",
        );
    }

    let selected_collector = NATIVE_TRAP_SOURCE
        .split("#[cfg(feature = \"term-heap-kernel-migration\")]\npub fn collect_resume_effects")
        .nth(1)
        .expect("selected trap collector")
        .split("/// Stage an ordinary process send")
        .next()
        .expect("selected trap collector end");
    assert!(selected_collector.contains(") -> R"));
    assert!(!selected_collector.contains("TrapResumeSend"));
    assert!(!selected_collector.contains("TrapResultResidency"));
}
