//! Real-BEAM proof for the selected `file:consult/1` FileHost terminal.
//!
//! OTP's wrapper opens a file through registered `file_server_2`, drives
//! `io:read/3` until EOF, then closes the device. The committed fixture carries
//! that exact transaction separately from its public `file:consult/1` call so
//! this default-runtime test can prove the replacement while the compatibility
//! intercept remains enabled. The selected source guard joins the public call
//! to this already-live destination-owned route.

#![cfg(not(feature = "term-heap-kernel-migration"))]

mod support;

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_host_runtime::install_file_server_2;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, NodeIdentityReservation, ReprView, Term};
use erly_file_host_core::{FileHostConfig, FileRoot};
use erly_symbols::{Atom, NodeName};

const NODE: &str = "dream@127.0.0.1";
const SLOT_BUDGET: usize = 100_000;

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid atom")
}

fn charlist(value: &str) -> Term {
    let mut result = Term::nil();
    for byte in value.bytes().rev() {
        result = Term::cons(Term::int(i64::from(byte)), result);
    }
    result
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
) -> Term {
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("intern fixture entry");
    let entry = scheduler.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: vec![charlist(path)],
        },
        SpawnOpts::default(),
    );

    for _ in 0..SLOT_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if pid == entry => return value,
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("file consult fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("file consult fixture raised: {error:?}")
            }
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving file consult fixture")
            }
            _ => {}
        }
    }
    panic!("file consult fixture exceeded its scheduler budget")
}

fn assert_error(term: &Term, reason: &str) {
    assert!(
        matches!(term.view(), ReprView::Tuple(fields)
            if fields.len() == 2
                && matches!(fields[0].view(), ReprView::Atom(atom)
                    if atom.atom().as_str() == "error")
                && matches!(fields[1].view(), ReprView::Atom(atom)
                    if atom.atom().as_str() == reason)),
        "expected {{error,{reason}}}, got {term:?}"
    );
}

fn assert_consult_terms(term: &Term) {
    let ReprView::Tuple(fields) = term.view() else {
        panic!("consult success must be a tuple: {term:?}");
    };
    assert!(
        fields.len() == 2
            && matches!(fields[0].view(), ReprView::Atom(atom)
                if atom.atom().as_str() == "ok"),
        "consult success must be {{ok, Terms}}: {term:?}"
    );
    let ReprView::Cons(first, rest) = fields[1].view() else {
        panic!("consult result must contain the first term: {term:?}");
    };
    let ReprView::Tuple(first_fields) = first.view() else {
        panic!("first consulted term must be a tuple: {first:?}");
    };
    assert!(
        first_fields.len() == 2
            && matches!(first_fields[0].view(), ReprView::Atom(atom)
                if atom.atom().as_str() == "alpha")
            && matches!(first_fields[1].view(), ReprView::Int(1)),
        "first consulted term must be {{alpha,1}}: {first:?}"
    );
    let ReprView::Cons(second, tail) = rest.view() else {
        panic!("consult result must contain the second term: {term:?}");
    };
    assert!(matches!(tail.view(), ReprView::Nil));
    let ReprView::Cons(beta, second_tail) = second.view() else {
        panic!("second consulted term must be a list: {second:?}");
    };
    assert!(matches!(beta.view(), ReprView::Atom(atom) if atom.atom().as_str() == "beta"));
    let ReprView::Cons(two, nil) = second_tail.view() else {
        panic!("second consulted term must contain its integer: {second:?}");
    };
    assert!(matches!(two.view(), ReprView::Int(2)));
    assert!(matches!(nil.view(), ReprView::Nil));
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

    let mut scheduler = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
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
    );
    let server_missing = drive_call(
        &mut scheduler,
        Arc::clone(&owner),
        "server_consult",
        &missing_path,
    );
    assert_consult_terms(&server_success);
    assert_error(&server_missing, "enoent");

    let retained_default = drive_call(
        &mut scheduler,
        Arc::clone(&owner),
        "wrapper_consult",
        &terms_path,
    );
    let retained_missing = drive_call(&mut scheduler, owner, "wrapper_consult", &missing_path);
    assert_eq!(retained_default, server_success);
    assert_eq!(retained_missing, server_missing);
    assert_eq!(
        run_pinned_otp(&otp, root.path()),
        "{{ok,[{alpha,1},[beta,2]]},{error,enoent}}\n",
        "the FileHost transaction must retain pinned OTP consult shapes"
    );
}
