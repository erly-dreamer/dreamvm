//! Real-BEAM proof for the selected `file:consult/1` FileHost terminal.
//!
//! OTP's wrapper opens a file through registered `file_server_2`, drives
//! `io:read/3` until EOF, then closes the device. The committed fixture carries
//! that exact transaction separately from its public `file:consult/1` call so
//! the test compares the registered host transaction with the public call
//! through the selected runtime.

mod support;

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_host_runtime::install_file_server_2;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{AtomIndex, NodeIdentityReservation};
use erly_etf::Term as EtfTerm;
use erly_file_host_core::{FileHostConfig, FileRoot};
use erly_symbols::{Atom, NodeName};

const NODE: &str = "dream@127.0.0.1";
const SLOT_BUDGET: usize = 100_000;
const TEST_BUDGET: Duration = Duration::from_secs(120);
const STALL_BUDGET: Duration = Duration::from_secs(10);

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid atom")
}

fn charlist(value: &str) -> EtfTerm {
    EtfTerm::List {
        elements: value.bytes().map(EtfTerm::SmallInteger).collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

fn activate_test_node(scheduler: &Scheduler) {
    let domain = scheduler.vm_identity_domain();
    let incarnation = domain
        .begin_distribution_incarnation()
        .expect("reserve test distribution incarnation");
    let mut reservation =
        NodeIdentityReservation::exact(NodeName::parse(NODE).expect("valid test node"), 0)
            .expect("reserve exact test node identity");
    domain
        .activate_distribution(&incarnation, &mut reservation)
        .expect("activate test node identity");
}

fn drive_call(
    scheduler: &mut Scheduler,
    owner: Arc<dreamvm_code_server::ActivatedExecutionModule>,
    function: &str,
    path: &str,
    deadline: Instant,
) -> EtfTerm {
    let run_atom = scheduler
        .atom_table()
        .intern(function)
        .expect("intern fixture entry");
    let entry_point = scheduler
        .prepare_selected_direct_entry(run_atom, &[charlist(path)])
        .expect("prepare selected file path");
    let entry = scheduler.spawn_activated_module(owner, entry_point, SpawnOpts::default());

    let mut last_progress = Instant::now();
    let mut last_worker_exception = None;
    let mut drains = 0;
    let mut resident_waits = 0;
    let mut runnable_slots = 0;
    for slot in 0..SLOT_BUDGET {
        assert!(
            Instant::now() < deadline && last_progress.elapsed() < STALL_BUDGET,
            "{function}/1 did not complete after {slot} slots: \
             runnable_slots={runnable_slots}, drains={drains}, resident_waits={resident_waits}, \
             last_worker_exception={last_worker_exception:?}"
        );
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                return dreamvm_etf::owned_to_etf(value).expect("portable consult reply");
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("file consult fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("file consult fixture raised: {error:?}")
            }
            RunResult::Exception(pid, error) => {
                last_worker_exception = Some(format!("{pid:?}: {error:?}"));
                last_progress = Instant::now();
            }
            RunResult::Drained => {
                drains += 1;
                if !scheduler.park_for_pending_trap(10) {
                    scheduler.park_for_io_public(10);
                }
            }
            RunResult::ProcessCapacityWait(wait) => scheduler.park_for_process_capacity(wait),
            RunResult::ResidentActionWait(_) => {
                resident_waits += 1;
                scheduler.park_for_io_public(10);
            }
            RunResult::ProfileDeliveryWait | RunResult::TraceLifecycleWait => {
                scheduler.park_for_io_public(10)
            }
            RunResult::Yielded(_) | RunResult::Waiting(_) | RunResult::Exited(_, _, _) => {
                runnable_slots += 1;
                last_progress = Instant::now();
            }
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving file consult fixture")
            }
        }
    }
    panic!("{function}/1 exceeded {SLOT_BUDGET} scheduler slots")
}

fn is_atom(term: &EtfTerm, name: &str) -> bool {
    matches!(term, EtfTerm::Atom(atom) if atom.as_str() == name)
}

fn assert_error(term: &EtfTerm, reason: &str) {
    assert!(
        matches!(term, EtfTerm::Tuple(fields)
            if fields.len() == 2
                && is_atom(&fields[0], "error")
                && is_atom(&fields[1], reason)),
        "expected {{error,{reason}}}, got {term:?}"
    );
}

