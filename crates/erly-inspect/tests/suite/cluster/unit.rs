use erly_dist::rpc::{LocalCaller, Rpc};
use erly_etf::Term;
use erly_inspect::cluster::{
    ClusterError, ReplyParseError, TermDescription,
    app::{ChildKind, ChildState, SupervisorRef},
    code::{ModuleSource, ModuleStatus},
    ets::{EtsFixation, EtsInfoKey, EtsInfoKeys, EtsTableId},
    process::{Item, LinkTarget, MonitorTarget, ProcessInfoKeys, ProcessPriority, ProcessStatus},
    system::{
        NodeFilter, StatisticsKey, StatisticsValue, SystemFlag, SystemFlagPrevious, SystemInfoKey,
        SystemInfoValue, describe_statistics_value, describe_system_info_value,
    },
};
use erly_symbols::{Atom, NodeName, Pid, Ref};

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

fn test_node() -> NodeName {
    NodeName::parse("erly@host").expect("valid node name")
}

fn test_rpc() -> Rpc {
    let caller = LocalCaller::try_from_raw(test_node(), 7).expect("nonzero literal");
    Rpc::new(caller, false)
}

fn test_pid() -> Pid {
    let node = Atom::known("erly@host");
    Pid::new(node, 1, 0, 1)
}

/// A second deterministic pid, distinct from [`test_pid`] by pid number
/// within the same node incarnation, for fixtures that need two
/// identities (list order, link targets, group leaders) so the assertions
/// cannot confuse the request subject with the result. One `processes/0`
/// reply cannot contain two creations of one node, so the creation stays
/// fixed.
fn other_pid() -> Pid {
    let node = Atom::known("erly@host");
    Pid::new(node, 2, 0, 1)
}

fn test_ref() -> Ref {
    let node = Atom::known("erly@host");
    Ref::new(node, 1, &[42, 1]).expect("valid ref")
}

fn int(n: i64) -> Term {
    if (0..=255).contains(&n) {
        Term::SmallInteger(n as u8)
    } else if (i32::MIN as i64..=i32::MAX as i64).contains(&n) {
        Term::Integer(n as i32)
    } else {
        // SMALL_BIG_EXT: little-endian magnitude, sign held separately.
        use erly_etf::{BigInt, Sign};
        let (sign, mag) = if n < 0 {
            (Sign::Negative, (n as i128).unsigned_abs() as u64)
        } else {
            (Sign::Positive, n as u64)
        };
        let mut digits: Vec<u8> = mag.to_le_bytes().to_vec();
        while digits.len() > 1 && digits.last() == Some(&0) {
            digits.pop();
        }
        Term::BigInt(BigInt { sign, digits })
    }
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

fn tuple4(a: Term, b: Term, c: Term, d: Term) -> Term {
    Term::Tuple(vec![a, b, c, d])
}

fn badrpc(reason: &str) -> Term {
    tuple2(
        Term::Atom(Atom::known("badrpc")),
        Term::Atom(Atom::known(reason)),
    )
}

fn assert_badrpc(err: ReplyParseError, context: &'static str, reason: &str) {
    assert_eq!(
        err,
        ReplyParseError::BadRpc {
            context,
            reason: TermDescription::Atom(reason.to_owned()),
        }
    );
}

fn charlist(s: &str) -> Term {
    // Encode Unicode scalar values, not UTF-8 bytes: an Erlang charlist is
    // a list of codepoints, so one character is one list element. ASCII
    // inputs (the common case here) keep their byte values; the dedicated
    // above-Latin-1 test pins the multi-byte case.
    make_list(
        s.chars()
            .map(|ch| {
                let codepoint = ch as u32;
                if codepoint <= u8::MAX as u32 {
                    Term::SmallInteger(codepoint as u8)
                } else {
                    Term::Integer(codepoint as i32)
                }
            })
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// ClusterError
// ---------------------------------------------------------------------------

#[test]
fn cluster_error_invalid_argument_displays() {
    let err = ClusterError::InvalidArgument {
        reason: "test reason",
    };
    let s = format!("{err}");
    assert!(s.contains("test reason"), "display: {s}");
}

#[test]
fn cluster_error_encode_displays() {
    let err = ClusterError::Encode(erly_dist::rpc::SpawnNotNegotiated);
    let s = format!("{err}");
    assert!(s.contains("RPC encode"), "display: {s}");
}

// ---------------------------------------------------------------------------
// ReplyParseError
// ---------------------------------------------------------------------------

#[test]
fn reply_parse_error_unexpected_shape_displays() {
    let err = ReplyParseError::UnexpectedShape {
        context: "test context",
        got: TermDescription::Atom("foo".to_owned()),
    };
    let s = format!("{err}");
    assert!(s.contains("test context"), "display: {s}");
    assert!(s.contains("foo"), "display: {s}");
}

#[test]
fn reply_parse_error_missing_field_displays() {
    let err = ReplyParseError::MissingField {
        context: "memory.total in health_fingerprint",
        field: "total",
    };

    assert_eq!(
        err.to_string(),
        "missing required field \"total\" in memory.total in health_fingerprint"
    );
}

#[test]
fn reply_parse_error_badrpc_displays() {
    let err = ReplyParseError::BadRpc {
        context: "erlang:processes/0",
        reason: TermDescription::Atom("nodedown".to_owned()),
    };
    let display = err.to_string();
    assert!(display.contains("erlang:processes/0"), "display: {display}");
    assert!(display.contains("badrpc"), "display: {display}");
    assert!(display.contains("nodedown"), "display: {display}");
}

#[test]
fn reply_parse_error_bad_node_name_displays() {
    let err = ReplyParseError::BadNodeName {
        context: "nodes reply item",
        name: "not_a_node".to_owned(),
        source: erly_symbols::NodeNameError::BadAtCount,
    };
    let s = format!("{err}");
    assert!(s.contains("nodes reply item"), "display: {s}");
    assert!(s.contains("not_a_node"), "display: {s}");
    assert!(s.contains("exactly one"), "display: {s}");
}

// ---------------------------------------------------------------------------
// process::list
// ---------------------------------------------------------------------------

#[test]
fn process_list_parses_pid_list() {
    let mut rpc = test_rpc();
    let (id, msg, parser) = erly_inspect::cluster::process::list(&mut rpc).expect("list");
    let _ = (id, msg); // We only care about parsing here.
    let pid1 = test_pid();
    let pid2 = other_pid();
    let reply = make_list(vec![Term::Pid(pid1.clone()), Term::Pid(pid2.clone())]);
    let result = parser.parse(reply).expect("parse pid list");
    assert_eq!(result.len(), 2);
    assert_eq!(result[0], pid1);
    assert_eq!(result[1], pid2);
}

#[test]
fn process_list_parses_empty_list() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::process::list(&mut rpc).expect("list");
    let result = parser.parse(Term::Nil).expect("parse empty list");
    assert!(result.is_empty());
}

#[test]
fn process_list_rejects_non_list() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::process::list(&mut rpc).expect("list");
    let err = parser
        .parse(Term::Atom(Atom::known("not_a_list")))
        .expect_err("should fail");
    assert!(
        matches!(err, ReplyParseError::UnexpectedShape { .. }),
        "expected UnexpectedShape, got {err:?}"
    );
}

#[test]
fn process_local_parsers_classify_badrpc() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::process::list(&mut rpc).expect("list");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "erlang:processes/0",
        "nodedown",
    );

    let (_, _, parser) = erly_inspect::cluster::process::registered(&mut rpc).expect("registered");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "erlang:registered/0",
        "nodedown",
    );

    let (_, _, parser) =
        erly_inspect::cluster::process::whereis(&mut rpc, Atom::known("init")).expect("whereis");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "erlang:whereis/1",
        "nodedown",
    );

    let (_, _, parser) =
        erly_inspect::cluster::process::is_alive(&mut rpc, test_pid()).expect("is_alive");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "erlang:is_process_alive/1",
        "nodedown",
    );
}

// ---------------------------------------------------------------------------
// process::info
// ---------------------------------------------------------------------------

#[test]
fn process_info_parses_undefined_for_dead_process() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    let (_, _, parser) =
        erly_inspect::cluster::process::info(&mut rpc, pid, ProcessInfoKeys::default_set())
            .expect("info");
    let result = parser
        .parse(Term::Atom(Atom::known("undefined")))
        .expect("parse undefined");
    assert!(result.is_none(), "dead process should decode to Ok(None)");
}

#[test]
fn process_info_parses_status_waiting() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    let keys = ProcessInfoKeys(vec![Item::Status]);
    let (_, _, parser) = erly_inspect::cluster::process::info(&mut rpc, pid, keys).expect("info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("status")),
        Term::Atom(Atom::known("waiting")),
    )]);
    let result = parser.parse(reply).expect("parse status").expect("alive");
    assert_eq!(result.status, Some(ProcessStatus::Waiting));
}

#[test]
fn process_info_parses_priority_normal() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    let keys = ProcessInfoKeys(vec![Item::Priority]);
    let (_, _, parser) = erly_inspect::cluster::process::info(&mut rpc, pid, keys).expect("info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("priority")),
        Term::Atom(Atom::known("normal")),
    )]);
    let result = parser.parse(reply).expect("parse priority").expect("alive");
    assert_eq!(result.priority, Some(ProcessPriority::Normal));
}

#[test]
fn process_info_parses_trap_exit_false() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    let keys = ProcessInfoKeys(vec![Item::TrapExit]);
    let (_, _, parser) = erly_inspect::cluster::process::info(&mut rpc, pid, keys).expect("info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("trap_exit")),
        Term::Atom(Atom::known("false")),
    )]);
    let result = parser
        .parse(reply)
        .expect("parse trap_exit")
        .expect("alive");
    assert_eq!(result.trap_exit, Some(false));
}

#[test]
fn process_info_parses_message_queue_len() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    let keys = ProcessInfoKeys(vec![Item::MessageQueueLen]);
    let (_, _, parser) = erly_inspect::cluster::process::info(&mut rpc, pid, keys).expect("info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("message_queue_len")),
        int(42),
    )]);
    let result = parser
        .parse(reply)
        .expect("parse message_queue_len")
        .expect("alive");
    assert_eq!(result.message_queue_len, Some(42));
}

#[test]
fn process_info_parses_reductions() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    let keys = ProcessInfoKeys(vec![Item::Reductions]);
    let (_, _, parser) = erly_inspect::cluster::process::info(&mut rpc, pid, keys).expect("info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("reductions")),
        int(1000),
    )]);
    let result = parser
        .parse(reply)
        .expect("parse reductions")
        .expect("alive");
    assert_eq!(result.reductions, Some(1000));
}

#[test]
fn process_info_parses_registered_name_empty_list() {
    // OTP returns `[]` when the process has no registered name.
    let mut rpc = test_rpc();
    let pid = test_pid();
    let keys = ProcessInfoKeys(vec![Item::RegisteredName]);
    let (_, _, parser) = erly_inspect::cluster::process::info(&mut rpc, pid, keys).expect("info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("registered_name")),
        Term::Nil,
    )]);
    let result = parser
        .parse(reply)
        .expect("parse registered_name nil")
        .expect("alive");
    assert_eq!(result.registered_name, None);
}

#[test]
fn process_info_parses_registered_name_atom() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    let keys = ProcessInfoKeys(vec![Item::RegisteredName]);
    let (_, _, parser) = erly_inspect::cluster::process::info(&mut rpc, pid, keys).expect("info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("registered_name")),
        Term::Atom(Atom::known("my_server")),
    )]);
    let result = parser
        .parse(reply)
        .expect("parse registered_name atom")
        .expect("alive");
    assert_eq!(result.registered_name, Some(Atom::known("my_server")));
}

#[test]
fn process_info_parses_group_leader() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    // The group leader is a different process than the inspected pid, so
    // the fixture distinguishes the request subject from the result value.
    let leader = other_pid();
    let keys = ProcessInfoKeys(vec![Item::GroupLeader]);
    let (_, _, parser) =
        erly_inspect::cluster::process::info(&mut rpc, pid.clone(), keys).expect("info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("group_leader")),
        Term::Pid(leader.clone()),
    )]);
    let result = parser
        .parse(reply)
        .expect("parse group_leader")
        .expect("alive");
    assert_eq!(result.group_leader, Some(leader));
}

#[test]
fn process_info_bare_undefined_element_is_unexpected_reply() {
    // OTP wraps every per-item result in a two-tuple
    // (`erl_bif_info.c` `process_info_aux`); a bare `undefined` element
    // only ever appears as the top-level dead-process return. Inside the
    // list it would shift the positional validation, so the parser
    // rejects the reply instead of skipping the element.
    let mut rpc = test_rpc();
    let pid = test_pid();
    let keys = ProcessInfoKeys(vec![Item::Status, Item::Reductions]);
    let (_, _, parser) = erly_inspect::cluster::process::info(&mut rpc, pid, keys).expect("info");
    let reply = make_list(vec![
        Term::Atom(Atom::known("undefined")),
        tuple2(Term::Atom(Atom::known("reductions")), int(0)),
    ]);
    assert!(
        parser.parse(reply).is_err(),
        "a bare undefined element must be rejected, not skipped"
    );
}

#[test]
fn process_info_parses_links() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    // The linked pid is distinct from the inspected pid so the assertion
    // proves the reported target is decoded, not echoed from the request.
    let linked = other_pid();
    let keys = ProcessInfoKeys(vec![Item::Links]);
    let (_, _, parser) =
        erly_inspect::cluster::process::info(&mut rpc, pid.clone(), keys).expect("info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("links")),
        make_list(vec![Term::Pid(linked.clone())]),
    )]);
    let result = parser.parse(reply).expect("parse links").expect("alive");
    assert_eq!(result.links, Some(vec![LinkTarget::Pid(linked)]));
}

