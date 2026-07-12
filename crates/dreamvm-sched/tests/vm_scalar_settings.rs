//! Cross-VM isolation for BEAM-visible scalar settings.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BIF_REGISTRY, BifTable};
use dreamvm_error::NativeOutcome;
use dreamvm_resources::vm_settings::{
    FilenameWarningMode, NativeNameEncoding, PrintableRange, StdioEncoding, WarningMapMode,
};
use dreamvm_sched::Scheduler;
use dreamvm_term::ReprView;

fn atom_result(outcome: NativeOutcome, mfa: &str) -> String {
    let NativeOutcome::Return(term) = outcome else {
        panic!("{mfa} did not return")
    };
    let ReprView::Atom(atom) = term.view() else {
        panic!("{mfa} did not return an atom")
    };
    atom.atom().as_str().to_owned()
}

fn call_file_atom(function: &str) -> String {
    let bif = dreamvm_bif_file::BIF_REGISTRY
        .iter()
        .find(|entry| entry.module == "file" && entry.function == function && entry.arity == 0)
        .unwrap_or_else(|| panic!("missing file:{function}/0"));
    atom_result((bif.func)(&[]), &format!("file:{function}/0"))
}

fn call_erlang_atom(module: &str, function: &str) -> String {
    let bif = BIF_REGISTRY
        .iter()
        .find(|entry| entry.module == module && entry.function == function && entry.arity == 0)
        .unwrap_or_else(|| panic!("missing {module}:{function}/0"));
    atom_result((bif.func)(&[]), &format!("{module}:{function}/0"))
}

fn call_logging_atom(function: &str) -> String {
    let bif = dreamvm_logging::BIF_REGISTRY
        .iter()
        .find(|entry| {
            entry.module == "error_logger" && entry.function == function && entry.arity == 0
        })
        .unwrap_or_else(|| panic!("missing error_logger:{function}/0"));
    atom_result((bif.func)(&[]), &format!("error_logger:{function}/0"))
}

fn call_depth() -> i64 {
    let bif = dreamvm_logging::BIF_REGISTRY
        .iter()
        .find(|entry| {
            entry.module == "error_logger"
                && entry.function == "get_format_depth"
                && entry.arity == 0
        })
        .expect("get_format_depth/0 registered");
    let NativeOutcome::Return(term) = (bif.func)(&[]) else {
        panic!("get_format_depth/0 did not return")
    };
    term.as_int().expect("configured depth is an integer")
}

fn assert_a() {
    assert_eq!(call_file_atom("native_name_encoding"), "latin1");
    assert_eq!(call_erlang_atom("io", "printable_range"), "unicode");
    assert_eq!(call_logging_atom("warning_map"), "info");
    assert_eq!(call_depth(), 30);
    let settings = dreamvm_resources::vm_settings::current_or_fallback();
    assert_eq!(settings.filename_warning_mode(), FilenameWarningMode::Error);
    assert_eq!(settings.stdio_encoding(), StdioEncoding::Unicode);
}

fn assert_b() {
    assert_eq!(call_file_atom("native_name_encoding"), "utf8");
    assert_eq!(call_erlang_atom("io", "printable_range"), "latin1");
    assert_eq!(call_logging_atom("warning_map"), "error");
    assert_eq!(call_depth(), 70);
    let settings = dreamvm_resources::vm_settings::current_or_fallback();
    assert_eq!(
        settings.filename_warning_mode(),
        FilenameWarningMode::Ignore
    );
    assert_eq!(settings.stdio_encoding(), StdioEncoding::Latin1);
}

#[test]
fn two_schedulers_keep_opposite_scalar_settings_across_alternating_calls() {
    let a = Scheduler::new(AtomTable::default(), BifTable::new());
    let b = Scheduler::new(AtomTable::default(), BifTable::new());

    a.vm_settings()
        .set_native_name_encoding(Some(NativeNameEncoding::Latin1));
    a.vm_settings()
        .set_filename_warning_mode(Some(FilenameWarningMode::Error));
    a.vm_settings().set_stdio_encoding(StdioEncoding::Unicode);
    a.vm_settings().set_printable_range(PrintableRange::Unicode);
    a.vm_settings().set_warning_map(WarningMapMode::Info);
    a.vm_settings().set_format_depth(Some(30));

    b.vm_settings()
        .set_native_name_encoding(Some(NativeNameEncoding::Utf8));
    b.vm_settings()
        .set_filename_warning_mode(Some(FilenameWarningMode::Ignore));
    b.vm_settings().set_stdio_encoding(StdioEncoding::Latin1);
    b.vm_settings().set_printable_range(PrintableRange::Latin1);
    b.vm_settings().set_warning_map(WarningMapMode::Error);
    b.vm_settings().set_format_depth(Some(70));

    dreamvm_bif_erlang::set_current_vm(a.vm_registries());
    assert_a();
    dreamvm_bif_erlang::set_current_vm(b.vm_registries());
    assert_b();
    dreamvm_bif_erlang::set_current_vm(a.vm_registries());
    assert_a();
    dreamvm_bif_erlang::clear_current_vm();
}
