//! Scheduler behavior for whole-file and directory BIF registrations.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use dreamvm_bif_file::{BIF_REGISTRY, BifEntry};
use dreamvm_error::NativeOutcome;
use dreamvm_resources::async_bif;
use dreamvm_term::{Pid, Term};
use erly_symbols::Atom;
use tempfile::TempDir;

fn lookup(module: &str, function: &str, arity: u32) -> &'static BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|entry| entry.module == module && entry.function == function && entry.arity == arity)
        .unwrap_or_else(|| panic!("{module}:{function}/{arity} is registered"))
}

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("test atom"))
}

fn binary(bytes: &[u8]) -> Term {
    Term::binary(bytes.to_vec())
}

fn list(items: impl IntoIterator<Item = Term>) -> Term {
    items
        .into_iter()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

fn test_pid() -> Pid {
    let node = Atom::from_utf8(b"nonode@nohost").expect("test node");
    Pid::external(erly_symbols::Pid::new(node, 7, 0, 0))
}

fn call_attributed(entry: &BifEntry, args: &[Term]) -> NativeOutcome {
    async_bif::set_current_pid(test_pid());
    let outcome = (entry.func)(args);
    async_bif::clear_current_pid();
    outcome
}

fn expect_trap(outcome: NativeOutcome) -> Term {
    let NativeOutcome::Trap(mut trap) = outcome else {
        panic!("attributed whole-file operation must trap");
    };
    let waker = std::task::Waker::noop();
    let mut context = Context::from_waker(waker);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match trap.as_mut().poll(&mut context) {
            Poll::Ready(result) => return result.expect("whole-file trap completes"),
            Poll::Pending if Instant::now() < deadline => std::thread::yield_now(),
            Poll::Pending => panic!("whole-file trap did not complete"),
        }
    }
}

fn path_term(path: &std::path::Path) -> Term {
    binary(path.as_os_str().as_encoded_bytes())
}

#[test]
fn registered_whole_file_reads_writes_and_list_dir_all_trap() {
    let runtime = tokio::runtime::Runtime::new().expect("test Tokio runtime");
    let _entered = runtime.enter();
    let dir = TempDir::new().expect("temporary directory");
    let source = dir.path().join("source.bin");
    std::fs::write(&source, b"source").expect("write source");

    for module in ["prim_file", "erl_prim_loader"] {
        let reply = expect_trap(call_attributed(
            lookup(module, "read_file", 1),
            &[path_term(&source)],
        ));
        assert_eq!(reply, Term::tuple(vec![atom("ok"), binary(b"source")]));
    }

    let listed = expect_trap(call_attributed(
        lookup("prim_file", "list_dir_all", 1),
        &[path_term(dir.path())],
    ));
    assert!(
        matches!(listed.view(), dreamvm_term::ReprView::Tuple(fields)
            if fields.first() == Some(&atom("ok")))
    );

    for (module, arity) in [("file", 2), ("file", 3), ("prim_file", 2), ("prim_file", 3)] {
        let target = dir.path().join(format!("{module}-{arity}.bin"));
        let mut args = vec![path_term(&target), binary(b"written")];
        if arity == 3 {
            args.push(list([]));
        }
        assert_eq!(
            expect_trap(call_attributed(lookup(module, "write_file", arity), &args)),
            atom("ok"),
            "{module}:write_file/{arity}"
        );
        assert_eq!(
            std::fs::read(target).expect("read written target"),
            b"written"
        );
    }
}

#[test]
fn write_validation_and_open_error_precedence_survive_worker_admission() {
    let runtime = tokio::runtime::Runtime::new().expect("test Tokio runtime");
    let _entered = runtime.enter();
    let dir = TempDir::new().expect("temporary directory");
    let invalid_iodata = Term::int(256);

    let public_target = dir.path().join("public-invalid.bin");
    let public = call_attributed(
        lookup("file", "write_file", 2),
        &[path_term(&public_target), invalid_iodata.clone()],
    );
    let NativeOutcome::Return(public) = public else {
        panic!("file:write_file/2 validates iodata before worker admission");
    };
    assert_eq!(public, Term::tuple(vec![atom("error"), atom("badarg")]));
    assert!(!public_target.exists());

    let prim_target = dir.path().join("prim-invalid.bin");
    let prim = expect_trap(call_attributed(
        lookup("prim_file", "write_file", 2),
        &[path_term(&prim_target), invalid_iodata.clone()],
    ));
    assert_eq!(prim, Term::tuple(vec![atom("error"), atom("badarg")]));
    assert!(
        prim_target.exists(),
        "prim_file opens and creates before reporting malformed iodata"
    );

    let missing_parent = dir.path().join("missing").join("target.bin");
    let missing = expect_trap(call_attributed(
        lookup("prim_file", "write_file", 3),
        &[
            path_term(&missing_parent),
            invalid_iodata,
            list([atom("append")]),
        ],
    ));
    assert_eq!(
        missing,
        Term::tuple(vec![atom("error"), atom("enoent")]),
        "host open errors win over malformed iodata for prim_file"
    );

    let malformed_modes = call_attributed(
        lookup("file", "write_file", 3),
        &[path_term(&public_target), binary(b"x"), atom("append")],
    );
    assert!(
        matches!(malformed_modes, NativeOutcome::Except(_)),
        "file:write_file/3 rejects a non-list mode argument before parking"
    );
}

#[test]
fn malformed_paths_return_before_dirty_io_admission() {
    let runtime = tokio::runtime::Runtime::new().expect("test Tokio runtime");
    let _entered = runtime.enter();
    let bad_path = Term::tuple(vec![atom("not"), atom("a_path")]);

    for (module, function, arity, args) in [
        ("prim_file", "read_file", 1, vec![bad_path.clone()]),
        ("erl_prim_loader", "read_file", 1, vec![bad_path.clone()]),
        ("prim_file", "list_dir_all", 1, vec![bad_path.clone()]),
        (
            "file",
            "write_file",
            2,
            vec![bad_path.clone(), binary(b"x")],
        ),
        (
            "prim_file",
            "write_file",
            2,
            vec![bad_path.clone(), binary(b"x")],
        ),
    ] {
        let outcome = call_attributed(lookup(module, function, arity), &args);
        let NativeOutcome::Return(reply) = outcome else {
            panic!("{module}:{function}/{arity} malformed path must not park");
        };
        let expected = if module == "erl_prim_loader" {
            atom("error")
        } else {
            Term::tuple(vec![atom("error"), atom("badarg")])
        };
        assert_eq!(reply, expected);
    }
}
