//! End-to-end tests for the read-only `code_server` query host.
//!
//! A real Store-backed scheduler, code host, and substrate transport serve a
//! committed `.beam` through the `{code_call, ...}` protocol. The returned
//! bytes are parsed, lowered, loaded, and executed. A second test sends the
//! `'$gen_call'` `all_loaded` request through the ordinary reply path. Neither
//! test needs an Erlang installation at runtime.

#![cfg(feature = "beam")]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{SubstrateWiring, SupervisedCodeHost};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::{RegName, SpawnOpts};
use dreamvm_sched::{RootRustHostConfig, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Pid};
use erly_code_host_core::ModuleEntry;
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Ref as ErlRef};
use tokio::runtime::Runtime;

const CODE_CALL_NODE: &str = "code-call@127.0.0.1";
const GEN_CALL_NODE: &str = "gen-call@127.0.0.1";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn atom_term(s: &str) -> EtfTerm {
    EtfTerm::Atom(atom(s))
}

fn arith_entry() -> ModuleEntry {
    ModuleEntry {
        module: atom("arith"),
        object_code: dreamvm_test_fixtures::fixture_bytes("arith").to_vec(),
        source_path: dreamvm_test_fixtures::fixture_path("arith"),
    }
}

/// A multi-thread runtime so the drive task makes progress while the test
/// thread polls `run_one`.
fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

/// A committed `.beam` is served over `{code_call, ...}`, then loaded and run.
#[test]
fn code_call_get_object_code_serves_runnable_beam_bytes() {
    let rt = runtime();
    let entry = arith_entry();
    let beam_bytes = entry.object_code.clone();

    let mut sched =
        common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(CODE_CALL_NODE));

    // Spawn the supervisor RustProcess to get the pid code_server resolves to.
    let (supervised, inbound) = SupervisedCodeHost::new();
    let supervisor_pid = sched
        .admit_root_rust_host(
            supervised,
            RootRustHostConfig::new(SpawnOpts::default(), "code-server-roundtrip"),
        )
        .expect("test process capacity");

    // Register code_server -> supervisor_pid and launch the drive task with
    // the committed module snapshot.
    SupervisedCodeHost::start(
        supervisor_pid.clone(),
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            // The read-only host does not need an authoritative scheduler query.
            query_tx: None,
        },
        vec![entry],
        Arc::clone(&sched.arc_environment().code_server),
        rt.handle(),
    );

    // Drain the HostOp::Register so code_server resolves.
    let _ = sched.run_one();

    // Resolve code_server -> the supervisor pid.
    let server_pid =
        match sched
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("code_server"), 0, 0))
        {
            Some(RegName::Pid(p)) => p,
            other => panic!("code_server must resolve to a pid, got {other:?}"),
        };
    assert_eq!(
        server_pid, supervisor_pid,
        "code_server must bind to the supervisor pid (the driven mailbox)"
    );

    // A synthetic caller mailbox that receives the reply. This test does not
    // install a scheduler task for the caller; scheduler wakeup behavior has
    // its own tests in `dreamvm-sched`.
    let caller_pid = sched.test_admit_resident(SpawnOpts::default());

    // This is the request code_server:call/1 sends after monitoring code_server
    // (code_server.erl:162).
    let request = EtfTerm::Tuple(vec![
        atom_term("code_call"),
        EtfTerm::Pid(caller_pid.to_erly()),
        EtfTerm::Tuple(vec![atom_term("get_object_code"), atom_term("arith")]),
    ]);
    assert!(
        send_message(&mut sched, &server_pid, request),
        "code_call must enqueue into code_server's mailbox"
    );

    // Drive the scheduler-owned host so it looks up the snapshot and pushes
    // HostOp::Send.
    let _ = sched.run_one();

    // Poll run_one until the reply drains into the caller's mailbox.
    let reply_term = poll_for_reply(&mut sched, &caller_pid, 200);

    // The reply is {code_server, {arith, Binary, Filename}}.
    let EtfTerm::Tuple(outer) = &reply_term else {
        panic!("reply must be a 2-tuple {{code_server, Reply}}, got {reply_term:?}");
    };
    assert_eq!(outer.len(), 2, "outer reply tuple arity: {outer:?}");
    assert!(
        matches!(&outer[0], EtfTerm::Atom(a) if a.as_str() == "code_server"),
        "reply tag must be the code_server atom, got {:?}",
        outer[0]
    );
    let EtfTerm::Tuple(obj) = &outer[1] else {
        panic!("expected {{Module, Binary, Filename}}, got {:?}", outer[1]);
    };
    assert_eq!(obj.len(), 3, "object_code tuple arity: {obj:?}");
    assert!(
        matches!(&obj[0], EtfTerm::Atom(a) if a.as_str() == "arith"),
        "first field must be the module atom, got {:?}",
        obj[0]
    );
    let served_bytes = match &obj[1] {
        EtfTerm::Binary(bytes) => bytes.to_vec(),
        other => panic!("expected the object code as a binary, got {other:?}"),
    };
    assert_eq!(
        served_bytes, beam_bytes,
        "the host must serve the exact compiled .beam bytes"
    );

    // Parse, lower, and register the bytes the host served, then run
    // arith:add(20, 22). This proves the binary is runnable bytecode.
    let repr = dreamvm_loader::parse_beam(&served_bytes).expect("parse served bytes");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower served");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate served module owner");
    let add_fn = sched.atom_table().intern("add").expect("intern add");
    let runner_entry = sched
        .prepare_selected_direct_entry(
            add_fn,
            &[EtfTerm::SmallInteger(20), EtfTerm::SmallInteger(22)],
        )
        .expect("admit runner arguments");
    let runner = sched.spawn_activated_module(module, runner_entry, SpawnOpts::default());
    let value = run_for_exit_value(&mut sched, &runner, 200);
    assert!(
        matches!(value, EtfTerm::SmallInteger(42)),
        "arith:add/2 loaded from the host-served bytes must return 42, got {value:?}"
    );
}

