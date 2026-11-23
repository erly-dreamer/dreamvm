#![forbid(unsafe_code)]

//! End-to-end tests for `dreamvm dev` (`dev_cmd.rs`):
//! - CLI `--help` and `--once` execution across BEAM-outer and Rust-outer topologies,
//! - 3-rung `config/*.exs` diffing (`config_change/3`, targeted app bounce, `compile_env` recompile,
//!   and boot-only held-listener swap) + syntax error resilience,
//! - Live `deps` `ebin` discovery,
//! - Loopback **Polyglot Dev Error Overlay** HTTP server (`/overlay.js`, `/status.json`, HTML
//!   root-cause rendering, and auto-clear on clean save), and
//! - 1-key terminal shortcut mapping (`[r]`, `[k]`, `[R]`, `[f]`, `[s]`, `[w]`, `[o]`).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use dreamvm_cli::dev_cmd::{
    BeamBuildTool, ConfigEnvMetadata, ConfigReloadRung, DevOverlayServer, DevOverlayState,
    DevTopology, TerminalShortcut, compute_three_rung_config_plan, detect_project_topology,
    discover_new_dep_ebins, parse_elixir_config_snapshot, parse_terminal_shortcut,
    render_dev_error_overlay_html,
};
use dreamvm_dev_reload::DevCompileDiagnostic;

#[test]
fn detect_project_topology_distinguishes_mix_phoenix_gleam_rebar_and_rust_outer() {
    let tmp = tempfile::tempdir().expect("tempdir");

    let mix_dir = tmp.path().join("phx_app");
    std::fs::create_dir_all(mix_dir.join("lib/phx_app_web")).expect("mkdir");
    std::fs::write(
        mix_dir.join("mix.exs"),
        "defmodule PhxApp.MixProject do\n  use Mix.Project\n  def deps, do: [{:phoenix, \"~> 1.7\"}]\nend\n",
    )
    .expect("write mix.exs");
    assert_eq!(
        detect_project_topology(&mix_dir).expect("detect mix"),
        DevTopology::BeamOuter {
            root: mix_dir.canonicalize().unwrap(),
            tool: BeamBuildTool::Mix { is_phoenix: true },
        }
    );

    let gleam_dir = tmp.path().join("gleam_app");
    std::fs::create_dir_all(&gleam_dir).expect("mkdir");
    std::fs::write(gleam_dir.join("gleam.toml"), "name = \"gleam_app\"\n").expect("write gleam");
    assert_eq!(
        detect_project_topology(&gleam_dir).expect("detect gleam"),
        DevTopology::BeamOuter {
            root: gleam_dir.canonicalize().unwrap(),
            tool: BeamBuildTool::Gleam,
        }
    );

    let rebar_dir = tmp.path().join("erl_app");
    std::fs::create_dir_all(&rebar_dir).expect("mkdir");
    std::fs::write(
        rebar_dir.join("rebar.config"),
        "{erl_opts, [debug_info]}.\n",
    )
    .expect("write rebar.config");
    assert_eq!(
        detect_project_topology(&rebar_dir).expect("detect rebar"),
        DevTopology::BeamOuter {
            root: rebar_dir.canonicalize().unwrap(),
            tool: BeamBuildTool::Rebar3,
        }
    );

    let rust_dir = tmp.path().join("axum_host");
    std::fs::create_dir_all(rust_dir.join("src")).expect("mkdir");
    std::fs::write(
        rust_dir.join("Cargo.toml"),
        "[package]\nname = \"axum_host\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(rust_dir.join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    assert_eq!(
        detect_project_topology(&rust_dir).expect("detect rust outer"),
        DevTopology::RustOuter {
            root: rust_dir.canonicalize().unwrap(),
            package_name: "axum_host".to_owned(),
            bin_name: "axum_host".to_owned(),
        }
    );
}