#[test]
fn process_info_parses_monitors_pid() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    // The monitored pid is distinct from the inspected pid for the same
    // reason as the links fixture above.
    let monitored = other_pid();
    let keys = ProcessInfoKeys(vec![Item::Monitors]);
    let (_, _, parser) =
        erly_inspect::cluster::process::info(&mut rpc, pid.clone(), keys).expect("info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("monitors")),
        make_list(vec![tuple2(
            Term::Atom(Atom::known("process")),
            Term::Pid(monitored.clone()),
        )]),
    )]);
    let result = parser.parse(reply).expect("parse monitors").expect("alive");
    assert_eq!(
        result.monitors,
        Some(vec![MonitorTarget::Process(monitored)])
    );
}

#[test]
fn process_info_parses_current_function() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    let keys = ProcessInfoKeys(vec![Item::CurrentFunction]);
    let (_, _, parser) = erly_inspect::cluster::process::info(&mut rpc, pid, keys).expect("info");
    let mfa = tuple3(
        Term::Atom(Atom::known("erlang")),
        Term::Atom(Atom::known("hibernate")),
        int(3),
    );
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("current_function")),
        mfa,
    )]);
    let result = parser
        .parse(reply)
        .expect("parse current_function")
        .expect("alive");
    let mfa = result
        .current_function
        .expect("should have current_function");
    assert_eq!(mfa.module.as_str(), "erlang");
    assert_eq!(mfa.function.as_str(), "hibernate");
    assert_eq!(mfa.arity, 3);
}

#[test]
fn process_info_bad_status_atom_returns_unexpected_shape() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    let keys = ProcessInfoKeys(vec![Item::Status]);
    let (_, _, parser) = erly_inspect::cluster::process::info(&mut rpc, pid, keys).expect("info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("status")),
        Term::Atom(Atom::known("not_a_real_status")),
    )]);
    let err = parser.parse(reply).expect_err("bad status should fail");
    // The shared process-info decoder (crate::process_info) carries the
    // codec's call label as the context rather than cluster's per-key
    // string. Match the variant only.
    assert!(
        matches!(err, ReplyParseError::UnexpectedShape { .. }),
        "expected UnexpectedShape, got {err:?}"
    );
}

#[test]
fn process_info_classifies_codec_badrpc() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::process::info(&mut rpc, test_pid(), ProcessInfoKeys::default_set())
            .expect("info");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "erlang:process_info",
        "nodedown",
    );
}

// ---------------------------------------------------------------------------
// process::whereis
// ---------------------------------------------------------------------------

#[test]
fn whereis_parses_pid() {
    use erly_inspect::cluster::process::WhereisTarget;
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::process::whereis(&mut rpc, Atom::known("init")).expect("whereis");
    let pid = test_pid();
    let result = parser.parse(Term::Pid(pid.clone())).expect("parse pid");
    assert_eq!(result, Some(WhereisTarget::Pid(pid)));
}

#[test]
fn whereis_parses_undefined() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::process::whereis(&mut rpc, Atom::known("no_such_process"))
            .expect("whereis");
    let result = parser
        .parse(Term::Atom(Atom::known("undefined")))
        .expect("parse undefined");
    assert_eq!(result, None);
}

#[test]
fn whereis_rejects_bad_reply() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::process::whereis(&mut rpc, Atom::known("init")).expect("whereis");
    let err = parser.parse(int(42)).expect_err("bad reply should fail");
    assert!(matches!(err, ReplyParseError::UnexpectedShape { .. }));
}

#[test]
fn whereis_parses_port() {
    // OTP `erlang:whereis/1` returns `pid() | port() | undefined`
    // (erts/preloaded/src/erlang.erl whereis/1 spec). With the traditional
    // inet-driver backend, a name registered to a TCP listener port (e.g.
    // a `gen_tcp:listen` socket via `register/2`) resolves to a `Term::Port`;
    // the parser must surface that as `WhereisTarget::Port` rather than
    // reject the shape. (With the alternative `socket` backend, the listen
    // result is a term that `register/2` rejects as badarg, so no
    // registered listener port exists there to query.)
    use erly_inspect::cluster::process::WhereisTarget;
    use erly_symbols::Port;

    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::process::whereis(&mut rpc, Atom::known("my_port")).expect("whereis");
    let port = Port::new(Atom::known("erly@host"), 7, 1);
    let result = parser
        .parse(Term::Port(port.clone()))
        .expect("parse port reply");
    assert_eq!(result, Some(WhereisTarget::Port(port)));
}

// ---------------------------------------------------------------------------
// process::is_alive
// ---------------------------------------------------------------------------

#[test]
fn is_alive_parses_true() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    let (_, _, parser) = erly_inspect::cluster::process::is_alive(&mut rpc, pid).expect("is_alive");
    let result = parser
        .parse(Term::Atom(Atom::known("true")))
        .expect("parse true");
    assert!(result);
}

#[test]
fn is_alive_parses_false() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    let (_, _, parser) = erly_inspect::cluster::process::is_alive(&mut rpc, pid).expect("is_alive");
    let result = parser
        .parse(Term::Atom(Atom::known("false")))
        .expect("parse false");
    assert!(!result);
}

#[test]
fn is_alive_rejects_non_boolean() {
    let mut rpc = test_rpc();
    let pid = test_pid();
    let (_, _, parser) = erly_inspect::cluster::process::is_alive(&mut rpc, pid).expect("is_alive");
    let err = parser.parse(int(1)).expect_err("bad reply");
    assert!(matches!(err, ReplyParseError::UnexpectedShape { .. }));
}

// ---------------------------------------------------------------------------
// process::registered
// ---------------------------------------------------------------------------

#[test]
fn registered_parses_atom_list() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::process::registered(&mut rpc).expect("registered");
    let reply = make_list(vec![
        Term::Atom(Atom::known("init")),
        Term::Atom(Atom::known("kernel_sup")),
    ]);
    let result = parser.parse(reply).expect("parse registered");
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].name.as_str(), "init");
    assert_eq!(result[1].name.as_str(), "kernel_sup");
}

// ---------------------------------------------------------------------------
// app::which_applications
// ---------------------------------------------------------------------------

#[test]
fn which_applications_parses_3_tuple_list() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::app::which_applications(&mut rpc).expect("which_apps");
    let entry = tuple3(
        Term::Atom(Atom::known("kernel")),
        Term::Binary(b"ERTS  CXC 138 10".to_vec()),
        Term::Binary(b"9.0".to_vec()),
    );
    let reply = make_list(vec![entry]);
    let result = parser.parse(reply).expect("parse which_applications");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].name.as_str(), "kernel");
    assert_eq!(result[0].description, "ERTS  CXC 138 10");
    assert_eq!(result[0].version, "9.0");
}

#[test]
fn which_applications_charlist_description() {
    // Description as charlist (list of small integers).
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::app::which_applications(&mut rpc).expect("which_apps");
    let desc_chars: Vec<Term> = "hi".bytes().map(Term::SmallInteger).collect();
    let entry = tuple3(
        Term::Atom(Atom::known("stdlib")),
        make_list(desc_chars),
        Term::Binary(b"5.0".to_vec()),
    );
    let reply = make_list(vec![entry]);
    let result = parser.parse(reply).expect("parse charlist description");
    assert_eq!(result[0].description, "hi");
}

#[test]
fn which_applications_accepts_unicode_codepoints_above_latin1() {
    // Erlang `string() :: [char()]` permits any valid Unicode codepoint,
    // so a description charlist may carry codepoints above Latin-1
    // (bytes 0-255) as well as Latin-1 bytes. This test pins that the
    // decoder accepts a non-Latin-1 codepoint rather than restricting
    // charlist elements to a byte range.
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::app::which_applications(&mut rpc).expect("which_apps");
    // Charlist with one codepoint above Latin-1: U+4E2D '中'.
    let desc_chars = vec![
        Term::SmallInteger(b't'),
        Term::SmallInteger(b'e'),
        Term::SmallInteger(b's'),
        Term::SmallInteger(b't'),
        Term::Integer(0x4E2D),
    ];
    let entry = tuple3(
        Term::Atom(Atom::known("kernel")),
        Term::List {
            elements: desc_chars,
            tail: Box::new(Term::Nil),
        },
        Term::Binary(b"9.0".to_vec()),
    );
    let reply = make_list(vec![entry]);
    let result = parser.parse(reply).expect("parse unicode charlist");
    assert_eq!(result[0].description, "test\u{4E2D}");
}

#[test]
fn which_applications_rejects_wrong_tuple_arity() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::app::which_applications(&mut rpc).expect("which_apps");
    let bad_entry = tuple2(
        Term::Atom(Atom::known("kernel")),
        Term::Atom(Atom::known("bad")),
    );
    let reply = make_list(vec![bad_entry]);
    let err = parser.parse(reply).expect_err("wrong arity should fail");
    assert!(matches!(err, ReplyParseError::UnexpectedShape { .. }));
}

#[test]
fn which_applications_classifies_codec_badrpc() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::app::which_applications(&mut rpc).expect("which_apps");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "application:which_applications",
        "nodedown",
    );
}

// ---------------------------------------------------------------------------
// app::supervision_tree
// ---------------------------------------------------------------------------

#[test]
fn supervision_tree_parses_children() {
    use erly_inspect::cluster::app::ChildModules;
    let mut rpc = test_rpc();
    let root = SupervisorRef::Name(Atom::known("kernel_sup"));
    let (_, _, parser) =
        erly_inspect::cluster::app::supervision_tree(&mut rpc, root).expect("sup_tree");
    let pid = test_pid();
    let child = tuple4(
        int(1),                                                  // id
        Term::Pid(pid.clone()),                                  // child pid
        Term::Atom(Atom::known("worker")),                       // type
        make_list(vec![Term::Atom(Atom::known("some_module"))]), // modules
    );
    let reply = make_list(vec![child]);
    let result = parser.parse(reply).expect("parse supervision_tree");
    assert_eq!(result.children.len(), 1);
    assert_eq!(result.children[0].id, int(1), "child id must round-trip");
    assert_eq!(result.children[0].state, ChildState::Running(pid));
    assert_eq!(result.children[0].kind, ChildKind::Worker);
    match &result.children[0].modules {
        ChildModules::Static(mods) => assert_eq!(
            mods.as_slice(),
            &[Atom::known("some_module")],
            "the module list must round-trip"
        ),
        ChildModules::Dynamic => panic!("expected static modules, got Dynamic"),
    }
}

#[test]
fn supervision_tree_child_restarting() {
    use erly_inspect::cluster::app::ChildModules;
    let mut rpc = test_rpc();
    let root = SupervisorRef::Pid(test_pid());
    let (_, _, parser) =
        erly_inspect::cluster::app::supervision_tree(&mut rpc, root).expect("sup_tree");
    let child = tuple4(
        Term::Atom(Atom::known("worker_id")),
        Term::Atom(Atom::known("restarting")),
        Term::Atom(Atom::known("worker")),
        Term::Atom(Atom::known("dynamic")),
    );
    let reply = make_list(vec![child]);
    let result = parser.parse(reply).expect("parse restarting child");
    assert_eq!(result.children[0].state, ChildState::Restarting);
    assert_eq!(
        result.children[0].modules,
        ChildModules::Dynamic,
        "dynamic atom -> ChildModules::Dynamic"
    );
}

/// `supervisor:which_children/1` reports each child's `modules()` value
/// from its child spec (`supervisor.erl`
/// `modules() :: [module()] | 'dynamic'`), independent of the supervisor
/// strategy. The parser must preserve the distinction between
/// `ChildModules::Dynamic` and `ChildModules::Static(vec![])`: the
/// former signals "modules determined at runtime," the latter
/// "explicitly empty module list." Collapsing both to an empty Vec drops
/// a semantically distinct state that hot-code-reload safety analysis
/// depends on.
#[test]
fn supervision_tree_simple_one_for_one_dynamic_modules() {
    use erly_inspect::cluster::app::ChildModules;
    let mut rpc = test_rpc();
    let root = SupervisorRef::Name(Atom::known("simple_sup"));
    let (_, _, parser) =
        erly_inspect::cluster::app::supervision_tree(&mut rpc, root.clone()).expect("sup_tree");
    let pid = test_pid();
    // Selected module-spec value: the 'dynamic' variant. The id is a
    // synthetic term; real `simple_one_for_one` supervisors report the
    // child id as `undefined` (supervisor.erl `which_children/1` simple
    // path), which this fixture does not need to model.
    let child = tuple4(
        Term::Atom(Atom::known("worker_id")),
        Term::Pid(pid),
        Term::Atom(Atom::known("worker")),
        Term::Atom(Atom::known("dynamic")),
    );
    let reply = make_list(vec![child]);
    let result = parser.parse(reply).expect("parse simple_one_for_one child");

    assert_eq!(result.children[0].modules, ChildModules::Dynamic);
    // Static-empty must NOT match Dynamic: pin the discrimination.
    assert_ne!(result.children[0].modules, ChildModules::Static(Vec::new()));

    // Control: an actually empty module list on the wire parses to the
    // static-empty variant, not to Dynamic.
    let static_empty = tuple4(
        Term::Atom(Atom::known("empty_modules_id")),
        Term::Pid(test_pid()),
        Term::Atom(Atom::known("worker")),
        Term::Nil,
    );
    let (_, _, parser) =
        erly_inspect::cluster::app::supervision_tree(&mut rpc, root.clone()).expect("sup_tree");
    let reply = make_list(vec![static_empty]);
    let result = parser.parse(reply).expect("parse static-empty modules");
    assert_eq!(
        result.children[0].modules,
        ChildModules::Static(Vec::new()),
        "an empty module list must parse to Static(vec![])"
    );
    assert_ne!(result.children[0].modules, ChildModules::Dynamic);
}

