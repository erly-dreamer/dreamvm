#![forbid(unsafe_code)]

//! End-to-end tests for `dreamvm dev` (`dev_cmd.rs`):
//! - CLI `--help` and `--once` execution across BEAM-outer and Rust-outer topologies,
//! - 3-rung `config/*.exs` diffing (`config_change/3`, targeted app bounce, `compile_env` and
//!   boot-only restart diagnostics) + syntax error resilience,
//! - Live `deps` `ebin` discovery,
//! - Loopback **Polyglot Dev Error Overlay** HTTP server (`/overlay.js`, `/status.json`, HTML
//!   root-cause rendering, and auto-clear on clean save), and
//! - 1-key terminal shortcut mapping (`[r]`, `[k]`, `[R]`, `[f]`, `[s]`, `[w]`, `[o]`).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

use dreamvm_cli::dev_cmd::{
    BeamBuildTool, ConfigEnvMetadata, ConfigReloadRung, ConfigSnapshot, ConfigValue, DepMount,
    DevOverlayServer, DevOverlayState, DevTopology, DiscoveredDep, TerminalShortcut,
    apply_three_rung_config_plan_on_node, compute_three_rung_config_plan, detect_project_topology,
    discover_live_config_metadata, discover_new_dep_ebins, execute_terminal_shortcut,
    hot_mount_dep_ebin_on_node, hot_mount_dep_ebins_on_node, parse_erlang_config_snapshot,
    parse_terminal_shortcut, read_live_config_on_node, render_dev_error_overlay_html,
};
use dreamvm_host_runtime::dev::OwnedTerm;
use dreamvm_host_runtime::dev_reload::DevCompileDiagnostic;
use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig};
use dreamvm_test::toolchain::{ElixirInstallation, OtpInstallation, output_bounded};

/// Helper constructing a `ConfigSnapshot` from `(app, &[(key, elixir_expr)])` pairs.
fn elixir_snapshot(entries: &[(&str, &[(&str, &str)])]) -> ConfigSnapshot {
    let mut out = ConfigSnapshot::new();
    for &(app, kvs) in entries {
        let map = out.entry(app.to_owned()).or_default();
        for &(k, v) in kvs {
            map.insert(k.to_owned(), ConfigValue::elixir(v));
        }
    }
    out
}

/// Config values are evaluated with `Code.eval_string/1`, so live VMs need Elixir.
fn elixir_lib_dir() -> std::path::PathBuf {
    ElixirInstallation::discover()
        .expect("mise-selected Elixir install is required")
        .root()
        .join("lib")
}
use erly_etf::Term;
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
            package_name: Some("axum_host".to_owned()),
            bin_name: "axum_host".to_owned(),
        }
    );
}

#[test]
fn three_rung_config_diff_classifies_live_change_app_bounce_compile_env_and_boot_swap() {
    let old_cfg = elixir_snapshot(&[
        ("logger", &[("level", ":info")]),
        ("my_worker", &[("pool_size", "4")]),
        ("my_web", &[("feature_flag", "false")]),
        ("kernel", &[("inet_dist_listen_min", "9100")]),
    ]);
    let new_cfg = elixir_snapshot(&[
        ("logger", &[("level", ":debug")]),
        ("my_worker", &[("pool_size", "8")]),
        ("my_web", &[("feature_flag", "true")]),
        ("kernel", &[("inet_dist_listen_min", "9200")]),
    ]);

    let mut meta = ConfigEnvMetadata::default();
    meta.apps_with_config_change.insert("my_web".to_owned());
    meta.compile_env_keys
        .insert(("my_web".to_owned(), "feature_flag".to_owned()));

    let rungs = compute_three_rung_config_plan(&old_cfg, &new_cfg, &meta);

    // The complete plan, in order: the held-listener VM swap diagnostic, the
    // live `config_change/3` for logger, the `compile_env` restart diagnostic
    // for my_web (which gets no live update or bounce), and the targeted
    // application bounce for my_worker.
    assert_eq!(
        rungs,
        vec![
            ConfigReloadRung::Rung3HeldListenerVmSwap {
                parameter: "kernel.inet_dist_listen_min".to_owned(),
            },
            ConfigReloadRung::Rung1LiveConfigChange {
                app: "logger".to_owned(),
                changed: vec![("level".to_owned(), ConfigValue::elixir(":debug"))],
                added: Vec::new(),
                removed: Vec::new(),
            },
            ConfigReloadRung::Rung3CompileEnvRestart {
                parameter: "my_web.feature_flag".to_owned(),
            },
            ConfigReloadRung::Rung2TargetedAppBounce {
                app: "my_worker".to_owned(),
                keys: vec!["pool_size".to_owned()],
            },
        ]
    );
}

