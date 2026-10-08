//! Run the pinned OTP tprof server through a real kernel boot.
//!
//! Profiling exercises trace sessions, call-count patterns, a monitored worker,
//! and code:all_loaded/0 during collection. The latter requires the kernel's
//! real code_server; starting only application_controller and logger is not
//! sufficient. The all-types differential checks returned profile contents;
//! this probe checks that the boot-script Apply completes without an error.

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_sched::{
    BootExecutor, Scheduler, kernel_app_keys_from_code_path, pack_app_descriptor_etf,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// Profile lists:seq/2 after starting its real OTP kernel prerequisites.
#[test]
fn tprof_profile_call_count_lists_seq() {
    let Ok(otp) = OtpInstallation::discover() else {
        eprintln!(
            "skipping tprof probe: no OTP installation available. \
             Set DREAM_OTP_ROOT or run `mise install`."
        );
        return;
    };

    let ebins = otp.ebin_dirs().unwrap_or_else(|error| panic!("{error}"));

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }

    // Start the kernel services needed by tprof, including code_server.
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on the OTP code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the validated kernel application descriptor");

    let boot = BootScript {
        name: "tprof_probe".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("logger"),
                module: atom("logger_server"),
                function: atom("start_link"),
                args: vec![],
            }),
            // tprof collects through code:all_loaded/0 on the real code_server.
            BootInstruction::Apply(ApplyEntry {
                module: atom("application"),
                function: atom("ensure_all_started"),
                args: vec![EtfTerm::Atom(atom("kernel"))],
            }),
            // Profile the original lists:seq/2 workload with call_count.
            BootInstruction::Apply(ApplyEntry {
                module: atom("tprof"),
                function: atom("profile"),
                args: vec![
                    // Module
                    EtfTerm::Atom(atom("lists")),
                    // Function
                    EtfTerm::Atom(atom("seq")),
                    // Args list: [1, 10]
                    EtfTerm::List {
                        elements: vec![EtfTerm::SmallInteger(1), EtfTerm::SmallInteger(10)],
                        tail: Box::new(EtfTerm::Nil),
                    },
                    // Options map: #{type => call_count, report => return}
                    EtfTerm::Map(vec![
                        (
                            EtfTerm::Atom(atom("type")),
                            EtfTerm::Atom(atom("call_count")),
                        ),
                        (EtfTerm::Atom(atom("report")), EtfTerm::Atom(atom("return"))),
                    ]),
                ],
            }),
        ],
    };

    let outcome = BootExecutor::new(&mut sched).run(&boot);

    // Apply does not expose the profile value. Its successful completion is
    // this probe's verdict; the differential checks the returned counters.
    if let Err(e) = outcome {
        panic!(
            "tprof:profile(lists, seq, [1, 10], #{{type => call_count, report => return}}) \
             failed:\n  {e}"
        );
    }
}