fn assert_consult_terms(term: &EtfTerm) {
    let EtfTerm::Tuple(fields) = term else {
        panic!("consult success must be a tuple: {term:?}");
    };
    assert!(
        fields.len() == 2 && is_atom(&fields[0], "ok"),
        "consult success must be {{ok, Terms}}: {term:?}"
    );
    let EtfTerm::List { elements, tail } = &fields[1] else {
        panic!("consult result must contain a list: {term:?}");
    };
    assert!(matches!(tail.as_ref(), EtfTerm::Nil));
    assert_eq!(elements.len(), 2, "consult result has two terms: {term:?}");
    let EtfTerm::Tuple(first) = &elements[0] else {
        panic!("first consulted term must be a tuple: {:?}", elements[0]);
    };
    assert!(first.len() == 2 && is_atom(&first[0], "alpha"));
    assert!(matches!(
        &first[1],
        EtfTerm::SmallInteger(1) | EtfTerm::Integer(1)
    ));
    let EtfTerm::List {
        elements: second,
        tail,
    } = &elements[1]
    else {
        panic!("second consulted term must be a list: {:?}", elements[1]);
    };
    assert!(matches!(tail.as_ref(), EtfTerm::Nil));
    assert!(second.len() == 2 && is_atom(&second[0], "beta"));
    assert!(matches!(
        &second[1],
        EtfTerm::SmallInteger(2) | EtfTerm::Integer(2)
    ));
}

fn run_pinned_otp(otp: &dreamvm_test_toolchain::OtpInstallation, root: &std::path::Path) -> String {
    let output = Command::new(otp.executable("erl").expect("pinned OTP erl"))
        .current_dir(root)
        .args([
            "-noshell",
            "-eval",
            "io:format(\"~0p~n\", [{file:consult(\"terms.consult\"), \
             file:consult(\"missing.consult\")}]), halt().",
        ])
        .output()
        .expect("run pinned OTP file consult oracle");
    assert!(
        output.status.success(),
        "pinned OTP file consult oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("pinned OTP file consult output is UTF-8")
}

#[test]
fn committed_beam_consult_transaction_reaches_native_file_device() {
    let Some(otp_root) = support::otp_root(file!()) else {
        return;
    };
    let otp = dreamvm_test_toolchain::OtpInstallation::from_root(&otp_root)
        .expect("selected OTP root is valid");
    otp.require_pinned_version()
        .expect("file consult proof uses the workspace OTP pin");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build FileHost runtime");
    let root = tempfile::TempDir::new().expect("create FileHost root");
    std::fs::write(
        root.path().join("terms.consult"),
        b"{alpha,1}.\n[beta,2].\n",
    )
    .expect("seed consulted terms");
    let terms_path = root
        .path()
        .join("terms.consult")
        .to_string_lossy()
        .into_owned();
    let missing_path = root
        .path()
        .join("missing.consult")
        .to_string_lossy()
        .into_owned();

    let mut scheduler = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table())
        .expect("qualified test VM clock");
    let deadline = Instant::now() + TEST_BUDGET;
    activate_test_node(&scheduler);
    for ebin in otp.ebin_dirs().expect("pinned OTP ebin directories") {
        scheduler.code_path_mut().add_pathz(ebin);
    }
    let supervisor = install_file_server_2(
        &mut scheduler,
        FileRoot::new(std::path::PathBuf::from("/")),
        FileHostConfig::default(),
        runtime.handle(),
    )
    .expect("install native file_server_2");
    let _ = scheduler.run_one();
    assert_eq!(
        scheduler
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("file_server_2"), 0, 0)),
        Some(dreamvm_process::RegName::Pid(supervisor)),
        "native FileHost must own the registered file_server_2 endpoint"
    );

    let representation =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("file_bif_test"))
            .expect("parse committed file BIF fixture");
    let module: DreamModule =
        lower(&representation, &dreamvm::build_bif_table()).expect("lower file BIF fixture");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate file BIF fixture");

    let server_success = drive_call(
        &mut scheduler,
        Arc::clone(&owner),
        "server_consult",
        &terms_path,
        deadline,
    );
    let server_missing = drive_call(
        &mut scheduler,
        Arc::clone(&owner),
        "server_consult",
        &missing_path,
        deadline,
    );
    assert_consult_terms(&server_success);
    assert_error(&server_missing, "enoent");

    let retained_default = drive_call(
        &mut scheduler,
        Arc::clone(&owner),
        "wrapper_consult",
        &terms_path,
        deadline,
    );
    let retained_missing = drive_call(
        &mut scheduler,
        owner,
        "wrapper_consult",
        &missing_path,
        deadline,
    );
    assert_eq!(retained_default, server_success);
    assert_eq!(retained_missing, server_missing);
    assert_eq!(
        run_pinned_otp(&otp, root.path()),
        "{{ok,[{alpha,1},[beta,2]]},{error,enoent}}\n",
        "the FileHost transaction must retain pinned OTP consult shapes"
    );
}