/// All three `Child` field shapes from `supervisor:which_children/1` must
/// decode to the correct `ChildState` variant. A single reply carrying
/// one child per shape exercises the full tri-state: `Running(Pid)`,
/// `Restarting`, and `Undefined` (the `which_children/1` result shape
/// `{Id, Pid | restarting | undefined, Type, Modules}`,
/// `lib/stdlib/src/supervisor.erl`; the `child()` record itself only
/// carries pid-or-undefined, the `restarting` sentinel is added by the
/// result contract).
#[test]
fn supervision_tree_child_pid_state_all_three_shapes() {
    use erly_inspect::cluster::app::ChildModules;
    let mut rpc = test_rpc();
    let root = SupervisorRef::Name(Atom::known("kernel_sup"));
    let (_, _, parser) =
        erly_inspect::cluster::app::supervision_tree(&mut rpc, root).expect("sup_tree");
    let pid = test_pid();
    let running_child = tuple4(
        Term::Atom(Atom::known("running_id")),
        Term::Pid(pid.clone()),
        Term::Atom(Atom::known("worker")),
        make_list(vec![Term::Atom(Atom::known("mod_a"))]),
    );
    let restarting_child = tuple4(
        Term::Atom(Atom::known("restarting_id")),
        Term::Atom(Atom::known("restarting")),
        Term::Atom(Atom::known("worker")),
        Term::Atom(Atom::known("dynamic")),
    );
    let undefined_child = tuple4(
        Term::Atom(Atom::known("undefined_id")),
        Term::Atom(Atom::known("undefined")),
        Term::Atom(Atom::known("supervisor")),
        make_list(vec![Term::Atom(Atom::known("mod_b"))]),
    );
    let reply = make_list(vec![running_child, restarting_child, undefined_child]);
    let result = parser
        .parse(reply)
        .expect("parse all three ChildState shapes");
    assert_eq!(result.children.len(), 3);
    assert_eq!(result.children[0].state, ChildState::Running(pid));
    assert_eq!(result.children[1].state, ChildState::Restarting);
    assert_eq!(result.children[2].state, ChildState::Undefined);
    assert_eq!(result.children[1].modules, ChildModules::Dynamic);
    assert_eq!(result.children[2].kind, ChildKind::Supervisor);
}

#[test]
fn supervision_tree_child_bad_type_returns_error() {
    let mut rpc = test_rpc();
    let root = SupervisorRef::Name(Atom::known("sup"));
    let (_, _, parser) =
        erly_inspect::cluster::app::supervision_tree(&mut rpc, root).expect("sup_tree");
    let child = tuple4(
        int(1),
        Term::Atom(Atom::known("undefined")),
        Term::Atom(Atom::known("not_a_type")),
        Term::Nil,
    );
    let reply = make_list(vec![child]);
    let err = parser.parse(reply).expect_err("bad child type should fail");
    match err {
        ReplyParseError::UnexpectedShape { context, got } => {
            assert_eq!(context, "which_children type");
            assert_eq!(
                got,
                TermDescription::Atom("not_a_type".to_owned()),
                "the rejected type atom must be described"
            );
        }
        other => panic!("expected UnexpectedShape for bad child type, got {other:?}"),
    }
}

#[test]
fn supervision_tree_parser_classifies_badrpc() {
    let mut rpc = test_rpc();
    let root = SupervisorRef::Name(Atom::known("sup"));
    let (_, _, parser) =
        erly_inspect::cluster::app::supervision_tree(&mut rpc, root).expect("sup_tree");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "supervisor:which_children/1",
        "nodedown",
    );
}

// ---------------------------------------------------------------------------
// app::count_children
// ---------------------------------------------------------------------------

#[test]
fn count_children_parses_counters() {
    let mut rpc = test_rpc();
    let root = SupervisorRef::Name(Atom::known("kernel_sup"));
    let (_, _, parser) =
        erly_inspect::cluster::app::count_children(&mut rpc, root).expect("count_children");
    // Include an extra unknown key to confirm it is silently ignored.
    let reply = make_list(vec![
        tuple2(Term::Atom(Atom::known("specs")), int(4)),
        tuple2(Term::Atom(Atom::known("active")), int(3)),
        tuple2(Term::Atom(Atom::known("supervisors")), int(1)),
        tuple2(Term::Atom(Atom::known("workers")), int(2)),
        tuple2(Term::Atom(Atom::known("ignored")), int(99)),
    ]);
    let counts = parser.parse(reply).expect("parse count_children");
    assert_eq!(counts.specs, 4);
    assert_eq!(counts.active, 3);
    assert_eq!(counts.supervisors, 1);
    assert_eq!(counts.workers, 2);
}

#[test]
fn count_children_missing_counter_names_the_field() {
    let mut rpc = test_rpc();
    let root = SupervisorRef::Name(Atom::known("kernel_sup"));

    let make_parser = |rpc: &mut _| {
        let (_, _, parser) =
            erly_inspect::cluster::app::count_children(rpc, root.clone()).expect("count_children");
        parser
    };

    // Each single omission keeps the other three counters present, so the
    // reply fails naming exactly the missing counter.
    let counters = ["specs", "active", "supervisors", "workers"];
    for omitted in counters {
        let kept: Vec<_> = counters
            .iter()
            .filter(|name| **name != omitted)
            .map(|name| tuple2(Term::Atom(Atom::known(name)), int(1)))
            .collect();
        let reply = make_list(kept);
        let err = make_parser(&mut rpc)
            .parse(reply)
            .expect_err("a missing counter should fail");
        assert_eq!(
            err,
            ReplyParseError::MissingField {
                context: "count_children reply",
                field: omitted,
            },
            "the missing counter must be named"
        );
    }

    // Multiple absent counters: the first missing one in check order
    // (specs, active, supervisors, workers) is named.
    let reply = make_list(vec![tuple2(Term::Atom(Atom::known("workers")), int(2))]);
    let err = make_parser(&mut rpc)
        .parse(reply)
        .expect_err("missing specs/active/supervisors should fail");
    assert_eq!(
        err,
        ReplyParseError::MissingField {
            context: "count_children reply",
            field: "specs",
        }
    );
}

#[test]
fn count_children_parser_classifies_badrpc() {
    let mut rpc = test_rpc();
    let root = SupervisorRef::Name(Atom::known("kernel_sup"));
    let (_, _, parser) =
        erly_inspect::cluster::app::count_children(&mut rpc, root).expect("count_children");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "supervisor:count_children/1",
        "nodedown",
    );
}

#[test]
fn count_children_ignores_unknown_key_with_non_integer_value() {
    // The request contract ignores unknown property keys, and that ignore
    // happens before value validation: a well-formed extension property
    // outside the integer value domain must not abort the decode.
    let mut rpc = test_rpc();
    let root = SupervisorRef::Name(Atom::known("kernel_sup"));
    let (_, _, parser) =
        erly_inspect::cluster::app::count_children(&mut rpc, root).expect("count_children");
    let reply = make_list(vec![
        tuple2(Term::Atom(Atom::known("specs")), int(4)),
        tuple2(Term::Atom(Atom::known("active")), int(3)),
        tuple2(Term::Atom(Atom::known("supervisors")), int(1)),
        tuple2(Term::Atom(Atom::known("workers")), int(2)),
        tuple2(
            Term::Atom(Atom::known("ext_prop")),
            Term::Atom(Atom::known("not_a_count")),
        ),
    ]);
    let counts = parser.parse(reply).expect("unknown key is ignored");
    assert_eq!(counts.specs, 4);
    assert_eq!(counts.workers, 2);
}

#[test]
fn count_children_repeated_counter_keeps_first_value() {
    // A repeated recognized counter keeps its first occurrence (OTP's
    // proplist lookup convention), and the filled slot is skipped before
    // the duplicate's value is validated: a later {specs, junk} row must
    // not fail a reply whose counter was already decoded.
    let mut rpc = test_rpc();
    let root = SupervisorRef::Name(Atom::known("kernel_sup"));
    let (_, _, parser) =
        erly_inspect::cluster::app::count_children(&mut rpc, root).expect("count_children");
    let reply = make_list(vec![
        tuple2(Term::Atom(Atom::known("specs")), int(4)),
        tuple2(
            Term::Atom(Atom::known("specs")),
            Term::Atom(Atom::known("junk")),
        ),
        tuple2(Term::Atom(Atom::known("active")), int(3)),
        tuple2(Term::Atom(Atom::known("supervisors")), int(1)),
        tuple2(Term::Atom(Atom::known("workers")), int(2)),
    ]);
    let counts = parser.parse(reply).expect("parse count_children");
    assert_eq!(counts.specs, 4, "first occurrence wins");
    assert_eq!(counts.active, 3);
}

// ---------------------------------------------------------------------------
// app::application_master
// ---------------------------------------------------------------------------

#[test]
fn application_master_parses_pid() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::app::application_master(&mut rpc, Atom::known("kernel"))
            .expect("get_master");
    let pid = test_pid();
    let result = parser.parse(Term::Pid(pid.clone())).expect("parse pid");
    assert_eq!(result, Some(pid));
}

#[test]
fn application_master_parses_undefined() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::app::application_master(&mut rpc, Atom::known("noapp"))
            .expect("get_master");
    let result = parser
        .parse(Term::Atom(Atom::known("undefined")))
        .expect("parse undefined");
    assert_eq!(result, None);
}

#[test]
fn application_master_parser_classifies_badrpc() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::app::application_master(&mut rpc, Atom::known("kernel"))
            .expect("get_master");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "application_controller:get_master/1",
        "nodedown",
    );
}

// ---------------------------------------------------------------------------
// app::application_master_child
// ---------------------------------------------------------------------------

#[test]
fn application_master_child_parses_root_pid() {
    let mut rpc = test_rpc();
    let master = test_pid();
    // A root pid distinct from the master, so the assertion below proves
    // the reply's pid was decoded rather than echoed from the request.
    let root = Pid::new(Atom::known("erly@host"), 1, 0, 2);
    let (_, _, parser) =
        erly_inspect::cluster::app::application_master_child(&mut rpc, master).expect("get_child");
    // Reply shape: {RootSupervisorPid, AppCallbackModule}
    let reply = tuple2(Term::Pid(root.clone()), Term::Atom(Atom::known("app_mod")));
    let result = parser.parse(reply).expect("parse get_child root pid");
    assert_eq!(result, Some(root));
}

#[test]
fn application_master_child_rejects_malformed_callback_module() {
    let mut rpc = test_rpc();
    let master = test_pid();
    let (_, _, parser) =
        erly_inspect::cluster::app::application_master_child(&mut rpc, master).expect("get_child");
    let root = test_pid();
    let reply = tuple2(Term::Pid(root), int(7));
    let err = parser
        .parse(reply)
        .expect_err("callback module element must be an atom");
    assert!(matches!(
        err,
        ReplyParseError::UnexpectedShape {
            context: "application_master get_child module",
            ..
        }
    ));
}

#[test]
fn application_master_child_parses_error() {
    let mut rpc = test_rpc();
    let master = test_pid();
    let (_, _, parser) =
        erly_inspect::cluster::app::application_master_child(&mut rpc, master).expect("get_child");
    let result = parser
        .parse(Term::Atom(Atom::known("error")))
        .expect("parse get_child error atom");
    assert_eq!(result, None);
}

#[test]
fn application_master_child_parser_classifies_badrpc() {
    let mut rpc = test_rpc();
    let master = test_pid();
    let (_, _, parser) =
        erly_inspect::cluster::app::application_master_child(&mut rpc, master).expect("get_child");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "application_master:get_child/1",
        "nodedown",
    );
}

// ---------------------------------------------------------------------------
// ets::all
// ---------------------------------------------------------------------------

#[test]
fn ets_all_parses_reference_ids() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::ets::all(&mut rpc).expect("ets:all");
    let r = test_ref();
    let reply = make_list(vec![Term::Reference(r.clone())]);
    let result = parser.parse(reply).expect("parse ets all refs");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0], EtsTableId::Reference(r));
}

#[test]
fn ets_all_parses_named_tables() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::ets::all(&mut rpc).expect("ets:all");
    let reply = make_list(vec![Term::Atom(Atom::known("my_table"))]);
    let result = parser.parse(reply).expect("parse ets all names");
    assert_eq!(result.len(), 1);
    assert!(matches!(&result[0], EtsTableId::Name(a) if a.as_str() == "my_table"));
}

#[test]
fn ets_all_rejects_pid_in_list() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::ets::all(&mut rpc).expect("ets:all");
    let reply = make_list(vec![Term::Pid(test_pid())]);
    let err = parser.parse(reply).expect_err("pid in ets:all should fail");
    match err {
        ReplyParseError::UnexpectedShape { context, got } => {
            assert_eq!(context, "ets:all item");
            assert_eq!(
                got,
                TermDescription::Pid,
                "the rejected pid must be described"
            );
        }
        other => panic!("expected UnexpectedShape for ets:all item, got {other:?}"),
    }
}

#[test]
fn ets_all_parser_classifies_badrpc() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::ets::all(&mut rpc).expect("ets:all");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "ets:all/0",
        "nodedown",
    );
}

// ---------------------------------------------------------------------------
// ets::info
// ---------------------------------------------------------------------------

#[test]
fn ets_info_parses_full_proplist() {
    use erly_inspect::cluster::ets::{EtsProtection, EtsType, EtsWriteConcurrency};
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("ac_tab"));
    let keys = EtsInfoKeys::all();
    let (_, _, parser) = erly_inspect::cluster::ets::info(&mut rpc, table, keys).expect("ets:info");
    let owner = test_pid();
    let reply = make_list(vec![
        tuple2(
            Term::Atom(Atom::known("name")),
            Term::Atom(Atom::known("ac_tab")),
        ),
        tuple2(
            Term::Atom(Atom::known("type")),
            Term::Atom(Atom::known("set")),
        ),
        tuple2(Term::Atom(Atom::known("size")), int(100)),
        tuple2(Term::Atom(Atom::known("memory")), int(2048)),
        tuple2(Term::Atom(Atom::known("owner")), Term::Pid(owner.clone())),
        tuple2(
            Term::Atom(Atom::known("protection")),
            Term::Atom(Atom::known("public")),
        ),
        tuple2(Term::Atom(Atom::known("keypos")), int(1)),
        tuple2(
            Term::Atom(Atom::known("heir")),
            Term::Atom(Atom::known("none")),
        ),
        tuple2(
            Term::Atom(Atom::known("read_concurrency")),
            Term::Atom(Atom::known("false")),
        ),
        tuple2(
            Term::Atom(Atom::known("write_concurrency")),
            Term::Atom(Atom::known("auto")),
        ),
        tuple2(
            Term::Atom(Atom::known("compressed")),
            Term::Atom(Atom::known("false")),
        ),
    ]);
    let result = parser
        .parse(reply)
        .expect("parse ets info")
        .expect("table exists");
    assert_eq!(result.name, Some(Atom::known("ac_tab")));
    assert_eq!(result.table_type, Some(EtsType::Set));
    assert_eq!(result.size, Some(100));
    assert_eq!(result.memory, Some(2048));
    assert_eq!(result.owner, Some(owner));
    assert_eq!(result.protection, Some(EtsProtection::Public));
    assert_eq!(result.keypos, Some(1));
    assert_eq!(result.heir, None); // `none` maps to None
    assert_eq!(result.read_concurrency, Some(false));
    assert_eq!(result.write_concurrency, Some(EtsWriteConcurrency::Auto));
    assert_eq!(result.compressed, Some(false));
}

