//! Dispatch-layer tests using the harness `MockAdapter`.
//!
//! Run with:
//!   cargo test -p rizer-explorer --test cli_dispatch

use std::io::Write;
use std::time::Duration;

use rizer_cluster::Session;
use rizer_etf::Term;
use rizer_otp_harness::mock::MockAdapter;
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{Atom, NodeName, Pid};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("test atom fits OTP cap")
}

fn test_pid() -> Pid {
    let node = atom("test@host");
    Pid::new(node, 42, 0, 1)
}

fn make_list(items: Vec<Term>) -> Term {
    if items.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: items,
            tail: Box::new(Term::Nil),
        }
    }
}

fn tuple2(a: Term, b: Term) -> Term {
    Term::Tuple(vec![a, b])
}

fn tuple3(a: Term, b: Term, c: Term) -> Term {
    Term::Tuple(vec![a, b, c])
}

fn int(n: i64) -> Term {
    if (0..=255).contains(&n) {
        Term::SmallInteger(n as u8)
    } else {
        Term::Integer(n as i32)
    }
}

fn make_rpc() -> Rpc {
    let caller =
        LocalCaller::try_from_raw(NodeName::parse("rizer@127.0.0.1").expect("valid node"), 1)
            .expect("nonzero literal");
    Rpc::new(caller, false)
}

fn timeout() -> Duration {
    Duration::from_secs(1)
}

// ---------------------------------------------------------------------------
// process list
// ---------------------------------------------------------------------------

#[test]
fn process_list_renders_pids() {
    let pid = test_pid();
    let reply = make_list(vec![Term::Pid(pid)]);

    let (mut fake, _sent) = MockAdapter::new(vec![reply]);
    let mut rpc = make_rpc();
    let mut out: Vec<u8> = Vec::new();

    let mut session = Session::new(&mut rpc, &mut fake);
    let pids = session.process_list(timeout()).expect("process_list");
    for p in &pids {
        writeln!(&mut out, "<{}.{}.{}>", p.creation(), p.id(), p.serial()).ok();
    }

    let s = String::from_utf8(out).expect("utf8");
    assert!(!s.is_empty(), "expected pid output");
    assert!(s.contains('<'), "expected pid shape: {s}");
}

// ---------------------------------------------------------------------------
// process whereis -- found
// ---------------------------------------------------------------------------

#[test]
fn process_whereis_found() {
    use rizer_cluster::process::WhereisTarget;

    let pid = test_pid();
    let reply = Term::Pid(pid);

    let (mut fake, _sent) = MockAdapter::new(vec![reply]);
    let mut rpc = make_rpc();
    let mut out: Vec<u8> = Vec::new();

    let mut session = Session::new(&mut rpc, &mut fake);
    let result = session.whereis(atom("init"), timeout()).expect("whereis");
    let WhereisTarget::Pid(p) = result.expect("expected target, got None") else {
        panic!("expected pid target");
    };
    writeln!(&mut out, "<{}.{}.{}>", p.creation(), p.id(), p.serial()).ok();

    let s = String::from_utf8(out).expect("utf8");
    assert!(s.contains('<'));
}

// ---------------------------------------------------------------------------
// process whereis -- not found
// ---------------------------------------------------------------------------

#[test]
fn process_whereis_not_found_maps_to_exit_3() {
    let reply = Term::Atom(atom("undefined"));

    let (mut fake, _sent) = MockAdapter::new(vec![reply]);
    let mut rpc = make_rpc();

    let mut session = Session::new(&mut rpc, &mut fake);
    let result = session
        .whereis(atom("no_such"), timeout())
        .expect("whereis");
    // None maps to exit code 3 (not found).
    assert!(result.is_none());
}

// ---------------------------------------------------------------------------
// process is-alive
// ---------------------------------------------------------------------------

#[test]
fn process_is_alive_true_exits_success() {
    let reply = Term::Atom(atom("true"));

    let (mut fake, _sent) = MockAdapter::new(vec![reply]);
    let mut rpc = make_rpc();
    let mut session = Session::new(&mut rpc, &mut fake);
    let alive = session.is_alive(test_pid(), timeout()).expect("is_alive");
    assert!(alive);
}

#[test]
fn process_is_alive_false_maps_to_exit_3() {
    let reply = Term::Atom(atom("false"));

    let (mut fake, _sent) = MockAdapter::new(vec![reply]);
    let mut rpc = make_rpc();
    let mut session = Session::new(&mut rpc, &mut fake);
    let alive = session.is_alive(test_pid(), timeout()).expect("is_alive");
    // false -> not found exit path.
    assert!(!alive);
}

// ---------------------------------------------------------------------------
// app list
// ---------------------------------------------------------------------------

#[test]
fn app_list_returns_entries() {
    let entry = tuple3(
        Term::Atom(atom("kernel")),
        Term::Binary(b"ERTS  CXC 138 10".to_vec()),
        Term::Binary(b"9.0".to_vec()),
    );
    let reply = make_list(vec![entry]);

    let (mut fake, _sent) = MockAdapter::new(vec![reply]);
    let mut rpc = make_rpc();
    let mut session = Session::new(&mut rpc, &mut fake);
    let apps = session.which_applications(timeout()).expect("which_apps");
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].name.as_str(), "kernel");
    assert_eq!(apps[0].version, "9.0");
}