#[test]
fn polyglot_dev_error_overlay_renders_root_cause_and_auto_clears_over_http() {
    let server = DevOverlayServer::start(0).expect("start overlay server");
    let addr = server.local_addr();

    // One GET: the response split into its status line, headers and body.
    let http_get = |path: &str| -> (String, Vec<String>, String) {
        let mut s = TcpStream::connect(addr).expect("connect overlay");
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        let (head, body) = resp.split_once("\r\n\r\n").expect("header/body separator");
        let mut lines = head.lines();
        let status_line = lines.next().expect("status line").to_owned();
        let headers: Vec<String> = lines.map(str::to_owned).collect();
        let declared = headers
            .iter()
            .find_map(|h| h.strip_prefix("Content-Length: "))
            .expect("Content-Length header");
        assert_eq!(
            declared.parse::<usize>().unwrap(),
            body.len(),
            "{path} body length"
        );
        (status_line, headers, body.to_owned())
    };
    // `/status.json` must answer 200 with a JSON content type and a JSON object.
    let status_json = |path: &str| -> serde_json::Value {
        let (status_line, headers, body) = http_get(path);
        assert_eq!(status_line, "HTTP/1.1 200 OK", "{path} status");
        assert!(
            headers
                .iter()
                .any(|h| h.eq_ignore_ascii_case("Content-Type: application/json; charset=utf-8")),
            "{path} must declare a JSON content type: {headers:?}"
        );
        serde_json::from_str(&body)
            .unwrap_or_else(|e| panic!("{path} body is not JSON: {e}: {body}"))
    };

    // Initial state is clean.
    assert_eq!(status_json("/status.json")["status"], "clean");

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

    let status1 = status_json("/status.json");
    assert_eq!(status1["status"], "error");
    let html = status1["html"].as_str().expect("overlay html");
    assert!(html.contains("native/pricing/src/lib.rs:18:9"), "{html}");
    assert!(html.contains("&lt;tag&gt;"), "{html}");
    assert!(
        !html.contains("<tag>"),
        "diagnostic text must be HTML-escaped: {html}"
    );

    let (js_status, _, js) = http_get("/overlay.js");
    assert_eq!(js_status, "HTTP/1.1 200 OK");
    assert!(js.contains("EventListener") && js.contains("/status.json"));

    // Next save is clean -> overlay auto-clears!
    server.clear();
    let status2 = status_json("/status.json");
    assert_eq!(status2["status"], "clean");
    assert!(
        status2["revision"].as_u64() > status1["revision"].as_u64(),
        "clearing must advance the revision: {status1} {status2}"
    );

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
    assert_eq!(
        newly_mounted,
        vec![DiscoveredDep {
            app: Ok(None),
            ebin: finch_ebin
        }],
        "a directory without an application resource is a library, not a startup identity"
    );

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
fn dev_overlay_server_retains_errors_per_subsystem_over_http() {
    let server = DevOverlayServer::start(0).expect("start overlay server");
    let addr = server.local_addr();
    let fetch_status = || -> serde_json::Value {
        let mut s = TcpStream::connect(addr).expect("connect overlay");
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        write!(
            s,
            "GET /status.json HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        let (_, body) = resp.split_once("\r\n\r\n").expect("header/body");
        serde_json::from_str(body).expect("json body")
    };

    server.set_subsystem_errors(
        "Rust",
        vec![DevCompileDiagnostic {
            file: "native/a/src/lib.rs".to_owned(),
            line: 10,
            column: 4,
            message: "rust mismatch".to_owned(),
            rendered: String::new(),
        }],
    );
    server.set_subsystem_errors(
        "Config",
        vec![DevCompileDiagnostic {
            file: "config/runtime.exs".to_owned(),
            line: 2,
            column: 1,
            message: "config error".to_owned(),
            rendered: String::new(),
        }],
    );
    let both = fetch_status();
    assert_eq!(both["status"], "error");
    let html_both = both["html"].as_str().unwrap();
    assert!(
        html_both.contains("rust mismatch") && html_both.contains("config error"),
        "{html_both}"
    );

    // Fixing Config clears ONLY Config; Rust remains active.
    server.clear_subsystem("Config");
    let rust_only = fetch_status();
    assert_eq!(rust_only["status"], "error");
    let html_rust = rust_only["html"].as_str().unwrap();
    assert!(html_rust.contains("rust mismatch"), "{html_rust}");
    assert!(!html_rust.contains("config error"), "{html_rust}");

    // Fixing Rust clears the overlay completely.
    server.clear_subsystem("Rust");
    assert_eq!(fetch_status()["status"], "clean");

    let status = execute_terminal_shortcut(TerminalShortcut::PrintCodeInfoStatus);
    assert!(status.contains("dev_epoch="));
}

#[test]
fn dependency_discovery_names_the_application_its_resource_declares() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let lib = tmp.path().join("_build/dev/lib");
    // The directory carries a version suffix and a name that differs from the application.
    let versioned = lib.join("renamed-1.2.0/ebin");
    std::fs::create_dir_all(&versioned).unwrap();
    std::fs::write(
        versioned.join("actual_name.app"),
        "{application, actual_name, []}.",
    )
    .unwrap();
    // Several resources: the one named like the directory wins.
    let many = lib.join("main_app-0.1.0/ebin");
    std::fs::create_dir_all(&many).unwrap();
    std::fs::write(many.join("main_app.app"), "{application, main_app, []}.").unwrap();
    std::fs::write(many.join("other.app"), "{application, other, []}.").unwrap();
    // Several resources and none matches: nothing is guessed, and the directory is not a library.
    let ambiguous = lib.join("ambiguous/ebin");
    std::fs::create_dir_all(&ambiguous).unwrap();
    std::fs::write(ambiguous.join("one.app"), "{application, one, []}.").unwrap();
    std::fs::write(ambiguous.join("two.app"), "{application, two, []}.").unwrap();

    let found = discover_new_dep_ebins(tmp.path(), &BTreeSet::new());
    let apps: Vec<_> = found
        .iter()
        .map(|dep| {
            (
                dep.ebin
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_owned(),
                dep.app.clone(),
            )
        })
        .collect();
    let ambiguous_error = apps[0]
        .1
        .clone()
        .expect_err("an ambiguous resource is an error");
    assert!(
        ambiguous_error.contains("one, two") && ambiguous_error.contains("none is named"),
        "{ambiguous_error}"
    );
    assert_eq!(
        apps[1..],
        vec![
            ("main_app-0.1.0".to_owned(), Ok(Some("main_app".to_owned()))),
            (
                "renamed-1.2.0".to_owned(),
                Ok(Some("actual_name".to_owned()))
            ),
        ]
    );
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
    %% Verify bounced_app's registered service is running (local per-app bounce finished before
    %% invoking live_cfg_app's callback rather than stopping all bounced apps across the plan).
    case whereis(bounced_srv) of
        undefined ->
            {error, bounced_service_stopped};
        SrvPid ->
            SrvPid ! {get_pool, self()},
            receive
                {pool, Pool} ->
                    persistent_term:put(live_cfg_saw_bounced_pool, Pool),
                    persistent_term:put(live_cfg_change_log, {Changed, New, Removed}),
                    ok
            after 2000 ->
                {error, bounced_service_timeout}
            end
    end.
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
    Pid = spawn(fun Loop() ->
        receive
            {get_pool, From} ->
                From ! {pool, Pool},
                Loop();
            stop -> ok
        end
    end),
    register(bounced_srv, Pid),
    {ok, Pid}.
stop(_State) ->
    case whereis(bounced_srv) of
        undefined -> ok;
        Pid ->
            unregister(bounced_srv),
            Pid ! stop,
            ok
    end.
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
            .library_dir(elixir_lib_dir())
            .library_dir(tmp.path())
            .start_application("live_cfg_app")
            .start_application("bounced_app"),
    )
    .expect("start VM");
    let node = vm.node();

    let meta = discover_live_config_metadata(node).expect("discover live config metadata");
    assert!(
        meta.apps_with_config_change.contains("live_cfg_app"),
        "discover_live_config_metadata must detect live_cfg_cb:config_change/3"
    );
    assert!(!meta.apps_with_config_change.contains("bounced_app"));

    let old_cfg = elixir_snapshot(&[
        ("live_cfg_app", &[("rate", "10")]),
        ("bounced_app", &[("pool_size", "2")]),
    ]);
    let new_cfg = elixir_snapshot(&[
        ("live_cfg_app", &[("rate", "25"), ("burst", "50")]),
        ("bounced_app", &[("pool_size", "16")]),
    ]);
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
    let saw_bounced_pool: i64 = node
        .eval_blocking(
            "persistent_term",
            "get",
            &[OwnedTerm::from_atom(Atom::known(
                "live_cfg_saw_bounced_pool",
            ))],
            Duration::from_secs(2),
        )
        .expect("live_cfg_saw_bounced_pool");
    assert_eq!(
        saw_bounced_pool, 16,
        "bounced_app must complete its local restart before live_cfg_app config_change/3 runs"
    );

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

    // A value that raises must leave the environment and the running application untouched,
    // even when another changed key in the same save is valid.
    let get_rate = || -> i64 {
        let (_ok, rate): (Atom, i64) = node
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
        rate
    };
    let raising_cfg = elixir_snapshot(&[
        (
            "live_cfg_app",
            &[("rate", "99"), ("boom", "raise(\"bad value\")")],
        ),
        ("bounced_app", &[("pool_size", "raise(\"bad value\")")]),
    ]);
    let raising_plan = compute_three_rung_config_plan(&new_cfg, &raising_cfg, &meta);
    let raising_actions = apply_three_rung_config_plan_on_node(node, &raising_cfg, &raising_plan);
    assert_eq!(raising_actions.len(), 2, "got {raising_actions:?}");
    assert!(
        raising_actions
            .iter()
            .all(|msg| msg.contains("skipped") && msg.contains("nothing applied")),
        "a failed evaluation must skip the whole application, got {raising_actions:?}"
    );
    assert_eq!(get_rate(), 25, "the valid key must not be written");
    let starts_after: i64 = node
        .eval_blocking(
            "persistent_term",
            "get",
            &[OwnedTerm::from_atom(Atom::known("bounced_starts"))],
            Duration::from_secs(2),
        )
        .expect("bounced_starts");
    assert_eq!(
        starts_after, 2,
        "the application must not be stopped or restarted"
    );

    // Verify live `deps` hot-mounting adds `hot_dep_probe/ebin` onto the live VM and calls `hot_dep_probe:greeting/0`!
    assert_eq!(
        hot_mount_dep_ebin_on_node(node, None, None, Some("hot_dep_probe"), &dep_ebin),
        Ok(DepMount::Started)
    );
    let greeting: String = node
        .eval_blocking(
            "hot_dep_probe",
            "greeting",
            &[] as &[i64],
            Duration::from_secs(2),
        )
        .expect("call hot-mounted module");
    assert_eq!(greeting, "hot-mounted-ok");

    // A failed mount reports its phase, and a module that cannot load leaves the path alone.
    let charlist = |path: &Path| {
        let chars: Vec<OwnedTerm> = path
            .to_string_lossy()
            .chars()
            .map(|c| OwnedTerm::from_i64(i64::from(u32::from(c))))
            .collect();
        OwnedTerm::encode(&chars).expect("encode path")
    };
    let on_code_path = |ebin: &Path| -> bool {
        // `code:del_path/1` is `true` only for a directory that was on the path.
        node.eval_blocking::<OwnedTerm, OwnedTerm>(
            "code",
            "del_path",
            &[charlist(ebin)],
            Duration::from_secs(3),
        )
        .expect("code:del_path/1")
        .decode::<bool>()
        .expect("boolean reply")
    };
    let corrupt_ebin = tmp.path().join("_build/dev/lib/corrupt_dep/ebin");
    std::fs::create_dir_all(&corrupt_ebin).unwrap();
    std::fs::write(corrupt_ebin.join("corrupt_dep.beam"), b"not a beam").unwrap();
    let error = hot_mount_dep_ebin_on_node(node, None, None, Some("corrupt_dep"), &corrupt_ebin)
        .expect_err("a corrupt module must fail the mount");
    assert!(error.contains("corrupt_dep.beam"), "{error}");
    assert!(error.contains("code path is unchanged"), "{error}");
    assert!(
        !on_code_path(&corrupt_ebin),
        "the path must not be published"
    );

    let missing_resource = tmp.path().join("_build/dev/lib/mislabeled/ebin");
    std::fs::create_dir_all(&missing_resource).unwrap();
    std::fs::write(
        missing_resource.join("real_name.app"),
        "{application, real_name, [{vsn, \"0.1.0\"}, {modules, []}]}.\n",
    )
    .unwrap();
    let error =
        hot_mount_dep_ebin_on_node(node, None, None, Some("guessed_name"), &missing_resource)
            .expect_err("an application the resource does not define cannot load");
    assert!(
        error.contains("application:load/1 rejected `guessed_name`"),
        "{error}"
    );

    let failing = tmp.path().join("_build/dev/lib/failing_app/ebin");
    std::fs::create_dir_all(&failing).unwrap();
    std::fs::write(
        failing.join("failing_app.app"),
        "{application, failing_app, [{vsn, \"0.1.0\"}, {modules, []}, {registered, []}, {applications, [kernel, stdlib]}, {mod, {missing_failing_app_cb, []}}]}.\n",
    )
    .unwrap();
    let error = hot_mount_dep_ebin_on_node(node, None, None, Some("failing_app"), &failing)
        .expect_err("an application that cannot start must fail the mount");
    assert!(error.contains("cannot start `failing_app`"), "{error}");

    let library = tmp.path().join("_build/dev/lib/plain_library/ebin");
    std::fs::create_dir_all(&library).unwrap();
    assert_eq!(
        hot_mount_dep_ebin_on_node(node, None, None, None, &library),
        Ok(DepMount::Library)
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Writes `<lib>/<name>/ebin/<name>.app` with `body` as the application's extra options.
fn write_app_resource(
    lib: &Path,
    name: &str,
    applications: &str,
    extra: &str,
) -> std::path::PathBuf {
    let ebin = lib.join(name).join("ebin");
    std::fs::create_dir_all(&ebin).unwrap();
    std::fs::write(
        ebin.join(format!("{name}.app")),
        format!(
            "{{application, {name}, [{{vsn, \"0.1.0\"}}, {{modules, []}}, {{registered, []}}, \
             {{applications, [kernel, stdlib{applications}]}}{extra}]}}.\n"
        ),
    )
    .unwrap();
    ebin
}

#[test]
fn a_dependency_batch_starts_an_application_whose_dependency_sorts_after_it() {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => {
            eprintln!("skip: requires mise-pinned OTP ({e})");
            return;
        }
        Err(e) => panic!("OTP discovery failed: {e}"),
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let lib = tmp.path().join("_build/dev/lib");
    // `batch_a` sorts before the `batch_b` it needs, and neither is on the code path yet.
    let a_ebin = write_app_resource(&lib, "batch_a", ", batch_b", "");
    let b_ebin = write_app_resource(&lib, "batch_b", "", "");

    let vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .library_dir(elixir_lib_dir())
            .library_dir(tmp.path())
            .start_application("stdlib"),
    )
    .expect("start VM");
    let node = vm.node();

    let results = hot_mount_dep_ebins_on_node(
        node,
        None,
        None,
        &[
            (Some("batch_a"), a_ebin.as_path()),
            (Some("batch_b"), b_ebin.as_path()),
        ],
    );
    assert_eq!(results, vec![Ok(DepMount::Started), Ok(DepMount::Started)]);
    for app in ["batch_a", "batch_b"] {
        let (tag, newly_started): (Atom, Vec<Atom>) = node
            .eval_blocking(
                "application",
                "ensure_all_started",
                &[OwnedTerm::from_atom(
                    Atom::from_utf8(app.as_bytes()).unwrap(),
                )],
                Duration::from_secs(5),
            )
            .expect("ensure_all_started");
        assert_eq!(
            (tag.as_str(), newly_started.len()),
            ("ok", 0),
            "`{app}` was already running after the batch"
        );
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_failed_application_start_unloads_its_descriptor_so_a_corrected_one_mounts() {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => {
            eprintln!("skip: requires mise-pinned OTP ({e})");
            return;
        }
        Err(e) => panic!("OTP discovery failed: {e}"),
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let lib = tmp.path().join("_build/dev/lib");
    let ebin = write_app_resource(&lib, "retried_app", "", ", {mod, {missing_retried_cb, []}}");

    let vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .library_dir(elixir_lib_dir())
            .library_dir(tmp.path())
            .start_application("stdlib"),
    )
    .expect("start VM");
    let node = vm.node();

    let error = hot_mount_dep_ebin_on_node(node, None, None, Some("retried_app"), &ebin)
        .expect_err("a missing callback module cannot start");
    assert!(error.contains("cannot start `retried_app`"), "{error}");
    assert!(error.contains("its descriptor is unloaded"), "{error}");

    // The corrected resource loads afresh instead of reporting `already_loaded` with the old one.
    write_app_resource(&lib, "retried_app", "", "");
    assert_eq!(
        hot_mount_dep_ebin_on_node(node, None, None, Some("retried_app"), &ebin),
        Ok(DepMount::Started)
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn live_config_handles_logger_transitions_callback_failures_bounce_errors_and_compile_env() {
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

    let compile_erl = |ebin: &std::path::Path, name: &str, src: &str| {
        std::fs::create_dir_all(ebin).unwrap();
        let erl_path = tmp.path().join(format!("{name}.erl"));
        std::fs::write(&erl_path, src).unwrap();
        let mut cmd = std::process::Command::new(&erlc);
        cmd.arg("-o").arg(ebin).arg(&erl_path);
        assert!(
            output_bounded(&mut cmd, Duration::from_secs(10))
                .status
                .success(),
            "failed to compile {name}.erl"
        );
    };

    // App 1: callback module whose `config_change/3` returns `{error, rejected}`.
    let fail_cb_ebin = tmp.path().join("fail_cb_app/ebin");
    compile_erl(
        &fail_cb_ebin,
        "fail_cb_mod",
        r#"-module(fail_cb_mod).
-export([start/2, stop/1, config_change/3]).
start(_Type, _Args) ->
    Pid = spawn(fun() -> receive stop -> ok end end),
    {ok, Pid}.
stop(_State) -> ok.
config_change(_Changed, _New, _Removed) ->
    {error, rejected}.
"#,
    );
    std::fs::write(
        fail_cb_ebin.join("fail_cb_app.app"),
        "{application, fail_cb_app, [{vsn, \"0.1.0\"}, {modules, [fail_cb_mod]}, {mod, {fail_cb_mod, []}}, {env, [{k, 1}]}]}.\n",
    )
    .unwrap();

    // App 2: library app with no callback module, plus `{compile_env, ...}` metadata.
    let lib_cfg_ebin = tmp.path().join("lib_cfg_app/ebin");
    compile_erl(
        &lib_cfg_ebin,
        "lib_cfg_reader",
        "-module(lib_cfg_reader).\n-export([v/0]).\nv() -> ok.\n",
    );
    std::fs::write(
        lib_cfg_ebin.join("lib_cfg_app.app"),
        "{application, lib_cfg_app, [{vsn, \"0.1.0\"}, {modules, [lib_cfg_reader]}, {compile_env, [{target_cfg_app, [feature_flag], false}]}, {env, []}]}.\n",
    )
    .unwrap();

    // App 3: starts once when `pool_size =:= 2`, fails on restart when `pool_size =:= 999`.
    let fail_bounce_ebin = tmp.path().join("fail_bounce_app/ebin");
    compile_erl(
        &fail_bounce_ebin,
        "fail_bounce_cb",
        r#"-module(fail_bounce_cb).
-export([start/2, stop/1]).
start(_Type, _Args) ->
    case application:get_env(fail_bounce_app, pool_size) of
        {ok, 999} -> {error, bad_pool_size};
        _ ->
            Pid = spawn(fun() -> receive stop -> ok end end),
            {ok, Pid}
    end.
stop(_State) -> ok.
"#,
    );
    std::fs::write(
        fail_bounce_ebin.join("fail_bounce_app.app"),
        "{application, fail_bounce_app, [{vsn, \"0.1.0\"}, {modules, [fail_bounce_cb]}, {mod, {fail_bounce_cb, []}}, {env, [{pool_size, 2}]}]}.\n",
    )
    .unwrap();

    let vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .library_dir(elixir_lib_dir())
            .library_dir(tmp.path())
            .start_application("fail_cb_app")
            .start_application("fail_bounce_app"),
    )
    .expect("start VM");
    let node = vm.node();

    // Load `lib_cfg_app` so `application:loaded_applications/0` includes its `compile_env`.
    let load_res: OwnedTerm = node
        .eval_blocking(
            "application",
            "load",
            &[OwnedTerm::from_atom(Atom::known("lib_cfg_app"))],
            Duration::from_secs(2),
        )
        .expect("load lib_cfg_app");
    assert_eq!(load_res.as_atom().as_deref(), Some("ok"));

    // 1. Live metadata discovers `config_change/3` callbacks and `.app` `compile_env` keys
    // (strictly as restart-required keys, never guessed module readers).
    let meta = discover_live_config_metadata(node).expect("discover live config metadata");
    assert!(
        meta.apps_with_config_change.contains("fail_cb_app"),
        "live discovery must detect fail_cb_mod:config_change/3"
    );
    assert!(
        meta.compile_env_keys
            .contains(&("target_cfg_app".to_owned(), "feature_flag".to_owned())),
        "live discovery must detect compile_env keys from loaded .app metadata, got {:?}",
        meta.compile_env_keys
    );

    // 2. Logger primary level updates on added, changed (including :warn -> :warning), and removed
    // (restoring configured `kernel` `logger_level` on bare OTP, falling back to `info` when unset).
    let get_primary_level = || -> Atom {
        let cfg: std::collections::HashMap<Atom, OwnedTerm> = node
            .eval_blocking(
                "logger",
                "get_primary_config",
                &[] as &[OwnedTerm],
                Duration::from_secs(2),
            )
            .expect("logger:get_primary_config/0");
        cfg.get(&Atom::known("level"))
            .and_then(OwnedTerm::as_atom)
            .expect("primary level atom")
    };

    // Configure bare OTP `kernel` `logger_level` to `error` so removal must restore `error`.
    let set_kernel_level: OwnedTerm = node
        .eval_blocking(
            "application",
            "set_env",
            &[
                OwnedTerm::from_atom(Atom::known("kernel")),
                OwnedTerm::from_atom(Atom::known("logger_level")),
                OwnedTerm::from_atom(Atom::known("error")),
            ],
            Duration::from_secs(2),
        )
        .expect("set_env kernel logger_level");
    assert_eq!(set_kernel_level.as_atom().as_deref(), Some("ok"));

    // Added `:logger.level = :debug`
    let add_logger_plan = vec![ConfigReloadRung::Rung1LiveConfigChange {
        app: "logger".to_owned(),
        changed: Vec::new(),
        added: vec![("level".to_owned(), ConfigValue::elixir(":debug"))],
        removed: Vec::new(),
    }];
    let _ = apply_three_rung_config_plan_on_node(node, &BTreeMap::new(), &add_logger_plan);
    assert_eq!(
        get_primary_level().as_str(),
        "debug",
        "adding logger.level must update OTP logger primary level"
    );

    // Changed `:logger.level = :warn` -> normalized to `warning`
    let warn_logger_plan = vec![ConfigReloadRung::Rung1LiveConfigChange {
        app: "logger".to_owned(),
        changed: vec![("level".to_owned(), ConfigValue::elixir(":warn"))],
        added: Vec::new(),
        removed: Vec::new(),
    }];
    let _ = apply_three_rung_config_plan_on_node(node, &BTreeMap::new(), &warn_logger_plan);
    assert_eq!(
        get_primary_level().as_str(),
        "warning",
        "changing logger.level to :warn must normalize to warning"
    );

    // Removed `:logger.level` -> restores configured bare-OTP `kernel` `logger_level` (`error`).
    let remove_logger_plan = vec![ConfigReloadRung::Rung1LiveConfigChange {
        app: "logger".to_owned(),
        changed: Vec::new(),
        added: Vec::new(),
        removed: vec!["level".to_owned()],
    }];
    let _ = apply_three_rung_config_plan_on_node(node, &BTreeMap::new(), &remove_logger_plan);
    assert_eq!(
        get_primary_level().as_str(),
        "error",
        "removing logger.level on bare OTP must restore configured kernel logger_level"
    );

    // When `kernel` `logger_level` is unset, removing `:logger.level` falls back to `info`
    // (matching OTP 29.1.2 `logger:get_logger_level/0`).
    let unset_kernel_level: OwnedTerm = node
        .eval_blocking(
            "application",
            "unset_env",
            &[
                OwnedTerm::from_atom(Atom::known("kernel")),
                OwnedTerm::from_atom(Atom::known("logger_level")),
            ],
            Duration::from_secs(2),
        )
        .expect("unset_env kernel logger_level");
    assert_eq!(unset_kernel_level.as_atom().as_deref(), Some("ok"));
    let _ = apply_three_rung_config_plan_on_node(node, &BTreeMap::new(), &add_logger_plan);
    let _ = apply_three_rung_config_plan_on_node(node, &BTreeMap::new(), &remove_logger_plan);
    assert_eq!(
        get_primary_level().as_str(),
        "info",
        "removing logger.level with unset kernel logger_level must fall back to info"
    );

    // Invalid `:logger.level` must report failure rather than applied.
    let bad_logger_plan = vec![ConfigReloadRung::Rung1LiveConfigChange {
        app: "logger".to_owned(),
        changed: vec![("level".to_owned(), ConfigValue::elixir(":not_a_level"))],
        added: Vec::new(),
        removed: Vec::new(),
    }];
    let bad_logger_actions =
        apply_three_rung_config_plan_on_node(node, &BTreeMap::new(), &bad_logger_plan);
    assert!(
        bad_logger_actions[0].contains("failed"),
        "invalid logger primary level must report failure, got: {:?}",
        bad_logger_actions
    );

    // 3. Rung 1 callback returning `{error, rejected}` and missing callback must not report applied.
    let fail_cb_plan = vec![ConfigReloadRung::Rung1LiveConfigChange {
        app: "fail_cb_app".to_owned(),
        changed: vec![("k".to_owned(), ConfigValue::elixir("2"))],
        added: Vec::new(),
        removed: Vec::new(),
    }];
    let fail_cb_actions =
        apply_three_rung_config_plan_on_node(node, &BTreeMap::new(), &fail_cb_plan);
    assert!(
        fail_cb_actions[0].contains("failed"),
        "failing config_change/3 must report failure, got: {:?}",
        fail_cb_actions
    );

    let no_cb_plan = vec![ConfigReloadRung::Rung1LiveConfigChange {
        app: "lib_cfg_app".to_owned(),
        changed: Vec::new(),
        added: vec![("flag".to_owned(), ConfigValue::elixir("true"))],
        removed: Vec::new(),
    }];
    let no_cb_actions = apply_three_rung_config_plan_on_node(node, &BTreeMap::new(), &no_cb_plan);
    assert!(
        no_cb_actions[0].contains("skipped"),
        "missing callback module must report skipped callback, got: {:?}",
        no_cb_actions
    );

    // 4. Rung 2 bounce where `ensure_all_started/1` fails must not report `restarted: true`.
    let mut bad_bounce_cfg = BTreeMap::new();
    let mut app_kv = BTreeMap::new();
    app_kv.insert("pool_size".to_owned(), ConfigValue::elixir("999"));
    bad_bounce_cfg.insert("fail_bounce_app".to_owned(), app_kv);
    let bounce_plan = vec![ConfigReloadRung::Rung2TargetedAppBounce {
        app: "fail_bounce_app".to_owned(),
        keys: vec!["pool_size".to_owned()],
    }];
    let bounce_actions = apply_three_rung_config_plan_on_node(node, &bad_bounce_cfg, &bounce_plan);
    assert!(
        bounce_actions[0].contains("failed") && bounce_actions[0].contains("restarted: false"),
        "failed restart must report failure and restarted: false, got: {:?}",
        bounce_actions
    );

    // 5. `.app` `compile_env` keys emit a clear restart diagnostic without mutating app env.
    let old_ce = elixir_snapshot(&[("target_cfg_app", &[("feature_flag", "false")])]);
    let new_ce = elixir_snapshot(&[("target_cfg_app", &[("feature_flag", "true")])]);
    let compile_plan = compute_three_rung_config_plan(&old_ce, &new_ce, &meta);
    assert_eq!(
        compile_plan,
        vec![ConfigReloadRung::Rung3CompileEnvRestart {
            parameter: "target_cfg_app.feature_flag".to_owned(),
        }]
    );
    let compile_actions = apply_three_rung_config_plan_on_node(node, &new_ce, &compile_plan);
    assert!(
        compile_actions[0].contains("target_cfg_app.feature_flag")
            && compile_actions[0].contains("restart `dreamvm dev`"),
        "compile_env key change must report restart diagnostic, got: {:?}",
        compile_actions
    );
    let env_after: OwnedTerm = node
        .eval_blocking(
            "application",
            "get_env",
            &[
                OwnedTerm::from_atom(Atom::known("target_cfg_app")),
                OwnedTerm::from_atom(Atom::known("feature_flag")),
            ],
            Duration::from_secs(2),
        )
        .expect("get_env target_cfg_app feature_flag");
    assert_eq!(
        env_after.as_atom().as_deref(),
        Some("undefined"),
        "compile_env restart diagnostic must not mutate env in place"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn live_config_preserves_env_and_status_failures_without_mutating_on_abort() {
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
    let probe_ebin = tmp.path().join("probe_app/ebin");
    std::fs::create_dir_all(&probe_ebin).unwrap();

    let compile_probe = |name: &str, src: &str| {
        let erl_path = tmp.path().join(format!("{name}.erl"));
        std::fs::write(&erl_path, src).unwrap();
        let mut cmd = std::process::Command::new(&erlc);
        cmd.arg("-o").arg(&probe_ebin).arg(&erl_path);
        assert!(
            output_bounded(&mut cmd, Duration::from_secs(10))
                .status
                .success(),
            "failed to compile {name}.erl"
        );
    };

    // DREAM VM running probe `.beam` fixtures compiled with pinned OTP `erlc` to exercise failed
    // inventory discovery, partial `set_env`/`unset_env` failures, failed `get_key(logger, mod)`,
    // Rung 2 prerequisite failure before env mutation, and `ensure_all_started` membership.
    compile_probe(
        "application",
        r#"-module(application).
-export([set_env/3, unset_env/2, get_key/2, get_env/2, loaded_applications/0, which_applications/0, stop/1, ensure_all_started/1]).
set_env(App, bad_key, _Val) ->
    record_op({set_env, App, bad_key}),
    {error, denied};
set_env(App, Key, Val) ->
    record_op({set_env, App, Key, Val}),
    ok.
unset_env(App, bad_removed) ->
    record_op({unset_env, App, bad_removed}),
    {error, denied};
unset_env(App, Key) ->
    record_op({unset_env, App, Key}),
    ok.
get_key(partial_app, mod) -> {ok, {partial_cb, []}};
get_key(logger, mod) -> error(logger_lookup_failed);
get_key(_App, _Key) -> undefined.
get_env(_App, _Key) -> undefined.
loaded_applications() -> error(controller_down).
which_applications() ->
    case persistent_term:get(probe_which_mode, fail) of
        fail -> error(controller_down);
        running_empty_start -> [{empty_start_app, "", "0.1.0"}]
    end.
stop(_App) -> ok.
ensure_all_started(empty_start_app) -> {ok, []};
ensure_all_started(App) -> {ok, [App]}.
record_op(Op) ->
    Prev = persistent_term:get(probe_env_ops, []),
    persistent_term:put(probe_env_ops, Prev ++ [Op]).
"#,
    );
    compile_probe(
        "partial_cb",
        r#"-module(partial_cb).
-export([config_change/3]).
config_change(Changed, New, Removed) ->
    persistent_term:put(partial_cb_log, {Changed, New, Removed}),
    ok.
"#,
    );

    let vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .library_dir(elixir_lib_dir())
            .library_dir(tmp.path())
            .start_application("stdlib"),
    )
    .expect("start VM");
    let node = vm.node();

    // Load the OTP-compiled probe beams explicitly on the running DREAM VM.
    for mod_file in ["application.beam", "partial_cb.beam"] {
        let bytes = std::fs::read(probe_ebin.join(mod_file)).unwrap();
        node.load_beam_bytes_blocking(&bytes)
            .expect("load probe beam");
    }

    // 0. Unknown application inventory (`loaded_applications/0` failure) must return Err,
    // not an empty `ConfigEnvMetadata`.
    let meta_err = discover_live_config_metadata(node)
        .expect_err("failed loaded_applications/0 must return Err");
    assert!(
        meta_err.contains("loaded_applications"),
        "expected loaded_applications error context, got: {meta_err}"
    );

    // 1. Rung 1 passes ONLY confirmed env updates to `config_change/3`.
    let partial_plan = vec![ConfigReloadRung::Rung1LiveConfigChange {
        app: "partial_app".to_owned(),
        changed: vec![
            ("good_key".to_owned(), ConfigValue::elixir("10")),
            ("bad_key".to_owned(), ConfigValue::elixir("20")),
        ],
        added: vec![("good_added".to_owned(), ConfigValue::elixir("30"))],
        removed: vec!["bad_removed".to_owned(), "good_removed".to_owned()],
    }];
    let partial_actions =
        apply_three_rung_config_plan_on_node(node, &BTreeMap::new(), &partial_plan);
    assert!(
        partial_actions[0].contains("failed"),
        "partial set_env/unset_env failure must be reported, got: {:?}",
        partial_actions
    );
    type PartialLog = (Vec<(Atom, i64)>, Vec<(Atom, i64)>, Vec<Atom>);
    let (changed_seen, added_seen, removed_seen): PartialLog = node
        .eval_blocking(
            "persistent_term",
            "get",
            &[OwnedTerm::from_atom(Atom::known("partial_cb_log"))],
            Duration::from_secs(2),
        )
        .expect("partial_cb_log");
    assert_eq!(changed_seen, vec![(Atom::known("good_key"), 10)]);
    assert_eq!(added_seen, vec![(Atom::known("good_added"), 30)]);
    assert_eq!(removed_seen, vec![Atom::known("good_removed")]);

    // 1b. Failed `application:get_key(logger, mod)` when removing `:logger.level` must propagate
    // an error instead of silently assuming bare OTP.
    let logger_remove_plan = vec![ConfigReloadRung::Rung1LiveConfigChange {
        app: "logger".to_owned(),
        changed: Vec::new(),
        added: Vec::new(),
        removed: vec!["level".to_owned()],
    }];
    let logger_remove_actions =
        apply_three_rung_config_plan_on_node(node, &BTreeMap::new(), &logger_remove_plan);
    assert!(
        logger_remove_actions[0].contains("failed")
            && logger_remove_actions[0].contains("get_key(logger, mod)"),
        "failed logger identity query must be propagated, got: {:?}",
        logger_remove_actions
    );

    // 2. Rung 2 bounce where `which_applications/0` fails must abort BEFORE mutating any env keys.
    let _: OwnedTerm = node
        .eval_blocking(
            "persistent_term",
            "put",
            &[
                OwnedTerm::from_atom(Atom::known("probe_env_ops")),
                OwnedTerm::encode(&Vec::<OwnedTerm>::new()).unwrap(),
            ],
            Duration::from_secs(2),
        )
        .expect("reset probe_env_ops");
    let mut cfg = BTreeMap::new();
    let mut app_kv = BTreeMap::new();
    app_kv.insert("good_key".to_owned(), ConfigValue::elixir("99"));
    cfg.insert("abort_app".to_owned(), app_kv);
    let abort_plan = vec![ConfigReloadRung::Rung2TargetedAppBounce {
        app: "abort_app".to_owned(),
        keys: vec!["good_key".to_owned()],
    }];
    let abort_actions = apply_three_rung_config_plan_on_node(node, &cfg, &abort_plan);
    assert!(
        abort_actions[0].contains("aborted"),
        "which_applications failure must abort bounce, got: {:?}",
        abort_actions
    );
    let ops_after_abort: Vec<OwnedTerm> = node
        .eval_blocking(
            "persistent_term",
            "get",
            &[OwnedTerm::from_atom(Atom::known("probe_env_ops"))],
            Duration::from_secs(2),
        )
        .expect("probe_env_ops after abort");
    assert!(
        ops_after_abort.is_empty(),
        "aborted bounce must perform zero env mutations, got: {:?}",
        ops_after_abort
    );

    // 2b. When `ensure_all_started/1` returns `{ok, []}` (app not in `Started`), `restarted`
    // must be reported as `false`.
    let _: OwnedTerm = node
        .eval_blocking(
            "persistent_term",
            "put",
            &[
                OwnedTerm::from_atom(Atom::known("probe_which_mode")),
                OwnedTerm::from_atom(Atom::known("running_empty_start")),
            ],
            Duration::from_secs(2),
        )
        .expect("set running_empty_start");
    let empty_start_plan = vec![ConfigReloadRung::Rung2TargetedAppBounce {
        app: "empty_start_app".to_owned(),
        keys: vec!["good_key".to_owned()],
    }];
    let empty_start_actions =
        apply_three_rung_config_plan_on_node(node, &BTreeMap::new(), &empty_start_plan);
    assert!(
        empty_start_actions[0].contains("restarted: false"),
        "ensure_all_started returning {{ok, []}} must report restarted: false, got: {:?}",
        empty_start_actions
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn discover_live_config_metadata_handles_ez_archives_non_existing_and_unreadable_app() {
    use std::io::Write;

    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => {
            eprintln!("skip: requires mise-pinned OTP ({e})");
            return;
        }
        Err(e) => panic!("OTP discovery failed: {e}"),
    };

    let tmp = tempfile::tempdir().expect("tempdir");

    // 1. Real `.ez` archive containing `ez_cfg_app-0.1.0/ebin/ez_cfg_app.app` with `compile_env`.
    // On OTP 29.1.2, `code:where_is_file/1` returns the archive member path on which
    // `file:consult/1` fails with `{error, enotdir}`, whereas `erl_prim_loader:get_file/1` reads it.
    let ez_path = tmp.path().join("ez_cfg_app-0.1.0.ez");
    {
        let file = std::fs::File::create(&ez_path).expect("create ez archive");
        let mut zip = zip::ZipWriter::new(file);
        let opts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("ez_cfg_app-0.1.0/ebin/ez_cfg_app.app", opts)
            .expect("start ez .app entry");
        zip.write_all(
            br#"{application, ez_cfg_app, [
                {vsn, "0.1.0"},
                {modules, []},
                {compile_env, [{archived_target_app, [archived_flag], true}]},
                {env, []}
            ]}.
"#,
        )
        .expect("write ez .app entry");
        zip.finish().expect("finish ez archive");
    }

    let broken_ebin = tmp.path().join("broken_meta_app/ebin");
    std::fs::create_dir_all(&broken_ebin).expect("create broken_meta_app/ebin");
    std::fs::write(
        broken_ebin.join("broken_meta_app.app"),
        "{application, broken_meta_app, [",
    )
    .expect("write malformed .app");

    let vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .library_dir(elixir_lib_dir())
            .library_dir(tmp.path())
            .start_application("stdlib"),
    )
    .expect("start VM");
    let node = vm.node();

    let encode_charlist = |s: &str| -> OwnedTerm {
        let chars: Vec<OwnedTerm> = s
            .chars()
            .map(|c| OwnedTerm::from_i64(i64::from(u32::from(c))))
            .collect();
        OwnedTerm::encode(&chars).expect("encode charlist")
    };

    // Add the `.ez` archive's ebin directory to the code path and load `ez_cfg_app`.
    let ez_ebin_str = format!("{}/ez_cfg_app-0.1.0/ebin", ez_path.display());
    let add_ez: OwnedTerm = node
        .eval_blocking(
            "code",
            "add_pathz",
            &[encode_charlist(&ez_ebin_str)],
            Duration::from_secs(2),
        )
        .expect("code:add_pathz ez");
    assert_eq!(
        add_ez.as_atom().as_deref(),
        Some("true"),
        "expected code:add_pathz on .ez archive ebin to succeed, got {add_ez:?}"
    );
    let load_ez: OwnedTerm = node
        .eval_blocking(
            "application",
            "load",
            &[OwnedTerm::from_atom(Atom::known("ez_cfg_app"))],
            Duration::from_secs(2),
        )
        .expect("application:load ez_cfg_app");
    assert_eq!(load_ez.as_atom().as_deref(), Some("ok"));

    // Verify `code:where_is_file/1` resolved `ez_cfg_app.app` inside the `.ez` archive.
    let where_ez: OwnedTerm = node
        .eval_blocking(
            "code",
            "where_is_file",
            &[encode_charlist("ez_cfg_app.app")],
            Duration::from_secs(2),
        )
        .expect("where_is_file ez_cfg_app.app");
    assert_ne!(
        where_ez.as_atom().as_deref(),
        Some("non_existing"),
        "expected ez_cfg_app.app to resolve inside .ez archive"
    );

    // 2. Load an in-memory-only app with NO `.app` file on disk (`code:where_is_file` -> `non_existing`).
    let mem_app_spec = OwnedTerm::encode(&(
        Atom::known("application"),
        Atom::known("in_mem_only_app"),
        vec![
            (Atom::known("vsn"), encode_charlist("0.1.0")),
            (
                Atom::known("modules"),
                OwnedTerm::encode(&Vec::<OwnedTerm>::new()).unwrap(),
            ),
        ],
    ))
    .expect("encode mem app spec");
    let load_mem: OwnedTerm = node
        .eval_blocking(
            "application",
            "load",
            &[mem_app_spec],
            Duration::from_secs(2),
        )
        .expect("load in_mem_only_app");
    assert_eq!(load_mem.as_atom().as_deref(), Some("ok"));

    let meta =
        discover_live_config_metadata(node).expect("ez archive + non_existing .app must succeed");
    assert!(
        meta.compile_env_keys
            .contains(&("archived_target_app".to_owned(), "archived_flag".to_owned())),
        "discover_live_config_metadata must read compile_env from .ez archive, got {:?}",
        meta.compile_env_keys
    );

    // 3. Load an app whose discovered `.app` file on the code path is malformed -> must return Err!
    let broken_app_spec = OwnedTerm::encode(&(
        Atom::known("application"),
        Atom::known("broken_meta_app"),
        vec![
            (Atom::known("vsn"), encode_charlist("0.1.0")),
            (
                Atom::known("modules"),
                OwnedTerm::encode(&Vec::<OwnedTerm>::new()).unwrap(),
            ),
        ],
    ))
    .expect("encode broken app spec");
    let load_broken: OwnedTerm = node
        .eval_blocking(
            "application",
            "load",
            &[broken_app_spec],
            Duration::from_secs(2),
        )
        .expect("load broken_meta_app");
    assert_eq!(load_broken.as_atom().as_deref(), Some("ok"));

    let broken_err = discover_live_config_metadata(node)
        .expect_err("malformed discovered .app must return Err instead of empty compile_env");
    assert!(
        broken_err.contains("broken_meta_app.app"),
        "expected broken_meta_app.app context in error, got: {broken_err}"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

    // 4. OTP-compiled `.beam` probe reproducing OTP 29.1.2's `file:consult/1 -> {error, enotdir}`
    // on `.ez` archive member paths, verifying `discover_live_config_metadata` reads via
    // `erl_prim_loader:get_file/1` and distinguishes `non_existing` from unreadable `error`.
    let erlc = otp.executable("erlc").expect("erlc");
    let probe_ebin = tmp.path().join("ez_probe_mod/ebin");
    std::fs::create_dir_all(&probe_ebin).expect("create ez_probe_mod/ebin");
    let compile_probe = |name: &str, src: &str| {
        let erl_path = tmp.path().join(format!("{name}.erl"));
        std::fs::write(&erl_path, src).unwrap();
        let mut cmd = std::process::Command::new(&erlc);
        cmd.arg("-o").arg(&probe_ebin).arg(&erl_path);
        assert!(
            output_bounded(&mut cmd, Duration::from_secs(10))
                .status
                .success(),
            "failed to compile {name}.erl"
        );
    };
    compile_probe(
        "application",
        r#"-module(application).
-export([loaded_applications/0, get_key/2]).
loaded_applications() -> [{ez_probe_app, "probe", "0.1.0"}].
get_key(_App, _Key) -> undefined.
"#,
    );
    compile_probe(
        "code",
        r#"-module(code).
-export([where_is_file/1]).
where_is_file("ez_probe_app.app") ->
    case persistent_term:get(ez_probe_mode, ez_ok) of
        non_existing -> non_existing;
        _ -> "/virtual/ez_probe_app-0.1.0.ez/ez_probe_app-0.1.0/ebin/ez_probe_app.app"
    end;
where_is_file(_) -> non_existing.
"#,
    );
    compile_probe(
        "file",
        r#"-module(file).
-export([consult/1]).
consult(_Path) -> {error, enotdir}.
"#,
    );
    compile_probe(
        "erl_prim_loader",
        r#"-module(erl_prim_loader).
-export([get_file/1]).
get_file(Path) ->
    case persistent_term:get(ez_probe_mode, ez_ok) of
        ez_ok ->
            Bin = <<"{application, ez_probe_app, [{vsn, \"0.1.0\"}, {compile_env, [{ez_target, [ez_key], true}]}]}.">>,
            {ok, Bin, Path};
        unreadable ->
            error
    end.
"#,
    );

    let probe_vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .library_dir(elixir_lib_dir())
            .library_dir(tmp.path())
            .start_application("stdlib"),
    )
    .expect("start probe VM");
    let probe_node = probe_vm.node();
    for mod_file in [
        "application.beam",
        "code.beam",
        "file.beam",
        "erl_prim_loader.beam",
    ] {
        let bytes = std::fs::read(probe_ebin.join(mod_file)).unwrap();
        probe_node
            .load_beam_bytes_blocking(&bytes)
            .expect("load probe beam");
    }

    // 4a. `file:consult/1` returns `{error, enotdir}` while `erl_prim_loader:get_file/1` succeeds.
    let ez_meta =
        discover_live_config_metadata(probe_node).expect("archive-aware get_file must succeed");
    assert!(
        ez_meta
            .compile_env_keys
            .contains(&("ez_target".to_owned(), "ez_key".to_owned())),
        "expected ez_target.ez_key from erl_prim_loader:get_file/1, got {:?}",
        ez_meta.compile_env_keys
    );

    // 4b. `erl_prim_loader:get_file/1` returns `error` -> must surface Err, not empty compile_env.
    let _: OwnedTerm = probe_node
        .eval_blocking(
            "persistent_term",
            "put",
            &[
                OwnedTerm::from_atom(Atom::known("ez_probe_mode")),
                OwnedTerm::from_atom(Atom::known("unreadable")),
            ],
            Duration::from_secs(2),
        )
        .expect("set unreadable mode");
    let unread_err = discover_live_config_metadata(probe_node)
        .expect_err("unreadable .app from erl_prim_loader:get_file/1 must return Err");
    assert!(
        unread_err.contains("ez_probe_app.app"),
        "expected ez_probe_app.app context in unreadable error, got: {unread_err}"
    );

    // 4c. `code:where_is_file/1` returns `non_existing` -> ok with empty compile_env.
    let _: OwnedTerm = probe_node
        .eval_blocking(
            "persistent_term",
            "put",
            &[
                OwnedTerm::from_atom(Atom::known("ez_probe_mode")),
                OwnedTerm::from_atom(Atom::known("non_existing")),
            ],
            Duration::from_secs(2),
        )
        .expect("set non_existing mode");
    let absent_meta = discover_live_config_metadata(probe_node)
        .expect("non_existing .app must succeed with empty compile_env");
    assert!(absent_meta.compile_env_keys.is_empty());

    assert_eq!(probe_vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn dev_port_reaches_a_beam_outer_project_as_port() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("mark repository root");
    std::fs::write(
        tmp.path().join("dreamvm.toml"),
        "[project]\nname = \"port_probe\"\nruntime = \"otp\"\n",
    )
    .expect("write dreamvm.toml");
    let mut dev = std::process::Command::new(env!("CARGO_BIN_EXE_dreamvm"));
    dev.args(["dev", "--no-overlay", "--port", "4123"])
        .arg(tmp.path())
        .args([
            "-noshell",
            "-eval",
            "io:format(\"PORT=~s~n\", [os:getenv(\"PORT\", \"unset\")]), halt().",
        ])
        .env_remove("PORT")
        .env_remove("DREAMVM_CONFIG")
        .stdin(std::process::Stdio::null());
    let output = output_bounded(&mut dev, Duration::from_secs(60));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("PORT=4123"),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn dev_gives_a_beam_outer_vm_the_project_context() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("mark repository root");
    std::fs::write(
        tmp.path().join("dreamvm.toml"),
        "[project]\nname = \"context_probe\"\nruntime = \"otp\"\n",
    )
    .expect("write dreamvm.toml");
    let mut dev = std::process::Command::new(env!("CARGO_BIN_EXE_dreamvm"));
    dev.args(["dev", "--no-overlay"])
        .arg(tmp.path())
        .args([
            "-noshell",
            "-eval",
            "io:format(\"CONTEXT=~s ~s~n\", [os:getenv(\"DREAMVM_PROFILE\", \"unset\"), \
             filename:basename(os:getenv(\"DREAMVM_MANIFEST\", \"unset\"))]), halt().",
        ])
        .env_remove("DREAMVM_PROFILE")
        .env_remove("DREAMVM_MANIFEST")
        .env_remove("DREAMVM_CONFIG")
        .stdin(std::process::Stdio::null());
    let output = output_bounded(&mut dev, Duration::from_secs(60));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("CONTEXT=dev dreamvm.toml"),
        "stdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn erlang_config_keeps_typed_terms_and_rejects_malformed_files() {
    let snap = parse_erlang_config_snapshot(
        b"[{my_app, [{mode, prod}, {name, \"web\"}, {raw, <<1,2>>}, {pair, {a, 1}}]}].\n",
    )
    .expect("parse sys.config");
    let app = &snap["my_app"];
    assert_eq!(
        app["mode"],
        ConfigValue::Erlang(Term::Atom(Atom::known("prod")))
    );
    assert_eq!(
        node_free_term(&app["raw"]),
        Term::Binary(vec![1, 2]),
        "a binary stays one binary, not split fields"
    );
    assert!(
        matches!(&app["name"], ConfigValue::Erlang(Term::List { .. })),
        "an Erlang string stays an Erlang string: {:?}",
        app["name"]
    );
    assert!(matches!(&app["pair"], ConfigValue::Erlang(Term::Tuple(_))));

    for bad in [
        "[{my_app, [oops]}].\n",
        "{my_app, [{port, 1}]}.\n",
        "[{my_app}].\n",
        "[{my_app, [{port, 1}]}]\n",
    ] {
        assert!(
            parse_erlang_config_snapshot(bad.as_bytes()).is_err(),
            "malformed config must be rejected: {bad}"
        );
    }
}

fn node_free_term(value: &ConfigValue) -> Term {
    match value {
        ConfigValue::Erlang(term) => term.clone(),
        other => panic!("expected an Erlang term, got {other:?}"),
    }
}

#[test]
fn topology_honors_cargo_default_run_and_phoenix_dependency_tuple() {
    let tmp = tempfile::tempdir().expect("tempdir");

    let rust_dir = tmp.path().join("two_bins");
    std::fs::create_dir_all(rust_dir.join("src")).expect("mkdir");
    std::fs::write(
        rust_dir.join("Cargo.toml"),
        "[package]\nname = \"two_bins\"\nversion = \"0.1.0\"\ndefault-run = \"second\"\n\
         [[bin]]\nname = \"first\"\npath = \"src/first.rs\"\n\
         [[bin]]\nname = \"second\"\npath = \"src/second.rs\"\n",
    )
    .expect("write Cargo.toml");
    match detect_project_topology(&rust_dir).expect("detect") {
        DevTopology::RustOuter { bin_name, .. } => assert_eq!(bin_name, "second"),
        other => panic!("expected Rust-outer, got {other:?}"),
    }

    let bin_only = tmp.path().join("bin_only");
    std::fs::create_dir_all(bin_only.join("src/bin")).expect("mkdir");
    std::fs::write(
        bin_only.join("Cargo.toml"),
        "[package]\nname = \"bin_only\"\nversion = \"0.1.0\"\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(bin_only.join("src/bin/worker.rs"), "fn main() {}\n").expect("write worker");
    match detect_project_topology(&bin_only).expect("detect") {
        DevTopology::RustOuter { bin_name, .. } => assert_eq!(bin_name, "worker"),
        other => panic!("a package with only src/bin/worker.rs is Rust-outer, got {other:?}"),
    }

    let leftover_main = tmp.path().join("leftover_main");
    std::fs::create_dir_all(leftover_main.join("src")).expect("mkdir");
    std::fs::write(
        leftover_main.join("Cargo.toml"),
        "[package]\nname = \"leftover_main\"\nversion = \"0.1.0\"\nautobins = false\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(leftover_main.join("src/lib.rs"), "").expect("write lib");
    std::fs::write(leftover_main.join("src/main.rs"), "fn main() {}\n").expect("write main");
    assert!(
        detect_project_topology(&leftover_main).is_err(),
        "a library with autobins = false is not runnable"
    );

    let mix_dir = tmp.path().join("plain_mix");
    std::fs::create_dir_all(&mix_dir).expect("mkdir");
    std::fs::write(
        mix_dir.join("mix.exs"),
        "# phoenix is mentioned: :phoenix\ndefmodule P.MixProject do\n  def deps, do: []\nend\n",
    )
    .expect("write mix.exs");
    assert_eq!(
        detect_project_topology(&mix_dir).expect("detect"),
        DevTopology::BeamOuter {
            root: mix_dir.canonicalize().unwrap(),
            tool: BeamBuildTool::Mix { is_phoenix: false },
        }
    );
}

#[cfg(unix)]
#[test]
fn dev_starts_every_rebar3_umbrella_application_and_names_a_failed_start() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("mark repository root");
    std::fs::write(
        tmp.path().join("rebar.config"),
        "{project_app_dirs, [\"apps/*\"]}.\n{erl_opts, [debug_info]}.\n{deps, []}.\n",
    )
    .expect("write rebar.config");
    for (app, start) in [
        ("good", "io:format(\"GOOD_STARTED~n\"), {ok, self()}"),
        ("bad", "{error, boom_on_purpose}"),
    ] {
        let src = tmp.path().join(format!("apps/{app}/src"));
        std::fs::create_dir_all(&src).expect("mkdir");
        std::fs::write(
            src.join(format!("{app}.app.src")),
            format!(
                "{{application, {app}, [{{vsn, \"0.1.0\"}}, {{modules, []}}, {{registered, []}}, \
                 {{applications, [kernel, stdlib]}}, {{mod, {{{app}_app, []}}}}]}}.\n"
            ),
        )
        .expect("write app.src");
        std::fs::write(
            src.join(format!("{app}_app.erl")),
            format!(
                "-module({app}_app).\n-behaviour(application).\n-export([start/2, stop/1]).\n\
                 start(_Type, _Args) -> {start}.\nstop(_State) -> ok.\n"
            ),
        )
        .expect("write app module");
    }

    // The shell exits on end of input, which can win the race against the startup evals, so the
    // VM's input stays open for a few seconds.
    let mut dev = std::process::Command::new("sh");
    dev.args([
        "-c",
        "sleep 5 | \"$0\" dev --no-overlay \"$1\"",
        env!("CARGO_BIN_EXE_dreamvm"),
    ])
    .arg(tmp.path());
    let output = output_bounded(&mut dev, Duration::from_secs(120));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("GOOD_STARTED"),
        "an umbrella application without a root src must still start\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("cannot start application bad") && stderr.contains("boom_on_purpose"),
        "a failed application start must be named\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn once_fails_when_a_forced_dependency_build_fails() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = tmp.path();
    std::fs::write(
        project.join("mix.exs"),
        "defmodule ForcedDep.MixProject do\n  use Mix.Project\n  def project do\n    \
         [app: :forced_dep, version: \"0.1.0\",\n     \
         deps: [{:legacy_nif, git: \"https://example.invalid/legacy_nif\"}]]\n  \
         end\nend\n",
    )
    .unwrap();
    // Mix takes a directory with a `.git/HEAD` for a fetched dependency.
    std::fs::create_dir_all(project.join("deps/legacy_nif/.git")).unwrap();
    std::fs::write(
        project.join("deps/legacy_nif/.git/HEAD"),
        "ref: refs/heads/main\n",
    )
    .unwrap();
    // A Rustler crate that builds only a `cdylib`, which DREAM cannot link.
    let crate_dir = project.join("deps/legacy_nif/native/legacy_nif");
    std::fs::create_dir_all(crate_dir.join("src")).unwrap();
    std::fs::write(
        crate_dir.join("Cargo.toml"),
        "[package]\nname = \"legacy_nif\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
         [lib]\ncrate-type = [\"cdylib\"]\n\n[dependencies]\nrustler = \"0.37\"\n",
    )
    .unwrap();
    std::fs::write(crate_dir.join("src/lib.rs"), "").unwrap();
    std::fs::write(
        project.join("deps/legacy_nif/mix.exs"),
        "defmodule LegacyNif.MixProject do\n  use Mix.Project\n  \
         def project, do: [app: :legacy_nif, version: \"0.1.0\"]\nend\n",
    )
    .unwrap();

    let run = |force: bool| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_dreamvm"));
        cmd.args(["dev", "--once", "--no-overlay"]);
        if force {
            cmd.arg("--force-build");
        }
        output_bounded(cmd.arg(project), Duration::from_secs(60))
    };
    let forced = run(true);
    let stderr = String::from_utf8_lossy(&forced.stderr);
    assert!(
        !forced.status.success(),
        "a failed forced build must fail:\n{stderr}"
    );
    assert!(
        stderr.contains("legacy_nif") && stderr.contains("rlib"),
        "{stderr}"
    );

    // Without `--force-build` the dependency is not built at startup.
    let plain = run(false);
    assert!(
        plain.status.success(),
        "{}",
        String::from_utf8_lossy(&plain.stderr)
    );
}

/// A project Mix cannot read hides its dependencies, so `--force-build` built nothing.
#[cfg(all(unix, debug_assertions))]
#[test]
fn once_fails_when_mix_cannot_name_the_forced_dependencies() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        tmp.path().join("mix.exs"),
        "defmodule ForcedDep.MixProject do\n  use Mix.Project\nend\n",
    )
    .unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_dreamvm"));
    cmd.args(["dev", "--once", "--no-overlay", "--force-build"])
        .arg(tmp.path());
    let out = output_bounded(&mut cmd, Duration::from_secs(60));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains("`--force-build` cannot find the project's dependencies"),
        "{stderr}"
    );
    assert_eq!(
        stderr.matches("skipping Rust crates").count(),
        1,
        "{stderr}"
    );
}

/// `--once` runs the BEAM build `dreamvm dev` runs before startup, so a Gleam
/// compile error fails it instead of being reported as a verified project.
#[cfg(all(unix, debug_assertions))]
#[test]
fn once_fails_when_the_gleam_build_fails() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let project = tmp.path();
    std::fs::write(
        project.join("gleam.toml"),
        "name = \"broken_app\"\nversion = \"1.0.0\"\ntarget = \"erlang\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(
        project.join("src/broken_app.gleam"),
        "pub fn main() { let x = }\n",
    )
    .unwrap();

    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_dreamvm"));
    cmd.args(["dev", "--once", "--no-overlay"])
        .arg(project)
        .stdin(std::process::Stdio::null());
    let out = output_bounded(&mut cmd, Duration::from_secs(60));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "a broken Gleam build must fail --once:\n{stderr}"
    );
    assert!(stderr.contains("`gleam build` failed"), "{stderr}");
}