#[test]
fn ets_info_decodes_debug_fixed_lock_write_concurrency() {
    use erly_inspect::cluster::ets::EtsWriteConcurrency;
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("ac_tab"));
    let keys = EtsInfoKeys::all();
    let (_, _, parser) = erly_inspect::cluster::ets::info(&mut rpc, table, keys).expect("ets:info");
    // OTP 29.1.2 erl_db.c reports `{debug_hash_fixed_number_of_locks, N}`.
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("write_concurrency")),
        tuple2(
            Term::Atom(Atom::known("debug_hash_fixed_number_of_locks")),
            int(64),
        ),
    )]);
    let result = parser.parse(reply).expect("parse").expect("table exists");
    assert_eq!(
        result.write_concurrency,
        Some(EtsWriteConcurrency::DebugFixedLocks(64))
    );
}

#[test]
fn ets_info_undefined_returns_none() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("no_such_table"));
    let keys = EtsInfoKeys::all();
    let (_, _, parser) = erly_inspect::cluster::ets::info(&mut rpc, table, keys).expect("ets:info");
    let result = parser
        .parse(Term::Atom(Atom::known("undefined")))
        .expect("parse undefined");
    assert!(
        result.is_none(),
        "missing table must remain distinguishable"
    );
}

#[test]
fn ets_info_bad_type_atom_returns_error() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("t"));
    let keys = EtsInfoKeys(vec![EtsInfoKey::Type]);
    let (_, _, parser) = erly_inspect::cluster::ets::info(&mut rpc, table, keys).expect("ets:info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("type")),
        Term::Atom(Atom::known("not_a_type")),
    )]);
    let err = parser.parse(reply).expect_err("bad type should fail");
    match err {
        ReplyParseError::UnexpectedShape { context, got } => {
            assert_eq!(context, "ets:info type");
            assert_eq!(
                got,
                TermDescription::Atom("not_a_type".to_owned()),
                "the rejected atom value must be described"
            );
        }
        other => panic!("expected UnexpectedShape for ets:info type, got {other:?}"),
    }
}

#[test]
fn ets_info_rejects_zero_keypos() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("t"));
    let keys = EtsInfoKeys(vec![EtsInfoKey::Keypos]);
    let (_, _, parser) = erly_inspect::cluster::ets::info(&mut rpc, table, keys).expect("ets:info");
    let reply = make_list(vec![tuple2(Term::Atom(Atom::known("keypos")), int(0))]);
    let err = parser.parse(reply).expect_err("keypos must be positive");
    assert!(matches!(
        err,
        ReplyParseError::UnexpectedShape {
            context: "ets:info keypos",
            got: TermDescription::Integer,
        }
    ));
}

// ---------------------------------------------------------------------------
// ets::info -- widened keys: id, named_table, node, decentralized_counters
// ---------------------------------------------------------------------------

#[test]
fn ets_info_id_reference() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("t"));
    let keys = EtsInfoKeys(vec![EtsInfoKey::Id]);
    let (_, _, parser) = erly_inspect::cluster::ets::info(&mut rpc, table, keys).expect("ets:info");
    let r = test_ref();
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("id")),
        Term::Reference(r.clone()),
    )]);
    let result = parser
        .parse(reply)
        .expect("parse ets id (ref)")
        .expect("table exists");
    assert_eq!(
        result.id,
        Some(EtsTableId::Reference(r)),
        "the decoded id must be the supplied reference"
    );
}

#[test]
fn ets_info_id_named_atom() {
    // Compatibility acceptance, not a producer claim: OTP 23+ returns a
    // reference-typed `tid()` for the `id` key (see the parser's comment),
    // but the decoder also accepts an atom shape defensively because that
    // form appears in `ets:all/0` output and as a call argument. This test
    // pins the defensive decode path only.
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("t"));
    let keys = EtsInfoKeys(vec![EtsInfoKey::Id]);
    let (_, _, parser) = erly_inspect::cluster::ets::info(&mut rpc, table, keys).expect("ets:info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("id")),
        Term::Atom(Atom::known("t")),
    )]);
    let result = parser
        .parse(reply)
        .expect("parse ets id (atom)")
        .expect("table exists");
    assert!(
        matches!(&result.id, Some(EtsTableId::Name(a)) if a.as_str() == "t"),
        "{result:?}"
    );
}

#[test]
fn ets_info_id_malformed() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("t"));
    let keys = EtsInfoKeys(vec![EtsInfoKey::Id]);
    let (_, _, parser) = erly_inspect::cluster::ets::info(&mut rpc, table, keys).expect("ets:info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("id")),
        Term::Integer(42),
    )]);
    let err = parser.parse(reply).expect_err("integer id should fail");
    match err {
        ReplyParseError::UnexpectedShape { context, got } => {
            assert_eq!(context, "ets:info id");
            assert_eq!(
                got,
                TermDescription::Integer,
                "the rejected integer must be described"
            );
        }
        other => panic!("expected UnexpectedShape for ets:info id, got {other:?}"),
    }
}

#[test]
fn ets_info_named_table_true() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("t"));
    let keys = EtsInfoKeys(vec![EtsInfoKey::NamedTable]);
    let (_, _, parser) = erly_inspect::cluster::ets::info(&mut rpc, table, keys).expect("ets:info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("named_table")),
        Term::Atom(Atom::known("true")),
    )]);
    let result = parser
        .parse(reply)
        .expect("parse ets named_table")
        .expect("table exists");
    assert_eq!(result.named_table, Some(true));
}

#[test]
fn ets_info_named_table_false() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("t"));
    let keys = EtsInfoKeys(vec![EtsInfoKey::NamedTable]);
    let (_, _, parser) = erly_inspect::cluster::ets::info(&mut rpc, table, keys).expect("ets:info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("named_table")),
        Term::Atom(Atom::known("false")),
    )]);
    let result = parser
        .parse(reply)
        .expect("parse ets named_table false")
        .expect("table exists");
    assert_eq!(result.named_table, Some(false));
}

#[test]
fn ets_info_node_atom() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("t"));
    let keys = EtsInfoKeys(vec![EtsInfoKey::Node]);
    let (_, _, parser) = erly_inspect::cluster::ets::info(&mut rpc, table, keys).expect("ets:info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("node")),
        Term::Atom(Atom::known("mynode@host")),
    )]);
    let result = parser
        .parse(reply)
        .expect("parse ets node")
        .expect("table exists");
    assert!(
        matches!(&result.node, Some(a) if a.as_str() == "mynode@host"),
        "{result:?}"
    );
}

#[test]
fn ets_info_decentralized_counters_true() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("t"));
    let keys = EtsInfoKeys(vec![EtsInfoKey::DecentralizedCounters]);
    let (_, _, parser) = erly_inspect::cluster::ets::info(&mut rpc, table, keys).expect("ets:info");
    let reply = make_list(vec![tuple2(
        Term::Atom(Atom::known("decentralized_counters")),
        Term::Atom(Atom::known("true")),
    )]);
    let result = parser
        .parse(reply)
        .expect("parse ets decentralized_counters")
        .expect("table exists");
    assert_eq!(result.decentralized_counters, Some(true));
}

// ---------------------------------------------------------------------------
// ets::info -- missing key in reply is silently skipped (field stays None)
// ---------------------------------------------------------------------------

#[test]
fn ets_info_absent_key_leaves_field_none() {
    // Request two keys: `size` and `memory`. The reply only contains `size`.
    // The missing `memory` key must silently be skipped (continue path in
    // parse_info), leaving EtsInfo::memory as None.
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("t"));
    let keys = EtsInfoKeys(vec![EtsInfoKey::Size, EtsInfoKey::Memory]);
    let (_, _, parser) = erly_inspect::cluster::ets::info(&mut rpc, table, keys).expect("ets:info");
    let reply = make_list(vec![tuple2(Term::Atom(Atom::known("size")), int(42))]);
    let result = parser
        .parse(reply)
        .expect("absent key should not error")
        .expect("table exists");
    assert_eq!(result.size, Some(42));
    assert_eq!(result.memory, None);
}

#[test]
fn ets_info_parser_classifies_badrpc() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("t"));
    let (_, _, parser) =
        erly_inspect::cluster::ets::info(&mut rpc, table, EtsInfoKeys::default_set())
            .expect("ets:info");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "ets:info/1",
        "nodedown",
    );
}

// ---------------------------------------------------------------------------
// ets::fixed / ets::fixation (ets:info/2 fixation keys)
// ---------------------------------------------------------------------------

#[test]
fn ets_fixed_true() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::ets::fixed(&mut rpc, EtsTableId::Name(Atom::known("t")))
            .expect("ets:fixed");
    let result = parser
        .parse(Term::Atom(Atom::known("true")))
        .expect("parse fixed");
    assert_eq!(result, Some(true));
}

#[test]
fn ets_fixed_false() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::ets::fixed(&mut rpc, EtsTableId::Name(Atom::known("t")))
            .expect("ets:fixed");
    let result = parser
        .parse(Term::Atom(Atom::known("false")))
        .expect("parse fixed");
    assert_eq!(result, Some(false));
}

#[test]
fn ets_fixed_undefined_is_none() {
    // `undefined` (table does not exist) maps to Ok(None), distinct from an
    // unfixed table (Some(false)).
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::ets::fixed(&mut rpc, EtsTableId::Name(Atom::known("gone")))
            .expect("ets:fixed");
    let result = parser
        .parse(Term::Atom(Atom::known("undefined")))
        .expect("parse undefined");
    assert_eq!(result, None);
}

#[test]
fn ets_fixation_not_fixed() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::ets::fixation(&mut rpc, EtsTableId::Name(Atom::known("t")))
            .expect("ets:fixation");
    let result = parser
        .parse(Term::Atom(Atom::known("false")))
        .expect("parse fixation");
    assert_eq!(result, Some(EtsFixation::NotFixed));
}

#[test]
fn ets_fixation_undefined_is_none() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::ets::fixation(&mut rpc, EtsTableId::Name(Atom::known("gone")))
            .expect("ets:fixation");
    let result = parser
        .parse(Term::Atom(Atom::known("undefined")))
        .expect("parse undefined");
    assert_eq!(result, None);
}

#[test]
fn ets_fixation_fixed_with_holders() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::ets::fixation(&mut rpc, EtsTableId::Name(Atom::known("t")))
            .expect("ets:fixation");
    // {FixationTime, [{Pid, RefCount}]} -- monotonic time is large, so a BigInt
    // exercises the signed-integer path.
    let holder = test_pid();
    let reply = tuple2(
        int(-1_000_000_000_000),
        make_list(vec![tuple2(Term::Pid(holder.clone()), int(2))]),
    );
    let result = parser.parse(reply).expect("parse fixation");
    match result {
        Some(EtsFixation::Fixed {
            since_monotonic_time,
            holders,
        }) => {
            assert_eq!(since_monotonic_time, -1_000_000_000_000);
            assert_eq!(
                holders,
                vec![(holder, 2)],
                "holder identity and refcount must round-trip"
            );
        }
        other => panic!("expected Fixed, got {other:?}"),
    }
}

#[test]
fn ets_fixation_malformed_holder_errors() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::ets::fixation(&mut rpc, EtsTableId::Name(Atom::known("t")))
            .expect("ets:fixation");
    // Holder entry is not a {Pid, RefCount} 2-tuple.
    let reply = tuple2(int(0), make_list(vec![Term::Atom(Atom::known("bogus"))]));
    let err = parser
        .parse(reply)
        .expect_err("malformed holder should fail");
    match err {
        ReplyParseError::UnexpectedShape { context, got } => {
            assert_eq!(context, "ets:info fixation holder");
            assert_eq!(
                got,
                TermDescription::Atom("bogus".to_owned()),
                "the rejected holder entry must be described"
            );
        }
        other => panic!("expected UnexpectedShape for fixation holder, got {other:?}"),
    }
}

#[test]
fn ets_fixation_parsers_classify_badrpc() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("t"));
    let (_, _, parser) = erly_inspect::cluster::ets::fixed(&mut rpc, table.clone()).expect("fixed");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "ets:info/2 fixed",
        "nodedown",
    );

    let (_, _, parser) = erly_inspect::cluster::ets::fixation(&mut rpc, table).expect("fixation");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "ets:info/2 safe_fixed_monotonic_time",
        "nodedown",
    );
}

// ---------------------------------------------------------------------------
// code::all_loaded / code::module_status_all
// ---------------------------------------------------------------------------

#[test]
fn code_all_loaded_parses_modules() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::code::all_loaded(&mut rpc).expect("all_loaded");
    // Mix of a file-backed module (charlist path) and a preloaded module.
    let reply = make_list(vec![
        tuple2(
            Term::Atom(Atom::known("kernel")),
            charlist("/otp/lib/kernel/ebin/kernel.beam"),
        ),
        tuple2(
            Term::Atom(Atom::known("erlang")),
            Term::Atom(Atom::known("preloaded")),
        ),
    ]);
    let result = parser.parse(reply).expect("parse all_loaded");
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].module.as_str(), "kernel");
    assert_eq!(
        result[0].source,
        ModuleSource::File("/otp/lib/kernel/ebin/kernel.beam".into())
    );
    assert_eq!(result[1].module.as_str(), "erlang");
    assert_eq!(result[1].source, ModuleSource::Preloaded);
}

