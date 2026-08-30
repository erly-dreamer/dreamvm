//! Source guards for the selected file provider and trap boundary.

const LIB_SOURCE: &str = include_str!("../src/lib.rs");
const TRAP_SOURCE: &str = include_str!("../src/trap.rs");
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
