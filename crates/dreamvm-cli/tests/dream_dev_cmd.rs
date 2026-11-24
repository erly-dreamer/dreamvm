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
    DevTopology, TerminalShortcut, apply_three_rung_config_plan_on_node,
    compute_three_rung_config_plan, detect_project_topology, discover_live_config_metadata,
    discover_new_dep_ebins, execute_terminal_shortcut, hot_mount_dep_ebin_on_node,
    parse_elixir_config_snapshot, parse_terminal_shortcut, render_dev_error_overlay_html,
};
use dreamvm_host_runtime::dev::OwnedTerm;
use dreamvm_host_runtime::dev_reload::DevCompileDiagnostic;
use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig};
use dreamvm_test::toolchain::{OtpInstallation, output_bounded};
use erly_symbols::Atom;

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

#[test]
fn multiline_and_module_keyed_elixir_configs_parse_and_deep_merge() {
    let src = r#"
import Config

# Multi-line module-keyed Phoenix endpoint block with '#' inside a string
config :my_app, MyAppWeb.Endpoint,
  url: [host: "localhost", path: "/api#v1"],
  http: [
    ip: {127, 0, 0, 1},
    port: 4000
  ],
  render_errors: %{
    formats: [:html, :json]
  }

# Repeated module-keyed block deep-merges keyword keys just like Config.Reader!
config :my_app, MyAppWeb.Endpoint,
  http: [port: 4002],
  server: true
"#;
    let snap = parse_elixir_config_snapshot(src).expect("parse multiline config");
    let app = snap.get("my_app").expect("my_app present");
    let ep = app
        .get("Elixir.MyAppWeb.Endpoint")
        .expect("module key normalized to Elixir.MyAppWeb.Endpoint");
    assert!(ep.contains("http: [port: 4002]"), "got: {ep}");
    assert!(ep.contains("server: true"), "got: {ep}");
    assert!(ep.contains("path: \"/api#v1\""), "got: {ep}");

    let status = execute_terminal_shortcut(TerminalShortcut::PrintCodeInfoStatus);
    assert!(status.contains("dev_epoch="));
}

