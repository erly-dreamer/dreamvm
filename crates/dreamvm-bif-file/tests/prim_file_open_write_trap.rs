//! Scheduler behavior for registered `prim_file:open/2` and `write/2`.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_file::{BIF_REGISTRY, BifEntry};
use dreamvm_error::NativeOutcome;
use dreamvm_resources::async_bif;
use dreamvm_term::{Pid, ReprView, Term};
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
    Pid::external(erly_symbols::Pid::new(node, 1, 0, 0))
}

fn call_attributed(entry: &BifEntry, args: &[Term]) -> NativeOutcome {
    async_bif::set_current_pid(test_pid());
    let outcome = (entry.func)(args);
    async_bif::clear_current_pid();
    outcome
}

fn expect_trap(outcome: NativeOutcome) -> Term {
    let NativeOutcome::Trap(mut trap) = outcome else {
        panic!("attributed blocking file operation must trap");
    };
    let waker = std::task::Waker::noop();
    let mut context = Context::from_waker(waker);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match trap.as_mut().poll(&mut context) {
            Poll::Ready(result) => return result.expect("file trap completes"),
            Poll::Pending if Instant::now() < deadline => std::thread::yield_now(),
            Poll::Pending => panic!("blocking file trap did not complete"),
        }
    }
}

fn expect_ok_fd(reply: Term) -> Term {
    let ReprView::Tuple(fields) = reply.view() else {
        panic!("open reply must be a tuple");
    };
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[0], atom("ok"));
    fields[1].clone()
}

#[test]
fn registered_open_and_write_trap_without_changing_reply_semantics() {
    let runtime = tokio::runtime::Runtime::new().expect("test Tokio runtime");
    let _entered = runtime.enter();
    let dir = TempDir::new().expect("temporary directory");
    let path = dir.path().join("trapped-write.txt");
    let path_term = binary(path.to_str().expect("UTF-8 test path").as_bytes());

    let open = call_attributed(
        lookup("open", 2),
        &[path_term, list([atom("write"), atom("binary")])],
    );
    let fd = expect_ok_fd(expect_trap(open));

    let write = call_attributed(lookup("write", 2), &[fd.clone(), binary(b"dirty worker")]);
    assert_eq!(expect_trap(write), atom("ok"));
    assert_eq!(
        std::fs::read(&path).expect("read completed file"),
        b"dirty worker"
    );

    let invalid = call_attributed(lookup("write", 2), &[fd.clone(), Term::int(256)]);
    let NativeOutcome::Return(invalid) = invalid else {
        panic!("invalid iodata must return before dirty-I/O admission");
    };
    assert_eq!(invalid, Term::tuple(vec![atom("error"), atom("badarg")]));

    let close = (lookup("close", 1).func)(&[fd]);
    assert!(matches!(close, NativeOutcome::Return(term) if term == atom("ok")));
}
