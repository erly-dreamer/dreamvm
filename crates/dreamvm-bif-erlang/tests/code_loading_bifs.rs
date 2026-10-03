//! Code-loading calls through the selected scheduler and pinned OTP wrappers.

use dreamvm_bif_erlang::{BifTable, ProcessBifKind, ProcessBifTable};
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
fn selected_owned_unary(
    harness: &Harness,
    function: &str,
    value: dreamvm_term::OwnedTerm,
) -> dreamvm_test_harness::CallResult {
    harness.run_scheduled(
        "fun_call_test",
        "apply_one",
        &[
            dreamvm_term::OwnedTerm::portable_atom(Atom::known("erlang")),
            dreamvm_term::OwnedTerm::portable_atom(
                Atom::from_utf8(function.as_bytes()).expect("function atom"),
            ),
            value,
        ],
    )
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
fn prepare_loading_2_is_in_registry() {
    let table = ProcessBifTable::new();
    let index = table
        .lookup("erlang", "prepare_loading", 2)
        .expect("selected provider");
    assert_eq!(table.kind(index), Some(ProcessBifKind::SelectedTable));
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
    for (function, arity) in [("prepare_loading", 2), ("has_prepared_code_on_load", 1)] {
        assert!(table.lookup("erlang", function, arity).is_some());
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
    let harness = new_harness();
    let reference = selected_call(&harness, "make_ref", &[]).expect_ok();
    let exception =
        selected_owned_unary(&harness, "has_prepared_code_on_load", reference).expect_exception();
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
    let harness = new_harness();
    let handle = selected_call(
        &harness,
        "prepare_loading",
        &[atom_term(name), Term::Binary(bytes)],
    )
    .expect_ok();
    handle
        .clone()
        .visit_consuming(&mut ReferenceVisitor)
        .unwrap_or_else(|_| panic!("visit prepared reference"));
    selected_owned_unary(&harness, "has_prepared_code_on_load", handle)
        .expect_value(atom_term(if expected_on_load { "true" } else { "false" }));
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
