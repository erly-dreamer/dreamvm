//! Source laws for the selected boot executor's owned terminal boundary.

use std::fs;
use std::path::{Path, PathBuf};

use dreamvm_sched::BootExecError;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

fn source(path: &str) -> String {
    fs::read_to_string(workspace_root().join(path)).expect("guard source must be readable")
}

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body_start..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=body_start + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

fn cfg_item<'source>(source: &'source str, cfg: &str, marker: &str) -> &'source str {
    let cfg_start = source
        .find(cfg)
        .unwrap_or_else(|| panic!("missing cfg: {cfg}"));
    rust_item(&source[cfg_start..], marker)
}

fn assert_ordered(source: &str, needles: &[&str]) {
    let mut cursor = 0usize;
    for needle in needles {
        let offset = source[cursor..]
            .find(needle)
            .unwrap_or_else(|| panic!("missing ordered source law: {needle}"));
        cursor += offset + needle.len();
    }
}

#[test]
fn selected_seed_uses_the_term_domain_facade_and_owned_table_transaction() {
    let boot = source("crates/dreamvm-sched/src/controllers/boot_executor.rs");
    let selected = cfg_item(
        &boot,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n#[doc(hidden)]\npub fn ensure_prim_loader_config(",
        "pub fn ensure_prim_loader_config(",
    );
    for required in [
        ".build_prim_loader_persistent_term_seed(&key, &efile, &undefined)",
        "let (key, value) = seed.into_parts()",
        ".persistent_term_table()",
        ".put_if_changed(key, value)",
        "let (key, value, rejection) = failure.into_parts()",
        "retire_selected_prim_loader_seed_owner(key)",
        "retire_selected_prim_loader_seed_owner(value)",
        "BootExecError::PrimLoaderConfigUnavailable",
    ] {
        assert!(selected.contains(required), "selected seed lost {required}");
    }
    for forbidden in ["Term::tuple", "OwnedTerm::from_raw", ".borrow()"] {
        assert!(
            !selected.contains(forbidden),
            "selected seed regained legacy construction: {forbidden}"
        );
    }

    let legacy = cfg_item(
        &boot,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n#[doc(hidden)]\npub fn ensure_prim_loader_config(",
        "pub fn ensure_prim_loader_config(",
    );
    assert!(legacy.contains("Term::tuple"));
    assert!(legacy.contains(".put_if_changed(key, value)"));

    let selected_table = source("crates/dreamvm-persistent-term/src/selected_store.rs");
    let selected_put = rust_item(&selected_table, "pub fn put_if_changed(");
    assert_ordered(
        selected_put,
        &[
            "let mut current = self.write()",
            "current.put_if_changed(key, value)?",
            "ResidentPersistentTermPutNewOutcome::Inserted =>",
            "*current = mutation",
            "ResidentPersistentTermPutNewOutcome::AlreadyPresentSame =>",
            "debug_assert!(mutation.into_version().is_none())",
            "Ok(false)",
        ],
    );
    assert_eq!(selected_put.matches("*current =").count(), 1);

    let lower = source("crates/dreamvm-term/src/execution_word/persistent_term_store.rs");
    let lower_put = rust_item(&lower, "pub fn put_if_changed(");
    let equal_start = lower_put.find("Ok(Some(true)) =>").unwrap();
    let changed_start = lower_put.find("Ok(Some(false) | None) =>").unwrap();
    let failure_start = lower_put.find("Err(rejection) =>").unwrap();
    assert_ordered(
        lower_put,
        &[
            "persistent_term_value_equals(&key, &value)",
            "Ok(Some(true)) =>",
            "version: None",
            "ResidentPersistentTermPutNewOutcome::AlreadyPresentSame",
            "Ok(Some(false) | None) =>",
            "persistent_term_put(key, value)",
            "version: Some(Self { store })",
            "ResidentPersistentTermPutNewOutcome::Inserted",
        ],
    );
    assert!(!lower_put[equal_start..changed_start].contains("persistent_term_put"));
    assert!(lower_put[changed_start..failure_start].contains("persistent_term_put"));
    assert_eq!(
        lower_put.matches("persistent_term_put(key, value)").count(),
        1
    );

    let default_table = source("crates/dreamvm-persistent-term/src/store.rs");
    let default_put = rust_item(&default_table, "pub fn put_if_changed(");
    assert_ordered(
        default_put,
        &[
            ".write()",
            "Entry::Vacant(entry) =>",
            "entry.insert(value)",
            "Entry::Occupied(mut entry) if entry.get() != &value =>",
            "entry.insert(value)",
            "Entry::Occupied(_) => false",
        ],
    );
}

