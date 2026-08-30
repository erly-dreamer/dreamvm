//! Scheduler behavior for registered metadata and path-read `prim_file` BIFs.

#![cfg(all(unix, not(feature = "term-heap-kernel-migration")))]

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
    Pid::external(erly_symbols::Pid::new(node, 2, 0, 0))
}

fn call_attributed(entry: &BifEntry, args: &[Term]) -> NativeOutcome {
    async_bif::set_current_pid(test_pid());
    let outcome = (entry.func)(args);
    async_bif::clear_current_pid();
    outcome
}

fn expect_trap(outcome: NativeOutcome) -> Term {
    let NativeOutcome::Trap(mut trap) = outcome else {
        panic!("attributed filesystem operation must trap");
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

fn assert_tagged(reply: &Term, tag: &str) {
    let ReprView::Tuple(fields) = reply.view() else {
        panic!("filesystem reply must be a tuple");
    };
    assert_eq!(fields.first(), Some(&atom(tag)));
}

#[test]
fn registered_metadata_and_path_reads_trap_after_term_validation() {
    let runtime = tokio::runtime::Runtime::new().expect("test Tokio runtime");
    let _entered = runtime.enter();
    let dir = TempDir::new().expect("temporary directory");
    let target = dir.path().join("target.txt");
    let link = dir.path().join("target-link");
    std::fs::write(&target, b"metadata").expect("write target");
    std::os::unix::fs::symlink(&target, &link).expect("create symlink");

    let target_term = binary(target.as_os_str().as_encoded_bytes());
    let link_term = binary(link.as_os_str().as_encoded_bytes());
    let posix_opts = list([Term::tuple(vec![atom("time"), atom("posix")])]);

    for (function, args) in [
        ("read_file_info", vec![target_term.clone()]),
        (
            "read_file_info",
            vec![target_term.clone(), posix_opts.clone()],
        ),
        ("read_link_info", vec![link_term.clone()]),
        (
            "read_link_info",
            vec![link_term.clone(), posix_opts.clone()],
        ),
        ("read_link", vec![link_term.clone()]),
        ("read_link_all", vec![link_term.clone()]),
        ("get_cwd", vec![]),
    ] {
        let reply = expect_trap(call_attributed(
            lookup(function, u32::try_from(args.len()).expect("test arity")),
            &args,
        ));
        assert_tagged(&reply, "ok");
    }

    let invalid_path = Term::tuple(vec![atom("not"), atom("a_path")]);
    for (function, arity) in [
        ("read_file_info", 1),
        ("read_link_info", 1),
        ("read_link", 1),
        ("read_link_all", 1),
    ] {
        let outcome = call_attributed(lookup(function, arity), std::slice::from_ref(&invalid_path));
        let NativeOutcome::Return(reply) = outcome else {
            panic!("malformed path must return before worker admission");
        };
        assert_eq!(
            reply,
            Term::tuple(vec![atom("error"), atom("badarg")]),
            "{function}/{arity}"
        );
    }

    let malformed_opts = Term::int(0);
    for function in ["read_file_info", "read_link_info"] {
        assert!(
            !matches!(
                call_attributed(
                    lookup(function, 2),
                    &[target_term.clone(), malformed_opts.clone()]
                ),
                NativeOutcome::Trap(_)
            ),
            "{function}/2 must reject malformed options before worker admission"
        );
    }
}

#[test]
fn unknown_time_keeps_stat_first_error_order_across_the_trap() {
    let runtime = tokio::runtime::Runtime::new().expect("test Tokio runtime");
    let _entered = runtime.enter();
    let dir = TempDir::new().expect("temporary directory");
    let existing = dir.path().join("existing.txt");
    let missing = dir.path().join("missing.txt");
    std::fs::write(&existing, b"x").expect("write target");
    let unknown_opts = list([Term::tuple(vec![atom("time"), atom("unknown")])]);

    for function in ["read_file_info", "read_link_info"] {
        let existing_reply = expect_trap(call_attributed(
            lookup(function, 2),
            &[
                binary(existing.as_os_str().as_encoded_bytes()),
                unknown_opts.clone(),
            ],
        ));
        assert_eq!(
            existing_reply,
            Term::tuple(vec![atom("error"), atom("badarg")]),
            "{function}/2 existing path"
        );

        let missing_reply = expect_trap(call_attributed(
            lookup(function, 2),
            &[
                binary(missing.as_os_str().as_encoded_bytes()),
                unknown_opts.clone(),
            ],
        ));
        assert_eq!(
            missing_reply,
            Term::tuple(vec![atom("error"), atom("enoent")]),
            "{function}/2 missing path"
        );
    }
}