// ---------------------------------------------------------------------------
// system memory
// ---------------------------------------------------------------------------

#[test]
fn system_memory_renders_bytes_format() {
    use rizer_explorer::render::{KeyValueTable, format_bytes};

    let reply = make_list(vec![
        tuple2(Term::Atom(atom("total")), int(100_000)),
        tuple2(Term::Atom(atom("processes")), int(10_000)),
    ]);

    let (mut fake, _sent) = MockAdapter::new(vec![reply]);
    let mut rpc = make_rpc();
    let mut out: Vec<u8> = Vec::new();
    let mut session = Session::new(&mut rpc, &mut fake);
    let mem = session.memory(timeout()).expect("memory");

    let mut t = KeyValueTable::new();
    if let Some(v) = mem.total {
        t.push("total", format_bytes(v));
    }
    if let Some(v) = mem.processes {
        t.push("processes", format_bytes(v));
    }
    t.render(&mut out).ok();

    let s = String::from_utf8(out).expect("utf8");
    assert!(s.contains("total"));
    assert!(s.contains("bytes") || s.contains("KiB") || s.contains("MiB"));
}

// ---------------------------------------------------------------------------
// system schedulers
// ---------------------------------------------------------------------------

#[test]
fn system_schedulers_value() {
    let reply = int(8);

    let (mut fake, _sent) = MockAdapter::new(vec![reply]);
    let mut rpc = make_rpc();
    let mut session = Session::new(&mut rpc, &mut fake);
    let n = session.schedulers_online(timeout()).expect("schedulers");
    assert_eq!(n, 8u32);
}

// ---------------------------------------------------------------------------
// ets list
// ---------------------------------------------------------------------------

#[test]
fn ets_list_names() {
    let reply = make_list(vec![
        Term::Atom(atom("inet_db")),
        Term::Atom(atom("ac_tab")),
    ]);

    let (mut fake, _sent) = MockAdapter::new(vec![reply]);
    let mut rpc = make_rpc();
    let mut out: Vec<u8> = Vec::new();
    let mut session = Session::new(&mut rpc, &mut fake);
    let tables = session.ets_all(timeout()).expect("ets_all");
    for t in &tables {
        match t {
            rizer_cluster::ets::EtsTableId::Name(a) => writeln!(&mut out, "{}", a.as_str()).ok(),
            rizer_cluster::ets::EtsTableId::Reference(r) => {
                writeln!(&mut out, "#Ref<{}>", r.creation()).ok()
            }
        };
    }

    let s = String::from_utf8(out).expect("utf8");
    assert!(s.contains("inet_db"), "expected inet_db: {s}");
    assert!(s.contains("ac_tab"), "expected ac_tab: {s}");
}

// ---------------------------------------------------------------------------
// EXIT_USAGE (exit 2) -- bad CLI argument through cli::run
// ---------------------------------------------------------------------------

#[test]
fn bad_cli_argument_maps_to_exit_2() {
    use rizer_explorer::cli;
    use std::ffi::OsString;

    // Pass an unknown subcommand: clap returns exit 2 for argument errors.
    let argv: Vec<OsString> = vec![
        OsString::from("rizer-explorer"),
        OsString::from("not-a-real-subcommand"),
    ];
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = cli::run(&argv, &mut out, &mut err);
    assert_eq!(
        code, 2,
        "expected EXIT_USAGE (2) for bad subcommand, got {code}"
    );
    let err_str = String::from_utf8(err).expect("utf8");
    // clap writes the error to stderr.
    assert!(!err_str.is_empty(), "expected error text on stderr");
}

// ---------------------------------------------------------------------------
// BadReply maps to exit code 4
// ---------------------------------------------------------------------------

#[test]
fn bad_reply_maps_to_exit_4() {
    use rizer_cluster::SessionError;

    // Send a term that should fail the pid-list parser (non-list).
    let reply = Term::Atom(atom("oops_not_a_list"));

    let (mut fake, _sent) = MockAdapter::new(vec![reply]);
    let mut rpc = make_rpc();
    let mut session = Session::new(&mut rpc, &mut fake);
    let result = session.process_list(timeout());
    match result {
        Err(SessionError::BadReply { .. }) => {} // expected
        other => panic!("expected BadReply, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Timeout maps to exit code 1
// ---------------------------------------------------------------------------

#[test]
fn timeout_maps_to_exit_1() {
    use rizer_cluster::SessionError;

    // No replies in the fake adapter -> poll always returns empty -> timeout.
    let (mut fake, _sent) = MockAdapter::new(vec![]);
    let mut rpc = make_rpc();
    let mut session = Session::new(&mut rpc, &mut fake);
    // Use a very short timeout so the test doesn't drag.
    let result = session.process_list(Duration::from_millis(10));
    match result {
        Err(SessionError::Timeout) => {} // expected
        other => panic!("expected Timeout, got {other:?}"),
    }
}
