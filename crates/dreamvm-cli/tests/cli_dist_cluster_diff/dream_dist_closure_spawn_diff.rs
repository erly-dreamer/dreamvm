//! Two-node differential: remote closure `spawn/2` and `spawn_opt/3`
//! (`DOP_SPAWN_REQUEST` carrying `NEW_FUN_EXT` with captured immediates,
//! compound heap terms, and module `SPACE_LITERAL` constants) across
//! `DREAM -> OTP`, `OTP -> DREAM`, and `DREAM -> DREAM`, plus dynamic
//! `net_kernel:start` `NodeIdentityTable::set_local` cross-node PID ordering.

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, dream_bin, otp_root, output_bounded, result_lines, tool_bin,
};

const BOUND: Duration = Duration::from_secs(25);

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-support/fixtures")
}

enum PeerEngine {
    Otp,
    Dream,
}

struct PeerGuard {
    peer: support::OwnedChild,
}

impl PeerGuard {
    fn start(
        engine: PeerEngine,
        otp_root: &Path,
        epmd_port: u16,
        node: &str,
        cookie: &str,
        ready_file: &Path,
    ) -> std::io::Result<Self> {
        let fixtures = fixtures_dir();
        // The readiness file is written by a watcher that waits for the relay
        // to be registered, so seeing it means the peer can answer. The path
        // travels in the environment, never inside the Erlang source.
        let eval = "Ready = os:getenv(\"RELAY_READY_FILE\"), \
             spawn(fun Watch() -> \
                 case whereis(dist_closure_spawn_relay) of \
                     undefined -> timer:sleep(20), Watch(); \
                     _ -> ok = file:write_file(Ready, <<\"ready\">>) \
                 end end), \
             dist_closure_spawn_probe:relay().";
        let mut cmd = match engine {
            PeerEngine::Otp => {
                let mut c = Command::new(tool_bin(otp_root, "erl"));
                c.args(["-noshell", "-boot", "no_dot_erlang", "-pz"]);
                c
            }
            PeerEngine::Dream => {
                let mut c = Command::new(dream_bin());
                c.env("DREAMVM_OTP_ROOT", otp_root)
                    .env("RUST_LOG", "off")
                    .args(["erl", "-noshell", "-pz"]);
                c
            }
        };
        let peer = support::OwnedChild::try_spawn(
            cmd.env("ERL_EPMD_PORT", epmd_port.to_string())
                .env("RELAY_READY_FILE", ready_file)
                .arg(&fixtures)
                .args(["-sname", node, "-setcookie", cookie, "-eval", eval])
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )?;
        let mut guard = Self { peer };
        let deadline = Instant::now() + Duration::from_secs(12);
        while !matches!(std::fs::read(ready_file).as_deref(), Ok(b"ready")) {
            if guard.peer.try_wait()?.is_some() || Instant::now() >= deadline {
                return Err(std::io::Error::other("relay peer did not become ready"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(guard)
    }
}

struct Transcript {
    rows: Vec<String>,
    stdout: String,
    stderr: String,
}

fn run_leg(cmd: &mut Command, label: &str) -> Transcript {
    cmd.stdin(Stdio::null());
    let out = output_bounded(cmd, BOUND);
    assert!(
        out.status.success(),
        "{label} failed ({:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    Transcript {
        rows: result_lines(&stdout),
        stdout,
        stderr,
    }
}

fn short_hostname(otp_root: &Path, epmd_port: u16) -> Option<String> {
    let out = Command::new(tool_bin(otp_root, "erl"))
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .args([
            "-noshell",
            "-eval",
            "io:format(\"host|~s~n\",[element(2,inet:gethostname())]), halt().",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    result_lines(&stdout)
        .first()
        .and_then(|l| l.split_once('|'))
        .map(|(_, host)| host.trim().to_string())
}

#[test]
fn remote_captured_closure_spawn_matches_otp_between_dream_and_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let epmd_port = free_port();
    let Ok(_epmd) = SpawnedEpmd::start(&otp_root, epmd_port) else {
        eprintln!("skip: could not start private epmd");
        return;
    };
    let cookie = "dist_closure_spawn_otp_cookie";
    let peer_short = "dcsp_otp_peer";
    let Ok(_peer) = PeerGuard::start(
        PeerEngine::Otp,
        &otp_root,
        epmd_port,
        peer_short,
        cookie,
        &scratch.path().join("otp-peer-ready"),
    ) else {
        eprintln!("skip: could not start OTP peer");
        return;
    };
    let Some(host) = short_hostname(&otp_root, epmd_port) else {
        return;
    };
    let peer_node = format!("{peer_short}@{host}");

    let expected_row = "{{spawn_ok,true,true,{erlang,apply,2},true,true,true},\
        {opt_normal,true,true,normal,normal},\
        {opt_abnormal,true,true,true}}";

    let otp_eval = format!(
        "dist_closure_spawn_probe:print_bidirectional(dcsp_otp_u, '{peer_node}'), halt(0)."
    );
    let otp = run_leg(
        Command::new(tool_bin(&otp_root, "erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args(["-noshell", "-boot", "no_dot_erlang", "-pz"])
            .arg(fixtures_dir())
            .args(["-setcookie", cookie, "-eval", &otp_eval]),
        "OTP->OTP bidirectional closure spawn",
    );
    assert_eq!(
        otp.rows,
        vec![
            format!("outbound|{expected_row}"),
            format!("inbound|{expected_row}"),
        ],
        "OTP reference sanity failed:\n{}",
        otp.stdout
    );

    let dream_eval = format!(
        "dist_closure_spawn_probe:print_bidirectional(dcsp_drm_u, '{peer_node}'), halt(0)."
    );
    let dream = run_leg(
        Command::new(dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args(["erl", "-noshell", "-pz"])
            .arg(fixtures_dir())
            .args(["-setcookie", cookie, "-eval", &dream_eval]),
        "DREAM<->OTP bidirectional closure spawn",
    );
    assert_result_lines_match(
        &dream.rows,
        &otp.rows,
        &dream.stderr,
        "DREAM<->OTP captured-closure spawn and spawn_opt",
    );
}

#[test]
fn remote_captured_closure_spawn_and_dynamic_local_identity_match_otp_on_dream_mesh() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let scratch = tempfile::tempdir().expect("scratch dir");
    let epmd_port = free_port();
    let Ok(_epmd) = SpawnedEpmd::start(&otp_root, epmd_port) else {
        eprintln!("skip: could not start private epmd");
        return;
    };
    let cookie = "dist_closure_spawn_mesh_cookie";
    let peer_short = "mm_drm_peer";
    let Ok(_peer) = PeerGuard::start(
        PeerEngine::Dream,
        &otp_root,
        epmd_port,
        peer_short,
        cookie,
        &scratch.path().join("dream-peer-ready"),
    ) else {
        eprintln!("skip: could not start DREAM peer");
        return;
    };
    let Some(host) = short_hostname(&otp_root, epmd_port) else {
        return;
    };
    let peer_node = format!("{peer_short}@{host}");

    // `aa_dyn@host < mm_drm_peer@host`: an unset `NodeIdentityTable::local()`
    // (`"nonode@nohost"`) would compare `"nonode@nohost" > "mm_drm_peer@..."`
    // and invert `<0.0.0>` `whereis(init)` PID ordering!
    let eval_for = |local_short: &str| {
        format!(
            "dist_closure_spawn_probe:print_dynamic_identity({local_short}, '{peer_node}'), \
             Outbound = dist_closure_spawn_probe:run_outbound_probes('{peer_node}', 41), \
             io:format(\"mesh_outbound|~w~n\", [Outbound]), \
             halt(0)."
        )
    };

    let otp = run_leg(
        Command::new(tool_bin(&otp_root, "erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args(["-noshell", "-boot", "no_dot_erlang", "-pz"])
            .arg(fixtures_dir())
            .args(["-setcookie", cookie, "-eval", &eval_for("aa_otp_dyn")]),
        "OTP->DREAM dynamic identity + closure spawn",
    );
    assert_eq!(
        otp.rows.first().map(String::as_str),
        Some("dyn_identity|{false,nonode@nohost,true,true,true,true,true}"),
        "OTP dynamic identity reference failed:\n{}",
        otp.stdout
    );

    let dream = run_leg(
        Command::new(dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args(["erl", "-noshell", "-pz"])
            .arg(fixtures_dir())
            .args(["-setcookie", cookie, "-eval", &eval_for("aa_drm_dyn")]),
        "DREAM->DREAM dynamic identity + closure spawn",
    );
    assert_result_lines_match(
        &dream.rows,
        &otp.rows,
        &dream.stderr,
        "DREAM->DREAM closure spawn and dynamic set_local PID ordering",
    );
}