/// A requested overlay that cannot bind its port is reported, and `dreamvm dev`
/// carries on without it.
#[cfg(all(unix, debug_assertions))]
#[test]
fn an_overlay_port_in_use_is_reported() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a port");
    let port = taken.local_addr().unwrap().port();
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        tmp.path().join("mix.exs"),
        "defmodule Busy.MixProject do\n  use Mix.Project\nend\n",
    )
    .unwrap();

    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_dreamvm"));
    cmd.args(["dev", "--once", "--overlay-port", &port.to_string()])
        .arg(tmp.path())
        .stdin(std::process::Stdio::null());
    let out = output_bounded(&mut cmd, Duration::from_secs(60));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!("cannot start the error overlay on port {port}")),
        "{stderr}"
    );
}

/// Writes `files`, named relative to `config/`, into a fresh project directory.
fn config_project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let project = tempfile::tempdir().expect("tempdir");
    for (name, source) in files {
        let path = project.path().join("config").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).expect("create config dir");
        std::fs::write(path, source).expect("write config file");
    }
    project
}

/// Evaluates `config/config.exs` + `config/runtime.exs` natively on a live DREAM VM via
/// `Elixir.Config.Reader` (including `if config_env() == ...`, `System.get_env/1`, variables,
/// `import_config`, heredocs, and deep keyword merges), verifies key-level diffs apply via
/// `:application.set_env/3` and `:application.unset_env/2`, and rejects `import_config` in
/// `runtime.exs`.
#[test]
fn live_elixir_config_reader_evaluates_dynamic_if_and_system_get_env_and_applies_diffs() {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => {
            eprintln!("skip: requires mise-pinned OTP ({e})");
            return;
        }
        Err(e) => panic!("OTP discovery failed: {e}"),
    };

    let project = config_project(&[
        (
            "config.exs",
            r##"import Config

config :my_app,
  pool: [size: 2, overflow: [max: 5, strategy: :fifo]],
  name: "base",
  removable: :present

config :my_app, MyAppWeb.Endpoint,
  url: [host: "localhost"],
  http: [ip: {127, 0, 0, 1}, port: 4000]

import_config "#{config_env()}.exs"
import_config "../shared/common.exs"
"##,
        ),
        (
            "dev.exs",
            r#"import Config
config :my_app, pool: [overflow: [max: 10]]
config :my_app, MyAppWeb.Endpoint, http: [port: 4002], debug_errors: true
"#,
        ),
        (
            "../shared/common.exs",
            "import Config\nconfig :shared_app, from_shared: true\n",
        ),
        (
            "runtime.exs",
            r#"import Config

if config_env() == :dev do
  port = String.to_integer(System.get_env("DREAM_TEST_CFG_PORT") || "4123")
  config :my_app, MyAppWeb.Endpoint, http: [port: port]
  config :my_app, dynamic_flag: true
end

if config_env() == :prod do
  config :my_app, prod_only: true
end
"#,
        ),
    ]);
    let dir = project.path().join("config");

    let vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .library_dir(elixir_lib_dir())
            .start_application("elixir"),
    )
    .expect("start Elixir VM");
    let node = vm.node();
    // Set env var inside the live VM so `System.get_env("DREAM_TEST_CFG_PORT")` reads it.
    let _: bool = node
        .eval_blocking(
            "os",
            "putenv",
            &[
                OwnedTerm::encode(
                    &"DREAM_TEST_CFG_PORT"
                        .as_bytes()
                        .iter()
                        .map(|&b| i64::from(b))
                        .collect::<Vec<_>>(),
                )
                .unwrap(),
                OwnedTerm::encode(
                    &"4777"
                        .as_bytes()
                        .iter()
                        .map(|&b| i64::from(b))
                        .collect::<Vec<_>>(),
                )
                .unwrap(),
            ],
            Duration::from_secs(2),
        )
        .expect("os:putenv");

    let live1 = read_live_config_on_node(&dir, "dev", Some(node))
        .expect("evaluate dynamic config.exs + runtime.exs on live VM");
    assert!(
        live1.files.iter().any(|p| p.ends_with("shared/common.exs")),
        "imported file outside config/ must be watched: {:?}",
        live1.files
    );
    assert_eq!(
        live1.values["my_app"]["dynamic_flag"],
        ConfigValue::Term(OwnedTerm::from_atom(Atom::known("true")))
    );
    assert!(
        !live1.values["my_app"].contains_key("prod_only"),
        "guarded :prod branch must not apply in :dev"
    );
    assert_eq!(
        live1.values["shared_app"]["from_shared"],
        ConfigValue::Term(OwnedTerm::from_atom(Atom::known("true")))
    );
    let ep_str = live1.values["my_app"]["Elixir.MyAppWeb.Endpoint"].to_string();
    assert!(
        ep_str.contains("4777"),
        "System.get_env port must evaluate into Endpoint config: {ep_str}"
    );

    // Edit runtime.exs + config.exs: change `dynamic_flag` -> `false`, add `extra: 99`, remove `removable`.
    std::fs::write(
        dir.join("config.exs"),
        r##"import Config

config :my_app,
  pool: [size: 2, overflow: [max: 5, strategy: :fifo]],
  name: "base"

config :my_app, MyAppWeb.Endpoint,
  url: [host: "localhost"],
  http: [ip: {127, 0, 0, 1}, port: 4000]

import_config "#{config_env()}.exs"
import_config "../shared/common.exs"
"##,
    )
    .unwrap();
    std::fs::write(
        dir.join("runtime.exs"),
        r#"import Config
if config_env() == :dev do
  config :my_app, dynamic_flag: false, extra: 99
end
"#,
    )
    .unwrap();

    // Seed initial `removable` env key on the live VM so we can observe `:application.unset_env/2`.
    let _: OwnedTerm = node
        .eval_blocking(
            "application",
            "set_env",
            &[
                OwnedTerm::from_atom(Atom::known("my_app")),
                OwnedTerm::from_atom(Atom::known("removable")),
                OwnedTerm::from_atom(Atom::known("present")),
            ],
            Duration::from_secs(2),
        )
        .expect("seed removable");

    let live2 = read_live_config_on_node(&dir, "dev", Some(node))
        .expect("re-evaluate updated config on live VM");
    let mut meta = ConfigEnvMetadata::default();
    meta.apps_with_config_change.insert("my_app".to_owned());
    let plan = compute_three_rung_config_plan(&live1.values, &live2.values, &meta);
    let _actions = apply_three_rung_config_plan_on_node(node, &live2.values, &plan);

    let (_, dyn_val): (Atom, Atom) = node
        .eval_blocking(
            "application",
            "get_env",
            &[
                OwnedTerm::from_atom(Atom::known("my_app")),
                OwnedTerm::from_atom(Atom::known("dynamic_flag")),
            ],
            Duration::from_secs(2),
        )
        .expect("get_env dynamic_flag");
    assert_eq!(dyn_val.as_str(), "false");

    let (_, extra_val): (Atom, i64) = node
        .eval_blocking(
            "application",
            "get_env",
            &[
                OwnedTerm::from_atom(Atom::known("my_app")),
                OwnedTerm::from_atom(Atom::known("extra")),
            ],
            Duration::from_secs(2),
        )
        .expect("get_env extra");
    assert_eq!(extra_val, 99);

    let removed_val: OwnedTerm = node
        .eval_blocking(
            "application",
            "get_env",
            &[
                OwnedTerm::from_atom(Atom::known("my_app")),
                OwnedTerm::from_atom(Atom::known("removable")),
            ],
            Duration::from_secs(2),
        )
        .expect("get_env removable");
    assert_eq!(
        removed_val.as_atom().as_deref(),
        Some("undefined"),
        "removed key must be unset via application:unset_env/2"
    );

    // `import_config` inside `runtime.exs` must fail loudly, just like Mix.
    std::fs::write(
        dir.join("runtime.exs"),
        "import Config\nimport_config \"dev.exs\"\n",
    )
    .unwrap();
    let err = read_live_config_on_node(&dir, "dev", Some(node))
        .expect_err("runtime import_config must fail");
    assert!(err.contains("runtime.exs"), "{err}");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Process-global dev BIF registrations (`CoreBifRegistry::upsert_dev_bif`) must only be visible
