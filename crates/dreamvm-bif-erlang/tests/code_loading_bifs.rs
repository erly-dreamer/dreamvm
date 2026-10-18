//! Code-loading calls through the selected scheduler and pinned OTP wrappers.

use dreamvm_bif_erlang::BifTable;
use dreamvm_test_harness::Harness;
use erly_etf::Term;
use erly_symbols::Atom;
use std::path::{Path, PathBuf};
use std::process::Command;

fn new_harness() -> Harness {
    let mut harness = Harness::new();
    harness
        .load_fixture("fun_call_test")
        .expect("load real apply wrapper");
    harness
}
fn selected_call(
    harness: &Harness,
    function: &str,
    args: &[Term],
) -> dreamvm_test_harness::CallResult {
    harness.call(
        "fun_call_test",
        "apply_local",
        &[
            Term::Export(erly_etf::Export {
                module: "erlang".parse().expect("module atom"),
                function: function.parse().expect("function atom"),
                arity: u8::try_from(args.len()).expect("BIF arity"),
            }),
            Term::List {
                elements: args.to_vec(),
                tail: Box::new(Term::Nil),
            },
        ],
    )
}
fn persistent_scheduler() -> dreamvm_sched::Scheduler {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    let mut scheduler =
        dreamvm_sched::Scheduler::new(dreamvm_atom_table::AtomTable::default(), table)
            .expect("qualified test VM clock");
    for fixture in ["otp/erlang", "otp/erts_internal", "fun_call_test"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
            .expect("parse actual selected call wrapper");
        let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
            .expect("lower actual selected call wrapper");
        scheduler
            .activate_portable_module(std::sync::Arc::new(module))
            .expect("activate exact call wrapper");
    }
    scheduler
}

fn persistent_call(
    scheduler: &mut dreamvm_sched::Scheduler,
    function: &str,
    args: &[Term],
) -> dreamvm_term::OwnedTerm {
    let apply = scheduler.atom_table().intern("apply_local").unwrap();
    let entry = scheduler
        .prepare_selected_direct_entry(
            apply,
            &[
                Term::Export(erly_etf::Export {
                    module: Atom::known("erlang"),
                    function: Atom::from_utf8(function.as_bytes()).unwrap(),
                    arity: u8::try_from(args.len()).unwrap(),
                }),
                Term::List {
                    elements: args.to_vec(),
                    tail: Box::new(Term::Nil),
                },
            ],
        )
        .expect("prepare exact call arguments");
    let name = scheduler.atom_table().intern("fun_call_test").unwrap();
    let module = scheduler.acquire_current_dispatch_module(&name).unwrap();
    let pid = scheduler
        .try_spawn_activated_module(module, entry, dreamvm_sched::SpawnOpts::default())
        .expect("admit real call wrapper");
    scheduler.run_entry(&pid).expect("selected call completes")
}

#[allow(
    clippy::result_large_err,
    reason = "the real VM error is returned intact for exception assertions"
)]
fn persistent_owned_unary(
    scheduler: &mut dreamvm_sched::Scheduler,
    function: &str,
    value: dreamvm_term::OwnedTerm,
) -> Result<dreamvm_term::OwnedTerm, dreamvm_sched::SchedulerEntryError> {
    let apply = scheduler.atom_table().intern("apply_one").unwrap();
    let name = scheduler.atom_table().intern("fun_call_test").unwrap();
    let module = scheduler.acquire_current_dispatch_module(&name).unwrap();
    let entry = dreamvm_sched::EntryPoint {
        function: apply,
        args: vec![
            dreamvm_term::OwnedTerm::portable_atom(Atom::known("erlang")),
            dreamvm_term::OwnedTerm::portable_atom(Atom::from_utf8(function.as_bytes()).unwrap()),
            value,
        ],
    };
    let pid = scheduler
        .try_spawn_activated_module(module, entry, dreamvm_sched::SpawnOpts::default())
        .expect("admit same-VM owned call arguments");
    scheduler.run_entry(&pid)
}

fn atom_term(name: &str) -> Term {
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}
fn assert_badarg(harness: &Harness, function: &str, args: &[Term]) {
    let exception = selected_call(harness, function, args).expect_exception();
    let (class, _, reason, _) = exception.into_parts();
    assert_eq!(class, dreamvm_error::Class::Error);
    assert_eq!(
        dreamvm_etf::owned_to_etf(reason).expect("project reason"),
        atom_term("badarg")
    );
}

fn erlc_path() -> Option<PathBuf> {
    dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()
}