#[test]
fn three_rung_config_diff_classifies_live_change_app_bounce_compile_env_and_boot_swap() {
    let old_src = r#"
config :logger, level: :info
config :my_worker, pool_size: 4
config :my_web, feature_flag: false
config :kernel, inet_dist_listen_min: 9100
"#;
    let new_src = r#"
config :logger, level: :debug
config :my_worker, pool_size: 8
config :my_web, feature_flag: true
config :kernel, inet_dist_listen_min: 9200
"#;

    let old_cfg = parse_elixir_config_snapshot(old_src).expect("parse old config");
    let new_cfg = parse_elixir_config_snapshot(new_src).expect("parse new config");

    let mut meta = ConfigEnvMetadata::default();
    meta.apps_with_config_change.insert("my_web".to_owned());
    meta.compile_env_readers.insert(
        ("my_web".to_owned(), "feature_flag".to_owned()),
        vec!["Elixir.MyWeb.Router".to_owned()],
    );

    let rungs = compute_three_rung_config_plan(&old_cfg, &new_cfg, &meta);

    // 1. `:kernel.inet_dist_listen_min` -> Rung 3b held-listener VM swap
    assert!(rungs.contains(&ConfigReloadRung::Rung3HeldListenerVmSwap {
        parameter: "kernel.inet_dist_listen_min".to_owned(),
    }));

    // 2. `:logger.level` -> Rung 1 live `config_change/3`
    assert!(rungs.contains(&ConfigReloadRung::Rung1LiveConfigChange {
        app: "logger".to_owned(),
        changed: vec![("level".to_owned(), ":debug".to_owned())],
        added: Vec::new(),
        removed: Vec::new(),
    }));

    // 3. `:my_worker.pool_size` -> Rung 2 targeted OTP application subtree bounce
    assert!(rungs.contains(&ConfigReloadRung::Rung2TargetedAppBounce {
        app: "my_worker".to_owned(),
        keys: vec!["pool_size".to_owned()],
    }));

    // 4. `:my_web.feature_flag` -> Rung 3a `compile_env` module recompile + Rung 1 live update
    assert!(rungs.contains(&ConfigReloadRung::Rung3CompileEnvRecompile {
        app: "my_web".to_owned(),
        keys: vec!["feature_flag".to_owned()],
        modules: vec!["Elixir.MyWeb.Router".to_owned()],
    }));

    // Bad save with unbalanced brackets returns a clean error without panicking!
    let broken = parse_elixir_config_snapshot("config :my_app, opts: [1, 2\n");
    assert!(broken.is_err());
}

#[test]
fn polyglot_dev_error_overlay_renders_root_cause_and_auto_clears_over_http() {
    let server = DevOverlayServer::start(0).expect("start overlay server");
    let addr = server.local_addr();

    let http_get = |path: &str| -> String {
        let mut s = TcpStream::connect(addr).expect("connect overlay");
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp
    };

    // Initial state is clean.
    let status0 = http_get("/status.json");
    assert!(status0.contains("\"status\":\"clean\""));

    // Publish a broken save with two diagnostics -> overlay highlights root cause & escapes HTML!
    server.publish_errors(
        "Rust",
        vec![
            DevCompileDiagnostic {
                file: "native/pricing/src/lib.rs".to_owned(),
                line: 18,
                column: 9,
                message: "mismatched types: expected `i64`, found `&str` <tag>".to_owned(),
                rendered: String::new(),
            },
            DevCompileDiagnostic {
                file: "native/pricing/src/lib.rs".to_owned(),
                line: 42,
                column: 5,
                message: "aborting due to 1 previous error".to_owned(),
                rendered: String::new(),
            },
        ],
    );

    let status1 = http_get("/status.json");
    assert!(status1.contains("\"status\":\"error\""));
    assert!(status1.contains("native/pricing/src/lib.rs:18:9"));
    assert!(status1.contains("&lt;tag&gt;"));

    let js = http_get("/overlay.js");
    assert!(js.contains("EventListener") && js.contains("/status.json"));

    // Next save is clean -> overlay auto-clears!
    server.clear();
    let status2 = http_get("/status.json");
    assert!(status2.contains("\"status\":\"clean\""));

    let clean_html = render_dev_error_overlay_html(&DevOverlayState::default());
    assert!(clean_html.contains("data-status=\"clean\""));
}