#[test]
fn code_all_loaded_classifies_codec_badrpc() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::code::all_loaded(&mut rpc).expect("all_loaded");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "code:all_loaded",
        "nodedown",
    );
}

#[test]
fn code_module_status_all_parses_statuses() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::code::module_status_all(&mut rpc).expect("module_status_all");
    let reply = make_list(vec![
        tuple2(
            Term::Atom(Atom::known("kernel")),
            Term::Atom(Atom::known("loaded")),
        ),
        tuple2(
            Term::Atom(Atom::known("my_app")),
            Term::Atom(Atom::known("modified")),
        ),
        tuple2(
            Term::Atom(Atom::known("old_app")),
            Term::Atom(Atom::known("removed")),
        ),
    ]);
    let result = parser.parse(reply).expect("parse module_status_all");
    assert_eq!(
        result,
        vec![
            (Atom::known("kernel"), ModuleStatus::Loaded),
            (Atom::known("my_app"), ModuleStatus::Modified),
            (Atom::known("old_app"), ModuleStatus::Removed),
        ],
        "each (module, status) pair must round-trip"
    );
}

// ---------------------------------------------------------------------------
// system::system_info
// ---------------------------------------------------------------------------

#[test]
fn system_info_parses_string_value() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::system::system_info(&mut rpc, SystemInfoKey::OtpRelease)
            .expect("system_info");
    let result = parser
        .parse(Term::Binary(b"28".to_vec()))
        .expect("parse otp_release");
    assert_eq!(result, SystemInfoValue::String("28".to_owned()));
}

#[test]
fn system_info_parses_charlist_value() {
    // The shape real OTP emits: `erlang:system_info(otp_release)` returns a
    // character list (`erts/emulator/beam/erl_bif_info.c` builds the stock
    // release as a string). Pinned OTP encodes it as ETF `STRING_EXT`
    // (tag 107; `term_to_binary("29")` yields `[131,107,0,2,50,57]`), which
    // the Rust decoder represents as a list of small integers
    // (`erly-etf`'s `Term::List`). The binary carrier above stays as
    // accepted compatibility coverage.
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::system::system_info(&mut rpc, SystemInfoKey::OtpRelease)
            .expect("system_info");
    let reply = make_list("29".bytes().map(Term::SmallInteger).collect());
    let result = parser.parse(reply).expect("parse otp_release charlist");
    assert_eq!(result, SystemInfoValue::String("29".to_owned()));
}

#[test]
fn system_info_parses_integer_value() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::system::system_info(&mut rpc, SystemInfoKey::ProcessCount)
            .expect("system_info");
    let result = parser.parse(int(42)).expect("parse process_count");
    // Post-ADR-0017: count-like keys decode to `UnsignedInteger`;
    // the signed `Integer` variant is reserved for `Creation` /
    // `StartTime`.
    assert_eq!(result, SystemInfoValue::UnsignedInteger(42));
}

#[test]
fn system_info_classifies_codec_badrpc() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::system::system_info(&mut rpc, SystemInfoKey::ProcessCount)
            .expect("system_info");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "erlang:system_info",
        "nodedown",
    );
}

// ---------------------------------------------------------------------------
// system::memory
// ---------------------------------------------------------------------------

#[test]
fn memory_parses_proplist() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::system::memory(&mut rpc).expect("memory");
    let reply = make_list(vec![
        tuple2(Term::Atom(Atom::known("total")), int(100_000)),
        tuple2(Term::Atom(Atom::known("processes")), int(10_000)),
        tuple2(Term::Atom(Atom::known("ets")), int(5_000)),
    ]);
    let result = parser.parse(reply).expect("parse memory");
    assert_eq!(result.total, Some(100_000));
    assert_eq!(result.processes, Some(10_000));
    assert_eq!(result.ets, Some(5_000));
    assert_eq!(result.system, None); // not in reply
}

#[test]
fn memory_rejects_non_list() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::system::memory(&mut rpc).expect("memory");
    let err = parser
        .parse(Term::Atom(Atom::known("oops")))
        .expect_err("bad reply");
    assert!(matches!(err, ReplyParseError::UnexpectedShape { .. }));
}

// ---------------------------------------------------------------------------
// system::statistics
// ---------------------------------------------------------------------------

#[test]
fn statistics_run_queue_parses_integer() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::system::statistics(&mut rpc, StatisticsKey::RunQueue)
            .expect("statistics");
    let result = parser.parse(int(3)).expect("parse run_queue");
    assert_eq!(result, StatisticsValue::Integer(3));
}

#[test]
fn statistics_reductions_parses_pair() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::system::statistics(&mut rpc, StatisticsKey::Reductions)
            .expect("statistics");
    let reply = tuple2(int(1000), int(50));
    let result = parser.parse(reply).expect("parse reductions");
    assert_eq!(result, StatisticsValue::Pair(1000, 50));
}

#[test]
fn statistics_garbage_collection_parses_tuple() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::system::statistics(&mut rpc, StatisticsKey::GarbageCollection)
            .expect("statistics");
    let reply = tuple3(int(10), int(500), int(0));
    let result = parser.parse(reply).expect("parse gc stats");
    assert_eq!(
        result,
        StatisticsValue::GarbageCollection {
            number_gcs: 10,
            words_reclaimed: 500,
        }
    );
}

#[test]
fn statistics_io_parses_nested_tuples() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::system::statistics(&mut rpc, StatisticsKey::Io).expect("statistics");
    let reply = tuple2(
        tuple2(Term::Atom(Atom::known("input")), int(1024)),
        tuple2(Term::Atom(Atom::known("output")), int(2048)),
    );
    let result = parser.parse(reply).expect("parse io stats");
    assert_eq!(
        result,
        StatisticsValue::Io {
            input: 1024,
            output: 2048,
        }
    );
}

#[test]
fn decoded_system_info_value_description_matches_decoded_value() {
    // Descriptions characterize the decoded value, not the raw wire carrier
    // it arrived in: a string value describes as a list regardless of
    // whether the wire carried a charlist or a binary.
    assert_eq!(
        describe_system_info_value(&SystemInfoValue::Boolean(false)),
        TermDescription::Atom("false".to_owned())
    );
    assert_eq!(
        describe_system_info_value(&SystemInfoValue::OsVersion(
            erly_inspect::system_info::OsVersion {
                major: 6,
                minor: 8,
                release: 0,
            }
        )),
        TermDescription::Tuple { arity: 3 }
    );
    assert_eq!(
        describe_system_info_value(&SystemInfoValue::OpaqueTerm(Term::Map(vec![]))),
        TermDescription::Map { entries: 0 }
    );
}

#[test]
fn decoded_statistics_value_description_retains_wire_shape() {
    assert_eq!(
        describe_statistics_value(&StatisticsValue::Pair(10, 2)),
        TermDescription::Tuple { arity: 2 }
    );
    assert_eq!(
        describe_statistics_value(&StatisticsValue::SchedulerWallTime(None)),
        TermDescription::Atom("undefined".to_owned())
    );
    assert_eq!(
        describe_statistics_value(&StatisticsValue::IntegerList(vec![1, 2, 3])),
        TermDescription::List { length: 3 }
    );
}

// ---------------------------------------------------------------------------
// system::system_flag
// ---------------------------------------------------------------------------

#[test]
fn system_flag_scheduler_wall_time_parses_previous_boolean() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::system::system_flag(&mut rpc, SystemFlag::SchedulerWallTime(true))
            .expect("system_flag");
    // OTP returns the previous boolean value as an atom.
    let result = parser
        .parse(Term::Atom(Atom::known("false")))
        .expect("parse system_flag previous");
    assert_eq!(result, SystemFlagPrevious::Boolean(false));
}

#[test]
fn system_flag_preserves_overflow_encode_error() {
    let mut rpc = test_rpc();
    let err = erly_inspect::cluster::system::system_flag(
        &mut rpc,
        SystemFlag::SchedulersOnline((i32::MAX as u32) + 1),
    )
    .expect_err("schedulers_online above i32::MAX is not encodable");
    assert!(matches!(
        err,
        ClusterError::SystemFlagValueOverflow {
            flag: "schedulers_online",
            value,
        } if value == (i32::MAX as u32) + 1
    ));
}

// ---------------------------------------------------------------------------
// system::schedulers_online
// ---------------------------------------------------------------------------

#[test]
fn schedulers_online_parses_u32() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::system::schedulers_online(&mut rpc).expect("schedulers");
    let result = parser.parse(int(4)).expect("parse schedulers_online");
    assert_eq!(result, 4u32);
}

#[test]
fn schedulers_online_overflow_u64_returns_error() {
    // Values beyond u32::MAX (e.g. u32::MAX + 1 = 4294967296 = 0x1_0000_0000)
    // must surface as an error rather than silently truncating.
    // Encode via BigInt (little-endian base-256): 0x1_0000_0000 -> [0,0,0,0,1].
    use erly_etf::{BigInt, Sign};
    let big = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0x00, 0x00, 0x00, 0x00, 0x01],
    });
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::system::schedulers_online(&mut rpc).expect("schedulers");
    let err = parser.parse(big).expect_err("u64 > u32::MAX must error");
    assert!(matches!(
        err,
        ReplyParseError::UnexpectedShape {
            got: TermDescription::Integer,
            ..
        }
    ));
}

#[test]
fn schedulers_online_wrong_value_shape_reports_typed_shape() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::system::schedulers_online(&mut rpc).expect("schedulers");
    let err = parser
        .parse(Term::Atom(Atom::known("unknown")))
        .expect_err("non-integer schedulers_online should fail");
    assert!(matches!(
        err,
        ReplyParseError::UnexpectedShape {
            got: TermDescription::Atom(_),
            ..
        }
    ));
}

// ---------------------------------------------------------------------------
// system::nodes
// ---------------------------------------------------------------------------

#[test]
fn nodes_parses_empty_list() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::system::nodes(&mut rpc).expect("nodes");
    let result = parser.parse(Term::Nil).expect("parse empty nodes");
    assert!(result.is_empty());
}

#[test]
fn nodes_parses_node_name_atoms() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::system::nodes(&mut rpc).expect("nodes");
    let reply = make_list(vec![Term::Atom(Atom::known("peer@127.0.0.1"))]);
    let result = parser.parse(reply).expect("parse nodes");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].as_str(), "peer@127.0.0.1");
}

#[test]
fn nodes_connected_emits_call_with_connected_arg() {
    // The wire shape must carry `[connected]` (a single-element atom list)
    // as the call args so OTP routes to `erlang:nodes/1` rather than
    // `erlang:nodes/0`; otherwise the call would return visible-only nodes
    // and hidden initiator peers would be missing from partition views.
    let mut rpc = test_rpc();
    let (_, msg, _) =
        erly_inspect::cluster::system::nodes_connected(&mut rpc).expect("nodes_connected");
    let erly_dist::DistMessage::RegSend { message, .. } = msg else {
        panic!("nodes_connected must emit RegSend, got {msg:?}");
    };
    // The $gen_call envelope is {'$gen_call', {From, Ref}, {call, M, F, A, GL}}.
    let Term::Tuple(envelope) = &message else {
        panic!("envelope must be a tuple, got {message:?}");
    };
    assert_eq!(envelope.len(), 3);
    let Term::Tuple(call_body) = &envelope[2] else {
        panic!("call body must be a tuple, got {:?}", envelope[2]);
    };
    // call_body = {call, erlang, nodes, [connected], GL}
    assert_eq!(call_body.len(), 5);
    assert!(matches!(&call_body[0], Term::Atom(a) if a.as_str() == "call"));
    assert!(matches!(&call_body[1], Term::Atom(a) if a.as_str() == "erlang"));
    assert!(matches!(&call_body[2], Term::Atom(a) if a.as_str() == "nodes"));
    let Term::List { elements, tail } = &call_body[3] else {
        panic!(
            "args must be a non-empty list with [connected], got {:?}",
            call_body[3]
        );
    };
    assert!(matches!(**tail, Term::Nil));
    assert_eq!(elements.len(), 1);
    assert!(matches!(&elements[0], Term::Atom(a) if a.as_str() == "connected"));
}

#[test]
fn nodes_connected_reuses_nodes_parser() {
    // Same reply shape as nodes/0 (proper list of node-name atoms), so the
    // parser is shared. Pin the contract to keep them in lock-step.
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::system::nodes_connected(&mut rpc).expect("nodes_connected");
    let reply = make_list(vec![Term::Atom(Atom::known("hidden_client@127.0.0.1"))]);
    let result = parser.parse(reply).expect("parse nodes_connected");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].as_str(), "hidden_client@127.0.0.1");
}

#[test]
fn nodes_rejects_invalid_node_name() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::system::nodes(&mut rpc).expect("nodes");
    // Atom "not_a_nodename" doesn't contain "@" so it's not a valid node name.
    let reply = make_list(vec![Term::Atom(Atom::known("not_a_nodename"))]);
    let err = parser.parse(reply).expect_err("bad node name should fail");
    assert!(matches!(
        err,
        ReplyParseError::BadNodeName {
            context: "nodes reply item",
            ..
        }
    ));
}

#[test]
fn system_node_parsers_classify_badrpc() {
    let mut rpc = test_rpc();
    let (_, _, parser) = erly_inspect::cluster::system::node(&mut rpc).expect("node");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "erlang:node/0",
        "nodedown",
    );

    let (_, _, parser) = erly_inspect::cluster::system::nodes(&mut rpc).expect("nodes");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "erlang:nodes/0,1",
        "nodedown",
    );
}

// ---------------------------------------------------------------------------
// system::nodes_filtered
// ---------------------------------------------------------------------------

#[test]
fn nodes_filtered_visible_parses_node_list() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::system::nodes_filtered(&mut rpc, NodeFilter::Visible)
            .expect("nodes_filtered");
    let reply = make_list(vec![Term::Atom(Atom::known("peer@127.0.0.1"))]);
    let result = parser.parse(reply).expect("parse nodes_filtered");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].as_str(), "peer@127.0.0.1");
}

