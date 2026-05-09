//! Argument-parsing round-trip tests.
//!
//! Each test constructs a representative argv slice, parses it through
//! `clap::Parser::try_parse_from`, and asserts on the resulting struct.
//! These tests exercise the clap derive layer without any I/O.

use std::ffi::OsString;

fn os(s: &str) -> OsString {
    OsString::from(s)
}

fn argv(parts: &[&str]) -> Vec<OsString> {
    parts.iter().map(|s| os(s)).collect()
}

// ---------------------------------------------------------------------------
// nodes
// ---------------------------------------------------------------------------

#[test]
fn nodes_default_epmd() {
    let args = argv(&["rizer-explorer", "nodes"]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse nodes");
    // Just confirm the command variant.
    assert!(
        matches!(parsed.command, rizer_explorer::args::Commands::Nodes(_)),
        "expected Nodes command"
    );
}

#[test]
fn nodes_custom_epmd() {
    let args = argv(&["rizer-explorer", "nodes", "--epmd", "10.0.0.1:5678"]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse nodes epmd");
    if let rizer_explorer::args::Commands::Nodes(n) = parsed.command {
        assert_eq!(n.epmd, "10.0.0.1:5678");
    } else {
        panic!("expected Nodes");
    }
}

// ---------------------------------------------------------------------------
// process list
// ---------------------------------------------------------------------------

#[test]
fn process_list_requires_node() {
    let args = argv(&["rizer-explorer", "process", "list", "--node", "foo@bar"]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse process list");
    if let rizer_explorer::args::Commands::Process(rizer_explorer::args::ProcessCommands::List(l)) =
        parsed.command
    {
        assert_eq!(l.conn.node, "foo@bar");
    } else {
        panic!("expected Process::List");
    }
}

// ---------------------------------------------------------------------------
// process info
// ---------------------------------------------------------------------------

#[test]
fn process_info_with_pid_and_default_keys() {
    let args = argv(&[
        "rizer-explorer",
        "process",
        "info",
        "--node",
        "foo@bar",
        "--pid",
        "<0.100.0>",
    ]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse process info");
    if let rizer_explorer::args::Commands::Process(rizer_explorer::args::ProcessCommands::Info(i)) =
        parsed.command
    {
        assert_eq!(i.conn.node, "foo@bar");
        assert_eq!(i.pid, "<0.100.0>");
        assert!(i.keys.is_none());
    } else {
        panic!("expected Process::Info");
    }
}

#[test]
fn process_info_with_explicit_keys() {
    let args = argv(&[
        "rizer-explorer",
        "process",
        "info",
        "--node",
        "foo@bar",
        "--pid",
        "<0.1.0>",
        "--keys",
        "status,reductions",
    ]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse process info keys");
    if let rizer_explorer::args::Commands::Process(rizer_explorer::args::ProcessCommands::Info(i)) =
        parsed.command
    {
        assert_eq!(i.keys.as_deref(), Some("status,reductions"));
    } else {
        panic!("expected Process::Info");
    }
}

// ---------------------------------------------------------------------------
// process whereis
// ---------------------------------------------------------------------------

#[test]
fn process_whereis_with_name() {
    let args = argv(&[
        "rizer-explorer",
        "process",
        "whereis",
        "--node",
        "foo@bar",
        "--reg-name",
        "kernel_sup",
    ]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse process whereis");
    if let rizer_explorer::args::Commands::Process(
        rizer_explorer::args::ProcessCommands::Whereis(w),
    ) = parsed.command
    {
        assert_eq!(w.reg_name, "kernel_sup");
    } else {
        panic!("expected Process::Whereis");
    }
}

// ---------------------------------------------------------------------------
// process is-alive
// ---------------------------------------------------------------------------

#[test]
fn process_is_alive_with_pid() {
    let args = argv(&[
        "rizer-explorer",
        "process",
        "is-alive",
        "--node",
        "foo@bar",
        "--pid",
        "<0.42.0>",
    ]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse process is-alive");
    if let rizer_explorer::args::Commands::Process(
        rizer_explorer::args::ProcessCommands::IsAlive(a),
    ) = parsed.command
    {
        assert_eq!(a.pid, "<0.42.0>");
    } else {
        panic!("expected Process::IsAlive");
    }
}

// ---------------------------------------------------------------------------
// app list
// ---------------------------------------------------------------------------

#[test]
fn app_list_default() {
    let args = argv(&["rizer-explorer", "app", "list", "--node", "foo@bar"]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse app list");
    if let rizer_explorer::args::Commands::App(rizer_explorer::args::AppCommands::List(l)) =
        parsed.command
    {
        assert!(!l.loaded);
    } else {
        panic!("expected App::List");
    }
}

#[test]
fn app_list_loaded_flag() {
    let args = argv(&[
        "rizer-explorer",
        "app",
        "list",
        "--node",
        "foo@bar",
        "--loaded",
    ]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse app list --loaded");
    if let rizer_explorer::args::Commands::App(rizer_explorer::args::AppCommands::List(l)) =
        parsed.command
    {
        assert!(l.loaded);
    } else {
        panic!("expected App::List");
    }
}

// ---------------------------------------------------------------------------
// app tree
// ---------------------------------------------------------------------------

#[test]
fn app_tree_with_name() {
    let args = argv(&[
        "rizer-explorer",
        "app",
        "tree",
        "--node",
        "foo@bar",
        "--supervisor",
        "kernel_sup",
    ]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse app tree");
    if let rizer_explorer::args::Commands::App(rizer_explorer::args::AppCommands::Tree(t)) =
        parsed.command
    {
        assert_eq!(t.supervisor, "kernel_sup");
    } else {
        panic!("expected App::Tree");
    }
}

// ---------------------------------------------------------------------------
// ets list / info
// ---------------------------------------------------------------------------

#[test]
fn ets_list_parse() {
    let args = argv(&["rizer-explorer", "ets", "list", "--node", "foo@bar"]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse ets list");
    assert!(matches!(
        parsed.command,
        rizer_explorer::args::Commands::Ets(rizer_explorer::args::EtsCommands::List(_))
    ));
}

#[test]
fn ets_info_with_table() {
    let args = argv(&[
        "rizer-explorer",
        "ets",
        "info",
        "--node",
        "foo@bar",
        "--table",
        "inet_db",
    ]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse ets info");
    if let rizer_explorer::args::Commands::Ets(rizer_explorer::args::EtsCommands::Info(i)) =
        parsed.command
    {
        assert_eq!(i.table, "inet_db");
        assert!(i.keys.is_none());
    } else {
        panic!("expected Ets::Info");
    }
}

// ---------------------------------------------------------------------------
// system subcommands
// ---------------------------------------------------------------------------

#[test]
fn system_info_no_key() {
    let args = argv(&["rizer-explorer", "system", "info", "--node", "foo@bar"]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse system info");
    if let rizer_explorer::args::Commands::System(rizer_explorer::args::SystemCommands::Info(i)) =
        parsed.command
    {
        assert!(i.key.is_none());
    } else {
        panic!("expected System::Info");
    }
}

#[test]
fn system_info_with_key() {
    let args = argv(&[
        "rizer-explorer",
        "system",
        "info",
        "--node",
        "foo@bar",
        "--key",
        "otp_release",
    ]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse system info --key");
    if let rizer_explorer::args::Commands::System(rizer_explorer::args::SystemCommands::Info(i)) =
        parsed.command
    {
        assert_eq!(i.key.as_deref(), Some("otp_release"));
    } else {
        panic!("expected System::Info");
    }
}

#[test]
fn system_stats_with_key() {
    let args = argv(&[
        "rizer-explorer",
        "system",
        "stats",
        "--node",
        "foo@bar",
        "--key",
        "run_queue",
    ]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse system stats");
    if let rizer_explorer::args::Commands::System(rizer_explorer::args::SystemCommands::Stats(s)) =
        parsed.command
    {
        assert_eq!(s.key, "run_queue");
    } else {
        panic!("expected System::Stats");
    }
}

#[test]
fn system_schedulers_parse() {
    let args = argv(&[
        "rizer-explorer",
        "system",
        "schedulers",
        "--node",
        "foo@bar",
    ]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse system schedulers");
    assert!(matches!(
        parsed.command,
        rizer_explorer::args::Commands::System(rizer_explorer::args::SystemCommands::Schedulers(_))
    ));
}

#[test]
fn system_memory_parse() {
    let args = argv(&["rizer-explorer", "system", "memory", "--node", "foo@bar"]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse system memory");
    assert!(matches!(
        parsed.command,
        rizer_explorer::args::Commands::System(rizer_explorer::args::SystemCommands::Memory(_))
    ));
}

#[test]
fn connection_flags_defaults() {
    let args = argv(&["rizer-explorer", "process", "list", "--node", "foo@bar"]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse conn defaults");
    if let rizer_explorer::args::Commands::Process(rizer_explorer::args::ProcessCommands::List(l)) =
        parsed.command
    {
        assert_eq!(l.conn.connect_timeout, 5);
        assert_eq!(l.conn.rpc_timeout, 5);
        assert_eq!(l.conn.epmd, "127.0.0.1:4369");
        assert!(!l.conn.ipv6);
        assert!(l.conn.cookie.is_none());
        assert!(l.conn.name.is_none());
    } else {
        panic!("expected Process::List");
    }
}

#[test]
fn connection_flags_all_explicit() {
    let args = argv(&[
        "rizer-explorer",
        "process",
        "list",
        "--node",
        "foo@bar",
        "--cookie",
        "mysecret",
        "--epmd",
        "10.0.0.1:5000",
        "--name",
        "mylocal@127.0.0.1",
        "--connect-timeout",
        "10",
        "--rpc-timeout",
        "15",
        "--ipv6",
    ]);
    let parsed = rizer_explorer::cli::__parse_for_test(&args).expect("parse conn all flags");
    if let rizer_explorer::args::Commands::Process(rizer_explorer::args::ProcessCommands::List(l)) =
        parsed.command
    {
        assert_eq!(l.conn.cookie.as_deref(), Some("mysecret"));
        assert_eq!(l.conn.epmd, "10.0.0.1:5000");
        assert_eq!(l.conn.name.as_deref(), Some("mylocal@127.0.0.1"));
        assert_eq!(l.conn.connect_timeout, 10);
        assert_eq!(l.conn.rpc_timeout, 15);
        assert!(l.conn.ipv6);
    } else {
        panic!("expected Process::List");
    }
}