/// to VMs with dev-reload enabled, staying strictly isolated from non-dev `Vm`s and
/// `ScriptSandbox` isolates running in the same OS process.
#[test]
fn dev_bif_overlay_is_isolated_from_non_dev_vm_and_script_sandbox() {
    use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration, CoreBifRegistry};
    use dreamvm_core_bif::{BifRet, BifVal};
    use dreamvm_core_word::RawWord;
    use dreamvm_host_runtime::script_sandbox::ScriptSandbox;

    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => {
            eprintln!("skip: requires mise-pinned OTP ({e})");
            return;
        }
        Err(e) => panic!("OTP discovery failed: {e}"),
    };

    fn dev_only_secret<'ctx, 'call, 'vm>(
        env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
        _args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        BifRet::ok(env.ctx.brand_raw(RawWord::small(1337)))
    }

    static DEV_SECRET_REG: CoreBifRegistration = CoreBifRegistration {
        module: "dev_isolation_probe_mod",
        function: "secret",
        arity: 0,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: dev_only_secret,
        reentrant: None,
        native_impl: "dev_isolation_probe",
        origin: "dream_dev_cmd_test",
    };

    let slot = CoreBifRegistry::upsert_dev_bif(&DEV_SECRET_REG, "dev_isolation_probe", 1)
        .expect("register dev-only BIF");
    assert_eq!(
        CoreBifRegistry::resolve_by_names("dev_isolation_probe_mod", "secret", 0),
        None,
        "non-dev CoreBifRegistry::resolve_by_names must not see dev BIFs"
    );
    assert_eq!(
        CoreBifRegistry::resolve_by_names_checked("dev_isolation_probe_mod", "secret", 0, true),
        Some(slot)
    );

    // Compile a real caller module calling `dev_isolation_probe_mod:secret/0`.
    let tmp = tempfile::tempdir().expect("tempdir");
    let erl_src = r#"-module(dev_isolation_caller).
