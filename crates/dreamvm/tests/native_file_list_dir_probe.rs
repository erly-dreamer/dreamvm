//! Real-BEAM proof for the native `file_server_2` list-directory terminal.
//!
//! Selected `file:list_dir/1` executes OTP's `file.beam`, whose
//! `check_and_call/2` issues `gen_server:call(file_server_2,
//! {list_dir, Name})`. This test drives that exact registered-service request
//! from committed BEAM bytecode through the installed native FileHost and the
//! scheduler's HostOp reply path, then compares it with the public wrapper.

#![cfg(feature = "term-heap-kernel-migration")]

mod support;

use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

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
) -> EtfTerm {
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("intern fixture entry");
    let entry_point = scheduler
        .prepare_selected_direct_entry(function, &[charlist(path)])
        .expect("prepare selected file path");
    let entry = scheduler.spawn_activated_module(owner, entry_point, SpawnOpts::default());

    for _ in 0..SLOT_BUDGET {
        match scheduler.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                return dreamvm_etf::owned_to_etf(value).expect("portable list_dir reply");
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("file list fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("file list fixture raised: {error:?}")
            }
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while driving file list fixture")
            }
            _ => {}
        }
    }
    panic!("file list fixture exceeded its scheduler budget")
}

fn is_atom(term: &EtfTerm, name: &str) -> bool {
    matches!(term, EtfTerm::Atom(atom) if atom.as_str() == name)
}

fn tuple_atom(term: &EtfTerm, tag: &str, value: &str) -> bool {
    matches!(term, EtfTerm::Tuple(fields)
        if fields.len() == 2
            && is_atom(&fields[0], tag)
            && is_atom(&fields[1], value))
}

fn ok_names(term: &EtfTerm) -> Vec<String> {
    let EtfTerm::Tuple(fields) = term else {
        panic!("list_dir reply must be a tuple: {term:?}");
    };
    assert!(
        fields.len() == 2 && is_atom(&fields[0], "ok"),
        "list_dir success must be {{ok, Names}}: {term:?}"
    );
    let EtfTerm::List { elements, tail } = &fields[1] else {
        panic!("file names must form a proper list: {:?}", fields[1]);
    };
    assert!(matches!(tail.as_ref(), EtfTerm::Nil));
    let mut names = Vec::new();
    for name in elements {
        let EtfTerm::List { elements, tail } = name else {
            panic!("file name must be a charlist: {name:?}");
        };
        assert!(matches!(tail.as_ref(), EtfTerm::Nil));
        let bytes = elements
            .iter()
            .map(|value| match value {
                EtfTerm::SmallInteger(value) => *value,
                EtfTerm::Integer(value) => u8::try_from(*value).expect("ASCII fixture file name"),
                _ => panic!("file name character must be an integer: {value:?}"),
            })
            .collect();
        names.push(String::from_utf8(bytes).expect("ASCII fixture file name"));
    }
    names.sort();
    names
}

fn run_pinned_otp(otp: &dreamvm_test_toolchain::OtpInstallation, root: &std::path::Path) -> String {
    let output = Command::new(otp.executable("erl").expect("pinned OTP erl"))
        .current_dir(root)
        .args([
            "-noshell",
            "-eval",
            "{ok,Names0}=file:list_dir(\"listing\"), Names=lists:sort(Names0), \
             io:format(\"~0p~n\", [{Names,file:list_dir(\"missing\"), \
             file:list_dir(\"plain.txt\")}]), halt().",
        ])
        .output()
        .expect("run pinned OTP file list oracle");
    assert!(
        output.status.success(),
        "pinned OTP file list oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("pinned OTP file list output is UTF-8")
}

#[test]
fn committed_beam_list_request_reaches_native_file_host() {
    let Some(otp_root) = support::otp_root(file!()) else {
        return;
    };
    let otp = dreamvm_test_toolchain::OtpInstallation::from_root(&otp_root)
        .expect("selected OTP root is valid");
    otp.require_pinned_version()
        .expect("file list proof uses the workspace OTP pin");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build FileHost runtime");
    let root = tempfile::TempDir::new().expect("create FileHost root");
    std::fs::create_dir(root.path().join("listing")).expect("create listed directory");
    std::fs::write(root.path().join("listing/alpha.txt"), b"alpha").expect("seed first file");
    std::fs::create_dir(root.path().join("listing/beta")).expect("seed child directory");
    std::fs::write(root.path().join("plain.txt"), b"not a directory").expect("seed plain file");
    let listing = root.path().join("listing").to_string_lossy().into_owned();
    let missing = root.path().join("missing").to_string_lossy().into_owned();
    let plain = root.path().join("plain.txt").to_string_lossy().into_owned();

    let mut scheduler = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    activate_test_node(&scheduler);
    for ebin in otp.ebin_dirs().expect("pinned OTP ebin directories") {
        scheduler.code_path_mut().add_pathz(ebin);
    }
    let supervisor = install_file_server_2(
        &mut scheduler,
        // Use the filesystem root so the same absolute paths reach both the
        // native host request and the selected public wrapper below.
        FileRoot::new(std::path::PathBuf::from("/")),
        FileHostConfig::default(),
        runtime.handle(),
    )
    .expect("install native file_server_2");
    let _ = scheduler.run_one();
    assert_eq!(
        scheduler
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("file_server_2"), 0, 0,)),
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

    let names = ok_names(&drive_call(
        &mut scheduler,
        owner.clone(),
        "server_list",
        &listing,
    ));
    let missing_reply = drive_call(&mut scheduler, owner.clone(), "server_list", &missing);
    let not_directory = drive_call(&mut scheduler, owner.clone(), "server_list", &plain);
    assert_eq!(names, ["alpha.txt", "beta"]);
    assert!(tuple_atom(&missing_reply, "error", "enoent"));
    assert!(tuple_atom(&not_directory, "error", "enotdir"));

    let default_names = ok_names(&drive_call(
        &mut scheduler,
        owner.clone(),
        "wrapper_list",
        &listing,
    ));
    let default_missing = drive_call(&mut scheduler, owner.clone(), "wrapper_list", &missing);
    let default_not_directory = drive_call(&mut scheduler, owner, "wrapper_list", &plain);
    assert_eq!(default_names, names);
    assert!(tuple_atom(&default_missing, "error", "enoent"));
    assert!(tuple_atom(&default_not_directory, "error", "enotdir"));
    assert_eq!(
        run_pinned_otp(&otp, root.path()),
        "{[\"alpha.txt\",\"beta\"],{error,enoent},{error,enotdir}}\n",
        "the native FileHost cases must retain the pinned OTP value shapes"
    );
}