/// The `'$gen_call'` `all_loaded` leg retains the exact inbound reply tag
/// through the selected send authority, returning the live registry as
/// `[{Module, Filename}]`.
#[test]
fn gen_call_all_loaded_returns_live_modules_over_reply_gen_call() {
    let rt = runtime();
    let mut sched =
        common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(GEN_CALL_NODE));

    let (supervised, inbound) = SupervisedCodeHost::new();
    let supervisor_pid = sched
        .admit_root_rust_host(
            supervised,
            RootRustHostConfig::new(SpawnOpts::default(), "code-server-gen-call"),
        )
        .expect("test process capacity");

    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("arith"))
        .expect("parse all-loaded module");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower all-loaded module");
    sched
        .activate_portable_module(Arc::new(module))
        .expect("publish all-loaded current module");

    SupervisedCodeHost::start(
        supervisor_pid.clone(),
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            // The read-only host does not need an authoritative scheduler query.
            query_tx: None,
        },
        Vec::new(),
        Arc::clone(&sched.arc_environment().code_server),
        rt.handle(),
    );
    let _ = sched.run_one();

    let server_pid =
        match sched
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("code_server"), 0, 0))
        {
            Some(RegName::Pid(p)) => p,
            other => panic!("code_server must resolve, got {other:?}"),
        };

    let caller_pid = sched.test_admit_resident(SpawnOpts::default());

    // {'$gen_call', {CallerPid, Mref}, all_loaded} -- the bare-atom request.
    let mref = ErlRef::new(caller_pid.node_atom(), caller_pid.creation(), &[9, 0, 0])
        .expect("3-word ref in the active caller incarnation");
    let envelope = EtfTerm::Tuple(vec![
        atom_term("$gen_call"),
        EtfTerm::Tuple(vec![
            EtfTerm::Pid(caller_pid.to_erly()),
            EtfTerm::Reference(mref.clone()),
        ]),
        atom_term("all_loaded"),
    ]);
    assert!(
        send_message(&mut sched, &server_pid, envelope),
        "gen_call must enqueue into code_server's mailbox"
    );

    let _ = sched.run_one();
    let reply_term = poll_for_reply(&mut sched, &caller_pid, 200);

    // The reply is {Mref, Modules}, using the caller's bare-Mref tag.
    let EtfTerm::Tuple(pair) = &reply_term else {
        panic!("reply must be a 2-tuple {{Tag, Reply}}, got {reply_term:?}");
    };
    assert_eq!(pair.len(), 2, "reply tuple arity: {pair:?}");
    match &pair[0] {
        EtfTerm::Reference(r) => assert_eq!(r, &mref, "reply tag must be the caller's Mref"),
        other => panic!("reply tag must be the bare Mref, got {other:?}"),
    }
    // Current and canonical preloaded rows all remain visible.
    let EtfTerm::List { elements, tail } = &pair[1] else {
        panic!("all_loaded reply must be a list, got {:?}", pair[1]);
    };
    let environment = sched.arc_environment();
    let registry = environment.code_server.lock().expect("code registry");
    let mut expected_modules: std::collections::BTreeSet<_> = registry
        .iter()
        .filter(|(_, entry)| entry.current_module().is_some())
        .map(|(module, _)| module.clone())
        .collect();
    expected_modules.extend(registry.preloaded_names().cloned());
    // This fixture activates arith and the canonical native-entry stubs without
    // filesystem filenames. Their live metadata therefore uses preloaded.
    for module in &expected_modules {
        assert!(
            registry.source_path(module).is_none()
                || matches!(registry.source_path(module), Some(dreamvm_code_server::LoadedFilename::Atom(name))
                if name == "preloaded"),
            "fixture filename metadata for {module}"
        );
    }
    drop(registry);
    drop(environment);
    assert_eq!(
        elements.len(),
        expected_modules.len(),
        "current and preloaded modules"
    );
    let find_row = |name: &Atom| {
        elements
            .iter()
            .find_map(|value| match value {
                EtfTerm::Tuple(fields)
                    if fields.len() == 2
                        && matches!(&fields[0], EtfTerm::Atom(module) if module == name) =>
                {
                    Some(fields)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing all_loaded module {name}"))
    };
    let _ = find_row(&atom("arith"));
    for module in &expected_modules {
        assert_eq!(
            find_row(module)[1],
            atom_term("preloaded"),
            "live fixture filename"
        );
    }
    assert!(
        matches!(tail.as_ref(), EtfTerm::Nil),
        "proper live module list"
    );

    // A filename can be an arbitrary proper list, including a native resource.
    // Admit it in this VM, then require the live query to retain the same
    // resource instance rather than export and rebuild the filename through ETF.
    let drops = Arc::new(AtomicUsize::new(0));
    let identity = Arc::new(());
    let resource = dreamvm_resources::Resource::new_unregistered(FilenameResource {
        identity: Arc::clone(&identity),
        drops: Arc::clone(&drops),
    });
    let filename_source = dreamvm_node_substrate::SelectedHostSendSource::from_typed(vec![(
        atom("filename_resource"),
        resource.clone(),
    )]);
    assert!(
        sched
            .host_op_sender()
            .send_selected_host_source(
                server_pid.clone(),
                dreamvm_node_substrate::SendDest::LocalPid(caller_pid.clone()),
                filename_source,
            )
            .is_ok(),
        "admit resource filename through the same VM"
    );
    let filename = poll_for_owned_reply(&mut sched, &caller_pid, 200);
    sched
        .arc_environment()
        .code_server
        .lock()
        .expect("code registry")
        .set_loaded_filename(
            &atom("arith"),
            dreamvm_code_server::LoadedFilename::Term(filename.clone()),
        )
        .expect("current filename metadata");
    assert!(
        send_message(
            &mut sched,
            &server_pid,
            EtfTerm::Tuple(vec![
                atom_term("$gen_call"),
                EtfTerm::Tuple(vec![
                    EtfTerm::Pid(caller_pid.to_erly()),
                    EtfTerm::Reference(mref.clone())
                ]),
                atom_term("all_loaded"),
            ])
        ),
        "query the live resource filename"
    );
    let reply = poll_for_owned_reply(&mut sched, &caller_pid, 200);
    let root = dreamvm_term::OwnedTermRolePath::root();
    let tag: dreamvm_term::Ref = decode_owned(select_owned_role(
        &reply,
        root.tuple_field(0).expect("reply tag path"),
    ));
    assert_eq!(tag.to_erly(), mref, "retain the exact caller reference");
    let mut cursor = root.tuple_field(1).expect("module list path");
    let mut modules = Vec::new();
    let mut resource_filename = None;
    for _ in 0..expected_modules.len() {
        let row = cursor.cons_head().expect("module row path");
        let module: Atom = decode_owned(select_owned_role(
            &reply,
            row.tuple_field(0).expect("module name path"),
        ));
        let name = select_owned_role(&reply, row.tuple_field(1).expect("filename path"));
        if module == atom("arith") {
            assert!(resource_filename.replace(name).is_none(), "one arith row");
        } else {
            assert!(
                expected_modules.contains(&module),
                "canonical current or preloaded module"
            );
            assert_eq!(decode_owned::<Atom>(name), atom("preloaded"));
        }
        modules.push(module);
        cursor = cursor.cons_tail().expect("next module row path");
    }
    assert!(
        decode_owned::<Vec<Atom>>(select_owned_role(&reply, cursor)).is_empty(),
        "proper list with no omitted rows"
    );
    modules.sort();
    let expected_modules: Vec<_> = expected_modules.into_iter().collect();
    assert_eq!(
        modules, expected_modules,
        "all live module rows are retained"
    );
    let filename_reply = resource_filename.expect("arith resource filename");
    let filename_root = dreamvm_term::OwnedTermRolePath::root();
    let head = filename_root.cons_head().expect("filename head path");
    let marker: Atom = decode_owned(select_owned_role(
        &filename_reply,
        head.tuple_field(0).expect("filename marker path"),
    ));
    assert_eq!(marker, atom("filename_resource"));
    let observed_resource: dreamvm_resources::Resource<FilenameResource> =
        decode_owned(select_owned_role(
            &filename_reply,
            head.tuple_field(1).expect("filename resource path"),
        ));
    let extra_field = filename_reply
        .clone()
        .select_same_backing_roles(
            vec![head.tuple_field(2).expect("extra tuple field path")].into_boxed_slice(),
        )
        .expect_err("filename tuple has exactly two fields");
    assert_eq!(
        extra_field.rejection,
        dreamvm_term::OwnedTermRoleSelectionRejection::InvalidPath
    );
    drop(extra_field);
    assert!(
        decode_owned::<Vec<Atom>>(select_owned_role(
            &filename_reply,
            filename_root.cons_tail().expect("filename tail path")
        ))
        .is_empty(),
        "singleton proper filename list"
    );
    assert!(
        observed_resource
            .with_value(|probe| Arc::ptr_eq(&probe.identity, &identity))
            .expect("resource remains open"),
        "the reply preserves resource identity"
    );
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(observed_resource);
    drop(filename_reply);
    drop(reply);
    drop(filename);
    drop(resource);
    drop(sched);
    drop(rt);
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "all filename owners retire exactly once"
    );
}

/// Poll `run_one` until the caller's mailbox holds a message, returning it.
fn poll_for_reply(sched: &mut Scheduler, caller: &Pid, tries: usize) -> EtfTerm {
    dreamvm_etf::owned_to_etf(poll_for_owned_reply(sched, caller, tries))
        .expect("project reply ETF")
}

fn poll_for_owned_reply(
    sched: &mut Scheduler,
    caller: &Pid,
    tries: usize,
) -> dreamvm_term::OwnedTerm {
    for _ in 0..tries {
        let _ = sched.run_one();
        match sched.test_take_mailbox_message(caller) {
            Ok(Some(message)) => {
                return message;
            }
            Ok(None)
            | Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(error) => panic!("caller mailbox remains available: {error:?}"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("code_server reply never reached the caller's mailbox within {tries} slots");
}

/// Run scheduler slots until the given pid exits normally, returning its
/// top-level return value.
fn run_for_exit_value(sched: &mut Scheduler, pid: &dreamvm_term::Pid, tries: usize) -> EtfTerm {
    for _ in 0..tries {
        match sched.run_one() {
            RunResult::Exited(exited, _, value) if &exited == pid => {
                return dreamvm_etf::owned_to_etf(value).expect("project runner ETF");
            }
            RunResult::Exception(exc_pid, err) if &exc_pid == pid => {
                panic!("runner {pid:?} raised an exception: {err:?}");
            }
            _ => {}
        }
    }
    panic!("runner process never exited within {tries} slots");
}

/// Publish an exact classified request through the admitted host's real ingress.
fn send_message(sched: &mut Scheduler, server: &Pid, message: EtfTerm) -> bool {
    let source = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
        &message,
        sched.vm_identity_domain(),
    )
    .expect("classify request source");
    sched
        .host_op_sender()
        .send_selected_host_source(
            server.clone(),
            dreamvm_node_substrate::SendDest::LocalPid(server.clone()),
            source,
        )
        .is_ok()
}

struct FilenameResource {
    identity: Arc<()>,
    drops: Arc<AtomicUsize>,
}

impl Drop for FilenameResource {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

fn decode_owned<T: dreamvm_nif::Decode>(source: dreamvm_term::OwnedTerm) -> T {
    let mut session = dreamvm_nif::OwnedDecodeSession::<T>::new(source);
    loop {
        session = match session.resume(256) {
            dreamvm_nif::OwnedDecodeProgress::Pending { session, .. } => session,
            dreamvm_nif::OwnedDecodeProgress::NeedCapacity {
                session,
                request: dreamvm_nif::OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session
                .reserve_cursor_capacity(required)
                .unwrap_or_else(|failure| failure.session),
            dreamvm_nif::OwnedDecodeProgress::NeedCapacity { session, .. } => session,
            dreamvm_nif::OwnedDecodeProgress::Ready { value, .. } => return value,
            dreamvm_nif::OwnedDecodeProgress::Failed {
                source, rejection, ..
            } => {
                // Keep the exact rejected owner alive while reporting its
                // typed failure; normal unwinding retires it outside any lease.
                let _source = source;
                panic!(
                    "decode {} rejected: {rejection:?}",
                    std::any::type_name::<T>()
                );
            }
        };
    }
}

fn select_owned_role(
    source: &dreamvm_term::OwnedTerm,
    path: dreamvm_term::OwnedTermRolePath,
) -> dreamvm_term::OwnedTerm {
    source
        .clone()
        .select_same_backing_roles(vec![path].into_boxed_slice())
        .expect("exact reply role")
        .into_roles()
        .pop()
        .expect("one reply role")
}