-export([call_secret/0]).
call_secret() ->
    try dev_isolation_probe_mod:secret() of
        Val -> {ok, Val}
    catch
        error:undef -> undef
    end.
"#;
    let erl_path = tmp.path().join("dev_isolation_caller.erl");
    std::fs::write(&erl_path, erl_src).expect("write caller erl");
    let erlc = otp.executable("erlc").expect("erlc");
    let mut cmd = std::process::Command::new(erlc);
    cmd.args(["+deterministic", "-o"])
        .arg(tmp.path())
        .arg(&erl_path)
        .stdin(std::process::Stdio::null());
    let out = output_bounded(&mut cmd, Duration::from_secs(30));
    assert!(out.status.success(), "erlc failed: {out:?}");
    let caller_beam = std::fs::read(tmp.path().join("dev_isolation_caller.beam")).expect("beam");

    // 1. Dev-reload VM CAN call the dev-registered BIF.
    let dev_vm = Vm::start_blocking(
        VmConfig::new()
            .enable_dev_reload()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(caller_beam.clone()),
    )
    .expect("start dev VM");
    let (ok_tag, val): (Atom, i64) = dev_vm
        .node()
        .eval_blocking(
            "dev_isolation_caller",
            "call_secret",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("dev VM calls dev BIF");
    assert_eq!((ok_tag.as_str(), val), ("ok", 1337));
    assert_eq!(dev_vm.stop_blocking(), ShutdownOutcome::Drained);

    // 2. Non-dev VM in the same process CANNOT resolve or call the dev-registered BIF.
    let prod_vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(caller_beam.clone()),
    )
    .expect("start non-dev VM");
    let prod_res: Atom = prod_vm
        .node()
        .eval_blocking(
            "dev_isolation_caller",
            "call_secret",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("non-dev VM catches undef");
    assert_eq!(
        prod_res.as_str(),
        "undef",
        "non-dev VM must stay isolated from process-global dev BIF registrations"
    );
    assert_eq!(prod_vm.stop_blocking(), ShutdownOutcome::Drained);

    // 3. `ScriptSandbox` in the same process CANNOT resolve or call the dev-registered BIF.
    let mut sandbox = ScriptSandbox::builder()
        .with_beam_module(caller_beam)
        .build()
        .expect("build ScriptSandbox");
    let sb_direct = sandbox.eval_call::<(), i64>("dev_isolation_probe_mod", "secret", (), 10_000);
    assert!(
        sb_direct.is_err(),
        "ScriptSandbox must refuse direct calls to process-global dev BIFs: {sb_direct:?}"
    );
    let sb_indirect: Atom = sandbox
        .eval_call::<(), Atom>("dev_isolation_caller", "call_secret", (), 10_000)
        .expect("ScriptSandbox caller catches undef");
    assert_eq!(
        sb_indirect.as_str(),
        "undef",
        "ScriptSandbox indirect call must observe undef for dev BIFs"
    );
}