#[test]
fn live_vm_executes_three_rung_config_changes_and_hot_mounts_new_dep_ebins() {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => {
            eprintln!("skip: requires mise-pinned OTP ({e})");
            return;
        }
        Err(e) => panic!("OTP discovery failed: {e}"),
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let erlc = otp.executable("erlc").expect("erlc");

    // 1. Build a real OTP application `live_cfg_app` implementing `config_change/3` + `bounced_app`!
    let live_ebin = tmp.path().join("live_cfg_app/ebin");
    let bounce_ebin = tmp.path().join("bounced_app/ebin");
    let dep_ebin = tmp.path().join("_build/dev/lib/hot_dep_probe/ebin");
    std::fs::create_dir_all(&live_ebin).unwrap();
    std::fs::create_dir_all(&bounce_ebin).unwrap();
    std::fs::create_dir_all(&dep_ebin).unwrap();

    let cb_erl = tmp.path().join("live_cfg_cb.erl");
    std::fs::write(
        &cb_erl,
        r#"-module(live_cfg_cb).
-export([start/2, stop/1, config_change/3]).
start(_Type, _Args) ->
    Pid = spawn(fun Loop() -> receive stop -> ok end end),
    {ok, Pid}.
stop(_State) -> ok.
config_change(Changed, New, Removed) ->
    persistent_term:put(live_cfg_change_log, {Changed, New, Removed}),
    ok.
"#,
    )
    .unwrap();
    let mut cmd1 = std::process::Command::new(&erlc);
    cmd1.arg("-o").arg(&live_ebin).arg(&cb_erl);
    assert!(
        output_bounded(&mut cmd1, Duration::from_secs(10))
            .status
            .success()
    );
    std::fs::write(
        live_ebin.join("live_cfg_app.app"),
        "{application, live_cfg_app, [{vsn, \"0.1.0\"}, {modules, [live_cfg_cb]}, {mod, {live_cfg_cb, []}}, {env, [{rate, 10}]}]}.\n",
    )
    .unwrap();

    let bounce_erl = tmp.path().join("bounced_cb.erl");
    std::fs::write(
        &bounce_erl,
        r#"-module(bounced_cb).
-export([start/2, stop/1]).
start(_Type, _Args) ->
    {ok, Pool} = application:get_env(bounced_app, pool_size),
    Count = persistent_term:get(bounced_starts, 0),
    persistent_term:put(bounced_starts, Count + 1),
    persistent_term:put(bounced_seen_pool, Pool),
    Pid = spawn(fun() -> receive stop -> ok end end),
    {ok, Pid}.
stop(_State) -> ok.
"#,
    )
    .unwrap();
    let mut cmd2 = std::process::Command::new(&erlc);
    cmd2.arg("-o").arg(&bounce_ebin).arg(&bounce_erl);
    assert!(
        output_bounded(&mut cmd2, Duration::from_secs(10))
            .status
            .success()
    );
    std::fs::write(
        bounce_ebin.join("bounced_app.app"),
        "{application, bounced_app, [{vsn, \"0.1.0\"}, {modules, [bounced_cb]}, {mod, {bounced_cb, []}}, {env, [{pool_size, 2}]}]}.\n",
    )
    .unwrap();

    // Also compile a brand-new dependency `hot_dep_probe` NOT initially on the VM's code path!
    let dep_erl = tmp.path().join("hot_dep_probe.erl");
    std::fs::write(
        &dep_erl,
        "-module(hot_dep_probe).\n-export([greeting/0]).\ngreeting() -> <<\"hot-mounted-ok\">>.\n",
    )
    .unwrap();
    let mut cmd3 = std::process::Command::new(&erlc);
    cmd3.arg("-o").arg(&dep_ebin).arg(&dep_erl);
    assert!(
        output_bounded(&mut cmd3, Duration::from_secs(10))
            .status
            .success()
    );
    std::fs::write(
        dep_ebin.join("hot_dep_probe.app"),
        "{application, hot_dep_probe, [{vsn, \"0.1.0\"}, {modules, [hot_dep_probe]}, {env, []}]}.\n",
    )
    .unwrap();

    let vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .library_dir(tmp.path())
            .start_application("live_cfg_app")
            .start_application("bounced_app"),
    )
    .expect("start VM");
    let node = vm.node();

    let meta = discover_live_config_metadata(node);
    assert!(
        meta.apps_with_config_change.contains("live_cfg_app"),
        "discover_live_config_metadata must detect live_cfg_cb:config_change/3"
    );
    assert!(!meta.apps_with_config_change.contains("bounced_app"));

    let old_cfg = parse_elixir_config_snapshot(
        "config :live_cfg_app, rate: 10\nconfig :bounced_app, pool_size: 2\n",
    )
    .unwrap();
    let new_cfg = parse_elixir_config_snapshot(
        "config :live_cfg_app, rate: 25, burst: 50\nconfig :bounced_app, pool_size: 16\n",
    )
    .unwrap();
    let plan = compute_three_rung_config_plan(&old_cfg, &new_cfg, &meta);
    let applied = apply_three_rung_config_plan_on_node(node, &new_cfg, &plan);
    assert_eq!(
        applied.len(),
        2,
        "expected 2 applied rungs, got {applied:?}"
    );

    // Verify Rung 1 updated `application:get_env(live_cfg_app, rate)` to 25 AND ran `config_change/3`!
    let (_ok, rate_val): (Atom, i64) = node
        .eval_blocking(
            "application",
            "get_env",
            &[
                OwnedTerm::from_atom(Atom::known("live_cfg_app")),
                OwnedTerm::from_atom(Atom::known("rate")),
            ],
            Duration::from_secs(2),
        )
        .expect("get_env rate");
    assert_eq!(rate_val, 25);

    type ConfigChangeLog = (Vec<(Atom, i64)>, Vec<(Atom, i64)>, Vec<Atom>);
    let (changed_list, added_list, _removed): ConfigChangeLog = node
        .eval_blocking(
            "persistent_term",
            "get",
            &[OwnedTerm::from_atom(Atom::known("live_cfg_change_log"))],
            Duration::from_secs(2),
        )
        .expect("persistent_term live_cfg_change_log");
    assert_eq!(changed_list, vec![(Atom::known("rate"), 25)]);
    assert_eq!(added_list, vec![(Atom::known("burst"), 50)]);

    // Verify Rung 2 bounced `bounced_app` (`bounced_starts == 2`) and observed `pool_size == 16`!
    let starts: i64 = node
        .eval_blocking(
            "persistent_term",
            "get",
            &[OwnedTerm::from_atom(Atom::known("bounced_starts"))],
            Duration::from_secs(2),
        )
        .expect("bounced_starts");
    let seen_pool: i64 = node
        .eval_blocking(
            "persistent_term",
            "get",
            &[OwnedTerm::from_atom(Atom::known("bounced_seen_pool"))],
            Duration::from_secs(2),
        )
        .expect("bounced_seen_pool");
    assert_eq!(starts, 2);
    assert_eq!(seen_pool, 16);

    // Verify live `deps` hot-mounting adds `hot_dep_probe/ebin` onto the live VM and calls `hot_dep_probe:greeting/0`!
    assert!(hot_mount_dep_ebin_on_node(
        node,
        None,
        None,
        "hot_dep_probe",
        &dep_ebin
    ));
    let greeting: String = node
        .eval_blocking(
            "hot_dep_probe",
            "greeting",
            &[] as &[i64],
            Duration::from_secs(2),
        )
        .expect("call hot-mounted module");
    assert_eq!(greeting, "hot-mounted-ok");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