fn compile_to_beam(erlc: &Path, dir: &Path, name: &str, src: &str) -> Vec<u8> {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {name}");
    std::fs::read(dir.join(format!("{name}.beam"))).expect("read .beam")
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-code-loading-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

#[test]
fn internal_prepare_loading_2_is_in_registry() {
    let table = BifTable::new();
    assert!(
        table
            .lookup("erts_internal", "prepare_loading", 2)
            .is_some()
    );
}
#[test]
fn has_prepared_code_on_load_1_is_in_registry() {
    let table = BifTable::new();
    assert!(
        table
            .lookup("erlang", "has_prepared_code_on_load", 1)
            .is_some()
    );
}
#[test]
fn prepare_loading_and_has_on_load_are_in_bif_table() {
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    for (module, function, arity) in [
        ("erts_internal", "prepare_loading", 2),
        ("erlang", "has_prepared_code_on_load", 1),
    ] {
        assert!(table.lookup(module, function, arity).is_some());
    }
}
#[test]
fn prepare_loading_badarg_on_non_atom_module() {
    assert_badarg(
        &new_harness(),
        "prepare_loading",
        &[
            Term::SmallInteger(42),
            Term::Binary(vec![0x46, 0x4f, 0x52, 0x31]),
        ],
    );
}
#[test]
fn prepare_loading_badarg_on_non_binary_beam() {
    assert_badarg(
        &new_harness(),
        "prepare_loading",
        &[atom_term("foo"), Term::SmallInteger(42)],
    );
}
#[test]
fn prepare_loading_returns_error_badfile_on_garbage_binary() {
    selected_call(
        &new_harness(),
        "prepare_loading",
        &[atom_term("foo"), Term::Binary(vec![0xde, 0xad, 0xbe, 0xef])],
    )
    .expect_value(Term::Tuple(vec![atom_term("error"), atom_term("badfile")]));
}
#[test]
fn has_prepared_code_on_load_badarg_on_non_tuple() {
    assert_badarg(
        &new_harness(),
        "has_prepared_code_on_load",
        &[atom_term("not_a_handle")],
    );
}
#[test]
fn has_prepared_code_on_load_badarg_on_a_non_reference() {
    assert_badarg(
        &new_harness(),
        "has_prepared_code_on_load",
        &[Term::Tuple(vec![
            atom_term("$dream_prepared_code"),
            atom_term("foo"),
            Term::Binary(vec![]),
        ])],
    );
}
#[test]
fn has_prepared_code_on_load_badarg_on_an_unknown_reference() {
    let mut scheduler = persistent_scheduler();
    let reference = persistent_call(&mut scheduler, "make_ref", &[]);
    let Err(dreamvm_sched::SchedulerEntryError::Interpreter(
        dreamvm_sched::InterpError::OwnedUncaughtException(exception),
    )) = persistent_owned_unary(&mut scheduler, "has_prepared_code_on_load", reference)
    else {
        panic!("unknown same-VM reference must raise badarg");
    };
    let (class, _, reason, _) = exception.into_parts();
    assert_eq!(class, dreamvm_error::Class::Error);
    assert_eq!(
        dreamvm_etf::owned_to_etf(reason).expect("project reason"),
        atom_term("badarg")
    );
}

struct ReferenceVisitor;
impl dreamvm_term::OwnedTermVisitor for ReferenceVisitor {
    type Error = core::convert::Infallible;
    fn visit(&mut self, event: dreamvm_term::OwnedTermVisitEvent) -> Result<(), Self::Error> {
        assert!(
            matches!(event, dreamvm_term::OwnedTermVisitEvent::Reference(_)),
            "prepared code must be a reference"
        );
        Ok(())
    }
}

fn prepare_and_check(name: &str, source: &str, expected_on_load: bool) {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: reference OTP erlc is unavailable");
        return;
    };
    let dir = unique_tmpdir(name);
    let bytes = compile_to_beam(&erlc, &dir, name, source);
    let mut scheduler = persistent_scheduler();
    let handle = persistent_call(
        &mut scheduler,
        "prepare_loading",
        &[atom_term(name), Term::Binary(bytes)],
    );
    handle
        .clone()
        .visit_consuming(&mut ReferenceVisitor)
        .unwrap_or_else(|_| panic!("visit prepared reference"));
    let result = persistent_owned_unary(&mut scheduler, "has_prepared_code_on_load", handle)
        .expect("same-VM prepared handle remains valid");
    assert_eq!(
        dreamvm_etf::owned_to_etf(result).expect("project on-load flag"),
        atom_term(if expected_on_load { "true" } else { "false" })
    );
    let _ = std::fs::remove_dir_all(dir);
}
#[test]
fn prepare_loading_on_valid_beam_returns_a_reference() {
    prepare_and_check(
        "pl_test_mod",
        "-module(pl_test_mod).\n-export([run/0]).\nrun()->ok.\n",
        false,
    );
}
#[test]
fn has_prepared_code_on_load_false_for_plain_module() {
    prepare_and_check(
        "no_on_load_mod",
        "-module(no_on_load_mod).\n-export([run/0]).\nrun()->ok.\n",
        false,
    );
}
#[test]
fn has_prepared_code_on_load_true_for_on_load_module() {
    prepare_and_check(
        "with_on_load_mod",
        "-module(with_on_load_mod).\n-export([run/0]).\n-on_load(my_on_load/0).\nmy_on_load()->ok.\nrun()->ok.\n",
        true,
    );
}
