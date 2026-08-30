//! Scheduler behavior for registered path-mutation `prim_file` BIFs.

#![cfg(all(unix, not(feature = "term-heap-kernel-migration")))]

use dreamvm_bif_file::{BIF_REGISTRY, BifEntry};
use dreamvm_error::NativeOutcome;
use dreamvm_resources::async_bif;
use dreamvm_term::{Pid, Term};
use erly_symbols::Atom;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn lookup(function: &str, arity: u32) -> &'static BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|entry| {
            entry.module == "prim_file" && entry.function == function && entry.arity == arity
        })
        .unwrap_or_else(|| panic!("prim_file:{function}/{arity} is registered"))
}

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("test atom"))
}

fn binary(bytes: &[u8]) -> Term {
    Term::binary(bytes.to_vec())
}

fn path_term(path: &std::path::Path) -> Term {
    binary(path.as_os_str().as_encoded_bytes())
}

fn list(items: impl IntoIterator<Item = Term>) -> Term {
    items
        .into_iter()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

fn file_info(atime: Term, mtime: Term, ctime: Term) -> Term {
    let undefined = atom("undefined");
    Term::tuple(vec![
        atom("file_info"),
        undefined.clone(),
        undefined.clone(),
        undefined.clone(),
        atime,
        mtime,
        ctime,
        undefined.clone(),
        undefined.clone(),
        undefined.clone(),
        undefined.clone(),
        undefined.clone(),
        undefined.clone(),
        undefined,
    ])
}

fn test_pid() -> Pid {
    let node = Atom::from_utf8(b"nonode@nohost").expect("test node");
    Pid::external(erly_symbols::Pid::new(node, 3, 0, 0))
}

fn call_attributed(entry: &BifEntry, args: &[Term]) -> NativeOutcome {
    async_bif::set_current_pid(test_pid());
    let outcome = (entry.func)(args);
    async_bif::clear_current_pid();
    outcome
}

fn expect_trap(outcome: NativeOutcome) -> Term {
    let NativeOutcome::Trap(mut trap) = outcome else {
        panic!("attributed filesystem mutation must trap");
    };
    let waker = std::task::Waker::noop();
    let mut context = Context::from_waker(waker);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match trap.as_mut().poll(&mut context) {
            Poll::Ready(result) => return result.expect("filesystem trap completes"),
            Poll::Pending if Instant::now() < deadline => std::thread::yield_now(),
            Poll::Pending => panic!("filesystem trap did not complete"),
        }
    }
}

fn expect_ok(outcome: NativeOutcome) {
    assert_eq!(expect_trap(outcome), atom("ok"));
}

#[test]
fn registered_path_mutations_and_file_info_writes_trap() {
    let runtime = tokio::runtime::Runtime::new().expect("test Tokio runtime");
    let _entered = runtime.enter();
    let dir = TempDir::new().expect("temporary directory");

    let delete_path = dir.path().join("delete.txt");
    std::fs::write(&delete_path, b"delete").expect("write delete fixture");
    expect_ok(call_attributed(
        lookup("delete", 1),
        &[path_term(&delete_path)],
    ));
    assert!(!delete_path.exists());

    let rename_from = dir.path().join("rename-from.txt");
    let rename_to = dir.path().join("rename-to.txt");
    std::fs::write(&rename_from, b"rename").expect("write rename fixture");
    expect_ok(call_attributed(
        lookup("rename", 2),
        &[path_term(&rename_from), path_term(&rename_to)],
    ));
    assert!(!rename_from.exists());
    assert_eq!(
        std::fs::read(&rename_to).expect("read renamed fixture"),
        b"rename"
    );

    let child_dir = dir.path().join("child");
    expect_ok(call_attributed(
        lookup("make_dir", 1),
        &[path_term(&child_dir)],
    ));
    assert!(child_dir.is_dir());
    expect_ok(call_attributed(
        lookup("del_dir", 1),
        &[path_term(&child_dir)],
    ));
    assert!(!child_dir.exists());

    let hard_link = dir.path().join("hard-link.txt");
    expect_ok(call_attributed(
        lookup("make_link", 2),
        &[path_term(&rename_to), path_term(&hard_link)],
    ));
    assert_eq!(
        std::fs::read(&hard_link).expect("read hard link"),
        b"rename"
    );

    let symlink = dir.path().join("symlink.txt");
    expect_ok(call_attributed(
        lookup("make_symlink", 2),
        &[path_term(&rename_to), path_term(&symlink)],
    ));
    assert_eq!(
        std::fs::read_link(&symlink).expect("read symlink"),
        rename_to
    );

    let undefined = atom("undefined");
    expect_ok(call_attributed(
        lookup("write_file_info", 2),
        &[
            path_term(&hard_link),
            file_info(undefined.clone(), undefined.clone(), undefined.clone()),
        ],
    ));
    let posix_opts = list([Term::tuple(vec![atom("time"), atom("posix")])]);
    expect_ok(call_attributed(
        lookup("write_file_info", 3),
        &[
            path_term(&hard_link),
            file_info(Term::int(1), Term::int(2), Term::int(3)),
            posix_opts,
        ],
    ));

    let missing_dir = dir.path().join("missing-cwd");
    let set_cwd_reply = expect_trap(call_attributed(
        lookup("set_cwd", 1),
        &[path_term(&missing_dir)],
    ));
    assert_eq!(
        set_cwd_reply,
        Term::tuple(vec![atom("error"), atom("enoent")])
    );
}

#[test]
fn mutation_terms_are_fully_validated_before_worker_admission() {
    let runtime = tokio::runtime::Runtime::new().expect("test Tokio runtime");
    let _entered = runtime.enter();
    let invalid_path = Term::tuple(vec![atom("not"), atom("a_path")]);

    for (function, args) in [
        ("delete", vec![invalid_path.clone()]),
        ("rename", vec![invalid_path.clone(), invalid_path.clone()]),
        ("make_dir", vec![invalid_path.clone()]),
        ("del_dir", vec![invalid_path.clone()]),
        (
            "make_link",
            vec![invalid_path.clone(), invalid_path.clone()],
        ),
        (
            "make_symlink",
            vec![invalid_path.clone(), invalid_path.clone()],
        ),
        ("set_cwd", vec![invalid_path.clone()]),
    ] {
        let outcome = call_attributed(
            lookup(function, u32::try_from(args.len()).expect("test arity")),
            &args,
        );
        let NativeOutcome::Return(reply) = outcome else {
            panic!("{function} must reject malformed paths before worker admission");
        };
        assert_eq!(
            reply,
            Term::tuple(vec![atom("error"), atom("badarg")]),
            "{function}"
        );
    }

    let valid_info = file_info(atom("undefined"), atom("undefined"), atom("undefined"));
    let invalid_path_outcome = call_attributed(
        lookup("write_file_info", 2),
        &[invalid_path, valid_info.clone()],
    );
    assert!(matches!(invalid_path_outcome, NativeOutcome::Return(_)));

    let malformed_record = call_attributed(
        lookup("write_file_info", 2),
        &[binary(b"/unused"), Term::tuple(vec![atom("file_info")])],
    );
    assert!(
        !matches!(malformed_record, NativeOutcome::Trap(_)),
        "record shape must be rejected before worker admission"
    );

    let malformed_options = call_attributed(
        lookup("write_file_info", 3),
        &[binary(b"/unused"), valid_info, Term::int(0)],
    );
    assert!(
        !matches!(malformed_options, NativeOutcome::Trap(_)),
        "time options must be rejected before worker admission"
    );
}