#[test]
fn nodes_filtered_preserves_nested_filter_encode_error() {
    let mut rpc = test_rpc();
    let err = erly_inspect::cluster::system::nodes_filtered(
        &mut rpc,
        NodeFilter::Multi(vec![NodeFilter::Multi(vec![NodeFilter::Visible])]),
    )
    .expect_err("nested node filters are not encodable");
    assert!(matches!(err, ClusterError::NestedNodeFilter));
}

// ---------------------------------------------------------------------------
// String decoder (charlist edge cases)
// ---------------------------------------------------------------------------

#[test]
fn decode_string_handles_binary() {
    let mut rpc = test_rpc();
    // which_applications uses decode_string; use it as proxy.
    let (_, _, parser) =
        erly_inspect::cluster::app::which_applications(&mut rpc).expect("which_apps");
    let entry = tuple3(
        Term::Atom(Atom::known("k")),
        Term::Binary(b"hello".to_vec()),
        Term::Binary(b"1.0".to_vec()),
    );
    let result = parser.parse(make_list(vec![entry])).expect("binary string");
    assert_eq!(result[0].description, "hello");
}

#[test]
fn decode_string_handles_empty_nil() {
    let mut rpc = test_rpc();
    let (_, _, parser) =
        erly_inspect::cluster::app::which_applications(&mut rpc).expect("which_apps");
    let entry = tuple3(Term::Atom(Atom::known("k")), Term::Nil, Term::Nil);
    let result = parser.parse(make_list(vec![entry])).expect("nil strings");
    assert_eq!(result[0].description, "");
    assert_eq!(result[0].version, "");
}

// ---------------------------------------------------------------------------
// Session::drive -- NodeDown routing path
// ---------------------------------------------------------------------------
//
// `Session::drive` shares the `Status::Unknown -> NodeDown` routing shape
// with the other live inspection wrappers' drive loops. The
// `DistEvent::Closed` wiring in `erly_dist` + the matching handler in
// `erly_dist::rpc::Rpc::on_event` makes that routing reachable transparently:
// every event feeds through `rpc.on_event`, which on `Closed` calls
// `on_disconnect()` internally, draining pending state so the next
// `rpc.poll(pending_id)` returns `Status::Unknown`.

mod drive_loop_routing {
    use dreamvm_test_support::otp_harness::mock::MockAdapter;
    use erly_dist::rpc::{LocalCaller, Rpc};
    use erly_inspect::cluster::{Session, SessionError};
    use erly_symbols::NodeName;
    use std::time::Duration;

    fn test_rpc() -> Rpc {
        let caller =
            LocalCaller::try_from_raw(NodeName::parse("erly@host").expect("valid node name"), 7)
                .expect("nonzero literal");
        Rpc::new(caller, false)
    }

    /// `Status::Unknown -> SessionError::NodeDown` routing path.
    /// `MockAdapter::dropping_after_send` records the outgoing call
    /// envelope, then on the next `poll` emits `DistEvent::Closed`.
    /// `Rpc::on_event` handles `Closed` by calling `on_disconnect`
    /// internally, draining pending state; `rpc.poll(pending_id)` then
    /// returns `Status::Unknown`, which `Session::drive` surfaces as
    /// `SessionError::NodeDown`. The harness's `MockAdapter` is the same
    /// mock used by the other live inspection wrappers' parallel routing
    /// tests; cluster shares it now that the `Adapter` trait lives in
    /// `erly_dist`.
    #[test]
    fn channel_close_after_send_surfaces_as_node_down() {
        let mut rpc = test_rpc();
        let (mut adapter, _sent) = MockAdapter::dropping_after_send();
        let mut session = Session::new(&mut rpc, &mut adapter);

        let result = session.process_list(Duration::from_secs(1));
        assert!(
            matches!(
                result,
                Err(SessionError::NodeDown {
                    reason: Some(erly_dist::NodeDownReason::ConnectionClosed),
                })
            ),
            "expected SessionError::NodeDown with the mock's ConnectionClosed \
             reason after channel closure, got {result:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// ets::first_keys parser unit tests
// ---------------------------------------------------------------------------

#[test]
fn ets_first_keys_parser_happy_path() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("my_table"));
    let (_, _, parser) =
        erly_inspect::cluster::ets::first_keys(&mut rpc, table, 3).expect("first_keys");

    // {ok, [key1, key2]}
    let reply = Term::Tuple(vec![
        Term::Atom(Atom::known("ok")),
        make_list(vec![
            Term::Atom(Atom::known("key1")),
            Term::Atom(Atom::known("key2")),
        ]),
    ]);
    let keys = parser.parse(reply).expect("parse ok");
    assert_eq!(keys.len(), 2);
    assert!(matches!(&keys[0], Term::Atom(a) if a.as_str() == "key1"));
    assert!(matches!(&keys[1], Term::Atom(a) if a.as_str() == "key2"));
}

#[test]
fn ets_first_keys_parser_empty_list() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("empty"));
    let (_, _, parser) =
        erly_inspect::cluster::ets::first_keys(&mut rpc, table, 10).expect("first_keys");

    // {ok, []}
    let reply = Term::Tuple(vec![Term::Atom(Atom::known("ok")), Term::Nil]);
    let keys = parser.parse(reply).expect("parse empty");
    assert!(keys.is_empty());
}

#[test]
fn ets_first_keys_parser_error_tuple() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("gone"));
    let (_, _, parser) =
        erly_inspect::cluster::ets::first_keys(&mut rpc, table, 5).expect("first_keys");

    // {error, badarg}: companion returned a documented failure; must surface
    // as RemoteError (not UnexpectedShape) so callers can distinguish remote
    // protocol failures from malformed wire shapes.
    let reply = Term::Tuple(vec![
        Term::Atom(Atom::known("error")),
        Term::Atom(Atom::known("badarg")),
    ]);
    let err = parser.parse(reply).expect_err("error tuple should fail");
    assert!(
        matches!(
            err,
            ReplyParseError::RemoteError {
                context: "erly_companion:ets_first_keys",
                reason: TermDescription::Atom(ref reason),
            } if reason == "badarg"
        ),
        "the remote reason must be retained alongside the context, got: {err:?}"
    );
}

#[test]
fn ets_first_keys_parser_malformed_shape() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("tab"));
    let (_, _, parser) =
        erly_inspect::cluster::ets::first_keys(&mut rpc, table, 2).expect("first_keys");

    // Just an atom (not a tuple)
    let reply = Term::Atom(Atom::known("weird"));
    let err = parser
        .parse(reply)
        .expect_err("malformed reply should fail");
    assert!(
        matches!(
            err,
            ReplyParseError::UnexpectedShape {
                context: "erly_companion:ets_first_keys reply",
                ..
            }
        ),
        "got: {err:?}"
    );
}

#[test]
fn ets_first_keys_parser_classifies_badrpc() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("tab"));
    let (_, _, parser) =
        erly_inspect::cluster::ets::first_keys(&mut rpc, table, 2).expect("first_keys");
    assert_badrpc(
        parser.parse(badrpc("nodedown")).expect_err("badrpc"),
        "erly_companion:ets_first_keys/2",
        "nodedown",
    );
}

#[test]
fn ets_first_keys_encodes_large_max_as_canonical_bigint() {
    let mut rpc = test_rpc();
    let table = EtsTableId::Name(Atom::known("large"));
    let (_, msg, _) =
        erly_inspect::cluster::ets::first_keys(&mut rpc, table, (i32::MAX as usize) + 1)
            .expect("first_keys");
    let erly_dist::DistMessage::RegSend { message, .. } = msg else {
        panic!("first_keys must emit RegSend, got {msg:?}");
    };
    let Term::Tuple(envelope) = &message else {
        panic!("envelope must be a tuple, got {message:?}");
    };
    let Term::Tuple(call_body) = &envelope[2] else {
        panic!("call body must be a tuple, got {:?}", envelope[2]);
    };
    let Term::List { elements, tail } = &call_body[3] else {
        panic!("args must be a proper list, got {:?}", call_body[3]);
    };
    assert!(matches!(**tail, Term::Nil));
    assert_eq!(elements.len(), 2);
    let Term::BigInt(max) = &elements[1] else {
        panic!("large max must encode as BigInt, got {:?}", elements[1]);
    };
    assert_eq!(max.sign, erly_etf::Sign::Positive);
    assert_eq!(max.digits, vec![0x00, 0x00, 0x00, 0x80]);
}

// ---------------------------------------------------------------------------
// Session codec delegation tests via MockAdapter
// ---------------------------------------------------------------------------

mod session_codec_delegation {
    use dreamvm_test_support::otp_harness::mock::{MockAdapter, atom_term};
    use erly_dist::rpc::{LocalCaller, Rpc};
    use erly_etf::Term;
    use erly_inspect::cluster::{ReplyParseError, Session, SessionError};
    use erly_inspect::net_kernel::{NameDomain, NameType, StartedKind};
    use erly_symbols::{Atom, NodeName, Pid};
    use std::time::Duration;