#[test]
fn every_boot_owner_calls_the_shared_seed_before_fallible_preparation() {
    let boot = source("crates/dreamvm-sched/src/controllers/boot_executor.rs");
    let start = rust_item(&boot, "fn start_boot_driver(");
    let ensure = start
        .find("ensure_prim_loader_config(scheduler)?")
        .expect("BootExecutor must ensure the loader seed");
    let paths = start
        .find("apply_path_directives(")
        .expect("boot path preparation remains present");
    assert!(ensure < paths);

    let host = source("crates/dreamvm-host-runtime/src/embed.rs");
    let applications = rust_item(&host, "fn boot_applications(");
    let empty = applications
        .find("if applications.is_empty()")
        .expect("empty Minimal boot remains explicit");
    let ensure = applications
        .find("ensure_prim_loader_config(scheduler)")
        .expect("host boot must call the shared seed authority");
    let logger = applications
        .find("scheduler.remove_synthetic_otp_logger_ets()")
        .expect("host boot must retain its first abort-observable mutation");
    let kernel = applications
        .find("kernel_app_keys_from_code_path(")
        .expect("kernel descriptor preparation remains present");
    assert!(empty < ensure && ensure < logger && logger < kernel);
    assert!(!applications.contains("Term::tuple"));
    assert!(!host.contains("fn seed_prim_loader_config("));

    let cli = source("crates/dreamvm-cli/src/daemon_cmd.rs");
    let run = rust_item(&cli, "async fn run_node(");
    let configure = run
        .find("configure_code_path(")
        .expect("CLI code path preparation remains present");
    let ensure = run
        .find("dreamvm_sched::ensure_prim_loader_config(&scheduler)")
        .expect("CLI must call the shared seed authority");
    let init = run
        .find("configure_init_args(")
        .expect("CLI init preparation remains present");
    assert!(configure < ensure && ensure < init);
    assert!(!cli.contains("fn seed_prim_loader_config("));
}

#[test]
fn selected_terminal_decodes_owned_results_without_raw_term_projection() {
    let boot = source("crates/dreamvm-sched/src/controllers/boot_executor.rs");
    let drive = rust_item(&boot, "fn drive_until_exit(");
    assert!(drive.contains("crate::SchedulerExitReason::Normal"));
    assert!(drive.contains("crate::SchedulerExitReason::Abnormal"));
    assert!(drive.contains("InterpError::OwnedUncaughtException"));
    assert!(drive.contains("exc.reason().clone()"));

    let decode = cfg_item(
        &boot,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nfn boot_failed_to_error(",
        "fn boot_failed_to_error(",
    );
    assert!(decode.contains("unpack_owned_boot_failed"));
    assert!(decode.contains("reason: reason.clone()"));
    assert!(!decode.contains("OwnedTerm::from_raw"));

    let role = rust_item(&boot, "fn owned_tuple_role(");
    assert!(role.contains("OwnedTermRolePath::root()"));
    assert!(role.contains(".tuple_field(index)"));
    assert!(role.contains("select_same_backing_roles"));
}

#[test]
fn selected_seed_failure_has_a_typed_boot_diagnostic() {
    let boot = source("crates/dreamvm-sched/src/controllers/boot_executor.rs");
    let selected = cfg_item(
        &boot,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n#[doc(hidden)]\npub fn ensure_prim_loader_config(",
        "pub fn ensure_prim_loader_config(",
    );
    assert_ordered(
        selected,
        &[
            "let (key, value, rejection) = failure.into_parts()",
            "retire_selected_prim_loader_seed_owner(key)",
            "| retire_selected_prim_loader_seed_owner(value)",
            "BootExecError::PrimLoaderConfigUnavailable",
        ],
    );
    assert!(!selected.contains("|| retire_selected_prim_loader_seed_owner(value)"));

    let retire = rust_item(&boot, "fn retire_selected_prim_loader_seed_owner(");
    assert_ordered(
        retire,
        &[
            "catch_unwind(std::panic::AssertUnwindSafe(|| drop(owner)))",
            "catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))",
            "std::mem::forget(incident)",
        ],
    );

    let error = BootExecError::PrimLoaderConfigUnavailable {
        reason: "allocation refused".to_string(),
    };
    assert_eq!(
        error.to_string(),
        "boot script: erl_prim_loader persistent config is unavailable: allocation refused"
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_concurrent_canonical_seed_writers_publish_once() {
    use std::sync::{Arc, Barrier, mpsc};

    use dreamvm_persistent_term::PersistentTermTable;
    use dreamvm_term::{VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry};
    use erly_symbols::Atom;

    let vm = VmIdentityDomain::new();
    let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
    let (_term_owner, lease) = runtime_owner
        .claim_term_domain_owner()
        .expect("one test VM claims one term domain");
    let key = atom_registry::intern_atom(&Atom::known("erl_prim_loader"));
    let efile = atom_registry::intern_atom(&Atom::known("efile"));
    let undefined = atom_registry::intern_atom(&Atom::known("undefined"));
    let build_seed = || {
        lease
            .build_prim_loader_persistent_term_seed(&key, &efile, &undefined)
            .expect("canonical boot seed")
            .into_parts()
    };
    let first = build_seed();
    let second = build_seed();
    let expected = build_seed();
    let table = Arc::new(PersistentTermTable::new_in_domain(vm));
    let start = Arc::new(Barrier::new(3));
    let (sender, receiver) = mpsc::channel();
    let mut writers = Vec::new();

    for (candidate_key, candidate_value) in [first, second] {
        let table = Arc::clone(&table);
        let start = Arc::clone(&start);
        let sender = sender.clone();
        writers.push(std::thread::spawn(move || {
            start.wait();
            sender
                .send(table.put_if_changed(candidate_key, candidate_value))
                .expect("test receiver remains live");
        }));
    }
    start.wait();
    let first_outcome = receiver.recv().unwrap().unwrap();
    let second_outcome = receiver.recv().unwrap().unwrap();
    for writer in writers {
        writer.join().expect("seed writer panicked");
    }

    assert_ne!(
        first_outcome, second_outcome,
        "exactly one identical candidate publishes"
    );
    assert_eq!(table.info().unwrap().0, 1);
    let (expected_key, expected_value) = expected;
    let found = table.lookup(expected_key).unwrap().unwrap();
    assert_eq!(
        dreamvm_etf::owned_to_etf(found).unwrap(),
        dreamvm_etf::owned_to_etf(expected_value).unwrap(),
        "the single published value remains the canonical boot tuple"
    );
}