#[test]
fn discover_new_dep_ebins_and_terminal_shortcuts_cover_all_actions() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let jason_ebin = tmp.path().join("_build/dev/lib/jason/ebin");
    let finch_ebin = tmp.path().join("_build/dev/lib/finch/ebin");
    std::fs::create_dir_all(&jason_ebin).unwrap();
    std::fs::create_dir_all(&finch_ebin).unwrap();

    let mut known = BTreeSet::new();
    known.insert(jason_ebin);

    let newly_mounted = discover_new_dep_ebins(tmp.path(), &known);
    assert_eq!(newly_mounted, vec![("finch".to_owned(), finch_ebin)]);

    assert_eq!(
        parse_terminal_shortcut('r'),
        Some(TerminalShortcut::ReloadChanged)
    );
    assert_eq!(
        parse_terminal_shortcut('k'),
        Some(TerminalShortcut::KillStrandedOldPids)
    );
    assert_eq!(
        parse_terminal_shortcut('R'),
        Some(TerminalShortcut::FullZeroDropRebuild)
    );
    assert_eq!(
        parse_terminal_shortcut('f'),
        Some(TerminalShortcut::ForceBuildPrecompiled)
    );
    assert_eq!(
        parse_terminal_shortcut('s'),
        Some(TerminalShortcut::PrintCodeInfoStatus)
    );
    assert_eq!(
        parse_terminal_shortcut('w'),
        Some(TerminalShortcut::ExplainLastVerdict)
    );
    assert_eq!(
        parse_terminal_shortcut('o'),
        Some(TerminalShortcut::OpenInEditor)
    );
    assert_eq!(parse_terminal_shortcut('?'), None);

    // Also verify `dreamvm dev --help` and `dreamvm dev --once` via CLI binary!
    let mut help_cmd = assert_cmd::Command::cargo_bin("dreamvm").expect("dreamvm bin");
    help_cmd.args(["dev", "--help"]).assert().success();

    let mix_proj = tmp.path().join("zero_cfg_mix");
    std::fs::create_dir_all(&mix_proj).unwrap();
    std::fs::write(
        mix_proj.join("mix.exs"),
        "defmodule ZeroCfg.MixProject do\n  use Mix.Project\nend\n",
    )
    .unwrap();
    let _ = BTreeMap::<String, String>::new();

    #[cfg(all(unix, debug_assertions))]
    {
        let mut once_cmd = assert_cmd::Command::cargo_bin("dreamvm").expect("dreamvm bin");
        once_cmd
            .args(["dev", "--once", "--no-overlay"])
            .arg(&mix_proj)
            .assert()
            .success();
    }
}

#[cfg(unix)]
#[test]
fn sdk_take_or_bind_listener_transfers_socket_across_outer_generations_with_zero_drops() {
    use std::os::unix::net::UnixListener;

    let tmp = tempfile::tempdir().expect("tempdir");
    let reg_sock_path = tmp.path().join("register.sock");
    let handoff_sock_path = tmp.path().join("handoff.sock");
    let reg_listener = UnixListener::bind(&reg_sock_path).expect("bind register.sock");
    let handoff_listener = UnixListener::bind(&handoff_sock_path).expect("bind handoff.sock");

    // Generation 1 binds an ephemeral loopback listener and reports its descriptor to supervisor.
    let gen1_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind gen1");
    let bound_addr = gen1_listener.local_addr().expect("local_addr");
    {
        let reg_client = std::os::unix::net::UnixStream::connect(&reg_sock_path).expect("connect");
        dreamvm_host_runtime::dev::send_listener_scm_rights(
            &reg_client,
            &gen1_listener,
            &bound_addr.to_string(),
        )
        .expect("send_listener_scm_rights");
    }
    let (sup_reg_stream, _) = reg_listener.accept().expect("supervisor accept");
    let (held_label, held_listener) =
        dreamvm_host_runtime::dev::recv_listener_scm_rights(&sup_reg_stream)
            .expect("supervisor recv_listener_scm_rights");
    assert_eq!(held_label, bound_addr.to_string());

    // Queue a client connection BEFORE Generation 1 drops and BEFORE Generation 2 claims!
    let mut client =
        TcpStream::connect(bound_addr).expect("client connects with zero ECONNREFUSED");
    client.write_all(b"in-flight-request").expect("write req");
    drop(gen1_listener);

    // Supervisor serves `held_listener` over `handoff.sock` while Gen 2 calls `recv_listener_scm_rights`.
    let sup_thread = std::thread::spawn(move || {
        let (stream, _) = handoff_listener.accept().expect("accept handoff");
        dreamvm_host_runtime::dev::send_listener_scm_rights(&stream, &held_listener, &held_label)
            .expect("handoff send");
    });

    let gen2_stream =
        std::os::unix::net::UnixStream::connect(&handoff_sock_path).expect("gen2 connect");
    let (gen2_label, gen2_listener) =
        dreamvm_host_runtime::dev::recv_listener_scm_rights(&gen2_stream).expect("gen2 claim");
    sup_thread.join().expect("join supervisor");
    assert_eq!(gen2_label, bound_addr.to_string());
    assert_eq!(gen2_listener.local_addr().unwrap(), bound_addr);

    let (mut accepted, _) = gen2_listener.accept().expect("gen2 accepts queued client");
    let mut buf = [0u8; 17];
    accepted.read_exact(&mut buf).expect("read queued payload");
    assert_eq!(&buf, b"in-flight-request");
}