    fn test_rpc() -> Rpc {
        let caller =
            LocalCaller::try_from_raw(NodeName::parse("erly@host").expect("valid node name"), 7)
                .expect("nonzero literal");
        Rpc::new(caller, false)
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

    fn make_pid() -> Pid {
        Pid::new(Atom::known("erly@host"), 1, 0, 1)
    }

    // -----------------------------------------------------------------------
    // net_kernel_state
    // -----------------------------------------------------------------------

    #[test]
    fn net_kernel_state_happy_path() {
        let mut rpc = test_rpc();
        // OTP reply: #{started => static, name => 'peer@host', name_type => static,
        //              name_domain => longnames}
        let reply = Term::Map(vec![
            (atom_term("started"), atom_term("static")),
            (atom_term("name"), atom_term("peer@host")),
            (atom_term("name_type"), atom_term("static")),
            (atom_term("name_domain"), atom_term("longnames")),
        ]);
        let (mut adapter, _sent) = MockAdapter::new(vec![reply]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let state = session
            .net_kernel_state(Duration::from_secs(1))
            .expect("net_kernel_state");
        assert!(matches!(state.started, StartedKind::Static));
        assert_eq!(state.name.as_ref().map(|a| a.as_str()), Some("peer@host"));
        // The rest of the reply map flows through the cluster route too.
        assert!(matches!(state.name_type, Some(NameType::Static)));
        assert!(matches!(state.name_domain, Some(NameDomain::Longnames)));
    }

    #[test]
    fn net_kernel_state_malformed_surfaces_as_bad_reply_net_kernel_error() {
        let mut rpc = test_rpc();
        // Return a non-map term -- should surface as BadReply with NetKernel inner.
        let reply = Term::Atom(Atom::known("not_a_map"));
        let (mut adapter, _sent) = MockAdapter::new(vec![reply]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let err = session
            .net_kernel_state(Duration::from_secs(1))
            .expect_err("should fail");
        assert!(
            matches!(
                err,
                SessionError::BadReply {
                    reason: ReplyParseError::NetKernel(_)
                }
            ),
            "got: {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // peer_node_name
    // -----------------------------------------------------------------------

    #[test]
    fn peer_node_name_happy_path() {
        let mut rpc = test_rpc();
        let reply = atom_term("peer@remotehost");
        let (mut adapter, _sent) = MockAdapter::new(vec![reply]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let name = session
            .peer_node_name(Duration::from_secs(1))
            .expect("peer_node_name");
        match name {
            erly_inspect::net_kernel::NodenameOutcome::Named(a) => {
                assert_eq!(a.as_str(), "peer@remotehost")
            }
            erly_inspect::net_kernel::NodenameOutcome::Ignored => {
                panic!("expected Named, got Ignored")
            }
        }
    }

    // -----------------------------------------------------------------------
    // net_ticktime
    // -----------------------------------------------------------------------

    #[test]
    fn net_ticktime_happy_path() {
        let mut rpc = test_rpc();
        // OTP reply: 60 (SmallInteger)
        let reply = Term::SmallInteger(60);
        let (mut adapter, _sent) = MockAdapter::new(vec![reply]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let ticktime = session
            .net_ticktime(Duration::from_secs(1))
            .expect("net_ticktime");
        assert!(
            matches!(ticktime, erly_inspect::net_kernel::NetTicktime::Seconds(60)),
            "got: {ticktime:?}"
        );
    }

    // -----------------------------------------------------------------------
    // globally_registered_names
    // -----------------------------------------------------------------------

    #[test]
    fn globally_registered_names_happy_path() {
        let mut rpc = test_rpc();
        // global:registered_names/0 returns a list of names (arbitrary terms).
        let reply = make_list(vec![atom_term("my_service"), atom_term("other_service")]);
        let (mut adapter, _sent) = MockAdapter::new(vec![reply]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let names = session
            .globally_registered_names(Duration::from_secs(1))
            .expect("globally_registered_names");
        assert_eq!(names.len(), 2);
        assert!(matches!(&names[0], Term::Atom(a) if a.as_str() == "my_service"));
        assert!(matches!(&names[1], Term::Atom(a) if a.as_str() == "other_service"));
    }

    // -----------------------------------------------------------------------
    // whereis_globally
    // -----------------------------------------------------------------------

    #[test]
    fn whereis_globally_found() {
        let mut rpc = test_rpc();
        let pid = make_pid();
        let reply = Term::Pid(pid.clone());
        let (mut adapter, _sent) = MockAdapter::new(vec![reply]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let result = session
            .whereis_globally(atom_term("my_service"), Duration::from_secs(1))
            .expect("whereis_globally");
        assert!(result.is_some());
        assert_eq!(result.unwrap(), pid);
    }

    #[test]
    fn whereis_globally_not_found() {
        let mut rpc = test_rpc();
        // global:whereis_name returns `undefined` atom when not found.
        let reply = atom_term("undefined");
        let (mut adapter, _sent) = MockAdapter::new(vec![reply]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let result = session
            .whereis_globally(atom_term("missing_service"), Duration::from_secs(1))
            .expect("whereis_globally");
        assert!(result.is_none());
    }

    #[test]
    fn whereis_globally_malformed_surfaces_global_error() {
        let mut rpc = test_rpc();
        // Return an integer -- not a pid or atom.
        let reply = Term::SmallInteger(42);
        let (mut adapter, _sent) = MockAdapter::new(vec![reply]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let err = session
            .whereis_globally(atom_term("svc"), Duration::from_secs(1))
            .expect_err("should fail");
        assert!(
            matches!(
                err,
                SessionError::BadReply {
                    reason: ReplyParseError::Global(_)
                }
            ),
            "got: {err:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Session::probe_companion and Session::ets_first_keys integration
// ---------------------------------------------------------------------------

mod session_companion_tests {
    use dreamvm_test_support::otp_harness::mock::{MockAdapter, atom_term};
    use erly_dist::rpc::{LocalCaller, Rpc};
    use erly_etf::Term;
    use erly_inspect::cluster::ets::EtsTableId;
    use erly_inspect::cluster::{ClusterError, ReplyParseError, Session, SessionError};
    use erly_symbols::{Atom, NodeName};
    use std::time::Duration;

    fn test_rpc() -> Rpc {
        let caller =
            LocalCaller::try_from_raw(NodeName::parse("erly@host").expect("valid node name"), 7)
                .expect("nonzero literal");
        Rpc::new(caller, false)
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

    /// Extract each outgoing `rpc:call` the adapter recorded, in send
    /// order: `(module, function, args)` from the
    /// `{'$gen_call', _, {call, M, F, A, _}}` envelope.
    fn sent_calls(sent: &[erly_dist::DistMessage]) -> Vec<(String, String, Vec<Term>)> {
        sent.iter()
            .filter_map(|msg| {
                let erly_dist::DistMessage::RegSend { message, .. } = msg else {
                    return None;
                };
                let Term::Tuple(envelope) = message else {
                    return None;
                };
                let Term::Tuple(request) = &envelope[2] else {
                    return None;
                };
                let (Term::Atom(m), Term::Atom(f)) = (&request[1], &request[2]) else {
                    return None;
                };
                let args = match &request[3] {
                    Term::List { elements, .. } => elements.clone(),
                    Term::Nil => vec![],
                    _ => return None,
                };
                Some((m.as_str().to_owned(), f.as_str().to_owned(), args))
            })
            .collect()
    }

    /// code:which(erly_companion) -> `non_existing`: should surface
    /// CompanionRequired naming the missing module, and the sequence must
    /// exit before the companion ETS call is ever sent.
    #[test]
    fn companion_not_found_surfaces_companion_required() {
        let mut rpc = test_rpc();
        // First reply: code:which -> non_existing
        let (mut adapter, sent) = MockAdapter::new(vec![atom_term("non_existing")]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let table = EtsTableId::Name(Atom::known("my_table"));
        let err = session
            .ets_first_keys(table, 10, Duration::from_secs(1))
            .expect_err("should fail with CompanionRequired");
        match err {
            SessionError::Cluster(ClusterError::CompanionRequired { module }) => {
                assert_eq!(module.as_str(), "erly_companion");
            }
            other => panic!("expected CompanionRequired, got {other:?}"),
        }
        // Only the companion probe was sent; the ETS call is short-circuited.
        assert_eq!(
            sent_calls(&sent.lock().expect("sent lock")),
            vec![(
                "code".to_owned(),
                "which".to_owned(),
                vec![Term::Atom(Atom::known("erly_companion"))]
            )],
            "a missing companion must stop the sequence after the probe"
        );
    }

    /// code:which -> charlist path (the decoded shape of the STRING_EXT
    /// carrier OTP uses for a byte-valued path within the STRING_EXT
    /// limits; longer or non-byte lists travel as a plain list), then
    /// ets_first_keys -> {ok, [key1]}: happy path through the probe +
    /// actual call.
    #[test]
    fn companion_found_then_ets_first_keys_succeeds() {
        let mut rpc = test_rpc();
        let path = b"/lib/erly_companion/ebin/erly_companion.beam";
        let charlist_elems: Vec<Term> = path.iter().map(|&b| Term::SmallInteger(b)).collect();
        let probe_reply = Term::List {
            elements: charlist_elems,
            tail: Box::new(Term::Nil),
        };
        let ets_reply = Term::Tuple(vec![atom_term("ok"), make_list(vec![atom_term("key1")])]);
        let (mut adapter, sent) = MockAdapter::new(vec![probe_reply, ets_reply]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let table = EtsTableId::Name(Atom::known("my_table"));
        let keys = session
            .ets_first_keys(table, 10, Duration::from_secs(1))
            .expect("ets_first_keys");
        assert_eq!(keys.len(), 1);
        assert!(matches!(&keys[0], Term::Atom(a) if a.as_str() == "key1"));
        // Both RPC legs must have gone out, in order, addressed to the
        // companion probe and then the companion ETS verb.
        assert_eq!(
            sent_calls(&sent.lock().expect("sent lock")),
            vec![
                (
                    "code".to_owned(),
                    "which".to_owned(),
                    vec![Term::Atom(Atom::known("erly_companion"))]
                ),
                (
                    "erly_companion".to_owned(),
                    "ets_first_keys".to_owned(),
                    vec![Term::Atom(Atom::known("my_table")), Term::SmallInteger(10)]
                ),
            ],
            "probe and companion call must be issued in order"
        );
    }

    /// code:which -> `cover_compiled` atom: module is loaded under Cover.
    /// probe_companion should treat this as success (companion is reachable).
    #[test]
    fn companion_cover_compiled_is_treated_as_found() {
        let mut rpc = test_rpc();
        let probe_reply = atom_term("cover_compiled");
        let ets_reply = Term::Tuple(vec![atom_term("ok"), make_list(vec![atom_term("k")])]);
        let (mut adapter, _sent) = MockAdapter::new(vec![probe_reply, ets_reply]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let table = EtsTableId::Name(Atom::known("my_table"));
        let keys = session
            .ets_first_keys(table, 5, Duration::from_secs(1))
            .expect("cover_compiled companion should be accepted");
        assert_eq!(keys.len(), 1);
        assert!(matches!(&keys[0], Term::Atom(a) if a.as_str() == "k"));
    }

    /// code:which -> a list that is not a codepoint charlist (atom
    /// elements, non-Nil tail): NOT a filename under the typed contract
    /// shared with `code::parse_which_reply`, so the probe surfaces
    /// `BadReply` instead of treating any list as a location.
    #[test]
    fn probe_companion_rejects_non_charlist_list() {
        let mut rpc = test_rpc();
        let atoms_list = Term::List {
            elements: vec![atom_term("not"), atom_term("a"), atom_term("path")],
            tail: Box::new(Term::Nil),
        };
        let (mut adapter, _sent) = MockAdapter::new(vec![atoms_list]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let table = EtsTableId::Name(Atom::known("my_table"));
        let err = session
            .ets_first_keys(table, 10, Duration::from_secs(1))
            .expect_err("non-charlist list must not pass the probe");
        assert!(
            matches!(
                err,
                SessionError::BadReply {
                    reason: ReplyParseError::UnexpectedShape {
                        context: "code:which reply",
                        ..
                    }
                }
            ),
            "got: {err:?}"
        );
    }

    /// code:which -> improper list (non-Nil tail): rejected under the same
    /// typed filename contract.
    #[test]
    fn probe_companion_rejects_improper_list() {
        let mut rpc = test_rpc();
        let improper = Term::List {
            elements: vec![Term::SmallInteger(b'/')],
            tail: Box::new(atom_term("improper_tail")),
        };
        let (mut adapter, _sent) = MockAdapter::new(vec![improper]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let table = EtsTableId::Name(Atom::known("my_table"));
        let err = session
            .ets_first_keys(table, 10, Duration::from_secs(1))
            .expect_err("improper list must not pass the probe");
        assert!(
            matches!(
                err,
                SessionError::BadReply {
                    reason: ReplyParseError::UnexpectedShape {
                        context: "code:which reply",
                        ..
                    }
                }
            ),
            "got: {err:?}"
        );
    }

    /// code:which -> `{badrpc, {'EXIT', system_limit}}`: the remote `rex`
    /// process failed to execute the call. `probe_companion` must surface
    /// this as `SessionError::BadRpc(reason)` -- the same idiom `drive` and
    /// `drive_codec` already apply via `is_badrpc(&reply)`. Without that
    /// check the `{badrpc, _}` tuple falls through to the default arm and
    /// surfaces as `BadReply { UnexpectedShape }`, hiding the remote
    /// failure mode from the consumer.
    #[test]
    fn probe_companion_badrpc_surfaces_as_bad_rpc() {
        let mut rpc = test_rpc();
        let exit_reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
        let badrpc = Term::Tuple(vec![atom_term("badrpc"), exit_reason]);
        let (mut adapter, _sent) = MockAdapter::new(vec![badrpc]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let table = EtsTableId::Name(Atom::known("my_table"));
        let err = session
            .ets_first_keys(table, 10, Duration::from_secs(1))
            .expect_err("badrpc on probe should surface");
        match err {
            SessionError::BadRpc(reason) => {
                // The reason is the inner `{'EXIT', system_limit}` tuple.
                let Term::Tuple(elems) = &reason else {
                    panic!("expected EXIT tuple, got {reason:?}");
                };
                assert_eq!(elems.len(), 2);
                assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "EXIT"));
                assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "system_limit"));
            }
            other => panic!("expected SessionError::BadRpc, got {other:?}"),
        }
    }

    /// `ets_first_keys` runs two RPC round trips (companion probe + the
    /// actual call). They must share the caller-supplied deadline; the
    /// per-method deadlines used historically let the wall-clock budget
    /// grow to ~2x what the caller passed in. This test installs an
    /// adapter that pauses for ~half the caller's budget before delivering
    /// the probe reply, then withholds the second reply forever; the
    /// shared-deadline `ets_first_keys` must surface `Timeout` within a
    /// total wall-clock close to the caller's budget (not 1.5x it).
    #[test]
    fn ets_first_keys_uses_shared_deadline() {
        use dreamvm_test_support::otp_harness::mock::extract_alias;
        use erly_dist::{Adapter, DistEvent, DistMessage};
        use erly_etf::Term as ETerm;
        use erly_symbols::{Pid as MPid, Ref as MRef};
        use std::collections::VecDeque;
        use std::sync::Arc;
        use std::sync::Mutex;
        use std::time::Instant;

        /// Custom adapter: sleeps the per-reply delay before delivering
        /// each reply, then withholds further replies. Mirrors
        /// `MockAdapter`'s alias-reply synthesis but adds a per-reply
        /// wall-clock pause so tests can exercise deadline accounting.
        struct DelayingAdapter {
            sent: Arc<Mutex<Vec<DistMessage>>>,
            pending_alias: Option<(MRef, MPid)>,
            replies: VecDeque<(Duration, ETerm)>,
        }

        #[derive(Debug)]
        struct DelayingError(&'static str);
        impl std::fmt::Display for DelayingError {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "delaying-adapter: {}", self.0)
            }
        }
        impl std::error::Error for DelayingError {}

        impl Adapter for DelayingAdapter {
            type Error = DelayingError;
            type Waker = dreamvm_test_support::otp_harness::mock::MockWaker;

            fn waker(&self) -> Self::Waker {
                dreamvm_test_support::otp_harness::mock::MockWaker
            }

            fn negotiated_flags(&self) -> erly_dist::DFlags {
                erly_dist::DFlags::default()
            }

            fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
                if let Some(alias) = extract_alias(&msg) {
                    self.pending_alias = Some(alias);
                }
                self.sent.lock().unwrap().push(msg);
                Ok(())
            }

            fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, Self::Error> {
                let Some((delay, _)) = self.replies.front_mut() else {
                    // Script exhausted: block for the requested slice like
                    // the shared mock's idle branch, so the driver's poll
                    // slices pace the wait until the deadline fires instead
                    // of returning immediately in a spin loop.
                    if !timeout.is_zero() {
                        std::thread::sleep(timeout);
                    }
                    return Ok(vec![]);
                };
                if *delay > timeout {
                    if !timeout.is_zero() {
                        std::thread::sleep(timeout);
                    }
                    *delay -= timeout;
                    return Ok(vec![]);
                }
                if !delay.is_zero() {
                    std::thread::sleep(*delay);
                }
                let (_, reply_term) = self.replies.pop_front().expect("front just observed");
                let Some((alias_ref, from)) = self.pending_alias.take() else {
                    return Ok(vec![]);
                };
                let tag = ETerm::List {
                    elements: vec![ETerm::Atom(Atom::known("alias"))],
                    tail: Box::new(ETerm::Reference(alias_ref.clone())),
                };
                let message = ETerm::Tuple(vec![tag, reply_term]);
                Ok(vec![DistEvent::Message(Box::new(DistMessage::AliasSend {
                    from,
                    alias: alias_ref,
                    message,
                    trace_token: None,
                }))])
            }
        }

        let total_timeout = Duration::from_millis(400);
        let probe_delay = Duration::from_millis(200);
        // probe_reply: charlist path. The second reply slot is intentionally
        // absent so the ets call sees no reply and the deadline must fire.
        let path = b"/lib/erly_companion.beam";
        let charlist_elems: Vec<Term> = path.iter().map(|&b| Term::SmallInteger(b)).collect();
        let probe_reply = Term::List {
            elements: charlist_elems,
            tail: Box::new(Term::Nil),
        };
        let sent = Arc::new(Mutex::new(Vec::new()));
        let mut adapter = DelayingAdapter {
            sent: sent.clone(),
            pending_alias: None,
            replies: VecDeque::from(vec![(probe_delay, probe_reply)]),
        };

        let mut rpc = test_rpc();
        let mut session = Session::new(&mut rpc, &mut adapter);
        let table = EtsTableId::Name(Atom::known("my_table"));

        let started = Instant::now();
        let result = session.ets_first_keys(table, 10, total_timeout);
        let elapsed = started.elapsed();

        assert!(
            matches!(result, Err(SessionError::Timeout)),
            "expected Timeout, got {result:?}"
        );
        // The timeout must have fired on the ETS leg, not the probe leg:
        // both the probe and the ETS request must have reached the wire,
        // otherwise the test would pass without exercising the shared
        // deadline handoff between the two round trips.
        {
            let sent_lock = sent.lock().expect("sent lock");
            let calls = sent_calls(&sent_lock);
            assert_eq!(
                calls.len(),
                2,
                "probe and ETS requests must both be submitted, got {calls:?}"
            );
            assert_eq!(
                calls[1],
                (
                    "erly_companion".to_owned(),
                    "ets_first_keys".to_owned(),
                    vec![Term::Atom(Atom::known("my_table")), Term::SmallInteger(10)]
                ),
                "the deadline must expire while awaiting the ETS reply"
            );
        }
        // Shared deadline: elapsed approaches `total_timeout`. Two
        // independent deadlines would push elapsed to ~total_timeout +
        // probe_delay (a fresh budget on the ets call). Allow generous
        // slack for poll-loop quanta but stay well below the two-budget
        // floor.
        let two_budget_floor = total_timeout + probe_delay; // ~600ms
        let one_budget_ceiling = total_timeout + Duration::from_millis(150); // ~550ms
        assert!(
            elapsed < one_budget_ceiling,
            "elapsed {elapsed:?} exceeds caller's one-budget ceiling {one_budget_ceiling:?}; \
             two-budget floor was {two_budget_floor:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Session::system_info tolerates per-key badarg badrpc replies
// ---------------------------------------------------------------------------

mod session_system_info_badrpc {
    use dreamvm_test_support::otp_harness::mock::{MockAdapter, atom_term};
    use erly_dist::rpc::{LocalCaller, Rpc};
    use erly_etf::Term;
    use erly_inspect::cluster::{Session, SessionError};
    use erly_inspect::system_info::SystemInfoKey;
    use erly_symbols::{Atom, NodeName};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// Extract each outgoing `rpc:call` the adapter recorded, in send
    /// order: `(module, function, args)` from the
    /// `{'$gen_call', _, {call, M, F, A, _}}` envelope.
    fn sent_calls(sent: &[erly_dist::DistMessage]) -> Vec<(String, String, Vec<Term>)> {
        sent.iter()
            .filter_map(|msg| {
                let erly_dist::DistMessage::RegSend { message, .. } = msg else {
                    return None;
                };
                let Term::Tuple(envelope) = message else {
                    return None;
                };
                let Term::Tuple(request) = &envelope[2] else {
                    return None;
                };
                let (Term::Atom(m), Term::Atom(f)) = (&request[1], &request[2]) else {
                    return None;
                };
                let args = match &request[3] {
                    Term::List { elements, .. } => elements.clone(),
                    Term::Nil => vec![],
                    _ => return None,
                };
                Some((m.as_str().to_owned(), f.as_str().to_owned(), args))
            })
            .collect()
    }

    fn test_rpc() -> Rpc {
        let caller =
            LocalCaller::try_from_raw(NodeName::parse("erly@host").expect("valid node name"), 7)
                .expect("nonzero literal");
        Rpc::new(caller, false)
    }

    fn keys() -> [SystemInfoKey; 3] {
        [
            SystemInfoKey::OtpRelease,
            SystemInfoKey::ProcessCount,
            SystemInfoKey::SchedulersOnline,
        ]
    }

    fn otp_release_reply() -> Term {
        Term::Binary(b"29".to_vec())
    }

    fn schedulers_online_reply() -> Term {
        Term::SmallInteger(8)
    }

    fn sent_count(sent: &Arc<Mutex<Vec<erly_dist::DistMessage>>>) -> usize {
        sent.lock().expect("sent lock").len()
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

    fn tuple4(a: Term, b: Term, c: Term, d: Term) -> Term {
        Term::Tuple(vec![a, b, c, d])
    }

    /// A `badarg` exception reason, in the shapes OTP's `rpc:call/4`
    /// produces for remote failures: `{badrpc, {'EXIT', {badarg, Stack}}}`
    /// (error with stack) and `{badrpc, {'EXIT', badarg}}` (exit / argument
    /// error, `lib/kernel/src/rpc.erl::execute_call/3`), plus the bare
    /// `{badrpc, badarg}`, which `rpc:call/4` does not itself produce but
    /// which the classifier accepts as a robustness input.
    #[test]
    fn badarg_rejected_key_stays_none_and_remaining_keys_answer() {
        for badarg_reply in [
            tuple2(
                Term::Atom(Atom::known("badrpc")),
                tuple2(
                    Term::Atom(Atom::known("EXIT")),
                    tuple2(Term::Atom(Atom::known("badarg")), make_list(vec![])),
                ),
            ),
            tuple2(
                Term::Atom(Atom::known("badrpc")),
                Term::Atom(Atom::known("badarg")),
            ),
            tuple2(
                Term::Atom(Atom::known("badrpc")),
                tuple2(
                    Term::Atom(Atom::known("EXIT")),
                    Term::Atom(Atom::known("badarg")),
                ),
            ),
        ] {
            let mut rpc = test_rpc();
            let replies = vec![otp_release_reply(), badarg_reply, schedulers_online_reply()];
            let (mut adapter, sent) = MockAdapter::new(replies);
            let mut session = Session::new(&mut rpc, &mut adapter);

            let info = session
                .system_info(&keys(), Duration::from_secs(1))
                .expect("badarg on one key must not abort the slice");
            assert_eq!(info.otp_release, Some("29".to_owned()));
            assert_eq!(info.process_count, None);
            assert_eq!(info.schedulers_online, Some(8));
            assert_eq!(sent_count(&sent), 3, "every key in the slice is queried");
            // Each query carried its own key selector, in slice order.
            assert_eq!(
                sent_calls(&sent.lock().expect("sent lock")),
                vec![
                    (
                        "erlang".to_owned(),
                        "system_info".to_owned(),
                        vec![atom_term("otp_release")]
                    ),
                    (
                        "erlang".to_owned(),
                        "system_info".to_owned(),
                        vec![atom_term("process_count")]
                    ),
                    (
                        "erlang".to_owned(),
                        "system_info".to_owned(),
                        vec![atom_term("schedulers_online")]
                    ),
                ],
                "each key must be queried with its own selector, in slice order"
            );
        }
    }

    /// Not badarg shapes: `{badrpc, nodedown}`, an `undef` exception whose
    /// stacktrace merely names `badarg`, and a malformed non-badrpc reply
    /// each abort the whole call without querying later keys.
    #[test]
    fn other_errors_and_malformed_replies_short_circuit() {
        let nodedown = tuple2(
            Term::Atom(Atom::known("badrpc")),
            Term::Atom(Atom::known("nodedown")),
        );
        let undef_with_badarg_in_stack = tuple2(
            Term::Atom(Atom::known("badrpc")),
            tuple2(
                Term::Atom(Atom::known("EXIT")),
                tuple2(
                    Term::Atom(Atom::known("undef")),
                    make_list(vec![tuple4(
                        Term::Atom(Atom::known("badarg")),
                        Term::Atom(Atom::known("f")),
                        make_list(vec![]),
                        make_list(vec![]),
                    )]),
                ),
            ),
        );
        // A structured EXIT whose inner tuple does not have the documented
        // reason/stack arity (3 elements) is not the badarg form even though
        // its first element is the `badarg` atom: treating a field of such a
        // reply as "absent" would fabricate a missing field.
        let badarg_wrong_inner_arity = tuple2(
            Term::Atom(Atom::known("badrpc")),
            tuple2(
                Term::Atom(Atom::known("EXIT")),
                tuple4(
                    Term::Atom(Atom::known("badarg")),
                    make_list(vec![]),
                    Term::Atom(Atom::known("extra")),
                    Term::Atom(Atom::known("more")),
                ),
            ),
        );
        for second_reply in [
            nodedown,
            undef_with_badarg_in_stack,
            badarg_wrong_inner_arity,
        ] {
            let mut rpc = test_rpc();
            let replies = vec![otp_release_reply(), second_reply, schedulers_online_reply()];
            let (mut adapter, sent) = MockAdapter::new(replies);
            let mut session = Session::new(&mut rpc, &mut adapter);

            let err = session
                .system_info(&keys(), Duration::from_secs(1))
                .expect_err("non-badarg badrpc must abort the slice");
            assert!(
                matches!(err, SessionError::BadRpc(_)),
                "expected BadRpc, got {err:?}"
            );
            assert_eq!(sent_count(&sent), 2, "the 3rd key must not be sent");
        }

        // A malformed reply for ProcessCount is BadReply, never coerced to None.
        let mut rpc = test_rpc();
        let replies = vec![
            otp_release_reply(),
            Term::Atom(Atom::known("oops")),
            schedulers_online_reply(),
        ];
        let (mut adapter, sent) = MockAdapter::new(replies);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let err = session
            .system_info(&keys(), Duration::from_secs(1))
            .expect_err("malformed reply must abort the slice");
        assert!(
            matches!(err, SessionError::BadReply { .. }),
            "expected BadReply, got {err:?}"
        );
        assert_eq!(sent_count(&sent), 2);
    }
}

// ---------------------------------------------------------------------------
// Session admission gates: budget representability, expired budgets, and
// once-closed preflights on every blocking drive path
// ---------------------------------------------------------------------------

mod session_admission_gates {
    use dreamvm_test_support::otp_harness::mock::MockAdapter;
    use erly_dist::rpc::{LocalCaller, Rpc};
    use erly_dist::{DistEvent, NodeDownReason};
    use erly_etf::Term;
    use erly_inspect::cluster::{DistMessage, Session, SessionError};
    use erly_symbols::{Atom, NodeName};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    fn test_rpc() -> Rpc {
        let caller =
            LocalCaller::try_from_raw(NodeName::parse("erly@host").expect("valid node name"), 7)
                .expect("nonzero literal");
        Rpc::new(caller, false)
    }

    fn sent_count(sent: &Arc<Mutex<Vec<DistMessage>>>) -> usize {
        sent.lock().expect("sent lock").len()
    }

    /// A timeout whose absolute deadline is unrepresentable on this
    /// platform (`Instant + Duration` would overflow) must saturate at a
    /// far-future horizon instead of panicking inside the session.
    #[test]
    fn unrepresentable_timeout_saturates_instead_of_panicking() {
        let mut rpc = test_rpc();
        let (mut adapter, _sent) = MockAdapter::new(vec![Term::Atom(Atom::known("erly@host"))]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let peer = session
            .probe(Duration::MAX)
            .expect("saturated deadline still serves an immediate reply");
        assert_eq!(peer.as_str(), "erly@host");
    }

    /// An already-expired budget (zero duration) must refuse admission
    /// before the wire send on the plain drive path.
    #[test]
    fn expired_budget_refuses_admission_before_send() {
        let mut rpc = test_rpc();
        let (mut adapter, sent) = MockAdapter::new(vec![]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let err = session
            .probe(Duration::ZERO)
            .expect_err("zero budget must not be admitted");
        assert!(matches!(err, SessionError::Timeout), "got {err:?}");
        assert_eq!(sent_count(&sent), 0, "expired budget must not send");
    }

    /// The codec-delegated path (net_kernel/global verbs) shares the same
    /// admission gates: deadline computed at entry and checked before the
    /// send.
    #[test]
    fn drive_codec_checks_expired_budget_before_send() {
        let mut rpc = test_rpc();
        let (mut adapter, sent) = MockAdapter::new(vec![]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let err = session
            .net_kernel_state(Duration::ZERO)
            .expect_err("zero budget must not be admitted");
        assert!(matches!(err, SessionError::Timeout), "got {err:?}");
        assert_eq!(sent_count(&sent), 0, "expired budget must not send");
    }

    /// A once-closed connection observed before the call must surface the
    /// cached `NodeDown` reason on the codec-delegated path without a wire
    /// send (same preflight as the plain drive path).
    #[test]
    fn drive_codec_preflights_cached_close() {
        let mut rpc = test_rpc();
        rpc.on_event(DistEvent::Closed {
            reason: NodeDownReason::ConnectionClosed,
        });
        let (mut adapter, sent) = MockAdapter::new(vec![]);
        let mut session = Session::new(&mut rpc, &mut adapter);

        let err = session
            .net_kernel_state(Duration::from_secs(1))
            .expect_err("closed connection must not be admitted");
        match err {
            SessionError::NodeDown {
                reason: Some(NodeDownReason::ConnectionClosed),
            } => {}
            other => panic!("expected NodeDown with cached reason, got {other:?}"),
        }
        assert_eq!(sent_count(&sent), 0, "closed preflight must not send");
    }

    /// The companion probe shares the caller's shared deadline and the
    /// once-closed preflight: an expired budget or closed connection must
    /// refuse admission before the probe send.
    #[test]
    fn probe_companion_refuses_expired_budget_and_cached_close_before_send() {
        use erly_inspect::cluster::ets::EtsTableId;

        // Expired shared budget: the probe leg must not send.
        let mut rpc = test_rpc();
        let (mut adapter, sent) = MockAdapter::new(vec![]);
        let mut session = Session::new(&mut rpc, &mut adapter);
        let table = EtsTableId::Name(Atom::known("my_table"));
        let err = session
            .ets_first_keys(table, 10, Duration::ZERO)
            .expect_err("zero budget must not be admitted");
        assert!(matches!(err, SessionError::Timeout), "got {err:?}");
        assert_eq!(
            sent_count(&sent),
            0,
            "probe must not send on expired budget"
        );

        // Cached close: the probe leg must surface NodeDown, not Adapter(_).
        let mut rpc = test_rpc();
        rpc.on_event(DistEvent::Closed {
            reason: NodeDownReason::ConnectionClosed,
        });
        let (mut adapter, sent) = MockAdapter::new(vec![]);
        let mut session = Session::new(&mut rpc, &mut adapter);
        let table = EtsTableId::Name(Atom::known("my_table"));
        let err = session
            .ets_first_keys(table, 10, Duration::from_secs(1))
            .expect_err("closed connection must not be admitted");
        match err {
            SessionError::NodeDown {
                reason: Some(NodeDownReason::ConnectionClosed),
            } => {}
            other => panic!("expected NodeDown with cached reason, got {other:?}"),
        }
        assert_eq!(sent_count(&sent), 0, "closed preflight must not send");
    }
}