/// Startup prebuild + first `:erlang.load_nif/2` in `dreamvm dev` must reuse the preloaded
/// generation rather than calling `load_crate_generation` a second time (`dylib_gen` stays `1`
/// and `retained_generations` stays `1`).
#[cfg(unix)]
#[test]
fn startup_prebuild_and_first_load_nif_keeps_dylib_gen_at_one() {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(e) if e.is_absent() => {
            eprintln!("skip: requires mise-pinned OTP ({e})");
            return;
        }
        Err(e) => panic!("OTP discovery failed: {e}"),
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    std::fs::create_dir(root.join(".git")).expect("mark repo root");
    let dream_crates_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace crates dir");

    // Minimal `dreamvm.toml` + leaf Rustler crate + Erlang module that calls `erlang:load_nif/2`.
    std::fs::write(
        root.join("dreamvm.toml"),
        "[project]\nname = \"gen1_probe\"\nruntime = \"otp\"\n",
    )
    .unwrap();
    let leaf_dir = root.join("native/gen1_leaf");
    std::fs::create_dir_all(leaf_dir.join("src")).unwrap();
    std::fs::write(
        leaf_dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"gen1_leaf\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
             [dependencies]\nrustler = {{ path = {:?} }}\n",
            dream_crates_dir.join("dreamvm-rustler-shim"),
        ),
    )
    .unwrap();
    std::fs::write(
        leaf_dir.join("src/lib.rs"),
        r#"#[rustler::nif]
fn ping() -> i64 {
    77
}

rustler::init!("gen1_nif_mod");
"#,
    )
    .unwrap();

    // Compile the Erlang module with `-on_load(init/0)` calling `erlang:load_nif("priv/gen1_leaf", 0)`.
    let ebin = root.join("ebin");
    std::fs::create_dir_all(&ebin).unwrap();
    let erl_path = root.join("gen1_nif_mod.erl");
    std::fs::write(
        &erl_path,
        r#"-module(gen1_nif_mod).
-on_load(init/0).
-nifs([ping/0]).
-export([ping/0, report/0]).

init() ->
    erlang:load_nif("priv/gen1_leaf", 0).

ping() ->
    erlang:nif_error(nif_not_loaded).

report() ->
    Val = ping(),
    Info = dreamvm:code_info(),
    Crates = maps:get(native_crates, Info, []),
    io:format("GEN1_REPORT=~p ~p~n", [Val, Crates]),
    halt().
"#,
    )
    .unwrap();
    let erlc = otp.executable("erlc").expect("erlc");
    let mut erlc_cmd = std::process::Command::new(erlc);
    erlc_cmd
        .args(["+deterministic", "-o"])
        .arg(&ebin)
        .arg(&erl_path)
        .stdin(std::process::Stdio::null());
    let erlc_out = output_bounded(&mut erlc_cmd, Duration::from_secs(30));
    assert!(erlc_out.status.success(), "erlc failed: {erlc_out:?}");

    let cache_dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("dev-gen1-probe-cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let mut dev = std::process::Command::new(env!("CARGO_BIN_EXE_dreamvm"));
    dev.args(["dev", "--no-overlay"])
        .arg(root)
        .args(["-noshell", "-eval", "gen1_nif_mod:report()."])
        .env("DREAMVM_DEV_TARGET_DIR", &cache_dir)
        .env("DREAMVM_DEV_CRATES_DIR", dream_crates_dir)
        .env_remove("DREAMVM_CONFIG")
        .stdin(std::process::Stdio::null());
    let out = output_bounded(&mut dev, Duration::from_secs(120));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "dreamvm dev failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("GEN1_REPORT=77")
            && stdout.contains("generation => 1")
            && stdout.contains("retained_generations => 1"),
        "expected dylib_gen == 1 and retained_generations == 1 (no duplicate dlopen):\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

/// `--open` was removed; clap rejects it by name rather than ignoring it.
#[test]
fn dev_rejects_the_removed_open_option() {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_dreamvm"));
    cmd.args(["dev", "--open", "--once"])
        .stdin(std::process::Stdio::null());
    let out = output_bounded(&mut cmd, Duration::from_secs(30));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("--open"), "{stderr}");
}
