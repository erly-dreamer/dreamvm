#![cfg(feature = "beam")]

//! Cross-VM isolation for BEAM-visible scalar settings.

use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_resources::vm_settings::{
    FilenameWarningMode, NativeNameEncoding, PrintableRange, StdioEncoding, WarningMapMode,
};
use dreamvm_sched::{RunResult, Scheduler};

struct ScalarHarness {
    scheduler: Scheduler,
    caller: Arc<dreamvm_code_server::ActivatedExecutionModule>,
    modules: HashMap<&'static str, Arc<dreamvm_code_server::ActivatedExecutionModule>>,
}

impl ScalarHarness {
    fn new() -> Self {
        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_file::selected_stateless_bif_link_anchor();
        let _ = dreamvm_logging::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut scheduler =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP runtime");
        for application in ["kernel", "stdlib", "erts"] {
            scheduler
                .code_path_mut()
                .add_pathz(otp.app_ebin(application).expect("OTP path"));
        }
        let mut modules = HashMap::new();
        for (application, name) in [
            ("kernel", "file"),
            ("stdlib", "io"),
            ("kernel", "error_logger"),
        ] {
            let bytes = std::fs::read(
                otp.app_ebin(application)
                    .expect("OTP path")
                    .join(format!("{name}.beam")),
            )
            .expect("read genuine scalar setting wrapper");
            let parsed = dreamvm_loader::parse_beam(&bytes).expect("parse scalar setting wrapper");
            let portable =
                dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref())
                    .expect("lower scalar setting wrapper");
            modules.insert(
                name,
                scheduler
                    .activate_portable_module(Arc::new(portable))
                    .expect("activate scalar setting wrapper"),
            );
        }
        let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "selected_yield_settlement",
        ))
        .expect("parse real dynamic-call fixture");
        let portable =
            dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref())
                .expect("lower real dynamic-call fixture");
        let caller = scheduler
            .activate_portable_module(Arc::new(portable))
            .expect("activate real dynamic-call fixture");
        Self {
            scheduler,
            caller,
            modules,
        }
    }

    fn atom(&mut self, module: &str, function: &str) -> String {
        let _wrapper = &self.modules[module];
        let function_atom = self
            .scheduler
            .atom_table()
            .intern("dynamic_tail")
            .expect("function atom");
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(
                function_atom,
                &[
                    erly_etf::Term::Atom(
                        erly_symbols::Atom::from_utf8(module.as_bytes()).expect("module atom"),
                    ),
                    erly_etf::Term::Atom(
                        erly_symbols::Atom::from_utf8(function.as_bytes()).expect("function atom"),
                    ),
                ],
            )
            .expect("prepare scalar setting call");
        let pid = self.scheduler.spawn_activated_module(
            Arc::clone(&self.caller),
            entry,
            dreamvm_process::SpawnOpts::default(),
        );
        for _ in 0..1000 {
            match self.scheduler.run_one() {
                RunResult::Exited(exited, _, result) if exited == pid => {
                    let result = dreamvm_etf::owned_to_etf(result).expect("project setting result");
                    let erly_etf::Term::Atom(atom) = &result else {
                        panic!("{module}:{function}/0 did not return an atom: {result:?}");
                    };
                    return atom.as_str().to_owned();
                }
                RunResult::Exception(raised, error) if raised == pid => {
                    if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) =
                        &error
                    {
                        panic!(
                            "selected probe raised {:?}: {:?}, stack {:?}",
                            exception.class(),
                            dreamvm_etf::owned_to_etf(exception.reason().clone()),
                            dreamvm_etf::owned_to_etf(exception.stacktrace().clone())
                        );
                    }
                    panic!("{module}:{function}/0 raised {error:?}");
                }
                RunResult::Drained => self.scheduler.park_for_io_public(1),
                _ => {}
            }
        }
        panic!("{module}:{function}/0 did not complete within 1000 slots");
    }
}

fn assert_a(harness: &mut ScalarHarness) {
    assert_eq!(harness.atom("file", "native_name_encoding"), "latin1");
    assert_eq!(harness.atom("io", "printable_range"), "unicode");
    assert_eq!(harness.atom("error_logger", "warning_map"), "info");
    let settings = harness.scheduler.vm_settings();
    assert_eq!(settings.filename_warning_mode(), FilenameWarningMode::Error);
    assert_eq!(settings.stdio_encoding(), StdioEncoding::Unicode);
}

fn assert_b(harness: &mut ScalarHarness) {
    assert_eq!(harness.atom("file", "native_name_encoding"), "utf8");
    assert_eq!(harness.atom("io", "printable_range"), "latin1");
    assert_eq!(harness.atom("error_logger", "warning_map"), "error");
    let settings = harness.scheduler.vm_settings();
    assert_eq!(
        settings.filename_warning_mode(),
        FilenameWarningMode::Ignore
    );
    assert_eq!(settings.stdio_encoding(), StdioEncoding::Latin1);
}

#[test]
fn two_schedulers_keep_opposite_scalar_settings_across_alternating_calls() {
    std::thread::Builder::new()
        .name("vm-scalar-settings".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(check_scalar_settings)
        .expect("start canonical scheduler stack")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}

fn check_scalar_settings() {
    let mut a = ScalarHarness::new();
    let mut b = ScalarHarness::new();

    a.scheduler
        .vm_settings()
        .set_native_name_encoding(Some(NativeNameEncoding::Latin1));
    a.scheduler
        .vm_settings()
        .set_filename_warning_mode(Some(FilenameWarningMode::Error));
    a.scheduler
        .vm_settings()
        .set_stdio_encoding(StdioEncoding::Unicode);
    a.scheduler
        .vm_settings()
        .set_printable_range(PrintableRange::Unicode);
    a.scheduler
        .vm_settings()
        .set_warning_map(WarningMapMode::Info);

    b.scheduler
        .vm_settings()
        .set_native_name_encoding(Some(NativeNameEncoding::Utf8));
    b.scheduler
        .vm_settings()
        .set_filename_warning_mode(Some(FilenameWarningMode::Ignore));
    b.scheduler
        .vm_settings()
        .set_stdio_encoding(StdioEncoding::Latin1);
    b.scheduler
        .vm_settings()
        .set_printable_range(PrintableRange::Latin1);
    b.scheduler
        .vm_settings()
        .set_warning_map(WarningMapMode::Error);

    assert_a(&mut a);
    assert_b(&mut b);
    assert_a(&mut a);
}
